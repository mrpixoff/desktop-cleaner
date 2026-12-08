//! Чистая, платформенно-независимая логика Windows-слоя.
//!
//! Здесь нет вызовов Win32: только разбор путей, экранирование аргументов
//! командной строки, UTF-16 и XML для Toast-уведомлений. Благодаря этому
//! логика тестируется на macOS в обычном `cargo test`, а на Этапе 4 — и на
//! настоящей Windows.

use std::path::{Path, PathBuf};

/// Ветка реестра с автозапуском текущего пользователя.
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// Имя значения в ветке `Run`.
pub const RUN_VALUE_NAME: &str = "DesktopCleaner";

/// Экранирует один аргумент командной строки по правилам Windows.
///
/// Аргумент заключается в кавычки, если содержит пробелы, табуляцию,
/// кавычки или пуст. Обратные слэши перед закрывающей кавычкой удваиваются,
/// а внутренние кавычки экранируются обратным слэшем.
pub fn quote_windows_arg(arg: &str) -> String {
    let needs_quotes = arg.is_empty()
        || arg
            .chars()
            .any(|ch| ch == ' ' || ch == '\t' || ch == '"');

    if !needs_quotes {
        return arg.to_string();
    }

    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');

    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => {
                out.push('\\');
                backslashes += 1;
            }
            '"' => {
                out.push_str(&"\\".repeat(backslashes));
                backslashes = 0;
                out.push('\\');
                out.push('"');
            }
            _ => {
                backslashes = 0;
                out.push(ch);
            }
        }
    }

    // Обратные слэши прямо перед закрывающей кавычкой нужно удвоить.
    out.push_str(&"\\".repeat(backslashes));
    out.push('"');
    out
}

/// Команда для значения `Run`: путь к exe и флаг фонового запуска.
pub fn autostart_command(exe: &Path) -> String {
    format!(
        "{} --background",
        quote_windows_arg(&exe.to_string_lossy())
    )
}

/// Разбирает первый аргумент Windows-команды (путь к исполняемому файлу).
///
/// Поддерживает как кавычки, так и путь без пробелов. Возвращает `None`
/// для пустой команды.
pub fn parse_autostart_command(command: &str) -> Option<PathBuf> {
    let mut chars = command.chars().peekable();

    while matches!(chars.peek(), Some(ch) if ch.is_whitespace()) {
        chars.next();
    }

    let mut out = String::new();

    if matches!(chars.peek(), Some('"')) {
        chars.next();
        let mut backslashes = 0usize;

        loop {
            match chars.next() {
                None => {
                    // Незакрытая кавычка: считаем всю строку путём.
                    out.push_str(&"\\".repeat(backslashes));
                    break;
                }
                Some('"') => {
                    if backslashes % 2 == 0 {
                        // Настоящая закрывающая кавычка.
                        out.push_str(&"\\".repeat(backslashes / 2));
                        break;
                    }
                    out.push_str(&"\\".repeat(backslashes / 2));
                    out.push('"');
                    backslashes = 0;
                }
                Some('\\') => backslashes += 1,
                Some(ch) => {
                    out.push_str(&"\\".repeat(backslashes));
                    backslashes = 0;
                    out.push(ch);
                }
            }
        }
    } else {
        while let Some(&ch) = chars.peek() {
            if ch.is_whitespace() {
                break;
            }
            out.push(ch);
            chars.next();
        }
    }

    let out = out.trim();
    if out.is_empty() {
        None
    } else {
        Some(PathBuf::from(out))
    }
}

/// Преобразует UTF-16 буфер с завершающим нулём в `String`.
///
/// Используется для путей, полученных из `SHGetKnownFolderPath`: кириллица
/// и любые не-ASCII символы сохраняются без потерь.
pub fn utf16z_to_string(units: &[u16]) -> Option<String> {
    let end = units.iter().position(|&unit| unit == 0).unwrap_or(units.len());
    String::from_utf16(&units[..end]).ok()
}

