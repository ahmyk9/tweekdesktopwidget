//! On-disk cache of each day's tasks, plus a local estimate of today's API reads.

use std::collections::BTreeMap;
use std::path::Path;

use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::dates::ymd;
use crate::model::{Calendar, CustomColor, Task};

/// Navigating to a day fetched this recently doesn't refetch it.
pub const FRESH_SECS: i64 = 5 * 60;
/// Days further than this from today are dropped when saving.
const KEEP_DAYS: i64 = 62;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct DayEntry {
    /// Unix seconds of the last successful fetch; 0 for entries only edited locally.
    pub fetched_at: i64,
    pub tasks: Vec<Task>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ReadCounter {
    pub date: String,
    pub count: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Cache {
    /// Keyed by `"<calendarId>|<yyyy-mm-dd>"`.
    pub days: BTreeMap<String, DayEntry>,
    pub reads: ReadCounter,
    /// The account's default calendar, so launch doesn't need `GET /calendars`.
    pub default_calendar: Option<String>,
    /// Custom colors per calendar, from `GET /custom-colors`.
    pub custom_colors: BTreeMap<String, Vec<CustomColor>>,
    /// Last `GET /calendars` result (names and someday lists), shown before it refreshes.
    pub calendars: Vec<Calendar>,
}

fn key(calendar: &str, date: NaiveDate) -> String {
    format!("{calendar}|{}", ymd(date))
}

impl Cache {
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(self)?)?;
        std::fs::rename(tmp, path)
    }

    pub fn get(&self, calendar: &str, date: NaiveDate) -> Option<&DayEntry> {
        self.days.get(&key(calendar, date))
    }

    pub fn get_mut(&mut self, calendar: &str, date: NaiveDate) -> &mut DayEntry {
        self.days.entry(key(calendar, date)).or_default()
    }

    /// True if the day was fetched within `ttl_secs` of `now`.
    pub fn is_fresh(&self, calendar: &str, date: NaiveDate, now: i64, ttl_secs: i64) -> bool {
        self.get(calendar, date)
            .is_some_and(|e| e.fetched_at > 0 && now - e.fetched_at >= 0 && now - e.fetched_at < ttl_secs)
    }

    pub fn put(&mut self, calendar: &str, date: NaiveDate, tasks: Vec<Task>, now: i64) {
        self.days.insert(key(calendar, date), DayEntry { fetched_at: now, tasks });
    }

    /// Find a task in a day, mutably.
    pub fn task_mut(&mut self, calendar: &str, date: NaiveDate, id: &str) -> Option<&mut Task> {
        self.days.get_mut(&key(calendar, date))?.tasks.iter_mut().find(|t| t.id == id)
    }

    pub fn add_reads(&mut self, today: NaiveDate, n: u64) {
        let today = ymd(today);
        if self.reads.date != today {
            self.reads = ReadCounter { date: today, count: 0 };
        }
        self.reads.count += n;
    }

    pub fn reads_today(&self, today: NaiveDate) -> u64 {
        if self.reads.date == ymd(today) { self.reads.count } else { 0 }
    }

    /// Drop days far from today so the file stays small.
    pub fn prune(&mut self, today: NaiveDate) {
        self.days.retain(|k, _| {
            k.rsplit_once('|')
                .and_then(|(_, d)| crate::dates::parse_ymd(d))
                .is_some_and(|d| d == crate::dates::someday() || (d - today).num_days().abs() <= KEEP_DAYS)
        });
    }
}

/// The API has no position field and returns tasks in id order, so keep the order the
/// note already shows: known tasks stay where they were, new ones go to the end in API order.
pub fn keep_order(previous: &[Task], fresh: &mut [Task]) {
    let rank: std::collections::HashMap<&str, usize> =
        previous.iter().enumerate().map(|(i, t)| (t.id.as_str(), i)).collect();
    // stable sort: unknown ids keep their relative API order after all known ones
    fresh.sort_by_key(|t| rank.get(t.id.as_str()).copied().unwrap_or(usize::MAX));
}

#[cfg(test)]
mod tests {
    #[test]
    fn keeps_previous_order_and_appends_new() {
        let prev = vec![task("b"), task("a"), task("c")];
        let mut fresh = vec![task("a"), task("b"), task("d"), task("c"), task("0")];
        keep_order(&prev, &mut fresh);
        let ids: Vec<_> = fresh.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, ["b", "a", "c", "d", "0"]);
    }

    use super::*;

    fn d(s: &str) -> NaiveDate {
        crate::dates::parse_ymd(s).unwrap()
    }

    fn task(id: &str) -> Task {
        Task { id: id.into(), text: id.into(), ..Default::default() }
    }

    #[test]
    fn freshness_expires_after_five_minutes() {
        let mut c = Cache::default();
        let day = d("2026-12-17");
        assert!(!c.is_fresh("cal", day, 1000, FRESH_SECS));
        c.put("cal", day, vec![task("a")], 1000);
        assert!(c.is_fresh("cal", day, 1000, FRESH_SECS));
        assert!(c.is_fresh("cal", day, 1000 + FRESH_SECS - 1, FRESH_SECS));
        assert!(!c.is_fresh("cal", day, 1000 + FRESH_SECS, FRESH_SECS));
        // another calendar or day is separate
        assert!(!c.is_fresh("other", day, 1000, FRESH_SECS));
        assert!(!c.is_fresh("cal", d("2026-12-18"), 1000, FRESH_SECS));
        // a clock that went backwards doesn't count as fresh
        assert!(!c.is_fresh("cal", day, 900, FRESH_SECS));
    }

    #[test]
    fn local_only_entries_are_never_fresh() {
        let mut c = Cache::default();
        let day = d("2026-12-17");
        c.get_mut("cal", day).tasks.push(task("tmp-1"));
        assert!(!c.is_fresh("cal", day, 0, FRESH_SECS));
        assert!(c.task_mut("cal", day, "tmp-1").is_some());
    }

    #[test]
    fn read_counter_resets_each_day() {
        let mut c = Cache::default();
        c.add_reads(d("2026-12-17"), 5);
        c.add_reads(d("2026-12-17"), 3);
        assert_eq!(c.reads_today(d("2026-12-17")), 8);
        assert_eq!(c.reads_today(d("2026-12-18")), 0);
        c.add_reads(d("2026-12-18"), 2);
        assert_eq!(c.reads_today(d("2026-12-18")), 2);
    }

    #[test]
    fn prunes_distant_days_and_round_trips() {
        let mut c = Cache::default();
        let today = d("2026-12-17");
        c.put("cal", today, vec![task("a")], 1);
        c.put("cal", d("2026-01-01"), vec![task("b")], 1);
        c.put("cal", crate::dates::someday(), vec![task("s")], 1);
        c.prune(today);
        assert_eq!(c.days.len(), 2);
        let dir = std::env::temp_dir().join(format!("tweekwidget-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cache.json");
        c.save(&path).unwrap();
        assert_eq!(Cache::load(&path), c);
        assert_eq!(Cache::load(&dir.join("missing.json")), Cache::default());
        std::fs::remove_dir_all(dir).ok();
    }
}
