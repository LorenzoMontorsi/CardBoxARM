//! The opcodes after 0F that are not MMX or SSE.

use super::*;

/// Atomic compare and exchange of 16 bytes; returns what was there.
///
/// # Safety
/// `p` is aligned and points to 16 writable bytes.
pub(super) unsafe fn exchange_16(p: *mut u8, old: u128, new: u128) -> u128 {
    #[cfg(target_arch = "aarch64")]
    unsafe {
        let (mut lo, mut hi) = (old as u64, (old >> 64) as u64);
        std::arch::asm!("caspal x4, x5, x6, x7, [{p}]", "dmb ish", p = in(reg) p,
            inout("x4") lo, inout("x5") hi, in("x6") new as u64, in("x7") (new >> 64) as u64);
        (hi as u128) << 64 | lo as u128
    }
    #[cfg(not(target_arch = "aarch64"))]
    unsafe {
        // Elsewhere there is one processor.
        let v = (p as *const u128).read_unaligned();
        if v == old {
            (p as *mut u128).write_unaligned(new);
        }
        v
    }
}

impl Interpreter {
    pub(super) fn two_byte(&mut self) -> R<()> {
        let op = self.fetch(1)? as u8;
        let n = self.osz;
        match op {
            0x00 => self.group6()?,
            0x01 => self.group7()?,
            0x02 | 0x03 => self.inspect_segment(op == 3)?,
            0x05 => self.syscall()?,
            0x06 => {
                self.kernel_only()?;
                self.cr0 &= !CR0_TS;
            }
            0x07 => self.sysret()?,
            // INVD WBINVD
            0x08 | 0x09 => self.kernel_only()?,
            0x0B => return Err(undefined()),
            // PREFETCHW, PREFETCHh and the NOPs with an operand (ENDBR too).
            0x0D | 0x18..=0x1F => {
                self.modrm(0)?;
            }
            0x20..=0x23 => self.move_system(op)?,
            0x30 => self.wrmsr()?,
            0x31 => self.rdtsc()?,
            0x32 => self.rdmsr()?,
            0x33 => {
                // RDPMC: no counters.
                return Err(fault(13, 0));
            }
            0x34 => self.sysenter()?,
            0x35 => self.sysexit()?,
            0x40..=0x4F => {
                let (reg, rm) = self.modrm(0)?;
                let v = self.get(rm, n)?;
                if self.condition(op & 15) {
                    self.set_reg(reg, n, v);
                } else if n == 4 {
                    self.set_reg(reg, 4, self.regs[reg]);
                }
            }
            0x80..=0x8F => {
                let w = self.branch_size();
                let rel = sign_extend(self.fetch(w)?, w);
                if self.condition(op & 15) {
                    self.jump_rel(rel)?;
                }
            }
            0x90..=0x9F => {
                let (_, rm) = self.modrm(0)?;
                let v = self.condition(op & 15) as u64;
                self.set(rm, 1, v)?;
            }
            0xA0 | 0xA8 => {
                let n = self.stack_size();
                let v = self.segs[if op == 0xA0 { FS } else { GS }].selector;
                self.push(n, v as u64)?;
            }
            0xA1 | 0xA9 => {
                let n = self.stack_size();
                let v = self.pop(n)? as u16;
                self.load_segment(if op == 0xA1 { FS } else { GS }, v)?;
            }
            0xA2 => self.cpuid(),
            0xA3 | 0xAB | 0xB3 | 0xBB => {
                let (reg, rm) = self.modrm(0)?;
                let bit = self.get_reg(reg, n);
                self.bit_op((op >> 3 & 3) as usize, rm, bit, true)?;
            }
            0xBA => {
                let (sub, rm) = self.modrm(1)?;
                if sub & 4 == 0 {
                    return Err(undefined());
                }
                let bit = self.fetch(1)?;
                self.bit_op(sub & 3, rm, bit, false)?;
            }
            0xA4 | 0xA5 | 0xAC | 0xAD => {
                let (reg, rm) = self.modrm(if op & 1 == 0 { 1 } else { 0 })?;
                let count = if op & 1 == 0 {
                    self.fetch(1)?
                } else {
                    self.regs[CX]
                };
                let count = count as u32 & if n == 8 { 63 } else { 31 };
                let v = self.get(rm, n)?;
                if count == 0 {
                    if n == 4 {
                        // The upper half is cleared all the same.
                        if let Operand::Reg(r) = rm {
                            self.set_reg(r, 4, v);
                        }
                    }
                    return Ok(());
                }
                let bits = 8 * n;
                let other = self.get_reg(reg, n);
                let (r, carry) = if op < 0xA8 {
                    // SHLD. A count above 16 on 16 bits goes round.
                    let wide = (v as u128) << bits | other as u128;
                    let wide = if n == 2 { wide << 16 | v as u128 } else { wide };
                    let w = if n == 2 { 48 } else { 2 * bits };
                    (
                        (wide >> (w - bits - count)) as u64 & mask(n),
                        wide >> (w - count) & 1 != 0,
                    )
                } else {
                    let wide = (other as u128) << bits | v as u128;
                    let wide = if n == 2 {
                        wide | (v as u128) << 32
                    } else {
                        wide
                    };
                    (
                        (wide >> count) as u64 & mask(n),
                        wide >> (count - 1) & 1 != 0,
                    )
                };
                self.flags = self.flags & !STATUS | Self::szp(r, n) | carry as u32;
                self.set_flag(OF, (r ^ v) >> (bits - 1) & 1 != 0);
                self.set(rm, n, r)?;
            }
            0xAE => self.group15()?,
            0xAF => {
                let (reg, rm) = self.modrm(0)?;
                let v = self.get(rm, n)?;
                let r = self.imul(self.get_reg(reg, n), v, n);
                self.set_reg(reg, n, r);
            }
            0xB0 | 0xB1 => {
                let n = if op == 0xB0 { 1 } else { n };
                let (reg, rm) = self.modrm(0)?;
                let v = self.get(rm, n)?;
                let acc = self.regs[AX] & mask(n);
                self.alu(7, acc, v, n);
                if acc == v {
                    self.set(rm, n, self.get_reg(reg, n))?;
                } else {
                    // Memory is written all the same; a register is not
                    // even extended.
                    if let Operand::Mem { .. } = rm {
                        self.set(rm, n, v)?;
                    }
                    self.set_acc(n, v);
                }
            }
            0xB2 | 0xB4 | 0xB5 => {
                let (reg, rm) = self.modrm(0)?;
                let seg = match op {
                    0xB2 => SS,
                    0xB4 => FS,
                    _ => GS,
                };
                self.load_far_pointer(seg, reg, rm)?;
            }
            0xB6 | 0xB7 | 0xBE | 0xBF => {
                let from = 1 + (op & 1) as u32;
                let (reg, rm) = self.modrm(0)?;
                let v = self.get(rm, from)?;
                let v = if op >= 0xBE { sign_extend(v, from) } else { v };
                self.set_reg(reg, n, v);
            }
            0xB8 if self.rep == Rep::Repe => {
                let (reg, rm) = self.modrm(0)?;
                let v = self.get(rm, n)?;
                self.flags &= !STATUS;
                self.set_flag(ZF, v == 0);
                self.set_reg(reg, n, v.count_ones() as u64);
            }
            0xBC | 0xBD => {
                // BSF and BSR (TZCNT and LZCNT are not announced, and then
                // their prefix is ignored). A zero leaves the register.
                let (reg, rm) = self.modrm(0)?;
                let v = self.get(rm, n)?;
                self.set_flag(ZF, v == 0);
                if v != 0 {
                    let r = if op == 0xBC {
                        v.trailing_zeros()
                    } else {
                        63 - v.leading_zeros()
                    };
                    self.set_reg(reg, n, r as u64);
                }
            }
            0xC0 | 0xC1 => {
                let n = if op == 0xC0 { 1 } else { n };
                let (reg, rm) = self.modrm(0)?;
                let v = self.get(rm, n)?;
                let r = self.alu(0, v, self.get_reg(reg, n), n);
                if let Operand::Reg(_) = rm {
                    // With the same register twice the sum wins.
                    self.set_reg(reg, n, v);
                    self.set(rm, n, r)?;
                } else {
                    self.set(rm, n, r)?;
                    self.set_reg(reg, n, v);
                }
            }
            0xC3 => {
                let (reg, rm) = self.modrm(0)?;
                let (seg, off) = Self::mem_only(rm)?;
                self.st(seg, off, n, self.get_reg(reg, n))?;
            }
            0xC7 => self.compare_exchange_wide()?,
            0xC8..=0xCF => {
                let r = (op & 7) as usize | (self.rex as usize & 1) << 3;
                let v = match n {
                    8 => self.regs[r].swap_bytes(),
                    _ => (self.regs[r] as u32).swap_bytes() as u64,
                };
                self.set_reg(r, n.max(4), v);
            }
            _ => return self.simd(op),
        }
        Ok(())
    }

