//! `cardbox_arm-window`: the window of a machine that runs in `cardbox_arm`.
//! It shows the screen and forwards the keyboard and the pointer; closing it
//! leaves the machine running.
//!
//! Usage: `cardbox_arm-window [--home DIR] <machine>`

use anyhow::{Context, Result, bail};
use cardbox_arm::machine;
use cardbox_core::Resolution;
use cardbox_vmm::remote::{AgentClient, SCREEN_HEIGHT, SCREEN_WIDTH, ViewerClient};
use clipboard::Exchange;
use lang::tr;
use physical_keys::PhysicalKeys;
use slint::winit_030::winit::event::{ElementState, WindowEvent};
use slint::winit_030::winit::keyboard::{KeyCode, PhysicalKey};
use slint::winit_030::{EventResult, WinitWindowAccessor};
use slint::{ComponentHandle, Image, Rgb8Pixel, SharedPixelBuffer, Timer, TimerMode};
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

#[path = "../bmp.rs"]
mod bmp;
#[path = "../clipboard.rs"]
mod clipboard;
#[path = "../lang.rs"]
mod lang;
#[path = "../physical_keys.rs"]
mod physical_keys;

slint::include_modules!();

/// Buttons of the pointer, as the guest numbers them.
const MOUSE_LEFT: u8 = 1;
const MOUSE_RIGHT: u8 = 2;
const MOUSE_MIDDLE: u8 = 4;

/// PC scan codes of Ctrl+Alt+Del.
const CTRL_ALT_DEL: [u8; 8] = [0x1D, 0x38, 0xE0, 0x53, 0xE0, 0xD3, 0xB8, 0x9D];

fn parse_args() -> Result<(Option<PathBuf>, String)> {
    let (mut home, mut vm) = (None, None);
    let mut it = std::env::args_os().skip(1);
    while let Some(a) = it.next() {
        match a.to_str() {
            Some("--home") => home = Some(it.next().context("--home needs a folder")?.into()),
            Some("-h" | "--help") => {
                println!("usage: cardbox_arm-window [--home DIR] <machine>");
                std::process::exit(0);
            }
            _ if vm.is_none() => vm = Some(a.to_string_lossy().into_owned()),
            _ => bail!("unexpected argument {a:?}"),
        }
    }
    Ok((home, vm.context("give the name of a running machine")?))
}

/// Logical pixels of wheel motion per wheel click.
const WHEEL_STEP: f32 = 40.0;

#[derive(Default)]
struct MouseState {
    /// Last position over the guest screen, 0..1 (None: outside it).
    pos: Option<(f64, f64)>,
    buttons: u8,
    wheel_accum: f32,
}

impl MouseState {
    fn send(&self, client: &ViewerClient, wheel: i32) {
        if let Some((x, y)) = self.pos {
            client.pointer(x, y, self.buttons, wheel);
        }
    }
}

/// The resolution for a screen area of `area` physical pixels. Some drivers
/// want a width multiple of 8.
fn resolution_for(area: (u32, u32)) -> Resolution {
    let fit = |v: u32, range: RangeInclusive<u16>| {
        v.clamp(*range.start() as u32, *range.end() as u32) as u16
    };
    Resolution {
        width: fit(area.0, SCREEN_WIDTH) & !7,
        height: fit(area.1, SCREEN_HEIGHT),
    }
}

/// Makes the screen of the guest follow the window.
struct Follow {
    area: (u32, u32),
    since: Instant,
    asked: Option<Resolution>,
}

impl Follow {
    /// Called often. Waits for the window to keep its size for a moment:
    /// every change makes the guest redraw everything.
    fn update(&mut self, area: (u32, u32), client: &ViewerClient) {
        if area != self.area {
            (self.area, self.since) = (area, Instant::now());
        }
        let size = resolution_for(area);
        if self.since.elapsed() >= Duration::from_millis(300)
            && area.0 > 0
            && self.asked != Some(size)
        {
            client.resize(size);
            self.asked = Some(size);
        }
    }
}

/// Whether a picture of `size` fills `area` but for a few pixels.
fn fills(size: (u32, u32), area: (u32, u32)) -> bool {
    let near = |a: u32, s: u32| a >= s && a - s < 8;
    near(area.0, size.0) && near(area.1, size.1)
}

