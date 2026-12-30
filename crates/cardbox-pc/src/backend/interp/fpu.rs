//! The x87: 80-bit floating point in software, which no ARM processor has.
//! Transcendental functions go through the host's 64-bit ones.

use super::*;
use std::cmp::Ordering as Order;

const IE: u16 = 1;
const ZE: u16 = 4;
const OE: u16 = 8;
const UE: u16 = 16;
const PE: u16 = 32;
const SFAULT: u16 = 64;
const C0: u16 = 1 << 8;
const C1: u16 = 1 << 9;
const C2: u16 = 1 << 10;
const C3: u16 = 1 << 14;

const BIAS: i32 = 16383;
const TOP: u64 = 1 << 63;

/// An 80-bit number: explicit integer bit, exponent with the sign on top.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
struct F80 {
    m: u64,
    e: u16,
}

const INDEFINITE: F80 = F80 {
    m: 3 << 62,
    e: 0xFFFF,
};
const ONE: F80 = F80 { m: TOP, e: 0x3FFF };

impl F80 {
    fn sign(self) -> bool {
        self.e & 0x8000 != 0
    }
    fn exp(self) -> i32 {
        (self.e & 0x7FFF) as i32
    }
    fn zero(sign: bool) -> Self {
        F80 {
            m: 0,
            e: (sign as u16) << 15,
        }
    }
    fn infinity(sign: bool) -> Self {
        F80 {
            m: TOP,
            e: (sign as u16) << 15 | 0x7FFF,
        }
    }
    fn is_zero(self) -> bool {
        self.m == 0 && self.exp() == 0
    }
    fn is_nan(self) -> bool {
        self.exp() == 0x7FFF && self.m << 1 != 0
    }
    fn is_inf(self) -> bool {
        self.exp() == 0x7FFF && self.m << 1 == 0
    }
    /// A signaling NaN, or an encoding that means nothing since the 387.
    fn is_invalid(self) -> bool {
        self.is_nan() && self.m & 1 << 62 == 0 || self.exp() != 0 && self.m & TOP == 0
    }
    fn quiet(self) -> Self {
        F80 {
            m: self.m | 3 << 62,
            ..self
        }
    }
    fn neg(self) -> Self {
        F80 {
            e: self.e ^ 0x8000,
            ..self
        }
    }
    fn abs(self) -> Self {
        F80 {
            e: self.e & 0x7FFF,
            ..self
        }
    }

    /// Exponent (unbiased) and mantissa with the top bit set, of a finite
    /// number that is not zero.
    fn parts(self) -> (i32, u64) {
        let z = self.m.leading_zeros();
        (self.exp().max(1) - BIAS - z as i32, self.m << z)
    }

    fn from_i64(v: i64) -> Self {
        if v == 0 {
            return F80::zero(false);
        }
        let m = v.unsigned_abs();
        let z = m.leading_zeros();
        F80 {
            m: m << z,
            e: ((v < 0) as u16) << 15 | (BIAS + 63 - z as i32) as u16,
        }
    }

    /// Exact, from the bits of a smaller format with `eb` bits of exponent
    /// and `mb` of mantissa.
    fn from_bits(v: u64, eb: u32, mb: u32) -> Self {
        let sign = (v >> (eb + mb) & 1) as u16;
        let e = (v >> mb) as i32 & ((1 << eb) - 1);
        let m = v & ((1 << mb) - 1);
        let bias = (1 << (eb - 1)) - 1;
        let sign = sign << 15;
        if e == (1 << eb) - 1 {
            return F80 {
                m: TOP | m << (63 - mb),
                e: sign | 0x7FFF,
            };
        }
        if e == 0 {
            if m == 0 {
                return F80 { m: 0, e: sign };
            }
            let z = m.leading_zeros();
            return F80 {
                m: m << z,
                e: sign | (BIAS + 1 - bias - mb as i32 + 63 - z as i32) as u16,
            };
        }
        F80 {
            m: TOP | m << (63 - mb),
            e: sign | (BIAS + e - bias) as u16,
        }
    }

    fn from_f64(v: f64) -> Self {
        Self::from_bits(v.to_bits(), 11, 52)
    }

    fn compare(self, o: F80) -> Option<Order> {
        if self.is_nan() || o.is_nan() {
            return None;
        }
        if self.is_zero() && o.is_zero() {
            return Some(Order::Equal);
        }
        if self.sign() != o.sign() {
            return Some(if self.sign() {
                Order::Less
            } else {
                Order::Greater
            });
        }
        let r = (self.exp().max(1), self.m).cmp(&(o.exp().max(1), o.m));
        Some(if self.sign() { r.reverse() } else { r })
    }
}

