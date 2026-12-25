use std::{net::SocketAddr, sync::Arc};

use axum::{
    Extension, Json,
    extract::{ConnectInfo, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};

use super::{
    BehindProxy, Panel,
    account::{Session, cookie},
};
use crate::{
    auth::{NewKey, SESSION_SECONDS, Status},
    error::Result,
};

#[derive(Deserialize)]
pub struct Password {
    password: String,
}

#[derive(Deserialize)]
pub struct Code {
    code: String,
}

/// The only time that they are shown.
#[derive(Serialize)]
pub struct RecoveryCodes {
    recovery_codes: Vec<String>,
}

pub async fn show(State(panel): State<Arc<Panel>>) -> Result<Json<Status>> {
    Ok(Json(panel.auth.two_factor().await?))
}

pub async fn start(
    State(panel): State<Arc<Panel>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Session(session): Session,
    Json(Password { password }): Json<Password>,
) -> Result<Json<NewKey>> {
    let session = session.unwrap_or_default();
    let key = panel
        .auth
        .start_two_factor(peer.ip(), &session, &password)
        .await?;
    Ok(Json(key))
}

pub async fn confirm(
    State(panel): State<Arc<Panel>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    proxied: Option<Extension<BehindProxy>>,
    Session(session): Session,
    Json(Code { code }): Json<Code>,
) -> Result<Response> {
    let session = session.unwrap_or_default();
    let (session, recovery_codes) = panel
        .auth
        .confirm_two_factor(peer.ip(), &session, &code)
        .await?;
    let cookie = cookie(&session, SESSION_SECONDS, proxied.is_some())?;
    Ok((cookie, Json(RecoveryCodes { recovery_codes })).into_response())
}

pub async fn renew_codes(
    State(panel): State<Arc<Panel>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Session(session): Session,
    Json(Password { password }): Json<Password>,
) -> Result<Json<RecoveryCodes>> {
    let session = session.unwrap_or_default();
    let recovery_codes = panel
        .auth
        .renew_recovery_codes(peer.ip(), &session, &password)
        .await?;
    Ok(Json(RecoveryCodes { recovery_codes }))
}

pub async fn turn_off(
    State(panel): State<Arc<Panel>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Session(session): Session,
    Json(Password { password }): Json<Password>,
) -> Result<StatusCode> {
    let session = session.unwrap_or_default();
    panel
        .auth
        .turn_off_two_factor(peer.ip(), &session, &password)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
