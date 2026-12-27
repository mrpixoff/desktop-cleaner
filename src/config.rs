//! Конфигурация очистки рабочего стола.
//!
//! Настройки хранятся в `config.json` рядом с рабочим каталогом приложения
//! и загружаются/сохраняются методами [`Config::load`] и [`Config::save`].

use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

/// Имя файла конфигурации по умолчанию.
pub const CONFIG_FILE: &str = "config.json";

/// Что убирать с рабочего стола.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CleanMode {
    /// Убрать всё (пустой стол).
    Nothing,
    /// Убрать только скриншоты по префиксам.
    OnlyScreenshots,
    /// Убрать все отдельные файлы, папки оставить на месте.
    OnlyFolders,
    /// Убрать только файлы указанных форматов (расширений).
    SelectedFormats(Vec<String>),
}

/// Когда запускать очистку.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Timer {
    /// Сразу при запуске.
    Immediate,
    /// Раз в N минут.
    Minutes(u64),
    /// Каждый день в указанное время, например `"03:30"`.
    Daily(String),
}

/// Как сортировать перемещаемые файлы в архиве.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SortMode {
    /// По дате изменения.
    ByDate,
    /// По категории (документы, изображения и т.п.).
    ByCategory,
}

/// Язык интерфейса.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Language {
    /// English.
    En,
    /// Русский.
    Ru,
}

/// Полный набор настроек приложения.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    /// Автоматическая уборка включена (главный тумблер).
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Запускать при входе в систему и держать агент живым.
    #[serde(default = "default_true")]
    pub launch_at_login: bool,
    /// Язык интерфейса (`None` — определить по языку системы).
    #[serde(default)]
    pub language: Option<Language>,
    /// Режим очистки.
    pub mode: CleanMode,
    /// Имена или маски, которые нельзя перемещать.
    pub exceptions: Vec<String>,
    /// Префиксы имён, по которым распознаются скриншоты.
    pub screenshot_prefixes: Vec<String>,
    /// Расписание очистки.
    pub timer: Timer,
    /// Каталог архива.
    pub archive_dir: PathBuf,
    /// Через сколько дней удалять объекты из архива в Корзину (`None` — никогда).
    #[serde(default)]
    pub auto_delete_days: Option<u32>,
    /// Режим сортировки в архиве.
    pub sort_mode: SortMode,
}

fn default_true() -> bool {
    true
}

impl Default for Config {
    fn default() -> Self {
        Self::defaults_for(detect_system_language())
    }
}

impl Config {
    /// Настройки по умолчанию для выбранного языка интерфейса.
    ///
    /// Имена префиксов скриншотов и папки архива зависят от языка: иначе
    /// пользователь с английским интерфейсом видел бы русские значения
    /// (и наоборот).
    pub fn defaults_for(language: Language) -> Self {
        Self {
            enabled: true,
            launch_at_login: true,
            language: None,
            mode: CleanMode::Nothing,
            exceptions: Vec::new(),
            screenshot_prefixes: default_screenshot_prefixes(language),
            timer: Timer::Immediate,
            archive_dir: default_archive_dir_for(language),
            auto_delete_days: None,
            sort_mode: SortMode::ByDate,
        }
    }
}

/// Префиксы скриншотов по умолчанию для языка интерфейса.
///
/// В новых версиях macOS английские скриншоты называются `Screenshot …`,
/// в старых — `Screen Shot …`, в русской локали — `Снимок экрана …`.
pub fn default_screenshot_prefixes(language: Language) -> Vec<String> {
    match language {
        Language::En => vec!["Screenshot".to_string(), "Screen Shot".to_string()],
        Language::Ru => vec!["Снимок экрана".to_string(), "Screen Shot".to_string()],
    }
}

/// Старый набор префиксов по умолчанию (до разделения по языкам).
///
/// Нужен, чтобы аккуратно обновить настройки, которые пользователь ещё
/// не менял вручную.
pub fn legacy_default_screenshot_prefixes() -> Vec<String> {
    vec!["Снимок экрана".to_string(), "Screen Shot".to_string()]
}

