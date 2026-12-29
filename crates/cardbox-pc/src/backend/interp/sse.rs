//! MMX and SSE up to 4.2. The host computes the floating point, with its
//! rounding set as MXCSR says.

use super::*;
use std::arch::asm;

const FPSR_FLAGS: u64 = 0x9F;

/// The exceptions the host's floating point has seen, as MXCSR bits.
pub(super) fn host_flags() -> u32 {
    let v: u64;
    // SAFETY: reads a status register.
    unsafe { asm!("mrs {}, fpsr", out(reg) v, options(nomem, nostack)) };
    let v = v as u32;
    // IOC DZC OFC UFC IXC, IDC -> IE DE ZE OE UE PE.
    v & 1 | v >> 6 & 2 | (v & 0x1E) << 1
}

pub(super) fn clear_host_flags() {
    // SAFETY: clears the cumulative exception flags, which Rust never reads.
    unsafe {
        asm!("mrs {t}, fpsr", "bic {t}, {t}, {m}", "msr fpsr, {t}",
             t = out(reg) _, m = in(reg) FPSR_FLAGS, options(nomem, nostack))
    };
}

/// Runs a scalar operation with rounding and flush-to-zero from `$cr`.
macro_rules! host_op {
    ($ins:literal, $t:ty, $f:literal, $cr:expr, $a:expr) => {{
        let r: $t;
        // SAFETY: as below.
        unsafe {
            asm!(
                "mrs {old}, fpcr",
                "msr fpcr, {cr}",
                concat!($ins, " {r:", $f, "}, {a:", $f, "}"),
                "msr fpcr, {old}",
                old = out(reg) _, cr = in(reg) $cr,
                r = lateout(vreg) r, a = in(vreg) $a,
                options(nomem, nostack)
            )
        };
        r
    }};
    ($ins:literal, $t:ty, $f:literal, $cr:expr, $a:expr, $b:expr) => {{
        let r: $t;
        // SAFETY: changes the floating-point control only for this
        // operation, and puts it back.
        unsafe {
            asm!(
                "mrs {old}, fpcr",
                "msr fpcr, {cr}",
                concat!($ins, " {r:", $f, "}, {a:", $f, "}, {b:", $f, "}"),
                "msr fpcr, {old}",
                old = out(reg) _, cr = in(reg) $cr,
                r = lateout(vreg) r, a = in(vreg) $a, b = in(vreg) $b,
                options(nomem, nostack)
            )
        };
        r
    }};
}

macro_rules! float_impl {
    ($t:ident, $u:ident, $f:literal, $op:ident, $quiet:expr, $default:expr) => {
        /// 0 add, 1 mul, 2 sub, 3 min, 4 div, 5 max, 6 sqrt of `b`.
        #[inline(always)]
        fn $op(kind: u8, x: $u, y: $u, fpcr: u64) -> $u {
            let (a, b) = ($t::from_bits(x), $t::from_bits(y));
            let r = match kind {
                // MIN and MAX give the second operand when in doubt.
                3 => return if a < b { x } else { y },
                5 => return if a > b { x } else { y },
                _ if fpcr != 0 => match kind {
                    0 => host_op!("fadd", $t, $f, fpcr, a, b),
                    1 => host_op!("fmul", $t, $f, fpcr, a, b),
                    2 => host_op!("fsub", $t, $f, fpcr, a, b),
                    4 => host_op!("fdiv", $t, $f, fpcr, a, b),
                    _ => host_op!("fsqrt", $t, $f, fpcr, b),
                },
                0 => a + b,
                1 => a * b,
                2 => a - b,
                4 => a / b,
                _ => b.sqrt(),
            };
            if r.is_nan() {
                // The first operand that is a NaN, made quiet; a new one
                // is negative.
                return if kind != 6 && a.is_nan() {
                    x | $quiet
                } else if b.is_nan() {
                    y | $quiet
                } else {
                    $default
                };
            }
            r.to_bits()
        }
    };
}

float_impl!(f32, u32, "s", op32, 0x0040_0000, 0xFFC0_0000);
float_impl!(
    f64,
    u64,
    "d",
    op64,
    0x0008_0000_0000_0000,
    0xFFF8_0000_0000_0000
);

#[inline(always)]
fn lanes8(a: u128, b: u128, f: impl Fn(u8, u8) -> u8) -> u128 {
    let (a, b) = (a.to_le_bytes(), b.to_le_bytes());
    u128::from_le_bytes(std::array::from_fn(|i| f(a[i], b[i])))
}

#[inline(always)]
fn split16(a: u128) -> [u16; 8] {
    std::array::from_fn(|i| (a >> (16 * i)) as u16)
}

#[inline(always)]
fn join16(a: [u16; 8]) -> u128 {
    a.iter().rev().fold(0, |r, &v| r << 16 | v as u128)
}

#[inline(always)]
fn split32(a: u128) -> [u32; 4] {
    std::array::from_fn(|i| (a >> (32 * i)) as u32)
}

#[inline(always)]
fn join32(a: [u32; 4]) -> u128 {
    a[0] as u128 | (a[1] as u128) << 32 | (a[2] as u128) << 64 | (a[3] as u128) << 96
}

#[inline(always)]
fn split64(a: u128) -> [u64; 2] {
    [a as u64, (a >> 64) as u64]
}

#[inline(always)]
fn join64(a: [u64; 2]) -> u128 {
    a[0] as u128 | (a[1] as u128) << 64
}

#[inline(always)]
fn lanes16(a: u128, b: u128, f: impl Fn(u16, u16) -> u16) -> u128 {
    let (a, b) = (split16(a), split16(b));
    join16(std::array::from_fn(|i| f(a[i], b[i])))
}

#[inline(always)]
fn lanes32(a: u128, b: u128, f: impl Fn(u32, u32) -> u32) -> u128 {
    let (a, b) = (split32(a), split32(b));
    join32(std::array::from_fn(|i| f(a[i], b[i])))
}

#[inline(always)]
fn lanes64(a: u128, b: u128, f: impl Fn(u64, u64) -> u64) -> u128 {
    let (a, b) = (split64(a), split64(b));
    join64([f(a[0], b[0]), f(a[1], b[1])])
}

fn all8(c: bool) -> u8 {
    if c { 0xFF } else { 0 }
}
fn all16(c: bool) -> u16 {
    if c { 0xFFFF } else { 0 }
}
fn all32(c: bool) -> u32 {
    if c { u32::MAX } else { 0 }
}
fn all64(c: bool) -> u64 {
    if c { u64::MAX } else { 0 }
}

/// The operand halves of `w` bytes one after the other: `a` low, `b` high.
fn concat(a: u128, b: u128, w: usize) -> [u8; 32] {
    let mut r = [0; 32];
    r[..w].copy_from_slice(&a.to_le_bytes()[..w]);
    r[w..2 * w].copy_from_slice(&b.to_le_bytes()[..w]);
    r
}

/// PUNPCK: interleaves elements of `e` bytes of the low or high halves.
fn unpack(a: u128, b: u128, w: usize, e: usize, high: bool) -> u128 {
    let (a, b) = (a.to_le_bytes(), b.to_le_bytes());
    let mut r = [0; 16];
    let start = if high { w / 2 } else { 0 };
    for i in 0..w / 2 / e {
        r[2 * i * e..][..e].copy_from_slice(&a[start + i * e..][..e]);
        r[(2 * i + 1) * e..][..e].copy_from_slice(&b[start + i * e..][..e]);
    }
    u128::from_le_bytes(r)
}

