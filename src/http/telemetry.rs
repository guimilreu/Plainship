//! What happened: usage, states, logs, and who hears about it.

use std::{collections::HashMap, convert::Infallible, sync::Arc};

use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::sse::{Event, KeepAlive, Sse},
};
use futures_util::{Stream, StreamExt, stream};
use serde::{Deserialize, Serialize};

use super::{Panel, account::Session, apps::to_event, over};
use crate::{
    alerts::Settings,
    db::now,
    error::{Error, Result},
    history,
    logs::{Page, Retention, Search},
    metrics::{Point, SERVER},
    monitor::Overview,
};

const MAX_POINTS: i64 = 500;

#[derive(Deserialize)]
pub struct Period {
    from: i64,
    to: i64,
    points: i64,
}

#[derive(Deserialize)]
pub struct Range {
    from: i64,
    to: i64,
}

#[derive(Serialize)]
pub struct Trouble {
    app: String,
    #[serde(flatten)]
    event: history::Event,
}

#[derive(Deserialize)]
pub struct Moment {
    at: i64,
}

#[derive(Deserialize)]
pub struct Until {
    until: Option<i64>,
}

#[derive(Deserialize)]
pub struct After {
    #[serde(default)]
    after: i64,
}

#[derive(Serialize)]
pub struct AlertSettings {
    #[serde(flatten)]
    settings: Settings,
    /// Why the last alert did not arrive.
    failure: Option<String>,
}

#[derive(Serialize)]
pub struct Kept {
    #[serde(flatten)]
    retention: Retention,
    /// Bytes that the logs use now.
    size: i64,
}

pub async fn server_usage(
    State(panel): State<Arc<Panel>>,
    Query(period): Query<Period>,
) -> Result<Json<Vec<Point>>> {
    series(&panel, SERVER, &period).await
}

pub async fn app_usage(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
    Query(period): Query<Period>,
) -> Result<Json<Vec<Point>>> {
    let app = panel.apps.get(&name).await?;
    series(&panel, app.id, &period).await
}

async fn series(panel: &Panel, target: i64, period: &Period) -> Result<Json<Vec<Point>>> {
    let Period { from, to, points } = *period;
    let is_valid = (1..=MAX_POINTS).contains(&points)
        && from >= 0
        && to.saturating_sub(from) >= points
        // A chart ends with a whole column, and part of it is still to come.
        // The clock of the browser can be wrong too.
        && to <= now() + 86_400 + (to - from) / points;
    if !is_valid {
        return Err(Error::Invalid("That is not a period.".into()));
    }
    let metrics = &panel.monitor.metrics;
    Ok(Json(metrics.series(target, from, to, points).await?))
}

/// The whole panel, as it was at a moment.
pub async fn past(
    State(panel): State<Arc<Panel>>,
    Query(Moment { at }): Query<Moment>,
) -> Result<Json<Overview>> {
    Ok(Json(panel.monitor.past(at).await?))
}

pub async fn history(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
    Query(Until { until }): Query<Until>,
) -> Result<Json<Vec<history::Event>>> {
    let app = panel.apps.get(&name).await?;
    let until = until.unwrap_or(i64::MAX);
    Ok(Json(panel.monitor.history.events(app.id, until).await?))
}

/// When apps crashed or were not updated, to mark it on a chart.
pub async fn troubles(
    State(panel): State<Arc<Panel>>,
    Query(Range { from, to }): Query<Range>,
) -> Result<Json<Vec<Trouble>>> {
    let apps = panel.apps.list().await?;
    let names: HashMap<_, _> = apps.into_iter().map(|app| (app.id, app.name)).collect();
    let events = panel.monitor.history.troubles(from, to).await?;
    let troubles = events.into_iter().filter_map(|event| {
        let app = names.get(&event.app_id)?.clone();
        Some(Trouble { app, event })
    });
    Ok(Json(troubles.collect()))
}

pub async fn logs(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
    Query(search): Query<Search>,
) -> Result<Json<Page>> {
    let app = panel.apps.get(&name).await?;
    Ok(Json(panel.logs.search(app.id, &search).await?))
}

/// Sends the lines after one that the browser already has, as they come.
pub async fn live_logs(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
    Query(After { after }): Query<After>,
    Session(session): Session,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let app = panel.apps.get(&name).await?;
    // A browser that lost the connection says where it was.
    let last = headers
        .get("last-event-id")
        .and_then(|id| id.to_str().ok()?.parse().ok())
        .unwrap_or(after);
    let logs = panel.logs.clone();
    let stored = logs.stored();
    let events = stream::unfold(
        (logs, stored, last),
        move |(logs, mut stored, last)| async move {
            loop {
                stored.mark_unchanged();
                let lines = logs.after(app.id, last).await.ok()?;
                if let Some(newest) = lines.last().map(|line| line.id) {
                    let event = to_event(&lines).id(newest.to_string());
                    return Some((Ok(event), (logs, stored, newest)));
                }
                stored.changed().await.ok()?;
            }
        },
    );
    let events = events.take_until(Box::pin(over(panel, session)));
    Ok(Sse::new(events).keep_alive(KeepAlive::default()))
}

pub async fn alerts(State(panel): State<Arc<Panel>>) -> Result<Json<AlertSettings>> {
    let alerts = &panel.monitor.alerts;
    Ok(Json(AlertSettings {
        settings: alerts.settings().await?.redacted(),
        failure: alerts.failure(),
    }))
}

pub async fn set_alerts(
    State(panel): State<Arc<Panel>>,
    Json(settings): Json<Settings>,
) -> Result<StatusCode> {
    let settings = panel.monitor.alerts.set(settings).await?;
    panel.monitor.metrics.set_thresholds(settings.thresholds);
    Ok(StatusCode::NO_CONTENT)
}

pub async fn test_alerts(State(panel): State<Arc<Panel>>) -> Result<StatusCode> {
    panel.monitor.alerts.test(now()).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn retention(State(panel): State<Arc<Panel>>) -> Result<Json<Kept>> {
    Ok(Json(Kept {
        retention: panel.logs.retention(),
        size: panel.logs.size().await?,
    }))
}

pub async fn set_retention(
    State(panel): State<Arc<Panel>>,
    Json(retention): Json<Retention>,
) -> Result<StatusCode> {
    panel.logs.set_retention(retention).await?;
    Ok(StatusCode::NO_CONTENT)
}
