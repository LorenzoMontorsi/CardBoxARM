//! Portable x86 interpreter: 16, 32 and 64-bit code, paging, privilege
//! levels, x87, MMX and SSE up to 4.2.
//!
//! It started as the real-mode interpreter of CardBox and runs on every
//! host; on Apple Silicon Macs, where hardware virtualization cannot
//! execute x86 code, it is the processor of the emulated PC.
//!
//! An instruction that faults must leave no trace: [`Interpreter::run`]
//! puts back RIP, RSP and the flags, and the code of each instruction
//! changes the other registers only after its last memory access.

mod across;
mod fpu;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod jit;
#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
#[path = "interp/no_jit.rs"]
mod jit;
mod mmu;
mod sse;
mod system;
mod twobyte;

use super::lapic::{ApicBus, Lapic};
use super::{ApicSink, CpuExit, IoHandler, Kicker, Vcpu};
use crate::cpu::{BootState, Registers};
use crate::memory::GuestMemory;
use crate::state::{StateReader, StateWriter};
use crate::{Result, VmmError, load_fields, save_fields};
use mmu::{Access, Tlb};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const CF: u32 = 1 << 0;
const PF: u32 = 1 << 2;
const AF: u32 = 1 << 4;
const ZF: u32 = 1 << 6;
const SF: u32 = 1 << 7;
const TF: u32 = 1 << 8;
const IF: u32 = 1 << 9;
const DF: u32 = 1 << 10;
const OF: u32 = 1 << 11;
const IOPL: u32 = 3 << 12;
const NT: u32 = 1 << 14;
const RF: u32 = 1 << 16;
const VM: u32 = 1 << 17;
const AC: u32 = 1 << 18;
const ID: u32 = 1 << 21;
const STATUS: u32 = CF | PF | AF | ZF | SF | OF;

const CR0_PE: u64 = 1 << 0;
const CR0_MP: u64 = 1 << 1;
const CR0_EM: u64 = 1 << 2;
const CR0_TS: u64 = 1 << 3;
const CR0_NE: u64 = 1 << 5;
const CR0_WP: u64 = 1 << 16;
const CR0_PG: u64 = 1 << 31;
const CR4_TSD: u64 = 1 << 2;
const CR4_PSE: u64 = 1 << 4;
const CR4_PAE: u64 = 1 << 5;
const CR4_PGE: u64 = 1 << 7;
const CR4_OSFXSR: u64 = 1 << 9;
const EFER_SCE: u64 = 1 << 0;
const EFER_LME: u64 = 1 << 8;
const EFER_LMA: u64 = 1 << 10;
const EFER_NXE: u64 = 1 << 11;

// General register indices (x86 encoding order).
const AX: usize = 0;
const CX: usize = 1;
const DX: usize = 2;
const BX: usize = 3;
const SP: usize = 4;
const BP: usize = 5;
const SI: usize = 6;
const DI: usize = 7;

// Segment register indices (x86 encoding order).
const ES: usize = 0;
const CS: usize = 1;
const SS: usize = 2;
const DS: usize = 3;
const FS: usize = 4;
const GS: usize = 5;

/// Instructions between checks of the stop flag and of the interrupts.
const SLICE: u32 = 16384;

/// No page: not aligned, so no address matches it.
const NO_PAGE: u64 = 1;

/// Of what [`Vcpu::save_state`] writes: another one is refused.
const STATE_VERSION: u32 = 1;

/// The time stamp counter runs at this rate.
const TSC_HZ: u64 = 1_000_000_000;

/// The time in ticks of the TSC, from the counter of the processor: it
/// takes a few nanoseconds, and translated code does the same by itself.
#[cfg(target_arch = "aarch64")]
fn clock() -> u64 {
    let t: u64;
    // SAFETY: a register that everybody may read.
    unsafe { std::arch::asm!("isb", "mrs {}, cntvct_el0", out(reg) t, options(nomem, nostack)) };
    (t as u128 * clock_factor() as u128 >> 32) as u64
}

/// Ticks of the TSC for each of the counter, times 2^32.
#[cfg(target_arch = "aarch64")]
fn clock_factor() -> u64 {
    let hz: u64;
    // SAFETY: as above.
    unsafe { std::arch::asm!("mrs {}, cntfrq_el0", out(reg) hz, options(nomem, nostack)) };
    (((TSC_HZ as u128) << 32) / hz as u128) as u64
}

#[cfg(not(target_arch = "aarch64"))]
fn clock() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let t = START.get_or_init(Instant::now).elapsed().as_nanos();
    (t * TSC_HZ as u128 / 1_000_000_000) as u64
}

#[derive(Clone, Copy, Debug)]
enum Operand {
    Reg(usize),
    Mem { seg: usize, off: u64 },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Rep {
    None,
    /// F3: REP / REPE
    Repe,
    /// F2: REPNE
    Repne,
}

/// Why an instruction did not complete.
#[derive(Clone, Debug)]
enum Trap {
    /// An exception, with its error code if it has one.
    Fault {
        vector: u8,
        code: Option<u32>,
    },
    Exit(CpuExit),
    /// Another processor changed the operand of an atomic instruction
    /// meanwhile: from the start.
    Again,
}

/// Some machine has more than one processor: memory accesses have to keep
/// the order of x86.
static SEVERAL: AtomicBool = AtomicBool::new(false);

#[inline(always)]
fn several() -> bool {
    SEVERAL.load(Ordering::Relaxed)
}

/// Atomic compare and exchange of `n` bytes: returns what was there.
///
/// # Safety
/// `p` points to `n` writable bytes.
unsafe fn compare_exchange(p: *mut u8, n: u32, old: u64, new: u64) -> u64 {
    if (p as usize & 15) + n as usize > 16 {
        // SAFETY: as the caller says.
        return unsafe { across::compare_exchange_across(p, n, old, new) };
    }
    #[cfg(target_arch = "aarch64")]
    unsafe {
        let mut v = old;
        match n {
            1 => {
                std::arch::asm!("casalb {v:w}, {n:w}, [{p}]", v = inout(reg) v, n = in(reg) new, p = in(reg) p)
            }
            2 => {
                std::arch::asm!("casalh {v:w}, {n:w}, [{p}]", v = inout(reg) v, n = in(reg) new, p = in(reg) p)
            }
            4 => {
                std::arch::asm!("casal {v:w}, {n:w}, [{p}]", v = inout(reg) v, n = in(reg) new, p = in(reg) p)
            }
            _ => {
                std::arch::asm!("casal {v}, {n}, [{p}]", v = inout(reg) v, n = in(reg) new, p = in(reg) p)
            }
        }
        std::sync::atomic::fence(Ordering::SeqCst);
        v
    }
    #[cfg(not(target_arch = "aarch64"))]
    unsafe {
        use std::sync::atomic::*;
        let (o, s) = (Ordering::SeqCst, Ordering::SeqCst);
        match n {
            1 => (*(p as *const AtomicU8))
                .compare_exchange(old as u8, new as u8, o, s)
                .unwrap_or_else(|v| v) as u64,
            2 => (*(p as *const AtomicU16))
                .compare_exchange(old as u16, new as u16, o, s)
                .unwrap_or_else(|v| v) as u64,
            4 => (*(p as *const AtomicU32))
                .compare_exchange(old as u32, new as u32, o, s)
                .unwrap_or_else(|v| v) as u64,
            _ => (*(p as *const AtomicU64))
                .compare_exchange(old, new, o, s)
                .unwrap_or_else(|v| v),
        }
    }
}

type R<T> = std::result::Result<T, Trap>;

/// An exception; the vectors that push an error code push `code`.
#[cold]
fn fault(vector: u8, code: u32) -> Trap {
    Trap::Fault {
        vector,
        code: matches!(vector, 8 | 10..=14 | 17).then_some(code),
    }
}

/// #UD.
#[cold]
fn undefined() -> Trap {
    fault(6, 0)
}

#[inline(always)]
fn canonical(a: u64) -> bool {
    ((a as i64) << 16 >> 16) as u64 == a
}

#[inline(always)]
fn mask(n: u32) -> u64 {
    u64::MAX >> (64 - 8 * n)
}

#[inline(always)]
fn sign_extend(v: u64, n: u32) -> u64 {
    let s = 64 - 8 * n;
    ((v << s) as i64 >> s) as u64
}

/// A segment register with its hidden part.
#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
struct Segment {
    selector: u16,
    base: u64,
    limit: u32,
    /// Bits 40-55 of the descriptor, without those of the limit.
    attr: u16,
    /// The whole 4 GiB can be read / written: no check needed.
    flat_r: bool,
    flat_w: bool,
}

impl Segment {
    fn new(selector: u16, base: u64, limit: u32, attr: u16) -> Self {
        let whole = limit == u32::MAX && attr & 0x90 == 0x90;
        let code = attr & 8 != 0;
        Segment {
            selector,
            base,
            limit,
            attr,
            flat_r: whole && (!code && attr & 4 == 0 || code && attr & 2 != 0),
            flat_w: whole && !code && attr & 6 == 2,
        }
    }

    fn dpl(&self) -> u8 {
        (self.attr >> 5 & 3) as u8
    }
}

struct Profile {
    since: Instant,
    places: HashMap<(u64, u64), u32>,
    exceptions: [u32; 32],
}

impl Profile {
    fn report(&mut self) {
        let total: u32 = self.places.values().sum();
        let mut v: Vec<_> = self.places.drain().collect();
        v.sort_by_key(|p| std::cmp::Reverse(p.1));
        let top: Vec<String> = v
            .iter()
            .take(12)
            .map(|((cr3, rip), n)| {
                format!("{cr3:x}:{rip:x} {:.1}%", *n as f64 * 100.0 / total as f64)
            })
            .collect();
        log::info!("profile, {total} samples: {}", top.join(", "));
        let mut pages = HashMap::<u64, u32>::new();
        for ((_, rip), n) in &v {
            *pages.entry(rip >> 12).or_default() += n;
        }
        let mut pages: Vec<_> = pages.into_iter().collect();
        pages.sort_by_key(|p| std::cmp::Reverse(p.1));
        let top: Vec<String> = pages
            .iter()
            .take(10)
            .map(|(p, n)| format!("{p:x} {:.1}%", *n as f64 * 100.0 / total as f64))
            .collect();
        let kernel: u32 = v
            .iter()
            .filter(|((_, rip), _)| rip >> 63 != 0)
            .map(|(_, n)| n)
            .sum();
        log::info!(
            "pages: {}; in the upper half {:.0}%",
            top.join(", "),
            kernel as f64 * 100.0 / total as f64
        );
        let e: Vec<String> = (0..32)
            .filter(|&i| self.exceptions[i] > 0)
            .map(|i| format!("{i}: {}", self.exceptions[i]))
            .collect();
        log::info!("exceptions: {}", e.join(", "));
        self.exceptions = [0; 32];
        self.since = Instant::now();
    }
}

pub struct Interpreter {
    mem: Arc<GuestMemory>,
    mem_generation: u64,
    regs: [u64; 16],
    rip: u64,
    flags: u32,
    segs: [Segment; 6],
    ldt: Segment,
    tr: Segment,
    /// Base and limit.
    gdt: (u64, u16),
    idt: (u64, u16),
    cr0: u64,
    cr2: u64,
    cr3: u64,
    cr4: u64,
    efer: u64,
    dr: [u64; 8],
    msr: system::Msrs,
    /// Current privilege level.
    cpl: u8,
    /// From an NMI to the next IRET.
    in_nmi: bool,
    /// The code segment is a 64-bit one.
    code64: bool,
    /// Default operand and address sizes, in bytes.
    default_op: u32,
    default_addr: u32,
    fpu: fpu::Fpu,
    xmm: [u128; 16],
    mxcsr: u32,
    lapic: Arc<Lapic>,
    /// How many processors the machine has.
    count: u8,
    /// Waits for another processor to start it.
    waiting: bool,
    /// What an atomic instruction read: where, how many bytes, the value.
    atomic: Option<(*mut u8, u32, u64)>,
    /// `CARDBOX_PROFILE=1`: where the guest is, now and then, and the
    /// exceptions; written to the log every ten seconds.
    profile: Option<Box<Profile>>,
    /// Instructions done and time spent waiting in HLT, for measuring.
    retired: u64,
    idle: Duration,
    /// Time zero of the time stamp counter.
    /// The TSC is `clock` plus this.
    tsc_offset: u64,
    /// `clock` when the machine was paused.
    paused: Option<u64>,

    jit: jit::Jit,
    tlb: Tlb,
    code_page: u64,
    code_add: u64,
    /// Look at the interrupts before the next instruction.
    poll: bool,
    /// The instruction after STI or a load of SS is not interrupted.
    shadow: bool,
    stop: Arc<AtomicBool>,
    /// The devices, valid while [`Vcpu::run`] runs.
    io: Option<*mut dyn IoHandler>,

