//! A CD/DVD drive with an ISO image, which understands SCSI commands.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const CD_SECTOR: usize = 2048;

// SCSI sense keys / additional sense codes.
const SENSE_NOT_READY: u8 = 0x02;
const SENSE_ILLEGAL_REQUEST: u8 = 0x05;
const SENSE_UNIT_ATTENTION: u8 = 0x06;
const ASC_INVALID_OPCODE: u8 = 0x20;
const ASC_LBA_OUT_OF_RANGE: u8 = 0x21;
const ASC_INVALID_FIELD: u8 = 0x24;
const ASC_MEDIUM_CHANGED: u8 = 0x28;
const ASC_MEDIUM_NOT_PRESENT: u8 = 0x3A;

/// Read-only CD/DVD image (ISO 9660, 2048-byte sectors).
pub struct Cdrom {
    file: Option<File>,
    sectors: u64,
    pub(crate) sense: (u8, u8),
    /// The disc was changed: to be told as an error to the next command
    /// that is not a question about it...
    attention: bool,
    /// ...and as an event (2 new disc, 3 removed; 0 none) when asked.
    event: u8,
}

impl Cdrom {
    pub fn open(path: &Path) -> std::io::Result<Self> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        Ok(Cdrom {
            file: Some(file),
            sectors: len / CD_SECTOR as u64,
            sense: (0, 0),
            attention: false,
            event: 0,
        })
    }

    /// A drive with no disc inserted.
    pub fn empty() -> Self {
        Cdrom {
            file: None,
            sectors: 0,
            sense: (0, 0),
            attention: false,
            event: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.file.is_none()
    }

    pub(crate) fn read(
        &mut self,
        lba: u64,
        count: usize,
        out: &mut Vec<u8>,
    ) -> std::io::Result<()> {
        let f = self.file.as_mut().ok_or(std::io::ErrorKind::NotFound)?;
        let start = out.len();
        out.resize(start + count * CD_SECTOR, 0);
        f.seek(SeekFrom::Start(lba * CD_SECTOR as u64))?;
        f.read_exact(&mut out[start..])
    }
}

/// Outcome of a SCSI command to the CD drive.
pub(crate) enum Scsi {
    /// Data for the host (empty: none); the command succeeded.
    Data(Vec<u8>),
    /// Send `count` CD sectors from `lba` (already checked against the
    /// disc size).
    Read { lba: u64, count: u32 },
    /// CHECK CONDITION with this sense key and additional sense code.
    Check(u8, u8),
}

impl Cdrom {
    /// Runs a SCSI/ATAPI command. On CHECK CONDITION the sense data is
    /// kept for REQUEST SENSE.
    pub(crate) fn scsi(&mut self, cdb: &[u8; 12]) -> Scsi {
        let r = self.scsi_inner(cdb);
        if let Scsi::Check(key, asc) = r {
            self.sense = (key, asc);
        }
        r
    }

