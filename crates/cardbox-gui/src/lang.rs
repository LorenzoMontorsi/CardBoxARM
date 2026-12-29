//! The interface speaks Italian and English: the language of the Mac, or the
//! one chosen in the manager. The texts of the `ui` folder are in English,
//! with the Italian in `lang/it`; those of the programs are in [`tr!`].

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

static ITALIAN: AtomicBool = AtomicBool::new(false);

/// The choice, in the folder of the machines, for both programs.
fn file(home: &Path) -> PathBuf {
    home.join(".language")
}

pub fn is_italian() -> bool {
    ITALIAN.load(Ordering::Relaxed)
}

/// Uses the language chosen before or, if none was, the one of the system.
/// The texts of a window follow after [`apply`].
pub fn load(home: &Path) {
    let chosen = std::fs::read_to_string(file(home)).ok();
    let language = match chosen.as_deref().map(str::trim) {
        Some(l @ ("it" | "en")) => l.to_string(),
        _ => sys_locale::get_locale().unwrap_or_default(),
    };
    let italian = language.split(['-', '_']).next() == Some("it");
    ITALIAN.store(italian, Ordering::Relaxed);
}

/// Follows a choice made in the other program.
#[allow(dead_code)] // the manager is where the choice is made
pub fn follow(home: &Path) {
    let before = is_italian();
    load(home);
    if is_italian() != before {
        apply();
    }
}

/// The texts of the windows, once there is one.
pub fn apply() {
    let language = if is_italian() { "it" } else { "en" };
    if let Err(e) = slint::select_bundled_translation(language) {
        log::warn!("the language {language} is missing: {e}");
    }
}

/// Changes the language and remembers it.
#[allow(dead_code)] // the window of a machine only follows
pub fn choose(home: &Path, italian: bool) -> std::io::Result<()> {
    ITALIAN.store(italian, Ordering::Relaxed);
    apply();
    std::fs::write(file(home), if italian { "it\n" } else { "en\n" })
}

/// A formatted text: the Italian, then the English.
macro_rules! tr {
    ($it:literal, $en:literal $(, $($arg:tt)*)?) => {
        if $crate::lang::is_italian() {
            format!($it $(, $($arg)*)?)
        } else {
            format!($en $(, $($arg)*)?)
        }
    };
}
pub(crate) use tr;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// The quoted text that starts at the beginning of `s`, escapes left in.
    fn quoted(s: &str) -> &str {
        let mut escaped = false;
        let end = s[1..].find(|c| {
            let end = c == '"' && !escaped;
            escaped = c == '\\' && !escaped;
            end
        });
        &s[1..1 + end.unwrap()]
    }

    #[test]
    fn every_text_of_the_windows_is_in_italian_too() {
        let po = include_str!("../lang/it/LC_MESSAGES/cardbox-gui.po");
        let mut italian = BTreeMap::new();
        for entry in po.split("\nmsgid ").skip(2) {
            let (en, it) = entry.split_once("\nmsgstr ").unwrap();
            assert!(!quoted(it).is_empty(), "{en}");
            assert_eq!(en.matches("{}").count(), it.matches("{}").count(), "{en}");
            italian.insert(quoted(en), false);
        }
        let ui = [
            include_str!("../ui/app.slint"),
            include_str!("../ui/window.slint"),
        ];
        for ui in ui {
            for text in ui.split("@tr(").skip(1) {
                let text = quoted(text);
                *italian
                    .get_mut(text)
                    .unwrap_or_else(|| panic!("not in Italian: {text}")) = true;
            }
            // What the user reads goes through @tr, except for names.
            let names = [
                "CD/DVD",
                "Guest Additions",
                "CardBox ARM",
                "UUID",
                "Console",
                "Alt + Tab",
                "Alt + F4",
                "Esc",
            ];
            for line in ui.lines() {
                for key in ["text: \"", "title: \"", "label: \"", "hint: \""] {
                    if let Some(at) = line.find(key) {
                        let text = quoted(&line[at + key.len() - 1..]);
                        assert!(
                            names.contains(&text) || !text.contains(char::is_alphabetic),
                            "without @tr: {text}"
                        );
                    }
                }
            }
        }
        let unused: Vec<_> = italian.iter().filter(|(_, used)| !**used).collect();
        assert!(unused.is_empty(), "no longer there: {unused:?}");
    }

    #[test]
    fn the_choice_wins_over_the_system() {
        let home = std::env::temp_dir().join(format!("cardbox-lang-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        for (text, italian) in [("it\n", true), ("en\n", false)] {
            std::fs::write(file(&home), text).unwrap();
            load(&home);
            assert_eq!(is_italian(), italian);
            let n = 3;
            assert_eq!(tr!("{n} dischi", "{n} disks") == "3 dischi", italian);
        }
        std::fs::remove_dir_all(&home).unwrap();
    }
}