    /// BT BTS BTR BTC. With a register as the bit number, memory is a long
    /// array of bits.
    fn bit_op(&mut self, kind: usize, rm: Operand, bit: u64, far: bool) -> R<()> {
        let n = self.osz;
        let bits = 8 * n as u64;
        let rm = match rm {
            Operand::Mem { seg, off } if far => {
                let i = sign_extend(bit, n) as i64;
                let words = i.div_euclid(bits as i64) * n as i64;
                Operand::Mem {
                    seg,
                    off: off.wrapping_add(words as u64) & mask(self.asz),
                }
            }
            o => o,
        };
        let v = self.get(rm, n)?;
        let m = 1u64 << (bit % bits);
        let r = match kind {
            0 => v,
            1 => v | m,
            2 => v & !m,
            _ => v ^ m,
        };
        if kind != 0 {
            self.set(rm, n, r)?;
        }
        self.set_flag(CF, v & m != 0);
        Ok(())
    }

    /// CMPXCHG8B and CMPXCHG16B.
    fn compare_exchange_wide(&mut self) -> R<()> {
        let (sub, rm) = self.modrm(0)?;
        if sub & 7 != 1 {
            return Err(undefined());
        }
        let (seg, off) = Self::mem_only(rm)?;
        if self.osz == 8 {
            if off & 15 != 0 {
                return Err(fault(13, 0));
            }
            let old = (self.regs[DX] as u128) << 64 | self.regs[AX] as u128;
            let new = (self.regs[CX] as u128) << 64 | self.regs[BX] as u128;
            let place = if self.lock && self.count > 1 {
                let la = self.linear(seg, off, 16, true)?;
                self.host_part(la, mmu::Access::Write, 16)?
            } else {
                None
            };
            let v = if let Some(p) = place {
                // SAFETY: 16 bytes, aligned, in a page of guest memory.
                let v = unsafe { exchange_16(p, old, new) };
                self.wrote(p, 16);
                v
            } else {
                let v = self.ld128(seg, off)?;
                self.st128(seg, off, if v == old { new } else { v })?;
                v
            };
            self.set_flag(ZF, v == old);
            if v != old {
                self.regs[AX] = v as u64;
                self.regs[DX] = (v >> 64) as u64;
            }
            return Ok(());
        }
        let v = self.ld(seg, off, 8)?;
        let pair = |h: u64, l: u64| h << 32 | l & 0xFFFF_FFFF;
        let old = pair(self.regs[DX], self.regs[AX]);
        let new = pair(self.regs[CX], self.regs[BX]);
        self.st(seg, off, 8, if v == old { new } else { v })?;
        self.set_flag(ZF, v == old);
        if v != old {
            self.regs[AX] = v & 0xFFFF_FFFF;
            self.regs[DX] = v >> 32;
        }
        Ok(())
    }

