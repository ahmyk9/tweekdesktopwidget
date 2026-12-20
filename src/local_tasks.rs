//! Tasks straight from the Tweek desktop app's local database, laid out per day the
//! way the API's `expand=occurrences` listing would: stored tasks, plus the computed
//! occurrences of repeating series (RFC 5545 RRULE subset, Tweek's `freq` presets).

use std::collections::{HashMap, HashSet};
use std::path::Path;

use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc, Weekday};
use serde_json::Value;

use crate::dates::{parse_ymd, someday};
use crate::model::Task;

/// Fields we keep from a stored document (the rest is Tweek-internal bookkeeping).
const KEEP: [&str; 18] = [
    "calendarId", "text", "done", "date", "listId", "color", "note", "isoDate", "freq", "recurrence",
    "recurringTodoId", "isBase", "deleted", "checklist", "dtStart", "gcal", "source", "notifyAt",
];

#[derive(Debug, Default)]
pub struct LocalTasks {
    cals: HashMap<String, Cal>,
    /// Task id -> (sortGroupIndex, sortIndex), the order the Tweek app shows.
    pub order: HashMap<String, (i64, i64)>,
    /// Ids Tweek reports deleted: also used to skip computed occurrences that were
    /// deleted elsewhere before this cache ever stored them.
    gone: HashSet<String>,
}

#[derive(Debug, Default)]
struct Cal {
    by_day: HashMap<NaiveDate, Vec<Task>>,
    someday: Vec<Task>,
    series: Vec<Series>,
    /// Ids of stored occurrences (`<series>_yyyyMMdd`): those days are not computed.
    stored: HashSet<String>,
}

#[derive(Debug)]
struct Series {
    base: Task,
    rule: Rule,
    start: NaiveDate,
    missing: HashSet<NaiveDate>,
}

impl LocalTasks {
    pub fn load(dir: &Path) -> Option<LocalTasks> {
        let db = crate::leveldb::read_db(dir)?;
        let mut docs: Vec<(String, serde_json::Map<String, Value>)> = Vec::new();
        let mut gone = Gone::new();
        // task id -> latest "upserted" change (created, edited or restored)
        let mut alive: HashMap<String, DateTime<Utc>> = HashMap::new();
        for raw in db.values() {
            // only Firestore remote documents of the collections we read
            let has = |s: &[u8]| raw.windows(s.len()).any(|w| w == s);
            if !has(b"todos") && !has(b"taskChanges") && !has(b"taskDeletions") {
                continue;
            }
            let Some(v) = crate::leveldb::decode_value(raw) else { continue };
            let group = v.get("collectionGroup").and_then(Value::as_str).unwrap_or_default();
            let (Some(id), Some(fields)) = (v.get("documentId").and_then(Value::as_str), v.pointer("/document/fields"))
            else {
                continue;
            };
            let plain = crate::leveldb::firestore_plain(&serde_json::json!({ "mapValue": { "fields": fields } }));
            match group {
                "todos" => {
                    if let Value::Object(m) = plain {
                        docs.push((id.to_string(), m));
                    }
                }
                // one document per task (named after it), with its latest change: a task
                // deleted on another device often shows up only here, while its own cached
                // document stays behind looking alive
                "taskChanges" => {
                    let Some(task) = plain.get("todoId").and_then(Value::as_str) else { continue };
                    match plain.get("state").and_then(Value::as_str) {
                        Some("deleted") => note_gone(&mut gone, task, plain.get("changedAt")),
                        Some("upserted") => {
                            if let Some(at) = plain.get("changedAt").and_then(timestamp) {
                                let slot = alive.entry(task.to_string()).or_insert(at);
                                *slot = (*slot).max(at);
                            }
                        }
                        _ => {}
                    }
                }
                // the deletion log: the tasks (and series) one delete removed
                "taskDeletions" => {
                    let at = plain.get("deletedAt");
                    for item in plain.get("items").and_then(Value::as_array).into_iter().flatten() {
                        if let Some(task) = item.get("id").and_then(Value::as_str) {
                            note_gone(&mut gone, task, at);
                        }
                    }
                    for series in plain.get("seriesIds").and_then(Value::as_array).into_iter().flatten() {
                        if let Some(series) = series.as_str() {
                            note_gone(&mut gone, series, at);
                        }
                    }
                }
                _ => {}
            }
        }
        // a later create/edit/restore (e.g. an undone delete) outweighs an earlier deletion
        gone.retain(|id, at| match (alive.get(id), *at) {
            (None, _) => true,
            (Some(up), Some(del)) => del > *up,
            (Some(_), None) => false,
        });
        (!docs.is_empty()).then(|| Self::build(docs, &gone))
    }

