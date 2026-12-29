//! Runs an emulated PC without a window, for trying systems out.
//!
//!   pc [--cd ISO] [--disk IMG] [--mem MB] [--secs N] [--uefi] [--secure] [--share NAME=DIR] [--cpus N] [--virtio]
//!      [--serial] [--control FILE] [--shot BMP] [--log LEVEL]
//!
//! The control file is read as it grows; its lines are `type TEXT`,
//! `enter`, `keys HEX...` (scan codes), `serial TEXT`, `click X Y`,
//! `move X Y`, `screen` (prints the text screen), `shot FILE` and `quit`.

use cardbox_core::disk::open_disk;
use cardbox_core::{Accel, BootDevice, Firmware, StorageController, VmConfig};
use cardbox_pc::devices::ata::Cdrom;
use cardbox_pc::devices::keymap;
use cardbox_pc::{Machine, MachineOptions, StopReason};
use std::path::PathBuf;
use std::time::{Duration, Instant};

struct Log(Instant);

impl log::Log for Log {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.target().starts_with("cardbox")
    }
    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) {
            eprintln!(
                "[{:9.3} {}] {}",
                self.0.elapsed().as_secs_f64(),
                r.level(),
                r.args()
            );
        }
    }
    fn flush(&self) {}
}

fn save_bmp(path: &str, rgb: &[u8], w: usize, h: usize) -> std::io::Result<()> {
    let row = (w * 3).next_multiple_of(4);
    let mut b = b"BM".to_vec();
    b.extend((54 + row as u32 * h as u32).to_le_bytes());
    b.extend([0; 4]);
    b.extend(54u32.to_le_bytes());
    b.extend(40u32.to_le_bytes());
    b.extend((w as u32).to_le_bytes());
    b.extend((h as u32).to_le_bytes());
    b.extend([1, 0, 24, 0]);
    b.extend([0; 24]);
    for y in (0..h).rev() {
        for p in rgb[y * w * 3..(y + 1) * w * 3].chunks(3) {
            b.extend([p[2], p[1], p[0]]);
        }
        b.resize(b.len() + row - w * 3, 0);
    }
    std::fs::write(path, b)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let has = |name: &str| args.iter().any(|a| a == name);
    let level = value("--log")
        .and_then(|l| l.parse().ok())
        .unwrap_or(log::LevelFilter::Warn);
    log::set_logger(Box::leak(Box::new(Log(Instant::now())))).unwrap();
    log::set_max_level(level);

    let mut cfg = VmConfig::new("pc");
    cfg.memory_mb = value("--mem").map_or(512, |v| v.parse().unwrap());
    cfg.accel = Accel::Interp;
    cfg.boot_order = vec![BootDevice::Cdrom, BootDevice::Disk];
    if has("--disk-first") {
        cfg.boot_order.reverse();
    }
    if has("--no-net") {
        cfg.network.clear();
    }
    if let Some((name, path)) = value("--share").as_deref().and_then(|s| s.split_once('=')) {
        cfg.shared_folders.push(cardbox_core::config::SharedFolder {
            name: name.into(),
            path: path.into(),
            read_only: false,
        });
    }
    cfg.secure_boot = has("--secure");
    cfg.tpm = has("--secure");
    cfg.cpus = value("--cpus").map_or(1, |v| v.parse().unwrap());
    if has("--virtio") {
        cfg.storage = StorageController::Virtio;
    }
    let secs = value("--secs").map_or(30, |v| v.parse().unwrap());
    let firmware = if has("--uefi") {
        Firmware::Uefi
    } else {
        Firmware::Bios
    };
    cfg.firmware = firmware;
    let deadline = Instant::now() + Duration::from_secs(secs);
    let mut commands_done = 0;
    loop {
        let disks = value("--disk")
            .map(|p| {
                let p = PathBuf::from(p);
                if !p.exists() {
                    let gb: u64 = value("--size").map_or(20, |v| v.parse().unwrap());
                    cardbox_core::disk::CbdDisk::create(&p, gb << 21).unwrap();
                }
                (0, open_disk(&p, false).unwrap())
            })
            .into_iter()
            .collect();
        let cd = value("--cd").map(|p| Cdrom::open(&PathBuf::from(p)).unwrap());
        let out: Box<dyn std::io::Write + Send> = if has("--serial") {
            Box::new(std::io::stdout())
        } else {
            Box::new(std::io::sink())
        };
        let mut opts = MachineOptions::new(out)
            .with_accel(Accel::Interp)
            .with_firmware(firmware);
        if let Some(p) = value("--nvram") {
            opts = opts.with_nvram(p.into());
        }
        if has("--fwlog") {
            opts.firmware_log = Some(Box::new(std::io::stderr()));
        }
        let serial = opts.serial_in.clone();
        let link = opts.agent.clone();
        link.set_mode(cardbox_core::config::ClipboardMode::Bidirectional);
        let mut m = Machine::new(&cfg, disks, cd, opts).unwrap();
        let (stop, display, keyboard, pointer) =
            (m.stop_handle(), m.display(), m.keyboard(), m.pointer());
        let agent = m.agent();
        let runner = std::thread::spawn(move || m.run());
        let shot = |file: &str| {
            let mut rgb = Vec::new();
            match display.render_graphics(&mut rgb) {
                Some(g) => save_bmp(file, &rgb, g.width, g.height).unwrap(),
                None => eprintln!("no picture: text mode"),
            }
        };
        let screen = || match display.text_screen() {
            Some(t) => println!("{}", t.to_text().trim_end()),
            None => println!("(graphics {:?})", display.size()),
        };
        let mut quit = false;
        while !runner.is_finished() {
            std::thread::sleep(Duration::from_millis(50));
            if Instant::now() > deadline || quit {
                screen();
                if let Some(f) = value("--shot") {
                    shot(&f);
                }
                stop.power_off();
                quit = true;
                break;
            }
            let Some(text) = value("--control").and_then(|f| std::fs::read_to_string(f).ok())
            else {
                continue;
            };
            let lines: Vec<&str> = text
                .split_inclusive('\n')
                .filter(|l| l.ends_with('\n'))
                .collect();
            for line in lines.iter().skip(commands_done) {
                commands_done += 1;
                let line = line.trim_end_matches('\n');
                let (cmd, rest) = line.split_once(' ').unwrap_or((line, ""));
                let at = || {
                    let (x, y) = rest.split_once(' ').unwrap();
                    let (w, h) = display.size();
                    let f = |v: &str, n: usize| v.trim().parse::<f64>().unwrap() / n as f64;
                    (f(x, w), f(y, h))
                };
                match cmd {
                    "type" => {
                        let keys = keymap::type_text(rest).unwrap_or_else(|e| {
                            eprintln!("{e}");
                            Vec::new()
                        });
                        for codes in keys {
                            keyboard.push_scancodes(&codes);
                            std::thread::sleep(Duration::from_millis(60));
                        }
                    }
                    // The clipboard and the files, through the Guest Additions.
                    "copy" => {
                        link.offer(rest);
                        agent.as_ref().inspect(|a| a.sync());
                    }
                    "file" => {
                        let path = PathBuf::from(rest);
                        let size = std::fs::metadata(&path).map_or(0, |m| m.len());
                        let name = path
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned();
                        link.send_file_on_disk(&name, path, size);
                        agent.as_ref().inspect(|a| a.sync());
                    }
                    "agent" => println!(
                        "agent connected: {}, copied in the guest: {:?}, sending: {}",
                        link.connected(),
                        link.take_received(),
                        link.pending()
                    ),
                    "enter" => keyboard.push_scancodes(&[0x1C, 0x9C]),
                    "keys" => {
                        let k: Vec<u8> = rest
                            .split_whitespace()
                            .map(|h| u8::from_str_radix(h, 16).unwrap())
                            .collect();
                        keyboard.push_scancodes(&k);
                    }
                    "serial" => serial.lock().unwrap().extend(rest.bytes().chain([b'\r'])),
                    "click" => {
                        let (x, y) = at();
                        for b in [0, 1, 1, 0] {
                            pointer.update(x, y, b, 0);
                            std::thread::sleep(Duration::from_millis(120));
                        }
                    }
                    "move" => {
                        let (x, y) = at();
                        pointer.update(x, y, 0, 0);
                    }
                    "screen" => screen(),
                    "shot" => shot(rest),
                    "quit" => quit = true,
                    _ => eprintln!("unknown command: {line}"),
                }
            }
        }
        let report = runner.join().unwrap().unwrap();
        eprintln!(
            "stopped: {:?} after {:.1} s",
            report.reason,
            report.elapsed.as_secs_f64()
        );
        if let Some(r) = &report.registers {
            eprintln!("{r}");
        }
        if report.reason != StopReason::Reset || quit {
            break;
        }
    }
}
