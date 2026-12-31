macro_rules! tr {
    ($english:literal, $russian:literal) => {
        match $crate::language::current() {
            $crate::language::Language::English => $english,
            $crate::language::Language::Russian => $russian,
        }
    };
}

macro_rules! tr_format {
    ($english:literal, $russian:literal $(, $arg:expr)* $(,)?) => {
        match $crate::language::current() {
            $crate::language::Language::English => format!($english $(, $arg)*),
            $crate::language::Language::Russian => format!($russian $(, $arg)*),
        }
    };
}

use std::fs;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};

const PATH: &str = "engine/language";
static RUSSIAN: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Language {
    #[default]
    English,
    Russian,
}

pub fn current() -> Language {
    if RUSSIAN.load(Ordering::Relaxed) {
        Language::Russian
    } else {
        Language::English
    }
}

pub fn steam() -> &'static str {
    tr!("english", "russian")
}

pub fn load() {
    let russian = fs::read_to_string(PATH).is_ok_and(|value| value.trim() == "ru");
    RUSSIAN.store(russian, Ordering::Relaxed);
}

pub fn save(language: Language) -> crate::Result<()> {
    if current() == language {
        return Ok(());
    }
    fs::create_dir_all("engine")?;
    let mut file = tempfile::NamedTempFile::new_in("engine")?;
    let russian = language == Language::Russian;
    file.write_all(if russian { b"ru" } else { b"en" })?;
    file.persist(PATH)?;
    RUSSIAN.store(russian, Ordering::Relaxed);
    Ok(())
}
