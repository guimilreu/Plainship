//! An app crashes, and everything needed to understand it is in the panel.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::mpsc::{Receiver, channel},
    time::SystemTime,
};

use super::*;

/// Accepts connections and sends what `talk` reads from each one.
fn listen(talk: fn(std::net::TcpStream) -> Option<String>) -> (u16, Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (sender, receiver) = channel();
    std::thread::spawn(move || {
        for stream in listener.incoming().map_while(Result::ok) {
            if let Some(text) = talk(stream)
                && sender.send(text).is_err()
            {
                return;
            }
        }
    });
    (port, receiver)
}

/// A mail server that accepts everything.
fn mail(mut stream: std::net::TcpStream) -> Option<String> {
    let mut lines = BufReader::new(stream.try_clone().ok()?).lines();
    let mut say = |text: &str| stream.write_all(format!("{text}\r\n").as_bytes()).ok();
    say("220 mail.example.com")?;
    let mut message = String::new();
    loop {
        let line = lines.next()?.ok()?;
        if line == "DATA" {
            say("354 Go on")?;
            for line in lines.by_ref().map_while(Result::ok) {
                if line == "." {
                    break;
                }
                message.push_str(&line);
                message.push('\n');
            }
            say("250 OK")?;
        } else if line == "QUIT" {
            say("221 Bye")?;
            return Some(message);
        } else {
            say("250 OK")?;
            if !message.is_empty() {
                return Some(message);
            }
        }
    }
}

fn webhook(mut stream: std::net::TcpStream) -> Option<String> {
    let mut reader = BufReader::new(stream.try_clone().ok()?);
    let mut length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().ok()?;
        }
        if line == "\r\n" {
            break;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    stream
        .write_all(b"HTTP/1.1 204 No Content\r\nconnection: close\r\n\r\n")
        .ok()?;
    String::from_utf8(body).ok()
}

fn now() -> i64 {
    let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    since.unwrap().as_secs() as i64
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_crash_can_be_understood_later() {
    let panel = Panel::start("telemetry");
    panel.set_up().await;
    let app = format!("e2e-tele-{}", std::process::id());
    let path = format!("/api/apps/{app}");

    let (mail_port, mails) = listen(mail);
    let (hook_port, hooks) = listen(webhook);
    let alerts = json!({
        "email": {
            "to": "ops@example.com", "from": "panel@example.com",
            "host": "127.0.0.1", "port": mail_port, "user": "", "password": null,
        },
        "webhook": format!("http://127.0.0.1:{hook_port}/hook"),
        "rules": { "crashes": true, "deploys": true, "usage": true },
        "thresholds": { "cpu": 90, "memory": 90, "disk": 85 },
    });
    let (status, _) = panel.send(Method::PUT, "/api/alerts", alerts).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let tested = panel.post("/api/alerts/test", json!({})).await;
    assert_eq!(tested, StatusCode::NO_CONTENT);
    let wait = Duration::from_secs(10);
    let first = mails.recv_timeout(wait).unwrap();
    assert!(first.contains("Subject: This is a test"), "{first}");
    assert!(hooks.recv_timeout(wait).unwrap().contains("test"));

    let new_app = json!({ "name": app, "image": IMAGE, "memory_mb": 128 });
    assert_eq!(panel.post("/api/apps", new_app).await, StatusCode::CREATED);
    let used = |overview: &Value| {
        let app = find(overview, &app).cloned().unwrap_or_default();
        app["state"] == "running" && app["usage"]["memory"].as_i64() > Some(0)
    };
    let overview = panel.wait("usage to be measured", used).await;
    let usage = &find(&overview, &app).unwrap()["usage"];
    assert_eq!(usage["memory_limit"], 128 * 1024 * 1024);
    let before = now();
    sleep(Duration::from_secs(1)).await;

    let container = containers(&app).remove(0);
    let last_words = "echo 'the disk ate my homework' > /proc/1/fd/2; kill 1";
    docker(&["exec", &container, "sh", "-c", last_words]);
    panel.wait_state(&app, "crashed").await;
    panel.wait_state(&app, "running").await;

    let mail = mails.recv_timeout(wait).unwrap();
    assert!(mail.contains(&format!("{app} crashed")), "{mail}");
    let hook: Value = serde_json::from_str(&hooks.recv_timeout(wait).unwrap()).unwrap();
    assert_eq!(hook["title"], format!("{app} crashed"));
    assert_eq!(hook["status"], "problem");

    // What it wrote before the crash is still there, and can be searched.
    let found = &panel.get(&format!("{path}/logs?query=HOMEWORK")).await["lines"];
    assert_eq!(found.as_array().unwrap().len(), 1, "{found}");
    assert_eq!(found[0]["error"], true);
    let id = found[0]["id"].as_i64().unwrap();
    let earlier = &panel.get(&format!("{path}/logs?before={id}")).await["lines"];
    assert!(earlier.as_array().unwrap().iter().all(|l| l["id"] != id));
    assert!(!earlier.as_array().unwrap().is_empty());

    // New lines come after the ones that are already there, once.
    let live = panel
        .http
        .get(format!("{}{path}/logs/live?after={}", panel.url, id - 1))
        .send()
        .await
        .unwrap();
    let chunk = live.bytes_stream().next().await.unwrap().unwrap();
    let chunk = String::from_utf8_lossy(&chunk).into_owned();
    assert_eq!(chunk.matches("homework").count(), 1, "{chunk}");

    // Every moment can be seen again.
    let events = panel.get(&format!("{path}/history")).await;
    let states: Vec<_> = events
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["state"].as_str().unwrap())
        .collect();
    assert_eq!(states, ["running", "crashed", "running", "deploying"]);
    let crash = events[1]["at"].as_i64().unwrap();
    let past = panel.get(&format!("/api/past?at={crash}")).await;
    let then = find(&past, &app).unwrap();
    assert_eq!(then["state"], "crashed");
    assert!(then["reason"].as_str().unwrap().contains("exited"));
    let past = panel.get(&format!("/api/past?at={before}")).await;
    let then = find(&past, &app).unwrap();
    assert_eq!(then["state"], "running");
    assert!(then["usage"]["memory"].as_i64() > Some(0));
    let troubles = panel
        .get(&format!("/api/troubles?from={before}&to={}", crash + 1))
        .await;
    assert_eq!(troubles[0]["app"], app);
    let (from, to) = (before - 600, before + 600);
    let series = format!("{path}/usage?from={from}&to={to}&points=20");
    let series = panel.get(&series).await;
    let points = series.as_array().unwrap();
    assert_eq!(points.len(), 20);
    assert!(points[0].is_null());
    assert!(points.iter().any(|p| p["memory"].as_i64() > Some(0)));

    // The logs outlive the container that wrote them.
    assert_eq!(
        panel.post(&format!("{path}/restart"), json!({})).await,
        StatusCode::ACCEPTED
    );
    panel.wait_deploy(&app, 1, "running").await;
    assert_ne!(one_container(&app).await[0], container);
    let found = &panel.get(&format!("{path}/logs?query=homework")).await["lines"];
    assert_eq!(found.as_array().unwrap().len(), 1, "{found}");

    let (status, _) = panel.send(Method::DELETE, &path, json!({})).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    std::fs::remove_dir_all(&panel.data).unwrap();
}
