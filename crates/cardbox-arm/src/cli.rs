//! The commands.

use crate::cd_prompt::{CdPrompt, SECONDS_ARM, SECONDS_PC};
use crate::terminal::{ESCAPE, RawMode};
use anyhow::{Context, Result, bail};
use cardbox_arm::boot::{BootConfig, DEFAULT_CMDLINE};
use cardbox_arm::machine::{
    self, NewBoot, NewMachine, STOP_REQUEST, SUSPEND_ERROR, SUSPEND_REQUEST, WINDOWS, find,
    find_iso, get, request_stop,
};
use cardbox_arm::pc::{self, NewPc, System};
use cardbox_core::{ClipboardMode, NetAttachment, Resolution, VmConfig, VmLock, VmManager};
use cardbox_pc::screen::PcScreen;
use cardbox_pc::{AfterSave, Machine, MachineOptions, StopReason};
use cardbox_vmm::machine_arm::viewer::{AgentSync, ArmAgent, ArmScreens, ArmViewer, GuestScreen};
use cardbox_vmm::machine_arm::{
    ArmAudio, ArmBoot, ArmConfig, ArmDevices, ArmDisk, ArmMachine, ArmStop, MAX_CPUS,
};
use clap::{Parser, Subcommand, ValueEnum};
use std::fs;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(200);

#[derive(Parser)]
#[command(
    name = "cardbox_arm",
    version,
    about = "CardBox: ARM64 virtual machines on Apple Silicon, and x86 and x64 ones, translated"
)]
struct Cli {
    /// Folder holding the machines (default: ~/CardBox ARM VMs).
    #[arg(long, global = true, env = "CARDBOX_ARM_HOME")]
    home: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List the machines.
    List,
    /// Create a machine. It boots from its disks through UEFI, or directly a
    /// Linux kernel with --kernel. With --x86 it is for a system of PCs.
    Create {
        name: String,
        /// Memory in MB.
        #[arg(long, default_value_t = 2048)]
        memory: u32,
        #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u8).range(1..=MAX_CPUS as i64))]
        cpus: u8,
        /// Also create an empty disk of this many MB.
        #[arg(long)]
        disk_size: Option<u64>,
        /// ISO image to insert, as with the cdrom command.
        #[arg(long)]
        iso: Option<PathBuf>,
        /// The machine is for Windows: its disks and its screen are of kinds
        /// that Windows has drivers for, and it has Secure Boot and a TPM.
        #[arg(long, conflicts_with = "kernel")]
        windows: bool,
        /// The system is for the processors of PCs, of 32 or 64 bits (x86 or
        /// x64): they are translated, so the machine is slower than one for
        /// ARM.
        #[arg(long, value_name = "SYSTEM", conflicts_with_all = ["windows", "kernel", "firmware"])]
        x86: Option<X86>,
        /// Folder with other UEFI firmware than the included one:
        /// AAVMF_CODE.fd and AAVMF_VARS.fd, as in Debian's package
        /// qemu-efi-aarch64. They are copied.
        #[arg(long, env = "CARDBOX_ARM_FIRMWARE", conflicts_with = "kernel")]
        firmware: Option<PathBuf>,
        /// An uncompressed ARM64 Linux Image; it is copied.
        #[arg(long)]
        kernel: Option<PathBuf>,
        #[arg(long, requires = "kernel")]
        initrd: Option<PathBuf>,
        #[arg(long, requires = "kernel", default_value = DEFAULT_CMDLINE)]
        cmdline: String,
    },
    /// Change the kernel a machine boots (not through UEFI).
    Boot {
        vm: String,
        /// New kernel; without --initrd it has none.
        #[arg(long)]
        kernel: Option<PathBuf>,
        #[arg(long, requires = "kernel")]
        initrd: Option<PathBuf>,
        #[arg(long)]
        cmdline: Option<String>,
    },
    /// Insert or eject an ISO image, which the guest sees as a read-only disk.
    Cdrom {
        vm: String,
        #[arg(required_unless_present_any = ["eject", "additions"])]
        iso: Option<PathBuf>,
        #[arg(long, conflicts_with = "iso")]
        eject: bool,
        /// Insert the CD of the Guest Additions.
        #[arg(long, conflicts_with_all = ["iso", "eject"])]
        additions: bool,
    },
    /// Write the CD of the Guest Additions and tell where it is.
    Additions {
        /// The one for x86 and x64 systems.
        #[arg(long)]
        pc: bool,
    },
    /// Show, add or remove the folders that a machine sees.
    Share {
        vm: String,
        /// A folder to add.
        folder: Option<PathBuf>,
        #[arg(long, requires = "folder")]
        read_only: bool,
        /// Name of a folder to remove.
        #[arg(long, conflicts_with = "folder")]
        remove: Option<String>,
    },
    /// Choose which way copied text and pictures go.
    Clipboard { vm: String, mode: Clipboard },
    /// Run a machine with its serial console on this terminal (Ctrl-] powers
    /// it off).
    Start {
        vm: String,
        /// Boot the inserted ISO even if a disk has a system (once: when the
        /// machine restarts, the disks come first again).
        #[arg(long)]
        from_cdrom: bool,
    },
    /// Open a window with the screen of a running machine.
    View { vm: String },
    /// Power a running machine off at once, as by pulling the plug.
    Stop { vm: String },
    /// Save what a running x86 or x64 machine is doing and stop it: `start`
    /// goes on from there.
    Suspend { vm: String },
    /// Forget the saved state of a suspended machine: it starts from scratch,
    /// as after a power cut.
    Discard { vm: String },
    /// Copy a machine that is off, with its disks.
    Clone { vm: String, name: String },
    /// Delete a machine and the disks in its folder.
    Delete { vm: String },
}

