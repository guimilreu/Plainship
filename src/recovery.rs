//! Puts a panel that was on another server on this one.
//!
//! First comes what the panel knew, all of it or nothing: it is prepared in a
//! directory next to the real one, and only takes its place when the program
//! starts again. After that the apps come back one by one, with the data of
//! their last good backup.

use std::{
    collections::{HashMap, HashSet},
    fs::{self, DirBuilder, File},
    io,
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tokio::{
    sync::{Mutex, Notify},
    time::sleep,
};
use tokio_util::sync::CancellationToken;

use crate::{
    apps::{
        App, Apps, Deploy,
        data::{Backup, Kind},
    },
    auth,
    backups::{self, Backups, origin, parse_name},
    db::{self, now},
    docker::Engine,
    error::{Error, Result},
    logs::parse_time,
    panel_backup::{self, Copy, Header, Key},
    secrets::Secrets,
    settings::Sealed,
    storage::{Destination, Storage},
};

/// Where a panel is prepared. It means nothing when the program starts.
const WORK: &str = "recovery.next";
/// A panel that is whole. It is all there from the moment that it has this name.
const READY: &str = "recovery";
const SECRET_KEY: &str = "secret.key";
const LOOK_AGAIN: Duration = Duration::from_secs(1);

/// Where the backup is, and what opens it.
#[derive(Deserialize)]
pub struct Wanted {
    destination: Destination,
    code: String,
    /// The last one, when there is none here.
    key: Option<String>,
}

/// What a backup of a panel has, before anything happens.
#[derive(Serialize)]
pub struct Preview {
    /// Which one it is.
    key: String,
    at: i64,
    version: String,
    /// The account that it brings back.
    email: Option<String>,
    apps: Vec<PreviewApp>,
    /// Every one that this code opens, from the newest.
    copies: Vec<Copy>,
}

#[derive(Serialize)]
struct PreviewApp {
    name: String,
    kind: Kind,
    has_data: bool,
    /// From when its data is, if there is a backup of it.
    backup_at: Option<i64>,
}

/// How an app is doing on its way back.
#[derive(Serialize, sqlx::FromRow)]
pub struct Return {
    #[serde(skip)]
    app_id: i64,
    name: String,
    kind: Kind,
    status: String,
    #[serde(skip)]
    starts: bool,
    #[serde(skip)]
    deploy_id: i64,
    #[serde(skip)]
    backup: Option<String>,
    backup_at: Option<i64>,
    #[serde(skip)]
    empty: bool,
    has_data: bool,
    error: Option<String>,
}

/// An app of the other server, and the data to bring back.
struct Planned {
    app: App,
    /// The version that it ran, if it ever did.
    deploy_id: Option<i64>,
    has_data: bool,
    backup: Option<Found>,
    /// Good backups that the panel did not know about yet.
    unknown: Vec<Found>,
}

#[derive(Clone)]
struct Found {
    key: String,
    size: i64,
    at: i64,
}

/// A panel in the directory where it is prepared.
struct Staged {
    dir: PathBuf,
    header: Header,
    db: SqlitePool,
    storage: Storage,
    destination: Destination,
    copies: Vec<Copy>,
    key: String,
}

#[derive(Clone)]
pub struct Recovery(Arc<Inner>);

struct Inner {
    db: SqlitePool,
    data: PathBuf,
    engine: Engine,
    apps: Apps,
    backups: Backups,
    turn: Mutex<()>,
    /// An app is waiting.
    wake: Notify,
    /// Ends the program, so that it starts again with the other panel.
    restart: CancellationToken,
}

/// Puts a panel that is ready in its place. This happens before anything opens
/// the files, and can be interrupted at any point and start over.
pub fn finish(data: &Path) -> io::Result<()> {
    remove_dir(&data.join(WORK))?;
    let ready = data.join(READY);
    let database = ready.join(db::FILE);
    if database.exists() {
        // They belong to the database that goes away.
        for ending in ["-wal", "-shm"] {
            db::remove(&data.join(format!("{}{ending}", db::FILE)))?;
        }
        if ready.join(SECRET_KEY).exists() {
            fs::rename(ready.join(SECRET_KEY), data.join(SECRET_KEY))?;
        }
        File::open(data)?.sync_all()?;
        // The last one, because it says that there is something to do.
        fs::rename(database, data.join(db::FILE))?;
        File::open(data)?.sync_all()?;
    }
    remove_dir(&ready)
}

fn remove_dir(dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

impl Recovery {
    pub fn new(
        db: SqlitePool,
        data: &Path,
        engine: Engine,
        apps: Apps,
        backups: Backups,
        restart: CancellationToken,
    ) -> Self {
        Self(Arc::new(Inner {
            db,
            data: data.to_owned(),
            engine,
            apps,
            backups,
            turn: Mutex::default(),
            wake: Notify::new(),
            restart,
        }))
    }

    /// Opens a backup, and says what is in it. Nothing stays here.
    pub async fn look(&self, wanted: Wanted) -> Result<Preview> {
        let _turn = self.turn()?;
        let result = async {
            let staged = self.stage(wanted).await?;
            let planned = plan(&staged).await;
            let email = sqlx::query_scalar("SELECT email FROM users LIMIT 1")
                .fetch_optional(&staged.db)
                .await;
            staged.db.close().await;
            let app = |planned: Planned| PreviewApp {
                name: planned.app.name,
                kind: planned.app.kind,
                has_data: planned.has_data,
                backup_at: planned.backup.map(|backup| backup.at),
            };
            Ok(Preview {
                key: staged.key,
                at: staged.header.at,
                version: staged.header.plainship,
                email: email?,
                apps: planned?.into_iter().map(app).collect(),
                copies: staged.copies,
            })
        }
        .await;
        remove_dir(&self.0.data.join(WORK)).map_err(internal)?;
        result
    }

    /// Prepares the panel of a backup, and starts the program again with it.
    pub async fn bring_back(&self, wanted: Wanted, auth: &auth::Auth) -> Result<()> {
        let _turn = self.turn()?;
        auth.set_replaced(true);
        let result = async {
            let staged = self.stage(wanted).await?;
            let dir = staged.dir.clone();
            let changed = async {
                let planned = plan(&staged).await?;
                change(&staged, planned, &self.0.engine).await
            }
            .await;
            staged.db.close().await;
            changed?;
            self.commit(&dir).await
        }
        .await;
        match result {
            Ok(()) => {
                self.0.restart.cancel();
                Ok(())
            }
            Err(err) => {
                auth.set_replaced(false);
                remove_dir(&self.0.data.join(WORK)).map_err(internal)?;
                Err(err)
            }
        }
    }

    fn turn(&self) -> Result<tokio::sync::MutexGuard<'_, ()>> {
        let turn = self.0.turn.try_lock().map_err(|_| {
            Error::Conflict("Plainship is still reading a backup. Try again in a moment.".into())
        })?;
        if self.0.restart.is_cancelled() {
            return Err(Error::Conflict(
                "The other panel is already coming back. Wait a moment, and sign in.".into(),
            ));
        }
        Ok(turn)
    }

    /// Downloads a backup, and opens it in a directory of its own.
    async fn stage(&self, wanted: Wanted) -> Result<Staged> {
        // Before anything else, because it needs no storage to be wrong.
        let key = Key::from_code(&wanted.code)?;
        let (storage, destination, copies) = find(wanted.destination, &key).await?;
        let chosen = match wanted.key {
            Some(wanted) => copies.iter().find(|copy| copy.key == wanted),
            None => copies.first(),
        };
        let Some(chosen) = chosen.map(|copy| copy.key.clone()) else {
            return Err(Error::NotFound(if panel_backup::any(&storage).await? {
                "There are backups of a panel there, but this recovery code opens none of them. \
                 Check the code."
                    .into()
            } else {
                "There is no backup of a panel in that place. Check the bucket and the folder."
                    .into()
            }));
        };
        let backup = panel_backup::download(&storage, &chosen).await?;
        let dir = self.0.data.join(WORK);
        remove_dir(&dir).map_err(internal)?;
        let mut builder = DirBuilder::new();
        builder.mode(0o700).create(&dir).map_err(internal)?;
        let to = dir.clone();
        let header = tokio::task::spawn_blocking(move || panel_backup::unpack(&key, &backup, &to))
            .await
            .map_err(internal)??;
        // This also brings the structure of an older one up to date.
        let db = db::open(&dir).await.map_err(|err| {
            Error::Invalid(format!("This version cannot read that backup. {err}"))
        })?;
        Ok(Staged {
            dir,
            header,
            db,
            storage,
            destination,
            copies,
            key: chosen,
        })
    }

    /// Gives the panel its final name, once every byte of it is on the disk.
    async fn commit(&self, dir: &Path) -> Result<()> {
        let whole = dir.join("whole");
        DirBuilder::new()
            .mode(0o700)
            .create(&whole)
            .map_err(internal)?;
        // One file, with nothing left in a log next to it.
        db::copy(&dir.join(db::FILE), &whole.join(db::FILE))
            .await
            .map_err(internal)?;
        let place = || {
            fs::rename(dir.join(SECRET_KEY), whole.join(SECRET_KEY))?;
            for file in [db::FILE, SECRET_KEY] {
                File::open(whole.join(file))?.sync_all()?;
            }
            File::open(&whole)?.sync_all()?;
            fs::rename(&whole, self.0.data.join(READY))?;
            File::open(&self.0.data)?.sync_all()
        };
        place().map_err(internal)
    }

    /// The apps that came from another server, for as long as that is news.
    pub async fn list(&self) -> Result<Vec<Return>> {
        let mut rows: Vec<Return> = sqlx::query_as(
            "SELECT recovery.*, apps.name, apps.kind,
             EXISTS (SELECT 1 FROM volumes WHERE volumes.app_id = apps.id) AS has_data
             FROM recovery JOIN apps ON apps.id = recovery.app_id
             ORDER BY apps.kind = 'app', has_data = 0, apps.name",
        )
        .fetch_all(&self.0.db)
        .await?;
        let current = self.0.apps.current_deploys().await?;
        for row in rows.iter_mut().filter(|row| row.status == "failed") {
            // Someone took care of it in another way.
            if is_newer(&current, row) {
                (row.status, row.error) = ("succeeded".into(), None);
            }
        }
        Ok(rows)
    }

    /// Tries again to bring back an app. With `empty`, folders that no backup
    /// has start with nothing in them.
    pub async fn retry(&self, name: &str, empty: bool) -> Result<()> {
        let rows = self.list().await?;
        let row = rows.iter().find(|row| row.name == name);
        let row = row.filter(|row| row.status == "failed").ok_or_else(|| {
            Error::Conflict(format!("{name} is not waiting for another attempt."))
        })?;
        sqlx::query(
            "UPDATE recovery SET status = 'waiting', error = NULL, empty = ?
             WHERE app_id = ? AND status = 'failed'",
        )
        .bind(empty || row.empty)
        .bind(row.app_id)
        .execute(&self.0.db)
        .await?;
        self.0.wake.notify_one();
        Ok(())
    }

    /// Forgets how it went.
    pub async fn dismiss(&self) -> Result<()> {
        let unfinished = |row: &Return| matches!(row.status.as_str(), "waiting" | "active");
        if self.list().await?.iter().any(unfinished) {
            return Err(Error::Conflict("Some apps are still coming back.".into()));
        }
        sqlx::query("DELETE FROM recovery")
            .execute(&self.0.db)
            .await?;
        Ok(())
    }

    /// Brings back the apps that are waiting, one at a time, because each can
    /// need a build or a lot of data.
    pub async fn watch(self) {
        while let Err(err) = self.start_over().await {
            eprintln!("error: could not go on with the recovery: {err}");
            sleep(LOOK_AGAIN).await;
        }
        loop {
            // It cannot work before that, and waiting is not a failure.
            while !self.0.apps.is_ready() {
                sleep(LOOK_AGAIN).await;
            }
            match self.next().await {
                Ok(true) => {}
                Ok(false) => self.0.wake.notified().await,
                Err(err) => {
                    eprintln!("error: could not go on with the recovery: {err}");
                    sleep(LOOK_AGAIN).await;
                }
            }
        }
    }

    /// The panel stopped in the middle of one.
    async fn start_over(&self) -> Result<()> {
        sqlx::query("UPDATE recovery SET status = 'waiting' WHERE status = 'active'")
            .execute(&self.0.db)
            .await?;
        Ok(())
    }

    /// Returns whether there was one waiting.
    async fn next(&self) -> Result<bool> {
        let rows = self.list().await?;
        let Some(row) = rows.into_iter().find(|row| row.status == "waiting") else {
            return Ok(false);
        };
        self.set(&row, "active", None).await?;
        let (status, error) = match self.bring_app(&row).await {
            Ok(()) => ("succeeded", None),
            Err(err) => ("failed", Some(err.to_string())),
        };
        while let Err(err) = self.set(&row, status, error.as_deref()).await {
            eprintln!("error: could not record how {} came back: {err}", row.name);
            sleep(LOOK_AGAIN).await;
        }
        Ok(true)
    }

    async fn set(&self, row: &Return, status: &str, error: Option<&str>) -> Result<()> {
        sqlx::query("UPDATE recovery SET status = ?, error = ? WHERE app_id = ?")
            .bind(status)
            .bind(error)
            .bind(row.app_id)
            .execute(&self.0.db)
            .await?;
        Ok(())
    }

    async fn bring_app(&self, row: &Return) -> Result<()> {
        let (apps, engine) = (&self.0.apps, &self.0.engine);
        let app = apps.get(&row.name).await?;
        // It can be back already, when the panel stopped right after that.
        if !is_newer(&apps.current_deploys().await?, row) {
            let folders = apps.folders(app.id).await?;
            if row.empty {
                for folder in &folders {
                    engine.create_volume(&folder.name, None).await?;
                }
            }
            match &row.backup {
                Some(key) if !folders.is_empty() => {
                    let storage = self.0.backups.storage().await?;
                    let key = key.clone();
                    apps.restore(&app, Backup { storage, key }).await?;
                }
                None if !folders.is_empty() && !row.empty => {
                    return Err(Error::NotFound(
                        "There is no good backup of its data in the storage, so it was not \
                         started. Starting it anyway begins with nothing in its folders."
                            .into(),
                    ));
                }
                _ => apps.restart(&app).await?,
            }
            self.deployed(&app).await?;
        }
        self.forget_missing(&app).await?;
        if !row.starts {
            apps.stop(&app).await?;
        }
        Ok(())
    }

    /// Waits for the deploy that just started.
    async fn deployed(&self, app: &App) -> Result<()> {
        loop {
            let latest = self.0.apps.latest_deploys(i64::MAX).await?.remove(&app.id);
            let Some(deploy) = latest else {
                return Err(Error::NotFound("The app was deleted.".into()));
            };
            match deploy.status.as_str() {
                "active" => sleep(LOOK_AGAIN).await,
                "succeeded" => return Ok(()),
                _ => return Err(Error::Internal(deploy.error.unwrap_or_default())),
            }
        }
    }

    /// The names that its folders got before their data came. They would look
    /// like data that a restore replaced, and that can come back.
    async fn forget_missing(&self, app: &App) -> Result<()> {
        let retired: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM volumes WHERE app_id = ? AND retired_at IS NOT NULL",
        )
        .bind(app.id)
        .fetch_all(&self.0.db)
        .await?;
        for name in retired {
            if !self.0.engine.has_volume(&name).await? {
                sqlx::query("DELETE FROM volumes WHERE name = ?")
                    .bind(name)
                    .execute(&self.0.db)
                    .await?;
            }
        }
        Ok(())
    }
}

