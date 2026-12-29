//! One block of x86 instructions into ARM ones.

use super::asm::*;
use super::*;

/// Why translated code returned.
#[derive(Clone, Copy)]
pub(super) enum Reason {
    /// To a block not found in the table of jumps.
    Jump = 0,
    /// To a block of the same page; the jump can be completed.
    Link = 1,
    /// The interpreter must do the next instruction.
    Interpret = 2,
    /// Too many instructions.
    Budget = 3,
}

// ARM registers. 18 belongs to the system.
const READ: u32 = 5;
const WRITE: u32 = 6;
const EPOCH: u32 = 7;
pub(super) const DST: u32 = 25;
const SRC: u32 = 26;
const LEFT: u32 = 27;
pub(super) const CPU: u32 = 28;
/// The page of the guest address of the block.
const PAGE: u32 = 29;
/// The host address of an operand that is read and then written.
const PLACE: u32 = 30;

const REGS: usize = offset_of!(Interpreter, regs);
const JIT: usize = offset_of!(Interpreter, jit);

/// The ARM register that holds guest register `r`.
pub(super) fn g(r: usize) -> u32 {
    if r < 10 { 8 + r as u32 } else { 9 + r as u32 }
}

/// The function that enters translated code and, in it, the place to
/// return from and the three that blocks call.
pub(super) fn frame() -> (Vec<u32>, [usize; 4]) {
    let mut a = Asm::default();
    let saved = [(19, 20), (21, 22), (23, 24), (25, 26), (27, 28), (29, 30)];
    a.sub_imm(true, 31, 31, 96);
    for (i, (x, y)) in saved.into_iter().enumerate() {
        a.stp(x, y, 31, 16 * i as i32);
    }
    a.mov(true, CPU, 0);
    a.mov(true, LEFT, 2);
    let regs = |a: &mut Asm| {
        a.mov_imm(3, REGS as u64);
        a.add(true, 3, 3, CPU);
    };
    regs(&mut a);
    for r in (0..16).step_by(2) {
        a.ldp(g(r), g(r + 1), 3, 8 * r as i32);
    }
    a.ldr(3, READ, CPU, JIT + offset_of!(Jit, read));
    a.ldr(3, WRITE, CPU, JIT + offset_of!(Jit, write));
    a.ldr(3, EPOCH, CPU, JIT + offset_of!(Jit, epoch));
    a.ldr(3, DST, CPU, JIT + offset_of!(Jit, dst));
    a.ldr(3, SRC, CPU, JIT + offset_of!(Jit, src));
    a.ldr(3, PAGE, CPU, JIT + offset_of!(Jit, page));
    a.br(1);
    let leave = a.here();
    // 0: the new RIP, 1: the reason.
    regs(&mut a);
    for r in (0..16).step_by(2) {
        a.stp(g(r), g(r + 1), 3, 8 * r as i32);
    }
    a.str(3, 0, CPU, offset_of!(Interpreter, rip));
    a.str(3, 1, CPU, JIT + offset_of!(Jit, exit));
    a.str(3, DST, CPU, JIT + offset_of!(Jit, dst));
    a.str(3, SRC, CPU, JIT + offset_of!(Jit, src));
    a.mov(true, 0, LEFT);
    for (i, (x, y)) in saved.into_iter().enumerate() {
        a.ldp(x, y, 31, 16 * i as i32);
    }
    a.add_imm(true, 31, 31, 96);
    a.ret();

    // A page is missing. 0: the address, 1: what for; answers in 0.
    let miss = a.here();
    let kept = [
        (5, 6),
        (7, 8),
        (9, 10),
        (11, 12),
        (13, 14),
        (15, 16),
        (17, 30),
    ];
    a.sub_imm(true, 31, 31, 112);
    for (i, (x, y)) in kept.into_iter().enumerate() {
        a.stp(x, y, 31, 16 * i as i32);
    }
    a.mov(true, 2, 1);
    a.mov(true, 1, 0);
    a.mov(true, 0, CPU);
    a.ldr(3, 4, CPU, JIT + offset_of!(Jit, bring));
    a.blr(4);
    for (i, (x, y)) in kept.into_iter().enumerate() {
        a.ldp(x, y, 31, 16 * i as i32);
    }
    a.add_imm(true, 31, 31, 112);
    a.ret();

    // Interprets one instruction. 1: its address, 2: the next.
    let help = a.here();
    a.sub_imm(true, 31, 31, 16);
    a.stp(30, 30, 31, 0);
    regs(&mut a);
    for r in (0..16).step_by(2) {
        a.stp(g(r), g(r + 1), 3, 8 * r as i32);
    }
    a.mov(true, 0, CPU);
    a.ldr(3, 4, CPU, JIT + offset_of!(Jit, step));
    a.blr(4);
    regs(&mut a);
    for r in (0..16).step_by(2) {
        a.ldp(g(r), g(r + 1), 3, 8 * r as i32);
    }
    a.ldr(3, READ, CPU, JIT + offset_of!(Jit, read));
    a.ldr(3, WRITE, CPU, JIT + offset_of!(Jit, write));
    a.ldr(3, EPOCH, CPU, JIT + offset_of!(Jit, epoch));
    a.ldr(3, 30, 31, 0);
    a.add_imm(true, 31, 31, 16);
    a.ret();

    // Computes the flags; keeps everything but 4 and 30.
    let settle = a.here();
    let kept = [
        (0, 1),
        (2, 3),
        (5, 6),
        (7, 8),
        (9, 10),
        (11, 12),
        (13, 14),
        (15, 16),
        (17, 30),
    ];
    a.sub_imm(true, 31, 31, 144);
    for (i, (x, y)) in kept.into_iter().enumerate() {
        a.stp(x, y, 31, 16 * i as i32);
    }
    a.mov(true, 0, CPU);
    a.mov(true, 1, DST);
    a.mov(true, 2, SRC);
    a.ldr(3, 4, CPU, JIT + offset_of!(Jit, flags));
    a.blr(4);
    a.mov(true, DST, 0);
    for (i, (x, y)) in kept.into_iter().enumerate() {
        a.ldp(x, y, 31, 16 * i as i32);
    }
    a.add_imm(true, 31, 31, 144);
    a.ret();
    (a.code, [leave, miss, help, settle])
}

/// The instruction is left to the interpreter.
pub(super) struct Unknown;

pub(super) type T<V> = std::result::Result<V, Unknown>;

#[derive(Clone, Copy)]
pub(super) struct Address {
    base: Option<usize>,
    index: Option<(usize, u32)>,
    disp: i64,
    seg: Option<usize>,
    /// `disp` is an address of the guest, near the code.
    relative: bool,
}

#[derive(Clone, Copy)]
pub(super) enum Rm {
    Reg(usize),
    Mem(Address),
}

/// A way out of the block, written after it.
struct Stub {
    holes: Vec<Hole>,
    rip: u64,
    reason: Reason,
    cc: Cc,
    /// Instructions counted at the start of the block and not done.
    undone: usize,
}

/// A page missing in the TLB: brought there, the instruction starts again.
struct Miss {
    hole: Hole,
    /// The bytes, and 256 for writing.
    what: u32,
    /// The start of the instruction.
    again: usize,
    rip: u64,
    cc: Cc,
    undone: usize,
}

/// Lists of a block, kept from one to the next: only for their memory.
#[derive(Default)]
pub(super) struct Work {
    code: Vec<u32>,
    stubs: Vec<Stub>,
    slow: Vec<Hole>,
    missing: Vec<(Hole, u32)>,
    misses: Vec<Miss>,
    helps: Vec<(Hole, Cc, usize)>,
}

impl Work {
    pub(super) fn with(mut self, code: Vec<u32>) -> Self {
        self.code = code;
        self.code.clear();
        self
    }
}

pub(super) struct Translated {
    pub(super) work: Work,
    pub(super) code: Vec<u32>,
    pub(super) count: usize,
    /// Bytes looked at.
    pub(super) read: usize,
    /// Not even one instruction: the first goes on in the next page.
    pub(super) cut: bool,
}

pub(super) struct Block<'a> {
    pub(super) a: Asm,
    pub(super) bytes: &'a [u8],
    pub(super) at: usize,
    start: u64,
    code64: bool,
    extra: u32,
    /// SSE is on.
    pub(super) sse: bool,
    /// MXCSR is the usual one.
    pub(super) float: bool,
    /// Tiny numbers are zeros (the host is set the same way).
    pub(super) zeros: bool,
    base: usize,
    cc: Cc,
    first: Cc,
    count: usize,
    stubs: Vec<Stub>,
    /// Jumps to the interpreter in the current instruction.
    pub(super) slow: Vec<Hole>,
    /// The same for pages missing in the TLB.
    missing: Vec<(Hole, u32)>,
    misses: Vec<Miss>,
    /// After interpreted instructions: what follows is not good.
    helps: Vec<(Hole, Cc, usize)>,
    /// The instruction must be atomic, and where it starts again when it was
    /// not.
    atomic: Option<usize>,
    again: Vec<Hole>,
    ended: bool,
    /// The bytes ended before the instruction.
    short: bool,

    // The current instruction.
    pub(super) rex: u8,
    pub(super) op16: bool,
    pub(super) rep: u8,
    seg: Option<usize>,
}

fn size(n: u32) -> u32 {
    n.trailing_zeros()
}

/// For the statistics: the opcode, after the prefixes.
pub(super) fn opcode(bytes: &[u8], code64: bool) -> Option<u32> {
    let mut at = 0;
    let mut prefix = 0;
    loop {
        let b = *bytes.get(at)? as u32;
        match b {
            0x66 | 0xF2 | 0xF3 => prefix = b,
            0x26 | 0x2E | 0x36 | 0x3E | 0x64 | 0x65 | 0xF0 => {}
            0x40..=0x4F if code64 => {}
            0x0F => {
                let op = *bytes.get(at + 1)? as u32;
                if matches!(op, 0x38 | 0x3A) {
                    return Some(0x0F_0000 | op << 8 | *bytes.get(at + 2)? as u32);
                }
                return Some(prefix << 16 | 0x0F00 | op);
            }
            0x80..=0x83 | 0xC0 | 0xC1 | 0xD0..=0xDF | 0xF6 | 0xF7 | 0xFE | 0xFF => {
                let m = *bytes.get(at + 1)? as u32;
                return Some(prefix << 16 | b | (m >> 3 & 7) << 12);
            }
            _ => return Some(prefix << 16 | b),
        }
        at += 1;
    }
}

impl<'a> Block<'a> {
    pub(super) fn new(
        bytes: &'a [u8],
        start: u64,
        mode: u32,
        cc: Cc,
        base: usize,
        work: Work,
    ) -> Self {
        Block {
            a: Asm { code: work.code },
            bytes,
            at: 0,
            start,
            code64: mode & 1 != 0,
            extra: mode >> 1,
            sse: mode & 8 != 0,
            float: mode & 16 != 0,
            zeros: mode & 32 != 0,
            base,
            cc,
            first: cc,
            count: 0,
            stubs: work.stubs,
            slow: work.slow,
            missing: work.missing,
            misses: work.misses,
            helps: work.helps,
            atomic: None,
            again: Vec::new(),
            ended: false,
            short: false,
            rex: 0,
            op16: false,
            rep: 0,
            seg: None,
        }
    }

