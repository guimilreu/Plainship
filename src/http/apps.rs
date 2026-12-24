use std::{convert::Infallible, sync::Arc};

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::sse::{Event, KeepAlive, Sse},
};
use futures_util::{Stream, StreamExt, stream};
use serde::{Deserialize, Serialize};

use super::Panel;
use crate::{
    apps::Deploy,
    error::{Error, Result},
};

const LOG_TAIL: u32 = 200;

#[derive(Deserialize)]
pub struct NewApp {
    name: String,
    image: String,
    memory_mb: i64,
}

#[derive(Deserialize, Default)]
pub struct NewDeploy {
    image: Option<String>,
}

#[derive(Serialize)]
pub struct Details {
    deploys: Vec<Deploy>,
}

/// Sends the whole overview now and again every time it changes.
pub async fn live(
    State(panel): State<Arc<Panel>>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let mut overview = panel.overview.clone();
    overview.mark_changed();
    let events = stream::unfold(overview, |mut overview| async move {
        overview.changed().await.ok()?;
        let event = to_event(&*overview.borrow_and_update());
        Some((Ok(event), overview))
    });
    Sse::new(events.take_until(panel.closing.clone().cancelled_owned()))
        .keep_alive(KeepAlive::default())
}

pub async fn create(
    State(panel): State<Arc<Panel>>,
    Json(app): Json<NewApp>,
) -> Result<StatusCode> {
    panel
        .apps
        .create(&app.name, &app.image, app.memory_mb)
        .await?;
    Ok(StatusCode::CREATED)
}

pub async fn show(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
) -> Result<Json<Details>> {
    let app = panel.apps.get(&name).await?;
    let deploys = panel.apps.deploys(app.id).await?;
    Ok(Json(Details { deploys }))
}

pub async fn deploy(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
    body: Option<Json<NewDeploy>>,
) -> Result<StatusCode> {
    let app = panel.apps.get(&name).await?;
    let image = body.and_then(|Json(deploy)| deploy.image);
    panel.apps.deploy(&app, image.as_deref()).await?;
    Ok(StatusCode::ACCEPTED)
}

pub async fn restart(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
) -> Result<StatusCode> {
    let app = panel.apps.get(&name).await?;
    panel.apps.restart(&app).await?;
    Ok(StatusCode::ACCEPTED)
}

pub async fn start(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
) -> Result<StatusCode> {
    let app = panel.apps.get(&name).await?;
    panel.apps.start(&app).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn stop(State(panel): State<Arc<Panel>>, Path(name): Path<String>) -> Result<StatusCode> {
    let app = panel.apps.get(&name).await?;
    panel.apps.stop(&app).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn remove(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
) -> Result<StatusCode> {
    let app = panel.apps.get(&name).await?;
    panel.apps.delete(&app).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Follows the logs of the version that is running now. The stream ends when
/// that version is replaced, and the browser then connects to the new one.
pub async fn logs(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let app = panel.apps.get(&name).await?;
    let container = panel
        .apps
        .container(app.id)
        .await?
        .ok_or_else(|| Error::NotFound(format!("{name} has no logs yet.")))?;
    let lines = panel
        .engine
        .follow_logs(&container.id, LOG_TAIL)
        .take_while(|line| std::future::ready(line.is_ok()))
        .filter_map(|line| async move { Some(Ok(to_event(&line.ok()?))) })
        .take_until(panel.closing.clone().cancelled_owned());
    Ok(Sse::new(lines).keep_alive(KeepAlive::default()))
}

fn to_event(value: &impl Serialize) -> Event {
    // These types only hold text and numbers, which always become valid JSON.
    Event::default().json_data(value).unwrap_or_default()
}
