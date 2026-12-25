//! What happens inside the containers of apps: terminals, commands, files, and
//! tasks.

use std::{convert::Infallible, sync::Arc, time::Duration};

use axum::{
    Extension, Json,
    body::Body,
    extract::{Path, Query, RawQuery, State},
    http::{HeaderMap, StatusCode, header},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use futures_util::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Actor, Panel, account::Session, apps::to_event, over};
use crate::{
    apps::App,
    cron::Cron,
    db::now,
    error::{Error, Result},
    files::{Entry, Kind, Listing, Text, attachment, decode, encode},
    programs::{End, Limits, session},
    storage::compress,
    tasks::{Listed, Plan, Run, Task, validate_command},
    terminals::{Input, Shown, Size},
};

const COMMAND_LIMITS: Limits = Limits {
    time: Duration::from_secs(120),
    output: 64 * 1024,
};

/// Only the browser that opened a terminal can use it.
async fn person(
    panel: &Panel,
    name: &str,
    actor: Actor,
    session: Option<String>,
) -> Result<(App, String)> {
    let session = session.filter(|_| actor == Actor::Person);
    let session = session.ok_or(Error::Forbidden("Terminals are for people."))?;
    Ok((panel.apps.get(name).await?, session))
}

pub async fn open_terminal(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
    Extension(actor): Extension<Actor>,
    Session(session): Session,
    Json(size): Json<Size>,
) -> Result<(StatusCode, Json<Value>)> {
    let (app, owner) = person(&panel, &name, actor, session).await?;
    let over = over(panel.clone(), Some(owner.clone()));
    let id = panel.terminals.open(&app, &owner, size, over).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))))
}

#[derive(Deserialize)]
pub struct After {
    #[serde(default)]
    after: u64,
}

pub async fn terminal_output(
    State(panel): State<Arc<Panel>>,
    Path((name, id)): Path<(String, String)>,
    Query(After { after }): Query<After>,
    Extension(actor): Extension<Actor>,
    Session(session): Session,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let (app, owner) = person(&panel, &name, actor, session).await?;
    // A browser that lost the connection says where it was.
    let after = headers
        .get("last-event-id")
        .and_then(|id| id.to_str().ok()?.parse().ok())
        .unwrap_or(after);
    let shown = panel.terminals.listen(&app, &owner, &id, after)?;
    let events = shown.map(|shown| {
        let event = to_event(&shown);
        Ok(match shown {
            Shown::Text { end, .. } => event.id(end.to_string()),
            Shown::Ended { .. } => event,
        })
    });
    let events = events.take_until(Box::pin(over(panel, Some(owner))));
    Ok(Sse::new(events).keep_alive(KeepAlive::default()))
}

