use std::{collections::HashSet, convert::Infallible, sync::Arc, time::Duration};

use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
    response::sse::{Event, KeepAlive, Sse},
};
use futures_util::{Stream, StreamExt, stream};
use serde::{Deserialize, Serialize};
use tokio::time::sleep;

use super::{Panel, account::Session, activity::About, over};
use crate::{
    apps::{Deploy, Settings, Source, Variable, data::Kind, refuse_database},
    docker::LogLine,
    error::{Error, Result},
};

const JOURNAL_REFRESH: Duration = Duration::from_millis(400);

#[derive(Deserialize)]
pub struct NewApp {
    name: String,
    memory_mb: i64,
    #[serde(flatten)]
    from: From,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum From {
    Database { database: Kind, version: String },
    Image { image: String },
    Source(Source),
}

#[derive(Deserialize)]
pub struct Earlier {
    deploy_id: i64,
}

#[derive(Deserialize)]
pub struct NewDeploy {
    image: Option<String>,
}

#[derive(Deserialize)]
pub struct NewDomain {
    domain: String,
    /// Another domain of the app, when this one only leads there.
    redirect_to: Option<String>,
}

#[derive(Deserialize)]
pub struct Redirect {
    redirect_to: Option<String>,
}

#[derive(Serialize)]
pub struct Details {
    settings: Settings,
    source: Option<Source>,
    /// The port in use, chosen or found.
    port: Option<i64>,
    domains: Vec<Domain>,
    folders: Vec<String>,
    /// Where its image says that it keeps data, and nothing keeps it.
    lost_folders: Vec<String>,
    /// Whether deleting it loses data, also from folders it does not use
    /// anymore.
    has_data: bool,
    has_backups: bool,
    /// What other apps use to connect, when it is a database.
    connection: Option<String>,
    deploys: Vec<Deploy>,
}

#[derive(Serialize)]
pub struct Domain {
    pub name: String,
    /// Whether it has a certificate, which means that it works.
    pub ready: bool,
    /// Where it sends its visitors, when it does not open the app.
    pub redirect_to: Option<String>,
}

/// Sends the whole overview now and again every time it changes.
pub async fn live(
    State(panel): State<Arc<Panel>>,
    Session(session): Session,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let mut overview = panel.overview.clone();
    overview.mark_changed();
    let events = stream::unfold(overview, |mut overview| async move {
        loop {
            overview.changed().await.ok()?;
            // Nothing is known yet when the panel just started. An empty answer
            // would look like a server without apps.
            let event = overview.borrow_and_update().as_ref().map(to_event);
            if let Some(event) = event {
                return Some((Ok(event), overview));
            }
        }
    });
    let over = Box::pin(over(panel, session));
    Sse::new(events.take_until(over)).keep_alive(KeepAlive::default())
}

pub async fn create(
    State(panel): State<Arc<Panel>>,
    Json(app): Json<NewApp>,
) -> Result<(StatusCode, Extension<About>)> {
    let (name, memory_mb) = (&app.name, app.memory_mb);
    let app = match app.from {
        From::Database { database, version } => {
            let apps = &panel.apps;
            apps.create_database(name, database, &version, memory_mb)
                .await?
        }
        From::Image { image } => panel.apps.create(name, &image, memory_mb).await?,
        From::Source(source) => panel.apps.create_from(name, source, memory_mb).await?,
    };
    Ok((StatusCode::CREATED, Extension(About(app.name))))
}

pub async fn show(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
) -> Result<Json<Details>> {
    let app = panel.apps.get(&name).await?;
    let domains = panel.apps.domains(&app).await?;
    let secured = if domains.is_empty() {
        HashSet::new()
    } else {
        panel.apps.proxy.secured().await
    };
    let mut redirects = panel.apps.redirects(&app).await?;
    let deploys = panel.apps.deploys(app.id).await?;
    let connection = panel.apps.connection(&app).await?;
    let folders = panel.apps.folders(app.id).await?;
    let current = deploys.iter().find(|deploy| deploy.status == "succeeded");
    Ok(Json(Details {
        connection,
        lost_folders: panel.apps.lost_folders(&app).await?,
        has_data: panel.apps.has_data(app.id).await?,
        has_backups: panel.apps.has_backups(app.id).await?,
        folders: folders.into_iter().map(|folder| folder.path).collect(),
        port: current.and_then(|deploy| deploy.port).or(app.port),
        settings: Settings {
            memory_mb: app.memory_mb,
            cpu_millis: app.cpu_millis,
            port: app.port,
            health_path: app.health_path,
        },
        source: app.repo.map(|repo| Source {
            repo,
            branch: app.branch.unwrap_or_default(),
            installation_id: app.installation_id,
            root_dir: app.root_dir,
            dockerfile: app.dockerfile,
            auto_deploy: app.auto_deploy,
        }),
        domains: domains
            .into_iter()
            .map(|name| Domain {
                ready: secured.contains(&name),
                redirect_to: redirects.remove(&name),
                name,
            })
            .collect(),
        deploys,
    }))
}

pub async fn configure(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
    Json(settings): Json<Settings>,
) -> Result<StatusCode> {
    let app = panel.apps.get(&name).await?;
    panel.apps.configure(&app, &settings).await?;
    Ok(StatusCode::ACCEPTED)
}

pub async fn env(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
) -> Result<Json<Vec<Variable>>> {
    let app = panel.apps.get(&name).await?;
    refuse_database(&app)?;
    Ok(Json(panel.apps.env(&app).await?))
}

pub async fn set_env(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
    Json(variables): Json<Vec<Variable>>,
) -> Result<StatusCode> {
    let app = panel.apps.get(&name).await?;
    panel.apps.set_env(&app, &variables).await?;
    Ok(StatusCode::ACCEPTED)
}

pub async fn add_domain(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
    Json(new): Json<NewDomain>,
) -> Result<StatusCode> {
    let app = panel.apps.get(&name).await?;
    let target = new.redirect_to.as_deref();
    panel.apps.add_domain(&app, &new.domain, target).await?;
    Ok(StatusCode::CREATED)
}

pub async fn redirect_domain(
    State(panel): State<Arc<Panel>>,
    Path((name, domain)): Path<(String, String)>,
    Json(new): Json<Redirect>,
) -> Result<StatusCode> {
    let app = panel.apps.get(&name).await?;
    let target = new.redirect_to.as_deref();
    panel.apps.redirect_domain(&app, &domain, target).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn remove_domain(
    State(panel): State<Arc<Panel>>,
    Path((name, domain)): Path<(String, String)>,
) -> Result<StatusCode> {
    let app = panel.apps.get(&name).await?;
    panel.apps.remove_domain(&app, &domain).await?;
    Ok(StatusCode::NO_CONTENT)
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

pub async fn set_source(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
    Json(source): Json<Source>,
) -> Result<StatusCode> {
    let app = panel.apps.get(&name).await?;
    panel.apps.set_source(&app, source).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn cancel(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
) -> Result<StatusCode> {
    let app = panel.apps.get(&name).await?;
    panel.apps.cancel(&app)?;
    Ok(StatusCode::ACCEPTED)
}

pub async fn roll_back(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
    Json(earlier): Json<Earlier>,
) -> Result<StatusCode> {
    let app = panel.apps.get(&name).await?;
    panel.apps.roll_back(&app, earlier.deploy_id).await?;
    Ok(StatusCode::ACCEPTED)
}

pub async fn retry(
    State(panel): State<Arc<Panel>>,
    Path(name): Path<String>,
) -> Result<StatusCode> {
    let app = panel.apps.get(&name).await?;
    panel.apps.retry(&app).await?;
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
    panel.logs.forget(app.id).await?;
    panel.monitor.metrics.forget(app.id).await?;
    panel.monitor.history.forget(app.id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Sends the log of a deploy, and follows it while the deploy is in progress.
/// An event called `end` says that there is no more.
pub async fn deploy_log(
    State(panel): State<Arc<Panel>>,
    Path((name, id)): Path<(String, i64)>,
    Session(session): Session,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let app = panel.apps.get(&name).await?;
    if panel.apps.deploy_status(&app, id).await?.is_none() {
        return Err(Error::NotFound("There is no such deploy.".into()));
    }
    let closing = Box::pin(over(panel.clone(), session));
    let events = stream::unfold(Some(0), move |offset| {
        let (panel, app) = (panel.clone(), app.clone());
        async move {
            let mut offset = offset?;
            loop {
                // Asked before reading, so that the last lines are not missed.
                let status = panel.apps.deploy_status(&app, id).await.ok()?;
                let (lines, next) = panel.apps.journals.read(id, offset).ok()?;
                if !lines.is_empty() {
                    return Some((to_events(&lines), Some(next)));
                }
                if status.as_deref() != Some("active") {
                    // Browsers ignore an event without data.
                    let end = Event::default().event("end").data("end");
                    return Some((vec![Ok(end)], None));
                }
                offset = next;
                sleep(JOURNAL_REFRESH).await;
            }
        }
    });
    let events = events.flat_map(stream::iter).take_until(closing);
    Ok(Sse::new(events).keep_alive(KeepAlive::default()))
}

fn to_events(lines: &[LogLine]) -> Vec<Result<Event, Infallible>> {
    lines.iter().map(|line| Ok(to_event(line))).collect()
}

pub fn to_event(value: &impl Serialize) -> Event {
    // These types only hold text and numbers, which always become valid JSON.
    Event::default().json_data(value).unwrap_or_default()
}
