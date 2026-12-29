//! SSE instructions on whole numbers, moves and shuffles. The XMM
//! registers stay in memory; each instruction loads what it needs in the
//! vector registers 0-3.

use super::asm::*;
use super::translate::*;
use super::*;

const XMM: usize = offset_of!(Interpreter, xmm);

/// Vector instructions with three registers of 16 bytes.
const ADD: u32 = 0x4E20_8400;
const SUB: u32 = 0x6E20_8400;
const AND: u32 = 0x4E20_1C00;
const BIC: u32 = 0x4E60_1C00;
const ORR: u32 = 0x4EA0_1C00;
const EOR: u32 = 0x6E20_1C00;
const CMEQ: u32 = 0x6E20_8C00;
const CMGT: u32 = 0x4E20_3400;
const SQADD: u32 = 0x4E20_0C00;
const UQADD: u32 = 0x6E20_0C00;
const SQSUB: u32 = 0x4E20_2C00;
const UQSUB: u32 = 0x6E20_2C00;
const UMIN: u32 = 0x6E20_6C00;
const UMAX: u32 = 0x6E20_6400;
const SMIN: u32 = 0x4E20_6C00;
const SMAX: u32 = 0x4E20_6400;
const MUL: u32 = 0x4E20_9C00;
const URHADD: u32 = 0x6E20_1400;
const ZIP1: u32 = 0x4E00_3800;
const ZIP2: u32 = 0x4E00_7800;
const UZP1: u32 = 0x4E00_1800;
const UZP2: u32 = 0x4E00_5800;
const ADDP: u32 = 0x4E20_BC00;
const USHL: u32 = 0x6E20_4400;
const SSHL: u32 = 0x4E20_4400;
/// Takes from the second register where the first (the result) has ones.
const BSL: u32 = 0x6E60_1C00;
/// For the instructions that widen: the upper half.
const HIGH: u32 = 0x4000_0000;
/// Bytes of one register, or of two, chosen by the last one.
const TBL: u32 = 0x4E00_0000;
const TBL2: u32 = 0x4E00_2000;

