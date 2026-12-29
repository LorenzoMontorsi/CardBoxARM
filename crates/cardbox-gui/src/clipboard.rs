//! What the window and the agent in the guest exchange: copied text and
//! pictures, and files dropped on the window.
//!
//! The clipboard may hold much, and the machine may take its time: all this
//! happens on a thread of its own.

use crate::bmp;
use crate::lang::tr;
use cardbox_vmm::remote::AgentClient;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const PERIOD: Duration = Duration::from_millis(250);

#[derive(Clone)]
pub struct Exchange {
    dropped: Sender<PathBuf>,
    focused: Arc<AtomicBool>,
    notice: Arc<Mutex<Option<String>>>,
}

impl Exchange {
    /// Goes on until the machine or the window stops.
    pub fn start(client: AgentClient) -> Self {
        let (dropped, files) = channel();
        let me = Exchange {
            dropped,
            focused: Arc::default(),
            notice: Arc::default(),
        };
        let (focused, notice) = (me.focused.clone(), me.notice.clone());
        std::thread::spawn(move || {
            if let Err(e) = run(client, &files, &focused, &notice) {
                log::debug!("agent: {e}");
            }
        });
        me
    }

    /// The guest hears of what the host copies only when the window has the
    /// keyboard.
    pub fn set_focused(&self, on: bool) {
        self.focused.store(on, Ordering::Relaxed);
    }

    pub fn drop_file(&self, path: PathBuf) {
        let _ = self.dropped.send(path);
    }

    /// Something to tell who uses the window.
    pub fn take_notice(&self) -> Option<String> {
        self.notice.lock().unwrap().take()
    }
}

/// What the clipboard held when last seen or set: it is news only once.
#[derive(Clone, PartialEq, Eq)]
enum Content {
    Text(String),
    /// A fingerprint.
    Picture(u64),
}

fn run(
    mut client: AgentClient,
    files: &Receiver<PathBuf>,
    focused: &AtomicBool,
    notice: &Mutex<Option<String>>,
) -> io::Result<()> {
    let mut clipboard = arboard::Clipboard::new()
        .inspect_err(|e| log::warn!("clipboard: {e}"))
        .ok();
    let mut last = None;
    let mut had_focus = false;
    loop {
        let dropped = match files.recv_timeout(PERIOD) {
            Ok(path) => Some(path),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        let news = client.poll()?;
        if let Some(path) = dropped {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let text = if path.is_dir() {
                tr!(
                    "Le cartelle non si trascinano: usa le cartelle condivise.",
                    "Folders cannot be dropped: use the shared folders."
                )
            } else if !news.connected {
                tr!(
                    "Per ricevere i file trascinati servono le Guest Additions.",
                    "Dropped files need the Guest Additions in the machine."
                )
            } else {
                client.send_file(&path)?;
                tr!(
                    "Invio «{name}» alla macchina...",
                    "Sending “{name}” to the machine..."
                )
            };
            *notice.lock().unwrap() = Some(text);
        }
        let Some(clipboard) = &mut clipboard else {
            continue;
        };
        if let Some(text) = news.text {
            match clipboard.set_text(text.clone()) {
                Ok(()) => last = Some(Content::Text(text)),
                Err(e) => log::warn!("clipboard: {e}"),
            }
        }
        if let Some((w, h, rgba)) = news.image.as_deref().and_then(bmp::decode) {
            let key = fingerprint(w as usize, h as usize, &rgba);
            let image = arboard::ImageData {
                width: w as usize,
                height: h as usize,
                bytes: rgba.into(),
            };
            match clipboard.set_image(image) {
                Ok(()) => last = Some(Content::Picture(key)),
                Err(e) => log::warn!("clipboard: {e}"),
            }
        }
        if !news.connected || !news.to_guest {
            // An agent that comes back must hear again.
            (last, had_focus) = (None, false);
            continue;
        }
        // Copying happens elsewhere: the clipboard may differ on return.
        let focus = focused.load(Ordering::Relaxed);
        if focus && !had_focus {
            offer(&mut client, clipboard, &mut last)?;
        }
        had_focus = focus;
    }
}

/// Offers the clipboard to the guest; text wins if there is a picture too.
fn offer(
    client: &mut AgentClient,
    clipboard: &mut arboard::Clipboard,
    last: &mut Option<Content>,
) -> io::Result<()> {
    // Nothing there is not an error.
    if let Some(text) = clipboard.get_text().ok().filter(|t| !t.is_empty()) {
        let content = Some(Content::Text(text.clone()));
        if *last != content {
            client.offer_text(&text)?;
            *last = content;
        }
    } else if let Ok(image) = clipboard.get_image() {
        let content = Some(Content::Picture(fingerprint(
            image.width,
            image.height,
            &image.bytes,
        )));
        if *last != content {
            client.offer_image(&bmp::encode(
                image.width as u32,
                image.height as u32,
                &image.bytes,
            ))?;
            *last = content;
        }
    }
    Ok(())
}

/// FNV-1a.
fn fingerprint(width: usize, height: usize, rgba: &[u8]) -> u64 {
    let size = [width.to_le_bytes(), height.to_le_bytes()].concat();
    size.iter()
        .chain(rgba)
        .fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
            (h ^ b as u64).wrapping_mul(0x100_0000_01b3)
        })
}
