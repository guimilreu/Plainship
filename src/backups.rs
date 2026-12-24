//! Copies the data of apps to a storage, on a schedule, and proves that the
//! copies can be restored.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::body::Bytes;
use futures_util::{Stream, TryStreamExt};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tokio::{
    sync::Semaphore,
    time::{MissedTickBehavior, interval, sleep, timeout},
};
use tokio_util::{
    io::{StreamReader, SyncIoBridge},
    sync::CancellationToken,
};

use crate::{
    apps::{
        App, Apps,
        data::{Backup, Kind, Target},
    },
    auth,
    db::now,
    docker::{Engine, Folder},
    error::{Error, Result},
    metrics::{Metrics, SERVER},
    settings::Sealed,
    storage::{Destination, Storage, compress, decompress},
};

const SETTINGS: &str = "backups";
const REFRESH: Duration = Duration::from_secs(30);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(20);
/// How long to wait before trying a scheduled backup that failed again.
const RETRY_SECONDS: i64 = 60 * 60;
/// Testing means restoring everything, which is a lot of work to do more than
/// once a day.
const TEST_SECONDS: i64 = 20 * 60 * 60;
/// Attempts that did not work, which only matter for a while.
const KEPT_ATTEMPTS: i64 = 20;

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, sqlx::FromRow)]
pub struct Schedule {
    /// 0 means never.
    pub every_hours: i64,
    /// Minutes after midnight, in UTC.
    pub at_minute: i64,
    pub keep: i64,
    /// Whether an app waits while its folders are copied. Otherwise a file can
    /// change in the middle, and a database made of files can be damaged.
    pub pause: bool,
}

