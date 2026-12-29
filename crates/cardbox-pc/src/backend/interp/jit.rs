//! Translator of x86 code into ARM code, for Apple Silicon.
//!
//! A block of guest instructions becomes a piece of ARM code that keeps
//! the guest registers in ARM registers. What the translator does not know
//! is left to the interpreter: the block ends there, the interpreter does
//! that instruction and the translated code goes on after it. The same
//! happens when a memory access needs more than a look at the TLB (a page
//! seen for the first time, a device, a fault): nothing has changed yet, so
//! the interpreter repeats the instruction from its start.
//!
//! The flags are not computed: the operands of the last operation that set
//! them stay in two registers, and which operation it was is known while
//! translating ([`Cc`]). A block is translated for the operation that
//! precedes it, so a block may exist more than once.
//!
//! Blocks belong to a page of memory. The page leaves the TLB for writing,
//! so whoever writes to it passes through [`Interpreter::code_written`],
//! which drops its blocks. Blocks jump directly to blocks of the same page
//! only; elsewhere they go through a table that is emptied with the TLB.

mod asm;
mod translate;
mod vector;

use super::mmu::Entry;
use super::*;
use std::collections::HashMap as Map;
use std::hash::{BuildHasherDefault, Hasher};
use std::mem::{offset_of, size_of};
use translate::{Block, Reason};

/// Only what is used takes real memory. Tests fill it again and again.
const SPACE: usize = if cfg!(test) { 8 } else { 512 } << 20;
/// The space is filled one part (in instructions) after the other; when it
/// is full the oldest part is emptied, and only that.
const PART: usize = SPACE / 4 / 16;
/// How many instructions away a direct jump reaches.
const REACH: usize = 1 << 25;
const JUMPS: usize = 32768;

/// A quick hash for addresses.
#[derive(Default)]
pub(super) struct Mix(u64);

impl Hasher for Mix {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        bytes.iter().for_each(|&b| self.write_u64(b as u64));
    }
    fn write_u32(&mut self, v: u32) {
        self.write_u64(v as u64);
    }
    fn write_u64(&mut self, v: u64) {
        let m = (self.0.rotate_left(5) ^ v) as u128 * 0x9E37_79B9_7F4A_7C15;
        self.0 = m as u64 ^ (m >> 64) as u64;
    }
}

type HashMap<K, V> = Map<K, V, BuildHasherDefault<Mix>>;

/// Which operation set the flags, and on how many bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Kind {
    /// `dst` holds the flags.
    Bits,
    /// `dst` + `src`, `dst` - `src`.
    Add,
    Sub,
    /// The result in `dst`; carry and overflow are clear.
    Logic,
    /// The result in `dst`, the carry from before in `src`.
    Inc,
    Dec,
    /// The result in `dst`; CF, AF and OF in `src`.
    Res,
    /// One of the others: [`Jit::cc`] tells which, for whoever arrives with
    /// a jump or a call. So there is one block for all of them.
    Stored,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) struct Cc {
    kind: Kind,
    n: u32,
}

const KINDS: [Kind; 7] = [
    Kind::Add,
    Kind::Sub,
    Kind::Logic,
    Kind::Inc,
    Kind::Dec,
    Kind::Res,
    Kind::Stored,
];

impl Cc {
    const BITS: Cc = Cc {
        kind: Kind::Bits,
        n: 8,
    };
    const STORED: Cc = Cc {
        kind: Kind::Stored,
        n: 1,
    };

    fn code(self) -> u32 {
        match KINDS.iter().position(|&k| k == self.kind) {
            Some(i) => 1 + 4 * i as u32 + self.n.trailing_zeros(),
            None => 0,
        }
    }

    fn from_code(c: u32) -> Cc {
        if c == 0 {
            return Cc::BITS;
        }
        Cc {
            kind: KINDS[(c as usize - 1) / 4],
            n: 1 << ((c - 1) & 3),
        }
    }

