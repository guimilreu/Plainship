//! Databases, the folders where apps keep their data, and what a backup of
//! each is made of.

use std::{collections::HashMap, time::Duration};

use axum::body::Bytes;
use futures_util::{Stream, TryStreamExt, future::BoxFuture, stream};
use serde::{Deserialize, Serialize};
use tokio::{
    sync::mpsc,
    time::{Instant, sleep},
};

use super::{App, Apps, Deploy, env_context, mongo, mysql, taken, valid_memory, valid_name};
use crate::{
    auth,
    db::now,
    docker::{Folder, Helper},
    error::{Error, Result},
    journal::Journal,
    storage::{Storage, decompress, read_tar},
};

/// How long data that was replaced can still come back.
pub const KEPT_SECONDS: i64 = 3 * 86_400;
const MAX_FOLDERS: usize = 10;
/// Where the folders of an app are, one inside the other, when they are copied.
const COPIED: &str = "/plainship";
/// How long a database has to start with nothing in it.
const START_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(rename_all = "snake_case")]
pub enum Kind {
    App,
    Postgres,
    Redis,
    Mysql,
    Mariadb,
    Mongodb,
}

impl Kind {
    /// The end of the names of its backups.
    pub fn extension(self) -> &'static str {
        match self {
            Self::App => "files.tar.gz",
            Self::Postgres => "postgres.sql.gz",
            Self::Redis => "redis.rdb.gz",
            Self::Mysql => "mysql.sql.gz",
            Self::Mariadb => "mariadb.sql.gz",
            Self::Mongodb => "mongodb.archive.gz",
        }
    }

    pub fn versions(self) -> &'static [&'static str] {
        match self {
            Self::App => &[],
            Self::Postgres => &["18", "17", "16", "15", "14"],
            Self::Redis => &["8", "7"],
            // Only the ones that get corrections for years.
            Self::Mysql => &["9.7", "8.4"],
            Self::Mariadb => &["12.3", "11.8", "11.4", "10.11"],
            Self::Mongodb => &["9.0", "8.0", "7.0"],
        }
    }

    /// Where the image of a version keeps the data.
    fn folder(self, version: &str) -> &'static str {
        match self {
            // The official image changed it, so that upgrades are easier.
            Self::Postgres if version >= "18" => "/var/lib/postgresql",
            Self::Postgres => "/var/lib/postgresql/data",
            Self::App | Self::Redis => "/data",
            Self::Mysql | Self::Mariadb => "/var/lib/mysql",
            Self::Mongodb => "/data/db",
        }
    }

    /// How many bytes a backup with this much in it takes once it is restored,
    /// at the very least.
    pub fn room_for(self, content: i64) -> i64 {
        const MB: i64 = 1024 * 1024;
        let (times, empty) = match self {
            Self::App => (1, 0),
            // The file of the backup, and the one that Redis writes from it.
            Self::Redis => (2, 0),
            Self::Postgres => (1, 50 * MB),
            Self::Mysql | Self::Mariadb | Self::Mongodb => (1, 200 * MB),
        };
        content.saturating_mul(times).saturating_add(empty)
    }

    pub fn valid_memory(self, memory_mb: i64) -> Result<()> {
        valid_memory(memory_mb)?;
        let (name, least) = match self {
            Self::App | Self::Redis => return Ok(()),
            Self::Postgres => ("PostgreSQL", 256),
            Self::Mariadb => ("MariaDB", 256),
            Self::Mysql => ("MySQL", 512),
            // With less, it is killed while it starts.
            Self::Mongodb => ("MongoDB", 512),
        };
        if memory_mb < least {
            return Err(Error::Invalid(format!(
                "Give {name} at least {least} MB of memory."
            )));
        }
        Ok(())
    }
}

/// A backup to bring back.
#[derive(Clone)]
pub struct Backup {
    pub storage: Storage,
    pub key: String,
}

/// Where to load a backup: folders with nothing in them.
pub struct Target<'a> {
    /// Marks the containers that are created on the way.
    pub task: &'a str,
    pub kind: Kind,
    pub image: &'a str,
    pub memory_mb: i64,
    pub folders: &'a [Folder],
    /// The password that the database gets, whatever it was before.
    pub password: &'a str,
}

/// Data that an app used before a restore, and can use again.
#[derive(Serialize)]
pub struct Replaced {
    /// When something else took its place, which also says which one it is.
    at: i64,
    until: i64,
}

/// What loading a backup found out.
pub struct Loaded {
    /// What is inside, when it can tell.
    pub contents: Option<String>,
    /// The folders that the backup says nothing about.
    missing: Vec<String>,
}

impl Loaded {
    pub(super) fn whole(contents: Option<String>) -> Self {
        Self {
            contents,
            missing: Vec::new(),
        }
    }
}

