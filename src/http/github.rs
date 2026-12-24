use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::Panel;
use crate::{
    error::{Error, Result},
    github::{Connection, Manifest, Push, Repository},
};

/// A push with many commits makes a long message.
pub const MAX_WEBHOOK: usize = 10 * 1024 * 1024;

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
    headers: HeaderMap,
    body: Bytes,
) -> Result<StatusCode> {
    let text = |name| headers.get(name).and_then(|value| value.to_str().ok());
    let signature = text("x-hub-signature-256").unwrap_or_default();
    if !panel.apps.github.is_authentic(signature, &body).await? {
        return Err(Error::Unauthorized("The signature is not right."));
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
