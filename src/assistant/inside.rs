//! Runs tools as requests to the panel's own router, and cleans what comes back.

use std::time::Duration;

use axum::{
    body::{Body, Bytes},
    handler::Handler,
    http::{Method, Request, StatusCode, header},
    response::Response,
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::{Instant, timeout_at};

use crate::files::value_of;

use super::{
    Assistant,
    approvals::{Agreed, Asker},
    redact::{Redactor, is_secret_name},
    tools::{Answer, Call, Level, Tool},
    wire::Events,
};
use crate::{
    error::{Error, Result},
    http::Actor,
};

/// About what a model can read at once without losing the thread.
const MAX_ANSWER: usize = 12_000;
/// Larger answers are not read at all.
const MAX_BODY: usize = 1024 * 1024;
/// How long to listen to a stream that does not end.
const LISTEN: Duration = Duration::from_secs(4);
/// The panel answers right away, but Docker and a command can take a while.
const LONGEST: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Outcome {
    pub text: String,
    pub ok: bool,
}

impl Outcome {
    pub fn failed(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ok: false,
        }
    }
}

/// What became of a request.
pub enum Asked {
    Done(Outcome),
    /// Nothing ran. A person has to agree to it, and this is its id.
    Waiting(i64),
}

impl Assistant {
    /// Runs a tool, or asks a person first when it is one of those.
    pub async fn request(&self, asker: Asker, tool: &'static Tool, input: &Value) -> Asked {
        let call = match tool.call(input) {
            Ok(call) => call,
            Err(err) => return Asked::Done(Outcome::failed(err.to_string())),
        };
        if tool.level == Level::Confirm {
            return match self.ask_person(asker, tool, input, &call).await {
                Ok(id) => Asked::Waiting(id),
                Err(err) => Asked::Done(Outcome::failed(err.to_string())),
            };
        }
        Asked::Done(self.run(asker.actor(), tool, &call, None).await)
    }

    /// The only place that runs anything. `agreed` is the proof that a person
    /// confirmed this call.
    pub(super) async fn run(
        &self,
        actor: Actor,
        tool: &Tool,
        call: &Call,
        agreed: Option<Agreed>,
    ) -> Outcome {
        if tool.level == Level::Confirm && agreed.is_none() {
            return Outcome::failed("A person has to confirm this.");
        }
        let answer = tokio::time::timeout(LONGEST, self.answer_to(actor, tool, call)).await;
        let answer = answer.unwrap_or_else(|_| {
            Err(Error::Internal(
                "It took too long. It may still be running.".into(),
            ))
        });
        // Made after the request, which can have created secrets.
        let redactor = match self.redactor().await {
            Ok(redactor) => redactor,
            Err(err) => return Outcome::failed(format!("The answer cannot be shown: {err}")),
        };
        match answer {
            Ok(mut answer) => {
                redactor.json(&mut answer);
                if tool.name == "read_logs" {
                    leave_out_hidden_matches(&mut answer, &call.path);
                }
                Outcome {
                    text: cut(&match answer {
                        // A log or a file.
                        Value::String(text) => text,
                        answer => answer.to_string(),
                    }),
                    ok: true,
                }
            }
            Err(err) => Outcome::failed(cut(&redactor.text(&err.to_string()))),
        }
    }

    async fn answer_to(&self, actor: Actor, tool: &Tool, call: &Call) -> Result<Value> {
        match tool.answer {
            Answer::MergeVariables => {
                let body = call.body.clone().unwrap_or_default();
                let set = body["set"].as_object().cloned().unwrap_or_default();
                let remove = body["remove"].as_array().cloned().unwrap_or_default();
                if set.is_empty() && remove.is_empty() {
                    return Err(Error::Invalid("There is nothing to change.".into()));
                }
                self.change_variables(actor, &call.path, |variables| {
                    variables.retain(|variable| {
                        !remove.contains(&variable["key"])
                            && !variable["key"]
                                .as_str()
                                .is_some_and(|key| set.contains_key(key))
                    });
                    let new = set.iter();
                    variables.extend(new.map(|(key, value)| json!({ "key": key, "value": value })));
                })
                .await
            }
            Answer::Connect => {
                let body = call.body.clone().unwrap_or_default();
                let database = body["database"].as_str().unwrap_or_default();
                let database = self
                    .0
                    .apps
                    .connection(&self.0.apps.get(database).await?)
                    .await?
                    .ok_or_else(|| Error::Invalid("That is an app, and not a database.".into()))?;
                self.change_variables(actor, &call.path, |variables| {
                    variables.retain(|variable| variable["key"] != body["variable"]);
                    variables.push(json!({ "key": body["variable"], "value": database }));
                })
                .await
            }
            Answer::Names => {
                let variables = self.fetch(actor, Method::GET, &call.path, None).await?;
                let variables = whole(variables).await?;
                let names = variables.as_array().into_iter().flatten();
                Ok(names.map(|variable| variable["key"].clone()).collect())
            }
            Answer::First | Answer::Stream => {
                let response = self.fetch(actor, Method::GET, &call.path, None).await?;
                listen(response, tool.answer == Answer::First).await
            }
            Answer::Json => {
                let method = tool.method.clone();
                let changed = method != Method::GET;
                let response = self
                    .fetch(actor, method, &call.path, call.body.as_ref())
                    .await?;
                let accepted = response.status() == StatusCode::ACCEPTED;
                let answer = whole(response).await?;
                Ok(match answer {
                    Value::Null if accepted => {
                        "Started. It continues on its own, so look again to see how it ends.".into()
                    }
                    Value::Null if changed => "Done.".into(),
                    answer => answer,
                })
            }
        }
    }