impl Block<'_> {
    fn vvv(&mut self, op: u32, d: u32, n: u32, m: u32) {
        self.a.put(op | m << 16 | n << 5 | d);
    }

    fn load_xmm(&mut self, v: u32, r: usize) {
        self.a
            .put(0x3DC0_0000 | ((XMM / 16 + r) as u32) << 10 | CPU << 5 | v);
    }

    fn store_xmm(&mut self, v: u32, r: usize) {
        self.a
            .put(0x3D80_0000 | ((XMM / 16 + r) as u32) << 10 | CPU << 5 | v);
    }

    /// `n` bytes at the address prepared by `lookup`; the rest is cleared.
    fn load_v(&mut self, v: u32, n: u32) {
        if several() {
            if n == 16 {
                self.a.add(true, 3, 0, 3);
                self.a.put(0x3DC0_0000 | 3 << 5 | v); // ldr q, [x3]
                self.a.put(DMB_LOAD);
            } else {
                self.load(n.trailing_zeros(), 4);
                self.a
                    .put(if n == 8 { 0x9E67_0000 } else { 0x1E27_0000 } | 4 << 5 | v);
            }
            return;
        }
        let op = match n {
            16 => 0x3CE0_6800,
            8 => 0xFC60_6800,
            _ => 0xBC60_6800,
        };
        self.a.put(op | 3 << 16 | v);
    }

    fn store_v(&mut self, v: u32, n: u32) {
        if several() {
            if n == 16 {
                self.a.add(true, 3, 0, 3);
                self.a.put(DMB_STORE);
                self.a.put(0x3D80_0000 | 3 << 5 | v); // str q, [x3]
            } else {
                self.a
                    .put(if n == 8 { 0x9E66_0000 } else { 0x1E26_0000 } | v << 5 | 4);
                self.store(n.trailing_zeros(), 4);
            }
            return;
        }
        let op = match n {
            16 => 0x3CA0_6800,
            8 => 0xFC20_6800,
            _ => 0xBC20_6800,
        };
        self.a.put(op | 3 << 16 | v);
    }

    /// `v` = the low `n` bytes of itself (4 or 8), the rest clear.
    fn low_part(&mut self, d: u32, v: u32, n: u32) {
        let op = if n == 8 { 0x1E60_4000 } else { 0x1E20_4000 };
        self.a.put(op | v << 5 | d);
    }

    fn memory(&mut self, m: &Address, n: u32, write: bool, aligned: bool) -> T<()> {
        self.linear(m)?;
        if aligned {
            self.a.ubfx(false, 1, 0, 0, 4);
            let h = self.a.cbnz(false, 1);
            self.slow.push(h);
        }
        self.lookup(n, write);
        Ok(())
    }

    /// The 16-byte operand in vector register `v`.
    fn operand(&mut self, rm: Rm, v: u32, aligned: bool) -> T<()> {
        match rm {
            Rm::Reg(r) => self.load_xmm(v, r),
            Rm::Mem(m) => {
                self.memory(&m, 16, false, aligned)?;
                self.load_v(v, 16);
            }
        }
        Ok(())
    }

    /// Puts a constant in vector register `v`.
    fn constant(&mut self, v: u32, c: u128) {
        self.a.mov_imm(1, c as u64);
        self.a.put(0x9E67_0000 | 1 << 5 | v); // fmov d, x
        self.a.mov_imm(1, (c >> 64) as u64);
        self.a.put(0x4E18_1C00 | 1 << 5 | v); // mov v.d[1], x
    }

    /// xmm = op(xmm, r/m), for the instructions that are one of ARM.
    fn simple(&mut self, op: u32, swapped: bool) -> T<()> {
        let (reg, rm) = self.modrm(0)?;
        self.operand(rm, 1, true)?;
        self.load_xmm(0, reg);
        if swapped {
            self.vvv(op, 0, 1, 0);
        } else {
            self.vvv(op, 0, 0, 1);
        }
        self.store_xmm(0, reg);
        Ok(())
    }

    fn move_in(&mut self, n: u32, aligned: bool) -> T<()> {
        let (reg, rm) = self.modrm(0)?;
        match rm {
            Rm::Reg(r) => {
                self.load_xmm(0, r);
                if n < 16 {
                    // Only the low part changes.
                    self.load_xmm(1, reg);
                    let ins = if n == 8 { 0x6E08_0400 } else { 0x6E04_0400 };
                    self.a.put(ins | 1); // mov v1[0], v0[0]
                    self.store_xmm(1, reg);
                    return Ok(());
                }
            }
            Rm::Mem(m) => {
                self.memory(&m, n, false, aligned)?;
                self.load_v(0, n);
            }
        }
        self.store_xmm(0, reg);
        Ok(())
    }

    fn move_out(&mut self, n: u32, aligned: bool) -> T<()> {
        let (reg, rm) = self.modrm(0)?;
        match rm {
            Rm::Reg(r) => {
                self.load_xmm(0, reg);
                if n < 16 {
                    self.load_xmm(1, r);
                    let ins = if n == 8 { 0x6E08_0400 } else { 0x6E04_0400 };
                    self.a.put(ins | 1);
                    self.store_xmm(1, r);
                } else {
                    self.store_xmm(0, r);
                }
            }
            Rm::Mem(m) => {
                self.memory(&m, n, true, aligned)?;
                self.load_xmm(0, reg);
                self.store_v(0, n);
            }
        }
        Ok(())
    }

    /// One half of a register from or to memory (MOVLPS MOVHPS), or
    /// between registers (MOVHLPS MOVLHPS).
    fn half(&mut self, op: u8) -> T<()> {
        let high = op & 4 != 0;
        let (reg, rm) = self.modrm(0)?;
        match rm {
            Rm::Reg(r) => {
                if op & 1 != 0 || self.op16 {
                    return Err(Unknown);
                }
                self.load_xmm(0, r);
                self.load_xmm(1, reg);
                // mov v1.d[high], v0.d[!high]
                self.a.put(if high { 0x6E18_0401 } else { 0x6E08_4401 });
                self.store_xmm(1, reg);
            }
            Rm::Mem(m) => {
                self.memory(&m, 8, op & 1 != 0, false)?;
                let at = XMM + 16 * reg + 8 * high as usize;
                if op & 1 == 0 {
                    self.load(3, 1);
                    self.a.str(3, 1, CPU, at);
                } else {
                    self.a.ldr(3, 1, CPU, at);
                    self.store(3, 1);
                }
            }
        }
        Ok(())
    }

    fn shift_all(&mut self, op: u8) -> T<()> {
        let (sub, rm) = self.modrm(1)?;
        let count = self.imm(1)? as u8 as u32;
        let Rm::Reg(r) = rm else {
            return Err(Unknown);
        };
        let bits = 16 << (op - 0x71);
        self.load_xmm(0, r);
        let zero = |b: &mut Self| b.vvv(EOR, 0, 0, 0);
        match sub & 7 {
            2 if count >= bits => zero(self),
            6 if count >= bits => zero(self),
            2 | 4 | 6 if count == 0 => {}
            2 => self.a.put(0x6F00_0400 | (2 * bits - count) << 16),
            4 if bits < 64 => self.a.put(0x4F00_0400 | (2 * bits - count.min(bits)) << 16),
            6 => self.a.put(0x4F00_5400 | (bits + count) << 16),
            3 | 7 if bits == 64 => {
                self.vvv(EOR, 1, 1, 1);
                let ext = 0x6E00_0000;
                match count {
                    0 => {}
                    16.. => zero(self),
                    _ if sub & 7 == 3 => self.a.put(ext | 1 << 16 | count << 11),
                    _ => self.a.put(ext | (16 - count) << 11 | 1 << 5),
                }
            }
            _ => return Err(Unknown),
        }
        self.store_xmm(0, r);
        Ok(())
    }

    /// Shuffles by a constant: `order` tells for each byte of the result
    /// which one to take, those from 16 being of the destination.
    fn shuffle(&mut self, order: impl Fn(u32, usize) -> usize, aligned: bool) -> T<()> {
        let (reg, rm) = self.modrm(1)?;
        let imm = self.imm(1)? as u8 as u32;
        self.operand(rm, 0, aligned)?;
        let bytes: [u8; 16] = std::array::from_fn(|i| order(imm, i) as u8);
        let two = bytes.iter().any(|&b| b > 15);
        if two {
            self.load_xmm(1, reg);
        }
        self.constant(2, u128::from_le_bytes(bytes));
        self.vvv(if two { TBL2 } else { TBL }, 0, 0, 2);
        self.store_xmm(0, reg);
        Ok(())
    }

    pub(super) fn vector(&mut self, op: u8) -> T<()> {
        if !self.sse {
            return Err(Unknown);
        }
        // 0: none, 1: 66, 2: F3, 3: F2.
        let p = match (self.rep, self.op16) {
            (0xF3, _) => 2,
            (0xF2, _) => 3,
            (_, true) => 1,
            _ => 0,
        };
        let size = |s: u8| (s as u32) << 22;
        match (p, op) {
            (0 | 1, 0x10) => self.move_in(16, false),
            (0 | 1, 0x11) => self.move_out(16, false),
            (0 | 1, 0x28) | (1, 0x6F) => self.move_in(16, true),
            (0 | 1, 0x29 | 0x2B) | (1, 0x7F | 0xE7) => self.move_out(16, true),
            (2, 0x6F) => self.move_in(16, false),
            (2, 0x7F) => self.move_out(16, false),
            (2, 0x10) => self.move_in(4, false),
            (2, 0x11) => self.move_out(4, false),
            (3, 0x10) => self.move_in(8, false),
            (3, 0x11) => self.move_out(8, false),
            (0 | 1, 0x12 | 0x13 | 0x16 | 0x17) => self.half(op),
            (0 | 1, 0x54) | (1, 0xDB) => self.simple(AND, false),
            (0 | 1, 0x55) | (1, 0xDF) => self.simple(BIC, true),
            (0 | 1, 0x56) | (1, 0xEB) => self.simple(ORR, false),
            (0 | 1, 0x57) | (1, 0xEF) => self.simple(EOR, false),
            (1, 0x60..=0x62) => self.simple(ZIP1 | size(op - 0x60), false),
            (1, 0x6C) => self.simple(ZIP1 | size(3), false),
            (1, 0x68..=0x6A) => self.simple(ZIP2 | size(op - 0x68), false),
            (1, 0x6D) => self.simple(ZIP2 | size(3), false),
            (0, 0x14) => self.simple(ZIP1 | size(2), false),
            (0, 0x15) => self.simple(ZIP2 | size(2), false),
            (1, 0x14) => self.simple(ZIP1 | size(3), false),
            (1, 0x15) => self.simple(ZIP2 | size(3), false),
            (1, 0x64..=0x66) => self.simple(CMGT | size(op - 0x64), false),
            (1, 0x74..=0x76) => self.simple(CMEQ | size(op - 0x74), false),
            (1, 0xFC..=0xFE) => self.simple(ADD | size(op - 0xFC), false),
            (1, 0xD4) => self.simple(ADD | size(3), false),
            (1, 0xF8..=0xFB) => self.simple(SUB | size(op - 0xF8), false),
            (1, 0xEC | 0xED) => self.simple(SQADD | size(op - 0xEC), false),
            (1, 0xDC | 0xDD) => self.simple(UQADD | size(op - 0xDC), false),
            (1, 0xE8 | 0xE9) => self.simple(SQSUB | size(op - 0xE8), false),
            (1, 0xD8 | 0xD9) => self.simple(UQSUB | size(op - 0xD8), false),
            (1, 0xDA) => self.simple(UMIN, false),
            (1, 0xDE) => self.simple(UMAX, false),
            (1, 0xEA) => self.simple(SMIN | size(1), false),
            (1, 0xEE) => self.simple(SMAX | size(1), false),
            (1, 0xD5) => self.simple(MUL | size(1), false),
            (1, 0xE0) => self.simple(URHADD, false),
            (1, 0xE3) => self.simple(URHADD | size(1), false),
            (1, 0xF4) => {
                // PMULUDQ: the even numbers of 32 bits.
                let (reg, rm) = self.modrm(0)?;
                self.operand(rm, 1, true)?;
                self.load_xmm(0, reg);
                self.a.put(0x0EA1_2800); // xtn v0.2s, v0.2d
                self.a.put(0x0EA1_2821); // xtn v1.2s, v1.2d
                self.a.put(0x2EA1_C000); // umull v0.2d, v0.2s, v1.2s
                self.store_xmm(0, reg);
                Ok(())
            }
            (1, 0x71..=0x73) => self.shift_all(op),
            (1, 0x70) => self.shuffle(|m, i| (m as usize >> (i / 4 * 2) & 3) * 4 + i % 4, true),
            (3, 0x70) => self.shuffle(
                |m, i| {
                    if i < 8 {
                        (m as usize >> (i / 2 * 2) & 3) * 2 + i % 2
                    } else {
                        i
                    }
                },
                true,
            ),
            (2, 0x70) => self.shuffle(
                |m, i| {
                    if i < 8 {
                        i
                    } else {
                        (m as usize >> ((i - 8) / 2 * 2) & 3) * 2 + i % 2 + 8
                    }
                },
                true,
            ),
            // SHUFPS and SHUFPD: the low half from the destination.
            (0, 0xC6) => self.shuffle(
                |m, i| (m as usize >> (i / 4 * 2) & 3) * 4 + i % 4 + if i < 8 { 16 } else { 0 },
                true,
            ),
            (1, 0xC6) => self.shuffle(
                |m, i| (m as usize >> (i / 8) & 1) * 8 + i % 8 + if i < 8 { 16 } else { 0 },
                true,
            ),
            (1, 0x6E) => {
                let n: u32 = if self.rex & 8 != 0 { 8 } else { 4 };
                let (reg, rm) = self.modrm(0)?;
                match rm {
                    Rm::Reg(r) => self
                        .a
                        .put(if n == 8 { 0x9E67_0000 } else { 0x1E27_0000 } | g(r) << 5),
                    Rm::Mem(m) => {
                        self.memory(&m, n, false, false)?;
                        self.load_v(0, n);
                    }
                }
                self.store_xmm(0, reg);
                Ok(())
            }
            (1, 0x7E) => {
                let n: u32 = if self.rex & 8 != 0 { 8 } else { 4 };
                let (reg, rm) = self.modrm(0)?;
                let at = XMM + 16 * reg;
                match rm {
                    Rm::Reg(r) => self.a.ldr(n.trailing_zeros(), g(r), CPU, at),
                    Rm::Mem(m) => {
                        self.memory(&m, n, true, false)?;
                        self.a.ldr(n.trailing_zeros(), 1, CPU, at);
                        self.store(n.trailing_zeros(), 1);
                    }
                }
                Ok(())
            }
            (2, 0x7E) | (1, 0xD6) => {
                // MOVQ: a register gets zeros above.
                let (reg, rm) = self.modrm(0)?;
                let load = op == 0x7E;
                match rm {
                    Rm::Reg(r) => {
                        let (from, to) = if load { (r, reg) } else { (reg, r) };
                        self.load_xmm(0, from);
                        self.low_part(0, 0, 8);
                        self.store_xmm(0, to);
                    }
                    Rm::Mem(m) => {
                        self.memory(&m, 8, !load, false)?;
                        if load {
                            self.load_v(0, 8);
                            self.store_xmm(0, reg);
                        } else {
                            self.load_xmm(0, reg);
                            self.store_v(0, 8);
                        }
                    }
                }
                Ok(())
            }
            (1, 0xD7) => {
                let (reg, Rm::Reg(r)) = self.modrm(0)? else {
                    return Err(Unknown);
                };
                self.load_xmm(0, r);
                self.a.put(0x4F09_0400); // sshr v0.16b, v0.16b, #7
                self.a.mov_imm(1, 0x8040_2010_0804_0201);
                self.a.put(0x4E08_0C00 | 1 << 5 | 1); // dup v1.2d, x1
                self.vvv(AND, 0, 0, 1);
                self.a.put(0x6E00_4001); // ext v1, v0, v0, #8
                self.vvv(ZIP1, 0, 0, 1);
                self.a.put(0x4E71_B800); // addv h0, v0.8h
                self.a.put(0x1E26_0000 | g(reg)); // fmov w, s0
                Ok(())
            }
            (1, 0x63 | 0x67 | 0x6B) => self.pack(match op {
                0x63 => 0x0E21_4800,
                0x67 => 0x2E21_2800,
                _ => 0x0E61_4800,
            }),
            (1, 0xD1..=0xD3 | 0xE1 | 0xE2 | 0xF1..=0xF3) => self.shift_by(op),
            (1, 0xE4 | 0xE5 | 0xF5) => {
                // PMULHUW PMULHW PMADDWD
                let (reg, rm) = self.modrm(0)?;
                self.operand(rm, 1, true)?;
                self.load_xmm(0, reg);
                let mul = if op == 0xE4 { 0x2E60_C000 } else { 0x0E60_C000 };
                self.vvv(mul, 2, 0, 1);
                self.vvv(mul | HIGH, 3, 0, 1);
                self.vvv(
                    if op == 0xF5 {
                        ADDP | size(2)
                    } else {
                        UZP2 | size(1)
                    },
                    0,
                    2,
                    3,
                );
                self.store_xmm(0, reg);
                Ok(())
            }
            (0 | 1, 0x50) => {
                // MOVMSKPS MOVMSKPD
                let (reg, Rm::Reg(r)) = self.modrm(0)? else {
                    return Err(Unknown);
                };
                self.load_xmm(0, r);
                if p == 0 {
                    self.a.put(0x6F21_0400); // ushr v0.4s, v0.4s, #31
                    self.constant(1, 3 << 96 | 2 << 64 | 1 << 32);
                    self.vvv(USHL | size(2), 0, 0, 1);
                    self.a.put(0x4EB1_B800); // addv s0, v0.4s
                } else {
                    self.a.put(0x6F41_0400); // ushr v0.2d, v0.2d, #63
                    self.constant(1, 1 << 64);
                    self.vvv(USHL | size(3), 0, 0, 1);
                    self.a.put(0x5EF1_B800); // addp d0, v0.2d
                }
                self.a.put(0x1E26_0000 | g(reg)); // fmov w, s0
                Ok(())
            }
            (1, 0xC4) => self.insert(2),
            (1, 0xC5) => {
                let (reg, Rm::Reg(r)) = self.modrm(1)? else {
                    return Err(Unknown);
                };
                let i = self.imm(1)? as usize & 7;
                self.a.ldr(1, g(reg), CPU, XMM + 16 * r + 2 * i);
                Ok(())
            }
            (1, 0x38) => self.three_byte_38(),
            (1, 0x3A) => self.three_byte_3a(),
            _ => self.float(op, p),
        }
    }
}

