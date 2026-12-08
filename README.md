<p align="center">
  <a href="#english">English</a>
  &nbsp;·&nbsp;
  <a href="#русский">Русский</a>
</p>

<a name="english"></a>

<p align="center">
  <img src="banner.png" alt="Desktop Cleaner — Quiet desktop cleanup" width="100%">
</p>

<p align="center">
  Lightweight, native desktop utility written in Rust that keeps your Desktop clean automatically without draining RAM or battery. Available for macOS and Windows 10/11.
</p>

<p align="center">
  <a href="https://github.com/mrpixoff/desktop-cleaner/releases/latest"><img src="https://img.shields.io/github/v/release/mrpixoff/desktop-cleaner?style=flat-square&color=B6F05A&label=release" alt="Latest release"></a>
  <img src="https://img.shields.io/badge/macOS-11%2B-1F2126?style=flat-square&logo=apple&logoColor=white" alt="macOS 11+">
  <img src="https://img.shields.io/badge/Windows-10%2F11-1F2126?style=flat-square&logo=windows&logoColor=white" alt="Windows 10/11">
  <img src="https://img.shields.io/badge/Rust-native-1F2126?style=flat-square&logo=rust&logoColor=B6F05A" alt="Native Rust">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-1F2126?style=flat-square" alt="MIT license"></a>
</p>

## Why Desktop Cleaner?

Most file organizers are heavy Electron apps that sit in your Dock or taskbar and eat memory. Desktop Cleaner is a native Rust app (`egui` + `FSEvents`/`ReadDirectoryChangesW`) built to stay small, predictable, and out of the way.

- **Zero idle overhead:** Once you save your rules, the settings window closes and unloads from memory. Only a tiny background watcher (~15 MB RAM) remains active via macOS `FSEvents` or the Windows `ReadDirectoryChangesW` API.
- **Native autostart:** Enable or disable launch at login directly from Settings or the tray menu. On macOS the toggle is backed by a LaunchAgent; on Windows by the `HKCU\...\Run` registry key. Both stay in sync with the real system state.
- **Native paths:** On Windows the Desktop, Downloads, Documents and Pictures folders are resolved through `SHGetKnownFolderPath`, so moved or localized (including Cyrillic) user folders work correctly.
- **Smart rule priority:** Exceptions always win. Choose whether to clear everything, keep only folders, remove only screenshots (with full macOS Unicode NFD support), or target specific file extensions.
- **Flexible scheduling:** Clean up immediately (with a short debounce after new files appear), every N minutes, or once a day at a set time.
- **Reliable daily cleanup:** Daily schedules catch up after sleep or a late app launch, and wake-from-sleep is detected so cleanup runs when your Mac becomes active again.
- **Safe archiving & one-click Undo:** Files are moved into organized date or category folders (`Images`, `Documents`, `Archives`, `Other`) instead of being deleted. Restore the last batch with one click—existing files are never overwritten.
- **Auto-expiring quarantine:** Optionally move archived files older than 3, 5, 7, or 30 days to the system Trash/Recycle Bin automatically.
- **Archive protection:** The archive folder cannot be the Desktop or be moved into itself, preventing recursive archive loops.
- **Stability hardening:** Config and journal writes are atomic, cleanup and Undo are serialized across processes, incomplete browser downloads are ignored, and cross-device moves are verified before removing the source.
- **Multiple tracked folders:** Clean the Desktop, Downloads, or any folder you add, all in one pass with a single one-click Undo.
- **Finder grid alignment:** On macOS, after moving files Desktop Cleaner asks Finder to clean up Desktop icons so no awkward gaps remain.
- **English and Russian UI:** The interface switches between English and Russian, detects the system language on first launch, and migrates untouched legacy screenshot prefixes when you change languages.

## Installation

### macOS

1. Go to the [Releases](../../releases) page and download `DesktopCleaner-macOS-AppleSilicon.dmg`.
2. Open the disk image and drag **Desktop Cleaner.app** into your `/Applications` folder.
3. Launch the app. On first run, macOS will ask for permission to access your Desktop folder—click **Allow**.
4. Optionally enable **Launch at Login** in Settings or from the tray menu.

> Since the app is self-signed, if macOS says the developer cannot be verified, right-click the app in Applications and select **Open**, or run `xattr -cr "/Applications/Desktop Cleaner.app"` in Terminal.

### Windows 10/11