    /// Translates up to `longest` instructions. `next`: the host address of
    /// the page after, if the instruction (only one) goes on there.
    pub(super) fn translate(mut self, longest: usize, next: Option<u64>) -> Translated {
        // Counts the instructions; the number comes at the end.
        self.a.sub_imm(true, LEFT, LEFT, 0);
        self.a.cmp_imm(true, LEFT, 0);
        let over = self.a.b_cond(MI);
        if let Some(next) = next {
            self.check_next_page(next);
        }
        let mut cut = false;
        let mut read = 0;
        while !self.ended {
            let (at, code, cc) = (self.at, self.a.here(), self.cc);
            let stubs = self.stubs.len();
            if self.count == longest || code > 3000 {
                self.store_cc();
                self.goto(self.start.wrapping_add(at as u64));
                break;
            }
            self.short = false;
            match self.instruction() {
                Ok(()) => {
                    self.count += 1;
                    if let Some(at) = self.atomic.take() {
                        self.try_again(at);
                    }
                    for (hole, what) in self.missing.drain(..) {
                        self.misses.push(Miss {
                            hole,
                            what,
                            again: code,
                            rip: self.start.wrapping_add(at as u64),
                            cc,
                            undone: self.count - 1,
                        });
                    }
                    if !self.slow.is_empty() {
                        let holes = std::mem::take(&mut self.slow);
                        self.stubs.push(Stub {
                            holes,
                            rip: self.start.wrapping_add(at as u64),
                            reason: Reason::Interpret,
                            cc,
                            undone: self.count - 1,
                        });
                    }
                }
                Err(Unknown) => {
                    // The longest instruction.
                    read = at + 15;
                    self.a.code.truncate(code);
                    self.stubs.truncate(stubs);
                    self.slow.clear();
                    self.missing.clear();
                    self.again.clear();
                    self.atomic = None;
                    (self.at, self.cc) = (at, cc);
                    if self.short {
                        cut = self.count == 0;
                        if !cut {
                            // To the block of that instruction alone.
                            self.guest_address(0, self.start.wrapping_add(at as u64));
                            self.jump();
                        }
                        break;
                    }
                    if self.helped().is_ok() {
                        self.count += 1;
                        continue;
                    }
                    (self.at, self.cc) = (at, cc);
                    let h = self.a.b();
                    self.stubs.push(Stub {
                        holes: vec![h],
                        rip: self.start.wrapping_add(at as u64),
                        reason: Reason::Interpret,
                        cc,
                        undone: self.count,
                    });
                    break;
                }
            }
        }
        let count = self.count;
        self.a.code[0] |= (count as u32) << 10;
        self.stubs.push(Stub {
            holes: vec![over],
            rip: self.start,
            reason: Reason::Budget,
            cc: self.first,
            undone: 0,
        });
        let mut misses = std::mem::take(&mut self.misses);
        for m in misses.drain(..) {
            self.a.land(m.hole);
            self.a.mov_imm(1, m.what as u64);
            self.a.ldr(3, 4, CPU, JIT + offset_of!(Jit, miss));
            self.a.blr(4);
            let failed = self.a.cbnz(true, 0);
            let here = self.a.here();
            self.a.put(branch(here, m.again));
            self.a.land(failed);
            if count > m.undone {
                self.a.add_imm(true, LEFT, LEFT, (count - m.undone) as u32);
            }
            self.guest_address(0, m.rip);
            self.leave_block(Reason::Interpret, m.cc, 0);
        }
        let mut helps = std::mem::take(&mut self.helps);
        for (hole, cc, done) in helps.drain(..) {
            self.a.land(hole);
            // Register 0 is 1 if the instruction is done, 2 if not.
            self.a.sub_imm(true, 0, 0, 1);
            self.a.add(true, LEFT, LEFT, 0);
            if count > done {
                self.a.add_imm(true, LEFT, LEFT, (count - done) as u32);
            }
            self.a.ldr(3, 0, CPU, offset_of!(Interpreter, rip));
            self.leave_block(Reason::Interpret, cc, 0);
        }
        let mut stubs = std::mem::take(&mut self.stubs);
        for s in stubs.drain(..) {
            let site = self.base + s.holes[0].0;
            for h in &s.holes {
                self.a.land(*h);
            }
            // `undone` holds how many were done until here.
            let undone = match s.reason {
                Reason::Interpret => count - s.undone,
                Reason::Budget => count,
                _ => 0,
            };
            if undone > 0 {
                self.a.add_imm(true, LEFT, LEFT, undone as u32);
            }
            self.guest_address(0, s.rip);
            self.leave_block(s.reason, s.cc, site);
        }
        self.slow.clear();
        Translated {
            work: Work {
                code: Vec::new(),
                stubs,
                slow: self.slow,
                missing: self.missing,
                misses,
                helps,
            },
            code: self.a.code,
            count,
            read: read.max(self.at),
            cut,
        }
    }

    /// Leaves unless the page after is executable and at host address `host`.
    fn check_next_page(&mut self, host: u64) {
        self.guest_address(0, (self.start & !0xFFF).wrapping_add(0x1000));
        self.a.ubfx(true, 1, 0, 12, 10);
        self.a.ldr(3, 2, CPU, JIT + offset_of!(Jit, exec));
        self.a.add_shifted(true, 1, 2, 1, 4);
        self.a.ldp(2, 3, 1, 0);
        self.a.add(true, 4, 0, EPOCH);
        self.a.sub(true, 2, 2, 4);
        self.a.add(true, 3, 3, 0);
        self.a.mov_imm(4, host);
        self.a.sub(true, 3, 3, 4);
        self.a.orr(true, 2, 2, 3);
        let h = self.a.cbnz(true, 2);
        self.stubs.push(Stub {
            holes: vec![h],
            rip: self.start,
            reason: Reason::Interpret,
            cc: self.cc,
            undone: 0,
        });
    }

    /// Register `d` = guest address `to`, from that of the page: the code
    /// is good wherever the page is mapped.
    fn guest_address(&mut self, d: u32, to: u64) {
        let w = self.code64;
        let off = to.wrapping_sub(self.start & !0xFFF);
        let off = if w { off as i64 } else { off as i32 as i64 };
        match off {
            0..=4095 => self.a.add_imm(w, d, PAGE, off as u32),
            _ => {
                self.a.mov_imm(d, off as u64);
                self.a.add(w, d, d, PAGE);
            }
        }
    }

    /// Returns to Rust with the new RIP in register 0.
    fn leave_block(&mut self, reason: Reason, cc: Cc, site: usize) {
        let v = cc.code() as u64 | (reason as u64) << 8 | (site as u64) << 32;
        self.a.mov_imm(1, v);
        self.a.ldr(3, 4, CPU, JIT + offset_of!(Jit, leave));
        self.a.br(4);
    }

    // ---- reading instructions --------------------------------------------

    pub(super) fn byte(&mut self) -> T<u8> {
        let Some(&b) = self.bytes.get(self.at) else {
            self.short = true;
            return Err(Unknown);
        };
        self.at += 1;
        Ok(b)
    }

    pub(super) fn imm(&mut self, n: u32) -> T<i64> {
        let mut v = 0u64;
        for i in 0..n {
            v |= (self.byte()? as u64) << (8 * i);
        }
        Ok(sign_extend(v, n) as i64)
    }

    /// The address after what has been read.
    fn rip(&self) -> u64 {
        self.wrap(self.start.wrapping_add(self.at as u64))
    }

    fn wrap(&self, a: u64) -> u64 {
        if self.code64 { a } else { a as u32 as u64 }
    }

    /// (reg, r/m); `imm` bytes follow.
    pub(super) fn modrm(&mut self, imm: u32) -> T<(usize, Rm)> {
        let b = self.byte()?;
        let reg = (b >> 3 & 7) as usize | (self.rex as usize & 4) << 1;
        let (md, rm) = (b >> 6, (b & 7) as usize);
        let high = (self.rex as usize & 1) << 3;
        if md == 3 {
            return Ok((reg, Rm::Reg(rm | high)));
        }
        let mut m = Address {
            base: Some(rm | high),
            index: None,
            disp: 0,
            seg: self.seg,
            relative: false,
        };
        let mut relative = false;
        if rm == 4 {
            let sib = self.byte()?;
            let index = (sib >> 3 & 7) as usize | (self.rex as usize & 2) << 2;
            if index != 4 {
                m.index = Some((index, (sib >> 6) as u32));
            }
            m.base = Some((sib & 7) as usize | high);
            if sib & 7 == 5 && md == 0 {
                m.base = None;
                m.disp = self.imm(4)?;
            }
        } else if rm == 5 && md == 0 {
            m.base = None;
            m.disp = self.imm(4)?;
            relative = self.code64;
        }
        match md {
            1 => m.disp = self.imm(1)?,
            2 => m.disp = self.imm(4)?,
            _ => {}
        }
        if relative {
            m.relative = true;
            m.disp = (self.rip().wrapping_add(imm as u64)).wrapping_add(m.disp as u64) as i64;
        }
        if !self.code64 && m.base.is_none() && m.index.is_none() {
            m.disp = m.disp as u32 as i64;
        }
        Ok((reg, Rm::Mem(m)))
    }

    /// Bytes of the operand size.
    fn osz(&self) -> u32 {
        if self.rex & 8 != 0 {
            8
        } else if self.op16 {
            2
        } else {
            4
        }
    }

    /// Bytes of an entry of the stack.
    fn word(&self) -> u32 {
        if self.code64 { 8 } else { 4 }
    }

    // ---- registers and memory ------------------------------------------------

    /// An ARM register with guest register `r` on `n` bytes: its own for 4
    /// (the upper half is anything) and 8, otherwise `tmp`.
    fn reg(&mut self, r: usize, n: u32, tmp: u32) -> u32 {
        match n {
            1 if self.rex == 0 && r & 0xC == 4 => self.a.ubfx(false, tmp, g(r - 4), 8, 8),
            1 => self.a.ubfx(false, tmp, g(r), 0, 8),
            2 => self.a.ubfx(false, tmp, g(r), 0, 16),
            _ => return g(r),
        }
        tmp
    }

    fn set_reg(&mut self, r: usize, n: u32, from: u32) {
        match n {
            1 if self.rex == 0 && r & 0xC == 4 => self.a.bfi(true, g(r - 4), from, 8, 8),
            1 => self.a.bfi(true, g(r), from, 0, 8),
            2 => self.a.bfi(true, g(r), from, 0, 16),
            _ => self.a.mov(n == 8, g(r), from),
        }
    }