/// `~/Documents/Desktop_Archive` для английского интерфейса и
/// `~/Documents/Архив рабочего стола` для русского.
pub fn default_archive_dir_for(language: Language) -> PathBuf {
    let name = match language {
        Language::En => "Desktop_Archive",
        Language::Ru => "Архив рабочего стола",
    };

    dirs::document_dir()
        .or_else(|| dirs::home_dir().map(|home| home.join("Documents")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join(name)
}

/// `~/Documents/Desktop_Archive` (с разумными запасными вариантами).
pub fn default_archive_dir() -> PathBuf {
    default_archive_dir_for(detect_system_language())
}

/// Ошибка «папка Рабочего стола недоступна».
pub const ERR_DESKTOP_UNAVAILABLE: &str = "the Desktop folder is unavailable";

/// Проверяет, что Рабочий стол существует, является каталогом и доступен
/// для чтения. Ни при каких условиях не подменяет его домашней папкой.
pub fn validate_desktop_dir(path: &Path) -> io::Result<()> {
    let metadata = fs::metadata(path).map_err(|err| {
        io::Error::new(
            err.kind(),
            format!("{ERR_DESKTOP_UNAVAILABLE}: {} ({err})", path.display()),
        )
    })?;
    if !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{ERR_DESKTOP_UNAVAILABLE}: {} is not a directory", path.display()),
        ));
    }

    // Открываем каталог, чтобы убедиться, что он действительно читается,
    // а не только присутствует в файловой системе.
    fs::read_dir(path).map_err(|err| {
        io::Error::new(
            err.kind(),
            format!("{ERR_DESKTOP_UNAVAILABLE}: {} ({err})", path.display()),
        )
    })?;
    Ok(())
}

/// Папка Рабочего стола с учётом iCloud Drive.
///
/// `dirs::desktop_dir()` всегда возвращает `$HOME/Desktop`. Если папка
/// отсутствует (например, Desktop вынесен в iCloud), пробуем стандартный
/// путь iCloud, а затем `$HOME/Desktop`. Домашняя папка вместо Рабочего
/// стола никогда не подставляется.
pub fn resolve_desktop_dir() -> Option<PathBuf> {
    if let Some(desktop) = dirs::desktop_dir().filter(|path| path.is_dir()) {
        return Some(canonical_existing_path(desktop));
    }

    if let Some(home) = dirs::home_dir() {
        let icloud = home
            .join("Library")
            .join("Mobile Documents")
            .join("com~apple~CloudDocs")
            .join("Desktop");
        if icloud.is_dir() {
            return Some(canonical_existing_path(icloud));
        }

        let local = home.join("Desktop");
        if local.is_dir() {
            return Some(canonical_existing_path(local));
        }
    }

    None
}

/// Возвращает канонический путь, чтобы сравнение с Desktop не зависело от
/// симлинков и lexical path iCloud Drive. Если канонизация временно
/// недоступна, сохраняем исходный путь: `validate_desktop_dir` покажет ошибку
/// вместо подмены домашней папки.
fn canonical_existing_path(path: PathBuf) -> PathBuf {
    fs::canonicalize(&path).unwrap_or(path)
}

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

impl Config {
    /// Язык интерфейса с учётом автоопределения для старых конфигов.
    pub fn resolved_language(&self) -> Language {
        self.language.unwrap_or_else(detect_system_language)
    }

    /// Загрузить настройки из `config.json`.
    ///
    /// Отсутствие файла является отдельной ошибкой `NotFound`: вызывающий
    /// код сам решает, разрешён ли первый запуск. Ошибки чтения и разбора
    /// существующего файла никогда не заменяются дефолтными настройками.
    pub fn load() -> io::Result<Self> {
        Self::load_from(CONFIG_FILE)
    }

    /// Загружает настройки либо дефолтные только для действительно отсутствующего файла.
    ///
    /// Это удобно для первого запуска. Повреждённый или недоступный существующий
    /// `config.json` по-прежнему возвращает ошибку и не перезаписывается.
    pub fn load_or_default(path: impl AsRef<Path>) -> io::Result<Self> {
        match Self::load_from(path) {
            Ok(config) => Ok(config),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(err),
        }
    }

    /// Сохранить настройки в `config.json`.
    pub fn save(&self) -> io::Result<()> {
        self.save_to(CONFIG_FILE)
    }

