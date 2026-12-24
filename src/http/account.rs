use std::{net::SocketAddr, sync::Arc};

use axum::{
    Json,
    extract::{ConnectInfo, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::Panel;
use crate::{
    auth::SESSION_SECONDS,
    error::{Error, Result},
};

const COOKIE: &str = "plainship_session";

#[derive(Deserialize)]
pub struct Setup {
    token: String,
    email: String,
    password: String,
}

#[derive(Deserialize)]
pub struct Credentials {
    email: String,
    password: String,
}

/// Tells the interface which screen to show first.
pub async fn session(State(panel): State<Arc<Panel>>, headers: HeaderMap) -> Result<Json<Value>> {
    if panel.auth.setup_token().is_some() {
        return Ok(Json(json!({ "status": "needs_setup" })));
    }
    let email = match token(&headers) {
        Some(token) => panel.auth.session(token).await?,
        None => None,
    };
    Ok(Json(match email {
        Some(email) => json!({ "status": "signed_in", "email": email }),
        None => json!({ "status": "signed_out" }),
    }))
}

pub async fn set_up(
    State(panel): State<Arc<Panel>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(setup): Json<Setup>,
) -> Result<Response> {
    let session = panel
        .auth
        .set_up(peer.ip(), &setup.token, &setup.email, &setup.password)
        .await?;
    with_cookie(&session, SESSION_SECONDS)
}

pub async fn sign_in(
    State(panel): State<Arc<Panel>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    Json(credentials): Json<Credentials>,
) -> Result<Response> {
    let session = panel
        .auth
        .sign_in(peer.ip(), &credentials.email, &credentials.password)
        .await?;
    with_cookie(&session, SESSION_SECONDS)
}

pub async fn sign_out(State(panel): State<Arc<Panel>>, headers: HeaderMap) -> Result<Response> {
    if let Some(token) = token(&headers) {
        panel.auth.sign_out(token).await?;
    }
    with_cookie("", 0)
}

fn with_cookie(session: &str, max_age: i64) -> Result<Response> {
    let cookie =
        format!("{COOKIE}={session}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}");
    let cookie = HeaderValue::from_str(&cookie).map_err(|err| Error::Internal(err.to_string()))?;
    Ok((StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response())
}

/// The session token sent by the browser.
pub fn token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|cookie| cookie.trim().split_once('='))
        .find(|(name, _)| *name == COOKIE)
        .map(|(_, value)| value)
}
