//! A server is lost, gets old, and fills up.

use std::{collections::HashSet, fs, path::Path};

use axum::{Router, http::HeaderMap, routing::get};

use super::{
    data::{Storage, redis, volumes},
    *,
};

const FOLDER: &str = "/usr/share/nginx/html";
/// The panel starts itself again, and the test has to find it.
const ADDRESS: &str = "127.0.0.1:4790";

/// What someone gets wrong, and the answer.
type Mistake<'a> = (&'a dyn Fn(&mut Value), StatusCode, &'a str);

fn data_of(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("plainship-{name}-{}", std::process::id()))
}

/// What Docker has of an app disappears, as if the server had burned.
fn burn(app: &str) {
    for container in containers(app) {
        docker(&["rm", "-fv", &container]);
    }
    let filter = format!("name=-{app}-");
    for volume in docker(&["volume", "ls", "-q", "--filter", &filter]).lines() {
        docker(&["volume", "rm", volume]);
    }
}

async fn session(panel: &Panel) -> Option<Value> {
    let request = panel.http.get(format!("{}/api/session", panel.url));
    request.send().await.ok()?.json().await.ok()
}

async fn returns(panel: &Panel, done: impl Fn(&[Value]) -> bool) -> Vec<Value> {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        let rows = panel.get("/api/recovery").await;
        let rows = rows.as_array().unwrap();
        if done(rows) {
            return rows.clone();
        }
        assert!(Instant::now() < deadline, "{rows:#?}");
        sleep(Duration::from_millis(200)).await;
    }
}