/// Whether an app ran here after it came from the other server.
fn is_newer(current: &HashMap<i64, Deploy>, row: &Return) -> bool {
    current
        .get(&row.app_id)
        .is_some_and(|deploy| deploy.id > row.deploy_id)
}

/// Reaches the storage, and lists the backups that the key opens.
async fn find(mut to: Destination, key: &Key) -> Result<(Storage, Destination, Vec<Copy>)> {
    to.normalize();
    to.bucket_in_host = false;
    let storage = Storage::new(&to)?;
    match panel_backup::copies(&storage, key).await {
        Ok(copies) => Ok((storage, to, copies)),
        Err(err) => {
            // Some services only know a bucket by the name of its own server.
            to.bucket_in_host = true;
            let storage = Storage::new(&to)?;
            match panel_backup::copies(&storage, key).await {
                Ok(copies) => Ok((storage, to, copies)),
                Err(_) => Err(Error::Invalid(err.to_string())),
            }
        }
    }
}

/// Finds the data of each app. The panel may have been copied hours before the
/// last backup of an app, so this looks in the storage too.
async fn plan(staged: &Staged) -> Result<Vec<Planned>> {
    let Staged { db, storage, .. } = staged;
    let instance: String = sqlx::query_scalar("SELECT value FROM settings WHERE key = 'instance'")
        .fetch_one(db)
        .await?;
    let apps: Vec<App> = sqlx::query_as("SELECT * FROM apps ORDER BY name")
        .fetch_all(db)
        .await?;
    let mut planned = Vec::new();
    for app in apps {
        let deploy_id = sqlx::query_scalar(
            "SELECT max(id) FROM deploys WHERE app_id = ? AND status = 'succeeded'",
        )
        .bind(app.id)
        .fetch_one(db)
        .await?;
        let has_data = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM volumes
             WHERE app_id = ? AND deploy_id IS NULL AND retired_at IS NULL)",
        )
        .bind(app.id)
        .fetch_one(db)
        .await?;
        let (mut backup, mut unknown) = (None, Vec::new());
        if has_data {
            let known: Vec<(String, bool)> = sqlx::query_as(
                "SELECT key, test_error IS NULL FROM backups
                 WHERE app_id = ? AND key IS NOT NULL",
            )
            .bind(app.id)
            .fetch_all(db)
            .await?;
            let files = storage.list_in(&format!("{}/", app.name)).await?;
            let files = files.into_iter().map(|file| (file.key, file.size));
            let good = good_backups(
                &app.name,
                app.kind,
                app.created_at,
                &known,
                files,
                origin(&instance),
            );
            backup = good.last().map(|(found, _)| found.clone());
            let new = good.into_iter().filter(|(_, is_known)| !is_known);
            unknown = new.map(|(found, _)| found).collect();
        }
        planned.push(Planned {
            app,
            deploy_id,
            has_data,
            backup,
            unknown,
        });
    }
    Ok(planned)
}