    // Per-instruction decode state.
    start_rip: u64,
    seg_override: Option<usize>,
    rep: Rep,
    lock: bool,
    /// The REX prefix, or 0.
    rex: u8,
    /// The 66 prefix was there.
    op66: bool,
    /// Operand and address sizes in bytes.
    osz: u32,
    asz: u32,
}

// SAFETY: `io` is only set while `run` borrows the devices; everything else
// is owned or shared through thread-safe types.
unsafe impl Send for Interpreter {}

impl Interpreter {
    /// A machine's processors, the bootstrap one first.
    pub fn several(mem: Arc<GuestMemory>, count: u8) -> Vec<Self> {
        let bus = Arc::new(ApicBus::default());
        if count > 1 {
            SEVERAL.store(true, Ordering::SeqCst);
        }
        let mut cpus: Vec<_> = (0..count)
            .map(|id| Self::one(mem.clone(), id, count, &bus))
            .collect();
        let lapics: Vec<_> = cpus.iter().map(|c| c.lapic.clone()).collect();
        bus.connect(&lapics);
        // One processor uses all the space for translated code, eight a
        // quarter of it each.
        cpus.iter_mut()
            .for_each(|c| c.jit.turn = (32 / (count as usize + 1)).clamp(4, 16));
        // They all see the same time.
        let offset = cpus[0].tsc_offset;
        cpus.iter_mut().for_each(|c| c.tsc_offset = offset);
        cpus
    }

    #[cfg(test)]
    pub fn new(mem: Arc<GuestMemory>) -> Self {
        Self::several(mem, 1).remove(0)
    }

    fn one(mem: Arc<GuestMemory>, id: u8, count: u8, bus: &Arc<ApicBus>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let mut cpu = Interpreter {
            mem_generation: mem.generation(),
            mem,
            regs: [0; 16],
            rip: 0,
            flags: 2,
            segs: [Segment::default(); 6],
            ldt: Segment::default(),
            tr: Segment::default(),
            gdt: (0, 0xFFFF),
            idt: (0, 0xFFFF),
            cr0: 0,
            cr2: 0,
            cr3: 0,
            cr4: 0,
            efer: 0,
            dr: [0; 8],
            msr: system::Msrs::default(),
            cpl: 0,
            in_nmi: false,
            code64: false,
            default_op: 2,
            default_addr: 2,
            fpu: fpu::Fpu::new(),
            xmm: [0; 16],
            mxcsr: 0x1F80,
            profile: std::env::var_os("CARDBOX_PROFILE").map(|_| {
                Box::new(Profile {
                    since: Instant::now(),
                    places: HashMap::new(),
                    exceptions: [0; 32],
                })
            }),
            lapic: Arc::new(Lapic::new(id, bus.clone(), stop.clone())),
            count,
            waiting: id != 0,
            atomic: None,
            retired: 0,
            idle: Duration::ZERO,
            tsc_offset: clock().wrapping_neg(),
            paused: None,
            jit: jit::Jit::new(),
            tlb: Tlb::new(),
            code_page: NO_PAGE,
            code_add: 0,
            poll: true,
            shadow: false,
            stop,
            io: None,
            start_rip: 0,
            seg_override: None,
            rep: Rep::None,
            lock: false,
            rex: 0,
            op66: false,
            osz: 2,
            asz: 2,
        };
        cpu.reset(&BootState::reset());
        cpu
    }

    fn reset(&mut self, s: &BootState) {
        self.regs = [0; 16];
        self.regs[SP] = s.sp as u64;
        self.regs[DX] = s.dx as u64;
        self.rip = s.ip as u64;
        self.flags = 2;
        self.cr0 = 0x6000_0010;
        (self.cr2, self.cr3, self.cr4, self.efer) = (0, 0, 0, 0);
        self.dr = [0, 0, 0, 0, 0, 0, 0xFFFF_0FF0, 0x400];
        self.msr = system::Msrs::default();
        let real = |sel: u16| Segment::new(sel, (sel as u64) << 4, 0xFFFF, 0x93);
        self.segs = [
            real(s.es),
            real(s.cs),
            real(s.ss),
            real(s.ds),
            real(0),
            real(0),
        ];
        self.segs[CS].base = s.cs_base as u64;
        self.ldt = Segment::new(0, 0, 0xFFFF, 0x82);
        self.tr = Segment::new(0, 0, 0xFFFF, 0x8B);
        self.gdt = (0, 0xFFFF);
        self.idt = (0, 0xFFFF);
        self.cpl = 0;
        self.in_nmi = false;
        self.fpu = fpu::Fpu::new();
        self.xmm = [0; 16];
        self.mxcsr = 0x1F80;
        self.lapic.reset();
        self.shadow = false;
        self.poll = true;
        self.update_code_mode();
        self.flush_tlb();
    }

    fn io(&mut self) -> &mut dyn IoHandler {
        // SAFETY: set by `run` from a live exclusive borrow, which nothing
        // else uses while the processor runs.
        unsafe { &mut *self.io.expect("devices are used only while running") }
    }

    #[inline(always)]
    fn long(&self) -> bool {
        self.efer & EFER_LMA != 0
    }

    #[inline(always)]
    fn protected(&self) -> bool {
        self.cr0 & CR0_PE != 0
    }

    #[inline(always)]
    fn v86(&self) -> bool {
        self.flags & VM != 0
    }

    fn iopl(&self) -> u8 {
        ((self.flags & IOPL) >> 12) as u8
    }

    // ---- stack -----------------------------------------------------------

    fn stack_mask(&self) -> u64 {
        if self.code64 {
            u64::MAX
        } else if self.segs[SS].attr & 0x4000 != 0 {
            0xFFFF_FFFF
        } else {
            0xFFFF
        }
    }

    #[inline(always)]
    fn add_sp(&mut self, n: u64) {
        let m = self.stack_mask();
        let sp = self.regs[SP];
        self.regs[SP] = if m == 0xFFFF {
            sp & !m | sp.wrapping_add(n) & m
        } else {
            sp.wrapping_add(n) & m
        };
    }

    #[inline(always)]
    fn push(&mut self, n: u32, v: u64) -> R<()> {
        let off = self.regs[SP].wrapping_sub(n as u64) & self.stack_mask();
        self.st(SS, off, n, v)?;
        self.add_sp((n as u64).wrapping_neg());
        Ok(())
    }

    #[inline(always)]
    fn pop(&mut self, n: u32) -> R<u64> {
        let v = self.ld(SS, self.regs[SP] & self.stack_mask(), n)?;
        self.add_sp(n as u64);
        Ok(v)
    }

    /// Operand size of pushes, pops and near returns: 64 bits by default
    /// in 64-bit code.
    #[inline(always)]
    fn stack_size(&self) -> u32 {
        if !self.code64 {
            self.osz
        } else if self.op66 && self.rex & 8 == 0 {
            2
        } else {
            8
        }
    }

    // ---- registers and operands ----------------------------------------

    #[inline(always)]
    fn get_reg(&self, r: usize, n: u32) -> u64 {
        match n {
            1 if self.rex == 0 && r & 0xC == 4 => self.regs[r - 4] >> 8 & 0xFF,
            1 => self.regs[r] & 0xFF,
            2 => self.regs[r] & 0xFFFF,
            4 => self.regs[r] & 0xFFFF_FFFF,
            _ => self.regs[r],
        }
    }

    #[inline(always)]
    fn set_reg(&mut self, r: usize, n: u32, v: u64) {
        match n {
            1 if self.rex == 0 && r & 0xC == 4 => {
                self.regs[r - 4] = self.regs[r - 4] & !0xFF00 | (v & 0xFF) << 8
            }
            1 => self.regs[r] = self.regs[r] & !0xFF | v & 0xFF,
            2 => self.regs[r] = self.regs[r] & !0xFFFF | v & 0xFFFF,
            4 => self.regs[r] = v & 0xFFFF_FFFF,
            _ => self.regs[r] = v,
        }
    }

    #[inline(always)]
    fn get(&mut self, op: Operand, n: u32) -> R<u64> {
        match op {
            Operand::Reg(r) => Ok(self.get_reg(r, n)),
            Operand::Mem { seg, off } => self.ld(seg, off, n),
        }
    }

    #[inline(always)]
    fn set(&mut self, op: Operand, n: u32, v: u64) -> R<()> {
        match op {
            Operand::Reg(r) => {
                self.set_reg(r, n, v);
                Ok(())
            }
            Operand::Mem { seg, off } => self.st(seg, off, n, v),
        }
    }

    fn data_seg(&self, default: usize) -> usize {
        self.seg_override.unwrap_or(default)
    }

    /// An immediate of the operand size: 32 bits extended for 64.
    #[inline(always)]
    fn fetch_imm(&mut self, n: u32) -> R<u64> {
        if n == 8 {
            return Ok(self.fetch(4)? as i32 as u64);
        }
        self.fetch(n)
    }

    #[inline(always)]
    fn fetch_i8(&mut self) -> R<u64> {
        Ok(self.fetch(1)? as i8 as u64)
    }

    /// Decodes a ModRM byte; returns (reg field, r/m operand). `imm` is the
    /// size of the immediate that follows, for RIP-relative addresses.
    #[inline(always)]
    fn modrm(&mut self, imm: u32) -> R<(usize, Operand)> {
        let b = self.fetch(1)? as u8;
        let reg = (b >> 3 & 7) as usize | (self.rex as usize & 4) << 1;
        if b >= 0xC0 {
            return Ok((
                reg,
                Operand::Reg((b & 7) as usize | (self.rex as usize & 1) << 3),
            ));
        }
        Ok((reg, self.memory_operand(b, imm)?))
    }

    fn memory_operand(&mut self, b: u8, imm: u32) -> R<Operand> {
        let md = b >> 6;
        let rm = (b & 7) as usize;
        if self.asz == 2 {
            let r = &self.regs;
            let (base, default_seg) = match rm {
                0 => (r[BX].wrapping_add(r[SI]), DS),
                1 => (r[BX].wrapping_add(r[DI]), DS),
                2 => (r[BP].wrapping_add(r[SI]), SS),
                3 => (r[BP].wrapping_add(r[DI]), SS),
                4 => (r[SI], DS),
                5 => (r[DI], DS),
                6 if md == 0 => (0, DS),
                6 => (r[BP], SS),
                _ => (r[BX], DS),
            };
            let disp = match md {
                0 if rm == 6 => self.fetch(2)?,
                0 => 0,
                1 => self.fetch_i8()?,
                _ => self.fetch(2)?,
            };
            return Ok(Operand::Mem {
                seg: self.data_seg(default_seg),
                off: base.wrapping_add(disp) & 0xFFFF,
            });
        }
        let mut seg = DS;
        let mut rip_relative = false;
        let mut off = if rm == 4 {
            let sib = self.fetch(1)? as u8;
            let index = (sib >> 3 & 7) as usize | (self.rex as usize & 2) << 2;
            let mut a = if index == 4 {
                0
            } else {
                self.regs[index] << (sib >> 6)
            };
            let base = (sib & 7) as usize;
            if base == 5 && md == 0 {
                a = a.wrapping_add(self.fetch(4)? as i32 as u64);
            } else {
                a = a.wrapping_add(self.regs[base | (self.rex as usize & 1) << 3]);
                if self.rex & 1 == 0 && (base == SP || base == BP) {
                    seg = SS;
                }
            }
            a
        } else if rm == 5 && md == 0 {
            rip_relative = self.code64;
            self.fetch(4)? as i32 as u64
        } else {
            let r = rm | (self.rex as usize & 1) << 3;
            if r == BP {
                seg = SS;
            }
            self.regs[r]
        };
        match md {
            1 => off = off.wrapping_add(self.fetch_i8()?),
            2 => off = off.wrapping_add(self.fetch(4)? as i32 as u64),
            _ => {}
        }
        if rip_relative {
            off = off.wrapping_add(self.rip).wrapping_add(imm as u64);
        }
        if self.asz == 4 {
            off &= 0xFFFF_FFFF;
        }
        Ok(Operand::Mem {
            seg: self.data_seg(seg),
            off,
        })
    }

    /// The offset of a memory operand; #UD for a register.
    fn mem_only(op: Operand) -> R<(usize, u64)> {
        match op {
            Operand::Mem { seg, off } => Ok((seg, off)),
            Operand::Reg(_) => Err(undefined()),
        }
    }

    // ---- flags ---------------------------------------------------------

    #[inline(always)]
    fn flag(&self, f: u32) -> bool {
        self.flags & f != 0
    }

    #[inline(always)]
    fn set_flag(&mut self, f: u32, on: bool) {
        if on {
            self.flags |= f
        } else {
            self.flags &= !f
        }
    }

    #[inline(always)]
    fn szp(r: u64, n: u32) -> u32 {
        let r = r & mask(n);
        ((r == 0) as u32) << 6
            | ((r >> (8 * n - 1)) as u32 & 1) << 7
            | ((r as u8).count_ones() & 1 ^ 1) << 2
    }

