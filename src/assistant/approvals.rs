//! Requests that wait for a person.
//!
//! The exact request is stored when it is made, and that is what a person sees
//! and what runs. Only `Person` can start it, and only the panel's API makes
//! one, from a request with a session. Nothing that a model writes gets there.

use axum::{extract::FromRequestParts, http::request::Parts};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    Assistant,
    inside::Outcome,
    tools::{self, Call, Tool},
};
use crate::{
    db::now,
    error::{Error, Result},
    http::Actor,
};

pub const EXPIRES_AFTER: i64 = 15 * 60;
/// How long the answer can still be asked for.
const KEPT_FOR: i64 = 24 * 60 * 60;
const MAX_PENDING: i64 = 10;
const CONTEXT: &str = "approval";

/// Somebody with a session. It can only come from a request.
pub struct Person(());

impl<S: Sync> FromRequestParts<S> for Person {
    type Rejection = Error;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self> {
        match parts.extensions.get::<Actor>() {
            Some(Actor::Person) => Ok(Self(())),
            _ => Err(Error::Forbidden("Only a person can do this, in the panel.")),
        }
    }
}

/// Proves that a person confirmed a call. Only `confirm` can make one.
pub struct Agreed(());

/// On whose behalf something is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asker {
    Conversation(i64),
    Token(i64),
}

