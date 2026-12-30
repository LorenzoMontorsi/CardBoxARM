//! The settings page: a copy of the definition of the selected machine that
//! the page edits and "Salva" writes back.

use crate::lang::tr;
use crate::{AppWindow, FolderItem, Form};
use anyhow::{Result, bail};
use cardbox_arm::machine;
use cardbox_core::config::DISK_SLOTS;
use cardbox_core::{ClipboardMode, NetAdapter, NetAttachment, Resolution, VmConfig, VmManager};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::path::PathBuf;

/// The first entry of the list is the default one.
const RESOLUTIONS: [(u16, u16); 10] = [
    (1280, 800),
    (1024, 768),
    (1280, 720),
    (1440, 900),
    (1600, 900),
    (1680, 1050),
    (1920, 1080),
    (1920, 1200),
    (2560, 1440),
    (3840, 2160),
];

/// In the order of the list.
const CLIPBOARD: [ClipboardMode; 4] = [
    ClipboardMode::Disabled,
    ClipboardMode::ToGuest,
    ClipboardMode::ToHost,
    ClipboardMode::Bidirectional,
];

pub fn init(ui: &AppWindow) {
    let f = ui.global::<Form>();
    if let Some(mb) = cardbox_vmm::host::memory_mb() {
        f.set_max_memory(mb as i32);
    }
    let cpus = cardbox_vmm::host::cpus() as i32;
    f.set_max_cpus(cpus.min(machine::MAX_CPUS as i32));
}

fn nat(cfg: &VmConfig) -> Option<&NetAdapter> {
    let nat = |n: &&NetAdapter| n.attachment == NetAttachment::Nat;
    cfg.network.iter().find(nat)
}

pub struct Draft {
    cfg: VmConfig,
    /// Disks made here and not saved yet: deleted with the draft, so that
    /// cancelling leaves no stray files.
    created: Vec<PathBuf>,
}

