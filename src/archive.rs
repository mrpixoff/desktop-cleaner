//! Перенос файлов и папок в архив с сортировкой по дате или категории.

use crate::config::{Config, SortMode};
use chrono::Local;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const IMAGE_EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "webp", "heic", "gif"];
const DOCUMENT_EXTENSIONS: &[&str] = &["pdf", "doc", "docx", "txt", "md", "xls", "xlsx"];
const ARCHIVE_EXTENSIONS: &[&str] = &["zip", "rar", "7z", "tar", "gz"];
const CATEGORY_DIRS: &[&str] = &["Images", "Documents", "Archives", "Other"];

/// Ошибка «источник не существует» (начало сообщения).
pub const ERR_SOURCE_MISSING: &str = "path does not exist";
/// Ошибка «у пути нет имени файла» (начало сообщения).
pub const ERR_NO_FILE_NAME: &str = "path has no file name";
/// Ошибка «папку нельзя переместить внутрь себя» (начало сообщения).
pub const ERR_FOLDER_INTO_ITSELF: &str = "cannot move a folder into itself";
/// Ошибка «архив совпадает с Рабочим столом».
pub const ERR_ARCHIVE_IS_DESKTOP: &str = "the archive folder must not be the Desktop";
/// Ошибка «архив — родительская папка Рабочего стола».
pub const ERR_ARCHIVE_IS_DESKTOP_PARENT: &str =
    "the archive folder must not be a parent of the Desktop";
/// Ошибка «архив — корень файловой системы».
pub const ERR_ARCHIVE_IS_ROOT: &str = "the archive folder must not be a filesystem root";
/// Ошибка «архив — системная директория».
pub const ERR_ARCHIVE_IS_SYSTEM_DIR: &str =
    "the archive folder must not be a system directory";
/// Копия при кросс-томном переносе создана, но исходник удалить полностью
/// не удалось. Запись в журнале в этом случае сохраняется.
pub const ERR_SOURCE_PARTIALLY_REMOVED: &str =
    "source could not be fully removed after copy";

/// Возвращает `true`, если ошибка означает, что объект уже скопирован в
/// архив и потерян не должен (запись журнала нужно оставить).
pub(crate) fn is_partial_source_error(err: &io::Error) -> bool {
    err.to_string().starts_with(ERR_SOURCE_PARTIALLY_REMOVED)
}

/// Единая строгая проверка пути архива.
///
/// Архив нельзя указывать:
/// * равным Рабочему столу;
/// * родительской папкой Рабочего стола (включая домашнюю и корень);
/// * корнем файловой системы;
/// * системной директорией.
///
/// Вызывается из UI, перед уборкой и перед автоочисткой архива.
pub fn validate_archive_dir(desktop_dir: &Path, archive_dir: &Path) -> io::Result<()> {
    let desktop = canonical_or_lexical(desktop_dir);
    let archive = canonical_or_lexical(archive_dir);

    if archive == desktop {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, ERR_ARCHIVE_IS_DESKTOP));
    }

    // Архив не может быть предком Рабочего стола: иначе уборка и очистка
    // архива затронут родительские папки и файлы вне Рабочего стола.
    if desktop.starts_with(&archive) {
        let message = if archive.parent().is_none() {
            ERR_ARCHIVE_IS_ROOT
        } else {
            ERR_ARCHIVE_IS_DESKTOP_PARENT
        };
        return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
    }

    if archive.parent().is_none() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, ERR_ARCHIVE_IS_ROOT));
    }

    if is_system_dir(&archive) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            ERR_ARCHIVE_IS_SYSTEM_DIR,
        ));
    }

    Ok(())
}

fn canonical_or_lexical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| lexical_absolute(path))
}

fn lexical_absolute(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };

    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => normalized.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Normal(part) => normalized.push(part),
        }
    }
    normalized
}

#[cfg(target_os = "macos")]
fn is_system_dir(path: &Path) -> bool {
    // Точное совпадение с системными папками, включая /var, /tmp и /private:
    // запрещаем выбирать их самими архивом, но разрешаем подпапки вроде
    // /private/var/folders/... (там живут временные каталоги и тесты).
    const EXACT: &[&str] = &[
        "/System",
        "/Library",
        "/Applications",
        "/usr",
        "/bin",
        "/sbin",
        "/etc",
        "/private",
        "/private/etc",
        "/private/var",
        "/private/tmp",
        "/var",
        "/tmp",
        "/dev",
    ];
    const PREFIXES: &[&str] = &[
        "/System",
        "/Library",
        "/Applications",
        "/usr",
        "/bin",
        "/sbin",
        "/etc",
        "/private/etc",
        "/dev",
    ];

    let text = path.to_string_lossy();
    if EXACT.iter().any(|dir| text == *dir) {
        return true;
    }
    PREFIXES
        .iter()
        .any(|dir| text == *dir || text.starts_with(&format!("{dir}/")))
}