    /// Puts the address in register `d`.
    fn address(&mut self, m: &Address, d: u32) {
        let w = self.code64;
        let mut cur = None;
        if let Some(b) = m.base {
            cur = Some(g(b));
        }
        if let Some((i, s)) = m.index {
            match cur {
                Some(c) => self.a.add_shifted(w, d, c, g(i), s),
                None => self.a.lsl_imm(w, d, g(i), s),
            }
            cur = Some(d);
        }
        match cur {
            None if m.relative => self.guest_address(d, m.disp as u64),
            None => self.a.mov_imm(d, m.disp as u64),
            Some(c) => match m.disp {
                0 if c == d => {}
                0 => self.a.mov(w, d, c),
                1..=4095 => self.a.add_imm(w, d, c, m.disp as u32),
                -4095..=-1 => self.a.sub_imm(w, d, c, -m.disp as u32),
                _ => {
                    let t = if d == 1 { 2 } else { 1 };
                    self.a.mov_imm(t, m.disp as u64);
                    self.a.add(w, d, c, t);
                }
            },
        }
    }

    /// The linear address in register 0.
    pub(super) fn linear(&mut self, m: &Address) -> T<()> {
        self.address(m, 0);
        if let Some(s) = m.seg {
            if !self.code64 && self.extra & 1 << (s - FS) == 0 {
                return Err(Unknown);
            }
            let at = offset_of!(Interpreter, segs) + s * size_of::<Segment>();
            if !self.code64 {
                // The last bytes before the limit are for the interpreter.
                self.a.ldr(2, 1, CPU, at + offset_of!(Segment, limit));
                self.a.sub_imm(true, 1, 1, 15);
                self.a.subs_shifted(true, ZR, 0, 1, 0);
                self.slow_if(GT);
            }
            self.a.ldr(3, 1, CPU, at + offset_of!(Segment, base));
            self.a.add(self.code64, 0, 0, 1);
        }
        Ok(())
    }

    /// Looks up the linear address in register 0 for `n` bytes; the host
    /// address is it plus register 3. Uses 1, 2 and 4.
    pub(super) fn lookup(&mut self, n: u32, write: bool) {
        self.a.ubfx(true, 1, 0, 12, 10);
        self.a
            .add_shifted(true, 1, if write { WRITE } else { READ }, 1, 4);
        self.a.ldp(2, 3, 1, 0);
        self.a.add_imm(true, 4, 0, n - 1);
        self.a.bfi(true, 4, EPOCH, 0, 12);
        self.a.sub(true, 4, 4, 2);
        let h = self.a.cbnz(true, 4);
        self.missing.push((h, n | (write as u32) << 8));
    }

    /// Has the instruction interpreted without leaving the block. Only for
    /// those that do not touch the flags nor jump.
    fn helped(&mut self) -> T<()> {
        let start = self.at;
        (self.rex, self.op16, self.rep, self.seg) = (0, false, 0, None);
        let op = loop {
            if self.at - start > 14 {
                return Err(Unknown);
            }
            match self.byte()? {
                0x26 | 0x2E | 0x36 | 0x3E | 0x64 | 0x65 => {}
                0x66 => self.op16 = true,
                b @ (0xF2 | 0xF3) => self.rep = b,
                b @ 0x40..=0x4F if self.code64 => {
                    self.rex = b;
                    break self.byte()?;
                }
                b => break b,
            }
        };
        let next = |b: &Self| b.bytes.get(b.at).copied().unwrap_or(0);
        match op {
            0xD8..=0xDF => {
                // Not FCMOV and FCOMI, that use the flags.
                match (op, next(self)) {
                    (0xDA | 0xDB, 0xC0..=0xDF) | (0xDB | 0xDF, 0xE8..=0xF7) => return Err(Unknown),
                    _ => {}
                }
                self.modrm(0)?;
            }
            0x9B => {}
            0xA4 | 0xA5 | 0xAA | 0xAB if self.rep != 0 => {}
            0x0F => match self.byte()? {
                0x31 | 0xA2 | 0x77 => {}
                0x20 | 0x22 => {
                    // CR8, the priority of interrupts.
                    let (8, Rm::Reg(_)) = self.modrm(0)? else {
                        return Err(Unknown);
                    };
                }
                0xAE => {
                    self.modrm(0)?;
                }
                _ if !self.sse => return Err(Unknown),
                0x38 => {
                    if self.byte()? == 0x17 {
                        return Err(Unknown);
                    }
                    self.modrm(0)?;
                }
                0x3A => {
                    if self.byte()? & 0xFC == 0x60 {
                        return Err(Unknown);
                    }
                    self.modrm(1)?;
                    self.imm(1)?;
                }
                0x70..=0x73 | 0xC2 | 0xC4..=0xC6 => {
                    self.modrm(1)?;
                    self.imm(1)?;
                }
                0x10..=0x17 | 0x28..=0x2D | 0x50..=0x6F | 0x74..=0x7F | 0xD0..=0xFE => {
                    self.modrm(0)?;
                }
                _ => return Err(Unknown),
            },
            _ => return Err(Unknown),
        }
        self.guest_address(1, self.start.wrapping_add(start as u64));
        self.guest_address(2, self.start.wrapping_add(self.at as u64));
        self.a.ldr(3, 4, CPU, JIT + offset_of!(Jit, help));
        self.a.blr(4);
        let h = self.a.cbnz(true, 0);
        self.helps.push((h, self.cc, self.count + 1));
        Ok(())
    }

    /// The value of `rm` on `n` bytes: in `tmp` or in a guest register.
    pub(super) fn value(&mut self, rm: Rm, n: u32, tmp: u32) -> T<u32> {
        match rm {
            Rm::Reg(r) => Ok(self.reg(r, n, tmp)),
            Rm::Mem(m) => {
                self.linear(&m)?;
                self.lookup(n, false);
                self.load(size(n), tmp);
                Ok(tmp)
            }
        }
    }

    /// Prepares `rm` to be written and maybe read; memory: its host address
    /// goes in [`PLACE`].
    fn place(&mut self, rm: Rm, n: u32) -> T<()> {
        if let Rm::Mem(m) = rm {
            self.linear(&m)?;
            self.lookup(n, true);
            self.a.add(true, PLACE, 0, 3);
            if self.atomic.is_some() {
                self.not_across(n);
            }
        }
        Ok(())
    }

    /// Loads or stores what [`Self::lookup`] found, in the order of x86.
    /// With several processors changes registers 2 and 3.
    pub(super) fn load(&mut self, size: u32, t: u32) {
        if several() {
            self.a.add(true, 3, 0, 3);
            self.load_at(size, t, 3);
        } else {
            self.a.ldr_reg(size, t, 0, 3);
        }
    }

    pub(super) fn store(&mut self, size: u32, t: u32) {
        if several() {
            self.a.add(true, 3, 0, 3);
            self.store_at(size, t, 3);
        } else {
            self.a.str_reg(size, t, 0, 3);
        }
    }

    /// The same at the address in register `n`.
    fn load_at(&mut self, size: u32, t: u32, n: u32) {
        if !several() {
            return self.a.ldr(size, t, n, 0);
        }
        if size == 0 {
            return self.a.ldapr(0, t, n);
        }
        self.a.across(size, n);
        self.a.ldapr(size, t, n);
        self.a.put(0x1400_0003); // b +3
        self.a.ldr(size, t, n, 0);
        self.a.put(DMB_LOAD);
    }

    fn store_at(&mut self, size: u32, t: u32, n: u32) {
        if !several() {
            return self.a.str(size, t, n, 0);
        }
        if size == 0 {
            return self.a.stlr(0, t, n);
        }
        self.a.across(size, n);
        self.a.stlr(size, t, n);
        self.a.put(0x1400_0003); // b +3
        self.a.put(DMB_STORE);
        self.a.str(size, t, n, 0);
    }

    /// An atomic instruction starts: keeps what it needs to start again.
    fn begin_atomic(&mut self) {
        self.know_cc();
        let at = JIT + offset_of!(Jit, before);
        self.a.str(3, DST, CPU, at);
        self.a.str(3, SRC, CPU, at + 8);
        self.atomic = Some(self.a.here());
    }

    /// Leaves operands across 16 bytes, at [`PLACE`], to the interpreter.
    fn not_across(&mut self, n: u32) {
        if n > 1 {
            self.a.ubfx(false, 2, PLACE, 0, 4);
            self.a.add_imm(false, 2, 2, n - 1);
            self.a.lsr_imm(false, 2, 2, 4);
            let h = self.a.cbnz(false, 2);
            self.slow.push(h);
        }
    }

    /// Writes `from` where register 0 was read, if it is still there.
    fn exchange(&mut self, n: u32, from: u32) {
        self.a.mov(true, 2, 0);
        self.a.casal(size(n), 2, from, PLACE);
        self.a.sub(true, 2, 2, 0);
        let h = self.a.cbnz(true, 2);
        self.again.push(h);
        self.a.put(DMB_ALL);
    }

    /// The end of an atomic instruction: who was not starts again at `at`.
    fn try_again(&mut self, at: usize) {
        if self.again.is_empty() {
            return;
        }
        let done = self.a.b();
        for h in std::mem::take(&mut self.again) {
            self.a.land(h);
        }
        let before = JIT + offset_of!(Jit, before);
        self.a.ldr(3, DST, CPU, before);
        self.a.ldr(3, SRC, CPU, before + 8);
        let here = self.a.here();
        self.a.put(branch(here, at));
        self.a.land(done);
    }

    /// Reads / writes what [`Self::place`] prepared.
    fn get(&mut self, rm: Rm, n: u32, tmp: u32) -> u32 {
        match rm {
            Rm::Reg(r) => self.reg(r, n, tmp),
            Rm::Mem(_) => {
                self.load_at(size(n), tmp, PLACE);
                tmp
            }
        }
    }

    fn set(&mut self, rm: Rm, n: u32, from: u32) {
        match rm {
            Rm::Reg(r) => self.set_reg(r, n, from),
            Rm::Mem(_) if self.atomic.is_some() => self.exchange(n, from),
            Rm::Mem(_) => self.store_at(size(n), from, PLACE),
        }
    }

    pub(super) fn slow_if(&mut self, cond: u32) {
        let h = self.a.b_cond(cond);
        self.slow.push(h);
    }

    // ---- flags -----------------------------------------------------------

    pub(super) fn flags(&mut self, kind: Kind, n: u32) {
        self.cc = Cc { kind, n };
    }

    /// From here on any operation may have been the last one.
    fn store_cc(&mut self) {
        if self.cc != Cc::STORED {
            self.a.mov_imm(1, self.cc.code() as u64);
            self.a.str(3, 1, CPU, JIT + offset_of!(Jit, cc));
            self.cc = Cc::STORED;
        }
    }

    /// The contrary, for who needs the flags. Changes register 4. The way
    /// out of the instruction may still say [`Kind::Stored`]: the stored
    /// code changes too.
    fn know_cc(&mut self) {
        if self.cc == Cc::STORED {
            self.a.str(3, PLACE, CPU, JIT + offset_of!(Jit, kept));
            self.a.ldr(3, 4, CPU, JIT + offset_of!(Jit, settle));
            self.a.blr(4);
            self.a.ldr(3, PLACE, CPU, JIT + offset_of!(Jit, kept));
            self.cc = Cc::BITS;
        }
    }