impl Drop for Draft {
    fn drop(&mut self) {
        for path in &self.created {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Draft {
    pub fn new(cfg: VmConfig) -> Self {
        Draft {
            cfg,
            created: Vec::new(),
        }
    }

    pub fn name(&self) -> &str {
        &self.cfg.name
    }

    /// Fills the page.
    pub fn load(&self, ui: &AppWindow, m: &VmManager) {
        let (f, c) = (ui.global::<Form>(), &self.cfg);
        f.set_description(c.description.as_str().into());
        f.set_memory(c.memory_mb as i32);
        f.set_cpus(c.cpus as i32);
        let current = c.display.resolution.unwrap_or(Resolution::DEFAULT);
        let mut all: Vec<SharedString> = RESOLUTIONS
            .iter()
            .map(|(w, h)| format!("{w}x{h}").into())
            .collect();
        let current: SharedString = current.to_string().into();
        let index = all.iter().position(|r| *r == current).unwrap_or_else(|| {
            all.push(current);
            all.len() - 1
        });
        f.set_resolutions(ModelRc::new(VecModel::from(all)));
        f.set_resolution(index as i32);
        f.set_has_resolution(c.os_type != machine::WINDOWS);
        f.set_network(nat(c).is_some_and(|n| n.enabled));
        f.set_audio(c.audio);
        f.set_microphone(c.audio_input);
        let mode = CLIPBOARD.iter().position(|m| *m == c.clipboard);
        f.set_clipboard(mode.unwrap_or(0) as i32);
        self.show_lists(ui, m);
        f.set_dirty(false);
    }

    /// What changes through buttons rather than fields.
    fn show_lists(&self, ui: &AppWindow, m: &VmManager) {
        let (f, c) = (ui.global::<Form>(), &self.cfg);
        let iso = c.cdrom.as_ref().and_then(|p| p.file_name());
        let iso = iso.unwrap_or_default().to_string_lossy();
        f.set_additions(iso.contains("Guest-Additions"));
        f.set_cdrom(iso.as_ref().into());
        let disks: Vec<SharedString> = c
            .disks
            .iter()
            .map(|d| m.resolve_disk(c, &d.path).display().to_string().into())
            .collect();
        f.set_disks(ModelRc::new(VecModel::from(disks)));
        f.set_room(c.disks.len() < DISK_SLOTS.len());
        let folders: Vec<FolderItem> = c
            .shared_folders
            .iter()
            .map(|f| FolderItem {
                name: f.name.as_str().into(),
                path: f.path.display().to_string().into(),
                read_only: f.read_only,
                missing: !f.path.is_dir(),
            })
            .collect();
        f.set_folders(ModelRc::new(VecModel::from(folders)));
        f.set_mac(nat(c).map_or("", |n| &n.mac).into());
    }

    pub fn edit(
        &mut self,
        ui: &AppWindow,
        m: &VmManager,
        change: impl FnOnce(&mut VmConfig, &VmManager) -> Result<()>,
    ) {
        match change(&mut self.cfg, m) {
            Ok(()) => {
                self.show_lists(ui, m);
                ui.global::<Form>().set_dirty(true);
            }
            Err(e) => crate::report(ui, Err(e)),
        }
    }

    pub fn add_disk(&mut self, ui: &AppWindow, m: &VmManager, mb: u64) {
        let mut made = None;
        self.edit(ui, m, |cfg, m| {
            made = Some(machine::add_disk(m, cfg, mb)?);
            Ok(())
        });
        self.created.extend(made);
    }

    /// Writes the definition; returns the name of the machine.
    pub fn save(&mut self, ui: &AppWindow, m: &VmManager) -> Result<String> {
        let f = ui.global::<Form>();
        let mut c = self.cfg.clone();
        c.description = f.get_description().trim().into();
        c.memory_mb = f.get_memory().max(1) as u32;
        c.cpus = f.get_cpus().clamp(1, machine::MAX_CPUS as i32) as u32;
        c.display.resolution = f
            .get_resolutions()
            .row_data(f.get_resolution().max(0) as usize)
            .and_then(|r| r.parse().ok());
        if let Some(r) = c.display.resolution {
            // The definition wants the memory of a PC's card for it.
            let needed = (r.width as u32 * r.height as u32 * 4).div_ceil(1 << 20);
            c.display.vram_mb = c.display.vram_mb.max(needed.next_power_of_two());
        }
        let on = f.get_network();
        match c
            .network
            .iter_mut()
            .find(|n| n.attachment == NetAttachment::Nat)
        {
            Some(n) => n.enabled = on,
            None if on => c.network.push(NetAdapter::new_nat()),
            None => {}
        }
        c.audio = f.get_audio();
        c.audio_input = f.get_microphone();
        c.clipboard = CLIPBOARD[f.get_clipboard().clamp(0, 3) as usize];
        if let Some(iso) = c.cdrom.as_ref().filter(|p| !p.is_file()) {
            bail!(tr!(
                "file ISO non trovato: {}",
                "ISO file not found: {}",
                iso.display()
            ));
        }
        // Snapshots replace the files of the disks: a form filled before one
        // must not bring the old ones back.
        let ids = |c: &VmConfig| c.snapshots.iter().map(|s| s.id).collect::<Vec<_>>();
        if ids(&m.get(&c.name)?) != ids(&c) {
            bail!(tr!(
                "gli snapshot sono cambiati: annulla le modifiche e rifalle",
                "the snapshots have changed: undo the changes and make them again"
            ));
        }
        let mut disks = c.disks.iter().map(|d| m.resolve_disk(&c, &d.path));
        if let Some(disk) = disks.find(|p| !p.exists()) {
            bail!(tr!(
                "disco non trovato: {}",
                "disk not found: {}",
                disk.display()
            ));
        }
        m.save(&c)?;
        // A disk made and disconnected before saving is of no use.
        let used: Vec<PathBuf> = c
            .disks
            .iter()
            .map(|d| m.resolve_disk(&c, &d.path))
            .collect();
        self.created.retain(|path| !used.contains(path));
        for path in self.created.drain(..) {
            let _ = std::fs::remove_file(path);
        }
        self.cfg = c;
        Ok(self.cfg.name.clone())
    }
}
