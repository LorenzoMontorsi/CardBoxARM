//! Protected and long mode: segment loading, far transfers, interrupts,
//! control registers, CPUID and model-specific registers.

use super::*;

/// The model-specific registers with an effect here, and the values
/// written to the others.
#[derive(Clone, Default, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) struct Msrs {
    star: u64,
    lstar: u64,
    cstar: u64,
    sfmask: u64,
    kernel_gs: u64,
    sysenter: [u64; 3],
    pub(super) tsc_aux: u64,
    others: std::collections::BTreeMap<u32, u64>,
}

/// Where the other base of GS is, for translated code.
pub(super) const KERNEL_GS: usize = std::mem::offset_of!(Msrs, kernel_gs);
pub(super) const TSC_AUX: usize = std::mem::offset_of!(Msrs, tsc_aux);

const CODE: u16 = 0x18;
const PRESENT: u16 = 0x80;
const LONG: u16 = 0x2000;
const BIG: u16 = 0x4000;

impl Interpreter {
    // ---- modes -----------------------------------------------------------

    /// After any change of CS, CR0 or EFER.
    pub(super) fn update_code_mode(&mut self) {
        let attr = self.segs[CS].attr;
        self.code64 = self.long() && attr & LONG != 0;
        let big = attr & BIG != 0;
        self.default_op = if big || self.code64 { 4 } else { 2 };
        self.default_addr = if self.code64 { 8 } else { self.default_op };
        self.code_page = NO_PAGE;
    }

    fn set_cr0(&mut self, v: u64) -> R<()> {
        let v = v & 0xE005_003F | 0x10;
        if v & CR0_PG != 0 && v & CR0_PE == 0 {
            return Err(fault(13, 0));
        }
        let changed = v ^ self.cr0;
        if changed & CR0_PG != 0 {
            if v & CR0_PG != 0 && self.efer & EFER_LME != 0 {
                if self.cr4 & CR4_PAE == 0 {
                    return Err(fault(13, 0));
                }
                self.efer |= EFER_LMA;
            } else {
                self.efer &= !EFER_LMA;
            }
        }
        self.cr0 = v;
        if changed & (CR0_PG | CR0_WP | CR0_PE) != 0 {
            self.flush_tlb();
        }
        self.update_code_mode();
        Ok(())
    }

    fn read_cr(&mut self, r: usize) -> R<u64> {
        Ok(match r {
            0 => self.cr0,
            2 => self.cr2,
            3 => self.cr3,
            4 => self.cr4,
            8 => self.lapic.cr8(),
            _ => return Err(undefined()),
        })
    }

    fn write_cr(&mut self, r: usize, v: u64) -> R<()> {
        match r {
            0 => self.set_cr0(v)?,
            2 => self.cr2 = v,
            3 => {
                self.cr3 = v & !(1 << 63);
                self.flush_private();
            }
            4 => {
                // VME, PVI, TSD, DE, PSE, PAE, MCE, PGE, PCE, OSFXSR,
                // OSXMMEXCPT: what CPUID announces.
                if v & !0x7FF != 0 || self.long() && v & CR4_PAE == 0 {
                    return Err(fault(13, 0));
                }
                self.cr4 = v;
                self.flush_tlb();
            }
            8 => {
                self.lapic.set_cr8(v);
                self.poll = true;
            }
            _ => return Err(undefined()),
        }
        Ok(())
    }

    /// 0F 20-23: moves with control and debug registers.
    pub(super) fn move_system(&mut self, op: u8) -> R<()> {
        self.kernel_only()?;
        let b = self.fetch(1)? as u8;
        let reg = (b >> 3 & 7) as usize | (self.rex as usize & 4) << 1;
        let rm = (b & 7) as usize | (self.rex as usize & 1) << 3;
        let n = if self.code64 { 8 } else { 4 };
        match op {
            0x20 => {
                let v = self.read_cr(reg)?;
                self.set_reg(rm, n, v);
            }
            0x22 => self.write_cr(reg, self.regs[rm] & mask(n))?,
            0x21 => {
                let v = self.dr[if reg == 4 || reg == 5 {
                    reg + 2
                } else {
                    reg & 7
                }];
                self.set_reg(rm, n, v);
            }
            _ => {
                let v = self.regs[rm] & mask(n);
                match reg & 7 {
                    r @ 0..=3 => self.dr[r] = v,
                    4 | 6 => self.dr[6] = v & 0xE00F | 0xFFFF_0FF0,
                    _ => self.dr[7] = v & 0xFFFF_FFFF | 0x400,
                }
            }
        }
        Ok(())
    }

    pub(super) fn kernel_only(&self) -> R<()> {
        if self.cpl != 0 {
            Err(fault(13, 0))
        } else {
            Ok(())
        }
    }

    /// POPF and IRET: the flags the program may change.
    pub(super) fn load_flags(&mut self, v: u32, n: u32) {
        let mut m = STATUS | TF | DF | NT | AC | ID;
        if self.cpl == 0 {
            m |= IOPL;
        }
        if self.cpl <= self.iopl() {
            m |= IF;
        }
        if n == 2 {
            m &= 0xFFFF;
        }
        let was = self.flags;
        self.flags = self.flags & !(m | RF) | v & m | 2;
        if self.flags & !was & IF != 0 {
            self.poll = true;
        }
    }

    // ---- segments ----------------------------------------------------------

    /// Address of a descriptor, or #GP (or another `vector`) with its
    /// selector.
    fn descriptor_at(&self, sel: u16, vector: u8) -> R<u64> {
        let (base, limit) = if sel & 4 != 0 {
            if self.ldt.attr & PRESENT == 0 {
                return Err(fault(vector, sel as u32 & 0xFFFC));
            }
            (self.ldt.base, self.ldt.limit)
        } else {
            (self.gdt.0, self.gdt.1 as u32)
        };
        if (sel | 7) as u32 > limit {
            return Err(fault(vector, sel as u32 & 0xFFFC));
        }
        Ok(base + (sel & !7) as u64)
    }

    fn descriptor(&mut self, sel: u16, vector: u8) -> R<u64> {
        let at = self.descriptor_at(sel, vector)?;
        self.sys_read(at, 8)
    }

    fn parse(sel: u16, d: u64) -> Segment {
        let base = d >> 16 & 0xFF_FFFF | (d >> 56) << 24;
        let mut limit = (d & 0xFFFF | d >> 32 & 0xF_0000) as u32;
        let attr = (d >> 40) as u16 & 0xF0FF;
        if attr & 0x8000 != 0 {
            limit = limit << 12 | 0xFFF;
        }
        Segment::new(sel, base, limit, attr)
    }

