//! Windows-специфичная системная интеграция (Windows 10/11).
//!
//! Этап 2: нативные пути через `SHGetKnownFolderPath`, автозапуск через
//! реестр `HKCU\...\Run`, Toast-уведомления и Проводник. Чистая логика
//! (экранирование, разбор путей, UTF-16, XML) живёт в [`super::win_shared`]
//! и покрыта тестами, которые выполняются и на macOS.

use super::win_shared;
use crate::config::Language;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use windows::core::{GUID, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR};
use windows::Win32::Globalization::GetUserDefaultLocaleName;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
    RRF_RT_REG_SZ,
};
use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
use windows::Win32::UI::Shell::{
    SetCurrentProcessExplicitAppUserModelID, SHGetKnownFolderPath, FOLDERID_Desktop,
    FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Pictures, KF_FLAG_DEFAULT,
};
use windows::Data::Xml::Dom::XmlDocument;

/// AppUserModelID для Toast-уведомлений.
const APP_ID: &str = "com.local.desktopcleaner";

/// Определяет язык интерфейса по локали Windows 10/11.
pub fn detect_system_language() -> Language {
    let mut buffer = [0u16; 85];
    let len = unsafe { GetUserDefaultLocaleName(&mut buffer) };
    let locale = if len > 0 {
        String::from_utf16_lossy(&buffer[..(len as usize - 1).min(buffer.len())])
    } else {
        std::env::var("LANG")
            .or_else(|_| std::env::var("LC_ALL"))
            .unwrap_or_default()
    };

    if locale.trim().to_lowercase().starts_with("ru") {
        Language::Ru
    } else {
        Language::En
    }
}

/// Путь к папке по её `KNOWNFOLDERID` через `SHGetKnownFolderPath`.
///
/// Возвращает корректный Unicode-путь (включая кириллицу) и освобождает
/// память через `CoTaskMemFree`.
fn known_folder(folder_id: &GUID) -> Option<PathBuf> {
    unsafe {
        let path: PWSTR = SHGetKnownFolderPath(folder_id, KF_FLAG_DEFAULT, None).ok()?;
        let value = win_shared::utf16z_to_string(path.as_wide()).map(PathBuf::from);
        CoTaskMemFree(Some(path.as_ptr() as *const core::ffi::c_void));
        value
    }
}

/// Стандартная папка Рабочего стола.
pub fn resolve_desktop_dir() -> Option<PathBuf> {
    known_folder(&FOLDERID_Desktop)
}

/// Стандартная папка «Загрузки».
pub fn downloads_dir() -> Option<PathBuf> {
    known_folder(&FOLDERID_Downloads)
}

/// Стандартная папка «Документы».
pub fn documents_dir() -> Option<PathBuf> {
    known_folder(&FOLDERID_Documents)
}

/// Стандартная папка «Изображения».
pub fn pictures_dir() -> Option<PathBuf> {
    known_folder(&FOLDERID_Pictures)
}

/// Реальный статус автозапуска: есть ли значение в `HKCU\...\Run`.
pub fn autostart_status() -> Option<bool> {
    let key = match open_run_key(KEY_QUERY_VALUE) {
        Ok(key) => key,
        Err(err) if is_not_found(&err) => return Some(false),
        Err(_) => return None,
    };

    let name = win_shared::to_utf16z(win_shared::RUN_VALUE_NAME);
    let mut size = 0u32;
    let status = unsafe {
        RegGetValueW(
            key,
            PCWSTR::null(),
            PCWSTR(name.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        )
    };

    let result = if status != ERROR_SUCCESS {
        if status == ERROR_FILE_NOT_FOUND {
            Some(false)
        } else {
            None
        }
    } else if size == 0 {
        Some(false)
    } else {
        let mut buffer = vec![0u16; (size as usize).div_ceil(2)];
        let status = unsafe {
            RegGetValueW(
                key,
                PCWSTR::null(),
                PCWSTR(name.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                Some(buffer.as_mut_ptr() as *mut core::ffi::c_void),
                Some(&mut size),
            )
        };

        if status != ERROR_SUCCESS {
            None
        } else {
            Some(
                win_shared::utf16z_to_string(&buffer)
                    .and_then(|value| win_shared::parse_autostart_command(&value))
                    .is_some(),
            )
        }
    };

    unsafe {
        let _ = RegCloseKey(key);
    }

    result
}

/// Включает или выключает автозапуск через реестр.
pub fn sync_autostart(enabled: bool) -> io::Result<()> {
    if enabled {
        enable_autostart()
    } else {
        disable_autostart()
    }
}

fn enable_autostart() -> io::Result<()> {
    let exe = std::env::current_exe()?;
    let command = win_shared::autostart_command(&exe);
    let data = win_shared::to_utf16z(&command);
    let data_bytes: Vec<u8> = data.iter().flat_map(|unit| unit.to_le_bytes()).collect();

    let mut key = HKEY::default();
    let subkey = win_shared::to_utf16z(win_shared::RUN_KEY);
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut key,
            None,
        )
    };
    check_status(status)?;

    let name = win_shared::to_utf16z(win_shared::RUN_VALUE_NAME);
    let status = unsafe {
        RegSetValueExW(
            key,
            PCWSTR(name.as_ptr()),
            None,
            REG_SZ,
            Some(&data_bytes),
        )
    };

    unsafe {
        let _ = RegCloseKey(key);
    }

    check_status(status)
}

