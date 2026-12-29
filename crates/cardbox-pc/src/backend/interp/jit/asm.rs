//! The few ARM instructions the translator writes.

/// Condition codes; the opposite of each has the last bit changed.
pub const EQ: u32 = 0;
pub const NE: u32 = 1;
/// Carry set / clear.
pub const HS: u32 = 2;
pub const LO: u32 = 3;
pub const MI: u32 = 4;
pub const VS: u32 = 6;
pub const LS: u32 = 9;
pub const LT: u32 = 11;
pub const GT: u32 = 12;
pub const LE: u32 = 13;

/// Barriers: after a load, before a store, for everything.
pub const DMB_LOAD: u32 = 0xD503_39BF;
pub const DMB_STORE: u32 = 0xD503_3ABF;
pub const DMB_ALL: u32 = 0xD503_3BBF;

/// The register that is always zero.
pub const ZR: u32 = 31;

/// Shift kinds of a register operand.
pub const LSL: u32 = 0;
pub const LSR: u32 = 1;

/// A place to jump to, not known yet.
#[derive(Clone, Copy)]
pub struct Hole(pub usize);

#[derive(Default)]
pub struct Asm {
    pub code: Vec<u32>,
}

/// In all of these `w` tells 64-bit operations from 32-bit ones, and the
/// destination comes first.
impl Asm {
    pub fn put(&mut self, i: u32) {
        self.code.push(i);
    }

    pub fn here(&self) -> usize {
        self.code.len()
    }

    fn rrr(&mut self, base: u32, w: bool, d: u32, n: u32, m: u32) {
        self.put(base | (w as u32) << 31 | m << 16 | n << 5 | d);
    }

    pub fn add(&mut self, w: bool, d: u32, n: u32, m: u32) {
        self.rrr(0x0B00_0000, w, d, n, m);
    }
    pub fn add_shifted(&mut self, w: bool, d: u32, n: u32, m: u32, lsl: u32) {
        self.rrr(0x0B00_0000 | lsl << 10, w, d, n, m);
    }
    pub fn adds_shifted(&mut self, w: bool, d: u32, n: u32, m: u32, lsl: u32) {
        self.rrr(0x2B00_0000 | lsl << 10, w, d, n, m);
    }
    pub fn sub(&mut self, w: bool, d: u32, n: u32, m: u32) {
        self.rrr(0x4B00_0000, w, d, n, m);
    }
    pub fn subs_shifted(&mut self, w: bool, d: u32, n: u32, m: u32, lsl: u32) {
        self.rrr(0x6B00_0000 | lsl << 10, w, d, n, m);
    }
    pub fn add_imm(&mut self, w: bool, d: u32, n: u32, imm: u32) {
        debug_assert!(imm < 4096);
        self.put(0x1100_0000 | (w as u32) << 31 | imm << 10 | n << 5 | d);
    }
    pub fn sub_imm(&mut self, w: bool, d: u32, n: u32, imm: u32) {
        debug_assert!(imm < 4096);
        self.put(0x5100_0000 | (w as u32) << 31 | imm << 10 | n << 5 | d);
    }
    pub fn cmp_imm(&mut self, w: bool, n: u32, imm: u32) {
        debug_assert!(imm < 4096);
        self.put(0x7100_0000 | (w as u32) << 31 | imm << 10 | n << 5 | ZR);
    }

    pub fn and(&mut self, w: bool, d: u32, n: u32, m: u32) {
        self.rrr(0x0A00_0000, w, d, n, m);
    }
    pub fn bic(&mut self, w: bool, d: u32, n: u32, m: u32) {
        self.rrr(0x0A20_0000, w, d, n, m);
    }
    pub fn orr(&mut self, w: bool, d: u32, n: u32, m: u32) {
        self.rrr(0x2A00_0000, w, d, n, m);
    }
    pub fn eor(&mut self, w: bool, d: u32, n: u32, m: u32) {
        self.rrr(0x4A00_0000, w, d, n, m);
    }
    /// OR / XOR with the last operand shifted.
    pub fn orr_shifted(&mut self, w: bool, d: u32, n: u32, m: u32, kind: u32, by: u32) {
        self.rrr(0x2A00_0000 | kind << 22 | by << 10, w, d, n, m);
    }
    pub fn eor_shifted(&mut self, w: bool, d: u32, n: u32, m: u32, kind: u32, by: u32) {
        self.rrr(0x4A00_0000 | kind << 22 | by << 10, w, d, n, m);
    }
    pub fn mov(&mut self, w: bool, d: u32, m: u32) {
        self.orr(w, d, ZR, m);
    }
    pub fn mvn(&mut self, w: bool, d: u32, m: u32) {
        self.rrr(0x2A20_0000, w, d, ZR, m);
    }