    /// Bits to shift an operand of `n` bytes to the top of 32.
    fn up(&self) -> u32 {
        match self.cc.n {
            1 => 24,
            2 => 16,
            _ => 0,
        }
    }

    /// Compares the result in `dst` with zero (carry set, no overflow).
    fn compare_result(&mut self) {
        let up = self.up();
        if up == 0 {
            self.a.cmp_imm(self.cc.n == 8, DST, 0);
        } else {
            self.a.lsl_imm(false, 2, DST, up);
            self.a.cmp_imm(false, 2, 0);
        }
    }

    /// Repeats the operation for the ARM flags. Uses 2 and 3.
    fn repeat(&mut self) {
        let (n, up) = (self.cc.n, self.up());
        match self.cc.kind {
            Kind::Add | Kind::Sub => {
                let mut a = DST;
                if up != 0 {
                    self.a.lsl_imm(false, 2, DST, up);
                    a = 2;
                }
                if self.cc.kind == Kind::Add {
                    self.a.adds_shifted(n == 8, ZR, a, SRC, up);
                } else {
                    self.a.subs_shifted(n == 8, ZR, a, SRC, up);
                }
            }
            Kind::Inc | Kind::Dec => {
                let inc = self.cc.kind == Kind::Inc;
                if inc {
                    self.a.sub_imm(true, 2, DST, 1);
                } else {
                    self.a.add_imm(true, 2, DST, 1);
                }
                self.a.mov_imm(3, 1);
                if up != 0 {
                    self.a.lsl_imm(false, 2, 2, up);
                }
                if inc {
                    self.a.adds_shifted(n == 8, ZR, 2, 3, up);
                } else {
                    self.a.subs_shifted(n == 8, ZR, 2, 3, up);
                }
            }
            _ => self.compare_result(),
        }
    }

    /// The carry (0 or 1) in register `d`. Uses 2 and 3.
    fn carry(&mut self, d: u32) {
        self.know_cc();
        match self.cc.kind {
            Kind::Stored => unreachable!(),
            Kind::Bits => self.a.ubfx(false, d, DST, 0, 1),
            Kind::Add => {
                self.repeat();
                self.a.cset(d, HS);
            }
            Kind::Sub => {
                self.repeat();
                self.a.cset(d, LO);
            }
            Kind::Logic => self.a.mov_imm(d, 0),
            Kind::Inc | Kind::Dec => self.a.mov(false, d, SRC),
            Kind::Res => self.a.ubfx(false, d, SRC, 0, 1),
        }
    }

    /// Makes the ARM flags such that the returned condition is `cc` of x86.
    /// Uses 2, 3 and 4.
    fn condition(&mut self, cc: u8) -> u32 {
        self.know_cc();
        let not = cc as u32 & 1;
        let which = cc >> 1 & 7;
        let n = self.cc.n;
        let w = n == 8;
        if which == 5 {
            if self.cc.kind == Kind::Bits {
                self.a.ubfx(false, 2, DST, 2, 1);
                self.a.cmp_imm(false, 2, 0);
                return NE ^ not;
            }
            let r = match self.cc.kind {
                Kind::Add => {
                    self.a.add(false, 2, DST, SRC);
                    2
                }
                Kind::Sub => {
                    self.a.sub(false, 2, DST, SRC);
                    2
                }
                _ => DST,
            };
            self.a.ubfx(false, 2, r, 0, 8);
            for by in [4, 2, 1] {
                self.a.eor_shifted(false, 2, 2, 2, LSR, by);
            }
            self.a.ubfx(false, 2, 2, 0, 1);
            self.a.cmp_imm(false, 2, 0);
            return EQ ^ not;
        }
        let set = |b: &mut Self, r: u32| {
            b.a.cmp_imm(false, r, 0);
            NE ^ not
        };
        let c = match (self.cc.kind, which) {
            (Kind::Sub | Kind::Logic, _) => {
                self.repeat();
                [VS, LO, EQ, LS, MI, EQ, LT, LE][which as usize]
            }
            (Kind::Add, 3) => {
                self.repeat();
                self.a.cset(2, HS);
                self.a.cset(3, EQ);
                self.a.orr(false, 2, 2, 3);
                return set(self, 2);
            }
            (Kind::Add, _) => {
                self.repeat();
                [VS, HS, EQ, EQ, MI, EQ, LT, LE][which as usize]
            }
            (Kind::Bits, _) => {
                let bits: &[u32] = match which {
                    0 => &[11],
                    1 => &[0],
                    2 => &[6],
                    3 => &[0, 6],
                    4 => &[7],
                    _ => &[7, 11],
                };
                self.a.ubfx(false, 2, DST, bits[0], 1);
                if bits.len() > 1 {
                    self.a.ubfx(false, 3, DST, bits[1], 1);
                    if which == 3 {
                        self.a.orr(false, 2, 2, 3);
                    } else {
                        self.a.eor(false, 2, 2, 3);
                    }
                }
                if which == 7 {
                    self.a.ubfx(false, 3, DST, 6, 1);
                    self.a.orr(false, 2, 2, 3);
                }
                return set(self, 2);
            }
            (_, 2 | 4) => {
                self.compare_result();
                [EQ, MI][which as usize / 2 - 1]
            }
            (_, 1) => {
                self.a.ubfx(false, 2, SRC, 0, 1);
                return set(self, 2);
            }
            (_, 3) => {
                self.compare_result();
                self.a.cset(2, EQ);
                self.a.orr(false, 2, 2, SRC);
                self.a.ubfx(false, 2, 2, 0, 1);
                return set(self, 2);
            }
            (Kind::Inc | Kind::Dec, _) => {
                self.repeat();
                [VS, VS, VS, VS, VS, VS, LT, LE][which as usize]
            }
            // Kind::Res
            (_, 0) => {
                self.a.ubfx(false, 2, SRC, 11, 1);
                return set(self, 2);
            }
            _ => {
                self.compare_result();
                self.a.cset(4, EQ);
                self.a.ubfx(w, 2, DST, 8 * n - 1, 1);
                self.a.ubfx(false, 3, SRC, 11, 1);
                self.a.eor(false, 2, 2, 3);
                if which == 7 {
                    self.a.orr(false, 2, 2, 4);
                }
                return set(self, 2);
            }
        };
        c ^ not
    }

    /// Changes the form of the flags into one whose carry and overflow can
    /// be changed alone ([`Kind::Res`] or [`Kind::Bits`]). Uses 2, 3 and 4.
    fn loosen(&mut self) {
        self.know_cc();
        let w = self.cc.n == 8;
        match self.cc.kind {
            Kind::Bits | Kind::Res | Kind::Stored => return,
            Kind::Logic => self.a.mov_imm(SRC, 0),
            Kind::Add | Kind::Sub => {
                let add = self.cc.kind == Kind::Add;
                self.repeat();
                self.a.cset(3, if add { HS } else { LO });
                self.a.cset(4, VS);
                if add {
                    self.a.add(w, 2, DST, SRC);
                } else {
                    self.a.sub(w, 2, DST, SRC);
                }
                self.a.bfi(false, 3, 4, 11, 1);
                self.a.eor(false, SRC, SRC, DST);
                self.a.eor(false, SRC, SRC, 2);
                self.a.ubfx(false, SRC, SRC, 4, 1);
                self.a.bfi(false, 3, SRC, 4, 1);
                self.a.mov(w, DST, 2);
                self.a.mov(false, SRC, 3);
            }
            Kind::Inc | Kind::Dec => {
                self.repeat();
                self.a.cset(4, VS);
                if self.cc.kind == Kind::Inc {
                    self.a.sub_imm(false, 2, DST, 1);
                } else {
                    self.a.add_imm(false, 2, DST, 1);
                }
                self.a.eor(false, 2, 2, DST);
                self.a.ubfx(false, 2, 2, 4, 1);
                self.a.bfi(false, SRC, 4, 11, 1);
                self.a.bfi(false, SRC, 2, 4, 1);
            }
        }
        self.cc.kind = Kind::Res;
    }

    /// Puts the flags in `dst` as x86 has them. Uses 1 to 4.
    fn settle(&mut self) {
        self.know_cc();
        if self.cc.kind == Kind::Bits {
            return;
        }
        self.loosen();
        let n = self.cc.n;
        self.a.mov_imm(1, (CF | AF | OF) as u64);
        self.a.and(false, 1, SRC, 1);
        self.compare_result();
        self.a.cset(2, EQ);
        self.a.bfi(false, 1, 2, ZF.trailing_zeros(), 1);
        self.a.ubfx(n == 8, 2, DST, 8 * n - 1, 1);
        self.a.bfi(false, 1, 2, SF.trailing_zeros(), 1);
        self.a.ubfx(false, 2, DST, 0, 8);
        for by in [4, 2, 1] {
            self.a.eor_shifted(false, 2, 2, 2, LSR, by);
        }
        self.a.mvn(false, 2, 2);
        self.a.bfi(false, 1, 2, PF.trailing_zeros(), 1);
        self.a.mov(false, DST, 1);
        self.cc = Cc::BITS;
    }

    /// Moves the string registers `rs` by one element of `n` bytes.
    fn advance(&mut self, rs: &[usize], n: u32) {
        for &r in rs {
            self.a.add_imm(self.code64, g(r), g(r), n);
        }
    }

    /// Changes one flag, after [`Self::loosen`].
    fn set_flag(&mut self, bit: u32, from: u32) {
        let r = if self.cc.kind == Kind::Bits { DST } else { SRC };
        self.a.bfi(false, r, from, bit, 1);
    }

    // ---- operations --------------------------------------------------------

    /// ADD OR ADC SBB AND SUB XOR CMP of registers `a` and `b` (not 2, 3 or
    /// 4), which stay. Returns the register with the result.
    fn alu(&mut self, op: u8, a: u32, b: u32, n: u32) -> u32 {
        let w = n == 8;
        match op {
            0 | 5 | 7 => {
                self.a.mov(w, DST, a);
                self.a.mov(w, SRC, b);
                self.flags(if op == 0 { Kind::Add } else { Kind::Sub }, n);
                match op {
                    0 => self.a.add(w, 4, DST, SRC),
                    5 => self.a.sub(w, 4, DST, SRC),
                    _ => {}
                }
                return 4;
            }
            1 => self.a.orr(w, DST, a, b),
            4 => self.a.and(w, DST, a, b),
            6 => self.a.eor(w, DST, a, b),
            _ => {
                let top = 8 * n - 1;
                self.carry(2);
                if op == 2 {
                    self.a.add(w, DST, a, b);
                    self.a.add(w, DST, DST, 2);
                    self.a.and(w, 2, a, b);
                    self.a.orr(w, 3, a, b);
                    self.a.bic(w, 3, 3, DST);
                } else {
                    self.a.sub(w, DST, a, b);
                    self.a.sub(w, DST, DST, 2);
                    self.a.bic(w, 2, b, a);
                    self.a.eor(w, 3, a, b);
                    self.a.bic(w, 3, DST, 3);
                }
                self.a.orr(w, 2, 2, 3);
                self.a.ubfx(w, SRC, 2, top, 1);
                self.a.eor(w, 3, a, DST);
                self.a.eor(
                    w,
                    4,
                    if op == 2 { b } else { a },
                    if op == 2 { DST } else { b },
                );
                self.a.and(w, 4, 4, 3);
                self.a.ubfx(w, 4, 4, top, 1);
                self.a.bfi(false, SRC, 4, 11, 1);
                self.a.eor(w, 3, 3, b);
                self.a.ubfx(false, 3, 3, 4, 1);
                self.a.bfi(false, SRC, 3, 4, 1);
                self.flags(Kind::Res, n);
                return DST;
            }
        }
        self.flags(Kind::Logic, n);
        DST
    }