    /// The flags as x86 has them.
    fn bits(self, dst: u64, src: u64) -> u32 {
        let n = self.n;
        let arith = |a: u64, b: u64, sub: bool| {
            let r = if sub {
                a.wrapping_sub(b)
            } else {
                a.wrapping_add(b)
            };
            let (carry, overflow) = if sub {
                ((!a & b) | (!(a ^ b) & r), (a ^ b) & (a ^ r))
            } else {
                ((a & b) | ((a | b) & !r), (a ^ r) & (b ^ r))
            };
            let top = 8 * n - 1;
            (carry >> top) as u32 & 1
                | ((overflow >> top) as u32 & 1) << 11
                | (a ^ b ^ r) as u32 & AF
                | Interpreter::szp(r, n)
        };
        match self.kind {
            Kind::Bits | Kind::Stored => dst as u32 & STATUS,
            Kind::Add => arith(dst, src, false),
            Kind::Sub => arith(dst, src, true),
            Kind::Logic => Interpreter::szp(dst, n),
            Kind::Inc => arith(dst.wrapping_sub(1), 1, false) & !CF | src as u32 & CF,
            Kind::Dec => arith(dst.wrapping_add(1), 1, true) & !CF | src as u32 & CF,
            Kind::Res => Interpreter::szp(dst, n) | src as u32 & (CF | AF | OF),
        }
    }
}

/// A block: its host address, mode and [`Cc`]. The code finds its address
/// for the guest in a register, as a page may be mapped at more than one.
type Key = (u64, u32);

/// A page with translated code.
#[derive(Default)]
struct Page {
    blocks: Vec<Key>,
    /// Which of its 64 pieces have instructions of the blocks.
    lines: u64,
    /// Writes elsewhere in the page: each takes the slow way.
    writes: u32,
    /// The request to the other processors to notice their writes; 0 once
    /// they do.
    request: u64,
    /// Of its content, when it got its first block.
    hash: u64,
}

/// The pieces of a page with `n` bytes from `off`.
fn lines(off: usize, n: usize) -> u64 {
    let (first, last) = (off / 64, (off + n.max(1) - 1).min(4095) / 64);
    (u64::MAX >> (63 - (last - first))) << first
}

/// So many writes next to code cost more than translating it again.
const MANY_WRITES: u32 = 2_000;

/// An entry of the table of jumps: where the code for an address is.
#[derive(Clone, Copy, Default)]
#[repr(C)]
struct Jump {
    key: u64,
    code: u64,
}

pub(super) struct Jit {
    /// What translated code reads and writes, by offset.
    read: *const Entry,
    write: *const Entry,
    exec: *const Entry,
    epoch: u64,
    jumps: *const Jump,
    jump_key: u64,
    /// The page of RIP.
    page: u64,
    /// Where blocks go to return, and what they call: to bring a page into
    /// the TLB, to have an instruction interpreted.
    leave: u64,
    miss: u64,
    help: u64,
    /// To compute the flags.
    settle: u64,
    /// The code of the [`Cc`] when it is [`Kind::Stored`].
    cc: u64,
    /// For a register, during `settle`.
    kept: u64,
    /// The operands of the flags before an atomic instruction.
    before: [u64; 2],
    /// The functions behind those.
    bring: extern "C" fn(*mut Interpreter, u64, u32) -> u64,
    step: extern "C" fn(*mut Interpreter, u64, u64) -> u64,
    flags: extern "C" fn(*mut Interpreter, u64, u64) -> u64,
    exit: u64,
    dst: u64,
    src: u64,

    pub(super) on: bool,
    /// Most instructions in a block.
    pub(super) longest: usize,
    /// Rewritings of a page in a second before it is only interpreted.
    pub(super) patience: u32,
    space: *mut u32,
    used: usize,
    /// Where the blocks begin.
    first: usize,
    /// None: only interpreted.
    blocks: HashMap<Key, Option<usize>>,
    pages: HashMap<u64, Page>,
    rewritten: HashMap<u64, (Instant, u32)>,
    /// Blocks of one instruction that goes on in the next page, with that
    /// page; and where their code is: no jump is completed to them, as the
    /// other page may change.
    crossing: HashMap<Key, u64>,
    crossing_at: std::collections::HashSet<usize>,
    /// How many parts are used: several processors share the memory.
    pub(super) turn: usize,
    /// The blocks in each part of the space.
    parts: Vec<Vec<Key>>,
    /// Completed jumps to each part: where, and what was there before.
    links: Vec<Vec<(usize, [u32; 4], usize)>>,
    tables: [Box<[Jump; JUMPS]>; 2],
    /// For the kernel and for programs.
    jump_epochs: [u64; 2],
    /// The table of the kernel has jumps to pages that are not global.
    private_jumps: bool,
    /// Pages with jumps (all those with the same low bits).
    jump_pages: [u64; 64],
    /// How the code in each table of jumps runs.
    modes: [u32; 2],
    /// Changes when all the blocks go.
    lives: u64,
    /// Time spent translating, and with `CARDBOX_PAGES=FILE` the pages of
    /// code: by content, the blocks and the time they took.
    spent: Duration,
    seen: Option<HashMap<u64, (u32, u64)>>,
    /// Memory to translate in, used again and again.
    work: translate::Work,
    /// Parts emptied.
    pub(super) rounds: u64,
    pub(super) stats: [u64; 6],
    pub(super) unknown: HashMap<u32, u64>,
}

