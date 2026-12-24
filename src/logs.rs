//! Keeps what the apps write, so that it survives their containers.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tokio::{
    sync::{Notify, mpsc, watch},
    task::JoinHandle,
    time::{MissedTickBehavior, interval, sleep},
};

use crate::{
    builder::without_colors,
    db::now,
    docker::{Engine, Listed},
    error::{Error, Result},
    settings::Sealed,
};

const SETTINGS: &str = "logs";
const PAGE: i64 = 500;
/// How often to look for containers that no event told about.
const LOOK: Duration = Duration::from_secs(15);
const SOON: Duration = Duration::from_secs(1);
/// Lines are stored together, because each write reaches the disk.
const FLUSH: Duration = Duration::from_millis(200);
/// How many lines wait in memory, and then in a transaction.
const BATCH: usize = 1_000;
const CLEAN: Duration = Duration::from_secs(15);
const REMOVED_AT_ONCE: i64 = 20_000;
/// How many times that happens before looking for the heaviest app again.
const HEAVIEST_FOR: usize = 5;
const MAX_LINE: usize = 16 * 1024;
const SECOND: i64 = 1_000_000_000;

/// How much of the logs to keep. Whatever comes first.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Retention {
    pub days: i64,
    pub megabytes: i64,
}

impl Default for Retention {
    fn default() -> Self {
        Self {
            days: 14,
            megabytes: 500,
        }
    }
}