fn disable_autostart() -> io::Result<()> {
    let key = match open_run_key(KEY_SET_VALUE) {
        Ok(key) => key,
        Err(err) if is_not_found(&err) => return Ok(()),
        Err(err) => return Err(err),
    };

    let name = win_shared::to_utf16z(win_shared::RUN_VALUE_NAME);
    let status = unsafe { RegDeleteValueW(key, PCWSTR(name.as_ptr())) };

    unsafe {
        let _ = RegCloseKey(key);
    }

    if status == ERROR_FILE_NOT_FOUND || status == ERROR_SUCCESS {
        Ok(())
    } else {
        check_status(status)
    }
}

fn open_run_key(access: windows::Win32::System::Registry::REG_SAM_FLAGS) -> io::Result<HKEY> {
    let mut key = HKEY::default();
    let subkey = win_shared::to_utf16z(win_shared::RUN_KEY);
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            None,
            access,
            &mut key,
        )
    };
    check_status(status)?;
    Ok(key)
}

fn check_status(status: WIN32_ERROR) -> io::Result<()> {
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(io::Error::from_raw_os_error(status.0 as i32))
    }
}

fn is_not_found(err: &io::Error) -> bool {
    err.raw_os_error() == Some(ERROR_FILE_NOT_FOUND.0 as i32)
}

/// Показывает нативный Windows Toast о выполненной очистке или Undo.
pub fn notify(title: &str, body: &str) {
    let title = title.to_string();
    let body = body.to_string();
    std::thread::spawn(move || {
        let _ = show_toast(&title, &body);
    });
}

fn show_toast(title: &str, body: &str) -> windows::core::Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

        let app_id = win_shared::to_utf16z(APP_ID);
        let _ = SetCurrentProcessExplicitAppUserModelID(PCWSTR(app_id.as_ptr()));

        let xml = XmlDocument::new()?;
        xml.LoadXml(&HSTRING::from(win_shared::toast_xml(title, body)))?;

        let toast = ToastNotification::CreateToastNotification(&xml)?;
        let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(APP_ID))?;
        let result = notifier.Show(&toast);
        CoUninitialize();
        result
    }
}

/// Открывает путь в Проводнике.
pub fn open_path(path: &Path) -> io::Result<()> {
    Command::new("explorer.exe").arg(path).spawn().map(|_| ())
}

/// Открывает Проводник с выделенным объектом: `explorer.exe /select,...`.
pub fn reveal_path(path: &Path) -> io::Result<()> {
    use std::os::windows::process::CommandExt;

    Command::new("explorer.exe")
        .raw_arg(format!("/select,\"{}\"", path.display()))
        .spawn()
        .map(|_| ())
}

/// На Windows отдельного выравнивания значков не требуется.
pub fn tidy_desktop_icons(_desktop_dir: &Path) {}

/// Жив ли процесс (проверка через `tasklist`).
pub fn process_alive(pid: u32) -> bool {
    tasklist_contains(pid, None)
}

/// Является ли процесс экземпляром Desktop Cleaner.
pub fn process_is_desktop_cleaner(pid: u32) -> bool {
    tasklist_contains(pid, Some("desktop_cleaner"))
}

fn tasklist_contains(pid: u32, needle: Option<&str>) -> bool {
    let output = Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH"])
        .output();

    match output {
        Ok(output) if output.status.success() => {
            let text = String::from_utf8_lossy(&output.stdout);
            match needle {
                Some(needle) => {
                    let text = text.to_lowercase();
                    text.contains(&needle.to_lowercase())
                }
                None => text.contains(&pid.to_string()),
            }
        }
        // Если `tasklist` недоступен, перестраховываемся от второго watcher.
        _ => needle.is_none(),
    }
}