    #[inline(always)]
    fn set_szp(&mut self, r: u64, n: u32) {
        self.flags = self.flags & !(ZF | SF | PF) | Self::szp(r, n);
    }

    /// ADD OR ADC SBB AND SUB XOR CMP (op 0..=7). Returns the result;
    /// the caller decides whether to store it (CMP does not).
    #[inline(always)]
    fn alu(&mut self, op: usize, a: u64, b: u64, n: u32) -> u64 {
        let top = 8 * n - 1;
        let (r, carry, overflow, half) = match op {
            0 | 2 => {
                let c = if op == 2 { (self.flags & CF) as u64 } else { 0 };
                let r = a.wrapping_add(b).wrapping_add(c);
                (r, (a & b) | ((a | b) & !r), (a ^ r) & (b ^ r), a ^ b ^ r)
            }
            3 | 5 | 7 => {
                let c = if op == 3 { (self.flags & CF) as u64 } else { 0 };
                let r = a.wrapping_sub(b).wrapping_sub(c);
                (r, (!a & b) | (!(a ^ b) & r), (a ^ b) & (a ^ r), a ^ b ^ r)
            }
            1 => (a | b, 0, 0, 0),
            4 => (a & b, 0, 0, 0),
            _ => (a ^ b, 0, 0, 0),
        };
        self.flags = self.flags & !STATUS
            | (carry >> top) as u32 & 1
            | ((overflow >> top) as u32 & 1) << 11
            | half as u32 & AF
            | Self::szp(r, n);
        r & mask(n)
    }

    #[inline(always)]
    fn inc_dec(&mut self, v: u64, n: u32, dec: bool) -> u64 {
        let cf = self.flags & CF;
        let r = self.alu(if dec { 5 } else { 0 }, v, 1, n);
        self.flags = self.flags & !CF | cf;
        r
    }

    /// ROL ROR RCL RCR SHL SHR SAL SAR (op 0..=7).
    fn shift(&mut self, op: usize, v: u64, count: u64, n: u32) -> u64 {
        let count = count as u32 & if n == 8 { 0x3F } else { 0x1F };
        if count == 0 {
            return v;
        }
        let bits = 8 * n;
        let m = mask(n);
        let sign = 1u64 << (bits - 1);
        let v = v & m;
        match op {
            0 | 1 => {
                let c = count % bits;
                let left = if op == 0 { c } else { (bits - c) % bits };
                let r = if left == 0 {
                    v
                } else {
                    (v << left | v >> (bits - left)) & m
                };
                let top = r & sign != 0;
                if op == 0 {
                    self.set_flag(CF, r & 1 != 0);
                    self.set_flag(OF, top ^ (r & 1 != 0));
                } else {
                    self.set_flag(CF, top);
                    self.set_flag(OF, top ^ (r & sign >> 1 != 0));
                }
                r
            }
            2 | 3 => {
                let c = count % (bits + 1);
                if c == 0 {
                    return v;
                }
                // The carry is one more bit above the operand.
                let wide = (self.flag(CF) as u128) << bits | v as u128;
                let left = if op == 2 { c } else { bits + 1 - c };
                let r = wide << left | wide >> (bits + 1 - left);
                self.set_flag(CF, r >> bits & 1 != 0);
                let r = r as u64 & m;
                let top = r & sign != 0;
                let other = if op == 2 {
                    self.flag(CF)
                } else {
                    r & sign >> 1 != 0
                };
                self.set_flag(OF, top ^ other);
                r
            }
            4 | 6 => {
                let wide = (v as u128) << count;
                let r = wide as u64 & m;
                let carry = wide >> bits & 1 != 0;
                self.flags = self.flags & !STATUS | Self::szp(r, n) | carry as u32;
                self.set_flag(OF, (r & sign != 0) ^ carry);
                r
            }
            5 => {
                let carry = (v as u128) >> (count - 1) & 1 != 0;
                let r = (v as u128 >> count) as u64;
                self.flags = self.flags & !STATUS | Self::szp(r, n) | carry as u32;
                self.set_flag(OF, v & sign != 0);
                r
            }
            _ => {
                let s = sign_extend(v, n) as i64;
                let carry = s >> (count - 1).min(63) & 1 != 0;
                let r = (s >> count.min(63)) as u64 & m;
                self.flags = self.flags & !STATUS | Self::szp(r, n) | carry as u32;
                r
            }
        }
    }

    #[inline(always)]
    fn condition(&self, cc: u8) -> bool {
        let f = self.flags;
        let less = (f >> 7 ^ f >> 11) & 1 != 0;
        let r = match cc >> 1 & 7 {
            0 => f & OF != 0,
            1 => f & CF != 0,
            2 => f & ZF != 0,
            3 => f & (CF | ZF) != 0,
            4 => f & SF != 0,
            5 => f & PF != 0,
            6 => less,
            _ => f & ZF != 0 || less,
        };
        r ^ (cc & 1 != 0)
    }

    // ---- control transfer ------------------------------------------------

    #[inline(always)]
    fn jump(&mut self, to: u64) -> R<()> {
        if self.code64 {
            if !canonical(to) {
                return Err(fault(13, 0));
            }
            self.rip = to;
        } else {
            let to = to & mask(self.osz);
            if to > self.segs[CS].limit as u64 {
                return Err(fault(13, 0));
            }
            self.rip = to;
        }
        Ok(())
    }

    #[inline(always)]
    fn jump_rel(&mut self, rel: u64) -> R<()> {
        self.jump(self.rip.wrapping_add(rel))
    }

    /// Size of a relative branch displacement (not that of a byte one).
    fn branch_size(&self) -> u32 {
        if self.code64 { 4 } else { self.osz }
    }

    // ---- string instructions ---------------------------------------------

    /// Runs a string instruction, honoring REP/REPE/REPNE prefixes. A long
    /// one runs in pieces: RIP stays on it until the count is over, so that
    /// interrupts get through and a fault loses nothing.
    fn string_op(&mut self, op: u8) -> R<()> {
        let kind = op & 0xFE;
        let io = matches!(kind, 0x6C | 0x6E);
        let n = match op & 1 {
            0 => 1,
            _ if io => self.osz.min(4),
            _ => self.osz,
        };
        if io {
            self.check_port(self.regs[DX] as u16, n)?;
        }
        let am = mask(self.asz);
        let src = self.data_seg(DS);
        let step = if self.flag(DF) {
            (n as u64).wrapping_neg()
        } else {
            n as u64
        };
        let repeat = self.rep != Rep::None;
        if repeat && self.regs[CX] & am == 0 {
            return Ok(());
        }
        if repeat && !self.flag(DF) {
            let done = self.string_block(kind, n, src)?;
            if done > 0 {
                if self.regs[CX] & am != 0 {
                    self.rip = self.start_rip;
                }
                return Ok(());
            }
        }
        for _ in 0..256 {
            let (si, di) = (self.regs[SI] & am, self.regs[DI] & am);
            let mut compares = false;
            let (mut use_si, mut use_di) = (true, true);
            match kind {
                0xA4 => {
                    let v = self.ld(src, si, n)?;
                    self.st(ES, di, n, v)?;
                }
                0xA6 => {
                    let a = self.ld(src, si, n)?;
                    let b = self.ld(ES, di, n)?;
                    self.alu(7, a, b, n);
                    compares = true;
                }
                0xAA => {
                    self.st(ES, di, n, self.regs[AX] & mask(n))?;
                    use_si = false;
                }
                0xAC => {
                    let v = self.ld(src, si, n)?;
                    self.set_acc(n, v);
                    use_di = false;
                }
                0xAE => {
                    let b = self.ld(ES, di, n)?;
                    self.alu(7, self.regs[AX] & mask(n), b, n);
                    use_si = false;
                    compares = true;
                }
                0x6C => {
                    let la = self.linear(ES, di, n, true)?;
                    self.probe_write(la, n)?;
                    let port = self.regs[DX] as u16;
                    let v = self.io().io_in(port, n as u8) as u64;
                    self.sync_memory();
                    self.st(ES, di, n, v)?;
                    use_si = false;
                }
                _ => {
                    let v = self.ld(src, si, n)? as u32;
                    let port = self.regs[DX] as u16;
                    self.io().io_out(port, n as u8, v);
                    self.sync_memory();
                    use_di = false;
                }
            }
            if use_si {
                self.set_addr(SI, si.wrapping_add(step));
            }
            if use_di {
                self.set_addr(DI, di.wrapping_add(step));
            }
            if io {
                self.poll = true;
            }
            if !repeat {
                return Ok(());
            }
            let left = self.regs[CX].wrapping_sub(1) & am;
            self.set_addr(CX, left);
            if left == 0 || compares && (self.rep == Rep::Repe) != self.flag(ZF) {
                return Ok(());
            }
            if io {
                break;
            }
        }
        self.rip = self.start_rip;
        Ok(())
    }

    /// AL, AX, EAX or RAX.
    #[inline(always)]
    fn set_acc(&mut self, n: u32, v: u64) {
        self.set_reg(AX, n, v);
    }

    /// Writes a register that holds an address or a count.
    #[inline(always)]
    fn set_addr(&mut self, r: usize, v: u64) {
        self.set_reg(r, self.asz, v);
    }

    /// The part of a repeated MOVS, STOS, INS or OUTS up to the end of a
    /// page, in one go. Returns the elements done: 0 if it cannot.
    fn string_block(&mut self, kind: u8, n: u32, src: usize) -> R<usize> {
        if !matches!(kind, 0xA4 | 0xAA | 0x6C | 0x6E) {
            return Ok(0);
        }
        let am = mask(self.asz);
        let (si, di) = (self.regs[SI] & am, self.regs[DI] & am);
        let size = n as u64;
        let mut count = self.regs[CX] & am;
        let (mut from, mut to) = (std::ptr::null(), std::ptr::null_mut());
        // Only flat segments: the others are checked element by element.
        if matches!(kind, 0xA4 | 0x6E) {
            if !self.code64 && !self.segs[src].flat_r {
                return Ok(0);
            }
            let la = self.linear(src, si, n, false)?;
            count = count.min((4096 - (la & 0xFFF)) / size);
            if count == 0 {
                return Ok(0);
            }
            match self.host(la, Access::Read)? {
                Some(p) => from = p as *const u8,
                None => return Ok(0),
            }
        }
        if kind != 0x6E {
            if !self.code64 && !self.segs[ES].flat_w {
                return Ok(0);
            }
            let la = self.linear(ES, di, n, true)?;
            count = count.min((4096 - (la & 0xFFF)) / size);
            if count == 0 {
                return Ok(0);
            }
            match self.host_part(la, Access::Write, (count * size) as usize)? {
                Some(p) => to = p,
                None => return Ok(0),
            }
        }
        let bytes = (count * size) as usize;
        if several() {
            std::sync::atomic::fence(Ordering::SeqCst);
        }
        let port = self.regs[DX] as u16;
        // SAFETY: `from` and `to` point into pages of guest memory with at
        // least `bytes` left.
        unsafe {
            match kind {
                0xA4 => {
                    let gap = (to as usize).wrapping_sub(from as usize);
                    if gap >= bytes {
                        std::ptr::copy(from, to, bytes);
                    } else {
                        // Overlapping forwards: the copy repeats itself.
                        let step = n as usize;
                        for i in (0..bytes).step_by(step) {
                            let mut b = [0u8; 8];
                            std::ptr::copy_nonoverlapping(from.add(i), b.as_mut_ptr(), step);
                            std::ptr::copy_nonoverlapping(b.as_ptr(), to.add(i), step);
                        }
                    }
                }
                0xAA => {
                    let v = self.regs[AX].to_le_bytes();
                    if n == 1 {
                        std::ptr::write_bytes(to, v[0], bytes);
                    } else {
                        for i in (0..bytes).step_by(n as usize) {
                            std::ptr::copy_nonoverlapping(v.as_ptr(), to.add(i), n as usize);
                        }
                    }
                }
                0x6C => {
                    let mut b = vec![0u8; bytes];
                    self.io().io_in_bulk(port, n as u8, &mut b);
                    std::ptr::copy_nonoverlapping(b.as_ptr(), to, bytes);
                }
                _ => {
                    let b = std::slice::from_raw_parts(from, bytes).to_vec();
                    self.io().io_out_bulk(port, n as u8, &b);
                }
            }
        }
        if kind != 0x6E {
            self.wrote(to, bytes);
        }
        if matches!(kind, 0x6C | 0x6E) {
            self.sync_memory();
            self.poll = true;
        }
        if matches!(kind, 0xA4 | 0x6E) {
            self.set_addr(SI, si.wrapping_add(bytes as u64));
        }
        if kind != 0x6E {
            self.set_addr(DI, di.wrapping_add(bytes as u64));
        }
        self.set_addr(CX, (self.regs[CX] & am) - count);
        Ok(count as usize)
    }