1. Go to the [Releases](../../releases) page and download either `DesktopCleaner-Windows-x64.zip` (portable) or the `.msi` installer.
2. For the portable build, unpack the archive anywhere and run `desktop_cleaner.exe`. The app lives in the notification area (system tray) and has no separate console window.
3. For the installer, run the `.msi`, follow the wizard, then launch **Desktop Cleaner** from the Start menu.
4. Optionally enable **Launch at Login** in Settings or from the tray menu.

> Windows SmartScreen may warn about an unsigned build. Click **More info → Run anyway**, or right-click the file and choose **Properties → Unblock**.

## Building from Source

### macOS

Requires the Rust toolchain (`cargo`) on macOS:

```bash
git clone https://github.com/mrpixoff/desktop-cleaner.git
cd desktop-cleaner
./build_app.sh
```

This compiles the release binary, generates the application bundle with `LSUIElement` enabled (menu bar only, no Dock icon), and installs it to `/Applications/Desktop Cleaner.app`.

### Windows

Requires the Rust toolchain with the MSVC target and Visual Studio Build Tools:

```powershell
git clone https://github.com/mrpixoff/desktop-cleaner.git
cd desktop-cleaner
rustup target add x86_64-pc-windows-msvc
cargo build --release --target x86_64-pc-windows-msvc
```

The binary appears in `target\x86_64-pc-windows-msvc\release\desktop_cleaner.exe`. The `.exe` embeds the application icon and version resources, and is built with the Windows subsystem so no console window is shown.

CI builds for both `x86_64-pc-windows-msvc` and, when the toolchain is available, `aarch64-pc-windows-msvc` (see `.github/workflows/build-windows.yml`). Windows tests can be run with `cargo test --target x86_64-pc-windows-msvc`.

## Data & Configuration

All settings and undo history are stored locally in standard application support paths.

**macOS:**

- Configuration: `~/Library/Application Support/DesktopCleaner/config.json`
- Move history (Undo): `~/Library/Application Support/DesktopCleaner/journal.json`
- LaunchAgent: `~/Library/LaunchAgents/com.local.desktopcleaner.plist`

**Windows:**

- Configuration: `%APPDATA%\DesktopCleaner\config.json`
- Move history (Undo): `%APPDATA%\DesktopCleaner\journal.json`
- Autostart: `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`

## License

MIT

---

<a name="русский"></a>

<p align="center">
  <img src="banner-ru.png" alt="Desktop Cleaner — Тихая уборка рабочего стола" width="100%">
</p>

<p align="center">
  Лёгкая нативная утилита на Rust для macOS и Windows 10/11, которая автоматически поддерживает порядок на Рабочем столе, не нагружая память и батарею.
</p>

## Почему Desktop Cleaner?

Большинство «очистителей рабочего стола» — тяжёлые Electron-приложения, которые висят в Dock или на панели задач и съедают сотни мегабайт памяти. Desktop Cleaner — нативное Rust-приложение (`egui` + `FSEvents`/`ReadDirectoryChangesW`), которое остаётся лёгким и незаметным.

- **Нулевые накладные расходы в фоне:** после сохранения настроек окно закрывается и выгружается из памяти. В фоне остаётся только маленький наблюдатель (~15 МБ ОЗУ) на macOS `FSEvents` или Windows `ReadDirectoryChangesW`.
- **Нативный автозапуск:** включайте и выключайте автозапуск прямо в настройках или из меню трея. На macOS переключатель работает через LaunchAgent, на Windows — через ключ реестра `HKCU\...\Run`. Оба варианта синхронизируются с реальным состоянием системы.
- **Нативные пути:** на Windows папки Рабочего стола, Загрузок, Документов и Изображений определяются через `SHGetKnownFolderPath`, поэтому перемещённые и локализованные (включая кириллические) папки пользователя работают корректно.
- **Умные приоритеты правил:** исключения всегда важнее. Можно убирать всё, оставлять только папки, переносить только скриншоты (с полной поддержкой Unicode NFD в macOS) или выбирать конкретные расширения файлов.
- **Гибкое расписание:** уборка сразу после появления файлов (с коротким debounce), каждые N минут или ежедневно в заданное время.
- **Надёжная ежедневная уборка:** ежедневное расписание догоняется после сна или позднего запуска приложения, а после пробуждения Mac очистка запускается, когда система снова активна.
- **Безопасный архив и Undo в один клик:** файлы переносятся в архив по дате или категориям (`Images`, `Documents`, `Archives`, `Other`), а не удаляются. Последнюю пачку можно вернуть одним кликом — существующие файлы никогда не перезаписываются.
- **Автокарантин по сроку:** при желании файлы старше 3, 5, 7 или 30 дней можно автоматически отправлять в системную Корзину.
- **Защита архива:** папка архива не может совпадать с Рабочим столом или перемещаться сама в себя — это исключает зацикливание.
- **Повышенная стабильность:** конфиг и журнал записываются атомарно, уборка и Undo сериализуются между процессами, недокачанные файлы браузеров игнорируются, а перенос между дисками проверяется перед удалением исходника.
- **Несколько отслеживаемых папок:** можно чистить Рабочий стол, Загрузки или любые добавленные папки за один проход с общим Undo.
- **Выравнивание иконок Finder:** на macOS после переноса файлов Desktop Cleaner просит Finder выровнять иконки, чтобы на Рабочем столе не оставалось пустых «дыр».
- **Интерфейс на английском и русском:** язык переключается в настройках и определяется по системе при первом запуске, а неизменённые старые префиксы скриншотов автоматически мигрируют при смене языка.