pub async fn terminal_input(
    State(panel): State<Arc<Panel>>,
    Path((name, id)): Path<(String, String)>,
    Extension(actor): Extension<Actor>,
    Session(session): Session,
    Json(input): Json<Input>,
) -> Result<StatusCode> {
    let (app, owner) = person(&panel, &name, actor, session).await?;
    panel.terminals.write(&app, &owner, &id, input)?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn terminal_size(
    State(panel): State<Arc<Panel>>,
    Path((name, id)): Path<(String, String)>,
    Extension(actor): Extension<Actor>,
    Session(session): Session,
    Json(size): Json<Size>,
) -> Result<StatusCode> {
    let (app, owner) = person(&panel, &name, actor, session).await?;
    panel.terminals.resize(&app, &owner, &id, size).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn close_terminal(
    State(panel): State<Arc<Panel>>,
    Path((name, id)): Path<(String, String)>,
    Extension(actor): Extension<Actor>,
    Session(session): Session,
) -> Result<StatusCode> {
    let (app, owner) = person(&panel, &name, actor, session).await?;
    panel.terminals.end(&app, &owner, &id)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct Command {
    command: String,
}

#[derive(Serialize)]
pub struct Answer {
    /// Nothing when it did not end on its own.
    exit_code: Option<i64>,
    output: String,
    truncated: bool,
    end: End,
}

pub async fn run_command(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
    Json(Command { command }): Json<Command>,
) -> Result<Json<Answer>> {
    let app = panel.apps.get(&name).await?;
    validate_command(&command)?;
    let Ok(_slot) = panel.commands.try_acquire() else {
        return Err(Error::Conflict(
            "Too many commands are running. Try again when one of them ends.".into(),
        ));
    };
    let programs = &panel.programs;
    let container = programs.container(&app).await?;
    let ran = programs
        .run(
            &container,
            &session()?,
            &command,
            &COMMAND_LIMITS,
            &panel.closing,
        )
        .await?;
    Ok(Json(Answer {
        exit_code: ran.exit_code,
        output: ran.output,
        truncated: ran.truncated,
        end: ran.end,
    }))
}

fn wanted(query: Option<String>) -> Result<Vec<u8>> {
    decode(&query.unwrap_or_default())
        .ok_or_else(|| Error::Invalid("Say which path, like ?path=/data.".into()))
}

/// What is in a folder. Without a path, the folders themselves.
pub async fn files(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
    RawQuery(query): RawQuery,
) -> Result<Json<Listing>> {
    let app = panel.apps.get(&name).await?;
    if let Some(path) = decode(&query.unwrap_or_default()) {
        return Ok(Json(panel.files.list(&app, &path).await?));
    }
    let folders = panel.apps.folders(app.id).await?;
    let entries = folders.into_iter().map(|folder| Entry {
        path: encode(folder.path.as_bytes()),
        name: folder.path,
        kind: Kind::Folder,
        size: 0,
        modified_at: 0,
    });
    Ok(Json(Listing {
        entries: entries.collect(),
        truncated: false,
    }))
}

pub async fn file_text(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
    RawQuery(query): RawQuery,
) -> Result<Json<Text>> {
    let app = panel.apps.get(&name).await?;
    Ok(Json(panel.files.text(&app, &wanted(query)?).await?))
}

/// A file as it is, or a folder as a tar.gz. The browser must only save it,
/// because an app decides what is inside.
pub async fn download(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
    RawQuery(query): RawQuery,
) -> Result<Response> {
    let app = panel.apps.get(&name).await?;
    let path = wanted(query)?;
    let found = match panel.files.file(&app, &path).await {
        Err(Error::Invalid(_)) => panel.files.folder(&app, &path).await?,
        found => found?,
    };
    let headers = |end: &str| {
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (header::CONTENT_DISPOSITION, attachment(&found.name, end)),
        ]
    };
    Ok(match found.size {
        Some(size) => {
            let size = [(header::CONTENT_LENGTH, size.to_string())];
            (headers(""), size, Body::from_stream(found.content)).into_response()
        }
        None => {
            let content = Body::from_stream(compress(found.content));
            (headers(".tar.gz"), content).into_response()
        }
    })
}

pub async fn tasks(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
) -> Result<Json<Vec<Listed>>> {
    let app = panel.apps.get(&name).await?;
    Ok(Json(panel.tasks.list(&app).await?))
}

pub async fn create_task(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
    Json(plan): Json<Plan>,
) -> Result<(StatusCode, Json<Task>)> {
    let app = panel.apps.get(&name).await?;
    let task = panel.tasks.create(&app, plan).await?;
    Ok((StatusCode::CREATED, Json(task)))
}

pub async fn change_task(
    State(panel): State<Arc<Panel>>,
    Path((name, id)): Path<(String, i64)>,
    Json(plan): Json<Plan>,
) -> Result<StatusCode> {
    let app = panel.apps.get(&name).await?;
    panel.tasks.change(&app, id, plan).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn delete_task(
    State(panel): State<Arc<Panel>>,
    Path((name, id)): Path<(String, i64)>,
) -> Result<StatusCode> {
    let app = panel.apps.get(&name).await?;
    panel.tasks.delete(&app, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn run_task(
    State(panel): State<Arc<Panel>>,
    Path((name, id)): Path<(String, i64)>,
) -> Result<StatusCode> {
    let app = panel.apps.get(&name).await?;
    panel.tasks.run_now(&app, id).await?;
    Ok(StatusCode::ACCEPTED)
}

pub async fn cancel_task(
    State(panel): State<Arc<Panel>>,
    Path((name, id)): Path<(String, i64)>,
) -> Result<StatusCode> {
    let app = panel.apps.get(&name).await?;
    panel.tasks.cancel(&app, id).await?;
    Ok(StatusCode::ACCEPTED)
}

pub async fn task_runs(
    State(panel): State<Arc<Panel>>,
    Path((name, id)): Path<(String, i64)>,
) -> Result<Json<Vec<Run>>> {
    let app = panel.apps.get(&name).await?;
    Ok(Json(panel.tasks.runs(&app, id).await?))
}

#[derive(Deserialize)]
pub struct Expression {
    cron: String,
}

/// The next times of a schedule, to see them before saving it.
pub async fn upcoming(Query(Expression { cron }): Query<Expression>) -> Result<Json<Vec<i64>>> {
    let cron = Cron::parse(&cron)?;
    let next = |at: &i64| cron.next(*at);
    let times = std::iter::successors(cron.next(now()), next).take(3);
    Ok(Json(times.collect()))
}