impl Apps {
    pub async fn create_database(
        &self,
        name: &str,
        kind: Kind,
        version: &str,
        memory_mb: i64,
    ) -> Result<App> {
        valid_name(name)?;
        kind.valid_memory(memory_mb)?;
        if !kind.versions().contains(&version) {
            return Err(Error::Invalid("There is no such version.".into()));
        }
        if kind == Kind::Mongodb {
            mongo::refuse_old_processor().await?;
        }
        let (image, variables) = match kind {
            Kind::Postgres => (
                format!("postgres:{version}-alpine"),
                vec![
                    ("POSTGRES_PASSWORD", password()?),
                    ("POSTGRES_DB", "app".into()),
                ],
            ),
            Kind::Mysql | Kind::Mariadb => (
                match kind {
                    Kind::Mysql => format!("mysql:{version}"),
                    _ => format!("mariadb:{version}"),
                },
                vec![
                    ("MYSQL_ROOT_PASSWORD", password()?),
                    ("MYSQL_DATABASE", "app".into()),
                ],
            ),
            Kind::Mongodb => (
                format!("mongo:{version}"),
                vec![
                    ("MONGO_INITDB_ROOT_USERNAME", "root".into()),
                    ("MONGO_INITDB_ROOT_PASSWORD", password()?),
                    (mongo::HOST, name.into()),
                ],
            ),
            // The programs in the image read it too, so nothing has to pass it.
            _ => (
                format!("redis:{version}-alpine"),
                vec![("REDISCLI_AUTH", password()?)],
            ),
        };
        let mut tx = self.db.begin().await?;
        let app: App = sqlx::query_as(
            "INSERT INTO apps (name, kind, image, memory_mb, created_at) VALUES (?, ?, ?, ?, ?)
             ON CONFLICT (name) DO NOTHING RETURNING *",
        )
        .bind(name)
        .bind(kind)
        .bind(image)
        .bind(memory_mb)
        .bind(now())
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| taken(name))?;
        for (key, value) in variables {
            sqlx::query("INSERT INTO env (app_id, key, value) VALUES (?, ?, ?)")
                .bind(app.id)
                .bind(key)
                .bind(self.secrets.encrypt(&env_context(&app, key), &value)?)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("INSERT INTO volumes (name, app_id, path) VALUES (?, ?, ?)")
            .bind(self.new_volume(&app)?)
            .bind(app.id)
            .bind(kind.folder(version))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        self.deploy(&app, None).await?;
        Ok(app)
    }

    pub(super) fn new_volume(&self, app: &App) -> Result<String> {
        Ok(self.engine.volume_name(&app.name, &auth::token()?[..8]))
    }

    async fn password(&self, app: &App) -> Result<String> {
        let name = match app.kind {
            Kind::App => return Ok(String::new()),
            Kind::Postgres => "POSTGRES_PASSWORD",
            Kind::Redis => "REDISCLI_AUTH",
            Kind::Mysql | Kind::Mariadb => "MYSQL_ROOT_PASSWORD",
            Kind::Mongodb => "MONGO_INITDB_ROOT_PASSWORD",
        };
        let found = self.env(app).await?.into_iter().find(|v| v.key == name);
        found
            .map(|variable| variable.value)
            .ok_or_else(|| Error::Internal("The password of this database is missing.".into()))
    }

    /// What other apps use to connect to a database.
    pub async fn connection(&self, app: &App) -> Result<Option<String>> {
        let (name, password) = (&app.name, self.password(app).await?);
        Ok(match app.kind {
            Kind::App => None,
            Kind::Postgres => Some(format!("postgres://postgres:{password}@{name}:5432/app")),
            Kind::Redis => Some(format!("redis://default:{password}@{name}:6379")),
            // What apps use for both, because they speak the same language.
            Kind::Mysql | Kind::Mariadb => Some(format!("mysql://root:{password}@{name}:3306/app")),
            Kind::Mongodb => Some(format!(
                "mongodb://root:{password}@{name}:27017/app?authSource=admin"
            )),
        })
    }

    pub async fn folders(&self, app_id: i64) -> Result<Vec<Folder>> {
        let folders = sqlx::query_as(
            "SELECT name, path FROM volumes
             WHERE app_id = ? AND deploy_id IS NULL AND retired_at IS NULL ORDER BY path",
        );
        Ok(folders.bind(app_id).fetch_all(&self.db).await?)
    }

    /// Where the image of an app keeps data that goes away with the container.
    pub async fn lost_folders(&self, app: &App) -> Result<Vec<String>> {
        let current = self.current_deploys().await?.remove(&app.id);
        let Some(image) = current.and_then(|deploy| deploy.image_id) else {
            return Ok(Vec::new());
        };
        // It is only advice, so it can be missing.
        let mut lost = self.engine.image_folders(&image).await.unwrap_or_default();
        let kept = self.folders(app.id).await?;
        lost.retain(|path| {
            let path = path.trim_end_matches('/');
            !kept.iter().any(|kept| {
                path.strip_prefix(&kept.path)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            })
        });
        Ok(lost)
    }