impl Retention {
    fn validate(&self) -> Result<()> {
        if !(1..=365).contains(&self.days) {
            return Err(Error::Invalid("Keep logs for 1 to 365 days.".into()));
        }
        if !(50..=100_000).contains(&self.megabytes) {
            return Err(Error::Invalid(
                "Use from 50 MB to 100 GB for the logs.".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct Line {
    pub id: i64,
    /// Milliseconds since the Unix epoch.
    pub at: i64,
    pub deploy_id: i64,
    pub error: bool,
    pub text: String,
}

struct NewLine {
    container: Arc<str>,
    app_id: i64,
    deploy_id: i64,
    at: i64,
    error: bool,
    text: String,
}

struct Reader {
    /// Returns the time of the last line.
    task: JoinHandle<i64>,
    since: i64,
    /// Whether the container was running when this began.
    running: bool,
}

#[derive(Serialize)]
pub struct Page {
    pub lines: Vec<Line>,
    /// The last line of all, also when it does not match. What comes after it
    /// is new.
    newest: i64,
}

#[derive(Deserialize)]
pub struct Search {
    #[serde(default)]
    pub query: String,
    /// Only lines before this one, to get the page before a page.
    pub before: Option<i64>,
    /// Only lines until this moment, in seconds.
    pub until: Option<i64>,
}

#[derive(Clone)]
pub struct Logs {
    db: SqlitePool,
    sealed: Sealed,
    retention: Arc<Mutex<Retention>>,
    /// Changes when there are new lines.
    stored: Arc<watch::Sender<()>>,
}

impl Logs {
    pub async fn open(db: SqlitePool, sealed: Sealed) -> Result<Self> {
        let retention = sealed.get(SETTINGS).await?.unwrap_or_default();
        Ok(Self {
            db,
            sealed,
            retention: Arc::new(Mutex::new(retention)),
            stored: Arc::default(),
        })
    }

    pub fn retention(&self) -> Retention {
        self.retention.lock().unwrap().clone()
    }

    pub async fn set_retention(&self, retention: Retention) -> Result<()> {
        retention.validate()?;
        self.sealed.set(SETTINGS, &retention).await?;
        *self.retention.lock().unwrap() = retention;
        self.clean().await
    }

    pub fn stored(&self) -> watch::Receiver<()> {
        self.stored.subscribe()
    }

    /// The last lines that match, from the oldest to the newest.
    pub async fn search(&self, app_id: i64, search: &Search) -> Result<Page> {
        // Asked first, so that a line that comes in the meantime is not missed.
        let newest = sqlx::query_scalar("SELECT coalesce(max(id), 0) FROM logs")
            .fetch_one(&self.db)
            .await?;
        let mut lines: Vec<Line> = sqlx::query_as(
            "SELECT id, at / 1000000 AS at, deploy_id, error, text FROM logs
             WHERE app_id = ?1 AND at < ?2
             AND (?3 IS NULL OR (at, id) < (SELECT at, id FROM logs WHERE id = ?3))
             AND (?4 = '' OR instr(lower(text), ?4) > 0)
             ORDER BY logs.at DESC, logs.id DESC LIMIT ?5",
        )
        .bind(app_id)
        .bind(search.until.map_or(i64::MAX, |until| {
            until.saturating_add(1).saturating_mul(SECOND)
        }))
        .bind(search.before)
        // SQLite only knows the case of these letters.
        .bind(search.query.trim().to_ascii_lowercase())
        .bind(PAGE)
        .fetch_all(&self.db)
        .await?;
        lines.reverse();
        Ok(Page { lines, newest })
    }

    /// The lines that were stored after `id`.
    pub async fn after(&self, app_id: i64, id: i64) -> Result<Vec<Line>> {
        Ok(sqlx::query_as(
            "SELECT id, at / 1000000 AS at, deploy_id, error, text FROM logs
             -- The plus makes SQLite start from the last lines of all, and not
             -- read everything that this app ever wrote.
             WHERE id > ? AND +app_id = ? ORDER BY id LIMIT ?",
        )
        .bind(id)
        .bind(app_id)
        .bind(PAGE)
        .fetch_all(&self.db)
        .await?)
    }

    pub async fn forget(&self, app_id: i64) -> Result<()> {
        while self.remove_oldest(app_id, i64::MAX).await? > 0 {}
        sqlx::query("DELETE FROM cursors WHERE app_id = ?")
            .bind(app_id)
            .execute(&self.db)
            .await?;
        Ok(())
    }

    /// Removes some of the lines from before a moment, and says how many. All
    /// at once would keep new lines waiting.
    async fn remove_oldest(&self, app_id: i64, before: i64) -> Result<u64> {
        let removed = sqlx::query(
            "DELETE FROM logs WHERE id IN
             (SELECT id FROM logs WHERE app_id = ? AND at < ? ORDER BY at LIMIT ?)",
        )
        .bind(app_id)
        .bind(before)
        .bind(REMOVED_AT_ONCE)
        .execute(&self.db)
        .await?;
        Ok(removed.rows_affected())
    }

    /// Reads the logs of every container until the panel stops.
    pub async fn watch(self, engine: Engine) {
        let (sender, receiver) = mpsc::channel(BATCH);
        tokio::spawn(self.clone().store(receiver));
        let mut readers = HashMap::new();
        loop {
            let mut events = Box::pin(engine.events());
            let mut wait = Duration::ZERO;
            loop {
                tokio::select! {
                    event = events.next() => match event {
                        Some(Ok(event)) if event.action.as_deref() == Some("start") => {}
                        Some(Ok(_)) => continue,
                        // Docker is restarting, or not there.
                        _ => break,
                    },
                    () = sleep(wait) => {}
                }
                match self.look(&engine, &mut readers, &sender).await {
                    // A container that restarts can start before the reader
                    // of its previous run has ended.
                    Ok(settled) => wait = if settled { LOOK } else { SOON },
                    Err(_) => break,
                }
            }
            sleep(SOON).await;
        }
    }

    /// Starts to read the containers that nobody is reading. Returns whether
    /// that includes all the ones that have something to say.
    async fn look(
        &self,
        engine: &Engine,
        readers: &mut HashMap<String, Reader>,
        sender: &mpsc::Sender<NewLine>,
    ) -> Result<bool> {
        let containers = engine.list_apps().await?;
        readers.retain(|id, _| containers.iter().any(|container| container.id == *id));
        let mut settled = true;
        for container in containers {
            let since = match readers.get_mut(&container.id) {
                Some(reader) if !reader.task.is_finished() => {
                    settled &= reader.running;
                    continue;
                }
                // It stopped, and everything it wrote was read.
                Some(reader) if !reader.running && !container.running => continue,
                Some(reader) => (&mut reader.task).await.unwrap_or(reader.since),
                None => self.cursor(&container.id).await?,
            };
            let (id, running) = (container.id.clone(), container.running);
            let task = read(engine.clone(), container, since, sender.clone());
            let task = tokio::spawn(task);
            settled = false;
            readers.insert(
                id,
                Reader {
                    task,
                    since,
                    running,
                },
            );
        }
        Ok(settled)
    }

    /// Where the previous run of the panel stopped reading.
    async fn cursor(&self, container: &str) -> Result<i64> {
        let at: Option<i64> = sqlx::query_scalar("SELECT at FROM cursors WHERE container = ?")
            .bind(container)
            .fetch_optional(&self.db)
            .await?;
        // Older lines would be removed right away.
        let oldest = (now() - self.retention().days * 86_400) * SECOND;
        Ok(at.unwrap_or(0).max(oldest))
    }

    async fn store(self, mut receiver: mpsc::Receiver<NewLine>) {
        let full = Arc::new(Notify::new());
        tokio::spawn(self.clone().keep_clean(full.clone()));
        let mut batch = Vec::new();
        let mut written = 0;
        loop {
            let received = receiver.recv_many(&mut batch, BATCH).await;
            if received == 0 {
                return;
            }
            if let Err(err) = self.insert(&batch).await {
                eprintln!("error: could not store {received} log lines: {err}");
            }
            written += batch.iter().map(|line| line.text.len() as i64).sum::<i64>();
            batch.clear();
            self.stored.send_replace(());
            // An app that writes a lot could fill the disk before the next
            // time.
            if written > self.retention().megabytes * 1024 * 1024 / 10 {
                written = 0;
                full.notify_one();
            } else if received < BATCH {
                sleep(FLUSH).await;
            }
        }
    }

    /// Apart from what stores the lines, which must not wait for it.
    async fn keep_clean(self, full: Arc<Notify>) {
        let mut clean = interval(CLEAN);
        clean.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = clean.tick() => {}
                () = full.notified() => {}
            }
            if let Err(err) = self.clean().await {
                eprintln!("error: could not remove old logs: {err}");
            }
        }
    }

    async fn insert(&self, lines: &[NewLine]) -> Result<()> {
        let mut cursors: HashMap<&str, (i64, i64)> = HashMap::new();
        let mut tx = self.db.begin().await?;
        for line in lines {
            sqlx::query(
                "INSERT INTO logs (app_id, deploy_id, at, error, text) VALUES (?, ?, ?, ?, ?)",
            )
            .bind(line.app_id)
            .bind(line.deploy_id)
            .bind(line.at)
            .bind(line.error)
            .bind(&line.text)
            .execute(&mut *tx)
            .await?;
            let cursor = cursors.entry(&line.container).or_default();
            *cursor = (line.app_id, cursor.1.max(line.at));
        }
        for (container, (app_id, at)) in cursors {
            sqlx::query(
                "INSERT INTO cursors (container, app_id, at) VALUES (?, ?, ?)
                 ON CONFLICT (container) DO UPDATE SET at = excluded.at",
            )
            .bind(container)
            .bind(app_id)
            .bind(at)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn size(&self) -> Result<i64> {
        Ok(sqlx::query_scalar(
            "SELECT (page_count - freelist_count) * page_size
             FROM pragma_page_count, pragma_freelist_count, pragma_page_size",
        )
        .fetch_one(&self.db)
        .await?)
    }

    pub async fn clean(&self) -> Result<()> {
        let Retention { days, megabytes } = self.retention();
        let limit = megabytes * 1024 * 1024;
        let oldest = (now() - days * 86_400) * SECOND;
        let apps: Vec<i64> = sqlx::query_scalar("SELECT DISTINCT app_id FROM cursors")
            .fetch_all(&self.db)
            .await?;
        for app_id in apps {
            while self.remove_oldest(app_id, oldest).await? > 0 {}
        }
        sqlx::query("DELETE FROM cursors WHERE at < ?")
            .bind(oldest)
            .execute(&self.db)
            .await?;
        if self.size().await? > limit {
            // Until there is some room, so that this does not happen on every
            // line. The app that writes the most loses its lines first, and
            // not the quiet one that shares the server with it.
            while self.size().await? > limit / 10 * 9 {
                // Counting lines only reads the index, and not the lines.
                let heaviest: Option<i64> = sqlx::query_scalar(
                    "SELECT app_id FROM logs GROUP BY app_id ORDER BY count(*) DESC LIMIT 1",
                )
                .fetch_optional(&self.db)
                .await?;
                let Some(app_id) = heaviest else { break };
                for _ in 0..HEAVIEST_FOR {
                    if self.size().await? <= limit / 10 * 9
                        || self.remove_oldest(app_id, i64::MAX).await? == 0
                    {
                        break;
                    }
                }
            }
        }
        sqlx::query("PRAGMA incremental_vacuum(5000)")
            .fetch_all(&self.db)
            .await?;
        Ok(())
    }
}

/// Follows one container until it stops, and returns the time of its last line.
async fn read(engine: Engine, container: Listed, since: i64, sender: mpsc::Sender<NewLine>) -> i64 {
    let id: Arc<str> = container.id.as_str().into();
    let mut last = since;
    let mut lines = Box::pin(engine.follow_logs(&id, since / SECOND));
    while let Some(Ok(line)) = lines.next().await {
        let at = parse_time(&line.at).unwrap_or_else(|| now() * SECOND);
        // Docker finds the place by the second, so some lines repeat.
        if at <= since {
            continue;
        }
        last = last.max(at);
        let mut text = without_colors(&line.text);
        text.truncate(text.floor_char_boundary(MAX_LINE));
        let line = NewLine {
            container: id.clone(),
            app_id: container.app_id,
            deploy_id: container.deploy_id,
            at,
            error: line.error,
            text,
        };
        // Waits when lines come faster than they can be stored. Docker keeps
        // them in the meantime.
        if sender.send(line).await.is_err() {
            break;
        }
    }
    last
}

/// Reads the times that Docker writes, like `2026-12-24T17:28:00.123456789Z`,
/// as nanoseconds since the Unix epoch.
pub fn parse_time(text: &str) -> Option<i64> {
    let (date, time) = text.strip_suffix('Z')?.split_once('T')?;
    let (clock, fraction) = time.split_once('.').unwrap_or((time, ""));
    let numbers = |text: &str, separator| -> Option<[i64; 3]> {
        let parts: Option<Vec<i64>> = text
            .split(separator)
            .map(|part| part.parse().ok())
            .collect();
        parts?.try_into().ok()
    };
    let [year, month, day] = numbers(date, '-')?;
    let [hour, minute, second] = numbers(clock, ':')?;
    // Years that start in March put the leap day at the end.
    let (year, month) = if month > 2 {
        (year, month - 3)
    } else {
        (year - 1, month + 9)
    };
    let days =
        365 * year + year / 4 - year / 100 + year / 400 + (153 * month + 2) / 5 + day - 719_469;
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second;
    let nanoseconds: i64 = format!("{fraction:0<9}").get(..9)?.parse().ok()?;
    seconds.checked_mul(SECOND)?.checked_add(nanoseconds)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        db::{test_pool, test_store},
        secrets::Secrets,
    };

    async fn logs() -> Logs {
        let sealed = Sealed::new(test_pool().await, Secrets::test());
        Logs::open(test_store("logs").await, sealed).await.unwrap()
    }

    fn line(app_id: i64, at: i64, text: &str) -> NewLine {
        NewLine {
            container: format!("c{app_id}").as_str().into(),
            app_id,
            deploy_id: 1,
            at,
            error: false,
            text: text.into(),
        }
    }

    #[test]
    fn times_from_docker_are_exact() {
        for (text, expected) in [
            ("1970-01-01T00:00:00Z", 0),
            ("2000-02-29T12:00:00.5Z", 951_825_600_500_000_000),
            ("2026-12-24T17:28:00.123456789Z", 1_798_133_280_123_456_789),
        ] {
            assert_eq!(parse_time(text), Some(expected), "{text}");
        }
        for text in ["", "yesterday", "2026-12-24", "2026-12-24T17:28:00"] {
            assert_eq!(parse_time(text), None, "{text}");
        }
    }

    #[tokio::test]
    async fn search_goes_back_page_by_page() {
        let logs = logs().await;
        let lines: Vec<_> = (1..=1200)
            .map(|i| line(1, i * SECOND, &format!("Request {i}")))
            .chain([line(2, 5 * SECOND, "Request of another app")])
            .collect();
        logs.insert(&lines).await.unwrap();
        let search = |query: &str, before, until| {
            let query = query.to_owned();
            let logs = logs.clone();
            async move {
                let search = Search {
                    query,
                    before,
                    until,
                };
                logs.search(1, &search).await.unwrap().lines
            }
        };
        let last = search("", None, None).await;
        assert_eq!(
            (last.len(), last[0].id, last[499].at),
            (500, 701, 1_200_000)
        );
        let previous = search("", Some(last[0].id), None).await;
        assert_eq!(previous[499].id, 700);
        let found = search("request 77", None, Some(775)).await;
        let texts: Vec<_> = found.iter().map(|line| line.text.as_str()).collect();
        assert_eq!(texts[0], "Request 77");
        assert_eq!(texts.last(), Some(&"Request 775"));
        assert_eq!(logs.after(1, 1199).await.unwrap()[0].text, "Request 1200");
    }

    #[tokio::test]
    async fn a_noisy_app_does_not_push_out_a_quiet_one() {
        let logs = logs().await;
        let start = now() * SECOND;
        let long = "x".repeat(2000);
        let mut lines = vec![line(1, start, "the only line")];
        lines.extend((0..2000).map(|i| line(2, start + i, &long)));
        lines.push(line(1, start - 40 * 86_400 * SECOND, "too old"));
        logs.insert(&lines).await.unwrap();
        let before = logs.size().await.unwrap();
        *logs.retention.lock().unwrap() = Retention {
            days: 30,
            megabytes: before / 1024 / 1024 - 1,
        };
        logs.clean().await.unwrap();
        assert!(logs.size().await.unwrap() < before);
        let quiet = logs.after(1, 0).await.unwrap();
        assert_eq!(quiet.len(), 1);
        assert_eq!(quiet[0].text, "the only line");
    }
}