    /// `gone`: tasks Tweek reports deleted, with when. A task edited after that time
    /// (an undone delete) is kept.
    fn build(docs: Vec<(String, serde_json::Map<String, Value>)>, gone: &Gone) -> LocalTasks {
        let mut out = LocalTasks { gone: gone.keys().cloned().collect(), ..LocalTasks::default() };
        // reported deleted at or after the doc's own last edit
        let reported = |id: &str, m: &serde_json::Map<String, Value>| {
            gone.get(id).is_some_and(|&at| {
                let edited = ["editedAt", "updatedAt"].iter().filter_map(|k| m.get(*k).and_then(timestamp)).max();
                match at {
                    None => true,
                    Some(at) => edited.is_none_or(|e| e <= at),
                }
            })
        };
        let mut extra_missing: HashMap<String, HashSet<NaiveDate>> = HashMap::new();
        // series whose base an occurrence reports as deleted
        let mut dead_series: HashSet<String> = HashSet::new();
        let mut series_docs = Vec::new();
        for (id, m) in docs {
            if let (Some(g), Some(i)) = (m.get("sortGroupIndex").and_then(Value::as_i64), m.get("sortIndex").and_then(Value::as_i64)) {
                out.order.insert(id.clone(), (g, i));
            }
            let missing: HashSet<NaiveDate> = m
                .get("missingDates")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|d| d.as_str().and_then(parse_ymd)).collect())
                .unwrap_or_default();
            let base_deleted = m.get("isBaseDeleted").and_then(Value::as_bool).unwrap_or(false);
            // the task itself, or (for a stored occurrence) its whole series, was deleted
            let series_gone = m.get("recurringTodoId").and_then(Value::as_str).is_some_and(|s| reported(s, &m));
            let reported_gone = reported(&id, &m) || series_gone;
            let mut keep: serde_json::Map<String, Value> =
                m.iter().filter(|(k, _)| KEEP.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect();
            keep.insert("id".into(), Value::String(id.clone()));
            let Ok(task) = serde_json::from_value::<Task>(Value::Object(keep)) else { continue };
            let Some(cal_id) = task.calendar_id.clone() else { continue };
            let cal = out.cals.entry(cal_id).or_default();
            if let Some(series) = &task.recurring_todo_id {
                // a stored occurrence: the series skips the day it stands for (also when the
                // occurrence itself was deleted)
                cal.stored.insert(id.clone());
                extra_missing.entry(series.clone()).or_default().extend(missing.iter().copied());
                if base_deleted {
                    dead_series.insert(series.clone());
                }
            }
            let is_series = task.recurring_todo_id.is_none() && (task.freq.unwrap_or(0) > 0 || task.recurrence.as_deref().is_some_and(|r| !r.is_empty()));
            if is_series {
                if !task.is_deleted() && !base_deleted && !reported_gone {
                    series_docs.push((task, missing));
                }
                continue;
            }
            if task.is_deleted() || reported_gone {
                continue;
            }
            match task.date.as_deref().and_then(parse_ymd) {
                Some(d) => cal.by_day.entry(d).or_default().push(task),
                None if task.list_id.is_some() => cal.someday.push(task),
                None => {}
            }
        }
        for (task, mut missing) in series_docs {
            if dead_series.contains(&task.id) {
                continue;
            }
            let Some(start) = task.extra.get("dtStart").and_then(Value::as_str).and_then(parse_ymd).or_else(|| task.date.as_deref().and_then(parse_ymd)) else {
                continue;
            };
            let Some(rule) = Rule::for_task(&task, start) else { continue };
            missing.extend(extra_missing.remove(&task.id).unwrap_or_default());
            let Some(cal) = task.calendar_id.clone() else { continue };
            out.cals.entry(cal).or_default().series.push(Series { base: task, rule, start, missing });
        }
        out
    }

    /// Whether this calendar has anything cached at all.
    pub fn has_calendar(&self, calendar: &str) -> bool {
        self.cals.contains_key(calendar)
    }

    /// The tasks shown on `day` (or, for `someday()`, all someday-list tasks).
    pub fn day(&self, calendar: &str, day: NaiveDate) -> Vec<Task> {
        let Some(cal) = self.cals.get(calendar) else { return Vec::new() };
        if day == someday() {
            return cal.someday.clone();
        }
        let mut tasks = cal.by_day.get(&day).cloned().unwrap_or_default();
        let ymd = day.format("%Y%m%d").to_string();
        for s in &cal.series {
            if day < s.start || s.missing.contains(&day) || !s.rule.occurs(s.start, day) {
                continue;
            }
            let occ_id = format!("{}_{ymd}", s.base.id);
            if cal.stored.contains(&occ_id) || self.gone.contains(&occ_id) {
                continue; // stored version is in by_day (on whatever date it now has), or deleted
            }
            let mut t = s.base.clone();
            t.id = occ_id;
            t.date = Some(day.format("%Y-%m-%d").to_string());
            t.done = false;
            t.is_virtual = true;
            t.recurring_todo_id = Some(s.base.id.clone());
            t.is_base = None;
            // a timed event keeps its time of day on each occurrence
            if let Some(iso) = &s.base.iso_date {
                if iso.len() > 10 {
                    t.iso_date = Some(format!("{}{}", day.format("%Y-%m-%d"), &iso[10..]));
                }
            }
            tasks.push(t);
        }
        tasks
    }
}