    /// Sets the accessed bit of a descriptor in use.
    fn mark_accessed(&mut self, sel: u16, d: u64) -> R<()> {
        if d >> 40 & 1 == 0 {
            let at = self.descriptor_at(sel, 13)?;
            self.sys_write(at + 5, 1, (d >> 40 & 0xFF) | 1)?;
        }
        Ok(())
    }

    fn real_segment(&mut self, seg: usize, sel: u16) {
        let old = self.segs[seg];
        let base = (sel as u64) << 4;
        self.segs[seg] = if self.v86() {
            Segment::new(sel, base, 0xFFFF, 0xF3)
        } else if seg == CS {
            Segment::new(sel, base, 0xFFFF, 0x93)
        } else {
            // The limit stays, as programs in "unreal" mode expect.
            Segment::new(sel, base, old.limit, old.attr)
        };
    }

    /// Loads a data segment register (not CS).
    pub(super) fn load_segment(&mut self, seg: usize, sel: u16) -> R<()> {
        if seg == SS {
            self.shadow = true;
            self.poll = true;
        }
        if !self.protected() || self.v86() {
            self.real_segment(seg, sel);
            return Ok(());
        }
        let rpl = (sel & 3) as u8;
        let err = sel as u32 & 0xFFFC;
        if sel & 0xFFFC == 0 {
            if seg == SS && !(self.code64 && self.cpl < 3 && rpl == self.cpl) {
                return Err(fault(13, 0));
            }
            // In 64-bit mode a null selector keeps the base of FS and GS
            // on some processors; here it clears it, as on Intel ones.
            self.segs[seg] = Segment::new(
                sel,
                0,
                0,
                if seg == SS { (self.cpl as u16) << 5 } else { 0 },
            );
            return Ok(());
        }
        let d = self.descriptor(sel, 13)?;
        let s = Self::parse(sel, d);
        let kind = s.attr & 0x1F;
        if seg == SS {
            if rpl != self.cpl || s.dpl() != self.cpl || kind & 0x1A != 0x12 {
                return Err(fault(13, err));
            }
            if s.attr & PRESENT == 0 {
                return Err(fault(12, err));
            }
        } else {
            let readable = kind & 0x10 != 0 && (kind & 8 == 0 || kind & 2 != 0);
            let conforming = kind & 0xC == 0xC;
            if !readable || !conforming && (rpl > s.dpl() || self.cpl > s.dpl()) {
                return Err(fault(13, err));
            }
            if s.attr & PRESENT == 0 {
                return Err(fault(11, err));
            }
        }
        self.mark_accessed(sel, d)?;
        self.segs[seg] = s;
        Ok(())
    }

    /// LDS, LES, LSS, LFS, LGS.
    pub(super) fn load_far_pointer(&mut self, seg: usize, reg: usize, rm: Operand) -> R<()> {
        let (s, off) = Self::mem_only(rm)?;
        let n = self.osz;
        let v = self.ld(s, off, n)?;
        let sel = self.ld(s, off.wrapping_add(n as u64), 2)? as u16;
        self.load_segment(seg, sel)?;
        self.set_reg(reg, n, v);
        Ok(())
    }

    /// A code segment for level `cpl`.
    fn set_code(&mut self, mut s: Segment, cpl: u8) {
        s.selector = s.selector & !3 | cpl as u16;
        self.segs[CS] = s;
        self.cpl = cpl;
        self.update_code_mode();
    }

    /// Checks the target of a far jump or call: the code segment.
    fn far_target(&mut self, sel: u16) -> R<(Segment, u64)> {
        if sel & 0xFFFC == 0 {
            return Err(fault(13, 0));
        }
        let err = sel as u32 & 0xFFFC;
        let d = self.descriptor(sel, 13)?;
        let s = Self::parse(sel, d);
        let conforming = s.attr & 4 != 0;
        let ok = if conforming {
            s.dpl() <= self.cpl
        } else {
            (sel & 3) as u8 <= self.cpl && s.dpl() == self.cpl
        };
        if s.attr & CODE != CODE || !ok || self.long() && s.attr & (LONG | BIG) == LONG | BIG {
            return Err(fault(13, err));
        }
        if s.attr & PRESENT == 0 {
            return Err(fault(11, err));
        }
        self.mark_accessed(sel, d)?;
        Ok((s, d))
    }

    /// A call gate at `sel`: its selector, offset and parameter count and
    /// width. None if the descriptor is something else.
    fn call_gate(&mut self, sel: u16) -> R<Option<(u16, u64, u32, u32)>> {
        if sel & 0xFFFC == 0 {
            return Err(fault(13, 0));
        }
        let d = self.descriptor(sel, 13)?;
        let kind = d >> 40 & 0x1F;
        if kind != 0xC && kind != 4 {
            return Ok(None);
        }
        let err = sel as u32 & 0xFFFC;
        let dpl = (d >> 45 & 3) as u8;
        if dpl < self.cpl || dpl < (sel & 3) as u8 {
            return Err(fault(13, err));
        }
        if d >> 47 & 1 == 0 {
            return Err(fault(11, err));
        }
        let mut off = d & 0xFFFF | (d >> 48) << 16;
        let mut n = if kind == 0xC { 4 } else { 2 };
        if self.long() {
            let at = self.descriptor_at(sel, 13)?;
            off |= self.sys_read(at + 8, 4)? << 32;
            n = 8;
        } else if n == 2 {
            off &= 0xFFFF;
        }
        Ok(Some(((d >> 16) as u16, off, (d >> 32 & 0x1F) as u32, n)))
    }

    pub(super) fn far_jump(&mut self, sel: u16, off: u64) -> R<()> {
        if !self.protected() || self.v86() {
            self.real_segment(CS, sel);
            self.rip = off & mask(self.osz) & 0xFFFF_FFFF;
            self.update_code_mode();
            return Ok(());
        }
        if let Some((sel, off, _, _)) = self.call_gate(sel)? {
            let (s, _) = self.far_target(sel & !3)?;
            self.set_code(s, self.cpl);
            self.rip = off;
            return Ok(());
        }
        let (s, _) = self.far_target(sel)?;
        self.set_code(s, self.cpl);
        self.rip = off;
        Ok(())
    }

