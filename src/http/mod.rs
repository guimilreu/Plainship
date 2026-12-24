//! The panel's HTTP API and web interface.

mod account;
mod apps;
mod assets;
mod data;
mod github;
mod telemetry;

use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use axum::{
    Router,
    extract::{ConnectInfo, DefaultBodyLimit, Request, State},
    http::{HeaderMap, HeaderValue, Method, header},
    middleware::{self, Next},
    response::Response,
    routing::{delete, get, post, put},
};
use tokio::{sync::watch, time::sleep};
use tokio_util::sync::CancellationToken;

use crate::{
    apps::Apps,
    auth::Auth,
    backups::Backups,
    error::{Error, Result},
    logs::Logs,
    monitor::{Monitor, Overview},
};

pub struct Panel {
    pub auth: Auth,
    pub apps: Apps,
    pub monitor: Monitor,
    pub logs: Logs,
    pub backups: Backups,
    pub overview: watch::Receiver<Overview>,
    /// Ends the open streams, which would otherwise hold up a restart.
    pub closing: CancellationToken,
}

pub fn router(panel: Arc<Panel>) -> Router {
    // Adding a route here requires a session. The few that work without one
    // are listed below.
    let private = Router::new()
        .route("/api/sign-out", post(account::sign_out))
        .route("/api/password", put(account::change_password))
        .route("/api/live", get(apps::live))
        .route("/api/apps", post(apps::create))
        .route("/api/apps/{name}", get(apps::show))
        .route("/api/apps/{name}", delete(apps::remove))
        .route("/api/apps/{name}/settings", put(apps::configure))
        .route("/api/apps/{name}/env", get(apps::env).put(apps::set_env))
        .route("/api/apps/{name}/domains", post(apps::add_domain))
        .route(
            "/api/apps/{name}/domains/{domain}",
            delete(apps::remove_domain),
        )
        .route("/api/panel", get(account::panel))
        .route("/api/panel/domain", put(account::set_domain))
        .route("/api/apps/{name}/deploy", post(apps::deploy))
        .route("/api/apps/{name}/restart", post(apps::restart))
        .route("/api/apps/{name}/start", post(apps::restart))
        .route("/api/apps/{name}/stop", post(apps::stop))
        .route("/api/apps/{name}/logs", get(telemetry::logs))
        .route("/api/apps/{name}/logs/live", get(telemetry::live_logs))
        .route("/api/apps/{name}/usage", get(telemetry::app_usage))
        .route("/api/apps/{name}/history", get(telemetry::history))
        .route("/api/usage", get(telemetry::server_usage))
        .route("/api/past", get(telemetry::past))
        .route("/api/troubles", get(telemetry::troubles))
        .route(
            "/api/alerts",
            get(telemetry::alerts).put(telemetry::set_alerts),
        )
        .route("/api/alerts/test", post(telemetry::test_alerts))
        .route(
            "/api/retention",
            get(telemetry::retention).put(telemetry::set_retention),
        )
        .route("/api/apps/{name}/source", put(apps::set_source))
        .route("/api/apps/{name}/cancel", post(apps::cancel))
        .route("/api/apps/{name}/rollback", post(apps::roll_back))
        .route("/api/apps/{name}/deploys/{id}/log", get(apps::deploy_log))
        .route("/api/apps/{name}/folders", put(data::set_folders))
        .route(
            "/api/apps/{name}/backups",
            get(data::backups)
                .post(data::back_up)
                .put(data::set_schedule),
        )
        .route("/api/apps/{name}/backups/cancel", post(data::cancel))
        .route("/api/apps/{name}/backups/others", get(data::others))
        .route("/api/apps/{name}/restore", post(data::restore))
        .route("/api/apps/{name}/restore/undo", post(data::undo_restore))
        .route(
            "/api/backups",
            get(data::destination)
                .put(data::set_destination)
                .delete(data::forget_destination),
        )
        .route("/api/github", get(github::show).delete(github::disconnect))
        .route("/api/github/manifest", post(github::manifest))
        .route("/api/github/connect", post(github::connect))
        .route("/api/github/repositories", get(github::repositories))
        .route_layer(middleware::from_fn_with_state(
            panel.clone(),
            require_session,
        ));
    let public = Router::new()
        .route("/healthz", get(|| async { "ok\n" }))
        .route("/api/session", get(account::session))
        .route("/api/setup", post(account::set_up).layer(small()))
        .route("/api/sign-in", post(account::sign_in).layer(small()))
        .route(
            "/api/github/webhook",
            // It decides by itself how much to read, and of what.
            post(github::webhook).layer(DefaultBodyLimit::disable()),
        )
        .fallback(assets::serve);
    private
        .merge(public)
        .layer(middleware::from_fn(refuse_other_sites))
        .layer(middleware::from_fn(security_headers))
        .with_state(panel)
}