    /// Whether there is a volume of the app on this server, used or not.
    pub async fn has_data(&self, app_id: i64) -> Result<bool> {
        let found = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM volumes WHERE app_id = ?)");
        Ok(found.bind(app_id).fetch_one(&self.db).await?)
    }

    /// The folders of every app that has any.
    pub async fn all_folders(&self) -> Result<HashMap<i64, Vec<String>>> {
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT app_id, path FROM volumes WHERE deploy_id IS NULL AND retired_at IS NULL
             ORDER BY path",
        )
        .fetch_all(&self.db)
        .await?;
        let mut folders: HashMap<_, Vec<_>> = HashMap::new();
        for (app_id, path) in rows {
            folders.entry(app_id).or_default().push(path);
        }
        Ok(folders)
    }

    /// Chooses which folders of an app outlive its containers. The data of one
    /// that is removed stays for a few days, and comes back with its folder.
    pub async fn set_folders(&self, app: &App, paths: &[String]) -> Result<()> {
        if app.kind != Kind::App {
            return Err(Error::Invalid("A database chooses its own folder.".into()));
        }
        let paths = normalize_folders(paths)?;
        let guard = self.lock(app).await?;
        let app = self.get(&app.name).await?;
        let current = self.folders(app.id).await?;
        let ran = self.current_deploys().await?.remove(&app.id);
        if let Some(ran) = ran.filter(|_| !app.stopped) {
            return self.deploy_folders(guard, &app, ran, paths).await;
        }
        let mut wanted = Vec::new();
        for path in &paths {
            let known = current.iter().find(|folder| folder.path == *path);
            let name = match known {
                Some(folder) => folder.name.clone(),
                None => match self.last_retired(&app, path).await? {
                    Some(name) => name,
                    // Its files are still in the container of its last version.
                    None if app.stopped => {
                        return Err(Error::Conflict(format!(
                            "Start {} first, so that the files that it already has in {path} can \
                             be copied.",
                            app.name
                        )));
                    }
                    None => self.new_volume(&app)?,
                },
            };
            wanted.push((name, path));
        }
        let mut tx = self.db.begin().await?;
        for folder in current.iter().filter(|f| !paths.contains(&f.path)) {
            sqlx::query("UPDATE volumes SET retired_at = ? WHERE name = ?")
                .bind(now())
                .bind(&folder.name)
                .execute(&mut *tx)
                .await?;
        }
        for (name, path) in wanted {
            sqlx::query(
                "INSERT INTO volumes (name, app_id, path) VALUES (?, ?, ?)
                 ON CONFLICT (name) DO UPDATE SET retired_at = NULL",
            )
            .bind(name)
            .bind(app.id)
            .bind(path)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        self.apply(guard, &app).await
    }

    async fn last_retired(&self, app: &App, path: &str) -> Result<Option<String>> {
        let found = sqlx::query_scalar(
            "SELECT name FROM volumes WHERE app_id = ? AND path = ? AND retired_at IS NOT NULL
             ORDER BY retired_at DESC LIMIT 1",
        );
        Ok(found
            .bind(app.id)
            .bind(path)
            .fetch_optional(&self.db)
            .await?)
    }

    /// The folders for a deploy that changes which ones there are, and the new
    /// ones among them, which are empty. Nothing changes until it works.
    pub(super) async fn change_folders(
        &self,
        app: &App,
        deploy: &Deploy,
        paths: Vec<String>,
    ) -> Result<(Vec<Folder>, Vec<Folder>)> {
        let current = self.folders(app.id).await?;
        let (mut folders, mut new) = (Vec::new(), Vec::new());
        for path in paths {
            if let Some(known) = current.iter().find(|folder| folder.path == path) {
                folders.push(known.clone());
                continue;
            }
            let folder = match self.last_retired(app, &path).await? {
                Some(name) => {
                    sqlx::query("UPDATE volumes SET deploy_id = ? WHERE name = ?")
                        .bind(deploy.id)
                        .bind(&name)
                        .execute(&self.db)
                        .await?;
                    Folder { name, path }
                }
                None => {
                    let folder = self.volume_for(app, deploy, path).await?;
                    new.push(folder.clone());
                    folder
                }
            };
            folders.push(folder);
        }
        Ok((folders, new))
    }

    /// An empty volume that goes away with the deploy if it does not work.
    async fn volume_for(&self, app: &App, deploy: &Deploy, path: String) -> Result<Folder> {
        let name = self.new_volume(app)?;
        // Written down first, so that it is never forgotten.
        sqlx::query("INSERT INTO volumes (name, app_id, path, deploy_id) VALUES (?, ?, ?, ?)")
            .bind(&name)
            .bind(app.id)
            .bind(&path)
            .bind(deploy.id)
            .execute(&self.db)
            .await?;
        self.engine.create_volume(&name, None).await?;
        Ok(Folder { name, path })
    }

    /// Fills new folders with what the last version has there, which would go
    /// away with its container.
    pub(super) async fn copy_files(
        &self,
        app: &App,
        deploy: &Deploy,
        image: &str,
        new: &[Folder],
        journal: &Journal,
    ) -> Result<()> {
        let Some(container) = self.container(app.id).await?.filter(|_| !new.is_empty()) else {
            return Ok(());
        };
        let task = task(deploy);
        let folders = copied(new);
        let helper = self.helper(app, image, &task, &folders).await?;
        for (folder, copy) in new.iter().zip(&folders) {
            let files = self
                .engine
                .archive_if_there(&container.id, &folder.path)
                .await?;
            let Some(files) = files else { continue };
            journal.write(&format!("Copying what it already has in {}", folder.path));
            // The tar starts with the folder itself, which has an owner too.
            let above = copy.path.rsplit_once('/').map_or("/", |(above, _)| above);
            let files = whole_tar(files).map_err(std::io::Error::other);
            self.engine.unpack(&helper, above, files).await?;
        }
        self.engine.clean_up(Some(&task)).await
    }

    /// Docker creates a volume that is missing, with nothing in it, and then
    /// an app that lost its data looks like it works.
    pub(super) async fn refuse_without_data(&self, app: &App, folders: &[Folder]) -> Result<()> {
        if !self.current_deploys().await?.contains_key(&app.id) {
            return Ok(());
        }
        for Folder { name, path } in folders {
            if !self.engine.has_volume(name).await? {
                return Err(Error::Internal(format!(
                    "The data in {path} is missing, so nothing was changed. Docker does not have \
                     the volume {name}."
                )));
            }
        }
        Ok(())
    }

    /// The data from before each restore, from the newest, while it can come
    /// back.
    pub async fn replaced(&self, app: &App) -> Result<Vec<Replaced>> {
        let times: Vec<i64> = sqlx::query_scalar(
            "SELECT DISTINCT old.retired_at FROM volumes AS old JOIN volumes AS used
             ON used.app_id = old.app_id AND used.path = old.path
             AND used.deploy_id IS NULL AND used.retired_at IS NULL
             WHERE old.app_id = ? AND old.retired_at IS NOT NULL ORDER BY old.retired_at DESC",
        )
        .bind(app.id)
        .fetch_all(&self.db)
        .await?;
        let replaced = |at| Replaced {
            at,
            until: at + KEPT_SECONDS,
        };
        Ok(times.into_iter().map(replaced).collect())
    }

    /// Whether something of the app would stay in the storage without it.
    pub async fn has_backups(&self, app_id: i64) -> Result<bool> {
        let found = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM backups
             WHERE app_id = ? AND status = 'succeeded' AND key IS NOT NULL)",
        );
        Ok(found.bind(app_id).fetch_one(&self.db).await?)
    }

    pub(super) async fn refuse_during_backup(&self, app: &App) -> Result<()> {
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM backups WHERE app_id = ? AND status = 'active')",
        )
        .bind(app.id)
        .fetch_one(&self.db)
        .await?;
        if active {
            return Err(Error::Conflict(format!(
                "A backup of {} is being made. Cancel it, or wait until it finishes.",
                app.name
            )));
        }
        Ok(())
    }

    /// What is wrong with the last backup of each app.
    pub async fn backup_problems(&self) -> Result<HashMap<i64, String>> {
        type Row = (i64, Option<String>, Option<String>);
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT app_id, error, test_error FROM backups WHERE id IN
             (SELECT max(id) FROM backups WHERE status IN ('succeeded', 'failed') GROUP BY app_id)
             AND (error IS NOT NULL OR test_error IS NOT NULL)",
        )
        .fetch_all(&self.db)
        .await?;
        let describe = |(app_id, error, test_error): Row| {
            let text = match (error, test_error) {
                (Some(error), _) => format!("The last backup failed. {error}"),
                (None, error) => format!(
                    "The last backup could not be restored in a test. {}",
                    error.unwrap_or_default()
                ),
            };
            (app_id, text)
        };
        let mut problems: HashMap<_, _> = rows.into_iter().map(describe).collect();
        // Ones that were canceled, or could not even start, say nothing.
        let late: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT apps.id, max(backups.started_at) AS last FROM apps
             JOIN backups ON backups.app_id = apps.id
             AND backups.status = 'succeeded' AND backups.test_error IS NULL
             LEFT JOIN backup_schedules AS schedule ON schedule.app_id = apps.id
             WHERE apps.stopped = 0 AND ifnull(schedule.every_hours, 24) > 0
             GROUP BY apps.id
             HAVING last < ?1 - 2 * 3600 * ifnull(schedule.every_hours, 24) - 3600",
        )
        .bind(now())
        .fetch_all(&self.db)
        .await?;
        for (app_id, last) in late {
            let days = (now() - last) / 86_400;
            let age = match days {
                0 => format!("{} hours", (now() - last) / 3600),
                1 => "a day".to_owned(),
                days => format!("{days} days"),
            };
            let text = format!("The last good backup is more than {age} old.");
            problems.entry(app_id).or_insert(text);
        }
        Ok(problems)
    }

    /// Fills new folders for a deploy that brings data back. The ones in use
    /// are not touched.
    pub(super) async fn restore_into_new(
        &self,
        app: &App,
        deploy: &Deploy,
        image: &str,
        backup: &Backup,
        journal: &Journal,
    ) -> Result<Vec<Folder>> {
        let current = self.folders(app.id).await?;
        let mut folders = Vec::new();
        for Folder { path, .. } in &current {
            folders.push(self.volume_for(app, deploy, path.clone()).await?);
        }
        journal.write(&format!("Bringing back {}", backup.key));
        let target = Target {
            task: &task(deploy),
            kind: app.kind,
            image,
            memory_mb: app.memory_mb,
            folders: &folders,
            password: &self.password(app).await?,
        };
        let content = backup.storage.download(&backup.key).await?;
        let loaded = self.load(&target, content).await?;
        if let Some(found) = loaded.contents {
            journal.write(&format!("It has {found}"));
        }
        if loaded.missing.len() == folders.len() {
            return Err(Error::Invalid(
                "The backup has none of the folders of this app.".into(),
            ));
        }
        // The app got this folder after the backup, which cannot say what it
        // had. Nothing in it must not mean that it was empty.
        for path in loaded.missing {
            journal.write(&format!(
                "The backup is from before {path}, so what is there stays"
            ));
            for folder in folders.iter_mut().filter(|folder| folder.path == path) {
                self.forget_volumes(vec![folder.name.clone()]).await?;
                folder.name = current
                    .iter()
                    .find(|known| known.path == path)
                    .map(|known| known.name.clone())
                    .unwrap_or_default();
            }
        }
        Ok(folders)
    }

    /// The data that was replaced at a moment, for a deploy that wants it.
    pub(super) async fn take_retired(
        &self,
        app: &App,
        deploy: &Deploy,
        retired_at: i64,
    ) -> Result<Vec<Folder>> {
        let mut folders = self.folders(app.id).await?;
        let mut found = false;
        for folder in &mut folders {
            let old: Option<String> = sqlx::query_scalar(
                "UPDATE volumes SET deploy_id = ? WHERE app_id = ? AND path = ?
                 AND retired_at = ? RETURNING name",
            )
            .bind(deploy.id)
            .bind(app.id)
            .bind(&folder.path)
            .bind(retired_at)
            .fetch_optional(&self.db)
            .await?;
            if let Some(old) = old {
                folder.name = old;
                found = true;
            }
        }
        if found {
            Ok(folders)
        } else {
            Err(Error::NotFound(
                "The data from before is not on the server anymore.".into(),
            ))
        }
    }

    /// Forgets the folders that a deploy brought and did not get to use.
    pub(super) async fn give_back_folders(&self, deploy_id: i64) -> Result<()> {
        sqlx::query(
            "UPDATE volumes SET deploy_id = NULL WHERE deploy_id = ? AND retired_at NOT NULL",
        )
        .bind(deploy_id)
        .execute(&self.db)
        .await?;
        let unfinished: Vec<String> =
            sqlx::query_scalar("SELECT name FROM volumes WHERE deploy_id = ?")
                .bind(deploy_id)
                .fetch_all(&self.db)
                .await?;
        self.forget_volumes(unfinished).await
    }

    /// Frees the space of data that was replaced some time ago.
    pub async fn forget_retired(&self) -> Result<()> {
        let old: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM volumes WHERE retired_at < ? AND deploy_id IS NULL",
        )
        .bind(now() - KEPT_SECONDS)
        .fetch_all(&self.db)
        .await?;
        self.forget_volumes(old).await
    }

    /// One that cannot go now does not keep the others here.
    pub(super) async fn forget_volumes(&self, names: Vec<String>) -> Result<()> {
        let mut result = Ok(());
        for name in names {
            if let Err(err) = self.engine.remove_volume(&name).await {
                result = Err(err);
                continue;
            }
            sqlx::query("DELETE FROM volumes WHERE name = ?")
                .bind(name)
                .execute(&self.db)
                .await?;
        }
        result
    }

    /// Whether a database takes connections. Always true for an app.
    pub(super) async fn takes_connections(&self, kind: Kind, id: &str) -> Result<bool> {
        Ok(match kind {
            Kind::App => true,
            // While it prepares the data for the first time, PostgreSQL only
            // listens inside the container, and not on the network.
            Kind::Postgres => {
                let command = ["pg_isready", "--host=127.0.0.1", "--username=postgres"];
                self.engine.exec(id, &command).await?.0 == 0
            }
            Kind::Redis => {
                let (_, answer) = self.engine.exec(id, &["redis-cli", "ping"]).await?;
                answer.contains("PONG")
            }
            Kind::Mysql | Kind::Mariadb => self.mysql_answers(kind, id).await?,
            Kind::Mongodb => self.mongo_answers(id).await?,
        })
    }

    /// Everything that an app has to keep, as it is now.
    pub async fn dump(
        &self,
        app: &App,
        container: &str,
        image: &str,
        task: &str,
    ) -> Result<Box<dyn Stream<Item = Result<Bytes>> + Send + Unpin>> {
        Ok(match app.kind {
            // All databases and users, because an app can create more of both.
            Kind::Postgres => {
                let command = [
                    "pg_dumpall",
                    "--username=postgres",
                    // Otherwise something that never ends would keep it waiting.
                    "--lock-wait-timeout=5min",
                ];
                Box::new(self.engine.output(container, &command).await?)
            }
            Kind::Redis => {
                let command = ["redis-cli", "--rdb", "-"];
                Box::new(without_marker(
                    self.engine.output(container, &command).await?,
                ))
            }
            Kind::Mysql | Kind::Mariadb => self.dump_mysql(app.kind, container).await?,
            Kind::Mongodb => Box::new(self.dump_mongo(container).await?),
            Kind::App => {
                let folders = copied(&self.folders(app.id).await?);
                let id = self.helper(app, image, task, &folders).await?;
                Box::new(whole_tar(self.engine.archive(&id, COPIED)))
            }
        })
    }

    async fn helper(
        &self,
        app: &App,
        image: &str,
        task: &str,
        folders: &[Folder],
    ) -> Result<String> {
        let helper = Helper {
            task,
            image,
            memory_mb: app.memory_mb,
            env: Vec::new(),
            // It never starts, but Docker wants to know.
            command: Some(vec!["true".into()]),
            folders,
            sandbox: false,
        };
        self.engine.create_helper(&helper).await
    }

    /// How many bytes a database takes on the disk.
    pub async fn database_size(&self, app: &App, container: &str) -> Result<Option<i64>> {
        match app.kind {
            Kind::App | Kind::Redis => return Ok(None),
            Kind::Postgres => {}
            Kind::Mysql | Kind::Mariadb | Kind::Mongodb => {
                let folders = self.folders(app.id).await?;
                let Some(folder) = folders.first() else {
                    return Ok(None);
                };
                // It fails when a file goes away meanwhile, and still counts.
                let (_, text) = self
                    .engine
                    .exec(container, &["du", "-sk", &folder.path])
                    .await?;
                return Ok(kilobytes(&text).map(|kb| kb * 1024));
            }
        }
        let query = "SELECT sum(pg_database_size(oid))::bigint FROM pg_database";
        Ok(self.query(container, "postgres", query).await?.parse().ok())
    }

    async fn query(&self, container: &str, database: &str, query: &str) -> Result<String> {
        let database = format!("--dbname={database}");
        let command = [
            "psql",
            "--username=postgres",
            "--no-psqlrc",
            "--tuples-only",
            "--no-align",
            &database,
            "--command",
            query,
        ];
        match self.engine.exec(container, &command).await? {
            (0, text) => Ok(text.trim().to_owned()),
            (_, text) => Err(Error::Internal(text.trim().to_owned())),
        }
    }

    /// Loads a backup into folders with nothing in them.
    pub async fn load(
        &self,
        to: &Target<'_>,
        backup: impl Stream<Item = Result<Bytes>> + Send + Unpin + 'static,
    ) -> Result<Loaded> {
        let loaded: BoxFuture<'_, _> = match to.kind {
            Kind::App => Box::pin(self.load_files(to, backup)),
            Kind::Postgres => Box::pin(self.load_postgres(to, backup)),
            Kind::Redis => Box::pin(self.load_redis(to, backup)),
            Kind::Mysql | Kind::Mariadb => Box::pin(self.load_mysql(to, backup)),
            Kind::Mongodb => Box::pin(self.load_mongo(to, backup)),
        };
        let loaded = loaded.await;
        self.engine.clean_up(Some(to.task)).await?;
        loaded
    }

    async fn load_files(
        &self,
        to: &Target<'_>,
        backup: impl Stream<Item = Result<Bytes>> + Send + Unpin + 'static,
    ) -> Result<Loaded> {
        let folders = copied(to.folders);
        let id = self
            .start_helper(to, &folders, Vec::new(), Some(&["true"]), false)
            .await?;
        // Docker does not say what was in there, so this reads it too.
        let (sender, receiver) = mpsc::channel::<Bytes>(4);
        let seen = Box::pin(stream::unfold(receiver, |mut receiver| async move {
            Some((Ok(receiver.recv().await?), receiver))
        }));
        let paths: Vec<String> = to.folders.iter().map(|f| f.path.clone()).collect();
        let looked = tokio::spawn(read_tar(seen, paths, |missing, kind, name| {
            if kind.is_dir() {
                let name = String::from_utf8_lossy(name);
                missing.retain(|path| format!("{COPIED}{path}")[1..] != *name.trim_matches('/'));
            }
        }));
        let backup = decompress(backup).and_then(move |chunk| {
            let sender = sender.clone();
            async move {
                let _ = sender.send(chunk.clone()).await;
                Ok(chunk)
            }
        });
        let backup = backup.map_err(std::io::Error::other);
        self.engine.unpack(&id, "/", backup).await?;
        let missing = looked
            .await
            .map_err(|err| Error::Internal(err.to_string()))??;
        // Anything outside of the folders would be lost with this container.
        let added = self.engine.added_files(&id).await?;
        if let Some(path) = outside(&added, &folders) {
            return Err(Error::Invalid(format!(
                "The backup also has files in {path}. Add that folder in Settings first."
            )));
        }
        Ok(Loaded {
            contents: None,
            missing,
        })
    }

    async fn load_postgres(
        &self,
        to: &Target<'_>,
        backup: impl Stream<Item = Result<Bytes>> + Send + Unpin + 'static,
    ) -> Result<Loaded> {
        // Without POSTGRES_DB, because the backup creates its own databases.
        let env = vec![format!("POSTGRES_PASSWORD={}", to.password)];
        let id = self.start_helper(to, to.folders, env, None, true).await?;
        self.wait_for_database(to.kind, &id).await?;
        let command = [
            "psql",
            "--username=postgres",
            "--dbname=postgres",
            "--no-psqlrc",
            "--quiet",
            "--output=/dev/null",
            "--set=ON_ERROR_STOP=1",
        ];
        let script = without_first_role(decompress(backup));
        self.engine.feed(&id, &command, script).await?;
        // The backup brought the password of its time. This comes on its own,
        // because a backup can end before its last line.
        let password = to.password.replace('\'', "''");
        let password = format!("ALTER ROLE postgres WITH PASSWORD '{password}';\n");
        let password = stream::iter([Ok(Bytes::from(password))]);
        let changed = self.engine.feed(&id, &command, password).await;
        // The reason could repeat the password.
        changed.map_err(|_| {
            Error::Internal("The restored database did not take its password.".into())
        })?;
        // Any app can create a database, with any name.
        let databases = r"SELECT 'dbname=''' ||
            replace(replace(datname, '\', '\\'), '''', '\''') || ''''
            FROM pg_database
            WHERE NOT datistemplate AND datallowconn AND datname !~ '[\n\r]'";
        let mut tables = 0;
        for database in self.query(&id, "postgres", databases).await?.lines() {
            let count = "SELECT count(*) FROM pg_stat_user_tables";
            tables += self
                .query(&id, database, count)
                .await?
                .parse::<i64>()
                .unwrap_or(0);
        }
        // Otherwise it would have to repair the data when it starts again.
        self.engine.stop(&id).await?;
        Ok(Loaded::whole(Some(count(tables, "table"))))
    }

    async fn load_redis(
        &self,
        to: &Target<'_>,
        backup: impl Stream<Item = Result<Bytes>> + Send + Unpin + 'static,
    ) -> Result<Loaded> {
        let id = self
            .start_helper(
                to,
                to.folders,
                Vec::new(),
                Some(&["sleep", "infinity"]),
                true,
            )
            .await?;
        let file = "/data/dump.rdb";
        let save = ["sh", "-c", "cat > /data/dump.rdb"];
        self.engine.feed(&id, &save, decompress(backup)).await?;
        if self.engine.exec(&id, &["redis-check-rdb", file]).await?.0 != 0 {
            return Err(Error::Internal("The backup is damaged.".into()));
        }
        // With the append-only file on, Redis ignores this file when it starts.
        // So it starts without, and writes the other one from what it read.
        let start = [
            "redis-server",
            "--daemonize",
            "yes",
            "--appendonly",
            "no",
            "--dir",
            "/data",
        ];
        self.engine.exec(&id, &start).await?;
        self.wait_for_database(to.kind, &id).await?;
        let cli = |args: &'static [&'static str]| {
            let command = [&["redis-cli"], args].concat();
            let (engine, id) = (self.engine.clone(), id.clone());
            async move { Ok::<_, Error>(engine.exec(&id, &command).await?.1) }
        };
        let keyspace = cli(&["info", "keyspace"]).await?;
        cli(&["config", "set", "appendonly", "yes"]).await?;
        let started = Instant::now();
        loop {
            let state = cli(&["info", "persistence"]).await?;
            let is = |field: &str| state.lines().any(|line| line.trim() == field);
            if is("aof_enabled:1")
                && is("aof_rewrite_in_progress:0")
                && is("aof_rewrite_scheduled:0")
                && is("aof_last_bgrewrite_status:ok")
            {
                break;
            }
            if started.elapsed() > START_TIMEOUT {
                return Err(Error::Internal("Redis could not save the data.".into()));
            }
            sleep(Duration::from_millis(300)).await;
        }
        cli(&["shutdown"]).await?;
        Ok(Loaded::whole(Some(count(keys(&keyspace), "key"))))
    }

    pub(super) async fn start_helper(
        &self,
        to: &Target<'_>,
        folders: &[Folder],
        env: Vec<String>,
        command: Option<&[&str]>,
        start: bool,
    ) -> Result<String> {
        let helper = Helper {
            task: to.task,
            image: to.image,
            memory_mb: to.memory_mb,
            env,
            command: command.map(|command| command.iter().map(|&arg| arg.to_owned()).collect()),
            folders,
            sandbox: false,
        };
        let id = self.engine.create_helper(&helper).await?;
        if start {
            self.engine.start(&id).await?;
        }
        Ok(id)
    }

    pub(super) async fn wait_for_database(&self, kind: Kind, id: &str) -> Result<()> {
        let started = Instant::now();
        while started.elapsed() < START_TIMEOUT {
            // An error means that it already ended, or did not start yet.
            if self.takes_connections(kind, id).await.unwrap_or(false) {
                return Ok(());
            }
            sleep(Duration::from_millis(500)).await;
        }
        let logs = self.engine.last_logs(id).await.unwrap_or_default();
        let last = logs.last().map(|line| line.text.trim().to_owned());
        Err(Error::Internal(format!(
            "The database for the backup did not start. {}",
            last.unwrap_or_default()
        )))
    }
}

