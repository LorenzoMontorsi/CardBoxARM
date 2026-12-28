//! CardBox ARM manager.
//!
//! Each machine runs in its own `cardbox_arm` process, and its window is a
//! third one (`cardbox_arm-window`): a machine that crashes takes nothing
//! else down. The output of a machine feeds the console tab, and what is
//! typed there goes to its serial port.

mod form;

use anyhow::{Context, Result, bail};
use cardbox_arm::boot::BootConfig;
use cardbox_arm::machine::{self, NewBoot, NewMachine};
use cardbox_core::{NetAttachment, Resolution, VmConfig, VmManager, disk};
use slint::{
    ComponentHandle, ModelRc, SharedString, StandardListViewItem, Timer, TimerMode, VecModel,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

slint::include_modules!();

const CONSOLE_LIMIT: usize = 256 * 1024;
/// How long a machine may take to show its screen, and to stop when asked.
const PATIENCE: Duration = Duration::from_secs(15);

#[derive(Default)]
struct Console {
    text: String,
    dirty: bool,
}

impl Console {
    fn push(&mut self, s: &str) {
        self.text.push_str(s);
        if self.text.len() > CONSOLE_LIMIT {
            let mut cut = self.text.len() - CONSOLE_LIMIT;
            while !self.text.is_char_boundary(cut) {
                cut += 1;
            }
            self.text.drain(..cut);
        }
        self.dirty = true;
    }
}

struct RunningVm {
    child: Child,
    stdin: Option<ChildStdin>,
}

struct State {
    manager: VmManager,
    vms: Vec<VmConfig>,
    running: HashMap<String, RunningVm>,
    consoles: HashMap<String, Arc<Mutex<Console>>>,
    shown_console: Option<String>,
    draft: Option<form::Draft>,
    /// The ISO of the machine being created.
    new_iso: Option<PathBuf>,
    /// The machines and whether each runs, as last shown, and when the
    /// folder is next checked for changes made outside the manager.
    seen: Vec<(String, bool)>,
    next_check: Instant,
}

/// Another program of CardBox ARM, next to this one.
fn program(name: &str) -> Result<PathBuf> {
    let path = std::env::current_exe()?.with_file_name(name);
    if !path.is_file() {
        bail!("{} non trovato", path.display());
    }
    Ok(path)
}

fn human(bytes: u64) -> String {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    if mb >= 1024.0 {
        format!("{:.1} GB", mb / 1024.0)
    } else {
        format!("{mb:.1} MB")
    }
}

/// Opens the window of a running machine, as soon as it shows its screen.
fn open_window(m: &VmManager, name: &str) -> Result<()> {
    let window = program("cardbox_arm-window")?;
    let screen = m.vm_dir(name).join(cardbox_vmm::remote::VIEWER_FILE);
    let (home, name) = (m.home().to_path_buf(), name.to_string());
    std::thread::spawn(move || {
        let start = Instant::now();
        while !screen.is_file() {
            if start.elapsed() > PATIENCE {
                return; // The console tab says why.
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let mut cmd = Command::new(window);
        cmd.arg("--home").arg(home).arg(&name);
        match cmd.stdin(Stdio::null()).stdout(Stdio::null()).spawn() {
            Ok(mut child) => drop(child.wait()),
            Err(e) => log::warn!("cannot open the window of '{name}': {e}"),
        }
    });
    Ok(())
}

impl State {
    fn is_running(&self, name: &str) -> bool {
        self.running.contains_key(name) || self.manager.is_running(name)
    }

    fn console(&mut self, name: &str) -> Arc<Mutex<Console>> {
        self.consoles.entry(name.to_string()).or_default().clone()
    }

    fn describe_disk(&self, cfg: &VmConfig, n: usize) -> String {
        let path = self.manager.resolve_disk(cfg, &cfg.disks[n].path);
        let file = path.file_name().unwrap_or_default().to_string_lossy();
        match disk::open_disk(&path, true) {
            Ok(img) => format!(
                "{file} ({}, {} occupati)",
                human(img.sector_count() * disk::SECTOR_SIZE as u64),
                human(img.allocated_bytes())
            ),
            Err(e) => format!("{file} (non disponibile: {e})"),
        }
    }

    fn item(&self, cfg: &VmConfig) -> VmItem {
        let running = self.is_running(&cfg.name);
        let windows = cfg.os_type == machine::WINDOWS;
        let dir = self.manager.vm_dir(&cfg.name);
        let kind = if windows { "NVMe" } else { "virtio" };
        let mut disks: Vec<String> = (0..cfg.disks.len())
            .map(|n| format!("Disco {kind}: {}", self.describe_disk(cfg, n)))
            .collect();
        if let Some(iso) = &cfg.cdrom {
            let iso = iso.file_name().unwrap_or_default().to_string_lossy();
            disks.push(format!("CD/DVD: {iso}"));
        }
        if disks.is_empty() {
            disks.push("nessuno".into());
        }
        let card = if windows { "USB (RNDIS)" } else { "virtio" };
        let network = cfg
            .network
            .iter()
            .find(|n| n.enabled && n.attachment == NetAttachment::Nat)
            .map_or("nessuna".into(), |n| format!("{card}, NAT, {}", n.mac));
        let firmware = match BootConfig::load(&dir) {
            Ok(Some(b)) if !b.uefi => "kernel Linux diretto",
            Ok(_) if cfg.secure_boot => "UEFI, Secure Boot, TPM 2.0",
            Ok(_) => "UEFI",
            Err(_) => "configurazione illeggibile",
        };
        VmItem {
            name: cfg.name.as_str().into(),
            uuid: cfg.uuid.to_string().into(),
            os: cfg.os_type.as_str().into(),
            state: if running { "In esecuzione" } else { "Spenta" }.into(),
            running,
            cd: cfg.cdrom.is_some(),
            memory: cfg.memory_mb as i32,
            cpus: cfg.cpus as i32,
            firmware: firmware.into(),
            disks: disks.join("\n").into(),
            network: network.into(),
            screen: if windows {
                "schermo del firmware (ramfb)".to_string()
            } else {
                let r = cfg.display.resolution.unwrap_or(Resolution::DEFAULT);
                format!("virtio-gpu, {r}")
            }
            .into(),
            sound: match (cfg.audio, cfg.audio_input) {
                (false, _) => "nessuno",
                (true, false) => "Intel HD Audio",
                (true, true) => "Intel HD Audio, con microfono",
            }
            .into(),
            description: cfg.description.as_str().into(),
            folder: dir.display().to_string().into(),
            snapshots: cfg.snapshots.len() as i32,
        }
    }

    fn selected<'a>(&'a self, ui: &AppWindow) -> Option<&'a VmConfig> {
        usize::try_from(ui.get_selected())
            .ok()
            .and_then(|i| self.vms.get(i))
    }

    fn selected_index(&self, i: i32) -> Result<VmConfig> {
        usize::try_from(i)
            .ok()
            .and_then(|i| self.vms.get(i))
            .cloned()
            .context("nessuna macchina selezionata")
    }

    /// Machines created, deleted, started or stopped outside this manager
    /// show up within a couple of seconds.
    fn check_outside(&mut self, ui: &AppWindow) {
        let now = Instant::now();
        if now < self.next_check {
            return;
        }
        self.next_check = now + Duration::from_secs(2);
        let vms = machine::list(&self.manager).unwrap_or_default();
        if self.state_of(&vms) != self.seen {
            self.reload(ui, None);
        }
    }

    fn state_of(&self, vms: &[VmConfig]) -> Vec<(String, bool)> {
        vms.iter()
            .map(|c| (c.name.clone(), self.is_running(&c.name)))
            .collect()
    }

    /// Reloads the machine list, keeping the selection on the same name.
    fn reload(&mut self, ui: &AppWindow, select: Option<&str>) {
        let keep = select
            .map(str::to_string)
            .or_else(|| self.selected(ui).map(|c| c.name.clone()));
        match machine::list(&self.manager) {
            Ok(v) => self.vms = v,
            Err(e) => status(ui, &format!("Impossibile leggere le macchine: {e}"), true),
        }
        self.seen = self.state_of(&self.vms);
        let items: Vec<VmItem> = self.vms.iter().map(|c| self.item(c)).collect();
        ui.set_vms(ModelRc::new(VecModel::from(items)));
        let idx = keep
            .and_then(|n| self.vms.iter().position(|c| c.name == n))
            .map(|i| i as i32)
            .unwrap_or(if self.vms.is_empty() { -1 } else { 0 });
        let changed = idx != ui.get_selected();
        ui.set_selected(idx);
        if changed || select.is_some() {
            self.on_selected(ui);
        } else {
            self.fill_snapshots(ui);
            // A machine that started or stopped locks or unlocks its settings.
            let locked = self.selected(ui).is_some_and(|c| self.is_running(&c.name));
            ui.global::<Form>().set_locked(locked);
        }
    }

    fn fill_snapshots(&self, ui: &AppWindow) {
        let items: Vec<StandardListViewItem> = self
            .selected(ui)
            .map(|c| {
                c.snapshots
                    .iter()
                    .map(|s| StandardListViewItem::from(SharedString::from(s.name.as_str())))
                    .collect()
            })
            .unwrap_or_default();
        ui.set_snapshot_items(ModelRc::new(VecModel::from(items)));
    }

    /// Loads the settings and the console of the selected machine.
    fn on_selected(&mut self, ui: &AppWindow) {
        let Some(cfg) = self.selected(ui).cloned() else {
            self.shown_console = None;
            self.draft = None;
            ui.set_console_text("".into());
            return;
        };
        ui.global::<Form>().set_locked(self.is_running(&cfg.name));
        let draft = form::Draft::new(cfg.clone());
        draft.load(ui, &self.manager);
        self.draft = Some(draft);
        self.fill_snapshots(ui);
        let console = self.console(&cfg.name);
        let mut c = console.lock().unwrap();
        ui.set_console_text(c.text.as_str().into());
        c.dirty = false;
        ui.set_console_running(self.running.contains_key(&cfg.name));
        self.shown_console = Some(cfg.name);
    }

    fn start(&mut self, cfg: &VmConfig, from_cd: bool) -> Result<()> {
        if self.is_running(&cfg.name) {
            bail!("'{}' è già in esecuzione", cfg.name);
        }
        let mut cmd = Command::new(program("cardbox_arm")?);
        cmd.arg("--home").arg(self.manager.home());
        cmd.args(["start", &cfg.name]);
        if from_cd {
            cmd.arg("--from-cdrom");
        }
        // Left by a machine that was killed.
        let screen = self
            .manager
            .vm_dir(&cfg.name)
            .join(cardbox_vmm::remote::VIEWER_FILE);
        let _ = std::fs::remove_file(screen);
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("impossibile avviare la macchina")?;
        let console = self.console(&cfg.name);
        {
            let mut c = console.lock().unwrap();
            if !c.text.is_empty() {
                c.push("\n");
            }
        }
        let out = child
            .stdout
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>);
        let err = child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn Read + Send>);
        for stream in [out, err].into_iter().flatten() {
            let console = console.clone();
            std::thread::spawn(move || pump(stream, console));
        }
        let stdin = child.stdin.take();
        self.running
            .insert(cfg.name.clone(), RunningVm { child, stdin });
        open_window(&self.manager, &cfg.name)
    }

    /// Collects machines whose process ended. Returns status messages.
    fn reap(&mut self) -> Vec<String> {
        let mut done = Vec::new();
        for (name, vm) in &mut self.running {
            if let Ok(Some(st)) = vm.child.try_wait() {
                done.push((name.clone(), st));
            }
        }
        done.into_iter()
            .map(|(name, st)| {
                self.running.remove(&name);
                let msg = match st.code() {
                    Some(0) => format!("'{name}' si è spenta."),
                    Some(c) => format!("'{name}' si è spenta (codice {c})."),
                    None => format!("'{name}' è stata spenta."),
                };
                self.console(&name)
                    .lock()
                    .unwrap()
                    .push(&format!("\n[CardBox ARM] {msg}\n"));
                msg
            })
            .collect()
    }
}

