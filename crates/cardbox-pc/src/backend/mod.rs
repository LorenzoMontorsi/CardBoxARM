//! vCPU backends.

pub mod interp;
mod lapic;

use crate::cpu::{BootState, Registers};
pub use crate::devices::ioapic::{ApicMessage, ApicSink, LocalApic};
use crate::memory::GuestMemory;
use crate::{Result, VmmError};
use cardbox_core::Accel;
use std::sync::Arc;

/// Why a vCPU stopped running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CpuExit {
    /// HLT with nothing that could wake the CPU up.
    Halted,
    /// The I/O handler asked to stop (power off or guest exit).
    StopRequested,
    /// Triple fault / shutdown.
    Shutdown,
}

/// Callbacks from the vCPU into the monitor (devices and interrupts).
pub trait IoHandler {
    fn io_in(&mut self, port: u16, size: u8) -> u32;
    fn io_out(&mut self, port: u16, size: u8, value: u32);
    /// `rep ins`: `out.len() / size` reads of the same port.
    fn io_in_bulk(&mut self, port: u16, size: u8, out: &mut [u8]) {
        for c in out.chunks_mut(size as usize) {
            let v = self.io_in(port, size).to_le_bytes();
            let n = c.len();
            c.copy_from_slice(&v[..n]);
        }
    }
    /// `rep outs`: writes of consecutive elements of `data`.
    fn io_out_bulk(&mut self, port: u16, size: u8, data: &[u8]) {
        for c in data.chunks(size as usize) {
            let mut v = [0u8; 4];
            v[..c.len()].copy_from_slice(c);
            self.io_out(port, size, u32::from_le_bytes(v));
        }
    }
    /// Access to guest-physical addresses not backed by RAM/ROM.
    fn mmio_read(&mut self, addr: u64, data: &mut [u8]);
    fn mmio_write(&mut self, addr: u64, data: &[u8]);
    /// Polled after each exit; true ends [`Vcpu::run`] with `StopRequested`.
    fn should_stop(&self) -> bool;
    /// An external interrupt (PIC) is waiting to be delivered.
    fn interrupt_pending(&mut self) -> bool;
    /// INTA: returns the vector and marks the interrupt in service.
    fn acknowledge_interrupt(&mut self) -> Option<u8>;
    /// The CPU executed HLT with interrupts enabled: block until an
    /// interrupt is pending or a stop is requested.
    fn wait_for_interrupt(&mut self);
    /// The local APIC signalled EOI for a level-triggered vector.
    fn apic_eoi(&mut self, _vector: u8) {}
}

/// Interrupts a running vCPU from another thread so that it returns to the
/// monitor and checks [`IoHandler::should_stop`].
pub type Kicker = Arc<dyn Fn() + Send + Sync>;

pub trait Vcpu: Send {
    fn backend_name(&self) -> &'static str;
    fn set_boot_state(&mut self, state: &BootState) -> Result<()>;
    fn run(&mut self, io: &mut dyn IoHandler) -> Result<CpuExit>;
    fn registers(&mut self) -> Result<Registers>;
    fn kicker(&self) -> Kicker;
    /// Stops the time the guest sees (time stamp counter) until
    /// [`resume_clock`](Self::resume_clock). Called for every vCPU, none
    /// running, before saving or loading their state: writing the memory of
    /// the guest can take minutes.
    fn pause_clock(&mut self) {}
    /// Goes on from the time of the pause, or of the state loaded since.
    fn resume_clock(&mut self) {}
    /// The processor state for a saved machine (registers, local APIC,
    /// FPU). Only called while the vCPU is not running.
    fn save_state(&mut self) -> Result<Vec<u8>> {
        Err(VmmError::State(format!(
            "the {} backend cannot save the machine state",
            self.backend_name()
        )))
    }
    /// Restores what [`save_state`](Self::save_state) returned.
    fn load_state(&mut self, _data: &[u8]) -> Result<()> {
        Err(VmmError::State(format!(
            "the {} backend cannot restore a saved state",
            self.backend_name()
        )))
    }
    /// When the backend emulates the local APIC: where I/O APIC messages go.
    fn apic_sink(&self) -> Option<ApicSink> {
        None
    }
}

/// Creates the processors of a machine, up to 8. They are always emulated: the Mac cannot run x86 code in hardware.
pub fn create_vcpus(accel: Accel, mem: Arc<GuestMemory>, count: u32) -> Result<Vec<Box<dyn Vcpu>>> {
    if accel == Accel::Hw {
        return Err(VmmError::HwUnavailable(
            "Apple Silicon has no hardware acceleration for x86 systems".into(),
        ));
    }
    let cpus = interp::Interpreter::several(mem, count.clamp(1, 8) as u8);
    Ok(cpus
        .into_iter()
        .map(|c| Box::new(c) as Box<dyn Vcpu>)
        .collect())
}

/// Name of the hardware backend for this host and whether it can be used.
pub fn hardware_backend_status() -> (&'static str, std::result::Result<(), String>) {
    (
        "none",
        Err("not available for x86 systems on Apple Silicon".into()),
    )
}
