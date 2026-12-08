//! Переносимая заглушка для ОС, отличных от macOS и Windows.
//!
//! Нужна только для того, чтобы проект собирался на Linux и в CI без
//! платформенных ошибок. Основные целевые платформы — macOS и Windows.

use crate::config::Language;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn detect_system_language() -> Language {
    let locale = std::env::var("LANG")
        .or_else(|_| std::env::var("LC_ALL"))
        .unwrap_or_default();

    if locale.trim().to_lowercase().starts_with("ru") {
        Language::Ru
    } else {
        Language::En
    }
}

pub fn resolve_desktop_dir() -> Option<PathBuf> {
    dirs::desktop_dir().filter(|path| path.exists())
}

pub fn downloads_dir() -> Option<PathBuf> {
    dirs::download_dir()
}

pub fn documents_dir() -> Option<PathBuf> {
    dirs::document_dir()
}

pub fn pictures_dir() -> Option<PathBuf> {
    dirs::picture_dir()
}

pub fn notify(_title: &str, _body: &str) {}

pub fn autostart_status() -> Option<bool> {
    None
}

pub fn sync_autostart(_enabled: bool) -> io::Result<()> {
    Ok(())
}

pub fn open_path(path: &Path) -> io::Result<()> {
    Command::new("xdg-open").arg(path).spawn().map(|_| ())
}

pub fn reveal_path(path: &Path) -> io::Result<()> {
    open_path(path)
}

pub fn tidy_desktop_icons(_desktop_dir: &Path) {}

pub fn process_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

pub fn process_is_desktop_cleaner(_pid: u32) -> bool {
    true
}
