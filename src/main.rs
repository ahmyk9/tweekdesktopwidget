#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod app;
mod autostart;
mod cache;
mod config;
mod dates;
mod keystore;
mod model;
mod settings;
mod tray;
mod tweek_local;
mod win32;
mod worker;

slint::include_modules!();

fn main() {
    // One widget at a time (autostart + a manual launch would otherwise double up).
    // Launching again (Start Menu, desktop shortcut) toggles the running widget's notes
    // between on top of everything and back where they were.
    let Some(_instance) = win32::single_instance() else {
        win32::signal_running_instance();
        return;
    };
    win32::listen_for_activation(|| {
        let _ = slint::invoke_from_event_loop(|| {
            app::with_app(|a| a.toggle_raised());
            tray::refresh_labels();
        });
    });

    slint::BackendSelector::new()
        .backend_name("winit".into())
        .select()
        .expect("winit backend");

    let tx = worker::spawn(|ev| {
        let _ = slint::invoke_from_event_loop(move || app::handle_event(ev));
    });
    app::start(tx);
    if let Err(e) = tray::install() {
        eprintln!("tweekwidget: tray icon failed: {e}");
    }
    slint::run_event_loop_until_quit().expect("event loop");
    app::shutdown();
}