    // ---- main decoder ----------------------------------------------------

    fn step(&mut self) -> R<()> {
        self.seg_override = None;
        self.rep = Rep::None;
        self.lock = false;
        self.atomic = None;
        self.rex = 0;
        self.op66 = false;
        self.osz = self.default_op;
        self.asz = self.default_addr;
        let mut op = self.fetch(1)? as u8;
        // Prefixes.
        loop {
            match op {
                0x26 | 0x2E | 0x36 | 0x3E if self.code64 => {}
                0x26 => self.seg_override = Some(ES),
                0x2E => self.seg_override = Some(CS),
                0x36 => self.seg_override = Some(SS),
                0x3E => self.seg_override = Some(DS),
                0x64 => self.seg_override = Some(FS),
                0x65 => self.seg_override = Some(GS),
                0x66 => {
                    self.op66 = true;
                    self.osz = if self.default_op == 2 { 4 } else { 2 };
                }
                0x67 => self.asz = if self.default_addr == 4 { 2 } else { 4 },
                0xF0 => self.lock = true,
                0xF2 => self.rep = Rep::Repne,
                0xF3 => self.rep = Rep::Repe,
                0x40..=0x4F if self.code64 => {
                    self.rex = op;
                    op = self.fetch(1)? as u8;
                    // A REX counts only right before the opcode.
                    if matches!(op, 0x26 | 0x2E | 0x36 | 0x3E | 0x64..=0x67 | 0xF0 | 0xF2 | 0xF3 | 0x40..=0x4F)
                    {
                        self.rex = 0;
                        continue;
                    }
                    if self.rex & 8 != 0 {
                        self.osz = 8;
                    }
                    break;
                }
                _ => break,
            }
            if self.rip.wrapping_sub(self.start_rip) > 14 {
                return Err(fault(13, 0));
            }
            op = self.fetch(1)? as u8;
        }
        self.execute(op)
    }

    fn execute(&mut self, op: u8) -> R<()> {
        // Operand size of the opcodes whose lowest bit chooses the byte form.
        let n = if op & 1 != 0 { self.osz } else { 1 };
        let base = (op & 7) as usize | (self.rex as usize & 1) << 3;
        match op {
            // ALU r/m, reg, imm forms: 00-05, 08-0D, ..., 38-3D
            0x00..=0x3F if op & 7 < 6 => {
                let alu = (op >> 3) as usize;
                match op & 7 {
                    0..=3 => {
                        let (reg, rm) = self.modrm(0)?;
                        let to_reg = op & 2 != 0;
                        let m = self.get(rm, n)?;
                        let r = self.get_reg(reg, n);
                        let (a, b) = if to_reg { (r, m) } else { (m, r) };
                        let r = self.alu(alu, a, b, n);
                        if alu != 7 {
                            if to_reg {
                                self.set_reg(reg, n, r)
                            } else {
                                self.set(rm, n, r)?
                            }
                        }
                    }
                    _ => {
                        let imm = self.fetch_imm(n)?;
                        let r = self.alu(alu, self.regs[AX] & mask(n), imm & mask(n), n);
                        if alu != 7 {
                            self.set_acc(n, r);
                        }
                    }
                }
            }
            0x0F => return self.two_byte(),
            0x06 | 0x0E | 0x16 | 0x1E if !self.code64 => {
                let v = self.segs[(op >> 3) as usize].selector;
                self.push(self.osz, v as u64)?;
            }
            0x07 | 0x17 | 0x1F if !self.code64 => {
                let v = self.pop(self.osz)?;
                self.load_segment((op >> 3) as usize, v as u16)?;
            }
            0x27 | 0x2F if !self.code64 => {
                // DAA, DAS
                let al = self.regs[AX] as u8;
                let (af, cf) = (self.flag(AF), self.flag(CF));
                let low = al & 0xF > 9 || af;
                let high = al > 0x99 || cf;
                let fix = if low { 6 } else { 0 } + if high { 0x60 } else { 0 };
                let r = if op == 0x27 {
                    al.wrapping_add(fix)
                } else {
                    al.wrapping_sub(fix)
                };
                let borrow = op == 0x2F && low && al < 6;
                self.set_reg(AX, 1, r as u64);
                self.set_szp(r as u64, 1);
                self.set_flag(AF, low);
                self.set_flag(CF, high || borrow);
            }
            0x37 | 0x3F if !self.code64 => {
                // AAA, AAS
                let ax = self.regs[AX] as u16;
                let adjust = ax & 0xF > 9 || self.flag(AF);
                let r = match (adjust, op) {
                    (false, _) => ax,
                    (true, 0x37) => ax.wrapping_add(0x106),
                    _ => ax.wrapping_sub(0x106),
                };
                self.set_reg(AX, 2, (r & 0xFF0F) as u64);
                self.set_flag(AF, adjust);
                self.set_flag(CF, adjust);
            }
            0x40..=0x4F => {
                let r = (op & 7) as usize;
                let v = self.inc_dec(self.get_reg(r, self.osz), self.osz, op >= 0x48);
                self.set_reg(r, self.osz, v);
            }
            0x50..=0x57 => {
                let n = self.stack_size();
                self.push(n, self.regs[base] & mask(n))?;
            }
            0x58..=0x5F => {
                let n = self.stack_size();
                let v = self.pop(n)?;
                self.set_reg(base, n, v);
            }
            0x60 if !self.code64 => {
                let sp = self.regs[SP];
                for r in [AX, CX, DX, BX, SP, BP, SI, DI] {
                    let v = if r == SP { sp } else { self.regs[r] };
                    self.push(self.osz, v & mask(self.osz))?;
                }
            }
            0x61 if !self.code64 => {
                let mut v = [0; 8];
                for x in &mut v {
                    *x = self.pop(self.osz)?;
                }
                for (r, v) in [DI, SI, BP, SP, BX, DX, CX, AX].into_iter().zip(v) {
                    if r != SP {
                        self.set_reg(r, self.osz, v);
                    }
                }
            }
            0x62 if !self.code64 => {
                let (reg, rm) = self.modrm(0)?;
                let (seg, off) = Self::mem_only(rm)?;
                let n = self.osz;
                let lo = sign_extend(self.ld(seg, off, n)?, n) as i64;
                let hi = sign_extend(self.ld(seg, off + n as u64, n)?, n) as i64;
                let v = sign_extend(self.get_reg(reg, n), n) as i64;
                if v < lo || v > hi {
                    return Err(fault(5, 0));
                }
            }
            0x63 if self.code64 => {
                let (reg, rm) = self.modrm(0)?;
                let v = self.get(rm, self.osz.min(4))?;
                self.set_reg(reg, self.osz, sign_extend(v, self.osz.min(4)));
            }
            0x63 => {
                // ARPL
                if !self.protected() || self.v86() {
                    return Err(undefined());
                }
                let (reg, rm) = self.modrm(0)?;
                let v = self.get(rm, 2)?;
                let rpl = self.get_reg(reg, 2) & 3;
                let adjust = v & 3 < rpl;
                if adjust {
                    self.set(rm, 2, v & !3 | rpl)?;
                }
                self.set_flag(ZF, adjust);
            }
            0x68 => {
                let n = self.stack_size();
                let v = self.fetch_imm(n)?;
                self.push(n, v)?;
            }
            0x6A => {
                let n = self.stack_size();
                let v = self.fetch_i8()?;
                self.push(n, v & mask(n))?;
            }
            0x69 | 0x6B => {
                let n = self.osz;
                let (reg, rm) = self.modrm(if op == 0x6B { 1 } else { n.min(4) })?;
                let a = self.get(rm, n)?;
                let b = if op == 0x69 {
                    self.fetch_imm(n)?
                } else {
                    self.fetch_i8()?
                };
                let r = self.imul(a, b, n);
                self.set_reg(reg, n, r);
            }
            0x6C..=0x6F | 0xA4..=0xA7 | 0xAA..=0xAF => return self.string_op(op),
            0x70..=0x7F => {
                let rel = self.fetch_i8()?;
                if self.condition(op & 0x0F) {
                    self.jump_rel(rel)?;
                }
            }
            0x82 if self.code64 => return Err(undefined()),
            0x80..=0x83 => {
                let (alu, rm) = self.modrm(if op == 0x81 { n.min(4) } else { 1 })?;
                let alu = alu & 7;
                let imm = if op == 0x81 {
                    self.fetch_imm(n)?
                } else {
                    self.fetch_i8()?
                };
                let v = self.get(rm, n)?;
                let r = self.alu(alu, v, imm & mask(n), n);
                if alu != 7 {
                    self.set(rm, n, r)?;
                }
            }
            0x84 | 0x85 => {
                let (reg, rm) = self.modrm(0)?;
                let v = self.get(rm, n)?;
                self.alu(4, v, self.get_reg(reg, n), n);
            }
            0x86 | 0x87 => {
                let (reg, rm) = self.modrm(0)?;
                // Always atomic.
                self.lock = true;
                let a = self.get(rm, n)?;
                let b = self.get_reg(reg, n);
                self.set(rm, n, b)?;
                self.set_reg(reg, n, a);
            }
            0x88 | 0x89 => {
                let (reg, rm) = self.modrm(0)?;
                self.set(rm, n, self.get_reg(reg, n))?;
            }
            0x8A | 0x8B => {
                let (reg, rm) = self.modrm(0)?;
                let v = self.get(rm, n)?;
                self.set_reg(reg, n, v);
            }
            0x8C => {
                let (reg, rm) = self.modrm(0)?;
                let reg = reg & 7;
                if reg > GS {
                    return Err(undefined());
                }
                let v = self.segs[reg].selector as u64;
                let n = if matches!(rm, Operand::Reg(_)) {
                    self.osz
                } else {
                    2
                };
                self.set(rm, n, v)?;
            }
            0x8D => {
                let (reg, rm) = self.modrm(0)?;
                let (_, off) = Self::mem_only(rm)?;
                self.set_reg(reg, self.osz, off);
            }
            0x8E => {
                let (reg, rm) = self.modrm(0)?;
                let reg = reg & 7;
                if reg == CS || reg > GS {
                    return Err(undefined());
                }
                let v = self.get(rm, 2)? as u16;
                self.load_segment(reg, v)?;
            }
            0x8F => {
                // The address is computed with RSP already moved.
                let n = self.stack_size();
                let v = self.pop(n)?;
                let (_, rm) = self.modrm(0)?;
                self.set(rm, n, v)?;
            }
            0x90 if self.rex & 1 == 0 => {}
            0x90..=0x97 => {
                let n = self.osz;
                let (a, b) = (self.regs[AX] & mask(n), self.regs[base] & mask(n));
                self.set_reg(AX, n, b);
                self.set_reg(base, n, a);
            }
            0x98 => {
                let n = self.osz;
                self.set_acc(n, sign_extend(self.regs[AX], n / 2));
            }
            0x99 => {
                let n = self.osz;
                let v = (sign_extend(self.regs[AX], n) as i64 >> 63) as u64;
                self.set_reg(DX, n, v);
            }
            0x9A if !self.code64 => {
                let off = self.fetch(self.osz)?;
                let sel = self.fetch(2)? as u16;
                self.far_call(sel, off)?;
            }
            0x9B => {
                if self.cr0 & (CR0_MP | CR0_TS) == CR0_MP | CR0_TS {
                    return Err(fault(7, 0));
                }
                self.fpu_check()?;
            }
            0x9C => {
                if self.v86() && self.iopl() < 3 {
                    return Err(fault(13, 0));
                }
                let n = self.stack_size();
                let mut v = self.flags & !(RF | VM);
                if n == 2 {
                    v &= 0xFFFF;
                }
                self.push(n, v as u64)?;
            }
            0x9D => {
                if self.v86() && self.iopl() < 3 {
                    return Err(fault(13, 0));
                }
                let n = self.stack_size();
                let v = self.pop(n)?;
                self.load_flags(v as u32, n);
            }
            0x9E => {
                let ah = (self.regs[AX] >> 8) as u32;
                self.flags = self.flags & !0xD5 | ah & 0xD5;
            }
            0x9F => {
                let v = (self.flags & 0xD5 | 2) as u64;
                self.regs[AX] = self.regs[AX] & !0xFF00 | v << 8;
            }
            0xA0..=0xA3 => {
                let off = self.fetch(self.asz)?;
                let seg = self.data_seg(DS);
                if op & 2 == 0 {
                    let v = self.ld(seg, off, n)?;
                    self.set_acc(n, v);
                } else {
                    self.st(seg, off, n, self.regs[AX] & mask(n))?;
                }
            }
            0xA8 | 0xA9 => {
                let imm = self.fetch_imm(n)?;
                self.alu(4, self.regs[AX] & mask(n), imm & mask(n), n);
            }
            0xB0..=0xB7 => {
                let v = self.fetch(1)?;
                self.set_reg(base, 1, v);
            }
            0xB8..=0xBF => {
                let v = self.fetch(self.osz)?;
                self.set_reg(base, self.osz, v);
            }
            0xC0 | 0xC1 | 0xD0..=0xD3 => {
                let imm = op < 0xD0;
                let (sub, rm) = self.modrm(imm as u32)?;
                let count = match op {
                    0xC0 | 0xC1 => self.fetch(1)?,
                    0xD0 | 0xD1 => 1,
                    _ => self.regs[CX] & 0xFF,
                };
                let v = self.get(rm, n)?;
                let r = self.shift(sub & 7, v, count, n);
                self.set(rm, n, r)?;
            }
            0xC2 | 0xC3 => {
                let extra = if op == 0xC2 { self.fetch(2)? } else { 0 };
                let n = if self.code64 { 8 } else { self.osz };
                let to = self.pop(n)?;
                self.jump(to)?;
                self.add_sp(extra);
            }
            0xC4 | 0xC5 if !self.code64 => {
                let (reg, rm) = self.modrm(0)?;
                self.load_far_pointer(if op == 0xC4 { ES } else { DS }, reg, rm)?;
            }
            0xC6 | 0xC7 => {
                let (sub, rm) = self.modrm(n.min(4))?;
                if sub & 7 != 0 {
                    return Err(undefined());
                }
                let v = self.fetch_imm(n)?;
                self.set(rm, n, v)?;
            }
            0xC8 => self.enter()?,
            0xC9 => {
                let n = self.stack_size();
                let bp = self.regs[BP] & self.stack_mask();
                let v = self.ld(SS, bp, n)?;
                let sp = self.regs[SP];
                let m = self.stack_mask();
                self.regs[SP] = if m == 0xFFFF { sp & !m | bp } else { bp };
                self.add_sp(n as u64);
                self.set_reg(BP, n, v);
            }
            0xCA | 0xCB => {
                let extra = if op == 0xCA { self.fetch(2)? } else { 0 };
                self.far_return(extra)?;
            }
            0xCC => return self.soft_interrupt(3),
            0xCD => {
                let v = self.fetch(1)? as u8;
                if self.v86() && self.iopl() < 3 {
                    return Err(fault(13, 0));
                }
                return self.soft_interrupt(v);
            }
            0xCE if !self.code64 => {
                if self.flag(OF) {
                    return self.soft_interrupt(4);
                }
            }
            0xCF => self.iret()?,
            0xD4 if !self.code64 => {
                let base = self.fetch(1)?;
                if base == 0 {
                    return Err(fault(0, 0));
                }
                let al = self.regs[AX] & 0xFF;
                self.set_reg(AX, 2, (al / base) << 8 | al % base);
                self.set_szp(al % base, 1);
            }
            0xD5 if !self.code64 => {
                let base = self.fetch(1)?;
                let ax = self.regs[AX];
                let r = (ax & 0xFF) + (ax >> 8 & 0xFF) * base & 0xFF;
                self.set_reg(AX, 2, r);
                self.set_szp(r, 1);
            }
            0xD6 if !self.code64 => {
                let v = if self.flag(CF) { 0xFF } else { 0 };
                self.set_reg(AX, 1, v);
            }
            0xD7 => {
                let off = self.regs[BX].wrapping_add(self.regs[AX] & 0xFF) & mask(self.asz);
                let v = self.ld(self.data_seg(DS), off, 1)?;
                self.set_acc(1, v);
            }
            0xD8..=0xDF => return self.fpu_op(op),
            0xE0..=0xE3 => {
                let rel = self.fetch_i8()?;
                let am = mask(self.asz);
                let take = if op == 0xE3 {
                    self.regs[CX] & am == 0
                } else {
                    let left = self.regs[CX].wrapping_sub(1) & am;
                    self.set_addr(CX, left);
                    match op {
                        0xE0 => left != 0 && !self.flag(ZF),
                        0xE1 => left != 0 && self.flag(ZF),
                        _ => left != 0,
                    }
                };
                if take {
                    self.jump_rel(rel)?;
                }
            }
            0xE4..=0xE7 | 0xEC..=0xEF => {
                let n = n.min(4);
                let port = if op < 0xE8 {
                    self.fetch(1)? as u16
                } else {
                    self.regs[DX] as u16
                };
                self.check_port(port, n)?;
                if op & 2 == 0 {
                    let v = self.io().io_in(port, n as u8) as u64;
                    self.set_acc(n, v & mask(n));
                } else {
                    let v = (self.regs[AX] & mask(n)) as u32;
                    self.io().io_out(port, n as u8, v);
                }
                self.sync_memory();
                self.poll = true;
                if self.io().should_stop() {
                    return Err(Trap::Exit(CpuExit::StopRequested));
                }
            }
            0xE8 => {
                let n = self.branch_size();
                let rel = sign_extend(self.fetch(n)?, n);
                let n = if self.code64 { 8 } else { self.osz };
                self.push(n, self.rip)?;
                self.jump_rel(rel)?;
            }
            0xE9 => {
                let n = self.branch_size();
                let rel = sign_extend(self.fetch(n)?, n);
                self.jump_rel(rel)?;
            }
            0xEA if !self.code64 => {
                let off = self.fetch(self.osz)?;
                let sel = self.fetch(2)? as u16;
                self.far_jump(sel, off)?;
            }
            0xEB => {
                let rel = self.fetch_i8()?;
                self.jump_rel(rel)?;
            }
            0xF1 => return self.soft_interrupt(1),
            0xF4 => {
                if self.cpl != 0 {
                    return Err(fault(13, 0));
                }
                return Err(Trap::Exit(CpuExit::Halted));
            }
            0xF5 => self.flags ^= CF,
            0xF6 | 0xF7 => return self.group3(n),
            0xF8 => self.set_flag(CF, false),
            0xF9 => self.set_flag(CF, true),
            0xFA | 0xFB => {
                if self.cpl > self.iopl() {
                    return Err(fault(13, 0));
                }
                if op == 0xFB && !self.flag(IF) {
                    self.shadow = true;
                    self.poll = true;
                }
                self.set_flag(IF, op == 0xFB);
            }
            0xFC => self.set_flag(DF, false),
            0xFD => self.set_flag(DF, true),
            0xFE | 0xFF => {
                let (sub, rm) = self.modrm(0)?;
                match sub & 7 {
                    s @ (0 | 1) => {
                        let v = self.get(rm, n)?;
                        let r = self.inc_dec(v, n, s == 1);
                        self.set(rm, n, r)?;
                    }
                    _ if op == 0xFE => return Err(undefined()),
                    s @ (2 | 4) => {
                        let n = if self.code64 { 8 } else { self.osz };
                        let to = self.get(rm, n)?;
                        if s == 2 {
                            self.push(n, self.rip)?;
                        }
                        self.jump(to)?;
                    }
                    s @ (3 | 5) => {
                        let (seg, off) = Self::mem_only(rm)?;
                        let to = self.ld(seg, off, self.osz)?;
                        let sel = self.ld(seg, off.wrapping_add(self.osz as u64), 2)? as u16;
                        if s == 3 {
                            self.far_call(sel, to)?;
                        } else {
                            self.far_jump(sel, to)?;
                        }
                    }
                    6 => {
                        let n = self.stack_size();
                        let v = self.get(rm, n)?;
                        self.push(n, v)?;
                    }
                    _ => return Err(undefined()),
                }
            }
            _ => return Err(undefined()),
        }
        Ok(())
    }