/// The good backups of an app among the files in the storage, from the oldest,
/// with whether the panel knows each. `known` says which ones are good.
fn good_backups(
    app: &str,
    kind: Kind,
    created_at: i64,
    known: &[(String, bool)],
    files: impl Iterator<Item = (String, i64)>,
    origin: &str,
) -> Vec<(Found, bool)> {
    // The files may be in another folder of the storage by now.
    let name = |key: &str| key.rsplitn(3, '/').take(2).map(str::to_owned).collect();
    let known: HashMap<Vec<String>, bool> =
        known.iter().map(|(key, good)| (name(key), *good)).collect();
    let mut good: Vec<_> = files
        .filter_map(|(key, size)| {
            let parts: Vec<String> = name(&key);
            let (_, at) = parse_name(&format!("{app}/{}", parts[0]), kind)?;
            let at = parse_time(&at)? / 1_000_000_000;
            let found = Found { key, size, at };
            match known.get(&parts) {
                Some(good) => good.then_some((found, true)),
                // Another server, or an app that had this name before, can have
                // files there too.
                None => (parts[0].contains(&format!("Z-{origin}")) && at >= created_at)
                    .then_some((found, false)),
            }
        })
        .collect();
    good.sort_by_key(|(found, _)| found.at);
    good
}