    pub(super) fn far_call(&mut self, sel: u16, off: u64) -> R<()> {
        let mut n = self.osz;
        let old = (self.segs[CS].selector as u64, self.rip);
        if !self.protected() || self.v86() {
            self.push(n, old.0)?;
            self.push(n, old.1)?;
            return self.far_jump(sel, off);
        }
        let gate = self.call_gate(sel)?;
        let (s, off) = match gate {
            None => (self.far_target(sel)?.0, off),
            Some((sel, off, params, width)) => {
                n = width;
                let d = self.descriptor(sel, 13)?;
                let s = Self::parse(sel, d);
                if s.attr & CODE != CODE || s.dpl() > self.cpl {
                    return Err(fault(13, sel as u32 & 0xFFFC));
                }
                if s.attr & PRESENT == 0 {
                    return Err(fault(11, sel as u32 & 0xFFFC));
                }
                if s.attr & 4 == 0 && s.dpl() < self.cpl {
                    return self.gate_to_inner(s, off, params, n);
                }
                (s, off)
            }
        };
        self.push(n, old.0)?;
        self.push(n, old.1)?;
        self.set_code(s, self.cpl);
        self.rip = off;
        Ok(())
    }

    /// A call gate to a more privileged level: a new stack, with the
    /// parameters copied to it.
    fn gate_to_inner(&mut self, cs: Segment, off: u64, params: u32, n: u32) -> R<()> {
        let user = self.cpl == 3;
        let mut args = Vec::new();
        if n != 8 {
            let sp = self.regs[SP] & self.stack_mask();
            for i in 0..params as u64 {
                args.push(self.ld(SS, sp + i * n as u64, n)?);
            }
        }
        let (old_cs, old_rip) = (self.segs[CS].selector, self.rip);
        let (old_ss, old_sp) = (self.segs[SS].selector, self.regs[SP]);
        let dpl = cs.dpl();
        let (ss, sp) = self.stack_for(dpl)?;
        let mut frame = Frame::new(ss, sp, n, dpl == 3 && user);
        frame.push(self, old_ss as u64)?;
        frame.push(self, old_sp)?;
        for a in args.into_iter().rev() {
            frame.push(self, a)?;
        }
        frame.push(self, old_cs as u64)?;
        frame.push(self, old_rip)?;
        self.segs[SS] = ss;
        self.regs[SP] = frame.sp;
        self.set_code(cs, dpl);
        self.rip = off;
        Ok(())
    }

    /// Drops the data segments a less privileged level may not keep.
    fn drop_segments(&mut self) {
        for seg in [ES, DS, FS, GS] {
            let s = self.segs[seg];
            let conforming = s.attr & 0x1C == 0x1C;
            // A null selector stays as it is, with the base that 64-bit
            // programs give to FS and GS.
            let null = s.selector & 0xFFFC == 0;
            if !null && !conforming && s.dpl() < self.cpl {
                self.segs[seg] = Segment::new(0, 0, 0, 0);
            }
        }
    }

    /// The code segment of a far return or IRET to `sel`.
    fn return_code(&mut self, sel: u16) -> R<Segment> {
        if sel & 0xFFFC == 0 {
            return Err(fault(13, 0));
        }
        let err = sel as u32 & 0xFFFC;
        let d = self.descriptor(sel, 13)?;
        let s = Self::parse(sel, d);
        let rpl = (sel & 3) as u8;
        let ok = if s.attr & 4 != 0 {
            s.dpl() <= rpl
        } else {
            s.dpl() == rpl
        };
        if s.attr & CODE != CODE || !ok || rpl < self.cpl {
            return Err(fault(13, err));
        }
        if s.attr & PRESENT == 0 {
            return Err(fault(11, err));
        }
        self.mark_accessed(sel, d)?;
        Ok(s)
    }

    /// The stack segment popped by a return to level `cpl`.
    fn return_stack(&mut self, sel: u16, cpl: u8, cs: &Segment) -> R<Segment> {
        let err = sel as u32 & 0xFFFC;
        if sel & 0xFFFC == 0 {
            if self.long() && cs.attr & LONG != 0 && cpl < 3 {
                return Ok(Segment::new(sel, 0, 0, (cpl as u16) << 5));
            }
            return Err(fault(13, 0));
        }
        let d = self.descriptor(sel, 13)?;
        let s = Self::parse(sel, d);
        if (sel & 3) as u8 != cpl || s.dpl() != cpl || s.attr & 0x1A != 0x12 {
            return Err(fault(13, err));
        }
        if s.attr & PRESENT == 0 {
            return Err(fault(12, err));
        }
        self.mark_accessed(sel, d)?;
        Ok(s)
    }

    pub(super) fn far_return(&mut self, extra: u64) -> R<()> {
        let n = self.osz;
        let rip = self.pop(n)?;
        let sel = self.pop(n)? as u16;
        if !self.protected() || self.v86() {
            self.real_segment(CS, sel);
            self.rip = rip;
            self.update_code_mode();
            self.add_sp(extra);
            return Ok(());
        }
        let cs = self.return_code(sel)?;
        let rpl = (sel & 3) as u8;
        self.add_sp(extra);
        if rpl == self.cpl {
            self.set_code(cs, rpl);
        } else {
            let sp = self.pop(n)?;
            let ss = self.pop(n)? as u16;
            let ss = self.return_stack(ss, rpl, &cs)?;
            self.set_code(cs, rpl);
            self.segs[SS] = ss;
            self.regs[SP] = sp;
            self.add_sp(extra);
            self.drop_segments();
        }
        self.rip = rip;
        Ok(())
    }

    // ---- interrupts --------------------------------------------------------

    pub(super) fn soft_interrupt(&mut self, vector: u8) -> R<()> {
        self.interrupt(vector, None, true)
    }

    /// The stack of level `dpl` from the task state segment.
    fn stack_for(&mut self, dpl: u8) -> R<(Segment, u64)> {
        let bad = |v| fault(v, 0);
        let (base, d) = (self.tr.base, dpl as u64);
        if self.long() {
            let at = 4 + 8 * d;
            if at + 7 > self.tr.limit as u64 {
                return Err(bad(10));
            }
            let sp = self.sys_read(base + at, 8)?;
            return Ok((Segment::new(dpl as u16, 0, 0, (dpl as u16) << 5), sp));
        }
        let wide = self.tr.attr & 8 != 0;
        let (sp, sel) = if wide {
            let at = 4 + 8 * d;
            if at + 5 > self.tr.limit as u64 {
                return Err(bad(10));
            }
            (
                self.sys_read(base + at, 4)?,
                self.sys_read(base + at + 4, 2)? as u16,
            )
        } else {
            let at = 2 + 4 * d;
            if at + 3 > self.tr.limit as u64 {
                return Err(bad(10));
            }
            (
                self.sys_read(base + at, 2)?,
                self.sys_read(base + at + 2, 2)? as u16,
            )
        };
        let err = sel as u32 & 0xFFFC;
        if err == 0 {
            return Err(bad(10));
        }
        let desc = self.descriptor(sel, 10)?;
        let s = Self::parse(sel, desc);
        if s.dpl() != dpl || (sel & 3) as u8 != dpl || s.attr & 0x1A != 0x12 {
            return Err(fault(10, err));
        }
        if s.attr & PRESENT == 0 {
            return Err(fault(12, err));
        }
        self.mark_accessed(sel, desc)?;
        Ok((s, sp))
    }

