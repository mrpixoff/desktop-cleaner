//! Конфигурация очистки рабочего стола.
//!
//! Настройки хранятся в `config.json` рядом с рабочим каталогом приложения
//! и загружаются/сохраняются методами [`Config::load`] и [`Config::save`].

use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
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
    /// Папки, которые отслеживаются и очищаются.
    ///
    /// Пустой список означает стандартный Рабочий стол — так старые конфиги
    /// и первый запуск сохраняют прежнее поведение.
    #[serde(default)]
    pub tracked_folders: Vec<PathBuf>,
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
            tracked_folders: Vec::new(),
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

    crate::platform::documents_dir()
        .or_else(|| dirs::home_dir().map(|home| home.join("Documents")))
        .unwrap_or_else(|| PathBuf::from("."))
        .join(name)
}

/// `~/Documents/Desktop_Archive` (с разумными запасными вариантами).
pub fn default_archive_dir() -> PathBuf {
    default_archive_dir_for(detect_system_language())
}

impl Config {
    /// Папки для наблюдения и очистки с учётом значения по умолчанию.
    ///
    /// Если пользователь ничего не выбрал, возвращается стандартный
    /// Рабочий стол.
    pub fn effective_tracked_folders(&self) -> Vec<PathBuf> {
        if self.tracked_folders.is_empty() {
            resolve_desktop_dir().into_iter().collect()
        } else {
            self.tracked_folders.clone()
        }
    }
}

/// Папка Рабочего стола с учётом платформенных особенностей.
///
/// macOS учитывает iCloud Drive, Windows использует `SHGetKnownFolderPath`
/// (реализация живёт в [`crate::platform`]).
pub fn resolve_desktop_dir() -> Option<PathBuf> {
    crate::platform::resolve_desktop_dir()
}

/// Определяет язык системы по локали.
///
/// Конкретная реализация (AppleLocale на macOS, реестр/локаль на Windows)
/// живёт в [`crate::platform`].
pub fn detect_system_language() -> Language {
    crate::platform::detect_system_language()
}

impl Config {
    /// Язык интерфейса с учётом автоопределения для старых конфигов.
    pub fn resolved_language(&self) -> Language {
        self.language.unwrap_or_else(detect_system_language)
    }

    /// Загрузить настройки из `config.json`.
    ///
    /// Если файла ещё нет, возвращается конфигурация по умолчанию.
    pub fn load() -> io::Result<Self> {
        Self::load_from(CONFIG_FILE)
    }

    /// Сохранить настройки в `config.json`.
    pub fn save(&self) -> io::Result<()> {
        self.save_to(CONFIG_FILE)
    }

    /// Загрузить настройки из произвольного пути (удобно для тестов).
    pub fn load_from(path: impl AsRef<Path>) -> io::Result<Self> {
        match fs::read_to_string(path) {
            Ok(contents) => {
                let mut config: Self = serde_json::from_str(&contents).map_err(invalid_data)?;
                config.migrate_legacy_defaults();
                Ok(config)
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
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

/// Реальный статус автозапуска в системе.
///
/// На macOS это LaunchAgent, на Windows — ключ `HKCU\...\Run`
/// (реализация живёт в [`crate::platform`]).
pub fn launch_agent_status() -> Option<bool> {
    crate::platform::autostart_status()
}

/// Удобная обёртка для мест, где нужен только `bool`.
pub fn launch_agent_enabled() -> bool {
    launch_agent_status().unwrap_or(false)
}

/// Синхронизирует автозапуск: включает или выключает его в системе.
///
/// Имя сохранено для совместимости с существующим UI и вызовами запуска;
/// конкретная платформенная реализация — в [`crate::platform`].
pub fn sync_launch_agent(enabled: bool) -> io::Result<()> {
    crate::platform::sync_autostart(enabled)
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
            tracked_folders: vec![dir.path().join("Desktop"), dir.path().join("Downloads")],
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
        assert!(Config::load_from(dir.path().join("missing.json")).is_ok());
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
        object.remove("tracked_folders");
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