/// What to run instead of what the image says.
pub(super) fn command(kind: Kind, memory_mb: i64) -> Option<Vec<String>> {
    match kind {
        Kind::App | Kind::Postgres => return None,
        Kind::Redis => {}
        Kind::Mysql | Kind::Mariadb => return Some(mysql::arguments(memory_mb, kind)),
        Kind::Mongodb => return Some(mongo::command()),
    }
    // Refusing to store more is better than being killed, and saving needs
    // some memory too. The password stays out of what Docker shows, and out of
    // the list of processes.
    let script = format!(
        "exec docker-entrypoint.sh redis-server - --appendonly yes --maxmemory {}mb <<END\n\
         requirepass $REDISCLI_AUTH\n\
         END\n",
        memory_mb * 3 / 4
    );
    Some(vec!["sh".into(), "-c".into(), script])
}

pub(super) fn task(deploy: &Deploy) -> String {
    format!("deploy-{}", deploy.id)
}

fn password() -> Result<String> {
    Ok(auth::token()?[..32].to_owned())
}

pub(super) fn count(number: i64, thing: &str) -> String {
    let plural = if number == 1 { "" } else { "s" };
    format!("{number} {thing}{plural}")
}

/// The total of `du`, which comes after its complaints.
fn kilobytes(du: &str) -> Option<i64> {
    du.lines().last()?.split_whitespace().next()?.parse().ok()
}