/// PACK: narrows words or dwords with saturation.
fn pack(a: u128, b: u128, w: usize, from: usize, signed: bool) -> u128 {
    let src = concat(a, b, w);
    let to = from / 2;
    let mut r = [0; 16];
    for i in 0..2 * w / from {
        let v = if from == 2 {
            i16::from_le_bytes([src[2 * i], src[2 * i + 1]]) as i32
        } else {
            i32::from_le_bytes(src[4 * i..4 * i + 4].try_into().unwrap())
        };
        let v = match (to, signed) {
            (1, true) => v.clamp(-128, 127),
            (1, false) => v.clamp(0, 255),
            (_, true) => v.clamp(-32768, 32767),
            _ => v.clamp(0, 65535),
        };
        r[i * to..][..to].copy_from_slice(&v.to_le_bytes()[..to]);
    }
    u128::from_le_bytes(r)
}

/// Shifts of every element of `e` bytes: 0 right, 1 right with sign, 2 left.
fn shift_lanes(v: u128, count: u64, e: usize, kind: u8) -> u128 {
    let bits = 8 * e as u64;
    let c = count.min(bits) as u32;
    match e {
        2 => lanes16(v, 0, |a, _| match kind {
            0 => a.checked_shr(c).unwrap_or(0),
            1 => (a as i16 >> c.min(15)) as u16,
            _ => a.checked_shl(c).unwrap_or(0),
        }),
        4 => lanes32(v, 0, |a, _| match kind {
            0 => a.checked_shr(c).unwrap_or(0),
            1 => (a as i32 >> c.min(31)) as u32,
            _ => a.checked_shl(c).unwrap_or(0),
        }),
        _ => lanes64(v, 0, |a, _| match kind {
            0 => a.checked_shr(c).unwrap_or(0),
            _ => a.checked_shl(c).unwrap_or(0),
        }),
    }
}

/// The integer operations 0F 60-FE that MMX and SSE2 share, on `w` bytes.
fn packed(op: u8, a: u128, b: u128, w: usize) -> Option<u128> {
    let mulh = |x: u16, y: u16| ((x as i16 as i32 * y as i16 as i32) >> 16) as u16;
    Some(match op {
        0x60..=0x62 => unpack(a, b, w, 1 << (op & 3), false),
        0x68..=0x6A => unpack(a, b, w, 1 << (op & 3), true),
        0x6C if w == 16 => unpack(a, b, w, 8, false),
        0x6D if w == 16 => unpack(a, b, w, 8, true),
        0x63 => pack(a, b, w, 2, true),
        0x67 => pack(a, b, w, 2, false),
        0x6B => pack(a, b, w, 4, true),
        0x64 => lanes8(a, b, |a, b| all8(a as i8 > b as i8)),
        0x65 => lanes16(a, b, |a, b| all16(a as i16 > b as i16)),
        0x66 => lanes32(a, b, |a, b| all32(a as i32 > b as i32)),
        0x74 => lanes8(a, b, |a, b| all8(a == b)),
        0x75 => lanes16(a, b, |a, b| all16(a == b)),
        0x76 => lanes32(a, b, |a, b| all32(a == b)),
        0xD1..=0xD3 => shift_lanes(a, b as u64, 1 << (op & 3), 0),
        0xE1 | 0xE2 => shift_lanes(a, b as u64, 1 << (op & 3), 1),
        0xF1..=0xF3 => shift_lanes(a, b as u64, 1 << (op & 3), 2),
        0xD4 => lanes64(a, b, u64::wrapping_add),
        0xD5 => lanes16(a, b, u16::wrapping_mul),
        0xD8 => lanes8(a, b, u8::saturating_sub),
        0xD9 => lanes16(a, b, u16::saturating_sub),
        0xDA => lanes8(a, b, u8::min),
        0xDB => a & b,
        0xDC => lanes8(a, b, u8::saturating_add),
        0xDD => lanes16(a, b, u16::saturating_add),
        0xDE => lanes8(a, b, u8::max),
        0xDF => !a & b,
        0xE0 => lanes8(a, b, |a, b| ((a as u16 + b as u16 + 1) >> 1) as u8),
        0xE3 => lanes16(a, b, |a, b| ((a as u32 + b as u32 + 1) >> 1) as u16),
        0xE4 => lanes16(a, b, |a, b| ((a as u32 * b as u32) >> 16) as u16),
        0xE5 => lanes16(a, b, mulh),
        0xE8 => lanes8(a, b, |a, b| (a as i8).saturating_sub(b as i8) as u8),
        0xE9 => lanes16(a, b, |a, b| (a as i16).saturating_sub(b as i16) as u16),
        0xEA => lanes16(a, b, |a, b| (a as i16).min(b as i16) as u16),
        0xEB => a | b,
        0xEC => lanes8(a, b, |a, b| (a as i8).saturating_add(b as i8) as u8),
        0xED => lanes16(a, b, |a, b| (a as i16).saturating_add(b as i16) as u16),
        0xEE => lanes16(a, b, |a, b| (a as i16).max(b as i16) as u16),
        0xEF => a ^ b,
        0xF4 => lanes64(a, b, |a, b| (a as u32 as u64) * (b as u32 as u64)),
        0xF5 => lanes32(a, b, |a, b| {
            let m = |x: u32, y: u32| x as u16 as i16 as i32 * y as u16 as i16 as i32;
            m(a, b).wrapping_add(m(a >> 16, b >> 16)) as u32
        }),
        0xF6 => {
            let (a, b) = (a.to_le_bytes(), b.to_le_bytes());
            let sum = |r: std::ops::Range<usize>| r.map(|i| a[i].abs_diff(b[i]) as u64).sum();
            join64([sum(0..8), sum(8..16)])
        }
        0xF8 => lanes8(a, b, u8::wrapping_sub),
        0xF9 => lanes16(a, b, u16::wrapping_sub),
        0xFA => lanes32(a, b, u32::wrapping_sub),
        0xFB => lanes64(a, b, u64::wrapping_sub),
        0xFC => lanes8(a, b, u8::wrapping_add),
        0xFD => lanes16(a, b, u16::wrapping_add),
        0xFE => lanes32(a, b, u32::wrapping_add),
        _ => return None,
    })
}

