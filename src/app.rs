//! UI-thread controller: owns the note windows, the cache and the config, and turns
//! worker events into UI updates. Everything here runs on the Slint event loop.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use chrono::{Days, NaiveDate};
use serde_json::{Map, Value, json};
use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
use slint::{Color, ComponentHandle, ModelRc, Timer, TimerMode, VecModel};
use slint_borderless_windows::{TitlebarSetup, WindowFrame};

use crate::api::{self, ApiError};
use crate::cache::{Cache, FRESH_SECS};
use crate::config::{self, Config, MAX_NOTES, TaskPrefs, ThemeMode, WindowGeom};
use crate::dates::{self, someday, today};
use crate::keystore;
use crate::model::{Calendar, Task, UpdateType, builtin_color, contrast_text, parse_hex};
use crate::local_tasks::LocalTasks;
use crate::tweek_local::LocalTweek;

/// "Move uncompleted tasks" looks this many days back.
const CARRY_DAYS: u64 = 7;
/// After a write, how long the API's answer for that day wins over the local data.
const WRITE_HOLD: Duration = Duration::from_secs(20);
/// The past week is refetched at most this often (it rarely changes).
const CARRY_TTL: i64 = 60 * 60;
use crate::worker::{self, Cmd, Ev, WriteCtx, WriteKind};
use crate::{NoteWindow, TaskRow, Theme};

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Run `f` with the app state. Returns `None` if the app isn't running (or on re-entry).
pub fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|cell| match cell.try_borrow_mut() {
        Ok(mut guard) => guard.as_mut().map(f),
        Err(_) => {
            eprintln!("tweekwidget: app state re-entered; call deferred");
            None
        }
    })
}

/// Run `f` on the next event-loop turn, outside any current borrow.
fn later(f: impl FnOnce(&mut App) + 'static) {
    Timer::single_shot(Duration::ZERO, move || {
        with_app(f);
    });
}

pub fn handle_event(ev: Ev) {
    with_app(|a| a.on_event(ev));
}

fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reason {
    Launch,
    Navigate,
    Focus,
    Poll,
    AfterWrite,
    Manual,
    /// The Tweek app just saved a task change (its own edit or one synced from the cloud).
    Live,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum BannerKind {
    Unauthorized,
    RateLimited,
    Info,
}

#[derive(Debug, Clone)]
struct Banner {
    kind: BannerKind,
    text: String,
}

struct Detail {
    task_id: String,
    day: NaiveDate,
    new_day: NaiveDate,
}

struct Note {
    id: u32,
    ui: NoteWindow,
    frame: Option<WindowFrame<NoteWindow>>,
    /// The day shown, or `someday()` while showing a someday list.
    day: NaiveDate,
    /// Which someday list (index into the calendar's lists) the note shows or last showed.
    list: usize,
    detail: Option<Detail>,
}

pub struct App {
    cfg: Config,
    cache: Cache,
    tx: worker::Sender,
    tz: String,
    has_key: bool,
    show_key_prompt: bool,
    calendars: Vec<Calendar>,
    calendar: Option<String>,
    notes: Vec<Note>,
    next_note_id: u32,
    hidden: bool,
    banner: Option<Banner>,
    /// Set after a 401/429: no automatic fetches until a manual refresh or a new key.
    paused: bool,
    /// Optimistic done state: task id -> (value shown, writes in flight).
    pending_done: HashMap<String, (bool, u32)>,
    in_flight: HashSet<(String, NaiveDate)>,
    refetch_days: HashSet<NaiveDate>,
    last_focus_refresh: Option<Instant>,
    last_today: NaiveDate,
    next_tmp: u64,
    /// Settings read from the Tweek desktop app (`None` = not installed / nothing found).
    local: Option<LocalTweek>,
    local_reading: bool,
    last_local_read: Option<Instant>,
    /// Tasks read from the Tweek desktop app's local data: shown instead of API
    /// fetches while the app runs (it keeps that data in sync).
    local_tasks: Option<std::sync::Arc<LocalTasks>>,
    /// Days we just wrote to: the API's answer is shown until Tweek has synced.
    write_hold: HashMap<NaiveDate, Instant>,
    carry_in_flight: bool,
    colors_loaded: bool,
    last_live: Option<Instant>,
    live_timer: Timer,
    poll_timer: Timer,
    tick_timer: Timer,
    refetch_timer: Timer,
    geom_timer: Timer,
}

pub fn start(tx: worker::Sender) {
    let cfg = Config::load(&config::config_path());
    let cache = Cache::load(&config::cache_path());
    let key = keystore::load();
    if let Some(k) = &key {
        let _ = tx.send(Cmd::SetKey(Some(k.clone())));
    }
    let calendar = cfg.calendar_id.clone().or_else(|| cache.default_calendar.clone());
    let calendars = cache.calendars.clone();
    let app = App {
        hidden: false,
        cfg,
        cache,
        tx,
        tz: dates::local_timezone(),
        has_key: key.is_some(),
        show_key_prompt: false,
        calendars,
        calendar,
        notes: Vec::new(),
        next_note_id: 1,
        banner: None,
        paused: false,
        pending_done: HashMap::new(),
        in_flight: HashSet::new(),
        refetch_days: HashSet::new(),
        last_focus_refresh: None,
        last_today: today(),
        next_tmp: 1,
        local: None,
        local_reading: false,
        last_local_read: None,
        local_tasks: None,
        write_hold: HashMap::new(),
        carry_in_flight: false,
        colors_loaded: false,
        last_live: None,
        live_timer: Timer::default(),
        poll_timer: Timer::default(),
        tick_timer: Timer::default(),
        refetch_timer: Timer::default(),
        geom_timer: Timer::default(),
    };
    APP.with(|c| *c.borrow_mut() = Some(app));
    with_app(|a| {
        let geoms: Vec<Option<WindowGeom>> = if a.cfg.notes.is_empty() {
            vec![None]
        } else {
            a.cfg.notes.iter().copied().map(Some).collect()
        };
        for g in geoms {
            a.open_note(g);
        }
        a.restart_poll_timer();
        a.tick_timer.start(TimerMode::Repeated, Duration::from_secs(30), || {
            with_app(|a| a.tick());
        });
        a.refresh_local(true);
        // calendars carry the someday lists and names: refresh them once per launch
        if a.has_key && a.calendar.is_some() {
            a.send(Cmd::Calendars);
        }
        a.kick_off(Reason::Launch);
    });
    // debug builds only: open a view at launch, for checking the UI without clicking
    #[cfg(debug_assertions)]
    match std::env::var("TWEEKNOTES_DEBUG_VIEW").as_deref() {
        Ok("someday") => later(|a| {
            if let Some(id) = a.notes.first().map(|n| n.id) {
                a.toggle_someday(id);
            }
        }),
        Ok("settings") => Timer::single_shot(Duration::ZERO, crate::settings::open),
        _ => {}
    }
}

pub fn shutdown() {
    with_app(|a| {
        a.save_geoms();
        a.save_cache();
    });
}

impl App {
    fn send(&self, cmd: Cmd) {
        #[cfg(debug_assertions)]
        eprintln!("[api] {}", format!("{cmd:?}").split([' ', '{', '(']).next().unwrap_or_default());
        let _ = self.tx.send(cmd);
    }

    fn save_cache(&mut self) {
        self.cache.prune(today());
        if let Err(e) = self.cache.save(&config::cache_path()) {
            eprintln!("tweekwidget: saving cache failed: {e}");
        }
    }

    fn save_config(&self) {
        if let Err(e) = self.cfg.save(&config::config_path()) {
            eprintln!("tweekwidget: saving config failed: {e}");
        }
    }

    // ---- windows -------------------------------------------------------------------

    fn default_geom(&self) -> WindowGeom {
        let (_l, top, right, _b) = crate::win32::work_area();
        let scale = crate::win32::system_scale();
        let n = self.notes.len() as i32;
        let (w, h) = (380.0_f32, 430.0_f32);
        WindowGeom {
            x: right - ((w + 24.0) * scale) as i32 - n * (40.0 * scale) as i32,
            y: top + (24.0 * scale) as i32 + n * (40.0 * scale) as i32,
            width: w,
            height: h,
        }
    }

    pub fn open_note(&mut self, geom: Option<WindowGeom>) {
        if self.notes.len() >= MAX_NOTES {
            return;
        }
        let ui = NoteWindow::new().expect("create note window");
        ui.global::<Theme>().set_dark(self.cfg.theme == ThemeMode::Dark);
        let id = self.next_note_id;
        self.next_note_id += 1;
        wire_note(&ui, id);

        let geom = geom.map(crate::win32::clamp_to_screen).unwrap_or_else(|| self.default_geom());
        ui.window().set_size(slint::LogicalSize::new(geom.width, geom.height));
        ui.window().set_position(slint::PhysicalPosition::new(geom.x, geom.y));
        let mut frame = None;
        if !self.hidden {
            ui.show().expect("show note window");
            frame = ui.as_weak().setup_borderless().ok();
            crate::win32::make_tool_window(ui.window());
            crate::win32::set_border(ui.window(), self.cfg.theme == ThemeMode::Dark);
        }
        ui.window().on_winit_window_event(move |_w, ev| {
            match ev {
                WindowEvent::Focused(true) => later(move |a| a.on_focus(id)),
                WindowEvent::Moved(_) | WindowEvent::Resized(_) => later(|a| a.geom_changed()),
                _ => {}
            }
            EventResult::Propagate
        });
        self.notes.push(Note { id, ui, frame, day: today(), list: 0, detail: None });
        if let Some(n) = self.notes.last() {
            self.render(n);
        }
    }

    fn note(&self, id: u32) -> Option<&Note> {
        self.notes.iter().find(|n| n.id == id)
    }

    fn note_mut(&mut self, id: u32) -> Option<&mut Note> {
        self.notes.iter_mut().find(|n| n.id == id)
    }

    pub fn drag(&self, id: u32) {
        if let Some(f) = self.note(id).and_then(|n| n.frame.as_ref()) {
            f.drag();
        }
    }

    fn geom_changed(&mut self) {
        self.geom_timer.start(TimerMode::SingleShot, Duration::from_millis(1500), || {
            with_app(|a| a.save_geoms());
        });
    }

    fn save_geoms(&mut self) {
        if self.hidden || self.notes.is_empty() {
            return;
        }
        self.cfg.notes = self
            .notes
            .iter()
            .map(|n| {
                let w = n.ui.window();
                let pos = w.position();
                let size = w.size().to_logical(w.scale_factor());
                WindowGeom { x: pos.x, y: pos.y, width: size.width, height: size.height }
            })
            .collect();
        self.save_config();
    }

    // ---- fetching ------------------------------------------------------------------

    fn visible_days(&self) -> Vec<NaiveDate> {
        let mut days: Vec<NaiveDate> = self.notes.iter().map(|n| n.day).collect();
        days.sort();
        days.dedup();
        days
    }

    fn kick_off(&mut self, reason: Reason) {
        if !self.has_key {
            return;
        }
        if self.calendar.is_none() {
            self.send(Cmd::Calendars);
            return;
        }
        for d in self.visible_days() {
            self.ensure_day(d, reason);
        }
        self.ensure_carry(reason);
    }

    fn ensure_day(&mut self, day: NaiveDate, reason: Reason) {
        if reason != Reason::AfterWrite && self.local_source().is_some() {
            if self.apply_local(day) {
                self.save_cache();
            }
            if matches!(reason, Reason::Manual | Reason::Live) {
                self.refresh_local(true);
            }
            self.render_day(day);
            return;
        }
        // first local read still running: it fills the day, or falls back to the API
        if self.local_tasks.is_none()
            && self.local_reading
            && !matches!(reason, Reason::Manual | Reason::AfterWrite)
            && crate::win32::tweek_app_running()
        {
            return;
        }
        if !self.has_key || (self.paused && reason != Reason::Manual) {
            return;
        }
        let Some(cal) = self.calendar.clone() else { return };
        let ttl = match reason {
            Reason::Navigate => FRESH_SECS,
            Reason::Launch | Reason::Focus => 60,
            Reason::Poll | Reason::AfterWrite | Reason::Manual => 0,
            // our own refetch right after a write already covers the echo of that write
            Reason::Live => 4,
        };
        if ttl > 0 && self.cache.is_fresh(&cal, day, now_secs(), ttl) {
            return;
        }
        if !self.in_flight.insert((cal.clone(), day)) {
            return;
        }
        self.send(Cmd::FetchDay { calendar: cal, date: day, timezone: self.tz.clone() });
        self.render_day(day);
    }

    fn schedule_refetch(&mut self, day: NaiveDate) {
        self.write_hold.insert(day, Instant::now());
        self.refetch_days.insert(day);
        self.refetch_timer.start(TimerMode::SingleShot, Duration::from_millis(1500), || {
            with_app(|a| {
                let days: Vec<_> = a.refetch_days.drain().collect();
                for d in days {
                    a.ensure_day(d, Reason::AfterWrite);
                }
            });
        });
    }

    pub fn restart_poll_timer(&mut self) {
        let mins = self.cfg.refresh_minutes.clamp(config::MIN_REFRESH, config::MAX_REFRESH);
        self.poll_timer.start(TimerMode::Repeated, Duration::from_secs(u64::from(mins) * 60), || {
            with_app(|a| a.poll());
        });
    }

    fn poll(&mut self) {
        if self.paused || self.hidden {
            return;
        }
        for d in self.visible_days() {
            self.ensure_day(d, Reason::Poll);
        }
        self.ensure_carry(Reason::Poll);
        self.refresh_local(false);
    }

    fn tick(&mut self) {
        let t = today();
        if t != self.last_today {
            let old = self.last_today;
            self.last_today = t;
            for n in self.notes.iter_mut().filter(|n| n.day == old && n.detail.is_none()) {
                n.day = t;
            }
            self.render_all();
            self.kick_off(Reason::Navigate);
        }
    }

    fn on_focus(&mut self, id: u32) {
        if self.last_focus_refresh.is_some_and(|t| t.elapsed() < Duration::from_secs(60)) {
            return;
        }
        self.last_focus_refresh = Some(Instant::now());
        if let Some(day) = self.note(id).map(|n| n.day) {
            self.ensure_day(day, Reason::Focus);
        }
        self.refresh_local(false);
    }

    /// Tray "Refresh now": clears a 401/429 pause and refetches everything shown.
    pub fn refresh_now(&mut self) {
        self.paused = false;
        if matches!(self.banner.as_ref().map(|b| &b.kind), Some(BannerKind::RateLimited | BannerKind::Info)) {
            self.banner = None;
        }
        if self.calendar.is_none() || self.calendars.is_empty() {
            self.send(Cmd::Calendars);
        }
        self.colors_loaded = false;
        self.load_colors();
        self.refresh_local(true);
        self.kick_off(Reason::Manual);
        self.render_all();
    }

    // ---- Tweek settings, past-week carry-over, colors ------------------------------

    /// Re-read the Tweek app's settings on a background thread (at most every 30 s
    /// unless `force`). Cheap: a few MB of local files, no API calls.
    /// The Tweek app saved a task change: refresh order and the shown days right away,
    /// at most once every few seconds, so a burst of edits costs one fetch.
    pub fn tweek_changed(&mut self) {
        // local reads cost nothing; API reads count against the monthly quota
        let gap = if self.local_tasks.is_some() { Duration::from_millis(500) } else { Duration::from_secs(8) };
        let wait = self.last_live.map(|t| gap.saturating_sub(t.elapsed())).unwrap_or_default();
        if !wait.is_zero() {
            self.live_timer.start(TimerMode::SingleShot, wait, || {
                with_app(|a| a.tweek_changed());
            });
            return;
        }
        self.last_live = Some(Instant::now());
        if self.local_tasks.is_some() {
            // the fresh read shows itself when it lands (local_loaded)
            self.refresh_local(true);
            return;
        }
        self.refresh_local(true);
        if self.hidden {
            return;
        }
        for d in self.visible_days() {
            self.ensure_day(d, Reason::Live);
        }
    }

    /// The local task data, when it can stand in for the API: the Tweek app is
    /// running (so its copy is current) and holds the calendar shown.
    fn local_source(&self) -> Option<std::sync::Arc<LocalTasks>> {
        let lt = self.local_tasks.clone()?;
        let cal = self.calendar.as_deref()?;
        (lt.has_calendar(cal) && crate::win32::tweek_app_running()).then_some(lt)
    }

    /// Put a day from the local data into the cache. Returns whether it changed.
    fn apply_local(&mut self, day: NaiveDate) -> bool {
        let (Some(lt), Some(cal)) = (self.local_source(), self.calendar.clone()) else { return false };
        if self.write_hold.get(&day).is_some_and(|t| t.elapsed() < WRITE_HOLD) {
            return false;
        }
        let mut tasks = lt.day(&cal, day);
        if let Some(old) = self.cache.get(&cal, day) {
            crate::cache::keep_order(&old.tasks, &mut tasks);
            tasks.extend(old.tasks.iter().filter(|t| t.id.starts_with("tmp-")).cloned());
            if old.tasks == tasks {
                self.cache.put(&cal, day, tasks, now_secs());
                return false;
            }
        }
        self.cache.put(&cal, day, tasks, now_secs());
        true
    }

    fn refresh_local(&mut self, force: bool) {
        if self.local_reading || (!force && self.last_local_read.is_some_and(|t| t.elapsed() < Duration::from_secs(30))) {
            return;
        }
        self.local_reading = true;
        self.last_local_read = Some(Instant::now());
        let mut ids: Vec<String> = self.calendars.iter().map(|c| c.id.clone()).collect();
        ids.extend(self.calendar.clone());
        ids.extend(self.cache.default_calendar.clone());
        ids.sort();
        ids.dedup();
        std::thread::spawn(move || {
            let tasks = crate::tweek_local::data_dir().and_then(|d| LocalTasks::load(&d)).map(std::sync::Arc::new);
            let mut found = crate::tweek_local::read(&ids);
            if let (Some(f), Some(t)) = (found.as_mut(), tasks.as_ref()) {
                f.order = t.order.clone();
            }
            let _ = slint::invoke_from_event_loop(move || {
                with_app(|a| a.local_loaded(found, tasks));
            });
        });
    }

    fn local_loaded(&mut self, found: Option<LocalTweek>, tasks: Option<std::sync::Arc<LocalTasks>>) {
        self.local_reading = false;
        #[cfg(debug_assertions)]
        eprintln!("[local] loaded tasks={} tweek running={}", tasks.is_some(), crate::win32::tweek_app_running());
        self.local_tasks = tasks;
        self.write_hold.retain(|_, t| t.elapsed() < WRITE_HOLD);
        if self.local_source().is_some() {
            let mut days = self.visible_days();
            days.extend(self.carry_days());
            let mut changed = false;
            for d in days {
                changed |= self.apply_local(d);
            }
            if changed {
                self.save_cache();
                if found == self.local {
                    self.render_all();
                }
            }
        } else if self.has_key && !self.hidden {
            // no usable local data: make sure the API covers what's shown
            self.kick_off(Reason::Launch);
        }
        if found == self.local {
            return;
        }
        self.local = found;
        self.render_all();
        crate::settings::prefs_changed(self);
        self.ensure_carry(Reason::Navigate);
    }

    /// The task options in effect, and whether they come from the Tweek app.
    pub fn task_prefs(&self) -> (TaskPrefs, bool) {
        let found = self
            .calendar
            .as_ref()
            .and_then(|c| self.local.as_ref()?.calendars.get(c))
            .filter(|p| p.any());
        match found {
            Some(p) => (
                TaskPrefs {
                    move_uncompleted: p.move_uncompleted.unwrap_or(false),
                    move_recurring: p.move_recurring.unwrap_or(false),
                    sort_timed: p.sort_timed.unwrap_or(false),
                    sort_completed: p.sort_completed.unwrap_or(false),
                    hide_completed: p.hide_completed.unwrap_or(false),
                },
                true,
            ),
            None => (self.cfg.task_prefs, false),
        }
    }

    fn week_starts_on(&self) -> u32 {
        self.local.as_ref().and_then(|l| l.week_starts_on).unwrap_or(1)
    }

    fn date_format(&self) -> String {
        self.local.as_ref().and_then(|l| l.date_format.clone()).unwrap_or_else(|| "DD-MM-YYYY".into())
    }

    fn carry_days(&self) -> Vec<NaiveDate> {
        let t = today();
        (1..=CARRY_DAYS).rev().filter_map(|n| t.checked_sub_days(Days::new(n))).collect()
    }

    /// With "move uncompleted tasks" on and a note on today, keep the past week cached.
    fn ensure_carry(&mut self, reason: Reason) {
        if !self.task_prefs().0.move_uncompleted
            || !self.has_key
            || self.carry_in_flight
            || (self.paused && reason != Reason::Manual)
            || !self.notes.iter().any(|n| n.day == today())
        {
            return;
        }
        let Some(cal) = self.calendar.clone() else { return };
        let days = self.carry_days();
        if self.local_source().is_some() {
            let mut changed = false;
            for d in &days {
                changed |= self.apply_local(*d);
            }
            if changed {
                self.save_cache();
                self.render_day(today());
            }
            return;
        }
        let ttl = if reason == Reason::Manual { 0 } else { CARRY_TTL };
        let now = now_secs();
        if ttl > 0 && days.iter().all(|d| self.cache.is_fresh(&cal, *d, now, ttl)) {
            return;
        }
        let (Some(&from), Some(&to)) = (days.first(), days.last()) else { return };
        self.carry_in_flight = true;
        self.send(Cmd::FetchRange { calendar: cal, from, to, timezone: self.tz.clone() });
    }

    fn load_colors(&mut self) {
        if self.colors_loaded || !self.has_key {
            return;
        }
        if let Some(cal) = self.calendar.clone() {
            self.colors_loaded = true;
            self.send(Cmd::Colors { calendar: cal });
        }
    }

    /// Fill and text color of a task's color id: built-in palette or custom colors.
    fn task_colors(&self, id: &str) -> Option<(u32, u32)> {
        if let Some(fill) = builtin_color(id) {
            return Some((fill, contrast_text(fill)));
        }
        let custom = self.calendar.as_ref().and_then(|c| self.cache.custom_colors.get(c))?;
        let c = custom.iter().find(|c| c.id == id)?;
        let fill = parse_hex(&c.background_color)?;
        Some((fill, parse_hex(&c.color).unwrap_or_else(|| contrast_text(fill))))
    }

    fn someday_lists(&self) -> Vec<(String, String)> {
        let cal = self.calendar.as_ref();
        self.calendars
            .iter()
            .find(|c| Some(&c.id) == cal)
            .map(|c| c.lists.iter().map(|l| (l.id.clone(), l.name.clone())).collect())
            .unwrap_or_default()
    }

    fn toggle_someday(&mut self, id: u32) {
        let Some(n) = self.note_mut(id) else { return };
        if n.day == someday() {
            self.go_today(id);
            return;
        }
        n.day = someday();
        n.detail = None;
        self.render_note(id);
        self.ensure_day(someday(), Reason::Navigate);
    }

    // ---- worker events -------------------------------------------------------------

    fn on_event(&mut self, ev: Ev) {
        match ev {
            Ev::Calendars(Ok(cals)) => {
                self.cache.add_reads(today(), cals.len() as u64);
                let default = cals.iter().find(|c| c.is_default).or(cals.first()).map(|c| c.id.clone());
                self.cache.default_calendar = default.clone();
                let chosen = self
                    .cfg
                    .calendar_id
                    .clone()
                    .filter(|id| cals.iter().any(|c| &c.id == id))
                    .or(default);
                let changed = chosen != self.calendar;
                self.calendar = chosen;
                self.cache.calendars = cals.clone();
                self.calendars = cals;
                self.clear_auth_banner();
                self.save_cache();
                crate::settings::calendars_loaded(self);
                crate::settings::reads_changed(self);
                if changed {
                    self.colors_loaded = false;
                }
                self.load_colors();
                self.refresh_local(true);
                self.kick_off(if changed { Reason::Manual } else { Reason::Launch });
                self.render_all();
            }
            Ev::Calendars(Err(e)) => self.api_error(e),
            Ev::Day { calendar, date, result } => {
                self.in_flight.remove(&(calendar.clone(), date));
                match result {
                    Ok(mut tasks) => {
                        self.cache.add_reads(today(), tasks.len() as u64);
                        if let Some(old) = self.cache.get(&calendar, date) {
                            crate::cache::keep_order(&old.tasks, &mut tasks);
                            // keep tasks created locally that Tweek hasn't confirmed yet
                            tasks.extend(old.tasks.iter().filter(|t| t.id.starts_with("tmp-")).cloned());
                        }
                        self.cache.put(&calendar, date, tasks, now_secs());
                        self.clear_auth_banner();
                        if matches!(self.banner.as_ref().map(|b| &b.kind), Some(BannerKind::Info)) {
                            self.banner = None;
                            self.render_all();
                        }
                        self.save_cache();
                        crate::settings::reads_changed(self);
                    }
                    Err(e) => self.api_error(e),
                }
                self.render_day(date);
            }
            Ev::Range { calendar, from, to, result } => {
                self.carry_in_flight = false;
                match result {
                    Ok(tasks) => {
                        self.cache.add_reads(today(), tasks.len() as u64);
                        let mut by_day: HashMap<NaiveDate, Vec<Task>> = HashMap::new();
                        for t in tasks {
                            if let Some(d) = t.date.as_deref().and_then(dates::parse_ymd) {
                                by_day.entry(d).or_default().push(t);
                            }
                        }
                        let mut d = from;
                        while d <= to {
                            let mut fresh = by_day.remove(&d).unwrap_or_default();
                            if let Some(old) = self.cache.get(&calendar, d) {
                                crate::cache::keep_order(&old.tasks, &mut fresh);
                                fresh.extend(old.tasks.iter().filter(|t| t.id.starts_with("tmp-")).cloned());
                            }
                            self.cache.put(&calendar, d, fresh, now_secs());
                            let Some(next) = d.succ_opt() else { break };
                            d = next;
                        }
                        self.save_cache();
                        crate::settings::reads_changed(self);
                    }
                    Err(e) => self.api_error(e),
                }
                self.render_day(today());
            }
            Ev::Colors { calendar, result } => match result {
                Ok(colors) => {
                    self.cache.add_reads(today(), colors.len() as u64);
                    self.cache.custom_colors.insert(calendar, colors);
                    self.save_cache();
                    crate::settings::reads_changed(self);
                    self.render_all();
                }
                // custom colors are a nicety: keep cached ones, no banner
                Err(_) => {}
            },
            Ev::Patched { ctx, result } => self.on_patched(ctx, result),
            Ev::Created { calendar, date, tmp_id, result } => {
                match result {
                    Ok(id) => {
                        if let Some(t) = self.cache.task_mut(&calendar, date, &tmp_id) {
                            t.id = id;
                        }
                        self.schedule_refetch(date);
                    }
                    Err(e) => {
                        self.cache.get_mut(&calendar, date).tasks.retain(|t| t.id != tmp_id);
                        self.write_failed(e, "Couldn't add the task.");
                    }
                }
                self.save_cache();
                self.render_day(date);
            }
            Ev::Deleted { ctx, result } => {
                match result {
                    Ok(()) | Err(ApiError::NotFound) => self.schedule_refetch(ctx.date),
                    Err(e) => {
                        if let WriteKind::Delete { previous, index } = ctx.kind {
                            let list = &mut self.cache.get_mut(&ctx.calendar, ctx.date).tasks;
                            list.insert(index.min(list.len()), previous);
                        }
                        self.write_failed(e, "Couldn't delete the task. It's back.");
                    }
                }
                self.save_cache();
                self.render_day(ctx.date);
            }
        }
    }

    fn on_patched(&mut self, ctx: WriteCtx, result: api::Result<()>) {
        match ctx.kind {
            WriteKind::Done { new } => {
                let entry = self.pending_done.get_mut(&ctx.task_id);
                match result {
                    Ok(()) => {
                        if let Some(e) = entry {
                            e.1 = e.1.saturating_sub(1);
                            if e.1 == 0 {
                                self.pending_done.remove(&ctx.task_id);
                            }
                        }
                        if let Some(t) = self.cache.task_mut(&ctx.calendar, ctx.date, &ctx.task_id) {
                            t.done = new;
                        }
                        self.schedule_refetch(ctx.date);
                    }
                    Err(e) => {
                        self.pending_done.remove(&ctx.task_id);
                        self.write_failed(e, "Couldn't update the task. Reverted.");
                    }
                }
                self.render_day(ctx.date);
            }
            WriteKind::Edit { previous, moved_to } => {
                match result {
                    Ok(()) => {
                        self.schedule_refetch(ctx.date);
                        if let Some(d) = moved_to {
                            self.schedule_refetch(d);
                        }
                    }
                    Err(e) => {
                        let target = moved_to.unwrap_or(ctx.date);
                        let list = &mut self.cache.get_mut(&ctx.calendar, target).tasks;
                        let pos = list.iter().position(|t| t.id == ctx.task_id);
                        if let Some(p) = pos {
                            list.remove(p);
                        }
                        let orig = &mut self.cache.get_mut(&ctx.calendar, ctx.date).tasks;
                        orig.insert(pos.filter(|_| moved_to.is_none()).unwrap_or(orig.len()).min(orig.len()), previous);
                        self.write_failed(e, "Couldn't save the task. Changes undone.");
                    }
                }
                self.save_cache();
                self.render_all();
            }
            WriteKind::Delete { .. } => {}
        }
    }

    fn write_failed(&mut self, e: ApiError, fallback: &str) {
        match e {
            ApiError::Unauthorized | ApiError::RateLimited => self.api_error(e),
            ApiError::Network(_) => self.set_banner(BannerKind::Info, &format!("{fallback} You're offline.")),
            _ => self.set_banner(BannerKind::Info, fallback),
        }
    }

    fn api_error(&mut self, e: ApiError) {
        match e {
            ApiError::NoKey => {}
            ApiError::Unauthorized => {
                self.paused = true;
                self.set_banner(BannerKind::Unauthorized, &e.user_message());
            }
            ApiError::RateLimited => {
                self.paused = true;
                self.set_banner(BannerKind::RateLimited, &e.user_message());
            }
            other => self.set_banner(BannerKind::Info, &other.user_message()),
        }
    }

    fn set_banner(&mut self, kind: BannerKind, text: &str) {
        self.banner = Some(Banner { kind, text: text.to_string() });
        self.render_all();
    }

    fn clear_auth_banner(&mut self) {
        if matches!(self.banner.as_ref().map(|b| &b.kind), Some(BannerKind::Unauthorized | BannerKind::RateLimited)) {
            self.banner = None;
            self.render_all();
        }
    }

    // ---- user actions --------------------------------------------------------------

    fn shift_day(&mut self, id: u32, delta: i64) {
        let lists = self.someday_lists().len();
        let Some(n) = self.note_mut(id) else { return };
        if n.day == someday() {
            // arrows page through the someday lists
            if lists > 0 {
                n.list = (n.list as i64 + delta).rem_euclid(lists as i64) as usize;
            }
            self.render_note(id);
            return;
        }
        n.day = if delta >= 0 {
            n.day.checked_add_days(Days::new(delta as u64)).unwrap_or(n.day)
        } else {
            n.day.checked_sub_days(Days::new(delta.unsigned_abs())).unwrap_or(n.day)
        };
        let day = n.day;
        self.render_note(id);
        self.ensure_day(day, Reason::Navigate);
        if day == today() {
            self.ensure_carry(Reason::Navigate);
        }
    }

    fn go_today(&mut self, id: u32) {
        let Some(n) = self.note_mut(id) else { return };
        n.day = today();
        self.render_note(id);
        self.ensure_day(today(), Reason::Navigate);
        self.ensure_carry(Reason::Navigate);
    }

    /// A task shown in a note, with the cache day it lives in: the note's own day, or
    /// (on today, with "move uncompleted tasks") one of the past days it was carried from.
    fn find_for_note(&self, note_day: NaiveDate, id: &str) -> Option<(Task, NaiveDate)> {
        if let Some(t) = self.find_task(note_day, id) {
            return Some((t, note_day));
        }
        if note_day == today() {
            for d in self.carry_days() {
                if let Some(t) = self.find_task(d, id) {
                    return Some((t, d));
                }
            }
        }
        None
    }

    fn find_task(&self, day: NaiveDate, id: &str) -> Option<Task> {
        let cal = self.calendar.as_ref()?;
        self.cache.get(cal, day)?.tasks.iter().find(|t| t.id == id).cloned()
    }

    fn effective_done(&self, t: &Task) -> bool {
        self.pending_done.get(&t.id).map(|p| p.0).unwrap_or(t.done)
    }

    fn toggle_task(&mut self, note_id: u32, task_id: &str) {
        let (Some(note_day), Some(cal)) = (self.note(note_id).map(|n| n.day), self.calendar.clone()) else { return };
        let Some((task, day)) = self.find_for_note(note_day, task_id) else { return };
        if task.id.starts_with("tmp-") {
            return;
        }
        let new = !self.effective_done(&task);
        let e = self.pending_done.entry(task.id.clone()).or_insert((new, 0));
        e.0 = new;
        e.1 += 1;
        let changes = json!({ "done": new });
        let update_type = api::update_type_for(&task, &changes);
        self.send(Cmd::Patch {
            id: task.id.clone(),
            changes,
            update_type,
            ctx: WriteCtx { calendar: cal, date: day, task_id: task.id, kind: WriteKind::Done { new } },
        });
        self.render_all();
    }

    fn add_task(&mut self, note_id: u32, text: &str) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        let (Some(day), Some(cal)) = (self.note(note_id).map(|n| n.day), self.calendar.clone()) else {
            self.set_banner(BannerKind::Info, "Still connecting to Tweek. Try again in a moment.");
            return;
        };
        let place = if day == someday() {
            let lists = self.someday_lists();
            let idx = self.note(note_id).map(|n| n.list).unwrap_or(0);
            let Some((list_id, _)) = lists.get(idx.min(lists.len().saturating_sub(1))).cloned() else {
                self.set_banner(BannerKind::Info, "This calendar has no someday lists.");
                return;
            };
            api::Placement::List(list_id)
        } else {
            api::Placement::Day(day)
        };
        let tmp_id = format!("tmp-{}", self.next_tmp);
        self.next_tmp += 1;
        let (date, list_id) = match &place {
            api::Placement::Day(d) => (Some(dates::ymd(*d)), None),
            api::Placement::List(l) => (None, Some(l.clone())),
        };
        self.cache.get_mut(&cal, day).tasks.push(Task {
            id: tmp_id.clone(),
            text: text.to_string(),
            date,
            list_id,
            ..Default::default()
        });
        self.send(Cmd::Create { calendar: cal, text: text.to_string(), date: day, place, tmp_id });
        self.render_day(day);
    }

    fn submit_key(&mut self, key: &str) {
        let key = key.trim();
        if key.is_empty() {
            return;
        }
        if let Err(e) = keystore::store(key) {
            self.set_banner(BannerKind::Info, &format!("Couldn't save the key: {e}"));
            return;
        }
        self.has_key = true;
        self.show_key_prompt = false;
        self.paused = false;
        self.banner = None;
        self.send(Cmd::SetKey(Some(key.to_string())));
        self.send(Cmd::Calendars);
        self.render_all();
    }

    pub fn set_key(&mut self, key: Option<String>) {
        match key {
            Some(k) => self.submit_key(&k),
            None => {
                let _ = keystore::clear();
                self.has_key = false;
                self.send(Cmd::SetKey(None));
                self.render_all();
            }
        }
    }

    fn banner_clicked(&mut self) {
        match self.banner.as_ref().map(|b| b.kind.clone()) {
            Some(BannerKind::Unauthorized) => {
                self.show_key_prompt = true;
                self.banner = None;
            }
            Some(BannerKind::RateLimited) => {
                self.refresh_now();
                return;
            }
            _ => self.banner = None,
        }
        self.render_all();
    }

    // ---- detail panel --------------------------------------------------------------

    /// Click on a task: open the Tweek desktop app at that task's day. Tweek has no
    /// per-task link; `tweek://widget/open?date=` (its widget link) opens that day's week.
    /// Without the desktop app, fall back to the in-widget editor.
    fn open_task(&mut self, note_id: u32, task_id: &str) {
        let Some(mut day) = self.note(note_id).map(|n| n.day) else { return };
        if day == someday() {
            day = today(); // Tweek shows the someday lists under every week
        }
        if !open_tweek_at(day) {
            self.edit_task(note_id, task_id);
        }
    }

    fn edit_task(&mut self, note_id: u32, task_id: &str) {
        let Some(note_day) = self.note(note_id).map(|n| n.day) else { return };
        if note_day == someday() {
            // the editor works with dates; edit someday tasks in Tweek
            open_tweek_at(today());
            return;
        }
        let Some((task, day)) = self.find_for_note(note_day, task_id) else { return };
        if task.id.starts_with("tmp-") {
            return;
        }
        let done = self.effective_done(&task);
        let Some(n) = self.note_mut(note_id) else { return };
        n.detail = Some(Detail { task_id: task.id.clone(), day, new_day: day });
        let ui = &n.ui;
        ui.set_detail_text(task.text.clone().into());
        ui.set_detail_note(task.note.clone().unwrap_or_default().into());
        ui.set_detail_done(done);
        ui.set_detail_recurring(task.is_recurring());
        ui.set_detail_confirm_delete(false);
        self.render_note(note_id);
    }

    fn detail_shift(&mut self, note_id: u32, delta: i32) {
        let Some(n) = self.note_mut(note_id) else { return };
        if let Some(d) = n.detail.as_mut() {
            let next = if delta >= 0 {
                d.new_day.checked_add_days(Days::new(delta as u64))
            } else {
                d.new_day.checked_sub_days(Days::new(delta.unsigned_abs() as u64))
            };
            d.new_day = next.unwrap_or(d.new_day);
        }
        self.render_note(note_id);
    }

    fn close_detail(&mut self, note_id: u32) {
        if let Some(n) = self.note_mut(note_id) {
            n.detail = None;
        }
        self.render_note(note_id);
    }

    /// Save edits from the detail panel (also used by the back arrow, so edits aren't lost).
    fn detail_save(&mut self, note_id: u32) {
        let Some(n) = self.note(note_id) else { return };
        let Some(d) = n.detail.as_ref() else { return };
        let (task_id, day, new_day) = (d.task_id.clone(), d.day, d.new_day);
        let (text, note, done) = (
            n.ui.get_detail_text().trim().to_string(),
            n.ui.get_detail_note().to_string(),
            n.ui.get_detail_done(),
        );
        let Some(cal) = self.calendar.clone() else { return };
        let Some(task) = self.find_task(day, &task_id) else {
            self.close_detail(note_id);
            return;
        };

        let mut changes = Map::new();
        if !text.is_empty() && text != task.text {
            changes.insert("text".into(), json!(text));
        }
        if note.trim_end() != task.note.clone().unwrap_or_default().trim_end() {
            changes.insert("note".into(), json!(note));
        }
        if done != self.effective_done(&task) {
            changes.insert("done".into(), json!(done));
        }
        if new_day != day {
            changes.insert("date".into(), json!(dates::ymd(new_day)));
        }
        self.close_detail(note_id);
        if changes.is_empty() {
            return;
        }

        // optimistic local update
        let previous = task.clone();
        let mut updated = task.clone();
        if let Some(Value::String(t)) = changes.get("text") {
            updated.text = t.clone();
        }
        if let Some(Value::String(nt)) = changes.get("note") {
            updated.note = Some(nt.clone());
        }
        if let Some(Value::Bool(b)) = changes.get("done") {
            updated.done = *b;
            self.pending_done.remove(&task.id);
        }
        let moved_to = (new_day != day).then_some(new_day);
        let list = &mut self.cache.get_mut(&cal, day).tasks;
        if let Some(pos) = list.iter().position(|t| t.id == task.id) {
            if moved_to.is_some() {
                list.remove(pos);
            } else {
                list[pos] = updated.clone();
            }
        }
        if let Some(d) = moved_to {
            updated.date = Some(dates::ymd(d));
            self.cache.get_mut(&cal, d).tasks.push(updated);
        }

        let changes = Value::Object(changes);
        let update_type = api::update_type_for(&task, &changes);
        self.send(Cmd::Patch {
            id: task.id.clone(),
            changes,
            update_type,
            ctx: WriteCtx { calendar: cal, date: day, task_id: task.id, kind: WriteKind::Edit { previous, moved_to } },
        });
        self.render_all();
    }

    fn detail_delete(&mut self, note_id: u32) {
        let Some(d) = self.note(note_id).and_then(|n| n.detail.as_ref()) else { return };
        let (task_id, day) = (d.task_id.clone(), d.day);
        let Some(cal) = self.calendar.clone() else { return };
        let list = &mut self.cache.get_mut(&cal, day).tasks;
        let Some(index) = list.iter().position(|t| t.id == task_id) else { return };
        let previous = list.remove(index);
        let update_type = previous.is_recurring().then_some(UpdateType::OnlyThis);
        self.close_detail(note_id);
        self.send(Cmd::Delete {
            id: task_id.clone(),
            update_type,
            ctx: WriteCtx { calendar: cal, date: day, task_id, kind: WriteKind::Delete { previous, index } },
        });
        self.render_day(day);
    }

    // ---- rendering -----------------------------------------------------------------

    fn render_all(&self) {
        for n in &self.notes {
            self.render(n);
        }
    }

    fn render_day(&self, day: NaiveDate) {
        for n in self.notes.iter().filter(|n| n.day == day || n.detail.as_ref().is_some_and(|d| d.new_day == day)) {
            self.render(n);
        }
    }

    fn render_note(&self, id: u32) {
        if let Some(n) = self.note(id) {
            self.render(n);
        }
    }

    /// The rows a note shows, following Tweek's task options: past unfinished tasks
    /// carried to today, timed tasks sorted, done tasks sorted down or hidden.
    fn rows_for(&self, n: &Note) -> Vec<TaskRow> {
        let Some(cal) = self.calendar.as_ref() else { return Vec::new() };
        let (prefs, _) = self.task_prefs();
        let day = n.day;
        let mut tasks: Vec<&Task> = Vec::new();

        if day == someday() {
            let lists = self.someday_lists();
            let list_id = lists.get(n.list.min(lists.len().saturating_sub(1))).map(|l| l.0.clone());
            if let Some(entry) = self.cache.get(cal, day) {
                tasks.extend(
                    entry.tasks.iter().filter(|t| !t.is_deleted() && list_id.is_some() && t.list_id == list_id),
                );
            }
        } else {
            if prefs.move_uncompleted && day == today() {
                for d in self.carry_days() {
                    let ymd = dates::ymd(d);
                    if let Some(entry) = self.cache.get(cal, d) {
                        tasks.extend(entry.tasks.iter().filter(|t| {
                            !t.is_deleted()
                                && t.date.as_deref() == Some(ymd.as_str())
                                && !t.id.starts_with("tmp-")
                                && (prefs.move_recurring || !t.is_recurring())
                                // a task ticked here stays until the next refresh, like in Tweek
                                && (!t.done || self.pending_done.contains_key(&t.id))
                        }));
                    }
                }
            }
            let ymd = dates::ymd(day);
            if let Some(entry) = self.cache.get(cal, day) {
                tasks.extend(
                    entry.tasks.iter().filter(|t| !t.is_deleted() && t.date.as_deref().is_none_or(|d| d == ymd)),
                );
            }
        }

        // the order the Tweek app shows (read from its local data); unknown tasks go last
        if let Some(order) = self.local.as_ref().map(|l| &l.order).filter(|o| !o.is_empty()) {
            tasks.sort_by_key(|t| {
                // a recurring occurrence "<taskId>_yyyyMMdd" sorts like its series
                let base = t.id.split('_').next().unwrap_or(&t.id);
                order.get(t.id.as_str()).or_else(|| order.get(base)).copied().unwrap_or((i64::MAX, i64::MAX))
            });
        }

        if prefs.sort_timed {
            // stable: timed tasks first, by time; untimed keep their order
            tasks.sort_by(|a, b| match (&a.iso_date, &b.iso_date) {
                (Some(x), Some(y)) => x.cmp(y),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            });
        }
        if prefs.sort_completed {
            tasks.sort_by_key(|t| self.effective_done(t));
        }
        if prefs.hide_completed {
            tasks.retain(|t| !self.effective_done(t));
        }

        tasks
            .into_iter()
            .map(|t| {
                let colors = t.color.as_deref().and_then(|c| self.task_colors(c));
                let (fill, text) = colors.unwrap_or((0, 0));
                TaskRow {
                    id: t.id.clone().into(),
                    text: t.text.clone().into(),
                    done: self.effective_done(t),
                    has_note: t.has_note(),
                    pending: t.id.starts_with("tmp-"),
                    has_color: colors.is_some(),
                    color: Color::from_argb_encoded(0xFF00_0000 | fill),
                    text_color: Color::from_argb_encoded(0xFF00_0000 | text),
                }
            })
            .collect()
    }

    fn render(&self, n: &Note) {
        let ui = &n.ui;
        if n.day == someday() {
            let lists = self.someday_lists();
            let name = lists
                .get(n.list.min(lists.len().saturating_sub(1)))
                .map(|l| l.1.clone())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "someday".into());
            ui.set_date_label(name.into());
            ui.set_weekday_label("".into());
            ui.set_is_today(false);
        } else {
            let (date, weekday) = dates::header_labels(n.day);
            ui.set_date_label(date.into());
            ui.set_weekday_label(weekday.into());
            ui.set_is_today(n.day == today());
        }
        ui.set_in_someday(n.day == someday());
        ui.set_needs_key(!self.has_key || self.show_key_prompt);
        ui.set_banner_text(self.banner.as_ref().map(|b| b.text.clone()).unwrap_or_default().into());
        ui.set_tasks(ModelRc::new(VecModel::from(self.rows_for(n))));

        let cached = self.calendar.as_ref().and_then(|c| self.cache.get(c, n.day));
        let loading = self.calendar.as_ref().is_some_and(|c| self.in_flight.contains(&(c.clone(), n.day)));
        let status = if self.has_key && cached.is_none_or(|e| e.fetched_at == 0) && (loading || self.calendar.is_none()) {
            "loading…"
        } else {
            ""
        };
        ui.set_status_text(status.into());

        ui.set_detail_open(n.detail.is_some());
        if let Some(d) = &n.detail {
            // the editor shows the date the way Tweek's profile formats it, plus the week
            let (_, wl) = dates::header_labels(d.new_day);
            ui.set_detail_date_label(dates::format_date(d.new_day, &self.date_format()).into());
            ui.set_detail_weekday_label(
                format!("{wl} · w{}", dates::week_number(d.new_day, self.week_starts_on())).into(),
            );
        }
    }

    // ---- accessors for tray / settings ---------------------------------------------

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    pub fn calendars(&self) -> &[Calendar] {
        &self.calendars
    }

    pub fn reads_today(&self) -> u64 {
        self.cache.reads_today(today())
    }

    pub fn has_key(&self) -> bool {
        self.has_key
    }


    pub fn load_calendars(&self) {
        if self.has_key {
            self.send(Cmd::Calendars);
        }
    }

    pub fn apply_settings(&mut self, mut new: Config) {
        new.normalize();
        let theme_changed = new.theme != self.cfg.theme;
        let refresh_changed = new.refresh_minutes != self.cfg.refresh_minutes;
        let cal_changed = new.calendar_id != self.cfg.calendar_id;
        let prefs_changed = new.task_prefs != self.cfg.task_prefs;
        new.notes = self.cfg.notes.clone();
        self.cfg = new;
        self.save_config();
        if theme_changed {
            let dark = self.cfg.theme == ThemeMode::Dark;
            for n in &self.notes {
                n.ui.global::<Theme>().set_dark(dark);
                crate::win32::set_border(n.ui.window(), dark);
            }
        }
        if refresh_changed {
            self.restart_poll_timer();
        }
        if prefs_changed {
            self.render_all();
            self.ensure_carry(Reason::Navigate);
        }
        if cal_changed {
            self.calendar = self.cfg.calendar_id.clone().or_else(|| self.cache.default_calendar.clone());
            for n in self.notes.iter_mut() {
                n.detail = None;
            }
            self.render_all();
            self.kick_off(Reason::Navigate);
        }
    }

    pub fn set_hidden(&mut self, hidden: bool) {
        if hidden == self.hidden {
            return;
        }
        if hidden {
            self.save_geoms();
        }
        self.hidden = hidden;
        for n in self.notes.iter_mut() {
            if hidden {
                let _ = n.ui.hide();
            } else {
                let _ = n.ui.show();
                if n.frame.is_none() {
                    n.frame = n.ui.as_weak().setup_borderless().ok();
                }
                crate::win32::make_tool_window(n.ui.window());
                crate::win32::set_border(n.ui.window(), self.cfg.theme == ThemeMode::Dark);
            }
        }
        if !hidden {
            self.kick_off(Reason::Focus);
        }
    }

    pub fn is_hidden(&self) -> bool {
        self.hidden
    }

    pub fn set_launch_at_startup(&mut self, on: bool) {
        self.cfg.launch_at_startup = on;
        self.save_config();
    }

    pub fn close_note(&mut self, id: u32) {
        if self.notes.len() <= 1 {
            self.set_hidden(true);
            later(|_| crate::tray::refresh_labels());
            return;
        }
        if let Some(pos) = self.notes.iter().position(|n| n.id == id) {
            let n = self.notes.remove(pos);
            let _ = n.ui.hide();
            self.save_geoms();
        }
        later(|_| crate::tray::refresh_labels());
    }
}

