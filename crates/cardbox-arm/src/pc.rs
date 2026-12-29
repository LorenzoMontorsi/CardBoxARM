//! Machines for the x86 and x64 systems of PCs, whose processors are
//! translated to ARM64: slower than the ARM machines.

use crate::machine::{add_disk, find_iso};
use anyhow::Result;
use cardbox_core::{Accel, BootDevice, Firmware, VmConfig, VmManager};
use std::path::PathBuf;

/// What a new machine is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum System {
    Linux,
    Windows7,
    Windows8,
    Windows10,
    Windows11,
    WindowsVista,
    ReactOs,
}

impl System {
    pub const ALL: [System; 7] = [
        System::Linux,
        System::Windows11,
        System::Windows10,
        System::Windows8,
        System::Windows7,
        System::WindowsVista,
        System::ReactOs,
    ];

    /// The kind of system in the definition of the machine: the end of the
    /// name tells these machines from those for ARM.
    pub fn os_type(self) -> &'static str {
        match self {
            System::Linux => "Linux (x86/x64)",
            System::Windows7 => "Windows 7 (x86/x64)",
            System::Windows8 => "Windows 8 (x86/x64)",
            System::Windows10 => "Windows 10 (x86/x64)",
            System::Windows11 => "Windows 11 (x64)",
            System::WindowsVista => "Windows Vista (x86/x64)",
            System::ReactOs => "ReactOS (x86)",
        }
    }
}

/// Whether the machine is one of these.
pub fn is_pc(vm: &VmConfig) -> bool {
    ["(x86/x64)", "(x64)", "(x86)"]
        .iter()
        .any(|kind| vm.os_type.ends_with(kind))
}

pub struct NewPc {
    pub name: String,
    pub system: System,
    pub memory_mb: u32,
    pub cpus: u8,
    /// The size of its empty disk.
    pub disk_mb: Option<u64>,
    pub iso: Option<PathBuf>,
}

pub fn create(m: &VmManager, new: &NewPc) -> Result<VmConfig> {
    let mut vm = VmConfig::new(&new.name);
    vm.os_type = new.system.os_type().into();
    vm.accel = Accel::Interp;
    // Only Windows 11 asks for them, and it is for 64 bits only: the BIOS
    // starts the systems of both kinds.
    let modern = new.system == System::Windows11;
    vm.firmware = if modern {
        Firmware::Uefi
    } else {
        Firmware::Bios
    };
    vm.secure_boot = modern;
    vm.tpm = modern;
    vm.memory_mb = new.memory_mb;
    vm.cpus = new.cpus as u32;
    vm.boot_order = order(false);
    vm.cdrom = new.iso.as_deref().map(find_iso).transpose()?;
    let mut vm = m.create(vm)?;
    if let Some(mb) = new.disk_mb
        && let Err(e) = add_disk(m, &mut vm, mb).and_then(|_| Ok(m.save(&vm)?))
    {
        // Nothing in it but what was just made.
        let _ = m.delete(&vm.name);
        return Err(e);
    }
    Ok(vm)
}

/// The CD comes after the disks, which have nothing to start before the
/// system is installed, or first if asked.
pub fn order(cd_first: bool) -> Vec<BootDevice> {
    if cd_first {
        vec![BootDevice::Cdrom, BootDevice::Disk]
    } else {
        vec![BootDevice::Disk, BootDevice::Cdrom]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine;

    fn new(name: &str, system: System) -> NewPc {
        NewPc {
            name: name.into(),
            system,
            memory_mb: 512,
            cpus: 2,
            disk_mb: Some(64),
            iso: None,
        }
    }

    #[test]
    fn machines_of_both_kinds_live_together() {
        let home = tempfile::tempdir().unwrap();
        let m = VmManager::new(home.path()).unwrap();
        for (i, system) in System::ALL.into_iter().enumerate() {
            let vm = create(&m, &new(&format!("pc{i}"), system)).unwrap();
            assert!(is_pc(&vm) && vm.disks.len() == 1);
            let windows11 = system == System::Windows11;
            assert_eq!(vm.firmware.is_uefi(), windows11);
            assert_eq!((vm.secure_boot, vm.tpm), (windows11, windows11));
            assert_eq!(vm.local_clock(), system != System::Linux);
        }
        // Neither kind.
        m.create(VmConfig::new("Other")).unwrap();
        assert_eq!(machine::list(&m).unwrap().len(), System::ALL.len());
        assert!(machine::get(&m, "Other").is_err());
        // Not an ARM machine, but it can be copied.
        assert!(machine::find(&m, "pc0").is_err());
        let copy = machine::clone(&m, "pc0", "Copy").unwrap();
        assert!(is_pc(&copy) && machine::get(&m, "Copy").is_ok());
    }

    #[test]
    fn the_names_of_the_arm_systems_are_not_theirs() {
        for os in [machine::LINUX, machine::WINDOWS] {
            let mut vm = VmConfig::new("a");
            vm.os_type = os.into();
            assert!(!is_pc(&vm));
        }
    }

    #[test]
    fn each_kind_has_its_guest_additions() {
        let home = tempfile::tempdir().unwrap();
        let m = VmManager::new(home.path()).unwrap();
        let mut pc = create(&m, &new("pc", System::Windows7)).unwrap();
        machine::insert_additions(&m, &mut pc).unwrap();
        let mut arm = VmConfig::new("arm");
        machine::insert_additions(&m, &mut arm).unwrap();
        assert_ne!(pc.cdrom, arm.cdrom);
    }
}
