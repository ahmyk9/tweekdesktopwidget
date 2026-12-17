//! Read-only peek at the Tweek desktop app's local data, to follow settings the public
//! API doesn't expose: the per-calendar task options (move uncompleted, sort timed,
//! sort / hide completed) and the profile's week start and date format.
//!
//! The Tweek app (Electron) caches its Firestore documents in Chromium's IndexedDB, a
//! LevelDB folder. We never open it as a database (Tweek holds the lock); we read the
//! files, decompress the table blocks, and pick out only the named fields below.
//! Nothing else in those files is kept, logged or sent anywhere.
//!
//! This depends on Tweek internals, so every step is best-effort: if anything doesn't
//! look as expected the result is simply empty and the widget uses its own toggles.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// The task options of one calendar. `None` = not found in Tweek's data.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FoundPrefs {
    pub move_uncompleted: Option<bool>,
    pub move_recurring: Option<bool>,
    pub sort_timed: Option<bool>,
    pub sort_completed: Option<bool>,
    pub hide_completed: Option<bool>,
}

impl FoundPrefs {
    pub fn any(&self) -> bool {
        self.move_uncompleted.is_some()
            || self.move_recurring.is_some()
            || self.sort_timed.is_some()
            || self.sort_completed.is_some()
            || self.hide_completed.is_some()
    }

    fn set(&mut self, field: &str, value: bool) {
        let slot = match field {
            "moveUncompletedTodos" => &mut self.move_uncompleted,
            "moveUncompletedRecurrentTodos" => &mut self.move_recurring,
            "sortTimedTodos" => &mut self.sort_timed,
            "sortCompletedTodos" => &mut self.sort_completed,
            "hideCompletedTodos" => &mut self.hide_completed,
            _ => return,
        };
        *slot = Some(value);
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LocalTweek {
    pub calendars: HashMap<String, FoundPrefs>,
    /// 0 = Sunday … 6 = Saturday, as Tweek stores it.
    pub week_starts_on: Option<u32>,
    /// e.g. "MM-DD-YYYY".
    pub date_format: Option<String>,
    /// Task id -> (sortGroupIndex, sortIndex): the order tasks have in the Tweek app.
    /// The public API doesn't return these, so they only come from the app's own data.
    pub order: HashMap<String, (i64, i64)>,
}

const FIELDS: [&str; 5] = [
    "moveUncompletedRecurrentTodos", // before moveUncompletedTodos: longest match first
    "moveUncompletedTodos",
    "sortTimedTodos",
    "sortCompletedTodos",
    "hideCompletedTodos",
];

pub fn data_dir() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    let dir = Path::new(&appdata).join(r"Tweek\Partitions\tweek\IndexedDB\https_tweek.so_0.indexeddb.leveldb");
    dir.is_dir().then_some(dir)
}

/// Read Tweek's settings. `calendar_ids` are the calendars the API returned; only
/// options attached to one of those ids are taken.
pub fn read(calendar_ids: &[String]) -> Option<LocalTweek> {
    let dir = data_dir()?;
    let mut tables: Vec<(u64, PathBuf)> = Vec::new();
    let mut logs: Vec<(u64, PathBuf)> = Vec::new();
    for entry in std::fs::read_dir(&dir).ok()?.flatten() {
        let path = entry.path();
        let Some(num) = path.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse::<u64>().ok()) else {
            continue;
        };
        match path.extension().and_then(|e| e.to_str()) {
            Some("ldb") | Some("sst") => tables.push((num, path)),
            Some("log") => logs.push((num, path)),
            _ => {}
        }
    }
    tables.sort();
    logs.sort();

