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
    let image = image();
    // FNV-1a.
    let hash = image.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| {
        (h ^ b as u64).wrapping_mul(0x100_0000_01b3)
    });
    let dir = home.join(".additions");
    let name = format!(
        "CardBox-ARM-Guest-Additions-{}-{:08x}.iso",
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
