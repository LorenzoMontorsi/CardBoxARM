//! Creating, copying and stopping machines.

use crate::boot::BootConfig;
use anyhow::{Context, Result, bail};
use cardbox_core::disk::{self, DiskFormat};
use cardbox_core::{DiskAttachment, Firmware, VmConfig, VmManager};
use std::fs;
use std::path::{Path, PathBuf};

pub use cardbox_vmm::machine_arm::MAX_CPUS;

/// Asks the process that runs a machine to power it off at once.
pub const STOP_REQUEST: &str = ".arm-stop";
/// The kind of system of the machines with devices that Windows knows.
pub const WINDOWS: &str = "Windows ARM64";
pub const LINUX: &str = "Linux ARM64";

/// The machines in `home`, or in `$CARDBOX_ARM_HOME`, or in
/// `~/CardBox ARM VMs`.
pub fn machines(home: Option<PathBuf>) -> Result<VmManager> {
    let home = match home.or_else(|| std::env::var_os("CARDBOX_ARM_HOME").map(Into::into)) {
        Some(home) => home,
        None => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?)
            .join("CardBox ARM VMs"),
    };
    Ok(VmManager::new(home)?)
}

/// What a new machine boots.
pub enum NewBoot {
    /// UEFI firmware: the included one, or the one in a folder.
    Uefi(Option<PathBuf>),
    Linux {
        kernel: PathBuf,
        initrd: Option<PathBuf>,
        cmdline: String,
    },
}

pub struct NewMachine {
    pub name: String,
    pub windows: bool,
    pub memory_mb: u32,
    pub cpus: u8,
    /// The size of its empty disk.
    pub disk_mb: Option<u64>,
    pub iso: Option<PathBuf>,
    pub boot: NewBoot,
}

pub fn create(m: &VmManager, new: &NewMachine) -> Result<VmConfig> {
    let mut vm = VmConfig::new(&new.name);
    vm.os_type = if new.windows { WINDOWS } else { LINUX }.into();
    vm.tpm = new.windows;
    vm.secure_boot = new.windows;
    vm.firmware = Firmware::Uefi;
    vm.memory_mb = new.memory_mb;
    vm.cpus = new.cpus as u32;
    vm.cdrom = new.iso.as_deref().map(find_iso).transpose()?;
    let mut vm = m.create(vm)?;
    let dir = m.vm_dir(&vm.name);
    let filled = (|| {
        let mut boot = BootConfig::default();
        match &new.boot {
            NewBoot::Uefi(from) => boot.install_uefi(&dir, from.as_deref(), new.windows)?,
            NewBoot::Linux {
                kernel,
                initrd,
                cmdline,
            } => {
                boot.cmdline = cmdline.clone();
                boot.install(&dir, kernel, initrd.as_deref())?;
            }
        }
        boot.save(&dir)?;
        if let Some(mb) = new.disk_mb {
            add_disk(m, &mut vm, mb)?;
            m.save(&vm)?;
        }
        anyhow::Ok(())
    })();
    if let Err(e) = filled {
        // Nothing in it but what was just made.
        let _ = m.delete(&vm.name);
        return Err(e);
    }
    Ok(vm)
}

/// Makes an empty disk in the folder of the machine and connects it, but does
/// not save the definition.
pub fn add_disk(m: &VmManager, vm: &mut VmConfig, mb: u64) -> Result<PathBuf> {
    let slot = cardbox_core::config::DISK_SLOTS
        .into_iter()
        .find(|s| vm.disks.iter().all(|d| d.slot != *s))
        .context("the machine has no room for another disk")?;
    let dir = m.vm_dir(&vm.name);
    let file = (0..)
        .map(|n| format!("disk{n}.cbd"))
        .find(|f| !dir.join(f).exists())
        .unwrap();
    let size = mb.checked_mul(1 << 20).context("the disk is too large")?;
    disk::create_disk(&dir.join(&file), size, DiskFormat::Cbd)?;
    vm.disks.push(DiskAttachment {
        slot,
        path: file.clone().into(),
    });
    vm.disks.sort_by_key(|d| d.slot);
    Ok(dir.join(file))
}