    let mut out = LocalTweek::default();
    // Older first, newer overwrite: tables by file number, then the write-ahead logs.
    // Inside one table a key's newest version comes first, so there the first hit wins.
    for (_, path) in &tables {
        if let Some(bytes) = std::fs::read(path).ok().and_then(|b| table_blocks(&b)) {
            scan(&bytes, calendar_ids, &mut out, true);
            scan_order(&bytes, &mut out.order, true);
        }
    }
    for (_, path) in &logs {
        if let Ok(b) = std::fs::read(path) {
            let raw = log_records(&b);
            scan(&raw, calendar_ids, &mut out, false);
            scan_order(&raw, &mut out.order, false);
        }
    }
    (out.week_starts_on.is_some() || out.date_format.is_some() || !out.calendars.is_empty()).then_some(out)
}

/// Task order: each `documents/todos/<id>` record carries `sortGroupIndex` and
/// `sortIndex` integer fields somewhere after its name.
fn scan_order(raw: &[u8], out: &mut HashMap<String, (i64, i64)>, first_wins: bool) {
    const NAME: &[u8] = b"documents/todos/";
    let text: Vec<u8> = raw.iter().copied().filter(|&b| b != 0).collect();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut i = 0;
    while let Some(k) = find(&text[i..], NAME) {
        let start = i + k + NAME.len();
        let id: String = text[start..].iter().take_while(|c| c.is_ascii_alphanumeric()).map(|&c| c as char).collect();
        // the record runs until the next document name (or a few KB at most)
        let end = find(&text[start..], NAME).map(|e| start + e).unwrap_or(text.len()).min(start + 4096);
        i = start;
        if id.len() < 16 || id.len() > 40 {
            continue;
        }
        let rec = &text[start..end];
        let (Some(group), Some(index)) = (int_field(rec, b"sortGroupIndex"), int_field(rec, b"sortIndex")) else {
            continue;
        };
        if first_wins && !seen.insert(id.clone()) {
            continue;
        }
        out.insert(id, (group, index));
    }
}

/// `<name>` … `integerValue` … digits, as Firestore serializes an integer field.
fn int_field(rec: &[u8], name: &[u8]) -> Option<i64> {
    let mut i = 0;
    while let Some(k) = find(&rec[i..], name) {
        let after = i + k + name.len();
        i = after;
        let window = &rec[after..(after + 24).min(rec.len())];
        let Some(v) = find(window, b"integerValue") else { continue };
        let digits_from = after + v + b"integerValue".len();
        let tail = &rec[digits_from..(digits_from + 8).min(rec.len())];
        let Some(d) = tail.iter().position(|c| c.is_ascii_digit() || *c == b'-') else { continue };
        let s: String = rec[digits_from + d..]
            .iter()
            .enumerate()
            .take_while(|(j, c)| c.is_ascii_digit() || (*j == 0 && **c == b'-'))
            .map(|(_, &c)| c as char)
            .collect();
        if let Ok(n) = s.parse() {
            return Some(n);
        }
    }
    None
}

/// Calls `on_change` (on a background thread) shortly after a task changes in the Tweek
/// app, whether edited there or synced in from the cloud. The app also rewrites
/// bookkeeping records every few seconds, so only new log bytes that touch a task count.
pub fn watch(on_change: impl Fn() + Send + 'static) {
    let Some(dir) = data_dir() else { return };
    std::thread::Builder::new()
        .name("tweek-watch".into())
        .spawn(move || {
            let mut sizes: HashMap<PathBuf, u64> = HashMap::new();
            let mut first = true;
            let mut pending = false;
            loop {
                let mut touched = false;
                let mut seen: HashMap<PathBuf, u64> = HashMap::new();
                for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                    let path = e.path();
                    if path.extension().and_then(|x| x.to_str()) != Some("log") {
                        continue;
                    }
                    let Ok(len) = e.metadata().map(|m| m.len()) else { continue };
                    let from = sizes.get(&path).copied().unwrap_or(0);
                    if !first && len > from && new_bytes_touch_tasks(&path, if len >= from { from } else { 0 }) {
                        touched = true;
                    }
                    seen.insert(path, len);
                }
                sizes = seen;
                first = false;
                if touched {
                    pending = true; // fire after one quiet tick, so a burst counts once
                } else if pending {
                    pending = false;
                    on_change();
                }
                std::thread::sleep(std::time::Duration::from_millis(700));
            }
        })
        .ok();
}

