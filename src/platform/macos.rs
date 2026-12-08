//! macOS-специфичная системная интеграция.
//!
//! Здесь живёт всё, что раньше было размазано по `config.rs`, `engine.rs` и
//! `main.rs`: LaunchAgent автозапуска, поиск Рабочего стола с учётом iCloud,
//! выравнивание значков через Finder, открытие путей и проверка процессов.

use crate::config::Language;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Метка LaunchAgent в системе.
pub const LAUNCH_AGENT_LABEL: &str = "com.local.desktopcleaner";

/// Определяет язык системы macOS по `AppleLocale` / `LANG`.
///
/// Если локаль начинается с `ru` — русский, иначе английский.
pub fn detect_system_language() -> Language {
    let locale = std::env::var("AppleLocale")
        .or_else(|_| std::env::var("LANG"))
        .or_else(|_| std::env::var("LC_ALL"))
        .unwrap_or_default();

    if !locale.trim().is_empty() {
        return if is_russian_locale(&locale) {
            Language::Ru
        } else {
            Language::En
        };
    }

    // GUI-приложения, запущенные из Finder/launchd, часто не получают LANG.
    // В этом случае спрашиваем локаль у самой macOS.
    let system_locale = Command::new("defaults")
        .args(["read", "-g", "AppleLocale"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        .unwrap_or_default();

    if is_russian_locale(&system_locale) {
        Language::Ru
    } else {
        Language::En
    }
}

fn is_russian_locale(locale: &str) -> bool {
    locale.trim().to_lowercase().starts_with("ru")
}

/// Папка Рабочего стола с учётом iCloud Drive.
///
/// `dirs::desktop_dir()` всегда возвращает `$HOME/Desktop`. Если папка
/// отсутствует (например, Desktop вынесен в iCloud), пробуем стандартный
/// путь iCloud, а затем домашнюю папку.
pub fn resolve_desktop_dir() -> Option<PathBuf> {
    if let Some(desktop) = dirs::desktop_dir() {
        if desktop.exists() {
            return Some(desktop);
        }
    }

    if let Some(home) = dirs::home_dir() {
        let icloud = home
            .join("Library")
            .join("Mobile Documents")
            .join("com~apple~CloudDocs")
            .join("Desktop");
        if icloud.is_dir() {
            return Some(icloud);
        }
        return Some(home.join("Desktop")).filter(|path| path.exists());
    }

    None
}

/// Стандартная папка «Загрузки».
pub fn downloads_dir() -> Option<PathBuf> {
    dirs::download_dir()
}

/// Стандартная папка «Документы».
pub fn documents_dir() -> Option<PathBuf> {
    dirs::document_dir()
}

/// Стандартная папка «Изображения».
pub fn pictures_dir() -> Option<PathBuf> {
    dirs::picture_dir()
}

/// Системные уведомления на macOS не используются (только менюбар).
pub fn notify(_title: &str, _body: &str) {}

/// Путь к LaunchAgent plist в домашней библиотеке пользователя.
pub fn launch_agent_plist_path() -> io::Result<PathBuf> {
    let home = dirs::home_dir()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no home directory"))?;
    Ok(home
        .join("Library")
        .join("LaunchAgents")
        .join(format!("{LAUNCH_AGENT_LABEL}.plist")))
}

/// Путь к исполняемому файлу для LaunchAgent.
///
/// Для установленного бандла всегда используется `/Applications`, иначе —
/// текущий бинарник (например, при запуске из папки проекта).
pub fn launch_agent_program_path() -> PathBuf {
    let installed =
        PathBuf::from("/Applications/Desktop Cleaner.app/Contents/MacOS/desktop_cleaner");
    if installed.exists() {
        return installed;
    }
    std::env::current_exe().unwrap_or(installed)
}

/// Реальный статус автозапуска в системе.
///
/// `None` — если macOS не дала узнать статус (тогда UI использует значение
/// из конфигурации). `Some(true)` — plist существует, агент загружен и не
/// отключён через Системные настройки.
pub fn autostart_status() -> Option<bool> {
    let plist_path = launch_agent_plist_path().ok()?;
    if !plist_path.exists() {
        return Some(false);
    }

    let loaded = launchctl_loaded(LAUNCH_AGENT_LABEL)?;
    if !loaded {
        return Some(false);
    }

    // Пользователь мог выключить автозапуск в Системных настройках:
    // launchd при этом помечает сервис как disabled, не выгружая его.
    Some(!launchctl_disabled(LAUNCH_AGENT_LABEL).unwrap_or(false))
}

/// Синхронизирует LaunchAgent: записывает plist и включает/выключает агент.
///
/// `SuccessfulExit=false` в KeepAlive означает: macOS перезапускает процесс
/// после падения/выгрузки, но не перезапускает после обычного exit(0)
/// (например, когда пользователь нажал «Выход» в трее).
///
/// При выключении мы **не** делаем `bootout`: он завершил бы текущий
/// запущенный процесс. Вместо этого сервис помечается disabled и plist
/// удаляется — при следующем входе приложение уже не запустится.
pub fn sync_autostart(enabled: bool) -> io::Result<()> {
    let plist_path = launch_agent_plist_path()?;
    let program = launch_agent_program_path();
    sync_launch_agent_at(LAUNCH_AGENT_LABEL, &plist_path, &program, enabled)
}

fn sync_launch_agent_at(
    label: &str,
    plist_path: &Path,
    program: &Path,
    enabled: bool,
) -> io::Result<()> {
    if let Some(parent) = plist_path.parent() {
        fs::create_dir_all(parent)?;
    }

    let uid = current_uid()?;
    let domain = format!("gui/{uid}");
    let service = format!("{domain}/{label}");
    let plist_str = plist_path.to_string_lossy().into_owned();

    if !enabled {
        let _ = run_launchctl(&["disable", &service]);
        match fs::remove_file(plist_path) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err),
        }
    }

    fs::write(plist_path, launch_agent_plist(label, program))?;

    // Снимаем возможный disabled-флаг, выставленный Системными настройками
    // или предыдущим выключением автозапуска.
    let _ = run_launchctl(&["enable", &service]);

    // Если агент уже загружен (типичный случай при старте через launchd),
    // не перезагружаем его: bootout убил бы текущий процесс. Новый plist
    // всё равно вступит в силу при следующем входе в систему.
    if launchctl_loaded(label) == Some(true) {
        return Ok(());
    }

    let _ = run_launchctl(&["bootstrap", &domain, &plist_str]);
    if launchctl_loaded(label) == Some(true) {
        return Ok(());
    }

    // Fallback для старых версий macOS.
    let _ = run_launchctl(&["load", &plist_str]);
    if launchctl_loaded(label) == Some(true) {
        return Ok(());
    }

    Err(io::Error::other("could not enable LaunchAgent"))
}

