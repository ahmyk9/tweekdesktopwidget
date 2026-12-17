//! Minimal async client for the Tweek REST API (https://tweek.so/docs/api).

use std::time::Duration;

use chrono::NaiveDate;
use reqwest::{Method, StatusCode, Url};
use serde_json::{Value, json};

use crate::dates::{Window, ymd};
use crate::model::{
    Calendar, CalendarsResponse, ColorsResponse, CreatedResponse, CustomColor, Task, TaskPage, UPDATE_TYPE_FIELDS,
    UpdateType,
};

pub const BASE_URL: &str = "https://tweek.so/api/v1";

#[derive(Debug, Clone, PartialEq)]
pub enum ApiError {
    /// No API key stored yet.
    NoKey,
    /// 401: missing, expired or invalid key.
    Unauthorized,
    /// 403: key lacks the scope.
    Forbidden,
    /// 404: unknown task or calendar.
    NotFound,
    /// 429: request rate or monthly quota exhausted.
    RateLimited,
    /// 400: validation failed; carries the response body.
    BadRequest(String),
    /// Any other HTTP status.
    Status(u16),
    /// Couldn't reach Tweek.
    Network(String),
    /// Response body didn't parse.
    Decode(String),
    /// Request rejected locally before sending.
    Invalid(String),
}

impl ApiError {
    pub fn from_status(status: u16, body: &str) -> Self {
        match status {
            400 => ApiError::BadRequest(body.chars().take(500).collect()),
            401 => ApiError::Unauthorized,
            403 => ApiError::Forbidden,
            404 => ApiError::NotFound,
            429 => ApiError::RateLimited,
            s => ApiError::Status(s),
        }
    }

    /// Short text for the in-note banner.
    pub fn user_message(&self) -> String {
        match self {
            ApiError::NoKey => "Add your Tweek API key to get started.".into(),
            ApiError::Unauthorized => "Tweek rejected the API key. Click to update it.".into(),
            ApiError::Forbidden => "This key can't access that calendar.".into(),
            ApiError::NotFound => "That task no longer exists in Tweek.".into(),
            ApiError::RateLimited => {
                "Tweek limit reached. Auto-refresh paused until you refresh from the tray.".into()
            }
            ApiError::BadRequest(_) => "Tweek refused the change.".into(),
            ApiError::Status(s) => format!("Tweek error ({s}). Showing saved tasks."),
            ApiError::Network(_) => "Offline. Showing saved tasks.".into(),
            ApiError::Decode(_) => "Unexpected reply from Tweek.".into(),
            ApiError::Invalid(m) => m.clone(),
        }
    }
}

pub type Result<T> = std::result::Result<T, ApiError>;

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    base: Url,
    key: String,
}

impl Client {
    pub fn new(key: impl Into<String>) -> Self {
        Self::with_base(key, BASE_URL)
    }

