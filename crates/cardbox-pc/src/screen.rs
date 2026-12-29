//! The screen, the keyboard and the pointer of a machine for its window.

use crate::devices::i8042::I8042;
use crate::firmware::vga_font;
use crate::machine::{Display, Machine, Pointer};
use cardbox_core::Resolution;
use cardbox_vmm::machine_arm::viewer::GuestScreen;
use std::time::{Duration, Instant};

pub struct PcScreen {
    display: Display,
    pointer: Pointer,
    keyboard: I8042,
    font: &'static [u8],
    /// The cursor and the text that blinks go by it.
    start: Instant,
}

impl PcScreen {
    pub fn new(machine: &Machine) -> Self {
        PcScreen {
            display: machine.display(),
            pointer: machine.pointer(),
            keyboard: machine.keyboard(),
            font: vga_font().unwrap_or_default(),
            start: Instant::now(),
        }
    }
}

impl GuestScreen for PcScreen {
    fn render(&self, rgb: &mut Vec<u8>) -> Option<(usize, usize)> {
        render_rgb(&self.display, self.font, self.start.elapsed(), rgb)
    }
    fn resize(&self, size: Resolution) {
        if let Some(gpu) = self.display.gpu() {
            gpu.set_screen(size);
        }
    }
    fn push_scancodes(&self, codes: &[u8]) {
        self.keyboard.push_scancodes(codes);
    }
    fn pointer(&self, x: f64, y: f64, buttons: u8, wheel: i32) {
        self.pointer.update(x, y, buttons, wheel);
    }
    fn follows_pointer(&self) -> bool {
        self.pointer.absolute()
    }
    fn warp_to(&self, x: f64, y: f64) {
        self.pointer.warp_to(x, y);
    }
}

/// Draws the screen as RGB: text with the 8x16 VGA `font`, or the
/// graphics mode. Returns its size, or None in a mode that cannot be shown.
fn render_rgb(
    display: &Display,
    font: &[u8],
    at: Duration,
    rgb: &mut Vec<u8>,
) -> Option<(usize, usize)> {
    let Some(screen) = display.text_screen() else {
        let mode = display.render_graphics(rgb)?;
        return Some((mode.width, mode.height));
    };
    let (palette, blink_enabled) = display.text_palette();
    let phase = (at.as_millis() / 270) % 2 == 0;
    let (w, h) = (screen.cols * 8, screen.rows * 16);
    rgb.clear();
    rgb.resize(w * h * 3, 0);
    let color = |c: u32| [(c >> 16) as u8, (c >> 8) as u8, c as u8];
    for row in 0..screen.rows {
        for col in 0..screen.cols {
            let cell = screen.cells[row * screen.cols + col];
            let ch = (cell & 0xFF) as usize;
            let attr = (cell >> 8) as u8;
            let fg = color(palette[(attr & 0x0F) as usize]);
            let (bg, blink) = if blink_enabled {
                (attr >> 4 & 7, attr & 0x80 != 0)
            } else {
                (attr >> 4, false)
            };
            let bg = color(palette[bg as usize]);
            let hidden = blink && !phase;
            let cursor = screen.cursor == Some((col, row)) && phase;
            for y in 0..16 {
                let bits = font.get(ch * 16 + y).copied().unwrap_or(0);
                let line = &mut rgb[((row * 16 + y) * w + col * 8) * 3..][..24];
                for x in 0..8 {
                    let on = (bits >> (7 - x)) & 1 != 0 && !hidden;
                    let c = if on || (cursor && y >= 14) { fg } else { bg };
                    line[x * 3..x * 3 + 3].copy_from_slice(&c);
                }
            }
        }
    }
    Some((w, h))
}
