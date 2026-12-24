//! Remembers when each app changed state, to go back to any moment.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use serde::Serialize;
use sqlx::SqlitePool;

use crate::{
    error::Result,
    monitor::{AppStatus, State},
};

const KEPT_SECONDS: i64 = 90 * 86_400;
/// For an app that crashes again and again.
const KEPT_EVENTS: i64 = 5_000;
const PAGE: i64 = 200;
const MAX_TROUBLES: i64 = 1000;

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct Event {
    #[serde(skip)]
    pub app_id: i64,
    pub at: i64,
    pub state: State,
    pub up: bool,
    pub reason: Option<String>,
}

#[derive(Clone)]
pub struct History {
    db: SqlitePool,
    last: Arc<Mutex<HashMap<i64, Event>>>,
}

impl History {
    pub async fn open(db: SqlitePool) -> Result<Self> {
        let history = Self {
            db,
            last: Arc::default(),
        };
        let last = history.at(i64::MAX).await?;
        *history.last.lock().unwrap() = last;
        Ok(history)
    }

    /// Writes down what changed since the last time.
    pub async fn record(&self, apps: &[AppStatus], now: i64) -> Result<()> {
        for app in apps {
            let event = Event {
                app_id: app.id,
                at: now,
                state: app.state,
                up: app.up,
                reason: app.reason.clone(),
            };
            let known = self.last.lock().unwrap().get(&app.id).is_some_and(|last| {
                // How high the usage is changes all the time.
                let same_reason = last.reason == event.reason || app.state == State::HighUsage;
                last.state == event.state && last.up == event.up && same_reason
            });
            if known {
                continue;
            }
            sqlx::query("INSERT OR REPLACE INTO states VALUES (?, ?, ?, ?, ?)")
                .bind(event.app_id)
                .bind(event.at)
                .bind(event.state)
                .bind(event.up)
                .bind(&event.reason)
                .execute(&self.db)
                .await?;
            // The last one before the limit still says how the period begins.
            sqlx::query(
                "DELETE FROM states WHERE app_id = ?1 AND at < max(
                   ifnull((SELECT max(at) FROM states WHERE app_id = ?1 AND at < ?2), 0),
                   ifnull((SELECT at FROM states WHERE app_id = ?1
                           ORDER BY at DESC LIMIT 1 OFFSET ?3), 0))",
            )
            .bind(app.id)
            .bind(now - KEPT_SECONDS)
            .bind(KEPT_EVENTS)
            .execute(&self.db)
            .await?;
            self.last.lock().unwrap().insert(app.id, event);
        }
        Ok(())
    }

    /// The state of every app at a moment.
    pub async fn at(&self, at: i64) -> Result<HashMap<i64, Event>> {
        // SQLite takes the other columns from the row that has the maximum.
        let events: Vec<Event> = sqlx::query_as(
            "SELECT app_id, max(at) AS at, state, up, reason FROM states
             WHERE at <= ? GROUP BY app_id",
        )
        .bind(at)
        .fetch_all(&self.db)
        .await?;
        Ok(events.into_iter().map(|e| (e.app_id, e)).collect())
    }

    /// The latest changes of an app until a moment, from the newest.
    pub async fn events(&self, app_id: i64, until: i64) -> Result<Vec<Event>> {
        let mut events: Vec<Event> = sqlx::query_as(
            "SELECT * FROM states WHERE app_id = ? AND at <= ? ORDER BY at DESC LIMIT ?",
        )
        .bind(app_id)
        .bind(until)
        .bind(PAGE)
        .fetch_all(&self.db)
        .await?;
        // An app that is down, and then up but not yet trusted, crashed once.
        events.reverse();
        events.dedup_by(|next, event| next.state == event.state && next.reason == event.reason);
        events.reverse();
        Ok(events)
    }

    /// When something went wrong in any app, from the oldest.
    pub async fn troubles(&self, from: i64, to: i64) -> Result<Vec<Event>> {
        let mut events: Vec<Event> = sqlx::query_as(
            "SELECT * FROM states WHERE at >= ? AND at < ? AND state IN ('crashed', 'deploy_failed')
             ORDER BY at DESC LIMIT ?",
        )
        .bind(from)
        .bind(to)
        .bind(MAX_TROUBLES)
        .fetch_all(&self.db)
        .await?;
        events.reverse();
        Ok(events)
    }

    pub async fn forget(&self, app_id: i64) -> Result<()> {
        sqlx::query("DELETE FROM states WHERE app_id = ?")
            .bind(app_id)
            .execute(&self.db)
            .await?;
        self.last.lock().unwrap().remove(&app_id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{db::test_store, monitor::status};

    #[tokio::test]
    async fn only_changes_are_written_and_any_moment_can_be_seen() {
        let db = test_store("metrics").await;
        let history = History::open(db.clone()).await.unwrap();
        let day = 86_400;
        for (at, state, reason) in [
            (100, State::Running, None),
            (105, State::Running, None),
            (110, State::HighUsage, Some("It uses 91%.")),
            (120, State::HighUsage, Some("It uses 95%.")),
            (130, State::Crashed, Some("It ran out of memory.")),
        ] {
            let apps = [status(1, state, reason)];
            history.record(&apps, at).await.unwrap();
        }
        let events = history.events(1, 1000).await.unwrap();
        let times: Vec<_> = events.iter().map(|event| event.at).collect();
        assert_eq!(times, [130, 110, 100]);
        assert_eq!(history.at(129).await.unwrap()[&1].state, State::HighUsage);
        assert!(history.at(99).await.unwrap().is_empty());

        let troubles = history.troubles(120, 131).await.unwrap();
        assert_eq!(troubles.len(), 1);

        // After a restart it still knows the last state.
        let history = History::open(db).await.unwrap();
        let crashed = [status(1, State::Crashed, Some("It ran out of memory."))];
        history.record(&crashed, 200).await.unwrap();
        assert_eq!(history.events(1, 1000).await.unwrap().len(), 3);

        let mut back_up = status(1, State::Crashed, Some("It ran out of memory."));
        back_up.up = !back_up.up;
        history.record(&[back_up], 210).await.unwrap();
        let events = history.events(1, 1000).await.unwrap();
        assert_eq!((events.len(), events[0].at), (3, 130));

        let running = [status(1, State::Running, None)];
        history.record(&running, 131 + 90 * day).await.unwrap();
        let events = history.events(1, i64::MAX).await.unwrap();
        let states: Vec<_> = events.iter().map(|event| event.state).collect();
        assert_eq!(states, [State::Running, State::Crashed]);
    }
}
