//! Движок очистки: разовый проход и фоновое наблюдение за рабочим столом.

use crate::archive::{cleanup_expired_archive, move_to_archive};
use crate::classify::should_archive;
use crate::config::{Config, Language, Timer};
use crate::journal::{Journal, MovedItem};
use crate::lock::{operations_lock_path, settings_window_open, FileLock};
use chrono::Local;
use notify::{RecursiveMode, Watcher};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

/// Ошибка «архив совпадает с Рабочим столом».
pub const ERR_ARCHIVE_IS_DESKTOP: &str = "the archive folder must not be the Desktop";
/// Сколько ждать освобождения лока уборки/Undo.
const OPERATION_LOCK_TIMEOUT: Duration = Duration::from_secs(5);

/// Пауза тишины после последнего события в режиме `Immediate`.
const DEBOUNCE: Duration = Duration::from_secs(3);
/// Как часто проверять возраст файлов в режиме `Minutes`.
const MINUTES_POLL_INTERVAL: Duration = Duration::from_secs(30);
/// Как часто сверять время в режиме `Daily`.
const DAILY_POLL_INTERVAL: Duration = Duration::from_secs(5);
/// Шаг ожидания событий, чтобы замечать сигнал остановки.
const POLL_TICK: Duration = Duration::from_millis(200);
/// Как часто перечитывать config.json, чтобы замечать паузу/возобновление.
const CONFIG_REFRESH_INTERVAL: Duration = Duration::from_secs(2);
/// Как часто проверять срок хранения архива, если автоудаление включено.
const ARCHIVE_CLEANUP_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// Пауза между итерациями, после которой считаем, что Mac выходил из сна.
const WAKE_GAP: Duration = Duration::from_secs(30);

/// Один проход уборки верхнего уровня `desktop_dir`.
///
/// Внутрь папок не заходим: папка либо переносится целиком, либо остаётся.
/// Перемещения записываются одной пачкой в журнал, если было перемещено
/// хотя бы что-то. Возвращает количество убранных объектов.
pub fn run_cleanup_once(
    desktop_dir: &Path,
    config: &Config,
    journal_path: &Path,
) -> io::Result<usize> {
    run_cleanup_filtered(&[desktop_dir.to_path_buf()], config, journal_path, None)
}

/// Один проход уборки по нескольким отслеживаемым папкам.
pub fn run_cleanup_many(
    dirs: &[PathBuf],
    config: &Config,
    journal_path: &Path,
) -> io::Result<usize> {
    run_cleanup_filtered(dirs, config, journal_path, None)
}

