//! Платформенный слой: единый внутренний интерфейс к системным функциям.
//!
//! Общая бизнес-логика (правила очистки, архив, журнал, планировщик, i18n)
//! не должна напрямую вызывать macOS- или Windows-специфичные API. Вместо
//! этого она работает через функции этого модуля, а конкретная реализация
//! выбирается на этапе компиляции.
//!
//! * macOS: [`macos`] — LaunchAgent, Finder, iCloud Desktop, `open`;
//! * Windows: [`windows`] — реестр автозапуска, `SHGetKnownFolderPath`,
//!   Проводник и системный трей (реализуются на следующих этапах);
//! * прочие ОС: [`fallback`] — минимальная переносимая заглушка.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod fallback;

// Чистая Windows-логика (пути, экранирование, UTF-16, Toast XML) собирается
// и на Windows, и в тестах на macOS, чтобы её можно было проверять локально.
#[cfg(any(target_os = "windows", test))]
mod win_shared;

#[cfg(target_os = "macos")]
use macos as imp;
#[cfg(target_os = "windows")]
use windows as imp;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use fallback as imp;

use crate::config::Language;
use std::io;
use std::path::{Path, PathBuf};

/// Язык системы по умолчанию (`Language::En` / `Language::Ru`).
pub fn detect_system_language() -> Language {
    imp::detect_system_language()
}

/// Путь к Рабочему столу с учётом платформенных особенностей.
pub fn resolve_desktop_dir() -> Option<PathBuf> {
    imp::resolve_desktop_dir()
}

/// Стандартная папка «Загрузки» (`Downloads`).
pub fn downloads_dir() -> Option<PathBuf> {
    imp::downloads_dir()
}

/// Стандартная папка «Документы» (`Documents`).
pub fn documents_dir() -> Option<PathBuf> {
    imp::documents_dir()
}

/// Стандартная папка «Изображения» (`Pictures`).
pub fn pictures_dir() -> Option<PathBuf> {
    imp::pictures_dir()
}

/// Показывает системное уведомление.
///
/// На macOS это no-op (у приложения есть только менюбар), на Windows —
/// нативный Toast Notification.
pub fn notify(title: &str, body: &str) {
    // В тестах не трогаем системные уведомления: WinRT/тосты в headless CI
    // могут уронить процесс и утащить за собой остальные тесты.
    if cfg!(test) || std::env::var_os("DESKTOP_CLEANER_NO_NOTIFY").is_some() {
        return;
    }

    imp::notify(title, body)
}

/// Реальный статус автозапуска в системе.
///
/// `None` — если платформа не дала узнать статус (UI использует значение из
/// конфигурации). `Some(true)` — автозапуск включён и не отключён системой.
pub fn autostart_status() -> Option<bool> {
    imp::autostart_status()
}

/// Включает или выключает автозапуск приложения при входе в систему.
pub fn sync_autostart(enabled: bool) -> io::Result<()> {
    imp::sync_autostart(enabled)
}

/// Открывает путь в системном файловом менеджере (Finder / Проводник).
pub fn open_path(path: &Path) -> io::Result<()> {
    imp::open_path(path)
}

/// Выделяет путь в системном файловом менеджере, если платформа умеет.
///
/// На macOS поведение совпадает с [`open_path`], на Windows используется
/// `explorer.exe /select,...` (Этап 2).
pub fn reveal_path(path: &Path) -> io::Result<()> {
    imp::reveal_path(path)
}

/// Приводит в порядок значки Рабочего стола после переноса файлов.
///
/// На macOS просит Finder выровнять значки, на Windows — no-op.
pub fn tidy_desktop_icons(desktop_dir: &Path) {
    imp::tidy_desktop_icons(desktop_dir)
}

/// Жив ли процесс с данным PID.
pub fn process_alive(pid: u32) -> bool {
    imp::process_alive(pid)
}

/// Является ли процесс с данным PID экземпляром Desktop Cleaner.
pub fn process_is_desktop_cleaner(pid: u32) -> bool {
    imp::process_is_desktop_cleaner(pid)
}