    /// Delivers an interrupt or exception. The state changes only when all
    /// has gone well.
    pub(super) fn interrupt(&mut self, vector: u8, code: Option<u32>, soft: bool) -> R<()> {
        // Not part of the instruction before.
        (self.lock, self.atomic) = (false, None);
        if log::log_enabled!(log::Level::Trace) {
            log::trace!(
                "interrupt {vector:#x} code {code:x?} at {:04x}:{:x} cr2 {:x}",
                self.segs[CS].selector,
                self.rip,
                self.cr2
            );
        }
        if !self.protected() {
            let at = self.idt.0 + vector as u64 * 4;
            if vector as u32 * 4 + 3 > self.idt.1 as u32 {
                return Err(fault(13, 0));
            }
            let v = self.sys_read(at, 4)?;
            let sp = self.regs[SP];
            let r = (|| {
                self.push(2, self.flags as u64 & 0xFFFF)?;
                self.push(2, self.segs[CS].selector as u64)?;
                self.push(2, self.rip & 0xFFFF)
            })();
            if let Err(e) = r {
                self.regs[SP] = sp;
                return Err(e);
            }
            self.flags &= !(IF | TF | AC | RF);
            self.real_segment(CS, (v >> 16) as u16);
            self.rip = v & 0xFFFF;
            self.update_code_mode();
            return Ok(());
        }
        // An external event sets bit 0 of the error codes.
        let ext = !soft as u32;
        let idt_error = |v: u8| fault(v, (vector as u32) << 3 | 2 | ext);
        let size = if self.long() { 16 } else { 8 };
        let at = vector as u64 * size;
        if at + size - 1 > self.idt.1 as u64 {
            return Err(idt_error(13));
        }
        let gate = self.sys_read(self.idt.0 + at, 8)?;
        let kind = gate >> 40 & 0x1F;
        let dpl = (gate >> 45 & 3) as u8;
        let valid = match kind {
            0xE | 0xF => true,
            6 | 7 => !self.long(),
            5 => !self.long(),
            _ => false,
        };
        if !valid || soft && dpl < self.cpl {
            return Err(idt_error(13));
        }
        if gate >> 47 & 1 == 0 {
            return Err(idt_error(11));
        }
        let sel = (gate >> 16) as u16;
        if kind == 5 {
            // A task gate: 32-bit Windows has them for the double fault and
            // the NMI, with which it stops the other processors.
            self.switch_task(sel, true)?;
            if let Some(code) = code {
                self.push(4, code as u64)?;
            }
            return Ok(());
        }
        let mut to = gate & 0xFFFF | (gate >> 48) << 16;
        let mut n = if kind & 8 != 0 { 4 } else { 2 };
        let mut ist = 0;
        if self.long() {
            to |= self.sys_read(self.idt.0 + at + 8, 4)? << 32;
            ist = gate >> 32 & 7;
            n = 8;
        } else if n == 2 {
            to &= 0xFFFF;
        }
        if sel & 0xFFFC == 0 {
            return Err(fault(13, ext));
        }
        let err = sel as u32 & 0xFFFC | ext;
        let d = self.descriptor(sel, 13)?;
        let cs = Self::parse(sel, d);
        if cs.attr & CODE != CODE || cs.dpl() > self.cpl || self.long() && cs.attr & LONG == 0 {
            return Err(fault(13, err));
        }
        if cs.attr & PRESENT == 0 {
            return Err(fault(11, err));
        }
        let conforming = cs.attr & 4 != 0;
        let new_cpl = if conforming { self.cpl } else { cs.dpl() };
        let inner = new_cpl < self.cpl;
        let from_v86 = self.v86();
        if from_v86 && new_cpl != 0 {
            return Err(fault(13, err));
        }
        let (old_ss, old_sp) = (self.segs[SS], self.regs[SP]);
        let (ss, mut sp) = if ist != 0 {
            let sp = self.sys_read(self.tr.base + 0x1C + 8 * ist, 8)?;
            (
                Segment::new(new_cpl as u16, 0, 0, (new_cpl as u16) << 5),
                sp,
            )
        } else if inner {
            self.stack_for(new_cpl)?
        } else {
            (old_ss, old_sp)
        };
        if self.long() {
            sp &= !15;
        }
        let mut frame = Frame::new(ss, sp, n, new_cpl == 3);
        if from_v86 {
            for seg in [GS, FS, DS, ES] {
                let v = self.segs[seg].selector;
                frame.push(self, v as u64)?;
            }
        }
        if inner || self.long() {
            frame.push(self, old_ss.selector as u64)?;
            frame.push(self, old_sp)?;
        }
        let mut flags = self.flags;
        if code.is_some() || !soft {
            // Faults restart: hardware sets RF for them in the image.
            flags &= !RF;
        }
        frame.push(self, flags as u64)?;
        frame.push(self, self.segs[CS].selector as u64)?;
        frame.push(self, self.rip)?;
        if let Some(code) = code {
            frame.push(self, code as u64)?;
        }
        // Everything is written: switch.
        self.mark_accessed(sel, d)?;
        if from_v86 {
            for seg in [GS, FS, DS, ES] {
                self.segs[seg] = Segment::new(0, 0, 0, 0);
            }
        }
        self.flags &= !(TF | NT | RF | VM);
        if kind & 1 == 0 {
            self.flags &= !IF;
        }
        if inner || ist != 0 {
            self.segs[SS] = ss;
        }
        self.regs[SP] = if frame.mask == 0xFFFF {
            old_sp & !0xFFFF & if inner { 0 } else { u64::MAX } | frame.sp & 0xFFFF
        } else {
            frame.sp
        };
        self.set_code(cs, new_cpl);
        self.rip = to;
        Ok(())
    }