fn new_bytes_touch_tasks(path: &Path, from: u64) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    if f.seek(SeekFrom::Start(from)).is_err() {
        return false;
    }
    let mut buf = Vec::new();
    if f.take(8 << 20).read_to_end(&mut buf).is_err() {
        return false;
    }
    let text: Vec<u8> = buf.into_iter().filter(|&b| b != 0).collect();
    find(&text, b"documents/todos/").is_some()
}

/// Pick the fields out of raw (decompressed) bytes.
fn scan(raw: &[u8], calendar_ids: &[String], out: &mut LocalTweek, first_wins: bool) {
    // Chromium stores JS strings as Latin-1 or UTF-16: dropping NULs turns both into
    // searchable ASCII for the field names and values we look for.
    let text: Vec<u8> = raw.iter().copied().filter(|&b| b != 0).collect();
    let mut seen_here: HashMap<(String, &str), ()> = HashMap::new();
    let mut seen_profile: (bool, bool) = (false, false);
    let mut current: Option<String> = None;
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        // context: the calendar a document belongs to
        if let Some(id) = calendar_at(rest, calendar_ids) {
            current = Some(id.to_string());
            i += 1;
            continue;
        }
        if let Some((field, value, len)) = field_at(rest) {
            if let Some(cal) = &current {
                let key = (cal.clone(), field);
                if !(first_wins && seen_here.contains_key(&key)) {
                    out.calendars.entry(cal.clone()).or_default().set(field, value);
                    seen_here.insert(key, ());
                }
            }
            i += len;
            continue;
        }
        if let Some((n, len)) = number_after(rest, b"\"weekStartsOn\":") {
            if n <= 6 && !(first_wins && seen_profile.0) {
                out.week_starts_on = Some(n);
                seen_profile.0 = true;
            }
            i += len;
            continue;
        }
        if let Some((fmt, len)) = string_after(rest, b"\"dateFormat\":\"") {
            if is_date_format(&fmt) && !(first_wins && seen_profile.1) {
                out.date_format = Some(fmt);
                seen_profile.1 = true;
            }
            i += len;
            continue;
        }
        i += 1;
    }
}

/// `"id":"<cal>"` (JSON cache) or `calendars/<cal>` (Firestore document path).
fn calendar_at<'a>(s: &[u8], ids: &'a [String]) -> Option<&'a str> {
    let after = if let Some(r) = s.strip_prefix(b"\"id\":\"") {
        r
    } else if let Some(r) = s.strip_prefix(b"calendars/") {
        r
    } else {
        return None;
    };
    ids.iter().find(|id| after.starts_with(id.as_bytes())).map(|s| s.as_str())
}

/// A field name followed by its boolean: `"name":true` (JSON) or
/// `name … booleanValue T|F` (Firestore value inside a serialized JS object).
fn field_at(s: &[u8]) -> Option<(&'static str, bool, usize)> {
    let field = FIELDS.iter().find(|f| s.starts_with(f.as_bytes()))?;
    let rest = &s[field.len()..];
    if let Some(r) = rest.strip_prefix(b"\":") {
        if r.starts_with(b"true") {
            return Some((field, true, field.len() + 6));
        }
        if r.starts_with(b"false") {
            return Some((field, false, field.len() + 7));
        }
    }
    // a few tag/length bytes, then "booleanValue", then T or F
    let window = &rest[..rest.len().min(8)];
    let pos = find(window, b"boolean").or_else(|| find(&rest[..rest.len().min(24)], b"booleanValue"))?;
    let after = &rest[pos..];
    let v = after.strip_prefix(b"booleanValue")?;
    let flag = v.iter().take(3).find(|&&b| b == b'T' || b == b'F')?;
    Some((field, *flag == b'T', field.len() + pos + 12))
}

