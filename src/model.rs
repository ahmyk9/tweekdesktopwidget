//! Tweek data types, as documented at https://tweek.so/docs/api.

use serde::{Deserialize, Deserializer, Serialize};

/// Treat an explicit JSON `null` the same as a missing field.
fn null_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub calendar_id: Option<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub text: String,
    #[serde(default, deserialize_with = "null_default")]
    pub done: bool,
    #[serde(default)]
    pub date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub list_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iso_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recurrence: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recurring_todo_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_base: Option<bool>,
    #[serde(rename = "virtual", default, deserialize_with = "null_default")]
    pub is_virtual: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deleted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checklist: Option<serde_json::Value>,
    /// Every other field the API returns, kept so the cache round-trips them.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl Task {
    /// Part of a recurring series (a computed occurrence, a stored occurrence, or the base).
    pub fn is_recurring(&self) -> bool {
        self.is_virtual
            || self.recurring_todo_id.is_some()
            || self.freq.unwrap_or(0) > 0
            || self.recurrence.as_deref().is_some_and(|r| !r.is_empty())
    }

    pub fn has_note(&self) -> bool {
        self.note.as_deref().is_some_and(|n| !n.trim().is_empty())
    }

    pub fn is_deleted(&self) -> bool {
        self.deleted.unwrap_or(false)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SomedayList {
    pub id: String,
    #[serde(default, deserialize_with = "null_default")]
    pub name: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Calendar {
    pub id: String,
    #[serde(default, deserialize_with = "null_default")]
    pub name: String,
    #[serde(default, deserialize_with = "null_default")]
    pub is_default: bool,
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub lists: Vec<SomedayList>,
}

/// A custom color: `color` is the text color, `background_color` the fill (both hex).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CustomColor {
    pub id: String,
    #[serde(default, deserialize_with = "null_default")]
    pub color: String,
    #[serde(default, deserialize_with = "null_default")]
    pub background_color: String,
}

/// `GET /custom-colors` response: a bare array or `{ data: [...] }`.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum ColorsResponse {
    Bare(Vec<CustomColor>),
    Wrapped { data: Vec<CustomColor> },
}

/// Parse "#RRGGBB" / "RRGGBB" into 0xRRGGBB.
pub fn parse_hex(s: &str) -> Option<u32> {
    let h = s.trim().trim_start_matches('#');
    (h.len() == 6).then(|| u32::from_str_radix(h, 16).ok()).flatten()
}

/// Black or white text, whichever reads better on `fill`.
pub fn contrast_text(fill: u32) -> u32 {
    let (r, g, b) = ((fill >> 16) & 0xff, (fill >> 8) & 0xff, fill & 0xff);
    let lum = 0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32;
    if lum > 150.0 { 0x000000 } else { 0xFFFFFF }
}

/// `GET /tasks` response.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskPage {
    #[serde(default, deserialize_with = "null_default")]
    pub data: Vec<Task>,
    #[serde(default)]
    pub page_size: Option<u32>,
    #[serde(default)]
    pub next_doc_id: Option<String>,
}

/// `GET /calendars` response: the docs don't show the envelope, so accept both a bare
/// array and a `{ "data": [...] }` object.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum CalendarsResponse {
    Bare(Vec<Calendar>),
    Wrapped { data: Vec<Calendar> },
}

impl CalendarsResponse {
    pub fn into_vec(self) -> Vec<Calendar> {
        match self {
            CalendarsResponse::Bare(v) | CalendarsResponse::Wrapped { data: v } => v,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreatedResponse {
    pub id: String,
}

/// Series mode for PATCH / DELETE on a recurring task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateType {
    OnlyThis,
    ThisAndFuture,
    AllLinked,
}

impl UpdateType {
    pub fn as_str(self) -> &'static str {
        match self {
            UpdateType::OnlyThis => "only_this",
            UpdateType::ThisAndFuture => "this_and_future",
            UpdateType::AllLinked => "all_linked",
        }
    }
}

/// Fields a PATCH with `updateType` set may change (per the docs).
pub const UPDATE_TYPE_FIELDS: &[&str] =
    &["text", "note", "color", "checklist", "source", "done", "notifyAt"];

/// Fill colour of Tweek's built-in task colours (`None` for blank / unknown ids).
pub fn builtin_color(id: &str) -> Option<u32> {
    Some(match id {
        "pink" => 0xCD2C54,
        "yellowish" => 0xFDEF5D,
        "black" => 0x000000,
        "grey" => 0xC2C2C2,
        "cornflower" => 0x5167F4,
        "mango" => 0xFFAF23,
        "greenish" => 0x21FFA1,
        "lilac" => 0xD95CFE,
        _ => return None,
    })
}