impl Asker {
    pub fn actor(self) -> Actor {
        match self {
            Self::Conversation(_) => Actor::Assistant,
            Self::Token(_) => Actor::Mcp,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct Stored {
    tool: String,
    input: Value,
    path: String,
    body: Option<Value>,
}

/// What a person sees before they decide.
#[derive(Debug, Serialize)]
pub struct Approval {
    pub id: i64,
    pub title: String,
    pub warning: String,
    pub details: Vec<(String, String)>,
    pub expires_at: i64,
    pub conversation_id: Option<i64>,
    /// The name of the program that asks, when it is not the assistant.
    pub program: Option<String>,
}

/// The id, the conversation, the program, the request, and when it expires.
type Row = (i64, Option<i64>, Option<String>, Vec<u8>, i64);

#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    Pending,
    Running,
    Ran(Outcome),
    Canceled,
    Expired,
}

impl Assistant {
    pub(super) async fn ask_person(
        &self,
        asker: Asker,
        tool: &Tool,
        input: &Value,
        call: &Call,
    ) -> Result<i64> {
        let (conversation, token) = match asker {
            Asker::Conversation(id) => (Some(id), None),
            Asker::Token(id) => (None, Some(id)),
        };
        sqlx::query("DELETE FROM approvals WHERE expires_at < ?")
            .bind(now() - KEPT_FOR)
            .execute(&self.0.db)
            .await?;
        let stored = Stored {
            tool: tool.name.to_owned(),
            input: input.clone(),
            path: call.path.clone(),
            body: call.body.clone(),
        };
        let id: Option<i64> = sqlx::query_scalar(
            "INSERT INTO approvals (conversation_id, token_id, request, expires_at)
             SELECT ?1, ?2, ?3, ?4 WHERE (
                 SELECT count(*) FROM approvals WHERE status = 'pending' AND expires_at > ?5
                 AND conversation_id IS ?1 AND token_id IS ?2
             ) < ?6 RETURNING id",
        )
        .bind(conversation)
        .bind(token)
        .bind(self.seal(CONTEXT, &stored)?)
        .bind(now() + EXPIRES_AFTER)
        .bind(now())
        .bind(MAX_PENDING)
        .fetch_optional(&self.0.db)
        .await?;
        let id = id.ok_or_else(|| {
            Error::Conflict("Too much is waiting for the person already. Wait for that.".into())
        })?;
        self.0.approvals_changed.send_replace(());
        Ok(id)
    }

    /// Everything that waits, the oldest first.
    pub async fn approvals(&self) -> Result<Vec<Approval>> {
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT approvals.id, conversation_id, access_tokens.name, request, expires_at
             FROM approvals LEFT JOIN access_tokens ON access_tokens.id = token_id
             WHERE status = 'pending' AND expires_at > ? ORDER BY approvals.id",
        )
        .bind(now())
        .fetch_all(&self.0.db)
        .await?;
        rows.into_iter()
            .map(|(id, conversation_id, program, request, expires_at)| {
                let stored: Stored = self.open_sealed(CONTEXT, &request)?;
                let tool = known(&stored.tool)?;
                Ok(Approval {
                    id,
                    title: tool.describe(&stored.input),
                    warning: tool.warning.to_owned(),
                    details: tool.details(&stored.input),
                    expires_at,
                    conversation_id,
                    program,
                })
            })
            .collect()
    }

    /// Runs what a person saw, once.
    pub async fn confirm(&self, _person: &Person, id: i64) -> Result<Outcome> {
        // Only one request can move it out of `pending`.
        let row: Option<(Vec<u8>, Option<i64>)> = sqlx::query_as(
            "UPDATE approvals SET status = 'running'
             WHERE id = ? AND status = 'pending' AND expires_at > ?
             RETURNING request, token_id",
        )
        .bind(id)
        .bind(now())
        .fetch_optional(&self.0.db)
        .await?;
        let (request, token) = row.ok_or_else(gone)?;
        self.0.approvals_changed.send_replace(());
        let outcome = async {
            let stored: Stored = self.open_sealed(CONTEXT, &request)?;
            let tool = known(&stored.tool)?;
            let call = Call {
                path: stored.path,
                body: stored.body,
            };
            let actor = match token {
                Some(_) => Actor::Mcp,
                None => Actor::Assistant,
            };
            Ok::<_, Error>(self.run(actor, tool, &call, Some(Agreed(()))).await)
        };
        let outcome = outcome
            .await
            .unwrap_or_else(|err| Outcome::failed(err.to_string()));
        sqlx::query("UPDATE approvals SET status = ?, answer = ? WHERE id = ?")
            .bind(if outcome.ok { "done" } else { "failed" })
            .bind(self.seal(CONTEXT, &outcome.text)?)
            .bind(id)
            .execute(&self.0.db)
            .await?;
        self.0.approvals_changed.send_replace(());
        Ok(outcome)
    }

    pub async fn cancel(&self, _person: &Person, id: i64) -> Result<()> {
        if self.withdraw(id).await? {
            Ok(())
        } else {
            Err(gone())
        }
    }

    /// Takes a request back. Nobody has to agree to that.
    pub(super) async fn withdraw(&self, id: i64) -> Result<bool> {
        let canceled = sqlx::query(
            "UPDATE approvals SET status = 'canceled' WHERE id = ? AND status = 'pending'",
        )
        .bind(id)
        .execute(&self.0.db)
        .await?;
        self.0.approvals_changed.send_replace(());
        Ok(canceled.rows_affected() > 0)
    }

    /// What became of a request. Each one only learns about its own.
    pub async fn decision(&self, asker: Asker, id: i64) -> Result<Decision> {
        let (conversation, token) = match asker {
            Asker::Conversation(id) => (Some(id), None),
            Asker::Token(id) => (None, Some(id)),
        };
        let row: Option<(String, Option<Vec<u8>>, i64)> = sqlx::query_as(
            "SELECT status, answer, expires_at FROM approvals
             WHERE id = ? AND conversation_id IS ? AND token_id IS ?",
        )
        .bind(id)
        .bind(conversation)
        .bind(token)
        .fetch_optional(&self.0.db)
        .await?;
        let (status, answer, expires_at) =
            row.ok_or_else(|| Error::NotFound("There is no such request.".into()))?;
        Ok(match status.as_str() {
            "pending" if expires_at <= now() => Decision::Expired,
            "pending" => Decision::Pending,
            "running" => Decision::Running,
            "canceled" => Decision::Canceled,
            status => Decision::Ran(Outcome {
                text: self.open_sealed(CONTEXT, &answer.unwrap_or_default())?,
                ok: status == "done",
            }),
        })
    }

    /// Waits until a person decides and it ran, or it is too late.
    pub(super) async fn decided(&self, asker: Asker, id: i64) -> Result<Decision> {
        let mut changed = self.0.approvals_changed.subscribe();
        loop {
            changed.mark_unchanged();
            match self.decision(asker, id).await? {
                Decision::Pending | Decision::Running => {}
                decision => return Ok(decision),
            }
            // Also looks now and then, because time passes without a change.
            let _ =
                tokio::time::timeout(std::time::Duration::from_secs(5), changed.changed()).await;
        }
    }

    /// After a restart nobody waits for these, and it is not known how far the
    /// ones that were running got.
    pub(super) async fn forget_approvals(&self) -> Result<()> {
        sqlx::query(
            "UPDATE approvals SET status = 'canceled'
             WHERE status = 'pending' AND conversation_id IS NOT NULL",
        )
        .execute(&self.0.db)
        .await?;
        let lost = "The panel restarted while this was running. Check whether it worked.";
        sqlx::query("UPDATE approvals SET status = 'failed', answer = ? WHERE status = 'running'")
            .bind(self.seal(CONTEXT, &lost)?)
            .execute(&self.0.db)
            .await?;
        Ok(())
    }
}

fn known(tool: &str) -> Result<&'static Tool> {
    tools::find(tool).ok_or_else(gone)
}

