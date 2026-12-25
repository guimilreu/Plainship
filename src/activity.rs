//! Remembers what was done, when, by whom, and whether it worked.

use std::net::IpAddr;

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

use crate::{db::now, error::Result};

const KEPT_SECONDS: i64 = 90 * 86_400;
/// Of each one in `Who`, so that a busy assistant does not push out what a
/// person did.
const KEPT_ENTRIES: i64 = 10_000;
/// Anyone can fail to sign in, as often as they like.
const KEPT_VISITS: i64 = 1000;
/// Failed sign-ins from the same address within this time are one entry.
const SAME_VISIT: i64 = 60 * 60;
pub const PAGE: i64 = 50;

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(rename_all = "snake_case")]
pub enum Who {
    Person,
    Assistant,
    Mcp,
    /// The panel by itself, like a backup on a schedule.
    Plainship,
    /// Someone who could not sign in.
    Visitor,
}

/// Its text must not have anything secret in it.
pub struct Entry<'a> {
    pub who: Who,
    pub address: Option<IpAddr>,
    pub app: Option<&'a str>,
    pub text: &'a str,
    pub worked: bool,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct Recorded {
    pub id: i64,
    pub at: i64,
    pub who: Who,
    pub address: Option<String>,
    pub app: Option<String>,
    pub text: String,
    pub worked: bool,
    pub times: i64,
}

#[derive(Default, Deserialize)]
pub struct Filter {
    /// Only older ones than the entry with this id.
    pub before: Option<i64>,
    pub who: Option<Who>,
    pub app: Option<String>,
}

#[derive(Clone)]
pub struct Activity {
    db: SqlitePool,
}

impl Activity {
    pub fn new(db: SqlitePool) -> Self {
        Self { db }
    }

    /// What happened cannot be taken back, so it does not fail when this does.
    pub async fn record(&self, entry: Entry<'_>) {
        if let Err(err) = self.write(&entry, now()).await {
            eprintln!("error: could not record “{}”: {err}", entry.text);
        }
    }

    /// What the panel did by itself.
    pub async fn record_own(&self, app: Option<&str>, text: &str, worked: bool) {
        self.record(Entry {
            who: Who::Plainship,
            address: None,
            app,
            text,
            worked,
        })
        .await;
    }

