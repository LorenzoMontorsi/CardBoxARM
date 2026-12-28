//! The interrupt pins of PCI functions, on an I/O APIC that only the devices
//! of this program see.

use super::ioapic::{ApicSink, IoApic};
use std::sync::{Arc, Mutex, MutexGuard};

#[derive(Default)]
pub struct Chipset {
    pub ioapic: Option<IoApic>,
    /// PCI pins asserted on each input (wired-OR).
    pci_lines: [u8; 24],
}

impl Chipset {
    /// A shareable, level-triggered pin asserted or released.
    pub fn set_pci_irq(&mut self, gsi: u8, asserted: bool) {
        let g = gsi as usize % self.pci_lines.len();
        if asserted {
            self.pci_lines[g] += 1;
        } else {
            self.pci_lines[g] = self.pci_lines[g].saturating_sub(1);
        }
        let any = self.pci_lines[g] > 0;
        if let Some(io) = &mut self.ioapic {
            io.set_line(g, any);
        }
    }
}

#[derive(Clone, Default)]
pub struct ChipsetHandle(Arc<Mutex<Chipset>>);

impl ChipsetHandle {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn lock(&self) -> MutexGuard<'_, Chipset> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Adds the I/O APIC; its messages go to `sink`.
    pub fn attach_ioapic(&self, sink: ApicSink) {
        self.lock().ioapic = Some(IoApic::new(sink));
    }

    pub fn set_pci_irq(&self, gsi: u8, asserted: bool) {
        self.lock().set_pci_irq(gsi, asserted);
    }
}
