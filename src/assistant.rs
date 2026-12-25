//! The assistant: a model that the person brings, with the panel's own API as
//! its tools.
//!
//! What it reads can come from anybody, like the logs of an app. So no text can
//! give it more than what `tools` allows, and what cannot be taken back only
//! runs through `approvals`.

pub mod access;
pub mod approvals;
pub mod chat;
pub mod inside;
mod prices;
pub mod provider;
mod redact;
pub mod tools;
mod wire;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, OnceLock},
};

use axum::{
    Router,
    routing::{MethodRouter, any_service},
};
use reqwest::Client;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;

use self::{
    chat::{Live, News},
    provider::{Connection, Model, PROVIDERS},
    wire::Usage,
};
use crate::{
    apps::Apps,
    db::now,
    error::{Error, Result},
    secrets::Secrets,
    settings::Sealed,
};

const SETTINGS: &str = "assistant";

#[derive(Clone)]
pub struct Assistant(Arc<Inner>);

struct Inner {
    db: SqlitePool,
    secrets: Secrets,
    sealed: Sealed,
    apps: Apps,
    http: Client,
    /// The panel itself. It comes later, because the panel has the assistant.
    router: OnceLock<MethodRouter>,
    approvals_changed: watch::Sender<()>,
    /// The conversations with an answer in progress.
    live: Mutex<HashMap<i64, Live>>,
    news: broadcast::Sender<(i64, News)>,
    closing: CancellationToken,
}

impl Assistant {
    pub async fn open(
        db: SqlitePool,
        secrets: Secrets,
        sealed: Sealed,
        apps: Apps,
        closing: CancellationToken,
    ) -> Result<Self> {
        let assistant = Self(Arc::new(Inner {
            db,
            secrets,
            sealed,
            apps,
            http: provider::client()?,
            router: OnceLock::new(),
            approvals_changed: watch::Sender::new(()),
            live: Mutex::default(),
            news: broadcast::Sender::new(1024),
            closing,
        }));
        assistant.forget_approvals().await?;
        Ok(assistant)
    }

    /// Tells it where to send its requests.
    pub fn connect(&self, router: Router) {
        // `MethodRouter` can be called without the traits of another library.
        let _ = self.0.router.set(any_service(router));
    }

    fn seal(&self, context: &str, value: &impl Serialize) -> Result<Vec<u8>> {
        let text = serde_json::to_string(value).map_err(|err| Error::Internal(err.to_string()))?;
        self.0
            .secrets
            .encrypt(&format!("assistant/{context}"), &text)
    }

    fn open_sealed<T: DeserializeOwned>(&self, context: &str, stored: &[u8]) -> Result<T> {
        let text = self
            .0
            .secrets
            .decrypt(&format!("assistant/{context}"), stored)?;
        serde_json::from_str(&text).map_err(|err| Error::Internal(err.to_string()))
    }

    async fn connection(&self) -> Result<Option<Connection>> {
        self.0.sealed.get(SETTINGS).await
    }

    /// Everything about the settings except the key.
    pub async fn settings(&self) -> Result<Value> {
        let providers: Vec<_> = PROVIDERS
            .iter()
            .map(|provider| json!({ "id": provider.id, "name": provider.name, "keys": provider.keys }))
            .collect();
        let connection = self.connection().await?.map(|connection| {
            json!({
                "provider": connection.provider,
                "address": connection.address,
                "has_key": connection.key.is_some(),
                "model": connection.model,
                "limit": connection.limit,
                "price": connection.price(),
                "own_price": prices::price(&connection.provider, &connection.model).is_none(),
            })
        });
        let (input, output, cost, unpriced): (i64, i64, f64, i64) = sqlx::query_as(
            "SELECT coalesce(sum(input_tokens), 0), coalesce(sum(output_tokens), 0),
                    coalesce(sum(cost), 0.0), coalesce(sum(unpriced), 0)
             FROM assistant_usage WHERE month = strftime('%Y-%m', ?, 'unixepoch')",
        )
        .bind(now())
        .fetch_one(&self.0.db)
        .await?;
        Ok(json!({
            "providers": providers,
            "connection": connection,
            "prices_checked": prices::CHECKED,
            "month": {
                "input_tokens": input,
                "output_tokens": output,
                "cost": cost,
                "unpriced": unpriced,
            },
        }))
    }

    pub async fn set_connection(&self, connection: Connection) -> Result<()> {
        let connection = self.complete(connection).await?;
        if connection.model.trim().is_empty() {
            return Err(Error::Invalid("Choose a model.".into()));
        }
        if connection.limit.is_some() && connection.price().is_none() {
            return Err(Error::Invalid(
                "Plainship does not know what this model costs. Type its price, or remove the \
                 monthly limit."
                    .into(),
            ));
        }
        self.0.sealed.set(SETTINGS, &connection).await
    }

    pub async fn forget_connection(&self) -> Result<()> {
        self.stop_all();
        self.0.sealed.remove(SETTINGS).await
    }

    pub async fn models(&self, connection: Connection) -> Result<Vec<Model>> {
        self.complete(connection).await?.models(&self.0.http).await
    }

    /// The browser never has the key, so it leaves it out when it stays.
    async fn complete(&self, mut connection: Connection) -> Result<Connection> {
        if connection
            .key
            .as_ref()
            .is_none_or(|key| key.trim().is_empty())
            && let Some(saved) = self.connection().await?
        {
            let mut place = Connection {
                key: saved.key.clone(),
                ..connection.clone()
            };
            // Compares the address as it is stored.
            if place.validate().is_ok() && place.same_place(&saved) {
                connection.key = saved.key;
            }
        }
        connection.validate()?;
        Ok(connection)
    }