## Установка

### macOS

1. Откройте страницу [Releases](../../releases) и скачайте `DesktopCleaner-macOS-AppleSilicon.dmg`.
2. Откройте образ диска и перетащите **Desktop Cleaner.app** в папку `/Applications`.
3. Запустите приложение. При первом запуске macOS попросит доступ к папке Рабочего стола — нажмите **Allow**.
4. При желании включите **«Запускать при входе в систему»** в настройках или через меню трея.

> Так как приложение самоподписанное, macOS может сообщить, что разработчик не проверен. Нажмите правой кнопкой на приложение в Applications и выберите **Open**, либо выполните в Terminal: `xattr -cr "/Applications/Desktop Cleaner.app"`.

### Windows 10/11

1. Откройте страницу [Releases](../../releases) и скачайте `DesktopCleaner-Windows-x64.zip` (portable) или `.msi`-установщик.
2. Для portable-версии распакуйте архив в любую папку и запустите `desktop_cleaner.exe`. Приложение живёт в области уведомлений (системном трее) и не открывает консольное окно.
3. Для установщика запустите `.msi`, пройдите мастер и запустите **Desktop Cleaner** из меню «Пуск».
4. При желании включите **«Запускать при входе в систему»** в настройках или через меню трея.

> Windows SmartScreen может предупредить о неподписанной сборке. Нажмите **Подробнее → Выполнить в любом случае** либо откройте свойства файла и снимите блокировку.

## Сборка из исходников

### macOS

Нужен Rust toolchain (`cargo`) на macOS:

```bash
git clone https://github.com/mrpixoff/desktop-cleaner.git
cd desktop-cleaner
./build_app.sh
```

Скрипт собирает release-бинарник, создаёт `.app`-бандл с `LSUIElement` (только меню-бар, без иконки в Dock) и устанавливает его в `/Applications/Desktop Cleaner.app`.

### Windows

Нужен Rust toolchain с MSVC-таргетом и Visual Studio Build Tools:

```powershell
git clone https://github.com/mrpixoff/desktop-cleaner.git
cd desktop-cleaner
rustup target add x86_64-pc-windows-msvc
cargo build --release --target x86_64-pc-windows-msvc
```

Бинарник появится в `target\x86_64-pc-windows-msvc\release\desktop_cleaner.exe`. В `.exe` встроены иконка и версия, а сборка использует Windows-подсистему, поэтому консольное окно не показывается.

CI собирает `x86_64-pc-windows-msvc` и, если доступен toolchain, `aarch64-pc-windows-msvc` (см. `.github/workflows/build-windows.yml`). Windows-тесты запускаются командой `cargo test --target x86_64-pc-windows-msvc`.

## Данные и конфигурация

Настройки и история Undo хранятся локально в стандартных папках приложения.

**macOS:**

- Конфигурация: `~/Library/Application Support/DesktopCleaner/config.json`
- История перемещений (Undo): `~/Library/Application Support/DesktopCleaner/journal.json`
- LaunchAgent: `~/Library/LaunchAgents/com.local.desktopcleaner.plist`

**Windows:**

- Конфигурация: `%APPDATA%\DesktopCleaner\config.json`
- История перемещений (Undo): `%APPDATA%\DesktopCleaner\journal.json`
- Автозапуск: `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`

## Лицензия

MIT