    /// Загрузить настройки из произвольного пути (удобно для тестов).
    pub fn load_from(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref();
        match fs::read_to_string(path) {
            Ok(contents) => {
                let mut config: Self = serde_json::from_str(&contents).map_err(invalid_data)?;
                config.migrate_legacy_defaults();
                Ok(config)
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                // `read_to_string` также возвращает NotFound для висячей
                // символической ссылки. Такой путь существует, поэтому нельзя
                // считать его первым запуском и использовать дефолты.
                match fs::symlink_metadata(path) {
                    Ok(_) => Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("config path exists but is not readable: {}", path.display()),
                    )),
                    Err(metadata_err) if metadata_err.kind() == io::ErrorKind::NotFound => Err(err),
                    Err(metadata_err) => Err(metadata_err),
                }
            }
            Err(err) => Err(err),
        }
    }

    /// Обновляет старые русские префиксы скриншотов на префиксы текущего языка.
    ///
    /// До версии с локализацией в `config.json` всегда записывались
    /// `Снимок экрана` и `Screen Shot`. Если пользователь их не менял,
    /// при английском интерфейсе новые скриншоты `Screenshot …` иначе
    /// не попадали бы в автоочистку.
    fn migrate_legacy_defaults(&mut self) {
        if self.screenshot_prefixes == legacy_default_screenshot_prefixes() {
            self.screenshot_prefixes = default_screenshot_prefixes(self.resolved_language());
        }
    }

    /// Сохранить настройки в произвольный путь (удобно для тестов).
    ///
    /// Запись атомарная: сначала во временный файл, затем `rename`.
    /// Это не даёт фоновому наблюдателю прочитать наполовину записанный JSON.
    pub fn save_to(&self, path: impl AsRef<Path>) -> io::Result<()> {
        let json = serde_json::to_string_pretty(self).map_err(invalid_data)?;
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        let tmp = temp_sibling(path);
        fs::write(&tmp, json)?;
        if let Err(err) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }
        Ok(())
    }
}

fn temp_sibling(path: &Path) -> PathBuf {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "config".to_string());
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    path.with_file_name(format!(".{name}.{}.{nanos}.tmp", std::process::id()))
}

fn invalid_data(err: serde_json::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, err)
}

/// Метка LaunchAgent в системе.
pub const LAUNCH_AGENT_LABEL: &str = "com.local.desktopcleaner";