    async fn change_variables(
        &self,
        actor: Actor,
        path: &str,
        change: impl FnOnce(&mut Vec<Value>),
    ) -> Result<Value> {
        let current = self.fetch(actor, Method::GET, path, None).await?;
        let Value::Array(mut variables) = whole(current).await? else {
            return Err(Error::Internal("The variables cannot be read.".into()));
        };
        change(&mut variables);
        let body = Value::Array(variables);
        self.fetch(actor, Method::PUT, path, Some(&body)).await?;
        Ok("Done. The app restarts with them.".into())
    }

    async fn fetch(
        &self,
        actor: Actor,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Response> {
        let router = self.0.router.get().cloned();
        let router = router.ok_or_else(|| Error::Internal("The panel is starting.".into()))?;
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header(header::CONTENT_TYPE, "application/json")
            .extension(actor)
            .body(body.map_or_else(Body::empty, |body| Body::from(body.to_string())))
            .map_err(|err| Error::Internal(err.to_string()))?;
        let response = router.call(request, ()).await;
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let answer = whole(response).await.unwrap_or_default();
        let message = answer["error"].as_str().or(answer.as_str());
        let message = message.unwrap_or("The panel refused this.").to_owned();
        Err(match status {
            StatusCode::NOT_FOUND => Error::NotFound(message),
            _ => Error::Invalid(message),
        })
    }

    /// Knows every secret of this server at this moment.
    pub async fn redactor(&self) -> Result<Redactor> {
        let mut redactor = Redactor::default();
        for app in self.0.apps.list().await? {
            for variable in self.0.apps.env(&app).await? {
                redactor.hide(&variable.key, &variable.value);
            }
        }
        for settings in self.0.sealed.all().await? {
            hide_fields(&mut redactor, &settings);
        }
        if let Some(connection) = self.connection().await?
            && let Some(key) = connection.key
        {
            redactor.hide("api_key", &key);
        }
        Ok(redactor)
    }
}

/// The search looks at the lines as they are. One that only matched inside of
/// something hidden would tell what is there, a letter at a time.
fn leave_out_hidden_matches(answer: &mut Value, path: &str) {
    let query = path.split_once('?').map_or("", |(_, query)| query);
    let Some(query) = value_of("query", query) else {
        return;
    };
    let query = String::from_utf8_lossy(&query).trim().to_ascii_lowercase();
    if let Some(lines) = answer["lines"].as_array_mut() {
        lines.retain(|line| {
            let text = line["text"].as_str().unwrap_or_default();
            text.to_ascii_lowercase().contains(&query)
        });
    }
}

fn hide_fields(redactor: &mut Redactor, settings: &Value) {
    match settings {
        Value::Object(fields) => {
            for (name, value) in fields {
                match value {
                    Value::String(value) if is_secret_name(name) || name.contains("key") => {
                        redactor.hide("secret", value);
                    }
                    value => hide_fields(redactor, value),
                }
            }
        }
        Value::Array(values) => values.iter().for_each(|value| hide_fields(redactor, value)),
        _ => {}
    }
}

/// The body as JSON, or as text when it is something else.
async fn whole(response: Response) -> Result<Value> {
    let is_page = response
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|kind| kind.as_bytes().starts_with(b"text/html"));
    let body = axum::body::to_bytes(response.into_body(), MAX_BODY)
        .await
        .map_err(|_| Error::Invalid("The answer is too long to read here.".into()))?;
    if body.is_empty() {
        return Ok(Value::Null);
    }
    if is_page {
        return Err(Error::NotFound("The panel has nothing like this.".into()));
    }
    if let Ok(answer) = serde_json::from_slice(&body) {
        return Ok(answer);
    }
    match String::from_utf8(body.into()) {
        Ok(text) if !text.contains('\0') => Ok(text.into()),
        _ => Err(Error::Invalid(
            "This is not text, so it cannot be read.".into(),
        )),
    }
}

