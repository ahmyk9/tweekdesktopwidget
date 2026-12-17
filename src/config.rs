//! User settings, stored as TOML in %APPDATA%\TweekNotes\config.toml.
//! The API key is not here: it lives in Windows Credential Manager (see `keystore`).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const MIN_REFRESH: u32 = 5;
pub const MAX_REFRESH: u32 = 60;
/// One note: the widget never opens a second window.
pub const MAX_NOTES: usize = 1;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct WindowGeom {
    /// Physical pixels.
    pub x: i32,
    pub y: i32,
    /// Logical pixels.
    pub width: f32,
    pub height: f32,
}

/// Tweek's per-calendar task options. Followed from the Tweek app when it's installed
/// (see `tweek_local`); these are the widget's own values for when it isn't.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct TaskPrefs {
    /// Show unfinished tasks from the past week on today (display only).
    pub move_uncompleted: bool,
    /// Include recurring tasks in that.
    pub move_recurring: bool,
    /// Timed tasks first, in time order.
    pub sort_timed: bool,
    /// Done tasks sink to the bottom.
    pub sort_completed: bool,
    pub hide_completed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    /// Calendar to show; `None` means the account's default calendar.
    pub calendar_id: Option<String>,
    pub refresh_minutes: u32,
    pub theme: ThemeMode,
    pub launch_at_startup: bool,
    pub notes: Vec<WindowGeom>,
    pub hidden: bool,
    pub task_prefs: TaskPrefs,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            calendar_id: None,
            refresh_minutes: 10,
            theme: ThemeMode::Dark,
            launch_at_startup: false,
            notes: Vec::new(),
            hidden: false,
            task_prefs: TaskPrefs::default(),
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Self {
        let mut c: Config = std::fs::read_to_string(path)
            .ok()
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default();
        c.normalize();
        c
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let text = toml::to_string_pretty(self).map_err(std::io::Error::other)?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(tmp, path)
    }

    pub fn normalize(&mut self) {
        self.refresh_minutes = self.refresh_minutes.clamp(MIN_REFRESH, MAX_REFRESH);
        self.notes.truncate(MAX_NOTES);
        if self.calendar_id.as_deref() == Some("") {
            self.calendar_id = None;
        }
    }
}

/// %APPDATA%\TweekNotes, created if missing.
pub fn app_dir() -> PathBuf {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let dir = base.join("TweekNotes");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

pub fn config_path() -> PathBuf {
    app_dir().join("config.toml")
}

pub fn cache_path() -> PathBuf {
    app_dir().join("cache.json")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_configs_with_several_notes_load_one() {
        let g = WindowGeom { x: 10, y: 20, width: 380.0, height: 420.0 };
        let mut c = Config { notes: vec![g, g, g], ..Config::default() };
        c.normalize();
        assert_eq!(c.notes.len(), 1);
    }

    #[test]
    fn defaults_and_clamping() {
        let c: Config = toml::from_str("refresh_minutes = 1\ntheme = \"light\"").unwrap();
        let mut c2 = c.clone();
        c2.normalize();
        assert_eq!(c2.refresh_minutes, MIN_REFRESH);
        assert_eq!(c2.theme, ThemeMode::Light);
        let mut big = Config { refresh_minutes: 500, ..Default::default() };
        big.normalize();
        assert_eq!(big.refresh_minutes, MAX_REFRESH);
        assert_eq!(Config::default().refresh_minutes, 10);
        assert_eq!(Config::default().theme, ThemeMode::Dark);
    }

    #[test]
    fn round_trips_toml() {
        let c = Config {
            calendar_id: Some("cal1".into()),
            notes: vec![WindowGeom { x: 10, y: 20, width: 380.0, height: 420.0 }],
            ..Default::default()
        };
        let back: Config = toml::from_str(&toml::to_string_pretty(&c).unwrap()).unwrap();
        assert_eq!(back, c);
    }
}