    async fn write(&self, entry: &Entry<'_>, now: i64) -> Result<()> {
        let address = entry.address.map(|ip| ip.to_canonical().to_string());
        let mut tx = self.db.begin().await?;
        let mut times = 1;
        if entry.who == Who::Visitor {
            let before: Vec<i64> = sqlx::query_scalar(
                "DELETE FROM activity WHERE who = ? AND address IS ? AND text = ? AND at > ?
                 RETURNING times",
            )
            .bind(entry.who)
            .bind(&address)
            .bind(entry.text)
            .bind(now - SAME_VISIT)
            .fetch_all(&mut *tx)
            .await?;
            times += before.iter().sum::<i64>();
        }
        sqlx::query(
            "INSERT INTO activity (at, who, address, app, text, worked, times)
             VALUES (?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(now)
        .bind(entry.who)
        .bind(address)
        .bind(entry.app)
        .bind(entry.text)
        .bind(entry.worked)
        .bind(times)
        .execute(&mut *tx)
        .await?;
        let kept = match entry.who {
            Who::Visitor => KEPT_VISITS,
            _ => KEPT_ENTRIES,
        };
        sqlx::query(
            "DELETE FROM activity WHERE at < ?1 OR (who = ?2 AND id <=
               (SELECT id FROM activity WHERE who = ?2 ORDER BY id DESC LIMIT 1 OFFSET ?3))",
        )
        .bind(now - KEPT_SECONDS)
        .bind(entry.who)
        .bind(kept)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The latest entries, from the newest.
    pub async fn list(&self, filter: &Filter) -> Result<Vec<Recorded>> {
        Ok(sqlx::query_as(
            "SELECT * FROM activity WHERE at >= ?1 AND (?2 IS NULL OR id < ?2)
             AND (?3 IS NULL OR who = ?3) AND (?4 IS NULL OR app = ?4)
             ORDER BY id DESC LIMIT ?5",
        )
        .bind(now() - KEPT_SECONDS)
        .bind(filter.before)
        .bind(filter.who)
        .bind(&filter.app)
        .bind(PAGE)
        .fetch_all(&self.db)
        .await?)
    }

    /// Writes down when another version starts to run, whoever installed it.
    pub async fn note_version(&self, current: &str) -> Result<()> {
        let before: Option<String> =
            sqlx::query_scalar("SELECT value FROM settings WHERE key = 'last_version'")
                .fetch_optional(&self.db)
                .await?;
        if before.as_deref() == Some(current) {
            return Ok(());
        }
        sqlx::query(
            "INSERT INTO settings (key, value) VALUES ('last_version', ?)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        )
        .bind(current)
        .execute(&self.db)
        .await?;
        let text = match before {
            Some(before) => format!("Went from Plainship {before} to {current}"),
            None => {
                let users: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
                    .fetch_one(&self.db)
                    .await?;
                if users == 0 {
                    return Ok(());
                }
                // The version before did not write down its number.
                format!("Upgraded to Plainship {current}")
            }
        };
        self.record_own(None, &text, true).await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_pool;

    fn entry(who: Who, text: &str) -> Entry<'_> {
        Entry {
            who,
            address: Some([192, 0, 2, 1].into()),
            app: None,
            text,
            worked: who != Who::Visitor,
        }
    }

    #[tokio::test]
    async fn entries_are_found_by_who_and_app_and_in_pages() {
        let activity = Activity::new(test_pool().await);
        for number in 0..PAGE + 5 {
            let text = format!("Did {number}");
            activity.record(entry(Who::Person, &text)).await;
        }
        activity
            .record_own(Some("shop"), "Backed up shop", false)
            .await;

        let newest = activity.list(&Filter::default()).await.unwrap();
        assert_eq!(newest.len() as i64, PAGE);
        assert_eq!(newest[0].text, "Backed up shop");
        assert!(!newest[0].worked);
        assert_eq!(newest[1].address.as_deref(), Some("192.0.2.1"));
        let before = newest.last().map(|entry| entry.id);
        let older = Filter {
            before,
            ..Filter::default()
        };
        assert_eq!(activity.list(&older).await.unwrap().len(), 6);

        for filter in [
            Filter {
                who: Some(Who::Plainship),
                ..Filter::default()
            },
            Filter {
                app: Some("shop".into()),
                ..Filter::default()
            },
        ] {
            assert_eq!(activity.list(&filter).await.unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn nobody_can_fill_the_disk_or_hide_what_others_did() {
        let activity = Activity::new(test_pool().await);
        let time = now();
        let done = entry(Who::Person, "Restarted shop");
        activity.write(&done, time).await.unwrap();
        let mut guess = entry(Who::Visitor, "Tried to sign in");
        for _ in 0..3 {
            activity.write(&guess, time).await.unwrap();
        }
        let entries = activity.list(&Filter::default()).await.unwrap();
        assert_eq!((entries.len(), entries[0].times), (2, 3));

        for number in 0..KEPT_VISITS as u32 + 20 {
            guess.address = Some(std::net::Ipv4Addr::from_bits(number).into());
            activity.write(&guess, time).await.unwrap();
        }
        let count = |who| {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM activity WHERE who = ?")
                .bind(who)
                .fetch_one(&activity.db)
        };
        assert_eq!(count(Who::Visitor).await.unwrap(), KEPT_VISITS);
        assert_eq!(count(Who::Person).await.unwrap(), 1);

        let later = time + KEPT_SECONDS + 1;
        activity.write(&done, later).await.unwrap();
        assert_eq!(count(Who::Visitor).await.unwrap(), 0);
        assert_eq!(count(Who::Person).await.unwrap(), 1);
    }

    #[tokio::test]
    async fn another_version_is_noticed_once() {
        let activity = Activity::new(test_pool().await);
        for version in ["1.1.0", "1.1.0", "1.2.0", "1.2.0"] {
            activity.note_version(version).await.unwrap();
        }
        let entries = activity.list(&Filter::default()).await.unwrap();
        let texts: Vec<_> = entries.iter().map(|entry| &entry.text).collect();
        assert_eq!(texts, ["Went from Plainship 1.1.0 to 1.2.0"]);
    }
}
