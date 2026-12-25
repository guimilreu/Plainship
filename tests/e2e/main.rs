//! Runs the real binary against a real Docker. These tests are ignored by
//! default because they need one: `cargo test --test e2e -- --ignored`.

mod assistant;
mod catalog;
mod data;
mod databases;
mod github;
mod inside;
mod operation;
mod security;
mod telemetry;

use std::{
    io::{BufRead, BufReader},
    net::{SocketAddr, TcpListener},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use futures_util::StreamExt;
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};
use tokio::time::sleep;

const IMAGE: &str = "nginx:1.29-alpine";
/// Long enough to download everything that a build needs.
const TIMEOUT: Duration = Duration::from_secs(400);

struct Panel {
    process: Child,
    data: PathBuf,
    url: String,
    token: Option<String>,
    https_port: u16,
    http: Client,
}

impl Panel {
    /// Starts the panel on a free port with the data of the test called `name`.
    fn start(name: &str) -> Self {
        let data = std::env::temp_dir().join(format!("plainship-{name}-{}", std::process::id()));
        Self::start_with(data, None)
    }

    fn start_with_github(name: &str, api: &str) -> Self {
        let data = std::env::temp_dir().join(format!("plainship-{name}-{}", std::process::id()));
        Self::start_with(data, Some(api))
    }

    fn start_with(data: PathBuf, github: Option<&str>) -> Self {
        let envs: Vec<_> = github
            .map(|api| ("PLAINSHIP_GITHUB_API", api))
            .into_iter()
            .collect();
        Self::start_at(data, "127.0.0.1:0", &envs)
    }

    fn start_at(data: PathBuf, address: &str, envs: &[(&str, &str)]) -> Self {
        let (http_port, https_port) = (free_port(), free_port());
        let mut process = Command::new(env!("CARGO_BIN_EXE_plainship"))
            .args(["serve", "--addr", address, "--data"])
            .arg(&data)
            .args(["--http-port", &http_port.to_string()])
            .args(["--https-port", &https_port.to_string()])
            .envs(envs.iter().copied())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(process.stderr.take().unwrap()).lines();
        let greeting = lines.next().unwrap().unwrap();
        let address = greeting.split_whitespace().last().unwrap().to_owned();
        // Keeps the pipe empty, and shows the server's errors in the test.
        std::thread::spawn(move || lines.map_while(Result::ok).for_each(|l| eprintln!("{l}")));

        let token = std::fs::read_to_string(data.join("setup-link"))
            .ok()
            .and_then(|link| Some(link.trim().split_once("#setup=")?.1.to_owned()));
        Self {
            process,
            data,
            url: address,
            token,
            https_port,
            http: Client::builder().cookie_store(true).build().unwrap(),
        }
    }

    async fn send(&self, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
        let response = self
            .http
            .request(method, format!("{}{path}", self.url))
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = response.status();
        (status, response.json().await.unwrap_or_default())
    }

    async fn post(&self, path: &str, body: Value) -> StatusCode {
        let (status, body) = self.send(Method::POST, path, body).await;
        if !status.is_success() {
            eprintln!("{path}: {status} {body}");
        }
        status
    }