/// SSSE3 (0F 38 00-0B, 1C-1E) on `w` bytes.
fn ssse3(op: u8, a: u128, b: u128, w: usize) -> Option<u128> {
    let words = |f: &dyn Fn(i16, i16) -> i16| {
        let s = concat(a, b, w);
        let mut r = [0; 16];
        for i in 0..w / 2 {
            let g = |k: usize| i16::from_le_bytes([s[2 * k], s[2 * k + 1]]);
            r[2 * i..2 * i + 2].copy_from_slice(&f(g(2 * i), g(2 * i + 1)).to_le_bytes());
        }
        u128::from_le_bytes(r)
    };
    let dwords = |f: &dyn Fn(i32, i32) -> i32| {
        let s = concat(a, b, w);
        let mut r = [0; 16];
        for i in 0..w / 4 {
            let g = |k: usize| i32::from_le_bytes(s[4 * k..4 * k + 4].try_into().unwrap());
            r[4 * i..4 * i + 4].copy_from_slice(&f(g(2 * i), g(2 * i + 1)).to_le_bytes());
        }
        u128::from_le_bytes(r)
    };
    Some(match op {
        0x00 => {
            let s = a.to_le_bytes();
            lanes8(b, 0, |c, _| {
                if c & 0x80 != 0 {
                    0
                } else {
                    s[c as usize & (w - 1)]
                }
            })
        }
        0x01 => words(&i16::wrapping_add),
        0x02 => dwords(&i32::wrapping_add),
        0x03 => words(&i16::saturating_add),
        0x04 => lanes16(a, b, |a, b| {
            let m = |x: u16, y: u16| x as u8 as i32 * y as u8 as i8 as i32;
            (m(a, b) + m(a >> 8, b >> 8)).clamp(-32768, 32767) as u16
        }),
        0x05 => words(&i16::wrapping_sub),
        0x06 => dwords(&i32::wrapping_sub),
        0x07 => words(&i16::saturating_sub),
        0x08 => lanes8(a, b, |a, b| {
            (a as i8).wrapping_mul((b as i8).signum()) as u8
        }),
        0x09 => lanes16(a, b, |a, b| {
            (a as i16).wrapping_mul((b as i16).signum()) as u16
        }),
        0x0A => lanes32(a, b, |a, b| {
            (a as i32).wrapping_mul((b as i32).signum()) as u32
        }),
        0x0B => lanes16(a, b, |a, b| {
            (((a as i16 as i32 * b as i16 as i32) >> 14) + 1 >> 1) as u16
        }),
        0x1C => lanes8(b, 0, |a, _| (a as i8).unsigned_abs()),
        0x1D => lanes16(b, 0, |a, _| (a as i16).unsigned_abs()),
        0x1E => lanes32(b, 0, |a, _| (a as i32).unsigned_abs()),
        _ => return None,
    })
}

/// PMOVSX and PMOVZX: `kind` 0..=5 are BW BD BQ WD WQ DQ.
fn widen(v: u128, kind: u8, signed: bool) -> u128 {
    let (from, to) = [(1, 2), (1, 4), (1, 8), (2, 4), (2, 8), (4, 8)][kind as usize];
    let mut r = 0;
    for i in 0..16 / to {
        let x = (v >> (8 * from * i)) as u64 & mask(from);
        let x = if signed { sign_extend(x, from) } else { x };
        r |= ((x & mask(to)) as u128) << (8 * to * i);
    }
    r
}

/// Rounds as `mode` says: 0 nearest even, 1 down, 2 up, 3 towards zero.
fn round(v: f64, mode: u32) -> f64 {
    match mode & 3 {
        0 => v.round_ties_even(),
        1 => v.floor(),
        2 => v.ceil(),
        _ => v.trunc(),
    }
}

fn to_int(v: f64, mode: u32, wide: bool) -> u64 {
    let r = round(v, mode);
    if wide {
        if r >= -9223372036854775808.0 && r < 9223372036854775808.0 {
            r as i64 as u64
        } else {
            1 << 63
        }
    } else if (-2147483648.0..2147483648.0).contains(&r) {
        r as i32 as u32 as u64
    } else {
        0x8000_0000
    }
}

/// Integer to floating point, rounding as `fpcr` says.
fn int_to_f64(v: i64, fpcr: u64) -> u64 {
    if fpcr == 0 {
        return (v as f64).to_bits();
    }
    let r: f64;
    // SAFETY: as in `host_op`.
    unsafe {
        asm!("mrs {old}, fpcr", "msr fpcr, {cr}", "scvtf {r:d}, {a:x}", "msr fpcr, {old}",
             old = out(reg) _, cr = in(reg) fpcr, r = lateout(vreg) r, a = in(reg) v,
             options(nomem, nostack))
    };
    r.to_bits()
}

fn int_to_f32(v: i64, fpcr: u64) -> u32 {
    if fpcr == 0 {
        return (v as f32).to_bits();
    }
    let r: f32;
    // SAFETY: as in `host_op`.
    unsafe {
        asm!("mrs {old}, fpcr", "msr fpcr, {cr}", "scvtf {r:s}, {a:x}", "msr fpcr, {old}",
             old = out(reg) _, cr = in(reg) fpcr, r = lateout(vreg) r, a = in(reg) v,
             options(nomem, nostack))
    };
    r.to_bits()
}

fn narrow(v: u64, fpcr: u64) -> u32 {
    let f = f64::from_bits(v);
    if f.is_nan() {
        return (v >> 32) as u32 & 0x8000_0000 | 0x7FC0_0000 | (v >> 29) as u32 & 0x3F_FFFF;
    }
    if fpcr == 0 {
        return (f as f32).to_bits();
    }
    let r: f32;
    // SAFETY: as in `host_op`.
    unsafe {
        asm!("mrs {old}, fpcr", "msr fpcr, {cr}", "fcvt {r:s}, {a:d}", "msr fpcr, {old}",
             old = out(reg) _, cr = in(reg) fpcr, r = lateout(vreg) r, a = in(vreg) f,
             options(nomem, nostack))
    };
    r.to_bits()
}

fn widen_float(v: u32) -> u64 {
    let f = f32::from_bits(v);
    if f.is_nan() {
        return (v as u64 & 0x8000_0000) << 32
            | 0x7FF8_0000_0000_0000
            | (v as u64 & 0x7F_FFFF) << 29;
    }
    (f as f64).to_bits()
}