    pub fn mov_imm(&mut self, d: u32, v: u64) {
        let parts = [v, v >> 16, v >> 32, v >> 48].map(|p| p as u32 & 0xFFFF);
        let ones = parts.iter().filter(|&&p| p == 0xFFFF).count();
        let zeros = parts.iter().filter(|&&p| p == 0).count();
        let (skip, first) = if ones > zeros {
            (0xFFFF, 0x9280_0000)
        } else {
            (0, 0xD280_0000)
        };
        let mut started = false;
        for (i, &p) in parts.iter().enumerate() {
            if p == skip {
                continue;
            }
            let bits = (i as u32) << 21 | d;
            if started {
                self.put(0xF280_0000 | bits | p << 5);
            } else {
                self.put(first | bits | (if skip == 0 { p } else { !p & 0xFFFF }) << 5);
                started = true;
            }
        }
        if !started {
            self.put(first | d);
        }
    }

    fn field(&mut self, base: u32, w: bool, d: u32, n: u32, immr: u32, imms: u32) {
        let w = (w as u32) << 31 | (w as u32) << 22;
        self.put(base | w | immr << 16 | imms << 10 | n << 5 | d);
    }
    /// `d` = `width` bits of `n` from bit `lsb`.
    pub fn ubfx(&mut self, w: bool, d: u32, n: u32, lsb: u32, width: u32) {
        self.field(0x5300_0000, w, d, n, lsb, lsb + width - 1);
    }
    pub fn sbfx(&mut self, w: bool, d: u32, n: u32, lsb: u32, width: u32) {
        self.field(0x1300_0000, w, d, n, lsb, lsb + width - 1);
    }
    /// Puts the low `width` bits of `n` in `d` at bit `lsb`; the others stay.
    pub fn bfi(&mut self, w: bool, d: u32, n: u32, lsb: u32, width: u32) {
        let size = if w { 64 } else { 32 };
        self.field(0x3300_0000, w, d, n, (size - lsb) % size, width - 1);
    }
    pub fn lsl_imm(&mut self, w: bool, d: u32, n: u32, by: u32) {
        let size = if w { 64 } else { 32 };
        self.field(0x5300_0000, w, d, n, (size - by) % size, size - 1 - by);
    }
    pub fn lsr_imm(&mut self, w: bool, d: u32, n: u32, by: u32) {
        self.field(0x5300_0000, w, d, n, by, if w { 63 } else { 31 });
    }
    pub fn asr_imm(&mut self, w: bool, d: u32, n: u32, by: u32) {
        self.field(0x1300_0000, w, d, n, by, if w { 63 } else { 31 });
    }
    pub fn lslv(&mut self, w: bool, d: u32, n: u32, m: u32) {
        self.rrr(0x1AC0_2000, w, d, n, m);
    }
    pub fn lsrv(&mut self, w: bool, d: u32, n: u32, m: u32) {
        self.rrr(0x1AC0_2400, w, d, n, m);
    }
    pub fn asrv(&mut self, w: bool, d: u32, n: u32, m: u32) {
        self.rrr(0x1AC0_2800, w, d, n, m);
    }
    pub fn rorv(&mut self, w: bool, d: u32, n: u32, m: u32) {
        self.rrr(0x1AC0_2C00, w, d, n, m);
    }
    pub fn ror_imm(&mut self, w: bool, d: u32, n: u32, by: u32) {
        self.put(
            0x1380_0000 | (w as u32) << 31 | (w as u32) << 22 | n << 16 | by << 10 | n << 5 | d,
        );
    }

    pub fn udiv(&mut self, w: bool, d: u32, n: u32, m: u32) {
        self.rrr(0x1AC0_0800, w, d, n, m);
    }
    pub fn sdiv(&mut self, w: bool, d: u32, n: u32, m: u32) {
        self.rrr(0x1AC0_0C00, w, d, n, m);
    }
    pub fn mul(&mut self, w: bool, d: u32, n: u32, m: u32) {
        self.rrr(0x1B00_0000 | ZR << 10, w, d, n, m);
    }
    /// `d` = `a` - `n` * `m`.
    pub fn msub(&mut self, w: bool, d: u32, n: u32, m: u32, a: u32) {
        self.rrr(0x1B00_8000 | a << 10, w, d, n, m);
    }
    pub fn smulh(&mut self, d: u32, n: u32, m: u32) {
        self.put(0x9B40_7C00 | m << 16 | n << 5 | d);
    }
    pub fn umulh(&mut self, d: u32, n: u32, m: u32) {
        self.put(0x9BC0_7C00 | m << 16 | n << 5 | d);
    }
    pub fn rbit(&mut self, w: bool, d: u32, n: u32) {
        self.put(0x5AC0_0000 | (w as u32) << 31 | n << 5 | d);
    }
    pub fn clz(&mut self, w: bool, d: u32, n: u32) {
        self.put(0x5AC0_1000 | (w as u32) << 31 | n << 5 | d);
    }
    pub fn rev(&mut self, w: bool, d: u32, n: u32) {
        let op = if w { 0xDAC0_0C00 } else { 0x5AC0_0800 };
        self.put(op | n << 5 | d);
    }