/// Путь к LaunchAgent plist в домашней библиотеке пользователя.
pub fn launch_agent_plist_path() -> io::Result<PathBuf> {
    let home = dirs::home_dir().ok_or_else(|| {
        io::Error::new(io::ErrorKind::NotFound, "no home directory")
    })?;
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
    let installed = PathBuf::from("/Applications/Desktop Cleaner.app/Contents/MacOS/desktop_cleaner");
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
pub fn launch_agent_status() -> Option<bool> {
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

/// Удобная обёртка для мест, где нужен только `bool`.
pub fn launch_agent_enabled() -> bool {
    launch_agent_status().unwrap_or(false)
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
pub fn sync_launch_agent(enabled: bool) -> io::Result<()> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_have_expected_values() {
        let config = Config::defaults_for(Language::En);

        assert_eq!(config.mode, CleanMode::Nothing);
        assert_eq!(config.timer, Timer::Immediate);
        assert_eq!(config.sort_mode, SortMode::ByDate);
        assert_eq!(config.language, None);
        assert!(config.launch_at_login);
        assert!(config.exceptions.is_empty());
        assert_eq!(
            config.screenshot_prefixes,
            vec!["Screenshot".to_string(), "Screen Shot".to_string()]
        );
        assert_eq!(
            config.archive_dir.file_name().and_then(|name| name.to_str()),
            Some("Desktop_Archive")
        );
    }

    #[test]
    fn defaults_are_localized_and_match_modern_macos_screenshots() {
        let en = Config::defaults_for(Language::En);
        assert!(en.screenshot_prefixes.iter().any(|p| p == "Screenshot"));
        assert!(
            !en.screenshot_prefixes.iter().any(|p| p.contains("Снимок")),
            "в английских настройках не должно быть русских префиксов"
        );

        let ru = Config::defaults_for(Language::Ru);
        assert!(ru.screenshot_prefixes.iter().any(|p| p == "Снимок экрана"));
        assert_eq!(
            ru.archive_dir.file_name().and_then(|name| name.to_str()),
            Some("Архив рабочего стола")
        );
    }

    #[test]
    fn save_and_load_roundtrip() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("config.json");

        let config = Config {
            enabled: true,
            launch_at_login: false,
            language: Some(Language::Ru),
            mode: CleanMode::SelectedFormats(vec!["pdf".into(), "png".into()]),
            exceptions: vec!["important.docx".into()],
            screenshot_prefixes: vec!["Screenshot".into()],
            timer: Timer::Daily("03:30".into()),
            archive_dir: dir.path().join("archive"),
            auto_delete_days: Some(7),
            sort_mode: SortMode::ByCategory,
        };

        config.save_to(&path).expect("save");
        let loaded = Config::load_from(&path).expect("load");

        assert_eq!(loaded, config);
        let missing = dir.path().join("missing.json");
        assert_eq!(
            Config::load_from(&missing)
                .expect_err("missing config is not an existing config")
                .kind(),
            io::ErrorKind::NotFound
        );
        assert!(Config::load_or_default(&missing).is_ok());
    }

    #[test]
    fn missing_new_fields_default_for_legacy_config() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("config.json");

        Config::default().save_to(&path).expect("save");
        let mut value: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let object = value.as_object_mut().unwrap();
        object.remove("enabled");
        object.remove("auto_delete_days");
        object.remove("language");
        object.remove("launch_at_login");
        fs::write(&path, serde_json::to_string_pretty(&value).unwrap()).unwrap();

        let loaded = Config::load_from(&path).expect("load");
        assert!(loaded.enabled);
        assert!(loaded.launch_at_login);
        assert_eq!(loaded.auto_delete_days, None);
        assert_eq!(loaded.language, None);
    }

    #[test]
    fn legacy_russian_prefixes_are_migrated_for_english_config() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("config.json");

        let mut config = Config::defaults_for(Language::En);
        config.language = Some(Language::En);
        config.screenshot_prefixes = legacy_default_screenshot_prefixes();
        config.save_to(&path).expect("save");

        let loaded = Config::load_from(&path).expect("load");
        assert_eq!(
            loaded.screenshot_prefixes,
            default_screenshot_prefixes(Language::En)
        );
        assert!(loaded.screenshot_prefixes.iter().any(|p| p == "Screenshot"));
    }

    #[test]
    fn custom_screenshot_prefixes_are_never_migrated() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("config.json");

        let mut config = Config::defaults_for(Language::En);
        config.language = Some(Language::En);
        config.screenshot_prefixes = vec!["MyShot".to_string()];
        config.save_to(&path).expect("save");

        let loaded = Config::load_from(&path).expect("load");
        assert_eq!(loaded.screenshot_prefixes, vec!["MyShot".to_string()]);
    }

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
        assert!(plist.contains("/Applications/Desktop Cleaner.app/Contents/MacOS/desktop_cleaner"));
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

    #[test]
    fn unavailable_desktop_dir_is_rejected() {
        let root = tempfile::tempdir().expect("temp dir");
        let missing = root.path().join("missing-desktop");

        let err = validate_desktop_dir(&missing).expect_err("missing Desktop must be rejected");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
        assert!(
            err.to_string().contains(ERR_DESKTOP_UNAVAILABLE),
            "ошибка должна явно говорить о недоступном Рабочем столе: {err}"
        );

        let file = root.path().join("not-a-directory");
        fs::write(&file, "x").unwrap();
        let err = validate_desktop_dir(&file).expect_err("file is not a Desktop");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains(ERR_DESKTOP_UNAVAILABLE));

        validate_desktop_dir(root.path()).expect("existing readable directory is valid");
    }

    #[cfg(unix)]
    #[test]
    fn canonical_desktop_path_resolves_symlinks() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("iCloud-Desktop");
        fs::create_dir(&target).expect("create target");
        let link = dir.path().join("Desktop");
        symlink(&target, &link).expect("create Desktop symlink");

        assert_eq!(
            canonical_existing_path(link),
            fs::canonicalize(target).expect("canonical target")
        );
    }

    #[test]
    fn invalid_existing_config_is_not_replaced_by_defaults() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("config.json");
        let broken = "{ definitely not valid json";
        fs::write(&path, broken).expect("write broken config");

        let err = Config::load_from(&path).expect_err("broken config must be an error");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(Config::load_or_default(&path).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), broken);
    }

    #[test]
    fn unreadable_existing_config_is_not_replaced_by_defaults() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("config.json");
        fs::create_dir(&path).expect("create unreadable config path");

        assert!(Config::load_or_default(&path).is_err());
        assert!(path.is_dir(), "existing config path must not be replaced");
    }

    #[cfg(unix)]
    #[test]
    fn dangling_config_symlink_is_not_a_missing_first_run() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("config.json");
        symlink(dir.path().join("missing-target"), &path).expect("create dangling symlink");

        let err = Config::load_or_default(&path)
            .expect_err("dangling config symlink must fail closed");
        assert_ne!(err.kind(), io::ErrorKind::NotFound);
        assert!(
            fs::symlink_metadata(&path)
                .expect("symlink must remain")
                .file_type()
                .is_symlink()
        );
    }

    #[test]
    fn atomic_save_leaves_no_temp_files() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("config.json");

        Config::default().save_to(&path).expect("save");
        Config::default().save_to(&path).expect("save again");

        let leftovers: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "временные файлы не должны оставаться");
        assert!(Config::load_from(&path).is_ok());
    }
}