impl Default for Schedule {
    fn default() -> Self {
        Self {
            every_hours: 24,
            at_minute: 3 * 60,
            keep: 14,
            pause: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct Record {
    pub id: i64,
    pub scheduled: bool,
    pub status: String,
    pub key: Option<String>,
    pub size: Option<i64>,
    pub contents: Option<String>,
    pub tested_at: Option<i64>,
    pub test_error: Option<String>,
    pub error: Option<String>,
    pub started_at: i64,
    pub finished_at: Option<i64>,
}

/// A backup in the storage that this panel did not make for this app.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Other {
    pub key: String,
    /// The app that it came from.
    pub app: String,
    /// When it was made, like `2026-12-24T03:00:00Z`.
    pub at: String,
    pub size: i64,
}

#[derive(Clone)]
pub struct Backups(Arc<Inner>);

struct Inner {
    db: SqlitePool,
    engine: Engine,
    apps: Apps,
    metrics: Metrics,
    sealed: Sealed,
    /// One at a time, so that a server with many databases stays usable.
    turn: Semaphore,
    active: Mutex<HashMap<i64, CancellationToken>>,
}

impl Backups {
    pub fn new(
        db: SqlitePool,
        engine: Engine,
        apps: Apps,
        metrics: Metrics,
        sealed: Sealed,
    ) -> Self {
        Self(Arc::new(Inner {
            db,
            engine,
            apps,
            metrics,
            sealed,
            turn: Semaphore::new(1),
            active: Mutex::default(),
        }))
    }

    pub async fn destination(&self) -> Result<Option<Destination>> {
        self.0.sealed.get(SETTINGS).await
    }

    /// Saves where backups go, after proving that it works.
    pub async fn set_destination(&self, to: Option<Destination>) -> Result<()> {
        let Some(mut to) = to else {
            return self.0.sealed.remove(SETTINGS).await;
        };
        to.normalize();
        if to.secret_key.is_none() {
            let saved = self.destination().await?.filter(|s| s.same_account(&to));
            to.secret_key = saved.and_then(|saved| saved.secret_key);
        }
        Storage::new(&to)?
            .check()
            .await
            .map_err(|err| Error::Invalid(err.to_string()))?;
        self.0.sealed.set(SETTINGS, &to).await
    }

    pub async fn storage(&self) -> Result<Storage> {
        let to = self.destination().await?.ok_or_else(|| {
            Error::Conflict("Choose where backups go first, in the settings of the panel.".into())
        })?;
        Storage::new(&to)
    }

    pub async fn schedule(&self, app: &App) -> Result<Schedule> {
        let found = sqlx::query_as("SELECT * FROM backup_schedules WHERE app_id = ?")
            .bind(app.id)
            .fetch_optional(&self.0.db)
            .await?;
        Ok(found.unwrap_or_default())
    }

    pub async fn set_schedule(&self, app: &App, schedule: &Schedule) -> Result<()> {
        let Schedule {
            every_hours,
            at_minute,
            keep,
            pause,
        } = *schedule;
        if ![0, 1, 6, 24, 24 * 7].contains(&every_hours)
            || !(0..24 * 60).contains(&at_minute)
            || !(1..=1000).contains(&keep)
        {
            return Err(Error::Invalid("Keep from 1 to 1000 backups.".into()));
        }
        sqlx::query("INSERT OR REPLACE INTO backup_schedules VALUES (?, ?, ?, ?, ?)")
            .bind(app.id)
            .bind(every_hours)
            .bind(at_minute)
            .bind(keep)
            .bind(pause)
            .execute(&self.0.db)
            .await?;
        Ok(())
    }

    pub async fn records(&self, app: &App) -> Result<Vec<Record>> {
        let query = "SELECT * FROM backups WHERE app_id = ? ORDER BY id DESC";
        Ok(sqlx::query_as(query)
            .bind(app.id)
            .fetch_all(&self.0.db)
            .await?)
    }

    /// Backups in the storage that could be restored into this app, like the
    /// ones from another server.
    pub async fn others(&self, app: &App) -> Result<Vec<Other>> {
        let storage = self.storage().await?;
        let start = storage.key("").len();
        let own = self.records(app).await?;
        let mut others: Vec<Other> = storage
            .list()
            .await?
            .into_iter()
            .filter(|file| !own.iter().any(|own| own.key.as_ref() == Some(&file.key)))
            .filter_map(|file| {
                let (app, at) = parse_name(&file.key[start..], app.kind)?;
                Some(Other {
                    app,
                    at,
                    size: file.size,
                    key: file.key,
                })
            })
            .collect();
        others.sort_by(|a, b| b.at.cmp(&a.at));
        Ok(others)
    }

    pub async fn restore(&self, app: &App, key: String) -> Result<()> {
        let storage = self.storage().await?;
        self.0.apps.restore(app, Backup { storage, key }).await
    }

    pub fn cancel(&self, app: &App) -> Result<()> {
        match self.0.active.lock().unwrap().get(&app.id) {
            Some(active) => {
                active.cancel();
                Ok(())
            }
            None => Err(Error::Conflict("No backup is being made.".into())),
        }
    }

    /// Ends every backup in progress, before the panel stops.
    pub async fn close(&self) {
        let ended = async {
            loop {
                let active: Vec<_> = self.0.active.lock().unwrap().values().cloned().collect();
                if active.is_empty() {
                    return;
                }
                active.iter().for_each(CancellationToken::cancel);
                sleep(Duration::from_millis(100)).await;
            }
        };
        let _ = timeout(CLOSE_TIMEOUT, ended).await;
    }

    pub async fn start(&self, app: &App, scheduled: bool) -> Result<()> {
        let storage = self.storage().await?;
        if self.0.apps.folders(app.id).await?.is_empty() {
            return Err(Error::Invalid(format!(
                "{} keeps nothing, so there is nothing to back up. Add a folder in its settings \
                 first.",
                app.name
            )));
        }
        let id: Option<i64> = sqlx::query_scalar(
            "INSERT INTO backups (app_id, scheduled, status, started_at) VALUES (?, ?, 'active', ?)
             ON CONFLICT DO NOTHING RETURNING id",
        )
        .bind(app.id)
        .bind(scheduled)
        .bind(now())
        .fetch_optional(&self.0.db)
        .await?;
        let id = id.ok_or_else(|| {
            Error::Conflict(format!("A backup of {} is already being made.", app.name))
        })?;
        let cancel = CancellationToken::new();
        let mut active = self.0.active.lock().unwrap();
        active.insert(app.id, cancel.clone());
        drop(active);
        let (backups, app) = (self.clone(), app.clone());
        tokio::spawn(async move {
            let job = Job {
                id,
                task: format!("backup-{id}"),
                scheduled,
                storage,
                cancel,
            };
            if let Err(err) = backups.run(&app, &job).await {
                eprintln!("error: could not finish a backup of {}: {err}", app.name);
            }
            backups.0.active.lock().unwrap().remove(&app.id);
            backups.0.apps.changed.notify_one();
        });
        Ok(())
    }

    async fn run(&self, app: &App, job: &Job) -> Result<()> {
        let copied = tokio::select! {
            turn = self.0.turn.acquire() => {
                let _turn = turn.map_err(|err| Error::Internal(err.to_string()))?;
                let copied = self.copy(app, job).await;
                if copied.is_ok() {
                    self.test_if_needed(app, job).await?;
                }
                copied
            }
            () = job.cancel.cancelled() => Err(Error::Conflict("It was canceled.".into())),
        };
        let cleaned = self.0.engine.clean_up(Some(&job.task)).await;
        let (status, error) = match copied {
            Ok(()) => ("succeeded", None),
            Err(_) if job.cancel.is_cancelled() => ("canceled", None),
            Err(err) => ("failed", Some(err.to_string())),
        };
        sqlx::query("UPDATE backups SET status = ?, error = ?, finished_at = ? WHERE id = ?")
            .bind(status)
            .bind(error)
            .bind(now())
            .bind(job.id)
            .execute(&self.0.db)
            .await?;
        cleaned?;
        self.forget_old(app, &job.storage).await
    }

    /// Sends the data to the storage as it is read, so it needs no room here.
    async fn copy(&self, app: &App, job: &Job) -> Result<()> {
        let apps = &self.0.apps;
        let container = apps.container(app.id).await?.filter(|c| c.running);
        let container = container
            .ok_or_else(|| Error::Conflict(format!("{} is not running.", app.name)))?
            .id;
        let image = self.image(app).await?;
        let pause = app.kind == Kind::App && self.schedule(app).await?.pause;
        if pause {
            self.0.engine.pause(&container).await?;
        }
        let key = job.storage.key(&name(app, now())?);
        let sent = async {
            let data = apps.dump(app, &container, &image, &job.task).await?;
            job.storage.upload(&key, compress(data), &job.cancel).await
        }
        .await;
        if pause {
            // Whatever happened, the app must not stay like that.
            self.0.engine.resume(&container).await?;
        }
        sqlx::query("UPDATE backups SET key = ?, size = ? WHERE id = ?")
            .bind(&key)
            .bind(sent?)
            .bind(job.id)
            .execute(&self.0.db)
            .await?;
        Ok(())
    }

    async fn image(&self, app: &App) -> Result<String> {
        let current = self.0.apps.current_deploys().await?.remove(&app.id);
        Ok(current
            .and_then(|deploy| deploy.image_id)
            .unwrap_or_else(|| app.image.clone()))
    }

    async fn test_if_needed(&self, app: &App, job: &Job) -> Result<()> {
        let tested: Option<i64> =
            sqlx::query_scalar("SELECT max(tested_at) FROM backups WHERE app_id = ?")
                .bind(app.id)
                .fetch_one(&self.0.db)
                .await?;
        if job.scheduled && tested.is_some_and(|at| now() - at < TEST_SECONDS) {
            return Ok(());
        }
        let result = tokio::select! {
            result = self.test(app, job) => result,
            // The backup is good, and only the test was canceled.
            () = job.cancel.cancelled() => return Ok(()),
        };
        let (contents, error) = match result {
            Ok(None) => return Ok(()),
            Ok(Some(contents)) => (Some(contents), None),
            Err(err) => (None, Some(err.to_string())),
        };
        sqlx::query("UPDATE backups SET contents = ?, tested_at = ?, test_error = ? WHERE id = ?")
            .bind(contents)
            .bind(now())
            .bind(error)
            .bind(job.id)
            .execute(&self.0.db)
            .await?;
        Ok(())
    }

    /// Restores a backup the way it would be restored for real, but into
    /// folders that nobody uses. `None` when there is no room for that.
    async fn test(&self, app: &App, job: &Job) -> Result<Option<String>> {
        let apps = &self.0.apps;
        let key: String = sqlx::query_scalar("SELECT key FROM backups WHERE id = ?")
            .bind(job.id)
            .fetch_one(&self.0.db)
            .await?;
        if app.kind == Kind::App {
            // Reading all of it proves as much, and needs no room.
            let content = job.storage.download(&key).await?;
            return Ok(Some(count_files(decompress(content)).await?));
        }
        let container = apps.container(app.id).await?;
        if let Some(container) = container
            && let Some(size) = apps.database_size(app, &container.id).await?
            && let Some(usage) = self.0.metrics.latest(SERVER)
            && usage.disk_limit - usage.disk < 2 * size
        {
            return Ok(None);
        }
        let mut folders = Vec::new();
        for (number, folder) in apps.folders(app.id).await?.into_iter().enumerate() {
            let name = format!("plainship-{}-{number}", job.task);
            let name = self.0.engine.volume_name(&name, "test");
            self.0.engine.create_volume(&name, Some(&job.task)).await?;
            folders.push(Folder { name, ..folder });
        }
        let target = Target {
            task: &job.task,
            kind: app.kind,
            image: &self.image(app).await?,
            memory_mb: app.memory_mb,
            folders: &folders,
            password: "only-for-this-test",
        };
        let content = job.storage.download(&key).await?;
        apps.load(&target, content).await
    }

    /// Removes the backups beyond the number to keep, except while the last
    /// one is not good, because an older one may be needed.
    async fn forget_old(&self, app: &App, storage: &Storage) -> Result<()> {
        let records = self.records(app).await?;
        let finished = |r: &&Record| r.status != "active";
        if let Some(last) = records.iter().find(finished)
            && last.status == "succeeded"
            && last.test_error.is_none()
        {
            let keep = self.schedule(app).await?.keep as usize;
            let good = records.iter().filter(|r| r.status == "succeeded");
            for old in good.skip(keep) {
                if let Some(key) = &old.key {
                    storage.delete(key).await?;
                }
                sqlx::query("DELETE FROM backups WHERE id = ?")
                    .bind(old.id)
                    .execute(&self.0.db)
                    .await?;
            }
        }
        sqlx::query(
            "DELETE FROM backups WHERE app_id = ?1 AND status IN ('failed', 'canceled')
             AND id NOT IN (SELECT id FROM backups WHERE app_id = ?1 ORDER BY id DESC LIMIT ?2)",
        )
        .bind(app.id)
        .bind(KEPT_ATTEMPTS)
        .execute(&self.0.db)
        .await?;
        Ok(())
    }

    /// Makes the backups that are due, for as long as the panel runs.
    pub async fn watch(self) {
        let mut refresh = interval(REFRESH);
        refresh.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            refresh.tick().await;
            if let Err(err) = self.start_due().await {
                eprintln!("error: could not start a backup: {err}");
            }
            if let Err(err) = self.0.apps.forget_retired().await {
                eprintln!("error: could not remove data that was replaced: {err}");
            }
        }
    }

    async fn start_due(&self) -> Result<()> {
        if self.destination().await?.is_none() {
            return Ok(());
        }
        let folders = self.0.apps.all_folders().await?;
        for app in self.0.apps.list().await? {
            // Nothing changes in an app that is stopped. During a deploy it
            // may go away at any time, and it will still be due after that.
            if app.stopped
                || !folders.contains_key(&app.id)
                || self.0.apps.step(app.id).is_some()
                || self.0.active.lock().unwrap().contains_key(&app.id)
            {
                continue;
            }
            let last = self.records(&app).await?.into_iter().next();
            let schedule = self.schedule(&app).await?;
            if is_due(&schedule, last.as_ref(), app.created_at, now())
                && self
                    .0
                    .apps
                    .container(app.id)
                    .await?
                    .is_some_and(|c| c.running)
                && let Err(err) = self.start(&app, true).await
            {
                eprintln!("error: could not back up {}: {err}", app.name);
            }
        }
        Ok(())
    }
}

struct Job {
    id: i64,
    /// Marks everything that it creates in Docker.
    task: String,
    scheduled: bool,
    storage: Storage,
    cancel: CancellationToken,
}

/// Whether the time for a backup passed since the last one, or since the app
/// exists.
fn is_due(schedule: &Schedule, last: Option<&Record>, created_at: i64, now: i64) -> bool {
    if schedule.every_hours == 0 {
        return false;
    }
    let period = schedule.every_hours * 3600;
    let turn = |at: i64| (at - schedule.at_minute * 60).div_euclid(period);
    let since = last.map_or(created_at, |last| last.started_at);
    if turn(now) > turn(since) {
        return true;
    }
    last.is_some_and(|last| {
        last.scheduled && last.status == "failed" && now - since >= RETRY_SECONDS
    })
}

/// Says what it is, even for someone who only has the storage.
fn name(app: &App, at: i64) -> Result<String> {
    let id = &auth::token()?[..6];
    let at = utc(at).replace(':', "-");
    Ok(format!("{}/{at}-{id}.{}", app.name, app.kind.extension()))
}

/// The app and the time in a name, if it is a backup of this kind.
fn parse_name(name: &str, kind: Kind) -> Option<(String, String)> {
    let (app, file) = name.split_once('/')?;
    let start = file.strip_suffix(kind.extension())?.strip_suffix('.')?;
    let (at, _) = start.rsplit_once('-')?;
    let (day, time) = at.split_once('T')?;
    let valid = day.len() == 10 && time.len() == 9 && time.ends_with('Z');
    valid.then(|| (app.to_owned(), format!("{day}T{}", time.replace('-', ":"))))
}

/// `2026-12-24T03:00:00Z`, with the calendar arithmetic of Howard Hinnant's
/// `civil_from_days`.
fn utc(at: i64) -> String {
    let (days, seconds) = (at.div_euclid(86_400), at.rem_euclid(86_400));
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    let (hour, minute, second) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Reads a whole tar, and says how many files it has.
async fn count_files(
    content: impl Stream<Item = Result<Bytes>> + Send + Unpin + 'static,
) -> Result<String> {
    let reader = SyncIoBridge::new(StreamReader::new(content.map_err(std::io::Error::other)));
    let count = tokio::task::spawn_blocking(move || {
        let mut archive = tar::Archive::new(reader);
        let mut files = 0;
        for entry in archive.entries()? {
            files += i64::from(entry?.header().entry_type().is_file());
        }
        // What comes after the last file can still be damaged.
        std::io::copy(&mut archive.into_inner(), &mut std::io::sink())?;
        Ok::<_, std::io::Error>(files)
    });
    let files = count
        .await
        .map_err(|err| Error::Internal(err.to_string()))?
        .map_err(|err| Error::Internal(err.to_string()))?;
    let plural = if files == 1 { "" } else { "s" };
    Ok(format!("{files} file{plural}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: i64 = 3600;
    const DAY: i64 = 24 * HOUR;

    fn record(status: &str, started_at: i64) -> Record {
        Record {
            id: 1,
            scheduled: true,
            status: status.into(),
            key: None,
            size: None,
            contents: None,
            tested_at: None,
            test_error: None,
            error: None,
            started_at,
            finished_at: None,
        }
    }

    #[test]
    fn backups_are_due_once_each_time() {
        let daily = Schedule::default();
        let three = 100 * DAY + 3 * HOUR;
        let good = |at| Some(record("succeeded", at));
        for (due, last, now) in [
            // The app was created at midnight.
            (false, None, three - 1),
            (true, None, three),
            (false, good(three + 5), three + DAY - 1),
            (true, good(three + 5), three + DAY),
            // One made by hand, right before, does not count for the next.
            (true, good(three - 60), three),
            // The panel was off for days.
            (true, good(three), three + 9 * DAY),
            (false, Some(record("failed", three)), three + HOUR - 1),
            (true, Some(record("failed", three)), three + HOUR),
            (false, Some(record("canceled", three)), three + 5 * HOUR),
        ] {
            let actual = is_due(&daily, last.as_ref(), 100 * DAY, now);
            assert_eq!(actual, due, "{last:?} {now}");
        }
        let never = Schedule {
            every_hours: 0,
            ..daily
        };
        assert!(!is_due(&never, None, 0, three));
    }

    #[test]
    fn a_name_says_what_it_is() {
        assert_eq!(utc(1_798_081_445), "2026-12-24T03:04:05Z");
        assert_eq!(utc(951_782_400), "2000-02-29T00:00:00Z");
        let name = "shop-db/2026-12-24T03-04-05Z-a1b2c3.postgres.sql.gz";
        let expected = ("shop-db".to_owned(), "2026-12-24T03:04:05Z".to_owned());
        assert_eq!(parse_name(name, Kind::Postgres), Some(expected));
        assert_eq!(parse_name(name, Kind::Redis), None);
        for other in [
            "notes.txt",
            "a/b.postgres.sql.gz",
            "photos/x-y.files.tar.gz",
        ] {
            assert_eq!(parse_name(other, Kind::App), None);
            assert_eq!(parse_name(other, Kind::Postgres), None);
        }
    }
}
