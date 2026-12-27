//! Движок очистки: разовый проход и фоновое наблюдение за рабочим столом.

use crate::archive::{
    cleanup_expired_archive, destination_for, is_partial_source_error, move_path,
    validate_archive_dir,
};
use crate::classify::should_archive;
use crate::config::{Config, Timer};
#[cfg(target_os = "macos")]
use crate::config::resolve_desktop_dir;
use crate::journal::{Journal, MovedItem};
use crate::lock::{operations_lock_path, settings_window_open, FileLock};
use chrono::Local;
use notify::{RecursiveMode, Watcher};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

// Реэкспорт для существующих импортов из UI.
pub use crate::archive::ERR_ARCHIVE_IS_DESKTOP;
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
    run_cleanup_filtered(desktop_dir, config, journal_path, None)
}

/// Фоновый цикл очистки. Рассчитан на запуск в отдельном потоке.
///
/// * при старте делает проход, если [`Timer::Immediate`];
/// * слушает изменения `desktop_dir` через notify (FSEvents на macOS);
/// * перечитывает `config_path` при каждом событии и перед каждой уборкой;
/// * поддерживает все три режима таймера;
/// * завершается, когда `stop_signal` выставлен в `true`.
pub fn start_watcher(
    desktop_dir: PathBuf,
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

    if let Err(err) = watcher.watch(&desktop_dir, RecursiveMode::NonRecursive) {
        eprintln!(
            "desktop_cleaner: не удалось наблюдать за {}: {err}",
            desktop_dir.display()
        );
        return;
    }

    // Существующий повреждённый config не заменяется дефолтами. В этом
    // случае reload_config вернёт конфигурацию с enabled=false, и все
    // автоматические проходы останутся на паузе до исправления файла.
    let mut config = reload_config(&config_path, &Config::default());

    let mut last_archive_cleanup = Instant::now();

    if config.enabled
        && matches!(&config.timer, Timer::Immediate)
        && !settings_window_open(&config_path)
    {
        run_and_log(&desktop_dir, &config, &journal_path);
        cleanup_archive_if_due(&desktop_dir, &config, &journal_path, &mut last_archive_cleanup, true);
        // События, пришедшие во время стартового прохода, остаются в канале:
        // следующая итерация увидит их и запланирует повторную уборку.
    }

    let mut last_event: Option<Instant> = None;
    let mut last_poll = Instant::now();
    let mut last_config_refresh = Instant::now();
    let mut last_daily_date: Option<String> = None;
    let mut last_wall = SystemTime::now();

    while !stop_signal.load(Ordering::Relaxed) {
        // `Instant` на macOS может «замирать» во время сна, а `SystemTime`
        // продолжает идти. Большой разрыв означает пробуждение — после него
        // нужно сразу проверить Рабочий стол, не дожидаясь событий FSEvents.
        let now_wall = SystemTime::now();
        let woke_from_sleep = long_gap_since(last_wall, now_wall);
        last_wall = now_wall;

        if woke_from_sleep {
            config = reload_config(&config_path, &config);
            if config.enabled && !settings_window_open(&config_path) {
                match config.timer.clone() {
                    Timer::Immediate => last_event = Some(Instant::now()),
                    Timer::Minutes(minutes) => {
                        let min_age = Duration::from_secs(minutes.saturating_mul(60));
                        if let Err(err) = run_cleanup_filtered(
                            &desktop_dir,
                            &config,
                            &journal_path,
                            Some(min_age),
                        ) {
                            eprintln!("desktop_cleaner: уборка после сна не удалась: {err}");
                        }
                        cleanup_archive_if_due(&desktop_dir, &config, &journal_path, &mut last_archive_cleanup, true);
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
                config = reload_config(&config_path, &config);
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
        // даже если на рабочем столе не было событий.
        if last_config_refresh.elapsed() >= CONFIG_REFRESH_INTERVAL {
            last_config_refresh = Instant::now();
            config = reload_config(&config_path, &config);
        }

        if !config.enabled {
            last_event = None;
        }

        // Раз в час проверяем срок хранения архива независимо от таймера уборки.
        cleanup_archive_if_due(&desktop_dir, &config, &journal_path, &mut last_archive_cleanup, false);

        match config.timer.clone() {
            Timer::Immediate => {
                let debounce_elapsed = last_event.is_some_and(|at| at.elapsed() >= DEBOUNCE);
                if debounce_elapsed {
                    last_event = None;
                    config = reload_config(&config_path, &config);

                    if config.enabled
                        && matches!(&config.timer, Timer::Immediate)
                        && !settings_window_open(&config_path)
                    {
                        run_and_log(&desktop_dir, &config, &journal_path);
                        cleanup_archive_if_due(&desktop_dir, &config, &journal_path, &mut last_archive_cleanup, true);
                    }

                    // Не стираем события, пришедшие во время прохода. Если канал
                    // не пуст, сразу планируем ещё один проход: новый файл не
                    // должен остаться на Desktop из-за собственной уборки.
                    schedule_repeat_if_events(&receiver, &mut last_event);
                    last_poll = Instant::now();
                }
            }
            Timer::Minutes(_) => {
                last_event = None;

                if last_poll.elapsed() >= MINUTES_POLL_INTERVAL {
                    last_poll = Instant::now();
                    config = reload_config(&config_path, &config);

                    if let Timer::Minutes(minutes) = &config.timer {
                        if !config.enabled || settings_window_open(&config_path) {
                            continue;
                        }
                        let min_age = Duration::from_secs(minutes.saturating_mul(60));
                        if let Err(err) = run_cleanup_filtered(
                            &desktop_dir,
                            &config,
                            &journal_path,
                            Some(min_age),
                        ) {
                            eprintln!("desktop_cleaner: уборка по таймеру не удалась: {err}");
                        }
                        cleanup_archive_if_due(&desktop_dir, &config, &journal_path, &mut last_archive_cleanup, true);
                    }
                }
            }
            Timer::Daily(_) => {
                last_event = None;

                if last_poll.elapsed() >= DAILY_POLL_INTERVAL {
                    last_poll = Instant::now();
                    config = reload_config(&config_path, &config);

                    if !config.enabled || settings_window_open(&config_path) {
                        continue;
                    }

                    if let Timer::Daily(schedule) = &config.timer {
                        let now = Local::now();
                        let today = now.format("%Y-%m-%d").to_string();

                        // «Догоняем» расписание, если Mac спал или приложение
                        // запустилось позже указанного времени. Один проход
                        // в сутки, без пропусков из-за сна/блокировки экрана.
                        if daily_due(now, schedule, last_daily_date.as_deref()) {
                            last_daily_date = Some(today);
                            run_and_log(&desktop_dir, &config, &journal_path);
                            cleanup_archive_if_due(&desktop_dir, &config, &journal_path, &mut last_archive_cleanup, true);
                        }
                    }
                }
            }
        }
    }
}

/// Общая реализация прохода с необязательным фильтром по возрасту.
fn run_cleanup_filtered(
    desktop_dir: &Path,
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

    // Единая строгая проверка пути архива: нельзя Desktop, его родителей,
    // корень диска и системные директории.
    validate_archive_dir(desktop_dir, &config.archive_dir)?;

    let archive_identity = fs::canonicalize(&config.archive_dir).ok();
    let mut journal = Journal::load_from(journal_path)?;
    // Метка текущей пачки этого запуска. Если первый файл исчез и пустая
    // пачка была удалена, следующая запись обязана открыть новую пачку, а не
    // приклеиться к предыдущей исторической.
    let mut current_batch: Option<String> = None;
    let mut count = 0usize;

    for entry in fs::read_dir(desktop_dir)? {
        let entry = entry?;
        let path = entry.path();

        // Архив может лежать прямо на Рабочем столе — его нельзя переносить
        // в самого себя.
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

        let mut attempts = 0u32;
        loop {
            let destination = match destination_for(&path, config) {
                Ok(destination) => destination,
                // Объект исчез между чтением каталога и переносом — не ошибка.
                Err(err) if err.kind() == io::ErrorKind::NotFound => break,
                Err(err) => return Err(err),
            };

            // Write-ahead: фиксируем перемещение в журнале ДО переноса.
            // Если запись не удалась, файл остаётся на месте и не теряется
            // из истории Undo.
            ensure_current_batch(&mut journal, &mut current_batch);

            let mut save = |journal: &Journal| journal.save_to(journal_path);
            match record_and_move(
                &mut journal,
                &path,
                &destination,
                &mut save,
                &mut |from, to| move_path(from, to),
            ) {
                Ok(()) => {
                    count += 1;
                    break;
                }
                // Файл исчез после записи в журнал — не ошибка.
                Err(err) if err.kind() == io::ErrorKind::NotFound => break,
                // Путь заняли между подбором имени и `rename` — выбираем
                // следующий свободный суффикс и пробуем снова.
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists && attempts < 1000 => {
                    attempts += 1;
                    continue;
                }
                Err(err) => return Err(err),
            }
        }
    }

    // Выравнивание иконок Finder больше не вызывается автоматически после
    // каждой уборки. Оно доступно только явной командой меню трея: автоматический
    // AppleScript мог игнорироваться, блокироваться Automation-диалогом или
    // менять пользовательскую раскладку без согласия пользователя.
    Ok(count)
}

/// Явно выравнивает иконки настоящего Рабочего стола через Finder.
///
/// Tray action вызывает эту функцию в отдельном worker thread. `osascript`
/// опрашивается с жёстким лимитом 5 секунд; при таймауте процесс завершается
/// и `wait()` забирает его, чтобы не оставался zombie. Дополнительного
/// detached worker и второго таймаута здесь нет.
#[cfg(target_os = "macos")]
pub fn align_desktop_icons(desktop_dir: &Path) -> io::Result<()> {
    if !is_real_desktop(desktop_dir) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the requested folder is not the resolved Desktop folder",
        ));
    }

    run_finder_clean_up()
}

#[cfg(not(target_os = "macos"))]
pub fn align_desktop_icons(_desktop_dir: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Finder alignment is only available on macOS",
    ))
}

