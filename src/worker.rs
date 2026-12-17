//! Background thread running a tokio runtime for all network I/O.
//! The UI thread sends `Cmd`s; results come back as `Ev`s through
//! `slint::invoke_from_event_loop`, so the UI thread never blocks.

use std::sync::Arc;

use chrono::NaiveDate;
use serde_json::Value;
use tokio::sync::{RwLock, mpsc};

use crate::api::{ApiError, Client, Placement, Result};
use crate::dates::Window;
use crate::model::{Calendar, CustomColor, Task, UpdateType};

/// What a write was for, echoed back so the UI can confirm or revert it.
#[derive(Debug, Clone)]
pub struct WriteCtx {
    pub calendar: String,
    pub date: NaiveDate,
    pub task_id: String,
    pub kind: WriteKind,
}

#[derive(Debug, Clone)]
pub enum WriteKind {
    Done { new: bool },
    Edit { previous: Task, moved_to: Option<NaiveDate> },
    Delete { previous: Task, index: usize },
}

#[derive(Debug)]
pub enum Cmd {
    SetKey(Option<String>),
    Calendars,
    /// `date` = `dates::someday()` reads the someday lists instead of a day.
    FetchDay { calendar: String, date: NaiveDate, timezone: String },
    /// Several days at once (the past week, for "move uncompleted tasks").
    FetchRange { calendar: String, from: NaiveDate, to: NaiveDate, timezone: String },
    Colors { calendar: String },
    Patch { id: String, changes: Value, update_type: Option<UpdateType>, ctx: WriteCtx },
    /// `date` is where the note shows it (a day, or `someday()` for a list).
    Create { calendar: String, text: String, date: NaiveDate, place: Placement, tmp_id: String },
    Delete { id: String, update_type: Option<UpdateType>, ctx: WriteCtx },
}

#[derive(Debug)]
pub enum Ev {
    Calendars(Result<Vec<Calendar>>),
    Day { calendar: String, date: NaiveDate, result: Result<Vec<Task>> },
    Range { calendar: String, from: NaiveDate, to: NaiveDate, result: Result<Vec<Task>> },
    Colors { calendar: String, result: Result<Vec<CustomColor>> },
    Patched { ctx: WriteCtx, result: Result<()> },
    Created { calendar: String, date: NaiveDate, tmp_id: String, result: Result<String> },
    Deleted { ctx: WriteCtx, result: Result<()> },
}

pub type Sender = mpsc::UnboundedSender<Cmd>;

pub fn spawn(deliver: impl Fn(Ev) + Send + Sync + 'static) -> Sender {
    let (tx, mut rx) = mpsc::unbounded_channel::<Cmd>();
    let deliver = Arc::new(deliver);
    std::thread::Builder::new()
        .name("tweek-worker".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            rt.block_on(async move {
                let client: Arc<RwLock<Option<Client>>> = Arc::new(RwLock::new(None));
                while let Some(cmd) = rx.recv().await {
                    match cmd {
                        Cmd::SetKey(key) => *client.write().await = key.map(Client::new),
                        // Reads run concurrently.
                        Cmd::Calendars | Cmd::FetchDay { .. } | Cmd::FetchRange { .. } | Cmd::Colors { .. } => {
                            let (client, deliver) = (client.clone(), deliver.clone());
                            tokio::spawn(async move {
                                let c = client.read().await.clone();
                                deliver(run(c, cmd).await);
                            });
                        }
                        // Writes run one at a time, in order, so quick toggles can't race.
                        _ => {
                            let c = client.read().await.clone();
                            deliver(run(c, cmd).await);
                        }
                    }
                }
            });
        })
        .expect("worker thread");
    tx
}

async fn run(client: Option<Client>, cmd: Cmd) -> Ev {

    match cmd {
        Cmd::SetKey(_) => unreachable!("handled by the loop"),
        Cmd::Calendars => Ev::Calendars(match &client {
            Some(c) => c.calendars().await,
            None => Err(ApiError::NoKey),
        }),
        Cmd::FetchDay { calendar, date, timezone } => {
            let result = match &client {
                Some(c) if date == crate::dates::someday() => c.someday_tasks(&calendar).await,
                Some(c) => c.tasks(&calendar, Window::day(date), &timezone).await,
                None => Err(ApiError::NoKey),
            };
            Ev::Day { calendar, date, result }
        }
        Cmd::FetchRange { calendar, from, to, timezone } => {
            let result = match (&client, Window::new(from, to)) {
                (Some(c), Ok(w)) => c.tasks(&calendar, w, &timezone).await,
                (Some(_), Err(e)) => Err(ApiError::Invalid(e)),
                (None, _) => Err(ApiError::NoKey),
            };
            Ev::Range { calendar, from, to, result }
        }
        Cmd::Colors { calendar } => Ev::Colors {
            result: match &client {
                Some(c) => c.custom_colors(&calendar).await,
                None => Err(ApiError::NoKey),
            },
            calendar,
        },
        Cmd::Patch { id, changes, update_type, ctx } => Ev::Patched {
            result: match &client {
                Some(c) => c.patch_task(&id, &changes, update_type).await,
                None => Err(ApiError::NoKey),
            },
            ctx,
        },
        Cmd::Create { calendar, text, date, place, tmp_id } => {
            let result = match &client {
                Some(c) => c.create_task(&calendar, &text, &place).await,
                None => Err(ApiError::NoKey),
            };
            Ev::Created { calendar, date, tmp_id, result }
        }
        Cmd::Delete { id, update_type, ctx } => Ev::Deleted {
            result: match &client {
                Some(c) => c.delete_task(&id, update_type).await,
                None => Err(ApiError::NoKey),
            },
            ctx,
        },
    }
}
