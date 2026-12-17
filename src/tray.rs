//! Notification-area icon: show/hide, new note, refresh, settings, startup, quit.

use std::cell::RefCell;

use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::app::with_app;

const ICON_RGBA: &[u8] = include_bytes!("../assets/tray32.rgba");

struct Tray {
    _icon: TrayIcon,
    show_hide: MenuItem,
    new_note: MenuItem,
    refresh: MenuItem,
    settings: MenuItem,
    startup: CheckMenuItem,
    quit: MenuItem,
}

thread_local! {
    static TRAY: RefCell<Option<Tray>> = const { RefCell::new(None) };
}

pub fn install() -> Result<(), String> {
    let show_hide = MenuItem::new("Hide notes", true, None);
    let new_note = MenuItem::new("New note", true, None);
    let refresh = MenuItem::new("Refresh now", true, None);
    let settings = MenuItem::new("Settings…", true, None);
    let startup = CheckMenuItem::new("Launch at startup", true, crate::autostart::is_enabled(), None);
    let quit = MenuItem::new("Quit", true, None);

    let menu = Menu::new();
    menu.append_items(&[
        &show_hide,
        &new_note,
        &PredefinedMenuItem::separator(),
        &refresh,
        &settings,
        &startup,
        &PredefinedMenuItem::separator(),
        &quit,
    ])
    .map_err(|e| e.to_string())?;

    let icon = Icon::from_rgba(ICON_RGBA.to_vec(), 32, 32).map_err(|e| e.to_string())?;
    let tray = TrayIconBuilder::new()
        .with_tooltip("Tweek Notes")
        .with_icon(icon)
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .build()
        .map_err(|e| e.to_string())?;

    MenuEvent::set_event_handler(Some(std::sync::Arc::new(|ev: MenuEvent| {
        let id = ev.id;
        let _ = slint::invoke_from_event_loop(move || on_menu(id));
    })));
    TrayIconEvent::set_event_handler(Some(|ev: TrayIconEvent| {
        if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = ev {
            let _ = slint::invoke_from_event_loop(|| {
                with_app(|a| a.set_hidden(!a.is_hidden()));
                refresh_labels();
            });
        }
    }));

    TRAY.with(|t| {
        *t.borrow_mut() = Some(Tray { _icon: tray, show_hide, new_note, refresh, settings, startup, quit })
    });
    refresh_labels();
    Ok(())
}

/// Keep menu text in step with the app (hidden state, note count, startup flag).
pub fn refresh_labels() {
    let (hidden, notes) = with_app(|a| (a.is_hidden(), a.note_count())).unwrap_or((false, 1));
    TRAY.with(|t| {
        if let Some(t) = t.borrow().as_ref() {
            t.show_hide.set_text(if hidden { "Show notes" } else { "Hide notes" });
            t.new_note.set_enabled(notes < crate::config::MAX_NOTES);
            t.startup.set_checked(crate::autostart::is_enabled());
        }
    });
}

fn on_menu(id: MenuId) {
    #[derive(PartialEq)]
    enum Action {
        ShowHide,
        NewNote,
        Refresh,
        Settings,
        Startup,
        Quit,
        None,
    }
    let action = TRAY.with(|t| {
        let t = t.borrow();
        let Some(t) = t.as_ref() else { return Action::None };
        if id == *t.show_hide.id() {
            Action::ShowHide
        } else if id == *t.new_note.id() {
            Action::NewNote
        } else if id == *t.refresh.id() {
            Action::Refresh
        } else if id == *t.settings.id() {
            Action::Settings
        } else if id == *t.startup.id() {
            Action::Startup
        } else if id == *t.quit.id() {
            Action::Quit
        } else {
            Action::None
        }
    });
    match action {
        Action::ShowHide => {
            with_app(|a| a.set_hidden(!a.is_hidden()));
        }
        Action::NewNote => {
            with_app(|a| a.new_note());
        }
        Action::Refresh => {
            with_app(|a| a.refresh_now());
        }
        Action::Settings => crate::settings::open(),
        Action::Startup => {
            let enable = !crate::autostart::is_enabled();
            if let Err(e) = crate::autostart::set_enabled(enable) {
                eprintln!("tweekwidget: autostart: {e}");
            }
            with_app(|a| a.set_launch_at_startup(enable));
        }
        Action::Quit => {
            crate::app::shutdown();
            let _ = slint::quit_event_loop();
        }
        Action::None => {}
    }
    refresh_labels();
}
