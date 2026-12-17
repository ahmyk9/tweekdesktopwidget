fn main() {
    slint_build::compile("ui/app.slint").expect("compile Slint UI");

    // exe icon + version info (shows in Explorer, Start Menu, Task Manager)
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "Tweek Notes");
        res.set("FileDescription", "Tweek Notes");
        res.compile().expect("embed Windows resources");
    }
}
