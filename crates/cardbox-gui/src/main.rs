//! CardBox ARM manager.
//!
//! Each machine runs in its own `cardbox_arm` process, and its window is a
//! third one (`cardbox_arm-window`): a machine that crashes takes nothing
//! else down. The output of a machine feeds the console tab, and what is
//! typed there goes to its serial port.

mod form;
mod lang;
mod update;

use anyhow::{Context, Result, anyhow, bail};
use cardbox_arm::boot::BootConfig;
use cardbox_arm::machine::{self, NewBoot, NewMachine};
use cardbox_arm::pc::{self, NewPc, System};
use cardbox_core::{
    NetAdapter, NetAttachment, NicModel, Resolution, StorageController, VmConfig, VmManager, disk,
};
use lang::tr;
use slint::{
    ComponentHandle, ModelRc, SharedString, StandardListViewItem, Timer, TimerMode, VecModel,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, TryRecvError};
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

/// The machines: whether each runs, and whether it is suspended.
type Seen = Vec<(String, bool, bool)>;

struct State {
    manager: VmManager,
    vms: Vec<VmConfig>,
    running: HashMap<String, RunningVm>,
    consoles: HashMap<String, Arc<Mutex<Console>>>,
    shown_console: Option<String>,
    draft: Option<form::Draft>,
    /// The machine being cloned, and the name of the clone at the end: it
    /// may take minutes.
    copying: Option<(String, Receiver<Result<String>>)>,
    /// The ISO of the machine being created.
    new_iso: Option<PathBuf>,
    /// The machines and whether each runs, as last shown, and when the
    /// folder is next checked for changes made outside the manager.
    seen: Seen,
    next_check: Instant,
}

/// Another program of CardBox ARM, next to this one.
fn program(name: &str) -> Result<PathBuf> {
    #[cfg(not(test))]
    let path = std::env::current_exe()?.with_file_name(name);
    // A test is not next to them.
    #[cfg(test)]
    let path =
        PathBuf::from(std::env::var_os("CARDBOX_TEST_PROGRAMS").unwrap_or_default()).join(name);
    if !path.is_file() {
        bail!(tr!("{} non trovato", "{} not found", path.display()));
    }
    Ok(path)
}