unsafe extern "C" {
    fn pthread_jit_write_protect_np(on: libc::c_int);
    fn sys_icache_invalidate(start: *mut libc::c_void, len: usize);
}

impl Jit {
    pub(super) fn new() -> Self {
        // SAFETY: a new private mapping.
        let space = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                SPACE,
                libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_JIT,
                -1,
                0,
            )
        };
        let failed = space == libc::MAP_FAILED;
        if failed {
            log::warn!("no memory for translated code: the interpreter does everything");
        }
        let table = || Box::new([Jump::default(); JUMPS]);
        let mut j = Jit {
            read: std::ptr::null(),
            write: std::ptr::null(),
            exec: std::ptr::null(),
            epoch: 0,
            jumps: std::ptr::null(),
            jump_key: 0,
            page: 0,
            leave: 0,
            miss: 0,
            help: 0,
            settle: 0,
            cc: 0,
            kept: 0,
            before: [0; 2],
            bring,
            step,
            flags,
            exit: 0,
            dst: 0,
            src: 0,
            on: !failed && std::env::var_os("CARDBOX_JIT").is_none_or(|v| v != "0"),
            longest: 64,
            patience: 50,
            space: if failed {
                std::ptr::null_mut()
            } else {
                space as *mut u32
            },
            used: 0,
            first: 0,
            blocks: HashMap::default(),
            pages: HashMap::default(),
            rewritten: HashMap::default(),
            crossing: HashMap::default(),
            crossing_at: Default::default(),
            turn: 16,
            parts: vec![Vec::new(); 16],
            links: vec![Vec::new(); 16],
            tables: [table(), table()],
            jump_epochs: [1; 2],
            private_jumps: false,
            jump_pages: [0; 64],
            modes: [0; 2],
            lives: 0,
            spent: Duration::ZERO,
            seen: std::env::var_os("CARDBOX_PAGES").map(|_| HashMap::default()),
            work: Default::default(),
            rounds: 0,
            stats: [0; 6],
            unknown: HashMap::default(),
        };
        if !failed {
            let (code, [leave, miss, help, settle]) = translate::frame();
            j.store(0, &code);
            j.used = code.len();
            // SAFETY: inside the space.
            [j.leave, j.miss, j.help, j.settle] =
                [leave, miss, help, settle].map(|at| unsafe { j.space.add(at) } as u64);
            j.first = j.used;
        }
        j
    }

    fn store(&mut self, at: usize, code: &[u32]) {
        assert!((at + code.len()) * 4 <= SPACE);
        // SAFETY: inside the mapping, which this thread may write between
        // the two calls.
        unsafe {
            pthread_jit_write_protect_np(0);
            let p = self.space.add(at);
            std::ptr::copy_nonoverlapping(code.as_ptr(), p, code.len());
            pthread_jit_write_protect_np(1);
            sys_icache_invalidate(p as *mut _, code.len() * 4);
        }
    }

    /// The jump at `site` goes to its way out of the block, which has room
    /// for a jump to anywhere.
    fn link_far(&mut self, site: usize, to: usize) {
        let part = to / PART;
        // SAFETY: inside the space.
        let jump = unsafe { *self.space.add(site) };
        let d = ((jump << 6) as i32 >> 6) as isize;
        let to = unsafe { self.space.add(to) } as u64;
        let way_out = site.wrapping_add_signed(d);
        // ldr x4, #8; br x4; the address
        self.link(
            way_out,
            &[0x5800_0044, 0xD61F_0080, to as u32, (to >> 32) as u32],
            part,
        );
    }

    /// Writes `code`, which jumps to `part`, at `site`.
    fn link(&mut self, site: usize, code: &[u32], part: usize) {
        let mut before = [0; 4];
        // SAFETY: inside the space, in a block.
        unsafe {
            std::ptr::copy_nonoverlapping(self.space.add(site), before.as_mut_ptr(), code.len())
        };
        self.links[part].push((site, before, code.len()));
        self.store(site, code);
    }

    /// Makes room in the part that comes after the current one: its blocks
    /// go, and the jumps to them are as they were.
    /// Returns the pages left without any.
    fn next_part(&mut self) -> Vec<u64> {
        let part = (self.used / PART + 1) % self.turn;
        self.used = (part * PART).max(self.first);
        let old = std::mem::take(&mut self.parts[part]);
        if old.is_empty() {
            return Vec::new();
        }
        for (site, before, n) in std::mem::take(&mut self.links[part]) {
            // Those in the part itself go with it.
            if site / PART != part {
                self.store(site, &before[..n]);
            }
        }
        // Jumps from this part to others do not exist any more.
        for links in &mut self.links {
            links.retain(|l| l.0 / PART != part);
        }
        let mut gone = 0;
        let mut touched = std::collections::HashSet::<u64, BuildHasherDefault<Mix>>::default();
        for key in old {
            touched.insert(key.0 & !0xFFF);
            if let Some(next) = self.crossing.remove(&key) {
                touched.insert(next);
            }
            // It may have been translated again elsewhere.
            if let Some(&Some(at)) = self.blocks.get(&key) {
                if at / PART == part {
                    self.blocks.remove(&key);
                    gone += 1;
                }
            }
        }
        let blocks = &self.blocks;
        let mut empty = Vec::new();
        for page in touched {
            if let Some(p) = self.pages.get_mut(&page) {
                p.blocks.retain(|k| blocks.contains_key(k));
                if p.blocks.is_empty() {
                    // Nothing to protect any more.
                    self.pages.remove(&page);
                    empty.push(page);
                }
            }
        }
        self.lives += 1;
        self.rounds += 1;
        self.forget_jumps();
        log::debug!(
            "room for translated code: {gone} old blocks gone, {} stay",
            self.blocks.len()
        );
        empty
    }

    /// Empties the tables of jumps.
    pub(super) fn forget_jumps(&mut self) {
        self.forget_table(0);
        self.forget_table(1);
        self.jump_pages = [0; 64];
    }

    /// The same but for the global pages of the kernel.
    pub(super) fn forget_private_jumps(&mut self) {
        self.forget_table(1);
        if self.private_jumps {
            self.forget_table(0);
        }
    }

    pub(super) fn forget_page_jumps(&mut self, la: u64) {
        let i = (la >> 12) as usize & 4095;
        if self.jump_pages[i / 64] >> (i % 64) & 1 != 0 {
            self.forget_jumps();
        }
    }

    fn forget_table(&mut self, user: usize) {
        if user == 0 {
            self.private_jumps = false;
        }
        self.jump_epochs[user] += 1;
        if self.jump_epochs[user] == 2048 {
            self.jump_epochs[user] = 1;
            self.tables[user].fill(Jump::default());
        }
    }

    fn forget_all(&mut self) {
        self.blocks.clear();
        self.pages.clear();
        self.crossing.clear();
        self.crossing_at.clear();
        self.parts.iter_mut().for_each(Vec::clear);
        self.links.iter_mut().for_each(Vec::clear);
        self.used = self.first;
        self.lives += 1;
        self.forget_jumps();
    }
}