    /// Signed multiplication that keeps the low half; CF and OF tell
    /// whether it lost something.
    fn imul(&mut self, a: u64, b: u64, n: u32) -> u64 {
        let wide = sign_extend(a, n) as i64 as i128 * sign_extend(b, n) as i64 as i128;
        let r = wide as u64 & mask(n);
        let lost = sign_extend(r, n) as i64 as i128 != wide;
        self.set_flag(CF, lost);
        self.set_flag(OF, lost);
        self.set_szp(r, n);
        r
    }

    fn enter(&mut self) -> R<()> {
        let size = self.fetch(2)?;
        let level = self.fetch(1)? & 31;
        let n = self.stack_size();
        let m = self.stack_mask();
        self.push(n, self.regs[BP] & mask(n))?;
        let frame = self.regs[SP];
        if level > 0 {
            let mut bp = self.regs[BP];
            for _ in 1..level {
                bp = bp.wrapping_sub(n as u64);
                let v = self.ld(SS, bp & m, n)?;
                self.push(n, v)?;
            }
            self.push(n, frame & mask(n))?;
        }
        self.add_sp(size.wrapping_neg());
        self.set_reg(BP, n, frame);
        Ok(())
    }

    /// F6/F7: TEST NOT NEG MUL IMUL DIV IDIV.
    fn group3(&mut self, n: u32) -> R<()> {
        // TEST is the only one with an immediate, after the address.
        let at = self.rip;
        let sub = self.fetch(1)? as u8 >> 3 & 7;
        self.rip = at;
        let (_, rm) = self.modrm(if sub < 2 { n.min(4) } else { 0 })?;
        let v = self.get(rm, n)?;
        match sub {
            0 | 1 => {
                let imm = self.fetch_imm(n)?;
                self.alu(4, v, imm & mask(n), n);
            }
            2 => self.set(rm, n, !v)?,
            3 => {
                let r = self.alu(5, 0, v, n);
                self.set(rm, n, r)?;
            }
            4 | 5 => {
                let a = self.regs[AX] & mask(n);
                let (wide, lost) = if sub == 4 {
                    let w = a as u128 * v as u128;
                    (w, w >> (8 * n) != 0)
                } else {
                    let w = sign_extend(a, n) as i64 as i128 * sign_extend(v, n) as i64 as i128;
                    let lost = sign_extend(w as u64, n) as i64 as i128 != w;
                    (w as u128, lost)
                };
                if n == 1 {
                    self.set_reg(AX, 2, wide as u64);
                } else {
                    self.set_reg(AX, n, wide as u64 & mask(n));
                    self.set_reg(DX, n, (wide >> (8 * n)) as u64 & mask(n));
                }
                self.set_szp(wide as u64, n);
                self.set_flag(CF, lost);
                self.set_flag(OF, lost);
            }
            _ => {
                if v == 0 {
                    return Err(fault(0, 0));
                }
                let bits = 8 * n;
                let num = if n == 1 {
                    (self.regs[AX] & 0xFFFF) as u128
                } else {
                    ((self.regs[DX] & mask(n)) as u128) << bits | (self.regs[AX] & mask(n)) as u128
                };
                let (q, r) = if sub == 6 {
                    let (q, r) = if num >> 64 == 0 {
                        ((num as u64 / v) as u128, num as u64 % v)
                    } else {
                        (num / v as u128, (num % v as u128) as u64)
                    };
                    if q > mask(n) as u128 {
                        return Err(fault(0, 0));
                    }
                    (q as u64, r)
                } else {
                    let s = 128 - 2 * bits;
                    let num = (num << s) as i128 >> s;
                    let d = sign_extend(v, n) as i64 as i128;
                    let (Some(q), Some(r)) = (num.checked_div(d), num.checked_rem(d)) else {
                        return Err(fault(0, 0));
                    };
                    if sign_extend(q as u64, n) as i64 as i128 != q {
                        return Err(fault(0, 0));
                    }
                    (q as u64 & mask(n), r as u64 & mask(n))
                };
                if n == 1 {
                    self.set_reg(AX, 2, r << 8 | q);
                } else {
                    self.set_reg(AX, n, q);
                    self.set_reg(DX, n, r);
                }
            }
        }
        Ok(())
    }

    // ---- running ---------------------------------------------------------

    /// Delivers an interrupt that waits, if the processor takes it now.
    fn check_interrupts(&mut self) -> R<()> {
        // One does not interrupt another: its handler has only one stack.
        if !self.in_nmi && self.lapic.take_nmi() {
            self.in_nmi = true;
            return self.interrupt(2, None, false);
        }
        if !self.flag(IF) {
            return Ok(());
        }
        let vector = match self.lapic.pending(true) {
            Some(v) => Some(v),
            None if self.lapic.pic_passes() && self.io().interrupt_pending() => {
                self.io().acknowledge_interrupt()
            }
            None => None,
        };
        match vector {
            Some(v) => self.interrupt(v, None, false),
            None => Ok(()),
        }
    }

    /// With several processors: does what INIT and startup messages ask;
    /// false while the processor waits for them.
    fn started(&mut self) -> bool {
        if self.lapic.take_init() {
            self.reset(&BootState::reset());
            // The bootstrap processor starts again by itself.
            self.waiting = self.lapic.id() != 0;
        }
        if !self.waiting {
            return true;
        }
        if let Some(page) = self.lapic.take_startup() {
            self.segs[CS].selector = (page as u16) << 8;
            self.segs[CS].base = (page as u64) << 12;
            self.rip = 0;
            self.waiting = false;
            log::info!("processor {} starts at {page:02x}000", self.lapic.id());
            return true;
        }
        self.mem.set_idle(self.lapic.id(), true);
        self.lapic.wait_startup(Duration::from_millis(50));
        self.awake();
        false
    }

