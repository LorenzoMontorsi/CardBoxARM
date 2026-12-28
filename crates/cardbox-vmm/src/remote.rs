//! Viewing a machine: machines have no window of their own.
//!
//! A running machine publishes its screen and takes
//! keyboard and pointer input on a TCP port of the loopback interface. The
//! port and a random token go in a file in the machine's folder, readable
//! by its owner only: a viewer (the window, `cardbox_arm-window`) proves it
//! read that file by sending the token first.
//!
//! The protocol is a request/reply exchange, little-endian:
//!
//! | client → server                         | reply                       |
//! |-----------------------------------------|-----------------------------|
//! | token (32 bytes), once                  | none                        |
//! | `F`                                     | `S` flags, or `G` flags w h RGB |
//! | `K` n codes\[n\]                        | none                        |
//! | `P` x:f64 y:f64 buttons:u8 wheel:i32    | none                        |
//! | `W` x:f64 y:f64                         | none                        |
//! | `R` width:u16 height:u16                | none                        |
//! | `A`                                     | flags kind len data         |
//! | `T` len text, `B` len picture           | none                        |
//! | `D` len path                            | none                        |
//!
//! `A` asks for the news of the agent in the guest: `flags` bit 0 means that
//! it runs, bit 1 that the guest may have the clipboard of the host; `kind`
//! is `T` (text) or `B` (BMP picture) if the guest copied something, else `N`.
//! `R` asks the guest for a screen of another size.
//! `T` and `B` offer the clipboard to the guest, `D` sends it a file.
//!
//! `flags` of `F`, bit 0: the guest follows the host pointer exactly (USB tablet).
//!
//! This is the side of the viewer; the other is `machine_arm::viewer`.

use cardbox_core::Resolution;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::ops::RangeInclusive;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Name of the file, in the machine's folder, that tells where to connect.
pub const VIEWER_FILE: &str = ".viewer";

pub(crate) const TOKEN_LEN: usize = 32;
pub(crate) const FLAG_ABSOLUTE: u8 = 1;
pub(crate) const AGENT_CONNECTED: u8 = 1;
pub(crate) const AGENT_TO_GUEST: u8 = 2;
/// Longest text or picture, in bytes.
pub(crate) const MAX_DATA: usize = 65 << 20;
/// Sizes that a window may ask for.
pub const SCREEN_WIDTH: RangeInclusive<u16> = 640..=3840;
pub const SCREEN_HEIGHT: RangeInclusive<u16> = 480..=2160;
/// Larger screens are refused (a corrupt reply, not a real mode).
const MAX_PIXELS: usize = 8192 * 8192;

/// Opens a connection to the machine whose folder is `dir`.
fn connect(dir: &Path) -> io::Result<TcpStream> {
    let text = std::fs::read_to_string(dir.join(VIEWER_FILE))?;
    let (port, token) = text
        .trim()
        .split_once(' ')
        .and_then(|(p, t)| Some((p.parse::<u16>().ok()?, t)))
        .filter(|(_, t)| t.len() == TOKEN_LEN)
        .ok_or(io::ErrorKind::InvalidData)?;
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))?;
    stream.set_nodelay(true)?;
    stream.write_all(token.as_bytes())?;
    Ok(stream)
}

/// What the agent in the guest has to say.
#[derive(Debug, Default)]
pub struct AgentNews {
    /// It runs.
    pub connected: bool,
    /// It may have what the host copies.
    pub to_guest: bool,
    /// Copied in the guest.
    pub text: Option<String>,
    /// The same, as a BMP file.
    pub image: Option<Vec<u8>>,
}

/// A connection to the agent in the guest, through the machine.
pub struct AgentClient(TcpStream);

impl AgentClient {
    pub fn connect(dir: &Path) -> io::Result<Self> {
        connect(dir).map(AgentClient)
    }