/// The number of keys in all databases, from `INFO keyspace`.
fn keys(info: &str) -> i64 {
    let keys = |line: &str| {
        let (_, rest) = line.split_once(":keys=")?;
        rest.split(',').next()?.parse::<i64>().ok()
    };
    info.lines().filter_map(keys).sum()
}

fn copied(folders: &[Folder]) -> Vec<Folder> {
    let copied = |folder: &Folder| Folder {
        name: folder.name.clone(),
        path: format!("{COPIED}{}", folder.path),
    };
    folders.iter().map(copied).collect()
}

/// A path that is not in any of the folders, as the app would see it.
fn outside<'a>(added: &'a [String], folders: &[Folder]) -> Option<&'a str> {
    added
        .iter()
        .filter_map(|path| Some((path, path.strip_prefix(COPIED)?)))
        .find(|(path, _)| {
            let inside = |a: &str, b: &str| a == b || a.starts_with(&format!("{b}/"));
            let known = |f: &Folder| inside(&f.path, path) || inside(path, &f.path);
            !folders.iter().any(known)
        })
        .map(|(_, path)| path)
}

/// The cluster already has the user that the backup starts by creating, and
/// everything after that line sets up that user anyway.
fn without_first_role(
    script: impl Stream<Item = Result<Bytes>> + Send + Unpin,
) -> impl Stream<Item = Result<Bytes>> + Send + Unpin {
    const ROLE: &str = "\nCREATE ROLE postgres;";
    /// Roles come before everything else.
    const FAR_ENOUGH: usize = 256 * 1024;
    Box::pin(stream::try_unfold(
        (script, Some(Vec::<u8>::new())),
        |(mut script, start)| async move {
            let Some(mut start) = start else {
                let chunk = script.try_next().await?;
                return Ok(chunk.map(|chunk| (chunk, (script, None))));
            };
            loop {
                let found = start.windows(ROLE.len()).position(|w| w == ROLE.as_bytes());
                if let Some(at) = found {
                    start.drain(at..at + ROLE.len());
                }
                let next = if found.is_some() || start.len() >= FAR_ENOUGH {
                    None
                } else {
                    script.try_next().await?
                };
                match next {
                    Some(chunk) => start.extend_from_slice(&chunk),
                    None => return Ok(Some((Bytes::from(start), (script, None)))),
                }
            }
        },
    ))
}