#[cfg(windows)]
fn is_system_dir(path: &Path) -> bool {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(windir) = std::env::var_os("SystemRoot") {
        roots.push(PathBuf::from(windir));
    }
    for key in ["ProgramFiles", "ProgramFiles(x86)", "ProgramData"] {
        if let Some(dir) = std::env::var_os(key) {
            roots.push(PathBuf::from(dir));
        }
    }

    roots
        .iter()
        .map(|root| canonical_or_lexical(root))
        .any(|root| path == root || path.starts_with(&root))
}

#[cfg(not(any(target_os = "macos", windows)))]
fn is_system_dir(path: &Path) -> bool {
    const EXACT: &[&str] = &["/var", "/tmp", "/run"];
    const PREFIXES: &[&str] = &["/usr", "/bin", "/sbin", "/etc", "/lib", "/boot", "/dev", "/proc", "/sys"];
    if EXACT.iter().any(|dir| path == Path::new(dir)) {
        return true;
    }
    PREFIXES
        .iter()
        .any(|dir| path == Path::new(dir) || path.starts_with(dir))
}

/// Перемещает `src` в архив, согласно настройкам [`Config`].
///
/// * [`SortMode::ByDate`] — в `<archive_dir>/YYYY-MM-DD/`;
/// * [`SortMode::ByCategory`] — в `<archive_dir>/Images|Documents|Archives|Other/`.
///
/// Папки переносятся целиком. Если объект с таким именем уже есть,
/// к имени добавляется суффикс ` (2)`, ` (3)` и т.д.
/// Возвращает итоговый путь объекта в архиве.
pub fn move_to_archive(src: &Path, config: &Config) -> io::Result<PathBuf> {
    // Подбор свободного суффикса и сама замена атомарны только вместе:
    // между проверкой имени и `rename` другой процесс может занять путь.
    // При `EEXIST` выбираем следующее свободное имя и пробуем снова.
    let mut attempts = 0u32;
    loop {
        let destination = destination_for(src, config)?;
        match move_path(src, &destination) {
            Ok(()) => return Ok(destination),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists && attempts < 1000 => {
                attempts += 1;
                continue;
            }
            Err(err) => return Err(err),
        }
    }
}

/// Выбирает итоговый путь в архиве, ещё ничего не перемещая.
///
/// Нужен движку для write-ahead записи в журнал: путь фиксируется в истории
/// до фактического `rename`, чтобы сбой записи не оставил перемещённый файл
/// без возможности Undo.
pub(crate) fn destination_for(src: &Path, config: &Config) -> io::Result<PathBuf> {
    if !src.exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("{ERR_SOURCE_MISSING}: {}", src.display()),
        ));
    }

    let file_name = src.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{ERR_NO_FILE_NAME}: {}", src.display()),
        )
    })?;

    // Симлинк на папку — это ссылка, а не папка: не заходим внутрь и не
    // считаем его каталогом при выборе имени и защите от самопереноса.
    let is_dir = fs::symlink_metadata(src)?.file_type().is_dir();

    let destination_dir = match config.sort_mode {
        SortMode::ByDate => config
            .archive_dir
            .join(Local::now().format("%Y-%m-%d").to_string()),
        SortMode::ByCategory => config.archive_dir.join(category_for(src)),
    };
    fs::create_dir_all(&destination_dir)?;

    // Защита от переноса папки в саму себя (например, архив выбран внутри
    // переносимой папки).
    if is_dir {
        if let (Ok(src_canon), Ok(dest_canon)) =
            (fs::canonicalize(src), fs::canonicalize(&destination_dir))
        {
            if dest_canon.starts_with(&src_canon) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("{ERR_FOLDER_INTO_ITSELF}: {}", src.display()),
                ));
            }
        }
    }

    Ok(unique_destination(&destination_dir, file_name, is_dir))
}

/// Отправляет в системную Корзину объекты архива старше `days` суток.
///
/// Проверяются файлы и папки непосредственно в `archive_dir`, а также
/// содержимое подпапок дат (`YYYY-MM-DD`) и категорий
/// (`Images`, `Documents`, `Archives`, `Other`). Опустевшие подпапки дат
/// удаляются. Возвращает количество объектов, отправленных в Корзину.
pub fn cleanup_expired_archive(
    archive_dir: &Path,
    days: u32,
    archived_at: &HashMap<PathBuf, SystemTime>,
) -> io::Result<usize> {
    cleanup_expired_archive_with(archive_dir, days, archived_at, |victims| {
        // DeleteMethod::Finder по умолчанию в trash 5.x: один batch-запрос
        // сохраняет Finder «Put Back» и не создаёт N отдельных AppleScript.
        trash::delete_all(victims).map_err(|err| io::Error::other(err.to_string()))
    })
}