#[derive(Clone, Copy, ValueEnum)]
enum X86 {
    Linux,
    Windows7,
    Windows8,
    Windows10,
    Windows11,
    #[value(name = "vista")]
    WindowsVista,
    #[value(name = "reactos")]
    ReactOs,
}

impl From<X86> for System {
    fn from(x: X86) -> Self {
        match x {
            X86::Linux => System::Linux,
            X86::Windows7 => System::Windows7,
            X86::Windows8 => System::Windows8,
            X86::Windows10 => System::Windows10,
            X86::Windows11 => System::Windows11,
            X86::WindowsVista => System::WindowsVista,
            X86::ReactOs => System::ReactOs,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum Clipboard {
    Off,
    ToGuest,
    ToHost,
    Both,
}

pub fn run() -> Result<()> {
    let cli = Cli::parse();
    let m = machine::machines(cli.home)?;
    match cli.command {
        Command::List => {
            for vm in machine::list(&m)? {
                let state = if m.is_running(&vm.name) {
                    "running"
                } else if m.has_saved_state(&vm.name) {
                    "suspended"
                } else {
                    "off"
                };
                println!(
                    "{:<24} {:<20} {:>6} MB  {} CPU  {state}",
                    vm.name, vm.os_type, vm.memory_mb, vm.cpus
                );
            }
            Ok(())
        }
        Command::Create {
            name,
            memory,
            cpus,
            disk_size,
            iso,
            windows,
            x86,
            firmware,
            kernel,
            initrd,
            cmdline,
        } => {
            let created = |vm: VmConfig| {
                println!(
                    "Machine '{0}' created. Start it with: cardbox_arm start \"{0}\"",
                    vm.name
                );
            };
            if let Some(system) = x86 {
                let new = NewPc {
                    name,
                    system: system.into(),
                    memory_mb: memory,
                    cpus,
                    disk_mb: disk_size,
                    iso,
                };
                return pc::create(&m, &new).map(created);
            }
            let boot = match kernel {
                Some(kernel) => NewBoot::Linux {
                    kernel,
                    initrd,
                    cmdline,
                },
                None => NewBoot::Uefi(firmware),
            };
            let new = NewMachine {
                name,
                windows,
                memory_mb: memory,
                cpus,
                disk_mb: disk_size,
                iso,
                boot,
            };
            machine::create(&m, &new).map(created)
        }
        Command::Boot {
            vm,
            kernel,
            initrd,
            cmdline,
        } => {
            let (vm, mut boot) = find(&m, &vm)?;
            if boot.uefi {
                bail!("'{}' boots through UEFI, from its disks", vm.name);
            }
            let _lock = m.lock(&vm.name)?;
            let dir = m.vm_dir(&vm.name);
            if let Some(kernel) = kernel {
                boot.install(&dir, &kernel, initrd.as_deref())?;
            }
            if let Some(cmdline) = cmdline {
                boot.cmdline = cmdline;
            }
            boot.save(&dir)
        }
        Command::Cdrom {
            vm, iso, additions, ..
        } => {
            let mut vm = get(&m, &vm)?;
            let _lock = m.lock(&vm.name)?;
            vm.cdrom = iso.as_deref().map(find_iso).transpose()?;
            if additions {
                machine::insert_additions(&m, &mut vm)?;
                if vm.clipboard == ClipboardMode::Disabled {
                    println!(
                        "The shared clipboard is off. To turn it on: cardbox_arm clipboard \"{}\" both",
                        vm.name
                    );
                }
            }
            Ok(m.save(&vm)?)
        }
        Command::Additions { pc } => {
            println!("{}", machine::additions(&m, pc)?.display());
            Ok(())
        }
        Command::Share {
            vm,
            folder,
            read_only,
            remove,
        } => {
            let mut vm = get(&m, &vm)?;
            if folder.is_some() || remove.is_some() {
                let _lock = m.lock(&vm.name)?;
                if let Some(folder) = folder {
                    let path = folder
                        .canonicalize()
                        .with_context(|| format!("cannot find {}", folder.display()))?;
                    machine::share(&mut vm, path, read_only);
                }
                if let Some(name) = remove {
                    let before = vm.shared_folders.len();
                    vm.shared_folders.retain(|f| f.name != name);
                    if vm.shared_folders.len() == before {
                        bail!("'{}' has no shared folder '{name}'", vm.name);
                    }
                }
                m.save(&vm)?;
            }
            for f in &vm.shared_folders {
                let mode = if f.read_only { " (read only)" } else { "" };
                println!("{}  {}{mode}", f.name, f.path.display());
            }
            Ok(())
        }
        Command::Clipboard { vm, mode } => {
            let mut vm = get(&m, &vm)?;
            let _lock = m.lock(&vm.name)?;
            vm.clipboard = match mode {
                Clipboard::Off => ClipboardMode::Disabled,
                Clipboard::ToGuest => ClipboardMode::ToGuest,
                Clipboard::ToHost => ClipboardMode::ToHost,
                Clipboard::Both => ClipboardMode::Bidirectional,
            };
            Ok(m.save(&vm)?)
        }
        Command::Start { vm, from_cdrom } => start(&m, &vm, from_cdrom),
        Command::View { vm } => {
            let vm = get(&m, &vm)?;
            if !m.is_running(&vm.name) {
                bail!("'{}' is not running", vm.name);
            }
            let program = std::env::current_exe()?.with_file_name("cardbox_arm-window");
            std::process::Command::new(&program)
                .arg("--home")
                .arg(m.home())
                .arg(&vm.name)
                .spawn()
                .with_context(|| format!("cannot open {}", program.display()))?;
            Ok(())
        }
        Command::Stop { vm } => {
            let vm = get(&m, &vm)?;
            request_stop(&m, &vm.name)?;
            let start = Instant::now();
            while m.is_running(&vm.name) {
                if start.elapsed() > Duration::from_secs(10) {
                    bail!("'{}' does not stop", vm.name);
                }
                std::thread::sleep(POLL / 4);
            }
            Ok(())
        }
        Command::Suspend { vm } => {
            let vm = get(&m, &vm)?;
            machine::request_suspend(&m, &vm)?;
            while m.is_running(&vm.name) {
                if let Some(e) = machine::take_suspend_error(&m, &vm.name) {
                    bail!("cannot suspend '{}': {e}", vm.name);
                }
                std::thread::sleep(POLL / 4);
            }
            if !m.has_saved_state(&vm.name) {
                bail!("'{}' powered off before it was suspended", vm.name);
            }
            Ok(())
        }
        Command::Discard { vm } => {
            let vm = get(&m, &vm)?;
            Ok(m.discard_saved_state(&vm.name)?)
        }
        Command::Clone { vm, name } => machine::clone(&m, &vm, &name).map(drop),
        Command::Delete { vm } => {
            let vm = get(&m, &vm)?;
            Ok(m.delete(&vm.name)?)
        }
    }
}

fn arm_config(m: &VmManager, vm: &VmConfig, boot: &BootConfig) -> Result<ArmConfig> {
    let mut disks: Vec<_> = vm
        .disks
        .iter()
        .map(|d| ArmDisk {
            path: m.resolve_disk(vm, &d.path),
            read_only: false,
        })
        .collect();
    disks.extend(vm.cdrom.iter().map(|path| ArmDisk {
        path: path.clone(),
        read_only: true,
    }));
    let card = vm
        .network
        .iter()
        .find(|n| n.enabled && n.attachment == NetAttachment::Nat);
    let devices = if vm.os_type == WINDOWS {
        ArmDevices::Standard
    } else {
        ArmDevices::Virtio
    };
    Ok(ArmConfig {
        devices,
        ram_mb: vm.memory_mb,
        cpus: vm.cpus.try_into().context("too many processors")?,
        boot: boot.load_images(&m.vm_dir(&vm.name), (0..disks.len()).collect())?,
        disks,
        nat: card.and_then(|n| n.mac_bytes()),
        tpm: vm.tpm.then(|| m.tpm_path(&vm.name)),
        audio: vm.audio.then(|| ArmAudio {
            pipes: crate::host_audio::start(),
            microphone: vm.audio_input,
        }),
        agent: None,
        shared_folders: vm.shared_folders.clone(),
        local_clock: vm.local_clock(),
        screen: Some(vm.display.resolution.unwrap_or(Resolution::DEFAULT)),
    })
}

/// The machine now running; another one takes its place at each reset.
struct Current {
    /// To its serial port.
    send: Box<dyn Fn(&[u8]) + Send>,
    stop: Box<dyn Fn() + Send>,
    /// Writes its state and stops it.
    suspend: Option<Arc<dyn Fn() -> Result<()> + Send + Sync>>,
}

/// What a machine shares with the terminal and with its window.
struct Session<'a> {
    name: &'a str,
    windows: bool,
    dir: PathBuf,
    screens: ArmScreens,
    agent: ArmAgent,
    current: Arc<Mutex<Option<Current>>>,
    /// Asked for while no machine was there to stop, too.
    stopped: Arc<AtomicBool>,
    raw: Option<RawMode>,
    _viewer: ArmViewer,
    _lock: VmLock,
}

impl<'a> Session<'a> {
    fn new(m: &VmManager, vm: &'a VmConfig) -> Result<Self> {
        let lock = m.lock(&vm.name)?;
        let dir = m.vm_dir(&vm.name);
        // Left by a request that came too late.
        for file in [STOP_REQUEST, SUSPEND_REQUEST, SUSPEND_ERROR] {
            let _ = fs::remove_file(dir.join(file));
        }
        let screens = ArmScreens::default();
        let agent = ArmAgent::default();
        agent.link.set_mode(vm.clipboard);
        let viewer = ArmViewer::start(&dir, screens.clone(), agent.clone())
            .context("cannot publish the screen")?;
        Ok(Session {
            name: &vm.name,
            windows: vm.os_type.contains("Windows"),
            dir,
            screens,
            agent,
            current: Arc::default(),
            stopped: Arc::default(),
            raw: None,
            _viewer: viewer,
            _lock: lock,
        })
    }

    /// A machine is about to run.
    fn runs(&mut self, screen: Option<Arc<dyn GuestScreen>>, agent: Option<AgentSync>, c: Current) {
        *self.screens.lock().unwrap() = screen;
        *self.agent.port.lock().unwrap() = agent;
        if self.current.lock().unwrap().replace(c).is_some() {
            return;
        }
        self.raw = RawMode::enter();
        // Not from the manager, where that key does nothing.
        let hint = if self.raw.is_some() {
            "; Ctrl-] powers it off"
        } else {
            ""
        };
        eprint!("[cardbox_arm] '{}' is running{hint}\r\n", self.name);
        let stop = {
            let (current, stopped) = (self.current.clone(), self.stopped.clone());
            move || {
                stopped.store(true, Ordering::SeqCst);
                if let Some(c) = &*current.lock().unwrap() {
                    (c.stop)();
                }
            }
        };
        spawn_keyboard(self.current.clone(), stop.clone());
        let (dir, current) = (self.dir.clone(), self.current.clone());
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(POLL);
                if fs::remove_file(dir.join(STOP_REQUEST)).is_ok() {
                    stop();
                }
                if fs::remove_file(dir.join(SUSPEND_REQUEST)).is_ok() {
                    let suspend = current
                        .lock()
                        .unwrap()
                        .as_ref()
                        .and_then(|c| c.suspend.clone());
                    let result = suspend
                        .context("this machine cannot be suspended")
                        .and_then(|suspend| suspend());
                    if let Err(e) = result {
                        eprint!("[cardbox_arm] cannot suspend: {e:#}\r\n");
                        let _ = fs::write(dir.join(SUSPEND_ERROR), format!("{e:#}"));
                    }
                }
            }
        });
    }

    fn serial_out(&self, seconds: u32) -> Box<dyn Write + Send> {
        let out = std::io::stdout();
        if self.windows {
            Box::new(CdPrompt::new(out, self.screens.clone(), seconds))
        } else {
            Box::new(out)
        }
    }

    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    fn ended(self, how: &str) {
        drop(self.raw);
        eprintln!("\n[cardbox_arm] '{}' {how}", self.name);
    }
}

