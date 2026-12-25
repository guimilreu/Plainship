use std::{convert::Infallible, net::SocketAddr, sync::Arc};

use axum::{
    Extension, Json,
    extract::{ConnectInfo, FromRequestParts, State},
    http::{Extensions, HeaderMap, HeaderName, HeaderValue, StatusCode, header, request::Parts},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{BehindProxy, Panel, apps::Domain};
use crate::{
    auth::{SESSION_SECONDS, SignIn},
    error::{Error, Result},
};

/// A browser only takes the first one over HTTPS and from the panel itself, so
/// an app on a domain next to it cannot put its own there.
const COOKIE: &str = "__Host-plainship_session";
const LOCAL_COOKIE: &str = "plainship_session";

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
    /// From an authenticator app, or a recovery code.
    code: Option<String>,
}

/// Tells the interface which screen to show first.
pub async fn session(
    State(panel): State<Arc<Panel>>,
    Session(session): Session,
) -> Result<Json<Value>> {
    if panel.auth.setup_token().is_some() {
        return Ok(Json(json!({ "status": "needs_setup" })));
    }
    let email = match session {
        Some(token) => panel.auth.session(&token).await?,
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
    proxied: Option<Extension<BehindProxy>>,
    Json(setup): Json<Setup>,
) -> Result<Response> {
    let session = panel
        .auth
        .set_up(peer.ip(), &setup.token, &setup.email, &setup.password)
        .await?;
    with_cookie(&session, SESSION_SECONDS, proxied.is_some())
}

pub async fn sign_in(
    State(panel): State<Arc<Panel>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    proxied: Option<Extension<BehindProxy>>,
    Json(credentials): Json<Credentials>,
) -> Result<Response> {
    let Credentials {
        email,
        password,
        code,
    } = &credentials;
    let auth = &panel.auth;
    match auth
        .sign_in(peer.ip(), email, password, code.as_deref())
        .await?
    {
        SignIn::Done(session) => with_cookie(&session, SESSION_SECONDS, proxied.is_some()),
        SignIn::NeedsCode => Ok(Json(json!({ "status": "needs_code" })).into_response()),
    }
}

pub async fn sign_out(
    State(panel): State<Arc<Panel>>,
    proxied: Option<Extension<BehindProxy>>,
    Session(session): Session,
) -> Result<Response> {
    if let Some(token) = session {
        panel.auth.sign_out(&token).await?;
    }
    with_cookie("", 0, proxied.is_some())
}

#[derive(Deserialize)]
pub struct NewPassword {
    current: String,
    new: String,
}

pub async fn change_password(
    State(panel): State<Arc<Panel>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    proxied: Option<Extension<BehindProxy>>,
    Session(session): Session,
    Json(password): Json<NewPassword>,
) -> Result<Response> {
    let session = session.unwrap_or_default();
    let session = panel
        .auth
        .change_password(peer.ip(), &session, &password.current, &password.new)
        .await?;
    with_cookie(&session, SESSION_SECONDS, proxied.is_some())
}

#[derive(Deserialize)]
pub struct PanelDomain {
    domain: Option<String>,
}

pub async fn panel(State(panel): State<Arc<Panel>>) -> Result<Json<Value>> {
    let domain = match panel.apps.panel_domain().await? {
        Some(name) => Some(Domain {
            ready: panel.apps.proxy.secured().await.contains(&name),
            name,
            redirect_to: None,
        }),
        None => None,
    };
    Ok(Json(
        json!({ "version": env!("CARGO_PKG_VERSION"), "domain": domain }),
    ))
}

pub async fn set_domain(
    State(panel): State<Arc<Panel>>,
    Json(new): Json<PanelDomain>,
) -> Result<StatusCode> {
    panel.apps.set_panel_domain(new.domain.as_deref()).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn with_cookie(session: &str, max_age: i64, https: bool) -> Result<Response> {
    Ok((StatusCode::NO_CONTENT, cookie(session, max_age, https)?).into_response())
}

pub fn cookie(session: &str, max_age: i64, https: bool) -> Result<[(HeaderName, HeaderValue); 1]> {
    let (name, secure) = if https {
        (COOKIE, "; Secure")
    } else {
        (LOCAL_COOKIE, "")
    };
    let cookie =
        format!("{name}={session}; Path=/; HttpOnly; SameSite=Strict; Max-Age={max_age}{secure}");
    let cookie = HeaderValue::from_str(&cookie).map_err(|err| Error::Internal(err.to_string()))?;
    Ok([(header::SET_COOKIE, cookie)])
}

/// The session token sent by the browser.
pub struct Session(pub Option<String>);

impl<S: Sync> FromRequestParts<S> for Session {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Infallible> {
        let token = token(&parts.headers, &parts.extensions);
        Ok(Self(token.map(str::to_owned)))
    }
}

pub fn token<'a>(headers: &'a HeaderMap, extensions: &Extensions) -> Option<&'a str> {
    let https = extensions.get::<BehindProxy>().is_some();
    let wanted = if https { COOKIE } else { LOCAL_COOKIE };
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(';'))
        .filter_map(|cookie| cookie.trim().split_once('='))
        .find(|(name, _)| *name == wanted)
        .map(|(_, value)| value)
}