fn number_after(s: &[u8], prefix: &[u8]) -> Option<(u32, usize)> {
    let r = s.strip_prefix(prefix)?;
    let digits: Vec<u8> = r.iter().copied().take_while(u8::is_ascii_digit).take(2).collect();
    let n = std::str::from_utf8(&digits).ok()?.parse().ok()?;
    Some((n, prefix.len() + digits.len()))
}

fn string_after(s: &[u8], prefix: &[u8]) -> Option<(String, usize)> {
    let r = s.strip_prefix(prefix)?;
    let end = r.iter().take(16).position(|&b| b == b'"')?;
    Some((String::from_utf8_lossy(&r[..end]).into_owned(), prefix.len() + end + 1))
}

fn is_date_format(f: &str) -> bool {
    (6..=12).contains(&f.len())
        && f.contains("YY")
        && f.chars().all(|c| matches!(c, 'Y' | 'M' | 'D' | '-' | '/' | '.' | ' '))
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

// ---- LevelDB file formats ------------------------------------------------------------

fn varint(b: &[u8], pos: &mut usize) -> Option<u64> {
    let mut v = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *b.get(*pos)?;
        *pos += 1;
        v |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

const TABLE_MAGIC: u64 = 0xdb47_7524_8b80_fb57;

/// Every data block of a table file, decompressed and concatenated.
fn table_blocks(file: &[u8]) -> Option<Vec<u8>> {
    if file.len() < 48 {
        return None;
    }
    let footer = &file[file.len() - 48..];
    if u64::from_le_bytes(footer[40..48].try_into().ok()?) != TABLE_MAGIC {
        return None;
    }
    let mut p = 0;
    let (_meta_off, _meta_len) = (varint(footer, &mut p)?, varint(footer, &mut p)?);
    let (idx_off, idx_len) = (varint(footer, &mut p)?, varint(footer, &mut p)?);
    let index = block(file, idx_off, idx_len)?;
    if index.len() < 4 {
        return None;
    }
    let restarts = u32::from_le_bytes(index[index.len() - 4..].try_into().ok()?) as usize;
    let entries_end = index.len().checked_sub(4 + restarts * 4)?;
    let mut out = Vec::new();
    let mut p = 0;
    while p < entries_end {
        let _shared = varint(&index, &mut p)?;
        let unshared = varint(&index, &mut p)? as usize;
        let value_len = varint(&index, &mut p)? as usize;
        p += unshared;
        let value = index.get(p..p + value_len)?;
        p += value_len;
        let mut q = 0;
        let (off, len) = (varint(value, &mut q)?, varint(value, &mut q)?);
        if let Some(data) = block(file, off, len) {
            out.extend_from_slice(&data);
        }
    }
    Some(out)
}

/// One block: `len` bytes, then a compression byte (0 = none, 1 = snappy) and a CRC.
fn block(file: &[u8], off: u64, len: u64) -> Option<Vec<u8>> {
    let (off, len) = (usize::try_from(off).ok()?, usize::try_from(len).ok()?);
    let data = file.get(off..off.checked_add(len)?)?;
    match file.get(off + len)? {
        0 => Some(data.to_vec()),
        1 => snap::raw::Decoder::new().decompress_vec(data).ok(),
        _ => None,
    }
}

/// The payloads of a write-ahead log: 32 KiB blocks of records with 7-byte headers.
fn log_records(file: &[u8]) -> Vec<u8> {
    const BLOCK: usize = 32 * 1024;
    let mut out = Vec::with_capacity(file.len());
    let mut block_start = 0;
    while block_start < file.len() {
        let block = &file[block_start..file.len().min(block_start + BLOCK)];
        let mut p = 0;
        while p + 7 <= block.len() {
            let len = u16::from_le_bytes([block[p + 4], block[p + 5]]) as usize;
            let kind = block[p + 6];
            if kind == 0 && len == 0 {
                break; // zero padding to the end of the block
            }
            let Some(data) = block.get(p + 7..p + 7 + len) else { break };
            out.extend_from_slice(data);
            p += 7 + len;
        }
        block_start += BLOCK;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAL: &str = "AbCdEfGhIjKlMnOpQrSt";

    #[test]
    fn reads_json_cache_fields() {
        let raw = format!(
            r#"xx{{"{CAL}":{{"id":"{CAL}","moveUncompletedRecurrentTodos":false,"sortCompletedTodos":true,"moveUncompletedTodos":true}}}}"#
        );
        let mut out = LocalTweek::default();
        scan(raw.as_bytes(), &[CAL.to_string()], &mut out, false);
        let p = &out.calendars[CAL];
        assert_eq!(p.move_uncompleted, Some(true));
        assert_eq!(p.move_recurring, Some(false));
        assert_eq!(p.sort_completed, Some(true));
        assert_eq!(p.sort_timed, None);
    }

    #[test]
    fn reads_firestore_values_and_profile() {
        let mut raw = Vec::new();
        raw.extend_from_slice(format!("documents/calendars/{CAL}\"\x06fieldso\"").as_bytes());
        raw.extend_from_slice(b"\x0esortTimedTodoso\"\x0cbooleanValueF{\x02");
        raw.extend_from_slice(b"\"\x12hideCompletedTodoso\"\x0cbooleanValueT{");
        raw.extend_from_slice(br#"{"dateFormat":"MM-DD-YYYY","weekStartsOn":1,"x":2}"#);
        let mut out = LocalTweek::default();
        scan(&raw, &[CAL.to_string()], &mut out, false);
        let p = &out.calendars[CAL];
        assert_eq!(p.sort_timed, Some(false));
        assert_eq!(p.hide_completed, Some(true));
        assert_eq!(out.week_starts_on, Some(1));
        assert_eq!(out.date_format.as_deref(), Some("MM-DD-YYYY"));
    }

    #[test]
    fn ignores_fields_without_a_known_calendar() {
        let raw = br#"{"id":"someTaskId123456789","sortTimedTodos":true}"#;
        let mut out = LocalTweek::default();
        scan(raw, &[CAL.to_string()], &mut out, false);
        assert!(out.calendars.is_empty());
    }

    #[test]
    fn first_hit_wins_inside_a_table() {
        let raw = format!(r#"{{"id":"{CAL}","sortTimedTodos":true}} {{"id":"{CAL}","sortTimedTodos":false}}"#);
        let mut out = LocalTweek::default();
        scan(raw.as_bytes(), &[CAL.to_string()], &mut out, true);
        assert_eq!(out.calendars[CAL].sort_timed, Some(true));
    }

    #[test]
    fn reads_task_order_from_firestore_records() {
        let rec = b"documents/todos/MHwFEA5Qe7DFvj0fhqhc\x01\".fields\".sortGroupIndexo\".integerValue\".0{\".texto\".stringValue\".x{\".sortIndexo\".integerValue\".4794901140000{documents/todos/AAAAAAAAAAAAAAAAAAAA\".sortIndexo\".integerValue\".-5";
        let mut out = HashMap::new();
        scan_order(rec, &mut out, false);
        assert_eq!(out.get("MHwFEA5Qe7DFvj0fhqhc"), Some(&(0, 4794901140000)));
        assert!(!out.contains_key("AAAAAAAAAAAAAAAAAAAA"), "no group index, no entry");
    }

    /// Run by hand on a machine with the Tweek app: prints only the extracted settings.
    #[test]
    #[ignore]
    fn live_read() {
        let ids: Vec<String> = std::env::var("TWEEK_CAL").map(|s| vec![s]).unwrap_or_default();
        let r = read(&ids);
        println!("{:#?}", r.as_ref().map(|r| (&r.calendars, r.week_starts_on, &r.date_format, r.order.len())));
        if let (Some(r), Ok(ids)) = (r, std::env::var("TASK_IDS")) {
            for id in ids.split(',') {
                println!("{id} {:?}", r.order.get(id));
            }
        }
    }
}


