//! Compares single instructions with what Rosetta does, on random operands
//! (`tests/oracle/oracle.c`). Skipped where Rosetta is missing.
//!
//! `CARDBOX_ORACLE_ROUNDS` sets how many times each instruction runs.

use super::tests::TestIo;
use super::*;
use std::collections::BTreeMap;
use std::process::Command;

const BASE: u64 = 0x2_0000_0000;
const DATA: u64 = BASE + 0x800;
const CODE: u64 = BASE + 0x2000;
const SIZE: usize = 944;

#[derive(Clone, PartialEq)]
struct Record {
    regs: [u64; 16],
    flags: u64,
    code: [u8; 32],
    fault: u64,
    fx: [u8; 512],
    mem: [u8; 256],
}

impl Record {
    fn bytes(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(SIZE);
        self.regs.iter().for_each(|r| v.extend(r.to_le_bytes()));
        v.extend(self.flags.to_le_bytes());
        v.extend(self.code);
        v.extend(self.fault.to_le_bytes());
        v.extend(self.fx);
        v.extend(self.mem);
        v
    }

    fn parse(b: &[u8]) -> Self {
        let q = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
        Record {
            regs: std::array::from_fn(|i| q(8 * i)),
            flags: q(128),
            code: b[136..168].try_into().unwrap(),
            fault: q(168),
            fx: b[176..688].try_into().unwrap(),
            mem: b[688..944].try_into().unwrap(),
        }
    }
}

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        (self.next() >> 20) % n
    }
    fn pick<T: Copy>(&mut self, v: &[T]) -> T {
        v[self.below(v.len() as u64) as usize]
    }
    fn int(&mut self) -> u64 {
        match self.below(6) {
            0 => self.pick(&[
                0,
                1,
                2,
                0x7F,
                0x80,
                0xFF,
                0x7FFF,
                0x8000,
                0xFFFF,
                0x7FFF_FFFF,
            ]),
            1 => self.pick(&[
                0x8000_0000,
                0xFFFF_FFFF,
                i64::MAX as u64,
                1 << 63,
                u64::MAX,
                u64::MAX - 1,
            ]),
            2 => self.below(70),
            3 => sign_extend(self.next(), 1),
            4 => self.next() as u32 as u64,
            _ => self.next(),
        }
    }
    fn f64(&mut self) -> u64 {
        match self.below(8) {
            0 => self
                .pick(&[0.0f64, -0.0, 1.0, -1.0, 0.5, 1.5, 2.5, -2.5])
                .to_bits(),
            1 => self
                .pick(&[
                    f64::INFINITY,
                    f64::NEG_INFINITY,
                    f64::MAX,
                    f64::MIN_POSITIVE,
                    5e-324,
                    1e-310,
                ])
                .to_bits(),
            2 => self.pick(&[
                0x7FF8_0000_0000_1234,
                0xFFF8_0000_0000_0001,
                0x7FF0_0000_0000_0001,
            ]),
            3 => (self.int() as i64 as f64).to_bits(),
            4 => ((self.next() as i32 as f64) / 1024.0).to_bits(),
            _ => self.next() & !(0x7FF << 52) | (1023 - 40 + self.below(80)) << 52,
        }
    }
    fn f32(&mut self) -> u32 {
        match self.below(6) {
            0 => self
                .pick(&[
                    0.0f32,
                    -0.0,
                    1.0,
                    -1.5,
                    2.5,
                    f32::INFINITY,
                    f32::MAX,
                    1e-40,
                    1e-45,
                ])
                .to_bits(),
            1 => self.pick(&[0x7FC0_1234, 0xFFC0_0001, 0x7F80_0001]),
            2 => (self.next() as i16 as f32).to_bits(),
            _ => self.next() as u32 & !(0xFF << 23) | (127 - 30 + self.below(60) as u32) << 23,
        }
    }
    fn xmm(&mut self) -> u128 {
        match self.below(4) {
            0 => self.f64() as u128 | (self.f64() as u128) << 64,
            1 => (0..4).fold(0, |v, _| v << 32 | self.f32() as u128),
            2 => self.next() as u128 | (self.next() as u128) << 64,
            _ => self.int() as u128 | (self.int() as u128) << 64,
        }
    }
    fn f80(&mut self) -> (u64, u16) {
        let s = (self.below(2) as u16) << 15;
        match self.below(12) {
            0 => (0, s),
            1 => (TOP, s | 0x7FFF),
            2 => (3 << 62 | self.next() >> 2, s | 0x7FFF),
            3 => (self.next() >> 1, s),
            4 => (
                TOP | self.next(),
                s | self.pick(&[1, 0x7FFE, 0x3C01, 0x43FE]),
            ),
            5 => (TOP, s | (0x3FFF - 2 + self.below(8)) as u16),
            6 => (
                TOP | self.next() << 11,
                s | (0x3FFF - 40 + self.below(80)) as u16,
            ),
            _ => (TOP | self.next(), s | (0x3FFF - 20 + self.below(90)) as u16),
        }
    }
}

const TOP: u64 = 1 << 63;

/// What follows the opcode and how to compare.
#[derive(Clone, Copy, PartialEq)]
enum Form {
    /// No operand.
    Plain,
    /// ModRM; an immediate of so many bytes, 9 for one of the operand size.
    Rm(u8),
    /// ModRM with memory only, or registers only.
    Mem(u8),
    Reg(u8),
    /// ModRM with a fixed reg field.
    Sub(u8, u8),
    /// The same with memory only.
    SubMem(u8),
}

