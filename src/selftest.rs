//! Функциональная самопроверка для CI (Windows).
//!
//! Запускается из `--test-mode` до открытия окна: создаёт файлы на Рабочем
//! столе, проверяет реестр автозапуска, выполняет реальную уборку и Undo.
//! Результат пишется в `self-test.log`, который CI читает отдельным шагом.

// Вне Windows остаётся только заглушка, поэтому реализация не используется.
#![cfg_attr(not(target_os = "windows"), allow(dead_code, unused_imports))]

use desktop_cleaner::config::{
    default_archive_dir, launch_agent_status, resolve_desktop_dir, sync_launch_agent, CleanMode,
    Config, Language, SortMode, Timer,
};
use desktop_cleaner::engine::run_cleanup_many;
use desktop_cleaner::journal::undo_last_batch;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Выполняет проверки и возвращает `true`, если всё прошло успешно.
#[cfg(target_os = "windows")]
pub fn run(data_dir: &Path, config_path: &Path, journal_path: &Path) -> bool {
    let log_path = data_dir.join("self-test.log");
    let mut report = Report::default();

    let Some(desktop) = resolve_desktop_dir() else {
        report.fail("desktop directory is not available");
        report.write(&log_path);
        return false;
    };

    let tag = format!(
        "dc-selftest-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
    );
    let note = desktop.join(format!("{tag}-note.txt"));
    let image = desktop.join(format!("{tag}-shot.png"));

    let archive = data_dir.join("self-test-archive");
    let mut config = Config::defaults_for(Language::En);
    // Убираем только файлы с нашим уникальным префиксом: так проверяем
    // настоящее правило очистки, не трогая остальной Рабочий стол раннера.
    config.mode = CleanMode::OnlyScreenshots;
    config.screenshot_prefixes = vec![tag.clone()];
    config.timer = Timer::Immediate;
    config.sort_mode = SortMode::ByDate;
    config.tracked_folders = vec![desktop.clone()];
    config.archive_dir = archive.clone();
    config.language = Some(Language::En);
    config.enabled = true;

    // Чистое состояние для повторных запусков в одном CI-джобе.
    let _ = fs::remove_dir_all(&archive);
    let _ = fs::remove_file(journal_path);
    let _ = fs::remove_file(&note);
    let _ = fs::remove_file(&image);

    report.check(
        "desktop directory resolved",
        desktop.is_dir(),
        &desktop.display().to_string(),
    );

    report.check(
        "config saved",
        config.save_to(config_path).is_ok(),
        &config_path.display().to_string(),
    );

    // 1. Автозапуск: включение и выключение через HKCU\...\Run.
    let enabled = sync_launch_agent(true).is_ok() && launch_agent_status() == Some(true);
    report.check(
        "autostart enabled in the registry",
        enabled,
        &format!("status={:?}", launch_agent_status()),
    );
    let disabled = sync_launch_agent(false).is_ok() && launch_agent_status() != Some(true);
    report.check(
        "autostart disabled in the registry",
        disabled,
        &format!("status={:?}", launch_agent_status()),
    );

    // 2. Реальная уборка: файлы должны уйти в архив.
    let wrote_note = fs::write(&note, b"selftest-note").is_ok();
    let wrote_image = fs::write(&image, b"selftest-image").is_ok();
    report.check(
        "test files created on the desktop",
        wrote_note && wrote_image,
        &format!("{}, {}", note.display(), image.display()),
    );

    let cleaned = run_cleanup_many(&[desktop.clone()], &config, journal_path);
    let cleaned_count = cleaned.as_ref().copied().unwrap_or(0);
    report.check(
        "cleanup moved test files",
        cleaned_count >= 2,
        &format!("moved={cleaned_count}, result={cleaned:?}"),
    );
    report.check(
        "test files left the desktop",
        !note.exists() && !image.exists(),
        "",
    );

    let mut archived = Vec::new();
    collect_files(&archive, &mut archived);
    let archived_names: Vec<String> = archived
        .iter()
        .filter_map(|path| path.file_name().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    let note_name = note
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let image_name = image
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    report.check(
        "test files exist in the archive",
        archived_names.contains(&note_name) && archived_names.contains(&image_name),
        &format!("archive={archived_names:?}"),
    );

    // 3. Undo: файлы должны вернуться на Рабочий стол нетронутыми.
    let restored = undo_last_batch(journal_path);
    let restored_count = restored.as_ref().copied().unwrap_or(0);
    report.check(
        "undo restored the batch",
        restored_count >= 2,
        &format!("restored={restored_count}, result={restored:?}"),
    );
    let note_back = fs::read_to_string(&note).ok().as_deref() == Some("selftest-note");
    let image_back = fs::read(&image).ok().as_deref() == Some(b"selftest-image".as_slice());
    report.check(
        "test files returned to the desktop",
        note_back && image_back,
        "",
    );

    // Убираем следы самопроверки с Рабочего стола раннера.
    let _ = fs::remove_file(&note);
    let _ = fs::remove_file(&image);
    let _ = fs::remove_dir_all(&archive);
    let _ = fs::remove_file(journal_path);

    // Для скриншота оставляем реалистичные настройки.
    config.archive_dir = default_archive_dir();
    config.tracked_folders = Vec::new();
    let _ = config.save_to(config_path);

    report.write(&log_path)
}

#[cfg(not(target_os = "windows"))]
pub fn run(_data_dir: &Path, _config_path: &Path, _journal_path: &Path) -> bool {
    true
}

#[derive(Default)]
struct Report {
    lines: Vec<String>,
}

impl Report {
    fn check(&mut self, name: &str, ok: bool, detail: &str) {
        let status = if ok { "PASS" } else { "FAIL" };
        if detail.is_empty() {
            self.lines.push(format!("[{status}] {name}"));
        } else {
            self.lines.push(format!("[{status}] {name} ({detail})"));
        }
    }

    fn fail(&mut self, name: &str) {
        self.check(name, false, "");
    }

    fn write(mut self, path: &Path) -> bool {
        // `passed` стартует с false и поднимается только успешными проверками;
        // отдельно убеждаемся, что не было ни одного FAIL.
        let all_ok = !self.lines.iter().any(|line| line.starts_with("[FAIL]"))
            && self.lines.iter().any(|line| line.starts_with("[PASS]"));
        self.lines
            .push(format!("SELF-TEST: {}", if all_ok { "PASS" } else { "FAIL" }));
        let _ = fs::write(path, self.lines.join("\n") + "\n");
        all_ok
    }
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, out);
        } else {
            out.push(path);
        }
    }
}