    /// After a rest, before running anything.
    fn awake(&mut self) {
        self.mem.set_idle(self.lapic.id(), false);
        if self.count > 1 {
            self.guard_pages();
        }
    }

    /// HLT: sleeps until something can be delivered.
    fn halt(&mut self) {
        if !self.flag(IF) {
            // Awake for an INIT or an NMI, and now and then for a stop.
            return self.lapic.wait(Duration::from_millis(10));
        }
        if self.lapic.pic_only() && self.lapic.id() == 0 {
            return self.io().wait_for_interrupt();
        }
        let start = Instant::now();
        while !self.io().should_stop() && start.elapsed() < Duration::from_millis(100) {
            if self.lapic.pending(false).is_some()
                || (self.lapic.pic_passes() && self.io().interrupt_pending())
            {
                return;
            }
            self.lapic.wait(Duration::from_millis(1));
        }
    }

    /// Delivers an exception; one while delivering another is a double
    /// fault, and one more shuts the processor down.
    fn exception(&mut self, vector: u8, code: Option<u32>) -> Option<CpuExit> {
        let (mut vector, mut code) = (vector, code);
        if let Some(p) = &mut self.profile {
            p.exceptions[vector as usize & 31] += 1;
        }
        loop {
            match self.interrupt(vector, code, false) {
                Ok(()) | Err(Trap::Again) => return None,
                Err(Trap::Exit(e)) => return Some(e),
                Err(Trap::Fault { vector: v, code: c }) => {
                    if vector == 8 {
                        log::warn!("triple fault at {:#x}", self.rip);
                        return Some(CpuExit::Shutdown);
                    }
                    let contributory = |v| matches!(v, 0 | 10..=13);
                    if contributory(vector) && contributory(v)
                        || vector == 14 && (contributory(v) || v == 14)
                    {
                        log::debug!(
                            "double fault: {vector} then {v} at {:#x}, cr2 {:#x}",
                            self.rip,
                            self.cr2
                        );
                        (vector, code) = (8, Some(0));
                    } else {
                        (vector, code) = (v, c);
                    }
                }
            }
        }
    }

    fn run_loop(&mut self) -> CpuExit {
        loop {
            if self.stop.swap(false, Ordering::SeqCst) || self.io().should_stop() {
                if self.io().should_stop() {
                    return CpuExit::StopRequested;
                }
            }
            if self.count > 1 && !self.started() {
                continue;
            }
            self.sync_memory();
            if self.count > 1 {
                self.guard_pages();
            }
            if let Some(p) = &mut self.profile {
                *p.places.entry((self.cr3, self.rip)).or_default() += 1;
                if p.since.elapsed() > Duration::from_secs(10) {
                    p.report();
                }
            }
            self.poll = true;
            let mut left = SLICE;
            while left > 0 {
                if self.jit.on && !self.poll {
                    let before = left;
                    left = self.jit_run(left);
                    self.retired += (before - left) as u64;
                    if left == 0 {
                        break;
                    }
                }
                left -= 1;
                if self.poll {
                    if self.shadow {
                        self.shadow = false;
                    } else {
                        self.poll = false;
                        match self.check_interrupts() {
                            Ok(()) | Err(Trap::Again) => {}
                            Err(Trap::Exit(e)) => return e,
                            Err(Trap::Fault { vector, code }) => {
                                if let Some(e) = self.exception(vector, code) {
                                    return e;
                                }
                            }
                        }
                    }
                }
                self.retired += 1;
                self.start_rip = self.rip;
                let (flags, sp) = (self.flags, self.regs[SP]);
                match self.step() {
                    Ok(()) => {
                        if flags & TF != 0 {
                            self.dr[6] |= 1 << 14;
                            if let Some(e) = self.exception(1, None) {
                                return e;
                            }
                        }
                    }
                    Err(Trap::Again) => {
                        self.rip = self.start_rip;
                        self.flags = flags;
                        self.regs[SP] = sp;
                    }
                    Err(Trap::Fault { vector, code }) => {
                        if vector == 6 {
                            self.log_undefined();
                        }
                        self.rip = self.start_rip;
                        self.flags = flags;
                        self.regs[SP] = sp;
                        if let Some(e) = self.exception(vector, code) {
                            return e;
                        }
                    }
                    // With interrupts off, another processor may still send
                    // an INIT or an NMI.
                    Err(Trap::Exit(CpuExit::Halted)) if self.flag(IF) || self.count > 1 => {
                        self.shadow = false;
                        self.poll = true;
                        let since = Instant::now();
                        self.mem.set_idle(self.lapic.id(), true);
                        self.halt();
                        self.awake();
                        self.idle += since.elapsed();
                        break;
                    }
                    Err(Trap::Exit(e)) => return e,
                }
            }
        }
    }

    /// Tells which instruction the guest tried and this processor lacks.
    #[cold]
    fn log_undefined(&mut self) {
        if !log::log_enabled!(log::Level::Debug) {
            return;
        }
        let at = self.start_rip;
        self.rip = at;
        let mut bytes = String::new();
        for _ in 0..10 {
            match self.fetch(1) {
                Ok(b) => bytes += &format!("{b:02x} "),
                Err(_) => break,
            }
        }
        log::debug!(
            "undefined instruction at {:04x}:{at:x}: {bytes}",
            self.segs[CS].selector
        );
    }

    /// The time stamp counter.
    fn tsc(&self) -> u64 {
        self.paused
            .unwrap_or_else(clock)
            .wrapping_add(self.tsc_offset)
    }

    fn set_tsc(&mut self, v: u64) {
        self.tsc_offset = 0;
        self.tsc_offset = v.wrapping_sub(self.tsc());
    }
}

impl Vcpu for Interpreter {
    fn backend_name(&self) -> &'static str {
        "interpreter"
    }

    fn set_boot_state(&mut self, s: &BootState) -> Result<()> {
        self.reset(s);
        Ok(())
    }

    fn run(&mut self, io: &mut dyn IoHandler) -> Result<CpuExit> {
        // SAFETY: only the lifetime changes; `io` is forgotten below, before
        // the borrow ends.
        let io: *mut (dyn IoHandler + 'static) = unsafe { std::mem::transmute(io) };
        self.io = Some(io);
        let start = (Instant::now(), self.retired, self.idle);
        let exit = self.run_loop();
        self.io = None;
        log::info!(
            "interpreter: {:.1} million instructions per second, idle {:.1} s",
            (self.retired - start.1) as f64
                / (start.0.elapsed() - (self.idle - start.2))
                    .as_secs_f64()
                    .max(1e-9)
                / 1e6,
            (self.idle - start.2).as_secs_f64()
        );
        self.jit_report();
        Ok(exit)
    }

    fn registers(&mut self) -> Result<Registers> {
        let r = &self.regs;
        Ok(Registers {
            rax: r[AX],
            rbx: r[BX],
            rcx: r[CX],
            rdx: r[DX],
            rsi: r[SI],
            rdi: r[DI],
            rsp: r[SP],
            rbp: r[BP],
            rip: self.rip,
            rflags: self.flags as u64,
            cs: self.segs[CS].selector,
            ds: self.segs[DS].selector,
            es: self.segs[ES].selector,
            ss: self.segs[SS].selector,
        })
    }

    fn kicker(&self) -> Kicker {
        let stop = self.stop.clone();
        Arc::new(move || stop.store(true, Ordering::SeqCst))
    }

    fn pause_clock(&mut self) {
        if self.paused.is_none() {
            self.paused = Some(self.lapic.bus().stop_clock(clock));
        }
        self.lapic.pause();
    }

    fn resume_clock(&mut self) {
        if self.paused.is_some() {
            let tsc = self.tsc();
            self.paused = None;
            self.tsc_offset = tsc.wrapping_sub(self.lapic.bus().start_clock(clock));
        }
        self.lapic.resume();
    }

    fn save_state(&mut self) -> Result<Vec<u8>> {
        let mut w = StateWriter::new();
        w.put(&STATE_VERSION);
        save_fields!(w, self; regs, rip, flags, segs, ldt, tr, gdt, idt, cr0, cr2, cr3, cr4,
            efer, dr, msr, cpl, in_nmi, fpu, xmm, mxcsr, waiting, shadow);
        w.put(&self.tsc());
        self.lapic.save(&mut w);
        Ok(w.into_bytes())
    }

    fn load_state(&mut self, data: &[u8]) -> Result<()> {
        let mut r = StateReader::new(data);
        if r.get::<u32>()? != STATE_VERSION {
            return Err(VmmError::State(
                "saved by another version of the processor".into(),
            ));
        }
        load_fields!(r, self; regs, rip, flags, segs, ldt, tr, gdt, idt, cr0, cr2, cr3, cr4,
            efer, dr, msr, cpl, in_nmi, fpu, xmm, mxcsr, waiting, shadow);
        let tsc = r.get()?;
        self.set_tsc(tsc);
        self.lapic.load(&mut r)?;
        self.poll = true;
        self.update_code_mode();
        self.flush_tlb();
        Ok(())
    }

    fn apic_sink(&self) -> Option<ApicSink> {
        Some(self.lapic.bus())
    }
}

#[cfg(test)]
mod oracle_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// Processors `(code, arguments)` that run together until HLT; the first
    /// one without the translator.
    fn together(mem: &Arc<GuestMemory>, all: &[(u64, u64)]) {
        let mut cpus = Interpreter::several(mem.clone(), all.len() as u8);
        if std::env::var_os("CARDBOX_TEST_UNSAFE").is_some() {
            // To see that these tests notice.
            SEVERAL.store(false, Ordering::SeqCst);
        }
        std::thread::scope(|scope| {
            for (i, (cpu, &(rip, count))) in cpus.iter_mut().zip(all).enumerate() {
                cpu.waiting = false;
                cpu.cr0 = CR0_PE;
                cpu.efer = EFER_LMA | EFER_LME;
                cpu.segs[CS] = Segment::new(8, 0, u32::MAX, 0xA09B);
                cpu.update_code_mode();
                (cpu.rip, cpu.regs[SI], cpu.regs[CX]) = (rip, 0x8000, count);
                cpu.regs[SP] = 0xA000 + 0x100 * i as u64;
                cpu.regs[DI] = (i as u64) << 16;
                cpu.jit.on &= i != 0;
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                {
                    cpu.jit.patience = u32::MAX;
                }
                scope.spawn(move || {
                    loop {
                        cpu.guard_pages();
                        if cpu.jit.on && cpu.jit_run(1000) == 0 {
                            continue;
                        }
                        cpu.start_rip = cpu.rip;
                        let flags = cpu.flags;
                        match cpu.step() {
                            Ok(()) => {}
                            Err(Trap::Again) => (cpu.rip, cpu.flags) = (cpu.start_rip, flags),
                            Err(Trap::Exit(_)) => {
                                cpu.mem.set_idle(cpu.lapic.id(), true);
                                break;
                            }
                            Err(Trap::Fault { vector, .. }) => panic!("exception {vector}"),
                        }
                    }
                });
            }
        });
    }

    fn word(mem: &GuestMemory, at: u64) -> u32 {
        let mut b = [0; 4];
        mem.read(at, &mut b);
        u32::from_le_bytes(b)
    }