fn launch_agent_plist(label: &str, program: &Path) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{label}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{program}</string>
        <string>--background</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <dict>
        <key>SuccessfulExit</key>
        <false/>
    </dict>
    <key>ProcessType</key>
    <string>Interactive</string>
</dict>
</plist>
"#,
        label = xml_escape(label),
        program = xml_escape(&program.to_string_lossy()),
    )
}

fn launchctl_loaded(label: &str) -> Option<bool> {
    let uid = current_uid().ok()?;
    let service = format!("gui/{uid}/{label}");
    run_launchctl(&["print", &service])
}

fn launchctl_disabled(label: &str) -> Option<bool> {
    let uid = current_uid().ok()?;
    let domain = format!("gui/{uid}");
    let output = Command::new("launchctl")
        .args(["print-disabled", &domain])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }

    Some(parse_disabled_services(
        &String::from_utf8_lossy(&output.stdout),
        label,
    ))
}

fn parse_disabled_services(output: &str, label: &str) -> bool {
    let needle = format!("\"{label}\"");
    output
        .lines()
        .any(|line| line.contains(&needle) && line.contains("disabled"))
}

fn run_launchctl(args: &[&str]) -> Option<bool> {
    Command::new("launchctl")
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()
        .map(|status| status.success())
}

fn current_uid() -> io::Result<String> {
    let output = Command::new("id").arg("-u").output()?;
    if !output.status.success() {
        return Err(io::Error::other("could not read uid"));
    }
    let uid = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if uid.is_empty() {
        return Err(io::Error::other("empty uid"));
    }
    Ok(uid)
}

fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Открывает путь в Finder.
pub fn open_path(path: &Path) -> io::Result<()> {
    Command::new("open").arg(path).spawn().map(|_| ())
}

/// На macOS выделение файла — это открытие содержащей его папки в Finder.
pub fn reveal_path(path: &Path) -> io::Result<()> {
    Command::new("open")
        .arg("-R")
        .arg(path)
        .spawn()
        .map(|_| ())
}

/// Просит Finder выровнять значки Рабочего стола.
///
/// Делается только для настоящего Рабочего стола, чтобы не трогать Finder
/// во время тестов с временными папками.
pub fn tidy_desktop_icons(desktop_dir: &Path) {
    if !is_real_desktop(desktop_dir) {
        return;
    }

    let _ = Command::new("osascript")
        .args([
            "-e",
            "tell application \"Finder\" to clean up window of desktop",
        ])
        .spawn();
}

fn is_real_desktop(desktop_dir: &Path) -> bool {
    let Some(real_desktop) = dirs::desktop_dir() else {
        return false;
    };

    same_directory(&real_desktop, desktop_dir)
}

fn same_directory(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }

    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Жив ли процесс (проверка через `kill -0`).
pub fn process_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Является ли процесс экземпляром Desktop Cleaner (проверка через `ps`).
pub fn process_is_desktop_cleaner(pid: u32) -> bool {
    let output = Command::new("ps")
        .args(["-p", &pid.to_string(), "-o", "comm="])
        .output();

    match output {
        Ok(output) if output.status.success() => {
            let comm = String::from_utf8_lossy(&output.stdout);
            let comm = comm.trim();
            comm.contains("desktop_cleaner") || comm.contains("Desktop Cleaner")
        }
        // Если `ps` недоступен, лучше перестраховаться и не запускать второй watcher.
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn russian_locale_detection_handles_common_forms() {
        assert!(is_russian_locale("ru_RU"));
        assert!(is_russian_locale("RU"));
        assert!(is_russian_locale(" ru-RU "));
        assert!(!is_russian_locale("en_US"));
        assert!(!is_russian_locale(""));
    }

    #[test]
    fn launch_agent_plist_has_required_keys_and_background_flag() {
        let plist = launch_agent_plist(
            "com.local.desktopcleaner",
            Path::new("/Applications/Desktop Cleaner.app/Contents/MacOS/desktop_cleaner"),
        );

        assert!(plist.contains("<key>Label</key>"));
        assert!(plist.contains("<string>com.local.desktopcleaner</string>"));
        assert!(plist.contains("<key>RunAtLoad</key>"));
        assert!(plist.contains("<key>KeepAlive</key>"));
        assert!(plist.contains("<key>SuccessfulExit</key>"));
        assert!(plist.contains("<false/>"));
        assert!(plist.contains("<string>--background</string>"));
        assert!(plist
            .contains("/Applications/Desktop Cleaner.app/Contents/MacOS/desktop_cleaner"));
    }

    #[test]
    fn launch_agent_plist_escapes_program_path() {
        let plist = launch_agent_plist("com.test", Path::new("/tmp/A&B <test>.app"));

        assert!(plist.contains("/tmp/A&amp;B &lt;test&gt;.app"));
        assert!(!plist.contains("A&B"));
    }

    #[test]
    fn disabled_services_parser_distinguishes_enabled_and_disabled() {
        let output = "\tdisabled services = {\n\
            \t\t\"com.local.desktopcleaner\" => disabled\n\
            \t\t\"com.example.other\" => enabled\n\
            \t}";
        assert!(parse_disabled_services(output, "com.local.desktopcleaner"));
        assert!(!parse_disabled_services(output, "com.example.other"));
        assert!(!parse_disabled_services(output, "com.example.missing"));

        let enabled_only = "\t\t\"com.local.desktopcleaner\" => enabled\n";
        assert!(!parse_disabled_services(
            enabled_only,
            "com.local.desktopcleaner"
        ));
    }
}
