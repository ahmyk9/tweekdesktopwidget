#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod app;
mod autostart;
mod cache;
mod config;
mod dates;
mod keystore;
mod leveldb;
mod local_tasks;
mod model;
mod settings;
mod tray;
mod tweek_local;
mod win32;
mod worker;

slint::include_modules!();

fn main() {
    // One widget at a time (autostart + a manual launch would otherwise double up).
    let Some(_instance) = win32::single_instance() else { return };

    slint::BackendSelector::new()
        .backend_name("winit".into())
        // no taskbar button for any of our windows, from the moment they're created
        // (the note opens before the event loop runs, when its window doesn't exist yet)
        .with_winit_window_attributes_hook(|attrs| {
            use slint::winit_030::winit::platform::windows::WindowAttributesExtWindows;
            attrs.with_skip_taskbar(true)
        })
        .select()
        .expect("winit backend");

    let tx = worker::spawn(|ev| {
        let _ = slint::invoke_from_event_loop(move || app::handle_event(ev));
    });
    app::start(tx);
    // edits in the Tweek app (or synced to it) show up here within seconds
    tweek_local::watch(|| {
        let _ = slint::invoke_from_event_loop(|| {
            app::with_app(|a| a.tweek_changed());
        });
    });
    if let Err(e) = tray::install() {
        eprintln!("tweekwidget: tray icon failed: {e}");
    }
    slint::run_event_loop_until_quit().expect("event loop");
    app::shutdown();
}