/// Фоновый цикл очистки. Рассчитан на запуск в отдельном потоке.
///
/// * при старте делает проход, если [`Timer::Immediate`];
/// * слушает изменения `desktop_dir` через notify (FSEvents на macOS);
/// * перечитывает `config_path` при каждом событии и перед каждой уборкой;
/// * поддерживает все три режима таймера;
/// * завершается, когда `stop_signal` выставлен в `true`.
pub fn start_watcher(
    tracked_dirs: Vec<PathBuf>,
    config_path: PathBuf,
    journal_path: PathBuf,
    stop_signal: Arc<AtomicBool>,
) {
    let (sender, receiver) = mpsc::channel();
    let mut watcher = match notify::recommended_watcher(
        move |result: notify::Result<notify::Event>| {
            let _ = sender.send(result);
        },
    ) {
        Ok(watcher) => watcher,
        Err(err) => {
            eprintln!("desktop_cleaner: не удалось создать наблюдателя: {err}");
            return;
        }
    };

    let mut active_dirs = tracked_dirs;
    for dir in &active_dirs {
        if let Err(err) = watcher.watch(dir, RecursiveMode::NonRecursive) {
            eprintln!(
                "desktop_cleaner: не удалось наблюдать за {}: {err}",
                dir.display()
            );
        }
    }

    let mut config = Config::load_from(&config_path).unwrap_or_default();
    sync_watched_dirs(
        &mut watcher,
        &mut active_dirs,
        config.effective_tracked_folders(),
    );

    let mut last_archive_cleanup = Instant::now();

    if config.enabled
        && matches!(&config.timer, Timer::Immediate)
        && !settings_window_open(&config_path)
    {
        run_and_log(&active_dirs, &config, &journal_path);
        cleanup_archive_if_due(&config, &mut last_archive_cleanup, true);
        drain_events(&receiver);
    }

    let mut last_event: Option<Instant> = None;
    let mut last_poll = Instant::now();
    let mut last_config_refresh = Instant::now();
    let mut last_daily_date: Option<String> = None;
    let mut last_wall = SystemTime::now();

    while !stop_signal.load(Ordering::Relaxed) {
        // `Instant` на macOS может «замирать» во время сна, а `SystemTime`
        // продолжает идти. Большой разрыв означает пробуждение — после него
        // нужно сразу проверить папки, не дожидаясь событий FSEvents.
        let now_wall = SystemTime::now();
        let woke_from_sleep = long_gap_since(last_wall, now_wall);
        last_wall = now_wall;

        if woke_from_sleep {
            config = reload_and_sync(
                &config_path,
                &config,
                &mut watcher,
                &mut active_dirs,
            );
            if config.enabled && !settings_window_open(&config_path) {
                match config.timer.clone() {
                    Timer::Immediate => last_event = Some(Instant::now()),
                    Timer::Minutes(minutes) => {
                        let min_age = Duration::from_secs(minutes.saturating_mul(60));
                        if let Err(err) = run_cleanup_filtered(
                            &active_dirs,
                            &config,
                            &journal_path,
                            Some(min_age),
                        ) {
                            eprintln!("desktop_cleaner: уборка после сна не удалась: {err}");
                        }
                        cleanup_archive_if_due(&config, &mut last_archive_cleanup, true);
                        last_poll = Instant::now();
                    }
                    Timer::Daily(_) => {
                        // Дадим ветке Daily сразу выполнить догоняющую проверку.
                        last_poll = Instant::now() - DAILY_POLL_INTERVAL;
                    }
                }
            }
        }

        match receiver.recv_timeout(POLL_TICK) {
            Ok(_) => {
                // Настройки могли измениться в окне настроек — читаем заново.
                config = reload_and_sync(
                    &config_path,
                    &config,
                    &mut watcher,
                    &mut active_dirs,
                );
                // В режимах Minutes/Daily события файловой системы не должны
                // запускать уборку — там работает только периодический тикер.
                if config.enabled && matches!(config.timer, Timer::Immediate) {
                    last_event = Some(Instant::now());
                }
                drain_events(&receiver);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }

        // Периодически подхватываем переключение автоочистки из трея,
        // даже если в отслеживаемых папках не было событий.
        if last_config_refresh.elapsed() >= CONFIG_REFRESH_INTERVAL {
            last_config_refresh = Instant::now();
            config = reload_and_sync(
                &config_path,
                &config,
                &mut watcher,
                &mut active_dirs,
            );
        }

        if !config.enabled {
            last_event = None;
        }

        // Раз в час проверяем срок хранения архива независимо от таймера уборки.
        cleanup_archive_if_due(&config, &mut last_archive_cleanup, false);

        match config.timer.clone() {
            Timer::Immediate => {
                let debounce_elapsed = last_event.is_some_and(|at| at.elapsed() >= DEBOUNCE);
                if debounce_elapsed {
                    last_event = None;
                    config = reload_and_sync(
                        &config_path,
                        &config,
                        &mut watcher,
                        &mut active_dirs,
                    );

                    if config.enabled
                        && matches!(&config.timer, Timer::Immediate)
                        && !settings_window_open(&config_path)
                    {
                        run_and_log(&active_dirs, &config, &journal_path);
                        cleanup_archive_if_due(&config, &mut last_archive_cleanup, true);
                    }

                    // События от собственных перемещений не должны запускать новый проход.
                    drain_events(&receiver);
                    last_poll = Instant::now();
                }
            }
            Timer::Minutes(_) => {
                last_event = None;

                if last_poll.elapsed() >= MINUTES_POLL_INTERVAL {
                    last_poll = Instant::now();
                    config = reload_and_sync(
                        &config_path,
                        &config,
                        &mut watcher,
                        &mut active_dirs,
                    );

                    if let Timer::Minutes(minutes) = &config.timer {
                        if !config.enabled || settings_window_open(&config_path) {
                            continue;
                        }
                        let min_age = Duration::from_secs(minutes.saturating_mul(60));
                        if let Err(err) = run_cleanup_filtered(
                            &active_dirs,
                            &config,
                            &journal_path,
                            Some(min_age),
                        ) {
                            eprintln!("desktop_cleaner: уборка по таймеру не удалась: {err}");
                        }
                        cleanup_archive_if_due(&config, &mut last_archive_cleanup, true);
                    }
                }
            }
            Timer::Daily(_) => {
                last_event = None;

                if last_poll.elapsed() >= DAILY_POLL_INTERVAL {
                    last_poll = Instant::now();
                    config = reload_and_sync(
                        &config_path,
                        &config,
                        &mut watcher,
                        &mut active_dirs,
                    );

                    if !config.enabled || settings_window_open(&config_path) {
                        continue;
                    }

                    if let Timer::Daily(schedule) = &config.timer {
                        let now = Local::now();
                        let today = now.format("%Y-%m-%d").to_string();

                        // «Догоняем» расписание, если компьютер спал или приложение
                        // запустилось позже указанного времени. Один проход
                        // в сутки, без пропусков из-за сна/блокировки экрана.
                        if daily_due(now, schedule, last_daily_date.as_deref()) {
                            last_daily_date = Some(today);
                            run_and_log(&active_dirs, &config, &journal_path);
                            cleanup_archive_if_due(&config, &mut last_archive_cleanup, true);
                        }
                    }
                }
            }
        }
    }
}

/// Перечитывает конфиг и, если набор папок изменился, переподписывает watcher.
fn reload_and_sync<W: notify::Watcher>(
    config_path: &Path,
    fallback: &Config,
    watcher: &mut W,
    active_dirs: &mut Vec<PathBuf>,
) -> Config {
    let config = reload_config(config_path, fallback);
    sync_watched_dirs(watcher, active_dirs, config.effective_tracked_folders());
    config
}

fn sync_watched_dirs<W: notify::Watcher>(
    watcher: &mut W,
    active_dirs: &mut Vec<PathBuf>,
    desired: Vec<PathBuf>,
) {
    if *active_dirs == desired {
        return;
    }

    for dir in active_dirs.iter() {
        let _ = watcher.unwatch(dir);
    }
    for dir in &desired {
        if let Err(err) = watcher.watch(dir, RecursiveMode::NonRecursive) {
            eprintln!(
                "desktop_cleaner: не удалось наблюдать за {}: {err}",
                dir.display()
            );
        }
    }
    *active_dirs = desired;
}

/// Общая реализация прохода с необязательным фильтром по возрасту.
fn run_cleanup_filtered(
    dirs: &[PathBuf],
    config: &Config,
    journal_path: &Path,
    min_age: Option<Duration>,
) -> io::Result<usize> {
    // Окно настроек и фоновый наблюдатель — разные процессы. Без общего
    // лока они могут одновременно перенести одни и те же файлы, потерять
    // пачку в journal.json и сломать Undo. Ждём до 5 секунд: ручная уборка
    // должна дождаться текущего прохода, а не молча вернуть «0».
    let Some(_lock) = FileLock::acquire(
        &operations_lock_path(journal_path),
        OPERATION_LOCK_TIMEOUT,
    )?
    else {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "another cleanup or undo is already running",
        ));
    };

    if dirs.len() == 1 && same_directory(&dirs[0], &config.archive_dir) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            ERR_ARCHIVE_IS_DESKTOP,
        ));
    }

    let archive_identity = fs::canonicalize(&config.archive_dir).ok();
    let mut journal = Journal::load_from(journal_path)?;
    let mut moved: Vec<MovedItem> = Vec::new();

    for dir in dirs {
        // Если папок несколько, архив внутри одной из них просто пропускаем.
        if same_directory(dir, &config.archive_dir) {
            continue;
        }

        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(err) => {
                if dirs.len() == 1 {
                    save_moved(&mut journal, moved, journal_path)?;
                    return Err(err);
                }
                eprintln!(
                    "desktop_cleaner: не удалось прочитать {}: {err}",
                    dir.display()
                );
                continue;
            }
        };

        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) => {
                    save_moved(&mut journal, moved, journal_path)?;
                    return Err(err);
                }
            };
            let path = entry.path();

            // Архив может лежать прямо в отслеживаемой папке — его нельзя
            // переносить в самого себя.
            if path == config.archive_dir
                || (path.is_dir()
                    && archive_identity
                        .as_ref()
                        .is_some_and(|archive| fs::canonicalize(&path).ok().as_ref() == Some(archive)))
            {
                continue;
            }

            if !should_archive(&path, config) {
                continue;
            }

            if let Some(min_age) = min_age {
                match file_age(&entry) {
                    Some(age) if age >= min_age => {}
                    _ => continue,
                }
            }

            match move_to_archive(&path, config) {
                Ok(destination) => moved.push(MovedItem {
                    from: path,
                    to: destination,
                }),
                // Объект исчез между чтением каталога и переносом — не ошибка.
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => {
                    save_moved(&mut journal, moved, journal_path)?;
                    return Err(err);
                }
            }
        }
    }

    let count = moved.len();
    save_moved(&mut journal, moved, journal_path)?;

    // Finder иногда оставляет пустые «дыры» на месте убранных файлов.
    // Просим платформенный слой выровнять значки; macOS сам решает,
    // трогать ли Finder (временные папки в тестах не затрагиваются).
    if count > 0 {
        for dir in dirs {
            crate::platform::tidy_desktop_icons(dir);
        }

        let body = match config.resolved_language() {
            Language::Ru => format!(
                "Перенесено объектов: {count}. Откат доступен в трее."
            ),
            Language::En => format!(
                "Moved {count} items to archive. Undo is available from the tray."
            ),
        };
        crate::platform::notify("Desktop Cleaner", &body);
    }

    Ok(count)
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