impl Drop for Jit {
    fn drop(&mut self) {
        if !self.space.is_null() {
            // SAFETY: mapped by `new`.
            unsafe { libc::munmap(self.space as *mut _, SPACE) };
        }
    }
}

/// Brings the page of `la` into the TLB; `what`: the bytes, and 256 for
/// writing. 0 when it is there.
extern "C" fn bring(cpu: *mut Interpreter, la: u64, what: u32) -> u64 {
    // SAFETY: called by translated code, which `jit_run` entered with this
    // pointer and which does not use the structure meanwhile.
    let cpu = unsafe { &mut *cpu };
    let before = (cpu.jit.lives, cpu.jit.stats[4]);
    let there = cpu.bring(la, what & 0xFF, what > 0xFF);
    // The write may be to the very code that runs.
    !(there && before == (cpu.jit.lives, cpu.jit.stats[4])) as u64
}

/// The flags of the operation in [`Jit::cc`], as x86 has them.
extern "C" fn flags(cpu: *mut Interpreter, dst: u64, src: u64) -> u64 {
    // SAFETY: as above.
    let cpu = unsafe { &mut *cpu };
    let cc = Cc::from_code(cpu.jit.cc as u32);
    cpu.jit.cc = 0;
    cc.bits(dst, src) as u64
}

