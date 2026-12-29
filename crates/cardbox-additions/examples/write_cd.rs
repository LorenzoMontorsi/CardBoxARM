//! Writes the CD to a file, for the release on GitHub; with `--pc` the one
//! for x86 and x64 systems.

fn main() {
    let path = std::env::args().nth(1).expect("usage: write_cd FILE");
    let pc = std::env::args().any(|a| a == "--pc");
    let image = if pc {
        cardbox_additions::pc_image()
    } else {
        cardbox_additions::image()
    };
    std::fs::write(path, image).unwrap();
}