/// Makes the panel fit this server. Names and ids in Docker belong to the
/// other one, and must not lead to anything here.
async fn change(staged: &Staged, planned: Vec<Planned>, engine: &Engine) -> Result<()> {
    let mut destination = staged.destination.clone();
    let secrets = Secrets::open(&staged.dir).map_err(internal)?;
    let sealed = Sealed::new(staged.db.clone(), secrets);
    let saved: Option<Destination> = sealed.get(backups::SETTINGS).await?;
    let same = saved.filter(|saved| saved.same_place(&destination));
    destination.since = same.map_or_else(now, |saved| saved.since);
    sealed.set(backups::SETTINGS, &destination).await?;

    let mut tx = staged.db.begin().await?;
    for query in [
        "DELETE FROM sessions",
        // Other programs reached the old server with these.
        "DELETE FROM access_tokens",
        // Apps that did not come back the last time still have to.
        "UPDATE apps SET stopped = 0 WHERE id IN
         (SELECT app_id FROM recovery WHERE status <> 'succeeded' AND starts = 1)",
        "DELETE FROM recovery",
        "UPDATE deploys SET image_id = NULL, own_image = 0",
        "UPDATE deploys SET status = 'failed', finished_at = started_at,
         error = 'The server was lost during this deploy.' WHERE status = 'active'",
        "UPDATE backups SET status = 'failed', finished_at = started_at,
         error = 'The server was lost during this backup.'
         WHERE status = 'active' AND key IS NULL",
        "DELETE FROM volumes WHERE deploy_id IS NOT NULL OR retired_at IS NOT NULL",
    ] {
        sqlx::query(query).execute(&mut *tx).await?;
    }
    sqlx::query("UPDATE settings SET value = ? WHERE key = 'instance'")
        .bind(engine.instance())
        .execute(&mut *tx)
        .await?;
    let volumes: Vec<(String, String)> = sqlx::query_as(
        "SELECT volumes.name, apps.name FROM volumes JOIN apps ON apps.id = volumes.app_id",
    )
    .fetch_all(&mut *tx)
    .await?;
    for (old, app) in volumes {
        sqlx::query("UPDATE volumes SET name = ? WHERE name = ?")
            .bind(engine.volume_name(&app, &auth::token()?[..8]))
            .bind(old)
            .execute(&mut *tx)
            .await?;
    }
    let was_stopped: HashSet<i64> = sqlx::query_scalar("SELECT id FROM apps WHERE stopped = 1")
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .collect();
    for Planned {
        app,
        deploy_id,
        has_data,
        backup,
        unknown,
    } in planned
    {
        for found in unknown {
            sqlx::query(
                "INSERT INTO backups
                 (app_id, scheduled, status, key, size, started_at, finished_at)
                 VALUES (?1, 1, 'succeeded', ?2, ?3, ?4, ?4)",
            )
            .bind(app.id)
            .bind(found.key)
            .bind(found.size)
            .bind(found.at)
            .execute(&mut *tx)
            .await?;
        }
        let starts = !was_stopped.contains(&app.id);
        // One that never ran says so itself, and one that was stopped and has no
        // data is fine as it is.
        let Some(deploy_id) = deploy_id.filter(|_| starts || has_data) else {
            continue;
        };
        sqlx::query("UPDATE apps SET stopped = 1 WHERE id = ?")
            .bind(app.id)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "INSERT INTO recovery (app_id, starts, deploy_id, backup, backup_at)
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(app.id)
        .bind(starts)
        .bind(deploy_id)
        .bind(backup.as_ref().map(|found| &found.key))
        .bind(backup.as_ref().map(|found| found.at))
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

fn internal(err: impl std::fmt::Display) -> Error {
    Error::Internal(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panel_takes_the_place_of_another_even_after_an_interruption() {
        let data = std::env::temp_dir().join(format!("plainship-finish-{}", std::process::id()));
        let _ = fs::remove_dir_all(&data);
        let write = |file: &str, text: &str| {
            let file = data.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        };
        let read = |file: &str| fs::read_to_string(data.join(file)).ok();
        let [new, old] = ["new", "old"].map(|text| Some(text.to_owned()));
        write("plainship.db", "old");
        write("plainship.db-wal", "old");
        write("secret.key", "old");

        // One that was not ready is nothing.
        write("recovery.next/whole/plainship.db", "half");
        finish(&data).unwrap();
        assert!(!data.join(WORK).exists());
        assert_eq!(read("plainship.db"), old);
        assert_eq!(read("plainship.db-wal"), old);

        write("recovery/plainship.db", "new");
        write("recovery/secret.key", "new");
        finish(&data).unwrap();
        assert_eq!(
            (read("plainship.db"), read("secret.key")),
            (new.clone(), new.clone())
        );
        assert_eq!(read("plainship.db-wal"), None);
        assert!(!data.join(READY).exists());

        // Interrupted between the two files.
        write("plainship.db", "old");
        write("recovery/plainship.db", "new");
        finish(&data).unwrap();
        assert_eq!(
            (read("plainship.db"), read("secret.key")),
            (new.clone(), new.clone())
        );

        // Interrupted before the directory was gone, and with a log that is new.
        write("plainship.db-wal", "new");
        fs::create_dir(data.join(READY)).unwrap();
        finish(&data).unwrap();
        assert_eq!(read("plainship.db-wal"), new);
        fs::remove_dir_all(&data).unwrap();
    }

    #[test]
    fn only_backups_of_this_app_on_that_server_count() {
        let known = [
            (
                "backups/db/2026-12-23T03-00-00Z-aaaaaa.files.tar.gz".to_owned(),
                true,
            ),
            (
                "backups/db/2026-12-24T03-00-00Z-bbbbbb.files.tar.gz".to_owned(),
                false,
            ),
        ];
        let files = [
            // In another folder than before.
            "moved/db/2026-12-23T03-00-00Z-aaaaaa.files.tar.gz",
            // It did not work in a test.
            "moved/db/2026-12-24T03-00-00Z-bbbbbb.files.tar.gz",
            // After the copy of the panel.
            "moved/db/2026-12-24T09-00-00Z-abc1239999.files.tar.gz",
            // Of another server.
            "moved/db/2026-12-24T10-00-00Z-fff1239999.files.tar.gz",
            // Of an app with the same name that was deleted.
            "moved/db/2026-01-01T10-00-00Z-abc1239999.files.tar.gz",
            "moved/db/notes.txt",
        ];
        let files = files.map(|key| (key.to_owned(), 1));
        let good = good_backups(
            "db",
            Kind::App,
            1_798_000_000,
            &known,
            files.into_iter(),
            "abc123",
        );
        let good: Vec<_> = good
            .iter()
            .map(|(found, known)| (&found.key[9..28], *known))
            .collect();
        assert_eq!(
            good,
            [
                ("2026-12-23T03-00-00", true),
                ("2026-12-24T09-00-00", false)
            ]
        );
    }
}
