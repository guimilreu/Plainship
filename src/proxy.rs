//! Caddy, which receives the traffic from the internet. It runs in its own
//! container, so apps stay online while Plainship restarts.
//!
//! Its admin API would let any app on the network change the routes, so it is
//! only reachable from inside its container. Plainship runs commands there.
//!
//! Reloading Caddy closes idle connections, and a visitor may be about to use
//! one of them. A deploy must not lose requests, so it does not reload: each
//! route reads where to go from a small file, and a deploy replaces the file.

use std::{
    collections::{BTreeMap, HashSet},
    iter,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde_json::{Value, json};
use sqlx::SqlitePool;
use tokio::time::{interval, sleep};

use crate::{
    docker::{Engine, ProxySpec},
    error::{Error, Result},
};

pub const IMAGE: &str = "caddy:2.11.9-alpine";
const CONFIG_DIR: &str = "/etc/caddy";
const CONFIG_FILE: &str = "plainship.json";
const CONFIG_PATH: &str = "/etc/caddy/plainship.json";
/// Has one file for each app, with the address of its current version.
const UPSTREAMS_DIR: &str = "/etc/caddy/upstreams";
const SOCKET_DIR: &str = "/run/plainship";
pub const SOCKET_FILE: &str = "panel.sock";
const RECHECK: Duration = Duration::from_secs(15);

#[derive(Clone)]
pub struct Proxy(Arc<Inner>);

struct Inner {
    db: SqlitePool,
    engine: Engine,
    http_port: u16,
    https_port: u16,
    /// Where the panel listens for the proxy.
    sockets: PathBuf,
    applied: tokio::sync::Mutex<Option<Applied>>,
    problem: Mutex<Option<String>>,
}

/// What Caddy is using, so that only changes are sent to it.
#[derive(Clone, PartialEq)]
struct Applied {
    config: String,
    /// Addresses by app.
    upstreams: BTreeMap<i64, String>,
}

#[derive(sqlx::FromRow)]
struct Route {
    domain: String,
    app_id: Option<i64>,
    app_name: Option<String>,
    stopped: Option<bool>,
    deploy_id: Option<i64>,
    port: Option<i64>,
    redirect_to: Option<String>,
}

impl Proxy {
    pub fn new(
        db: SqlitePool,
        engine: Engine,
        (http_port, https_port): (u16, u16),
        sockets: PathBuf,
    ) -> Self {
        Self(Arc::new(Inner {
            db,
            engine,
            http_port,
            https_port,
            sockets,
            applied: tokio::sync::Mutex::default(),
            problem: Mutex::default(),
        }))
    }

    /// Why domains are not being served, if they are not.
    pub fn problem(&self) -> Option<String> {
        self.0.problem.lock().unwrap().clone()
    }

    /// Makes Caddy serve what the database says. It does nothing when that is
    /// already the case, or when nobody uses a domain yet.
    pub async fn sync(&self) -> Result<()> {
        self.apply(false).await.map(|_| ())
    }

    async fn apply(&self, needed: bool) -> Result<Option<String>> {
        let mut applied = self.0.applied.lock().await;
        let result = self.apply_locked(&mut applied, needed).await;
        *self.0.problem.lock().unwrap() = result.as_ref().err().map(ToString::to_string);
        result
    }

    /// Returns the container that runs Caddy.
    async fn apply_locked(
        &self,
        applied: &mut Option<Applied>,
        needed: bool,
    ) -> Result<Option<String>> {
        let Inner { db, engine, .. } = &*self.0;
        let routes: Vec<Route> = sqlx::query_as(
            "SELECT domains.name AS domain, apps.id AS app_id, apps.name AS app_name,
                    apps.stopped, deploys.id AS deploy_id, deploys.port,
                    domains.redirect_to
             FROM domains
             LEFT JOIN apps ON apps.id = domains.app_id
             LEFT JOIN deploys ON deploys.id =
                (SELECT max(id) FROM deploys WHERE app_id = apps.id AND status = 'succeeded')
             ORDER BY domains.name",
        )
        .fetch_all(db)
        .await?;
        let wanted = Applied {
            config: config(&routes, self.0.https_port).to_string(),
            upstreams: routes
                .iter()
                .filter_map(|route| Some((route.app_id?, route.upstream()?)))
                .collect(),
        };
        let files: Vec<(String, &str)> = iter::once((CONFIG_FILE.to_owned(), &*wanted.config))
            .chain(
                wanted
                    .upstreams
                    .iter()
                    .map(|(app, address)| (format!("upstreams/{app}"), &**address)),
            )
            .collect();

        let spec = ProxySpec {
            image: IMAGE,
            command: &["caddy", "run", "--config", CONFIG_PATH],
            http_port: self.0.http_port,
            https_port: self.0.https_port,
            sockets: (&self.0.sockets, SOCKET_DIR),
        };
        let mut found = engine.proxy().await?;
        let outdated = found.take_if(|proxy| proxy.version != spec.version());
        let Some(proxy) = found else {
            let unused = routes.is_empty() && !needed;
            if !unused {
                // While the old one still serves everyone.
                engine.pull_if_missing(IMAGE).await?;
            }
            if let Some(outdated) = outdated {
                engine.remove(&outdated.id).await?;
            }
            if unused {
                return Ok(None);
            }
            let id = engine.create_proxy(&spec).await?;
            engine.put_files(&id, CONFIG_DIR, &files).await?;
            if let Err(err) = engine.start(&id).await {
                engine.remove(&id).await?;
                return Err(explain(err));
            }
            *applied = Some(wanted);
            return Ok(Some(id));
        };
        if !proxy.running {
            engine.put_files(&proxy.id, CONFIG_DIR, &files).await?;
            engine.start(&proxy.id).await.map_err(explain)?;
        } else if applied.as_ref() != Some(&wanted) {
            let previous = applied.take();
            for (app, address) in &wanted.upstreams {
                let known = previous.as_ref().and_then(|p| p.upstreams.get(app));
                if known != Some(address) {
                    self.redirect(&proxy.id, *app, address).await?;
                }
            }
            if previous.is_none_or(|previous| previous.config != wanted.config) {
                engine.put_files(&proxy.id, CONFIG_DIR, &files).await?;
                self.reload(&proxy.id).await?;
            }
        }
        *applied = Some(wanted);
        Ok(Some(proxy.id))
    }

    /// Sends the visitors of an app to another address, from one request to
    /// the next.
    async fn redirect(&self, id: &str, app: i64, address: &str) -> Result<()> {
        let engine = &self.0.engine;
        let new = format!("upstreams/{app}.new");
        engine.put_files(id, CONFIG_DIR, &[(new, address)]).await?;
        // Writing over the file would let a request read half an address.
        let file = format!("{UPSTREAMS_DIR}/{app}");
        let (code, output) = engine
            .exec(id, &["mv", "-f", &format!("{file}.new"), &file])
            .await?;
        if code != 0 {
            return Err(Error::Internal(format!(
                "Caddy did not take the new address of an app: {}",
                output.trim()
            )));
        }
        Ok(())
    }

    async fn reload(&self, id: &str) -> Result<()> {
        let command = ["caddy", "reload", "--config", CONFIG_PATH];
        let mut output = String::new();
        // Caddy refuses connections for a moment after its container starts.
        for _ in 0..10 {
            let result = self.0.engine.exec(id, &command).await?;
            if result.0 == 0 {
                return Ok(());
            }
            output = result.1;
            sleep(Duration::from_millis(500)).await;
        }
        eprintln!("error: Caddy refused its configuration: {output}");
        Err(Error::Internal(
            "Caddy refused its configuration. The details are in the Plainship logs.".into(),
        ))
    }

    /// Whether a container answers the way it will have to answer visitors.
    pub async fn probe(
        &self,
        host: &str,
        port: i64,
        path: Option<&str>,
        domain: Option<&str>,
    ) -> Result<bool> {
        let running = self.apply(true).await.map_err(|err| {
            Error::Internal(format!(
                "Plainship checks the app through its proxy, which is not running. {err}"
            ))
        })?;
        let id = running.ok_or_else(|| {
            Error::Internal("Caddy is not running, so the app cannot be checked.".into())
        })?;
        let port = port.to_string();
        let result = match path {
            None => {
                let command = ["nc", "-z", "-w", "2", host, &port];
                self.0.engine.exec(&id, &command).await?
            }
            Some(path) => {
                let host_header = format!("Host: {}", domain.unwrap_or(host));
                let url = format!("http://{host}:{port}{path}");
                let command = [
                    // An answer can go on forever.
                    "timeout",
                    "10",
                    "wget",
                    "-q",
                    "-O",
                    "/dev/null",
                    "-T",
                    "5",
                    "--header",
                    &host_header,
                    // Many frameworks redirect anything else to HTTPS.
                    "--header",
                    "X-Forwarded-Proto: https",
                    &url,
                ];
                self.0.engine.exec(&id, &command).await?
            }
        };
        Ok(result.0 == 0)
    }

    /// The domains that already have a certificate. None when Docker cannot
    /// tell, because nothing else depends on it.
    pub async fn secured(&self) -> HashSet<String> {
        self.find_secured().await.unwrap_or_default()
    }

    async fn find_secured(&self) -> Result<HashSet<String>> {
        let Some(proxy) = self.0.engine.proxy().await?.filter(|proxy| proxy.running) else {
            return Ok(HashSet::new());
        };
        let command = ["find", "/data/caddy/certificates", "-name", "*.crt"];
        let (_, output) = self.0.engine.exec(&proxy.id, &command).await?;
        Ok(output
            .lines()
            .filter_map(|path| path.rsplit('/').next()?.strip_suffix(".crt"))
            .map(str::to_owned)
            .collect())
    }

    /// Brings Caddy back if someone removes it, and retries what failed.
    pub async fn watch(self) {
        let mut recheck = interval(RECHECK);
        loop {
            recheck.tick().await;
            // The panel shows the problem.
            let _ = self.sync().await;
        }
    }
}

fn explain(err: Error) -> Error {
    let text = err.to_string();
    if text.contains("already in use") || text.contains("already allocated") {
        Error::Conflict(
            "Another program on this server uses the ports for websites, 80 and 443. Domains \
             start working when it stops."
                .into(),
        )
    } else {
        err
    }
}

pub fn container_name(app_name: &str, deploy_id: i64) -> String {
    format!("plainship-{app_name}-{deploy_id}")
}

fn config(routes: &[Route], https_port: u16) -> Value {
    let routes: Vec<Value> = routes
        .iter()
        .map(|route| {
            json!({
                "match": [{ "host": [route.domain] }],
                "handle": [handler(route, https_port)],
                "terminal": true,
            })
        })
        .collect();
    json!({
        "admin": { "listen": "localhost:2019" },
        "apps": { "http": { "servers": { "web": {
            "listen": [":443"],
            "routes": routes,
        } } } },
    })
}

impl Route {
    fn upstream(&self) -> Option<String> {
        match self {
            Self {
                app_name: Some(name),
                stopped: Some(false),
                deploy_id: Some(deploy),
                port: Some(port),
                ..
            } => Some(format!("{}:{port}", container_name(name, *deploy))),
            _ => None,
        }
    }
}

fn handler(route: &Route, https_port: u16) -> Value {
    if let Some(target) = &route.redirect_to {
        let port = match https_port {
            443 => String::new(),
            port => format!(":{port}"),
        };
        return json!({
            "handler": "static_response",
            // Unlike 301, it also keeps what a form or a webhook sends.
            "status_code": 308,
            "headers": { "Location": [format!("https://{target}{port}{{http.request.uri}}")] },
        });
    }
    let upstream = match route.app_id {
        None => format!("unix/{SOCKET_DIR}/{SOCKET_FILE}"),
        Some(app) if route.upstream().is_some() => format!("{{file.{UPSTREAMS_DIR}/{app}}}"),
        Some(_) => {
            return json!({
                "handler": "static_response",
                "status_code": 503,
                "headers": { "Content-Type": ["text/plain; charset=utf-8"] },
                "body": "This app is not running.\n",
            });
        }
    };
    json!({
        "handler": "reverse_proxy",
        "upstreams": [{ "dial": upstream }],
        // A container that is restarting makes visitors wait, not fail.
        "load_balancing": { "try_duration": "5s", "try_interval": "250ms" },
        // Otherwise a reload would close the WebSockets of every app.
        "stream_close_delay": "24h",
    })
}

/// The panel sends domains in the form that DNS uses, so there is no need to
/// handle accents here.
pub fn normalize_domain(domain: &str) -> Result<String> {
    let domain = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    let valid_label = |label: &str| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    let last = domain.rsplit('.').next().unwrap_or_default();
    let valid = domain.len() <= 253
        && domain.contains('.')
        && domain.split('.').all(valid_label)
        // Certificates are for names, and this would be an IP address.
        && !last.bytes().all(|b| b.is_ascii_digit());
    if valid {
        Ok(domain)
    } else {
        Err(Error::Invalid(
            "Enter a domain, like shop.example.com.".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_domain_names_reach_the_configuration() {
        for (input, expected) in [
            ("shop.example.com", "shop.example.com"),
            (" Shop.Example.com. ", "shop.example.com"),
            ("xn--caf-dma.example", "xn--caf-dma.example"),
            ("shop.localhost", "shop.localhost"),
        ] {
            assert_eq!(normalize_domain(input).unwrap(), expected);
        }
        for input in [
            "",
            "localhost",
            "10.0.0.1",
            "*.example.com",
            "-a.example.com",
            "a..com",
            "exa mple.com",
            "example.com/path",
            "example.com:443",
            "{env.SECRET}.com",
            "café.com",
        ] {
            assert!(normalize_domain(input).is_err(), "{input}");
        }
    }

    #[test]
    fn a_domain_leads_to_the_current_version_or_says_that_there_is_none() {
        let route = |stopped, deploy_id, port| Route {
            domain: "shop.example.com".into(),
            app_id: Some(1),
            app_name: Some("shop".into()),
            stopped: Some(stopped),
            deploy_id,
            port,
            redirect_to: None,
        };
        let dial = |route: &Route| handler(route, 443)["upstreams"][0]["dial"].clone();
        let (old, new) = (
            route(false, Some(7), Some(3000)),
            route(false, Some(8), Some(8080)),
        );
        assert_eq!(old.upstream().unwrap(), "plainship-shop-7:3000");
        assert_eq!(new.upstream().unwrap(), "plainship-shop-8:8080");
        assert_eq!(dial(&old), "{file./etc/caddy/upstreams/1}");
        // The same configuration means that a deploy does not reload Caddy.
        assert_eq!(config(&[old], 443), config(&[new], 443));
        for off in [
            route(true, Some(7), Some(3000)),
            route(false, None, None),
            route(false, Some(7), None),
        ] {
            assert_eq!(handler(&off, 443)["status_code"], 503);
        }
        let panel = Route {
            domain: "panel.example.com".into(),
            app_id: None,
            app_name: None,
            stopped: None,
            deploy_id: None,
            port: None,
            redirect_to: None,
        };
        assert_eq!(dial(&panel), "unix//run/plainship/panel.sock");
    }

    #[test]
    fn a_redirect_keeps_the_path_even_when_the_app_is_stopped() {
        let route = Route {
            domain: "www.example.com".into(),
            app_id: Some(1),
            app_name: Some("shop".into()),
            stopped: Some(true),
            deploy_id: None,
            port: None,
            redirect_to: Some("example.com".into()),
        };
        for (port, location) in [
            (443, "https://example.com{http.request.uri}"),
            (8443, "https://example.com:8443{http.request.uri}"),
        ] {
            let answer = handler(&route, port);
            assert_eq!(answer["status_code"], 308);
            assert_eq!(answer["headers"]["Location"][0], location);
        }
    }
}