/// Interprets the instruction at `rip`. 0: go on with the one at `next`;
/// 1: done, but the translated code must return; 2: nothing done.
extern "C" fn step(cpu: *mut Interpreter, rip: u64, next: u64) -> u64 {
    // SAFETY: as above.
    let cpu = unsafe { &mut *cpu };
    let mode = cpu.jit.modes[(cpu.cpl == 3) as usize];
    let set = |v: u64| {
        if mode & 32 != 0 {
            // SAFETY: only how the host rounds numbers.
            unsafe { std::arch::asm!("msr fpcr, {}", in(reg) v) };
        }
    };
    set(0);
    let before = (cpu.jit.lives, cpu.jit.stats[4], cpu.tlb.epoch());
    let (flags, sp) = (cpu.flags, cpu.regs[SP]);
    (cpu.rip, cpu.start_rip) = (rip, rip);
    let result = if cpu.step().is_err() {
        (cpu.rip, cpu.flags, cpu.regs[SP]) = (rip, flags, sp);
        2
    } else {
        let same = cpu.rip == next
            && !cpu.poll
            && !cpu.shadow
            && before == (cpu.jit.lives, cpu.jit.stats[4], cpu.tlb.epoch())
            && !cpu.mem.code_written(cpu.lapic.id())
            && cpu.jit_mode() == Some(mode);
        !same as u64
    };
    set(1 << 24);
    result
}

impl Interpreter {
    /// Whether the page at host address `page` has translated code.
    #[inline]
    pub(super) fn has_code(&self, page: *mut u8) -> bool {
        self.jit.pages.contains_key(&(page as u64))
    }

    /// Somebody writes `n` bytes at `off` of the page: its blocks go if they
    /// come from there. Tells whether there still are blocks.
    pub(super) fn keeps_code(&mut self, page: *mut u8, off: usize, n: usize) -> bool {
        let mut others = false;
        if self.count > 1 {
            let id = self.lapic.id();
            if self.mem.others_code(id, page) != 0 {
                self.mem.write_lines(id, page, lines(off, n));
                others = true;
            }
        }
        let Some(p) = self.jit.pages.get_mut(&(page as u64)) else {
            return others;
        };
        p.writes += 1;
        if p.lines & lines(off, n) == 0 && p.writes < MANY_WRITES {
            return true;
        }
        self.code_written(page);
        others
    }

    /// The blocks of the page are no longer true.
    #[cold]
    fn code_written(&mut self, page: *mut u8) {
        let page = page as u64;
        let Some(p) = self.jit.pages.remove(&page) else {
            return;
        };
        for b in p.blocks {
            self.jit.blocks.remove(&b);
            self.jit.crossing.remove(&b);
        }
        self.mem.drop_code(self.lapic.id(), page as *mut u8);
        self.jit.forget_jumps();
        self.jit.stats[4] += 1;
        let now = Instant::now();
        let r = self.jit.rewritten.entry(page).or_insert((now, 0));
        if now.duration_since(r.0) > Duration::from_secs(1) {
            *r = (now, 0);
        }
        r.1 += 1;
    }

    /// Devices wrote to pages with code.
    #[cold]
    fn drop_written(&mut self) {
        let id = self.lapic.id();
        self.mem.take_code_written(id);
        let written: Vec<u64> = self
            .jit
            .pages
            .keys()
            .copied()
            .filter(|&p| self.mem.is_code_written(id, p as *mut u8))
            .collect();
        for p in written {
            self.code_written(p as *mut u8);
        }
    }

    /// For the statistics: which instruction goes to the interpreter.
    #[cold]
    fn count_unknown(&mut self) {
        if let Ok(Some(p)) = self.host(self.rip, Access::Exec) {
            // SAFETY: the rest of a page of guest memory.
            let bytes =
                unsafe { std::slice::from_raw_parts(p, 4096 - (self.rip as usize & 0xFFF)) };
            if let Some(op) = translate::opcode(bytes, self.code64) {
                *self.jit.unknown.entry(op).or_default() += 1;
            }
        }
    }