/// Gives the window the size that shows `r` pixel by pixel, or what fits
/// in the monitor. False: the window is not on a monitor yet.
fn fit_window(ui: &VmWindow, r: Resolution) -> bool {
    let monitor = ui
        .window()
        .with_winit_window(|w| w.current_monitor().map(|m| m.size()))
        .flatten();
    let Some(monitor) = monitor.filter(|m| m.width > 0) else {
        return false;
    };
    let k = ui.window().scale_factor();
    let now = ui.window().size();
    let header = now.height as f32 - ui.get_screen_height() * k;
    let room = (
        monitor.width as f32 * 0.9,
        monitor.height as f32 * 0.85 - header,
    );
    let (w, h) = (r.width as f32, r.height as f32);
    let scale = (room.0 / w).min(room.1 / h).min(1.0);
    ui.window().set_size(slint::PhysicalSize::new(
        (w * scale) as u32,
        (h * scale + header).round() as u32,
    ));
    true
}

/// Where (`x`, `y`) falls on an image of `size` drawn with `image-fit:
/// contain`, or pixel by pixel if `exact`, in an area, all in physical
/// pixels: as fractions of the image (None outside).
fn image_position(
    (x, y): (f32, f32),
    area: (f32, f32),
    size: (usize, usize),
    exact: bool,
) -> Option<(f64, f64)> {
    let (iw, ih) = (size.0.max(1) as f32, size.1.max(1) as f32);
    let scale = if exact {
        1.0
    } else {
        (area.0 / iw).min(area.1 / ih)
    };
    if scale <= 0.0 {
        return None;
    }
    let (dw, dh) = (iw * scale, ih * scale);
    let (ox, oy) = ((area.0 - dw) / 2.0, (area.1 - dh) / 2.0);
    let (fx, fy) = ((x - ox) / dw, (y - oy) / dh);
    ((-0.02..=1.02).contains(&fx) && (-0.02..=1.02).contains(&fy))
        .then(|| (fx.clamp(0.0, 1.0) as f64, fy.clamp(0.0, 1.0) as f64))
}

/// PC/AT scan code set 1 for a Slint key text: (code, extended).
fn scancode(text: &str) -> Option<(u8, bool, bool)> {
    use slint::platform::Key;
    let mut chars = text.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    let special: &[(Key, u8, bool)] = &[
        (Key::Escape, 0x01, false),
        (Key::Backspace, 0x0E, false),
        (Key::Tab, 0x0F, false),
        (Key::Return, 0x1C, false),
        (Key::Control, 0x1D, false),
        (Key::ControlR, 0x1D, true),
        (Key::Shift, 0x2A, false),
        (Key::ShiftR, 0x36, false),
        (Key::Alt, 0x38, false),
        (Key::AltGr, 0x38, true),
        (Key::Space, 0x39, false),
        (Key::CapsLock, 0x3A, false),
        (Key::F1, 0x3B, false),
        (Key::F2, 0x3C, false),
        (Key::F3, 0x3D, false),
        (Key::F4, 0x3E, false),
        (Key::F5, 0x3F, false),
        (Key::F6, 0x40, false),
        (Key::F7, 0x41, false),
        (Key::F8, 0x42, false),
        (Key::F9, 0x43, false),
        (Key::F10, 0x44, false),
        (Key::F11, 0x57, false),
        (Key::F12, 0x58, false),
        (Key::Home, 0x47, true),
        (Key::UpArrow, 0x48, true),
        (Key::PageUp, 0x49, true),
        (Key::LeftArrow, 0x4B, true),
        (Key::RightArrow, 0x4D, true),
        (Key::End, 0x4F, true),
        (Key::DownArrow, 0x50, true),
        (Key::PageDown, 0x51, true),
        (Key::Insert, 0x52, true),
        (Key::Delete, 0x53, true),
        (Key::Meta, 0x5B, true),
    ];
    for &(k, code, ext) in special {
        if char::from(k) == c {
            return Some((code, ext, false));
        }
    }
    // Printable characters, US layout: (unshifted, shifted) per key.
    const KEYS: &[(u8, char, char)] = &[
        (0x02, '1', '!'),
        (0x03, '2', '@'),
        (0x04, '3', '#'),
        (0x05, '4', '$'),
        (0x06, '5', '%'),
        (0x07, '6', '^'),
        (0x08, '7', '&'),
        (0x09, '8', '*'),
        (0x0A, '9', '('),
        (0x0B, '0', ')'),
        (0x0C, '-', '_'),
        (0x0D, '=', '+'),
        (0x1A, '[', '{'),
        (0x1B, ']', '}'),
        (0x27, ';', ':'),
        (0x28, '\'', '"'),
        (0x29, '`', '~'),
        (0x2B, '\\', '|'),
        (0x33, ',', '<'),
        (0x34, '.', '>'),
        (0x35, '/', '?'),
    ];
    const LETTERS: &[u8; 26] = &[
        0x1E, 0x30, 0x2E, 0x20, 0x12, 0x21, 0x22, 0x23, 0x17, 0x24, 0x25, 0x26, 0x32, 0x31, 0x18,
        0x19, 0x10, 0x13, 0x1F, 0x14, 0x16, 0x2F, 0x11, 0x2D, 0x15, 0x2C,
    ];
    if c.is_ascii_lowercase() {
        return Some((LETTERS[(c as u8 - b'a') as usize], false, false));
    }
    if c.is_ascii_uppercase() {
        return Some((LETTERS[(c as u8 - b'A') as usize], false, true));
    }
    // Ctrl+letter arrives as a control character.
    if (1..=26).contains(&(c as u32)) && c != '\t' && c != '\r' && c != '\u{8}' {
        return Some((LETTERS[c as usize - 1], false, false));
    }
    KEYS.iter().find_map(|&(code, lo, hi)| {
        (c == lo)
            .then_some((code, false, false))
            .or((c == hi).then_some((code, false, true)))
    })
}

