//! Creating, copying and stopping machines.

use crate::boot::BootConfig;
use crate::pc;
use anyhow::{Context, Result, bail};
use cardbox_core::disk::{self, DiskFormat};
use cardbox_core::{DiskAttachment, Firmware, SharedFolder, VmConfig, VmManager};
use std::fs;
use std::path::{Path, PathBuf};

pub use cardbox_vmm::machine_arm::MAX_CPUS;

/// Asks the process that runs a machine to power it off at once.
pub const STOP_REQUEST: &str = ".arm-stop";
/// The same, to suspend it; if it cannot, it says why in the other file.
pub const SUSPEND_REQUEST: &str = ".arm-suspend";
pub const SUSPEND_ERROR: &str = ".arm-suspend-error";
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

fn is_ours(m: &VmManager, vm: &VmConfig) -> bool {
    pc::is_pc(vm) || BootConfig::is_in(&m.vm_dir(&vm.name))
}

/// A machine of either kind.
pub fn get(m: &VmManager, name: &str) -> Result<VmConfig> {
    let vm = m.get(name)?;
    if !is_ours(m, &vm) {
        bail!("'{}' is not a machine of CardBox ARM", vm.name);
    }
    Ok(vm)
}

/// The machines in the folder, of both kinds.
pub fn list(m: &VmManager) -> Result<Vec<VmConfig>> {
    let mut all = m.list()?;
    all.retain(|vm| is_ours(m, vm));
    Ok(all)
}

/// A full copy, with its own identity.
pub fn clone(m: &VmManager, name: &str, new_name: &str) -> Result<VmConfig> {
    let vm = get(m, name)?;
    if m.has_saved_state(&vm.name) {
        bail!(
            "'{}' is suspended: resume it and power it off first",
            vm.name
        );
    }
    let clone = m.clone_vm(&vm.name, new_name)?;
    if !pc::is_pc(&vm)
        && let Err(e) = BootConfig::copy(&m.vm_dir(&vm.name), &m.vm_dir(&clone.name))
    {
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

/// Has a running machine write its state and stop, to go on from there when
/// it starts again. Returns at once: it takes a few seconds, then the machine
/// is no longer running, or [`take_suspend_error`] tells why it still is.
pub fn request_suspend(m: &VmManager, vm: &VmConfig) -> Result<()> {
    if !crate::pc::is_pc(vm) {
        bail!("only the machines for x86 and x64 can be suspended");
    }
    if !m.is_running(&vm.name) {
        bail!("'{}' is not running", vm.name);
    }
    take_suspend_error(m, &vm.name);
    fs::write(m.vm_dir(&vm.name).join(SUSPEND_REQUEST), "")?;
    Ok(())
}

/// Why the last request to suspend the machine failed, once.
pub fn take_suspend_error(m: &VmManager, name: &str) -> Option<String> {
    let path = m.vm_dir(name).join(SUSPEND_ERROR);
    let error = fs::read_to_string(&path).ok()?;
    let _ = fs::remove_file(&path);
    Some(error)
}

/// A free name for a folder: its own, if it has one (a whole disk does not).
fn folder_name(path: &Path, others: &[SharedFolder]) -> String {
    let own = path
        .file_name()
        .map(|n| n.to_string_lossy().trim_matches(['.', ' ']).to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "Disco".into());
    let taken = |n: &String| {
        let n = n.to_lowercase();
        others.iter().any(|f| f.name.to_lowercase() == n)
    };
    let numbered = (2..).map(|i| format!("{own} {i}"));
    std::iter::once(own.clone())
        .chain(numbered)
        .find(|n| !taken(n))
        .unwrap_or(own)
}

/// Shares the folder `path`.
pub fn share(cfg: &mut VmConfig, path: PathBuf, read_only: bool) {
    cfg.shared_folders.push(SharedFolder {
        name: folder_name(&path, &cfg.shared_folders),
        path,
        read_only,
    });
}

/// Writes the CD of the Guest Additions, for PCs or for ARM, in the folder of
/// the machines. The CD is inside the program that calls this: only
/// `cardbox_arm` does, the others ask it.
pub fn additions(m: &VmManager, pc: bool) -> Result<PathBuf> {
    if pc {
        cardbox_additions::write_pc_image(m.home())
    } else {
        cardbox_additions::obtain_image(m.home())
    }
    .context("cannot write the CD")
}

/// Puts in the drive the CD of the Guest Additions for its kind of machine.
pub fn insert_additions(m: &VmManager, cfg: &mut VmConfig) -> Result<()> {
    cfg.cdrom = Some(additions(m, pc::is_pc(cfg))?);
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

    #[test]
    fn shared_folders_have_different_names() {
        let mut c = VmConfig::new("a");
        for path in ["/a/Foto", "/b/foto", "/"] {
            share(&mut c, path.into(), false);
        }
        let names: Vec<_> = c.shared_folders.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["Foto", "foto 2", "Disco"]);
        c.validate().unwrap();
    }
}
