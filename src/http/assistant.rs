//! The assistant, for people. Every route here refuses the assistant itself and
//! MCP clients, so none of them can change their own limits.

use std::{collections::VecDeque, convert::Infallible, sync::Arc};

use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    middleware,
    response::{
        Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{delete, get, post},
};
use futures_util::{Stream, StreamExt, stream};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use super::{Panel, account::Session, apps::to_event, over};
use crate::{
    assistant::{
        access::Token,
        approvals::{Approval, Person},
        chat::{Listed, News, Said},
        inside::Outcome,
        provider::{Connection, Model},
    },
    error::Result,
};

/// Everything under `/api/assistant`.
pub fn routes() -> Router<Arc<Panel>> {
    Router::new()
        .route(
            "/api/assistant",
            get(settings).put(set_settings).delete(forget_settings),
        )
        .route("/api/assistant/models", post(models))
        .route(
            "/api/assistant/conversations",
            get(conversations).post(start),
        )
        .route("/api/assistant/conversations/{id}", delete(remove))
        .route("/api/assistant/conversations/{id}/live", get(live))
        .route("/api/assistant/conversations/{id}/messages", post(say))
        .route("/api/assistant/conversations/{id}/stop", post(stop))
        .route("/api/assistant/approvals", get(approvals))
        .route("/api/assistant/approvals/{id}/confirm", post(confirm))
        .route("/api/assistant/approvals/{id}/cancel", post(cancel))
        .route("/api/assistant/tokens", get(tokens).post(create_token))
        .route("/api/assistant/tokens/{id}", delete(remove_token))
        .route_layer(middleware::from_fn(only_people))
}

async fn only_people(
    _: Person,
    request: axum::extract::Request,
    next: middleware::Next,
) -> Response {
    next.run(request).await
}

async fn settings(State(panel): State<Arc<Panel>>) -> Result<Json<Value>> {
    Ok(Json(panel.assistant.settings().await?))
}

async fn set_settings(
    State(panel): State<Arc<Panel>>,
    Json(connection): Json<Connection>,
) -> Result<StatusCode> {
    panel.assistant.set_connection(connection).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn forget_settings(State(panel): State<Arc<Panel>>) -> Result<StatusCode> {
    panel.assistant.forget_connection().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Asks the provider which models it has. It also shows whether a key works
/// before it is saved.
async fn models(
    State(panel): State<Arc<Panel>>,
    Json(connection): Json<Connection>,
) -> Result<Json<Vec<Model>>> {
    Ok(Json(panel.assistant.models(connection).await?))
}

async fn conversations(State(panel): State<Arc<Panel>>) -> Result<Json<Vec<Listed>>> {
    Ok(Json(panel.assistant.conversations().await?))
}

/// Answers `{ "id" }`, or `{ "looks_secret": true }` when nothing was sent.
async fn start(State(panel): State<Arc<Panel>>, Json(said): Json<Said>) -> Result<Json<Value>> {
    if said.needs_a_look() {
        return Ok(Json(json!({ "looks_secret": true })));
    }
    let id = panel.assistant.start(&said).await?;
    Ok(Json(json!({ "id": id })))
}

async fn say(
    State(panel): State<Arc<Panel>>,
    Path(id): Path<i64>,
    Json(said): Json<Said>,
) -> Result<Json<Value>> {
    if said.needs_a_look() {
        return Ok(Json(json!({ "looks_secret": true })));
    }
    panel.assistant.say(id, &said).await?;
    Ok(Json(json!({ "id": id })))
}

async fn stop(State(panel): State<Arc<Panel>>, Path(id): Path<i64>) -> StatusCode {
    panel.assistant.stop(id).await;
    StatusCode::NO_CONTENT
}

async fn remove(State(panel): State<Arc<Panel>>, Path(id): Path<i64>) -> Result<StatusCode> {
    panel.assistant.remove_conversation(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Sends the whole conversation, and then what changes in it.
async fn live(
    State(panel): State<Arc<Panel>>,
    Path(id): Path<i64>,
    Session(session): Session,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let named = |name: &str, value: &Value| to_event(value).event(name);
    let whole = move |snapshot| named("conversation", &json!(snapshot));
    let (snapshot, news) = panel.assistant.follow(id).await?;
    let state = (panel.clone(), news, VecDeque::from([whole(snapshot)]));
    let events = stream::unfold(state, move |(panel, mut news, mut ready)| async move {
        loop {
            if let Some(event) = ready.pop_front() {
                return Some((Ok(event), (panel, news, ready)));
            }
            match news.recv().await {
                Ok((of, _)) if of != id => {}
                Ok((_, News::Words(words))) => ready.push_back(named("words", &words.into())),
                Ok((_, News::Item(item))) => ready.push_back(named("item", &item)),
                Ok((_, News::Activity(activity))) => {
                    ready.push_back(named("activity", &json!(activity)));
                }
                // This browser was too slow, so it starts again from what is
                // true now.
                Err(RecvError::Lagged(_)) => {
                    let snapshot;
                    (snapshot, news) = panel.assistant.follow(id).await.ok()?;
                    ready.push_back(whole(snapshot));
                }
                Err(RecvError::Closed) => return None,
            }
        }
    });
    let events = events.take_until(Box::pin(over(panel, session)));
    Ok(Sse::new(events).keep_alive(KeepAlive::default()))
}

async fn approvals(State(panel): State<Arc<Panel>>) -> Result<Json<Vec<Approval>>> {
    Ok(Json(panel.assistant.approvals().await?))
}

async fn confirm(
    State(panel): State<Arc<Panel>>,
    person: Person,
    Path(id): Path<i64>,
) -> Result<Json<Outcome>> {
    Ok(Json(panel.assistant.confirm(&person, id).await?))
}

async fn cancel(
    State(panel): State<Arc<Panel>>,
    person: Person,
    Path(id): Path<i64>,
) -> Result<StatusCode> {
    panel.assistant.cancel(&person, id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct NewToken {
    name: String,
}

async fn tokens(State(panel): State<Arc<Panel>>) -> Result<Json<Vec<Token>>> {
    Ok(Json(panel.assistant.tokens().await?))
}

/// The only answer that ever has the token in it.
async fn create_token(
    State(panel): State<Arc<Panel>>,
    Json(new): Json<NewToken>,
) -> Result<(StatusCode, Json<Value>)> {
    let token = panel.assistant.create_token(&new.name).await?;
    Ok((StatusCode::CREATED, Json(json!({ "token": token }))))
}

async fn remove_token(State(panel): State<Arc<Panel>>, Path(id): Path<i64>) -> Result<StatusCode> {
    panel.assistant.remove_token(id).await?;
    Ok(StatusCode::NO_CONTENT)
}
