//! Lists the files of `guest-additions/` (ARM64 systems) and
//! `guest-additions-pc/` (x86 and x64) for `include_bytes!`.

use std::fmt::Write;
use std::path::{Path, PathBuf};

fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
    println!("cargo:rerun-if-changed={}", dir.display());
    for e in std::fs::read_dir(dir).expect("guest-additions is missing") {
        let path = e.unwrap().path();
        if path.is_dir() {
            walk(&path, files);
        } else if !matches!(
            path.file_name().unwrap().to_str(),
            Some(".gitattributes" | "README.md")
        ) {
            files.push(path);
        }
    }
}

fn main() {
    let here = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let mut code = String::new();
    for (name, folder) in [
        ("FILES", "guest-additions"),
        ("PC_FILES", "guest-additions-pc"),
    ] {
        list(name, &here.join("../..").join(folder), &mut code);
    }
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::write(out.join("files.rs"), code).unwrap();
}

fn list(name: &str, root: &Path, code: &mut String) {
    let mut files = Vec::new();
    walk(root, &mut files);
    files.sort();
    writeln!(code, "pub static {name}: &[(&str, &[u8])] = &[").unwrap();
    for f in &files {
        let name: Vec<_> = f
            .strip_prefix(root)
            .unwrap()
            .iter()
            .map(|p| p.to_str().unwrap())
            .collect();
        let path = f.to_str().unwrap();
        writeln!(code, "({:?}, include_bytes!({path:?})),", name.join("/")).unwrap();
    }
    code.push_str("];\n");
}
