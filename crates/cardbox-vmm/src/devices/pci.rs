//! PCI bus 0 with configuration mechanism #1 (ports 0xCF8/0xCFC), which the
//! root complex of the machine (`devices::arm::pcie`) drives. The interrupt
//! pin of a function goes to one of four lines.

use super::PortDevice;
use super::chipset::ChipsetHandle;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// ISA IRQs / GSIs of PIRQA-D (as SeaBIOS and OVMF assign them).
pub const PIRQ_IRQS: [u8; 4] = [10, 10, 11, 11];

/// PIRQ line of pin `pin` (0 = INTA) of device `dev` (1-31).
pub fn pirq_index(dev: u8, pin: u8) -> usize {
    (pin as usize + dev as usize + 3) & 3
}

/// GSI of pin `pin` of device `dev`.
pub fn pci_irq(dev: u8, pin: u8) -> u8 {
    PIRQ_IRQS[pirq_index(dev, pin)]
}

/// The interrupt pin of a PCI function, level-triggered.
pub struct PciIrq {
    gsi: u8,
    chipset: ChipsetHandle,
    asserted: bool,
}

impl PciIrq {
    /// Saves whether the pin is asserted.
    pub fn save(&self, w: &mut crate::state::StateWriter) {
        w.put(&self.asserted);
    }

    /// Restores the pin as saved; the chipset's line counts are restored
    /// with the chipset.
    pub fn load(&mut self, r: &mut crate::state::StateReader) -> crate::Result<()> {
        self.asserted = r.get()?;
        Ok(())
    }

    pub fn new(chipset: ChipsetHandle, dev: u8, pin: u8) -> Self {
        PciIrq {
            gsi: pci_irq(dev, pin),
            chipset,
            asserted: false,
        }
    }

    #[cfg(test)]
    pub fn asserted(&self) -> bool {
        self.asserted
    }

    pub fn set(&mut self, level: bool) {
        if level != self.asserted {
            log::trace!("PCI line {}: {level}", self.gsi);
            self.chipset.set_pci_irq(self.gsi, level);
            self.asserted = level;
        }
    }
}

pub const CONFIG_ADDRESS: u16 = 0xCF8;

/// Told where a memory BAR is decoded (None: not decoded).
pub type BarSink = Arc<dyn Fn(Option<u64>) + Send + Sync>;

#[derive(Clone)]
struct MemBar {
    off: usize,
    mask: u32,
    sink: BarSink,
    last: Option<u64>,
}

/// One PCI function: 256 bytes of configuration space and a mask of the
/// bits the guest may change.
#[derive(Clone)]
pub struct PciFunction {
    config: [u8; 256],
    wmask: [u8; 256],
    /// I/O BARs: (config offset, decoded base shared with the I/O bus).
    io_bars: Vec<(usize, Arc<AtomicU32>)>,
    mem_bars: Vec<MemBar>,
    /// 16-bit registers the device model reads: (config offset, copy).
    mirrors: Vec<(usize, Arc<AtomicU32>)>,
    /// Where the link to the next capability goes, and the capability.
    capabilities: (usize, usize),
}

impl PciFunction {
    pub fn new(vendor: u16, device: u16, revision: u8, class: u32, header_type: u8) -> Self {
        let mut f = PciFunction {
            config: [0; 256],
            wmask: [0; 256],
            io_bars: Vec::new(),
            mem_bars: Vec::new(),
            mirrors: Vec::new(),
            capabilities: (0x34, 0x40),
        };
        f.set16(0x00, vendor);
        f.set16(0x02, device);
        f.config[0x08] = revision;
        f.config[0x09] = class as u8; // programming interface
        f.config[0x0A] = (class >> 8) as u8; // subclass
        f.config[0x0B] = (class >> 16) as u8; // class
        f.config[0x0E] = header_type;
        f.set16(0x06, 0x0280); // status: medium DEVSEL, fast back-to-back
        // Command, cache line size, latency timer, interrupt line and the
        // device-specific area are writable.
        f.wmask[0x04] = 0x07; // I/O, memory, bus master
        f.wmask[0x05] = 0x01;
        f.wmask[0x0C] = 0xFF;
        f.wmask[0x0D] = 0xFF;
        f.wmask[0x3C] = 0xFF;
        f.wmask[0x40..].fill(0xFF);
        f
    }

