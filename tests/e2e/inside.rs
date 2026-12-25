//! Programs, files, and tasks inside the containers of apps.

use std::process::Output;

use super::*;

/// It does nothing, and has nothing else in it.
const NO_SHELL: &str = "registry.k8s.io/pause:3.10";

/// What someone sees in a terminal.
struct Screen {
    stream: std::pin::Pin<Box<dyn futures_util::Stream<Item = reqwest::Result<Bytes>> + Send>>,
    buffer: String,
    shown: String,
    /// Where the browser is, which it says when it comes back.
    position: String,
}

type Bytes = axum::body::Bytes;

impl Screen {
    async fn open(client: &Client, url: &str, after: &str) -> Self {
        let request = client.get(format!("{url}/output"));
        let response = request.header("last-event-id", after).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        Self {
            stream: Box::pin(response.bytes_stream()),
            buffer: String::new(),
            shown: String::new(),
            position: String::new(),
        }
    }

    /// Reads until `wanted` is there, or the reason of the end when it ends.
    async fn wait(&mut self, wanted: &str) -> Option<String> {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if self.shown.contains(wanted) {
                return None;
            }
            while let Some((event, rest)) = self.buffer.split_once("\n\n") {
                let event = event.to_owned();
                self.buffer = rest.to_owned();
                for line in event.lines() {
                    if let Some(id) = line.strip_prefix("id: ") {
                        self.position = id.to_owned();
                    }
                    let Some(data) = line.strip_prefix("data: ") else {
                        continue;
                    };
                    let data: Value = serde_json::from_str(data).unwrap();
                    if let Some(reason) = data["ended"]["reason"].as_str() {
                        return Some(reason.to_owned());
                    }
                    self.shown += data["text"]["text"].as_str().unwrap();
                }
            }
            let next = tokio::time::timeout_at(deadline.into(), self.stream.next()).await;
            let Ok(Some(Ok(chunk))) = next else {
                panic!("“{wanted}” is not in {:?}", self.shown);
            };
            self.buffer += &String::from_utf8_lossy(&chunk);
        }
    }
}

async fn typed(client: &Client, url: &str, number: u64, text: &str) -> StatusCode {
    let input = json!({ "number": number, "text": text });
    let request = client.post(format!("{url}/input")).json(&input);
    request.send().await.unwrap().status()
}

async fn create(panel: &Panel, app: &str, image: &str) -> String {
    let new = json!({ "name": app, "image": image, "memory_mb": 128 });
    assert_eq!(panel.post("/api/apps", new).await, StatusCode::CREATED);
    panel.wait_state(app, "running").await;
    format!("/api/apps/{app}")
}