/// The CD of the Guest Additions. It is inside `cardbox_arm`, which writes
/// it: with another copy in this program the app would be much larger.
fn additions(m: &VmManager, pc: bool) -> Result<PathBuf> {
    let mut cmd = Command::new(program("cardbox_arm")?);
    cmd.arg("--home").arg(m.home()).arg("additions");
    if pc {
        cmd.arg("--pc");
    }
    let out = cmd.stdin(Stdio::null()).output()?;
    if !out.status.success() {
        bail!("{}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(String::from_utf8(out.stdout)?.trim_end().into())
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
    /// Some machine is on, started here or elsewhere.
    fn any_running(&self) -> bool {
        self.vms.iter().any(|v| self.is_running(&v.name))
    }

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
            Ok(img) => tr!(
                "{file} ({}, {} occupati)",
                "{file} ({}, {} used)",
                human(img.sector_count() * disk::SECTOR_SIZE as u64),
                human(img.allocated_bytes())
            ),
            Err(e) => tr!(
                "{file} (non disponibile: {e})",
                "{file} (not available: {e})"
            ),
        }
    }

    fn item(&self, cfg: &VmConfig) -> VmItem {
        let running = self.is_running(&cfg.name);
        let suspended = self.manager.has_saved_state(&cfg.name);
        let windows = cfg.os_type == machine::WINDOWS;
        let pc = pc::is_pc(cfg);
        let dir = self.manager.vm_dir(&cfg.name);
        let kind = match cfg.storage {
            _ if windows => "NVMe",
            StorageController::Ide if pc => "IDE",
            StorageController::Sata if pc => "SATA",
            _ => "virtio",
        };
        let mut disks: Vec<String> = (0..cfg.disks.len())
            .map(|n| {
                let disk = self.describe_disk(cfg, n);
                tr!("Disco {kind}: {disk}", "{kind} disk: {disk}")
            })
            .collect();
        if let Some(iso) = &cfg.cdrom {
            let iso = iso.file_name().unwrap_or_default().to_string_lossy();
            disks.push(format!("CD/DVD: {iso}"));
        }
        if disks.is_empty() {
            disks.push(tr!("nessuno", "none"));
        }
        let card = |n: &NetAdapter| match n.model {
            _ if windows => "USB (RNDIS)",
            NicModel::Virtio => "virtio",
            _ if pc => "Intel PRO/1000",
            _ => "virtio",
        };
        let network = cfg
            .network
            .iter()
            .find(|n| n.enabled && n.attachment == NetAttachment::Nat)
            .map_or_else(
                || tr!("nessuna", "none"),
                |n| format!("{}, NAT, {}", card(n), n.mac),
            );
        let firmware = match BootConfig::load(&dir) {
            _ if pc && !cfg.firmware.is_uefi() => "BIOS".into(),
            Ok(Some(b)) if !b.uefi => tr!("kernel Linux diretto", "Linux kernel, directly"),
            Ok(_) if cfg.secure_boot => "UEFI, Secure Boot, TPM 2.0".into(),
            Ok(_) => "UEFI".into(),
            Err(_) => tr!("configurazione illeggibile", "unreadable settings"),
        };
        VmItem {
            name: cfg.name.as_str().into(),
            uuid: cfg.uuid.to_string().into(),
            os: cfg.os_type.as_str().into(),
            pc,
            state: if running {
                tr!("In esecuzione", "Running")
            } else if suspended {
                tr!("Sospesa", "Suspended")
            } else {
                tr!("Spenta", "Off")
            }
            .into(),
            running,
            suspended,
            cd: cfg.cdrom.is_some(),
            memory: cfg.memory_mb as i32,
            cpus: cfg.cpus as i32,
            firmware: firmware.into(),
            disks: disks.join("\n").into(),
            network: network.into(),
            screen: if windows {
                tr!(
                    "schermo del firmware (ramfb)",
                    "screen of the firmware (ramfb)"
                )
            } else {
                let r = cfg.display.resolution.unwrap_or(Resolution::DEFAULT);
                format!("virtio-gpu, {r}")
            }
            .into(),
            sound: match (cfg.audio, cfg.audio_input) {
                (false, _) => tr!("nessuno", "none"),
                (true, false) => "Intel HD Audio".into(),
                (true, true) => tr!(
                    "Intel HD Audio, con microfono",
                    "Intel HD Audio, with microphone"
                ),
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
            .with_context(|| tr!("nessuna macchina selezionata", "no machine selected"))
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

    fn state_of(&self, vms: &[VmConfig]) -> Seen {
        vms.iter()
            .map(|c| {
                let suspended = self.manager.has_saved_state(&c.name);
                (c.name.clone(), self.is_running(&c.name), suspended)
            })
            .collect()
    }

    /// Reloads the machine list, keeping the selection on the same name.
    fn reload(&mut self, ui: &AppWindow, select: Option<&str>) {
        let keep = select
            .map(str::to_string)
            .or_else(|| self.selected(ui).map(|c| c.name.clone()));
        match machine::list(&self.manager) {
            Ok(v) => self.vms = v,
            Err(e) => status(
                ui,
                &tr!(
                    "Impossibile leggere le macchine: {e}",
                    "Cannot read the machines: {e}"
                ),
                true,
            ),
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
            if let Some(c) = self.selected(ui) {
                self.lock_form(ui, &c.name);
            }
        }
    }

    fn lock_form(&self, ui: &AppWindow, name: &str) {
        let form = ui.global::<Form>();
        let running = self.is_running(name);
        let suspended = !running && self.manager.has_saved_state(name);
        form.set_locked(running || suspended);
        form.set_suspended(suspended);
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
        self.lock_form(ui, &cfg.name);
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

    /// The disks that are being copied must not change.
    fn check_not_copied(&self, name: &str) -> Result<()> {
        if self.copying.as_ref().is_some_and(|(n, _)| n == name) {
            bail!(tr!(
                "aspetta la fine della copia di '{name}'",
                "wait for the copy of '{name}' to end"
            ));
        }
        Ok(())
    }

    fn start(&mut self, cfg: &VmConfig, from_cd: bool) -> Result<()> {
        self.check_not_copied(&cfg.name)?;
        if self.is_running(&cfg.name) {
            bail!(tr!(
                "'{}' è già in esecuzione",
                "'{}' is already running",
                cfg.name
            ));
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
            .with_context(|| {
                tr!(
                    "impossibile avviare la macchina",
                    "cannot start the machine"
                )
            })?;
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
                    Some(0) if self.manager.has_saved_state(&name) => {
                        tr!("'{name}' è sospesa.", "'{name}' is suspended.")
                    }
                    Some(0) => tr!("'{name}' si è spenta.", "'{name}' powered off."),
                    Some(c) => tr!(
                        "'{name}' si è spenta (codice {c}).",
                        "'{name}' powered off (code {c})."
                    ),
                    None => tr!("'{name}' è stata spenta.", "'{name}' was powered off."),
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
        Err(e) => status(ui, &tr!("Errore: {e:#}", "Error: {e:#}"), true),
    }
}

/// The texts that do not change by themselves with the language.
fn show_language(ui: &AppWindow) {
    ui.set_italian(lang::is_italian());
    let info = tr!(
        "ARM64, x86 e x64 su Apple Silicon",
        "ARM64, x86 and x64 on Apple Silicon"
    );
    ui.set_host_info(info.into());
}

#[cfg(test)]
fn choose_iso() -> Option<PathBuf> {
    tests::CHOSEN_ISO.with_borrow(Clone::clone)
}

#[cfg(not(test))]
fn choose_iso() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title(tr!("Scegli un'immagine ISO", "Choose an ISO image"))
        .add_filter(tr!("Immagini CD/DVD", "CD/DVD images"), &["iso"])
        .add_filter(tr!("Tutti i file", "All files"), &["*"])
        .pick_file()
}

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    let manager = machine::machines(None).context("cannot open the folder of the machines")?;
    lang::load(manager.home());
    let ui = AppWindow::new()?;
    lang::apply();
    let (state, _timer) = connect(&ui, manager);
    {
        let (home, state) = (state.borrow().manager.home().to_path_buf(), state.clone());
        update::init(&ui, home, move || state.borrow().any_running());
    }
    ui.run()?;
    power_off_all(&mut state.borrow_mut());
    Ok(())
}

/// Fills the window and gives its buttons something to do, while the timer
/// lives.
fn connect(ui: &AppWindow, manager: VmManager) -> (Rc<RefCell<State>>, Timer) {
    show_language(ui);
    form::init(ui);
    let state = Rc::new(RefCell::new(State {
        manager,
        vms: Vec::new(),
        running: HashMap::new(),
        consoles: HashMap::new(),
        shown_console: None,
        draft: None,
        copying: None,
        new_iso: None,
        seen: Vec::new(),
        next_check: Instant::now(),
    }));
    state.borrow_mut().reload(ui, None);
    let home = state.borrow().manager.home().display().to_string();
    status(
        &ui,
        &tr!(
            "Cartella macchine: {home}",
            "Folder of the machines: {home}"
        ),
        false,
    );
    if let Err(e) = program("cardbox_arm").and(program("cardbox_arm-window")) {
        status(ui, &tr!("Attenzione: {e}", "Warning: {e}"), true);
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
        |st,
         ui,
         name: SharedString,
         pc: bool,
         system: i32,
         memory: i32,
         cpus: i32,
         disk_gb: i32| {
            let name = name.trim().to_string();
            let memory_mb = memory.max(1) as u32;
            let cpus = cpus.clamp(1, machine::MAX_CPUS as i32) as u8;
            let disk_mb = (disk_gb > 0).then_some(disk_gb as u64 * 1024);
            let iso = st.new_iso.clone();
            let r = if pc {
                let last = System::ALL.len() - 1;
                pc::create(
                    &st.manager,
                    &NewPc {
                        name,
                        system: System::ALL[(system.max(0) as usize).min(last)],
                        memory_mb,
                        cpus,
                        disk_mb,
                        iso,
                    },
                )
            } else {
                machine::create(
                    &st.manager,
                    &NewMachine {
                        name,
                        windows: system == 1,
                        memory_mb,
                        cpus,
                        disk_mb,
                        iso,
                        boot: NewBoot::Uefi(None),
                    },
                )
            };
            if let Ok(vm) = &r {
                ui.set_show_new(false);
                ui.set_new_iso("".into());
                st.new_iso = None;
                st.reload(&ui, Some(&vm.name));
            }
            report(
                &ui,
                r.map(|vm| tr!("'{}' creata.", "'{}' created.", vm.name)),
            );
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
        report(&ui, r.map(|n| tr!("'{n}' avviata.", "'{n}' started.")));
    });

    // Like VirtualBox's "Power off": pulls the plug, whoever started it.
    handler!(ui, on_stop_vm, |st, ui, i: i32| {
        let r = st.selected_index(i).and_then(|cfg| {
            machine::request_stop(&st.manager, &cfg.name)?;
            Ok(tr!(
                "Spegnimento di '{}'...",
                "Powering off '{}'...",
                cfg.name
            ))
        });
        report(&ui, r);
    });

    handler!(ui, on_suspend_vm, |st, ui, i: i32| {
        let r = st.selected_index(i).and_then(|cfg| {
            machine::request_suspend(&st.manager, &cfg)?;
            Ok(tr!(
                "Sospensione di '{}'...",
                "Suspending '{}'...",
                cfg.name
            ))
        });
        report(&ui, r);
    });

    handler!(ui, on_discard_state, |st, ui, i: i32| {
        let r = st.selected_index(i).and_then(|cfg| {
            st.manager.discard_saved_state(&cfg.name)?;
            Ok(tr!(
                "Stato di '{}' eliminato.",
                "State of '{}' discarded.",
                cfg.name
            ))
        });
        ui.set_show_discard(false);
        st.reload(&ui, None);
        report(&ui, r);
    });

    handler!(ui, on_delete_vm, |st, ui, i: i32| {
        let r = st.selected_index(i).and_then(|cfg| {
            st.check_not_copied(&cfg.name)?;
            st.manager.delete(&cfg.name)?;
            st.consoles.remove(&cfg.name);
            Ok(tr!("'{}' eliminata.", "'{}' deleted.", cfg.name))
        });
        ui.set_show_delete(false);
        st.reload(&ui, None);
        report(&ui, r);
    });

    handler!(ui, on_clone_vm, |st, ui, i: i32, name: SharedString| {
        let r = st.selected_index(i).and_then(|cfg| {
            if st.copying.is_some() {
                bail!(tr!(
                    "aspetta la fine dell'altra copia",
                    "wait for the other copy to end"
                ));
            }
            let m = machine::machines(Some(st.manager.home().to_path_buf()))?;
            let (from, to) = (cfg.name.clone(), name.trim().to_string());
            let (done, result) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = done.send(machine::clone(&m, &from, &to).map(|c| c.name));
            });
            let text = tr!("Copia di '{}' in corso...", "Copying '{}'...", cfg.name);
            st.copying = Some((cfg.name, result));
            Ok(text)
        });
        if r.is_ok() {
            ui.set_show_clone(false);
        }
        report(&ui, r);
    });

    handler!(ui, on_choose_language, |st, ui, italian: bool| {
        let r = lang::choose(st.manager.home(), italian);
        show_language(&ui);
        st.reload(&ui, None);
        report(
            &ui,
            r.map(|()| tr!("Lingua: italiano.", "Language: English."))
                .map_err(Into::into),
        );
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
        cfg.cdrom = Some(additions(m, pc::is_pc(cfg))?);
        Ok(())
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
                .set_title(tr!(
                    "Scegli la cartella da condividere",
                    "Choose the folder to share"
                ))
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
            let d = st
                .draft
                .as_mut()
                .with_context(|| tr!("nessuna macchina selezionata", "no machine selected"))?;
            if st.manager.is_running(d.name()) {
                bail!(tr!(
                    "spegni la macchina prima di modificarla",
                    "power the machine off before changing it"
                ));
            }
            d.save(&ui, &st.manager)
        })();
        if let Ok(name) = &r {
            st.reload(&ui, Some(name));
        }
        report(
            &ui,
            r.map(|n| tr!("Impostazioni di '{n}' salvate.", "Settings of '{n}' saved.")),
        );
    });
    handler!(form, on_revert, |st, ui| {
        st.on_selected(&ui);
        status(&ui, &tr!("Modifiche annullate.", "Changes undone."), false);
    });

    handler!(
        ui,
        on_take_snapshot,
        |st, ui, i: i32, name: SharedString| {
            let r = st.selected_index(i).and_then(|cfg| {
                st.check_not_copied(&cfg.name)?;
                let s = st.manager.take_snapshot(&cfg.name, name.trim(), "")?;
                Ok(tr!("Snapshot '{}' creato.", "Snapshot '{}' taken.", s.name))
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
                .with_context(|| tr!("snapshot non valido", "invalid snapshot"))?;
            st.check_not_copied(&cfg.name)?;
            st.manager.restore_snapshot(&cfg.name, &s.id.to_string())?;
            Ok(tr!(
                "Snapshot '{}' ripristinato.",
                "Snapshot '{}' restored.",
                s.name
            ))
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
                .with_context(|| tr!("snapshot non valido", "invalid snapshot"))?;
            st.check_not_copied(&cfg.name)?;
            st.manager.delete_snapshot(&cfg.name, &s.id.to_string())?;
            Ok(tr!(
                "Snapshot '{}' eliminato.",
                "Snapshot '{}' deleted.",
                s.name
            ))
        });
        st.reload(&ui, None);
        // The disks are other files now.
        st.on_selected(&ui);
        report(&ui, r);
    });

    handler!(ui, on_send_input, |st, ui, i: i32, text: SharedString| {
        let r = st.selected_index(i).and_then(|cfg| {
            let vm = st.running.get_mut(&cfg.name).with_context(|| {
                tr!(
                    "la macchina non è in esecuzione",
                    "the machine is not running"
                )
            })?;
            let stdin = vm
                .stdin
                .as_mut()
                .with_context(|| tr!("input non disponibile", "input not available"))?;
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
            status(
                &ui,
                &tr!(
                    "Impossibile mostrare la finestra: {e}",
                    "Cannot show the window: {e}"
                ),
                true,
            );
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
                    &tr!(
                        "Impossibile mostrare la finestra: {e:#}",
                        "Cannot show the window: {e:#}"
                    ),
                    true,
                );
            }
        });
    });

    handler!(ui, on_open_folder, |st, ui, i: i32| {
        let r = st.selected_index(i).and_then(|cfg| {
            let dir = st.manager.vm_dir(&cfg.name);
            Command::new("open").arg(&dir).spawn()?.wait()?;
            Ok(tr!("Aperta {}", "Opened {}", dir.display()))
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
            for name in st.running.keys() {
                if let Some(e) = machine::take_suspend_error(&st.manager, name) {
                    let msg = tr!(
                        "Impossibile sospendere '{name}': {e}",
                        "Cannot suspend '{name}': {e}"
                    );
                    status(&ui, &msg, true);
                }
            }
            let copied = match &st.copying {
                Some((_, result)) => match result.try_recv() {
                    Ok(r) => Some(r),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => Some(Err(anyhow!("the copy stopped"))),
                },
                None => None,
            };
            if let Some(r) = copied {
                st.copying = None;
                if let Ok(n) = &r
                    && !ui.global::<Form>().get_dirty()
                {
                    st.reload(&ui, Some(n));
                }
                report(
                    &ui,
                    r.map(|n| tr!("Clone '{n}' creato.", "Clone '{n}' created.")),
                );
            }
            if !ui.global::<Form>().get_dirty() {
                st.check_outside(&ui);
            }
        });
    }

    (state, timer)
}

