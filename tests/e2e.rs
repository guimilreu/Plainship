//! Runs the real binary against a real Docker. These tests are ignored by
//! default because they need one: `cargo test --test e2e -- --ignored`.

use std::{
    io::{BufRead, BufReader},
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

use futures_util::StreamExt;
use reqwest::{Client, Method, StatusCode};
use serde_json::{Value, json};
use tokio::time::sleep;

const IMAGE: &str = "nginx:1.29-alpine";

struct Panel {
    process: Child,
    data: PathBuf,
    url: String,
    token: Option<String>,
    http: Client,
}

impl Panel {
    /// Starts the panel on a free port with the data of the test called `name`.
    fn start(name: &str) -> Self {
        let data = std::env::temp_dir().join(format!("plainship-{name}-{}", std::process::id()));
        Self::start_with(data)
    }

    fn start_with(data: PathBuf) -> Self {
        let mut process = Command::new(env!("CARGO_BIN_EXE_plainship"))
            .args(["serve", "--addr", "127.0.0.1:0", "--data"])
            .arg(&data)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(process.stderr.take().unwrap()).lines();
        let greeting = lines.next().unwrap().unwrap();
        let address = greeting.split_whitespace().last().unwrap().to_owned();
        // Keeps the pipe empty, and shows the server's errors in the test.
        std::thread::spawn(move || lines.map_while(Result::ok).for_each(|l| eprintln!("{l}")));

        let (url, token) = match address.split_once("/#setup=") {
            Some((url, token)) => (url.to_owned(), Some(token.to_owned())),
            None => (address, None),
        };
        Self {
            process,
            data,
            url,
            token,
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

    /// Reads the live overview until `done` accepts it.
    async fn wait(&self, what: &str, done: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(90);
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

/// The old version may still be shutting down when the new one is running.
async fn one_container(app: &str) -> Vec<String> {
    let deadline = Instant::now() + Duration::from_secs(20);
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

    // Logs arrive without waiting for the app to write something new.
    let logs = panel
        .http
        .get(format!("{}/api/apps/{app}/logs", panel.url))
        .send()
        .await
        .unwrap();
    let chunk = logs.bytes_stream().next().await.unwrap().unwrap();
    assert!(String::from_utf8_lossy(&chunk).contains("\"text\""));

    // It crashes, says why, and recovers without help.
    docker(&["exec", &first[0], "kill", "1"]);
    let crashed = panel.wait_state(&app, "crashed").await;
    assert!(crashed["reason"].as_str().unwrap().contains("exited"));
    let recovered = panel.wait_state(&app, "running").await;
    assert!(recovered["last_crash"]["at"].is_i64());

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
    assert_eq!(start, StatusCode::NO_CONTENT);
    panel.wait_state(&app, "running").await;

    let (status, _) = panel.send(Method::DELETE, &path, json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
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

    let panel = Panel::start_with(panel.data.clone());
    assert!(panel.token.is_none(), "it must not offer setup again");
    let credentials = json!({ "email": "ana@example.com", "password": "a long enough password" });
    assert_eq!(
        panel.post("/api/sign-in", credentials).await,
        StatusCode::NO_CONTENT
    );
    let status = panel.wait_state(&app, "deploy_failed").await;
    assert!(
        status["reason"]
            .as_str()
            .unwrap()
            .contains("Plainship stopped")
    );
    assert_eq!(containers(&app), before);

    let (status, _) = panel
        .send(Method::DELETE, &format!("/api/apps/{app}"), json!({}))
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    std::fs::remove_dir_all(&panel.data).unwrap();
}
