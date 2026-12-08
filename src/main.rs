//! Точка входа: менюбар/трей + фоновый наблюдатель, а окно настроек
//! запускается отдельным процессом (`--settings`), чтобы не держать память.

// В релизной сборке Windows не показываем консольное окно.
#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

mod selftest;

use desktop_cleaner::config::{Config, Language};
use desktop_cleaner::engine::start_watcher;
use desktop_cleaner::ui;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

fn main() {
    if let Err(err) = run() {
        eprintln!("desktop_cleaner: {err}");
        std::process::exit(1);
    }
}

/// Разбирает `--lang ru|en` (или `--lang=ru`) для CI-скриншотов.
fn requested_language(args: &[String]) -> Option<Language> {
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let value = if let Some(value) = arg.strip_prefix("--lang=") {
            Some(value)
        } else if arg == "--lang" {
            args.next().map(String::as_str)
        } else {
            None
        };

        if let Some(value) = value {
            return match value.to_ascii_lowercase().as_str() {
                "ru" | "russian" => Some(Language::Ru),
                "en" | "english" => Some(Language::En),
                _ => None,
            };
        }
    }
    None
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let data_dir = dirs::config_dir()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no config directory"))?
        .join("DesktopCleaner");
    fs::create_dir_all(&data_dir)?;

    let config_path = data_dir.join("config.json");
    let journal_path = data_dir.join("journal.json");
    let pid_path = data_dir.join("app.pid");

    // Дочерний процесс: только окно настроек, без менюбара.
    let args: Vec<String> = std::env::args().skip(1).collect();
    let test_mode = args.iter().any(|arg| arg == "--test-mode");
    if test_mode || args.iter().any(|arg| arg == "--settings") {
        if test_mode {
            // В CI не показываем системные тосты: headless-сессия не должна
            // зависеть от WinRT.
            std::env::set_var("DESKTOP_CLEANER_NO_NOTIFY", "1");

            // Функциональная проверка: файлы, автозапуск, уборка, Undo.
            selftest::run(&data_dir, &config_path, &journal_path);

            // `--lang ru` переключает язык перед снимком экрана.
            if let Some(language) = requested_language(&args) {
                let mut config = Config::load_from(&config_path).unwrap_or_default();
                config.language = Some(language);
                let _ = config.save_to(&config_path);
            }

            let tracked_dirs = Config::load_from(&config_path)
                .unwrap_or_default()
                .effective_tracked_folders();

            // Показываем окно несколько секунд и выходим сами, чтобы сборка
            // могла снять скриншот и не оставить висящий процесс.
            let log_path = data_dir.join("test-mode.log");
            let _ = fs::write(&log_path, "settings window starting\n");
            std::thread::spawn(|| {
                std::thread::sleep(Duration::from_secs(20));
                std::process::exit(0);
            });

            let result = ui::run_settings_window(config_path, journal_path, tracked_dirs);
            let message = match &result {
                Ok(()) => "settings window closed normally\n".to_string(),
                Err(err) => format!("settings window error: {err}\n"),
            };
            let _ = fs::write(&log_path, message);
            result?;
            return Ok(());
        }

        let tracked_dirs = Config::load_from(&config_path)
            .unwrap_or_default()
            .effective_tracked_folders();
        ui::run_settings_window(config_path, journal_path, tracked_dirs)?;
        return Ok(());
    }
    let background = args.iter().any(|arg| arg == "--background");

    // Single instance: если фоновый процесс уже жив, не запускаем второй watcher.
    // При старте через launchd (`--background`) тихо выходим, чтобы включение
    // автозапуска из настроек не открывало лишнее окно.
    let Some(_pid_guard) = PidGuard::acquire(&pid_path)? else {
        if !background {
            if let Err(err) = ui::spawn_settings_window() {
                eprintln!("desktop_cleaner: не удалось открыть настройки: {err}");
            }
        }
        return Ok(());
    };

    let config_existed = config_path.exists();
    let mut startup_config =
        desktop_cleaner::config::Config::load_from(&config_path).unwrap_or_default();

    if !config_existed {
        // Первый запуск: ставим агент, если так настроено по умолчанию.
        if startup_config.launch_at_login {
            if let Err(err) = desktop_cleaner::config::sync_launch_agent(true) {
                eprintln!("desktop_cleaner: не удалось включить автозапуск: {err}");
            }
        }
    } else if let Some(actual) = desktop_cleaner::config::launch_agent_status() {
        // Состояние галочки должно совпадать с реальным положением в системе:
        // пользователь мог изменить автозапуск через Системные настройки.
        if actual != startup_config.launch_at_login {
            startup_config.launch_at_login = actual;
            if let Err(err) = startup_config.save_to(&config_path) {
                eprintln!("desktop_cleaner: не удалось сохранить статус автозапуска: {err}");
            }
        }
    }

    // Первый запуск: сразу показываем настройки.
    if !config_path.exists() {
        if let Err(err) = ui::spawn_settings_window() {
            eprintln!("desktop_cleaner: не удалось открыть настройки: {err}");
        }
    }

    let tracked_dirs = startup_config.effective_tracked_folders();
    if tracked_dirs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no desktop directory",
        )
        .into());
    }

    let stop_signal = Arc::new(AtomicBool::new(false));
    spawn_watcher_when_ready(
        config_path.clone(),
        journal_path.clone(),
        tracked_dirs.clone(),
        stop_signal.clone(),
    );

    ui::run_tray(config_path, journal_path, stop_signal.clone())?;
    stop_signal.store(true, Ordering::Relaxed);

    Ok(())
}