    pub fn set8(&mut self, off: usize, v: u8) {
        self.config[off] = v;
    }

    pub fn set16(&mut self, off: usize, v: u16) {
        self.config[off..off + 2].copy_from_slice(&v.to_le_bytes());
    }

    /// Implements BAR `index` as an I/O range of `size` bytes (a power of
    /// two). `base` receives the decoded address (0 when not decoded) and
    /// is meant for [`IoBus::map_dynamic`](super::IoBus::map_dynamic).
    pub fn add_io_bar(&mut self, index: usize, size: u32, base: Arc<AtomicU32>) {
        let off = 0x10 + 4 * index;
        // All address bits above the size are writable, upper 16 included:
        // firmware sizes the BAR by writing all ones and expects them back.
        let mask = !(size - 1);
        self.config[off..off + 4].copy_from_slice(&1u32.to_le_bytes()); // I/O space
        self.wmask[off..off + 4].copy_from_slice(&(mask & !3).to_le_bytes());
        self.io_bars.push((off, base));
        self.update_bars();
    }

    /// Implements BAR `index` as 32-bit memory of `size` bytes (a power
    /// of two, at least 16). `sink` hears where it is decoded.
    pub fn add_mem_bar(&mut self, index: usize, size: u32, prefetchable: bool, sink: BarSink) {
        let off = 0x10 + 4 * index;
        let mask = !(size.max(16) - 1);
        let kind = if prefetchable { 0x8 } else { 0 }; // 32-bit, anywhere
        self.config[off..off + 4].copy_from_slice(&(kind as u32).to_le_bytes());
        self.wmask[off..off + 4].copy_from_slice(&mask.to_le_bytes());
        self.mem_bars.push(MemBar {
            off,
            mask,
            sink,
            last: None,
        });
        self.update_bars();
    }

    /// Adds a capability after those there are: its ID and what follows the
    /// link, read-only. Returns its offset.
    pub fn add_capability(&mut self, id: u8, data: &[u8]) -> usize {
        let (link, at) = self.capabilities;
        let end = (at + 2 + data.len()).next_multiple_of(4);
        self.capabilities = (at + 1, end);
        self.config[link] = at as u8;
        self.config[at] = id;
        self.config[at + 2..at + 2 + data.len()].copy_from_slice(data);
        self.wmask[at..end].fill(0);
        self.config[0x06] |= 0x10; // status: capability list
        at
    }

    /// Lets the guest change the bits `mask` of the byte at `off`.
    pub fn allow_writes(&mut self, off: usize, mask: u8) {
        self.wmask[off] = mask;
    }

    /// Keeps `copy` equal to the 16-bit register at `off`.
    pub fn mirror16(&mut self, off: usize, copy: Arc<AtomicU32>) {
        self.mirrors.push((off, copy));
        self.update_mirrors();
    }

    fn update_mirrors(&self) {
        for (off, copy) in &self.mirrors {
            copy.store(self.read(*off, 2), Ordering::Relaxed);
        }
    }

    fn update_bars(&mut self) {
        let io_enabled = self.config[0x04] & 1 != 0;
        for (off, base) in &self.io_bars {
            let v = self.read(*off, 4) & !3; // above 0xFFFF while being sized: never decoded
            base.store(if io_enabled { v } else { 0 }, Ordering::Relaxed);
        }
        let mem_enabled = self.config[0x04] & 2 != 0;
        for i in 0..self.mem_bars.len() {
            let bar = &self.mem_bars[i];
            let addr = self.read(bar.off, 4) & bar.mask;
            // All ones: being sized, not a real placement.
            let now = (mem_enabled && addr != 0 && addr != bar.mask).then_some(addr as u64);
            if now != bar.last {
                (bar.sink)(now);
                self.mem_bars[i].last = now;
            }
        }
    }