/// Task or series id -> when Tweek reported it deleted (None: time unknown).
type Gone = HashMap<String, Option<DateTime<Utc>>>;

fn note_gone(gone: &mut Gone, id: &str, at: Option<&Value>) {
    let at = at.and_then(timestamp);
    let slot = gone.entry(id.to_string()).or_insert(at);
    // keep the latest report; an unknown time counts as "after every edit"
    *slot = match (*slot, at) {
        (Some(a), Some(b)) => Some(a.max(b)),
        _ => None,
    };
}

fn timestamp(v: &Value) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(v.as_str()?).ok().map(|t| t.with_timezone(&Utc))
}

// ---- recurrence --------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq)]
enum Freq {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

#[derive(Debug, Clone)]
struct Rule {
    freq: Freq,
    interval: u32,
    /// (ordinal, weekday): ordinal 0 = every such weekday, n = nth, -n = nth from the end.
    by_day: Vec<(i32, Weekday)>,
    by_month_day: Vec<i32>,
    by_month: Vec<u32>,
    until: Option<NaiveDate>,
    count: Option<u32>,
    wkst: Weekday,
}

impl Rule {
    fn base(freq: Freq) -> Rule {
        Rule { freq, interval: 1, by_day: vec![], by_month_day: vec![], by_month: vec![], until: None, count: None, wkst: Weekday::Mon }
    }

    fn for_task(t: &Task, _start: NaiveDate) -> Option<Rule> {
        if let Some(r) = t.recurrence.as_deref().filter(|r| r.contains("FREQ=")) {
            return Rule::parse(r);
        }
        use Weekday::*;
        Some(match t.freq.unwrap_or(0) {
            1 => Rule::base(Freq::Daily),
            2 => Rule::base(Freq::Weekly),
            3 => Rule::base(Freq::Monthly),
            4 => Rule::base(Freq::Yearly),
            5 => Rule { by_day: [Mon, Tue, Wed, Thu, Fri].iter().map(|d| (0, *d)).collect(), ..Rule::base(Freq::Daily) },
            6 => Rule { interval: 2, ..Rule::base(Freq::Weekly) },
            _ => return None,
        })
    }

