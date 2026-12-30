//! A local APIC in software. Hypervisor.framework on Intel emulates none,
//! and Windows 8 and later (whose only HAL is the APIC one) stop at boot
//! without it. Each processor has one; [`ApicBus`] carries the messages
//! between them and from the I/O APIC.

use crate::devices::ioapic::{ApicMessage, LocalApic};
use crate::state::{StateReader, StateWriter};
use crate::{Result, load_fields, save_fields};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

/// Default base of the APIC page (IA32_APIC_BASE).
pub const BASE: u64 = 0xFEE0_0000;
/// The timer counts at this rate before the divider (a 100 MHz bus).
const TIMER_HZ: u64 = 100_000_000;
const MASKED: u32 = 1 << 16;

const LVT_TIMER: usize = 0;
const LVT_THERMAL: usize = 1;
const LVT_PERF: usize = 2;
const LVT_LINT0: usize = 3;
const LVT_LINT1: usize = 4;
const LVT_ERROR: usize = 5;
const LVT_CMCI: usize = 6;

struct State {
    /// The APIC ID.
    id: u8,
    base_msr: u64,
    tpr: u32,
    svr: u32,
    ldr: u32,
    dfr: u32,
    irr: [u32; 8],
    isr: [u32; 8],
    tmr: [u32; 8],
    lvt: [u32; 7],
    esr: u32,
    icr: [u32; 2],
    divide: u32,
    initial: u32,
    /// When the current count started from `initial` (armed timer).
    start: Option<Instant>,
    nmi: bool,
}

impl State {
    fn reset(id: u8) -> Self {
        State {
            id,
            base_msr: BASE | 1 << 11 | ((id == 0) as u64) << 8,
            tpr: 0,
            svr: 0xFF,
            ldr: 0,
            dfr: 0xFFFF_FFFF,
            irr: [0; 8],
            isr: [0; 8],
            tmr: [0; 8],
            lvt: [MASKED; 7],
            esr: 0,
            icr: [0; 2],
            divide: 0,
            initial: 0,
            start: None,
            nmi: false,
        }
    }

    fn hw_enabled(&self) -> bool {
        self.base_msr & 1 << 11 != 0
    }

    fn sw_enabled(&self) -> bool {
        self.hw_enabled() && self.svr & 0x100 != 0
    }

    fn highest(bits: &[u32; 8]) -> Option<u8> {
        (0..8).rev().find_map(|i| {
            let w = bits[i];
            (w != 0).then(|| (i as u32 * 32 + 31 - w.leading_zeros()) as u8)
        })
    }

    fn set(bits: &mut [u32; 8], v: u8) {
        bits[v as usize / 32] |= 1 << (v % 32);
    }

    fn clear(bits: &mut [u32; 8], v: u8) {
        bits[v as usize / 32] &= !(1 << (v % 32));
    }

    fn test(bits: &[u32; 8], v: u8) -> bool {
        bits[v as usize / 32] & 1 << (v % 32) != 0
    }

    /// Processor priority: the task priority or the class in service.
    fn ppr(&self) -> u32 {
        let isr = Self::highest(&self.isr).map_or(0, |v| v as u32 & 0xF0);
        if self.tpr & 0xF0 >= isr {
            self.tpr & 0xFF
        } else {
            isr
        }
    }

    fn accept(&mut self, vector: u8, level: bool) {
        if vector < 16 {
            self.esr |= 1 << 6; // illegal vector received
            return;
        }
        Self::set(&mut self.irr, vector);
        if level {
            Self::set(&mut self.tmr, vector);
        } else {
            Self::clear(&mut self.tmr, vector);
        }
    }

    fn divisor(&self) -> u64 {
        let v = (self.divide & 3) | (self.divide >> 1 & 4);
        if v == 7 { 1 } else { 2 << v }
    }