    pub fn with_base(key: impl Into<String>, base: &str) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .connect_timeout(Duration::from_secs(10))
            .user_agent(concat!("tweekwidget/", env!("CARGO_PKG_VERSION")))
            .build()
            .expect("http client");
        Self { http, base: Url::parse(base).expect("base url"), key: key.into() }
    }

    fn url(&self, segments: &[&str]) -> Url {
        let mut url = self.base.clone();
        url.path_segments_mut().expect("base url").pop_if_empty().extend(segments);
        url
    }

    pub fn calendars_url(&self) -> Url {
        self.url(&["calendars"])
    }

    /// `GET /tasks` for a window, with recurring tasks expanded.
    pub fn tasks_url(&self, calendar_id: &str, window: Window, timezone: &str) -> Url {
        let mut url = self.url(&["tasks"]);
        url.query_pairs_mut()
            .append_pair("calendarId", calendar_id)
            .append_pair("dateFrom", &ymd(window.from))
            .append_pair("dateTo", &ymd(window.to))
            .append_pair("expand", "occurrences")
            .append_pair("timezone", timezone);
        url
    }

    /// Every task in the calendar's someday lists.
    pub fn someday_url(&self, calendar_id: &str) -> Url {
        let mut url = self.url(&["tasks"]);
        url.query_pairs_mut().append_pair("calendarId", calendar_id).append_pair("someday", "true");
        url
    }

    pub fn colors_url(&self, calendar_id: &str) -> Url {
        let mut url = self.url(&["custom-colors"]);
        url.query_pairs_mut().append_pair("calendarId", calendar_id);
        url
    }

    pub fn task_url(&self, id: &str, update_type: Option<UpdateType>) -> Url {
        let mut url = self.url(&["tasks", id]);
        if let Some(t) = update_type {
            url.query_pairs_mut().append_pair("updateType", t.as_str());
        }
        url
    }

    async fn send(&self, method: Method, url: Url, body: Option<&Value>) -> Result<String> {
        let mut req = self.http.request(method, url).header("X-API-Key", &self.key);
        if let Some(b) = body {
            req = req.json(b);
        }
        let resp = req.send().await.map_err(|e| ApiError::Network(e.to_string()))?;
        let status = resp.status();
        let text = resp.text().await.map_err(|e| ApiError::Network(e.to_string()))?;
        check_status(status, &text)?;
        Ok(text)
    }

    pub async fn calendars(&self) -> Result<Vec<Calendar>> {
        let body = self.send(Method::GET, self.calendars_url(), None).await?;
        parse_calendars(&body)
    }

    pub async fn tasks(&self, calendar_id: &str, window: Window, timezone: &str) -> Result<Vec<Task>> {
        let body = self.send(Method::GET, self.tasks_url(calendar_id, window, timezone), None).await?;
        parse_tasks(&body)
    }

    pub async fn someday_tasks(&self, calendar_id: &str) -> Result<Vec<Task>> {
        let body = self.send(Method::GET, self.someday_url(calendar_id), None).await?;
        parse_tasks(&body)
    }

    pub async fn custom_colors(&self, calendar_id: &str) -> Result<Vec<CustomColor>> {
        let body = self.send(Method::GET, self.colors_url(calendar_id), None).await?;
        match serde_json::from_str::<ColorsResponse>(&body) {
            Ok(ColorsResponse::Bare(v) | ColorsResponse::Wrapped { data: v }) => Ok(v),
            Err(e) => Err(ApiError::Decode(e.to_string())),
        }
    }

    pub async fn create_task(&self, calendar_id: &str, text: &str, place: &Placement) -> Result<String> {
        let body = create_body(calendar_id, text, place);
        let resp = self.send(Method::POST, self.url(&["tasks"]), Some(&body)).await?;
        serde_json::from_str::<CreatedResponse>(&resp)
            .map(|c| c.id)
            .map_err(|e| ApiError::Decode(e.to_string()))
    }

    pub async fn patch_task(&self, id: &str, changes: &Value, update_type: Option<UpdateType>) -> Result<()> {
        validate_patch(changes, update_type)?;
        self.send(Method::PATCH, self.task_url(id, update_type), Some(changes)).await.map(|_| ())
    }

    pub async fn delete_task(&self, id: &str, update_type: Option<UpdateType>) -> Result<()> {
        self.send(Method::DELETE, self.task_url(id, update_type), None).await.map(|_| ())
    }
}

pub fn check_status(status: StatusCode, body: &str) -> Result<()> {
    if status.is_success() { Ok(()) } else { Err(ApiError::from_status(status.as_u16(), body)) }
}

pub fn parse_tasks(body: &str) -> Result<Vec<Task>> {
    let page: TaskPage = serde_json::from_str(body).map_err(|e| ApiError::Decode(e.to_string()))?;
    Ok(page.data)
}

pub fn parse_calendars(body: &str) -> Result<Vec<Calendar>> {
    serde_json::from_str::<CalendarsResponse>(body)
        .map(CalendarsResponse::into_vec)
        .map_err(|e| ApiError::Decode(e.to_string()))
}

/// Where a new task goes: a day, or a someday list.
#[derive(Debug, Clone, PartialEq)]
pub enum Placement {
    Day(NaiveDate),
    List(String),
}

pub fn create_body(calendar_id: &str, text: &str, place: &Placement) -> Value {
    match place {
        Placement::Day(date) => json!({ "calendarId": calendar_id, "text": text, "done": false, "date": ymd(*date) }),
        Placement::List(id) => json!({ "calendarId": calendar_id, "text": text, "done": false, "listId": id }),
    }
}

/// PATCH bodies must be objects with at least one field; with `updateType` set only some
/// fields may change.
pub fn validate_patch(changes: &Value, update_type: Option<UpdateType>) -> Result<()> {
    let obj = changes
        .as_object()
        .filter(|o| !o.is_empty())
        .ok_or_else(|| ApiError::Invalid("Nothing to save.".into()))?;
    if update_type.is_some() {
        if let Some(k) = obj.keys().find(|k| !UPDATE_TYPE_FIELDS.contains(&k.as_str())) {
            return Err(ApiError::Invalid(format!("'{k}' can't change on a whole series.")));
        }
    }
    Ok(())
}

