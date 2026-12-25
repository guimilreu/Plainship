//! What the assistant and other programs can do with a real app, and what only
//! happens after a person agrees. A small imitation of a model answers, because
//! a real one needs a key.

use std::sync::{Arc, Mutex};

use axum::{Json, Router, extract::State, routing::post};

use super::*;

/// A password in a variable of the app, which its logs also show.
const PASSWORD: &str = "correct-horse-battery-9";

#[derive(Clone, Default)]
struct Model {
    app: String,
    /// Everything that was sent to it.
    seen: Arc<Mutex<Vec<String>>>,
}

impl Model {
    async fn start(app: &str) -> (Self, String) {
        let model = Self {
            app: app.to_owned(),
            ..Self::default()
        };
        let routes = Router::new()
            .route("/v1/chat/completions", post(complete))
            .with_state(model.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(axum::serve(listener, routes).into_future());
        (model, format!("http://{address}/v1"))
    }
}

/// Uses the tools that the last message names, and then repeats what they
/// answered.
async fn complete(State(model): State<Model>, Json(request): Json<Value>) -> String {
    model.seen.lock().unwrap().push(request.to_string());
    let last = request["messages"].as_array().unwrap().last().unwrap();
    let text = last["content"].to_string();
    let mut chunks = Vec::new();
    if last["role"] == "user" {
        let named = ["restart_app", "read_logs", "show_app", "delete_app"]
            .into_iter()
            .filter(|tool| text.contains(tool));
        for (index, tool) in named.enumerate() {
            let input = json!({ "name": model.app }).to_string();
            let call = json!({
                "index": index,
                "id": format!("call-{index}"),
                "type": "function",
                "function": { "name": tool, "arguments": input },
            });
            chunks.push(json!({ "choices": [{ "index": 0, "delta": { "tool_calls": [call] } }] }));
        }
        chunks.push(
            json!({ "choices": [{ "index": 0, "delta": {}, "finish_reason": "tool_calls" }] }),
        );
    } else {
        let delta = json!({ "content": format!("It said: {text}") });
        chunks
            .push(json!({ "choices": [{ "index": 0, "delta": delta, "finish_reason": "stop" }] }));
    }
    chunks.push(json!({
        "choices": [],
        "usage": { "prompt_tokens": 100, "completion_tokens": 10 },
    }));
    let mut body: String = chunks.iter().map(|c| format!("data: {c}\n\n")).collect();
    body += "data: [DONE]\n\n";
    body
}

impl Panel {
    async fn conversation(&self, id: i64) -> Value {
        let path = format!("{}/api/assistant/conversations/{id}/live", self.url);
        let mut stream = self.http.get(path).send().await.unwrap().bytes_stream();
        let mut buffer = String::new();
        loop {
            let chunk = stream.next().await.unwrap().unwrap();
            buffer.push_str(&String::from_utf8_lossy(&chunk));
            if let Some((event, _)) = buffer.split_once("\n\n") {
                let data = event.lines().find_map(|line| line.strip_prefix("data: "));
                return serde_json::from_str(data.unwrap()).unwrap();
            }
        }
    }

    async fn wait_activity(&self, id: i64, activity: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(120);
        loop {
            let conversation = self.conversation(id).await;
            if conversation["activity"] == activity {
                return conversation;
            }
            assert!(Instant::now() < deadline, "{conversation:#}");
            sleep(Duration::from_millis(100)).await;
        }
    }

    async fn mcp(&self, token: &str, method: &str, params: Value) -> (StatusCode, Value) {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        // Without the cookies of the person.
        let request = Client::new().post(format!("{}/mcp", self.url));
        let request = request.bearer_auth(token).json(&body);
        let response = request.send().await.unwrap();
        (response.status(), response.json().await.unwrap_or_default())
    }