struct Case {
    name: String,
    prefix: &'static [u8],
    opcode: Vec<u8>,
    form: Form,
    /// Integer operand sizes: random 66 and REX.W.
    sizes: bool,
    /// Flags that are undefined.
    skip: u32,
}

const NONE: &[u8] = &[];
const P66: &[u8] = &[0x66];
const F3: &[u8] = &[0xF3];
const F2: &[u8] = &[0xF2];

fn cases() -> Vec<Case> {
    let mut v = Vec::new();
    let mut add = |prefix: &'static [u8], op: &[u8], form, sizes, skip| {
        v.push(Case {
            name: format!(
                "{prefix:02x?} {op:02x?} {form}",
                form = match form {
                    Form::Sub(s, _) | Form::SubMem(s) => format!("/{s}"),
                    Form::Mem(_) => "mem".into(),
                    _ => String::new(),
                }
            ),
            prefix,
            opcode: op.to_vec(),
            form,
            sizes,
            skip,
        })
    };
    use Form::*;
    // Integer.
    for alu in 0..8u8 {
        let skip = if matches!(alu, 1 | 4 | 6) { AF } else { 0 };
        for low in 0..4 {
            add(NONE, &[alu << 3 | low], Rm(0), low & 1 != 0, skip);
        }
        add(NONE, &[0x80], Sub(alu, 1), false, skip);
        add(NONE, &[0x81], Sub(alu, 9), true, skip);
        add(NONE, &[0x83], Sub(alu, 1), true, skip);
        let undefined = AF | if alu < 4 { 0 } else { OF };
        add(NONE, &[0xD0], Sub(alu, 0), false, AF);
        add(NONE, &[0xD1], Sub(alu, 0), true, AF);
        for (op, imm) in [(0xC0, 1), (0xC1, 1), (0xD2, 0), (0xD3, 0)] {
            add(NONE, &[op], Sub(alu, imm), op & 1 != 0, undefined | OF);
        }
    }
    for (sub, imm, skip) in [
        (0, 9, AF),
        (2, 0, 0),
        (3, 0, 0),
        (4, 0, SF | ZF | AF | PF),
        (5, 0, SF | ZF | AF | PF),
        (6, 0, STATUS),
        (7, 0, STATUS),
    ] {
        add(
            NONE,
            &[0xF6],
            Sub(sub, if imm == 9 { 1 } else { 0 }),
            false,
            skip,
        );
        add(NONE, &[0xF7], Sub(sub, imm), true, skip);
    }
    for sub in 0..2 {
        add(NONE, &[0xFE], Sub(sub, 0), false, 0);
        add(NONE, &[0xFF], Sub(sub, 0), true, 0);
    }
    add(NONE, &[0x48, 0x63], Rm(0), false, 0);
    for op in [0x85, 0x87, 0x89, 0x8B] {
        add(NONE, &[op], Rm(0), true, if op == 0x85 { AF } else { 0 });
    }
    for op in [0x84, 0x86, 0x88, 0x8A] {
        add(NONE, &[op], Rm(0), false, if op == 0x84 { AF } else { 0 });
    }
    add(NONE, &[0x8D], Mem(0), true, 0);
    add(NONE, &[0x69], Rm(9), true, SF | ZF | AF | PF);
    add(NONE, &[0x6B], Rm(1), true, SF | ZF | AF | PF);
    add(NONE, &[0xC6], Sub(0, 1), false, 0);
    add(NONE, &[0xC7], Sub(0, 9), true, 0);
    for op in [
        0x98, 0x99, 0x91, 0x97, 0xA4, 0xA5, 0xA6, 0xA7, 0xAA, 0xAB, 0xAC, 0xAD, 0xAE, 0xAF,
    ] {
        add(NONE, &[op], Plain, op == 0x98 || op & 1 != 0, 0);
    }
    for op in [
        0x50, 0x57, 0x58, 0x5F, 0x9C, 0x9E, 0x9F, 0xD7, 0xF5, 0xF8, 0xF9, 0xC9,
    ] {
        add(NONE, &[op], Plain, false, 0);
    }
    add(P66, &[0x50], Plain, false, 0);
    add(NONE, &[0xFF], Sub(6, 0), false, 0);
    for cc in 0..16u8 {
        add(NONE, &[0x0F, 0x40 | cc], Rm(0), true, 0);
        add(NONE, &[0x0F, 0x90 | cc], Sub(0, 0), false, 0);
    }
    for op in [0xA3, 0xAB, 0xB3, 0xBB] {
        add(NONE, &[0x0F, op], Reg(0), true, OF | SF | AF | PF);
    }
    for sub in 4..8 {
        add(NONE, &[0x0F, 0xBA], Sub(sub, 1), true, OF | SF | AF | PF);
    }
    add(NONE, &[0x0F, 0xAF], Rm(0), true, SF | ZF | AF | PF);
    for op in [0xB0, 0xC0] {
        // Rosetta compares the other way round in CMPXCHG: only ZF is good.
        let skip = if op == 0xB0 { STATUS & !ZF } else { 0 };
        add(NONE, &[0x0F, op], Rm(0), false, skip);
        add(NONE, &[0x0F, op + 1], Rm(0), true, skip);
    }
    for op in [0xB6, 0xB7, 0xBE, 0xBF] {
        add(NONE, &[0x0F, op], Rm(0), true, 0);
    }
    add(F3, &[0x0F, 0xB8], Rm(0), true, 0);
    for op in [0xBC, 0xBD] {
        add(NONE, &[0x0F, op], Rm(0), true, STATUS & !ZF);
    }
    add(NONE, &[0x0F, 0xC7], SubMem(1), false, 0);
    add(NONE, &[0x0F, 0xC8], Plain, false, 0);
    add(NONE, &[0x48, 0x0F, 0xCF], Plain, false, 0);
    for op in [0xA4, 0xAC] {
        // The carry is undefined for a count above 16 on 16 bits.
        add(NONE, &[0x0F, op], Rm(1), true, AF | OF | CF);
        add(NONE, &[0x0F, op + 1], Rm(0), true, AF | OF | CF);
        add(NONE, &[0x48, 0x0F, op], Rm(1), false, AF | OF);
    }
    add(F2, &[0x0F, 0x38, 0xF0], Rm(0), false, 0);
    add(F2, &[0x0F, 0x38, 0xF1], Rm(0), true, 0);
    // SSE and MMX.
    for op in [0x10, 0x11, 0x51, 0x58, 0x59, 0x5C, 0x5D, 0x5E, 0x5F] {
        for p in [NONE, P66, F3, F2] {
            add(p, &[0x0F, op], Rm(0), false, 0);
        }
    }
    for op in [0x14, 0x15, 0x28, 0x29, 0x2E, 0x2F, 0x54, 0x55, 0x56, 0x57] {
        add(NONE, &[0x0F, op], Rm(0), false, 0);
        add(P66, &[0x0F, op], Rm(0), false, 0);
    }
    for op in [0x12, 0x13, 0x16, 0x17] {
        add(NONE, &[0x0F, op], Mem(0), false, 0);
        add(P66, &[0x0F, op], Mem(0), false, 0);
    }
    add(NONE, &[0x0F, 0x12], Reg(0), false, 0);
    add(NONE, &[0x0F, 0x16], Reg(0), false, 0);
    add(F3, &[0x0F, 0x12], Rm(0), false, 0);
    add(F2, &[0x0F, 0x12], Rm(0), false, 0);
    add(F3, &[0x0F, 0x16], Rm(0), false, 0);
    for op in [0x2A, 0x2C, 0x2D] {
        for p in [NONE, P66, F3, F2] {
            add(p, &[0x0F, op], Rm(0), false, 0);
        }
        add(F3, &[0x48, 0x0F, op], Rm(0), false, 0);
        add(F2, &[0x48, 0x0F, op], Rm(0), false, 0);
    }
    for p in [NONE, P66, F3, F2] {
        add(p, &[0x0F, 0x5A], Rm(0), false, 0);
        add(p, &[0x0F, 0xC2], Rm(1), false, 0);
        add(p, &[0x0F, 0x70], Rm(1), false, 0);
    }
    for p in [NONE, P66, F3] {
        add(p, &[0x0F, 0x5B], Rm(0), false, 0);
        add(p, &[0x0F, 0x6F], Rm(0), false, 0);
        add(p, &[0x0F, 0x7F], Rm(0), false, 0);
        add(p, &[0x0F, 0x7E], Rm(0), false, 0);
    }
    for p in [P66, F3, F2] {
        add(p, &[0x0F, 0xE6], Rm(0), false, 0);
    }
    for p in [P66, F2] {
        for op in [0x7C, 0x7D, 0xD0] {
            add(p, &[0x0F, op], Rm(0), false, 0);
        }
    }
    for p in [NONE, P66] {
        add(p, &[0x0F, 0x50], Reg(0), false, 0);
        add(p, &[0x0F, 0xC6], Rm(1), false, 0);
        add(p, &[0x0F, 0x6E], Rm(0), false, 0);
        add(p, &[0x48, 0x0F, 0x6E], Rm(0), false, 0);
        add(p, &[0x48, 0x0F, 0x7E], Rm(0), false, 0);
        add(p, &[0x0F, 0xC4], Rm(1), false, 0);
        add(p, &[0x0F, 0xC5], Reg(1), false, 0);
        add(p, &[0x0F, 0xD7], Reg(0), false, 0);
        for op in (0x60..=0x6B).chain(0x74..=0x76).chain(0xD1..=0xFE) {
            if !matches!(op, 0xD6 | 0xD7 | 0xE6 | 0xE7 | 0xF0 | 0xF7) {
                add(p, &[0x0F, op], Rm(0), false, 0);
            }
        }
        for (op, subs) in [(0x71, &[2, 4, 6][..]), (0x72, &[2, 4, 6]), (0x73, &[2, 6])] {
            for &s in subs {
                add(p, &[0x0F, op, 0xC0 | s << 3 | 3], Form::Plain, false, 0);
            }
        }
        for op in (0..=0xB).chain(0x1C..=0x1E) {
            add(p, &[0x0F, 0x38, op], Rm(0), false, 0);
        }
        add(p, &[0x0F, 0x3A, 0x0F], Rm(1), false, 0);
    }
    add(P66, &[0x0F, 0x6C], Rm(0), false, 0);
    add(P66, &[0x0F, 0x6D], Rm(0), false, 0);
    add(P66, &[0x0F, 0x73, 0xDB], Plain, false, 0);
    add(P66, &[0x0F, 0x73, 0xFB], Plain, false, 0);
    add(P66, &[0x0F, 0xD6], Rm(0), false, 0);
    for op in [0x10, 0x14, 0x15, 0x17]
        .into_iter()
        .chain(0x20..=0x25)
        .chain(0x28..=0x2B)
        .chain(0x30..=0x35)
        .chain(0x37..=0x41)
    {
        // PTEST clears the other flags, which Rosetta does not.
        let skip = if op == 0x17 { STATUS & !(ZF | CF) } else { 0 };
        add(
            P66,
            &[0x0F, 0x38, op],
            if op == 0x2A { Mem(0) } else { Rm(0) },
            false,
            skip,
        );
    }
    for op in (0x08..=0x0E)
        .chain(0x14..=0x17)
        .chain(0x20..=0x22)
        .chain(0x40..=0x42)
        .chain(0x60..=0x63)
    {
        add(P66, &[0x0F, 0x3A, op], Rm(1), false, 0);
    }
    add(P66, &[0x48, 0x0F, 0x3A, 0x16], Rm(1), false, 0);
    add(P66, &[0x48, 0x0F, 0x3A, 0x22], Rm(1), false, 0);
    // x87.
    for sub in 0..8 {
        for op in [0xD8, 0xDA, 0xDC, 0xDE] {
            add(NONE, &[op], SubMem(sub), false, 0);
        }
        add(NONE, &[0xD8, 0xC2 | sub << 3], Plain, false, 0);
        if !matches!(sub, 2 | 3) {
            add(NONE, &[0xDC, 0xC2 | sub << 3], Plain, false, 0);
            add(NONE, &[0xDE, 0xC1 | sub << 3], Plain, false, 0);
        }
        if sub < 7 {
            add(NONE, &[0xD9, 0xE8 | sub], Plain, false, 0);
        }
        if sub < 4 {
            add(NONE, &[0xDA, 0xC1 | sub << 3], Plain, false, 0);
            add(NONE, &[0xDB, 0xC1 | sub << 3], Plain, false, 0);
        }
    }
    for (op, subs) in [
        (0xD9, &[0, 2, 3, 5, 7][..]),
        (0xDB, &[0, 1, 2, 3, 5, 7]),
        (0xDD, &[0, 1, 2, 3, 7]),
        (0xDF, &[0, 1, 2, 3, 5, 6, 7]),
    ] {
        for &s in subs {
            add(NONE, &[op], SubMem(s), false, 0);
        }
    }
    for x in [
        0xC1, 0xC9, 0xE0, 0xE1, 0xE4, 0xE5, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8, 0xFA, 0xFC, 0xFD,
    ] {
        add(NONE, &[0xD9, x], Plain, false, 0);
    }
    for c in [
        [0xDA, 0xE9],
        [0xDE, 0xD9],
        [0xDB, 0xE9],
        [0xDB, 0xF1],
        [0xDF, 0xE9],
        [0xDF, 0xF1],
        [0xDD, 0xC1],
        [0xDD, 0xD1],
        [0xDD, 0xD9],
        [0xDD, 0xE1],
        [0xDD, 0xE9],
        [0xDF, 0xE0],
    ] {
        add(NONE, &c, Plain, false, 0);
    }
    v
}