    fn period(&self) -> Duration {
        // Up to 2^32 counts times 128 in nanoseconds: wider than u64.
        let ticks = self.initial as u128 * self.divisor() as u128;
        Duration::from_nanos((ticks * 1_000_000_000 / TIMER_HZ as u128).max(1) as u64)
    }

    /// Raises the timer interrupt when the count has run out.
    fn poll_timer(&mut self, now: Instant) {
        let Some(start) = self.start else { return };
        let period = self.period();
        if now < start + period {
            return;
        }
        let lvt = self.lvt[LVT_TIMER];
        if lvt & MASKED == 0 && self.sw_enabled() {
            self.accept(lvt as u8, false);
        }
        self.start = if lvt >> 17 & 3 == 1 {
            // Periodic: reload; drop a backlog the guest cannot take.
            let mut next = start + period;
            if now.saturating_duration_since(next) > period * 4 {
                next = now;
            }
            Some(next)
        } else {
            None
        };
    }

    fn deadline(&self) -> Option<Instant> {
        self.start.map(|s| s + self.period())
    }

    fn current_count(&self, now: Instant) -> u32 {
        let Some(start) = self.start else { return 0 };
        let ns = now.saturating_duration_since(start).as_nanos();
        let ticks = ns * TIMER_HZ as u128 / 1_000_000_000 / self.divisor() as u128;
        (self.initial as u128).saturating_sub(ticks) as u32
    }

    fn read(&self, off: u64, now: Instant) -> u32 {
        match off {
            0x20 => (self.id as u32) << 24,
            0x30 => 0x0005_0014, // version 0x14, 6 LVT entries
            0x80 => self.tpr,
            0x90 => 0, // arbitration priority
            0xA0 => self.ppr(),
            0xD0 => self.ldr,
            0xE0 => self.dfr,
            0xF0 => self.svr,
            0x100..=0x170 => self.isr[(off as usize - 0x100) / 16],
            0x180..=0x1F0 => self.tmr[(off as usize - 0x180) / 16],
            0x200..=0x270 => self.irr[(off as usize - 0x200) / 16],
            0x280 => self.esr,
            0x2F0 => self.lvt[LVT_CMCI],
            0x300 => self.icr[0],
            0x310 => self.icr[1],
            0x320 => self.lvt[LVT_TIMER],
            0x330 => self.lvt[LVT_THERMAL],
            0x340 => self.lvt[LVT_PERF],
            0x350 => self.lvt[LVT_LINT0],
            0x360 => self.lvt[LVT_LINT1],
            0x370 => self.lvt[LVT_ERROR],
            0x380 => self.initial,
            0x390 => self.current_count(now),
            0x3E0 => self.divide,
            _ => 0,
        }
    }

