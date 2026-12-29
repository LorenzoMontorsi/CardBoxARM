//! Publishes the screen of a machine to its window, which is another process:
//! the server side of the protocol that `remote.rs` describes.

use super::ArmScreen;
use crate::agent::AgentLink;
use crate::remote::{
    AGENT_CONNECTED, AGENT_TO_GUEST, FLAG_ABSOLUTE, MAX_DATA, SCREEN_HEIGHT, SCREEN_WIDTH,
    TOKEN_LEN, VIEWER_FILE,
};
use cardbox_core::Resolution;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The screen, the keyboard and the pointer of a machine.
pub trait GuestScreen: Send + Sync {
    /// Draws the screen as RGB; returns its width and height, or None while
    /// the guest shows nothing.
    fn render(&self, rgb: &mut Vec<u8>) -> Option<(usize, usize)>;
    /// Asks the guest for another size, which it may refuse.
    fn resize(&self, size: Resolution);
    /// PC scan codes, set 1.
    fn push_scancodes(&self, codes: &[u8]);
    /// See [`ArmScreen::pointer`].
    fn pointer(&self, x: f64, y: f64, buttons: u8, wheel: i32);
    /// The guest follows the pointer of the host exactly.
    fn follows_pointer(&self) -> bool;
    /// The pointer of the host is now there, but did not move: only for a
    /// relative mouse.
    fn warp_to(&self, _x: f64, _y: f64) {}
}

impl GuestScreen for ArmScreen {
    fn render(&self, rgb: &mut Vec<u8>) -> Option<(usize, usize)> {
        self.render(rgb)
    }
    fn resize(&self, size: Resolution) {
        self.resize(size);
    }
    fn push_scancodes(&self, codes: &[u8]) {
        self.push_scancodes(codes);
    }
    fn pointer(&self, x: f64, y: f64, buttons: u8, wheel: i32) {
        self.pointer(x, y, buttons, wheel);
    }
    fn follows_pointer(&self) -> bool {
        self.follows_pointer()
    }
}

/// The screen of the machine that runs now (another one after a reset).
pub type ArmScreens = Arc<Mutex<Option<Arc<dyn GuestScreen>>>>;

/// Tells the agent in the guest what changed in the [`AgentLink`].
pub type AgentSync = Arc<dyn Fn() + Send + Sync>;

/// The agent in the guest: what it shares outlives a reset, its port does not.
#[derive(Clone, Default)]
pub struct ArmAgent {
    pub link: Arc<AgentLink>,
    pub port: Arc<Mutex<Option<AgentSync>>>,
}

impl ArmAgent {
    fn sync(&self) {
        if self.link.pending()
            && let Some(sync) = self.port.lock().unwrap().clone()
        {
            sync();
        }
    }
}

/// Publishes the machine while alive.
pub struct ArmViewer {
    file: PathBuf,
}

impl Drop for ArmViewer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.file);
    }
}

impl ArmViewer {
    /// Listens on the loopback interface; the port and the secret that opens
    /// it go in a file of `dir` that only its owner can read.
    pub fn start(dir: &Path, screens: ArmScreens, agent: ArmAgent) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let port = listener.local_addr()?.port();
        let mut random = [0; TOKEN_LEN / 2];
        File::open("/dev/urandom")?.read_exact(&mut random)?;
        let token: String = random.iter().map(|b| format!("{b:02x}")).collect();

        let file = dir.join(VIEWER_FILE);
        // A file left behind could have other permissions.
        let _ = std::fs::remove_file(&file);
        File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&file)?
            .write_all(format!("{port} {token}\n").as_bytes())?;
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (screens, agent, token) = (screens.clone(), agent.clone(), token.clone());
                std::thread::spawn(move || {
                    let _ = serve(stream, &screens, &agent, &token);
                });
            }
        });
        Ok(ArmViewer { file })
    }
}

fn read<const N: usize>(r: &mut impl Read) -> io::Result<[u8; N]> {
    let mut b = [0; N];
    r.read_exact(&mut b)?;
    Ok(b)
}