    /// Shift by a constant. `v` is register 0 or, on 4 and 8 bytes, any.
    fn shift(&mut self, op: u8, v: u32, count: u32, n: u32) -> T<u32> {
        let bits = 8 * n;
        let w = n == 8;
        if count >= bits {
            return Err(Unknown);
        }
        match op {
            0 | 1 => {
                if n == 1 {
                    return Err(Unknown);
                }
                self.loosen();
                let right = if op == 0 { bits - count } else { count };
                if n == 2 {
                    // Twice the number, so that what leaves comes back.
                    self.a.orr_shifted(false, 4, v, v, LSL, 16);
                    self.a.ubfx(false, 4, 4, right, 16);
                } else {
                    self.a.ror_imm(w, 4, v, right);
                }
                self.a.ubfx(w, 2, 4, bits - 1, 1);
                if op == 0 {
                    self.a.ubfx(w, 3, 4, 0, 1);
                    self.set_flag(0, 3);
                } else {
                    self.set_flag(0, 2);
                    self.a.ubfx(w, 3, 4, bits - 2, 1);
                }
                self.a.eor(false, 2, 2, 3);
                self.set_flag(11, 2);
                return Ok(4);
            }
            4 | 6 => {
                self.a.ubfx(w, 2, v, bits - count, 1);
                self.a.lsl_imm(w, DST, v, count);
                self.a.ubfx(w, 3, DST, bits - 1, 1);
                self.a.eor(false, 3, 3, 2);
                self.a.orr_shifted(false, SRC, 2, 3, LSL, 11);
            }
            5 => {
                self.a.ubfx(w, 2, v, count - 1, 1);
                self.a.ubfx(w, 3, v, bits - 1, 1);
                self.a.lsr_imm(w, DST, v, count);
                self.a.orr_shifted(false, SRC, 2, 3, LSL, 11);
            }
            7 => {
                let v = if n < 4 {
                    self.a.sbfx(false, 4, v, 0, bits);
                    4
                } else {
                    v
                };
                self.a.ubfx(w, SRC, v, count - 1, 1);
                self.a.asr_imm(w, DST, v, count);
            }
            _ => return Err(Unknown),
        }
        self.flags(Kind::Res, n);
        Ok(DST)
    }

    /// Shift by CL, left to the interpreter when it is zero.
    fn shift_by_cl(&mut self, op: u8, v: u32, n: u32) -> T<u32> {
        if !matches!(op, 0 | 1 | 4..=7) {
            return Err(Unknown);
        }
        let w = n == 8;
        if op < 2 {
            // The other flags stay.
            self.loosen();
        }
        self.a.ubfx(false, 1, g(CX), 0, if w { 6 } else { 5 });
        let some = self.a.cbnz(false, 1);
        let h = self.a.b();
        self.stubs.push(Stub {
            holes: vec![h],
            rip: self.start.wrapping_add(self.at as u64),
            // Only blocks of the same page are linked.
            reason: if (self.start & 0xFFF) as usize + self.at < 4096 {
                Reason::Link
            } else {
                Reason::Jump
            },
            cc: self.cc,
            undone: 0,
        });
        self.a.land(some);
        if op < 2 {
            let mut v = v;
            if n < 4 {
                // Copies of the number, up to 32 bits.
                self.a.mov(false, 4, v);
                for by in [8, 16] {
                    if by >= 8 * n {
                        self.a.orr_shifted(false, 4, 4, 4, LSL, by);
                    }
                }
                v = 4;
            }
            if op == 0 {
                self.a.sub(false, 1, ZR, 1);
            }
            self.a.rorv(w, 4, v, 1);
            let top = 8 * n - 1;
            self.a.ubfx(w, 2, 4, top, 1);
            if op == 0 {
                self.a.ubfx(w, 3, 4, 0, 1);
                self.set_flag(0, 3);
            } else {
                self.set_flag(0, 2);
                self.a.ubfx(w, 3, 4, top - 1, 1);
            }
            self.a.eor(false, 2, 2, 3);
            self.set_flag(11, 2);
            return Ok(4);
        }
        self.a.sub_imm(false, 2, 1, 1);
        match op {
            5 => {
                self.a.lsrv(w, 2, v, 2);
                self.a.ubfx(false, 2, 2, 0, 1);
                self.a.ubfx(w, 3, v, 8 * n - 1, 1);
                self.a.lsrv(w, DST, v, 1);
                self.a.orr_shifted(false, SRC, 2, 3, LSL, 11);
            }
            7 => {
                let v = if n < 4 {
                    self.a.sbfx(false, 4, v, 0, 8 * n);
                    4
                } else {
                    v
                };
                self.a.asrv(w, 2, v, 2);
                self.a.ubfx(false, SRC, 2, 0, 1);
                self.a.asrv(w, DST, v, 1);
            }
            _ => {
                self.a.lslv(w, 2, v, 2);
                self.a.ubfx(w, 2, 2, 8 * n - 1, 1);
                self.a.lslv(w, DST, v, 1);
                self.a.ubfx(w, 3, DST, 8 * n - 1, 1);
                self.a.eor(false, 3, 3, 2);
                self.a.orr_shifted(false, SRC, 2, 3, LSL, 11);
            }
        }
        self.flags(Kind::Res, n);
        Ok(DST)
    }

    /// Signed product of `a` and `b` in `dst`, with its flags.
    fn imul(&mut self, a: u32, b: u32, n: u32) -> T<()> {
        if n == 8 {
            self.a.smulh(2, a, b);
            self.a.mul(true, DST, a, b);
            self.a.asr_imm(true, 3, DST, 63);
        } else if n == 4 {
            self.a.sbfx(true, 2, a, 0, 32);
            self.a.sbfx(true, 3, b, 0, 32);
            self.a.mul(true, DST, 2, 3);
            self.a.asr_imm(true, 2, DST, 32);
            self.a.asr_imm(false, 3, DST, 31);
            self.a.sbfx(true, 3, 3, 0, 32);
        } else {
            return Err(Unknown);
        }
        self.a.subs_shifted(true, ZR, 2, 3, 0);
        self.lost();
        self.flags(Kind::Res, n);
        Ok(())
    }

    /// CF and OF of a product: the flags of ARM say "not equal".
    fn lost(&mut self) {
        self.a.cset(2, NE);
        self.a.orr_shifted(false, SRC, 2, 2, LSL, 11);
    }

    fn push(&mut self, from: u32) {
        let n = self.word();
        self.a.sub_imm(self.code64, 0, g(SP), n);
        self.lookup(n, true);
        self.store(size(n), from);
        self.a.mov(true, g(SP), 0);
    }

    /// Pops into register `to`; the stack pointer is the caller's work.
    fn top(&mut self, to: u32) {
        let n = self.word();
        self.a.mov(self.code64, 0, g(SP));
        self.lookup(n, false);
        self.load(size(n), to);
    }

    // ---- jumps ---------------------------------------------------------------

    /// Continues at a known address.
    fn goto(&mut self, to: u64) {
        self.ended = true;
        // An instruction that may go on in the next page is not linked
        // either: that page may change.
        if (to ^ self.start) & !0xFFF != 0 || to & 0xFFF > 0x1000 - 15 {
            self.guest_address(0, to);
            return self.jump();
        }
        let h = self.a.b();
        self.stubs.push(Stub {
            holes: vec![h],
            rip: to,
            reason: Reason::Link,
            cc: self.cc,
            undone: 0,
        });
    }

    /// Continues at the address in register 0.
    fn jump(&mut self) {
        self.ended = true;
        self.store_cc();
        self.a.ldr(3, 1, CPU, JIT + offset_of!(Jit, jump_key));
        self.a.eor(true, 1, 1, 0);
        self.a.eor_shifted(true, 2, 0, 0, LSR, 12);
        self.a.ubfx(true, 2, 2, 0, JUMPS.trailing_zeros());
        self.a.ldr(3, 3, CPU, JIT + offset_of!(Jit, jumps));
        self.a.add_shifted(true, 3, 3, 2, 4);
        self.a.ldp(2, 4, 3, 0);
        self.a.sub(true, 2, 2, 1);
        let h = self.a.cbnz(true, 2);
        self.a.put(0x9274_CC00 | PAGE); // and PAGE, x0, #!0xfff
        self.a.br(4);
        self.a.land(h);
        self.leave_block(Reason::Jump, self.cc, 0);
    }

    // ---- instructions ------------------------------------------------------