    async fn get(&self, path: &str) -> Value {
        let (status, body) = self.send(Method::GET, path, Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        body
    }

    async fn set_up(&self) {
        let account = json!({
            "token": self.token.as_ref().unwrap(),
            "email": "ana@example.com",
            "password": "a long enough password",
        });
        assert_eq!(
            self.post("/api/setup", account).await,
            StatusCode::NO_CONTENT
        );
    }

    async fn sign_in(&self) {
        let credentials =
            json!({ "email": "ana@example.com", "password": "a long enough password" });
        assert_eq!(
            self.post("/api/sign-in", credentials).await,
            StatusCode::NO_CONTENT
        );
    }

    /// Reads the live overview until `done` accepts it.
    async fn wait(&self, what: &str, done: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + TIMEOUT;
        let mut last = Value::Null;
        while Instant::now() < deadline {
            let mut stream = self
                .http
                .get(format!("{}/api/live", self.url))
                .send()
                .await
                .unwrap()
                .bytes_stream();
            let mut buffer = String::new();
            while let Ok(Some(Ok(chunk))) =
                tokio::time::timeout_at(deadline.into(), stream.next()).await
            {
                buffer.push_str(&String::from_utf8_lossy(&chunk));
                while let Some((event, rest)) = buffer.split_once("\n\n") {
                    if let Some(data) = event.strip_prefix("data: ") {
                        last = serde_json::from_str(data).unwrap();
                        if done(&last) {
                            return last;
                        }
                    }
                    buffer = rest.to_owned();
                }
            }
        }
        panic!("timed out waiting for {what}: {last:#}");
    }

    async fn wait_state(&self, app: &str, state: &str) -> Value {
        let overview = self
            .wait(&format!("{app} to be {state}"), |overview| {
                find(overview, app).is_some_and(|app| app["state"] == state)
            })
            .await;
        find(&overview, app).unwrap().clone()
    }

    /// Waits for the deploy after `previous`, and returns its id. The state
    /// alone could still be the one from before the deploy.
    async fn wait_deploy(&self, app: &str, previous: i64, state: &str) -> i64 {
        let overview = self
            .wait(&format!("{app} to be {state} again"), |overview| {
                find(overview, app).is_some_and(|app| {
                    app["state"] == state && app["deploy"]["id"].as_i64() > Some(previous)
                })
            })
            .await;
        find(&overview, app).unwrap()["deploy"]["id"]
            .as_i64()
            .unwrap()
    }
}

/// A visitor of `domain`, who reaches it through the proxy of this test.
fn visitor(panel: &Panel, domain: &str) -> Client {
    Client::builder()
        .cookie_store(true)
        .resolve(domain, SocketAddr::from(([127, 0, 0, 1], panel.https_port)))
        // Domains under .localhost get a certificate that Caddy signs itself.
        .tls_danger_accept_invalid_certs(true)
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap()
}

fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

/// Removes the proxy of this test and its certificates. The panel ends first,
/// because it would start the proxy again.
fn remove_proxy(panel: &mut Panel) {
    panel.process.kill().unwrap();
    panel.process.wait().unwrap();
    let data = panel.data.file_name().unwrap().to_str().unwrap();
    let format = "{{.Names}} {{.Label \"plainship.proxy\"}}";
    let proxies = docker(&[
        "ps",
        "-a",
        "--filter",
        "label=plainship.proxy",
        "--format",
        format,
    ]);
    let proxy = proxies.lines().find(|line| line.contains(data)).unwrap();
    let name = proxy.split(' ').next().unwrap();
    docker(&["rm", "-fv", name]);
    let instance = name.strip_prefix("plainship-proxy-").unwrap();
    docker(&[
        "volume",
        "rm",
        &format!("plainship-certificates-{instance}"),
    ]);
}

impl Drop for Panel {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

fn find<'a>(overview: &'a Value, app: &str) -> Option<&'a Value> {
    overview["apps"]
        .as_array()?
        .iter()
        .find(|a| a["name"] == app)
}

