//! Date helpers: API date strings, header labels, query windows and occurrence ids.

use chrono::{Datelike, NaiveDate};

/// Longest window `expand=occurrences` accepts, in days between `dateFrom` and `dateTo`.
pub const MAX_WINDOW_DAYS: i64 = 92;

pub fn ymd(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

pub fn parse_ymd(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d").ok()
}

/// Header text, e.g. ("dec 17", "thu").
pub fn header_labels(d: NaiveDate) -> (String, String) {
    let date = format!("{} {}", d.format("%b").to_string().to_lowercase(), d.day());
    let weekday = d.format("%a").to_string().to_lowercase();
    (date, weekday)
}

/// A validated, inclusive `dateFrom..=dateTo` query window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub from: NaiveDate,
    pub to: NaiveDate,
}

impl Window {
    pub fn new(from: NaiveDate, to: NaiveDate) -> Result<Self, String> {
        if to < from {
            return Err(format!("dateTo {to} is before dateFrom {from}"));
        }
        let span = (to - from).num_days();
        if span > MAX_WINDOW_DAYS {
            return Err(format!("window of {span} days exceeds {MAX_WINDOW_DAYS}"));
        }
        Ok(Self { from, to })
    }

    pub fn day(d: NaiveDate) -> Self {
        Self { from: d, to: d }
    }

    pub fn contains(&self, d: NaiveDate) -> bool {
        d >= self.from && d <= self.to
    }
}

/// Id of a computed occurrence: `<taskId>_yyyyMMdd`.
pub fn occurrence_id(task_id: &str, d: NaiveDate) -> String {
    format!("{task_id}_{}", d.format("%Y%m%d"))
}

/// Split an occurrence id back into its base id and date.
pub fn parse_occurrence_id(id: &str) -> Option<(&str, NaiveDate)> {
    let (base, date) = id.rsplit_once('_')?;
    if base.is_empty() || date.len() != 8 || !date.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let d = NaiveDate::parse_from_str(date, "%Y%m%d").ok()?;
    Some((base, d))
}

/// The machine's IANA time zone, falling back to Australia/Sydney.
pub fn local_timezone() -> String {
    iana_time_zone::get_timezone()
        .ok()
        .filter(|tz| tz.contains('/'))
        .unwrap_or_else(|| "Australia/Sydney".to_string())
}

pub fn today() -> NaiveDate {
    chrono::Local::now().date_naive()
}

/// Stand-in "day" for a calendar's someday lists, so they share the day cache and fetch
/// paths. Far in the future, so it is never "today" and never pruned as old.
pub fn someday() -> NaiveDate {
    NaiveDate::from_ymd_opt(9999, 12, 31).expect("valid date")
}

/// Format a day the way Tweek's profile says, e.g. "MM-DD-YYYY" -> "12-17-2026".
pub fn format_date(day: NaiveDate, fmt: &str) -> String {
    use chrono::Datelike;
    fmt.replace("YYYY", &format!("{:04}", day.year()))
        .replace("YY", &format!("{:02}", day.year() % 100))
        .replace("MM", &format!("{:02}", day.month()))
        .replace("DD", &format!("{:02}", day.day()))
}

/// Week number with weeks starting on `starts_on` (0 = Sunday … 6 = Saturday).
/// Monday uses ISO weeks, like Tweek; other starts count from the week holding Jan 1.
pub fn week_number(day: NaiveDate, starts_on: u32) -> u32 {
    use chrono::Datelike;
    if starts_on == 1 {
        return day.iso_week().week();
    }
    let jan1 = NaiveDate::from_ymd_opt(day.year(), 1, 1).expect("valid date");
    let offset = (jan1.weekday().num_days_from_sunday() + 7 - starts_on % 7) % 7;
    (day.ordinal0() + offset) / 7 + 1
}

mod tests {
    use super::*;

    #[test]
    fn formats_dates_and_weeks() {
        let d = parse_ymd("2026-12-17").unwrap();
        assert_eq!(format_date(d, "MM-DD-YYYY"), "12-17-2026");
        assert_eq!(format_date(d, "DD/MM/YY"), "17/12/26");
        assert_eq!(week_number(d, 1), 51);
        assert_eq!(week_number(parse_ymd("2026-12-28").unwrap(), 1), 53);
        // Sunday start: Jan 1 2026 is a Thursday, so Jan 4 (Sunday) begins week 2
        assert_eq!(week_number(parse_ymd("2026-01-03").unwrap(), 0), 1);
        assert_eq!(week_number(parse_ymd("2026-01-04").unwrap(), 0), 2);
    }

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn formats_and_parses_ymd() {
        assert_eq!(ymd(d(2026, 7, 6)), "2026-07-06");
        assert_eq!(parse_ymd("2026-12-17"), Some(d(2026, 12, 17)));
        assert_eq!(parse_ymd("2026-13-01"), None);
        assert_eq!(parse_ymd("someday-list-id"), None);
    }

    #[test]
    fn header_matches_mockup() {
        assert_eq!(header_labels(d(2026, 12, 17)), ("dec 17".into(), "thu".into()));
        assert_eq!(header_labels(d(2027, 1, 1)), ("jan 1".into(), "fri".into()));
    }

    #[test]
    fn window_limits() {
        let from = d(2026, 1, 1);
        assert!(Window::new(from, from).is_ok());
        assert!(Window::new(from, from + chrono::Days::new(92)).is_ok());
        assert!(Window::new(from, from + chrono::Days::new(93)).is_err());
        assert!(Window::new(from, d(2025, 12, 31)).is_err());
        let w = Window::day(from);
        assert!(w.contains(from));
        assert!(!w.contains(d(2026, 1, 2)));
    }

    #[test]
    fn occurrence_ids_round_trip() {
        let id = occurrence_id("abc_DEF", d(2026, 7, 6));
        assert_eq!(id, "abc_DEF_20260706");
        assert_eq!(parse_occurrence_id(&id), Some(("abc_DEF", d(2026, 7, 6))));
        assert_eq!(parse_occurrence_id("plainId"), None);
        assert_eq!(parse_occurrence_id("abc_2026070"), None);
        assert_eq!(parse_occurrence_id("_20260706"), None);
        assert_eq!(parse_occurrence_id("abc_20261340"), None);
    }
}
