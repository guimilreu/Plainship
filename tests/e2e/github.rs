//! Apps that are built from code. A small imitation of GitHub answers the
//! panel, because the real one needs an account.

use std::{
    process::Command,
    sync::{Arc, Mutex},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode as Status},
    routing::{get, patch, post},
};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;

use super::*;

const REPO: &str = "acme/shop";
const SECRET: &str = "a secret that signs webhooks";
const TOKEN: &str = "token-of-the-installation";

type Files = Vec<(&'static str, String)>;

#[derive(Clone, Default)]
struct GitHub(Arc<Mutex<Remote>>);

#[derive(Default)]
struct Remote {
    /// Every commit so far, from the first to the last.
    commits: Vec<Files>,
    /// How many times an app was registered. Each one has other installations.
    apps: i64,
    /// What the repository is called now, if that changed.
    name: Option<&'static str>,
    /// Where pushes go.
    webhook: String,
}

impl GitHub {
    async fn start(&self) -> String {
        let routes = Router::new()
            .route("/app-manifests/{code}/conversions", post(register))
            .route("/app/installations", get(installations))
            .route("/app/installations/{id}/access_tokens", post(access))
            .route("/app/hook/config", patch(set_webhook))
            .route("/installation/repositories", get(repositories))
            .route("/repos/acme/{name}", get(repository))
            .route("/repos/acme/{name}/installation", get(installation))
            .route("/repos/acme/{name}/commits/{branch}", get(head))
            .route("/repos/acme/{name}/tarball/{sha}", get(tarball))
            .with_state(self.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(axum::serve(listener, routes).into_future());
        format!("http://{address}")
    }

    fn installation(&self) -> i64 {
        4 + self.0.lock().unwrap().apps
    }

    fn commit(&self, files: Files) {
        self.0.lock().unwrap().commits.push(files);
    }

    /// Commits, and tells the panel like GitHub does.
    async fn push(&self, panel: &Panel, files: Files) {
        self.commit(files);
        let name = self.0.lock().unwrap().name.unwrap_or("Acme/Shop");
        let body = json!({ "ref": "refs/heads/main", "repository": { "full_name": name } });
        let body = body.to_string();
        let mut mac = Hmac::<Sha256>::new_from_slice(SECRET.as_bytes()).unwrap();
        mac.update(body.as_bytes());
        let signature: String = mac
            .finalize()
            .into_bytes()
            .iter()
            .fold("sha256=".to_owned(), |text, byte| {
                format!("{text}{byte:02x}")
            });
        assert_eq!(
            webhook(panel, &signature, body).await,
            StatusCode::NO_CONTENT
        );
    }
}

/// Without cookies, as GitHub has none.
async fn webhook(panel: &Panel, signature: &str, body: String) -> StatusCode {
    let request = Client::new().post(format!("{}/api/github/webhook", panel.url));
    let request = request
        .header("x-github-event", "push")
        .header("x-hub-signature-256", signature);
    request.body(body).send().await.unwrap().status()
}

async fn register(
    State(github): State<GitHub>,
    Path(code): Path<String>,
) -> Result<Json<Value>, Status> {
    if code != "right-code" {
        return Err(Status::NOT_FOUND);
    }
    github.0.lock().unwrap().apps += 1;
    let key = Command::new("openssl").args(["genrsa", "2048"]).output();
    Ok(Json(json!({
        "id": 7,
        "slug": "plainship-test",
        "html_url": "https://github.com/apps/plainship-test",
        "pem": String::from_utf8(key.unwrap().stdout).unwrap(),
        "webhook_secret": SECRET,
    })))
}

async fn installations(
    State(github): State<GitHub>,
    headers: HeaderMap,
) -> Result<Json<Value>, Status> {
    signed_by_app(&headers)?;
    Ok(Json(json!([{ "id": github.installation() }])))
}

async fn installation(
    State(github): State<GitHub>,
    headers: HeaderMap,
) -> Result<Json<Value>, Status> {
    signed_by_app(&headers)?;
    Ok(Json(json!({ "id": github.installation() })))
}

async fn access(
    State(github): State<GitHub>,
    Path(id): Path<i64>,
    headers: HeaderMap,
) -> Result<Json<Value>, Status> {
    signed_by_app(&headers)?;
    if id != github.installation() {
        return Err(Status::NOT_FOUND);
    }
    Ok(Json(json!({ "token": TOKEN })))
}

async fn set_webhook(
    State(github): State<GitHub>,
    headers: HeaderMap,
    Json(config): Json<Value>,
) -> Result<Json<Value>, Status> {
    signed_by_app(&headers)?;
    github.0.lock().unwrap().webhook = config["url"].as_str().unwrap().to_owned();
    Ok(Json(config))
}

fn signed_by_app(headers: &HeaderMap) -> Result<(), Status> {
    let token = headers["authorization"].to_str().unwrap();
    let parts = token.strip_prefix("Bearer ").map(|t| t.split('.').count());
    (parts == Some(3)).then_some(()).ok_or(Status::UNAUTHORIZED)
}

fn allowed(headers: &HeaderMap) -> Result<(), Status> {
    let token = headers.get("authorization").map(|token| token.as_bytes());
    // The real one also says "not found" about what you cannot see.
    let right = token == Some(format!("Bearer {TOKEN}").as_bytes());
    right.then_some(()).ok_or(Status::NOT_FOUND)
}

fn details() -> Value {
    json!({
        "full_name": REPO,
        "private": true,
        "default_branch": "main",
        "pushed_at": "2026-12-24T12:00:00Z",
    })
}

async fn repositories(headers: HeaderMap) -> Result<Json<Value>, Status> {
    allowed(&headers)?;
    Ok(Json(json!({ "repositories": [details()] })))
}

/// Old names work too.
async fn repository(
    State(github): State<GitHub>,
    headers: HeaderMap,
) -> Result<Json<Value>, Status> {
    allowed(&headers)?;
    let mut details = details();
    if let Some(name) = github.0.lock().unwrap().name {
        details["full_name"] = name.into();
    }
    Ok(Json(details))
}

async fn head(
    State(github): State<GitHub>,
    Path((_, branch)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Json<Value>, Status> {
    allowed(&headers)?;
    if branch != "heads/main" {
        return Err(Status::UNPROCESSABLE_ENTITY);
    }
    let number = github.0.lock().unwrap().commits.len();
    Ok(Json(json!({
        "sha": format!("{number:040x}"),
        "commit": { "message": format!("Change number {number}\n\nWith details.") },
    })))
}

async fn tarball(
    State(github): State<GitHub>,
    Path((_, sha)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Bytes, Status> {
    allowed(&headers)?;
    let number = usize::from_str_radix(&sha, 16).unwrap();
    let files = github.0.lock().unwrap().commits[number - 1].clone();
    let mut archive = tar::Builder::new(Vec::new());
    for (name, content) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len() as u64);
        header.set_mode(0o644);
        let path = format!("acme-shop-{sha}/{name}");
        if let Some(target) = content.strip_prefix("link to ") {
            header.set_size(0);
            header.set_entry_type(tar::EntryType::Symlink);
            archive.append_link(&mut header, path, target).unwrap();
            continue;
        }
        archive
            .append_data(&mut header, path, content.as_bytes())
            .unwrap();
    }
    Ok(archive.into_inner().unwrap().into())
}

fn site(text: &str, extra: &str) -> Files {
    let dockerfile = format!(
        "FROM {IMAGE}\nARG GREETING\n{extra}\n\
         RUN echo \"built with $GREETING\"\n\
         RUN echo '{text}' > /usr/share/nginx/html/index.html\n"
    );
    vec![("Dockerfile", dockerfile)]
}

/// What the only container of the app answers.
async fn answer(app: &str, port: u16) -> String {
    let container = one_container(app).await.remove(0);
    let url = format!("http://127.0.0.1:{port}/");
    docker(&["exec", &container, "wget", "-qO-", &url])
}

pub async fn deploy_log(panel: &Panel, app: &str, id: i64) -> String {
    let url = format!("{}/api/apps/{app}/deploys/{id}/log", panel.url);
    // It ends by itself, because the deploy did.
    panel
        .http
        .get(url)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap()
}

async fn deploys(panel: &Panel, app: &str) -> Vec<Value> {
    let path = format!("/api/apps/{app}");
    let (_, details) = panel.send(Method::GET, &path, json!({})).await;
    details["deploys"].as_array().unwrap().clone()
}

/// Deletes the app and everything else this test created.
async fn clean_up(panel: &Panel, app: &str) {
    let container = one_container(app).await.remove(0);
    let format = "{{index .Config.Labels \"plainship.instance\"}}";
    let instance = docker(&["inspect", "--format", format, &container]);
    let path = format!("/api/apps/{app}");
    let (status, _) = panel.send(Method::DELETE, &path, json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let images = docker(&["images", "-q", &format!("plainship-{instance}/{app}")]);
    assert_eq!(images, "", "the images of the app must go with it");
    docker(&["rm", "-fv", &format!("plainship-builder-{instance}")]);
    docker(&["volume", "rm", &format!("plainship-builder-{instance}")]);
    std::fs::remove_dir_all(&panel.data).unwrap();
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_push_becomes_a_version_and_an_old_one_can_come_back() {
    let github = GitHub::default();
    let mut panel = Panel::start_with_github("github", &github.start().await);
    let app = format!("e2e-push-{}", std::process::id());
    let path = format!("/api/apps/{app}");
    panel.set_up().await;

    // Connecting.
    let manifest = || panel.send(Method::POST, "/api/github/manifest", json!({}));
    assert_eq!(manifest().await.0, StatusCode::CONFLICT, "needs a domain");
    let domain = json!({ "domain": format!("{app}.localhost") });
    let (status, _) = panel.send(Method::PUT, "/api/panel/domain", domain).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    manifest().await;
    let answer_from_github = |state: &str| json!({ "code": "right-code", "state": state });
    let refused = panel.post("/api/github/connect", answer_from_github("guess"));
    assert_eq!(refused.await, StatusCode::UNPROCESSABLE_ENTITY);
    let (_, asked) = manifest().await;
    let state = asked["state"].as_str().unwrap();
    let connected = panel.post("/api/github/connect", answer_from_github(state));
    assert_eq!(connected.await, StatusCode::OK);
    let (_, found) = panel
        .send(Method::GET, "/api/github/repositories", json!({}))
        .await;
    assert_eq!(found[0]["name"], REPO);

    // The first version. Docker waits for its image longer than for any other
    // answer.
    github.commit(site("one", "RUN sleep 125"));
    let source = |branch: &str| {
        json!({
            "name": app, "memory_mb": 128, "repo": format!("https://github.com/{REPO}"),
            "branch": branch, "installation_id": found[0]["installation_id"],
        })
    };
    let missing = panel.post("/api/apps", source("missing")).await;
    assert_eq!(missing, StatusCode::NOT_FOUND);
    let created = panel.post("/api/apps", source("")).await;
    assert_eq!(created, StatusCode::CREATED);
    let first = panel.wait_deploy(&app, 0, "running").await;
    assert_eq!(answer(&app, 80).await, "one");
    let env = json!([{ "key": "GREETING", "value": "a-private-greeting" }]);
    let (status, _) = panel.send(Method::PUT, &format!("{path}/env"), env).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let repeated = panel.wait_deploy(&app, first, "running").await;

    // Only GitHub can say that there is a new one.
    let forged = webhook(&panel, "sha256=00", "{}".into()).await;
    assert_eq!(forged, StatusCode::UNAUTHORIZED);
    // This one also pretends to be what builds the code of every app, and what
    // receives the visitors.
    let labels = "LABEL plainship.builder=1 plainship.proxy=1 plainship.task=1";
    github.push(&panel, site("two", labels)).await;
    let second = panel.wait_deploy(&app, repeated, "running").await;
    assert_eq!(answer(&app, 80).await, "two");
    let log = deploy_log(&panel, &app, second).await;
    assert!(log.contains("Change number 2"), "{log}");
    assert!(log.contains("built with [hidden]"), "{log}");
    assert!(!log.contains("a-private-greeting"), "{log}");
    assert!(log.contains("event: end\ndata: end"), "{log}");

    // A version that does not build changes nothing.
    github
        .push(&panel, site("three", "RUN echo oh no && exit 3"))
        .await;
    let failed = panel.wait_deploy(&app, second, "deploy_failed").await;
    assert_eq!(answer(&app, 80).await, "two");
    let log = deploy_log(&panel, &app, failed).await;
    assert!(log.contains("oh no"), "{log}");

    // A push replaces the build of the one before it.
    github.push(&panel, site("four", "RUN sleep 300")).await;
    panel
        .wait("the build to start", |overview| {
            find(overview, &app).is_some_and(|app| app["step"] == "building")
        })
        .await;
    github.push(&panel, site("five", "")).await;
    let fifth = panel.wait_deploy(&app, failed + 1, "running").await;
    assert_eq!(answer(&app, 80).await, "five");

    // So does a person who changes their mind.
    github.push(&panel, site("six", "RUN sleep 301")).await;
    panel
        .wait("the build to start", |overview| {
            find(overview, &app).is_some_and(|app| app["step"] == "building")
        })
        .await;
    let cancel = panel.post(&format!("{path}/cancel"), json!({})).await;
    assert_eq!(cancel, StatusCode::ACCEPTED);
    let canceled = panel.wait_deploy(&app, fifth, "running").await;
    assert_eq!(answer(&app, 80).await, "five");

    // Back to the first version, without building it again.
    let back = json!({ "deploy_id": first });
    let status = panel.post(&format!("{path}/rollback"), back).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let last = panel.wait_deploy(&app, canceled, "running").await;
    assert_eq!(answer(&app, 80).await, "one");
    let log = deploy_log(&panel, &app, last).await;
    assert!(!log.contains("Building"), "{log}");
    let history: Vec<_> = deploys(&panel, &app)
        .await
        .iter()
        .map(|d| {
            format!(
                "{} {}",
                d["kind"].as_str().unwrap(),
                d["status"].as_str().unwrap()
            )
        })
        .collect();
    let expected = [
        "rollback succeeded",
        "deploy canceled",
        "deploy succeeded",
        "deploy canceled",
        "deploy failed",
        "deploy succeeded",
        "restart succeeded",
        "deploy succeeded",
    ];
    assert_eq!(history, expected);

    // Connecting again gives access with other numbers, and the repository has
    // another name now. The same code twice makes one image with two names.
    let (_, asked) = manifest().await;
    let state = asked["state"].as_str().unwrap();
    let connected = panel.post("/api/github/connect", answer_from_github(state));
    assert_eq!(connected.await, StatusCode::OK);
    let again = format!("{path}/deploy");
    let status = panel.post(&again, json!({})).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let last = panel.wait_deploy(&app, last, "running").await;
    github.0.lock().unwrap().name = Some("acme/store");
    github.push(&panel, site("seven", "")).await;
    let last = panel.wait_deploy(&app, last, "running").await;
    assert_eq!(answer(&app, 80).await, "seven");
    let status = panel.post(&again, json!({})).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    panel.wait_deploy(&app, last, "running").await;

    let domain = format!("other-{app}.localhost");
    let new = json!({ "domain": domain });
    let (status, _) = panel.send(Method::PUT, "/api/panel/domain", new).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let webhook = format!("https://{domain}/api/github/webhook");
    assert_eq!(github.0.lock().unwrap().webhook, webhook);

    clean_up(&panel, &app).await;
    remove_proxy(&mut panel);
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn code_without_a_dockerfile_is_built_too() {
    let github = GitHub::default();
    let mut panel = Panel::start_with_github("railpack", &github.start().await);
    let app = format!("e2e-node-{}", std::process::id());
    panel.set_up().await;
    let (_, asked) = {
        let domain = json!({ "domain": format!("{app}.localhost") });
        panel.send(Method::PUT, "/api/panel/domain", domain).await;
        panel
            .send(Method::POST, "/api/github/manifest", json!({}))
            .await
    };
    let answer_from_github = json!({ "code": "right-code", "state": asked["state"] });
    panel.post("/api/github/connect", answer_from_github).await;

    // The build keeps the word, and the server only knows that one.
    let files = || -> Files {
        let build = "require('fs').writeFileSync('word', process.env.WORD || 'nothing')";
        let server = "const word = require('fs').readFileSync('word');\
                      require('http').createServer((_, response) => response.end(word))\
                      .listen(process.env.PORT)";
        let scripts = json!({ "build": "node build.js", "start": "node index.js" });
        vec![
            (
                "web/package.json",
                json!({ "scripts": scripts }).to_string(),
            ),
            ("web/build.js", build.into()),
            ("web/index.js", server.into()),
            ("away", "link to /etc".into()),
        ]
    };
    github.commit(files());
    let source = json!({
        "name": app, "memory_mb": 256, "repo": REPO, "installation_id": 5, "root_dir": "web",
    });
    assert_eq!(panel.post("/api/apps", source).await, StatusCode::CREATED);
    let id = panel.wait_deploy(&app, 0, "running").await;
    let log = deploy_log(&panel, &app, id).await;
    assert!(log.contains("Railpack"), "{log}");

    // Through the proxy, because its image has no program to ask with.
    let domain = format!("node-{app}.localhost");
    let new = json!({ "domain": domain });
    let added = panel.post(&format!("/api/apps/{app}/domains"), new).await;
    assert_eq!(added, StatusCode::CREATED);
    let url = format!("https://{domain}:{}/", panel.https_port);
    let visitor = visitor(&panel, &domain);
    let answers = async |expected: &str| {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let last = match visitor.get(&url).send().await {
                Ok(response) => response.text().await.unwrap(),
                Err(err) => err.to_string(),
            };
            if last == expected {
                break;
            }
            assert!(Instant::now() < deadline, "{last} instead of {expected}");
            sleep(Duration::from_millis(300)).await;
        }
    };
    answers("nothing").await;

    // The code is the same, and what it is built with is not.
    let mut last = id;
    for word in ["a-first-word", "a-second-word"] {
        // The app listens where its own PORT says.
        let env = json!([{ "key": "PORT", "value": "4000" }, { "key": "WORD", "value": word }]);
        let path = format!("/api/apps/{app}/env");
        let (status, _) = panel.send(Method::PUT, &path, env).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        last = panel.wait_deploy(&app, last, "running").await;
        github.push(&panel, files()).await;
        last = panel.wait_deploy(&app, last, "running").await;
        answers(word).await;
    }

    // Outside of the repository there is what belongs to the builder.
    let other = format!("{app}-away");
    let source = json!({
        "name": other, "memory_mb": 64, "repo": REPO, "installation_id": 5, "root_dir": "away",
    });
    assert_eq!(panel.post("/api/apps", source).await, StatusCode::CREATED);
    let id = panel.wait_deploy(&other, 0, "deploy_failed").await;
    let error = deploys(&panel, &other).await[0]["error"].to_string();
    assert!(error.contains("leaves the repository"), "{id}: {error}");
    let path = format!("/api/apps/{other}");
    let (status, _) = panel.send(Method::DELETE, &path, json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    clean_up(&panel, &app).await;
    remove_proxy(&mut panel);
}
