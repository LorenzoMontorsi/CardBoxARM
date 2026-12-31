//! The Guest Additions CD: signed virtio drivers and the agent for
//! Windows, and what Linux needs, from the `guest-additions` folder of the repository.

mod iso;

use sha2::{Digest, Sha256};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

include!(concat!(env!("OUT_DIR"), "/files.rs"));

/// SHA-256 of the CD of this version, which is also on GitHub. A test says
/// when it has to change.
pub const EXPECTED_SHA256: &str =
    "b87f90615b5ec08ce393f63e58b2d15eaf7700e2e7ce28b381734c1f480390d7";

/// The image of the CD, as ISO 9660 with Joliet names.
pub fn image() -> Vec<u8> {
    iso::build("CARDBOX_ADD", FILES)
}

/// The CD for the systems of a PC (x86 and x64).
pub fn pc_image() -> Vec<u8> {
    iso::build("CARDBOX_PC", PC_FILES)
}

/// Where the CD of this version is on GitHub.
pub fn download_url() -> String {
    format!(
        "https://github.com/LorenzoMontorsi/CardBoxARM/releases/download/\
         v{v}/CardBox-ARM-Guest-Additions-{v}.iso",
        v = env!("CARGO_PKG_VERSION")
    )
}

/// The CD for the machines whose folder is `home`: the one inside this
/// program or, if that is missing or cannot be written, the one on GitHub.
pub fn obtain_image(home: &Path) -> io::Result<PathBuf> {
    let error = if is_complete(FILES) {
        match write_image(home) {
            Ok(path) => return Ok(path),
            Err(e) => e,
        }
    } else {
        io::Error::other("this program has no Guest Additions inside")
    };
    download(home, &download_url(), EXPECTED_SHA256)
        .map_err(|e| io::Error::new(e.kind(), format!("{error}; from GitHub: {e}")))
}

/// Whether the files to start on Windows and Linux are there.
fn is_complete(files: &[(&str, &[u8])]) -> bool {
    let has = |name: &str| files.iter().any(|f| f.0 == name && !f.1.is_empty());
    has("Installa.cmd") && has("linux/installa.sh")
}

/// Downloads `url`, over HTTPS only, to `dest`.
pub fn fetch_url(url: &str, dest: &Path) -> io::Result<()> {
    let done = Command::new("/usr/bin/curl")
        .args(["-fsSL", "--proto", "=https", "--proto-redir", "=https"])
        .args(["--tlsv1.2", "--connect-timeout", "20", "-o"])
        .arg(dest)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if done.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("curl: {done}")))
    }
}

/// The SHA-256 of a file, which may be large.
pub fn sha256_hex(path: &Path) -> io::Result<String> {
    let mut hasher = Sha256::new();
    io::copy(&mut fs::File::open(path)?, &mut hasher)?;
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

/// Downloads the CD; refuses it unless its SHA-256 is `sha256`.
fn download(home: &Path, url: &str, sha256: &str) -> io::Result<PathBuf> {
    let dir = home.join(".additions");
    fs::create_dir_all(&dir)?;
    let path = dir.join(format!(
        "CardBox-ARM-Guest-Additions-{}.iso",
        env!("CARGO_PKG_VERSION")
    ));
    let good = |path: &Path| fs::read(path).is_ok_and(|d| hex_sha256(&d) == sha256);
    if good(&path) {
        return Ok(path);
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let status = Command::new("/usr/bin/curl")
        .args(["-fsSL", "--proto", "=https", "--proto-redir", "=https"])
        .args(["--connect-timeout", "15", "--max-time", "300", "-o"])
        .arg(&tmp)
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    let result = if !status.success() {
        Err(io::Error::other(format!(
            "cannot download {url} ({status})"
        )))
    } else if !good(&tmp) {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the file downloaded is not the one expected",
        ))
    } else {
        fs::rename(&tmp, &path)
    };
    let _ = fs::remove_file(&tmp);
    result.map(|()| path)
}

