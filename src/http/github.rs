use std::{
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    Json,
    body::{Body, to_bytes},
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{
    sync::{Semaphore, SemaphorePermit},
    time::timeout,
};

use super::Panel;
use crate::{
    auth::network,
    error::{Error, Result},
    github::{Connection, Manifest, Push, Repository},
};

/// A push with many commits makes a long message.
const MAX_WEBHOOK: usize = 5 * 1024 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(10);
/// Anyone can send one, so only so many are in memory at once, and nobody can
/// take the place of all the others.
static READING: Semaphore = Semaphore::const_new(16);
const READING_EACH: usize = 4;
static SENDERS: Mutex<Vec<IpAddr>> = Mutex::new(Vec::new());

/// A place among the messages that are being read.
struct Reading(IpAddr, #[expect(dead_code)] SemaphorePermit<'static>);

impl Reading {
    fn start(sender: IpAddr) -> Result<Self> {
        let permit = READING.try_acquire().map_err(|_| Error::TooManyAttempts)?;
        let sender = network(sender);
        let mut senders = SENDERS.lock().unwrap();
        if senders.iter().filter(|&&other| other == sender).count() >= READING_EACH {
            return Err(Error::TooManyAttempts);
        }
        senders.push(sender);
        Ok(Self(sender, permit))
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        let mut senders = SENDERS.lock().unwrap();
        if let Some(index) = senders.iter().position(|&sender| sender == self.0) {
            senders.swap_remove(index);
        }
    }
}

#[derive(Deserialize)]
pub struct Answer {
    code: String,
    state: String,
}

pub async fn show(State(panel): State<Arc<Panel>>) -> Result<Json<Option<Connection>>> {
    Ok(Json(panel.apps.github.connection().await?))
}

pub async fn manifest(State(panel): State<Arc<Panel>>) -> Result<Json<Manifest>> {
    let domain = panel.apps.panel_domain().await?.ok_or_else(|| {
        Error::Conflict(
            "Give the panel a domain first. GitHub needs an address to tell it about pushes."
                .into(),
        )
    })?;
    Ok(Json(panel.apps.github.manifest(&domain)?))
}

pub async fn connect(
    State(panel): State<Arc<Panel>>,
    Json(answer): Json<Answer>,
) -> Result<Json<Value>> {
    let url = panel
        .apps
        .github
        .connect(&answer.code, &answer.state)
        .await?;
    Ok(Json(json!({ "url": url })))
}

pub async fn disconnect(State(panel): State<Arc<Panel>>) -> Result<StatusCode> {
    panel.apps.github.disconnect().await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn repositories(State(panel): State<Arc<Panel>>) -> Result<Json<Vec<Repository>>> {
    Ok(Json(panel.apps.github.repositories().await?))
}

/// GitHub calls this after a push. The signature is what proves that it is
/// GitHub, because anyone can call it.
pub async fn webhook(
    State(panel): State<Arc<Panel>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    body: Body,
) -> Result<StatusCode> {
    let text = |name| headers.get(name).and_then(|value| value.to_str().ok());
    let wrong = || Error::Unauthorized("The signature is not right.");
    let signature = text("x-hub-signature-256").ok_or_else(wrong)?;
    if panel.apps.github.connection().await?.is_none() {
        return Err(wrong());
    }
    let _reading = Reading::start(peer.ip())?;
    let body = timeout(READ_TIMEOUT, to_bytes(body, MAX_WEBHOOK))
        .await
        .map_err(|_| Error::Invalid("The message took too long.".into()))?
        .map_err(|_| Error::Invalid("The message is too long.".into()))?;
    if !panel.apps.github.is_authentic(signature, &body).await? {
        return Err(wrong());
    }
    if text("x-github-event") == Some("push") {
        let push: Push = serde_json::from_slice(&body)
            .map_err(|_| Error::Invalid("This is not a push from GitHub.".into()))?;
        if let Some((repo, branch)) = push.target() {
            panel.apps.pushed(repo, branch).await?;
        }
    }
    Ok(StatusCode::NO_CONTENT)
}