#[cfg(target_os = "macos")]
fn run_finder_clean_up() -> io::Result<()> {
    use std::process::{Command, Stdio};

    let mut child = Command::new("osascript")
        .args([
            "-e",
            "tell application \"Finder\" to clean up window of desktop",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(5);

    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(status)) => {
                return Err(io::Error::other(format!(
                    "Finder clean up failed with status {status}"
                )));
            }
            Ok(None) if Instant::now() >= deadline => {
                let kill_result = child.kill();
                let wait_result = child.wait();
                if let Err(err) = kill_result {
                    return Err(err);
                }
                if let Err(err) = wait_result {
                    return Err(err);
                }
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Finder clean up exceeded 5 seconds",
                ));
            }
            Ok(None) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                std::thread::sleep(Duration::from_millis(50).min(remaining));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(err);
            }
        }
    }
}

#[cfg(target_os = "macos")]
fn is_real_desktop(desktop_dir: &Path) -> bool {
    let Some(real_desktop) = resolve_desktop_dir() else {
        return false;
    };

    // Оба пути канонизируются: iCloud Desktop может быть symlink или иметь
    // другой lexical path, чем dirs::desktop_dir().
    same_directory(&real_desktop, desktop_dir)
}

/// Записывает перемещение в журнал **до** переноса и только затем двигает файл.
///
/// `save` вынесен параметром, чтобы тест мог смоделировать сбой записи и
/// убедиться, что файл остаётся на месте. Если запись не удалась, элемент
/// убирается из in-memory пачки и перенос не выполняется.
fn record_and_move<F, M>(
    journal: &mut Journal,
    from: &Path,
    to: &Path,
    save: &mut F,
    mv: &mut M,
) -> io::Result<()>
where
    F: FnMut(&Journal) -> io::Result<()>,
    M: FnMut(&Path, &Path) -> io::Result<()>,
{
    journal.push_last_item(MovedItem {
        from: from.to_path_buf(),
        to: to.to_path_buf(),
    });

    if let Err(err) = save(journal) {
        journal.pop_last_item();
        return Err(err);
    }

    match mv(from, to) {
        Ok(()) => Ok(()),
        // Кросс-томное копирование уже создало объект в архиве, но исходник
        // удалился не полностью. Запись в журнале сохраняем, чтобы файл в
        // архиве не остался без Undo.
        Err(err) if is_partial_source_error(&err) => {
            eprintln!("desktop_cleaner: {err}");
            Ok(())
        }
        Err(err) => {
            // Перенос не состоялся: не оставляем «висячую» запись в истории.
            journal.pop_last_item();
            let _ = save(journal);
            Err(err)
        }
    }
}

