//! Databases, folders, and backups.

use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use serde::{Deserialize, Serialize};

use super::Panel;
use crate::{
    backups::{Other, Record, Schedule},
    error::Result,
    storage::Destination,
};

#[derive(Serialize)]
pub struct AppBackups {
    /// Whether there is a place for them.
    ready: bool,
    schedule: Schedule,
    records: Vec<Record>,
    /// Until when the data from before the last restore can come back.
    undo_until: Option<i64>,
}

#[derive(Deserialize)]
pub struct Restore {
    key: String,
}

pub async fn set_folders(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
    Json(paths): Json<Vec<String>>,
) -> Result<StatusCode> {
    let app = panel.apps.get(&name).await?;
    panel.apps.set_folders(&app, &paths).await?;
    Ok(StatusCode::ACCEPTED)
}

pub async fn backups(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
) -> Result<Json<AppBackups>> {
    let app = panel.apps.get(&name).await?;
    Ok(Json(AppBackups {
        ready: panel.backups.destination().await?.is_some(),
        schedule: panel.backups.schedule(&app).await?,
        records: panel.backups.records(&app).await?,
        undo_until: panel.apps.undo_until(&app).await?,
    }))
}

pub async fn set_schedule(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
    Json(schedule): Json<Schedule>,
) -> Result<StatusCode> {
    let app = panel.apps.get(&name).await?;
    panel.backups.set_schedule(&app, &schedule).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn back_up(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
) -> Result<StatusCode> {
    let app = panel.apps.get(&name).await?;
    panel.backups.start(&app, false).await?;
    Ok(StatusCode::ACCEPTED)
}

pub async fn cancel(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
) -> Result<StatusCode> {
    let app = panel.apps.get(&name).await?;
    panel.backups.cancel(&app)?;
    Ok(StatusCode::ACCEPTED)
}

pub async fn others(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
) -> Result<Json<Vec<Other>>> {
    let app = panel.apps.get(&name).await?;
    Ok(Json(panel.backups.others(&app).await?))
}

pub async fn restore(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
    Json(Restore { key }): Json<Restore>,
) -> Result<StatusCode> {
    let app = panel.apps.get(&name).await?;
    panel.backups.restore(&app, key).await?;
    Ok(StatusCode::ACCEPTED)
}

pub async fn undo_restore(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
) -> Result<StatusCode> {
    let app = panel.apps.get(&name).await?;
    panel.apps.undo_restore(&app).await?;
    Ok(StatusCode::ACCEPTED)
}

pub async fn destination(State(panel): State<Arc<Panel>>) -> Result<Json<Option<Destination>>> {
    let destination = panel.backups.destination().await?;
    Ok(Json(destination.map(Destination::redacted)))
}

pub async fn set_destination(
    State(panel): State<Arc<Panel>>,
    Json(destination): Json<Destination>,
) -> Result<StatusCode> {
    panel.backups.set_destination(Some(destination)).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn forget_destination(State(panel): State<Arc<Panel>>) -> Result<StatusCode> {
    panel.backups.set_destination(None).await?;
    Ok(StatusCode::NO_CONTENT)
}
