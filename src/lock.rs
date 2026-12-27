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
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

/// Имя файла блокировки операций (рядом с `journal.json`).
pub const OPERATIONS_LOCK: &str = "operations.lock";
/// Имя маркера открытого окна настроек (рядом с `config.json`).
pub const SETTINGS_MARKER: &str = "settings.open";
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

/// Эксклюзивный kernel lock на открытый файл. Дескриптор хранится в гарде,
/// поэтому lock освобождается при закрытии файла или смерти процесса.
pub struct FileLock {
    _file: fs::File,
}

impl FileLock {
    /// Пытается взять лок в течение `timeout`.
    ///
    /// `Ok(None)` — лок занят другим процессом/потоком. Содержимое файла и
    /// PID больше не используются для определения владельца: только `flock`
    /// определяет, свободен ли inode.
    pub fn acquire(path: &Path, timeout: Duration) -> io::Result<Option<Self>> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        // Не create_new: lock-файл может остаться после падения процесса.
        // Открываем один и тот же inode и просим ядро заблокировать его.
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(path)?;
        let deadline = Instant::now() + timeout;

        loop {
            // SAFETY: дескриптор открыт и принадлежит `file`; flock не
            // сохраняет указатель и не меняет Rust-собственность дескриптора.
            let result = unsafe {
                libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB)
            };
            if result == 0 {
                // PID нужен только для диагностики. Kernel lock уже получен;
                // сам PID права на лок не даёт.
                if let Err(err) = write_owner(&mut file) {
                    return Err(err);
                }
                return Ok(Some(Self { _file: file }));
            }

            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                if Instant::now() >= deadline {
                    return Ok(None);
                }
                continue;
            }
            if err.kind() != io::ErrorKind::WouldBlock {
                return Err(err);
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }

            let remaining = deadline.saturating_duration_since(Instant::now());
            thread::sleep(Duration::from_millis(50).min(remaining));
        }
    }
}

fn write_owner(file: &mut fs::File) -> io::Result<()> {
    file.set_len(0)?;
    write!(file, "{}", std::process::id())?;
    file.flush()
}

// FileLock намеренно не реализует Drop: удаление lock-файла создаёт гонку с
// другим процессом, который уже открыл старый inode. Закрытие `_file` в конце
// жизни гарда автоматически снимает kernel lock, а файл остаётся на месте.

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

fn pid_alive(pid: u32) -> bool {
    Command::new("kill")
        .args(["-0", &pid.to_string()])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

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
        // Параллельные тесты могут породить дочерний процесс, который на
        // мгновение унаследует fd с локом; ждём освобождения, а не требуем
        // его строго синхронно.
        assert!(
            FileLock::acquire(&path, Duration::from_secs(5))
                .expect("acquire after drop")
                .is_some(),
            "лок должен освободиться после Drop"
        );
        assert!(path.exists(), "lock-файл не должен удаляться при Drop");
    }

    #[test]
    fn stale_pid_text_does_not_bypass_kernel_lock() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(OPERATIONS_LOCK);

        // Старое содержимое не означает, что kernel lock занят или свободен.
        fs::write(&path, "999999").expect("write stale lock");
        let lock = FileLock::acquire(&path, Duration::ZERO)
            .expect("acquire")
            .expect("unlocked stale file must be usable");
        drop(lock);
        assert!(path.exists());
    }

    #[test]
    fn concurrent_attempts_have_exactly_one_owner() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join(OPERATIONS_LOCK);
        const WORKERS: usize = 16;
        let start = Arc::new(Barrier::new(WORKERS));
        let mut handles = Vec::new();

        for _ in 0..WORKERS {
            let path = path.clone();
            let start = start.clone();
            handles.push(std::thread::spawn(move || {
                start.wait();
                FileLock::acquire(&path, Duration::ZERO).expect("acquire attempt")
            }));
        }

        let mut guards = Vec::new();
        for handle in handles {
            if let Some(guard) = handle.join().expect("worker") {
                guards.push(guard);
            }
        }
        assert_eq!(guards.len(), 1, "должен остаться ровно один владелец");
        drop(guards);
        assert!(FileLock::acquire(&path, Duration::from_secs(5))
            .expect("acquire after workers")
            .is_some());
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