    pub fn csel(&mut self, w: bool, d: u32, n: u32, m: u32, cond: u32) {
        self.rrr(0x1A80_0000 | cond << 12, w, d, n, m);
    }
    pub fn cset(&mut self, d: u32, cond: u32) {
        self.rrr(0x1A80_0400 | (cond ^ 1) << 12, false, d, ZR, ZR);
    }

    /// The same as `ldr` and `str` in the order of x86 (LDAPR, STLR); `n`
    /// holds the address. Not across 16 bytes: `across` jumps then.
    pub fn ldapr(&mut self, size: u32, t: u32, n: u32) {
        self.put(size << 30 | 0x38BF_C000 | n << 5 | t);
    }
    pub fn stlr(&mut self, size: u32, t: u32, n: u32) {
        self.put(size << 30 | 0x089F_FC00 | n << 5 | t);
    }
    /// Jumps over the next two instructions if `1 << size` bytes at `n` go
    /// across 16. Changes register 2.
    pub fn across(&mut self, size: u32, n: u32) {
        self.ubfx(false, 2, n, 0, 4);
        self.add_imm(false, 2, 2, (1 << size) - 1);
        self.put(0x3700_0000 | 4 << 19 | 3 << 5 | 2); // tbnz w2, #4, +3
    }
    /// If [`n`] is `s`, writes `t`; `s` is what was there.
    pub fn casal(&mut self, size: u32, s: u32, t: u32, n: u32) {
        self.put(size << 30 | 0x08E0_FC00 | s << 16 | n << 5 | t);
    }

    /// Loads `1 << size` bytes, zero-extended, from `n` + `m`.
    pub fn ldr_reg(&mut self, size: u32, t: u32, n: u32, m: u32) {
        self.put(size << 30 | 0x3860_6800 | m << 16 | n << 5 | t);
    }
    pub fn str_reg(&mut self, size: u32, t: u32, n: u32, m: u32) {
        self.put(size << 30 | 0x3820_6800 | m << 16 | n << 5 | t);
    }
    /// The same at `n` + `off`, a multiple of the size.
    pub fn ldr(&mut self, size: u32, t: u32, n: u32, off: usize) {
        self.put(size << 30 | 0x3940_0000 | Self::scaled(size, off) | n << 5 | t);
    }
    pub fn str(&mut self, size: u32, t: u32, n: u32, off: usize) {
        self.put(size << 30 | 0x3900_0000 | Self::scaled(size, off) | n << 5 | t);
    }
    fn scaled(size: u32, off: usize) -> u32 {
        let i = off >> size;
        assert!(i < 4096 && i << size == off);
        (i as u32) << 10
    }
    pub fn ldp(&mut self, a: u32, b: u32, n: u32, off: i32) {
        self.put(0xA940_0000 | ((off / 8) as u32 & 0x7F) << 15 | b << 10 | n << 5 | a);
    }
    pub fn stp(&mut self, a: u32, b: u32, n: u32, off: i32) {
        self.put(0xA900_0000 | ((off / 8) as u32 & 0x7F) << 15 | b << 10 | n << 5 | a);
    }

    pub fn br(&mut self, n: u32) {
        self.put(0xD61F_0000 | n << 5);
    }
    pub fn blr(&mut self, n: u32) {
        self.put(0xD63F_0000 | n << 5);
    }
    pub fn ret(&mut self) {
        self.put(0xD65F_03C0);
    }

    // Forward jumps, completed by `land`.
    pub fn b(&mut self) -> Hole {
        self.put(0x1400_0000);
        Hole(self.here() - 1)
    }
    pub fn b_cond(&mut self, cond: u32) -> Hole {
        self.put(0x5400_0000 | cond);
        Hole(self.here() - 1)
    }
    pub fn cbz(&mut self, w: bool, t: u32) -> Hole {
        self.put(0x3400_0000 | (w as u32) << 31 | t);
        Hole(self.here() - 1)
    }
    pub fn cbnz(&mut self, w: bool, t: u32) -> Hole {
        self.put(0x3500_0000 | (w as u32) << 31 | t);
        Hole(self.here() - 1)
    }
    /// The jump at `h` goes to the next instruction written.
    pub fn land(&mut self, h: Hole) {
        let d = (self.here() - h.0) as u32;
        let i = &mut self.code[h.0];
        *i |= if *i >> 26 == 5 { d } else { d << 5 };
    }
}

/// `b` from word `from` to word `to`.
pub fn branch(from: usize, to: usize) -> u32 {
    0x1400_0000 | (to as i64 - from as i64) as u32 & 0x03FF_FFFF
}