fn hex_sha256(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Writes the CD in the folder `home` of the machines, unless it is there
/// already, and returns its path. Each version has its own name: another
/// one may be in the drive of a running machine.
pub fn write_image(home: &Path) -> io::Result<PathBuf> {
    write(home, "CardBox-ARM-Guest-Additions", image())
}

/// The same for the CD of the PC systems.
pub fn write_pc_image(home: &Path) -> io::Result<PathBuf> {
    write(home, "CardBox-ARM-PC-Guest-Additions", pc_image())
}

fn write(home: &Path, name: &str, image: Vec<u8>) -> io::Result<PathBuf> {
    // FNV-1a.
    let hash = image.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
        (h ^ b as u64).wrapping_mul(0x100_0000_01b3)
    });
    let dir = home.join(".additions");
    let name = format!(
        "{name}-{}-{:08x}.iso",
        env!("CARGO_PKG_VERSION"),
        hash as u32
    );
    let path = dir.join(name);
    if fs::read(&path).is_ok_and(|old| old == image) {
        return Ok(path);
    }
    fs::create_dir_all(&dir)?;
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    fs::write(&tmp, &image)?;
    fs::rename(&tmp, &path)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cd_has_what_the_installers_need() {
        let find = |name: &str| FILES.iter().find(|f| f.0 == name).expect(name).1;
        let cmd = std::str::from_utf8(find("Installa.cmd")).unwrap();
        assert!(cmd.is_ascii() && !cmd.replace("\r\n", "").contains('\n'));
        for name in ["spice-vdagent-x64-0.13.0.msi", "winfsp-2.2.26323.msi"] {
            assert!(cmd.contains(name));
            find(&format!("windows/{name}"));
        }
        assert!(!find("linux/installa.sh").contains(&b'\r'));
        for driver in ["vioserial/vioser", "viogpudo/viogpudo", "viofs/viofs"] {
            for part in ["inf", "cat", "sys"] {
                find(&format!("windows/{driver}.{part}"));
            }
        }
        // The GPL asks for the source next to the program.
        find("licenze/vdagent-win-0.13.0.tar.xz");
    }

    /// For each Windows the script chooses, the disc has what it takes.
    #[test]
    fn the_pc_cd_has_what_the_installer_needs() {
        let find = |name: &str| PC_FILES.iter().find(|f| f.0 == name).expect(name).1;
        let cmd = std::str::from_utf8(find("Installa.cmd")).unwrap();
        assert!(cmd.is_ascii() && !cmd.replace("\r\n", "").contains('\n'));
        // One package for each pattern: no version is written in the script.
        for pattern in ["spice-vdagent-x64-", "spice-vdagent-x86-", "winfsp-"] {
            let n = |f: &&(&str, &[u8])| {
                f.0.starts_with(&format!("windows/{pattern}")) && f.0.ends_with(".msi")
            };
            assert_eq!(PC_FILES.iter().filter(n).count(), 1, "{pattern}");
        }
        assert!(!cmd.contains("0.13.0") && !cmd.contains("0.10.0"));
        for system in ["w7", "w8", "w8.1", "w10", "w11"] {
            assert!(cmd.contains(&format!("set DRV={system}\r\n")));
            for arch in ["amd64", "x86"] {
                if (system, arch) == ("w11", "x86") {
                    continue; // there is none
                }
                let drivers: &[&str] = match system {
                    "w10" | "w11" => &[
                        "NetKVM/netkvm",
                        "viostor/viostor",
                        "vioserial/vioser",
                        "viogpudo/viogpudo",
                        "viofs/viofs",
                    ],
                    _ => &["NetKVM/netkvm", "viostor/viostor", "vioserial/vioser"],
                };
                for d in drivers {
                    for part in ["inf", "cat", "sys"] {
                        find(&format!("windows/{system}-{arch}/{d}.{part}"));
                    }
                }
                if drivers.len() == 5 {
                    for program in [
                        "viogpudo/vgpusrv.exe",
                        "viogpudo/viogpuap.exe",
                        "viofs/virtiofs.exe",
                    ] {
                        find(&format!("windows/{system}-{arch}/{program}"));
                    }
                }
            }
        }
        // Those who signed the drivers before Windows 10.
        for year in [2018, 2019] {
            find(&format!("windows/redhat-virtio-{year}.cer"));
        }
        assert!(cmd.contains("redhat-virtio-*.cer"));
        // The agent for them does not need the Universal CRT.
        assert!(cmd.contains("LSS 10240 set AGENTS=windows\\before-10\r\n"));
        let old = find("windows/before-10/spice-vdagent-x64-0.10.0.msi");
        assert!(!old.windows(11).any(|w| w == b"api-ms-win-"));
        assert!(!find("linux/installa.sh").contains(&b'\r'));
        // What sets the clock after a pause.
        assert!(cmd.contains("windows\\CardBoxClock.cs"));
        for file in ["windows/CardBoxClock.cs", "linux/cardbox-clock"] {
            let text = std::str::from_utf8(find(file)).unwrap();
            assert!(text.is_ascii() && text.contains("org.cardbox.time"));
        }
        assert!(!find("linux/cardbox-clock").contains(&b'\r'));
        // The GPL asks for the sources next to the programs.
        for v in ["0.10.0", "0.13.0"] {
            find(&format!("licenze/vdagent-win-{v}.tar.xz"));
        }
        let home = tempfile::tempdir().unwrap();
        assert_ne!(
            write_pc_image(home.path()).unwrap(),
            write_image(home.path()).unwrap()
        );
    }

    #[test]
    fn the_download_is_the_cd_inside() {
        assert!(is_complete(FILES) && !is_complete(&[]));
        // If this fails, put the new value in EXPECTED_SHA256.
        assert_eq!(hex_sha256(&image()), EXPECTED_SHA256);
    }

    #[test]
    fn a_cd_that_got_spoiled_is_written_again() {
        let home = tempfile::tempdir().unwrap();
        let path = obtain_image(home.path()).unwrap();
        let mut spoiled = image();
        spoiled[40_000] ^= 1;
        fs::write(&path, spoiled).unwrap();
        assert_eq!(obtain_image(home.path()).unwrap(), path);
        assert!(fs::read(&path).unwrap() == image());
    }

    /// The real network, with the app of version 0.1.0:
    /// `cargo test -p cardbox-additions -- --ignored`.
    #[test]
    #[ignore = "needs the network"]
    fn downloads_only_what_it_expects() {
        let url = "https://github.com/LorenzoMontorsi/CardBoxARM/releases/download/\
                   v0.1.0/CardBox_arm-0.1.0-macos-arm64.zip";
        let sha = "3e5078084e712a258bb595ca414a8e1d3531c7e1c48d9819ec01fdbc04188bbf";
        let home = tempfile::tempdir().unwrap();
        let left = || {
            fs::read_dir(home.path().join(".additions"))
                .unwrap()
                .count()
        };
        download(home.path(), url, EXPECTED_SHA256).unwrap_err();
        download(home.path(), &format!("{url}.no"), sha).unwrap_err();
        assert_eq!(left(), 0);
        let path = download(home.path(), url, sha).unwrap();
        assert_eq!(hex_sha256(&fs::read(path).unwrap()), sha);
        assert_eq!(left(), 1);
    }

    #[test]
    fn written_once() {
        let home = tempfile::tempdir().unwrap();
        let path = write_image(home.path()).unwrap();
        let first = std::fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(write_image(home.path()).unwrap(), path);
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), first);
    }
}
