//! The CD of Windows asks for a key to start, for five seconds, and the
//! machine is left with nothing to boot if none comes. It gets to ask only
//! if the disks have no system yet or the CD was chosen, so the answer is
//! always yes.

use cardbox_vmm::machine_arm::viewer::ArmScreens;
use std::io::{self, Write};
use std::time::Duration;

/// UEFI firmware writes this on the serial port before it starts something,
/// then what; the question itself is only on the screen.
const STARTING: &str = "BdsDxe: starting Boot";
/// The system on the disk, once installed.
const INSTALLED: &str = "Windows Boot Manager";
/// The space bar, pressed and released.
const SPACE: [u8; 2] = [0x39, 0xB9];
/// For how many seconds: the question comes a while later, but the installer,
/// which listens to the keyboard too, must not hear it. Both take longer on
/// processors that are translated.
pub const SECONDS_ARM: u32 = 8;
pub const SECONDS_PC: u32 = 15;

/// The serial port of a machine for Windows, on its way to `out`.
pub struct CdPrompt<W> {
    out: W,
    answer: Box<dyn FnMut() + Send>,
    line: Vec<u8>,
}

impl<W: Write> CdPrompt<W> {
    pub fn new(out: W, screens: ArmScreens, seconds: u32) -> Self {
        Self::with_answer(out, move || {
            let screens = screens.clone();
            // Not from here: this is a processor of the machine, busy with
            // its serial port.
            std::thread::spawn(move || {
                for _ in 0..seconds {
                    std::thread::sleep(Duration::from_secs(1));
                    let screen = screens.lock().unwrap().clone();
                    if let Some(screen) = screen {
                        screen.push_scancodes(&SPACE);
                    }
                }
            });
        })
    }

    fn with_answer(out: W, answer: impl FnMut() + Send + 'static) -> Self {
        CdPrompt {
            out,
            answer: Box::new(answer),
            line: Vec::new(),
        }
    }
}

impl<W: Write> Write for CdPrompt<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let n = self.out.write(data)?;
        for &b in &data[..n] {
            if b != b'\n' {
                // The rest of a line this long is of no interest.
                if self.line.len() < 4096 {
                    self.line.push(b);
                }
                continue;
            }
            let line = String::from_utf8_lossy(&self.line);
            if line.contains(STARTING) && !line.contains(INSTALLED) {
                (self.answer)();
            }
            self.line.clear();
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[test]
    fn answers_when_the_cd_starts() {
        let count = Arc::new(AtomicU32::new(0));
        let mut port = {
            let count = count.clone();
            CdPrompt::with_answer(Vec::new(), move || {
                count.fetch_add(1, Ordering::SeqCst);
            })
        };
        // Byte by byte, as it comes.
        let mut says = |text: &str| {
            for b in text.bytes() {
                port.write_all(&[b]).unwrap();
            }
            count.swap(0, Ordering::SeqCst)
        };
        assert_eq!(
            says("\x1b[2JBdsDxe: loading Boot0002 \"UEFI CD-ROM\"\r\n"),
            0
        );
        assert_eq!(
            says("BdsDxe: starting Boot0002 \"UEFI CD-ROM\" from Pci\r\n"),
            1
        );
        assert_eq!(
            says("BdsDxe: starting Boot0004 \"Windows Boot Manager\"\r\n"),
            0
        );
        assert!(port.out.starts_with(b"\x1b[2JBdsDxe"));
    }
}