/// For what anyone can send.
fn small() -> DefaultBodyLimit {
    DefaultBodyLimit::max(16 * 1024)
}

/// Resolves when an open stream has to end: the panel stops, or whoever opened
/// it is no longer signed in.
async fn over(panel: Arc<Panel>, session: Option<String>) {
    let signed_out = async {
        let session = session.unwrap_or_default();
        loop {
            sleep(Duration::from_secs(30)).await;
            if !matches!(panel.auth.session(&session).await, Ok(Some(_))) {
                break;
            }
        }
    };
    tokio::select! {
        () = panel.closing.cancelled() => {}
        () = signed_out => {}
    }
}

/// Marks requests that came through the proxy, over HTTPS.
#[derive(Clone)]
pub struct BehindProxy;

/// The same panel, for requests from the proxy. Only there can the headers
/// that describe the visitor be trusted, because the proxy sets them.
pub fn behind_proxy(router: Router) -> Router {
    router.layer(middleware::from_fn(describe_visitor))
}

async fn describe_visitor(mut request: Request, next: Next) -> Response {
    let visitor = request
        .headers()
        .get("x-forwarded-for")
        .and_then(|value| value.to_str().ok()?.trim().parse().ok())
        .unwrap_or(IpAddr::from([0, 0, 0, 0]));
    let extensions = request.extensions_mut();
    extensions.insert(ConnectInfo(SocketAddr::new(visitor, 0)));
    extensions.insert(BehindProxy);
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        header::STRICT_TRANSPORT_SECURITY,
        HeaderValue::from_static("max-age=31536000"),
    );
    response
}

async fn require_session(
    State(panel): State<Arc<Panel>>,
    request: Request,
    next: Next,
) -> Result<Response> {
    let signed_in = match account::token(request.headers(), request.extensions()) {
        Some(token) => panel.auth.session(token).await?.is_some(),
        None => false,
    };
    if signed_in {
        Ok(next.run(request).await)
    } else {
        Err(Error::Unauthorized("Sign in to continue."))
    }
}

/// Deployed apps can share a parent domain with the panel, so a `SameSite`
/// cookie is still sent with requests they make. This check stops those.
async fn refuse_other_sites(request: Request, next: Next) -> Result<Response> {
    let reads = matches!(*request.method(), Method::GET | Method::HEAD);
    if reads || is_same_origin(request.headers()) {
        Ok(next.run(request).await)
    } else {
        Err(Error::Forbidden("This request came from another site."))
    }
}

fn is_same_origin(headers: &HeaderMap) -> bool {
    let text = |name| headers.get(name).map(HeaderValue::as_bytes);
    if let Some(site) = text("sec-fetch-site") {
        return site == b"same-origin";
    }
    let Some(origin) = text("origin") else {
        // Not a browser, so there are no cookies to abuse.
        return true;
    };
    let host = headers.get(header::HOST).and_then(|h| h.to_str().ok());
    let origin = std::str::from_utf8(origin).ok();
    match (origin.and_then(|o| o.split_once("://")), host) {
        (Some((_, origin_host)), Some(host)) => origin_host.eq_ignore_ascii_case(host),
        _ => false,
    }
}

async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    for (name, value) in [
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'self'; img-src 'self' data:; object-src 'none'; base-uri 'none'; \
             form-action 'self' https://github.com; frame-ancestors 'none'",
        ),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    headers
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    response
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
        pairs
            .iter()
            .map(|(name, value)| {
                (
                    header::HeaderName::from_static(name),
                    HeaderValue::from_static(value),
                )
            })
            .collect()
    }

    #[test]
    fn only_the_panel_itself_can_change_things() {
        for (allowed, pairs) in [
            (true, &[][..]),
            (true, &[("sec-fetch-site", "same-origin")]),
            (false, &[("sec-fetch-site", "same-site")]),
            (false, &[("sec-fetch-site", "cross-site")]),
            (
                true,
                &[
                    ("origin", "https://panel.acme.com"),
                    ("host", "panel.acme.com"),
                ],
            ),
            (
                true,
                &[
                    ("origin", "http://127.0.0.1:4600"),
                    ("host", "127.0.0.1:4600"),
                ],
            ),
            (
                false,
                &[
                    ("origin", "https://shop.acme.com"),
                    ("host", "panel.acme.com"),
                ],
            ),
            (false, &[("origin", "null"), ("host", "panel.acme.com")]),
        ] {
            assert_eq!(is_same_origin(&headers(pairs)), allowed, "{pairs:?}");
        }
    }
}