    /// FXSAVE FXRSTOR LDMXCSR STMXCSR CLFLUSH and the fences.
    fn group15(&mut self) -> R<()> {
        let (sub, rm) = self.modrm(0)?;
        if let Operand::Reg(_) = rm {
            // LFENCE MFENCE SFENCE.
            if several() {
                std::sync::atomic::fence(Ordering::SeqCst);
            }
            return if sub & 7 >= 5 {
                Ok(())
            } else {
                Err(undefined())
            };
        }
        let (seg, off) = Self::mem_only(rm)?;
        match sub & 7 {
            0 | 1 => {
                if self.cr0 & (CR0_EM | CR0_TS) != 0 {
                    return Err(fault(7, 0));
                }
                if off & 15 != 0 {
                    return Err(fault(13, 0));
                }
                if sub & 7 == 0 {
                    self.fxsave(seg, off)
                } else {
                    self.fxrstor(seg, off)
                }
            }
            2 => {
                self.sse_check()?;
                let v = self.ld(seg, off, 4)? as u32;
                self.load_mxcsr(v)
            }
            3 => {
                self.sse_check()?;
                let v = self.read_mxcsr();
                self.st(seg, off, 4, v as u64)
            }
            7 => self.ld(seg, off, 1).map(|_| ()),
            _ => Err(undefined()),
        }
    }