    fn parse(s: &str) -> Option<Rule> {
        let body = s.trim().trim_start_matches("RRULE:");
        let mut r = Rule::base(Freq::Daily);
        let mut freq = None;
        for part in body.split(';') {
            let (k, v) = part.split_once('=')?;
            match k {
                "FREQ" => {
                    freq = Some(match v {
                        "DAILY" => Freq::Daily,
                        "WEEKLY" => Freq::Weekly,
                        "MONTHLY" => Freq::Monthly,
                        "YEARLY" => Freq::Yearly,
                        _ => return None, // hourly etc.: not a day-level repeat
                    })
                }
                "INTERVAL" => r.interval = v.parse().ok().filter(|n| *n > 0)?,
                "COUNT" => r.count = v.parse().ok(),
                "UNTIL" => r.until = NaiveDate::parse_from_str(v.get(..8)?, "%Y%m%d").ok(),
                "WKST" => r.wkst = weekday(v)?,
                "BYDAY" => {
                    for d in v.split(',') {
                        let (n, wd) = d.split_at(d.len().checked_sub(2)?);
                        let ord = if n.is_empty() { 0 } else { n.trim_start_matches('+').parse().ok()? };
                        r.by_day.push((ord, weekday(wd)?));
                    }
                }
                "BYMONTHDAY" => r.by_month_day = v.split(',').filter_map(|x| x.parse().ok()).collect(),
                "BYMONTH" => r.by_month = v.split(',').filter_map(|x| x.parse().ok()).collect(),
                _ => {}
            }
        }
        r.freq = freq?;
        Some(r)
    }

    /// Does the series that starts on `start` have an occurrence on `day`?
    fn occurs(&self, start: NaiveDate, day: NaiveDate) -> bool {
        if day < start || self.until.is_some_and(|u| day > u) {
            return false;
        }
        if !self.matches(start, day) {
            return false;
        }
        match self.count {
            None => true,
            // the nth occurrence must be within COUNT: count matches from the start
            Some(c) => {
                let mut n = 0;
                let mut d = start;
                while d <= day {
                    if self.matches(start, d) {
                        n += 1;
                        if n > c {
                            return false;
                        }
                    }
                    d += Duration::days(1);
                }
                true
            }
        }
    }

    fn matches(&self, start: NaiveDate, day: NaiveDate) -> bool {
        let iv = i64::from(self.interval);
        let in_months = self.by_month.is_empty() || self.by_month.contains(&day.month());
        match self.freq {
            Freq::Daily => {
                (day - start).num_days() % iv == 0 && in_months && self.weekday_ok(day) && self.month_day_ok(day)
            }
            Freq::Weekly => {
                let week = |d: NaiveDate| d - Duration::days(i64::from(d.weekday().days_since(self.wkst)));
                let weeks = (week(day) - week(start)).num_days() / 7;
                if weeks % iv != 0 || !in_months {
                    return false;
                }
                if self.by_day.is_empty() { day.weekday() == start.weekday() } else { self.weekday_ok(day) }
            }
            Freq::Monthly => {
                let months = (day.year() - start.year()) * 12 + day.month() as i32 - start.month() as i32;
                if months % self.interval as i32 != 0 || !in_months {
                    return false;
                }
                self.in_month(start, day)
            }
            Freq::Yearly => {
                if (day.year() - start.year()) % self.interval as i32 != 0 {
                    return false;
                }
                let months_ok = if self.by_month.is_empty() { day.month() == start.month() } else { self.by_month.contains(&day.month()) };
                months_ok && self.in_month(start, day)
            }
        }
    }

    /// Day-in-month rule shared by MONTHLY and YEARLY.
    fn in_month(&self, start: NaiveDate, day: NaiveDate) -> bool {
        if !self.by_month_day.is_empty() {
            return self.month_day_ok(day);
        }
        if !self.by_day.is_empty() {
            return self.by_day.iter().any(|&(ord, wd)| day.weekday() == wd && (ord == 0 || nth_in_month(day) == ord || nth_from_end(day) == ord));
        }
        day.day() == start.day()
    }

    fn weekday_ok(&self, day: NaiveDate) -> bool {
        self.by_day.is_empty() || self.by_day.iter().any(|&(_, wd)| wd == day.weekday())
    }

