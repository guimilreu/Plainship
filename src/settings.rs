//! Settings of the server that hold secrets.

use serde::{Serialize, de::DeserializeOwned};
use sqlx::SqlitePool;

use crate::{
    error::{Error, Result},
    secrets::Secrets,
};

#[derive(Clone)]
pub struct Sealed {
    db: SqlitePool,
    secrets: Secrets,
}

impl Sealed {
    pub fn new(db: SqlitePool, secrets: Secrets) -> Self {
        Self { db, secrets }
    }

    pub async fn get<T: DeserializeOwned>(&self, key: &str) -> Result<Option<T>> {
        let stored: Option<Vec<u8>> =
            sqlx::query_scalar("SELECT value FROM sealed_settings WHERE key = ?")
                .bind(key)
                .fetch_optional(&self.db)
                .await?;
        let Some(stored) = stored else {
            return Ok(None);
        };
        let text = self.secrets.decrypt(&context(key), &stored)?;
        serde_json::from_str(&text)
            .map(Some)
            .map_err(|err| Error::Internal(format!("The stored {key} settings are damaged: {err}")))
    }

    pub async fn set(&self, key: &str, value: &impl Serialize) -> Result<()> {
        let text = serde_json::to_string(value).map_err(|err| Error::Internal(err.to_string()))?;
        sqlx::query(
            "INSERT INTO sealed_settings (key, value) VALUES (?, ?)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        )
        .bind(key)
        .bind(self.secrets.encrypt(&context(key), &text)?)
        .execute(&self.db)
        .await?;
        Ok(())
    }

    pub async fn remove(&self, key: &str) -> Result<()> {
        sqlx::query("DELETE FROM sealed_settings WHERE key = ?")
            .bind(key)
            .execute(&self.db)
            .await?;
        Ok(())
    }
}

fn context(key: &str) -> String {
    format!("settings/{key}")
}