/// SSE2 packs and shifts, SSSE3 and SSE4.1.
impl Block<'_> {
    /// Both operands made narrower by the ARM instruction `op`.
    fn pack(&mut self, op: u32) -> T<()> {
        let (reg, rm) = self.modrm(0)?;
        self.operand(rm, 1, true)?;
        self.load_xmm(0, reg);
        self.a.put(op | 2);
        self.a.put(op | HIGH | 1 << 5 | 2);
        self.store_xmm(2, reg);
        Ok(())
    }

    /// Shifts by the number in a register.
    fn shift_by(&mut self, op: u8) -> T<()> {
        let (reg, rm) = self.modrm(0)?;
        self.operand(rm, 1, true)?;
        self.a.put(0x9E66_0000 | 1 << 5 | 1); // fmov x1, d1
        self.a.put(0xF100_FC3F); // cmp x1, #63
        self.slow_if(LS ^ 1);
        if op < 0xF0 {
            self.a.put(0x4B01_03E1); // neg w1, w1
        }
        self.a.put(0x4E01_0C00 | 1 << 5 | 1); // dup v1.16b, w1
        self.load_xmm(0, reg);
        let shift = if op >> 4 == 0xE { SSHL } else { USHL };
        self.vvv(shift | (op as u32 & 3) << 22, 0, 0, 1);
        self.store_xmm(0, reg);
        Ok(())
    }

    /// `n` bytes of a register or memory in one place of an XMM register.
    fn insert(&mut self, n: u32) -> T<()> {
        let (reg, rm) = self.modrm(1)?;
        let i = self.imm(1)? as usize & (16 / n as usize - 1);
        let (size, at) = (n.trailing_zeros(), XMM + 16 * reg + n as usize * i);
        match rm {
            Rm::Reg(r) => self.a.str(size, g(r), CPU, at),
            Rm::Mem(m) => {
                self.memory(&m, n, false, false)?;
                self.load(size, 1);
                self.a.str(size, 1, CPU, at);
            }
        }
        Ok(())
    }

    fn three_byte_38(&mut self) -> T<()> {
        let op = self.byte()?;
        let size = |s: u8| (s as u32) << 22;
        match op {
            0x00 => {
                let (reg, rm) = self.modrm(0)?;
                self.operand(rm, 1, true)?;
                self.load_xmm(0, reg);
                self.a.put(0x4F04_E5E2); // movi v2.16b, #0x8f
                self.vvv(AND, 1, 1, 2);
                self.vvv(TBL, 0, 0, 1);
                self.store_xmm(0, reg);
            }
            0x04 => {
                // PMADDUBSW: unsigned by signed, added in pairs.
                let (reg, rm) = self.modrm(0)?;
                self.operand(rm, 1, true)?;
                self.load_xmm(0, reg);
                self.a.put(0x2F08_A402); // ushll v2.8h, v0.8b
                self.a.put(0x0F08_A423); // sshll v3.8h, v1.8b
                self.vvv(MUL | size(1), 2, 2, 3);
                self.a.put(0x6F08_A400); // ushll2 v0.8h, v0.16b
                self.a.put(0x4F08_A421); // sshll2 v1.8h, v1.16b
                self.vvv(MUL | size(1), 0, 0, 1);
                self.vvv(UZP1 | size(1), 1, 2, 0);
                self.vvv(UZP2 | size(1), 3, 2, 0);
                self.vvv(SQADD | size(1), 0, 1, 3);
                self.store_xmm(0, reg);
            }
            0x01 | 0x02 => return self.simple(ADDP | size(op), false),
            0x1C..=0x1E => {
                let (reg, rm) = self.modrm(0)?;
                self.operand(rm, 1, true)?;
                self.a.put(0x4E20_B800 | size(op - 0x1C) | 1 << 5);
                self.store_xmm(0, reg);
            }
            0x10 | 0x14 | 0x15 => {
                // Blends by the signs in XMM0.
                let (reg, rm) = self.modrm(0)?;
                self.operand(rm, 1, true)?;
                self.load_xmm(2, 0);
                let lane = if op == 0x10 { 0 } else { op - 0x12 };
                self.a.put(0x4E20_A800 | size(lane) | 2 << 5 | 2); // cmlt #0
                self.load_xmm(0, reg);
                self.vvv(BSL, 2, 1, 0);
                self.store_xmm(2, reg);
            }
            0x17 => {
                let (reg, rm) = self.modrm(0)?;
                self.operand(rm, 1, true)?;
                self.load_xmm(0, reg);
                self.vvv(AND, 2, 0, 1);
                self.vvv(BIC, 3, 1, 0);
                for (v, to) in [(2, 2), (3, 3)] {
                    self.vvv(0x6EA0_A400, v, v, v); // umaxp .4s
                    self.a.put(0x9E66_0000 | v << 5 | 1); // fmov x1, d
                    self.a.subs_shifted(true, ZR, 1, ZR, 0);
                    self.a.cset(to, EQ);
                }
                self.a.orr_shifted(false, DST, 3, 2, LSL, 6);
                self.flags(Kind::Bits, 8);
            }
            0x20..=0x25 | 0x30..=0x35 => {
                let n = [8, 4, 2, 8, 4, 8][op as usize & 7];
                let (reg, rm) = self.modrm(0)?;
                match rm {
                    Rm::Reg(r) => self.load_xmm(0, r),
                    Rm::Mem(_) if n == 2 => return Err(Unknown),
                    Rm::Mem(m) => {
                        self.memory(&m, n, false, false)?;
                        self.load_v(0, n);
                    }
                }
                let (from, to) = [(0, 1), (0, 2), (0, 3), (1, 2), (1, 3), (2, 3)][op as usize & 7];
                let u = if op < 0x30 { 0 } else { 0x2000_0000 };
                for s in from..to {
                    self.a.put(0x0F00_A400 | u | 0x8_0000 << s);
                }
                self.store_xmm(0, reg);
            }
            0x28 => {
                let (reg, rm) = self.modrm(0)?;
                self.operand(rm, 1, true)?;
                self.load_xmm(0, reg);
                self.a.put(0x0EA1_2800); // xtn v0.2s, v0.2d
                self.a.put(0x0EA1_2821); // xtn v1.2s, v1.2d
                self.a.put(0x0EA1_C000); // smull v0.2d, v0.2s, v1.2s
                self.store_xmm(0, reg);
            }
            0x29 => return self.simple(CMEQ | size(3), false),
            0x37 => return self.simple(CMGT | size(3), false),
            0x2B => return self.pack(0x2E61_2800),
            0x38 => return self.simple(SMIN, false),
            0x39 => return self.simple(SMIN | size(2), false),
            0x3A => return self.simple(UMIN | size(1), false),
            0x3B => return self.simple(UMIN | size(2), false),
            0x3C => return self.simple(SMAX, false),
            0x3D => return self.simple(SMAX | size(2), false),
            0x3E => return self.simple(UMAX | size(1), false),
            0x3F => return self.simple(UMAX | size(2), false),
            0x40 => return self.simple(MUL | size(2), false),
            _ => return Err(Unknown),
        }
        Ok(())
    }

    fn three_byte_3a(&mut self) -> T<()> {
        let op = self.byte()?;
        let wide = self.rex & 8 != 0;
        match op {
            0x08..=0x0B if self.float => {
                let (reg, rm) = self.modrm(1)?;
                let i = self.imm(1)? as u32;
                let d = (op as u32 & 1) << 22;
                // To nearest (also when MXCSR decides), down, up, to zero.
                let mode = if i & 4 != 0 { 0 } else { i as usize & 3 };
                if op < 0x0A {
                    self.operand(rm, 1, true)?;
                    let i = [0x4E21_8800, 0x4E21_9800, 0x4EA1_8800, 0x4EA1_9800][mode];
                    self.a.put(i | d | 1 << 5 | 2);
                    self.store_xmm(2, reg);
                } else {
                    let n = if d != 0 { 8 } else { 4 };
                    self.scalar(rm, 1, n)?;
                    let i = [0x1E24_4000, 0x1E25_4000, 0x1E24_C000, 0x1E25_C000][mode];
                    self.a.put(i | d | 1 << 5 | 2);
                    self.merge(reg, 2, n);
                }
            }
            0x0C..=0x0E => {
                let bytes = [4, 8, 2][op as usize - 0x0C];
                return self.shuffle(
                    |m, i| if m >> (i / bytes) & 1 != 0 { i } else { i + 16 },
                    true,
                );
            }
            0x0F => {
                let (reg, rm) = self.modrm(1)?;
                let by = self.imm(1)? as u8 as u32;
                if by > 15 {
                    return Err(Unknown);
                }
                self.operand(rm, 0, true)?;
                self.load_xmm(1, reg);
                self.a.put(0x6E00_0000 | 1 << 16 | by << 11); // ext v0, v0, v1
                self.store_xmm(0, reg);
            }
            0x14..=0x17 => {
                let n: u32 = match op {
                    0x14 => 1,
                    0x15 => 2,
                    0x16 if wide => 8,
                    _ => 4,
                };
                let (reg, rm) = self.modrm(1)?;
                let i = self.imm(1)? as usize & (16 / n as usize - 1);
                let (size, at) = (n.trailing_zeros(), XMM + 16 * reg + n as usize * i);
                match rm {
                    Rm::Reg(r) => self.a.ldr(size, g(r), CPU, at),
                    Rm::Mem(m) => {
                        self.memory(&m, n, true, false)?;
                        self.a.ldr(size, 1, CPU, at);
                        self.store(size, 1);
                    }
                }
            }
            0x20 => return self.insert(1),
            0x22 => return self.insert(if wide { 8 } else { 4 }),
            0x21 => {
                // INSERTPS
                let (reg, rm) = self.modrm(1)?;
                let i = self.imm(1)? as u8 as usize;
                match rm {
                    Rm::Reg(r) => self.a.ldr(2, 1, CPU, XMM + 16 * r + 4 * (i >> 6)),
                    Rm::Mem(m) => {
                        self.memory(&m, 4, false, false)?;
                        self.load(2, 1);
                    }
                }
                self.a.str(2, 1, CPU, XMM + 16 * reg + 4 * (i >> 4 & 3));
                for k in 0..4 {
                    if i >> k & 1 != 0 {
                        self.a.str(2, ZR, CPU, XMM + 16 * reg + 4 * k);
                    }
                }
            }
            _ => return Err(Unknown),
        }
        Ok(())
    }
}