pub(crate) fn cleanup_expired_archive_with<F>(
    archive_dir: &Path,
    days: u32,
    archived_at: &HashMap<PathBuf, SystemTime>,
    mut delete_batch: F,
) -> io::Result<usize>
where
    F: FnMut(&[PathBuf]) -> io::Result<()>,
{
    if !archive_dir.exists() {
        return Ok(0);
    }

    let cutoff = SystemTime::now()
        .checked_sub(Duration::from_secs(
            u64::from(days).saturating_mul(86_400),
        ))
        .unwrap_or(SystemTime::UNIX_EPOCH);

    let mut victims: Vec<PathBuf> = Vec::new();
    let mut date_dirs: Vec<PathBuf> = Vec::new();

    for entry in fs::read_dir(archive_dir)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();

        // `file_type()` не идёт по симлинку. Ссылка с именем `Images` или
        // `YYYY-MM-DD` не должна открывать чужую папку и удалять её файлы.
        let is_real_dir = entry.file_type()?.is_dir();

        if is_real_dir && (is_date_dir(&name) || is_category_dir(&name)) {
            for child in fs::read_dir(&path)? {
                let child_path = child?.path();
                if expired_existing_path(&child_path, cutoff, archived_at)? {
                    victims.push(child_path);
                }
            }
            if is_date_dir(&name) {
                date_dirs.push(path);
            }
        } else if expired_existing_path(&path, cutoff, archived_at)? {
            victims.push(path);
        }
    }

    if victims.is_empty() {
        return Ok(0);
    }

    // Удаляем все объекты одним вызовом. Если batch вернул ошибку, пустые
    // каталоги не трогаем: иначе можно потерять согласованность с Trash.
    delete_batch(&victims)?;

    // Пустые папки дат убираем только после успешного batch.
    for path in date_dirs {
        if is_dir_empty(&path)? {
            fs::remove_dir(&path)?;
        }
    }

    Ok(victims.len())
}

fn expired_existing_path(
    path: &Path,
    cutoff: SystemTime,
    archived_at: &HashMap<PathBuf, SystemTime>,
) -> io::Result<bool> {
    // symlink_metadata видит и битые ссылки, но не следует по ним. Если объект
    // исчез после read_dir, просто пропускаем его; другие ошибки метаданных
    // не маскируем, чтобы не пропустить устаревший объект молча.
    match fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(err) => return Err(err),
    }
    match is_expired(path, cutoff, archived_at) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        result => result,
    }
}

fn is_date_dir(name: &str) -> bool {
    chrono::NaiveDate::parse_from_str(name, "%Y-%m-%d").is_ok()
}

fn is_category_dir(name: &str) -> bool {
    CATEGORY_DIRS.contains(&name)
}

fn is_expired(
    path: &Path,
    cutoff: SystemTime,
    archived_at: &HashMap<PathBuf, SystemTime>,
) -> io::Result<bool> {
    // Срок хранения считаем от момента попадания в архив (запись журнала),
    // а не от mtime файла: старый документ, перенесённый в архив только что,
    // не должен сразу отправиться в Корзину. Для объектов вне журнала
    // (например, после ротации истории) остаётся запасной вариант по mtime.
    let archived = archived_at
        .get(path)
        .copied()
        .or_else(|| fs::canonicalize(path).ok().and_then(|canonical| archived_at.get(&canonical).copied()));

    let timestamp = match archived {
        Some(time) => time,
        None => {
            // `symlink_metadata` не идёт по ссылке: битая символическая ссылка
            // в архиве не должна ломать всю очистку.
            fs::symlink_metadata(path)?.modified()?
        }
    };

    Ok(timestamp < cutoff)
}

fn is_dir_empty(path: &Path) -> io::Result<bool> {
    Ok(fs::read_dir(path)?.next().is_none())
}

/// Категория архива для объекта: папки всегда попадают в `Other`.
fn category_for(path: &Path) -> &'static str {
    // Симлинк на папку не считается папкой: его безопасно кладём по
    // расширению, не заходя внутрь цели.
    if fs::symlink_metadata(path)
        .map(|metadata| metadata.file_type().is_dir())
        .unwrap_or(false)
    {
        return "Other";
    }

    let extension = path
        .extension()
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase());

    match extension.as_deref() {
        Some(ext) if IMAGE_EXTENSIONS.contains(&ext) => "Images",
        Some(ext) if DOCUMENT_EXTENSIONS.contains(&ext) => "Documents",
        Some(ext) if ARCHIVE_EXTENSIONS.contains(&ext) => "Archives",
        _ => "Other",
    }
}

