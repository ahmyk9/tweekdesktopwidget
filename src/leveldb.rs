//! Read-only access to the Tweek desktop app's local database (Chromium IndexedDB on
//! LevelDB), enough to get the Firestore documents it caches.
//!
//! LevelDB: the current state is every key's newest entry (highest sequence number)
//! across the table files (.ldb) and the write-ahead logs (.log); a deletion entry
//! hides older values. Values are V8-serialized JS objects, decoded into JSON here.

use std::collections::HashMap;
use std::path::Path;

use serde_json::{Map, Value};

/// Every live key/value in the database at `dir`.
pub fn read_db(dir: &Path) -> Option<HashMap<Vec<u8>, Vec<u8>>> {
    let mut latest: HashMap<Vec<u8>, (u64, Option<Vec<u8>>)> = HashMap::new();
    let mut put = |key: &[u8], seq: u64, val: Option<&[u8]>| match latest.get(key) {
        Some((s, _)) if *s >= seq => {}
        _ => {
            latest.insert(key.to_vec(), (seq, val.map(<[u8]>::to_vec)));
        }
    };
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let path = e.path();
        let ext = path.extension().and_then(|x| x.to_str()).unwrap_or_default().to_string();
        // the app holds these open; a plain shared read works
        let Ok(bytes) = std::fs::read(&path) else { continue };
        match ext.as_str() {
            "ldb" | "sst" => table_entries(&bytes, &mut put),
            "log" => log_entries(&bytes, &mut put),
            _ => {}
        }
    }
    Some(latest.into_iter().filter_map(|(k, (_, v))| Some((k, v?))).collect())
}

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

fn table_entries(file: &[u8], put: &mut impl FnMut(&[u8], u64, Option<&[u8]>)) {
    let _ = (|| -> Option<()> {
        let footer = file.get(file.len().checked_sub(48)?..)?;
        if u64::from_le_bytes(footer[40..48].try_into().ok()?) != TABLE_MAGIC {
            return None;
        }
        let mut p = 0;
        let _meta = (varint(footer, &mut p)?, varint(footer, &mut p)?);
        let (idx_off, idx_len) = (varint(footer, &mut p)?, varint(footer, &mut p)?);
        let index = block(file, idx_off, idx_len)?;
        for (_, handle) in block_entries(&index) {
            let mut q = 0;
            let (off, len) = (varint(&handle, &mut q)?, varint(&handle, &mut q)?);
            let Some(data) = block(file, off, len) else { continue };
            for (ikey, value) in block_entries(&data) {
                // internal key: user key + 8 bytes (sequence << 8 | type)
                let Some(split) = ikey.len().checked_sub(8) else { continue };
                let trailer = u64::from_le_bytes(ikey[split..].try_into().ok()?);
                let (seq, kind) = (trailer >> 8, trailer & 0xff);
                put(&ikey[..split], seq, (kind == 1).then_some(&value[..]));
            }
        }
        Some(())
    })();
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

/// The entries of a block: prefix-compressed keys, then the restart array.
fn block_entries(b: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut out = Vec::new();
    let Some(restarts) = b.get(b.len().saturating_sub(4)..).and_then(|x| x.try_into().ok()).map(u32::from_le_bytes)
    else {
        return out;
    };
    let Some(end) = b.len().checked_sub(4 + restarts as usize * 4) else { return out };
    let mut key: Vec<u8> = Vec::new();
    let mut p = 0;
    while p < end {
        let (Some(shared), Some(unshared), Some(vlen)) = (varint(b, &mut p), varint(b, &mut p), varint(b, &mut p))
        else {
            break;
        };
        let (shared, unshared, vlen) = (shared as usize, unshared as usize, vlen as usize);
        let (Some(delta), Some(value)) = (b.get(p..p + unshared), b.get(p + unshared..p + unshared + vlen)) else {
            break;
        };
        key.truncate(shared);
        key.extend_from_slice(delta);
        out.push((key.clone(), value.to_vec()));
        p += unshared + vlen;
    }
    out
}

/// Write-ahead log: 32 KiB blocks of fragments (full / first / middle / last) that
/// join into write batches.
fn log_entries(file: &[u8], put: &mut impl FnMut(&[u8], u64, Option<&[u8]>)) {
    const BLOCK: usize = 32 * 1024;
    let mut record: Vec<u8> = Vec::new();
    let mut start = 0;
    while start < file.len() {
        let blk = &file[start..file.len().min(start + BLOCK)];
        let mut p = 0;
        while p + 7 <= blk.len() {
            let len = u16::from_le_bytes([blk[p + 4], blk[p + 5]]) as usize;
            let kind = blk[p + 6];
            if kind == 0 && len == 0 {
                break;
            }
            let Some(data) = blk.get(p + 7..p + 7 + len) else { break };
            match kind {
                1 => batch(data, put),
                2 => record = data.to_vec(),
                3 => record.extend_from_slice(data),
                4 => {
                    record.extend_from_slice(data);
                    batch(&record, put);
                    record.clear();
                }
                _ => {}
            }
            p += 7 + len;
        }
        start += BLOCK;
    }
}

fn batch(b: &[u8], put: &mut impl FnMut(&[u8], u64, Option<&[u8]>)) {
    if b.len() < 12 {
        return;
    }
    let mut seq = u64::from_le_bytes(b[0..8].try_into().unwrap());
    let count = u32::from_le_bytes(b[8..12].try_into().unwrap());
    let mut p = 12;
    for _ in 0..count {
        let Some(&tag) = b.get(p) else { return };
        p += 1;
        let Some(klen) = varint(b, &mut p) else { return };
        let Some(key) = b.get(p..p + klen as usize) else { return };
        p += klen as usize;
        if tag == 1 {
            let Some(vlen) = varint(b, &mut p) else { return };
            let Some(val) = b.get(p..p + vlen as usize) else { return };
            p += vlen as usize;
            put(key, seq, Some(val));
        } else {
            put(key, seq, None);
        }
        seq += 1;
    }
}

// ---- V8 values ----------------------------------------------------------------------

/// Decode an IndexedDB value (Blink + V8 serialization) into JSON.
pub fn decode_value(raw: &[u8]) -> Option<Value> {
    // skip the IndexedDB / Blink / V8 headers: version tags (0xFF + varint) and the
    // host wrapper, up to the first real value tag
    let mut p = 0;
    // IndexedDB prefixes a varint format version
    let _ = varint(raw, &mut p)?;
    loop {
        match *raw.get(p)? {
            0xFF => {
                p += 1;
                varint(raw, &mut p)?;
            }
            0x00 => p += 1,
            // Blink trailer offset: 0xFE, u64 offset, u32 size
            0xFE => p += 13,
            _ => break,
        }
    }
    let mut d = V8 { b: raw, p, depth: 0 };
    d.value()
}

struct V8<'a> {
    b: &'a [u8],
    p: usize,
    depth: u32,
}