fn save_moved(
    journal: &mut Journal,
    moved: Vec<MovedItem>,
    journal_path: &Path,
) -> io::Result<()> {
    if moved.is_empty() {
        return Ok(());
    }

    journal.record_batch(moved);
    journal.save_to(journal_path)
}

fn reload_config(config_path: &Path, fallback: &Config) -> Config {
    Config::load_from(config_path).unwrap_or_else(|_| fallback.clone())
}

/// Возвращает возраст файла по самой свежей из доступных меток времени.
///
/// Берутся `modified` и `created`. Если метаданных нет, время недоступно
/// или находится в будущем (часы ушли назад/сломанная метка) — возвращается
/// `None`, и такой файл не трогаем.
fn file_age(entry: &fs::DirEntry) -> Option<Duration> {
    let metadata = entry.metadata().ok()?;

    // На Windows время создания не меняется при правке файла и часто равно
    // моменту скачивания/копирования, поэтому возраст считаем по modified.
    #[cfg(target_os = "windows")]
    let newest = metadata.modified().ok()?;

    #[cfg(not(target_os = "windows"))]
    let newest = {
        let mut newest: Option<SystemTime> = None;
        for candidate in [metadata.modified().ok(), metadata.created().ok()] {
            let Some(time) = candidate else {
                continue;
            };
            newest = Some(match newest {
                Some(current) if current >= time => current,
                _ => time,
            });
        }
        newest?
    };

    SystemTime::now().duration_since(newest).ok()
}

