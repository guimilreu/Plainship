//! Who gets in, and what is remembered about what they did.

use std::time::{SystemTime, UNIX_EPOCH};

use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;

use super::*;

/// What an authenticator app shows some steps from now.
fn code(secret: &str, ahead: u64) -> String {
    let mut bits = String::new();
    for letter in secret.bytes() {
        let value = match letter {
            b'A'..=b'Z' => letter - b'A',
            _ => letter - b'2' + 26,
        };
        bits.push_str(&format!("{value:05b}"));
    }
    let key: Vec<u8> = (0..bits.len() / 8)
        .map(|i| u8::from_str_radix(&bits[i * 8..i * 8 + 8], 2).unwrap())
        .collect();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let mut mac = Hmac::<Sha1>::new_from_slice(&key).unwrap();
    mac.update(&(now.as_secs() / 30 + ahead).to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let start = usize::from(digest[19] & 0xf);
    let number = u32::from_be_bytes(digest[start..start + 4].try_into().unwrap());
    format!("{:06}", (number & 0x7fff_ffff) % 1_000_000)
}

fn texts(entries: &Value) -> Vec<&str> {
    let entries = entries.as_array().unwrap();
    entries
        .iter()
        .map(|entry| entry["text"].as_str().unwrap())
        .collect()
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn a_second_step_protects_the_panel() {
    let mut panel = Panel::start("two-factor");
    let password = "a long enough password";
    panel.set_up().await;
    let (_, key) = panel
        .send(
            Method::POST,
            "/api/two-factor",
            json!({ "password": password }),
        )
        .await;
    let secret = key["secret"].as_str().unwrap();
    assert_eq!(key["account"], "ana@example.com");
    let (status, turned_on) = panel
        .send(
            Method::POST,
            "/api/two-factor/confirm",
            json!({ "code": code(secret, 0) }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let codes = turned_on["recovery_codes"].as_array().unwrap();
    assert_eq!(codes.len(), 10);
    // This browser stays signed in, with another session.
    assert_eq!(panel.get("/api/two-factor").await["enabled"], true);

    panel.http = Client::builder().cookie_store(true).build().unwrap();
    let mut credentials = json!({ "email": "ana@example.com", "password": password });
    let (status, answer) = panel
        .send(Method::POST, "/api/sign-in", credentials.clone())
        .await;
    assert_eq!(
        (status, &answer["status"]),
        (StatusCode::OK, &json!("needs_code"))
    );
    let session = panel.get("/api/session").await;
    assert_eq!(session["status"], "signed_out");
    let (status, _) = panel.send(Method::GET, "/api/activity", Value::Null).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    credentials["code"] = json!(code(secret, 1));
    for expected in [StatusCode::NO_CONTENT, StatusCode::UNAUTHORIZED] {
        let status = panel.post("/api/sign-in", credentials.clone()).await;
        assert_eq!(status, expected);
    }
    credentials["code"] = codes[0].clone();
    let status = panel.post("/api/sign-in", credentials.clone()).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Whoever lost everything still has the server.
    let output = Command::new(env!("CARGO_BIN_EXE_plainship"))
        .args(["reset-password", "--data"])
        .arg(&panel.data)
        .output()
        .unwrap();
    let output = String::from_utf8(output.stdout).unwrap();
    assert!(output.contains("Two-factor sign-in is off now"), "{output}");
    let new = output.lines().find_map(|line| line.strip_prefix("  "));
    let credentials = json!({ "email": "ana@example.com", "password": new.unwrap() });
    let status = panel.post("/api/sign-in", credentials).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(panel.get("/api/two-factor").await["enabled"], false);

    let entries = panel.get("/api/activity").await;
    assert_eq!(
        texts(&entries),
        [
            "Signed in",
            "Reset the password and turned off two-factor sign-in",
            "Signed in with a recovery code",
            "Tried to sign in with the right password and a wrong code",
            "Signed in",
            "Turned on two-factor sign-in",
            "Asked for a two-factor key",
            "Created the account",
        ]
    );
    std::fs::remove_dir_all(&panel.data).unwrap();
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn what_changes_is_written_down() {
    let panel = Panel::start("activity");
    let app = format!("e2e-activity-{}", std::process::id());
    // Without a session nothing happens, so there is nothing to write down.
    let new_app = json!({ "name": app, "image": IMAGE, "memory_mb": 128 });
    panel.post("/api/apps", new_app.clone()).await;
    panel.set_up().await;
    let wrong = json!({ "email": "ana@example.com", "password": "hunter2-hunter2" });
    for _ in 0..2 {
        panel.post("/api/sign-in", wrong.clone()).await;
    }

    assert_eq!(
        panel.post("/api/apps", new_app.clone()).await,
        StatusCode::CREATED
    );
    assert_eq!(panel.post("/api/apps", new_app).await, StatusCode::CONFLICT);
    let first = panel.wait_deploy(&app, 0, "running").await;
    let path = format!("/api/apps/{app}");
    let env = json!([{ "key": "TOKEN", "value": "hunter2-hunter2" }]);
    let (status, _) = panel.send(Method::PUT, &format!("{path}/env"), env).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    panel.wait_deploy(&app, first, "running").await;
    let (status, _) = panel.send(Method::DELETE, &path, Value::Null).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let entries = panel.get("/api/activity").await;
    assert_eq!(
        texts(&entries),
        [
            format!("Deleted {app}"),
            format!("Changed the variables of {app}"),
            "Created an app".to_owned(),
            format!("Created {app}"),
            "Tried to sign in with a wrong email or password".to_owned(),
            "Created the account".to_owned(),
        ]
    );
    assert!(!entries.to_string().contains("hunter2"));
    assert_eq!(entries[1]["who"], "person");
    assert_eq!(entries[1]["address"], "127.0.0.1");
    assert_eq!(entries[1]["worked"], true);
    assert_eq!(entries[2]["worked"], false);
    assert_eq!(entries[4]["who"], "visitor");
    assert_eq!(entries[4]["times"], 2);

    let of_app = panel.get(&format!("/api/activity?app={app}")).await;
    assert_eq!(of_app.as_array().unwrap().len(), 3);
    let before = entries[3]["id"].as_i64().unwrap();
    let older = panel.get(&format!("/api/activity?before={before}")).await;
    assert_eq!(older.as_array().unwrap().len(), 2);
    let by = panel.get("/api/activity?who=assistant").await;
    assert_eq!(by, json!([]));
    std::fs::remove_dir_all(&panel.data).unwrap();
}