    /// Leaves the task that runs for the one of the task state segment
    /// `sel`: a nested one, for an interrupt, or the one that was
    /// interrupted. Only between 32-bit tasks.
    fn switch_task(&mut self, sel: u16, nested: bool) -> R<()> {
        const AVAILABLE: u16 = 0x9;
        const BUSY: u16 = 0xB;
        // Where the state is, after the stacks of the inner levels.
        const CR3: u64 = 0x1C;
        const EIP: u64 = 0x20;
        const EFLAGS: u64 = 0x24;
        const REGS: u64 = 0x28;
        const SEGS: u64 = 0x48;
        const LDT: u64 = 0x60;
        const SIZE: u32 = 0x67;

        let bad = |vector| Err(fault(vector, sel as u32 & 0xFFFC));
        let wrong = if nested { 13 } else { 10 };
        if sel & 0xFFFC == 0 || sel & 4 != 0 {
            return bad(wrong);
        }
        let d = self.descriptor(sel, wrong)?;
        let mut to = Self::parse(sel, d);
        if to.attr & 0x1F != if nested { AVAILABLE } else { BUSY } {
            return bad(wrong);
        }
        if to.attr & PRESENT == 0 {
            return bad(11);
        }
        if to.limit < SIZE || self.tr.limit < SIZE || self.tr.attr & 8 == 0 {
            return bad(10);
        }

        // What was running goes in its segment.
        let old = self.tr;
        let flags = self.flags & !RF & if nested { u32::MAX } else { !NT };
        self.sys_write(old.base + EIP, 4, self.rip)?;
        self.sys_write(old.base + EFLAGS, 4, flags as u64)?;
        for i in 0..8 {
            self.sys_write(old.base + REGS + 4 * i, 4, self.regs[i as usize])?;
        }
        for i in 0..6 {
            let selector = self.segs[i as usize].selector as u64;
            self.sys_write(old.base + SEGS + 4 * i, 2, selector)?;
        }
        // All of the new one, before anything changes.
        let base = to.base;
        let cr3 = self.sys_read(base + CR3, 4)?;
        let rip = self.sys_read(base + EIP, 4)?;
        let mut flags = self.sys_read(base + EFLAGS, 4)? as u32;
        let ldt = self.sys_read(base + LDT, 2)? as u16;
        let mut regs = [0; 8];
        for (i, reg) in regs.iter_mut().enumerate() {
            *reg = self.sys_read(base + REGS + 4 * i as u64, 4)?;
        }
        let mut segs = [0; 6];
        for (i, seg) in segs.iter_mut().enumerate() {
            *seg = self.sys_read(base + SEGS + 4 * i as u64, 2)? as u16;
        }
        // The one that is left stays busy if it will be returned to.
        if nested {
            self.sys_write(base, 2, old.selector as u64)?;
            let at = self.descriptor_at(sel, wrong)?;
            self.sys_write(at + 5, 1, d >> 40 & 0xFF | 2)?;
            flags |= NT;
        } else {
            let at = self.descriptor_at(old.selector, 10)?;
            let kind = self.sys_read(at + 5, 1)?;
            self.sys_write(at + 5, 1, kind & !2)?;
        }

        to.attr |= 2;
        self.tr = to;
        self.cr0 |= CR0_TS;
        if self.cr0 & CR0_PG != 0 && cr3 != self.cr3 {
            self.write_cr(3, cr3)?;
        }
        self.regs[..8].copy_from_slice(&regs);
        self.rip = rip;
        self.flags = flags & (STATUS | TF | IF | DF | IOPL | NT | VM | AC | ID) | 2;
        self.poll = true;
        // From here on, errors are of the new task.
        self.ldt = Segment::default();
        if ldt & 0xFFFC != 0 {
            let d = self.descriptor(ldt, 10)?;
            let s = Self::parse(ldt, d);
            if s.attr & 0x1F != 2 || s.attr & PRESENT == 0 {
                return Err(fault(10, ldt as u32 & 0xFFFC));
            }
            self.ldt = s;
        }
        if self.v86() {
            self.cpl = 3;
            for (i, v) in segs.into_iter().enumerate() {
                self.real_segment(i, v);
            }
            self.update_code_mode();
            return Ok(());
        }
        let cs = segs[CS];
        let d = self.descriptor(cs, 10)?;
        let code = Self::parse(cs, d);
        if code.attr & CODE != CODE || code.attr & PRESENT == 0 {
            return Err(fault(10, cs as u32 & 0xFFFC));
        }
        self.set_code(code, (cs & 3) as u8);
        for i in [SS, ES, DS, FS, GS] {
            self.load_segment(i, segs[i])?;
        }
        // Not after a move to SS: that is for programs.
        self.shadow = false;
        Ok(())
    }

    pub(super) fn iret(&mut self) -> R<()> {
        let n = self.osz;
        self.poll = true;
        self.in_nmi = false;
        if !self.protected() || self.v86() {
            if self.v86() && self.iopl() < 3 {
                return Err(fault(13, 0));
            }
            let rip = self.pop(n)?;
            let sel = self.pop(n)? as u16;
            let flags = self.pop(n)? as u32;
            self.real_segment(CS, sel);
            self.rip = rip;
            self.update_code_mode();
            self.load_flags(flags, n);
            return Ok(());
        }
        if self.flags & NT != 0 && !self.long() {
            let back = self.sys_read(self.tr.base, 2)? as u16;
            return self.switch_task(back, false);
        }
        let rip = self.pop(n)?;
        let sel = self.pop(n)? as u16;
        let flags = self.pop(n)? as u32;
        if flags & VM != 0 && self.cpl == 0 && n == 4 && !self.long() {
            let sp = self.pop(4)?;
            let mut s = [0u16; 5];
            for x in &mut s {
                *x = self.pop(4)? as u16;
            }
            self.flags = flags & (STATUS | TF | IF | DF | IOPL | NT | VM | AC | ID) | 2;
            self.cpl = 3;
            for (seg, v) in [
                (SS, s[0]),
                (ES, s[1]),
                (DS, s[2]),
                (FS, s[3]),
                (GS, s[4]),
                (CS, sel),
            ] {
                self.real_segment(seg, v);
            }
            self.regs[SP] = sp;
            self.rip = rip & 0xFFFF;
            self.update_code_mode();
            return Ok(());
        }
        let cs = self.return_code(sel)?;
        let rpl = (sel & 3) as u8;
        if rpl > self.cpl || self.code64 {
            let sp = self.pop(n)?;
            let ss = self.pop(n)? as u16;
            let ss = self.return_stack(ss, rpl, &cs)?;
            self.load_flags(flags, n);
            let outer = rpl > self.cpl;
            self.set_code(cs, rpl);
            self.segs[SS] = ss;
            self.regs[SP] = sp;
            if outer {
                self.drop_segments();
            }
        } else {
            self.load_flags(flags, n);
            self.set_code(cs, rpl);
        }
        self.rip = rip;
        Ok(())
    }