    pub(super) fn jit_report(&self) {
        let j = &self.jit;
        let [jump, link, interpret, budget, written, blocks] = j.stats;
        log::info!(
            "translator: {blocks} blocks, {} KB; exits: {jump} jumps, {link} links, \
             {interpret} to the interpreter, {budget} slices; {written} pages rewritten",
            j.used * 4 / 1024
        );
        log::info!(
            "translating took {:.1} s, {:.1} us a block",
            j.spent.as_secs_f64(),
            j.spent.as_secs_f64() * 1e6 / blocks.max(1) as f64
        );
        if let (Some(seen), Some(file)) = (&j.seen, std::env::var_os("CARDBOX_PAGES")) {
            let text: String = seen
                .iter()
                .map(|(h, (n, ns))| format!("{h:016x} {n} {ns}\n"))
                .collect();
            if let Err(e) = std::fs::write(file, text) {
                log::warn!("cannot write the list of pages: {e}");
            }
        }
        let mut u: Vec<_> = j.unknown.iter().collect();
        u.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
        let total: u64 = u.iter().map(|(_, n)| **n).sum();
        for (op, n) in u.into_iter().take(40) {
            log::debug!(
                "interpreted {op:06x}: {:.1}%",
                *n as f64 * 100.0 / total as f64
            );
        }
    }

    pub(super) fn forget_code(&mut self) {
        for &p in self.jit.pages.keys() {
            self.mem.drop_code(self.lapic.id(), p as *mut u8);
        }
        self.jit.forget_all();
    }

    /// How the code runs now, if the translator handles it.
    fn jit_mode(&self) -> Option<u32> {
        if self.flags & (TF | RF | VM) != 0 {
            return None;
        }
        let s = &self.segs;
        let sse = self.cr0 & (CR0_EM | CR0_TS) == 0 && self.cr4 & CR4_OSFXSR != 0;
        // Rounding to nearest without exceptions; tiny numbers as they are
        // or all zeros, as graphics wants them.
        let zeros = self.mxcsr & 0xFFC0 == 0x9FC0;
        let usual = zeros || self.mxcsr & 0xFFC0 == 0x1F80;
        let sse = (sse as u32) << 3 | (usual as u32) << 4 | (zeros as u32) << 5;
        if self.code64 {
            return Some(1 | sse);
        }
        let flat = |i: usize| s[i].base == 0 && s[i].flat_r && s[i].flat_w;
        let ok = self.cr0 & CR0_PE != 0
            && self.default_op == 4
            && s[CS].base == 0
            && s[CS].limit == u32::MAX
            && s[SS].attr & 0x4000 != 0
            && flat(SS)
            && flat(DS)
            && flat(ES);
        // Data that can be written: the code checks the limit.
        let extra = [FS, GS].map(|i| s[i].attr & 0x9E == 0x92);
        ok.then_some(sse | (extra[0] as u32) << 1 | (extra[1] as u32) << 2)
    }

    /// The translated code for the current RIP after `cc`.
    fn jit_block(&mut self, mode: u32, cc: Cc) -> Option<usize> {
        let user = self.cpl == 3;
        if self.rip as usize & 0xFFF == 0 && !self.code64 && self.rip > u32::MAX as u64 {
            return None;
        }
        // The table of jumps knows most of them.
        let slot = (self.rip ^ self.rip >> 12) as usize & (JUMPS - 1);
        let jump_key =
            self.rip ^ self.jit.jump_epochs[user as usize] << 53 ^ (cc.code() as u64) << 48;
        let found = self.jit.tables[user as usize][slot];
        if found.key == jump_key {
            return Some((found.code as usize - self.jit.space as usize) / 4);
        }
        let p = self.host(self.rip, Access::Exec).ok()?? as u64;
        let key = (p, mode | cc.code() << 8);
        let code = match self.jit.blocks.get(&key) {
            Some(&b) => b?,
            None => self.jit_translate(key, mode, cc)?,
        };
        let global = self.tlb.executes_global(self.rip, user as usize);
        let j = &mut self.jit;
        j.private_jumps |= !user && !global;
        let page = (self.rip >> 12) as usize & 4095;
        j.jump_pages[page / 64] |= 1 << (page % 64);
        j.tables[user as usize][slot] = Jump {
            key: jump_key,
            // SAFETY: inside the space.
            code: unsafe { j.space.add(code) } as u64,
        };
        Some(code)
    }

    /// Other processors have translated code from some pages: this one
    /// writes there the slow way from now on.
    pub(super) fn guard_pages(&mut self) {
        let id = self.lapic.id();
        if self.mem.has_guarded(id) {
            let request = self.mem.requests();
            for page in self.mem.take_guarded(id) {
                if self.tlb.forbid_writes(page) {
                    // It may have written after that code was read.
                    self.mem.was_written(id, page as *mut u8);
                }
            }
            self.mem.meet(id, request);
        }
    }