fn build(c: &Case, r: &mut Random) -> Record {
    let mut code = c.prefix.to_vec();
    let mut op = c.opcode.as_slice();
    let mut imm_size = 4;
    let mut rex = 0;
    if op[0] == 0x48 && op.len() > 1 {
        rex = 0x48;
        op = &op[1..];
    }
    if c.sizes {
        match r.below(3) {
            0 => {
                code.push(0x66);
                imm_size = 2;
            }
            1 => rex = 0x48,
            _ => {}
        }
    }
    let modrm = match c.form {
        Form::Plain => None,
        Form::Rm(i) | Form::Mem(i) | Form::Reg(i) => {
            let mem = c.form == Form::Mem(i) || matches!(c.form, Form::Rm(_)) && r.below(2) == 0;
            Some((r.below(8) as u8, mem, i))
        }
        Form::Sub(s, i) => Some((s, r.below(2) == 0, i)),
        Form::SubMem(s) => Some((s, true, 0)),
    };
    let mut tail = Vec::new();
    if let Some((reg, mem, imm)) = modrm {
        if r.below(3) == 0 {
            // Any of the REX bits that keep the meaning.
            rex |= 0x40;
            if !matches!(c.form, Form::Sub(..) | Form::SubMem(_)) {
                rex |= r.pick(&[0, 4]);
            }
            if !mem {
                rex |= r.pick(&[0, 1]);
            }
        }
        if mem {
            // [rsi + disp8], 16-byte aligned.
            tail.push(0x46 | reg << 3);
            tail.push((r.below(8) * 16) as u8);
        } else {
            tail.push(0xC0 | reg << 3 | r.below(8) as u8);
        }
        let n = if imm == 9 { imm_size } else { imm };
        let mut v = r.next();
        if op == [0x0F, 0xC2] {
            v &= 7; // the other bits are reserved
        }
        tail.extend(&v.to_le_bytes()[..n as usize]);
    } else if op.len() > 2 && matches!(op[1], 0x71..=0x73) {
        tail.push(r.below(70) as u8);
    }
    if rex != 0 {
        code.push(rex);
    }
    code.extend(op);
    code.extend(tail);
    let mut bytes = [0x90; 32];
    bytes[..code.len()].copy_from_slice(&code);

    let mut regs = std::array::from_fn(|_| r.int());
    if r.below(2) == 0 {
        // Something a division can take.
        regs[DX] = r.below(3);
    }
    regs[SP] = DATA + 0x80;
    regs[BP] = DATA + 0xA0;
    regs[SI] = DATA;
    regs[DI] = DATA + 0x40;
    if op == [0xD7] {
        regs[BX] = DATA;
    }
    let mut fx = [0u8; 512];
    let mmx = c.prefix.is_empty();
    let rc = r.below(4) as u16;
    let pc = r.pick(&[3, 3, 3, 0, 2]) as u16;
    fx[..2].copy_from_slice(&(0x7F | rc << 10 | pc << 8).to_le_bytes());
    // MMX starts from a stack in its place, as programs leave it.
    let top = if op[0] == 0x0F { 0 } else { r.below(8) as u16 };
    fx[2..4].copy_from_slice(&(top << 11).to_le_bytes());
    // Mostly with room for one more number.
    fx[4] = match r.below(8) {
        0 => r.next() as u8,
        1 => 0xFF,
        _ => !(1 << ((top + 7) & 7)) as u8,
    };
    let round = if r.below(2) == 0 {
        r.below(4) as u32
    } else {
        0
    };
    // Tiny numbers as zeros, as graphics wants.
    let zeros = if r.below(3) == 0 { 0x8040 } else { 0 };
    fx[24..28].copy_from_slice(&(0x1F80 | round << 13 | zeros).to_le_bytes());
    for i in 0..8 {
        let (m, e) = if mmx && op[0] == 0x0F {
            (r.xmm() as u64, 0xFFFF)
        } else {
            r.f80()
        };
        fx[32 + 16 * i..][..8].copy_from_slice(&m.to_le_bytes());
        fx[40 + 16 * i..][..2].copy_from_slice(&e.to_le_bytes());
    }
    for i in 0..16 {
        fx[160 + 16 * i..][..16].copy_from_slice(&r.xmm().to_le_bytes());
    }
    let mut mem = [0u8; 256];
    for i in 0..16 {
        let v = if op[0] == 0xDB {
            let (m, e) = r.f80();
            m as u128 | (e as u128) << 64
        } else if op[0] >= 0xD8 && op[0] <= 0xDF && r.below(2) == 0 {
            r.f64() as u128
        } else {
            r.xmm()
        };
        mem[16 * i..][..16].copy_from_slice(&v.to_le_bytes());
    }
    Record {
        regs,
        flags: (r.next() as u32 & STATUS | 0x202) as u64,
        code: bytes,
        // Tells the oracle to load the MMX registers.
        fault: (op[0] == 0x0F && (mmx || c.prefix == P66 && matches!(op[1], 0x2A | 0x2C | 0x2D)))
            as u64,
        fx,
        mem,
    }
}