    #[test]
    fn atomic_instructions() {
        let mem = Arc::new(GuestMemory::new(1).unwrap());
        //   1: lock incl (%rsi)
        //   mov $1,%eax
        //   lock xaddq %rax,8(%rsi)
        //   2: mov $1,%eax
        //   xchg %eax,16(%rsi)
        //   test %eax,%eax
        //   jne 2b
        //   incl 24(%rsi)
        //   movl $0,16(%rsi)
        //   mov 32(%rsi),%eax
        //   3: lea 3(%rax),%edx
        //   lock cmpxchgl %edx,32(%rsi)
        //   jne 3b
        //   mov %rcx,%r8
        //   mov 40(%rsi),%eax
        //   mov 44(%rsi),%edx
        //   4: mov %eax,%ebx
        //   mov %edx,%ecx
        //   add $5,%ebx
        //   adc $0,%ecx
        //   lock cmpxchg8b 40(%rsi)
        //   jne 4b
        //   mov %r8,%rcx
        //   lock btcl $7,48(%rsi)
        //   dec %rcx
        //   jne 1b
        //   hlt
        mem.write(
            0x1000,
            &[
                0xf0, 0xff, 0x06, 0xb8, 0x01, 0x00, 0x00, 0x00, 0xf0, 0x48, 0x0f, 0xc1, 0x46, 0x08,
                0xb8, 0x01, 0x00, 0x00, 0x00, 0x87, 0x46, 0x10, 0x85, 0xc0, 0x75, 0xf4, 0xff, 0x46,
                0x18, 0xc7, 0x46, 0x10, 0x00, 0x00, 0x00, 0x00, 0x8b, 0x46, 0x20, 0x8d, 0x50, 0x03,
                0xf0, 0x0f, 0xb1, 0x56, 0x20, 0x75, 0xf6, 0x49, 0x89, 0xc8, 0x8b, 0x46, 0x28, 0x8b,
                0x56, 0x2c, 0x89, 0xc3, 0x89, 0xd1, 0x83, 0xc3, 0x05, 0x83, 0xd1, 0x00, 0xf0, 0x0f,
                0xc7, 0x4e, 0x28, 0x75, 0xef, 0x4c, 0x89, 0xc1, 0xf0, 0x0f, 0xba, 0x7e, 0x30, 0x07,
                0x48, 0xff, 0xc9, 0x75, 0xa7, 0xf4,
            ],
        );
        let n = 60_000;
        together(
            &mem,
            &[(0x1000, n), (0x1000, n), (0x1000, n), (0x1000, n + 1)],
        );
        let sum = 4 * n as u32 + 1;
        assert_eq!(word(&mem, 0x8000), sum, "INC");
        assert_eq!(word(&mem, 0x8008), sum, "XADD");
        assert_eq!((word(&mem, 0x8010), word(&mem, 0x8018)), (0, sum), "XCHG");
        assert_eq!(word(&mem, 0x8020), 3 * sum, "CMPXCHG");
        assert_eq!(word(&mem, 0x8028), 5 * sum, "CMPXCHG8B");
        assert_eq!(word(&mem, 0x8030), 0x80, "BTC");
    }

    /// A list that several processors take from and give back to, signing its
    /// head, as Windows does. The head of some lists of 32-bit Windows is
    /// across 16 bytes, where ARM has no atomic instructions.
    #[test]
    fn list_of_several() {
        let mem = Arc::new(GuestMemory::new(2).unwrap());
        // RDI: the processor, in the upper half; [RSI + 108h]: the list.
        //   mov r8, rcx
        //   mov rbp, [rsi+0x108]
        //   1: mov edx, [rbp+4]
        //   mov ecx, edi
        //   mov eax, edi
        //   shr eax, 16
        //   mov cx, dx
        //   cmp ecx, edx
        //   je 2f
        //   xchg [rbp+6], ax
        //   mov edx, ecx
        //   2: mov eax, [rbp]
        //   or eax, eax
        //   je 1b
        //   cmp eax, 0x100000
        //   jae bad
        //   dec cx
        //   mov ebx, [rax]
        //   lock cmpxchg8b [rbp]
        //   jne 1b
        //   mov r9d, eax
        //   mov r10d, 1
        //   xchg [r9+4], r10d
        //   test r10d, r10d
        //   jne bad
        //   mov dword ptr [r9], 0x101443
        //   mov r11d, r8d
        //   and r11d, 7
        //   3: dec r11d
        //   jns 3b
        //   mov dword ptr [r9+4], 0
        //   mov ebx, r9d
        //   mov edx, [rbp+4]
        //   mov eax, [rbp]
        //   4: mov [rbx], eax
        //   mov ecx, edx
        //   inc cx
        //   lock cmpxchg8b [rbp]
        //   jne 4b
        //   dec r8
        //   jne 1b
        //   hlt
        //   bad: lock inc dword ptr [rsi+0x100]
        //   hlt
        mem.write(
            0x1000,
            &[
                0x49, 0x89, 0xc8, 0x48, 0x8b, 0xae, 0x08, 0x01, 0x00, 0x00, 0x8b, 0x55, 0x04, 0x89,
                0xf9, 0x89, 0xf8, 0xc1, 0xe8, 0x10, 0x66, 0x89, 0xd1, 0x39, 0xd1, 0x74, 0x06, 0x66,
                0x87, 0x45, 0x06, 0x89, 0xca, 0x8b, 0x45, 0x00, 0x09, 0xc0, 0x74, 0xe2, 0x3d, 0x00,
                0x00, 0x10, 0x00, 0x73, 0x56, 0x66, 0xff, 0xc9, 0x8b, 0x18, 0xf0, 0x0f, 0xc7, 0x4d,
                0x00, 0x75, 0xcf, 0x41, 0x89, 0xc1, 0x41, 0xba, 0x01, 0x00, 0x00, 0x00, 0x45, 0x87,
                0x51, 0x04, 0x45, 0x85, 0xd2, 0x75, 0x38, 0x41, 0xc7, 0x01, 0x43, 0x14, 0x10, 0x00,
                0x45, 0x89, 0xc3, 0x41, 0x83, 0xe3, 0x07, 0x41, 0xff, 0xcb, 0x79, 0xfb, 0x41, 0xc7,
                0x41, 0x04, 0x00, 0x00, 0x00, 0x00, 0x44, 0x89, 0xcb, 0x8b, 0x55, 0x04, 0x8b, 0x45,
                0x00, 0x89, 0x03, 0x89, 0xd1, 0x66, 0xff, 0xc1, 0xf0, 0x0f, 0xc7, 0x4d, 0x00, 0x75,
                0xf2, 0x49, 0xff, 0xc8, 0x75, 0x86, 0xf4, 0xf0, 0xff, 0x86, 0x00, 0x01, 0x00, 0x00,
                0xf4,
            ],
        );
        for (head, entries) in [(0x8000u64, 2u32), (0x800C, 2), (0x800A, 3), (0x800E, 5)] {
            for i in 0..entries {
                let next = if i + 1 < entries {
                    0x9000 + 28 * (i + 1)
                } else {
                    0
                };
                mem.write(0x9000 + 28 * i as u64, &next.to_le_bytes());
                mem.write(0x9004 + 28 * i as u64, &[0; 4]);
            }
            mem.write(head, &0x9000u32.to_le_bytes());
            mem.write(head + 4, &entries.to_le_bytes());
            mem.write(0x8100, &[0; 4]);
            mem.write(0x8108, &head.to_le_bytes());
            together(&mem, &[(0x1000, 100_000); 4]);
            assert_eq!(word(&mem, 0x8100), 0, "list at {head:x}");
            assert_eq!(word(&mem, head + 4) as u16, entries as u16);
        }
    }

    /// Who sees the news also sees what was written before it.
    #[test]
    fn order_of_writes() {
        let mem = Arc::new(GuestMemory::new(1).unwrap());
        // The number goes first in one place, then in another:
        //   xor %eax,%eax
        //   1: inc %eax
        //   mov %eax,64(%rsi)
        //   mov %eax,128(%rsi)
        //   dec %rcx
        //   jne 1b
        //   hlt
        mem.write(
            0x1000,
            &[
                0x31, 0xc0, 0xff, 0xc0, 0x89, 0x46, 0x40, 0x89, 0x86, 0x80, 0x00, 0x00, 0x00, 0x48,
                0xff, 0xc9, 0x75, 0xf0, 0xf4,
            ],
        );
        // These read them the other way round and count the wrong ones:
        //   1: mov 128(%rsi),%ebx
        //   mov 64(%rsi),%edx
        //   cmp %ebx,%edx
        //   jae 2f
        //   lock incl 192(%rsi)
        //   2: dec %rcx
        //   jne 1b
        //   hlt
        mem.write(
            0x2000,
            &[
                0x8b, 0x9e, 0x80, 0x00, 0x00, 0x00, 0x8b, 0x56, 0x40, 0x39, 0xda, 0x73, 0x07, 0xf0,
                0xff, 0x86, 0xc0, 0x00, 0x00, 0x00, 0x48, 0xff, 0xc9, 0x75, 0xe7, 0xf4,
            ],
        );
        let n = 3_000_000;
        together(
            &mem,
            &[(0x2000, n / 20), (0x1000, n), (0x2000, n), (0x2000, n)],
        );
        assert_eq!(word(&mem, 0x8080), n as u32);
        assert_eq!(word(&mem, 0x80C0), 0, "news before the facts");
    }

    /// A processor runs what another has just written, once told.
    #[test]
    fn code_from_another_processor() {
        let mem = Arc::new(GuestMemory::new(1).unwrap());
        // mov eax, N; ret
        mem.write(0x3000, &[0xB8, 0, 0, 0, 0, 0xC3]);
        // One changes N, says so and waits for the answer:
        //   xor %eax,%eax
        //   1: inc %eax
        //   mov %eax,0x3001
        //   mov %eax,(%rsi)
        //   2: cmp %eax,64(%rsi)
        //   jne 2b
        //   dec %rcx
        //   jne 1b
        //   hlt
        mem.write(
            0x1000,
            &[
                0x31, 0xc0, 0xff, 0xc0, 0x89, 0x04, 0x25, 0x01, 0x30, 0x00, 0x00, 0x89, 0x06, 0x39,
                0x46, 0x40, 0x75, 0xfb, 0x48, 0xff, 0xc9, 0x75, 0xeb, 0xf4,
            ],
        );
        // The other waits, does CPUID as it has to, and runs the code:
        //   xor %ebx,%ebx
        //   1: inc %ebx
        //   2: cmp (%rsi),%ebx
        //   jne 2b
        //   xor %eax,%eax
        //   push %rbx
        //   cpuid
        //   pop %rbx
        //   mov $0x3000,%rax
        //   call *%rax
        //   cmp %ebx,%eax
        //   je 3f
        //   incl 96(%rsi)
        //   3: mov %ebx,64(%rsi)
        //   cmp 112(%rsi),%ebx
        //   jne 1b
        //   hlt
        mem.write(
            0x2000,
            &[
                0x31, 0xdb, 0xff, 0xc3, 0x3b, 0x1e, 0x75, 0xfc, 0x31, 0xc0, 0x53, 0x0f, 0xa2, 0x5b,
                0x48, 0xc7, 0xc0, 0x00, 0x30, 0x00, 0x00, 0xff, 0xd0, 0x39, 0xd8, 0x74, 0x03, 0xff,
                0x46, 0x60, 0x89, 0x5e, 0x40, 0x3b, 0x5e, 0x70, 0x75, 0xdc, 0xf4,
            ],
        );
        mem.write(0x0FFF, &[0xF4]);
        let n = 20_000u32;
        mem.write(0x8070, &n.to_le_bytes());
        // The first processor, without the translator, has nothing to do.
        together(&mem, &[(0x0FFF, 0), (0x1000, n as u64), (0x2000, 0)]);
        assert_eq!(word(&mem, 0x8040), n, "all the numbers");
        assert_eq!(word(&mem, 0x8060), 0, "old code");
    }

    /// Another processor goes on from the state of this one, with its time.
    #[test]
    fn a_saved_processor_goes_on() {
        let mem = Arc::new(GuestMemory::new(1).unwrap());
        let mut cpus = Interpreter::several(mem.clone(), 2);
        let cpu = &mut cpus[1];
        cpu.waiting = false;
        cpu.cr0 = CR0_PE;
        cpu.efer = EFER_LMA | EFER_LME;
        cpu.segs[CS] = Segment::new(8, 0, u32::MAX, 0xA09B);
        cpu.update_code_mode();
        cpu.regs = std::array::from_fn(|i| 0x0123_4567_89AB_CDEF << i);
        cpu.xmm = std::array::from_fn(|i| u128::MAX - i as u128);
        (cpu.rip, cpu.flags, cpu.in_nmi, cpu.shadow) = (0x1000, 0x246, true, true);
        cpu.lapic.mmio_write(0xF0, &0x1FFu32.to_le_bytes());
        cpu.lapic.mmio_write(0x380, &1_000_000_000u32.to_le_bytes());
        cpu.set_tsc(77 * TSC_HZ);
        cpu.pause_clock();
        let state = cpu.save_state().unwrap();
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(cpu.save_state().unwrap(), state, "time is still");

        let mut others = Interpreter::several(mem, 2);
        let other = &mut others[1];
        other.pause_clock();
        other.load_state(&state).unwrap();
        assert_eq!(other.save_state().unwrap(), state);
        assert!(other.code64 && !other.waiting);
        std::thread::sleep(Duration::from_millis(30));
        other.resume_clock();
        let late = other.tsc() - 77 * TSC_HZ;
        assert!(late < TSC_HZ / 50, "{late}");
        // However late each one stops and goes on, they agree.
        let agree = |cpus: &mut [Interpreter], wait: u64| {
            let sleep = || std::thread::sleep(Duration::from_millis(wait));
            cpus.iter_mut().for_each(|c| {
                c.pause_clock();
                sleep();
            });
            let all: Vec<_> = cpus.iter_mut().map(|c| c.save_state().unwrap()).collect();
            for (c, s) in cpus.iter_mut().zip(&all) {
                c.load_state(s).unwrap();
            }
            cpus.iter_mut().for_each(|c| {
                c.resume_clock();
                sleep();
            });
            assert_eq!(cpus[0].tsc_offset, cpus[1].tsc_offset);
        };
        let offset = others[0].tsc_offset;
        others[1].tsc_offset = offset;
        agree(&mut others, 3);
        agree(&mut others, 5);
        let other = &mut others[1];
        assert!(other.load_state(&[9]).is_err());
        assert!(other.load_state(&state[..100]).is_err());
    }