    /// Returns the vector of a level-triggered interrupt that took an
    /// EOI, which the I/O APIC must hear about.
    fn write(&mut self, off: u64, v: u32, now: Instant) -> Option<u8> {
        let lvt_mask = |s: &Self, v: u32| if s.sw_enabled() { v } else { v | MASKED };
        match off {
            0x80 => self.tpr = v & 0xFF,
            0xB0 => {
                let vector = Self::highest(&self.isr)?;
                Self::clear(&mut self.isr, vector);
                if Self::test(&self.tmr, vector) {
                    Self::clear(&mut self.tmr, vector);
                    return Some(vector);
                }
            }
            0xD0 => self.ldr = v & 0xFF00_0000,
            0xE0 => self.dfr = v | 0x0FFF_FFFF,
            0xF0 => {
                self.svr = v & 0x13FF;
                if v & 0x100 == 0 {
                    for l in &mut self.lvt {
                        *l |= MASKED;
                    }
                }
            }
            0x280 => self.esr = 0,
            0x2F0 => self.lvt[LVT_CMCI] = lvt_mask(self, v & 0x1_07FF),
            0x300 => self.icr[0] = v & !(1 << 12), // delivered at once
            0x310 => self.icr[1] = v & 0xFF00_0000,
            0x320 => self.lvt[LVT_TIMER] = lvt_mask(self, v & 0x7_00FF),
            0x330 => self.lvt[LVT_THERMAL] = lvt_mask(self, v & 0x1_07FF),
            0x340 => self.lvt[LVT_PERF] = lvt_mask(self, v & 0x1_07FF),
            0x350 => self.lvt[LVT_LINT0] = lvt_mask(self, v & 0x1_A7FF),
            0x360 => self.lvt[LVT_LINT1] = lvt_mask(self, v & 0x1_A7FF),
            0x370 => self.lvt[LVT_ERROR] = lvt_mask(self, v & 0x1_00FF),
            0x380 => {
                self.initial = v;
                self.start = (v != 0).then_some(now);
            }
            0x3E0 => {
                // Keep the elapsed count across a divider change.
                let left = self.current_count(now);
                self.divide = v & 0xB;
                if self.start.is_some() {
                    let done = self.initial.saturating_sub(left) as u128 * self.divisor() as u128;
                    self.start = now.checked_sub(Duration::from_nanos(
                        (done * 1_000_000_000 / TIMER_HZ as u128) as u64,
                    ));
                }
            }
            _ => {}
        }
        None
    }

    /// Whether a message for `destination` is for this processor.
    fn matches(&self, destination: u8, logical: bool) -> bool {
        if destination == 0xFF {
            return true;
        }
        if !logical {
            return destination == self.id;
        }
        let mine = (self.ldr >> 24) as u8;
        if self.dfr >> 28 == 0 {
            // Clusters of four.
            destination >> 4 == mine >> 4 && destination & mine & 0xF != 0
        } else {
            destination & mine != 0
        }
    }
}

/// The processors of a machine, for the messages between them.
#[derive(Default)]
pub struct ApicBus {
    cpus: OnceLock<Vec<Weak<Lapic>>>,
    /// When the clock of the processors stopped and when it went on: the
    /// same moments for all, or Linux finds that they disagree.
    pause: Mutex<(u64, Option<u64>)>,
}

impl ApicBus {
    pub fn connect(&self, cpus: &[Arc<Lapic>]) {
        let _ = self.cpus.set(cpus.iter().map(Arc::downgrade).collect());
    }

    /// A processor stops; the time in `clock` when the first of them did.
    pub fn stop_clock(&self, clock: fn() -> u64) -> u64 {
        let mut p = self.pause.lock().unwrap();
        if p.0 == 0 || p.1.is_some() {
            *p = (clock(), None);
        }
        p.0
    }

    /// A processor goes on; the time when the first of them did.
    pub fn start_clock(&self, clock: fn() -> u64) -> u64 {
        *self.pause.lock().unwrap().1.get_or_insert_with(clock)
    }

    fn all(&self) -> impl Iterator<Item = Arc<Lapic>> {
        self.cpus
            .get()
            .into_iter()
            .flatten()
            .filter_map(Weak::upgrade)
    }

    /// The command that processor `from` wrote in its ICR.
    fn command(&self, from: u8, icr: [u32; 2]) {
        let lo = icr[0];
        let mode = (lo >> 8 & 7) as u8;
        if mode == 5 && lo & 1 << 14 == 0 {
            return; // the end of an INIT, for processors of long ago
        }
        let msg = ApicMessage {
            vector: lo as u8,
            delivery_mode: mode,
            destination: (icr[1] >> 24) as u8,
            logical: lo & 1 << 11 != 0,
            level_triggered: false,
        };
        match lo >> 18 & 3 {
            0 => self.deliver(msg),
            1 => self
                .all()
                .filter(|c| c.id == from)
                .for_each(|c| c.accept(msg)),
            2 => self.all().for_each(|c| c.accept(msg)),
            _ => self
                .all()
                .filter(|c| c.id != from)
                .for_each(|c| c.accept(msg)),
        }
    }
}

