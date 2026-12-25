//! The panel's HTTP API and web interface.

mod account;
mod activity;
mod apps;
mod assets;
mod assistant;
mod catalog;
mod data;
mod github;
mod inside;
mod mcp;
mod operation;
mod telemetry;
mod two_factor;

use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use axum::{
    Router,
    extract::{ConnectInfo, DefaultBodyLimit, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, header},
    middleware::{self, Next},
    response::Response,
    routing::{delete, get, post, put},
};
use tokio::{
    sync::{Semaphore, watch},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use crate::{
    activity::Activity,
    apps::Apps,
    assistant::Assistant,
    auth::Auth,
    backups::Backups,
    catalog::Catalog,
    disk::Disk,
    error::{Error, Result},
    files::Files,
    logs::Logs,
    monitor::{Monitor, Overview},
    panel_backup::PanelBackups,
    programs::Programs,
    recovery::Recovery,
    tasks::Tasks,
    terminals::Terminals,
    upgrade::Upgrades,
};

pub struct Panel {
    pub auth: Auth,
    pub apps: Apps,
    pub monitor: Monitor,
    pub logs: Logs,
    pub activity: Activity,
    pub backups: Backups,
    pub assistant: Assistant,
    pub programs: Programs,
    pub terminals: Terminals,
    pub files: Files,
    pub tasks: Tasks,
    /// How many commands can run at the same time.
    pub commands: Semaphore,
    pub panel_backups: PanelBackups,
    pub recovery: Recovery,
    pub upgrades: Upgrades,
    pub disk: Disk,
    pub catalog: Catalog,
    /// Nothing until Docker answers for the first time.
    pub overview: watch::Receiver<Option<Overview>>,
    /// Ends the open streams, which would otherwise hold up a restart.
    pub closing: CancellationToken,
}

pub fn router(panel: Arc<Panel>) -> Router {
    // Adding a route here requires a session. The few that work without one
    // are listed below.
    let private = Router::new()
        .route("/api/sign-out", post(account::sign_out))
        .route("/api/password", put(account::change_password))
        .route(
            "/api/two-factor",
            get(two_factor::show).post(two_factor::start),
        )
        .route("/api/two-factor/confirm", post(two_factor::confirm))
        .route("/api/two-factor/codes", post(two_factor::renew_codes))
        .route("/api/two-factor/off", post(two_factor::turn_off))
        .route("/api/activity", get(activity::list))
        .route("/api/live", get(apps::live))
        .route("/api/apps", post(apps::create))
        .route("/api/apps/{name}", get(apps::show))
        .route("/api/apps/{name}", delete(apps::remove))
        .route("/api/apps/{name}/settings", put(apps::configure))
        .route("/api/apps/{name}/env", get(apps::env).put(apps::set_env))
        .route("/api/apps/{name}/domains", post(apps::add_domain))
        .route(
            "/api/apps/{name}/domains/{domain}",
            delete(apps::remove_domain).put(apps::redirect_domain),
        )
        .route("/api/apps/{name}/steps", delete(catalog::dismiss))
        .route("/api/catalog", get(catalog::list))
        .route("/api/catalog/{id}", post(catalog::install))
        .route("/api/catalog/installs/{name}", get(catalog::progress))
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
        .route("/api/apps/{name}/retry", post(apps::retry))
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
        .route("/api/apps/{name}/terminals", post(inside::open_terminal))
        .route(
            "/api/apps/{name}/terminals/{id}",
            delete(inside::close_terminal),
        )
        .route(
            "/api/apps/{name}/terminals/{id}/output",
            get(inside::terminal_output),
        )
        .route(
            "/api/apps/{name}/terminals/{id}/input",
            post(inside::terminal_input),
        )
        .route(
            "/api/apps/{name}/terminals/{id}/size",
            put(inside::terminal_size),
        )
        .route("/api/apps/{name}/commands", post(inside::run_command))
        .route("/api/apps/{name}/files", get(inside::files))
        .route("/api/apps/{name}/files/text", get(inside::file_text))
        .route("/api/apps/{name}/files/download", get(inside::download))
        .route(
            "/api/apps/{name}/tasks",
            get(inside::tasks).post(inside::create_task),
        )
        .route(
            "/api/apps/{name}/tasks/{id}",
            put(inside::change_task).delete(inside::delete_task),
        )
        .route("/api/apps/{name}/tasks/{id}/run", post(inside::run_task))
        .route(
            "/api/apps/{name}/tasks/{id}/cancel",
            post(inside::cancel_task),
        )
        .route("/api/apps/{name}/tasks/{id}/runs", get(inside::task_runs))
        .route("/api/upcoming", get(inside::upcoming))
        .route(
            "/api/panel/backup",
            get(operation::panel_backup).put(operation::set_panel_backup),
        )
        .route("/api/panel/backup/run", post(operation::run_panel_backup))
        .route(
            "/api/recovery",
            get(operation::returns).delete(operation::dismiss_returns),
        )
        .route("/api/recovery/apps/{name}", post(operation::retry_return))
        .route(
            "/api/upgrade",
            get(operation::upgrades)
                .put(operation::set_upgrades)
                .post(operation::upgrade),
        )
        .route("/api/disk", get(operation::disk))
        .route("/api/disk/clean", post(operation::clean_disk))
        .route("/api/github", get(github::show).delete(github::disconnect))
        .route("/api/github/manifest", post(github::manifest))
        .route("/api/github/connect", post(github::connect))
        .route("/api/github/repositories", get(github::repositories))
        .merge(assistant::routes())
        .route_layer(middleware::from_fn_with_state(
            panel.clone(),
            activity::record,
        ))
        // After the one before, so that it comes first.
        .route_layer(middleware::from_fn_with_state(
            panel.clone(),
            require_session,
        ));
    let public = Router::new()
        .route("/healthz", get(|| async { "ok\n" }))
        .route("/api/session", get(account::session))
        .route("/api/setup", post(account::set_up).layer(small()))
        .route(
            "/api/recovery/look",
            post(operation::look_for_panel).layer(small()),
        )
        .route(
            "/api/recovery/start",
            post(operation::bring_panel_back).layer(small()),
        )
        .route("/api/sign-in", post(account::sign_in).layer(small()))
        .route(
            "/api/github/webhook",
            // It decides by itself how much to read, and of what.
            post(github::webhook).layer(DefaultBodyLimit::disable()),
        )
        // It has its own tokens. Without one, it does not exist.
        .route("/mcp", post(mcp::serve))
        .fallback(assets::serve);
    private
        .merge(public)
        .layer(middleware::from_fn(finish_what_started))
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
            // A session can also expire, or end through another program.
            let _ = timeout(Duration::from_secs(30), panel.auth.session_ended()).await;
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

/// Who asks for something. The assistant and MCP clients use the same routes as
/// a person, through requests that the panel makes to itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Actor {
    Person,
    Assistant,
    Mcp,
}

async fn require_session(
    State(panel): State<Arc<Panel>>,
    mut request: Request,
    next: Next,
) -> Result<Response> {
    // Extensions never come from the network, so only the panel can say this.
    if request.extensions().get::<Actor>().is_some() {
        return Ok(next.run(request).await);
    }
    let signed_in = match account::token(request.headers(), request.extensions()) {
        Some(token) => panel.auth.session(token).await?.is_some(),
        None => false,
    };
    if signed_in {
        request.extensions_mut().insert(Actor::Person);
        Ok(next.run(request).await)
    } else {
        Err(Error::Unauthorized("Sign in to continue."))
    }
}

/// Whoever asked for a change may leave before the answer. That must not stop it
/// halfway, so changes happen in a task of their own.
async fn finish_what_started(request: Request, next: Next) -> Result<Response> {
    if matches!(*request.method(), Method::GET | Method::HEAD) {
        return Ok(next.run(request).await);
    }
    tokio::spawn(next.run(request))
        .await
        .map_err(|err| Error::Internal(err.to_string()))
}

/// Deployed apps can share a parent domain with the panel, so a `SameSite`
/// cookie is still sent with requests they make. This check stops those. They
/// could not read an answer, but asking already makes the server work.
async fn refuse_other_sites(request: Request, next: Next) -> Result<Response> {
    let reads = matches!(*request.method(), Method::GET | Method::HEAD);
    let scheme = match request.extensions().get::<BehindProxy>() {
        Some(_) => "https",
        None => "http",
    };
    let page = reads && !request.uri().path().starts_with("/api/");
    let typed = reads
        && request
            .headers()
            .get("sec-fetch-site")
            .is_some_and(|site| site == "none");
    if page || typed || is_same_origin(request.headers(), scheme) {
        Ok(next.run(request).await)
    } else {
        Err(Error::Forbidden("This request came from another site."))
    }
}

fn is_same_origin(headers: &HeaderMap, scheme: &str) -> bool {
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
        (Some((origin_scheme, origin_host)), Some(host)) => {
            origin_scheme == scheme && origin_host.eq_ignore_ascii_case(host)
        }
        _ => false,
    }
}

async fn security_headers(request: Request, next: Next) -> Response {
    let private = request.uri().path().starts_with("/api/");
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    if private {
        // Streams come with a weaker one.
        headers.remove(header::CACHE_CONTROL);
    }
    for (name, value) in [
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'self'; object-src 'none'; base-uri 'none'; \
             form-action 'self' https://github.com; frame-ancestors 'none'",
        ),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (
            HeaderName::from_static("cross-origin-resource-policy"),
            "same-origin",
        ),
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
                false,
                &[
                    ("origin", "http://panel.acme.com"),
                    ("host", "panel.acme.com"),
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
            let result = is_same_origin(&headers(pairs), "https");
            assert_eq!(result, allowed, "{pairs:?}");
        }
        let local = [
            ("origin", "http://127.0.0.1:4600"),
            ("host", "127.0.0.1:4600"),
        ];
        assert!(is_same_origin(&headers(&local), "http"));
    }
}