    /// Whether the program may use an I/O port.
    pub(super) fn check_port(&mut self, port: u16, n: u32) -> R<()> {
        if !self.protected() || self.cpl <= self.iopl() && !self.v86() {
            return Ok(());
        }
        // The permission bitmap of a 32 or 64-bit task state segment.
        if self.tr.attr & 0x80 != 0 && self.tr.attr & 8 != 0 && self.tr.limit >= 103 {
            let map = self.sys_read(self.tr.base + 102, 2)?;
            let at = map + port as u64 / 8;
            if at < self.tr.limit as u64 {
                let bits = self.sys_read(self.tr.base + at, 2)?;
                if bits >> (port & 7) & ((1 << n) - 1) == 0 {
                    return Ok(());
                }
            }
        }
        Err(fault(13, 0))
    }

    // ---- system calls --------------------------------------------------------

    fn flat(sel: u16, attr: u16) -> Segment {
        Segment::new(sel, 0, u32::MAX, attr)
    }

    pub(super) fn syscall(&mut self) -> R<()> {
        if !self.code64 || self.efer & EFER_SCE == 0 {
            return Err(undefined());
        }
        self.regs[CX] = self.rip;
        self.regs[11] = (self.flags & !RF) as u64;
        self.flags = self.flags & !(self.msr.sfmask as u32 | RF) | 2;
        let sel = (self.msr.star >> 32) as u16 & 0xFFFC;
        self.set_code(Self::flat(sel, 0xA09B), 0);
        self.segs[SS] = Self::flat(sel + 8, 0xC093);
        self.rip = self.msr.lstar;
        Ok(())
    }

    pub(super) fn sysret(&mut self) -> R<()> {
        if !self.code64 || self.efer & EFER_SCE == 0 {
            return Err(undefined());
        }
        self.kernel_only()?;
        let wide = self.osz == 8;
        if wide && !canonical(self.regs[CX]) {
            return Err(fault(13, 0));
        }
        let sel = (self.msr.star >> 48) as u16;
        self.rip = if wide {
            self.regs[CX]
        } else {
            self.regs[CX] & 0xFFFF_FFFF
        };
        self.load_flags(self.regs[11] as u32, 8);
        let (cs, attr) = if wide {
            (sel + 16, 0xA0FB)
        } else {
            (sel, 0xC0FB)
        };
        self.set_code(Self::flat(cs | 3, attr), 3);
        self.segs[SS] = Self::flat((sel + 8) | 3, 0xC0F3);
        self.poll = true;
        Ok(())
    }

    pub(super) fn sysenter(&mut self) -> R<()> {
        let [cs, sp, ip] = self.msr.sysenter;
        if !self.protected() || cs & 0xFFFC == 0 {
            return Err(fault(13, 0));
        }
        let sel = cs as u16 & 0xFFFC;
        self.flags &= !(VM | IF | RF);
        let long = self.long();
        self.set_code(Self::flat(sel, if long { 0xA09B } else { 0xC09B }), 0);
        self.segs[SS] = Self::flat(sel + 8, 0xC093);
        self.rip = if long { ip } else { ip & 0xFFFF_FFFF };
        self.regs[SP] = if long { sp } else { sp & 0xFFFF_FFFF };
        Ok(())
    }

    pub(super) fn sysexit(&mut self) -> R<()> {
        let cs = self.msr.sysenter[0] as u16 & 0xFFFC;
        if !self.protected() || cs == 0 {
            return Err(fault(13, 0));
        }
        self.kernel_only()?;
        let (rip, sp) = (self.regs[DX], self.regs[CX]);
        let wide = self.osz == 8;
        let (cs, attr) = if wide {
            (cs + 32, 0xA0FB)
        } else {
            (cs + 16, 0xC0FB)
        };
        self.set_code(Self::flat(cs | 3, attr), 3);
        self.segs[SS] = Self::flat((cs + 8) | 3, 0xC0F3);
        let m = if wide { u64::MAX } else { 0xFFFF_FFFF };
        self.rip = rip & m;
        self.regs[SP] = sp & m;
        Ok(())
    }

    // ---- 0F 00 and 0F 01 -------------------------------------------------------

    /// SLDT STR LLDT LTR VERR VERW.
    pub(super) fn group6(&mut self) -> R<()> {
        if !self.protected() || self.v86() {
            return Err(undefined());
        }
        let (sub, rm) = self.modrm(0)?;
        let store = if matches!(rm, Operand::Reg(_)) {
            self.osz
        } else {
            2
        };
        match sub & 7 {
            0 => self.set(rm, store, self.ldt.selector as u64),
            1 => self.set(rm, store, self.tr.selector as u64),
            s @ (2 | 3) => {
                self.kernel_only()?;
                let sel = self.get(rm, 2)? as u16;
                let err = sel as u32 & 0xFFFC;
                if err == 0 {
                    if s == 3 {
                        return Err(fault(13, 0));
                    }
                    self.ldt = Segment::default();
                    return Ok(());
                }
                if sel & 4 != 0 {
                    return Err(fault(13, err));
                }
                let d = self.descriptor(sel, 13)?;
                let mut seg = Self::parse(sel, d);
                let kind = seg.attr & 0x1F;
                let ok = if s == 2 {
                    kind == 2
                } else {
                    matches!(kind, 1 | 9)
                };
                if !ok {
                    return Err(fault(13, err));
                }
                if seg.attr & PRESENT == 0 {
                    return Err(fault(11, err));
                }
                let at = self.descriptor_at(sel, 13)?;
                if self.long() {
                    seg.base |= self.sys_read(at + 8, 4)? << 32;
                }
                if s == 2 {
                    self.ldt = seg;
                } else {
                    // The task is busy now.
                    self.sys_write(at + 5, 1, d >> 40 & 0xFF | 2)?;
                    seg.attr |= 2;
                    self.tr = seg;
                }
                Ok(())
            }
            s @ (4 | 5) => {
                let sel = self.get(rm, 2)? as u16;
                let ok = match self.inspect(sel)? {
                    Some(d) => {
                        let a = Self::parse(sel, d).attr;
                        let code = a & 8 != 0;
                        a & 0x10 != 0
                            && self.visible(sel, a)
                            && if s == 4 {
                                !code || a & 2 != 0
                            } else {
                                !code && a & 2 != 0
                            }
                    }
                    None => false,
                };
                self.set_flag(ZF, ok);
                Ok(())
            }
            _ => Err(undefined()),
        }
    }