    fn instruction(&mut self) -> T<()> {
        self.rex = 0;
        self.op16 = false;
        self.rep = 0;
        self.seg = None;
        let mut lock = false;
        let begin = self.at;
        let op = loop {
            if self.at - begin > 14 {
                return Err(Unknown);
            }
            let b = self.byte()?;
            match b {
                0x26 | 0x36 | 0x3E => {}
                0x2E if self.code64 => {}
                0x64 => self.seg = Some(FS),
                0x65 => self.seg = Some(GS),
                0x66 => self.op16 = true,
                0xF0 => lock = true,
                0xF2 | 0xF3 => self.rep = b,
                0x40..=0x4F if self.code64 => {
                    self.rex = b;
                    let next = self.byte()?;
                    if matches!(next, 0x26 | 0x2E | 0x36 | 0x3E | 0x64..=0x67 | 0xF0 | 0xF2 | 0xF3 | 0x40..=0x4F)
                    {
                        return Err(Unknown);
                    }
                    break next;
                }
                _ => break b,
            }
        };
        if lock {
            // One processor: every instruction is atomic. But LOCK is
            // refused on registers and on most instructions.
            let modrm = |b: &Self, i: usize| b.bytes.get(b.at + i).copied().unwrap_or(0xC0);
            let (known, m) = match op {
                0x0F => {
                    let second = modrm(self, 0);
                    let m = modrm(self, 1);
                    let bit = second == 0xBA && m >> 3 & 7 > 4;
                    (
                        bit || matches!(
                            second,
                            0xAB | 0xB3 | 0xBB | 0xB0 | 0xB1 | 0xC0 | 0xC1 | 0xC7
                        ),
                        m,
                    )
                }
                0x00..=0x37 => (op & 7 < 2, modrm(self, 0)),
                0x80 | 0x81 | 0x83 => (modrm(self, 0) >> 3 & 7 != 7, modrm(self, 0)),
                0x86 | 0x87 | 0xFE => (true, modrm(self, 0)),
                0xFF => (modrm(self, 0) >> 3 & 7 < 2, modrm(self, 0)),
                _ => (false, 0),
            };
            if !known || m >= 0xC0 {
                return Err(Unknown);
            }
        }
        let exchange =
            matches!(op, 0x86 | 0x87) && self.bytes.get(self.at).is_some_and(|&m| m < 0xC0);
        if several() && (lock || exchange) {
            self.begin_atomic();
        }
        let n = self.osz();
        let nb = if op & 1 == 0 { 1 } else { n };
        let low = (op & 7) as usize | (self.rex as usize & 1) << 3;
        match op {
            0x00..=0x3F if op & 7 < 6 => self.arithmetic(op, nb)?,
            0x0F => return self.two_bytes(),
            0x40..=0x4F => {
                let r = self.reg(low, n, 0);
                self.step(r, n, op >= 0x48);
                self.set_reg(low, n, 4);
            }
            0x50..=0x57 if !self.op16 => self.push(g(low)),
            0x58..=0x5F if !self.op16 => {
                let w = self.word();
                self.top(1);
                self.a.add_imm(self.code64, g(SP), g(SP), w);
                self.a.mov(true, g(low), 1);
            }
            0x63 if self.code64 => {
                let (reg, rm) = self.modrm(0)?;
                let v = self.value(rm, n.min(4), 0)?;
                if n == 8 {
                    self.a.sbfx(true, g(reg), v, 0, 32);
                } else {
                    self.set_reg(reg, n, v);
                }
            }
            0x68 | 0x6A if !self.op16 => {
                let v = self.imm(if op == 0x68 { 4 } else { 1 })?;
                self.a.mov_imm(PLACE, v as u64);
                self.push(PLACE);
            }
            0x69 | 0x6B => {
                let i = if op == 0x6B { 1 } else { n.min(4) };
                let (reg, rm) = self.modrm(i)?;
                let v = self.value(rm, n, 0)?;
                let imm = self.imm(i)?;
                self.a.mov_imm(1, imm as u64);
                self.imul(v, 1, n)?;
                self.set_reg(reg, n, DST);
            }
            0x70..=0x7F => {
                let d = self.imm(1)?;
                self.branch_if(op & 15, d);
            }
            0x80 | 0x81 | 0x83 => {
                let n = if op == 0x80 { 1 } else { n };
                let i = if op == 0x81 { n.min(4) } else { 1 };
                let (sub, rm) = self.modrm(i)?;
                let imm = self.imm(i)?;
                let sub = sub as u8 & 7;
                let a = if sub == 7 {
                    self.value(rm, n, 0)?
                } else {
                    self.place(rm, n)?;
                    self.get(rm, n, 0)
                };
                self.a.mov_imm(1, imm as u64 & mask(n));
                let r = self.alu(sub, a, 1, n);
                if sub != 7 {
                    self.set(rm, n, r);
                }
            }
            0x84 | 0x85 => {
                let (reg, rm) = self.modrm(0)?;
                let a = self.value(rm, nb, 0)?;
                let b = self.reg(reg, nb, 1);
                self.alu(4, a, b, nb);
            }
            0x86 | 0x87 => {
                let (reg, rm) = self.modrm(0)?;
                self.place(rm, nb)?;
                let a = self.get(rm, nb, 0);
                self.a.mov(nb == 8, 0, a);
                let b = self.reg(reg, nb, 1);
                self.set(rm, nb, b);
                self.set_reg(reg, nb, 0);
            }
            0x88 | 0x89 => {
                let (reg, rm) = self.modrm(0)?;
                match rm {
                    Rm::Reg(_) => {
                        let v = self.reg(reg, nb, 1);
                        self.set(rm, nb, v);
                    }
                    Rm::Mem(m) => {
                        self.linear(&m)?;
                        self.lookup(nb, true);
                        let v = self.reg(reg, nb, 1);
                        self.store(size(nb), v);
                    }
                }
            }
            0x8A | 0x8B => {
                let (reg, rm) = self.modrm(0)?;
                match rm {
                    Rm::Mem(m) if nb >= 4 => {
                        self.linear(&m)?;
                        self.lookup(nb, false);
                        self.load(size(nb), g(reg));
                    }
                    _ => {
                        let v = self.value(rm, nb, 1)?;
                        self.set_reg(reg, nb, v);
                    }
                }
            }
            0x8D => {
                let (reg, Rm::Mem(m)) = self.modrm(0)? else {
                    return Err(Unknown);
                };
                self.address(&m, 0);
                self.set_reg(reg, n, 0);
            }
            0x90 if self.rex & 1 == 0 => {}
            0x90..=0x97 => {
                let b = self.reg(low, n, 1);
                self.a.mov(n == 8, 0, b);
                let a = self.reg(AX, n, 1);
                self.set_reg(low, n, a);
                self.set_reg(AX, n, 0);
            }
            0x98 => {
                self.a.sbfx(true, 0, g(AX), 0, 4 * n);
                self.set_reg(AX, n, 0);
            }
            0x99 => {
                self.a.sbfx(true, 0, g(AX), 0, 8 * n);
                self.a.asr_imm(true, 0, 0, 63);
                self.set_reg(DX, n, 0);
            }
            0xA0..=0xA3 => {
                let disp = self.imm(self.word())?;
                let m = Address {
                    base: None,
                    index: None,
                    disp: if self.code64 {
                        disp
                    } else {
                        disp as u32 as i64
                    },
                    seg: self.seg,
                    relative: false,
                };
                self.linear(&m)?;
                self.lookup(nb, op >= 0xA2);
                if op < 0xA2 {
                    self.load(size(nb), 1);
                    self.set_reg(AX, nb, 1);
                } else {
                    self.store(size(nb), g(AX));
                }
            }
            0xA4 | 0xA5 | 0xAA..=0xAD if self.rep == 0 && self.seg.is_none() => {
                // MOVS STOS LODS, forwards.
                self.a.ldr(2, 1, CPU, offset_of!(Interpreter, flags));
                self.a.ubfx(false, 1, 1, DF.trailing_zeros(), 1);
                let h = self.a.cbnz(false, 1);
                self.slow.push(h);
                let mut v = PLACE;
                if op < 0xAA || op > 0xAB {
                    self.a.mov(self.code64, 0, g(SI));
                    self.lookup(nb, false);
                    self.load(size(nb), PLACE);
                } else {
                    v = g(AX);
                }
                if op < 0xAC {
                    self.a.mov(self.code64, 0, g(DI));
                    self.lookup(nb, true);
                    self.store(size(nb), v);
                } else {
                    self.set_reg(AX, nb, v);
                }
                match op {
                    0xA4 | 0xA5 => self.advance(&[SI, DI], nb),
                    0xAA | 0xAB => self.advance(&[DI], nb),
                    _ => self.advance(&[SI], nb),
                }
            }
            0x9C if !self.op16 => {
                // PUSHF
                let n = self.word();
                self.a.sub_imm(self.code64, 0, g(SP), n);
                self.lookup(n, true);
                self.a.add(true, PLACE, 0, 3);
                self.settle();
                self.a.ldr(2, 1, CPU, offset_of!(Interpreter, flags));
                self.a.mov_imm(2, STATUS as u64);
                self.a.bic(false, 1, 1, 2);
                self.a.and(false, 2, DST, 2);
                self.a.orr(false, 1, 1, 2);
                self.a.mov(true, 3, 0);
                self.store_at(size(n), 1, PLACE);
                self.a.mov(true, g(SP), 3);
            }
            0x9D if !self.op16 => {
                // POPF, when only the flags of the results change.
                let n = self.word();
                self.top(1);
                self.a.ldr(2, 2, CPU, offset_of!(Interpreter, flags));
                self.a.eor(false, 2, 2, 1);
                self.a.mov_imm(3, STATUS as u64);
                self.a.bic(false, 2, 2, 3);
                let h = self.a.cbnz(false, 2);
                self.slow.push(h);
                self.a.add_imm(self.code64, g(SP), g(SP), n);
                self.a.and(false, DST, 1, 3);
                self.cc = Cc::BITS;
            }
            0xFA => {
                // CLI of the kernel.
                self.a.ldr(0, 1, CPU, offset_of!(Interpreter, cpl));
                let h = self.a.cbnz(false, 1);
                self.slow.push(h);
                let at = offset_of!(Interpreter, flags);
                self.a.ldr(2, 1, CPU, at);
                self.a.bfi(false, 1, ZR, IF.trailing_zeros(), 1);
                self.a.str(2, 1, CPU, at);
            }
            0xFC => {
                let at = offset_of!(Interpreter, flags);
                self.a.ldr(2, 1, CPU, at);
                self.a.bfi(false, 1, ZR, DF.trailing_zeros(), 1);
                self.a.str(2, 1, CPU, at);
            }
            0xA8 | 0xA9 => {
                let imm = self.imm(nb.min(4))?;
                let a = self.reg(AX, nb, 0);
                self.a.mov_imm(1, imm as u64 & mask(nb));
                self.alu(4, a, 1, nb);
            }
            0xB0..=0xB7 => {
                let imm = self.imm(1)?;
                self.a.mov_imm(0, imm as u64 & 0xFF);
                self.set_reg(low, 1, 0);
            }
            0xB8..=0xBF => {
                let imm = self.imm(n)? as u64 & mask(n);
                if n >= 4 {
                    self.a.mov_imm(g(low), imm);
                } else {
                    self.a.mov_imm(0, imm);
                    self.set_reg(low, n, 0);
                }
            }
            0xC0 | 0xC1 | 0xD0..=0xD3 => {
                let (sub, rm) = self.modrm(if op < 0xD0 { 1 } else { 0 })?;
                let sub = sub as u8 & 7;
                let count = match op {
                    0xC0 | 0xC1 => self.imm(1)? as u32,
                    _ => 1,
                } & if nb == 8 { 63 } else { 31 };
                self.place(rm, nb)?;
                let v = self.get(rm, nb, 0);
                if let (Rm::Reg(r), 4) = (rm, nb) {
                    // The upper half is cleared even by a shift of zero.
                    self.a.mov(false, g(r), g(r));
                }
                let r = if op >= 0xD2 {
                    self.shift_by_cl(sub, v, nb)?
                } else if count == 0 {
                    return Err(Unknown);
                } else {
                    self.shift(sub, v, count, nb)?
                };
                self.set(rm, nb, r);
            }
            0xC2 | 0xC3 if !self.op16 => {
                let extra = if op == 0xC2 {
                    self.imm(2)? as u64 & 0xFFFF
                } else {
                    0
                };
                let w = self.word();
                self.top(PLACE);
                self.a.add_imm(self.code64, g(SP), g(SP), w);
                if extra != 0 {
                    self.a.mov_imm(1, extra);
                    self.a.add(self.code64, g(SP), g(SP), 1);
                }
                self.a.mov(true, 0, PLACE);
                self.jump();
            }
            0xC6 | 0xC7 => {
                let i = nb.min(4);
                let (sub, rm) = self.modrm(i)?;
                let imm = self.imm(i)?;
                if sub & 7 != 0 {
                    return Err(Unknown);
                }
                self.place(rm, nb)?;
                self.a.mov_imm(1, imm as u64 & mask(nb));
                self.set(rm, nb, 1);
            }
            0xC9 if !self.op16 => {
                let w = self.word();
                self.a.mov(self.code64, 0, g(BP));
                self.lookup(w, false);
                self.load(size(w), 1);
                self.a.add_imm(self.code64, g(SP), 0, w);
                self.a.mov(true, g(BP), 1);
            }
            0xE8 if !self.op16 => {
                let d = self.imm(4)?;
                let next = self.rip();
                self.guest_address(PLACE, next);
                self.push(PLACE);
                self.store_cc();
                self.goto(self.wrap(next.wrapping_add(d as u64)));
            }
            0xE9 | 0xEB if !self.op16 => {
                let d = self.imm(if op == 0xE9 { 4 } else { 1 })?;
                self.store_cc();
                self.goto(self.wrap(self.rip().wrapping_add(d as u64)));
            }
            0xF6 | 0xF7 => self.group3(nb)?,
            0xFE | 0xFF => {
                let (sub, rm) = self.modrm(0)?;
                match sub & 7 {
                    0 | 1 => {
                        self.place(rm, nb)?;
                        let v = self.get(rm, nb, 0);
                        self.step(v, nb, sub & 7 == 1);
                        self.set(rm, nb, 4);
                    }
                    k @ (2 | 4 | 6) if op == 0xFF && !self.op16 => {
                        let v = self.value(rm, self.word(), PLACE)?;
                        self.a.mov(self.code64, PLACE, v);
                        match k {
                            2 => {
                                // The stack must take the address first.
                                self.a.sub_imm(self.code64, 0, g(SP), self.word());
                                self.lookup(self.word(), true);
                                let next = self.rip();
                                self.guest_address(1, next);
                                self.store(size(self.word()), 1);
                                self.a.mov(true, g(SP), 0);
                                self.a.mov(true, 0, PLACE);
                                self.jump();
                            }
                            4 => {
                                self.a.mov(true, 0, PLACE);
                                self.jump();
                            }
                            _ => self.push(PLACE),
                        }
                    }
                    _ => return Err(Unknown),
                }
            }
            _ => return Err(Unknown),
        }
        Ok(())
    }