fn gone() -> Error {
    Error::Conflict("This does not wait for an answer anymore. Ask for it again.".into())
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use axum::{
        Router,
        extract::{Request, State},
        http::StatusCode,
    };
    use serde_json::json;

    use super::{
        super::{inside::Asked, tests::assistant_with, tools::Level},
        *,
    };

    /// Counts whatever reaches the panel.
    fn counting() -> (Router, Arc<AtomicUsize>) {
        let count = Arc::new(AtomicUsize::new(0));
        let router = Router::new()
            .fallback(async |State(count): State<Arc<AtomicUsize>>, _: Request| {
                count.fetch_add(1, Ordering::SeqCst);
                StatusCode::NO_CONTENT
            })
            .with_state(count.clone());
        (router, count)
    }

    /// Fits every tool that needs more than the name of an app.
    fn input(tool: &Tool) -> Value {
        let schema = tool.schema();
        let mut input = json!({});
        for (name, field) in schema["properties"].as_object().unwrap() {
            input[name] = match field["type"].as_str().unwrap_or("string") {
                "integer" => json!(1),
                "boolean" => json!(true),
                "object" if name == "task" => {
                    json!({ "name": "a", "command": "b", "cron": "0 0 * * *" })
                }
                "object" => json!({ "A": "b" }),
                "array" => json!(["/a"]),
                _ => json!("shop"),
            };
        }
        input
    }

    #[tokio::test]
    async fn nothing_that_asks_first_runs_without_a_person() {
        let (router, count) = counting();
        let assistant = assistant_with(router).await;
        assistant.create_token("t").await.unwrap();
        let mut asked = 0;
        for tool in tools::TOOLS
            .iter()
            .filter(|tool| tool.level == Level::Confirm)
        {
            let input = input(tool);
            let Asked::Waiting(id) = assistant.request(Asker::Token(1), tool, &input).await else {
                panic!("{} did not wait", tool.name);
            };
            asked += 1;
            let decision = assistant.decision(Asker::Token(1), id).await.unwrap();
            assert_eq!(decision, Decision::Pending);
            // Not even code in the panel can skip the question.
            let call = tool.call(&input).unwrap();
            assert!(!assistant.run(Actor::Mcp, tool, &call, None).await.ok);
            assistant.withdraw(id).await.unwrap();
        }
        assert!(asked > 15);
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_request_runs_once_and_only_as_it_was_shown() {
        let (router, count) = counting();
        let assistant = assistant_with(router).await;
        assistant.create_token("Laptop").await.unwrap();
        let tool = tools::find("delete_app").unwrap();
        let input = json!({ "name": "shop" });
        let asker = Asker::Token(1);
        let Asked::Waiting(id) = assistant.request(asker, tool, &input).await else {
            panic!("it did not wait");
        };
        let shown = assistant.approvals().await.unwrap();
        assert_eq!(shown[0].title, "Delete shop");
        assert_eq!(shown[0].program.as_deref(), Some("Laptop"));

        let person = Person(());
        let (first, second) = tokio::join!(
            assistant.confirm(&person, id),
            assistant.confirm(&person, id)
        );
        assert!(first.is_ok() != second.is_ok());
        assert_eq!(count.load(Ordering::SeqCst), 1);
        assert!(assistant.cancel(&person, id).await.is_err());
        assert!(matches!(
            assistant.decided(asker, id).await.unwrap(),
            Decision::Ran(Outcome { ok: true, .. })
        ));
        // Another program cannot ask about it.
        assert!(assistant.decision(Asker::Token(2), id).await.is_err());
    }

    #[tokio::test]
    async fn an_old_or_canceled_request_never_runs() {
        let (router, count) = counting();
        let assistant = assistant_with(router).await;
        assistant.create_token("t").await.unwrap();
        let tool = tools::find("delete_app").unwrap();
        let person = Person(());
        for expired in [true, false] {
            let input = json!({ "name": "shop" });
            let Asked::Waiting(id) = assistant.request(Asker::Token(1), tool, &input).await else {
                panic!("it did not wait");
            };
            if expired {
                sqlx::query("UPDATE approvals SET expires_at = ?")
                    .bind(now() - 1)
                    .execute(&assistant.0.db)
                    .await
                    .unwrap();
            } else {
                assistant.cancel(&person, id).await.unwrap();
            }
            assert!(assistant.confirm(&person, id).await.is_err());
            assert!(assistant.approvals().await.unwrap().is_empty());
        }
        assert_eq!(count.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn only_a_session_makes_a_person() {
        for (actor, allowed) in [
            (None, false),
            (Some(Actor::Assistant), false),
            (Some(Actor::Mcp), false),
            (Some(Actor::Person), true),
        ] {
            let mut request = axum::http::Request::new(());
            if let Some(actor) = actor {
                request.extensions_mut().insert(actor);
            }
            let (mut parts, ()) = request.into_parts();
            let person = Person::from_request_parts(&mut parts, &()).await;
            assert_eq!(person.is_ok(), allowed, "{actor:?}");
        }
    }
}