/// Отправляет устаревшие объекты архива в Корзину, если включено автоудаление.
fn cleanup_archive_if_due(config: &Config, last_run: &mut Instant, force: bool) {
    if !config.enabled {
        return;
    }

    let Some(days) = config.auto_delete_days else {
        return;
    };

    if !force && last_run.elapsed() < ARCHIVE_CLEANUP_INTERVAL {
        return;
    }

    *last_run = Instant::now();

    match cleanup_expired_archive(&config.archive_dir, days) {
        Ok(0) => {}
        Ok(count) => {
            eprintln!("desktop_cleaner: отправлено в Корзину из архива: {count}");
        }
        Err(err) => {
            eprintln!("desktop_cleaner: ошибка очистки архива: {err}");
        }
    }
}

fn run_and_log(dirs: &[PathBuf], config: &Config, journal_path: &Path) {
    match run_cleanup_many(dirs, config, journal_path) {
        Ok(_) => {}
        // Другой процесс уже выполняет уборку/Undo — это не ошибка,
        // следующий тик/событие попробует снова.
        Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
        Err(err) => eprintln!("desktop_cleaner: уборка не удалась: {err}"),
    }
}

fn drain_events(receiver: &Receiver<notify::Result<notify::Event>>) {
    while receiver.try_recv().is_ok() {}
}

