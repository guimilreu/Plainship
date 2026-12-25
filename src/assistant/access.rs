//! Tokens for programs that use the panel through MCP. Without any, there is no
//! MCP.

use std::{
    collections::HashMap,
    hash::Hash,
    sync::Mutex,
    time::{Duration, Instant},
};

use serde::Serialize;

use super::Assistant;
use crate::{
    auth::{hash, token},
    db::now,
    error::{Error, Result},
};

const MAX_TOKENS: i64 = 20;
const START: &str = "plainship_";

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct Token {
    pub id: i64,
    pub name: String,
    created_at: i64,
    last_used_at: Option<i64>,
}

impl Assistant {
    pub async fn tokens(&self) -> Result<Vec<Token>> {
        let tokens = sqlx::query_as(
            "SELECT id, name, created_at, last_used_at FROM access_tokens ORDER BY id DESC",
        );
        Ok(tokens.fetch_all(&self.0.db).await?)
    }

    /// Returns the token, which nobody can see again.
    pub async fn create_token(&self, name: &str) -> Result<String> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 60 {
            return Err(Error::Invalid(
                "Give it a name with up to 60 letters, like the program that uses it.".into(),
            ));
        }
        let token = format!("{START}{}", token()?);
        let created = sqlx::query(
            "INSERT INTO access_tokens (name, token_hash, created_at)
             SELECT ?, ?, ? WHERE (SELECT count(*) FROM access_tokens) < ?",
        )
        .bind(name)
        .bind(hash(&token).as_slice())
        .bind(now())
        .bind(MAX_TOKENS)
        .execute(&self.0.db)
        .await?;
        if created.rows_affected() == 0 {
            return Err(Error::Conflict(
                "There are too many. Remove one that is not used anymore.".into(),
            ));
        }
        Ok(token)
    }

    pub async fn remove_token(&self, id: i64) -> Result<()> {
        let removed = sqlx::query("DELETE FROM access_tokens WHERE id = ?")
            .bind(id)
            .execute(&self.0.db)
            .await?;
        self.0.approvals_changed.send_replace(());
        if removed.rows_affected() == 0 {
            return Err(Error::NotFound("There is no such access.".into()));
        }
        Ok(())
    }

    pub async fn has_tokens(&self) -> Result<bool> {
        let exists = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM access_tokens)");
        Ok(exists.fetch_one(&self.0.db).await?)
    }

    /// Finds whose token it is.
    pub async fn verify(&self, token: &str) -> Result<Option<i64>> {
        if !token.starts_with(START) {
            return Ok(None);
        }
        let id: Option<i64> =
            sqlx::query_scalar("SELECT id FROM access_tokens WHERE token_hash = ?")
                .bind(hash(token).as_slice())
                .fetch_optional(&self.0.db)
                .await?;
        if let Some(id) = id {
            // A minute is exact enough, and saves a write for each request.
            sqlx::query(
                "UPDATE access_tokens SET last_used_at = ?1
                 WHERE id = ?2 AND coalesce(last_used_at, 0) < ?1 - 60",
            )
            .bind(now())
            .bind(id)
            .execute(&self.0.db)
            .await?;
        }
        Ok(id)
    }
}

/// Lets each one do something a few times in a minute.
pub struct Limiter<K> {
    allowed: u32,
    seen: Mutex<HashMap<K, (u32, Instant)>>,
}

impl<K: Eq + Hash> Limiter<K> {
    pub fn new(allowed: u32) -> Self {
        Self {
            allowed,
            seen: Mutex::default(),
        }
    }

    pub fn check(&self, who: K) -> Result<()> {
        let mut seen = self.seen.lock().unwrap();
        seen.retain(|_, (_, since)| since.elapsed() < Duration::from_secs(60));
        let (count, _) = seen.entry(who).or_insert((0, Instant::now()));
        *count += 1;
        if *count > self.allowed {
            return Err(Error::TooManyAttempts);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assistant::tests::assistant;

    #[tokio::test]
    async fn a_token_works_until_it_is_removed_and_is_never_stored() {
        let assistant = assistant().await;
        assert!(!assistant.has_tokens().await.unwrap());
        let token = assistant.create_token(" Laptop ").await.unwrap();
        let listed = assistant.tokens().await.unwrap();
        assert_eq!(listed[0].name, "Laptop");
        assert!(!serde_json::to_string(&listed).unwrap().contains(&token));
        assert_eq!(assistant.verify(&token).await.unwrap(), Some(listed[0].id));
        assert!(assistant.tokens().await.unwrap()[0].last_used_at.is_some());
        assert_eq!(assistant.verify("plainship_x").await.unwrap(), None);
        assistant.remove_token(listed[0].id).await.unwrap();
        assert_eq!(assistant.verify(&token).await.unwrap(), None);
    }

    #[test]
    fn a_program_in_a_loop_is_slowed_down() {
        let limiter = Limiter::new(2);
        assert!(limiter.check(1).is_ok());
        assert!(limiter.check(1).is_ok());
        assert!(limiter.check(1).is_err());
        assert!(limiter.check(2).is_ok());
    }
}