/// Преобразует строку в UTF-16 с завершающим нулём.
pub fn to_utf16z(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Экранирует текст для вставки в XML Toast-уведомления.
pub fn toast_xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Собирает XML нативного Windows Toast для двух строк текста.
pub fn toast_xml(title: &str, body: &str) -> String {
    format!(
        "<toast><visual><binding template=\"ToastGeneric\">\
         <text>{}</text><text>{}</text>\
         </binding></visual></toast>",
        toast_xml_escape(title),
        toast_xml_escape(body)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autostart_command_quotes_paths_with_spaces() {
        let command = autostart_command(Path::new(
            r"C:\Program Files\Desktop Cleaner\desktop_cleaner.exe",
        ));
        assert_eq!(
            command,
            r#""C:\Program Files\Desktop Cleaner\desktop_cleaner.exe" --background"#
        );
    }

    #[test]
    fn autostart_command_keeps_simple_path_unquoted() {
        let command = autostart_command(Path::new(r"C:\Tools\desktop_cleaner.exe"));
        assert_eq!(command, r"C:\Tools\desktop_cleaner.exe --background");
    }

    #[test]
    fn autostart_command_preserves_cyrillic_path() {
        let command = autostart_command(Path::new(
            r"C:\Пользователи\Иван\Desktop Cleaner\desktop_cleaner.exe",
        ));
        assert!(command.contains("Иван"));
        assert!(command.starts_with('"'));
        assert!(command.ends_with("--background"));
    }

    #[test]
    fn parse_autostart_command_roundtrips_quoted_path() {
        let exe = Path::new(r"C:\Users\Иван\Program Files\desktop_cleaner.exe");
        let command = autostart_command(exe);
        assert_eq!(parse_autostart_command(&command).as_deref(), Some(exe));
    }

    #[test]
    fn parse_autostart_command_roundtrips_unquoted_path() {
        let exe = Path::new(r"C:\Tools\desktop_cleaner.exe");
        let command = autostart_command(exe);
        assert_eq!(parse_autostart_command(&command).as_deref(), Some(exe));
    }

    #[test]
    fn parse_autostart_command_skips_leading_spaces_and_arguments() {
        let parsed = parse_autostart_command(r#"   "C:\App\cleaner.exe" --background"#);
        assert_eq!(parsed.as_deref(), Some(Path::new(r"C:\App\cleaner.exe")));

        assert!(parse_autostart_command("   ").is_none());
    }

    #[test]
    fn quote_windows_arg_escapes_embedded_quotes_and_trailing_backslash() {
        assert_eq!(quote_windows_arg("plain"), "plain");
        assert_eq!(quote_windows_arg("a b"), "\"a b\"");
        assert_eq!(quote_windows_arg(r#"a"b"#), r#""a\"b""#);
        assert_eq!(quote_windows_arg("dir with space\\"), "\"dir with space\\\\\"");
    }

    #[test]
    fn utf16_roundtrip_handles_cyrillic_and_trailing_nul() {
        let units = to_utf16z(r"C:\Users\Иван\Рабочий стол");
        assert_eq!(
            utf16z_to_string(&units).as_deref(),
            Some(r"C:\Users\Иван\Рабочий стол")
        );
        assert_eq!(utf16z_to_string(&[0x41, 0x42, 0]), Some("AB".to_string()));
        assert_eq!(utf16z_to_string(&[0x41, 0x42]), Some("AB".to_string()));
    }

    #[test]
    fn toast_xml_escapes_markup() {
        let xml = toast_xml("Moved 3 items", r#"A&B <"test">"#);
        assert!(xml.contains("Moved 3 items"));
        assert!(xml.contains("A&amp;B &lt;&quot;test&quot;&gt;"));
        assert!(!xml.contains("A&B"));
        assert!(xml.contains("ToastGeneric"));
    }

    #[test]
    fn run_key_points_to_current_version() {
        assert!(RUN_KEY.contains(r"CurrentVersion\Run"));
        assert_eq!(RUN_VALUE_NAME, "DesktopCleaner");
    }
}