impl V8<'_> {
    fn byte(&mut self) -> Option<u8> {
        let v = *self.b.get(self.p)?;
        self.p += 1;
        Some(v)
    }

    fn var(&mut self) -> Option<u64> {
        varint(self.b, &mut self.p)
    }

    fn bytes(&mut self, n: usize) -> Option<&[u8]> {
        let s = self.b.get(self.p..self.p.checked_add(n)?)?;
        self.p += n;
        Some(s)
    }

    fn value(&mut self) -> Option<Value> {
        self.depth += 1;
        if self.depth > 64 {
            return None;
        }
        let v = self.value_inner();
        self.depth -= 1;
        v
    }

    fn value_inner(&mut self) -> Option<Value> {
        loop {
            let tag = self.byte()?;
            return Some(match tag {
                0x00 => continue, // padding
                0xFF => {
                    self.var()?;
                    continue;
                }
                b'_' | b'0' => Value::Null,
                b'T' => Value::Bool(true),
                b'F' => Value::Bool(false),
                b'I' => {
                    let z = self.var()?;
                    Value::from(((z >> 1) as i64) ^ -((z & 1) as i64))
                }
                b'U' => Value::from(self.var()?),
                b'N' | b'D' => {
                    let f = f64::from_le_bytes(self.bytes(8)?.try_into().ok()?);
                    serde_json::Number::from_f64(f).map(Value::Number).unwrap_or(Value::Null)
                }
                b'"' => {
                    let n = self.var()? as usize;
                    Value::String(self.bytes(n)?.iter().map(|&c| c as char).collect())
                }
                b'S' => {
                    let n = self.var()? as usize;
                    Value::String(String::from_utf8_lossy(self.bytes(n)?).into_owned())
                }
                b'c' => {
                    let n = self.var()? as usize;
                    let units: Vec<u16> =
                        self.bytes(n)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                    Value::String(String::from_utf16_lossy(&units))
                }
                b'o' => {
                    let mut m = Map::new();
                    loop {
                        if self.peek_skip_padding()? == b'{' {
                            self.p += 1;
                            self.var()?;
                            break;
                        }
                        let k = self.value()?;
                        let v = self.value()?;
                        let key = match k {
                            Value::String(s) => s,
                            other => other.to_string(),
                        };
                        m.insert(key, v);
                    }
                    Value::Object(m)
                }
                b'A' => {
                    let n = self.var()? as usize;
                    let mut arr = Vec::with_capacity(n.min(4096));
                    for _ in 0..n {
                        arr.push(self.value()?);
                    }
                    // trailing named properties, then '$' numProps length
                    loop {
                        if self.peek_skip_padding()? == b'$' {
                            self.p += 1;
                            self.var()?;
                            self.var()?;
                            break;
                        }
                        self.value()?;
                        self.value()?;
                    }
                    Value::Array(arr)
                }
                b'a' => {
                    let _len = self.var()?;
                    let mut arr = Vec::new();
                    loop {
                        if self.peek_skip_padding()? == b'@' {
                            self.p += 1;
                            self.var()?;
                            self.var()?;
                            break;
                        }
                        let _k = self.value()?;
                        arr.push(self.value()?);
                    }
                    Value::Array(arr)
                }
                b'^' => {
                    self.var()?; // back-reference: not needed for Firestore documents
                    Value::Null
                }
                _ => return None,
            });
        }
    }

    fn peek_skip_padding(&mut self) -> Option<u8> {
        while *self.b.get(self.p)? == 0 {
            self.p += 1;
        }
        self.b.get(self.p).copied()
    }
}