fn docker(args: &[&str]) -> String {
    let output = Command::new("docker").args(args).output().unwrap();
    assert!(
        output.status.success(),
        "docker {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

/// The containers of an app, by the names Plainship gives them.
fn containers(app: &str) -> Vec<String> {
    let filter = format!("name=^plainship-{app}-[0-9]+$");
    docker(&["ps", "-a", "--filter", &filter, "--format", "{{.Names}}"])
        .lines()
        .map(str::to_owned)
        .collect()
}

/// The old version may still be shutting down when the new one is running. It
/// gets 10 seconds for its last visitors, and Docker gives it 10 more to end.
async fn one_container(app: &str) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let containers = containers(app);
        if containers.len() == 1 {
            return containers;
        }
        assert!(Instant::now() < deadline, "still running: {containers:?}");
        sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn an_app_from_deploy_to_removal() {
    let panel = Panel::start("lifecycle");
    let app = format!("e2e-life-{}", std::process::id());

    // Nothing works before signing in.
    let new_app = json!({ "name": app, "image": IMAGE, "memory_mb": 128 });
    assert_eq!(
        panel.post("/api/apps", new_app.clone()).await,
        StatusCode::UNAUTHORIZED
    );
    panel.set_up().await;

    assert_eq!(
        panel.post("/api/apps", new_app.clone()).await,
        StatusCode::CREATED
    );
    assert_eq!(panel.post("/api/apps", new_app).await, StatusCode::CONFLICT);
    panel.wait_state(&app, "running").await;
    let first = containers(&app);
    assert_eq!(first.len(), 1);

    // It crashes, says why, and recovers without help.
    docker(&["exec", &first[0], "kill", "1"]);
    let crashed = panel.wait_state(&app, "crashed").await;
    assert!(crashed["reason"].as_str().unwrap().contains("exited"));
    let recovered = panel.wait_state(&app, "running").await;
    assert!(recovered["last_crash"]["at"].is_i64());

    // Docker starts it again at once, and the reason is not lost with that.
    let eat = "tail /dev/zero; kill 1";
    docker(&["exec", &first[0], "sh", "-c", eat]);
    let crashed = panel.wait_state(&app, "crashed").await;
    let reason = crashed["reason"].as_str().unwrap();
    assert!(reason.contains("memory"), "{reason}");
    panel.wait_state(&app, "running").await;

    // A version that does not start leaves the old one running.
    let broken = json!({ "image": "alpine:3.22" });
    let path = format!("/api/apps/{app}/deploy");
    assert_eq!(panel.post(&path, broken).await, StatusCode::ACCEPTED);
    let failed = panel.wait_state(&app, "deploy_failed").await;
    assert!(
        failed["reason"]
            .as_str()
            .unwrap()
            .contains("did not stay up")
    );
    assert_eq!(containers(&app), first);

    // A good version replaces it.
    assert_eq!(panel.post(&path, json!({})).await, StatusCode::ACCEPTED);
    panel.wait_state(&app, "running").await;
    let second = one_container(&app).await;
    assert_ne!(first, second);

    let path = format!("/api/apps/{app}");
    let stop = panel.post(&format!("{path}/stop"), json!({})).await;
    assert_eq!(stop, StatusCode::NO_CONTENT);
    panel.wait_state(&app, "stopped").await;
    let start = panel.post(&format!("{path}/start"), json!({})).await;
    assert_eq!(start, StatusCode::ACCEPTED);
    let last = panel.wait_state(&app, "running").await;

    // An image that is only on this server, and then another with its name.
    let local = format!("plainship-test-{app}:latest");
    let base = one_container(&app).await.remove(0);
    let create = |container: &str, number: i32| {
        let label = format!("LABEL number={number}");
        docker(&["commit", "--change", &label, container, &local])
    };
    let old = create(&base, 1);
    let image = json!({ "image": local });
    let deploy = format!("{path}/deploy");
    let status = panel.post(&deploy, image.clone()).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let last = last["deploy"]["id"].as_i64().unwrap();
    let first = panel.wait_deploy(&app, last, "running").await;
    let new = create(&one_container(&app).await[0], 2);
    assert_eq!(panel.post(&deploy, image).await, StatusCode::ACCEPTED);
    panel.wait_deploy(&app, first, "running").await;
    one_container(&app).await;
    docker(&["rmi", &old]);
    let back = json!({ "deploy_id": first });
    let gone = panel.post(&format!("{path}/rollback"), back).await;
    assert_eq!(gone, StatusCode::NOT_FOUND);

    let (status, _) = panel.send(Method::DELETE, &path, json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    docker(&["rmi", &new]);
    panel
        .wait("the app to be gone", |overview| {
            find(overview, &app).is_none()
        })
        .await;
    assert!(containers(&app).is_empty());
    std::fs::remove_dir_all(&panel.data).unwrap();
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_domain_never_loses_a_request_during_deploys() {
    let mut panel = Panel::start("serve");
    let app = format!("e2e-serve-{}", std::process::id());
    let domain = format!("{app}.localhost");
    let url = format!("https://{domain}:{}/", panel.https_port);
    let path = format!("/api/apps/{app}");
    panel.set_up().await;
    let new_app = json!({ "name": app, "image": IMAGE, "memory_mb": 128 });
    assert_eq!(panel.post("/api/apps", new_app).await, StatusCode::CREATED);
    let deploy = panel.wait_deploy(&app, 0, "running").await;

    let add = json!({ "domain": domain });
    let added = panel.post(&format!("{path}/domains"), add.clone()).await;
    assert_eq!(added, StatusCode::CREATED);
    let again = panel.post(&format!("{path}/domains"), add).await;
    assert_eq!(again, StatusCode::CONFLICT);

    let visitor = visitor(&panel, &domain);
    let deadline = Instant::now() + Duration::from_secs(30);
    while !visitor
        .get(&url)
        .send()
        .await
        .is_ok_and(|r| r.status() == 200)
    {
        assert!(Instant::now() < deadline, "{url} never answered");
        sleep(Duration::from_millis(200)).await;
    }
    let (_, details) = panel.send(Method::GET, &path, json!({})).await;
    assert_eq!(details["domains"][0]["ready"], true, "{details}");
    assert_eq!(details["port"], 80);

    // Constant load from here until the last deploy is over.
    let done = Arc::new(AtomicBool::new(false));
    let served = Arc::new(AtomicUsize::new(0));
    let workers: Vec<_> = (0..8)
        .map(|_| {
            let (visitor, url) = (visitor.clone(), url.clone());
            let (done, served) = (done.clone(), served.clone());
            tokio::spawn(async move {
                let mut failures = Vec::new();
                while !done.load(Ordering::Relaxed) {
                    match visitor.get(&url).send().await {
                        Ok(response) if response.status() == 200 => {
                            served.fetch_add(1, Ordering::Relaxed);
                        }
                        Ok(response) => failures.push(response.status().to_string()),
                        Err(err) => failures.push(format!("{err:?}")),
                    }
                    sleep(Duration::from_millis(5)).await;
                }
                failures
            })
        })
        .collect();

    let settings = json!({ "memory_mb": 160, "cpu_millis": 500, "port": 80, "health_path": "/" });
    let (status, body) = panel
        .send(Method::PUT, &format!("{path}/settings"), settings)
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let deploy = panel.wait_deploy(&app, deploy, "running").await;

    let env = json!([{ "key": "API_TOKEN", "value": "a-secret-to-look-for" }]);
    let (status, body) = panel
        .send(Method::PUT, &format!("{path}/env"), env.clone())
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let deploy = panel.wait_deploy(&app, deploy, "running").await;

    // A version that breaks must not take the domain down.
    let broken = json!({ "image": "alpine:3.22" });
    panel.post(&format!("{path}/deploy"), broken).await;
    let deploy = panel.wait_deploy(&app, deploy, "deploy_failed").await;
    panel.post(&format!("{path}/restart"), json!({})).await;
    panel.wait_deploy(&app, deploy, "running").await;
    let current = one_container(&app).await;
    done.store(true, Ordering::Relaxed);
    let mut failures = Vec::new();
    for worker in workers {
        failures.extend(worker.await.unwrap());
    }
    let served = served.load(Ordering::Relaxed);
    assert!(
        failures.is_empty(),
        "{} of {served}: {failures:?}",
        failures.len()
    );
    assert!(served > 1000, "only {served} requests");

    // The container has the settings, and the database hides the secret.
    let inspect = docker(&["inspect", &current[0]]);
    let inspect: Value = serde_json::from_str(&inspect).unwrap();
    assert_eq!(inspect[0]["HostConfig"]["Memory"], 160 * 1024 * 1024);
    assert_eq!(inspect[0]["HostConfig"]["NanoCpus"], 500_000_000);
    let has = |wanted: &str| {
        let env = inspect[0]["Config"]["Env"].as_array().unwrap();
        env.iter().any(|variable| variable == wanted)
    };
    assert!(has("API_TOKEN=a-secret-to-look-for"));
    assert!(has("PORT=80"));
    let (_, stored) = panel
        .send(Method::GET, &format!("{path}/env"), json!({}))
        .await;
    assert_eq!(stored, env);
    for file in ["plainship.db", "plainship.db-wal"] {
        let bytes = std::fs::read(panel.data.join(file)).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("a-secret-to-look-for"));
    }

    panel.post(&format!("{path}/stop"), json!({})).await;
    let stopped = visitor.get(&url).send().await.unwrap();
    assert_eq!(stopped.status(), StatusCode::SERVICE_UNAVAILABLE);

    // The proxy reaches the panel through a socket, which only works when
    // Docker runs on this machine and not inside a virtual one.
    if cfg!(target_os = "linux") {
        the_panel_has_a_domain_too(&panel).await;
    }

    let (status, _) = panel.send(Method::DELETE, &path, json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    remove_proxy(&mut panel);
    std::fs::remove_dir_all(&panel.data).unwrap();
}

async fn the_panel_has_a_domain_too(panel: &Panel) {
    let domain = "panel.localhost";
    let (status, _) = panel
        .send(
            Method::PUT,
            "/api/panel/domain",
            json!({ "domain": domain }),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let visitor = visitor(panel, domain);
    let url = format!("https://{domain}:{}", panel.https_port);
    let deadline = Instant::now() + Duration::from_secs(30);
    while !visitor
        .get(format!("{url}/healthz"))
        .send()
        .await
        .is_ok_and(|r| r.status() == 200)
    {
        assert!(Instant::now() < deadline, "{url} never answered");
        sleep(Duration::from_millis(200)).await;
    }
    let sign_in = visitor
        .post(format!("{url}/api/sign-in"))
        .json(&json!({ "email": "ana@example.com", "password": "a long enough password" }))
        .send()
        .await
        .unwrap();
    assert_eq!(sign_in.status(), StatusCode::NO_CONTENT);
    let cookie = sign_in.headers()["set-cookie"].to_str().unwrap();
    assert!(cookie.ends_with("; Secure"), "{cookie}");
    let overview = visitor
        .get(format!("{url}/api/panel"))
        .send()
        .await
        .unwrap();
    assert_eq!(overview.status(), StatusCode::OK);
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn apps_survive_a_panel_that_dies_mid_deploy() {
    let mut panel = Panel::start("recovery");
    let app = format!("e2e-dies-{}", std::process::id());
    panel.set_up().await;
    let new_app = json!({ "name": app, "image": IMAGE, "memory_mb": 128 });
    assert_eq!(panel.post("/api/apps", new_app).await, StatusCode::CREATED);
    panel.wait_state(&app, "running").await;
    let before = containers(&app);

    let restart = format!("/api/apps/{app}/restart");
    assert_eq!(panel.post(&restart, json!({})).await, StatusCode::ACCEPTED);
    let deadline = Instant::now() + Duration::from_secs(20);
    while containers(&app).len() < 2 {
        assert!(
            Instant::now() < deadline,
            "the second container never started"
        );
        sleep(Duration::from_millis(50)).await;
    }
    panel.process.kill().unwrap();
    panel.process.wait().unwrap();
    assert_eq!(containers(&app).len(), 2);

    let mut panel = Panel::start_with(panel.data.clone(), None);
    assert!(panel.token.is_none(), "it must not offer setup again");
    panel.sign_in().await;
    let status = panel.wait_state(&app, "deploy_failed").await;
    assert!(
        status["reason"]
            .as_str()
            .unwrap()
            .contains("Plainship stopped")
    );
    assert_eq!(containers(&app), before);

    // Going back to an older copy of the database, which knows a version that
    // was already replaced.
    let end = |panel: &mut Panel| {
        panel.process.kill().unwrap();
        panel.process.wait().unwrap();
    };
    let data = panel.data.clone();
    let copy = |from: &str, to: &str| {
        for end in ["", "-wal"] {
            let path = |name: &str| data.join(format!("{name}{end}"));
            std::fs::copy(path(from), path(to)).unwrap();
        }
    };
    end(&mut panel);
    copy("plainship.db", "older.db");
    let mut panel = Panel::start_with(panel.data.clone(), None);
    panel.sign_in().await;
    panel.wait_state(&app, "deploy_failed").await;
    assert_eq!(panel.post(&restart, json!({})).await, StatusCode::ACCEPTED);
    let newer = panel.wait_deploy(&app, 2, "running").await;
    let replaced = one_container(&app).await;
    assert_ne!(replaced, before);
    end(&mut panel);
    copy("older.db", "plainship.db");
    std::fs::remove_file(panel.data.join("plainship.db-shm")).unwrap();
    let panel = Panel::start_with(panel.data.clone(), None);
    panel.sign_in().await;
    panel.wait_deploy(&app, newer, "running").await;
    assert_ne!(one_container(&app).await, replaced);

    let (status, _) = panel
        .send(Method::DELETE, &format!("/api/apps/{app}"), json!({}))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    std::fs::remove_dir_all(&panel.data).unwrap();
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn an_app_that_keeps_crashing_ends_before_another_uses_its_data() {
    let panel = Panel::start("crashing");
    let app = format!("e2e-crash-{}", std::process::id());
    let path = format!("/api/apps/{app}");
    panel.set_up().await;
    let new_app = json!({ "name": app, "image": IMAGE, "memory_mb": 128 });
    assert_eq!(panel.post("/api/apps", new_app).await, StatusCode::CREATED);
    let first = panel.wait_deploy(&app, 0, "running").await;
    let folders = json!(["/etc/nginx/conf.d"]);
    let (status, _) = panel
        .send(Method::PUT, &format!("{path}/folders"), folders)
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let second = panel.wait_deploy(&app, first, "running").await;

    let container = one_container(&app).await.remove(0);
    let damage = "echo broken > /etc/nginx/conf.d/broken.conf; kill 1";
    docker(&["exec", &container, "sh", "-c", damage]);
    let state = || docker(&["inspect", "--format", "{{.State.Status}}", &container]);
    let deadline = Instant::now() + Duration::from_secs(30);
    while state() != "restarting" {
        assert!(Instant::now() < deadline, "it is {}", state());
        sleep(Duration::from_millis(50)).await;
    }
    let settings = json!({ "memory_mb": 160 });
    let (status, _) = panel
        .send(Method::PUT, &format!("{path}/settings"), settings)
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let failed = panel.wait_deploy(&app, second, "deploy_failed").await;
    let log = github::deploy_log(&panel, &app, failed).await;
    assert!(log.contains("Stopping the current version"), "{log}");
    assert_eq!(containers(&app), [container]);

    let (status, _) = panel.send(Method::DELETE, &path, json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    std::fs::remove_dir_all(&panel.data).unwrap();
}