    pub(super) fn load_mxcsr(&mut self, v: u32) -> R<()> {
        if v & !0xFFFF != 0 {
            return Err(fault(13, 0));
        }
        self.mxcsr = v;
        sse::clear_host_flags();
        Ok(())
    }

    pub(super) fn read_mxcsr(&mut self) -> u32 {
        self.mxcsr |= sse::host_flags();
        self.mxcsr
    }

    pub(super) fn fxsave(&mut self, seg: usize, off: u64) -> R<()> {
        // All or nothing.
        for at in [0, 511] {
            let la = self.linear(seg, off + at, 1, true)?;
            self.probe_write(la, 1)?;
        }
        let head = self.fpu.save_header(self.osz == 8);
        self.st(seg, off, 8, head[0])?;
        self.st(seg, off + 8, 8, head[1])?;
        self.st(seg, off + 16, 8, head[2])?;
        let mxcsr = self.read_mxcsr() as u64;
        self.st(seg, off + 24, 8, mxcsr | 0xFFFF << 32)?;
        for i in 0..8 {
            let (m, e) = self.fpu.st_bits(i);
            self.st(seg, off + 32 + 16 * i as u64, 8, m)?;
            self.st(seg, off + 40 + 16 * i as u64, 8, e as u64)?;
        }
        if self.cr4 & CR4_OSFXSR != 0 {
            for i in 0..if self.code64 { 16 } else { 8 } {
                self.st128(seg, off + 160 + 16 * i as u64, self.xmm[i])?;
            }
        }
        Ok(())
    }

    pub(super) fn fxrstor(&mut self, seg: usize, off: u64) -> R<()> {
        self.ld(seg, off + 504, 8)?;
        let mxcsr = self.ld(seg, off + 24, 4)? as u32;
        let head = [
            self.ld(seg, off, 8)?,
            self.ld(seg, off + 8, 8)?,
            self.ld(seg, off + 16, 8)?,
        ];
        self.load_mxcsr(mxcsr)?;
        self.fpu.load_header(head);
        for i in 0..8 {
            let m = self.ld(seg, off + 32 + 16 * i as u64, 8)?;
            let e = self.ld(seg, off + 40 + 16 * i as u64, 2)? as u16;
            self.fpu.set_st_bits(i, m, e);
        }
        if self.cr4 & CR4_OSFXSR != 0 {
            for i in 0..if self.code64 { 16 } else { 8 } {
                self.xmm[i] = self.ld128(seg, off + 160 + 16 * i as u64)?;
            }
        }
        Ok(())
    }
}