    /// Translated code and the interpreter read the same clock, which only
    /// goes forward.
    #[test]
    fn one_clock() {
        let mut cpu = Interpreter::new(Arc::new(GuestMemory::new(1).unwrap()));
        cpu.cr0 = CR0_PE;
        cpu.efer = EFER_LMA | EFER_LME;
        cpu.segs[CS] = Segment::new(8, 0, u32::MAX, 0xA09B);
        cpu.update_code_mode();
        cpu.mem.write(0x1000, &[0x0F, 0x31, 0x0F, 0x01, 0xF9, 0xF4]);
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            cpu.jit.longest = 1;
        }
        let on = cpu.jit.on;
        let mut last = cpu.tsc();
        for i in 0..1000 {
            cpu.jit.on = on && i % 2 == 0;
            cpu.rip = 0x1000;
            while cpu.rip < 0x1005 {
                if !cpu.jit.on || cpu.jit_run(1) != 0 {
                    cpu.start_rip = cpu.rip;
                    assert!(cpu.step().is_ok());
                }
                let t = cpu.regs[AX] | cpu.regs[DX] << 32;
                assert!(t >= last && t - last < TSC_HZ, "{t} after {last}");
                last = t;
            }
        }
    }

    /// 32-bit Windows stops the other processors with an NMI, and takes it
    /// in a task of its own, as a double fault.
    #[test]
    fn interrupts_through_a_task_gate() {
        const GDT: u64 = 0x1000;
        const IDT: u64 = 0x2000;
        const MAIN: u64 = 0x3000;
        const OTHER: u64 = 0x3100;
        const HANDLER: u64 = 0x5000;
        let mem = Arc::new(GuestMemory::new(1).unwrap());
        let task = |base: u64, kind: u64| 0x67 | base << 16 | (0x80 | kind) << 40;
        let descriptors = [
            0,
            0x00CF_9B00_0000_FFFF,
            0x00CF_9300_0000_FFFF,
            task(MAIN, 0xB),
            task(OTHER, 0x9),
        ];
        for (i, d) in descriptors.iter().enumerate() {
            mem.write(GDT + 8 * i as u64, &d.to_le_bytes());
        }
        for vector in [2u64, 8] {
            let gate = 0x20u64 << 16 | 0x85 << 40;
            mem.write(IDT + 8 * vector, &gate.to_le_bytes());
        }
        let field = |at: u64, v: u32| mem.write(OTHER + at, &v.to_le_bytes());
        let start = |entry: u64| {
            field(0x20, entry as u32);
            field(0x24, 2);
            field(0x28, 0xAAAA); // EAX
            field(0x38, 0x9000); // ESP
            for (seg, sel) in [(0x48, 0x10), (0x4C, 8), (0x50, 0x10), (0x54, 0x10)] {
                field(seg, sel);
            }
        };
        start(HANDLER);
        mem.write(HANDLER, &[0xCF]); // IRET
        let mut cpu = Interpreter::new(mem.clone());
        cpu.cr0 = CR0_PE;
        cpu.gdt = (GDT, 0x27);
        cpu.idt = (IDT, 0x7FF);
        cpu.tr = Segment::new(0x18, MAIN, 0x67, 0x8B);
        for seg in [ES, SS, DS] {
            cpu.segs[seg] = Segment::new(0x10, 0, u32::MAX, 0xC093);
        }
        cpu.segs[CS] = Segment::new(8, 0, u32::MAX, 0xC09B);
        cpu.segs[FS] = Segment::new(0, 0, 0, 0);
        cpu.segs[GS] = Segment::new(0, 0, 0, 0);
        cpu.update_code_mode();
        cpu.rip = 0x6000;
        cpu.flags = IF | CF | 2;
        for i in 0..8 {
            cpu.regs[i] = 0x100 + i as u64;
        }
        let kind = |sel: u64| mem.read_u8(GDT + sel + 5) & 0x1F;

        cpu.lapic.set_nmi();
        assert!(cpu.check_interrupts().is_ok());
        assert_eq!(
            (cpu.rip, cpu.regs[AX], cpu.regs[SP]),
            (HANDLER, 0xAAAA, 0x9000)
        );
        assert_eq!(cpu.flags & (NT | IF), NT);
        assert_eq!((cpu.tr.selector, kind(0x18), kind(0x20)), (0x20, 0xB, 0xB));
        assert_eq!(cpu.mem16(OTHER), 0x18, "the way back");
        assert!(cpu.cr0 & CR0_TS != 0);
        // Another one waits for the end of the first.
        cpu.lapic.set_nmi();
        assert!(cpu.check_interrupts().is_ok());
        assert_eq!(cpu.rip, HANDLER);
        assert!(cpu.lapic.take_nmi());

        cpu.start_rip = cpu.rip;
        assert!(cpu.step().is_ok());
        assert_eq!((cpu.rip, cpu.flags), (0x6000, IF | CF | 2));
        assert!((0..8).all(|i| cpu.regs[i] == 0x100 + i as u64));
        assert_eq!((cpu.tr.selector, kind(0x18), kind(0x20)), (0x18, 0xB, 0x9));
        assert!(!cpu.in_nmi);

        // The error code goes on the stack of the new task.
        start(HANDLER);
        assert!(cpu.interrupt(8, Some(0x77), false).is_ok());
        assert_eq!((cpu.rip, cpu.regs[SP]), (HANDLER, 0x8FFC));
        assert_eq!(cpu.mem16(0x8FFC), 0x77);
    }

    /// The accessed bit goes only on an entry that is still there.
    #[test]
    fn page_tables_that_change_meanwhile() {
        let mut cpu = Interpreter::new(Arc::new(GuestMemory::new(1).unwrap()));
        cpu.mem
            .write(0x1000, &0x5000_0000_0000_2003u64.to_le_bytes());
        assert!(cpu.mark_entry(0x1000, 0x5000_0000_0000_2003, 0x60, true));
        assert_eq!(cpu.mem16(0x1000), 0x2063);
        // Taken away by another processor, which left a note of its own.
        cpu.mem.write(0x1000, &0x1234u64.to_le_bytes());
        assert!(!cpu.mark_entry(0x1000, 0x5000_0000_0000_2063, 0x20, true));
        assert_eq!(cpu.mem16(0x1000), 0x1234);
    }

    #[derive(Default)]
    pub(super) struct TestIo {
        out: Vec<(u16, u32)>,
    }

    impl IoHandler for TestIo {
        fn io_in(&mut self, port: u16, _: u8) -> u32 {
            port as u32 & 0xFF
        }
        fn io_out(&mut self, port: u16, _: u8, value: u32) {
            self.out.push((port, value));
        }
        fn should_stop(&self) -> bool {
            false
        }
        fn mmio_read(&mut self, _: u64, data: &mut [u8]) {
            data.fill(0xFF);
        }
        fn mmio_write(&mut self, _: u64, _: &[u8]) {}
        fn interrupt_pending(&mut self) -> bool {
            false
        }
        fn acknowledge_interrupt(&mut self) -> Option<u8> {
            None
        }
        fn wait_for_interrupt(&mut self) {}
    }

    impl Interpreter {
        fn mem16(&self, a: u64) -> u16 {
            u16::from_le_bytes([self.mem.read_u8(a), self.mem.read_u8(a + 1)])
        }
    }

    fn run(code: &[u8]) -> (Interpreter, TestIo) {
        let mem = Arc::new(GuestMemory::new(1).unwrap());
        mem.write(0x7C00, code);
        let mut cpu = Interpreter::new(mem);
        cpu.set_boot_state(&BootState::real_mode(0, 0x7C00, 0x7C00, 0))
            .unwrap();
        let mut io = TestIo::default();
        assert_eq!(cpu.run(&mut io).unwrap(), CpuExit::Halted);
        (cpu, io)
    }

    #[test]
    fn arithmetic_and_flags() {
        // mov ax,0xFFFF; add ax,1; (CF=1 ZF=1) ; adc bx,0 ; sub cx,1 (CF=1 SF=1); hlt
        let (c, _) = run(&[
            0xB8, 0xFF, 0xFF, 0x05, 0x01, 0x00, 0x83, 0xD3, 0x00, 0x83, 0xE9, 0x01, 0xF4,
        ]);
        assert_eq!(c.regs[AX], 0);
        assert_eq!(c.regs[BX], 1);
        assert_eq!(c.regs[CX], 0xFFFF);
        assert!(c.flag(CF) && c.flag(SF) && !c.flag(ZF));
    }

    #[test]
    fn loops_calls_and_memory() {
        // mov cx,5; xor ax,ax; l: add ax,cx; loop l; call f; hlt; f: mov [0x500],ax; ret
        let code = [
            0xB9, 0x05, 0x00, 0x31, 0xC0, 0x01, 0xC8, 0xE2, 0xFC, 0xE8, 0x01, 0x00, 0xF4, 0xA3,
            0x00, 0x05, 0xC3,
        ];
        let (c, _) = run(&code);
        assert_eq!(c.regs[AX], 15);
        assert_eq!(c.mem16(0x500), 15);
        assert_eq!(c.regs[SP], 0x7C00);
    }

    #[test]
    fn string_ops_and_io() {
        // mov si,0x7C20; mov di,0x600; mov cx,3; rep movsb; mov dx,0x3F8; mov al,'A'; out dx,al; in al,0x42; hlt
        let mut code = vec![
            0xBE, 0x20, 0x7C, 0xBF, 0x00, 0x06, 0xB9, 0x03, 0x00, 0xF3, 0xA4, 0xBA, 0xF8, 0x03,
            0xB0, 0x41, 0xEE, 0xE4, 0x42, 0xF4,
        ];
        code.resize(0x20, 0x90);
        code.extend_from_slice(b"xyz");
        let (c, io) = run(&code);
        assert_eq!([0x600, 0x601, 0x602].map(|a| c.mem.read_u8(a)), *b"xyz");
        assert_eq!(c.regs[CX], 0);
        assert_eq!(io.out, vec![(0x3F8, 0x41)]);
        assert_eq!(c.regs[AX] & 0xFF, 0x42);
    }

    #[test]
    fn mul_div_shift() {
        // mov ax,300; mov bx,7; mul bx; div bx (ax=300); mov cl,2; shl ax,cl (1200); sar ax,1 (600); hlt
        let code = [
            0xB8, 0x2C, 0x01, 0xBB, 0x07, 0x00, 0xF7, 0xE3, 0xF7, 0xF3, 0xB1, 0x02, 0xD3, 0xE0,
            0xD1, 0xF8, 0xF4,
        ];
        let (c, _) = run(&code);
        assert_eq!(c.regs[AX], 600);
        assert_eq!(c.regs[DX], 0);
    }

    #[test]
    fn software_interrupt_and_iret() {
        // IVT[0x80] -> 0000:0x7C10 ; int 0x80; hlt ; handler at 0x10: mov bx,0x1234; iret
        let mut code = vec![0xCD, 0x80, 0xF4];
        code.resize(0x10, 0x90);
        code.extend_from_slice(&[0xBB, 0x34, 0x12, 0xCF]);
        let mem = Arc::new(GuestMemory::new(1).unwrap());
        mem.write(0x7C00, &code);
        mem.write(0x80 * 4, &[0x10, 0x7C, 0x00, 0x00]);
        let mut cpu = Interpreter::new(mem);
        cpu.set_boot_state(&BootState::real_mode(0, 0x7C00, 0x7C00, 0))
            .unwrap();
        assert_eq!(cpu.run(&mut TestIo::default()).unwrap(), CpuExit::Halted);
        assert_eq!(cpu.regs[BX], 0x1234);
        assert_eq!(cpu.regs[SP], 0x7C00);
    }

    #[test]
    fn undefined_opcode_raises_an_exception() {
        let mem = Arc::new(GuestMemory::new(1).unwrap());
        mem.write(0x7C00, &[0x0F, 0x0B]); // UD2
        mem.write(6 * 4, &[0x00, 0x05, 0x00, 0x00]);
        mem.write(0x500, &[0xF4]);
        let mut cpu = Interpreter::new(mem);
        cpu.set_boot_state(&BootState::real_mode(0, 0x7C00, 0x7000, 0))
            .unwrap();
        assert_eq!(cpu.run(&mut TestIo::default()).unwrap(), CpuExit::Halted);
        assert_eq!(cpu.mem16(0x6FFA), 0x7C00, "the address of the instruction");
    }
}
