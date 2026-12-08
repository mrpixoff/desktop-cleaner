//! Windows-специфичная системная интеграция.
//!
//! Этап 1 закладывает интерфейс и выбирает зависимости. Нативные реализации
//! Win32 (`SHGetKnownFolderPath`, реестр автозапуска, Toast-уведомления,
//! `explorer.exe /select,...`) добавляются на Этапе 2.

use crate::config::Language;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Определяет язык системы по переменным окружения.
///
/// На Этапе 2 будет заменено на нативное `GetUserDefaultLocaleName`, чтобы
/// корректно работать в GUI-процессах без `LANG`.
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

/// Стандартная папка Рабочего стола.
///
/// На Этапе 2 будет использован `SHGetKnownFolderPath` с корректной
/// поддержкой кириллицы в пути.
pub fn resolve_desktop_dir() -> Option<PathBuf> {
    if let Some(desktop) = dirs::desktop_dir() {
        if desktop.exists() {
            return Some(desktop);
        }
    }

    dirs::home_dir()
        .map(|home| home.join("Desktop"))
        .filter(|path| path.exists())
}

/// Реальный статус автозапуска (реестр HKCU Run) — Этап 2.
pub fn autostart_status() -> Option<bool> {
    None
}

/// Включает/выключает автозапуск через реестр — Этап 2.
pub fn sync_autostart(_enabled: bool) -> io::Result<()> {
    Ok(())
}

/// Открывает путь в Проводнике.
pub fn open_path(path: &Path) -> io::Result<()> {
    Command::new("explorer").arg(path).spawn().map(|_| ())
}

/// Открывает Проводник с выделенным объектом: `explorer.exe /select,...`.
pub fn reveal_path(path: &Path) -> io::Result<()> {
    Command::new("explorer")
        .arg(format!("/select,{}", path.display()))
        .spawn()
        .map(|_| ())
}

/// На Windows отдельного выравнивания значков не требуется.
pub fn tidy_desktop_icons(_desktop_dir: &Path) {}

/// Жив ли процесс (проверка через `tasklist`).
pub fn process_alive(pid: u32) -> bool {
    tasklist_contains(pid, None)
}

/// Является ли процесс экземпляром Desktop Cleaner.
pub fn process_is_desktop_cleaner(pid: u32) -> bool {
    tasklist_contains(pid, Some("desktop_cleaner"))
}

fn tasklist_contains(pid: u32, needle: Option<&str>) -> bool {
    let output = Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output();

    match output {
        Ok(output) if output.status.success() => {
            let text = String::from_utf8_lossy(&output.stdout);
            match needle {
                Some(needle) => {
                    let text = text.to_lowercase();
                    text.contains(&needle.to_lowercase())
                }
                None => text.contains(&pid.to_string()),
            }
        }
        // Если `tasklist` недоступен, перестраховываемся от второго watcher.
        _ => needle.is_none(),
    }
}