/// Не запускает уборку, пока пользователь не сохранил config.json,
/// чтобы дефолтные настройки не тронули рабочий стол на первом запуске.
fn spawn_watcher_when_ready(
    config_path: PathBuf,
    journal_path: PathBuf,
    tracked_dirs: Vec<PathBuf>,
    stop_signal: Arc<AtomicBool>,
) {
    thread::spawn(move || {
        while !config_path.exists() {
            if stop_signal.load(Ordering::Relaxed) {
                return;
            }
            thread::sleep(Duration::from_millis(200));
        }

        start_watcher(tracked_dirs, config_path, journal_path, stop_signal);
    });
}

/// Проверяет, жив ли уже основной фоновый процесс по PID-файлу.
fn another_instance_running(pid_path: &Path) -> bool {
    let Ok(contents) = fs::read_to_string(pid_path) else {
        return false;
    };

    let Ok(pid) = contents.trim().parse::<u32>() else {
        return false;
    };

    if pid == std::process::id() || !process_alive(pid) {
        return false;
    }

    // PID мог быть переиспользован другим процессом — не блокируем запуск.
    process_is_desktop_cleaner(pid)
}

fn process_alive(pid: u32) -> bool {
    desktop_cleaner::platform::process_alive(pid)
}

fn process_is_desktop_cleaner(pid: u32) -> bool {
    desktop_cleaner::platform::process_is_desktop_cleaner(pid)
}

/// Удаляет PID-файл при выходе основного процесса.
struct PidGuard {
    path: PathBuf,
    pid: u32,
}

impl PidGuard {
    /// Атомарно занимает PID-файл. `Ok(None)` — уже работает другой экземпляр.
    fn acquire(path: &Path) -> io::Result<Option<Self>> {
        if another_instance_running(path) {
            return Ok(None);
        }

        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        let pid = std::process::id();
        for _ in 0..2 {
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
            {
                Ok(mut file) => {
                    if let Err(err) = file.write_all(pid.to_string().as_bytes()) {
                        let _ = fs::remove_file(path);
                        return Err(err);
                    }
                    return Ok(Some(Self {
                        path: path.to_path_buf(),
                        pid,
                    }));
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                    // Первый процесс мог только что создать файл и ещё не успеть
                    // записать PID — даём ему несколько миллисекунд.
                    for _ in 0..10 {
                        if another_instance_running(path) {
                            return Ok(None);
                        }
                        thread::sleep(Duration::from_millis(20));
                    }

                    // Файл остался от упавшего процесса — забираем его себе.
                    let _ = fs::remove_file(path);
                }
                Err(err) => return Err(err),
            }
        }

        Ok(None)
    }
}

impl Drop for PidGuard {
    fn drop(&mut self) {
        // Удаляем только свой PID-файл, чтобы не снести чужой при гонке.
        let Ok(contents) = fs::read_to_string(&self.path) else {
            return;
        };
        if contents.trim().parse::<u32>().ok() == Some(self.pid) {
            let _ = fs::remove_file(&self.path);
        }
    }
}
