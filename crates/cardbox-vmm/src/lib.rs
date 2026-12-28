//! CardBox ARM: the virtual machine monitor for ARM64 guests on Apple Silicon.

#[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
compile_error!("CardBox ARM runs on Macs with Apple Silicon only");

pub mod agent;
pub mod audio;
pub mod backend;
pub mod devices;
pub mod error;
pub mod host;
pub mod machine_arm;
pub mod memory;
pub mod net;
pub mod remote;
pub mod share;
pub mod state;

pub use error::{Result, VmmError};
pub use memory::GuestMemory;