    pub fn get8(&self, off: usize) -> u8 {
        self.config[off]
    }

    fn read(&self, off: usize, size: usize) -> u32 {
        let mut v = 0u32;
        for i in 0..size {
            v |= (self.config[(off + i) & 0xFF] as u32) << (8 * i);
        }
        v
    }

    fn write(&mut self, off: usize, size: usize, value: u32) {
        for i in 0..size {
            let o = (off + i) & 0xFF;
            let m = self.wmask[o];
            let b = (value >> (8 * i)) as u8;
            self.config[o] = (self.config[o] & !m) | (b & m);
        }
        self.update_mirrors();
        if !self.io_bars.is_empty() || !self.mem_bars.is_empty() {
            self.update_bars();
        }
    }
}

pub struct PciBus {
    address: u32,
    functions: Vec<(u8, u8, PciFunction)>,
    reset_control: u8,
    reset: Arc<AtomicBool>,
}

impl PciBus {
    /// Adds a function at `dev.func`.
    pub fn add(&mut self, dev: u8, func: u8, f: PciFunction) {
        self.functions.push((dev, func, f));
    }

    /// `reset` is set when the guest resets the system through port 0xCF9.
    pub fn new(functions: Vec<(u8, u8, PciFunction)>, reset: Arc<AtomicBool>) -> Self {
        PciBus {
            address: 0,
            functions,
            reset_control: 0,
            reset,
        }
    }

    fn target(&mut self) -> Option<&mut PciFunction> {
        if self.address & 0x8000_0000 == 0 || (self.address >> 16) & 0xFF != 0 {
            return None;
        }
        let dev = ((self.address >> 11) & 0x1F) as u8;
        let func = ((self.address >> 8) & 7) as u8;
        self.functions
            .iter_mut()
            .find(|(d, f, _)| *d == dev && *f == func)
            .map(|(_, _, pf)| pf)
    }
}

impl PortDevice for PciBus {
    fn save(&mut self, w: &mut crate::state::StateWriter) {
        crate::save_fields!(w, self; address, reset_control);
        w.put(&(self.functions.len() as u32));
        for (dev, func, f) in &self.functions {
            w.put(&(*dev, *func));
            w.put(&f.config[..]);
        }
    }

    fn load(&mut self, r: &mut crate::state::StateReader) -> crate::Result<()> {
        crate::load_fields!(r, self; address, reset_control);
        let n: u32 = r.get()?;
        if n as usize != self.functions.len() {
            return Err(crate::VmmError::State(
                "the PCI devices differ from the saved state".into(),
            ));
        }
        for (dev, func, f) in &mut self.functions {
            if r.get::<(u8, u8)>()? != (*dev, *func) {
                return Err(crate::VmmError::State(
                    "the PCI devices differ from the saved state".into(),
                ));
            }
            r.fill(&mut f.config)?;
            // Decode the BARs where the guest had put them.
            f.update_bars();
            f.update_mirrors();
        }
        Ok(())
    }

    /// Mapped at 0xCF8 with 8 ports: offsets 0-3 are CONFIG_ADDRESS (and
    /// 0xCF9 reset control), offsets 4-7 CONFIG_DATA.
    fn read(&mut self, offset: u16, size: u8) -> u32 {
        match (offset, size) {
            (0, 4) => self.address,
            (1, 1) => self.reset_control as u32,
            (4..=7, _) => {
                let reg = (self.address & 0xFC) as usize + (offset as usize - 4);
                let size = size as usize;
                self.target()
                    .map(|f| f.read(reg, size))
                    .unwrap_or(super::size_mask(size as u8))
            }
            _ => super::size_mask(size),
        }
    }