fn is_moving(row: &Value) -> bool {
    row["status"] == "waiting" || row["status"] == "active"
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker"]
async fn a_lost_server_comes_back() {
    let storage = Storage::start().await;
    let mut old = Panel::start("lost");
    old.set_up().await;
    assert_eq!(old.get("/api/panel/backup").await["ready"], false);
    let on = json!({ "enabled": true });
    assert_eq!(
        old.put("/api/panel/backup", on.clone()).await,
        StatusCode::CONFLICT
    );
    let saved = old.put("/api/backups", storage.destination()).await;
    assert_eq!(saved, StatusCode::NO_CONTENT);

    let id = std::process::id();
    let [cache, site, bare, plain, off] =
        &["cache", "site", "bare", "plain", "off"].map(|name| format!("lost-{name}-{id}"));
    for name in [site, bare, plain, off] {
        let app = json!({ "name": name, "image": IMAGE, "memory_mb": 64 });
        assert_eq!(old.post("/api/apps", app).await, StatusCode::CREATED);
        old.wait_state(name, "running").await;
    }
    old.create_database(cache, "redis", "8").await;
    for name in [site, bare] {
        let before = old.wait_state(name, "running").await["deploy"]["id"].clone();
        let path = format!("/api/apps/{name}/folders");
        assert_eq!(old.put(&path, json!([FOLDER])).await, StatusCode::ACCEPTED);
        old.wait_deploy(name, before.as_i64().unwrap(), "running")
            .await;
    }
    let env = json!([{ "key": "SECRET", "value": "from the old server" }]);
    let path = format!("/api/apps/{plain}/env");
    assert!(old.put(&path, env.clone()).await.is_success());
    old.post(&format!("/api/apps/{off}/stop"), Value::Null)
        .await;
    old.wait_state(off, "stopped").await;

    let (status, made) = old.send(Method::PUT, "/api/panel/backup", on.clone()).await;
    assert_eq!(status, StatusCode::OK, "{made}");
    let code = made["code"].as_str().unwrap();
    // It may be making the first one by itself already.
    loop {
        match old.post("/api/panel/backup/run", Value::Null).await {
            StatusCode::NO_CONTENT => break,
            status => assert_eq!(status, StatusCode::CONFLICT),
        }
        sleep(Duration::from_millis(200)).await;
    }
    let status = old.get("/api/panel/backup").await;
    assert!(status["last"]["good_at"].is_i64(), "{status:#}");
    assert!(!status.to_string().contains(code));

    // The data is newer than the copy of the panel, as it is on most days.
    let url = &old.connection(cache).await;
    assert_eq!(redis(url, &["set", "greeting", "hello"]), "OK");
    let write = format!("echo cat > {FOLDER}/1.txt");
    docker(&["exec", &containers(site)[0], "sh", "-c", &write]);
    old.back_up(cache).await;
    old.back_up(site).await;

    old.process.kill().unwrap();
    old.process.wait().unwrap();
    for name in [cache, site, bare, plain, off] {
        burn(name);
    }

    let data = data_of("found");
    let mut new = Panel::start_at(data.clone(), ADDRESS, &[]);
    let token = new.token.clone().unwrap();
    let wanted = |change: &dyn Fn(&mut Value)| {
        let mut wanted = json!({
            "token": token, "destination": storage.destination(), "code": code,
        });
        change(&mut wanted);
        wanted
    };
    let other_code = "0123-4567-89AB-CDEF-GHJK-MNPQ-RSTV-WXYZ";
    let mistakes: [Mistake; 5] = [
        (
            &|w| w["token"] = json!("guess"),
            StatusCode::FORBIDDEN,
            "setup link",
        ),
        (
            &|w| w["code"] = json!("1234"),
            StatusCode::UNPROCESSABLE_ENTITY,
            "32 letters",
        ),
        (
            &|w| w["code"] = json!(other_code),
            StatusCode::NOT_FOUND,
            "opens none",
        ),
        (
            &|w| w["destination"]["folder"] = json!("elsewhere"),
            StatusCode::NOT_FOUND,
            "no backup of a panel",
        ),
        (
            &|w| w["destination"]["endpoint"] = json!("http://127.0.0.1:4799"),
            StatusCode::UNPROCESSABLE_ENTITY,
            "",
        ),
    ];
    for (change, expected, words) in mistakes {
        for path in ["/api/recovery/look", "/api/recovery/start"] {
            if words == "setup link" && path.ends_with("start") {
                // Five wrong ones in a minute are the limit.
                continue;
            }
            let (status, body) = new.send(Method::POST, path, wanted(change)).await;
            assert_eq!(status, expected, "{body}");
            let said = body["error"].as_str().unwrap();
            assert!(said.contains(words), "{said}");
            assert!(!said.contains(code));
        }
    }
    // None of that left anything.
    assert_eq!(session(&new).await.unwrap()["status"], "needs_setup");
    assert!(!data.join("recovery.next").exists() && !data.join("recovery").exists());

    let (status, found) = new
        .send(Method::POST, "/api/recovery/look", wanted(&|_| {}))
        .await;
    assert_eq!(status, StatusCode::OK, "{found}");
    assert_eq!(found["email"], "ana@example.com");
    let app = |name: &str| {
        let apps = found["apps"].as_array().unwrap();
        apps.iter().find(|app| app["name"] == name).unwrap().clone()
    };
    for (name, has_data, has_backup) in [
        (cache, true, true),
        (site, true, true),
        (bare, true, false),
        (plain, false, false),
        (off, false, false),
    ] {
        let app = app(name);
        assert_eq!(app["has_data"], has_data, "{app}");
        assert_eq!(app["backup_at"].is_i64(), has_backup, "{app}");
    }

    let start = new.post("/api/recovery/start", wanted(&|_| {})).await;
    assert_eq!(start, StatusCode::ACCEPTED);
    let deadline = Instant::now() + Duration::from_secs(60);
    while session(&new)
        .await
        .is_none_or(|session| session["status"] == "needs_setup")
    {
        assert!(Instant::now() < deadline, "the panel did not come back");
        sleep(Duration::from_millis(200)).await;
    }
    new.sign_in().await;

    // It stops in the middle of an app, and goes on after that.
    returns(&new, |rows| {
        rows.iter().any(|row| row["status"] == "active")
    })
    .await;
    new.process.kill().unwrap();
    new.process.wait().unwrap();
    drop(new);
    let new = Panel::start_at(data, ADDRESS, &[]);
    new.sign_in().await;
    let rows = returns(&new, |rows| !rows.iter().any(is_moving)).await;
    let status = |name: &str| rows.iter().find(|row| row["name"] == name);
    for name in [cache, site, plain] {
        let row = status(name).unwrap();
        assert_eq!(row["status"], "succeeded", "{row:#}");
        new.wait_state(name, "running").await;
    }
    assert!(status(off).is_none());
    new.wait_state(off, "stopped").await;

    let url = &new.connection(cache).await;
    assert_eq!(redis(url, &["get", "greeting"]), "hello");
    let read = |name: &str| docker(&["exec", &containers(name)[0], "ls", FOLDER]);
    assert!(read(site).contains("1.txt"));
    assert_eq!(new.get(&format!("/api/apps/{plain}/env")).await, env);
    let details = new.get(&format!("/api/apps/{cache}/backups")).await;
    assert_eq!(details["replaced"], json!([]), "nothing was replaced");

    // One without a backup is not started as if nothing had happened.
    let row = status(bare).unwrap();
    assert_eq!(row["status"], "failed");
    assert!(row["error"].as_str().unwrap().contains("no good backup"));
    assert_eq!(volumes(bare), 0);
    let path = format!("/api/recovery/apps/{bare}");
    let again = json!({ "empty": true });
    assert_eq!(new.post(&path, again.clone()).await, StatusCode::ACCEPTED);
    let rows = returns(&new, |rows| !rows.iter().any(is_moving)).await;
    assert!(
        rows.iter().all(|row| row["status"] == "succeeded"),
        "{rows:#?}"
    );
    assert!(read(bare).contains("index.html"));
    assert_eq!(new.post(&path, again).await, StatusCode::CONFLICT);

    // Doing it twice changes nothing.
    let start = new.post("/api/recovery/start", wanted(&|_| {})).await;
    assert_eq!(start, StatusCode::CONFLICT);
    let (gone, _) = new.send(Method::DELETE, "/api/recovery", Value::Null).await;
    assert_eq!(gone, StatusCode::NO_CONTENT);
    assert_eq!(new.get("/api/recovery").await, json!([]));

    // The new server goes on with the same code.
    let run = new.post("/api/panel/backup/run", Value::Null).await;
    assert_eq!(run, StatusCode::NO_CONTENT);

    for name in [cache, site, bare, plain, off] {
        new.delete(name).await;
        assert_eq!(volumes(name), 0);
    }
}

fn images() -> HashSet<String> {
    let format = "{{.Repository}}:{{.Tag}}";
    docker(&["images", "--format", format])
        .lines()
        .map(str::to_owned)
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker"]
async fn a_full_disk_gets_room_without_losing_anything() {
    let tags = ["1.27", "1.28", "1.29"].map(|version| format!("nginx:{version}-alpine-slim"));
    // Images that were here before belong to someone else, and stay.
    assert!(images().is_disjoint(&tags.iter().cloned().collect()));

    let panel = Panel::start("disk");
    panel.set_up().await;
    let name = &format!("disk-{}", std::process::id());
    let theirs = &format!("plainship-e2e-{name}-theirs");
    docker(&["volume", "create", theirs]);

    let app = json!({ "name": name, "image": tags[0], "memory_mb": 64 });
    assert_eq!(panel.post("/api/apps", app).await, StatusCode::CREATED);
    let mut deploy = panel.wait_state(name, "running").await["deploy"]["id"]
        .as_i64()
        .unwrap();
    let path = format!("/api/apps/{name}/folders");
    assert!(panel.put(&path, json!([FOLDER])).await.is_success());
    deploy = panel.wait_deploy(name, deploy, "running").await;
    for tag in &tags[1..] {
        let path = format!("/api/apps/{name}/deploy");
        let change = json!({ "image": tag });
        assert_eq!(panel.post(&path, change).await, StatusCode::ACCEPTED);
        deploy = panel.wait_deploy(name, deploy, "running").await;
    }
    one_container(name).await;

    let disk = panel.get("/api/disk").await;
    let parts = disk["parts"].as_object().unwrap();
    let sum: i64 = parts.values().map(|part| part.as_i64().unwrap()).sum();
    let used = disk["total"].as_i64().unwrap() - disk["free"].as_i64().unwrap();
    assert!(sum >= used, "every byte has a name: {disk:#}");
    assert!(parts["apps"].as_i64() > Some(0) && parts["old_versions"].as_i64() > Some(0));
    assert_eq!(disk["spare"]["versions"], 1, "{disk:#}");

    let (status, cleaned) = panel
        .send(Method::POST, "/api/disk/clean", Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{cleaned}");
    assert!(cleaned["freed"].as_i64() > Some(0), "{cleaned:#}");
    assert_eq!(cleaned["skipped"], json!([]));
    assert_eq!(cleaned["report"]["spare"]["versions"], 0, "{cleaned:#}");
    let left = images();
    assert!(!left.contains(&tags[0]));
    assert!(left.contains(&tags[1]) && left.contains(&tags[2]));
    assert_eq!(volumes(name), 2, "its folder, and the one of someone else");
    panel.wait_state(name, "running").await;

    panel.delete(name).await;
    docker(&["volume", "rm", theirs]);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Docker"]
async fn a_new_version_is_only_asked_for() {
    // The real one only knows that someone asks.
    let releases = |headers: HeaderMap| async move {
        assert_eq!(headers["user-agent"], "plainship");
        axum::Json(json!([
            { "tag_name": "v99.0.0", "body": "- Faster", "published_at": "2027-01-01T00:00:00Z" },
            { "tag_name": "v98.0.0-beta.1", "prerelease": true },
            { "tag_name": "v0.1.0", "body": "" },
        ]))
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(
        async move { axum::serve(listener, Router::new().route("/", get(releases))).await },
    );

    let run = data_of("run");
    let (requests, reports) = (run.join("plainship"), run.join("plainship-upgrade"));
    fs::create_dir_all(&requests).unwrap();
    fs::create_dir_all(&reports).unwrap();
    let envs = [
        ("PLAINSHIP_RELEASES_API", api.as_str()),
        ("PLAINSHIP_REQUESTS", requests.to_str().unwrap()),
    ];
    let panel = Panel::start_at(data_of("upgrade"), "127.0.0.1:0", &envs);
    panel.set_up().await;
    let status = loop {
        let status = panel.get("/api/upgrade").await;
        if status["releases"] != json!([]) {
            break status;
        }
        sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(status["managed"], true);
    assert_eq!(status["releases"].as_array().unwrap().len(), 1);
    assert_eq!(status["releases"][0]["version"], "99.0.0");

    let ask = |wish: Value| panel.post("/api/upgrade", wish);
    for (wish, expected) in [
        (json!({ "version": "98.0.0" }), StatusCode::NOT_FOUND),
        (
            json!({ "version": "99.0.0\nrevert" }),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        (json!({ "revert": true }), StatusCode::NOT_FOUND),
    ] {
        assert_eq!(ask(wish).await, expected);
        assert!(!requests.join("request").exists());
    }
    let wish = json!({ "version": "99.0.0" });
    assert_eq!(ask(wish.clone()).await, StatusCode::ACCEPTED);
    let request = requests.join("request");
    assert_eq!(fs::read_to_string(&request).unwrap(), "upgrade 99.0.0\n");
    assert_eq!(ask(wish).await, StatusCode::CONFLICT);
    let report = panel.get("/api/upgrade").await["report"].clone();
    assert_eq!(report["state"], "active");

    // What the other side answers.
    fs::remove_file(&request).unwrap();
    let failed = json!({
        "state": "failed", "reverts": false, "version": "1.1.0",
        "error": "It did not start.", "at": 5,
    });
    write(&reports, &failed);
    assert_eq!(panel.get("/api/upgrade").await["report"], failed);

    let off = panel.put("/api/upgrade", json!({ "check": false })).await;
    assert_eq!(off, StatusCode::NO_CONTENT);
    assert_eq!(panel.get("/api/upgrade").await["check"], false);
    fs::remove_dir_all(run).unwrap();
}

fn write(reports: &Path, report: &Value) {
    fs::write(reports.join("report"), report.to_string()).unwrap();
}