    /// The text that a tool answered to another program.
    async fn use_tool(&self, token: &str, name: &str, input: Value) -> String {
        let params = json!({ "name": name, "arguments": input });
        let (status, answer) = self.mcp(token, "tools/call", params).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let text = &answer["result"]["content"][0]["text"];
        text.as_str().unwrap_or_else(|| panic!("{answer}")).into()
    }
}

fn said(text: &str) -> Value {
    json!({ "text": text, "page": "/", "clock": "", "anyway": false })
}

/// The tool that waits for the person, as the conversation shows it.
fn waiting(conversation: &Value) -> i64 {
    let items = conversation["items"].as_array().unwrap();
    let item = items.iter().find(|item| item["state"] == "waiting");
    let item = item.unwrap_or_else(|| panic!("{conversation:#}"));
    item["approval"]["id"].as_i64().unwrap()
}

fn last_state(conversation: &Value) -> &str {
    let items = conversation["items"].as_array().unwrap();
    let mut tools = items.iter().rev().filter(|item| item["kind"] == "tool");
    tools.next().unwrap()["state"].as_str().unwrap()
}

#[tokio::test]
#[ignore = "needs Docker"]
async fn the_assistant_deletes_nothing_until_a_person_agrees() {
    let panel = Panel::start("assistant");
    panel.set_up().await;
    let app = format!("e2e-ask-{}", std::process::id());
    let new_app = json!({ "name": app, "image": IMAGE, "memory_mb": 128 });
    assert_eq!(panel.post("/api/apps", new_app).await, StatusCode::CREATED);
    let first = panel.wait_deploy(&app, 0, "running").await;
    let variables = json!([{ "key": "DATABASE_PASSWORD", "value": PASSWORD }]);
    let path = format!("/api/apps/{app}/env");
    let (status, answer) = panel.send(Method::PUT, &path, variables).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{answer}");
    panel.wait_deploy(&app, first, "running").await;
    let before = one_container(&app).await;

    let (model, address) = Model::start(&app).await;
    let connection = json!({
        "provider": "other", "address": address, "key": "key-of-the-test",
        "model": "imitation", "limit": null, "price": null,
    });
    let (status, answer) = panel.send(Method::PUT, "/api/assistant", connection).await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{answer}");
    let settings = panel.get("/api/assistant").await.to_string();
    assert!(!settings.contains("key-of-the-test"), "{settings}");

    // What can be taken back just happens.
    let conversations = "/api/assistant/conversations";
    let (_, answer) = panel
        .send(Method::POST, conversations, said("Please restart_app"))
        .await;
    let id = answer["id"].as_i64().unwrap_or_else(|| panic!("{answer}"));
    let conversation = panel.wait_activity(id, "idle").await;
    assert_eq!(last_state(&conversation), "done", "{conversation:#}");
    panel.wait_state(&app, "running").await;
    let after = one_container(&app).await;
    assert_ne!(before, after);

    // The app shows its password, and the model still does not see it.
    let show = r#"echo "connecting with $DATABASE_PASSWORD" > /proc/1/fd/1"#;
    docker(&["exec", &after[0], "sh", "-c", show]);
    sleep(Duration::from_secs(2)).await;
    let messages = format!("{conversations}/{id}/messages");
    panel
        .post(&messages, said("Use show_app and read_logs"))
        .await;
    panel.wait_activity(id, "idle").await;
    let seen = model.seen.lock().unwrap().concat();
    assert!(seen.contains("connecting with [hidden]"), "{seen}");
    assert!(!seen.contains(PASSWORD));

    // Nothing is deleted while the request waits, nor after a no.
    panel.post(&messages, said("Now delete_app")).await;
    let request = waiting(&panel.wait_activity(id, "waiting").await);
    assert_eq!(containers(&app), after);
    let confirm = |request: i64| format!("/api/assistant/approvals/{request}/confirm");
    let stranger = Client::new().post(format!("{}{}", panel.url, confirm(request)));
    let status = stranger.send().await.unwrap().status();
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let cancel = format!("/api/assistant/approvals/{request}/cancel");
    assert_eq!(
        panel.post(&cancel, Value::Null).await,
        StatusCode::NO_CONTENT
    );
    let conversation = panel.wait_activity(id, "idle").await;
    assert_eq!(last_state(&conversation), "refused");
    assert_eq!(containers(&app), after);
    let (status, _) = panel
        .send(Method::POST, &confirm(request), Value::Null)
        .await;
    assert!(status.is_client_error(), "{status}");

    // Other programs have the same limits.
    let (status, _) = panel.mcp("anything", "tools/list", json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let new = json!({ "name": "A test" });
    let (status, answer) = panel.send(Method::POST, "/api/assistant/tokens", new).await;
    assert_eq!(status, StatusCode::CREATED);
    let token = answer["token"].as_str().unwrap();
    let (status, _) = panel.mcp("anything", "tools/list", json!({})).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let foreign = Client::new()
        .post(format!("{}/mcp", panel.url))
        .bearer_auth(token)
        .header("origin", "https://example.com");
    let status = foreign.send().await.unwrap().status();
    assert_eq!(status, StatusCode::FORBIDDEN);
    // A token opens this door and no other one.
    let direct = Client::new().get(format!("{}/api/apps/{app}", panel.url));
    let status = direct.bearer_auth(token).send().await.unwrap().status();
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (_, answer) = panel.mcp(token, "tools/list", json!({})).await;
    let tools = answer["result"]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|tool| tool["name"] == "delete_app"));
    let logs = panel
        .use_tool(token, "read_logs", json!({ "name": app }))
        .await;
    assert!(logs.contains("connecting with [hidden]"), "{logs}");
    let answer = panel
        .use_tool(token, "delete_app", json!({ "name": app }))
        .await;
    assert!(answer.contains("Nothing ran yet"), "{answer}");
    assert_eq!(containers(&app), after);
    let approvals = panel.get("/api/assistant/approvals").await;
    assert_eq!(approvals[0]["program"], "A test");
    let request = approvals[0]["id"].as_i64().unwrap();
    let ask = json!({ "id": request });
    let answer = panel.use_tool(token, "approval_result", ask.clone()).await;
    assert!(answer.contains("Nothing ran yet"), "{answer}");

    // The person says yes, once.
    let (status, outcome) = panel
        .send(Method::POST, &confirm(request), Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{outcome}");
    assert_eq!(outcome["ok"], true, "{outcome}");
    assert_eq!(containers(&app), Vec::<String>::new());
    let answer = panel.use_tool(token, "approval_result", ask).await;
    assert!(!answer.contains("Nothing ran"), "{answer}");
    let (status, _) = panel
        .send(Method::POST, &confirm(request), Value::Null)
        .await;
    assert!(status.is_client_error(), "{status}");

    let tokens = panel.get("/api/assistant/tokens").await;
    let path = format!("/api/assistant/tokens/{}", tokens[0]["id"]);
    panel.send(Method::DELETE, &path, Value::Null).await;
    let (status, _) = panel.mcp(token, "tools/list", json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