    fn write(&mut self, offset: u16, size: u8, value: u32) {
        match (offset, size) {
            (0, 4) => self.address = value & 0x80FF_FFFC,
            (1, 1) => {
                // Bit 2 starts the reset selected by bit 1 (hard/soft).
                if value & 0x04 != 0 && self.reset_control & 0x04 == 0 {
                    self.reset.store(true, Ordering::SeqCst);
                }
                self.reset_control = value as u8 & 0x0A;
            }
            (4..=7, _) => {
                let reg = (self.address & 0xFC) as usize + (offset as usize - 4);
                log::trace!(
                    "PCI config {:#x}+{offset}/{size} <- {value:#x}",
                    self.address
                );
                if let Some(f) = self.target() {
                    f.write(reg, size as usize, value);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(bus: &mut PciBus, dev: u32, func: u32, reg: u32) -> u32 {
        bus.write(0, 4, 0x8000_0000 | dev << 11 | func << 8 | reg);
        bus.read(4, 4)
    }

    /// A host bridge and a device with two functions.
    fn functions(ports: Arc<AtomicU32>) -> Vec<(u8, u8, PciFunction)> {
        let host = PciFunction::new(0x8086, 0x1237, 0x02, 0x06_00_00, 0x00);
        let mut first = PciFunction::new(0x8086, 0x7000, 0x00, 0x06_01_00, 0x80);
        first.set8(0x62, 0x80);
        let mut second = PciFunction::new(0x8086, 0x7010, 0x00, 0x01_01_80, 0x00);
        second.add_io_bar(4, 16, ports);
        vec![(0, 0, host), (1, 0, first), (1, 1, second)]
    }

    #[test]
    fn enumerate_and_write_masks() {
        let reset = Arc::new(AtomicBool::new(false));
        let bm = Arc::new(AtomicU32::new(0));
        let mut bus = PciBus::new(functions(bm.clone()), reset.clone());
        // Linux's type 1 probe: the address latch reads back.
        bus.write(0, 4, 0x8000_0000);
        assert_eq!(bus.read(0, 4), 0x8000_0000);
        assert_eq!(cfg(&mut bus, 0, 0, 0), 0x1237_8086);
        assert_eq!(cfg(&mut bus, 1, 0, 0), 0x7000_8086);
        assert_eq!(
            cfg(&mut bus, 1, 0, 0x0C) >> 16 & 0xFF,
            0x80,
            "multifunction"
        );
        assert_eq!(cfg(&mut bus, 1, 1, 0x08) >> 8, 0x01_01_80, "IDE class");
        assert_eq!(cfg(&mut bus, 2, 0, 0), 0xFFFF_FFFF, "empty slot");
        // Vendor ID is read-only, command register writable; BAR4 sizes as
        // 16 I/O ports and is decoded once I/O is enabled.
        bus.write(0, 4, 0x8000_0000 | 1 << 11 | 1 << 8);
        bus.write(4, 2, 0xFFFF);
        assert_eq!(bus.read(4, 2), 0x8086);
        bus.write(0, 4, 0x8000_0000 | 1 << 11 | 1 << 8 | 0x04);
        bus.write(4, 2, 0x0005);
        assert_eq!(bus.read(4, 2), 0x0005);
        bus.write(0, 4, 0x8000_0000 | 1 << 11 | 1 << 8 | 0x20);
        bus.write(4, 4, 0xFFFF_FFFF);
        assert_eq!(bus.read(4, 4), 0xFFFF_FFF1);
        bus.write(4, 4, 0xC000);
        assert_eq!(bus.read(4, 4), 0xC001);
        assert_eq!(bm.load(Ordering::Relaxed), 0xC000, "I/O enabled above");
        // Byte access through the data port: register 0x62.
        bus.write(0, 4, 0x8000_0000 | 1 << 11 | 0x60);
        assert_eq!(bus.read(6, 1), 0x80);
        // Reset through 0xCF9.
        bus.write(1, 1, 0x02);
        assert!(!reset.load(Ordering::SeqCst));
        bus.write(1, 1, 0x06);
        assert!(reset.load(Ordering::SeqCst));
    }
}