impl LocalApic for ApicBus {
    fn deliver(&self, msg: ApicMessage) {
        let to = |c: &Arc<Lapic>| c.lock().matches(msg.destination, msg.logical);
        if msg.delivery_mode == 1 {
            // One of them: the least busy, or the first.
            let best = self.all().filter(to).min_by_key(|c| c.lock().ppr());
            if let Some(c) = best.or_else(|| self.all().next()) {
                c.accept(msg);
            }
        } else {
            self.all().filter(to).for_each(|c| c.accept(msg));
        }
    }
}

pub struct Lapic {
    id: u8,
    bus: Arc<ApicBus>,
    state: Mutex<State>,
    /// An INIT arrived; then a startup message: its vector and 0x100.
    init: AtomicBool,
    startup: AtomicU32,
    /// Signalled when an interrupt arrives, for a halted processor.
    wake: Condvar,
    kick: Arc<AtomicBool>,
    /// When the machine was paused.
    paused: Mutex<Option<Instant>>,
}

impl Lapic {
    pub fn new(id: u8, bus: Arc<ApicBus>, kick: Arc<AtomicBool>) -> Self {
        Lapic {
            id,
            bus,
            init: AtomicBool::new(false),
            startup: AtomicU32::new(0),
            state: Mutex::new(State::reset(id)),
            wake: Condvar::new(),
            kick,
            paused: Mutex::new(None),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn reset(&self) {
        *self.lock() = State::reset(self.id);
    }

    pub fn id(&self) -> u8 {
        self.id
    }

    /// The timer stops until [`resume`](Self::resume).
    pub fn pause(&self) {
        self.paused.lock().unwrap().get_or_insert_with(Instant::now);
    }

    pub fn resume(&self) {
        if let Some(t) = self.paused.lock().unwrap().take() {
            let mut s = self.lock();
            s.start = s.start.map(|start| start + t.elapsed());
        }
    }

    /// While paused; the timer relative to that moment.
    pub fn save(&self, w: &mut StateWriter) {
        let now = self.paused.lock().unwrap().unwrap_or_else(Instant::now);
        let s = self.lock();
        save_fields!(w, s; base_msr, tpr, svr, ldr, dfr, irr, isr, tmr, lvt, esr, icr, divide,
            initial, nmi);
        w.put(&s.start.map(|t| now.saturating_duration_since(t)));
        w.put(&self.init.load(Ordering::SeqCst));
        w.put(&self.startup.load(Ordering::SeqCst));
    }

    pub fn load(&self, r: &mut StateReader) -> Result<()> {
        let now = self.paused.lock().unwrap().unwrap_or_else(Instant::now);
        let mut s = self.lock();
        load_fields!(r, s; base_msr, tpr, svr, ldr, dfr, irr, isr, tmr, lvt, esr, icr, divide,
            initial, nmi);
        let ran: Option<Duration> = r.get()?;
        // At worst it runs out at once.
        s.start = ran.map(|d| now.checked_sub(d).unwrap_or(now));
        self.init.store(r.get()?, Ordering::SeqCst);
        self.startup.store(r.get()?, Ordering::SeqCst);
        Ok(())
    }

    /// What the I/O APIC sends its messages to.
    pub fn bus(&self) -> Arc<ApicBus> {
        self.bus.clone()
    }

    fn accept(&self, msg: ApicMessage) {
        match msg.delivery_mode {
            0 | 1 => self.lock().accept(msg.vector, msg.level_triggered),
            4 => self.lock().nmi = true,
            5 => {
                self.startup.store(0, Ordering::SeqCst);
                self.init.store(true, Ordering::SeqCst);
            }
            6 => self
                .startup
                .store(0x100 | msg.vector as u32, Ordering::SeqCst),
            _ => return, // ExtINT arrives through the PIC path
        }
        self.kick();
    }

    /// An INIT that arrived, taken.
    pub fn take_init(&self) -> bool {
        self.init.load(Ordering::Relaxed) && self.init.swap(false, Ordering::SeqCst)
    }

    /// The page to start from, for a processor that waits for it.
    pub fn take_startup(&self) -> Option<u8> {
        let v = self.startup.swap(0, Ordering::SeqCst);
        (v != 0).then_some(v as u8)
    }

    /// Sleeps until a message or `max`.
    pub fn wait_startup(&self, max: Duration) {
        let s = self.lock();
        if self.startup.load(Ordering::SeqCst) == 0 && !self.init.load(Ordering::SeqCst) {
            let _ = self.wake.wait_timeout(s, max);
        }
    }

    pub fn base_msr(&self) -> u64 {
        self.lock().base_msr
    }

    pub fn set_base_msr(&self, v: u64) {
        let mut s = self.lock();
        // Only the bootstrap flag, the global enable and the base.
        s.base_msr = v & (0xF_FFFF_F000 | 1 << 11) | ((self.id == 0) as u64) << 8;
    }

    /// The page of the APIC registers, while the APIC is enabled.
    pub fn page(&self) -> Option<u64> {
        let s = self.lock();
        s.hw_enabled().then_some(s.base_msr & 0xF_FFFF_F000)
    }

    /// The APIC is off (as at reset): only the PIC delivers.
    pub fn pic_only(&self) -> bool {
        !self.lock().sw_enabled()
    }

    /// Whether interrupts of the 8259 PIC reach the processor: with the
    /// APIC off (as at reset), or through LINT0 in ExtINT mode (the
    /// "virtual wire" of the firmware and of PIC-only systems).
    pub fn pic_passes(&self) -> bool {
        let s = self.lock();
        if !s.sw_enabled() {
            return true;
        }
        let l = s.lvt[LVT_LINT0];
        l & MASKED == 0 && l >> 8 & 7 == 7
    }

    pub fn mmio_read(&self, off: u64, data: &mut [u8]) {
        let v = self.lock().read(off & 0xFF0, Instant::now());
        let b = (v >> ((off & 3) * 8)).to_le_bytes();
        let n = data.len().min(4);
        data[..n].copy_from_slice(&b[..n]);
    }

    /// Returns the vector of a level-triggered EOI, as `State::write`.
    pub fn mmio_write(&self, off: u64, data: &[u8]) -> Option<u8> {
        let mut b = [0u8; 4];
        let n = data.len().min(4);
        b[..n].copy_from_slice(&data[..n]);
        let mut s = self.lock();
        let eoi = s.write(off & 0xFF0, u32::from_le_bytes(b), Instant::now());
        let icr = s.icr;
        drop(s);
        if off & 0xFF0 == 0x300 {
            self.bus.command(self.id, icr);
        }
        eoi
    }

    /// CR8 (64-bit mode) is the task priority's class.
    pub fn set_cr8(&self, v: u64) {
        self.lock().tpr = (v as u32 & 0xF) << 4;
    }

    pub fn cr8(&self) -> u64 {
        (self.lock().tpr >> 4) as u64
    }

    #[cfg(test)]
    pub fn set_nmi(&self) {
        self.lock().nmi = true;
    }

    /// A pending NMI, taken.
    pub fn take_nmi(&self) -> bool {
        std::mem::take(&mut self.lock().nmi)
    }

    /// The vector to deliver now, if any; `take` moves it in service.
    pub fn pending(&self, take: bool) -> Option<u8> {
        let mut s = self.lock();
        s.poll_timer(Instant::now());
        if !s.sw_enabled() {
            return None;
        }
        let v = State::highest(&s.irr)?;
        if v as u32 & 0xF0 <= s.ppr() & 0xF0 {
            return None;
        }
        if take {
            State::clear(&mut s.irr, v);
            State::set(&mut s.isr, v);
        }
        Some(v)
    }

    /// Blocks a halted processor until an interrupt is requested, the
    /// timer runs out, or `max` passes.
    pub fn wait(&self, max: Duration) {
        let s = self.lock();
        let now = Instant::now();
        let until = s.deadline().map_or(now + max, |d| d.min(now + max));
        let has = State::highest(&s.irr).is_some() || s.nmi;
        if has || until <= now {
            return;
        }
        let _ = self.wake.wait_timeout(s, until - now);
    }

    fn kick(&self) {
        // With the lock, so that who is about to wait does not miss it.
        drop(self.lock());
        self.wake.notify_all();
        self.kick.store(true, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priorities_eoi_and_timer() {
        let mut s = State::reset(0);
        let t0 = Instant::now();
        s.write(0xF0, 0x1FF, t0); // software enable
        s.accept(0x41, false);
        s.accept(0x93, true);
        assert_eq!(State::highest(&s.irr), Some(0x93));
        s.write(0x80, 0xA0, t0); // TPR above class 9
        assert!(0x93 & 0xF0 <= s.ppr() & 0xF0);
        s.write(0x80, 0, t0);
        State::clear(&mut s.irr, 0x93);
        State::set(&mut s.isr, 0x93);
        assert_eq!(s.ppr(), 0x90, "in service sets the priority");
        assert_eq!(s.write(0xB0, 0, t0), Some(0x93), "level EOI reported");
        assert_eq!(s.ppr(), 0);
        // One-shot timer, divide by 1: 1000 ticks = 10 us.
        s.write(0x3E0, 0xB, t0);
        s.write(0x320, 0x30, t0);
        s.write(0x380, 1000, t0);
        assert!(s.current_count(t0) == 1000);
        s.poll_timer(t0 + Duration::from_micros(20));
        assert!(State::test(&s.irr, 0x30));
        assert!(s.start.is_none(), "one-shot");
        // The longest count, divided by 128, does not overflow.
        s.write(0x3E0, 0xA, t0);
        s.write(0x380, u32::MAX, t0);
        assert!(s.period() > Duration::from_secs(5000));
        assert_eq!(s.current_count(t0), u32::MAX);
    }

    #[test]
    fn messages_between_processors() {
        let bus = Arc::new(ApicBus::default());
        let new = |id| Arc::new(Lapic::new(id, bus.clone(), Arc::default()));
        let cpus = [new(0), new(1), new(2)];
        bus.connect(&cpus);
        for c in &cpus {
            c.mmio_write(0xF0, &0x1FFu32.to_le_bytes());
            c.mmio_write(0xD0, &(1u32 << (24 + c.id())).to_le_bytes());
        }
        let send = |from: usize, to: u32, lo: u32| {
            cpus[from].mmio_write(0x310, &(to << 24).to_le_bytes());
            cpus[from].mmio_write(0x300, &lo.to_le_bytes());
        };
        let got = || [0, 1, 2].map(|i| cpus[i].pending(true));
        let done = || {
            for c in &cpus {
                c.mmio_write(0xB0, &[0; 4]);
            }
        };
        send(0, 0, 0x4_0055); // to itself
        assert_eq!(got(), [Some(0x55), None, None]);
        done();
        send(1, 2, 0x4056); // physical
        assert_eq!(got(), [None, None, Some(0x56)]);
        done();
        send(0, 0b110, 0x4857); // logical
        assert_eq!(got(), [None, Some(0x57), Some(0x57)]);
        done();
        send(2, 0, 0xC_4058); // all but itself
        assert_eq!(got(), [Some(0x58), Some(0x58), None]);
        done();
        // The way processors start.
        send(0, 1, 0xC500);
        send(0, 1, 0x4608);
        assert!(cpus[1].take_init() && !cpus[0].take_init() && !cpus[2].take_init());
        assert_eq!(cpus[1].take_startup(), Some(8));
        assert_eq!(cpus[1].take_startup(), None);
    }
}