fn interpret(cpu: &mut Interpreter, r: &Record) -> Record {
    cpu.mem.write(DATA, &r.mem);
    cpu.mem.write(CODE, &r.code);
    // The fields of FXSAVE sit at the end of the page of data.
    cpu.mem.write(BASE + 0x1000, &r.fx);
    cpu.osz = 8;
    cpu.fxrstor(DS, BASE + 0x1000).unwrap();
    cpu.regs = r.regs;
    cpu.flags = r.flags as u32;
    cpu.rip = CODE;
    let mut out = r.clone();
    out.fault = 0;
    loop {
        cpu.start_rip = cpu.rip;
        let done = cpu.jit.on && cpu.jit_run(1) == 0;
        match if done { Ok(()) } else { cpu.step() } {
            Ok(()) if cpu.rip == CODE => {}
            Ok(()) => break,
            Err(Trap::Fault { vector, .. }) => {
                out.fault = vector as u64 + 100;
                return out;
            }
            Err(e) => panic!("{e:?}"),
        }
    }
    out.regs = cpu.regs;
    out.flags = cpu.flags as u64;
    cpu.osz = 8;
    cpu.fxsave(DS, BASE + 0x1000).unwrap();
    cpu.mem.read(BASE + 0x1000, &mut out.fx);
    cpu.mem.read(DATA, &mut out.mem);
    out
}