fn start(m: &VmManager, name: &str, from_cdrom: bool) -> Result<()> {
    let vm = get(m, name)?;
    if pc::is_pc(&vm) {
        return start_pc(m, vm, from_cdrom);
    }
    let (vm, boot) = find(m, name)?;
    if from_cdrom && !(boot.uefi && vm.cdrom.is_some()) {
        bail!("'{}' has no ISO to boot through UEFI", vm.name);
    }
    let mut session = Session::new(m, &vm)?;
    let mut config = arm_config(m, &vm, &boot)?;
    config.agent = vm.guest_agent.then(|| session.agent.link.clone());
    if from_cdrom && let ArmBoot::Uefi { order, .. } = &mut config.boot {
        order.rotate_right(1);
    }
    loop {
        let machine = ArmMachine::new(&config, session.serial_out(SECONDS_ARM))?;
        let (input, handle) = (machine.serial_input(), machine.stop_handle());
        session.runs(
            machine.screen().map(|s| Arc::new(s) as _),
            machine.agent().map(|a| Arc::new(move || a.sync()) as _),
            Current {
                send: Box::new(move |keys| input.send(keys)),
                stop: Box::new(move || handle.stop()),
                suspend: None,
            },
        );
        match machine.run()? {
            ArmStop::Reset if !session.stopped() => {
                if let ArmBoot::Uefi { order, .. } = &mut config.boot {
                    order.sort();
                }
            }
            r => {
                session.ended(match r {
                    ArmStop::PowerOff => "powered off by the guest",
                    _ => "powered off",
                });
                return Ok(());
            }
        }
    }
}