    /// The descriptor of `sel` for LAR, LSL, VERR and VERW, or None.
    fn inspect(&mut self, sel: u16) -> R<Option<u64>> {
        if sel & 0xFFFC == 0 || self.descriptor_at(sel, 13).is_err() {
            return Ok(None);
        }
        self.descriptor(sel, 13).map(Some)
    }

    fn visible(&self, sel: u16, attr: u16) -> bool {
        let dpl = (attr >> 5 & 3) as u8;
        attr & 0x1C == 0x1C || dpl >= self.cpl && dpl >= (sel & 3) as u8
    }

    /// LAR (0F 02) and LSL (0F 03).
    pub(super) fn inspect_segment(&mut self, limit: bool) -> R<()> {
        if !self.protected() || self.v86() {
            return Err(undefined());
        }
        let (reg, rm) = self.modrm(0)?;
        let sel = self.get(rm, 2)? as u16;
        let found = self.inspect(sel)?.filter(|&d| {
            let s = Self::parse(sel, d);
            let system = s.attr & 0x10 == 0;
            let kind_ok = !system
                || match s.attr & 0xF {
                    2 | 9 | 0xB => true,
                    1 | 3 => !self.long(),
                    4 | 5 => !limit && !self.long(),
                    0xC => !limit,
                    _ => false,
                };
            kind_ok && self.visible(sel, s.attr)
        });
        self.set_flag(ZF, found.is_some());
        if let Some(d) = found {
            let v = if limit {
                Self::parse(sel, d).limit as u64
            } else {
                d >> 32 & 0xFF_FF00
            };
            self.set_reg(reg, self.osz, v);
        }
        Ok(())
    }

    /// SGDT SIDT LGDT LIDT SMSW LMSW INVLPG SWAPGS RDTSCP and others.
    pub(super) fn group7(&mut self) -> R<()> {
        let at = self.rip;
        let b = self.fetch(1)? as u8;
        match b {
            0xF8 if self.code64 => {
                self.kernel_only()?;
                std::mem::swap(&mut self.segs[GS].base, &mut self.msr.kernel_gs);
                return Ok(());
            }
            0xF9 => {
                self.rdtsc()?;
                self.regs[CX] = self.msr.tsc_aux & 0xFFFF_FFFF;
                return Ok(());
            }
            _ => self.rip = at,
        }
        let (sub, rm) = self.modrm(0)?;
        let wide = if self.code64 { 8 } else { 4 };
        match sub & 7 {
            s @ (0 | 1) => {
                let (seg, off) = Self::mem_only(rm)?;
                let (base, limit) = if s == 0 { self.gdt } else { self.idt };
                self.st(seg, off, 2, limit as u64)?;
                self.st(seg, off.wrapping_add(2), wide, base)
            }
            s @ (2 | 3) => {
                let (seg, off) = Self::mem_only(rm)?;
                self.kernel_only()?;
                let limit = self.ld(seg, off, 2)? as u16;
                let mut base = self.ld(seg, off.wrapping_add(2), wide)?;
                if self.osz == 2 && !self.code64 {
                    base &= 0xFF_FFFF;
                }
                if s == 2 {
                    self.gdt = (base, limit);
                } else {
                    self.idt = (base, limit);
                }
                Ok(())
            }
            4 => {
                let n = if matches!(rm, Operand::Reg(_)) {
                    self.osz
                } else {
                    2
                };
                self.set(rm, n, self.cr0)
            }
            6 => {
                self.kernel_only()?;
                let v = self.get(rm, 2)?;
                // Cannot leave protected mode.
                self.set_cr0(self.cr0 & !0xE | v & 0xF)
            }
            7 => {
                let (seg, off) = Self::mem_only(rm)?;
                self.kernel_only()?;
                let base = if self.code64 && seg < FS {
                    0
                } else {
                    self.segs[seg].base
                };
                let la = base.wrapping_add(off);
                self.flush_page(if self.long() { la } else { la as u32 as u64 });
                Ok(())
            }
            _ => Err(undefined()),
        }
    }

    pub(super) fn rdtsc(&mut self) -> R<()> {
        if self.cr4 & CR4_TSD != 0 && self.cpl != 0 {
            return Err(fault(13, 0));
        }
        let t = self.tsc();
        self.regs[AX] = t & 0xFFFF_FFFF;
        self.regs[DX] = t >> 32;
        Ok(())
    }

    // ---- MSRs and CPUID ----------------------------------------------------------

    pub(super) fn rdmsr(&mut self) -> R<()> {
        self.kernel_only()?;
        let msr = self.regs[CX] as u32;
        let v = match msr {
            0x10 => self.tsc(),
            0x1B => self.lapic.base_msr(),
            0x174..=0x176 => self.msr.sysenter[msr as usize - 0x174],
            // MTRR: none, and write-back as the default.
            0xFE => 0,
            0x2FF => self.msr.others.get(&msr).copied().unwrap_or(0xC06),
            0x277 => self
                .msr
                .others
                .get(&msr)
                .copied()
                .unwrap_or(0x0007_0406_0007_0406),
            // Microcode revision and platform: as other hypervisors.
            0x8B => 0x1_0000_0000,
            0x3A => 1,
            // Machine checks: ten banks, that never report anything.
            0x179 => 0x10A,
            // Not subject to Meltdown, L1TF, SSB, MDS, TAA (bits 0, 3, 4, 5,
            // 8) nor to code of two page sizes (6): translated code never
            // sees pages that the TLB of its privilege level lacks.
            0x10A => 0x179,
            0x1A0 => 1,
            0xC000_0080 => self.efer,
            0xC000_0081 => self.msr.star,
            0xC000_0082 => self.msr.lstar,
            0xC000_0083 => self.msr.cstar,
            0xC000_0084 => self.msr.sfmask,
            0xC000_0100 => self.segs[FS].base,
            0xC000_0101 => self.segs[GS].base,
            0xC000_0102 => self.msr.kernel_gs,
            0xC000_0103 => self.msr.tsc_aux,
            // Unknown ones read as zero, as in the other backends.
            _ => {
                log::debug!("RDMSR {msr:#x} at {:#x}", self.start_rip);
                self.msr.others.get(&msr).copied().unwrap_or(0)
            }
        };
        self.regs[AX] = v & 0xFFFF_FFFF;
        self.regs[DX] = v >> 32;
        Ok(())
    }