    /// INC or DEC of register `v`, with the result in 4.
    fn step(&mut self, v: u32, n: u32, dec: bool) {
        let w = n == 8;
        self.carry(2);
        if dec {
            self.a.sub_imm(w, 4, v, 1);
        } else {
            self.a.add_imm(w, 4, v, 1);
        }
        self.a.mov(false, SRC, 2);
        self.a.mov(w, DST, 4);
        self.flags(if dec { Kind::Dec } else { Kind::Inc }, n);
    }

    fn arithmetic(&mut self, op: u8, n: u32) -> T<()> {
        let kind = op >> 3;
        let (rm, reg, imm) = match op & 7 {
            4 | 5 => (Rm::Reg(AX), 0, Some(self.imm(n.min(4))? as u64 & mask(n))),
            _ => {
                let (reg, rm) = self.modrm(0)?;
                (rm, reg, None)
            }
        };
        if op & 7 == 2 || op & 7 == 3 {
            let b = self.value(rm, n, 1)?;
            let a = self.reg(reg, n, 0);
            let r = self.alu(kind, a, b, n);
            if kind != 7 {
                self.set_reg(reg, n, r);
            }
            return Ok(());
        }
        let a = if kind == 7 {
            self.value(rm, n, 0)?
        } else {
            self.place(rm, n)?;
            self.get(rm, n, 0)
        };
        let b = match imm {
            Some(v) => {
                self.a.mov_imm(1, v);
                1
            }
            None => self.reg(reg, n, 1),
        };
        let r = self.alu(kind, a, b, n);
        if kind != 7 {
            self.set(rm, n, r);
        }
        Ok(())
    }

    fn group3(&mut self, n: u32) -> T<()> {
        let sub = self.bytes.get(self.at).ok_or(Unknown)? >> 3 & 7;
        let i = if sub < 2 { n.min(4) } else { 0 };
        let (_, rm) = self.modrm(i)?;
        let w = n == 8;
        match sub {
            0 | 1 => {
                let imm = self.imm(i)?;
                let a = self.value(rm, n, 0)?;
                self.a.mov_imm(1, imm as u64 & mask(n));
                self.alu(4, a, 1, n);
            }
            2 => {
                self.place(rm, n)?;
                let v = self.get(rm, n, 0);
                self.a.mvn(w, 1, v);
                self.set(rm, n, 1);
            }
            3 => {
                self.place(rm, n)?;
                let v = self.get(rm, n, 0);
                let r = self.alu(5, ZR, v, n);
                self.set(rm, n, r);
            }
            _ if n < 4 => return Err(Unknown),
            4 | 5 => {
                let v = self.value(rm, n, 0)?;
                match (n, sub) {
                    (8, 4) => {
                        self.a.umulh(1, g(AX), v);
                        self.a.mul(true, DST, g(AX), v);
                        self.a.cmp_imm(true, 1, 0);
                        self.lost();
                    }
                    (8, _) => {
                        self.imul(g(AX), v, 8)?;
                        self.a.smulh(1, g(AX), v);
                    }
                    (_, 4) => {
                        self.a.mov(false, 1, g(AX));
                        self.a.mov(false, 2, v);
                        self.a.mul(true, DST, 1, 2);
                        self.a.lsr_imm(true, 1, DST, 32);
                        self.a.cmp_imm(false, 1, 0);
                        self.lost();
                    }
                    _ => {
                        self.imul(g(AX), v, 4)?;
                        self.a.lsr_imm(true, 1, DST, 32);
                    }
                }
                self.flags(Kind::Res, n);
                self.set_reg(AX, n, DST);
                self.set_reg(DX, n, 1);
            }
            6 => {
                // The usual case: a number that fits in one register.
                let v = self.value(rm, n, 0)?;
                if n == 4 {
                    // All 64 bits, unless the quotient does not fit (or
                    // the divisor is zero).
                    self.a.subs_shifted(false, ZR, g(DX), v, 0);
                    self.slow_if(HS);
                    self.a.mov(false, 1, g(AX));
                    self.a.bfi(true, 1, g(DX), 32, 32);
                    self.a.mov(false, 3, v);
                    self.a.udiv(true, 2, 1, 3);
                    self.a.msub(true, 3, 2, 3, 1);
                    self.set_reg(AX, n, 2);
                    self.set_reg(DX, n, 3);
                    return Ok(());
                }
                let h = self.a.cbnz(w, g(DX));
                self.slow.push(h);
                let h = self.a.cbz(w, v);
                self.slow.push(h);
                self.a.udiv(w, 1, g(AX), v);
                self.a.msub(w, 2, 1, v, g(AX));
                self.set_reg(AX, n, 1);
                self.set_reg(DX, n, 2);
            }
            _ => {
                let v = self.value(rm, n, 0)?;
                self.a.asr_imm(w, 1, g(AX), 8 * n - 1);
                self.a.subs_shifted(w, ZR, 1, g(DX), 0);
                self.slow_if(NE);
                // Not 0 nor -1, which may overflow.
                self.a.add_imm(w, 1, v, 1);
                self.a.cmp_imm(w, 1, 1);
                self.slow_if(LS);
                self.a.sdiv(w, 1, g(AX), v);
                self.a.msub(w, 2, 1, v, g(AX));
                self.set_reg(AX, n, 1);
                self.set_reg(DX, n, 2);
            }
        }
        Ok(())
    }

    /// RDTSC: what `Interpreter::tsc` does.
    fn read_tsc(&mut self) {
        // The kernel may keep it for itself.
        self.a.ldr(3, 1, CPU, offset_of!(Interpreter, cr4));
        self.a.ubfx(false, 1, 1, CR4_TSD.trailing_zeros(), 1);
        let h = self.a.cbnz(false, 1);
        self.slow.push(h);
        self.a.put(0xD503_3FDF); // isb
        self.a.put(0xD53B_E040); // mrs x0, cntvct_el0
        self.a.mov_imm(1, clock_factor());
        self.a.mul(true, 2, 0, 1);
        self.a.umulh(3, 0, 1);
        self.a.put(0x93C0_0000 | 2 << 16 | 32 << 10 | 3 << 5); // extr x0, x3, x2, #32
        self.a.ldr(3, 1, CPU, offset_of!(Interpreter, tsc_offset));
        self.a.add(true, 0, 0, 1);
        self.a.mov(false, g(AX), 0);
        self.a.lsr_imm(true, g(DX), 0, 32);
    }

    fn branch_if(&mut self, cc: u8, d: i64) {
        let next = self.rip();
        let c = self.condition(cc);
        let taken = self.a.b_cond(c);
        let cc = self.cc;
        self.goto(next);
        self.cc = cc;
        self.a.land(taken);
        self.goto(self.wrap(next.wrapping_add(d as u64)));
    }