/// Занят ли путь: `symlink_metadata` учитывает и битые симлинки, которые
/// `Path::exists()` считает свободным местом.
fn path_is_occupied(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Подбирает свободное имя в каталоге, добавляя ` (2)`, ` (3)` и т.д.
pub(crate) fn unique_destination(directory: &Path, file_name: &OsStr, is_dir: bool) -> PathBuf {
    let candidate = directory.join(file_name);
    if !path_is_occupied(&candidate) {
        return candidate;
    }

    let name_path = Path::new(file_name);
    let stem = name_path.to_string_lossy();
    let stem = match name_path.extension() {
        Some(_) if !is_dir => name_path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| stem.into_owned()),
        _ => stem.into_owned(),
    };
    let extension = if is_dir {
        None
    } else {
        name_path
            .extension()
            .map(|ext| format!(".{}", ext.to_string_lossy()))
    };

    let mut counter = 2u64;
    loop {
        let name = match &extension {
            Some(ext) => format!("{stem} ({counter}){ext}"),
            None => format!("{stem} ({counter})"),
        };
        let candidate = directory.join(name);
        if !path_is_occupied(&candidate) {
            return candidate;
        }
        counter += 1;
    }
}

/// Атомарное переименование без перезаписи на macOS.
///
/// `renamex_np(..., RENAME_EXCL)` возвращает `EEXIST`, если целевой путь уже
/// занят — включая битый симлинк, который `Path::exists()` не видит.
#[cfg(target_os = "macos")]
fn rename_no_overwrite(src: &Path, destination: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let src = CString::new(src.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL byte"))?;
    let destination = CString::new(destination.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL byte"))?;

    // SAFETY: оба указателя валидны и завершаются NUL; строки живут до конца вызова.
    let result = unsafe {
        libc::renamex_np(
            src.as_ptr(),
            destination.as_ptr(),
            libc::RENAME_EXCL,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "linux")]
fn rename_no_overwrite(src: &Path, destination: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let src = CString::new(src.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL byte"))?;
    let destination = CString::new(destination.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL byte"))?;

    // Linux fallback для isolated тестов: renameat2 с RENAME_NOREPLACE не
    // перезаписывает destination даже при гонке. macOS использует renamex_np.
    // SAFETY: указатели на NUL-terminating строки живут до завершения вызова.
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            src.as_ptr(),
            libc::AT_FDCWD,
            destination.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn rename_no_overwrite(src: &Path, destination: &Path) -> io::Result<()> {
    if path_is_occupied(destination) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("destination already exists: {}", destination.display()),
        ));
    }
    fs::rename(src, destination)
}

static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Копирует объект через собственный временный каталог на целевом томе.
///
/// Временный каталог создаётся атомарно через `create_dir`. Все промежуточные
/// объекты находятся внутри него, поэтому при ошибке можно удалить только его,
/// не рискуя удалить чужой `destination` или чужой временный путь.
fn copy_across_devices(src: &Path, destination: &Path) -> io::Result<()> {
    let staging = create_staging_dir(destination)?;
    let result = (|| {
        let file_name = destination.file_name().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{ERR_NO_FILE_NAME}: {}", destination.display()),
            )
        })?;
        let staged = staging.join(file_name);
        copy_recursive(src, &staged)?;
        rename_no_overwrite(&staged, destination)?;
        Ok(())
    })();

    if let Err(err) = result {
        // staging принадлежит этому вызову. destination не удаляем ни при
        // каких условиях, включая AlreadyExists при публикации.
        if let Err(cleanup_err) = remove_path(&staging) {
            eprintln!(
                "desktop_cleaner: не удалось удалить временный каталог {}: {cleanup_err}",
                staging.display()
            );
        }
        return Err(err);
    }

    // После публикации внутри staging ничего не осталось. Если внешний
    // процесс неожиданно добавил туда объект, не трогаем его и не мешаем
    // успешному переносу исходника.
    if let Err(err) = fs::remove_dir(&staging) {
        eprintln!(
            "desktop_cleaner: не удалось удалить пустой временный каталог {}: {err}",
            staging.display()
        );
    }
    Ok(())
}

fn create_staging_dir(destination: &Path) -> io::Result<PathBuf> {
    let file_name = destination.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{ERR_NO_FILE_NAME}: {}", destination.display()),
        )
    })?;
    let parent = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);

    for _ in 0..1000 {
        let counter = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let staging = parent.join(format!(
            ".{}.desktop-cleaner-{}-{nanos}-{counter}.tmp",
            file_name.to_string_lossy(),
            std::process::id()
        ));
        match fs::create_dir(&staging) {
            Ok(()) => return Ok(staging),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }

    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("could not allocate a temporary path near {}", destination.display()),
    ))
}

/// Переносит объект, откатываясь на копирование при переносе между дисками.
pub(crate) fn move_path(src: &Path, destination: &Path) -> io::Result<()> {
    match rename_no_overwrite(src, destination) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::CrossesDevices => {
            // Копия публикуется только после полного копирования во временный
            // каталог. При ошибке удаляется только наш staging, никогда
            // destination, который мог занять другой процесс.
            copy_across_devices(src, destination)?;
            match remove_path(src) {
                Ok(()) => Ok(()),
                // Копия уже надёжно лежит в архиве. Сообщаем об ошибке
                // отдельным маркером, чтобы движок не удалял запись журнала:
                // иначе файл в архиве остался бы без возможности Undo.
                Err(remove_err) => Err(io::Error::new(
                    remove_err.kind(),
                    format!(
                        "{ERR_SOURCE_PARTIALLY_REMOVED}: {}: {remove_err}",
                        src.display()
                    ),
                )),
            }
        }
        Err(err) => Err(err),
    }
}