/// Open the Tweek desktop app at `day` (or tweek.so in the browser if the app isn't
/// installed). Returns false only if nothing could be opened.
pub fn open_tweek_at(day: NaiveDate) -> bool {
    if crate::win32::tweek_app_installed() {
        if open::that(format!("tweek://widget/open?date={}", dates::ymd(day))).is_ok() {
            return true;
        }
    }
    open::that("https://tweek.so").is_ok()
}

fn wire_note(ui: &NoteWindow, id: u32) {
    ui.on_drag(move || {
        with_app(|a| a.drag(id));
    });
    ui.on_prev_day(move || {
        with_app(|a| a.shift_day(id, -1));
    });
    ui.on_next_day(move || {
        with_app(|a| a.shift_day(id, 1));
    });
    ui.on_go_today(move || {
        with_app(|a| a.go_today(id));
    });
    ui.on_toggle_task(move |task| {
        with_app(|a| a.toggle_task(id, &task));
    });
    ui.on_open_task(move |task| {
        with_app(|a| a.open_task(id, &task));
    });
    ui.on_open_settings(|| crate::settings::open());
    ui.on_toggle_someday(move || {
        with_app(|a| a.toggle_someday(id));
    });
    ui.on_edit_task(move |task| {
        with_app(|a| a.edit_task(id, &task));
    });
    ui.on_add_task(move |text| {
        with_app(|a| a.add_task(id, &text));
    });
    ui.on_submit_key(move |key| {
        with_app(|a| a.submit_key(&key));
    });
    ui.on_open_help(|| {
        let _ = open::that("https://tweek.so");
    });
    ui.on_banner_clicked(move || {
        with_app(|a| a.banner_clicked());
    });
    ui.on_dismiss_banner(move || {
        with_app(|a| {
            a.banner = None;
            a.render_all();
        });
    });
    ui.on_detail_back(move || {
        with_app(|a| a.detail_save(id));
    });
    ui.on_detail_save(move || {
        with_app(|a| a.detail_save(id));
    });
    ui.on_detail_shift_date(move |n| {
        with_app(|a| a.detail_shift(id, n));
    });
    ui.on_detail_delete(move || {
        with_app(|a| a.detail_delete(id));
    });
    ui.on_detail_open_tweek(move || {
        with_app(|a| {
            let day = a.note(id).and_then(|n| n.detail.as_ref()).map(|d| d.day).unwrap_or_else(today);
            a.detail_save(id);
            open_tweek_at(day);
        });
    });
    ui.on_close_note(move || {
        with_app(|a| a.close_note(id));
    });
}