/// A machine whose processors are translated.
fn start_pc(m: &VmManager, mut vm: VmConfig, from_cdrom: bool) -> Result<()> {
    if from_cdrom && vm.cdrom.is_none() {
        bail!("'{}' has no ISO to boot", vm.name);
    }
    let saved = m.saved_state_path(&vm.name);
    let mut suspended = saved.is_file();
    if from_cdrom && suspended {
        bail!("'{}' is suspended: start it, or discard its state", vm.name);
    }
    vm.boot_order = pc::order(from_cdrom);
    let definition = vm.clone();
    let mut session = Session::new(m, &definition)?;
    let audio = vm.audio.then(crate::host_audio::start);
    loop {
        let mut options = MachineOptions::new(session.serial_out(SECONDS_PC));
        options.agent = session.agent.link.clone();
        if let Some(audio) = &audio {
            options.audio = audio.clone();
        }
        let input = options.serial_in.clone();
        let mut machine = Machine::from_config(m, &vm, options)?;
        if std::mem::take(&mut suspended) {
            machine
                .restore_state(&saved)
                .with_context(|| format!("cannot resume '{}'", vm.name))?;
            // From here the disks go on without it.
            fs::remove_file(&saved)?;
        }
        let handle = machine.stop_handle();
        let suspend = {
            let (handle, saved) = (handle.clone(), saved.clone());
            move || {
                let done = handle.save_state(saved.clone(), AfterSave::Stop, None);
                Ok(done.recv().context("the machine stopped")??)
            }
        };
        session.runs(
            Some(Arc::new(PcScreen::new(&machine))),
            machine.agent().map(|a| Arc::new(move || a.sync()) as _),
            Current {
                send: Box::new(move |keys| input.lock().unwrap().extend(keys)),
                stop: Box::new(move || handle.power_off()),
                suspend: Some(Arc::new(suspend)),
            },
        );
        match machine.run()?.reason {
            StopReason::Reset if !session.stopped() => vm.boot_order = pc::order(false),
            StopReason::TripleFault => {
                bail!("the system of '{}' crashed (triple fault)", vm.name)
            }
            r => {
                session.ended(match r {
                    StopReason::GuestPowerOff => "powered off by the guest",
                    StopReason::Saved => "suspended",
                    _ => "powered off",
                });
                return Ok(());
            }
        }
    }
}

fn spawn_keyboard(current: Arc<Mutex<Option<Current>>>, stop: impl Fn() + Send + 'static) {
    std::thread::spawn(move || {
        let terminal = std::io::IsTerminal::is_terminal(&std::io::stdin());
        let mut keys = [0; 256];
        while let Ok(n @ 1..) = std::io::stdin().read(&mut keys) {
            // Only a key: piped input may contain any byte.
            if terminal && keys[..n].contains(&ESCAPE) {
                stop();
            } else if let Some(c) = &*current.lock().unwrap() {
                (c.send)(&keys[..n]);
            }
        }
    });
}