async fn remove(panel: &Panel, path: &str) {
    let (status, body) = panel.send(Method::DELETE, path, json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
}

async fn wait_until(what: &str, done: impl AsyncFn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(90);
    while !done().await {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        sleep(Duration::from_millis(200)).await;
    }
}

/// Whether something with this in its command runs in a container.
fn runs(container: &str, command: &str) -> bool {
    docker(&["top", container, "-eo", "pid,args"]).contains(command)
}

async fn run(panel: &Panel, path: &str, command: &str) -> (StatusCode, Value) {
    let body = json!({ "command": command });
    panel
        .send(Method::POST, &format!("{path}/commands"), body)
        .await
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_terminal_works_and_nothing_of_it_stays() {
    let panel = Panel::start("terminal");
    let app = format!("e2e-term-{}", std::process::id());
    panel.set_up().await;
    let path = create(&panel, &app, IMAGE).await;
    let container = one_container(&app).await.remove(0);
    let terminals = format!("{path}/terminals");
    let size = json!({ "columns": 90, "rows": 25 });
    let open = async |client: &Client| {
        let request = client.post(format!("{}{terminals}", panel.url)).json(&size);
        let opened = request.send().await.unwrap();
        assert_eq!(opened.status(), StatusCode::CREATED);
        let id = opened.json::<Value>().await.unwrap()["id"].clone();
        format!("{}{terminals}/{}", panel.url, id.as_str().unwrap())
    };

    let wrong = json!({ "columns": 0, "rows": 25 });
    let status = panel.post(&terminals, wrong).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let url = open(&panel.http).await;
    let mut screen = Screen::open(&panel.http, &url, "0").await;
    let me = &panel.http;
    assert_eq!(typed(me, &url, 0, "stty si").await, StatusCode::NO_CONTENT);
    // It arrived before, and this one is ahead of its turn.
    assert_eq!(typed(me, &url, 0, "stty si").await, StatusCode::NO_CONTENT);
    assert_eq!(typed(me, &url, 2, "x").await, StatusCode::CONFLICT);
    assert_eq!(typed(me, &url, 1, "ze\r").await, StatusCode::NO_CONTENT);
    screen.wait("25 90").await;
    let larger = json!({ "columns": 120, "rows": 40 });
    let resized = me.put(format!("{url}/size")).json(&larger).send();
    assert_eq!(resized.await.unwrap().status(), StatusCode::NO_CONTENT);
    typed(me, &url, 2, "stty size; echo ol\u{e1} | tr l L\r").await;
    screen.wait("40 120").await;
    screen.wait("oL\u{e1}").await;

    // A lost connection loses nothing.
    let position = screen.position.clone();
    drop(screen);
    typed(me, &url, 3, "echo while-away | tr a-z A-Z\r").await;
    let mut screen = Screen::open(me, &url, &position).await;
    screen.wait("WHILE-AWAY").await;
    assert!(!screen.shown.contains("40 120"));

    // Someone else, even with the same account, cannot touch it.
    let other = Client::builder().cookie_store(true).build().unwrap();
    let credentials = json!({ "email": "ana@example.com", "password": "a long enough password" });
    let sign_in = other.post(format!("{}/api/sign-in", panel.url));
    sign_in.json(&credentials).send().await.unwrap();
    assert_eq!(typed(&other, &url, 4, "x").await, StatusCode::NOT_FOUND);
    let output = other.get(format!("{url}/output")).send().await.unwrap();
    assert_eq!(output.status(), StatusCode::NOT_FOUND);
    let nobody = Client::new();
    assert_eq!(typed(&nobody, &url, 4, "x").await, StatusCode::UNAUTHORIZED);

    // A program that ignores the end of its terminal ends too.
    let stubborn = "(trap '' HUP TERM; sleep 4001) & nohup sleep 4002 >/dev/null 2>&1 &\r";
    typed(me, &url, 4, stubborn).await;
    typed(me, &url, 5, "sleep 4003\r").await;
    wait_until("the programs", async || {
        ["4001", "4002", "4003"].iter().all(|n| runs(&container, n))
    })
    .await;
    let closed = me.delete(&url).send().await.unwrap();
    assert_eq!(closed.status(), StatusCode::NO_CONTENT);
    let reason = screen.wait("never").await;
    assert_eq!(reason.as_deref(), Some("It was closed."));
    wait_until("the end", async || !runs(&container, "sleep 400")).await;

    // Flooding neither fills the memory nor stops the keyboard.
    let url = open(me).await;
    let mut screen = Screen::open(me, &url, "0").await;
    typed(me, &url, 0, "yes a-long-line-of-nothing\r").await;
    screen.wait("a-long-line-of-nothing\r\na-long").await;
    sleep(Duration::from_secs(1)).await;
    typed(me, &url, 1, "\u{3}").await;
    typed(me, &url, 2, "echo after-it | tr a-z A-Z\r").await;
    screen.wait("AFTER-IT").await;
    typed(me, &url, 3, "exit\r").await;
    let reason = screen.wait("never").await;
    assert_eq!(reason.as_deref(), Some("The shell ended."));

    // Signing out ends the terminals of that session, and only those.
    let theirs = open(&other).await;
    typed(&other, &theirs, 0, "sleep 4004\r").await;
    let mine = open(me).await;
    typed(me, &mine, 0, "sleep 4005\r").await;
    wait_until("both", async || {
        runs(&container, "4004") && runs(&container, "4005")
    })
    .await;
    let out = other.post(format!("{}/api/sign-out", panel.url));
    out.send().await.unwrap();
    wait_until("the end", async || !runs(&container, "4004")).await;
    assert!(runs(&container, "4005"));

    // Nor does anything stay when the panel dies.
    let mut panel = panel;
    panel.process.kill().unwrap();
    panel.process.wait().unwrap();
    assert!(runs(&container, "4005"));
    let panel = Panel::start_with(panel.data.clone(), None);
    panel.sign_in().await;
    wait_until("the end", async || !runs(&container, "4005")).await;

    remove(&panel, &path).await;
    std::fs::remove_dir_all(&panel.data).unwrap();
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_command_gives_its_output_and_its_code() {
    let panel = Panel::start("commands");
    let app = format!("e2e-cmd-{}", std::process::id());
    panel.set_up().await;
    let path = create(&panel, &app, IMAGE).await;
    let container = one_container(&app).await.remove(0);

    let (status, answer) = run(
        &panel,
        &path,
        "echo one; echo \"$NGINX_VERSION\" >&2; exit 3",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer["exit_code"], 3);
    assert!(answer["output"].as_str().unwrap().contains("one\n"));
    assert!(answer["output"].as_str().unwrap().contains("1.29"));
    assert_eq!(answer["truncated"], false);
    let (_, answer) = run(&panel, &path, "no-such-program").await;
    assert_eq!(answer["exit_code"], 127);
    let (_, answer) = run(&panel, &path, "echo first; seq 1 100000; echo last").await;
    let output = answer["output"].as_str().unwrap();
    assert!(output.starts_with("first\n") && output.ends_with("last\n"));
    assert!(output.len() < 66 * 1024);
    assert_eq!(answer["truncated"], true);
    // What it leaves behind while it holds the output does not hold the answer.
    for command in [
        "sleep 4010 & echo done",
        "nohup sleep 4010 >/dev/null 2>&1 & echo done",
    ] {
        let (_, answer) = run(&panel, &path, command).await;
        assert_eq!(answer["exit_code"], 0);
        assert!(!runs(&container, "sleep 4010"));
    }
    let (status, _) = run(&panel, &path, " ").await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    panel.post(&format!("{path}/stop"), json!({})).await;
    let (status, body) = run(&panel, &path, "true").await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body["error"].as_str().unwrap().contains("Start it first"));
    remove(&panel, &path).await;

    let app = format!("e2e-bare-{}", std::process::id());
    let path = create(&panel, &app, NO_SHELL).await;
    let size = json!({ "columns": 90, "rows": 25 });
    let terminal = panel
        .send(Method::POST, &format!("{path}/terminals"), size)
        .await;
    for (status, body) in [run(&panel, &path, "true").await, terminal] {
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert!(body["error"].as_str().unwrap().contains("has no shell"));
    }
    remove(&panel, &path).await;
    std::fs::remove_dir_all(&panel.data).unwrap();
}

fn unpacked(archive: &[u8], args: &[&str]) -> Output {
    let file = std::env::temp_dir().join(format!("plainship-files-{}.tgz", std::process::id()));
    std::fs::write(&file, archive).unwrap();
    let output = Command::new("tar")
        .arg("-xzOf")
        .arg(&file)
        .args(args)
        .output();
    std::fs::remove_file(&file).unwrap();
    output.unwrap()
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn files_are_read_and_links_lead_nowhere() {
    let panel = Panel::start("inside-files");
    let app = format!("e2e-files-{}", std::process::id());
    panel.set_up().await;
    let path = create(&panel, &app, IMAGE).await;
    let empty = panel.get(&format!("{path}/files")).await;
    assert_eq!(empty["entries"], json!([]));
    let folders = json!(["/data", "/data/inner", "/srv/other"]);
    let first = panel.get(&path).await["deploys"][0]["id"].as_i64().unwrap();
    let (status, _) = panel
        .send(Method::PUT, &format!("{path}/folders"), folders)
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    panel.wait_deploy(&app, first, "running").await;
    let container = one_container(&app).await.remove(0);
    let prepare = r#"
        cd /data
        printf 'ol\303\241\n' > note.txt
        printf '\211PNG\0' > image.png
        mkdir 'a
b' folder "$(printf 'bad\377')"
        printf '<script>alert(1)</script>' > '<img src=x onerror=alert(1)>.html'
        echo deep > folder/deep
        echo deeper > inner/deeper
        head -c 2000000 /dev/zero > large
        echo x > "$(head -c 250 /dev/zero | tr '\0' n)"
        echo raw > "$(printf 'bad\377')/raw"
        ln -s /etc outside
        ln -s /etc/passwd passwd
        ln -s ../../../etc up
        ln -s folder same
        mkfifo pipe
    "#;
    docker(&["exec", &container, "sh", "-c", prepare]);

    let files = format!("{path}/files");
    let roots = panel.get(&files).await;
    assert_eq!(roots["entries"][0]["name"], "/data");
    let check = async || {
        let list = panel.get(&format!("{files}?path=/data")).await;
        let entries = list["entries"].as_array().unwrap();
        let find = |name: &str| {
            let found = entries.iter().find(|entry| entry["name"] == name);
            found.unwrap_or_else(|| panic!("{name} is not in {list:#}"))
        };
        assert_eq!(entries.len(), 14);
        assert_eq!(find("large")["size"], 2_000_000);
        assert!(find("large")["modified_at"].as_i64() > Some(1_700_000_000));
        assert_eq!(find("a\nb")["kind"], "folder");
        assert_eq!(find("outside")["kind"], "link");
        assert_eq!(find("pipe")["kind"], "other");
        assert_eq!(find(&"n".repeat(250))["size"], 2);

        // A name that is not text still works.
        let bad = find("bad\u{fffd}")["path"].as_str().unwrap();
        let inside = panel.get(&format!("{files}?path={bad}")).await;
        let raw = inside["entries"][0]["path"].as_str().unwrap();
        let text = panel.get(&format!("{files}/text?path={raw}")).await;
        assert_eq!(text["text"], "raw\n");
        // A folder that is a volume of its own inside of another.
        let deeper = panel
            .get(&format!("{files}/text?path=/data/inner/deeper"))
            .await;
        assert_eq!(deeper["text"], "deeper\n");
    };
    check().await;

    let text = panel
        .get(&format!("{files}/text?path=/data/note.txt"))
        .await;
    assert_eq!(text["text"], "olá\n");
    let image = format!("{files}/text?path=/data/image.png");
    assert_eq!(panel.get(&image).await["text"], Value::Null);
    let large = panel.get(&format!("{files}/text?path=/data/large")).await;
    assert_eq!(large["truncated"], true);

    // Nothing leads outside, whichever way it is asked for.
    for wrong in [
        "/data/outside",
        "/data/outside/passwd",
        "/data/passwd",
        "/data/up/passwd",
        "/data/same/deep",
        "/data/../etc/passwd",
        "/data/%2e%2e/etc/passwd",
        "/etc/passwd",
        "/data/folder/../../etc",
        "/data/missing",
        "/data/pipe",
        "",
    ] {
        for action in ["", "/text", "/download"] {
            let address = format!("{files}{action}?path={wrong}");
            let (status, body) = panel.send(Method::GET, &address, Value::Null).await;
            assert!(status.is_client_error(), "{address}: {status} {body}");
        }
    }

    let download = async |wanted: &str| {
        let url = format!("{}{files}/download?path={wanted}", panel.url);
        panel.http.get(url).send().await.unwrap()
    };
    let page = download("/data/%3Cimg%20src%3Dx%20onerror%3Dalert(1)%3E.html").await;
    let header = |name: &str| page.headers()[name].to_str().unwrap().to_owned();
    assert!(header("content-disposition").starts_with("attachment; "));
    assert_eq!(header("content-type"), "application/octet-stream");
    assert_eq!(header("x-content-type-options"), "nosniff");
    assert_eq!(header("content-length"), "25");
    let whole = download("/data/large").await.bytes().await.unwrap();
    assert_eq!(whole.len(), 2_000_000);
    let archive = download("/data").await.bytes().await.unwrap();
    for (file, text) in [("folder/deep", "deep\n"), ("inner/deeper", "deeper\n")] {
        let found = unpacked(&archive, &[&format!("./data/{file}")]);
        assert_eq!(String::from_utf8_lossy(&found.stdout), text);
    }

    // One that nobody waits for does not leave its container.
    drop(download("/data").await);
    let helpers = || docker(&["ps", "-aq", "--filter", "label=plainship.task"]);
    wait_until("the containers to go", async || helpers().is_empty()).await;

    panel.post(&format!("{path}/stop"), json!({})).await;
    check().await;
    wait_until("the containers to go", async || helpers().is_empty()).await;
    // Nobody has to wait for the end of a download to delete the app.
    let forever = download("/data").await;
    assert!(!helpers().is_empty());
    remove(&panel, &path).await;
    drop(forever);
    wait_until("the containers to go", async || helpers().is_empty()).await;
    std::fs::remove_dir_all(&panel.data).unwrap();
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_task_runs_once_each_time_and_says_how_it_went() {
    let mut panel = Panel::start("tasks");
    let app = format!("e2e-tasks-{}", std::process::id());
    panel.set_up().await;
    let path = create(&panel, &app, IMAGE).await;
    let container = one_container(&app).await.remove(0);
    let tasks = format!("{path}/tasks");
    let plan = |name: &str, command: &str, cron: &str| json!({ "name": name, "command": command, "cron": cron, "minutes": 1 });
    let add = async |panel: &Panel, plan: Value| {
        let (status, task) = panel.send(Method::POST, &tasks, plan).await;
        assert_eq!(status, StatusCode::CREATED, "{task}");
        format!("{tasks}/{}", task["id"])
    };
    // Its last run, once it is not active anymore.
    let last = async |panel: &Panel, task: &str| {
        let deadline = Instant::now() + Duration::from_secs(100);
        loop {
            let runs = panel.get(&format!("{task}/runs")).await;
            let run = runs[0].clone();
            if run.is_object() && run["status"] != "active" {
                return run;
            }
            assert!(Instant::now() < deadline, "{task}: {runs}");
            sleep(Duration::from_millis(200)).await;
        }
    };

    let rare = "0 0 1 1 *";
    let good = add(&panel, plan("good", "echo fine; echo $$ >> /tmp/ran", rare)).await;
    assert_eq!(
        panel.post(&format!("{good}/run"), json!({})).await,
        StatusCode::ACCEPTED
    );
    let run = last(&panel, &good).await;
    assert_eq!(
        (&run["status"], &run["output"]),
        (&json!("succeeded"), &json!("fine\n"))
    );

    // A failure is a problem of the app until it works again.
    let state = add(
        &panel,
        plan(
            "state",
            "test -e /tmp/repaired || { echo broken; exit 4; }",
            rare,
        ),
    )
    .await;
    panel.post(&format!("{state}/run"), json!({})).await;
    let run = last(&panel, &state).await;
    assert_eq!(run["error"], "It ended with code 4. broken");
    let has_problem = |wanted: bool| {
        let app = app.clone();
        move |overview: &Value| {
            find(overview, &app).is_some_and(|app| app["task_problem"].is_string() == wanted)
        }
    };
    panel.wait("the problem", has_problem(true)).await;
    docker(&["exec", &container, "touch", "/tmp/repaired"]);
    panel.post(&format!("{state}/run"), json!({})).await;
    panel
        .wait("the end of the problem", has_problem(false))
        .await;

    // On its own, never twice at once, and not beyond its limit.
    let slow = add(
        &panel,
        plan("slow", "echo x >> /tmp/slow; sleep 4020", "* * * * *"),
    )
    .await;
    let started = || {
        docker(&[
            "exec",
            &container,
            "sh",
            "-c",
            "cat /tmp/slow 2>/dev/null | wc -l",
        ])
    };
    wait_until("the first run", async || started() == "1").await;
    let again = panel.post(&format!("{slow}/run"), json!({})).await;
    assert_eq!(again, StatusCode::CONFLICT);
    // The skipped time comes before the end of the run, which takes a minute.
    let deadline = Instant::now() + Duration::from_secs(90);
    let runs = loop {
        let runs = panel.get(&format!("{slow}/runs")).await;
        let runs = runs.as_array().unwrap().clone();
        if runs.iter().any(|run| run["status"] == "failed") {
            break runs;
        }
        assert!(Instant::now() < deadline, "{runs:?}");
        sleep(Duration::from_millis(500)).await;
    };
    let failed = runs.iter().find(|run| run["status"] == "failed").unwrap();
    assert_eq!(
        failed["error"],
        "It took more than 1 minute, so it was ended."
    );
    let paused = json!({ "name": "slow", "command": "echo x >> /tmp/slow; sleep 4020",
        "cron": "* * * * *", "paused": true });
    let (status, _) = panel.send(Method::PUT, &slow, paused).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    panel.post(&format!("{slow}/cancel"), json!({})).await;
    wait_until("the end", async || !runs_task(&container)).await;

    // The panel dies in the middle. The run ends, and is not repeated.
    let before: i32 = started().parse().unwrap();
    panel.post(&format!("{slow}/run"), json!({})).await;
    wait_until("the run", async || runs_task(&container)).await;
    panel.process.kill().unwrap();
    panel.process.wait().unwrap();
    let mut panel = Panel::start_with(panel.data.clone(), None);
    panel.sign_in().await;
    let run = last(&panel, &slow).await;
    assert_eq!(run["error"], "Plainship stopped during this run.");
    assert!(!runs_task(&container));
    assert_eq!(started(), (before + 1).to_string());

    // The same when it is asked to stop.
    panel.post(&format!("{slow}/run"), json!({})).await;
    wait_until("the run", async || runs_task(&container)).await;
    let id = panel.process.id().to_string();
    Command::new("kill").arg(&id).status().unwrap();
    panel.process.wait().unwrap();
    assert!(!runs_task(&container));
    let panel = Panel::start_with(panel.data.clone(), None);
    panel.sign_in().await;
    let run = last(&panel, &slow).await;
    assert_eq!(run["error"], "Plainship stopped during this run.");

    // Nothing runs while the app is stopped, and the history says so.
    panel.post(&format!("{path}/stop"), json!({})).await;
    let status = panel.post(&format!("{good}/run"), json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let each = add(&panel, plan("each", "true", "* * * * *")).await;
    let run = last(&panel, &each).await;
    assert_eq!(run["status"], "skipped");
    assert_eq!(run["error"], format!("{app} was stopped."));

    remove(&panel, &each).await;
    assert_eq!(panel.get(&tasks).await.as_array().unwrap().len(), 3);
    let next = panel.get("/api/upcoming?cron=0+9+*+*+*").await;
    assert_eq!(next.as_array().unwrap().len(), 3);
    remove(&panel, &path).await;
    std::fs::remove_dir_all(&panel.data).unwrap();
}

fn runs_task(container: &str) -> bool {
    runs(container, "sleep 4020")
}