fn read_data(r: &mut impl Read) -> io::Result<Vec<u8>> {
    let len = u32::from_le_bytes(read(r)?) as usize;
    if len > MAX_DATA {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut data = vec![0; len];
    r.read_exact(&mut data)?;
    Ok(data)
}

fn serve(stream: TcpStream, screens: &ArmScreens, agent: &ArmAgent, token: &str) -> io::Result<()> {
    stream.set_nodelay(true)?;
    let mut r = BufReader::new(stream.try_clone()?);
    let mut w = BufWriter::new(stream);
    if read::<TOKEN_LEN>(&mut r)? != token.as_bytes() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let (mut rgb, mut sent) = (Vec::new(), (0, 0, Vec::new()));
    loop {
        let [request] = read(&mut r)?;
        let screen = screens.lock().unwrap().clone();
        match request {
            b'F' => {
                let absolute = screen.as_ref().is_some_and(|s| s.follows_pointer());
                let flags = if absolute { FLAG_ABSOLUTE } else { 0 };
                let size = screen.and_then(|s| s.render(&mut rgb));
                match size {
                    Some((width, height))
                        if (sent.0, sent.1) != (width, height) || sent.2 != rgb =>
                    {
                        w.write_all(&[b'G', flags])?;
                        w.write_all(&(width as u32).to_le_bytes())?;
                        w.write_all(&(height as u32).to_le_bytes())?;
                        w.write_all(&rgb)?;
                        (sent.0, sent.1) = (width, height);
                        std::mem::swap(&mut sent.2, &mut rgb);
                    }
                    _ => w.write_all(&[b'S', flags])?,
                }
                w.flush()?;
            }
            b'K' => {
                let [count] = read(&mut r)?;
                let mut codes = vec![0; count as usize];
                r.read_exact(&mut codes)?;
                if let Some(s) = screen {
                    s.push_scancodes(&codes);
                }
            }
            b'P' => {
                let x = f64::from_le_bytes(read(&mut r)?);
                let y = f64::from_le_bytes(read(&mut r)?);
                let [buttons] = read(&mut r)?;
                let wheel = i32::from_le_bytes(read(&mut r)?);
                if let Some(s) = screen {
                    s.pointer(x, y, buttons, wheel);
                }
            }
            b'R' => {
                let width = u16::from_le_bytes(read(&mut r)?);
                let height = u16::from_le_bytes(read(&mut r)?);
                if !SCREEN_WIDTH.contains(&width) || !SCREEN_HEIGHT.contains(&height) {
                    return Err(io::ErrorKind::InvalidData.into());
                }
                let size = Resolution { width, height };
                if let Some(s) = screen {
                    s.resize(size);
                }
                agent.link.set_monitor(size);
                agent.sync();
            }
            b'A' => {
                let link = &agent.link;
                let mut flags = 0;
                if link.connected() {
                    flags |= AGENT_CONNECTED;
                }
                if link.mode().to_guest() {
                    flags |= AGENT_TO_GUEST;
                }
                let (kind, data) = if let Some(text) = link.take_received() {
                    (b'T', text.into_bytes())
                } else {
                    link.take_received_image()
                        .map_or((b'N', Vec::new()), |image| (b'B', image))
                };
                w.write_all(&[flags, kind])?;
                w.write_all(&(data.len() as u32).to_le_bytes())?;
                w.write_all(&data)?;
                w.flush()?;
                agent.sync();
            }
            b'T' => {
                if let Ok(text) = String::from_utf8(read_data(&mut r)?) {
                    agent.link.offer(&text);
                    agent.sync();
                }
            }
            b'B' => {
                agent.link.offer_image(&read_data(&mut r)?);
                agent.sync();
            }
            b'D' => {
                let path = PathBuf::from(OsString::from_vec(read_data(&mut r)?));
                match (path.file_name(), std::fs::metadata(&path)) {
                    (Some(name), Ok(file)) if file.is_file() => {
                        let name = name.to_string_lossy().into_owned();
                        agent.link.send_file_on_disk(&name, path, file.len());
                        agent.sync();
                    }
                    (_, r) => log::warn!("dropped file {}: {r:?}", path.display()),
                }
            }
            b'W' => {
                let x = f64::from_le_bytes(read(&mut r)?);
                let y = f64::from_le_bytes(read(&mut r)?);
                if let Some(s) = screen {
                    s.warp_to(x, y);
                }
            }
            _ => return Err(io::ErrorKind::InvalidData.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::{AgentClient, ViewerClient};
    use cardbox_core::ClipboardMode;
    use std::time::Duration;

    #[test]
    fn the_viewer_connects() {
        let dir = tempfile::tempdir().unwrap();
        let server =
            ArmViewer::start(dir.path(), ArmScreens::default(), ArmAgent::default()).unwrap();
        let client = ViewerClient::connect(dir.path(), Duration::from_millis(5)).unwrap();
        client.push_scancodes(&[0x1E, 0x9E]);
        client.warp_to(0.5, 0.5);
        client.resize(Resolution::DEFAULT);
        client.pointer(0.5, 0.5, 1, 0);
        std::thread::sleep(Duration::from_millis(100));
        assert!(!client.screen.lock().unwrap().closed);
        drop(server);
        assert!(!dir.path().join(VIEWER_FILE).exists());
    }

    #[test]
    fn the_clipboard_and_files_cross() {
        let dir = tempfile::tempdir().unwrap();
        let agent = ArmAgent::default();
        agent.link.set_mode(ClipboardMode::ToGuest);
        let _server = ArmViewer::start(dir.path(), ArmScreens::default(), agent.clone()).unwrap();
        let mut client = AgentClient::connect(dir.path()).unwrap();
        let news = client.poll().unwrap();
        assert!(!news.connected && news.to_guest && news.text.is_none() && news.image.is_none());
        client.offer_text("ciao").unwrap();
        client.offer_image(b"BM").unwrap();
        client.send_file(&dir.path().join(VIEWER_FILE)).unwrap();
        // A folder is refused, and the connection goes on.
        client.send_file(dir.path()).unwrap();
        assert!(client.poll().is_ok());
    }

    #[test]
    fn a_wrong_token_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let _server =
            ArmViewer::start(dir.path(), ArmScreens::default(), ArmAgent::default()).unwrap();
        let text = std::fs::read_to_string(dir.path().join(VIEWER_FILE)).unwrap();
        let port: u16 = text.split(' ').next().unwrap().parse().unwrap();
        let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(&[b'0'; TOKEN_LEN]).unwrap();
        let _ = s.write_all(b"F");
        assert!(!matches!(s.read(&mut [0; 2]), Ok(1..)));
    }
}
