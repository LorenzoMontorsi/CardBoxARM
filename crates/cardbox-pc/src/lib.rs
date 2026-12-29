//! The PC of CardBox ARM: a machine whose x86 and x64 processors are
//! translated to ARM64 while they run.
//!
//! A [`Machine`] owns guest RAM, a bus with the emulated devices of a PC and
//! one or more virtual processors (`backend::interp`). SeaBIOS or UEFI
//! firmware starts from the reset vector and boots from disk or CD-ROM.

pub mod acpi;
pub mod backend;
pub mod cpu;
pub mod demo;
pub mod devices;
pub mod firmware;
pub mod machine;
pub mod memory;
pub mod net;
pub mod screen;
mod share;
pub mod smbios;
mod varstore;

// The same as in the machines for ARM.
pub use cardbox_vmm::{agent, audio, error, host, load_fields, save_fields, state};

pub use agent::AgentLink;
pub use backend::{Kicker, hardware_backend_status};
pub use cpu::{BootState, Registers};
pub use devices::virtio::{AgentHandle, GpuHandle};
pub use error::{Result, VmmError};
pub use machine::{
    AfterSave, CdDrive, Display, Machine, MachineOptions, PausedHook, Pointer, RunReport,
    SerialInput, StopHandle, StopReason,
};
pub use memory::GuestMemory;