/// Closing the manager powers off the machines it started.
fn power_off_all(st: &mut State) {
    // Half a clone would be in the way.
    if let Some((_, result)) = st.copying.take() {
        let _ = result.recv();
    }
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{PointerEventButton, WindowEvent};
    use slint::{LogicalPosition, Rgb8Pixel, SharedPixelBuffer};
    use std::cell::Cell;

    thread_local! {
        /// Stands for the dialog of the system that asks for a file.
        pub static CHOSEN_ISO: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    /// A window without a screen, whose clock the test moves.
    struct TestPlatform(Rc<MinimalSoftwareWindow>, Rc<Cell<Duration>>);

    impl slint::platform::Platform for TestPlatform {
        fn create_window_adapter(
            &self,
        ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
        fn duration_since_start(&self) -> Duration {
            self.1.get()
        }
    }

    /// The dialog of a new machine. CARDBOX_TEST_SHOTS=folder keeps what it
    /// draws.
    #[test]
    fn a_new_machine_for_x86() {
        const W: u32 = 900;
        const H: u32 = 640;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clock = Rc::new(Cell::new(Duration::ZERO));
        let platform = TestPlatform(window.clone(), clock.clone());
        slint::platform::set_platform(Box::new(platform)).unwrap();
        // The animations of the controls end.
        let wait = || {
            clock.set(clock.get() + Duration::from_secs(1));
            slint::platform::update_timers_and_animations();
        };
        let ui = AppWindow::new().unwrap();
        ui.global::<Form>().set_max_memory(8192);
        ui.show().unwrap();
        window.set_size(slint::PhysicalSize::new(W, H));
        ui.set_show_new(true);
        let made = Rc::new(RefCell::new(Vec::new()));
        {
            let made = made.clone();
            ui.on_create_vm(move |name, pc, system, memory, cpus, disk| {
                made.borrow_mut()
                    .push((name.to_string(), pc, system, memory, cpus, disk));
            });
        }
        let click = |x: f32, y: f32| {
            let (position, button) = (LogicalPosition::new(x, y), PointerEventButton::Left);
            for event in [
                WindowEvent::PointerMoved { position },
                WindowEvent::PointerPressed { position, button },
                WindowEvent::PointerReleased { position, button },
            ] {
                window.dispatch_event_with_result(event).unwrap();
            }
            slint::platform::update_timers_and_animations();
        };
        let draw = |name: &str| {
            let mut buffer = SharedPixelBuffer::<Rgb8Pixel>::new(W, H);
            window.request_redraw();
            window.draw_if_needed(|r| {
                r.render(buffer.make_mut_slice(), W as usize);
            });
            if let Some(dir) = std::env::var_os("CARDBOX_TEST_SHOTS") {
                let mut ppm = format!("P6 {W} {H} 255\n").into_bytes();
                ppm.extend(buffer.as_bytes());
                std::fs::write(std::path::Path::new(&dir).join(format!("{name}.ppm")), ppm)
                    .unwrap();
            }
            buffer
        };
        slint::select_bundled_translation("it").unwrap();
        ui.set_italian(true);
        draw("nuova-arm");
        let key = |text: SharedString| {
            for event in [
                WindowEvent::KeyPressed { text: text.clone() },
                WindowEvent::KeyReleased { text },
            ] {
                window.dispatch_event_with_result(event).unwrap();
            }
        };
        click(450.0, 185.0);
        key("a".into());
        click(258.0, 222.0);
        draw("nuova-x86");
        wait();
        draw("nuova-x86");
        // Past the check box to the list of the systems, and its last one.
        key(slint::platform::Key::Tab.into());
        key(slint::platform::Key::Tab.into());
        for _ in 0..4 {
            key(slint::platform::Key::DownArrow.into());
        }
        wait();
        draw("nuova-windows7");
        assert!(made.borrow().is_empty());
        click(626.0, 469.0);
        let windows7 = ("a".to_string(), true, 4, 2048, 4, 40);
        assert_eq!(made.borrow_mut().pop(), Some(windows7));
        assert_eq!(System::ALL[4], System::Windows7);
        // Without the tick there is no Windows 7: the choice goes back to
        // the newest one.
        click(258.0, 202.0);
        wait();
        let italian = draw("nuova-windows-arm");
        slint::select_bundled_translation("en").unwrap();
        ui.set_italian(false);
        assert!(italian.as_bytes() != draw("nuova-inglese").as_bytes());
        click(626.0, 490.0);
        let arm = ("a".to_string(), false, 1, 4096, 4, 64);
        assert_eq!(made.borrow_mut().pop(), Some(arm));
        // The language, at the bottom right.
        let chosen = Rc::new(Cell::new(None));
        {
            let chosen = chosen.clone();
            ui.on_choose_language(move |italian| chosen.set(Some(italian)));
        }
        ui.set_show_new(false);
        ui.set_selected(0);
        let vm = VmItem {
            name: "Win11".into(),
            os: System::Windows11.os_type().into(),
            pc: true,
            state: "Off".into(),
            ..Default::default()
        };
        ui.set_vms(ModelRc::new(VecModel::from(vec![vm])));
        ui.set_tab(1);
        draw("impostazioni-inglese");
        // The CD of the Guest Additions, with the clipboard off.
        let form = ui.global::<Form>();
        let without = draw("impostazioni-cd-senza-avviso");
        form.set_additions(true);
        form.set_cdrom("CardBox-ARM-PC-Guest-Additions.iso".into());
        wait();
        draw("impostazioni-cd");
        click(820.0, 422.0); // Turn on the clipboard
        assert_eq!((form.get_clipboard(), form.get_dirty()), (3, true));
        // The notice goes away, and the rest is as before.
        form.set_dirty(false);
        form.set_cdrom("".into());
        wait();
        let after = draw("impostazioni-cd-attivi");
        assert!(after.as_bytes() == without.as_bytes());
        click(W as f32 - 25.0, H as f32 - 13.0);
        assert_eq!(chosen.take(), Some(false));
        click(W as f32 - 80.0, H as f32 - 13.0);
        assert_eq!(chosen.take(), Some(true));
    }

    /// What a user does, from the button "New" to a system on the screen,
    /// with the real programs and a real ISO:
    ///
    /// CARDBOX_TEST_PROGRAMS="dist/CardBox ARM.app/Contents/MacOS" \
    /// CARDBOX_TEST_ISO=alpine-x86_64.iso CARDBOX_TEST_ARM_ISO=debian-arm64.iso \
    /// CARDBOX_TEST_WINDOWS_ISO=win11.iso cargo test -p cardbox-gui -- --ignored
    #[test]
    #[ignore = "needs the programs and an ISO"]
    fn a_user_makes_and_runs_machines() {
        const W: u32 = 1040;
        const H: u32 = 680;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clock = Rc::new(Cell::new(Duration::ZERO));
        let platform = TestPlatform(window.clone(), clock.clone());
        slint::platform::set_platform(Box::new(platform)).unwrap();
        let home = std::env::temp_dir().join(format!("cardbox-ui-{}", std::process::id()));
        let manager = VmManager::new(&home).unwrap();
        std::fs::write(home.join(".language"), "it").unwrap();
        lang::load(&home);
        let ui = AppWindow::new().unwrap();
        lang::apply();
        let (state, _timer) = connect(&ui, manager);
        ui.show().unwrap();
        window.set_size(slint::PhysicalSize::new(W, H));
        let run = |ms: u64| {
            for _ in 0..ms / 20 {
                std::thread::sleep(Duration::from_millis(20));
                clock.set(clock.get() + Duration::from_millis(20));
                slint::platform::update_timers_and_animations();
            }
        };
        let draw = |name: &str| {
            let mut buffer = SharedPixelBuffer::<Rgb8Pixel>::new(W, H);
            window.request_redraw();
            window.draw_if_needed(|r| {
                r.render(buffer.make_mut_slice(), W as usize);
            });
            if let Some(dir) = std::env::var_os("CARDBOX_TEST_SHOTS") {
                let mut ppm = format!("P6 {W} {H} 255\n").into_bytes();
                ppm.extend(buffer.as_bytes());
                std::fs::write(std::path::Path::new(&dir).join(format!("{name}.ppm")), ppm)
                    .unwrap();
            }
        };
        let click = |x: f32, y: f32| {
            let (position, button) = (LogicalPosition::new(x, y), PointerEventButton::Left);
            for event in [
                WindowEvent::PointerMoved { position },
                WindowEvent::PointerPressed { position, button },
                WindowEvent::PointerReleased { position, button },
            ] {
                window.dispatch_event_with_result(event).unwrap();
            }
            run(400);
        };
        let key = |text: SharedString| {
            for event in [
                WindowEvent::KeyPressed { text: text.clone() },
                WindowEvent::KeyReleased { text },
            ] {
                window.dispatch_event_with_result(event).unwrap();
            }
        };
        run(200);
        draw("ui-1-vuoto");
        click(45.0, 35.0); // Nuova
        assert!(ui.get_show_new());
        draw("ui-2-nuova");
        let write = |text: &str| {
            for c in text.chars() {
                key(c.into());
            }
        };
        let iso = |name: &str| {
            let iso = PathBuf::from(std::env::var_os(name).expect(name));
            CHOSEN_ISO.set(Some(iso));
        };
        let machine = |name: &str| state.borrow().manager.get(name).unwrap();
        let running = |name: &str| state.borrow().is_running(name);
        let wait = |what: &str, seconds: u64, done: &dyn Fn() -> bool| {
            let start = Instant::now();
            while !done() {
                assert!(start.elapsed().as_secs() < seconds, "too slow: {what}");
                run(200);
            }
            println!("{what}: {:.1} s", start.elapsed().as_secs_f64());
        };

        // An x86 machine.
        click(500.0, 205.0);
        write("Alpine");
        click(329.0, 242.0); // the check box; the dialog grows
        iso("CARDBOX_TEST_ISO");
        click(688.0, 300.0); // Scegli
        draw("ui-3-x86");
        click(696.0, 489.0); // Crea
        draw("ui-4-creata");
        assert!(!ui.get_show_new(), "{}", ui.get_status_text());
        let vm = machine("Alpine");
        assert!(pc::is_pc(&vm) && vm.cdrom.is_some() && vm.disks.len() == 1);
        assert_eq!((vm.memory_mb, vm.cpus), (4096, 4));

        click(127.0, 35.0); // Avvia
        assert!(running("Alpine"), "{}", ui.get_status_text());
        ui.set_tab(3);
        wait("x86 system started", 90, &|| {
            ui.get_console_text().contains("login:")
        });
        draw("ui-5-console");
        let windows = || {
            let mut list = Command::new("pgrep");
            list.args(["-f", "cardbox_arm-window --home"]);
            list.output()
                .unwrap()
                .stdout
                .iter()
                .filter(|b| **b == b'\n')
                .count()
        };
        assert_eq!(windows(), 1, "the window of the machine");
        let write_to = |text: &str| ui.invoke_send_input(0, text.into());
        ui.set_tab(1);
        run(300);
        draw("ui-6-accesa");
        // Suspended, it goes on: what it had in memory is still there.
        write_to("root\n");
        run(3000);
        write_to("echo $((6*7)) > /tmp/n\n");
        run(1000);
        click(373.0, 35.0); // Sospendi
        wait("suspended", 30, &|| !running("Alpine"));
        run(2500);
        assert_eq!(windows(), 0, "the window goes with the machine");
        draw("ui-6-sospesa");
        assert!(state.borrow().manager.has_saved_state("Alpine"));
        click(127.0, 35.0); // Riprendi
        wait("resumed", 30, &|| {
            write_to("echo risposta $(cat /tmp/n)\n");
            run(1000);
            ui.get_console_text().contains("risposta 42")
        });
        assert!(!state.borrow().manager.has_saved_state("Alpine"));
        assert_eq!(windows(), 1, "the window comes back");
        draw("ui-6-ripresa");
        // And again, to throw the state away.
        click(373.0, 35.0);
        wait("suspended", 30, &|| !running("Alpine"));
        run(2500);
        click(373.0, 35.0); // Elimina stato
        draw("ui-6-elimina-stato");
        click(690.0, 372.0);
        assert!(
            !state.borrow().manager.has_saved_state("Alpine"),
            "{}",
            ui.get_status_text()
        );
        click(127.0, 35.0);
        run(3000);
        assert!(running("Alpine"), "{}", ui.get_status_text());
        click(291.0, 35.0); // Spegni
        wait("powered off", 10, &|| !running("Alpine"));
        run(2500);
        assert_eq!(windows(), 0, "the window goes with the machine");
        draw("ui-7-spenta");

        // Its settings: the CD of the Guest Additions, for PCs.
        click(905.0, 383.0);
        click(1005.0, 631.0); // Salva
        let cd = machine("Alpine").cdrom.unwrap();
        assert!(
            cd.display().to_string().contains("PC-Guest-Additions"),
            "{cd:?}"
        );
        // A snapshot.
        click(698.0, 95.0);
        draw("ui-8-snapshot");
        click(560.0, 584.0);
        write("prima");
        click(970.0, 584.0);
        draw("ui-9-snapshot");
        assert_eq!(
            machine("Alpine").snapshots.len(),
            1,
            "{}",
            ui.get_status_text()
        );
        // A copy, with the name that the dialog suggests; then away with it.
        click(537.0, 35.0);
        draw("ui-10-clona");
        click(692.0, 390.0);
        wait("cloned", 10, &|| state.borrow().copying.is_none());
        assert!(
            pc::is_pc(&machine("Alpine copia")),
            "{}",
            ui.get_status_text()
        );
        click(619.0, 35.0);
        draw("ui-11-elimina");
        click(690.0, 378.0);
        assert!(state.borrow().manager.get("Alpine copia").is_err());
        // The other language, and back.
        click(1010.0, 668.0);
        draw("ui-12-inglese");
        assert!(!lang::is_italian());
        click(964.0, 668.0);
        assert!(lang::is_italian());

        // An ARM machine: no tick.
        click(45.0, 35.0);
        click(500.0, 205.0);
        write("Debian");
        iso("CARDBOX_TEST_ARM_ISO");
        click(688.0, 321.0);
        click(696.0, 510.0);
        assert!(!ui.get_show_new(), "{}", ui.get_status_text());
        assert!(!pc::is_pc(&machine("Debian")));
        click(127.0, 35.0);
        wait("ARM system started", 60, &|| {
            ui.get_console_text().contains("GRUB") || ui.get_console_text().contains("Install")
        });
        draw("ui-13-arm");
        click(291.0, 35.0);
        wait("ARM machine off", 10, &|| !running("Debian"));

        // Windows 11, second in the list of the systems, for PCs or ARM.
        iso("CARDBOX_TEST_WINDOWS_ISO");
        let pc = CHOSEN_ISO.with_borrow(|iso| {
            let iso = iso.as_ref().unwrap().display().to_string();
            !iso.to_lowercase().contains("arm64")
        });
        // With the tick the dialog is taller.
        let up = if pc { 21.0 } else { 0.0 };
        click(45.0, 35.0);
        click(500.0, 205.0);
        write("Windows");
        if pc {
            click(329.0, 242.0);
        }
        click(688.0, 321.0 - up);
        click(585.0, 280.0 - up); // the list opens
        draw("ui-14-sistemi");
        key(slint::platform::Key::DownArrow.into());
        key(slint::platform::Key::Return.into());
        run(400);
        draw("ui-15-windows");
        click(696.0, 517.0 - up);
        assert!(!ui.get_show_new(), "{}", ui.get_status_text());
        let vm = machine("Windows");
        assert_eq!(pc::is_pc(&vm), pc);
        assert!(vm.os_type.contains("Windows") && vm.secure_boot && vm.tpm);
        click(127.0, 35.0);
        run(60_000);
        draw("ui-16-windows");
        // CARDBOX_TEST_LOOK: a command that gets the folder of the machine.
        let shot = Command::new("sh")
            .args([
                "-c",
                &std::env::var("CARDBOX_TEST_LOOK").unwrap_or_default(),
                "sh",
            ])
            .arg(home.join("Windows"))
            .status();
        println!("look: {shot:?}");
        click(291.0, 35.0);
        wait("Windows machine off", 10, &|| !running("Windows"));
        std::fs::remove_dir_all(&home).unwrap();
    }
}