/// What differs, in words; None if nothing that counts does.
fn difference(c: &Case, want: &Record, got: &Record) -> Option<String> {
    if (want.fault != 0) != (got.fault != 0) {
        return Some(format!("fault {} here {}", want.fault, got.fault));
    }
    if want.fault != 0 {
        return None;
    }
    if matches!(c.opcode[..], [0xD9, 0xF5 | 0xF8]) && want.fx[3] & 4 != 0 {
        // A partial remainder, to be continued: here it is always done in
        // one go.
        return None;
    }
    if c.opcode == [0xD9, 0xF4] && want.fx[2] & 0x40 != 0
        || want.fx[48..58] == [0, 0, 0, 0, 0, 0, 0, 0xC0, 0xFF, 0xFF] && c.opcode == [0xD9, 0xF4]
    {
        // FXTRACT of an infinity or with the stack full: Rosetta gives the
        // indefinite where the manual says otherwise.
        return None;
    }
    let mut s = String::new();
    for i in 0..16 {
        // CMPXCHG on 32 bits: Rosetta clears the high half of the
        // register it does not write, which processors leave alone.
        let m = if c.opcode == [0x0F, 0xB1] {
            0xFFFF_FFFF
        } else {
            u64::MAX
        };
        if (want.regs[i] ^ got.regs[i]) & m != 0 {
            s += &format!(" r{i} {:x} here {:x}", want.regs[i], got.regs[i]);
        }
    }
    let m = (STATUS & !c.skip) as u64;
    if (want.flags ^ got.flags) & m != 0 {
        s += &format!(" flags {:x} here {:x}", want.flags & m, got.flags & m);
    }
    let x87 = c.opcode[0] >= 0xD8 && c.opcode[0] <= 0xDF && c.opcode.first() != Some(&0x48);
    for i in 0..8 {
        let top = want.fx[3] as usize >> 3 & 7;
        if x87 && want.fx[4] >> ((top + i) & 7) & 1 == 0 {
            continue; // empty: the contents do not matter
        }
        let at = 32 + 16 * i..42 + 16 * i;
        // MMX writes ones in the exponent; the rest is not looked at.
        let at = if x87 { at } else { at.start..at.start + 8 };
        if want.fx[at.clone()] != got.fx[at.clone()] {
            s += &format!(
                " st{i} {:02x?} here {:02x?}",
                &want.fx[at.clone()],
                &got.fx[at]
            );
        }
    }
    if x87 {
        let w = |r: &Record| u16::from_le_bytes([r.fx[2], r.fx[3]]) & !(2 | C1);
        if w(want) != w(got) || want.fx[4] != got.fx[4] {
            s += &format!(
                " fsw {:x}/{:x} here {:x}/{:x}",
                w(want),
                want.fx[4],
                w(got),
                got.fx[4]
            );
        }
    }
    for i in 0..16 {
        let at = 160 + 16 * i..176 + 16 * i;
        // Rosetta subtracts by adding the opposite in HSUB and ADDSUB, and
        // then a NaN has the other sign.
        let sign = matches!(c.opcode[..], [0x0F, 0x7D | 0xD0]);
        let same = |r: &Record| -> Vec<u8> {
            let mut v = r.fx[at.clone()].to_vec();
            for k in [3, 7, 11, 15].into_iter().filter(|_| sign) {
                v[k] &= 0x7F;
            }
            v
        };
        if same(want) != same(got) {
            s += &format!(
                " xmm{i} {:02x?} here {:02x?}",
                &want.fx[at.clone()],
                &got.fx[at]
            );
        }
    }
    if want.mem != got.mem {
        let i = (0..256).find(|&i| want.mem[i] != got.mem[i]).unwrap() & !15;
        s += &format!(
            " mem+{i:x} {:02x?} here {:02x?}",
            &want.mem[i..i + 16],
            &got.mem[i..i + 16]
        );
    }
    (!s.is_empty()).then_some(s)
}

