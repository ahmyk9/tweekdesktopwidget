//! Settings window: API key, calendar, refresh interval, theme, launch at startup,
//! and the locally estimated reads-today counter.

use std::cell::RefCell;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use slint_borderless_windows::{TitlebarSetup, WindowFrame};

use crate::app::{App, with_app};
use crate::config::ThemeMode;
use crate::{SettingsWindow, Theme};

struct Open {
    ui: SettingsWindow,
    frame: Option<WindowFrame<SettingsWindow>>,
    /// Calendar ids behind the combo box rows; row 0 is "Default calendar".
    calendar_ids: Vec<Option<String>>,
}

thread_local! {
    static SETTINGS: RefCell<Option<Open>> = const { RefCell::new(None) };
}

pub fn open() {
    let exists = SETTINGS.with(|s| {
        if let Some(o) = s.borrow().as_ref() {
            let _ = o.ui.show();
            true
        } else {
            false
        }
    });
    if exists {
        return;
    }
    let ui = SettingsWindow::new().expect("settings window");
    wire(&ui);
    with_app(|a| {
        let dark = a.config().theme == ThemeMode::Dark;
        ui.global::<Theme>().set_dark(dark);
        ui.set_dark(dark);
        ui.set_refresh_minutes(a.config().refresh_minutes as i32);
        ui.set_launch_at_startup(crate::autostart::is_enabled());
        a.load_calendars();
    });
    let _ = ui.show();
    let frame = ui.as_weak().setup_borderless().ok();
    SETTINGS.with(|s| *s.borrow_mut() = Some(Open { ui, frame, calendar_ids: vec![None] }));
    with_app(|a| {
        calendars_loaded(a);
        reads_changed(a);
        prefs_changed(a);
    });
}

/// Show the task options in effect (and whether they follow the Tweek app).
pub fn prefs_changed(app: &App) {
    SETTINGS.with(|s| {
        if let Some(o) = s.borrow().as_ref() {
            let (p, synced) = app.task_prefs();
            o.ui.set_prefs_synced(synced);
            o.ui.set_move_uncompleted(p.move_uncompleted);
            o.ui.set_move_recurring(p.move_recurring);
            o.ui.set_sort_timed(p.sort_timed);
            o.ui.set_sort_completed(p.sort_completed);
            o.ui.set_hide_completed(p.hide_completed);
        }
    });
}

fn wire(ui: &SettingsWindow) {
    ui.on_drag(|| {
        SETTINGS.with(|s| {
            if let Some(f) = s.borrow().as_ref().and_then(|o| o.frame.clone()) {
                f.drag();
            }
        })
    });
    ui.on_close(close);
    ui.on_save_key(|key| {
        let key = key.trim().to_string();
        if key.is_empty() {
            return;
        }
        with_app(|a| {
            a.set_key(Some(key));
            refresh_key_state(a, "Key saved to Windows Credential Manager.");
        });
    });
    ui.on_remove_key(|| {
        with_app(|a| {
            a.set_key(None);
            refresh_key_state(a, "Key removed.");
        });
    });
    ui.on_save(|| {
        let values = SETTINGS.with(|s| {
            s.borrow().as_ref().map(|o| {
                let idx = o.ui.get_calendar_index().max(0) as usize;
                (
                    o.calendar_ids.get(idx).cloned().flatten(),
                    o.ui.get_refresh_minutes(),
                    o.ui.get_dark(),
                    o.ui.get_launch_at_startup(),
                    (!o.ui.get_prefs_synced()).then(|| crate::config::TaskPrefs {
                        move_uncompleted: o.ui.get_move_uncompleted(),
                        move_recurring: o.ui.get_move_recurring(),
                        sort_timed: o.ui.get_sort_timed(),
                        sort_completed: o.ui.get_sort_completed(),
                        hide_completed: o.ui.get_hide_completed(),
                    }),
                )
            })
        });
        let Some((calendar_id, refresh, dark, startup, prefs)) = values else { return };
        if startup != crate::autostart::is_enabled() {
            if let Err(e) = crate::autostart::set_enabled(startup) {
                eprintln!("tweekwidget: autostart: {e}");
            }
        }
        with_app(|a| {
            let mut cfg = a.config().clone();
            cfg.calendar_id = calendar_id;
            cfg.refresh_minutes = refresh.clamp(5, 60) as u32;
            cfg.theme = if dark { ThemeMode::Dark } else { ThemeMode::Light };
            cfg.launch_at_startup = startup;
            if let Some(p) = prefs {
                cfg.task_prefs = p;
            }
            a.apply_settings(cfg);
        });
        crate::tray::refresh_labels();
        close();
    });
}

fn close() {
    // hide first, drop on the next turn: the window can't be dropped inside its own callback
    SETTINGS.with(|s| {
        if let Some(o) = s.borrow().as_ref() {
            let _ = o.ui.hide();
        }
    });
    slint::Timer::single_shot(std::time::Duration::ZERO, || {
        SETTINGS.with(|s| s.borrow_mut().take());
    });
}

fn refresh_key_state(app: &App, status: &str) {
    SETTINGS.with(|s| {
        if let Some(o) = s.borrow().as_ref() {
            o.ui.set_has_key(app.has_key());
            o.ui.set_key_status(status.into());
        }
    });
}

/// Called whenever `GET /calendars` returns.
pub fn calendars_loaded(app: &App) {
    SETTINGS.with(|s| {
        let mut s = s.borrow_mut();
        let Some(o) = s.as_mut() else { return };
        let mut names: Vec<SharedString> = vec!["Default calendar".into()];
        let mut ids = vec![None];
        for c in app.calendars() {
            let label = if c.is_default { format!("{} (default)", c.name) } else { c.name.clone() };
            names.push(label.into());
            ids.push(Some(c.id.clone()));
        }
        let selected = app
            .config()
            .calendar_id
            .as_ref()
            .and_then(|id| ids.iter().position(|i| i.as_ref() == Some(id)))
            .unwrap_or(0);
        o.ui.set_calendars(ModelRc::new(VecModel::from(names)));
        o.ui.set_calendar_index(selected as i32);
        o.ui.set_has_key(app.has_key());
        o.calendar_ids = ids;
    });
}

pub fn reads_changed(app: &App) {
    SETTINGS.with(|s| {
        if let Some(o) = s.borrow().as_ref() {
            o.ui.set_reads_today(app.reads_today().to_string().into());
        }
    });
}