// ---- Firestore documents --------------------------------------------------------------

/// Firestore's typed value (`{"stringValue": "x"}` …) as plain JSON.
pub fn firestore_plain(v: &Value) -> Value {
    let Some(o) = v.as_object() else { return Value::Null };
    if let Some(s) = o.get("stringValue") {
        return s.clone();
    }
    if let Some(b) = o.get("booleanValue") {
        return b.clone();
    }
    if let Some(i) = o.get("integerValue") {
        return match i {
            Value::String(s) => s.parse::<i64>().map(Value::from).unwrap_or(Value::Null),
            other => other.clone(),
        };
    }
    if let Some(d) = o.get("doubleValue") {
        return d.clone();
    }
    if let Some(t) = o.get("timestampValue") {
        return match t {
            Value::String(_) => t.clone(),
            // cached as {seconds, nanos}
            Value::Object(m) => m.get("seconds").cloned().unwrap_or(Value::Null),
            _ => Value::Null,
        };
    }
    if let Some(m) = o.get("mapValue") {
        let mut out = Map::new();
        if let Some(fields) = m.get("fields").and_then(Value::as_object) {
            for (k, v) in fields {
                out.insert(k.clone(), firestore_plain(v));
            }
        }
        return Value::Object(out);
    }
    if let Some(a) = o.get("arrayValue") {
        let items = a.get("values").and_then(Value::as_array).map(|v| v.iter().map(firestore_plain).collect());
        return Value::Array(items.unwrap_or_default());
    }
    Value::Null
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_v8_objects_and_strings() {
        // {"a": "hi", "n": 3, "t": true, "l": ["x"]}
        let mut raw = vec![0x10, 0xFF, 0x0F, b'o'];
        raw.extend_from_slice(&[b'"', 1, b'a', b'"', 2, b'h', b'i']);
        raw.extend_from_slice(&[b'"', 1, b'n', b'I', 6]);
        raw.extend_from_slice(&[b'"', 1, b't', b'T']);
        raw.extend_from_slice(&[b'"', 1, b'l', b'A', 1, b'"', 1, b'x', b'$', 0, 1]);
        raw.extend_from_slice(&[b'{', 4]);
        let v = decode_value(&raw).unwrap();
        assert_eq!(v, serde_json::json!({"a": "hi", "n": 3, "t": true, "l": ["x"]}));
    }

    #[test]
    fn newest_entry_wins_and_deletions_hide() {
        let mut latest: HashMap<Vec<u8>, (u64, Option<Vec<u8>>)> = HashMap::new();
        let mut put = |k: &[u8], s: u64, v: Option<&[u8]>| match latest.get(k) {
            Some((old, _)) if *old >= s => {}
            _ => {
                latest.insert(k.to_vec(), (s, v.map(<[u8]>::to_vec)));
            }
        };
        // batch: seq 5, two entries: put k=v1, delete k
        let mut b = 5u64.to_le_bytes().to_vec();
        b.extend_from_slice(&2u32.to_le_bytes());
        b.extend_from_slice(&[1, 1, b'k', 2, b'v', b'1']);
        b.extend_from_slice(&[0, 1, b'k']);
        batch(&b, &mut put);
        assert_eq!(latest.get(&b"k".to_vec()), Some(&(6, None)));
    }

    #[test]
    fn firestore_values_become_plain_json() {
        let v = serde_json::json!({"mapValue": {"fields": {
            "text": {"stringValue": "Clean Room"},
            "done": {"booleanValue": false},
            "sortIndex": {"integerValue": "4794901140000"},
            "listId": {"nullValue": "NULL_VALUE"}
        }}});
        assert_eq!(
            firestore_plain(&v),
            serde_json::json!({"text": "Clean Room", "done": false, "sortIndex": 4794901140000i64, "listId": null})
        );
    }
}