    fn two_bytes(&mut self) -> T<()> {
        let op = self.byte()?;
        let n = self.osz();
        let w = n == 8;
        match op {
            // Prefetches, ENDBR and the long NOPs.
            0x18 | 0x1F => {
                self.modrm(0)?;
            }
            0x0D if self.bytes.get(self.at).is_some_and(|&b| b < 0xC0) => {
                self.modrm(0)?;
            }
            0x01 if self.code64 && self.bytes.get(self.at) == Some(&0xF8) => {
                // SWAPGS
                self.at += 1;
                self.a.ldr(0, 1, CPU, offset_of!(Interpreter, cpl));
                let h = self.a.cbnz(false, 1);
                self.slow.push(h);
                let gs = offset_of!(Interpreter, segs)
                    + GS * size_of::<Segment>()
                    + offset_of!(Segment, base);
                let kernel = offset_of!(Interpreter, msr) + system::KERNEL_GS;
                self.a.ldr(3, 1, CPU, gs);
                self.a.ldr(3, 2, CPU, kernel);
                self.a.str(3, 2, CPU, gs);
                self.a.str(3, 1, CPU, kernel);
            }
            0x31 => self.read_tsc(),
            0x01 if self.bytes.get(self.at) == Some(&0xF9) => {
                // RDTSCP
                self.at += 1;
                self.read_tsc();
                let aux = offset_of!(Interpreter, msr) + system::TSC_AUX;
                self.a.ldr(3, 1, CPU, aux);
                self.a.mov(false, g(CX), 1);
            }
            0xB8 if self.rep == 0xF3 && n >= 4 => {
                // POPCNT
                let (reg, rm) = self.modrm(0)?;
                let v = self.value(rm, n, 0)?;
                self.a.mov(w, 0, v);
                self.a.put(0x9E67_0000); // fmov d0, x0
                self.a.put(0x0E20_5800); // cnt v0.8b, v0.8b
                self.a.put(0x0E31_B800); // addv b0, v0.8b
                self.a.put(0x1E26_0001); // fmov w1, s0
                self.a.cmp_imm(false, 1, 0);
                self.a.cset(2, EQ);
                self.a.lsl_imm(false, DST, 2, ZF.trailing_zeros());
                self.a.mov(false, g(reg), 1);
                self.cc = Cc::BITS;
            }
            // Fences: there is one processor.
            0xAE if self.rep == 0
                && !self.op16
                && self.bytes.get(self.at).is_some_and(|&b| b >= 0xE8) =>
            {
                self.at += 1;
                if several() {
                    self.a.put(DMB_ALL);
                }
            }
            0xC3 if n >= 4 && self.rep == 0 => {
                let (reg, Rm::Mem(m)) = self.modrm(0)? else {
                    return Err(Unknown);
                };
                self.linear(&m)?;
                self.lookup(n, true);
                self.store(size(n), g(reg));
            }
            0xC7 if n == 4 && self.rep == 0 => {
                // CMPXCHG8B
                let (1 | 9, rm @ Rm::Mem(_)) = self.modrm(0)? else {
                    return Err(Unknown);
                };
                self.place(rm, 8)?;
                self.settle();
                self.a.mov(false, 1, g(AX));
                self.a.bfi(true, 1, g(DX), 32, 32);
                if self.atomic.is_some() {
                    self.a.mov(false, 3, g(BX));
                    self.a.bfi(true, 3, g(CX), 32, 32);
                    self.a.mov(true, 0, 1);
                    self.a.casal(3, 0, 3, PLACE);
                    self.a.put(DMB_ALL);
                    self.a.subs_shifted(true, ZR, 0, 1, 0);
                } else {
                    self.load_at(3, 0, PLACE);
                    self.a.mov(false, 4, g(BX));
                    self.a.bfi(true, 4, g(CX), 32, 32);
                    self.a.subs_shifted(true, ZR, 0, 1, 0);
                    self.a.csel(true, 4, 4, 0, EQ);
                    self.store_at(3, 4, PLACE);
                }
                self.a.mov(false, 1, 0);
                self.a.csel(true, g(AX), g(AX), 1, EQ);
                self.a.lsr_imm(true, 1, 0, 32);
                self.a.csel(true, g(DX), g(DX), 1, EQ);
                self.a.cset(1, EQ);
                self.a.bfi(false, DST, 1, ZF.trailing_zeros(), 1);
            }
            0x1E if self.rep == 0xF3
                && self.bytes.get(self.at).is_some_and(|b| b & 0xFE == 0xFA) =>
            {
                self.at += 1;
            }
            0x40..=0x4F => {
                let (reg, rm) = self.modrm(0)?;
                let v = self.value(rm, n, 0)?;
                let c = self.condition(op & 15);
                if n >= 4 {
                    self.a.csel(w, g(reg), v, g(reg), c);
                } else {
                    self.a.csel(false, 0, v, g(reg), c);
                    self.set_reg(reg, n, 0);
                }
            }
            0x80..=0x8F if !self.op16 => {
                let d = self.imm(4)?;
                self.branch_if(op & 15, d);
            }
            0x90..=0x9F => {
                let (_, rm) = self.modrm(0)?;
                self.place(rm, 1)?;
                let c = self.condition(op & 15);
                self.a.cset(0, c);
                self.set(rm, 1, 0);
            }
            0xA3 | 0xAB | 0xB3 | 0xBB | 0xBA => {
                let (reg, rm) = self.modrm(if op == 0xBA { 1 } else { 0 })?;
                let kind = if op == 0xBA {
                    reg as u8 & 7
                } else {
                    op >> 3 & 7
                };
                if n < 4 || kind < 4 {
                    return Err(Unknown);
                }
                let bits = 8 * n;
                let fixed = if op == 0xBA {
                    Some(self.imm(1)? as u32 & (bits - 1))
                } else {
                    None
                };
                let v = match rm {
                    Rm::Mem(m) if fixed.is_none() => {
                        if m.seg.is_some() && !self.code64 {
                            return Err(Unknown);
                        }
                        // Memory is a long array of bits.
                        self.linear(&m)?;
                        let log = bits.trailing_zeros();
                        self.a.sbfx(true, 1, g(reg), log, bits - log);
                        self.a.add_shifted(self.code64, 0, 0, 1, log - 3);
                        self.lookup(n, kind != 4);
                        self.a.add(true, PLACE, 0, 3);
                        if self.atomic.is_some() {
                            self.not_across(n);
                        }
                        self.get(rm, n, 0)
                    }
                    _ if kind == 4 => self.value(rm, n, 0)?,
                    _ => {
                        self.place(rm, n)?;
                        self.get(rm, n, 0)
                    }
                };
                self.loosen();
                match fixed {
                    Some(b) => self.a.mov_imm(1, b as u64),
                    None => self.a.mov(false, 1, g(reg)),
                }
                self.a.lsrv(w, 2, v, 1);
                self.set_flag(0, 2);
                if kind != 4 {
                    self.a.mov_imm(3, 1);
                    self.a.lslv(w, 3, 3, 1);
                    match kind {
                        5 => self.a.orr(w, 4, v, 3),
                        6 => self.a.bic(w, 4, v, 3),
                        _ => self.a.eor(w, 4, v, 3),
                    }
                    self.set(rm, n, 4);
                }
            }
            0xA4 | 0xAC if n >= 4 => {
                let (reg, rm) = self.modrm(1)?;
                let bits = 8 * n;
                let count = self.imm(1)? as u32 & (bits - 1);
                if count == 0 {
                    return Err(Unknown);
                }
                self.place(rm, n)?;
                let v = self.get(rm, n, 0);
                let extr = 0x1380_0000 | (w as u32) << 31 | (w as u32) << 22;
                if op == 0xAC {
                    self.a.ubfx(w, SRC, v, count - 1, 1);
                    self.a.put(extr | v << 16 | count << 10 | g(reg) << 5 | DST);
                } else {
                    self.a.ubfx(w, SRC, v, bits - count, 1);
                    self.a
                        .put(extr | g(reg) << 16 | (bits - count) << 10 | v << 5 | DST);
                }
                self.a.eor(w, 2, DST, v);
                self.a.ubfx(w, 2, 2, bits - 1, 1);
                self.a.bfi(false, SRC, 2, 11, 1);
                self.flags(Kind::Res, n);
                self.set(rm, n, DST);
            }
            0xAF => {
                let (reg, rm) = self.modrm(0)?;
                let v = self.value(rm, n, 0)?;
                self.imul(g(reg), v, n)?;
                self.set_reg(reg, n, DST);
            }
            0xB1 if n >= 4 => {
                let (reg, rm) = self.modrm(0)?;
                let Rm::Mem(_) = rm else {
                    return Err(Unknown);
                };
                self.place(rm, n)?;
                if self.atomic.is_some() {
                    self.a.mov(w, 0, g(AX));
                    self.a.casal(size(n), 0, g(reg), PLACE);
                    self.a.put(DMB_ALL);
                    self.alu(7, g(AX), 0, n);
                    self.a.subs_shifted(w, ZR, DST, SRC, 0);
                    self.a.csel(true, g(AX), g(AX), 0, EQ);
                    return Ok(());
                }
                let old = self.get(rm, n, 0);
                self.alu(7, g(AX), old, n);
                self.a.subs_shifted(w, ZR, DST, SRC, 0);
                self.a.csel(w, 1, g(reg), 0, EQ);
                self.set(rm, n, 1);
                self.a.csel(true, g(AX), g(AX), 0, EQ);
            }
            0xB0 | 0xB1 => {
                let n = if op == 0xB0 { 1 } else { n };
                let (reg, rm) = self.modrm(0)?;
                let Rm::Mem(_) = rm else {
                    return Err(Unknown);
                };
                self.place(rm, n)?;
                if self.atomic.is_some() {
                    let acc = self.reg(AX, n, 1);
                    let new = self.reg(reg, n, 3);
                    self.a.mov(false, 0, acc);
                    self.a.casal(size(n), 0, new, PLACE);
                    self.a.put(DMB_ALL);
                    self.alu(7, acc, 0, n);
                    self.set_reg(AX, n, 0);
                    return Ok(());
                }
                let old = self.get(rm, n, 0);
                let acc = self.reg(AX, n, 1);
                self.alu(7, acc, old, n);
                let new = self.reg(reg, n, 1);
                self.a.subs_shifted(false, ZR, DST, SRC, 0);
                self.a.csel(false, 1, new, 0, EQ);
                self.set(rm, n, 1);
                self.set_reg(AX, n, 0);
            }
            0xB6 | 0xB7 => {
                let from = 1 + (op & 1) as u32;
                let (reg, rm) = self.modrm(0)?;
                let v = self.value(rm, from, 1)?;
                self.set_reg(reg, n, v);
            }
            0xBE | 0xBF => {
                let from = 1 + (op & 1) as u32;
                let (reg, rm) = self.modrm(0)?;
                let v = self.value(rm, from, 1)?;
                self.a.sbfx(true, 1, v, 0, 8 * from);
                self.set_reg(reg, n, 1);
            }
            0xBC | 0xBD if n >= 4 => {
                let (reg, rm) = self.modrm(0)?;
                let v = self.value(rm, n, 0)?;
                // Zero leaves the register as it is.
                let h = self.a.cbz(w, v);
                self.slow.push(h);
                self.loosen();
                if op == 0xBC {
                    self.a.rbit(w, 1, v);
                    self.a.clz(w, 1, 1);
                } else {
                    self.a.clz(w, 1, v);
                    self.a.mov_imm(2, 8 * n as u64 - 1);
                    self.a.sub(false, 1, 2, 1);
                }
                // Only ZF is defined: not zero.
                self.a
                    .mov_imm(DST, if self.cc.kind == Kind::Bits { 0 } else { 1 });
                self.set_reg(reg, n, 1);
            }
            0xC0 | 0xC1 => {
                let n = if op == 0xC0 { 1 } else { n };
                let (reg, rm) = self.modrm(0)?;
                let Rm::Mem(_) = rm else {
                    return Err(Unknown);
                };
                self.place(rm, n)?;
                let v = self.get(rm, n, 0);
                let b = self.reg(reg, n, 1);
                let r = self.alu(0, v, b, n);
                self.set(rm, n, r);
                self.set_reg(reg, n, 0);
            }
            0xC8..=0xCF if n >= 4 => {
                let r = (op & 7) as usize | (self.rex as usize & 1) << 3;
                self.a.rev(w, g(r), g(r));
            }
            0x10..=0x17
            | 0x28..=0x2F
            | 0x38
            | 0x3A
            | 0x50
            | 0x51
            | 0x54..=0x7F
            | 0xC2
            | 0xC4..=0xC6
            | 0xD0..=0xFE => {
                return self.vector(op);
            }
            _ => return Err(Unknown),
        }
        Ok(())
    }
}