/// Пора ли выполнять ежедневную уборку.
///
/// Сравниваем не минуту, а дату: если Mac спал в 03:00 и проснулся в 09:00,
/// уборка всё равно выполнится один раз за эти сутки.
fn daily_due(
    now: chrono::DateTime<Local>,
    schedule: &str,
    last_run_date: Option<&str>,
) -> bool {
    let Ok(scheduled) = chrono::NaiveTime::parse_from_str(schedule, "%H:%M") else {
        return false;
    };

    let today = now.format("%Y-%m-%d").to_string();
    now.time() >= scheduled && last_run_date != Some(today.as_str())
}

/// Определяет выход из сна по разрыву в настенных часах.
fn long_gap_since(last: SystemTime, now: SystemTime) -> bool {
    now.duration_since(last)
        .map(|gap| gap >= WAKE_GAP)
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{CleanMode, SortMode};

    fn write(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parents");
        }
        fs::write(path, contents).expect("write file");
    }

    fn config(archive_dir: PathBuf, mode: CleanMode) -> Config {
        Config {
            mode,
            archive_dir,
            sort_mode: SortMode::ByCategory,
            ..Config::default()
        }
    }

    #[test]
    fn archive_folder_inside_desktop_is_never_moved_into_itself() {
        let root = tempfile::tempdir().expect("temp dir");
        let desktop = root.path().join("Desktop");
        let archive = desktop.join("Archive");
        let journal_path = root.path().join("journal.json");

        write(&desktop.join("note.txt"), "note");
        write(&archive.join("Images").join("old.png"), "png");

        let cfg = config(archive.clone(), CleanMode::Nothing);
        let count = run_cleanup_once(&desktop, &cfg, &journal_path).expect("cleanup");

        assert_eq!(count, 1, "должен убраться только файл, не папка архива");
        assert!(archive.join("Images").join("old.png").exists());
        assert!(desktop.join("Archive").exists());
        assert!(archive.join("Documents").join("note.txt").exists());
    }

    #[test]
    fn archive_must_not_equal_desktop() {
        let root = tempfile::tempdir().expect("temp dir");
        let desktop = root.path().join("Desktop");
        let journal_path = root.path().join("journal.json");
        write(&desktop.join("note.txt"), "note");

        let cfg = config(desktop.clone(), CleanMode::Nothing);
        let err = run_cleanup_once(&desktop, &cfg, &journal_path)
            .expect_err("архив не может совпадать с Рабочим столом");

        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(desktop.join("note.txt").exists());
    }

    #[test]
    fn concurrent_cleanups_do_not_lose_journal_batches() {
        use crate::journal::Journal;

        let root = tempfile::tempdir().expect("temp dir");
        let desktop = root.path().join("Desktop");
        let archive = root.path().join("Archive");
        let journal_path = root.path().join("journal.json");

        for index in 0..40 {
            write(&desktop.join(format!("file-{index}.txt")), "x");
        }

        let cfg = config(archive, CleanMode::Nothing);
        let mut handles = Vec::new();
        for _ in 0..4 {
            let desktop = desktop.clone();
            let cfg = cfg.clone();
            let journal_path = journal_path.clone();
            handles.push(std::thread::spawn(move || {
                run_cleanup_once(&desktop, &cfg, &journal_path)
            }));
        }

        let total: usize = handles
            .into_iter()
            .map(|handle| handle.join().expect("thread").expect("cleanup"))
            .sum();
        assert_eq!(total, 40, "все файлы должны быть перенесены ровно один раз");

        let journal = Journal::load_from(&journal_path).expect("journal");
        let recorded: usize = journal.batches.iter().map(|batch| batch.items.len()).sum();
        assert_eq!(
            recorded, 40,
            "ни одна пачка не должна потеряться из-за гонки записи журнала"
        );
    }

    #[test]
    fn cleanup_many_handles_all_tracked_folders_in_one_batch() {
        use crate::journal::Journal;

        let root = tempfile::tempdir().expect("temp dir");
        let desktop = root.path().join("Desktop");
        let downloads = root.path().join("Downloads");
        let archive = root.path().join("Archive");
        let journal_path = root.path().join("journal.json");

        write(&desktop.join("note.txt"), "note");
        write(&downloads.join("shot.png"), "png");

        let cfg = config(archive, CleanMode::Nothing);
        let count = run_cleanup_many(
            &[desktop.clone(), downloads.clone()],
            &cfg,
            &journal_path,
        )
        .expect("cleanup");

        assert_eq!(count, 2);
        assert!(!desktop.join("note.txt").exists());
        assert!(!downloads.join("shot.png").exists());

        let journal = Journal::load_from(&journal_path).expect("journal");
        assert_eq!(journal.batches.len(), 1, "все папки — одна пачка Undo");
        assert_eq!(journal.batches[0].items.len(), 2);
    }

    #[test]
    fn cleanup_touches_only_top_level_entries() {
        let root = tempfile::tempdir().expect("temp dir");
        let desktop = root.path().join("Desktop");
        let archive = root.path().join("Archive");
        let journal_path = root.path().join("journal.json");

        write(&desktop.join("note.txt"), "top");
        write(&desktop.join("Project").join("notes.txt"), "nested");

        let cfg = config(archive.clone(), CleanMode::OnlyFolders);
        let count = run_cleanup_once(&desktop, &cfg, &journal_path).expect("cleanup");

        assert_eq!(count, 1, "убран должен быть только файл верхнего уровня");
        assert!(!desktop.join("note.txt").exists());
        assert!(
            desktop.join("Project").join("notes.txt").exists(),
            "вложенный файл в оставленной папке трогать нельзя"
        );
        assert_eq!(
            fs::read_to_string(desktop.join("Project").join("notes.txt")).unwrap(),
            "nested"
        );
        assert_eq!(
            fs::read_to_string(archive.join("Documents").join("note.txt")).unwrap(),
            "top"
        );

        let journal = Journal::load_from(&journal_path).expect("journal");
        assert_eq!(journal.batches.len(), 1);
        assert_eq!(journal.batches[0].items.len(), 1);
        assert_eq!(journal.batches[0].items[0].from, desktop.join("note.txt"));
    }

    #[test]
    fn cleanup_moves_folder_as_a_single_item() {
        let root = tempfile::tempdir().expect("temp dir");
        let desktop = root.path().join("Desktop");
        let archive = root.path().join("Archive");
        let journal_path = root.path().join("journal.json");

        write(&desktop.join("loose.txt"), "loose");
        write(&desktop.join("Data").join("inner").join("deep.txt"), "deep");

        let cfg = config(archive.clone(), CleanMode::Nothing);
        let count = run_cleanup_once(&desktop, &cfg, &journal_path).expect("cleanup");

        assert_eq!(count, 2, "папка считается одним объектом, не её содержимое");
        assert!(archive.join("Other").join("Data").join("inner").join("deep.txt").exists());
        assert!(archive.join("Documents").join("loose.txt").exists());

        let journal = Journal::load_from(&journal_path).expect("journal");
        assert_eq!(journal.batches[0].items.len(), 2);
    }

    #[test]
    fn english_screenshot_defaults_are_archived_but_other_files_are_not() {
        let root = tempfile::tempdir().expect("temp dir");
        let desktop = root.path().join("Desktop");
        let archive = root.path().join("Archive");
        let journal_path = root.path().join("journal.json");

        write(
            &desktop.join("Screenshot 2026-11-28 at 14.01.10.png"),
            "png",
        );
        write(&desktop.join("Notes.txt"), "note");

        let cfg = Config {
            mode: CleanMode::OnlyScreenshots,
            archive_dir: archive.clone(),
            sort_mode: SortMode::ByCategory,
            ..Config::defaults_for(crate::config::Language::En)
        };
        let count = run_cleanup_once(&desktop, &cfg, &journal_path).expect("cleanup");

        assert_eq!(count, 1, "английский скриншот должен распознаваться");
        assert!(archive
            .join("Images")
            .join("Screenshot 2026-11-28 at 14.01.10.png")
            .exists());
        assert!(desktop.join("Notes.txt").exists());
    }

    #[test]
    fn cleanup_selected_formats_moves_only_matching_files() {
        let root = tempfile::tempdir().expect("temp dir");
        let desktop = root.path().join("Desktop");
        let archive = root.path().join("Archive");
        let journal_path = root.path().join("journal.json");

        write(&desktop.join("photo.png"), "png");
        write(&desktop.join("slides.pptx"), "pptx");
        write(&desktop.join("Project").join("notes.txt"), "nested");

        let cfg = config(
            archive.clone(),
            CleanMode::SelectedFormats(vec!["png".into()]),
        );
        let count = run_cleanup_once(&desktop, &cfg, &journal_path).expect("cleanup");

        assert_eq!(count, 1);
        assert!(archive.join("Images").join("photo.png").exists());
        assert!(
            desktop.join("slides.pptx").exists(),
            "невыбранные форматы должны остаться на столе"
        );
        assert!(
            desktop.join("Project").join("notes.txt").exists(),
            "папки не должны затрагиваться"
        );

        let journal = Journal::load_from(&journal_path).expect("journal");
        assert_eq!(journal.batches[0].items.len(), 1);
    }

    #[test]
    fn manual_cleanup_works_even_when_auto_is_disabled() {
        let root = tempfile::tempdir().expect("temp dir");
        let desktop = root.path().join("Desktop");
        let archive = root.path().join("Archive");
        let journal_path = root.path().join("journal.json");
        write(&desktop.join("note.txt"), "manual");

        let mut cfg = config(archive.clone(), CleanMode::OnlyFolders);
        cfg.enabled = false;

        let count = run_cleanup_once(&desktop, &cfg, &journal_path).expect("cleanup");

        assert_eq!(count, 1);
        assert!(archive.join("Documents").join("note.txt").exists());
    }

    #[test]
    fn cleanup_with_nothing_to_move_does_not_create_journal() {
        let root = tempfile::tempdir().expect("temp dir");
        let desktop = root.path().join("Desktop");
        let journal_path = root.path().join("journal.json");
        fs::create_dir_all(&desktop).unwrap();
        write(&desktop.join(".DS_Store"), "hidden");

        let cfg = config(root.path().join("Archive"), CleanMode::Nothing);
        let count = run_cleanup_once(&desktop, &cfg, &journal_path).expect("cleanup");

        assert_eq!(count, 0);
        assert!(desktop.join(".DS_Store").exists());
        assert!(!journal_path.exists());
    }

    #[test]
    fn minutes_timer_moves_only_files_older_than_threshold() {
        let root = tempfile::tempdir().expect("temp dir");
        let desktop = root.path().join("Desktop");
        let archive = root.path().join("Archive");
        let journal_path = root.path().join("journal.json");

        let fresh = desktop.join("fresh.txt");
        let old = desktop.join("old.txt");
        write(&fresh, "fresh");
        write(&old, "old");

        // Явно задаём обе метки (created/modified), чтобы тест не зависел
        // от времени рождения файла в файловой системе.
        set_file_age(&fresh, Duration::from_secs(10));
        set_file_age(&old, Duration::from_secs(121 * 60));

        let cfg = config(archive.clone(), CleanMode::OnlyFolders);
        let count = run_cleanup_filtered(
            std::slice::from_ref(&desktop),
            &cfg,
            &journal_path,
            Some(Duration::from_secs(120 * 60)),
        )
        .expect("cleanup");

        assert_eq!(count, 1);
        assert!(
            fresh.exists(),
            "файл возрастом 10 секунд не должен убираться при Timer::Minutes(120)"
        );
        assert!(
            !old.exists(),
            "файл старше 120 минут должен быть перенесён"
        );
        assert!(archive.join("Documents").join("old.txt").exists());
    }

    fn set_file_age(path: &Path, age: Duration) {
        let target = SystemTime::now() - age;

        // Надёжнее всего выставить обе метки времени явным вызовом SetFile,
        // чтобы проверка "самая свежая из modified/created" была детерминированной.
        #[cfg(target_os = "macos")]
        {
            let dt: chrono::DateTime<Local> = target.into();
            let formatted = dt.format("%m/%d/%Y %H:%M:%S").to_string();
            let status = std::process::Command::new("SetFile")
                .args(["-d", &formatted, "-m", &formatted])
                .arg(path)
                .status()
                .expect("SetFile должен быть доступен в macOS");
            assert!(status.success(), "SetFile не смог выставить время файла");
        }

        #[cfg(not(target_os = "macos"))]
        {
            let file = fs::OpenOptions::new().write(true).open(path).expect("open file");
            file.set_modified(target).expect("set modified");
        }
    }

    #[test]
    fn daily_schedule_catches_up_after_sleep_and_runs_once_per_day() {
        use chrono::TimeZone;

        fn at(hour: u32, minute: u32) -> chrono::DateTime<Local> {
            use chrono::TimeZone;
            Local
                .with_ymd_and_hms(2026, 5, 10, hour, minute, 0)
                .single()
                .expect("valid local time")
        }

        assert!(!daily_due(at(2, 59), "03:00", None));
        assert!(daily_due(at(3, 0), "03:00", None));
        assert!(
            daily_due(at(9, 15), "03:00", None),
            "после сна уборка должна догнать расписание"
        );
        assert!(!daily_due(at(9, 16), "03:00", Some("2026-05-10")));

        let next_day = Local
            .with_ymd_and_hms(2026, 5, 11, 3, 0, 0)
            .single()
            .unwrap();
        assert!(daily_due(next_day, "03:00", Some("2026-05-10")));
        assert!(!daily_due(at(9, 0), "not-a-time", None));
    }

    #[test]
    fn large_wall_clock_gap_is_treated_as_wake() {
        let start = SystemTime::now();

        assert!(!long_gap_since(start, start + Duration::from_secs(5)));
        assert!(long_gap_since(start, start + Duration::from_secs(31)));
        assert!(!long_gap_since(
            start + Duration::from_secs(60),
            start
        ));
    }
}