    /// From now on writes to the page are noticed. False while some other
    /// processor may still write without telling.
    fn protect(&mut self, page: u64) -> bool {
        if !self.jit.pages.contains_key(&page) {
            self.tlb.forbid_writes(page);
            self.mem.keep_code(self.lapic.id(), page as *mut u8);
            let mut p = Page::default();
            if self.count > 1 {
                p.request = self.mem.guard(self.lapic.id(), self.count, page);
            }
            if self.jit.seen.is_some() {
                // SAFETY: a page of guest memory.
                let words = unsafe { std::slice::from_raw_parts(page as *const u64, 512) };
                let mut h = Mix::default();
                words.iter().for_each(|&w| h.write_u64(w));
                p.hash = h.finish();
            }
            self.jit.pages.insert(page, p);
        }
        if self.count == 1 {
            return true;
        }
        let p = self.jit.pages.get_mut(&page).unwrap();
        if p.request != 0 && self.mem.is_met(self.lapic.id(), self.count, p.request) {
            p.request = 0;
        }
        p.request == 0
    }

    #[cold]
    fn jit_translate(&mut self, key: Key, mode: u32, cc: Cc) -> Option<usize> {
        let page = key.0 & !0xFFF;
        if let Some(&(since, times)) = self.jit.rewritten.get(&page) {
            if times > self.jit.patience && since.elapsed() < Duration::from_secs(1) {
                return None;
            }
        }
        let start = Instant::now();
        if self.jit.used % PART + 0x8000 > PART {
            for p in self.jit.next_part() {
                self.mem.drop_code(self.lapic.id(), p as *mut u8);
            }
        }
        if !self.protect(page) {
            return None;
        }
        // SAFETY: the rest of a page of guest memory.
        let bytes = unsafe {
            std::slice::from_raw_parts(key.0 as *const u8, 4096 - (key.0 as usize & 0xFFF))
        };
        let work = std::mem::take(&mut self.jit.work);
        // With several processors from a copy, to see whether they change.
        let copy = (self.count > 1).then(|| bytes.to_vec());
        let bytes = copy.as_deref().unwrap_or(bytes);
        let b = Block::new(bytes, self.rip, mode, cc, self.jit.used, work);
        let mut r = b.translate(self.jit.longest, None);
        let mut next = None;
        let mut both = [0; 32];
        if r.cut {
            // One instruction, part of it on the next page.
            let left = 4096 - (key.0 as usize & 0xFFF);
            let la = self.wrap(self.rip + left as u64);
            if let Ok(Some(p)) = self.host(la, Access::Exec) {
                if !self.protect(p as u64) {
                    self.jit.work = r.work.with(r.code);
                    return None;
                }
                let n = left.min(16);
                // SAFETY: the end of a page of guest memory and the start of
                // another.
                unsafe {
                    std::ptr::copy_nonoverlapping(key.0 as *const u8, both.as_mut_ptr(), n);
                    std::ptr::copy_nonoverlapping(p, both.as_mut_ptr().add(n), 16);
                }
                let work = r.work.with(r.code);
                let b = Block::new(&both[..n + 16], self.rip, mode, cc, self.jit.used, work);
                r = b.translate(1, Some(p as u64));
                next = Some((p as u64, r.read - left.min(r.read)));
            }
        }
        let place = (r.count > 0).then_some(self.jit.used);
        if place.is_some() {
            self.jit.store(self.jit.used, &r.code);
            self.jit.used += r.code.len();
            let part = self.jit.used / PART;
            self.jit.parts[part].push(key);
            self.jit.stats[5] += 1;
        }
        if let Some((other, n)) = next {
            let p = self.jit.pages.get_mut(&other).unwrap();
            p.blocks.push(key);
            p.lines |= lines(0, n);
            if self.count > 1 {
                self.mem.add_code_lines(other as *mut u8, lines(0, n));
            }
            self.jit.crossing.insert(key, other);
            self.jit.crossing_at.extend(place);
        }
        let r_read = r.read;
        self.jit.work = r.work.with(r.code);
        self.jit.blocks.insert(key, place);
        let p = self.jit.pages.get_mut(&page).unwrap();
        p.blocks.push(key);
        p.lines |= lines(key.0 as usize & 0xFFF, r_read);
        if self.count > 1 {
            self.mem
                .add_code_lines(page as *mut u8, lines(key.0 as usize & 0xFFF, r_read));
        }
        let hash = p.hash;
        if let Some(copy) = &copy {
            // Who writes looks at the lines after writing: either that
            // processor sees them or this one the new bytes.
            std::sync::atomic::fence(Ordering::SeqCst);
            // SAFETY: as above.
            let now = unsafe { std::slice::from_raw_parts(key.0 as *const u8, copy.len()) };
            let n = r_read.min(copy.len());
            let beyond = next.map(|(other, n)| (other, n, both));
            let same = now[..n] == copy[..n]
                && beyond.is_none_or(|(other, n, both)| {
                    let left = copy.len();
                    // SAFETY: the start of a page of guest memory.
                    let now = unsafe { std::slice::from_raw_parts(other as *const u8, n) };
                    now == &both[left.min(16)..][..n]
                });
            if !same {
                self.code_written(page as *mut u8);
                return None;
            }
        }
        let took = start.elapsed();
        self.jit.spent += took;
        if let Some(seen) = &mut self.jit.seen {
            let e = seen.entry(hash).or_default();
            e.0 += 1;
            e.1 += took.as_nanos() as u64;
        }
        place
    }

