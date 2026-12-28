//! Writes the CD to a file, for the release on GitHub.

fn main() {
    let path = std::env::args().nth(1).expect("usage: write_cd FILE");
    std::fs::write(path, cardbox_additions::image()).unwrap();
}