/// Takes the first event of a stream, or what comes until it ends or some
/// seconds go by.
async fn listen(response: Response, only_first: bool) -> Result<Value> {
    let until = Instant::now() + LISTEN;
    let mut chunks = response.into_body().into_data_stream();
    let mut events = Events::default();
    let mut lines = String::new();
    let mut read = 0;
    while let Ok(Some(Ok(chunk))) = timeout_at(until, next(&mut chunks)).await {
        read += chunk.len();
        let new = events
            .push(&chunk)
            .map_err(|failure| Error::Internal(failure.message))?;
        for data in new {
            let event = serde_json::from_str(&data).unwrap_or(Value::Null);
            if only_first {
                return Ok(event);
            }
            if let Some(line) = event["text"].as_str() {
                lines += line;
                lines.push('\n');
            }
        }
        if read > MAX_BODY {
            break;
        }
    }
    if only_first {
        return Err(Error::Invalid(
            "The panel does not know yet. Try again in a moment.".into(),
        ));
    }
    Ok(if lines.is_empty() {
        "There is nothing yet.".into()
    } else {
        lines.into()
    })
}

async fn next(
    chunks: &mut (impl StreamExt<Item = Result<Bytes, axum::Error>> + Unpin),
) -> Option<Result<Bytes, axum::Error>> {
    chunks.next().await
}

/// Leaves out the middle. The start says what it is, and the end of a log has
/// what happened last.
fn cut(text: &str) -> String {
    let length = text.chars().count();
    if length <= MAX_ANSWER {
        return text.to_owned();
    }
    let start: String = text.chars().take(MAX_ANSWER / 3).collect();
    let skipped = length - MAX_ANSWER;
    let end: String = text.chars().skip(MAX_ANSWER / 3 + skipped).collect();
    format!("{start}\n[... {skipped} characters left out ...]\n{end}")
}

#[cfg(test)]
mod tests {
    use axum::{Extension, Json, Router, routing::get};

    use super::{
        super::{tests::assistant_with, tools},
        *,
    };

    async fn run(router: Router, name: &str, input: Value) -> Outcome {
        let assistant = assistant_with(router).await;
        let tool = tools::find(name).unwrap();
        match assistant.request(Asker::Token(1), tool, &input).await {
            Asked::Done(outcome) => outcome,
            Asked::Waiting(_) => panic!("{name} waits"),
        }
    }

    #[tokio::test]
    async fn tools_are_requests_with_their_actor() {
        let router = Router::new().route(
            "/api/apps/{name}/restart",
            axum::routing::post(async |Extension(actor): Extension<Actor>| {
                assert_eq!(actor, Actor::Mcp);
                StatusCode::ACCEPTED
            }),
        );
        let outcome = run(router, "restart_app", json!({ "name": "shop" })).await;
        assert!(outcome.ok && outcome.text.starts_with("Started"));
        let outcome = run(Router::new(), "restart_app", json!({ "name": "shop" })).await;
        assert!(!outcome.ok);
    }

    #[tokio::test]
    async fn variables_come_as_names_only() {
        let router = Router::new().route(
            "/api/apps/{name}/env",
            get(async || Json(json!([{ "key": "MODE", "value": "live" }]))),
        );
        let outcome = run(router, "list_variables", json!({ "name": "shop" })).await;
        assert_eq!(outcome.text, r#"["MODE"]"#);
    }

    #[test]
    fn a_search_does_not_tell_what_is_hidden() {
        let found = |query: &str| {
            let mut answer = json!({ "newest": 9, "lines": [
                { "id": 1, "text": "url is [hidden]" },
                { "id": 2, "text": "An ERROR here" },
            ] });
            leave_out_hidden_matches(&mut answer, &format!("/api/apps/shop/logs{query}"));
            answer["lines"].as_array().unwrap().len()
        };
        assert_eq!(found("?query=postgres%3Aa"), 0);
        assert_eq!(found("?until=1&query=%20error+"), 1);
        assert_eq!(found("?until=1"), 2);
        assert_eq!(found(""), 2);
    }

    #[tokio::test]
    async fn streams_are_read_for_a_moment() {
        let events =
            "data: {\"text\":\"one\"}\n\ndata: {\"text\":\"two\"}\n\nevent: end\ndata: end\n\n";
        let router = Router::new()
            .route("/api/live", get(move || async move { events }))
            .route(
                "/api/apps/{name}/deploys/{id}/log",
                get(move || async move { events }),
            );
        let outcome = run(router.clone(), "list_apps", json!({})).await;
        assert_eq!(outcome.text, r#"{"text":"one"}"#);
        let input = json!({ "name": "shop", "id": 1 });
        assert_eq!(
            run(router, "read_deploy_log", input).await.text,
            "one\ntwo\n"
        );
    }

    #[test]
    fn long_answers_keep_their_ends() {
        let long = format!("start{}end", "é".repeat(MAX_ANSWER));
        let short = cut(&long);
        assert!(short.starts_with("start") && short.ends_with("end"));
        assert!(short.chars().count() < MAX_ANSWER + 60);
    }
}