    /// Runs translated code for up to `left` instructions; returns how many
    /// are left. If any is, the interpreter must do the next one.
    pub(super) fn jit_run(&mut self, left: u32) -> u32 {
        if self.mem.code_written(self.lapic.id()) {
            self.drop_written();
        }
        let Some(mode) = self.jit_mode() else {
            return left;
        };
        let user = (self.cpl == 3) as usize;
        if mode != self.jit.modes[user] {
            self.jit.modes[user] = mode;
            self.jit.forget_table(user);
        }
        let mut cc = Cc::STORED;
        let (read, write, epoch) = self.tlb.tables(user);
        let exec = self.tlb.exec_table(user);
        let j = &mut self.jit;
        (j.read, j.write, j.exec, j.epoch) = (read, write, exec, epoch);
        j.jumps = j.tables[user].as_ptr();
        j.dst = (self.flags & STATUS) as u64;
        j.cc = 0;
        let mut left = left as u64;
        let mut next = self.jit_block(mode, cc);
        while let Some(code) = next {
            self.jit.jump_key = self.jit.jump_epochs[user] << 53 ^ (Cc::STORED.code() as u64) << 48;
            self.jit.page = self.rip & !0xFFF;
            // SAFETY: the start of the space is this function, made by
            // `translate::frame`; the code it calls only touches this
            // structure and, through the TLB, the memory of the guest.
            left = unsafe {
                if mode & 32 != 0 {
                    std::arch::asm!("msr fpcr, {}", in(reg) 1u64 << 24);
                }
                let enter: extern "C" fn(*mut Interpreter, *const u32, u64) -> u64 =
                    std::mem::transmute(self.jit.space);
                let left = enter(self, self.jit.space.add(code), left);
                if mode & 32 != 0 {
                    std::arch::asm!("msr fpcr, xzr");
                }
                left
            };
            let exit = self.jit.exit;
            cc = Cc::from_code(exit as u32 & 0xFF);
            let reason = exit as u32 >> 8 & 0xFF;
            self.jit.stats[reason as usize] += 1;
            if reason == Reason::Jump as u32 {
                next = self.jit_block(mode, cc);
            } else if reason == Reason::Link as u32 {
                let lives = self.jit.lives;
                next = self.jit_block(mode, cc);
                let to = next.filter(|to| !self.jit.crossing_at.contains(to));
                if let (Some(to), true) = (to, lives == self.jit.lives) {
                    let site = (exit >> 32) as usize;
                    if site.abs_diff(to) < REACH {
                        self.jit.link(site, &[asm::branch(site, to)], to / PART);
                    } else {
                        self.jit.link_far(site, to);
                    }
                }
            } else {
                if reason == Reason::Budget as u32 {
                    left = 0;
                } else if self.jit.stats[2] & 63 == 0 && log::log_enabled!(log::Level::Debug) {
                    self.count_unknown();
                }
                break;
            }
        }
        if cc == Cc::STORED {
            cc = Cc::from_code(self.jit.cc as u32);
        }
        self.flags = self.flags & !STATUS | cc.bits(self.jit.dst, self.jit.src);
        left as u32
    }
}