/// Choose `updateType` for a write to `task`: recurring tasks default to `only_this`,
/// unless the change touches a field that mode doesn't allow (then a plain PATCH on the
/// occurrence id, which also affects only that occurrence).
pub fn update_type_for(task: &Task, changes: &Value) -> Option<UpdateType> {
    if !task.is_recurring() {
        return None;
    }
    let allowed = changes
        .as_object()
        .is_some_and(|o| o.keys().all(|k| UPDATE_TYPE_FIELDS.contains(&k.as_str())));
    allowed.then_some(UpdateType::OnlyThis)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TASKS: &str = include_str!("../tests/fixtures/tasks_expanded.json");
    const CALENDARS: &str = include_str!("../tests/fixtures/calendars.json");
    const CALENDARS_WRAPPED: &str = include_str!("../tests/fixtures/calendars_wrapped.json");
    const CREATED: &str = include_str!("../tests/fixtures/created.json");
    const BAD_REQUEST: &str = include_str!("../tests/fixtures/error_400.json");

    fn d(s: &str) -> NaiveDate {
        crate::dates::parse_ymd(s).unwrap()
    }

    #[test]
    fn parses_expanded_tasks() {
        let tasks = parse_tasks(TASKS).unwrap();
        assert_eq!(tasks.len(), 4);
        let plain = &tasks[0];
        assert_eq!(plain.text, "Buy groceries");
        assert!(!plain.done && !plain.is_recurring() && !plain.has_note());
        let virt = &tasks[2];
        assert!(virt.is_virtual && virt.is_recurring());
        assert_eq!(virt.recurring_todo_id.as_deref(), Some("rec123"));
        assert_eq!(crate::dates::parse_occurrence_id(&virt.id), Some(("rec123", d("2026-12-17"))));
        let noted = &tasks[3];
        assert!(noted.has_note());
        assert_eq!(noted.color.as_deref(), Some("pink"));
        // null text/done are tolerated
        assert!(tasks[1].done);
        // unknown fields survive a round trip
        let again: Task = serde_json::from_str(&serde_json::to_string(noted).unwrap()).unwrap();
        assert_eq!(&again, noted);
        assert!(again.extra.contains_key("order"));
    }

    #[test]
    fn parses_calendars_bare_and_wrapped() {
        let a = parse_calendars(CALENDARS).unwrap();
        let b = parse_calendars(CALENDARS_WRAPPED).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.len(), 2);
        assert!(a.iter().find(|c| c.is_default).is_some_and(|c| c.name == "Personal"));
        assert_eq!(a[0].lists.len(), 1);
    }

    #[test]
    fn parses_created_id() {
        let c: CreatedResponse = serde_json::from_str(CREATED).unwrap();
        assert_eq!(c.id, "newTask42");
    }

    #[test]
    fn maps_status_codes() {
        assert_eq!(check_status(StatusCode::OK, ""), Ok(()));
        assert_eq!(check_status(StatusCode::NO_CONTENT, ""), Ok(()));
        assert_eq!(check_status(StatusCode::UNAUTHORIZED, ""), Err(ApiError::Unauthorized));
        assert_eq!(check_status(StatusCode::FORBIDDEN, ""), Err(ApiError::Forbidden));
        assert_eq!(check_status(StatusCode::TOO_MANY_REQUESTS, ""), Err(ApiError::RateLimited));
        assert_eq!(check_status(StatusCode::INTERNAL_SERVER_ERROR, ""), Err(ApiError::Status(500)));
        match check_status(StatusCode::BAD_REQUEST, BAD_REQUEST) {
            Err(ApiError::BadRequest(b)) => assert!(b.contains("Invalid date")),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn builds_urls() {
        let c = Client::with_base("k", "https://tweek.so/api/v1");
        let u = c.tasks_url("cal 1", Window::day(d("2026-12-17")), "Australia/Sydney");
        assert_eq!(
            u.as_str(),
            "https://tweek.so/api/v1/tasks?calendarId=cal+1&dateFrom=2026-12-17&dateTo=2026-12-17&expand=occurrences&timezone=Australia%2FSydney"
        );
        assert_eq!(c.calendars_url().as_str(), "https://tweek.so/api/v1/calendars");
        assert_eq!(
            c.task_url("rec123_20261217", Some(UpdateType::OnlyThis)).as_str(),
            "https://tweek.so/api/v1/tasks/rec123_20261217?updateType=only_this"
        );
        assert_eq!(c.task_url("a/b", None).as_str(), "https://tweek.so/api/v1/tasks/a%2Fb");
        let slash = Client::with_base("k", "http://localhost:9/api/v1/");
        assert_eq!(slash.calendars_url().as_str(), "http://localhost:9/api/v1/calendars");
    }

    #[test]
    fn create_body_has_required_fields_only() {
        let b = create_body("cal", "Buy milk", &Placement::Day(d("2026-07-10")));
        assert_eq!(b, json!({"calendarId": "cal", "text": "Buy milk", "done": false, "date": "2026-07-10"}));
        let b = create_body("cal", "Read", &Placement::List("L1".into()));
        assert_eq!(b, json!({"calendarId": "cal", "text": "Read", "done": false, "listId": "L1"}));
    }

    #[test]
    fn update_type_rules() {
        let tasks = parse_tasks(TASKS).unwrap();
        let (plain, virt) = (&tasks[0], &tasks[2]);
        let done = json!({"done": true});
        let moved = json!({"date": "2026-12-18"});
        assert_eq!(update_type_for(plain, &done), None);
        assert_eq!(update_type_for(virt, &done), Some(UpdateType::OnlyThis));
        assert_eq!(update_type_for(virt, &moved), None);
        assert!(validate_patch(&done, Some(UpdateType::OnlyThis)).is_ok());
        assert!(validate_patch(&moved, Some(UpdateType::OnlyThis)).is_err());
        assert!(validate_patch(&moved, None).is_ok());
        assert!(validate_patch(&json!({}), None).is_err());
    }
}