/// Гарантирует, что в журнале есть текущая пачка этого запуска.
///
/// Если первый файл исчез до переноса и пустая пачка была удалена,
/// `last_batch_timestamp` перестаёт совпадать с меткой текущей пачки —
/// значит, следующая запись должна открыть новую пачку, а не дописать файл
/// в предыдущую историческую.
fn ensure_current_batch(journal: &mut Journal, current_batch: &mut Option<String>) {
    let last = journal.last_batch_timestamp().map(str::to_owned);
    if current_batch.is_none() || current_batch.as_deref() != last.as_deref() {
        journal.begin_batch();
        *current_batch = journal.last_batch_timestamp().map(str::to_owned);
    }
}

#[cfg(target_os = "macos")]
fn same_directory(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }

    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn reload_config(config_path: &Path, fallback: &Config) -> Config {
    match Config::load_from(config_path) {
        Ok(config) => config,
        Err(err) => {
            eprintln!(
                "desktop_cleaner: config {} is invalid or unavailable; cleanup is paused: {err}",
                config_path.display()
            );
            let mut paused = fallback.clone();
            paused.enabled = false;
            paused
        }
    }
}

/// Возвращает возраст файла по самой свежей из доступных меток времени.
///
/// Берутся `modified` и `created`. Если метаданных нет, время недоступно
/// или находится в будущем (часы ушли назад/сломанная метка) — возвращается
/// `None`, и такой файл не трогаем.
fn file_age(entry: &fs::DirEntry) -> Option<Duration> {
    let metadata = entry.metadata().ok()?;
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

    let newest = newest?;
    SystemTime::now().duration_since(newest).ok()
}