    fn month_day_ok(&self, day: NaiveDate) -> bool {
        if self.by_month_day.is_empty() {
            return true;
        }
        let last = last_day_of_month(day);
        self.by_month_day.iter().any(|&n| (n > 0 && day.day() as i32 == n) || (n < 0 && (last as i32 + 1 + n) == day.day() as i32))
    }
}

fn weekday(s: &str) -> Option<Weekday> {
    Some(match s {
        "MO" => Weekday::Mon,
        "TU" => Weekday::Tue,
        "WE" => Weekday::Wed,
        "TH" => Weekday::Thu,
        "FR" => Weekday::Fri,
        "SA" => Weekday::Sat,
        "SU" => Weekday::Sun,
        _ => return None,
    })
}

fn nth_in_month(d: NaiveDate) -> i32 {
    (d.day() as i32 - 1) / 7 + 1
}

fn nth_from_end(d: NaiveDate) -> i32 {
    -((last_day_of_month(d) as i32 - d.day() as i32) / 7 + 1)
}

fn last_day_of_month(d: NaiveDate) -> u32 {
    let (y, m) = if d.month() == 12 { (d.year() + 1, 1) } else { (d.year(), d.month() + 1) };
    NaiveDate::from_ymd_opt(y, m, 1).map(|n| n.pred_opt().map(|p| p.day()).unwrap_or(28)).unwrap_or(28)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> NaiveDate {
        parse_ymd(s).unwrap()
    }

    #[test]
    fn rrule_patterns() {
        let fourth_sun = Rule::parse("RRULE:FREQ=MONTHLY;WKST=MO;INTERVAL=1;BYDAY=4SU").unwrap();
        assert!(fourth_sun.occurs(d("2025-10-26"), d("2026-12-27")));
        assert!(!fourth_sun.occurs(d("2025-10-26"), d("2026-12-20")));

        let fortnight = Rule::parse("RRULE:FREQ=WEEKLY;WKST=MO;INTERVAL=2;BYDAY=SU").unwrap();
        assert!(fortnight.occurs(d("2026-09-06"), d("2026-12-13")));
        assert!(!fortnight.occurs(d("2026-09-06"), d("2026-12-20")));

        let birthday = Rule::parse("RRULE:FREQ=YEARLY;BYMONTH=12;BYMONTHDAY=9").unwrap();
        assert!(birthday.occurs(d("2022-12-09"), d("2026-12-09")));
        assert!(!birthday.occurs(d("2022-12-09"), d("2026-12-10")));

        let plain_yearly = Rule::parse("RRULE:FREQ=YEARLY;WKST=MO;INTERVAL=1").unwrap();
        assert!(plain_yearly.occurs(d("2020-12-02"), d("2026-12-02")));

        let weekdays_until = Rule::parse("RRULE:BYDAY=MO,TU,WE,TH,FR;FREQ=WEEKLY;INTERVAL=1;UNTIL=20260529T000000Z").unwrap();
        assert!(weekdays_until.occurs(d("2026-05-11"), d("2026-05-29")));
        assert!(!weekdays_until.occurs(d("2026-05-11"), d("2026-05-30")));
        assert!(!weekdays_until.occurs(d("2026-05-11"), d("2026-06-01")));

        let three = Rule::parse("RRULE:FREQ=DAILY;COUNT=3").unwrap();
        assert!(three.occurs(d("2026-01-01"), d("2026-01-03")));
        assert!(!three.occurs(d("2026-01-01"), d("2026-01-04")));

        let last_fri = Rule::parse("RRULE:FREQ=MONTHLY;BYDAY=-1FR").unwrap();
        assert!(last_fri.occurs(d("2026-01-01"), d("2026-12-25")));
        assert!(!last_fri.occurs(d("2026-01-01"), d("2026-12-18")));
    }

    #[test]
    fn days_combine_stored_tasks_and_series() {
        let doc = |id: &str, v: Value| (id.to_string(), v.as_object().unwrap().clone());
        let lt = LocalTasks::build(vec![
            doc("a", serde_json::json!({"calendarId": "c", "text": "Plain", "done": false, "date": "2026-12-18", "sortGroupIndex": 0, "sortIndex": 5})),
            doc("s", serde_json::json!({"calendarId": "c", "text": "Weekly", "done": false, "date": "2026-12-04", "dtStart": "2026-12-04", "freq": 2, "missingDates": ["2026-12-25"]})),
            doc("s_20261211", serde_json::json!({"calendarId": "c", "text": "Weekly", "done": true, "date": "2026-12-11", "recurringTodoId": "s"})),
            doc("gone", serde_json::json!({"calendarId": "c", "text": "Deleted", "done": false, "date": "2026-12-18", "deleted": true})),
            doc("dead", serde_json::json!({"calendarId": "c", "text": "Gone series", "done": false, "dtStart": "2026-12-01", "freq": 1})),
            doc("dead_20261205", serde_json::json!({"calendarId": "c", "text": "Gone series", "done": false, "date": "2026-12-05", "recurringTodoId": "dead", "deleted": true, "isBaseDeleted": true})),
            doc("l", serde_json::json!({"calendarId": "c", "text": "Someday", "done": false, "date": null, "listId": "L1"})),
        ], &Gone::new());
        let ids = |day: &str| -> Vec<String> { lt.day("c", d(day)).into_iter().map(|t| t.id).collect() };
        assert_eq!(ids("2026-12-18"), vec!["a", "s_20261218"]);
        assert_eq!(ids("2026-12-11"), vec!["s_20261211"], "stored occurrence replaces the computed one");
        assert!(ids("2026-12-25").is_empty(), "missing date skipped");
        assert_eq!(ids("9999-12-31"), vec!["l"]);
        assert_eq!(lt.order.get("a"), Some(&(0, 5)));
        let virt = &lt.day("c", d("2026-12-18"))[1];
        assert!(virt.is_virtual && !virt.done && virt.recurring_todo_id.as_deref() == Some("s"));
    }

    #[test]
    fn tasks_tweek_reports_deleted_are_hidden() {
        let doc = |id: &str, v: Value| (id.to_string(), v.as_object().unwrap().clone());
        let at = |s: &str| Some(timestamp(&Value::String(s.into())).unwrap());
        let mut gone = Gone::new();
        // deleted on another device: only the change feed knows, the cached copy looks alive
        gone.insert("run".into(), at("2026-12-18T16:09:45.441Z"));
        // deleted, then brought back (edited after the delete)
        gone.insert("back".into(), at("2026-12-18T10:00:00Z"));
        // deletion time unknown
        gone.insert("old".into(), None);
        // one occurrence of a series, and a whole series
        gone.insert("s_20261218".into(), at("2026-12-17T00:00:00Z"));
        gone.insert("dead".into(), at("2026-12-17T00:00:00Z"));
        // a day of a series deleted elsewhere, never stored here
        gone.insert("s_20261221".into(), at("2026-12-17T00:00:00Z"));
        let lt = LocalTasks::build(
            vec![
                doc("run", serde_json::json!({"calendarId": "c", "text": "Run", "done": false, "date": "2026-12-19", "updatedAt": "2026-12-17T14:44:24.752Z"})),
                doc("back", serde_json::json!({"calendarId": "c", "text": "Back", "done": false, "date": "2026-12-19", "editedAt": "2026-12-18T11:00:00Z"})),
                doc("old", serde_json::json!({"calendarId": "c", "text": "Old", "done": false, "date": "2026-12-19", "updatedAt": "2026-12-01T00:00:00Z"})),
                doc("keep", serde_json::json!({"calendarId": "c", "text": "Keep", "done": false, "date": "2026-12-19"})),
                doc("s", serde_json::json!({"calendarId": "c", "text": "Daily", "done": false, "dtStart": "2026-12-01", "freq": 1})),
                doc("s_20261218", serde_json::json!({"calendarId": "c", "text": "Daily", "done": false, "date": "2026-12-18", "recurringTodoId": "s"})),
                doc("dead", serde_json::json!({"calendarId": "c", "text": "Gone series", "done": false, "dtStart": "2026-12-01", "freq": 1})),
                // a stored (ticked) day of the deleted series, not flagged itself
                doc("dead_20261210", serde_json::json!({"calendarId": "c", "text": "Gone series", "done": true, "date": "2026-12-10", "recurringTodoId": "dead", "updatedAt": "2026-12-10T08:00:00Z"})),
            ],
            &gone,
        );
        let ids = |day: &str| -> Vec<String> { lt.day("c", d(day)).into_iter().map(|t| t.id).collect() };
        assert_eq!(ids("2026-12-19"), vec!["back", "keep", "s_20261219"]);
        assert!(ids("2026-12-18").is_empty(), "deleted occurrence is neither shown nor recomputed");
        assert_eq!(ids("2026-12-20"), vec!["s_20261220"], "the deleted series computes nothing");
        assert!(ids("2026-12-10").iter().all(|i| i != "dead_20261210"), "stored days of a deleted series are hidden");
        assert!(ids("2026-12-21").is_empty(), "a day deleted elsewhere is not computed");
    }
}