    pub(super) fn wrmsr(&mut self) -> R<()> {
        self.kernel_only()?;
        let msr = self.regs[CX] as u32;
        let v = self.regs[AX] & 0xFFFF_FFFF | self.regs[DX] << 32;
        let address = matches!(
            msr,
            0x175 | 0x176 | 0xC000_0082 | 0xC000_0083 | 0xC000_0100..=0xC000_0102
        );
        if address && !canonical(v) {
            return Err(fault(13, 0));
        }
        match msr {
            0x10 => self.set_tsc(v),
            0x1B => {
                self.lapic.set_base_msr(v);
                self.poll = true;
            }
            0x174..=0x176 => self.msr.sysenter[msr as usize - 0x174] = v,
            0xC000_0080 => {
                let known = EFER_SCE | EFER_LME | EFER_LMA | EFER_NXE;
                if v & !known != 0 || (v ^ self.efer) & EFER_LME != 0 && self.cr0 & CR0_PG != 0 {
                    return Err(fault(13, 0));
                }
                self.efer = v & !EFER_LMA | self.efer & EFER_LMA;
                self.flush_tlb();
            }
            0xC000_0081 => self.msr.star = v,
            0xC000_0082 => self.msr.lstar = v,
            0xC000_0083 => self.msr.cstar = v,
            0xC000_0084 => self.msr.sfmask = v,
            0xC000_0100 => self.segs[FS].base = v,
            0xC000_0101 => self.segs[GS].base = v,
            0xC000_0102 => self.msr.kernel_gs = v,
            0xC000_0103 => self.msr.tsc_aux = v,
            _ => {
                log::debug!("WRMSR {msr:#x} = {v:#x} at {:#x}", self.start_rip);
                self.msr.others.insert(msr, v);
            }
        }
        Ok(())
    }

    pub(super) fn cpuid(&mut self) {
        let leaf = self.regs[AX] as u32;
        let sub = self.regs[CX] as u32;
        let text = |s: &[u8]| {
            let mut r = [0u32; 4];
            for (r, c) in r.iter_mut().zip(s.chunks(4)) {
                let mut b = [0; 4];
                b[..c.len()].copy_from_slice(c);
                *r = u32::from_le_bytes(b);
            }
            r
        };
        const NAME: &[u8; 48] = b"CardBox virtual x86-64 processor\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
        // Family 6, model 44: a processor with SSE4.2 and without AVX.
        const SIGNATURE: u32 = 0x0002_06C1;
        // FPU VME DE PSE TSC MSR PAE MCE CX8 APIC SEP PGE MCA CMOV PAT
        // PSE36 CLFSH MMX FXSR SSE SSE2, without VME. 64-bit Windows wants
        // MCA (stop 0x5D without).
        const EDX: u32 = 0x078B_FBFD;
        // SSE3 SSSE3 CX16 SSE4.1 SSE4.2 POPCNT, under a hypervisor.
        const ECX: u32 = 1 | 1 << 9 | 1 << 13 | 1 << 19 | 1 << 20 | 1 << 23 | 1 << 31;
        // In leaf 4: the cores, and who shares the last cache.
        let ids = (self.count as u32).next_power_of_two() - 1;
        let (cores, shared) = (ids << 26, ids << 14);
        let [a, b, c, d] = match leaf {
            0 => [0xB, 0x756E_6547, 0x6C65_746E, 0x4965_6E69],
            1 => {
                let apic = if self.lapic.page().is_some() {
                    EDX
                } else {
                    EDX & !(1 << 9)
                };
                let id = (self.lapic.id() as u32) << 24;
                let several = if self.count > 1 { 1 << 28 } else { 0 };
                [
                    SIGNATURE,
                    id | (self.count as u32) << 16 | 0x0800,
                    ECX,
                    apic | several,
                ]
            }
            // One answer is enough (the lowest byte: Windows counts it down);
            // TLBs, and the caches are in leaf 4.
            2 => [0x7603_6301, 0x00F0_B5FF, 0, 0x00C3_0000],
            4 => match sub {
                // 32 KiB data and code, 256 KiB, 4 MiB.
                0 => [cores | 0x121, 7 << 22 | 63, 63, 0],
                1 => [cores | 0x122, 7 << 22 | 63, 63, 0],
                2 => [cores | 0x143, 7 << 22 | 63, 511, 0],
                3 => [cores | shared | 0x163, 15 << 22 | 63, 4095, 0],
                _ => [0; 4],
            },
            6 => [1 << 2, 0, 0, 0],
            // The register that lists the weaknesses it does not have.
            7 if sub == 0 => [0, 0, 0, 1 << 29],
            // One thread in each core, all cores in one package.
            0xB => {
                let id = self.lapic.id() as u32;
                let bits = (self.count as u32).next_power_of_two().trailing_zeros();
                match sub {
                    0 => [0, 1, 0x100, id],
                    1 => [bits, self.count as u32, 0x201, id],
                    n => [0, 0, n & 0xFF, id],
                }
            }
            0x8000_0000 => [0x8000_0008, 0, 0, 0],
            // LAHF; SYSCALL NX RDTSCP LM.
            0x8000_0001 => [SIGNATURE, 0, 1, 1 << 11 | 1 << 20 | 1 << 27 | 1 << 29],
            0x8000_0002..=0x8000_0004 => {
                let i = (leaf - 0x8000_0002) as usize * 16;
                text(&NAME[i..i + 16])
            }
            0x8000_0006 => [0, 0, 256 << 16 | 6 << 12 | 1 << 8 | 64, 0],
            0x8000_0007 => [0, 0, 0, 1 << 8],
            0x8000_0008 => [48 << 8 | 40, 0, 0, 0],
            _ => [0; 4],
        };
        self.regs[AX] = a as u64;
        self.regs[BX] = b as u64;
        self.regs[CX] = c as u64;
        self.regs[DX] = d as u64;
    }
}

/// Pushes on a stack that is not the current one yet.
struct Frame {
    base: u64,
    sp: u64,
    mask: u64,
    n: u32,
    user: bool,
}

impl Frame {
    fn new(ss: Segment, sp: u64, n: u32, user: bool) -> Self {
        let mask = if n == 8 {
            u64::MAX
        } else if ss.attr & BIG != 0 {
            0xFFFF_FFFF
        } else {
            0xFFFF
        };
        Frame {
            base: if n == 8 { 0 } else { ss.base },
            sp: sp & mask,
            mask,
            n,
            user,
        }
    }

    fn push(&mut self, cpu: &mut Interpreter, v: u64) -> R<()> {
        self.sp = self.sp.wrapping_sub(self.n as u64) & self.mask;
        let mut la = self.base.wrapping_add(self.sp);
        if self.n != 8 {
            la &= 0xFFFF_FFFF;
        } else if !canonical(la) {
            return Err(fault(12, 0));
        }
        cpu.write_as(la, self.n, v, self.user)
    }
}