fn copy_recursive(src: &Path, destination: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(src)?;
    let file_type = metadata.file_type();

    if file_type.is_symlink() {
        // Симлинк переносим как ссылку, не заходя в её цель. Иначе копирование
        // на другой диск вытащило бы наружу содержимое чужой папки.
        let target = fs::read_link(src)?;

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&target, destination)
        }

        #[cfg(windows)]
        {
            let _ = target;
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "refusing to copy symlink across devices without following it: {}",
                    src.display()
                ),
            ))
        }

        #[cfg(not(any(unix, windows)))]
        {
            let _ = target;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("symlinks are not supported: {}", src.display()),
            ))
        }
    } else if file_type.is_dir() {
        // `create_dir`, а не `create_dir_all`: существующий каталог (в том
        // числе битый симлинк) не должен сливаться с копией.
        fs::create_dir(destination)?;
        for entry in fs::read_dir(src)? {
            let entry = entry?;
            copy_recursive(&entry.path(), &destination.join(entry.file_name()))?;
        }
        Ok(())
    } else {
        copy_file_verified(src, destination)
    }
}

fn copy_file_verified(src: &Path, destination: &Path) -> io::Result<()> {
    use std::io::Write;

    let src_metadata = fs::metadata(src)?;
    let src_size = src_metadata.len();

    // `create_new` не даёт перезаписать существующий файл или битый симлинк
    // при гонке: в отличие от `fs::copy`, он атомарно требует новый путь.
    let mut source = fs::File::open(src)?;
    let mut target = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)?;

    // Не удаляем destination здесь: при EXDEV это путь внутри нашего staging,
    // а внешний вызов владеет staging и удаляет только его. Это исключает
    // удаление чужого объекта, если путь был заменён после create_new.
    let copied = io::copy(&mut source, &mut target)?;
    target.flush()?;
    drop(target);

    let dst_size = fs::metadata(destination)?.len();
    if copied != src_size || dst_size != src_size {
        return Err(io::Error::other(format!(
            "размер копии не совпадает с оригиналом: {} (src={src_size}, copied={copied}, dst={dst_size})",
            src.display()
        )));
    }

    let _ = fs::set_permissions(destination, src_metadata.permissions());
    Ok(())
}