/// Redis marks the end of what it sends to a copy of itself with 40 letters
/// that are not part of the file. `redis-cli` removes them from a file, but
/// cannot from its output, and Redis refuses to load a file that has them.
fn without_marker(
    content: impl Stream<Item = Result<Bytes>> + Send + Unpin,
) -> impl Stream<Item = Result<Bytes>> + Send + Unpin {
    const MARKER: usize = 40;
    /// The last byte before the checksum, which has 8.
    const END: (usize, u8) = (MARKER + 9, 0xff);
    Box::pin(stream::try_unfold(
        Some((content, Vec::<u8>::new())),
        |state| async move {
            let Some((mut content, mut held)) = state else {
                return Ok(None);
            };
            while let Some(chunk) = content.try_next().await? {
                held.extend_from_slice(&chunk);
                if held.len() > END.0 {
                    let rest = held.split_off(held.len() - END.0);
                    return Ok(Some((Bytes::from(held), Some((content, rest)))));
                }
            }
            let marked = held.len() == END.0
                && held[0] == END.1
                && held[9..].iter().all(u8::is_ascii_hexdigit);
            if marked {
                held.truncate(9);
            }
            Ok(Some((Bytes::from(held), None)))
        },
    ))
}

/// Docker ends a tar without its last block when a file changed so much that
/// it could not go on, and says nothing else.
fn whole_tar(
    content: impl Stream<Item = Result<Bytes>> + Send + Unpin,
) -> impl Stream<Item = Result<Bytes>> + Send + Unpin {
    const END: usize = 1024;
    Box::pin(stream::try_unfold(
        (content, Vec::<u8>::new()),
        |(mut content, mut end)| async move {
            if let Some(chunk) = content.try_next().await? {
                end.extend_from_slice(&chunk[chunk.len().saturating_sub(END)..]);
                end.drain(..end.len().saturating_sub(END));
                return Ok(Some((chunk, (content, end))));
            }
            if end.len() == END && end.iter().all(|&byte| byte == 0) {
                Ok(None)
            } else {
                Err(Error::Internal(
                    "A file changed while it was being copied. Let the app pause during backups."
                        .into(),
                ))
            }
        },
    ))
}