    pub fn poll(&mut self) -> io::Result<AgentNews> {
        self.0.write_all(b"A")?;
        let mut head = [0u8; 6];
        self.0.read_exact(&mut head)?;
        let len = u32::from_le_bytes(head[2..].try_into().unwrap()) as usize;
        if len > MAX_DATA {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut data = vec![0; len];
        self.0.read_exact(&mut data)?;
        let mut news = AgentNews {
            connected: head[0] & AGENT_CONNECTED != 0,
            to_guest: head[0] & AGENT_TO_GUEST != 0,
            ..Default::default()
        };
        match head[1] {
            b'T' => news.text = String::from_utf8(data).ok(),
            b'B' => news.image = Some(data),
            _ => {}
        }
        Ok(news)
    }

    pub fn offer_text(&mut self, text: &str) -> io::Result<()> {
        self.send(b'T', text.as_bytes())
    }

    pub fn offer_image(&mut self, bmp: &[u8]) -> io::Result<()> {
        self.send(b'B', bmp)
    }

    /// The machine reads the file as it sends it.
    pub fn send_file(&mut self, path: &Path) -> io::Result<()> {
        self.send(b'D', path.as_os_str().as_encoded_bytes())
    }

    /// Too much data is not sent.
    fn send(&mut self, kind: u8, data: &[u8]) -> io::Result<()> {
        if data.len() > MAX_DATA {
            return Ok(());
        }
        self.0.write_all(&[kind])?;
        self.0.write_all(&(data.len() as u32).to_le_bytes())?;
        self.0.write_all(data)
    }
}

/// The screen last received by a viewer.
#[derive(Default)]
pub struct RemoteScreen {
    pub width: usize,
    pub height: usize,
    pub rgb: Vec<u8>,
    /// Goes up with every new picture.
    pub seq: u64,
    pub absolute: bool,
    /// The connection ended (the machine stopped).
    pub closed: bool,
}

/// A viewer connected to a machine that runs in another process.
pub struct ViewerClient {
    stream: Mutex<BufWriter<TcpStream>>,
    pub screen: Arc<Mutex<RemoteScreen>>,
}

impl ViewerClient {
    /// Connects to the machine whose folder is `dir`, and keeps fetching
    /// its screen about every `period`.
    pub fn connect(dir: &Path, period: Duration) -> io::Result<Arc<Self>> {
        let stream = connect(dir)?;
        let reader = stream.try_clone()?;
        let w = BufWriter::new(stream);
        let me = Arc::new(Self {
            stream: Mutex::new(w),
            screen: Default::default(),
        });
        let weak = Arc::downgrade(&me);
        std::thread::spawn(move || {
            let mut r = BufReader::new(reader);
            let mut buf = Vec::new();
            while let Some(me) = weak.upgrade() {
                if me.fetch(&mut r, &mut buf).is_err() {
                    me.screen.lock().unwrap().closed = true;
                    break;
                }
                drop(me);
                std::thread::sleep(period);
            }
        });
        Ok(me)
    }

    fn fetch(&self, r: &mut impl Read, buf: &mut Vec<u8>) -> io::Result<()> {
        self.send(&[b'F'])?;
        let mut head = [0u8; 2];
        r.read_exact(&mut head)?;
        let absolute = head[1] & FLAG_ABSOLUTE != 0;
        if head[0] == b'S' {
            self.screen.lock().unwrap().absolute = absolute;
            return Ok(());
        }
        let mut size = [0u8; 8];
        r.read_exact(&mut size)?;
        let width = u32::from_le_bytes(size[..4].try_into().unwrap()) as usize;
        let height = u32::from_le_bytes(size[4..].try_into().unwrap()) as usize;
        if head[0] != b'G' || width * height > MAX_PIXELS {
            return Err(io::ErrorKind::InvalidData.into());
        }
        buf.resize(width * height * 3, 0);
        r.read_exact(buf)?;
        let mut s = self.screen.lock().unwrap();
        (s.width, s.height, s.absolute) = (width, height, absolute);
        std::mem::swap(&mut s.rgb, buf);
        s.seq += 1;
        Ok(())
    }

    fn send(&self, data: &[u8]) -> io::Result<()> {
        let mut w = self.stream.lock().unwrap();
        w.write_all(data)?;
        w.flush()
    }

    pub fn push_scancodes(&self, codes: &[u8]) {
        for chunk in codes.chunks(255) {
            let mut m = vec![b'K', chunk.len() as u8];
            m.extend_from_slice(chunk);
            let _ = self.send(&m);
        }
    }

    pub fn pointer(&self, x: f64, y: f64, buttons: u8, wheel: i32) {
        let mut m = vec![b'P'];
        m.extend_from_slice(&x.to_le_bytes());
        m.extend_from_slice(&y.to_le_bytes());
        m.push(buttons);
        m.extend_from_slice(&wheel.to_le_bytes());
        let _ = self.send(&m);
    }

    /// Asks for a screen of `size`, which the guest may refuse.
    pub fn resize(&self, size: Resolution) {
        let mut m = vec![b'R'];
        m.extend_from_slice(&size.width.to_le_bytes());
        m.extend_from_slice(&size.height.to_le_bytes());
        let _ = self.send(&m);
    }

    pub fn warp_to(&self, x: f64, y: f64) {
        let mut m = vec![b'W'];
        m.extend_from_slice(&x.to_le_bytes());
        m.extend_from_slice(&y.to_le_bytes());
        let _ = self.send(&m);
    }

    pub fn absolute(&self) -> bool {
        self.screen.lock().unwrap().absolute
    }
}