fn remove_path(path: &Path) -> io::Result<()> {
    // Не идём по симлинку: удаляется сама ссылка, а не её цель.
    let file_type = fs::symlink_metadata(path)?.file_type();
    if file_type.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{CleanMode, Config};

    fn config(archive_dir: PathBuf, sort_mode: SortMode) -> Config {
        Config {
            archive_dir,
            sort_mode,
            mode: CleanMode::Nothing,
            ..Config::default()
        }
    }

    fn write(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parents");
        }
        fs::write(path, contents).expect("write file");
    }

    #[test]
    fn by_date_moves_file_into_dated_folder() {
        let root = tempfile::tempdir().expect("temp dir");
        let archive_dir = root.path().join("archive");
        let source = root.path().join("note.txt");
        write(&source, "hello");

        let destination =
            move_to_archive(&source, &config(archive_dir.clone(), SortMode::ByDate))
                .expect("move file");

        assert!(!source.exists(), "исходный файл должен исчезнуть");
        assert_eq!(fs::read_to_string(&destination).unwrap(), "hello");

        let day_dir = destination.parent().expect("day dir");
        assert_eq!(day_dir.parent(), Some(archive_dir.as_path()));
        let day = day_dir.file_name().unwrap().to_string_lossy().into_owned();
        chrono::NaiveDate::parse_from_str(&day, "%Y-%m-%d")
            .expect("каталог должен называться по дате YYYY-MM-DD");
    }

    #[test]
    fn by_category_splits_files_and_folders() {
        let root = tempfile::tempdir().expect("temp dir");
        let archive_dir = root.path().join("archive");
        let cfg = config(archive_dir.clone(), SortMode::ByCategory);

        let image = root.path().join("photo.PNG");
        let document = root.path().join("report.pdf");
        let bundle = root.path().join("bundle.zip");
        let other = root.path().join("data.bin");
        let folder = root.path().join("Projects");
        write(&image, "img");
        write(&document, "doc");
        write(&bundle, "zip");
        write(&other, "bin");
        fs::create_dir(&folder).unwrap();

        let expected = [
            (&image, "Images"),
            (&document, "Documents"),
            (&bundle, "Archives"),
            (&other, "Other"),
            (&folder, "Other"),
        ];

        for (source, category) in expected {
            let destination = move_to_archive(source, &cfg).expect("move");
            assert!(!source.exists());
            assert_eq!(
                destination
                    .parent()
                    .unwrap()
                    .file_name()
                    .unwrap()
                    .to_str(),
                Some(category)
            );
            assert_eq!(destination.parent().unwrap().parent(), Some(archive_dir.as_path()));
        }
    }

    #[test]
    fn name_collisions_get_numeric_suffix() {
        let root = tempfile::tempdir().expect("temp dir");
        let archive_dir = root.path().join("archive");
        let cfg = config(archive_dir.clone(), SortMode::ByCategory);

        let first = root.path().join("a").join("report.pdf");
        let second = root.path().join("b").join("report.pdf");
        let third = root.path().join("c").join("report.pdf");
        write(&first, "1");
        write(&second, "2");
        write(&third, "3");

        let first_dest = move_to_archive(&first, &cfg).unwrap();
        let second_dest = move_to_archive(&second, &cfg).unwrap();
        let third_dest = move_to_archive(&third, &cfg).unwrap();

        assert_eq!(first_dest, archive_dir.join("Documents").join("report.pdf"));
        assert_eq!(
            second_dest,
            archive_dir.join("Documents").join("report (2).pdf")
        );
        assert_eq!(
            third_dest,
            archive_dir.join("Documents").join("report (3).pdf")
        );
        assert_eq!(fs::read_to_string(&second_dest).unwrap(), "2");
    }

    #[test]
    fn folder_is_moved_recursively() {
        let root = tempfile::tempdir().expect("temp dir");
        let archive_dir = root.path().join("archive");
        let cfg = config(archive_dir.clone(), SortMode::ByCategory);

        let folder = root.path().join("Project");
        write(&folder.join("notes.txt"), "notes");
        write(&folder.join("assets").join("logo.png"), "png");

        let destination = move_to_archive(&folder, &cfg).expect("move folder");

        assert!(!folder.exists(), "исходная папка должна исчезнуть");
        assert_eq!(destination, archive_dir.join("Other").join("Project"));
        assert_eq!(
            fs::read_to_string(destination.join("notes.txt")).unwrap(),
            "notes"
        );
        assert_eq!(
            fs::read_to_string(destination.join("assets").join("logo.png")).unwrap(),
            "png"
        );
    }

    #[test]
    fn cross_device_file_copy_is_verified_before_removing_source() {
        let root = tempfile::tempdir().expect("temp dir");
        let src = root.path().join("source.bin");
        let dst = root.path().join("nested").join("dest.bin");
        let contents = vec![42u8; 1024 * 16];
        fs::create_dir_all(dst.parent().unwrap()).unwrap();
        fs::write(&src, &contents).expect("write src");

        copy_file_verified(&src, &dst).expect("copy should succeed");

        let src_meta = fs::metadata(&src).expect("src metadata");
        let dst_meta = fs::metadata(&dst).expect("dst metadata");
        assert_eq!(src_meta.len(), dst_meta.len());
        assert_eq!(fs::read(&dst).unwrap(), contents);
        assert!(
            src.exists(),
            "источник должен оставаться на месте до явного удаления после успешной проверки"
        );

        // Имитируем ветку EXDEV: удаляем исходник только после успешной проверки копии.
        fs::remove_file(&src).expect("remove src");
        assert!(!src.exists());
        assert!(dst.exists());
    }

    #[test]
    fn cross_device_copy_failure_keeps_source_intact() {
        let root = tempfile::tempdir().expect("temp dir");
        let src = root.path().join("source.txt");
        write(&src, "important");
        let dst_dir = root.path().join("dst_as_dir");
        fs::create_dir_all(&dst_dir).unwrap();

        let err = copy_file_verified(&src, &dst_dir).expect_err("copy into directory must fail");

        assert!(src.exists(), "исходник нельзя удалять при неуспешной копии");
        assert_eq!(fs::read_to_string(&src).unwrap(), "important");
        assert!(!err.to_string().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn cross_device_copy_preserves_file_and_directory_symlinks() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().expect("temp dir");
        let src = root.path().join("src");
        let dst = root.path().join("dst");
        let outside = root.path().join("outside");
        write(&src.join("real.txt"), "real");
        write(&outside.join("precious.txt"), "keep");

        symlink(&outside, src.join("linked-dir")).unwrap();
        symlink(src.join("real.txt"), src.join("linked-file")).unwrap();

        copy_recursive(&src, &dst).expect("copy tree");

        assert_eq!(fs::read_to_string(dst.join("real.txt")).unwrap(), "real");

        let dir_link = fs::symlink_metadata(dst.join("linked-dir")).expect("dir link metadata");
        assert!(
            dir_link.file_type().is_symlink(),
            "симлинк на папку должен остаться ссылкой, а не копией цели"
        );
        assert_eq!(fs::read_link(dst.join("linked-dir")).unwrap(), outside);

        let file_link = fs::symlink_metadata(dst.join("linked-file")).expect("file link metadata");
        assert!(
            file_link.file_type().is_symlink(),
            "симлинк на файл должен остаться ссылкой"
        );
        assert_eq!(
            fs::read_link(dst.join("linked-file")).unwrap(),
            src.join("real.txt")
        );

        assert!(
            outside.join("precious.txt").exists(),
            "содержимое внешней папки не должно затрагиваться"
        );
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_archive_does_not_follow_directory_symlinks() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().expect("temp dir");
        let archive = root.path().join("archive");
        let outside = root.path().join("outside");
        let precious = outside.join("precious.txt");
        write(&precious, "keep");
        fs::create_dir_all(&archive).unwrap();

        // Ссылка с именем категории раньше считалась настоящей папкой,
        // очистка заходила внутрь и удаляла чужие файлы.
        symlink(&outside, archive.join("Images")).unwrap();

        let old_time = SystemTime::now() - Duration::from_secs(10 * 86_400);
        fs::OpenOptions::new()
            .write(true)
            .open(&precious)
            .unwrap()
            .set_modified(old_time)
            .expect("set mtime");

        let removed = cleanup_expired_archive_with(&archive, 7, &HashMap::new(), |victims| {
            for path in victims {
                let file_type = fs::symlink_metadata(path)?.file_type();
                if file_type.is_dir() {
                    fs::remove_dir_all(path)?;
                } else {
                    fs::remove_file(path)?;
                }
            }
            Ok(())
        })
        .expect("cleanup must not fail on the symlink");

        assert!(
            precious.exists(),
            "файл вне архива не должен удаляться через симлинк"
        );
        assert!(
            outside.exists(),
            "целевая папка симлинка должна остаться нетронутой"
        );
        assert!(
            archive.join("Images").symlink_metadata().is_ok(),
            "сам симлинк не должен восприниматься как папка архива"
        );
        assert!(removed <= 1, "внутрь симлинка заходить нельзя");
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_archive_survives_broken_symlink() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().expect("temp dir");
        let archive = root.path().join("archive");
        let images = archive.join("Images");
        fs::create_dir_all(&images).unwrap();
        symlink(archive.join("missing-target"), images.join("broken.png")).unwrap();

        let removed = cleanup_expired_archive_with(&archive, 7, &HashMap::new(), |victims| {
            for path in victims {
                fs::remove_file(path)?;
            }
            Ok(())
        })
        .expect("битая ссылка не должна ломать очистку");

        assert_eq!(removed, 0);
        assert!(images.join("broken.png").symlink_metadata().is_ok());
    }

    #[test]
    fn cleanup_expired_archive_trashes_old_items_and_removes_empty_date_dirs() {
        let root = tempfile::tempdir().expect("temp dir");
        let archive = root.path().join("archive");

        let old_dated = archive.join("2026-01-01").join("old.txt");
        let fresh_dated = archive.join("2026-01-01").join("fresh.txt");
        let old_only_day = archive.join("2026-01-02").join("old-only.txt");
        let old_image = archive.join("Images").join("old.png");
        let fresh_image = archive.join("Images").join("fresh.png");
        let old_root = archive.join("root-old.pdf");

        write(&old_dated, "old");
        write(&fresh_dated, "fresh");
        write(&old_only_day, "old");
        write(&old_image, "old");
        write(&fresh_image, "fresh");
        write(&old_root, "old");

        let old_time = SystemTime::now() - Duration::from_secs(10 * 86_400);
        for path in [&old_dated, &old_only_day, &old_image, &old_root] {
            fs::File::open(path)
                .unwrap()
                .set_modified(old_time)
                .expect("set mtime");
        }

        fn fake_delete(paths: &[PathBuf]) -> io::Result<()> {
            for path in paths {
                if path.is_dir() {
                    fs::remove_dir_all(path)?;
                } else {
                    fs::remove_file(path)?;
                }
            }
            Ok(())
        }

        let mut batch_sizes = Vec::new();
        let removed = cleanup_expired_archive_with(&archive, 7, &HashMap::new(), |victims| {
            batch_sizes.push(victims.len());
            fake_delete(victims)
        })
        .expect("cleanup archive");

        assert_eq!(removed, 4);
        assert_eq!(batch_sizes, vec![4], "all victims must use one Trash batch");
        assert!(!old_dated.exists());
        assert!(!old_only_day.exists());
        assert!(!old_image.exists());
        assert!(!old_root.exists());
        assert!(fresh_dated.exists(), "свежие файлы должны остаться");
        assert!(fresh_image.exists(), "свежие файлы должны остаться");
        assert!(
            !archive.join("2026-01-02").exists(),
            "опустевшая папка даты должна быть удалена"
        );
        assert!(archive.join("2026-01-01").exists());
    }

    #[test]
    fn failed_trash_batch_keeps_date_directory() {
        let root = tempfile::tempdir().expect("temp dir");
        let archive = root.path().join("archive");
        let old = archive.join("2026-01-01").join("old.txt");
        write(&old, "old");
        let old_time = SystemTime::now() - Duration::from_secs(10 * 86_400);
        fs::File::open(&old)
            .unwrap()
            .set_modified(old_time)
            .expect("set mtime");

        let result = cleanup_expired_archive_with(&archive, 7, &HashMap::new(), |_| {
            Err(io::Error::other("simulated Trash failure"))
        });

        assert!(result.is_err(), "Trash error must be returned");
        assert!(old.exists(), "failed batch must not remove the victim");
        assert!(
            archive.join("2026-01-01").is_dir(),
            "date directory must remain after a failed batch"
        );
    }

    #[test]
    fn validate_archive_dir_rejects_dangerous_locations() {
        let root = tempfile::tempdir().expect("temp dir");
        let desktop = root.path().join("Users").join("alice").join("Desktop");
        let safe = root.path().join("Users").join("alice").join("Documents").join("Archive");
        fs::create_dir_all(&desktop).unwrap();

        // Обычный архив и архив внутри Рабочего стола разрешены.
        validate_archive_dir(&desktop, &safe).expect("safe archive");
        validate_archive_dir(&desktop, &desktop.join("Archive")).expect("archive inside desktop");

        let err = validate_archive_dir(&desktop, &desktop).unwrap_err();
        assert_eq!(err.to_string(), ERR_ARCHIVE_IS_DESKTOP);

        for ancestor in [desktop.parent().unwrap(), desktop.parent().unwrap().parent().unwrap()] {
            let err = validate_archive_dir(&desktop, ancestor).unwrap_err();
            assert_eq!(err.to_string(), ERR_ARCHIVE_IS_DESKTOP_PARENT);
        }

        let err = validate_archive_dir(&desktop, Path::new("/")).unwrap_err();
        assert_eq!(err.to_string(), ERR_ARCHIVE_IS_ROOT);

        #[cfg(target_os = "macos")]
        for system in [
            "/System",
            "/System/Library",
            "/Library",
            "/Applications",
            "/usr",
            "/private/etc",
            "/dev",
        ] {
            let err = validate_archive_dir(&desktop, Path::new(system)).unwrap_err();
            assert_eq!(
                err.to_string(),
                ERR_ARCHIVE_IS_SYSTEM_DIR,
                "системная директория должна отклоняться: {system}"
            );
        }
    }

    #[test]
    fn recently_archived_old_file_is_not_expired_by_mtime() {
        let root = tempfile::tempdir().expect("temp dir");
        let archive = root.path().join("archive");
        let old = archive.join("2026-01-01").join("old.txt");
        write(&old, "old document");

        // Файл выглядит старым по mtime, но в журнале попал в архив только что.
        let old_time = SystemTime::now() - Duration::from_secs(10 * 86_400);
        fs::File::open(&old)
            .unwrap()
            .set_modified(old_time)
            .expect("set mtime");

        let mut archived_at = HashMap::new();
        archived_at.insert(old.clone(), SystemTime::now());

        let removed = cleanup_expired_archive_with(&archive, 7, &archived_at, |victims| {
            for path in victims {
                fs::remove_file(path)?;
            }
            Ok(())
        })
        .expect("cleanup archive");

        assert_eq!(removed, 0, "свежая запись в архиве не должна удаляться");
        assert!(old.exists(), "старый по mtime документ должен остаться в архиве");
    }

    #[cfg(unix)]
    #[test]
    fn move_path_never_overwrites_existing_file_or_broken_symlink() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().expect("temp dir");
        let src = root.path().join("source.txt");
        write(&src, "new");

        let existing = root.path().join("existing.txt");
        write(&existing, "keep");

        let err = move_path(&src, &existing).expect_err("existing file must not be overwritten");
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(&existing).unwrap(), "keep");
        assert!(src.exists());

        let broken = root.path().join("broken-link");
        symlink(root.path().join("missing-target"), &broken).unwrap();

        let err = move_path(&src, &broken).expect_err("broken symlink must not be overwritten");
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert!(
            fs::symlink_metadata(&broken)
                .unwrap()
                .file_type()
                .is_symlink(),
            "битый симлинк должен остаться на месте"
        );
        assert!(src.exists());
    }

    #[cfg(unix)]
    #[test]
    fn unique_destination_treats_broken_symlink_as_occupied() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().expect("temp dir");
        symlink(root.path().join("missing-target"), root.path().join("report.pdf")).unwrap();

        let destination = unique_destination(root.path(), OsStr::new("report.pdf"), false);
        assert_eq!(destination, root.path().join("report (2).pdf"));
    }
}