fn pump(mut stream: Box<dyn Read + Send>, console: Arc<Mutex<Console>>) {
    let mut buf = [0u8; 4096];
    let mut pending: Vec<u8> = Vec::new();
    while let Ok(n) = stream.read(&mut buf) {
        if n == 0 {
            break;
        }
        pending.extend_from_slice(&buf[..n]);
        // Keep an incomplete UTF-8 sequence for the next read.
        let valid = match std::str::from_utf8(&pending) {
            Ok(_) => pending.len(),
            Err(e) if e.error_len().is_none() => e.valid_up_to(),
            Err(_) => pending.len(),
        };
        let text = String::from_utf8_lossy(&pending[..valid])
            .replace("\r\n", "\n")
            .replace('\r', "");
        console.lock().unwrap().push(&text);
        pending.drain(..valid);
    }
}

fn status(ui: &AppWindow, msg: &str, error: bool) {
    ui.set_status_text(msg.into());
    ui.set_status_error(error);
}

fn report(ui: &AppWindow, r: Result<String>) {
    match r {
        Ok(msg) => status(ui, &msg, false),
        Err(e) => status(ui, &format!("Errore: {e:#}"), true),
    }
}

fn choose_iso() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title("Scegli un'immagine ISO per ARM64")
        .add_filter("Immagini CD/DVD", &["iso"])
        .add_filter("Tutti i file", &["*"])
        .pick_file()
}

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    let manager =
        machine::machines(None).context("impossibile aprire la cartella delle macchine")?;
    let ui = AppWindow::new()?;
    ui.set_host_info("ARM64 su Apple Silicon".into());
    form::init(&ui);
    let state = Rc::new(RefCell::new(State {
        manager,
        vms: Vec::new(),
        running: HashMap::new(),
        consoles: HashMap::new(),
        shown_console: None,
        draft: None,
        new_iso: None,
        seen: Vec::new(),
        next_check: Instant::now(),
    }));
    state.borrow_mut().reload(&ui, None);
    let home = state.borrow().manager.home().display().to_string();
    status(&ui, &format!("Cartella macchine: {home}"), false);
    if let Err(e) = program("cardbox_arm").and(program("cardbox_arm-window")) {
        status(&ui, &format!("Attenzione: {e}"), true);
    }

    let weak = ui.as_weak();
    macro_rules! handler {
        ($on:expr, $setter:ident, |$st:ident, $ui:ident $(, $arg:ident : $ty:ty)*| $body:block) => {{
            let state = state.clone();
            let weak = weak.clone();
            $on.$setter(move |$($arg: $ty),*| {
                let Some($ui) = weak.upgrade() else { return };
                let mut guard = state.borrow_mut();
                let $st = &mut *guard;
                $body
            });
        }};
    }

    handler!(ui, on_vm_selected, |st, ui, _i: i32| {
        st.on_selected(&ui);
    });

    {
        // The dialog runs the event loop: nothing may stay borrowed.
        let (state, weak) = (state.clone(), weak.clone());
        ui.on_choose_iso(move || {
            let (Some(iso), Some(ui)) = (choose_iso(), weak.upgrade()) else {
                return;
            };
            let name = iso.file_name().unwrap_or_default().to_string_lossy();
            ui.set_new_iso(name.as_ref().into());
            state.borrow_mut().new_iso = Some(iso);
        });
    }

    handler!(
        ui,
        on_create_vm,
        |st, ui, name: SharedString, windows: bool, memory: i32, cpus: i32, disk_gb: i32| {
            let new = NewMachine {
                name: name.trim().into(),
                windows,
                memory_mb: memory.max(1) as u32,
                cpus: cpus.clamp(1, machine::MAX_CPUS as i32) as u8,
                disk_mb: (disk_gb > 0).then_some(disk_gb as u64 * 1024),
                iso: st.new_iso.clone(),
                boot: NewBoot::Uefi(None),
            };
            let r = machine::create(&st.manager, &new);
            if let Ok(vm) = &r {
                ui.set_show_new(false);
                ui.set_new_iso("".into());
                st.new_iso = None;
                st.reload(&ui, Some(&vm.name));
            }
            report(&ui, r.map(|vm| format!("'{}' creata.", vm.name)));
        }
    );

    handler!(ui, on_start_vm, |st, ui, i: i32, from_cd: bool| {
        let r = st.selected_index(i).and_then(|cfg| {
            st.start(&cfg, from_cd)?;
            Ok(cfg.name)
        });
        if let Ok(name) = &r {
            st.reload(&ui, Some(name));
        }
        report(&ui, r.map(|n| format!("'{n}' avviata.")));
    });

    // Like VirtualBox's "Power off": pulls the plug, whoever started it.
    handler!(ui, on_stop_vm, |st, ui, i: i32| {
        let r = st.selected_index(i).and_then(|cfg| {
            machine::request_stop(&st.manager, &cfg.name)?;
            Ok(format!("Spegnimento di '{}'...", cfg.name))
        });
        report(&ui, r);
    });

    handler!(ui, on_delete_vm, |st, ui, i: i32| {
        let r = st.selected_index(i).and_then(|cfg| {
            st.manager.delete(&cfg.name)?;
            st.consoles.remove(&cfg.name);
            Ok(format!("'{}' eliminata.", cfg.name))
        });
        ui.set_show_delete(false);
        st.reload(&ui, None);
        report(&ui, r);
    });

    handler!(ui, on_clone_vm, |st, ui, i: i32, name: SharedString| {
        let r = st.selected_index(i).and_then(|cfg| {
            let c = machine::clone(&st.manager, &cfg.name, name.trim())?;
            Ok(c.name)
        });
        if let Ok(n) = &r {
            ui.set_show_clone(false);
            st.reload(&ui, Some(n));
        }
        report(&ui, r.map(|n| format!("Clone '{n}' creato.")));
    });

    // ---- settings --------------------------------------------------------
    let form = ui.global::<Form>();
    {
        let (state, weak) = (state.clone(), weak.clone());
        form.on_choose_cd(move || {
            let (Some(iso), Some(ui)) = (choose_iso(), weak.upgrade()) else {
                return;
            };
            let st = &mut *state.borrow_mut();
            if let Some(d) = &mut st.draft {
                d.edit(&ui, &st.manager, |cfg, _| {
                    cfg.cdrom = Some(iso);
                    Ok(())
                });
            }
        });
    }
    macro_rules! edit {
        ($setter:ident, |$cfg:ident, $m:ident $(, $arg:ident : $ty:ty)*| $body:block) => {
            handler!(form, $setter, |st, ui $(, $arg: $ty)*| {
                if let Some(d) = &mut st.draft {
                    d.edit(&ui, &st.manager, |$cfg, $m| $body);
                }
            });
        };
    }
    edit!(on_eject_cd, |cfg, _m| {
        cfg.cdrom = None;
        Ok(())
    });
    edit!(on_remove_disk, |cfg, _m, i: i32| {
        cfg.disks.remove(i as usize);
        Ok(())
    });
    edit!(on_add_additions, |cfg, m| {
        machine::insert_additions(m, cfg)
    });
    edit!(on_remove_folder, |cfg, _m, i: i32| {
        cfg.shared_folders.remove(i as usize);
        Ok(())
    });
    edit!(on_folder_read_only, |cfg, _m, i: i32, on: bool| {
        cfg.shared_folders[i as usize].read_only = on;
        Ok(())
    });
    {
        let (state, weak) = (state.clone(), weak.clone());
        form.on_add_folder(move || {
            let folder = rfd::FileDialog::new()
                .set_title("Scegli la cartella da condividere")
                .pick_folder();
            let (Some(folder), Some(ui)) = (folder, weak.upgrade()) else {
                return;
            };
            let st = &mut *state.borrow_mut();
            if let Some(d) = &mut st.draft {
                d.edit(&ui, &st.manager, |cfg, _| {
                    machine::share(cfg, folder, false);
                    Ok(())
                });
            }
        });
    }
    edit!(on_new_mac, |cfg, _m| {
        cfg.regenerate_macs();
        Ok(())
    });
    handler!(form, on_add_disk, |st, ui, gb: i32| {
        if let Some(d) = &mut st.draft {
            d.add_disk(&ui, &st.manager, gb.max(1) as u64 * 1024);
        }
    });
    handler!(form, on_save, |st, ui| {
        let r = (|| {
            let d = st.draft.as_mut().context("nessuna macchina selezionata")?;
            if st.manager.is_running(d.name()) {
                bail!("spegni la macchina prima di modificarla");
            }
            d.save(&ui, &st.manager)
        })();
        if let Ok(name) = &r {
            st.reload(&ui, Some(name));
        }
        report(&ui, r.map(|n| format!("Impostazioni di '{n}' salvate.")));
    });
    handler!(form, on_revert, |st, ui| {
        st.on_selected(&ui);
        status(&ui, "Modifiche annullate.", false);
    });

    handler!(
        ui,
        on_take_snapshot,
        |st, ui, i: i32, name: SharedString| {
            let r = st.selected_index(i).and_then(|cfg| {
                let s = st.manager.take_snapshot(&cfg.name, name.trim(), "")?;
                Ok(format!("Snapshot '{}' creato.", s.name))
            });
            st.reload(&ui, None);
            // The disks are other files now.
            st.on_selected(&ui);
            report(&ui, r);
        }
    );

    handler!(ui, on_restore_snapshot, |st, ui, i: i32, snap: i32| {
        let r = st.selected_index(i).and_then(|cfg| {
            let s = cfg
                .snapshots
                .get(snap as usize)
                .context("snapshot non valido")?;
            st.manager.restore_snapshot(&cfg.name, &s.id.to_string())?;
            Ok(format!("Snapshot '{}' ripristinato.", s.name))
        });
        st.reload(&ui, None);
        st.on_selected(&ui);
        report(&ui, r);
    });

    handler!(ui, on_delete_snapshot, |st, ui, i: i32, snap: i32| {
        let r = st.selected_index(i).and_then(|cfg| {
            let s = cfg
                .snapshots
                .get(snap as usize)
                .context("snapshot non valido")?;
            st.manager.delete_snapshot(&cfg.name, &s.id.to_string())?;
            Ok(format!("Snapshot '{}' eliminato.", s.name))
        });
        st.reload(&ui, None);
        // The disks are other files now.
        st.on_selected(&ui);
        report(&ui, r);
    });

    handler!(ui, on_send_input, |st, ui, i: i32, text: SharedString| {
        let r = st.selected_index(i).and_then(|cfg| {
            let vm = st
                .running
                .get_mut(&cfg.name)
                .context("la macchina non è in esecuzione")?;
            let stdin = vm.stdin.as_mut().context("input non disponibile")?;
            stdin.write_all(text.as_bytes())?;
            stdin.flush()?;
            Ok(())
        });
        if let Err(e) = r {
            report(&ui, Err(e));
        }
    });

    // Brings the window of a machine to the front: the request is a file that
    // its window takes. If none does, there is no window: opens one.
    handler!(ui, on_show_vm, |st, ui, i: i32| {
        let Ok(cfg) = st.selected_index(i) else {
            return;
        };
        let request = st.manager.show_request_path(&cfg.name);
        if let Err(e) = std::fs::write(&request, b"") {
            status(&ui, &format!("Impossibile mostrare la finestra: {e}"), true);
            return;
        }
        let (weak, home) = (ui.as_weak(), st.manager.home().to_path_buf());
        Timer::single_shot(Duration::from_millis(800), move || {
            if std::fs::remove_file(&request).is_err() {
                return;
            }
            let opened = machine::machines(Some(home)).and_then(|m| open_window(&m, &cfg.name));
            if let (Err(e), Some(ui)) = (opened, weak.upgrade()) {
                status(
                    &ui,
                    &format!("Impossibile mostrare la finestra: {e:#}"),
                    true,
                );
            }
        });
    });

    handler!(ui, on_open_folder, |st, ui, i: i32| {
        let r = st.selected_index(i).and_then(|cfg| {
            let dir = st.manager.vm_dir(&cfg.name);
            Command::new("open").arg(&dir).spawn()?.wait()?;
            Ok(format!("Aperta {}", dir.display()))
        });
        report(&ui, r);
    });

    // Poll child processes and console buffers.
    let timer = Timer::default();
    {
        let state = state.clone();
        let weak = weak.clone();
        timer.start(TimerMode::Repeated, Duration::from_millis(120), move || {
            let Some(ui) = weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            let ended = st.reap();
            if let Some(name) = st.shown_console.clone() {
                let console = st.console(&name);
                let mut c = console.lock().unwrap();
                if c.dirty {
                    c.dirty = false;
                    ui.set_console_text(c.text.as_str().into());
                }
                ui.set_console_running(st.running.contains_key(&name));
            }
            if !ended.is_empty() {
                st.reload(&ui, None);
                if !ended.is_empty() && !ui.global::<Form>().get_dirty() {
                    st.on_selected(&ui);
                }
            }
            if let Some(msg) = ended.last() {
                status(&ui, msg, false);
            }
            if !ui.global::<Form>().get_dirty() {
                st.check_outside(&ui);
            }
        });
    }

    ui.run()?;

    // Closing the manager powers off the machines it started.
    let st = &mut *state.borrow_mut();
    for name in st.running.keys() {
        let _ = machine::request_stop(&st.manager, name);
    }
    let start = Instant::now();
    while !st.running.is_empty() && start.elapsed() < PATIENCE {
        st.reap();
        std::thread::sleep(Duration::from_millis(50));
    }
    for vm in st.running.values_mut() {
        let _ = vm.child.kill();
        let _ = vm.child.wait();
    }
    Ok(())
}