    /// Whether the next call, with about this many tokens to read, still fits
    /// in what the person allows for a month.
    async fn check_limit(&self, connection: &Connection, tokens: i64) -> Result<()> {
        let Some(limit) = connection.limit else {
            return Ok(());
        };
        let price = connection.price().ok_or_else(|| {
            Error::Invalid(
                "The price of this model is not known, so the monthly limit cannot be kept. Type \
                 the price in Settings."
                    .into(),
            )
        })?;
        let spent: f64 = sqlx::query_scalar(
            "SELECT coalesce(sum(cost), 0.0) FROM assistant_usage
             WHERE month = strftime('%Y-%m', ?, 'unixepoch')",
        )
        .bind(now())
        .fetch_one(&self.0.db)
        .await?;
        let next = price.of(&Usage {
            input: tokens,
            ..Usage::default()
        });
        if spent + next > limit || spent >= limit {
            return Err(Error::Invalid(format!(
                "This would go over your limit of ${limit:.2} for this month. You can change it in \
                 Settings."
            )));
        }
        Ok(())
    }

    async fn count(&self, connection: &Connection, usage: &Usage) -> Result<()> {
        let cost = usage
            .cost
            .or_else(|| connection.price().map(|price| price.of(usage)));
        sqlx::query(
            "INSERT INTO assistant_usage
                 (month, provider, model, input_tokens, output_tokens, cost, unpriced)
             VALUES (strftime('%Y-%m', ?, 'unixepoch'), ?, ?, ?, ?, ?, ?)
             ON CONFLICT (month, provider, model) DO UPDATE SET
                 input_tokens = input_tokens + excluded.input_tokens,
                 output_tokens = output_tokens + excluded.output_tokens,
                 cost = cost + excluded.cost,
                 unpriced = unpriced + excluded.unpriced",
        )
        .bind(now())
        .bind(&connection.provider)
        .bind(&connection.model)
        .bind(usage.input + usage.cached + usage.written)
        .bind(usage.output)
        .bind(cost.unwrap_or_default())
        .bind(i64::from(cost.is_none()))
        .execute(&self.0.db)
        .await?;
        Ok(())
    }
}

#[cfg(test)]
pub mod tests {
    use super::{prices::Price, provider::tests::connection, *};
    use crate::{db::test_pool, docker::Engine, github::GitHub, journal::Journals, proxy::Proxy};

    pub async fn assistant() -> Assistant {
        assistant_with(Router::new()).await
    }

    pub async fn assistant_with(router: Router) -> Assistant {
        let db = test_pool().await;
        let engine = Engine::unreachable();
        let dir = std::env::temp_dir().join("plainship-assistant-test");
        let proxy = Proxy::new(db.clone(), engine.clone(), (80, 443), dir.clone());
        let sealed = Sealed::new(db.clone(), Secrets::test());
        let apps = Apps::new(
            db.clone(),
            engine,
            Secrets::test(),
            proxy,
            GitHub::new(sealed.clone()).unwrap(),
            Journals::open(dir).unwrap(),
        )
        .unwrap();
        let closing = CancellationToken::new();
        let assistant = Assistant::open(db, Secrets::test(), sealed, apps, closing)
            .await
            .unwrap();
        assistant.connect(router);
        assistant
    }

    #[tokio::test]
    async fn the_key_stays_here_and_only_goes_to_its_own_place() {
        let assistant = assistant().await;
        let place = |address: &str| connection("other", Some(address.into()));
        assistant
            .set_connection(place("http://127.0.0.1:1/v1/"))
            .await
            .unwrap();
        let settings = assistant.settings().await.unwrap().to_string();
        assert!(!settings.contains("test-key"), "{settings}");
        assert!(settings.contains(r#""has_key":true"#), "{settings}");

        let without_key = |address: &str| Connection {
            key: None,
            ..place(address)
        };
        let same = assistant.complete(without_key("http://127.0.0.1:1/v1"));
        assert_eq!(same.await.unwrap().key.as_deref(), Some("test-key"));
        let other = assistant.complete(without_key("https://other.example.com"));
        assert_eq!(other.await.unwrap().key, None);
        let known = Connection {
            key: None,
            ..connection("openai", None)
        };
        assert!(assistant.complete(known).await.is_err());
        // It also hides the key in what it reads.
        let clean = assistant.redactor().await.unwrap().text("a test-key b");
        assert_eq!(clean, "a [hidden] b");
    }

    #[tokio::test]
    async fn the_monthly_limit_counts_every_call() {
        let assistant = assistant().await;
        let mut connection = connection("other", Some("http://127.0.0.1:1".into()));
        connection.limit = Some(1.0);
        assert!(assistant.set_connection(connection.clone()).await.is_err());
        connection.price = Some(Price {
            input: 1.0,
            cached: 1.0,
            output: 10.0,
        });
        assistant.set_connection(connection.clone()).await.unwrap();
        assistant.check_limit(&connection, 1000).await.unwrap();
        assert!(assistant.check_limit(&connection, 1_100_000).await.is_err());
        let usage = Usage {
            output: 60_000,
            ..Usage::default()
        };
        assistant.count(&connection, &usage).await.unwrap();
        assistant.check_limit(&connection, 1000).await.unwrap();
        assistant.count(&connection, &usage).await.unwrap();
        assert!(assistant.check_limit(&connection, 0).await.is_err());

        connection.price = None;
        assert!(assistant.check_limit(&connection, 0).await.is_err());
        connection.limit = None;
        assistant.count(&connection, &usage).await.unwrap();
        let settings = assistant.settings().await.unwrap();
        assert_eq!(settings["month"]["unpriced"], 1);
        assert_eq!(settings["month"]["output_tokens"], 180_000);
    }
}