/// Floating point, for programs that keep the usual MXCSR (round to
/// nearest, no exceptions) or also want zeros for tiny numbers. The flags of the exceptions add up in the
/// register of the host, as for the interpreter. A NaN is left to the
/// interpreter: ARM makes them with the other sign.
impl Block<'_> {
    /// Loads an operand of `n` bytes in vector register `v`.
    fn scalar(&mut self, rm: Rm, v: u32, n: u32) -> T<()> {
        match rm {
            Rm::Reg(r) => self.load_xmm(v, r),
            Rm::Mem(m) => {
                self.memory(&m, n, false, false)?;
                self.load_v(v, n);
            }
        }
        Ok(())
    }

    /// Compares `a` and `b`; `loud`: any NaN is an invalid operation.
    fn compare(&mut self, a: u32, b: u32, n: u32, loud: bool) {
        let d = if n == 8 { 1 << 22 } else { 0 };
        self.a
            .put(0x1E20_2000 | d | (loud as u32) << 4 | b << 16 | a << 5);
    }

    fn slow_if_nan(&mut self, v: u32, n: u32) {
        self.compare(v, v, n, false);
        let h = self.a.b_cond(VS);
        self.slow.push(h);
    }

    /// Replaces the low `n` bytes of `reg` with those of `v`. Uses vector
    /// register 3.
    fn merge(&mut self, reg: usize, v: u32, n: u32) {
        self.load_xmm(3, reg);
        let ins = if n == 8 { 0x6E08_0400 } else { 0x6E04_0400 };
        self.a.put(ins | v << 5 | 3);
        self.store_xmm(3, reg);
    }

    /// Makes the tiny numbers in register 2 zeros, if they have to be:
    /// comparisons do not. Uses vector register 3.
    fn no_tiny(&mut self, n: u32) {
        if self.zeros {
            let d = if n == 8 { 1 << 22 } else { 0 };
            self.all_numbers(n);
            self.a.put(if n == 8 { 0x6F03_F603 } else { 0x4F03_F603 }); // fmov v3, #1.0
            self.vvv(0x6E20_DC00 | d, 2, 2, 3);
        }
    }

    /// Leaves to the interpreter if register 2 has a NaN.
    fn all_numbers(&mut self, n: u32) {
        let d = if n == 8 { 1 << 22 } else { 0 };
        self.vvv(0x4E20_E400 | d, 3, 2, 2); // fcmeq
        self.a.put(0x6EB1_A863); // uminv s3, v3.4s
        self.a.put(0x1E26_0061); // fmov w1, s3
        let h = self.a.cbz(false, 1);
        self.slow.push(h);
    }

    fn float_op(&mut self, op: u8, p: u8) -> T<()> {
        let n = if p & 1 != 0 { 8 } else { 4 };
        let d = if n == 8 { 1 << 22 } else { 0 };
        let (reg, rm) = self.modrm(0)?;
        if p >= 2 {
            self.scalar(rm, 1, n)?;
            self.load_xmm(0, reg);
            match op {
                0x5D | 0x5F => {
                    // The second operand when in doubt.
                    self.compare(0, 1, n, true);
                    let cond = if op == 0x5D { MI } else { GT };
                    self.a.put(0x1E20_0C00 | d | 1 << 16 | cond << 12 | 2);
                    self.no_tiny(n);
                }
                0x51 => self.a.put(0x1E21_C000 | d | 1 << 5 | 2),
                _ => {
                    let i = match op {
                        0x58 => 0x1E20_2800,
                        0x59 => 0x1E20_0800,
                        0x5C => 0x1E20_3800,
                        _ => 0x1E20_1800,
                    };
                    self.vvv(i | d, 2, 0, 1);
                }
            }
            if !matches!(op, 0x5D | 0x5F) {
                self.slow_if_nan(2, n);
            }
            self.merge(reg, 2, n);
            return Ok(());
        }
        self.operand(rm, 1, true)?;
        self.load_xmm(0, reg);
        match op {
            0x5D | 0x5F => {
                let (a, b) = if op == 0x5D { (1, 0) } else { (0, 1) };
                self.vvv(0x6EA0_E400 | d, 2, a, b); // fcmgt
                self.vvv(0x6E60_1C00, 2, 0, 1); // bsl
                self.no_tiny(n);
            }
            0x51 => self.a.put(0x6EA1_F800 | d | 1 << 5 | 2),
            _ => {
                let i = match op {
                    0x58 => 0x4E20_D400,
                    0x59 => 0x6E20_DC00,
                    0x5C => 0x4EA0_D400,
                    _ => 0x6E20_FC00,
                };
                self.vvv(i | d, 2, 0, 1);
            }
        }
        if !matches!(op, 0x5D | 0x5F) {
            self.all_numbers(n);
        }
        self.store_xmm(2, reg);
        Ok(())
    }

    pub(super) fn float(&mut self, op: u8, p: u8) -> T<()> {
        if !self.float {
            return Err(Unknown);
        }
        // The size of the operands: of the first for conversions.
        let n: u32 = if p & 1 != 0 { 8 } else { 4 };
        let d = if n == 8 { 1 << 22 } else { 0 };
        let whole: u32 = if self.rex & 8 != 0 { 8 } else { 4 };
        let w = (whole == 8) as u32;
        match op {
            0x51 | 0x58 | 0x59 | 0x5C..=0x5F => return self.float_op(op, p),
            0x2E | 0x2F if p < 2 => {
                let (reg, rm) = self.modrm(0)?;
                self.scalar(rm, 1, n)?;
                self.load_xmm(0, reg);
                self.compare(0, 1, n, op == 0x2F);
                self.a.cset(2, VS);
                self.a.cset(3, EQ);
                self.a.cset(4, LO);
                self.a.orr(false, 3, 3, 2);
                self.a.orr(false, 4, 4, 2);
                self.a.orr_shifted(false, 4, 4, 2, LSL, 2);
                self.a.orr_shifted(false, DST, 4, 3, LSL, 6);
                self.flags(Kind::Bits, 8);
            }
            0x2A if p >= 2 => {
                let (reg, rm) = self.modrm(0)?;
                let r = self.value(rm, whole, 0)?;
                self.a.put(0x1E22_0000 | w << 31 | d | r << 5 | 2);
                self.merge(reg, 2, n);
            }
            0x2C | 0x2D if p >= 2 => {
                let (reg, rm) = self.modrm(0)?;
                self.scalar(rm, 1, n)?;
                let i = if op == 0x2C { 0x1E38_0000 } else { 0x1E20_0000 };
                self.slow_if_nan(1, n);
                self.a.put(i | w << 31 | d | 1 << 5 | 1);
                // The ends of the range: probably out of it.
                self.a.eor_shifted(w == 1, 2, 1, 1, 2, 8 * whole - 1);
                self.a.mov_imm(3, u64::MAX >> (65 - 8 * whole));
                self.a.subs_shifted(w == 1, ZR, 2, 3, 0);
                self.slow_if(EQ);
                self.a.mov(w == 1, g(reg), 1);
            }
            0x5A if p >= 2 => {
                let (reg, rm) = self.modrm(0)?;
                self.scalar(rm, 1, n)?;
                self.slow_if_nan(1, n);
                let i = if n == 4 { 0x1E22_C000 } else { 0x1E62_4000 };
                self.a.put(i | 1 << 5 | 2);
                self.merge(reg, 2, 12 - n);
            }
            0x5B if p < 3 && p != 0 => {
                // CVTPS2DQ CVTTPS2DQ: what does not fit is 0x80000000.
                let (reg, rm) = self.modrm(0)?;
                self.operand(rm, 1, true)?;
                self.a.put(if p == 1 { 0x4E21_A822 } else { 0x4EA1_B822 });
                self.a.put(0x4F02_65E3); // movi v3.4s, #0x4f, lsl #24
                self.vvv(0x6EA0_E400, 3, 3, 1); // fcmgt
                self.a.put(0x4F04_6400); // movi v0.4s, #0x80, lsl #24
                self.vvv(BSL, 3, 2, 0);
                self.store_xmm(3, reg);
            }
            0xC2 => {
                let (reg, rm) = self.modrm(1)?;
                let k = self.imm(1)? as u8 & 7;
                // One number or all.
                let one = if p >= 2 {
                    self.scalar(rm, 1, n)?;
                    0x1000_0000
                } else {
                    self.operand(rm, 1, true)?;
                    0
                };
                self.load_xmm(0, reg);
                match k & 3 {
                    0 => self.vvv(0x4E20_E400 | one | d, 2, 0, 1),
                    1 => self.vvv(0x6EA0_E400 | one | d, 2, 1, 0),
                    2 => self.vvv(0x6E20_E400 | one | d, 2, 1, 0),
                    _ => {
                        // Both are numbers.
                        self.vvv(0x4E20_E400 | one | d, 2, 0, 0);
                        self.vvv(0x4E20_E400 | one | d, 3, 1, 1);
                        self.vvv(AND, 2, 2, 3);
                    }
                }
                // 3 is "not both", 7 the contrary.
                if (k == 3) != (k > 3 && k != 7) {
                    self.a.put(0x6E20_5842); // mvn v2.16b, v2.16b
                }
                if p >= 2 {
                    self.merge(reg, 2, n);
                } else {
                    self.store_xmm(2, reg);
                }
            }
            0x5B if p == 0 => {
                let (reg, rm) = self.modrm(0)?;
                self.operand(rm, 1, true)?;
                self.a.put(0x4E21_D822); // scvtf v2.4s, v1.4s
                self.store_xmm(2, reg);
            }
            _ => return Err(Unknown),
        }
        Ok(())
    }
}