/// Собирает время попадания объектов в архив из журнала.
///
/// Ключ — путь назначения (`to`), значение — отметка времени пачки. Для
/// существующих объектов дополнительно кладётся канонический путь.
fn archive_entry_times(journal: &Journal) -> HashMap<PathBuf, SystemTime> {
    let mut times = HashMap::new();
    for batch in &journal.batches {
        let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(&batch.timestamp) else {
            continue;
        };
        let seconds = parsed.timestamp();
        if seconds < 0 {
            continue;
        }
        let time = SystemTime::UNIX_EPOCH
            + Duration::new(seconds as u64, parsed.timestamp_subsec_nanos());
        for item in &batch.items {
            times.entry(item.to.clone()).or_insert(time);
            if let Ok(canonical) = fs::canonicalize(&item.to) {
                times.entry(canonical).or_insert(time);
            }
        }
    }
    times
}

static ARCHIVE_CLEANUP_BUSY: AtomicBool = AtomicBool::new(false);

struct ArchiveCleanupBusyGuard;

impl Drop for ArchiveCleanupBusyGuard {
    fn drop(&mut self) {
        ARCHIVE_CLEANUP_BUSY.store(false, Ordering::Release);
    }
}

/// Отправляет устаревшие объекты архива в Корзину, если включено автоудаление.
///
/// Потенциально блокирующий Finder/AppleScript вызов выполняется в отдельном
/// потоке. Watcher только непересекаемо берёт operations lock и передаёт его
/// worker, поэтому lock не теряется раньше начала очистки.
fn cleanup_archive_if_due(
    desktop_dir: &Path,
    config: &Config,
    journal_path: &Path,
    last_run: &mut Instant,
    force: bool,
) {
    if !config.enabled {
        return;
    }

    let Some(days) = config.auto_delete_days else {
        return;
    };

    if !force && last_run.elapsed() < ARCHIVE_CLEANUP_INTERVAL {
        return;
    }

    // Перед очисткой архива проверяем путь той же строгой проверкой, что и
    // перед уборкой: испорченный конфиг не должен привести к удалению файлов
    // из домашней/системной папки.
    if let Err(err) = validate_archive_dir(desktop_dir, &config.archive_dir) {
        eprintln!("desktop_cleaner: автоочистка архива пропущена: {err}");
        *last_run = Instant::now();
        return;
    }

    // Неблокирующее acquisition не замораживает FSEvents. Lock переносится в
    // worker целиком и живёт до завершения cleanup_expired_archive.
    let operation_lock = match FileLock::acquire(
        &operations_lock_path(journal_path),
        Duration::ZERO,
    ) {
        Ok(Some(lock)) => lock,
        Ok(None) => return,
        Err(err) => {
            eprintln!("desktop_cleaner: не удалось взять лок для очистки архива: {err}");
            return;
        }
    };

    if ARCHIVE_CLEANUP_BUSY
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        drop(operation_lock);
        return;
    }

    *last_run = Instant::now();
    let archive_dir = config.archive_dir.clone();
    let journal_path = journal_path.to_path_buf();
    std::thread::spawn(move || {
        let _busy_guard = ArchiveCleanupBusyGuard;
        run_archive_cleanup(archive_dir, journal_path, days, operation_lock);
    });
}