/// Whether a value rounds away from zero: `half` is the first bit dropped,
/// `rest` whether anything follows.
fn rounds_up(mode: u16, sign: bool, odd: bool, half: bool, rest: bool) -> bool {
    match mode {
        0 => half && (rest || odd),
        1 => sign && (half || rest),
        2 => !sign && (half || rest),
        _ => false,
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) struct Fpu {
    /// The registers as they are, not as the stack numbers them.
    r: [F80; 8],
    top: usize,
    /// A bit for each register that is empty.
    empty: u8,
    control: u16,
    /// Without the top of the stack.
    status: u16,
    opcode: u16,
    ip: u64,
    dp: u64,
}

impl Fpu {
    pub(super) fn new() -> Self {
        Fpu {
            r: [F80::default(); 8],
            top: 0,
            empty: 0xFF,
            control: 0x37F,
            status: 0,
            opcode: 0,
            ip: 0,
            dp: 0,
        }
    }

    fn raise(&mut self, flags: u16) {
        self.status |= flags;
        if self.status & !self.control & 0x3F != 0 {
            self.status |= 0x8080;
        }
    }

    fn mode(&self) -> u16 {
        self.control >> 10 & 3
    }

    /// Bits of the mantissa kept by the arithmetic.
    fn precision(&self) -> u32 {
        match self.control >> 8 & 3 {
            0 => 24,
            2 => 53,
            _ => 64,
        }
    }

    // ---- rounding ----------------------------------------------------------

    /// Rounds `m` (top bit set, value m / 2^127 * 2^exp) plus something
    /// smaller if `sticky`, to `bits` bits of mantissa.
    fn round(&mut self, sign: bool, mut exp: i32, mut m: u128, mut sticky: bool, bits: u32) -> F80 {
        if m == 0 {
            return F80::zero(sign);
        }
        let z = m.leading_zeros();
        m <<= z;
        exp -= z as i32;
        let tiny = exp < 1 - BIAS;
        if tiny {
            let s = (1 - BIAS - exp) as u32;
            sticky |= s >= 128 || m << (128 - s) != 0;
            m = if s >= 128 { 0 } else { m >> s };
            exp = 1 - BIAS;
        }
        let drop = 128 - bits;
        let half = m >> (drop - 1) & 1 != 0;
        let rest = sticky || m << (129 - drop) << 0 != 0 && drop > 1;
        let mut k = m >> drop;
        self.status &= !C1;
        if half || rest {
            if tiny {
                self.raise(UE);
            }
            if rounds_up(self.mode(), sign, k & 1 != 0, half, rest) {
                k += 1;
                self.status |= C1;
                if k >> bits != 0 {
                    k >>= 1;
                    exp += 1;
                }
            }
            self.raise(PE);
        }
        let m = (k as u64) << (64 - bits);
        let s = (sign as u16) << 15;
        if exp > BIAS {
            self.raise(OE | PE);
            let to_max = match self.mode() {
                0 => false,
                1 => !sign,
                2 => sign,
                _ => true,
            };
            return if to_max {
                F80 {
                    m: u64::MAX << (64 - bits),
                    e: s | 0x7FFE,
                }
            } else {
                F80::infinity(sign)
            };
        }
        let e = if m & TOP == 0 { 0 } else { (exp + BIAS) as u16 };
        F80 { m, e: s | e }
    }

    /// The bits of a smaller format; the inverse of `F80::from_bits`.
    fn to_bits(&mut self, v: F80, eb: u32, mb: u32) -> u64 {
        let sign = (v.sign() as u64) << (eb + mb);
        let special = ((1u64 << eb) - 1) << mb;
        if v.is_nan() {
            if v.is_invalid() {
                self.raise(IE);
            }
            return sign | special | 1 << (mb - 1) | v.m << 1 >> (64 - mb);
        }
        if v.is_inf() {
            return sign | special;
        }
        if v.m == 0 {
            return sign;
        }
        let bias = (1 << (eb - 1)) - 1;
        let (mut exp, m) = v.parts();
        let mut drop = 63 - mb;
        let tiny = exp < 1 - bias;
        if tiny {
            drop += (1 - bias - exp) as u32;
            exp = 1 - bias;
        }
        let wide = (m as u128) << 64;
        let (mut k, half, rest) = match drop + 64 {
            d @ ..=127 => (
                (wide >> d) as u64,
                wide >> (d - 1) & 1 != 0,
                wide << (129 - d) != 0,
            ),
            128 => (0, true, wide << 1 != 0),
            _ => (0, false, true),
        };
        self.status &= !C1;
        if half || rest {
            if tiny {
                self.raise(UE);
            }
            self.raise(PE);
            if rounds_up(self.mode(), v.sign(), k & 1 != 0, half, rest) {
                k += 1;
                self.status |= C1;
            }
        }
        // The integer bit adds one to the exponent, also after a carry.
        let r = if tiny {
            k
        } else {
            (((exp + bias - 1) as u64) << mb) + k
        };
        if r >= special || exp > bias {
            self.raise(OE | PE);
            let to_max = match self.mode() {
                0 => false,
                1 => !v.sign(),
                2 => v.sign(),
                _ => true,
            };
            return sign | if to_max { special - 1 } else { special };
        }
        sign | r
    }

    fn to_f64(v: F80) -> f64 {
        let mut f = Fpu::new();
        f64::from_bits(f.to_bits(v, 11, 52))
    }

    /// To an integer in `mode`; None if it does not fit 64 bits.
    fn to_int(&mut self, v: F80, mode: u16) -> Option<i64> {
        if v.exp() == 0x7FFF {
            return None;
        }
        if v.m == 0 {
            return Some(0);
        }
        let (exp, m) = v.parts();
        if exp >= 64 {
            return None;
        }
        let wide = (m as u128) << 64;
        let drop = (127 - exp).min(200) as u32;
        let (k, half, rest) = if drop >= 129 {
            (0, false, true)
        } else if drop == 128 {
            (0, true, wide << 1 != 0)
        } else {
            (
                wide >> drop,
                wide >> (drop - 1) & 1 != 0,
                wide.checked_shl(129 - drop).unwrap_or(0) != 0,
            )
        };
        let up = rounds_up(mode, v.sign(), k & 1 != 0, half, rest);
        let k = k + up as u128;
        if half || rest {
            self.status &= !C1;
            if up {
                self.status |= C1;
            }
        }
        let r = if v.sign() { -(k as i128) } else { k as i128 };
        let r = i64::try_from(r).ok()?;
        if half || rest {
            self.raise(PE);
        }
        Some(r)
    }

    fn round_int(&mut self, v: F80) -> F80 {
        if v.exp() == 0x7FFF || v.m == 0 || v.parts().0 >= 63 {
            return if v.is_nan() { v.quiet() } else { v };
        }
        match self.to_int(v, self.mode()) {
            Some(0) => F80::zero(v.sign()),
            Some(i) => F80::from_i64(i),
            // 2^63 after rounding up.
            None => F80 {
                m: TOP,
                e: v.e & 0x8000 | (BIAS + 63) as u16,
            },
        }
    }

    // ---- arithmetic ----------------------------------------------------------

    /// The result when an operand is a NaN, or None.
    fn nan(&mut self, a: F80, b: F80) -> Option<F80> {
        if a.is_invalid() || b.is_invalid() {
            self.raise(IE);
        }
        let bad = |v: F80| v.exp() != 0 && v.m & TOP == 0;
        if bad(a) || bad(b) {
            return Some(INDEFINITE);
        }
        match (a.is_nan(), b.is_nan()) {
            (false, false) => None,
            (true, false) => Some(a.quiet()),
            (false, true) => Some(b.quiet()),
            // A quiet one beats a signaling one, then the larger mantissa.
            _ if a.is_invalid() != b.is_invalid() => Some(if a.is_invalid() { b } else { a }),
            _ => Some(if a.m << 2 >= b.m << 2 { a } else { b }.quiet()),
        }
    }

    fn invalid(&mut self) -> F80 {
        self.raise(IE);
        INDEFINITE
    }

    fn add(&mut self, a: F80, b: F80) -> F80 {
        if let Some(n) = self.nan(a, b) {
            return n;
        }
        match (a.is_inf(), b.is_inf()) {
            (true, true) if a.sign() != b.sign() => return self.invalid(),
            (true, _) => return a,
            (_, true) => return b,
            _ => {}
        }
        if a.m == 0 && b.m == 0 {
            let sign = if a.sign() == b.sign() {
                a.sign()
            } else {
                self.mode() == 1
            };
            return F80::zero(sign);
        }
        let bits = self.precision();
        if a.m == 0 || b.m == 0 {
            let v = if a.m == 0 { b } else { a };
            let (e, m) = v.parts();
            return self.round(v.sign(), e, (m as u128) << 64, false, bits);
        }
        let ((mut ea, mut ma), (mut eb, mut mb)) = (a.parts(), b.parts());
        let (mut sa, mut sb) = (a.sign(), b.sign());
        if (ea, ma) < (eb, mb) {
            (ea, ma, sa, eb, mb, sb) = (eb, mb, sb, ea, ma, sa);
        }
        let shift = (ea - eb) as u32;
        // One bit of room for the carry.
        let x = (ma as u128) << 63;
        let y = (mb as u128) << 63;
        let (small, lost) = if shift >= 127 {
            (0, true)
        } else {
            (y >> shift, y & ((1 << shift) - 1) != 0)
        };
        if sa == sb {
            return self.round(sa, ea + 1, x + small, lost, bits);
        }
        let r = x - small - lost as u128;
        if r == 0 && !lost {
            return F80::zero(self.mode() == 1);
        }
        self.round(sa, ea + 1, r, lost, bits)
    }

    fn mul(&mut self, a: F80, b: F80) -> F80 {
        if let Some(n) = self.nan(a, b) {
            return n;
        }
        let sign = a.sign() ^ b.sign();
        if a.is_inf() || b.is_inf() {
            return if a.is_zero() || b.is_zero() {
                self.invalid()
            } else {
                F80::infinity(sign)
            };
        }
        if a.m == 0 || b.m == 0 {
            return F80::zero(sign);
        }
        let ((ea, ma), (eb, mb)) = (a.parts(), b.parts());
        self.round(
            sign,
            ea + eb + 1,
            ma as u128 * mb as u128,
            false,
            self.precision(),
        )
    }

    fn div(&mut self, a: F80, b: F80) -> F80 {
        if let Some(n) = self.nan(a, b) {
            return n;
        }
        let sign = a.sign() ^ b.sign();
        match (a.is_inf(), b.is_inf()) {
            (true, true) => return self.invalid(),
            (true, _) => return F80::infinity(sign),
            (_, true) => return F80::zero(sign),
            _ => {}
        }
        if b.m == 0 {
            if a.m == 0 {
                return self.invalid();
            }
            self.raise(ZE);
            return F80::infinity(sign);
        }
        if a.m == 0 {
            return F80::zero(sign);
        }
        let ((ea, ma), (eb, mb)) = (a.parts(), b.parts());
        let d = mb as u128;
        let n = (ma as u128) << 63;
        let (q, r) = (n / d, n % d);
        let more = r << 60;
        let (q2, r2) = (more / d, more % d);
        // q has 63 or 64 bits, and 60 more follow.
        self.round(sign, ea - eb + 4, q << 60 | q2, r2 != 0, self.precision())
    }

    fn sqrt(&mut self, a: F80) -> F80 {
        if let Some(n) = self.nan(a, a) {
            return n;
        }
        if a.is_zero() {
            return a;
        }
        if a.sign() {
            return self.invalid();
        }
        if a.is_inf() {
            return a;
        }
        let (e, m) = a.parts();
        let odd = e & 1 != 0;
        let n = (m as u128) << if odd { 64 } else { 63 };
        let r = n.isqrt();
        let rem = n - r * r;
        // r has 64 bits; the next one is 1 when the rest exceeds r.
        let wide = r << 64 | ((rem > r) as u128) << 63;
        self.round(false, e.div_euclid(2), wide, rem != 0, self.precision())
    }

    /// FPREM and FPREM1: the remainder, with the low quotient bits.
    fn remainder(&mut self, a: F80, b: F80, nearest: bool) -> F80 {
        self.status &= !(C0 | C1 | C2 | C3);
        if let Some(n) = self.nan(a, b) {
            return n;
        }
        if a.is_inf() || b.is_zero() {
            return self.invalid();
        }
        if a.is_zero() || b.is_inf() {
            return a;
        }
        let ((ea, ma), (eb, mb)) = (a.parts(), b.parts());
        let mut q = 0u64;
        let (mut r, mut e) = (ma as u128, ea);
        if ea >= eb {
            r = 0;
            // One bit of the quotient at a time.
            for i in 0..64 + (ea - eb) as u32 {
                let bit = if i < 64 { ma >> (63 - i) & 1 } else { 0 };
                r = r << 1 | bit as u128;
                q <<= 1;
                if r >= mb as u128 {
                    r -= mb as u128;
                    q |= 1;
                }
            }
            e = eb;
        }
        let mut sign = a.sign();
        if nearest {
            // Compare twice the rest with the divisor.
            let above = match e.cmp(&(eb - 1)) {
                Order::Less => Order::Less,
                Order::Equal if ea < eb => (r).cmp(&(mb as u128)),
                _ => (r << 1).cmp(&(mb as u128)),
            };
            if above == Order::Greater || above == Order::Equal && q & 1 != 0 {
                // Here the rest is in units of the divisor's last bit, or
                // of half of it.
                let unit = if ea < eb {
                    (mb as u128) << 1
                } else {
                    mb as u128
                };
                r = unit - r;
                q = q.wrapping_add(1);
                sign = !sign;
            }
        }
        if q & 1 != 0 {
            self.status |= C1;
        }
        if q & 2 != 0 {
            self.status |= C3;
        }
        if q & 4 != 0 {
            self.status |= C0;
        }
        let c1 = self.status & C1;
        let v = self.round(if r == 0 { a.sign() } else { sign }, e + 64, r, false, 64);
        self.status = self.status & !C1 | c1;
        v
    }

    fn scale(&mut self, a: F80, b: F80) -> F80 {
        if let Some(n) = self.nan(a, b) {
            return n;
        }
        if b.is_inf() {
            return match (b.sign(), a.is_zero(), a.is_inf()) {
                (false, true, _) | (true, _, true) => self.invalid(),
                (false, ..) => F80::infinity(a.sign()),
                _ => F80::zero(a.sign()),
            };
        }
        if a.m == 0 || a.is_inf() {
            return a;
        }
        let keep = self.status;
        let n = self
            .to_int(b, 3)
            .unwrap_or(if b.sign() { -100_000 } else { 100_000 });
        self.status = keep;
        let (e, m) = a.parts();
        let e = e + n.clamp(-100_000, 100_000) as i32;
        self.round(a.sign(), e, (m as u128) << 64, false, 64)
    }

    // ---- the stack -------------------------------------------------------------

    fn at(&self, i: usize) -> usize {
        (self.top + i) & 7
    }

    fn is_empty(&self, i: usize) -> bool {
        self.empty >> self.at(i) & 1 != 0
    }

    /// ST(i); an empty one is a stack fault.
    fn get(&mut self, i: usize) -> F80 {
        if self.is_empty(i) {
            self.status &= !C1;
            self.raise(IE | SFAULT);
            return INDEFINITE;
        }
        self.r[self.at(i)]
    }

    /// A number just loaded from a smaller format: signaling NaNs raise
    /// their exception.
    fn loaded(&mut self, v: F80) -> F80 {
        if v.is_nan() && v.is_invalid() {
            self.raise(IE);
            return v.quiet();
        }
        v
    }

    fn put(&mut self, i: usize, v: F80) {
        let k = self.at(i);
        self.r[k] = v;
        self.empty &= !(1 << k);
    }

    fn push(&mut self, v: F80) {
        self.top = (self.top + 7) & 7;
        let full = !self.is_empty(0);
        if full {
            self.raise(IE | SFAULT);
            self.status |= C1;
        }
        self.put(0, if full { INDEFINITE } else { v });
    }

    fn pop(&mut self) {
        self.empty |= 1 << self.top;
        self.top = (self.top + 1) & 7;
    }

    fn status_word(&self) -> u16 {
        self.status | (self.top as u16) << 11
    }

    fn set_status(&mut self, v: u16) {
        self.top = (v >> 11 & 7) as usize;
        self.status = v & !0xB880;
        self.raise(0);
    }

    /// The tag word with its kinds of contents.
    fn tags(&self) -> u16 {
        (0..8).fold(0, |t, i| {
            let v = self.r[i];
            let k = if self.empty >> i & 1 != 0 {
                3
            } else if v.is_zero() {
                1
            } else if v.exp() == 0x7FFF || v.m & TOP == 0 {
                2
            } else {
                0
            };
            t | k << (2 * i)
        })
    }

    fn set_tags(&mut self, t: u16) {
        self.empty = (0..8).fold(0, |e, i| e | ((t >> (2 * i) & 3 == 3) as u8) << i);
    }

    // ---- MMX and FXSAVE ----------------------------------------------------------

    pub(super) fn mm(&self, i: usize) -> u64 {
        self.r[i].m
    }

    pub(super) fn set_mm(&mut self, i: usize, v: u64) {
        self.r[i] = F80 { m: v, e: 0xFFFF };
    }

    fn enter_mmx(&mut self) {
        self.top = 0;
        self.empty = 0;
    }

    pub(super) fn empty_mmx(&mut self) {
        self.top = 0;
        self.empty = 0xFF;
    }

    pub(super) fn st_bits(&self, i: usize) -> (u64, u16) {
        let v = self.r[self.at(i)];
        (v.m, v.e)
    }

    pub(super) fn set_st_bits(&mut self, i: usize, m: u64, e: u16) {
        self.r[(self.top + i) & 7] = F80 { m, e };
    }

    pub(super) fn save_header(&self, wide: bool) -> [u64; 3] {
        let m = if wide { u64::MAX } else { 0xFFFF_FFFF };
        [
            self.control as u64
                | (self.status_word() as u64) << 16
                | (!self.empty as u64) << 32
                | (self.opcode as u64) << 48,
            self.ip & m,
            self.dp & m,
        ]
    }

    pub(super) fn load_header(&mut self, h: [u64; 3]) {
        self.control = h[0] as u16 | 0x40;
        self.empty = !(h[0] >> 32) as u8;
        self.set_status((h[0] >> 16) as u16);
        self.opcode = (h[0] >> 48) as u16 & 0x7FF;
        self.ip = h[1];
        self.dp = h[2];
    }

    fn compare_flags(&mut self, a: F80, b: F80, quiet: bool) -> Option<Order> {
        let r = a.compare(b);
        if r.is_none() && (!quiet || a.is_invalid() || b.is_invalid()) {
            self.raise(IE);
        }
        r
    }

    fn set_condition(&mut self, r: Option<Order>) {
        self.status = self.status & !(C0 | C1 | C2 | C3)
            | match r {
                None => C0 | C2 | C3,
                Some(Order::Less) => C0,
                Some(Order::Equal) => C3,
                Some(Order::Greater) => 0,
            };
    }

    /// ADD MUL COM COMP SUB SUBR DIV DIVR of `a` and `b`; None for the
    /// comparisons.
    fn arithmetic(&mut self, kind: usize, a: F80, b: F80) -> Option<F80> {
        Some(match kind {
            0 => self.add(a, b),
            1 => self.mul(a, b),
            2 | 3 => {
                let r = self.compare_flags(a, b, false);
                self.set_condition(r);
                return None;
            }
            4 => self.add(a, if b.is_nan() { b } else { b.neg() }),
            5 => self.add(b, if a.is_nan() { a } else { a.neg() }),
            6 => self.div(a, b),
            _ => self.div(b, a),
        })
    }

    /// The functions D9 F0-FF.
    fn function(&mut self, op: u8) {
        let host = |s: &mut Self, v: f64| {
            s.raise(PE);
            if v.is_nan() {
                INDEFINITE
            } else {
                F80::from_f64(v)
            }
        };
        if let 0xF6 | 0xF7 = op {
            // FDECSTP FINCSTP
            self.top = (self.top + if op == 0xF6 { 7 } else { 1 }) & 7;
            self.status &= !C1;
            return;
        }
        let a = self.get(0);
        let f = Self::to_f64(a);
        match op {
            0xF0 => {
                // F2XM1
                let r = if a.m == 0 {
                    a
                } else {
                    host(self, (f * std::f64::consts::LN_2).exp_m1())
                };
                self.put(0, r);
            }
            0xF1 | 0xF9 => {
                // FYL2X FYL2XP1
                let b = self.get(1);
                let r = if let Some(n) = self.nan(a, b) {
                    n
                } else if op == 0xF1 && a.is_zero() {
                    self.raise(ZE);
                    F80::infinity(!b.sign())
                } else if op == 0xF1 && a.sign() {
                    self.invalid()
                } else if op == 0xF9 {
                    let l = F80::from_f64(f.ln_1p() * std::f64::consts::LOG2_E);
                    self.mul(l, b)
                } else if a.is_inf() {
                    self.mul(a, b)
                } else {
                    // The exponent apart keeps the precision.
                    let (e, m) = a.parts();
                    let m = m as f64 / TOP as f64;
                    let l = self.add(F80::from_i64(e as i64), F80::from_f64(m.log2()));
                    self.mul(l, b)
                };
                self.put(1, r);
                self.pop();
            }
            0xF2 | 0xFB | 0xFE | 0xFF => {
                // FPTAN FSINCOS FSIN FCOS
                self.status &= !C2;
                if a.is_nan() || a.is_inf() {
                    let r = if a.is_inf() {
                        self.invalid()
                    } else {
                        a.quiet()
                    };
                    self.put(0, r);
                    if matches!(op, 0xF2 | 0xFB) {
                        self.push(r);
                    }
                    return;
                }
                if a.exp() >= BIAS + 63 {
                    // Out of range: the program reduces the argument.
                    self.status |= C2;
                    return;
                }
                let small = a.m == 0;
                let sin = if small { a } else { host(self, f.sin()) };
                let cos = host(self, f.cos());
                match op {
                    0xF2 => {
                        let t = if small { a } else { host(self, f.tan()) };
                        self.put(0, t);
                        self.push(ONE);
                    }
                    0xFB => {
                        self.put(0, sin);
                        self.push(cos);
                    }
                    0xFE => self.put(0, sin),
                    _ => self.put(0, cos),
                }
            }
            0xF3 => {
                let b = self.get(1);
                let r = match self.nan(a, b) {
                    Some(n) => n,
                    None => {
                        // Bring both near one: the quotient is what counts.
                        let (mut y, mut x) = (b, a);
                        let big = y.exp().max(x.exp());
                        if big != 0x7FFF && !(900 + BIAS > big && big > BIAS - 900) {
                            let by = F80::from_i64((BIAS - big) as i64);
                            y = self.scale(y, by);
                            x = self.scale(x, by);
                        }
                        host(self, Self::to_f64(y).atan2(Self::to_f64(x)))
                    }
                };
                self.put(1, r);
                self.pop();
            }
            0xF4 => {
                // FXTRACT
                if a.m == 0 {
                    self.raise(ZE);
                    self.put(0, F80::infinity(true));
                    self.push(a);
                } else if a.exp() == 0x7FFF {
                    let r = if a.is_nan() { a.quiet() } else { a };
                    self.put(0, if r.is_nan() { r } else { r.abs() });
                    self.push(r);
                } else {
                    let (e, m) = a.parts();
                    self.put(0, F80::from_i64(e as i64));
                    self.push(F80 {
                        m,
                        e: a.e & 0x8000 | BIAS as u16,
                    });
                }
            }
            0xF5 | 0xF8 => {
                let b = self.get(1);
                let r = self.remainder(a, b, op == 0xF5);
                self.put(0, r);
            }
            0xFA => {
                let r = self.sqrt(a);
                self.put(0, r);
            }
            0xFC => {
                let r = self.round_int(a);
                self.put(0, r);
            }
            _ => {
                let b = self.get(1);
                let r = self.scale(a, b);
                self.put(0, r);
            }
        }
    }

    /// The constants, rounded as the control word says.
    fn constant(&self, i: usize) -> F80 {
        // 1, log2 10, log2 e, pi, log10 2, ln 2, 0. To the nearest, only
        // the second is rounded down.
        const C: [(u64, u16); 7] = [
            (TOP, 0x3FFF),
            (0xD49A_784B_CD1B_8AFE, 0x4000),
            (0xB8AA_3B29_5C17_F0BC, 0x3FFF),
            (0xC90F_DAA2_2168_C235, 0x4000),
            (0x9A20_9A84_FBCF_F799, 0x3FFD),
            (0xB172_17F7_D1CF_79AC, 0x3FFE),
            (0, 0),
        ];
        let m = match (i, self.mode()) {
            (1, 2) => C[i].0 + 1,
            (2..=5, 1 | 3) => C[i].0 - 1,
            _ => C[i].0,
        };
        F80 { m, e: C[i].1 }
    }
}

impl Interpreter {
    /// FWAIT and the instructions that wait: a pending exception comes now.
    pub(super) fn fpu_check(&mut self) -> R<()> {
        if self.fpu.status & 0x80 != 0 {
            if self.cr0 & CR0_NE != 0 {
                return Err(fault(16, 0));
            }
            log::debug!("x87 exception with CR0.NE off: ignored");
        }
        Ok(())
    }

    pub(super) fn mmx_check(&mut self) -> R<()> {
        if self.cr0 & CR0_EM != 0 {
            return Err(undefined());
        }
        if self.cr0 & CR0_TS != 0 {
            return Err(fault(7, 0));
        }
        self.fpu_check()?;
        self.fpu.enter_mmx();
        Ok(())
    }

    fn ld80(&mut self, seg: usize, off: u64) -> R<F80> {
        let m = self.ld(seg, off, 8)?;
        Ok(F80 {
            m,
            e: self.ld(seg, off.wrapping_add(8), 2)? as u16,
        })
    }

    fn st80(&mut self, seg: usize, off: u64, v: F80) -> R<()> {
        self.st(seg, off, 8, v.m)?;
        self.st(seg, off.wrapping_add(8), 2, v.e as u64)
    }

    pub(super) fn fpu_op(&mut self, op: u8) -> R<()> {
        if self.cr0 & (CR0_EM | CR0_TS) != 0 {
            return Err(fault(7, 0));
        }
        let (reg, rm) = self.modrm(0)?;
        let sub = reg & 7;
        let Operand::Mem { seg, off } = rm else {
            let Operand::Reg(i) = rm else { unreachable!() };
            return self.fpu_register(op, sub, i & 7);
        };
        // The control instructions do not wait for exceptions.
        if !matches!((op, sub), (0xD9, 4..=7) | (0xDD, 6 | 7)) {
            self.fpu_check()?;
        }
        if !matches!((op, sub), (0xD9, 4..=7) | (0xDD, 4 | 6 | 7)) {
            self.fpu.ip = self.start_rip;
            self.fpu.dp = off;
            self.fpu.opcode = (op as u16 & 7) << 8 | (sub as u16) << 3;
        }
        match (op, sub) {
            (0xD8 | 0xDA | 0xDC | 0xDE, _) => {
                let v = match op {
                    0xD8 => F80::from_bits(self.ld(seg, off, 4)?, 8, 23),
                    0xDC => F80::from_bits(self.ld(seg, off, 8)?, 11, 52),
                    0xDA => F80::from_i64(self.ld(seg, off, 4)? as i32 as i64),
                    _ => F80::from_i64(self.ld(seg, off, 2)? as i16 as i64),
                };
                let a = self.fpu.get(0);
                if let Some(r) = self.fpu.arithmetic(sub, a, v) {
                    self.fpu.put(0, r);
                }
                if sub == 3 {
                    self.fpu.pop();
                }
            }
            (0xD9, 0) => {
                let v = self.ld(seg, off, 4)?;
                let v = self.fpu.loaded(F80::from_bits(v, 8, 23));
                self.fpu.push(v);
            }
            (0xDD, 0) => {
                let v = self.ld(seg, off, 8)?;
                let v = self.fpu.loaded(F80::from_bits(v, 11, 52));
                self.fpu.push(v);
            }
            (0xDB, 0) => {
                let v = self.ld(seg, off, 4)? as i32 as i64;
                self.fpu.push(F80::from_i64(v));
            }
            (0xDF, 0) => {
                let v = self.ld(seg, off, 2)? as i16 as i64;
                self.fpu.push(F80::from_i64(v));
            }
            (0xDF, 5) => {
                let v = self.ld(seg, off, 8)? as i64;
                self.fpu.push(F80::from_i64(v));
            }
            (0xDB, 5) => {
                let v = self.ld80(seg, off)?;
                self.fpu.push(v);
            }
            (0xD9 | 0xDD, 2 | 3) => {
                let saved = self.fpu.status;
                let v = self.fpu.get(0);
                let (n, r) = if op == 0xD9 {
                    (4, self.fpu.to_bits(v, 8, 23))
                } else {
                    (8, self.fpu.to_bits(v, 11, 52))
                };
                if let Err(e) = self.st(seg, off, n, r) {
                    self.fpu.status = saved;
                    return Err(e);
                }
                if sub == 3 {
                    self.fpu.pop();
                }
            }
            (0xDB | 0xDD | 0xDF, 1..=3) | (0xDF, 7) => {
                // FIST FISTP FISTTP
                let n = match (op, sub) {
                    (0xDB, _) => 4,
                    (0xDD, 1) | (0xDF, 7) => 8,
                    _ => 2,
                };
                let mode = if sub == 1 { 3 } else { self.fpu.mode() };
                let saved = self.fpu.status;
                let v = self.fpu.get(0);
                let limit = 1i128 << (8 * n - 1);
                let r = self
                    .fpu
                    .to_int(v, mode)
                    .filter(|&i| (-limit..limit).contains(&(i as i128)));
                let r = r.map(|i| i as u64).unwrap_or_else(|| {
                    self.fpu.status &= saved | IE | SFAULT;
                    self.fpu.raise(IE);
                    limit as u64
                });
                if let Err(e) = self.st(seg, off, n, r & mask(n)) {
                    self.fpu.status = saved;
                    return Err(e);
                }
                if sub != 2 {
                    self.fpu.pop();
                }
            }
            (0xDB, 7) => {
                let v = self.fpu.get(0);
                self.st80(seg, off, v)?;
                self.fpu.pop();
            }
            (0xDF, 4) => {
                // FBLD
                let v = self.ld80(seg, off)?;
                let digits = |mut x: u64, n: u32| {
                    let (mut r, mut m) = (0u64, 1u64);
                    for _ in 0..n {
                        r += (x & 15) * m;
                        m = m.wrapping_mul(10);
                        x >>= 4;
                    }
                    r
                };
                let n = digits(v.m, 16) + digits(v.e as u64 & 0xFF, 2) * 10_000_000_000_000_000;
                let r = F80::from_i64(n as i64);
                self.fpu.push(if v.e & 0x8000 != 0 { r.neg() } else { r });
            }
            (0xDF, 6) => {
                // FBSTP
                let saved = self.fpu.status;
                let v = self.fpu.get(0);
                let mode = self.fpu.mode();
                let i = self.fpu.to_int(v, mode);
                let r = match i.filter(|i| i.unsigned_abs() < 1_000_000_000_000_000_000) {
                    Some(i) => {
                        let mut x = i.unsigned_abs();
                        let mut b = 0u128;
                        for k in 0..18 {
                            b |= ((x % 10) as u128) << (4 * k);
                            x /= 10;
                        }
                        F80 {
                            m: b as u64,
                            e: (b >> 64) as u16 | v.e & 0x8000,
                        }
                    }
                    None => {
                        self.fpu.status &= saved | IE | SFAULT;
                        self.fpu.raise(IE);
                        INDEFINITE
                    }
                };
                self.st80(seg, off, r)?;
                self.fpu.pop();
            }
            (0xD9, 5) => {
                self.fpu.control = self.ld(seg, off, 2)? as u16 | 0x40;
                let s = self.fpu.status_word();
                self.fpu.set_status(s);
            }
            (0xD9, 7) => self.st(seg, off, 2, self.fpu.control as u64)?,
            (0xDD, 7) => self.st(seg, off, 2, self.fpu.status_word() as u64)?,
            (0xD9, 4) => {
                self.load_environment(seg, off)?;
            }
            (0xD9, 6) => {
                self.store_environment(seg, off)?;
                self.fpu.control |= 0x3F;
                self.fpu.status &= !0x8080;
            }
            (0xDD, 4) => {
                let size = if self.osz == 2 { 14 } else { 28 };
                let mut r = [F80::default(); 8];
                for (i, x) in r.iter_mut().enumerate() {
                    *x = self.ld80(seg, off + size + 10 * i as u64)?;
                }
                self.load_environment(seg, off)?;
                for (i, x) in r.into_iter().enumerate() {
                    self.fpu.set_st_bits(i, x.m, x.e);
                }
            }
            (0xDD, 6) => {
                let size = self.store_environment(seg, off)?;
                for i in 0..8 {
                    let (m, e) = self.fpu.st_bits(i);
                    self.st80(seg, off + size + 10 * i as u64, F80 { m, e })?;
                }
                self.fpu = Fpu::new();
            }
            _ => return Err(undefined()),
        }
        Ok(())
    }

    fn store_environment(&mut self, seg: usize, off: u64) -> R<u64> {
        let n = if self.osz == 2 { 2 } else { 4 };
        let high = if n == 4 { 0xFFFF_0000 } else { 0 };
        let f = &self.fpu;
        let v = [
            f.control as u64 | high,
            f.status_word() as u64 | high,
            f.tags() as u64 | high,
            f.ip & mask(n),
            if n == 4 { (f.opcode as u64) << 16 } else { 0 },
            f.dp & mask(n),
            high,
        ];
        for (i, v) in v.into_iter().enumerate() {
            self.st(seg, off + n as u64 * i as u64, n, v)?;
        }
        Ok(7 * n as u64)
    }

    fn load_environment(&mut self, seg: usize, off: u64) -> R<()> {
        let n = if self.osz == 2 { 2 } else { 4 };
        let mut v = [0; 7];
        for (i, v) in v.iter_mut().enumerate() {
            *v = self.ld(seg, off + n as u64 * i as u64, n)?;
        }
        self.fpu.control = v[0] as u16 | 0x40;
        self.fpu.set_status(v[1] as u16);
        self.fpu.set_tags(v[2] as u16);
        self.fpu.ip = v[3];
        self.fpu.dp = v[5];
        self.fpu.opcode = (v[4] >> 16) as u16 & 0x7FF;
        Ok(())
    }

    /// The forms with registers only.
    fn fpu_register(&mut self, op: u8, sub: usize, i: usize) -> R<()> {
        // FNCLEX FNINIT FNSTSW do not wait.
        if !matches!((op, sub, i), (0xDB, 4, _) | (0xDF, 4, 0)) {
            self.fpu_check()?;
            self.fpu.ip = self.start_rip;
            self.fpu.opcode = (op as u16 & 7) << 8 | 0xC0 | (sub as u16) << 3 | i as u16;
        }
        let f = &mut self.fpu;
        match (op, sub) {
            (0xD8, _) => {
                let (a, b) = (f.get(0), f.get(i));
                if let Some(r) = f.arithmetic(sub, a, b) {
                    f.put(0, r);
                }
                if sub == 3 {
                    f.pop();
                }
            }
            (0xDC | 0xDE, 0 | 1 | 4..=7) => {
                // Here SUB and SUBR, DIV and DIVR are swapped.
                let kind = if sub >= 4 { sub ^ 1 } else { sub };
                let (a, b) = (f.get(i), f.get(0));
                if let Some(r) = f.arithmetic(kind, a, b) {
                    f.put(i, r);
                }
                if op == 0xDE {
                    f.pop();
                }
            }
            (0xDC, 2 | 3) | (0xDE, 2) => {
                let (a, b) = (f.get(0), f.get(i));
                f.arithmetic(sub, a, b);
                if sub == 3 || op == 0xDE {
                    f.pop();
                }
            }
            (0xDE, 3) if i == 1 => {
                let (a, b) = (f.get(0), f.get(1));
                f.arithmetic(2, a, b);
                f.pop();
                f.pop();
            }
            (0xD9, 0) => {
                let v = f.get(i);
                f.push(v);
            }
            (0xD9, 1) | (0xDD | 0xDF, 1) => {
                let (a, b) = (f.get(0), f.get(i));
                f.put(0, b);
                f.put(i, a);
                f.status &= !C1;
            }
            (0xD9, 2) if i == 0 => {}
            (0xD9, 4) => match i {
                0 | 1 => {
                    let empty = f.is_empty(0);
                    let v = f.get(0);
                    let r = if i == 0 { v.neg() } else { v.abs() };
                    f.put(0, if empty { v } else { r });
                    f.status &= !C1;
                }
                4 => {
                    let v = f.get(0);
                    let r = f.compare_flags(v, F80::zero(false), false);
                    f.set_condition(r);
                }
                5 => {
                    // FXAM
                    let empty = f.is_empty(0);
                    let v = f.r[f.top];
                    let c = if empty {
                        C3 | C0
                    } else if v.is_nan() {
                        C0
                    } else if v.is_inf() {
                        C2 | C0
                    } else if v.is_zero() {
                        C3
                    } else if v.exp() == 0 {
                        C3 | C2
                    } else if v.m & TOP == 0 {
                        0
                    } else {
                        C2
                    };
                    let s = if v.sign() { C1 } else { 0 };
                    f.status = f.status & !(C0 | C1 | C2 | C3) | c | s;
                }
                _ => return Err(undefined()),
            },
            (0xD9, 5) if i < 7 => {
                f.status &= !C1;
                f.push(f.constant(i));
            }
            (0xD9, 6 | 7) => f.function(0xC0 | (sub as u8) << 3 | i as u8),
            (0xDA | 0xDB, 0..=3) => {
                // FCMOVcc
                let cc = [2u8, 4, 6, 10][sub];
                let take = self.condition(cc) ^ (op == 0xDB);
                // The source must be there even if it is not wanted.
                let empty = self.fpu.is_empty(i);
                let v = self.fpu.get(i);
                if take || empty {
                    self.fpu.put(0, v);
                }
            }
            (0xDA, 5) if i == 1 => {
                let (a, b) = (f.get(0), f.get(1));
                let r = f.compare_flags(a, b, true);
                f.set_condition(r);
                f.pop();
                f.pop();
            }
            (0xDB, 4) => match i {
                2 => f.status &= !0x80FF,
                3 => *f = Fpu::new(),
                // FNENI FNDISI FNSETPM: nothing since the 387.
                0 | 1 | 4 => {}
                _ => return Err(undefined()),
            },
            (0xDB | 0xDF, 5 | 6) => {
                let (a, b) = (f.get(0), f.get(i));
                let r = f.compare_flags(a, b, sub == 5);
                f.status &= !C1;
                if op == 0xDF {
                    f.pop();
                }
                self.flags = self.flags & !STATUS
                    | match r {
                        None => ZF | PF | CF,
                        Some(Order::Less) => CF,
                        Some(Order::Equal) => ZF,
                        Some(Order::Greater) => 0,
                    };
            }
            (0xDD | 0xDF, 0) => {
                // FFREE and FFREEP
                let k = f.at(i);
                f.empty |= 1 << k;
                if op == 0xDF {
                    f.pop();
                }
            }
            (0xDD, 2 | 3) => {
                let v = f.get(0);
                f.put(i, v);
                if sub == 3 {
                    f.pop();
                }
            }
            (0xDD, 4 | 5) => {
                let (a, b) = (f.get(0), f.get(i));
                let r = f.compare_flags(a, b, true);
                f.set_condition(r);
                if sub == 5 {
                    f.pop();
                }
            }
            (0xDF, 4) if i == 0 => {
                let v = self.fpu.status_word() as u64;
                self.set_reg(AX, 2, v);
            }
            _ => return Err(undefined()),
        }
        Ok(())
    }
}