/// CMPPS and the like: predicate 0..=7.
fn compare(p: u8, a: f64, b: f64) -> bool {
    let r = match p & 3 {
        0 => a == b,
        1 => a < b,
        2 => a <= b,
        _ => a.is_nan() || b.is_nan(),
    };
    r ^ (p & 4 != 0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Prefix {
    None,
    P66,
    F3,
    F2,
}

impl Interpreter {
    pub(super) fn sse_check(&self) -> R<()> {
        if self.cr0 & CR0_EM != 0 || self.cr4 & CR4_OSFXSR == 0 {
            return Err(undefined());
        }
        if self.cr0 & CR0_TS != 0 {
            return Err(fault(7, 0));
        }
        Ok(())
    }

    /// The host's floating-point control for MXCSR: 0 when it is the usual.
    #[inline(always)]
    pub(super) fn fpcr(&self) -> u64 {
        let m = self.mxcsr;
        // Down is 1 and up 2 here, the other way round on ARM.
        let rc = [0u64, 2, 1, 3][(m >> 13 & 3) as usize];
        rc << 22 | ((m & 0x8040 != 0) as u64) << 24
    }

    /// Operands as MXCSR.DAZ wants them: tiny numbers are zeros.
    #[inline(always)]
    fn daz(&self, v: u128, wide: bool) -> u128 {
        if self.mxcsr & 0x40 == 0 {
            v
        } else if wide {
            lanes64(v, 0, |v, _| if v << 1 >> 53 == 0 { v & 1 << 63 } else { v })
        } else {
            lanes32(v, 0, |v, _| if v << 1 >> 24 == 0 { v & 1 << 31 } else { v })
        }
    }

    fn rounding(&self) -> u32 {
        self.mxcsr >> 13 & 3
    }

    fn get_xmm(&mut self, rm: Operand) -> R<u128> {
        match rm {
            Operand::Reg(r) => Ok(self.xmm[r]),
            Operand::Mem { seg, off } => self.ld128(seg, off),
        }
    }

    /// The low `n` bytes of an XMM register or memory.
    fn get_low(&mut self, rm: Operand, n: u32) -> R<u64> {
        match rm {
            Operand::Reg(r) => Ok(self.xmm[r] as u64 & mask(n)),
            Operand::Mem { seg, off } => self.ld(seg, off, n),
        }
    }

    fn get_mm(&mut self, rm: Operand) -> R<u128> {
        match rm {
            Operand::Reg(r) => Ok(self.fpu.mm(r & 7) as u128),
            Operand::Mem { seg, off } => Ok(self.ld(seg, off, 8)? as u128),
        }
    }

    fn set_low(&mut self, r: usize, n: u32, v: u64) {
        let m = mask(n) as u128;
        self.xmm[r] = self.xmm[r] & !m | v as u128 & m;
    }

    pub(super) fn simd(&mut self, op: u8) -> R<()> {
        use Prefix::*;
        let p = match self.rep {
            Rep::Repe => F3,
            Rep::Repne => F2,
            Rep::None if self.op66 => P66,
            Rep::None => None,
        };
        // MMX: the integer operations without a prefix.
        let mmx = p == None
            && matches!(op, 0x60..=0x6B | 0x6E..=0x77 | 0x7E | 0x7F | 0xC4 | 0xC5 | 0xD1..=0xFE)
            || op == 0xD6 && p != P66
            || op == 0xE7 && p == None;
        if op == 0x77 {
            if p != None {
                return Err(undefined());
            }
            self.mmx_check()?;
            self.fpu.empty_mmx();
            return Ok(());
        }
        if mmx {
            self.mmx_check()?;
        } else if op != 0x38 && op != 0x3A {
            self.sse_check()?;
        }
        let gpr = if self.osz == 8 { 8 } else { 4 };
        match op {
            0x10 | 0x11 => {
                let (reg, rm) = self.modrm(0)?;
                let n = match p {
                    F3 => 4,
                    F2 => 8,
                    _ => 16,
                };
                if op == 0x10 {
                    if n == 16 {
                        self.xmm[reg] = self.get_xmm(rm)?;
                    } else if let Operand::Reg(r) = rm {
                        self.set_low(reg, n, self.xmm[r] as u64);
                    } else {
                        self.xmm[reg] = self.get_low(rm, n)? as u128;
                    }
                } else {
                    match rm {
                        Operand::Reg(r) if n == 16 => self.xmm[r] = self.xmm[reg],
                        Operand::Reg(r) => self.set_low(r, n, self.xmm[reg] as u64),
                        Operand::Mem { seg, off } if n == 16 => {
                            self.st128(seg, off, self.xmm[reg])?
                        }
                        Operand::Mem { seg, off } => {
                            self.st(seg, off, n, self.xmm[reg] as u64 & mask(n))?
                        }
                    }
                }
            }
            0x12 | 0x16 if matches!(p, F3 | F2) => {
                // MOVSLDUP MOVSHDUP MOVDDUP
                let (reg, rm) = self.modrm(0)?;
                if p == F2 {
                    let v = self.get_low(rm, 8)?;
                    self.xmm[reg] = join64([v, v]);
                } else {
                    let v = split32(self.get_xmm(rm)?);
                    let k = (op == 0x16) as usize;
                    self.xmm[reg] = join32([v[k], v[k], v[k + 2], v[k + 2]]);
                }
            }
            0x12 | 0x16 => {
                let (reg, rm) = self.modrm(0)?;
                let high = op == 0x16;
                let v = match rm {
                    // MOVHLPS and MOVLHPS.
                    Operand::Reg(r) if p == None => split64(self.xmm[r])[!high as usize],
                    Operand::Reg(_) => return Err(undefined()),
                    Operand::Mem { seg, off } => self.ld(seg, off, 8)?,
                };
                let mut x = split64(self.xmm[reg]);
                x[high as usize] = v;
                self.xmm[reg] = join64(x);
            }
            0x13 | 0x17 => {
                let (reg, rm) = self.modrm(0)?;
                let (seg, off) = Self::mem_only(rm)?;
                self.st(seg, off, 8, split64(self.xmm[reg])[(op == 0x17) as usize])?;
            }
            0x14 | 0x15 => {
                let (reg, rm) = self.modrm(0)?;
                let b = self.get_xmm(rm)?;
                let e = if p == P66 { 8 } else { 4 };
                self.xmm[reg] = unpack(self.xmm[reg], b, 16, e, op == 0x15);
            }
            0x28 | 0x6F if op == 0x28 || p != None => {
                let (reg, rm) = self.modrm(0)?;
                self.xmm[reg] = self.get_xmm(rm)?;
            }
            0xF0 if p == F2 => {
                let (reg, rm) = self.modrm(0)?;
                self.xmm[reg] = self.get_xmm(rm)?;
            }
            0x29 | 0x2B | 0x7F | 0xE7 if !mmx => {
                let (reg, rm) = self.modrm(0)?;
                match rm {
                    Operand::Reg(r) => self.xmm[r] = self.xmm[reg],
                    Operand::Mem { seg, off } => self.st128(seg, off, self.xmm[reg])?,
                }
            }
            0x6F => {
                let (reg, rm) = self.modrm(0)?;
                let v = self.get_mm(rm)?;
                self.fpu.set_mm(reg & 7, v as u64);
            }
            0x7F | 0xE7 => {
                let (reg, rm) = self.modrm(0)?;
                let v = self.fpu.mm(reg & 7);
                match rm {
                    Operand::Reg(r) => self.fpu.set_mm(r & 7, v),
                    Operand::Mem { seg, off } => self.st(seg, off, 8, v)?,
                }
            }
            0x2A => {
                let (reg, rm) = self.modrm(0)?;
                if matches!(p, None | P66) {
                    self.mmx_check()?;
                    let v = self.get_mm(rm)? as u64;
                    let (lo, hi) = (v as i32, (v >> 32) as i32);
                    if p == P66 {
                        self.xmm[reg] = join64([(lo as f64).to_bits(), (hi as f64).to_bits()]);
                    } else {
                        let cr = self.fpcr();
                        let r = int_to_f32(lo as i64, cr) as u64
                            | (int_to_f32(hi as i64, cr) as u64) << 32;
                        self.set_low(reg, 8, r);
                    }
                    return Ok(());
                }
                let v = sign_extend(self.get(rm, gpr)?, gpr) as i64;
                if p == F2 {
                    self.set_low(reg, 8, int_to_f64(v, self.fpcr()));
                } else {
                    self.set_low(reg, 4, int_to_f32(v, self.fpcr()) as u64);
                }
            }
            0x2C | 0x2D => {
                let (reg, rm) = self.modrm(0)?;
                let mode = if op == 0x2C { 3 } else { self.rounding() };
                if matches!(p, None | P66) {
                    self.mmx_check()?;
                    let v = if p == P66 {
                        let v = self.get_xmm(rm)?;
                        split64(self.daz(v, true)).map(f64::from_bits)
                    } else {
                        let v = self.get_low(rm, 8)? as u128;
                        let v = self.daz(v, false) as u64;
                        [v as u32, (v >> 32) as u32].map(|v| f32::from_bits(v) as f64)
                    };
                    let r = to_int(v[0], mode, false) | to_int(v[1], mode, false) << 32;
                    self.fpu.set_mm(reg & 7, r);
                    return Ok(());
                }
                let v = if p == F2 {
                    let v = self.get_low(rm, 8)? as u128;
                    f64::from_bits(self.daz(v, true) as u64)
                } else {
                    let v = self.get_low(rm, 4)? as u128;
                    f32::from_bits(self.daz(v, false) as u32) as f64
                };
                self.set_reg(reg, gpr, to_int(v, mode, gpr == 8));
            }
            0x2E | 0x2F => {
                let (reg, rm) = self.modrm(0)?;
                let wide = p == P66;
                let b = self.get_low(rm, if wide { 8 } else { 4 })? as u128;
                let number = |v: u128| {
                    let v = self.daz(v, wide);
                    if wide {
                        f64::from_bits(v as u64)
                    } else {
                        f32::from_bits(v as u32) as f64
                    }
                };
                let (a, b) = (number(self.xmm[reg]), number(b));
                self.flags = self.flags & !STATUS
                    | match a.partial_cmp(&b) {
                        Option::None => ZF | PF | CF,
                        Some(std::cmp::Ordering::Less) => CF,
                        Some(std::cmp::Ordering::Equal) => ZF,
                        Some(std::cmp::Ordering::Greater) => 0,
                    };
            }
            0x38 => return self.three_byte_38(p),
            0x3A => return self.three_byte_3a(p),
            0x50 => {
                let (reg, rm) = self.modrm(0)?;
                let Operand::Reg(r) = rm else {
                    return Err(undefined());
                };
                let x = self.xmm[r];
                let v = if p == P66 {
                    (x >> 63 & 1 | x >> 126 & 2) as u64
                } else {
                    (0..4).fold(0, |v, i| v | (x >> (31 + 32 * i) & 1) as u64 * (1 << i))
                };
                self.set_reg(reg, 4, v);
            }
            0x51 | 0x58 | 0x59 | 0x5C..=0x5F => {
                let kind = match op {
                    0x51 => 6,
                    0x58 => 0,
                    0x59 => 1,
                    0x5C => 2,
                    0x5D => 3,
                    0x5E => 4,
                    _ => 5,
                };
                let (reg, rm) = self.modrm(0)?;
                let cr = self.fpcr();
                let wide = matches!(p, P66 | F2);
                let a = self.daz(self.xmm[reg], wide);
                match p {
                    None => {
                        let b = self.get_xmm(rm)?;
                        let b = self.daz(b, wide);
                        self.xmm[reg] = lanes32(a, b, |a, b| op32(kind, a, b, cr));
                    }
                    P66 => {
                        let b = self.get_xmm(rm)?;
                        let b = self.daz(b, wide);
                        self.xmm[reg] = lanes64(a, b, |a, b| op64(kind, a, b, cr));
                    }
                    F3 => {
                        let b = self.get_low(rm, 4)? as u128;
                        let b = self.daz(b, wide) as u32;
                        self.set_low(reg, 4, op32(kind, a as u32, b, cr) as u64);
                    }
                    F2 => {
                        let b = self.get_low(rm, 8)? as u128;
                        let b = self.daz(b, wide) as u64;
                        self.set_low(reg, 8, op64(kind, a as u64, b, cr));
                    }
                }
            }
            0x52 | 0x53 => {
                let (reg, rm) = self.modrm(0)?;
                let f = |v: u32| {
                    let x = f32::from_bits(v);
                    if x.is_nan() {
                        return v | 0x0040_0000;
                    }
                    let r = if op == 0x52 { 1.0 / x.sqrt() } else { 1.0 / x };
                    if r.is_nan() { 0xFFC0_0000 } else { r.to_bits() }
                };
                if p == F3 {
                    let v = self.get_low(rm, 4)? as u128;
                    let v = self.daz(v, false) as u32;
                    self.set_low(reg, 4, f(v) as u64);
                } else {
                    let v = self.get_xmm(rm)?;
                    let v = self.daz(v, false);
                    self.xmm[reg] = lanes32(v, 0, |a, _| f(a));
                }
            }
            0x54..=0x57 => {
                let (reg, rm) = self.modrm(0)?;
                let b = self.get_xmm(rm)?;
                let a = self.xmm[reg];
                self.xmm[reg] = match op {
                    0x54 => a & b,
                    0x55 => !a & b,
                    0x56 => a | b,
                    _ => a ^ b,
                };
            }
            0x5A => {
                let (reg, rm) = self.modrm(0)?;
                let cr = self.fpcr();
                match p {
                    None => {
                        let v = self.get_low(rm, 8)? as u128;
                        let v = self.daz(v, false) as u64;
                        self.xmm[reg] =
                            join64([widen_float(v as u32), widen_float((v >> 32) as u32)]);
                    }
                    P66 => {
                        let v = split64(self.get_xmm(rm)?).map(|v| narrow(v, cr) as u64);
                        self.xmm[reg] = (v[0] | v[1] << 32) as u128;
                    }
                    F3 => {
                        let v = self.get_low(rm, 4)? as u128;
                        let v = self.daz(v, false);
                        self.set_low(reg, 8, widen_float(v as u32));
                    }
                    F2 => {
                        let v = self.get_low(rm, 8)?;
                        self.set_low(reg, 4, narrow(v, cr) as u64);
                    }
                }
            }
            0x5B => {
                let (reg, rm) = self.modrm(0)?;
                let v = self.get_xmm(rm)?;
                let v = if p == None { v } else { self.daz(v, false) };
                let mode = if p == F3 { 3 } else { self.rounding() };
                let cr = self.fpcr();
                self.xmm[reg] = lanes32(v, 0, |v, _| {
                    if p == None {
                        int_to_f32(v as i32 as i64, cr)
                    } else {
                        to_int(f32::from_bits(v) as f64, mode, false) as u32
                    }
                });
            }
            0xE6 => {
                let (reg, rm) = self.modrm(0)?;
                if p == F3 {
                    let v = self.get_low(rm, 8)?;
                    self.xmm[reg] = join64([
                        (v as i32 as f64).to_bits(),
                        ((v >> 32) as i32 as f64).to_bits(),
                    ]);
                } else {
                    let mode = if p == P66 { 3 } else { self.rounding() };
                    let v = self.get_xmm(rm)?;
                    let v =
                        split64(self.daz(v, true)).map(|v| to_int(f64::from_bits(v), mode, false));
                    self.xmm[reg] = (v[0] | v[1] << 32) as u128;
                }
            }
            0x6E => {
                let (reg, rm) = self.modrm(0)?;
                let v = self.get(rm, gpr)?;
                if mmx {
                    self.fpu.set_mm(reg & 7, v);
                } else {
                    self.xmm[reg] = v as u128;
                }
            }
            0x7E if p == F3 => {
                let (reg, rm) = self.modrm(0)?;
                self.xmm[reg] = self.get_low(rm, 8)? as u128;
            }
            0x7E => {
                let (reg, rm) = self.modrm(0)?;
                let v = if mmx {
                    self.fpu.mm(reg & 7)
                } else {
                    self.xmm[reg] as u64
                };
                self.set(rm, gpr, v & mask(gpr))?;
            }
            0x70 => {
                let (reg, rm) = self.modrm(1)?;
                let v = if mmx {
                    self.get_mm(rm)?
                } else {
                    self.get_xmm(rm)?
                };
                let i = self.fetch(1)? as usize;
                let pick = |k: usize| i >> (2 * k) & 3;
                if p == P66 {
                    let s = split32(v);
                    self.xmm[reg] = join32(std::array::from_fn(|k| s[pick(k)]));
                    return Ok(());
                }
                let s = split16(v);
                let at = if p == F3 { 4 } else { 0 };
                let r = join16(std::array::from_fn(|k| {
                    if (at..at + 4).contains(&k) {
                        s[at + pick(k - at)]
                    } else {
                        s[k]
                    }
                }));
                if mmx {
                    self.fpu.set_mm(reg & 7, r as u64);
                } else {
                    self.xmm[reg] = r;
                }
            }
            0x71..=0x73 => {
                let (sub, rm) = self.modrm(1)?;
                let Operand::Reg(r) = rm else {
                    return Err(undefined());
                };
                let count = self.fetch(1)?;
                let e = 1 << (op & 3);
                let v = if mmx {
                    self.fpu.mm(r & 7) as u128
                } else {
                    self.xmm[r]
                };
                let bytes = 8 * count.min(16) as u32;
                let v = match sub & 7 {
                    2 => shift_lanes(v, count, e, 0),
                    4 if e != 8 => shift_lanes(v, count, e, 1),
                    6 => shift_lanes(v, count, e, 2),
                    3 if e == 8 && !mmx => v.checked_shr(bytes).unwrap_or(0),
                    7 if e == 8 && !mmx => v.checked_shl(bytes).unwrap_or(0),
                    _ => return Err(undefined()),
                };
                if mmx {
                    self.fpu.set_mm(r & 7, v as u64);
                } else {
                    self.xmm[r] = v;
                }
            }
            0x7C | 0x7D | 0xD0 if matches!(p, P66 | F2) => {
                // HADD HSUB ADDSUB
                let (reg, rm) = self.modrm(0)?;
                let b = self.get_xmm(rm)?;
                let a = self.xmm[reg];
                let cr = self.fpcr();
                self.xmm[reg] = if p == P66 {
                    let (a, b) = (split64(a), split64(b));
                    join64(if op == 0xD0 {
                        [op64(2, a[0], b[0], cr), op64(0, a[1], b[1], cr)]
                    } else {
                        let k = if op == 0x7C { 0 } else { 2 };
                        [op64(k, a[0], a[1], cr), op64(k, b[0], b[1], cr)]
                    })
                } else {
                    let (a, b) = (split32(a), split32(b));
                    join32(if op == 0xD0 {
                        std::array::from_fn(|i| {
                            op32(if i & 1 == 0 { 2 } else { 0 }, a[i], b[i], cr)
                        })
                    } else {
                        let k = if op == 0x7C { 0 } else { 2 };
                        [
                            op32(k, a[0], a[1], cr),
                            op32(k, a[2], a[3], cr),
                            op32(k, b[0], b[1], cr),
                            op32(k, b[2], b[3], cr),
                        ]
                    })
                };
            }
            0xC2 => {
                let (reg, rm) = self.modrm(1)?;
                let single = |v: u32| f32::from_bits(v) as f64;
                let wide = matches!(p, P66 | F2);
                let a = self.daz(self.xmm[reg], wide);
                match p {
                    None | P66 => {
                        let b = self.get_xmm(rm)?;
                        let b = self.daz(b, wide);
                        let k = self.fetch(1)? as u8;
                        self.xmm[reg] = if p == None {
                            lanes32(a, b, |a, b| all32(compare(k, single(a), single(b))))
                        } else {
                            lanes64(a, b, |a, b| {
                                all64(compare(k, f64::from_bits(a), f64::from_bits(b)))
                            })
                        };
                    }
                    F3 => {
                        let b = self.get_low(rm, 4)? as u128;
                        let b = self.daz(b, wide) as u32;
                        let k = self.fetch(1)? as u8;
                        let r = all32(compare(k, single(a as u32), single(b)));
                        self.set_low(reg, 4, r as u64);
                    }
                    F2 => {
                        let b = self.get_low(rm, 8)? as u128;
                        let b = self.daz(b, wide) as u64;
                        let k = self.fetch(1)? as u8;
                        let r = all64(compare(k, f64::from_bits(a as u64), f64::from_bits(b)));
                        self.set_low(reg, 8, r);
                    }
                }
            }
            0xC4 => {
                let (reg, rm) = self.modrm(1)?;
                let v = match rm {
                    Operand::Reg(r) => self.regs[r] & 0xFFFF,
                    Operand::Mem { seg, off } => self.ld(seg, off, 2)?,
                };
                let i = self.fetch(1)? as usize & if mmx { 3 } else { 7 };
                if mmx {
                    let m = self.fpu.mm(reg & 7);
                    self.fpu
                        .set_mm(reg & 7, m & !(0xFFFF << (16 * i)) | v << (16 * i));
                } else {
                    let m = 0xFFFFu128 << (16 * i);
                    self.xmm[reg] = self.xmm[reg] & !m | (v as u128) << (16 * i);
                }
            }
            0xC5 => {
                let (reg, rm) = self.modrm(1)?;
                let Operand::Reg(r) = rm else {
                    return Err(undefined());
                };
                let i = self.fetch(1)? as usize;
                let v = if mmx {
                    self.fpu.mm(r & 7) >> (16 * (i & 3))
                } else {
                    (self.xmm[r] >> (16 * (i & 7))) as u64
                };
                self.set_reg(reg, 4, v & 0xFFFF);
            }
            0xC6 => {
                let (reg, rm) = self.modrm(1)?;
                let b = self.get_xmm(rm)?;
                let i = self.fetch(1)? as usize;
                if p == P66 {
                    let (a, b) = (split64(self.xmm[reg]), split64(b));
                    self.xmm[reg] = join64([a[i & 1], b[i >> 1 & 1]]);
                } else {
                    let (a, b) = (split32(self.xmm[reg]), split32(b));
                    self.xmm[reg] = join32([a[i & 3], a[i >> 2 & 3], b[i >> 4 & 3], b[i >> 6 & 3]]);
                }
            }
            0xD6 => {
                let (reg, rm) = self.modrm(0)?;
                match (p, rm) {
                    (P66, Operand::Reg(r)) => self.xmm[r] = self.xmm[reg] as u64 as u128,
                    (P66, Operand::Mem { seg, off }) => {
                        self.st(seg, off, 8, self.xmm[reg] as u64)?
                    }
                    // MOVQ2DQ and MOVDQ2Q.
                    (F3, Operand::Reg(r)) => self.xmm[reg] = self.fpu.mm(r & 7) as u128,
                    (F2, Operand::Reg(r)) => self.fpu.set_mm(reg & 7, self.xmm[r] as u64),
                    _ => return Err(undefined()),
                }
            }
            0xD7 => {
                let (reg, rm) = self.modrm(0)?;
                let Operand::Reg(r) = rm else {
                    return Err(undefined());
                };
                let v = if mmx {
                    self.fpu.mm(r & 7) as u128
                } else {
                    self.xmm[r]
                };
                let b = v.to_le_bytes();
                let r = (0..16).fold(0u64, |m, i| m | ((b[i] >> 7) as u64) << i);
                self.set_reg(reg, 4, r);
            }
            0xF7 => {
                // MASKMOVQ and MASKMOVDQU: to DS:rDI.
                let (reg, rm) = self.modrm(0)?;
                let Operand::Reg(r) = rm else {
                    return Err(undefined());
                };
                let (v, m, w) = if mmx {
                    (self.fpu.mm(reg & 7) as u128, self.fpu.mm(r & 7) as u128, 8)
                } else {
                    (self.xmm[reg], self.xmm[r], 16)
                };
                let (v, m) = (v.to_le_bytes(), m.to_le_bytes());
                let seg = self.data_seg(DS);
                let di = self.regs[DI];
                for i in 0..w {
                    if m[i] & 0x80 != 0 {
                        let off = di.wrapping_add(i as u64) & mask(self.asz);
                        self.st(seg, off, 1, v[i] as u64)?;
                    }
                }
            }
            0x60..=0x6D | 0x74..=0x76 | 0xD1..=0xFE if mmx || p == P66 => {
                let (reg, rm) = self.modrm(0)?;
                if mmx {
                    let b = self.get_mm(rm)?;
                    let a = self.fpu.mm(reg & 7) as u128;
                    let r = packed(op, a, b, 8).ok_or_else(undefined)?;
                    self.fpu.set_mm(reg & 7, r as u64);
                } else {
                    let b = self.get_xmm(rm)?;
                    self.xmm[reg] = packed(op, self.xmm[reg], b, 16).ok_or_else(undefined)?;
                }
            }
            _ => return Err(undefined()),
        }
        Ok(())
    }

    fn three_byte_38(&mut self, p: Prefix) -> R<()> {
        let op = self.fetch(1)? as u8;
        if p == Prefix::F2 && matches!(op, 0xF0 | 0xF1) {
            // CRC32
            let n = if op == 0xF0 { 1 } else { self.osz };
            let (reg, rm) = self.modrm(0)?;
            let v = self.get(rm, n)?;
            let mut c = self.regs[reg] as u32;
            for b in &v.to_le_bytes()[..n as usize] {
                c ^= *b as u32;
                for _ in 0..8 {
                    c = c >> 1 ^ if c & 1 != 0 { 0x82F6_3B78 } else { 0 };
                }
            }
            self.set_reg(reg, 4, c as u64);
            return Ok(());
        }
        if matches!(op, 0x00..=0x0B | 0x1C..=0x1E) && p == Prefix::None {
            self.mmx_check()?;
            let (reg, rm) = self.modrm(0)?;
            let b = self.get_mm(rm)?;
            let a = self.fpu.mm(reg & 7) as u128;
            let r = ssse3(op, a, b, 8).ok_or_else(undefined)?;
            self.fpu.set_mm(reg & 7, r as u64);
            return Ok(());
        }
        if p != Prefix::P66 {
            return Err(undefined());
        }
        self.sse_check()?;
        let (reg, rm) = self.modrm(0)?;
        let a = self.xmm[reg];
        if let 0x20..=0x25 | 0x30..=0x35 = op {
            let n = [8, 4, 2, 8, 4, 8][op as usize & 7];
            let v = self.get_low(rm, n)?;
            self.xmm[reg] = widen(v as u128, op & 7, op < 0x30);
            return Ok(());
        }
        let b = self.get_xmm(rm)?;
        let select = self.xmm[0];
        self.xmm[reg] = match op {
            0x10 => {
                let m = lanes8(select, 0, |m, _| all8(m & 0x80 != 0));
                a & !m | b & m
            }
            0x14 => {
                let m = lanes32(select, 0, |m, _| all32(m >> 31 != 0));
                a & !m | b & m
            }
            0x15 => {
                let m = lanes64(select, 0, |m, _| all64(m >> 63 != 0));
                a & !m | b & m
            }
            0x17 => {
                // PTEST
                self.flags &= !STATUS;
                self.set_flag(ZF, a & b == 0);
                self.set_flag(CF, !a & b == 0);
                return Ok(());
            }
            0x28 => lanes64(a, b, |a, b| (a as i32 as i64 * b as i32 as i64) as u64),
            0x29 => lanes64(a, b, |a, b| all64(a == b)),
            0x2A => b,
            0x2B => pack(a, b, 16, 4, false),
            0x37 => lanes64(a, b, |a, b| all64(a as i64 > b as i64)),
            0x38 => lanes8(a, b, |a, b| (a as i8).min(b as i8) as u8),
            0x39 => lanes32(a, b, |a, b| (a as i32).min(b as i32) as u32),
            0x3A => lanes16(a, b, u16::min),
            0x3B => lanes32(a, b, u32::min),
            0x3C => lanes8(a, b, |a, b| (a as i8).max(b as i8) as u8),
            0x3D => lanes32(a, b, |a, b| (a as i32).max(b as i32) as u32),
            0x3E => lanes16(a, b, u16::max),
            0x3F => lanes32(a, b, u32::max),
            0x40 => lanes32(a, b, u32::wrapping_mul),
            0x41 => {
                let w = split16(b);
                let i = (0..8).min_by_key(|&i| w[i]).unwrap();
                w[i] as u128 | (i as u128) << 16
            }
            _ => ssse3(op, a, b, 16).ok_or_else(undefined)?,
        };
        Ok(())
    }

    fn three_byte_3a(&mut self, p: Prefix) -> R<()> {
        let op = self.fetch(1)? as u8;
        if op == 0x0F && p == Prefix::None {
            self.mmx_check()?;
            let (reg, rm) = self.modrm(1)?;
            let b = self.get_mm(rm)?;
            let i = self.fetch(1)? as u32;
            let wide = (self.fpu.mm(reg & 7) as u128) << 64 | b;
            let r = wide.checked_shr(8 * i).unwrap_or(0) as u64;
            self.fpu.set_mm(reg & 7, r);
            return Ok(());
        }
        if p != Prefix::P66 {
            return Err(undefined());
        }
        self.sse_check()?;
        let (reg, rm) = self.modrm(1)?;
        let a = self.xmm[reg];
        match op {
            0x08..=0x0B => {
                let v = match op {
                    0x0A => self.get_low(rm, 4)? as u128,
                    0x0B => self.get_low(rm, 8)? as u128,
                    _ => self.get_xmm(rm)?,
                };
                let v = self.daz(v, op & 1 != 0);
                let i = self.fetch(1)? as u32;
                let mode = if i & 4 != 0 { self.rounding() } else { i & 3 };
                let r64 = |v: u64| {
                    let f = f64::from_bits(v);
                    if f.is_nan() {
                        v | 1 << 51
                    } else {
                        round(f, mode).to_bits()
                    }
                };
                let r32 = |v: u32| {
                    let f = f32::from_bits(v);
                    if f.is_nan() {
                        v | 1 << 22
                    } else {
                        (round(f as f64, mode) as f32).to_bits()
                    }
                };
                match op {
                    0x08 => self.xmm[reg] = lanes32(v, 0, |v, _| r32(v)),
                    0x09 => self.xmm[reg] = lanes64(v, 0, |v, _| r64(v)),
                    0x0A => self.set_low(reg, 4, r32(v as u32) as u64),
                    _ => self.set_low(reg, 8, r64(v as u64)),
                }
            }
            0x0C..=0x0E => {
                let b = self.get_xmm(rm)?;
                let i = self.fetch(1)? as u32;
                let bits = [32, 64, 16][op as usize - 0x0C];
                let mut m = 0u128;
                for k in 0..128 / bits {
                    if i >> k & 1 != 0 {
                        m |= (u128::MAX >> (128 - bits)) << (bits * k);
                    }
                }
                self.xmm[reg] = a & !m | b & m;
            }
            0x0F => {
                let b = self.get_xmm(rm)?;
                let i = self.fetch(1)? as usize;
                let all = concat(b, a, 16);
                self.xmm[reg] = u128::from_le_bytes(std::array::from_fn(|k| {
                    all.get(k + i).copied().unwrap_or(0)
                }));
            }
            0x14..=0x17 => {
                // PEXTRB PEXTRW PEXTRD/Q EXTRACTPS
                let at = match rm {
                    Operand::Reg(_) => self.fetch(1)?,
                    // The immediate comes before a fault of the write.
                    Operand::Mem { .. } => self.fetch(1)?,
                } as u32;
                let wide = op == 0x16 && self.osz == 8;
                let n = match op {
                    0x14 => 1,
                    0x15 => 2,
                    _ if wide => 8,
                    _ => 4,
                };
                let v = (a >> (8 * n * (at & (16 / n - 1)))) as u64 & mask(n);
                match rm {
                    Operand::Reg(r) => self.set_reg(r, n.max(4), v),
                    Operand::Mem { seg, off } => self.st(seg, off, n, v)?,
                }
            }
            0x20 | 0x22 => {
                // PINSRB PINSRD/Q
                let n = match op {
                    0x20 => 1,
                    _ if self.osz == 8 => 8,
                    _ => 4,
                };
                let v = match rm {
                    Operand::Reg(r) => self.regs[r] & mask(n),
                    Operand::Mem { seg, off } => self.ld(seg, off, n)?,
                };
                let at = 8 * n * (self.fetch(1)? as u32 & (16 / n - 1));
                self.xmm[reg] = a & !((mask(n) as u128) << at) | (v as u128) << at;
            }
            0x21 => {
                // INSERTPS
                let v = match rm {
                    Operand::Reg(r) => split32(self.xmm[r]),
                    Operand::Mem { seg, off } => [self.ld(seg, off, 4)? as u32; 4],
                };
                let i = self.fetch(1)? as usize;
                let mut r = split32(a);
                r[i >> 4 & 3] = v[i >> 6];
                for (k, x) in r.iter_mut().enumerate() {
                    if i >> k & 1 != 0 {
                        *x = 0;
                    }
                }
                self.xmm[reg] = join32(r);
            }
            0x40 | 0x41 => {
                // DPPS DPPD
                let b = self.get_xmm(rm)?;
                let i = self.fetch(1)? as usize;
                let cr = self.fpcr();
                if op == 0x40 {
                    let (a, b) = (split32(a), split32(b));
                    let t: [u32; 4] = std::array::from_fn(|k| {
                        if i >> (4 + k) & 1 != 0 {
                            op32(1, a[k], b[k], cr)
                        } else {
                            0
                        }
                    });
                    let s = op32(0, op32(0, t[0], t[1], cr), op32(0, t[2], t[3], cr), cr);
                    self.xmm[reg] =
                        join32(std::array::from_fn(|k| if i >> k & 1 != 0 { s } else { 0 }));
                } else {
                    let (a, b) = (split64(a), split64(b));
                    let t: [u64; 2] = std::array::from_fn(|k| {
                        if i >> (4 + k) & 1 != 0 {
                            op64(1, a[k], b[k], cr)
                        } else {
                            0
                        }
                    });
                    let s = op64(0, t[0], t[1], cr);
                    self.xmm[reg] =
                        join64(std::array::from_fn(|k| if i >> k & 1 != 0 { s } else { 0 }));
                }
            }
            0x42 => {
                // MPSADBW
                let b = self.get_xmm(rm)?.to_le_bytes();
                let i = self.fetch(1)? as usize;
                let a = a.to_le_bytes();
                let (at, from) = ((i >> 2 & 1) * 4, (i & 3) * 4);
                self.xmm[reg] = join16(std::array::from_fn(|k| {
                    (0..4)
                        .map(|j| a[at + k + j].abs_diff(b[from + j]) as u16)
                        .sum()
                }));
            }
            0x60..=0x63 => {
                let b = self.get_xmm(rm)?;
                let i = self.fetch(1)? as u8;
                self.compare_strings(op, a, b, i);
            }
            _ => return Err(undefined()),
        }
        Ok(())
    }

    /// PCMPESTRM PCMPESTRI PCMPISTRM PCMPISTRI (0F 3A 60-63).
    fn compare_strings(&mut self, op: u8, a: u128, b: u128, i: u8) {
        let words = i & 1 != 0;
        let n = if words { 8 } else { 16 };
        let signed = i & 2 != 0;
        let item = |v: u128, k: usize| -> i32 {
            match (words, signed) {
                (false, false) => (v >> (8 * k)) as u8 as i32,
                (false, true) => (v >> (8 * k)) as i8 as i32,
                (true, false) => (v >> (16 * k)) as u16 as i32,
                (true, true) => (v >> (16 * k)) as i16 as i32,
            }
        };
        let explicit = op < 0x62;
        let length = |v: u128, r: u64| -> usize {
            if explicit {
                let r = if self.osz == 8 {
                    r as i64
                } else {
                    r as i32 as i64
                };
                r.unsigned_abs().min(n as u64) as usize
            } else {
                (0..n).find(|&k| item(v, k) == 0).unwrap_or(n)
            }
        };
        let (la, lb) = (length(a, self.regs[AX]), length(b, self.regs[DX]));
        let mut r = 0u32;
        for j in 0..n {
            let hit = match i >> 2 & 3 {
                // Any of the characters.
                0 => j < lb && (0..la).any(|k| item(a, k) == item(b, j)),
                // In one of the ranges.
                1 => {
                    j < lb
                        && (0..la / 2).any(|k| {
                            item(a, 2 * k) <= item(b, j) && item(b, j) <= item(a, 2 * k + 1)
                        })
                }
                // The same at the same place.
                2 => (j >= la && j >= lb) || (j < la && j < lb && item(a, j) == item(b, j)),
                // The start of the substring.
                _ => (0..la).all(|k| j + k >= n || j + k < lb && item(a, k) == item(b, j + k)),
            };
            r |= (hit as u32) << j;
        }
        let all = (1u32 << n) - 1;
        r = match i >> 4 & 3 {
            1 => !r & all,
            3 => r ^ ((1u32 << lb) - 1) & all,
            _ => r,
        };
        if op & 1 != 0 {
            let at = if r == 0 {
                n as u32
            } else if i & 0x40 != 0 {
                31 - r.leading_zeros()
            } else {
                r.trailing_zeros()
            };
            self.set_reg(CX, 4, at as u64);
        } else if i & 0x40 != 0 {
            self.xmm[0] = (0..n).fold(0u128, |m, k| {
                let one = if words { 0xFFFFu128 } else { 0xFF };
                m | if r >> k & 1 != 0 {
                    one << (k * if words { 16 } else { 8 })
                } else {
                    0
                }
            });
        } else {
            self.xmm[0] = r as u128;
        }
        self.flags &= !STATUS;
        self.set_flag(CF, r != 0);
        self.set_flag(ZF, lb < n);
        self.set_flag(SF, la < n);
        self.set_flag(OF, r & 1 != 0);
    }
}