const C1: u16 = 1 << 9;

/// FPREM1 gives the remainder nearest to zero, but Rosetta now and then
/// the one on the other side: then the two add up to the divisor, exactly,
/// and ours is the smaller one.
fn rosetta_missed_nearest(input: &Record, want: &Record, got: &Record) -> bool {
    // Magnitudes as whole numbers, in units of 2^(e - 16383 - 63).
    let part = |r: &Record, i: usize| {
        let b = &r.fx[32 + 16 * i..];
        let m = u64::from_le_bytes(b[..8].try_into().unwrap());
        (
            m as u128,
            (u16::from_le_bytes([b[8], b[9]]) & 0x7FFF) as u32,
        )
    };
    let (ours, theirs, divisor) = (part(got, 0), part(want, 0), part(input, 1));
    let low = ours.1.min(theirs.1).min(divisor.1);
    let whole = |v: (u128, u32)| (v.1 - low < 64).then(|| v.0 << (v.1 - low));
    match (whole(ours), whole(theirs), whole(divisor)) {
        (Some(a), Some(b), Some(c)) => a < b && a + b == c,
        _ => false,
    }
}

#[test]
fn same_as_rosetta() {
    let ok = |c: &mut Command| c.output().is_ok_and(|o| o.status.success());
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("oracle");
    let source = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/oracle/oracle.c");
    if !ok(Command::new("arch").args(["-x86_64", "/usr/bin/true"]))
        || !ok(Command::new("clang")
            .args(["-arch", "x86_64", "-O1", "-o"])
            .arg(&exe)
            .arg(source))
    {
        eprintln!("skipping: no Rosetta or no compiler");
        return;
    }
    let rounds: usize = std::env::var("CARDBOX_ORACLE_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(60);
    let seed = std::env::var("CARDBOX_ORACLE_SEED")
        .ok()
        .and_then(|v| v.parse().ok());
    let mut random = Random(seed.unwrap_or(0x1234_5678_9ABC_DEF1));
    let cases = cases();
    let mut input = Vec::new();
    for c in &cases {
        for _ in 0..rounds {
            input.push(build(c, &mut random));
        }
    }
    let (from, to) = (dir.path().join("in"), dir.path().join("out"));
    std::fs::write(
        &from,
        input.iter().flat_map(Record::bytes).collect::<Vec<_>>(),
    )
    .unwrap();
    assert!(
        ok(Command::new(&exe).arg(&from).arg(&to)),
        "the oracle failed"
    );
    let out = std::fs::read(&to).unwrap();
    assert_eq!(out.len(), input.len() * SIZE);

    let mut mem = GuestMemory::new(1).unwrap();
    mem.add_region(BASE, 0x4000, false).unwrap();
    let mut cpu = Interpreter::new(Arc::new(mem));
    let mut io = TestIo::default();
    let io: *mut (dyn IoHandler + '_) = &mut io;
    // SAFETY: the devices outlive the processor's use of them.
    cpu.io = Some(unsafe { std::mem::transmute::<*mut dyn IoHandler, *mut dyn IoHandler>(io) });
    cpu.cr0 = CR0_PE | CR0_NE | CR0_MP;
    cpu.cr4 = CR4_PAE | CR4_OSFXSR;
    cpu.efer = EFER_LMA | EFER_LME | EFER_SCE | EFER_NXE;
    cpu.segs[CS] = Segment::new(0x2B, 0, u32::MAX, 0xA0FB);
    cpu.cpl = 3;
    cpu.update_code_mode();
    (cpu.jit.longest, cpu.jit.patience) = (1, u32::MAX);
    if std::env::var_os("CARDBOX_ORACLE_SEVERAL").is_some() {
        SEVERAL.store(true, Ordering::SeqCst);
        cpu.count = 2;
    }

    let mut bad: BTreeMap<usize, (usize, String)> = BTreeMap::new();
    for (i, r) in input.iter().enumerate() {
        let want = Record::parse(&out[i * SIZE..][..SIZE]);
        let k = i / rounds;
        // Once with the interpreter and once with the translator.
        for jit in [false, true] {
            cpu.jit.on = jit;
            let got = interpret(&mut cpu, r);
            if cases[k].opcode == [0xD9, 0xF5] && rosetta_missed_nearest(r, &want, &got) {
                continue;
            }
            if let Some(d) = difference(&cases[k], &want, &got) {
                if std::env::var("CARDBOX_ORACLE_SHOW").is_ok_and(|v| cases[k].name.contains(&v)) {
                    eprintln!(
                        "{} st0 {:02x?} fsw {:02x?}{d}",
                        cases[k].name,
                        &r.fx[32..42],
                        &r.fx[..5]
                    );
                }
                let e = bad.entry(k).or_insert_with(|| {
                    (
                        0,
                        format!(
                            "{:02x?}{} {d}",
                            &r.code[..12],
                            if jit { " translated" } else { "" }
                        ),
                    )
                });
                e.0 += 1;
            }
        }
    }
    if cpu.jit.on {
        eprintln!("exits and blocks of the translator: {:?}", cpu.jit.stats);
        assert!(
            cpu.jit.stats[5] as usize > input.len() / 4,
            "hardly anything was translated"
        );
    }
    for (k, (n, d)) in &bad {
        eprintln!("{} : {n} of {rounds}: {d}", cases[*k].name);
    }
    assert!(
        bad.is_empty(),
        "{} of {} instructions differ",
        bad.len(),
        cases.len()
    );
}

/// What a run of random instructions leaves.
#[derive(Debug, PartialEq)]
struct Outcome {
    regs: [u64; 16],
    xmm: [u128; 16],
    rip: u64,
    flags: u32,
    fault: Option<u8>,
    mem: Vec<u8>,
}

/// Random sequences give the same with and without the translator, in
/// 64-bit and in 32-bit code. `CARDBOX_ORACLE_ROUNDS` times 100.
#[test]
fn translated_sequences() {
    let env = |name: &str, or: u64| {
        std::env::var(name)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(or)
    };
    let rounds = 100 * env("CARDBOX_ORACLE_ROUNDS", 60);
    let mut r = Random(env("CARDBOX_ORACLE_SEED", 1));
    let cases: Vec<Case> = cases()
        .into_iter()
        .filter(|c| match c.opcode[..] {
            // Integer instructions; not those that leave undefined flags
            // in a register or in the others (LAHF, PUSHF, BSF).
            [
                0x0F,
                0x40..=0x4F
                | 0x90..=0x9F
                | 0xA3..=0xAF
                | 0xB0..=0xBB
                | 0xB8
                | 0xBE..=0xC1
                | 0xC3
                | 0xC7..=0xCF,
                ..,
            ] => true,
            [
                0x0F,
                0x10..=0x17 | 0x28..=0x2F | 0x51..=0x5F | 0x60..=0x7F | 0xC6 | 0xD4..=0xFE,
            ] => {
                // Not MMX: it shares its registers with the x87.
                !c.prefix.is_empty() && !matches!(c.opcode[1], 0x2A)
                    || c.prefix.first().is_some_and(|&p| p != 0x66)
                    || !matches!(c.opcode[1], 0x2A | 0x2C | 0x2D | 0x60..)
                    || c.opcode[1] == 0xC6
            }
            [0x0F, 0x38 | 0x3A, _] => !c.prefix.is_empty(),
            [0x0F, ..] => false,
            [o] => o < 0xD4 && !matches!(o, 0x9C..=0x9F | 0x27 | 0x2F | 0x37 | 0x3F),
            [0xF6 | 0xF7 | 0xFE | 0xFF, ..] => true,
            _ => false,
        })
        .collect();
    let mut cpu = Interpreter::new(Arc::new(GuestMemory::new(1).unwrap()));
    if !cpu.jit.on {
        return;
    }
    let mut io = TestIo::default();
    let io: *mut (dyn IoHandler + '_) = &mut io;
    // SAFETY: the devices outlive the processor's use of them.
    cpu.io = Some(unsafe { std::mem::transmute::<*mut dyn IoHandler, *mut dyn IoHandler>(io) });
    cpu.cr0 = CR0_PE | CR0_NE | CR0_MP;
    cpu.cr4 = CR4_PAE | CR4_OSFXSR;
    cpu.cpl = 3;
    cpu.jit.patience = u32::MAX;
    // As in a machine with more processors, though the others do nothing.
    if env("CARDBOX_ORACLE_SEVERAL", 0) != 0 {
        SEVERAL.store(true, Ordering::SeqCst);
        cpu.count = 2;
    }
    for s in [ES, SS, DS, FS, GS] {
        cpu.segs[s] = Segment::new(0x33, 0, u32::MAX, 0xC0F3);
    }
    let blank = vec![0; 1 << 20];
    let (mut translated, mut bad) = (0u64, 0);
    for round in 0..rounds {
        let long = round % 2 == 0;
        // The data on another page, or next to the code.
        let data = if round % 4 < 2 { 0x1_0800u64 } else { 0x1_2800 };
        // Or some instruction goes on in the next page.
        let code = if round % 8 < 4 {
            0x1_2000u64
        } else {
            0x1_3000 - 8 * (1 + r.below(24))
        };
        // FS moves the data a bit, and ends in the middle of it.
        cpu.segs[FS] = Segment::new(0x33, 0x10, data as u32 + 0x5F, 0x40F3);
        cpu.efer = if long {
            EFER_LMA | EFER_LME | EFER_NXE
        } else {
            0
        };
        cpu.segs[CS] = Segment::new(0x2B, 0, u32::MAX, if long { 0xA0FB } else { 0xC0FB });
        cpu.update_code_mode();
        let mut bytes = Vec::new();
        let mut names = Vec::new();
        let mut first = None;
        for _ in 0..8 {
            let c = &cases[r.below(cases.len() as u64) as usize];
            let b = build(c, &mut r);
            names.push(format!("{} {:02x?}", c.name, &b.code[..10]));
            if r.below(4) == 0 {
                names.push("fs".into());
                bytes.push(0x64);
            }
            if r.below(6) == 0 {
                names.push("lock".into());
                bytes.push(0xF0);
            }
            bytes.extend(&b.code[..16]);
            // The address of the data again; then maybe a jump.
            if long {
                bytes.push(0x48);
                bytes.push(0xBE);
                bytes.extend(data.to_le_bytes());
            } else {
                bytes.push(0xBE);
                bytes.extend((data as u32).to_le_bytes());
            }
            if r.below(2) == 0 {
                let cc = 0x70 | r.below(16) as u8;
                names.push(format!("jcc {cc:02x}"));
                bytes.extend([cc, 2, 0xFF, 0xC7]);
            }
            first.get_or_insert(b);
        }
        // HLT: a fault for a program.
        bytes.extend([0xF4; 16]);
        let first = first.unwrap();
        let mut run = |jit: bool| {
            cpu.jit.on = jit;
            for r in cpu.mem.regions() {
                cpu.mem.write(r.gpa().unwrap(), &blank[..r.size as usize]);
            }
            cpu.mem.write(data - 0x100, &[0x5A; 0x300]);
            cpu.mem.write(data, &first.mem);
            cpu.mem.write(code, &bytes);
            cpu.regs = first.regs;
            if !long {
                cpu.regs.iter_mut().for_each(|r| *r &= 0xFFFF_FFFF);
                cpu.regs[8..].fill(0);
            }
            cpu.regs[SI] = data;
            cpu.regs[SP] = data + 0x180;
            cpu.xmm = std::array::from_fn(|i| {
                u128::from_le_bytes(first.fx[160 + 16 * i..176 + 16 * i].try_into().unwrap())
            });
            cpu.mxcsr = u32::from_le_bytes(first.fx[24..28].try_into().unwrap());
            cpu.fpu = fpu::Fpu::new();
            cpu.flags = first.flags as u32;
            cpu.rip = code;
            let mut fault = None;
            for _ in 0..1000 {
                if jit {
                    translated += 1;
                    if cpu.jit_run(4096) == 0 {
                        continue;
                    }
                }
                cpu.start_rip = cpu.rip;
                let (flags, sp) = (cpu.flags, cpu.regs[SP]);
                match cpu.step() {
                    Ok(()) => {}
                    Err(Trap::Fault { vector, .. }) => {
                        (cpu.rip, cpu.flags, cpu.regs[SP]) = (cpu.start_rip, flags, sp);
                        fault = Some(vector);
                        break;
                    }
                    Err(_) => break,
                }
            }
            let mut mem = vec![0; 0x300];
            cpu.mem.read(data - 0x100, &mut mem);
            Outcome {
                regs: cpu.regs,
                xmm: cpu.xmm,
                rip: cpu.rip,
                flags: cpu.flags & !AF,
                fault,
                mem,
            }
        };
        let want = run(false);
        let got = run(true);
        if want != got {
            bad += 1;
            if bad <= 4 {
                eprintln!("--- round {round} long {long}\n{names:#?}");
                for i in 0..16 {
                    if want.regs[i] != got.regs[i] {
                        eprintln!("r{i} {:x} here {:x}", want.regs[i], got.regs[i]);
                    }
                }
                for i in 0..16 {
                    if want.xmm[i] != got.xmm[i] {
                        eprintln!("xmm{i} {:032x} here {:032x}", want.xmm[i], got.xmm[i]);
                    }
                }
                eprintln!(
                    "rip {:x} here {:x}, flags {:x} here {:x}, fault {:?} here {:?}, memory same: {}",
                    want.rip - code,
                    got.rip.wrapping_sub(code),
                    want.flags,
                    got.flags,
                    want.fault,
                    got.fault,
                    want.mem == got.mem
                );
            }
        }
    }
    eprintln!(
        "{rounds} sequences, translator entered {translated} times: {:?}",
        cpu.jit.stats
    );
    assert!(bad == 0, "{bad} of {rounds} sequences differ");
}