    fn scsi_inner(&mut self, cdb: &[u8; 12]) -> Scsi {
        let cd = self;
        let sectors = cd.sectors;
        let has_media = cd.file.is_some();
        let be16 = |i: usize| u16::from_be_bytes([cdb[i], cdb[i + 1]]) as usize;
        let be32 = |i: usize| u32::from_be_bytes([cdb[i], cdb[i + 1], cdb[i + 2], cdb[i + 3]]);
        let needs_media = matches!(cdb[0], 0x00 | 0x25 | 0x28 | 0xA8 | 0x43);
        if cd.attention && !matches!(cdb[0], 0x03 | 0x12 | 0x46 | 0x4A) {
            cd.attention = false;
            if has_media {
                return Scsi::Check(SENSE_UNIT_ATTENTION, ASC_MEDIUM_CHANGED);
            }
        }
        if needs_media && !has_media {
            return Scsi::Check(SENSE_NOT_READY, ASC_MEDIUM_NOT_PRESENT);
        }
        let reply =
            |data: Vec<u8>, alloc: usize| -> Vec<u8> { data.into_iter().take(alloc).collect() };
        match cdb[0] {
            0x00 | 0x1B | 0x1E | 0x35 | 0xBB | 0x55 => Scsi::Data(Vec::new()),
            0x03 => {
                let (key, asc) = std::mem::take(&mut cd.sense);
                let mut s = vec![0u8; 18];
                s[0] = 0x70;
                s[2] = key;
                s[7] = 10;
                s[12] = asc;
                Scsi::Data(reply(s, cdb[4] as usize))
            }
            0x12 => {
                let mut d = vec![0x05, 0x80, 0x00, 0x21, 31, 0, 0, 0];
                d.extend_from_slice(b"CardBox CD-ROM          0.2 ");
                d.resize(36, b' ');
                Scsi::Data(reply(d, cdb[4] as usize))
            }
            0x25 => {
                let mut d = (sectors.saturating_sub(1) as u32).to_be_bytes().to_vec();
                d.extend_from_slice(&(CD_SECTOR as u32).to_be_bytes());
                Scsi::Data(d)
            }
            0x28 | 0xA8 => {
                let lba = be32(2) as u64;
                let count = if cdb[0] == 0x28 {
                    be16(7) as u32
                } else {
                    be32(6)
                };
                if count == 0 {
                    return Scsi::Data(Vec::new());
                }
                if lba + count as u64 > sectors {
                    return Scsi::Check(SENSE_ILLEGAL_REQUEST, ASC_LBA_OUT_OF_RANGE);
                }
                Scsi::Read { lba, count }
            }
            0x43 => {
                let msf = cdb[1] & 2 != 0;
                let format = if cdb[2] & 0x0F != 0 {
                    cdb[2] & 0x0F
                } else {
                    cdb[9] >> 6
                };
                let addr = |lba: u64| -> [u8; 4] {
                    if msf {
                        let f = lba + 150;
                        [0, (f / 75 / 60) as u8, (f / 75 % 60) as u8, (f % 75) as u8]
                    } else {
                        (lba as u32).to_be_bytes()
                    }
                };
                let d = match format {
                    0 => {
                        let mut d = vec![0, 0, 1, 1];
                        d.extend_from_slice(&[0, 0x14, 1, 0]);
                        d.extend_from_slice(&addr(0));
                        d.extend_from_slice(&[0, 0x14, 0xAA, 0]);
                        d.extend_from_slice(&addr(sectors));
                        d
                    }
                    1 => {
                        let mut d = vec![0, 0, 1, 1, 0, 0x14, 1, 0];
                        d.extend_from_slice(&addr(0));
                        d
                    }
                    _ => {
                        return Scsi::Check(SENSE_ILLEGAL_REQUEST, ASC_INVALID_FIELD);
                    }
                };
                let mut d = d;
                let len = (d.len() - 2) as u16;
                d[0..2].copy_from_slice(&len.to_be_bytes());
                Scsi::Data(reply(d, be16(7)))
            }
            0x46 => {
                let mut d = vec![0u8; 8];
                d[3] = 4;
                d[7] = if has_media { 0x08 } else { 0 }; // current profile: CD-ROM
                Scsi::Data(reply(d, be16(7)))
            }
            0x4A => {
                if cdb[1] & 1 == 0 {
                    return Scsi::Check(SENSE_ILLEGAL_REQUEST, ASC_INVALID_FIELD);
                }
                let media = if has_media { 0x02 } else { 0 };
                let event = std::mem::take(&mut cd.event);
                let d = vec![0, 6, 0x04, 0x10, event, media, 0, 0];
                Scsi::Data(reply(d, be16(7)))
            }
            0x5A => {
                let page = cdb[2] & 0x3F;
                let mut d = vec![0u8; 8];
                d[2] = 0x70; // medium type unknown / no disc reported via event status
                if page == 0x2A || page == 0x3F {
                    let mut p = vec![0u8; 20];
                    p[0] = 0x2A;
                    p[1] = 18;
                    p[2] = 0x03; // reads CD-R/RW
                    p[4] = 0x71;
                    p[6] = 0x29; // tray, eject, lock
                    p[8..10].copy_from_slice(&(706u16).to_be_bytes());
                    d.extend_from_slice(&p);
                }
                let len = (d.len() - 2) as u16;
                d[0..2].copy_from_slice(&len.to_be_bytes());
                Scsi::Data(reply(d, be16(7)))
            }
            0xBD => Scsi::Data(reply(vec![0u8; 8], be16(8))),
            0x51 => {
                // READ DISC INFORMATION: a finalized single-session disc.
                let mut d = vec![0u8; 34];
                d[1] = 32; // length of the following data
                d[2] = 0x0E; // last session complete, disc complete
                d[3] = 1; // first track
                d[4] = 1; // sessions
                d[5] = 1; // first track of the last session
                d[6] = 1; // last track of the last session
                Scsi::Data(reply(d, be16(7)))
            }
            op => {
                log::debug!("ATAPI: unsupported command {op:#04x}");
                Scsi::Check(SENSE_ILLEGAL_REQUEST, ASC_INVALID_OPCODE)
            }
        }
    }
}
