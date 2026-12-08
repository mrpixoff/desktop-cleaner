//! Встраивает иконку и версию в `.exe` при сборке под Windows.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/icon.ico");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let mut res = winresource::WindowsResource::new();
    res.set_icon("assets/icon.ico");
    res.set("ProductName", "Desktop Cleaner");
    res.set("FileDescription", "Desktop Cleaner");
    res.set(
        "LegalCopyright",
        "MIT License. https://github.com/mrpixoff/desktop-cleaner",
    );
    if let Err(err) = res.compile() {
        // Не валим сборку из-за ресурсов: бинарник без иконки всё равно рабочий.
        println!("cargo:warning=не удалось встроить ресурсы Windows: {err}");
    }
}