/// Converts host key events to guest scan codes. The host keyboard layout
/// is already applied to the text Slint delivers, so characters are typed
/// with the shift state they need on the guest's US layout.
#[derive(Default)]
struct KeyboardState {
    shift: bool,
    tapped: HashSet<String>,
}

impl KeyboardState {
    fn event(&mut self, text: &str, pressed: bool) -> Vec<u8> {
        let Some((code, ext, needs_shift)) = scancode(text) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let key = |out: &mut Vec<u8>, code: u8, ext: bool, down: bool| {
            if ext {
                out.push(0xE0);
            }
            out.push(if down { code } else { code | 0x80 });
        };
        let is_shift = code == 0x2A || code == 0x36;
        if is_shift {
            self.shift = pressed;
            key(&mut out, code, ext, pressed);
            return out;
        }
        let printable = !ext
            && text
                .chars()
                .next()
                .is_some_and(|c| !c.is_control() && c != ' ');
        if printable && needs_shift != self.shift {
            // Type it as a whole with the right shift state.
            if pressed {
                key(&mut out, 0x2A, false, needs_shift);
                key(&mut out, code, false, true);
                key(&mut out, code, false, false);
                key(&mut out, 0x2A, false, self.shift);
                self.tapped.insert(text.to_string());
            }
            return out;
        }
        if !pressed && self.tapped.remove(text) {
            return out;
        }
        key(&mut out, code, ext, pressed);
        out
    }
}

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    let (home, name) = parse_args()?;
    let manager = machine::machines(home)?;
    lang::load(manager.home());
    let cfg = machine::get(&manager, &name)?;
    let client = ViewerClient::connect(&manager.vm_dir(&cfg.name), Duration::from_millis(16))
        .with_context(|| tr!("'{}' non è in esecuzione", "'{}' is not running", cfg.name))?;

    let exchange = Exchange::start(AgentClient::connect(&manager.vm_dir(&cfg.name))?);

    let ui = VmWindow::new()?;
    lang::apply();
    ui.set_vm_name(cfg.name.as_str().into());
    ui.set_info(cfg.os_type.as_str().into());
    ui.set_message(tr!("Avvio in corso...", "Starting...").into());

    // Keys go to the guest as physical keys, before Slint sees them; the
    // text of the key is the fallback for those without a scan code.
    let sent = Rc::new(Cell::new(false));
    {
        let (client, sent, weak) = (client.clone(), sent.clone(), ui.as_weak());
        let mut keys = PhysicalKeys::default();
        let exchange = exchange.clone();
        ui.window().on_winit_window_event(move |_, event| {
            match event {
                WindowEvent::Focused(on) => exchange.set_focused(*on),
                WindowEvent::DroppedFile(path) => exchange.drop_file(path.clone()),
                _ => {}
            }
            let codes = match event {
                WindowEvent::Focused(false) => keys.release_all(),
                WindowEvent::KeyboardInput {
                    event,
                    is_synthetic,
                    ..
                } => {
                    sent.set(false);
                    let pressed = event.state == ElementState::Pressed;
                    let focused = weak.upgrade().is_some_and(|ui| ui.get_screen_focused());
                    let PhysicalKey::Code(key) = event.physical_key else {
                        return EventResult::Propagate;
                    };
                    // Keys held while the window gets the focus were not
                    // meant for the guest.
                    if pressed && (!focused || *is_synthetic) {
                        return EventResult::Propagate;
                    }
                    let host_key = pressed && keys.is_down(KeyCode::ControlRight);
                    if key == KeyCode::KeyF && host_key {
                        // The window's own shortcut.
                        sent.set(true);
                        return EventResult::Propagate;
                    }
                    if key == KeyCode::Delete && host_key {
                        client.push_scancodes(&CTRL_ALT_DEL);
                        sent.set(true);
                        return EventResult::Propagate;
                    }
                    let Some(codes) = keys.event(key, pressed) else {
                        return EventResult::Propagate;
                    };
                    sent.set(true);
                    codes
                }
                _ => return EventResult::Propagate,
            };
            if !codes.is_empty() {
                client.push_scancodes(&codes);
            }
            EventResult::Propagate
        });
    }
    {
        let client = client.clone();
        let keyboard = RefCell::new(KeyboardState::default());
        ui.on_key(move |text, pressed| {
            if sent.get() {
                return;
            }
            let codes = keyboard.borrow_mut().event(&text, pressed);
            if !codes.is_empty() {
                client.push_scancodes(&codes);
            }
        });
    }
    {
        let client = client.clone();
        ui.on_send_keys(move |combination| {
            client.push_scancodes(match combination {
                0 => &CTRL_ALT_DEL,
                1 => &[0x38, 0x0F, 0x8F, 0xB8], // Alt+Tab
                2 => &[0x38, 0x3E, 0xBE, 0xB8], // Alt+F4
                3 => &[0xE0, 0x5B, 0xE0, 0xDB], // Windows
                _ => &[0xE0, 0x2A, 0xE0, 0x37, 0xE0, 0xB7, 0xE0, 0xAA], // Print Screen
            });
        });
    }

    // Positions are mapped onto the guest screen as drawn (the image is
    // centred and scaled to fit the area, keeping its shape).
    let mouse = Rc::new(RefCell::new(MouseState::default()));
    let screen_size = Rc::new(Cell::new((640usize, 480usize)));
    {
        let (client, mouse, size) = (client.clone(), mouse.clone(), screen_size.clone());
        let weak = ui.as_weak();
        ui.on_pointer_moved(move |x, y, w, h| {
            let Some(ui) = weak.upgrade() else { return };
            let k = ui.window().scale_factor();
            let mut m = mouse.borrow_mut();
            m.pos = image_position((x * k, y * k), (w * k, h * k), size.get(), ui.get_exact());
            m.send(&client, 0);
        });
    }
    {
        let (client, mouse) = (client.clone(), mouse.clone());
        ui.on_pointer_button(move |button, pressed| {
            let bit = match button {
                0 => MOUSE_LEFT,
                1 => MOUSE_RIGHT,
                2 => MOUSE_MIDDLE,
                _ => return,
            };
            let mut m = mouse.borrow_mut();
            if pressed {
                m.buttons |= bit;
            } else {
                m.buttons &= !bit;
            }
            m.send(&client, 0);
        });
    }
    {
        let client = client.clone();
        ui.on_wheel(move |delta| {
            let mut m = mouse.borrow_mut();
            m.wheel_accum += delta;
            let clicks = (m.wheel_accum / WHEEL_STEP).trunc();
            if clicks != 0.0 {
                m.wheel_accum -= clicks * WHEEL_STEP;
                m.send(&client, clicks as i32);
            }
        });
    }
    let home = manager.home().to_path_buf();
    // Shown for a few seconds.
    let notice = Rc::new(RefCell::new(None::<(String, Instant)>));
    // The manager's "Visualizza": come to the front when asked.
    let show_request = manager.show_request_path(&cfg.name);
    let _ = std::fs::remove_file(&show_request);
    let manager = Rc::new(manager);
    ui.set_can_suspend(cardbox_arm::pc::is_pc(&cfg));
    {
        let (notice, cfg, manager) = (notice.clone(), cfg.clone(), manager.clone());
        ui.on_suspend(move || {
            let text = match machine::request_suspend(&manager, &cfg) {
                Ok(()) => tr!("Sospensione...", "Suspending..."),
                Err(e) => tr!("Impossibile sospendere: {e}", "Cannot suspend: {e}"),
            };
            *notice.borrow_mut() = Some((text, Instant::now()));
        });
    }
    let saved_state = manager.saved_state_path(&cfg.name);
    let suspend_error = manager.vm_dir(&cfg.name).join(machine::SUSPEND_ERROR);
    {
        let (notice, name) = (notice.clone(), cfg.name.clone());
        ui.on_power_off(move || {
            if let Err(e) = machine::request_stop(&manager, &name) {
                *notice.borrow_mut() = Some((
                    tr!("Impossibile spegnere: {e}", "Cannot power off: {e}"),
                    Instant::now(),
                ));
            }
        });
    }

    let timer = Timer::default();
    {
        let weak = ui.as_weak();
        let first = cfg.display.resolution.unwrap_or(Resolution::DEFAULT);
        let (mut placed, mut ticks, mut seq) = (false, 0u32, 0);
        let mut closing_at = None;
        let mut follow = cfg.display.auto_resize.then(|| Follow {
            area: (0, 0),
            since: Instant::now(),
            asked: None,
        });
        timer.start(TimerMode::Repeated, Duration::from_millis(16), move || {
            let Some(ui) = weak.upgrade() else { return };
            ticks = ticks.wrapping_add(1);
            if ticks % 64 == 0 {
                lang::follow(&home);
            }
            if ticks % 16 == 0 && std::fs::remove_file(&show_request).is_ok() {
                let _ = ui.window().show();
                ui.window().with_winit_window(|w| {
                    w.set_minimized(false);
                    w.set_visible(true);
                    w.focus_window();
                });
            }
            let mut shown = notice.borrow_mut();
            // The manager may have shown it already.
            if ticks % 16 == 8
                && let Ok(e) = std::fs::read_to_string(&suspend_error)
            {
                let _ = std::fs::remove_file(&suspend_error);
                let text = tr!("Impossibile sospendere: {e}", "Cannot suspend: {e}");
                *shown = Some((text, Instant::now()));
            }
            if let Some(text) = exchange.take_notice() {
                *shown = Some((text, Instant::now()));
            }
            shown.take_if(|(_, at)| at.elapsed() > Duration::from_secs(6));
            ui.set_notice(shown.as_ref().map_or("", |(text, _)| text).into());
            if !placed {
                placed = fit_window(&ui, first);
            }
            let s = client.screen.lock().unwrap();
            ui.set_hide_pointer(s.absolute);
            if s.closed {
                ui.set_running(false);
                let text = if saved_state.is_file() {
                    tr!("La macchina è sospesa.", "The machine is suspended.")
                } else {
                    tr!("La macchina si è spenta.", "The machine powered off.")
                };
                ui.set_message(text.into());
                let at =
                    *closing_at.get_or_insert_with(|| Instant::now() + Duration::from_millis(1500));
                if Instant::now() >= at {
                    let _ = ui.hide();
                }
                return;
            }
            if s.seq != seq && s.width > 0 {
                seq = s.seq;
                let mut buf = SharedPixelBuffer::<Rgb8Pixel>::new(s.width as u32, s.height as u32);
                buf.make_mut_bytes().copy_from_slice(&s.rgb);
                screen_size.set((s.width, s.height));
                ui.set_screen(Image::from_rgb8(buf));
                ui.set_message("".into());
            }
            drop(s);
            let k = ui.window().scale_factor();
            let area = (
                (ui.get_screen_width() * k).round() as u32,
                (ui.get_screen_height() * k).round() as u32,
            );
            if let Some(follow) = follow.as_mut().filter(|_| placed) {
                follow.update(area, &client);
            }
            let (w, h) = screen_size.get();
            ui.set_exact(fills((w as u32, h as u32), area));
        });
    }
    ui.run()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::platform::Key;

    #[test]
    fn the_guest_gets_sizes_it_accepts() {
        let size = |w, h| resolution_for((w, h)).to_string();
        assert_eq!(size(1285, 803), "1280x803");
        assert_eq!(size(100, 100), "640x480");
        assert_eq!(size(9000, 9000), "3840x2160");
    }

    #[test]
    fn a_picture_that_fills_the_window_is_not_scaled() {
        assert!(fills((1280, 800), (1283, 801)));
        assert!(!fills((1280, 800), (1288, 800)));
        assert!(!fills((1288, 800), (1287, 800)));
        // Pixel by pixel: the picture starts 3.5 pixels from the edge.
        let at = image_position((103.5, 100.0), (1287.0, 800.0), (1280, 800), true);
        assert_eq!(at, Some((100.0 / 1280.0, 0.125)));
    }

    #[test]
    fn pointer_mapping_letterboxed() {
        // 640x480 image in a 1000x480 area: 180 px bars on each side.
        assert_eq!(
            image_position((180.0, 0.0), (1000.0, 480.0), (640, 480), false),
            Some((0.0, 0.0))
        );
        assert_eq!(
            image_position((500.0, 240.0), (1000.0, 480.0), (640, 480), false),
            Some((0.5, 0.5))
        );
        assert_eq!(
            image_position((50.0, 240.0), (1000.0, 480.0), (640, 480), false),
            None
        );
    }

    #[test]
    fn letters_shift_and_extended_keys() {
        let mut k = KeyboardState::default();
        assert_eq!(k.event("a", true), [0x1E]);
        assert_eq!(k.event("a", false), [0x9E]);
        // '?' typed without shift held: shift is added around the key.
        assert_eq!(k.event("?", true), [0x2A, 0x35, 0xB5, 0xAA]);
        assert!(k.event("?", false).is_empty());
        // With shift held, 'A' is just the key.
        assert_eq!(k.event(&char::from(Key::Shift).to_string(), true), [0x2A]);
        assert_eq!(k.event("A", true), [0x1E]);
        // '1' while shift is held must be typed without it.
        assert_eq!(k.event("1", true), [0xAA, 0x02, 0x82, 0x2A]);
        assert_eq!(k.event(&char::from(Key::Shift).to_string(), false), [0xAA]);
        let up = char::from(Key::UpArrow).to_string();
        assert_eq!(k.event(&up, true), [0xE0, 0x48]);
        assert_eq!(k.event(&up, false), [0xE0, 0xC8]);
        assert_eq!(k.event("\n", true), [0x1C]);
    }

    /// A window without a screen, whose clock the test moves.
    struct TestPlatform {
        window: Rc<slint::platform::software_renderer::MinimalSoftwareWindow>,
        clock: Rc<Cell<Duration>>,
    }

    impl slint::platform::Platform for TestPlatform {
        fn create_window_adapter(
            &self,
        ) -> Result<Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Ok(self.window.clone())
        }
        fn duration_since_start(&self) -> Duration {
            self.clock.get()
        }
    }

    /// The bar of the window: menus, tooltip, and in full screen its
    /// coming and going. CARDBOX_TEST_SHOTS=folder keeps what it draws.
    #[test]
    fn command_bar() {
        use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
        use slint::platform::{PointerEventButton, WindowEvent};
        use slint::{LogicalPosition, Rgb8Pixel, SharedPixelBuffer};

        const W: u32 = 800;
        const H: u32 = 500;
        let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        let clock = Rc::new(Cell::new(Duration::ZERO));
        slint::platform::set_platform(Box::new(TestPlatform {
            window: window.clone(),
            clock: clock.clone(),
        }))
        .unwrap();
        let ui = VmWindow::new().unwrap();
        slint::select_bundled_translation("it").unwrap();
        ui.set_info("Windows 11 (x64)".into());
        ui.show().unwrap();
        window.set_size(slint::PhysicalSize::new(W, H));

        let wait = |ms: u64| {
            for _ in 0..ms / 10 {
                clock.set(clock.get() + Duration::from_millis(10));
                slint::platform::update_timers_and_animations();
            }
        };
        let move_to = |x: f32, y: f32| {
            window
                .dispatch_event_with_result(WindowEvent::PointerMoved {
                    position: LogicalPosition::new(x, y),
                })
                .unwrap();
        };
        let click = |x: f32, y: f32| {
            move_to(x, y);
            let (position, button) = (LogicalPosition::new(x, y), PointerEventButton::Left);
            window
                .dispatch_event_with_result(WindowEvent::PointerPressed { position, button })
                .unwrap();
            wait(30);
            window
                .dispatch_event_with_result(WindowEvent::PointerReleased { position, button })
                .unwrap();
            wait(300);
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
            buffer.as_bytes().to_vec()
        };
        // Something is drawn over the black screen between two heights.
        let drawn = |shot: &[u8], y: std::ops::Range<usize>| {
            let row = W as usize * 3;
            shot[y.start * row..y.end * row].iter().any(|&b| b > 0x20)
        };

        let calls = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let log = |name: &'static str| {
            let calls = calls.clone();
            move || calls.borrow_mut().push(name.into())
        };
        ui.on_power_off(log("power off"));
        {
            let calls = calls.clone();
            ui.on_send_keys(move |n| calls.borrow_mut().push(format!("keys {n}")));
        }
        {
            let calls = calls.clone();
            ui.on_pointer_button(move |_, down| {
                if down {
                    calls.borrow_mut().push("guest click".into());
                }
            });
        }
        let called = || std::mem::take(&mut *calls.borrow_mut());

        wait(100);
        // Keys and power have a menu (50 px), full screen has not (36).
        let (keys, full, power) = (353.0, 398.0, 447.0);
        assert!(!drawn(&draw("bar"), 60..450));
        // Resting on a button tells what it does.
        move_to(keys, 22.0);
        wait(700);
        assert!(drawn(&draw("tooltip"), 45..80));
        move_to(400.0, 300.0);
        wait(100);
        assert!(!drawn(&draw("away"), 60..450));
        // Menus: a row acts and closes; a click elsewhere only closes.
        click(keys, 22.0);
        assert!(drawn(&draw("keys"), 60..200));
        click(keys, 70.0);
        assert_eq!(called(), ["keys 0"]);
        assert!(!drawn(&draw("keys-closed"), 90..450));
        click(power, 22.0);
        assert!(drawn(&draw("power"), 60..200));
        // An open window changes language at once.
        let italian = draw("power");
        slint::select_bundled_translation("en").unwrap();
        assert!(italian != draw("power-english"));
        click(100.0, 400.0);
        assert!(called().is_empty());
        assert!(!drawn(&draw("power-closed"), 90..450));
        click(keys, 22.0);
        draw("keys-english");
        click(100.0, 400.0);
        click(power, 22.0);
        click(power, 75.0);
        assert_eq!(called(), ["power off"]);
        click(100.0, 400.0);
        assert_eq!(called(), ["guest click"]);

        // Full screen: the bar shows for a moment, then leaves the screen
        // to the guest until the pointer rests on the top edge.
        click(full, 22.0);
        assert!(ui.window().is_fullscreen());
        assert!(drawn(&draw("full"), 0..60));
        move_to(400.0, 300.0);
        wait(1500);
        assert!(!drawn(&draw("full-hidden"), 0..500));
        move_to(400.0, 1.0);
        wait(100);
        move_to(400.0, 100.0);
        wait(600);
        assert!(!drawn(&draw("full-crossed"), 0..500));
        move_to(400.0, 1.0);
        wait(600);
        assert!(drawn(&draw("full-revealed"), 0..60));
        click(power, 29.0);
        move_to(power, 90.0);
        wait(2000);
        assert!(
            drawn(&draw("full-menu"), 0..200),
            "an open menu keeps the bar"
        );
        click(100.0, 400.0);
        wait(1500);
        assert!(!drawn(&draw("full-left"), 0..500));
        move_to(400.0, 1.0);
        wait(600);
        click(full, 29.0);
        assert!(!ui.window().is_fullscreen());
        assert!(called().is_empty());
    }
}
