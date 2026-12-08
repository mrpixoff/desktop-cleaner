//! Межпроцессная координация уборки.
//!
//! Окно настроек живёт отдельным процессом, а фоновый наблюдатель — в
//! основном. Если оба одновременно начнут уборку или Undo, они могут
//! перенести одни и те же файлы и перезаписать друг другу `journal.json`.
//! Поэтому все операции, меняющие Рабочий стол и журнал, выполняются под
//! одним файловым локом.
//!
//! Дополнительно окно настроек оставляет маркер `settings.open`. Пока он
//! жив, фоновый наблюдатель не запускает автоматическую уборку: иначе файлы
//! могли бы исчезнуть прямо во время настройки расписания.

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

/// Имя файла блокировки операций (рядом с `journal.json`).
pub const OPERATIONS_LOCK: &str = "operations.lock";
/// Имя маркера открытого окна настроек (рядом с `config.json`).
pub const SETTINGS_MARKER: &str = "settings.open";
/// Блокировку, которая держится дольше этого времени, считаем зависшей.
const STALE_LOCK_AFTER: Duration = Duration::from_secs(10 * 60);
/// Маркер без PID считаем «только что созданным» в течение этого времени.
const EMPTY_MARKER_GRACE: Duration = Duration::from_secs(2);

/// Путь к файлу блокировки для заданного журнала.
pub fn operations_lock_path(journal_path: &Path) -> PathBuf {
    journal_path.with_file_name(OPERATIONS_LOCK)
}

/// Путь к маркеру открытых настроек для заданного конфига.
pub fn settings_marker_path(config_path: &Path) -> PathBuf {
    config_path.with_file_name(SETTINGS_MARKER)
}

/// Эксклюзивный лок на файл. Освобождается при `Drop`.
pub struct FileLock {
    path: PathBuf,
    pid: u32,
}

impl FileLock {
    /// Пытается взять лок в течение `timeout`.
    ///
    /// `Ok(None)` — лок занят другим процессом/потоком.
    pub fn acquire(path: &Path, timeout: Duration) -> io::Result<Option<Self>> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        let deadline = Instant::now() + timeout;
        loop {
            match OpenOptions::new().write(true).create_new(true).open(path) {
                Ok(mut file) => {
                    let pid = std::process::id();
                    if let Err(err) = write!(file, "{pid}") {
                        let _ = fs::remove_file(path);
                        return Err(err);
                    }
                    return Ok(Some(Self {
                        path: path.to_path_buf(),
                        pid,
                    }));
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                    if lock_is_stale(path) {
                        // Владелец умер, не успев удалить файл.
                        let _ = fs::remove_file(path);
                        continue;
                    }

                    if Instant::now() >= deadline {
                        return Ok(None);
                    }
                    thread::sleep(Duration::from_millis(50));
                }
                Err(err) => return Err(err),
            }
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // Удаляем только свой лок: если файл пересоздал другой процесс,
        // не трогаем его.
        if read_pid(&self.path) == Some(self.pid) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Маркер «окно настроек открыто». Удаляется при `Drop`.
pub struct SettingsPresence {
    path: PathBuf,
    pid: u32,
}

impl SettingsPresence {
    pub fn create(path: &Path) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        let pid = std::process::id();
        fs::write(path, pid.to_string())?;
        Ok(Self {
            path: path.to_path_buf(),
            pid,
        })
    }
}

impl Drop for SettingsPresence {
    fn drop(&mut self) {
        if read_pid(&self.path) == Some(self.pid) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Открыто ли сейчас окно настроек (в этом или другом процессе).
pub fn settings_window_open(config_path: &Path) -> bool {
    let path = settings_marker_path(config_path);
    match read_pid(&path) {
        Some(pid) if pid_alive(pid) => true,
        Some(_) => {
            // Процесс настроек завершился, не успев убрать маркер.
            let _ = fs::remove_file(&path);
            false
        }
        None => {
            // Маркер мог быть создан секунду назад, до записи PID.
            path.exists() && modified_ago(&path).is_some_and(|age| age < EMPTY_MARKER_GRACE)
        }
    }
}

fn lock_is_stale(path: &Path) -> bool {
    match read_pid(path) {
        Some(pid) => {
            // Живой PID может быть переиспользован другим процессом,
            // поэтому очень старую блокировку тоже считаем зависшей.
            !pid_alive(pid) || modified_ago(path).is_some_and(|age| age > STALE_LOCK_AFTER)
        }
        // Пустой/битый лок — ждём пару секунд, затем считаем зависшим.
        None => modified_ago(path).is_some_and(|age| age > EMPTY_MARKER_GRACE),
    }
}

fn read_pid(path: &Path) -> Option<u32> {
    let contents = fs::read_to_string(path).ok()?;
    contents.trim().parse().ok()
}

fn modified_ago(path: &Path) -> Option<Duration> {
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
}

#[cfg(unix)]
fn pid_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// На Windows проверяем процесс через Win32: `kill -0` там нет.
#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    const STILL_ACTIVE: u32 = 259;

    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut code = 0u32;
        let alive = GetExitCodeProcess(handle, &mut code).is_ok() && code == STILL_ACTIVE;
        let _ = CloseHandle(handle);
        alive
    }
}

#[cfg(not(any(unix, windows)))]
fn pid_alive(_pid: u32) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_is_exclusive_and_released_on_drop() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(OPERATIONS_LOCK);

        let first = FileLock::acquire(&path, Duration::ZERO)
            .expect("acquire")
            .expect("free");
        assert!(
            FileLock::acquire(&path, Duration::ZERO)
                .expect("acquire second")
                .is_none(),
            "второй лок не должен захватываться"
        );

        drop(first);
        assert!(
            FileLock::acquire(&path, Duration::ZERO)
                .expect("acquire after drop")
                .is_some()
        );
    }

    #[test]
    fn stale_lock_from_dead_process_is_reclaimed() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(OPERATIONS_LOCK);

        // PID, который почти наверняка не существует.
        fs::write(&path, "999999").expect("write stale lock");

        let lock = FileLock::acquire(&path, Duration::from_secs(1))
            .expect("acquire")
            .expect("stale lock must be reclaimed");
        drop(lock);
    }

    #[test]
    fn settings_marker_tracks_window_lifetime() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config_path = dir.path().join("config.json");

        assert!(!settings_window_open(&config_path));

        let presence = SettingsPresence::create(&settings_marker_path(&config_path))
            .expect("create marker");
        assert!(settings_window_open(&config_path));

        drop(presence);
        assert!(!settings_window_open(&config_path));
    }

    #[test]
    fn stale_settings_marker_is_cleaned_up() {
        let dir = tempfile::tempdir().expect("temp dir");
        let config_path = dir.path().join("config.json");
        fs::write(settings_marker_path(&config_path), "999999").expect("write marker");

        assert!(!settings_window_open(&config_path));
        assert!(!settings_marker_path(&config_path).exists());
    }
}