pub fn find_iso(path: &Path) -> Result<PathBuf> {
    fs::canonicalize(path).with_context(|| format!("cannot open {}", path.display()))
}

pub fn find(m: &VmManager, name: &str) -> Result<(VmConfig, BootConfig)> {
    let vm = m.get(name)?;
    let boot = BootConfig::load(&m.vm_dir(&vm.name))?
        .with_context(|| format!("'{}' is not an ARM machine", vm.name))?;
    Ok((vm, boot))
}

/// The ARM machines in the folder.
pub fn list(m: &VmManager) -> Result<Vec<VmConfig>> {
    let mut all = m.list()?;
    all.retain(|vm| BootConfig::is_in(&m.vm_dir(&vm.name)));
    Ok(all)
}

/// A full copy, with its own identity.
pub fn clone(m: &VmManager, name: &str, new_name: &str) -> Result<VmConfig> {
    let (vm, _) = find(m, name)?;
    let clone = m.clone_vm(&vm.name, new_name)?;
    if let Err(e) = BootConfig::copy(&m.vm_dir(&vm.name), &m.vm_dir(&clone.name)) {
        // Nothing in it but what was just copied.
        let _ = m.delete(&clone.name);
        return Err(e);
    }
    Ok(clone)
}

/// As pulling the plug: returns at once, the machine stops soon after.
pub fn request_stop(m: &VmManager, name: &str) -> Result<()> {
    if !m.is_running(name) {
        bail!("'{name}' is not running");
    }
    fs::write(m.vm_dir(name).join(STOP_REQUEST), "")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn linux(name: &str) -> NewMachine {
        NewMachine {
            name: name.into(),
            windows: false,
            memory_mb: 512,
            cpus: 2,
            disk_mb: Some(64),
            iso: None,
            boot: NewBoot::Uefi(None),
        }
    }

    #[test]
    fn machines_are_made_and_copied_whole() {
        let home = tempfile::tempdir().unwrap();
        let m = VmManager::new(home.path()).unwrap();
        let mut vm = create(&m, &linux("One")).unwrap();
        assert_eq!((vm.os_type.as_str(), vm.tpm), (LINUX, false));
        let second = add_disk(&m, &mut vm, 64).unwrap();
        assert!(second.ends_with("disk1.cbd"));
        assert_eq!(vm.disks.iter().map(|d| d.slot).collect::<Vec<_>>(), [0, 1]);
        m.save(&vm).unwrap();

        // Not an ARM machine.
        m.create(VmConfig::new("Other")).unwrap();
        assert_eq!(list(&m).unwrap().len(), 1);
        assert!(clone(&m, "Other", "Copy").is_err());

        let copy = clone(&m, "One", "Copy").unwrap();
        assert_ne!(copy.uuid, vm.uuid);
        let (_, boot) = find(&m, "Copy").unwrap();
        assert!(boot.load_images(&m.vm_dir("Copy"), vec![]).is_ok());
        assert_eq!(list(&m).unwrap().len(), 2);
        assert!(request_stop(&m, "One").is_err(), "off");
    }

    #[test]
    fn a_failure_leaves_nothing_behind() {
        let home = tempfile::tempdir().unwrap();
        let m = VmManager::new(home.path()).unwrap();
        let mut new = linux("One");
        new.boot = NewBoot::Uefi(Some(home.path().join("missing")));
        assert!(create(&m, &new).is_err());
        assert!(!m.vm_dir("One").exists());
    }

    #[test]
    fn windows_gets_what_it_asks_for() {
        let home = tempfile::tempdir().unwrap();
        let m = VmManager::new(home.path()).unwrap();
        let mut new = linux("Win");
        new.windows = true;
        let vm = create(&m, &new).unwrap();
        assert!(vm.tpm && vm.secure_boot && vm.local_clock());
    }
}