pub fn normalize_folders(paths: &[String]) -> Result<Vec<String>> {
    if paths.len() > MAX_FOLDERS {
        return Err(Error::Invalid(format!(
            "An app can keep up to {MAX_FOLDERS} folders."
        )));
    }
    let mut folders: Vec<String> = Vec::new();
    for path in paths {
        let path = path.trim().trim_end_matches('/');
        let mut parts = path.split('/');
        let valid = path.len() <= 200
            && parts.next() == Some("")
            && path.bytes().all(|byte| byte.is_ascii_graphic())
            && parts.all(|part| !matches!(part, "" | "." | ".."));
        let system = ["/proc", "/sys", "/dev", "/etc", "/bin", "/lib", "/usr"];
        if !valid || path.is_empty() || system.contains(&path) {
            return Err(Error::Invalid(format!(
                "“{path}” is not a folder that an app can keep. Use a full path, like /app/uploads."
            )));
        }
        if !folders.iter().any(|folder| folder == path) {
            folders.push(path.to_owned());
        }
    }
    folders.sort();
    Ok(folders)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunks(parts: &[&str]) -> impl Stream<Item = Result<Bytes>> + Send + Unpin + use<> {
        let parts: Vec<_> = parts
            .iter()
            .map(|&p| Ok(Bytes::from(p.to_owned())))
            .collect();
        stream::iter(parts)
    }

    async fn all(content: impl Stream<Item = Result<Bytes>>) -> Result<String> {
        let parts: Vec<Bytes> = content.try_collect().await?;
        Ok(String::from_utf8(parts.concat()).unwrap())
    }

    #[tokio::test]
    async fn only_the_role_that_exists_is_skipped() {
        let script = without_first_role(chunks(&[
            "-- Roles\nCREATE ROLE ana;\nCREATE RO",
            "LE postgres;\nALTER ROLE postgres;\n",
            "CREATE ROLE postgres;\n",
        ]));
        assert_eq!(
            all(script).await.unwrap(),
            "-- Roles\nCREATE ROLE ana;\nALTER ROLE postgres;\nCREATE ROLE postgres;\n"
        );
        let script = without_first_role(chunks(&["-- Roles\n", "CREATE ROLE ana;\n"]));
        assert_eq!(all(script).await.unwrap(), "-- Roles\nCREATE ROLE ana;\n");
    }

    #[tokio::test]
    async fn the_marker_is_not_part_of_the_file() {
        let marker = "b025b088d34952b80ff712c3cfb34f567783b699";
        let end = |more: &str| [b"REDIS0011 data\xff12345678", more.as_bytes()].concat();
        for (sent, expected) in [
            (end(marker), end("")),
            (end(""), end("")),
            (end(&marker[1..]), end(&marker[1..])),
        ] {
            for size in [1, 7, 60, 500] {
                let parts: Vec<_> = sent.chunks(size).map(Bytes::copy_from_slice).collect();
                let content = without_marker(stream::iter(parts.into_iter().map(Ok)));
                let parts: Vec<Bytes> = content.try_collect().await.unwrap();
                assert_eq!(parts.concat(), expected);
            }
        }
    }

    #[tokio::test]
    async fn a_tar_without_its_end_is_not_a_backup() {
        let zeros = "\0".repeat(700);
        assert!(
            all(whole_tar(chunks(&["file", &zeros, &zeros])))
                .await
                .is_ok()
        );
        assert!(all(whole_tar(chunks(&["file", &zeros]))).await.is_err());
        assert!(
            all(whole_tar(chunks(&[&zeros, &zeros, "file"])))
                .await
                .is_err()
        );
    }

    #[test]
    fn files_of_a_folder_that_the_app_does_not_have_are_noticed() {
        let folders = copied(&[Folder {
            name: "a".into(),
            path: "/app/uploads".into(),
        }]);
        let own = ["/plainship", "/plainship/app", "/plainship/app/uploads"];
        let mut added: Vec<String> = own.map(Into::into).to_vec();
        added.push("/run".into());
        assert_eq!(outside(&added, &folders), None);
        added.push("/plainship/app/uploads2".into());
        assert_eq!(outside(&added, &folders), Some("/app/uploads2"));
    }

    #[test]
    fn folders_are_full_paths() {
        let folders = |paths: &[&str]| {
            let paths: Vec<_> = paths.iter().map(|&path| path.to_owned()).collect();
            normalize_folders(&paths)
        };
        assert_eq!(
            folders(&["/data/", " /app/uploads", "/data"]).unwrap(),
            ["/app/uploads", "/data"]
        );
        for path in ["", "/", "data", "/a/../etc", "/a//b", "/proc", "/a b"] {
            assert!(folders(&[path]).is_err(), "{path}");
        }
    }

    #[test]
    fn each_database_has_enough_memory_to_start() {
        for (kind, least) in [
            (Kind::Redis, 64),
            (Kind::Postgres, 256),
            (Kind::Mariadb, 256),
            (Kind::Mysql, 512),
            (Kind::Mongodb, 512),
        ] {
            assert!(kind.valid_memory(least).is_ok(), "{kind:?}");
            assert!(kind.valid_memory(least - 1).is_err(), "{kind:?}");
        }
    }

    #[test]
    fn the_size_of_a_folder_survives_complaints() {
        assert_eq!(kilobytes("210708\t/var/lib/mysql\n"), Some(210_708));
        let gone = "du: cannot access '/data/db/x': No such file\n12\t/data/db\n";
        assert_eq!(kilobytes(gone), Some(12));
        assert_eq!(kilobytes(""), None);
    }

    #[test]
    fn keys_of_all_databases_count() {
        let info = "# Keyspace\r\ndb0:keys=12,expires=0,avg_ttl=0\r\ndb3:keys=2,expires=1\r\n";
        assert_eq!(keys(info), 14);
        assert_eq!(keys("# Keyspace\r\n"), 0);
    }
}