fn run_archive_cleanup(
    archive_dir: PathBuf,
    journal_path: PathBuf,
    days: u32,
    _operation_lock: FileLock,
) {
    let archived_at = match Journal::load_from(&journal_path) {
        Ok(journal) => archive_entry_times(&journal),
        Err(err) => {
            eprintln!("desktop_cleaner: не удалось прочитать журнал для очистки архива: {err}");
            HashMap::new()
        }
    };

    match cleanup_expired_archive(&archive_dir, days, &archived_at) {
        Ok(0) => {}
        Ok(count) => {
            eprintln!("desktop_cleaner: отправлено в Корзину из архива: {count}");
        }
        Err(err) => {
            eprintln!("desktop_cleaner: ошибка очистки архива: {err}");
        }
    }
}

fn run_and_log(desktop_dir: &Path, config: &Config, journal_path: &Path) {
    match run_cleanup_once(desktop_dir, config, journal_path) {
        Ok(_) => {}
        // Другой процесс уже выполняет уборку/Undo — это не ошибка,
        // следующий тик/событие попробует снова.
        Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
        Err(err) => eprintln!("desktop_cleaner: уборка не удалась: {err}"),
    }
}

fn schedule_repeat_if_events(
    receiver: &Receiver<notify::Result<notify::Event>>,
    last_event: &mut Option<Instant>,
) {
    if drain_events(receiver) {
        // DEBOUNCE уже истёк, поэтому следующий loop iteration сразу сделает
        // повторный проход, а не будет ждать ещё три секунды.
        *last_event = Some(
            Instant::now()
                .checked_sub(DEBOUNCE)
                .unwrap_or_else(Instant::now),
        );
    }
}

fn drain_events(receiver: &Receiver<notify::Result<notify::Event>>) -> bool {
    let mut received = false;
    while receiver.try_recv().is_ok() {
        received = true;
    }
    received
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
    fn journal_write_failure_happens_before_move() {
        let root = tempfile::tempdir().expect("temp dir");
        let desktop = root.path().join("Desktop");
        let archive = root.path().join("Archive");
        let journal_path = root.path().join("journal.json");
        let source = desktop.join("note.txt");
        write(&source, "important");

        let cfg = config(archive.clone(), CleanMode::OnlyFolders);
        let destination = destination_for(&source, &cfg).expect("destination");

        let mut journal = Journal::default();
        journal.begin_batch();

        let mut save_calls = 0usize;
        let mut failing_save = |_: &Journal| -> io::Result<()> {
            save_calls += 1;
            Err(io::Error::other("disk full"))
        };
        let mut mover = |from: &Path, to: &Path| move_path(from, to);
        let err = record_and_move(
            &mut journal,
            &source,
            &destination,
            &mut failing_save,
            &mut mover,
        )
        .expect_err("сбой записи журнала должен вернуть ошибку");

        assert!(err.to_string().contains("disk full"));
        assert_eq!(save_calls, 1, "журнал должен пытаться сохраниться до переноса");
        assert!(source.exists(), "при сбое журнала файл обязан остаться на столе");
        assert!(
            !destination.exists(),
            "перенос не должен начинаться без записи в журнал"
        );
        assert!(
            journal.batches.is_empty(),
            "несохранённый элемент не должен оставаться в памяти"
        );

        // После исчезновения причины сбоя повторный проход сохраняет запись
        // и только потом переносит файл.
        let mut save = |journal: &Journal| journal.save_to(&journal_path);
        record_and_move(
            &mut journal,
            &source,
            &destination,
            &mut save,
            &mut mover,
        )
        .expect("retry move");

        assert!(!source.exists());
        assert!(destination.exists());
        let loaded = Journal::load_from(&journal_path).expect("load journal");
        assert_eq!(loaded.batches.len(), 1);
        assert_eq!(loaded.batches[0].items.len(), 1);
        assert_eq!(loaded.batches[0].items[0].from, source);
        assert_eq!(loaded.batches[0].items[0].to, destination);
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
            &desktop,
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

    #[test]
    fn invalid_config_pauses_watcher_without_overwriting_it() {
        let root = tempfile::tempdir().expect("temp dir");
        let config_path = root.path().join("config.json");
        let broken = "{ broken config";
        fs::write(&config_path, broken).expect("write broken config");
        let fallback = Config::default();

        let loaded = reload_config(&config_path, &fallback);
        assert!(!loaded.enabled, "invalid config must fail closed");
        assert_eq!(fs::read_to_string(&config_path).unwrap(), broken);
    }

    #[test]
    fn archive_parent_of_desktop_is_rejected_before_cleanup() {
        let root = tempfile::tempdir().expect("temp dir");
        let desktop = root.path().join("Desktop");
        let journal_path = root.path().join("journal.json");
        write(&desktop.join("note.txt"), "note");

        // Родительская папка Рабочего стола (здесь — корень tempdir) не может
        // быть архивом, иначе очистка затронет файлы вне Рабочего стола.
        let cfg = config(root.path().to_path_buf(), CleanMode::OnlyFolders);
        let err = run_cleanup_once(&desktop, &cfg, &journal_path)
            .expect_err("родитель Рабочего стола не должен быть архивом");

        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(
            err.to_string(),
            crate::archive::ERR_ARCHIVE_IS_DESKTOP_PARENT
        );
        assert!(desktop.join("note.txt").exists());
    }

    #[test]
    fn archive_expiration_waits_for_operations_lock() {
        let root = tempfile::tempdir().expect("temp dir");
        let desktop = root.path().join("Desktop");
        let archive = root.path().join("Archive");
        let journal_path = root.path().join("journal.json");
        fs::create_dir_all(&desktop).unwrap();

        let archived = archive.join("Images").join("old.png");
        write(&archived, "old");
        let old = SystemTime::now() - Duration::from_secs(10 * 86_400);
        fs::File::open(&archived)
            .unwrap()
            .set_modified(old)
            .expect("set mtime");

        let mut journal = Journal::default();
        journal.batches.push(crate::journal::CleanupBatch {
            timestamp: (Local::now() - chrono::Duration::days(10)).to_rfc3339(),
            items: vec![MovedItem {
                from: desktop.join("old.png"),
                to: archived.clone(),
            }],
        });
        journal.save_to(&journal_path).unwrap();

        let lock_path = operations_lock_path(&journal_path);
        let _lock = FileLock::acquire(&lock_path, Duration::ZERO)
            .expect("acquire lock")
            .expect("lock must be free");

        let mut cfg = config(archive.clone(), CleanMode::Nothing);
        cfg.auto_delete_days = Some(7);
        let mut last_run = Instant::now();
        cleanup_archive_if_due(&desktop, &cfg, &journal_path, &mut last_run, true);

        assert!(
            archived.exists(),
            "пока лок операций занят, очистка архива не должна запускаться"
        );
    }

    #[test]
    fn old_file_archived_now_is_not_expired_immediately() {
        let root = tempfile::tempdir().expect("temp dir");
        let desktop = root.path().join("Desktop");
        let archive = root.path().join("Archive");
        let journal_path = root.path().join("journal.json");

        let old = desktop.join("old.txt");
        write(&old, "old document");
        set_file_age(&old, Duration::from_secs(30 * 86_400));

        let cfg = config(archive.clone(), CleanMode::OnlyFolders);
        let count = run_cleanup_once(&desktop, &cfg, &journal_path).expect("cleanup");
        assert_eq!(count, 1);

        let archived = archive.join("Documents").join("old.txt");
        assert!(archived.exists());

        let journal = Journal::load_from(&journal_path).expect("journal");
        let archived_at = archive_entry_times(&journal);
        assert!(
            archived_at.contains_key(&archived),
            "время попадания в архив должно браться из журнала"
        );

        let removed = crate::archive::cleanup_expired_archive_with(
            &archive,
            7,
            &archived_at,
            |victims| {
                for path in victims {
                    let file_type = fs::symlink_metadata(path)?.file_type();
                    if file_type.is_dir() {
                        fs::remove_dir_all(path)?;
                    } else {
                        fs::remove_file(path)?;
                    }
                }
                Ok(())
            },
        )
        .expect("cleanup archive");

        assert_eq!(removed, 0, "свежая архивация не должна удаляться по старому mtime");
        assert!(
            archived.exists(),
            "старый документ должен оставаться в архиве весь срок хранения"
        );
    }

    #[test]
    fn vanished_first_file_does_not_join_next_file_to_old_batch() {
        let desktop = Path::new("/desktop");
        let old_batch_item = MovedItem {
            from: desktop.join("ancient.txt"),
            to: PathBuf::from("/archive/ancient.txt"),
        };

        let mut journal = Journal::default();
        journal.record_batch(vec![old_batch_item.clone()]);

        // Первый файл нового запуска: открываем пачку, пишем и удаляем
        // элемент, как будто файл исчез до переноса. Пустая пачка исчезает.
        let mut current_batch: Option<String> = None;
        ensure_current_batch(&mut journal, &mut current_batch);
        journal.push_last_item(MovedItem {
            from: desktop.join("vanished.txt"),
            to: PathBuf::from("/archive/vanished.txt"),
        });
        journal.pop_last_item();
        assert_eq!(journal.batches.len(), 1, "пустая пачка должна быть удалена");

        // Следующий файл должен открыть новую пачку, а не дополнить старую.
        ensure_current_batch(&mut journal, &mut current_batch);
        journal.push_last_item(MovedItem {
            from: desktop.join("next.txt"),
            to: PathBuf::from("/archive/next.txt"),
        });

        assert_eq!(journal.batches.len(), 2);
        assert_eq!(journal.batches[0].items, vec![old_batch_item]);
        assert_eq!(journal.batches[1].items.len(), 1);
        assert_eq!(
            journal.batches[1].items[0].from,
            desktop.join("next.txt")
        );
    }

    #[test]
    fn partial_source_removal_keeps_journal_record() {
        let root = tempfile::tempdir().expect("temp dir");
        let journal_path = root.path().join("journal.json");
        let from = root.path().join("Desktop").join("project");
        let to = root.path().join("Archive").join("Other").join("project");

        let mut journal = Journal::default();
        journal.begin_batch();

        let mut save = |journal: &Journal| journal.save_to(&journal_path);
        let mut mover = |_from: &Path, _to: &Path| -> io::Result<()> {
            Err(io::Error::other(format!(
                "{}: source dir partially deleted",
                crate::archive::ERR_SOURCE_PARTIALLY_REMOVED
            )))
        };

        record_and_move(&mut journal, &from, &to, &mut save, &mut mover)
            .expect("копия уже в архиве, ошибка удаления исходника не должна терять запись");

        let loaded = Journal::load_from(&journal_path).expect("load journal");
        assert_eq!(loaded.batches.len(), 1);
        assert_eq!(loaded.batches[0].items.len(), 1, "запись должна остаться для Undo");
        assert_eq!(loaded.batches[0].items[0].from, from);
        assert_eq!(loaded.batches[0].items[0].to, to);
    }
}
