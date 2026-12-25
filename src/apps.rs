//! Apps and the operations an administrator can run on them.

pub mod data;
mod deploy;
pub mod install;
mod mongo;
mod mysql;

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use sqlx::{SqliteConnection, SqlitePool};
use tokio::{
    sync::{Notify, OwnedMutexGuard},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

use self::data::Kind;
use crate::{
    builder::Builder,
    db::now,
    docker::{Container, Engine},
    error::{Error, Result},
    github::{GitHub, Repo, normalize_repo},
    journal::Journals,
    proxy::{Proxy, normalize_domain},
    secrets::Secrets,
};

const MIN_MEMORY_MB: i64 = 64;
/// 4 TB, only so that the number of bytes always fits.
const MAX_MEMORY_MB: i64 = 4 * 1024 * 1024;
const LOCK_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_ENV: usize = 200;
/// Linux refuses to start a program with a longer value than this.
const MAX_ENV_VALUE: usize = 100_000;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct App {
    pub id: i64,
    pub name: String,
    pub kind: Kind,
    pub image: String,
    pub memory_mb: i64,
    pub cpu_millis: Option<i64>,
    pub port: Option<i64>,
    pub health_path: Option<String>,
    /// `owner/name` on GitHub, for an app that is built from code.
    pub repo: Option<String>,
    pub branch: Option<String>,
    pub installation_id: Option<i64>,
    pub root_dir: String,
    pub dockerfile: Option<String>,
    pub auto_deploy: bool,
    pub stopped: bool,
    /// What to run instead of what the image says, as a JSON list.
    pub command: Option<String>,
    /// Which one of the catalog it is, while its first steps are still shown.
    pub catalog: Option<String>,
    /// Whether it goes away if its first version does not work.
    pub installing: bool,
    pub created_at: i64,
}

/// Where the code of an app is, and how to build it.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Source {
    pub repo: String,
    /// The default branch of the repository when empty.
    #[serde(default)]
    pub branch: String,
    pub installation_id: Option<i64>,
    #[serde(default)]
    pub root_dir: String,
    pub dockerfile: Option<String>,
    #[serde(default = "yes")]
    pub auto_deploy: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Settings {
    pub memory_mb: i64,
    /// Thousandths of a CPU core.
    pub cpu_millis: Option<i64>,
    pub port: Option<i64>,
    pub health_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Variable {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct Deploy {
    pub id: i64,
    #[serde(skip)]
    pub app_id: i64,
    pub kind: String,
    pub image: String,
    pub image_id: Option<String>,
    /// Whether Plainship brought the image to this server.
    #[serde(skip)]
    pub own_image: bool,
    pub commit_sha: Option<String>,
    pub commit_message: Option<String>,
    pub status: String,
    pub error: Option<String>,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    #[serde(skip)]
    pub port: Option<i64>,
}

impl Deploy {
    /// How it looked at a moment, when it may not have ended yet.
    pub fn seen_at(mut self, at: i64) -> Self {
        if self.finished_at.is_some_and(|finished| finished > at) {
            self.status = "active".into();
            self.error = None;
            self.finished_at = None;
        }
        self
    }
}

/// What a deploy is doing right now.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    /// Waiting for its database to start.
    Database,
    /// Waiting for the build of another app.
    Queued,
    Downloading,
    Building,
    /// Loading a backup, while the current data is still in use.
    Restoring,
    Starting,
    Checking,
}

#[derive(Clone)]
pub struct Apps {
    db: SqlitePool,
    engine: Engine,
    secrets: Secrets,
    pub proxy: Proxy,
    pub github: GitHub,
    pub journals: Journals,
    pub builder: Builder,
    /// Two operations on the same app would fight over its container.
    locks: Arc<Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>>>,
    steps: Arc<Mutex<HashMap<i64, Step>>>,
    active: Arc<Mutex<HashMap<i64, deploy::Active>>>,
    /// Apps with a push that is waiting for the current deploy to end.
    pushes: Arc<Mutex<HashSet<i64>>>,
    /// Containers that Plainship is stopping, so that it does not look like a
    /// crash.
    ending: Arc<Mutex<HashSet<String>>>,
    /// Canceled once the panel cleaned up after its last run. Nothing else may
    /// touch the containers before that.
    ready: CancellationToken,
    /// Wakes the monitor when something changed that Docker does not report.
    pub changed: Arc<Notify>,
}

impl Apps {
    pub fn new(
        db: SqlitePool,
        engine: Engine,
        secrets: Secrets,
        proxy: Proxy,
        github: GitHub,
        journals: Journals,
    ) -> Result<Self> {
        Ok(Self {
            db,
            builder: Builder::new(engine.clone())?,
            engine,
            secrets,
            proxy,
            github,
            journals,
            locks: Arc::default(),
            steps: Arc::default(),
            active: Arc::default(),
            pushes: Arc::default(),
            ending: Arc::default(),
            ready: CancellationToken::new(),
            changed: Arc::default(),
        })
    }

    pub async fn list(&self) -> Result<Vec<App>> {
        Ok(sqlx::query_as("SELECT * FROM apps ORDER BY name")
            .fetch_all(&self.db)
            .await?)
    }

    pub async fn get(&self, name: &str) -> Result<App> {
        sqlx::query_as("SELECT * FROM apps WHERE name = ?")
            .bind(name)
            .fetch_optional(&self.db)
            .await?
            .ok_or_else(|| Error::NotFound(format!("There is no app called {name}.")))
    }

    pub async fn deploys(&self, app_id: i64) -> Result<Vec<Deploy>> {
        Ok(
            sqlx::query_as("SELECT * FROM deploys WHERE app_id = ? ORDER BY id DESC LIMIT 50")
                .bind(app_id)
                .fetch_all(&self.db)
                .await?,
        )
    }

    pub async fn deploy_status(&self, app: &App, deploy_id: i64) -> Result<Option<String>> {
        Ok(
            sqlx::query_scalar("SELECT status FROM deploys WHERE id = ? AND app_id = ?")
                .bind(deploy_id)
                .bind(app.id)
                .fetch_optional(&self.db)
                .await?,
        )
    }

    /// The most recent deploy of every app at a moment, whatever its result.
    pub async fn latest_deploys(&self, at: i64) -> Result<HashMap<i64, Deploy>> {
        self.deploys_by_app(
            "SELECT * FROM deploys WHERE id IN
             (SELECT max(id) FROM deploys WHERE started_at <= ? GROUP BY app_id)",
            at,
        )
        .await
    }

    /// The deploy whose container is the app, for every app that has one.
    pub async fn current_deploys(&self) -> Result<HashMap<i64, Deploy>> {
        self.current_deploys_at(i64::MAX).await
    }

    pub async fn current_deploys_at(&self, at: i64) -> Result<HashMap<i64, Deploy>> {
        self.deploys_by_app(
            "SELECT * FROM deploys WHERE id IN
             (SELECT max(id) FROM deploys WHERE status = 'succeeded' AND finished_at <= ?
              GROUP BY app_id)",
            at,
        )
        .await
    }

    async fn deploys_by_app(&self, query: &'static str, at: i64) -> Result<HashMap<i64, Deploy>> {
        let deploys: Vec<Deploy> = sqlx::query_as(query).bind(at).fetch_all(&self.db).await?;
        Ok(deploys.into_iter().map(|d| (d.app_id, d)).collect())
    }

    /// The container that is serving the app right now.
    pub async fn container(&self, app_id: i64) -> Result<Option<Container>> {
        let Some(deploy) = self.current_deploys().await?.remove(&app_id) else {
            return Ok(None);
        };
        Ok(self
            .engine
            .containers()
            .await?
            .into_iter()
            .find(|c| c.deploy_id == deploy.id))
    }

    pub async fn create(&self, name: &str, image: &str, memory_mb: i64) -> Result<App> {
        valid_name(name)?;
        let image = normalize_image(image)?;
        valid_memory(memory_mb)?;
        let app: App = sqlx::query_as(
            "INSERT INTO apps (name, image, memory_mb, created_at) VALUES (?, ?, ?, ?)
             ON CONFLICT (name) DO NOTHING RETURNING *",
        )
        .bind(name)
        .bind(image)
        .bind(memory_mb)
        .bind(now())
        .fetch_optional(&self.db)
        .await?
        .ok_or_else(|| taken(name))?;
        self.deploy(&app, None).await?;
        Ok(app)
    }

    /// Creates an app that is built from a repository.
    pub async fn create_from(&self, name: &str, source: Source, memory_mb: i64) -> Result<App> {
        valid_name(name)?;
        valid_memory(memory_mb)?;
        let source = self.resolve(source).await?;
        let app: App = sqlx::query_as(
            "INSERT INTO apps (name, image, memory_mb, repo, branch, installation_id, root_dir,
             dockerfile, auto_deploy, created_at) VALUES (?, '', ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (name) DO NOTHING RETURNING *",
        )
        .bind(name)
        .bind(memory_mb)
        .bind(source.repo)
        .bind(source.branch)
        .bind(source.installation_id)
        .bind(source.root_dir)
        .bind(source.dockerfile)
        .bind(source.auto_deploy)
        .bind(now())
        .fetch_optional(&self.db)
        .await?
        .ok_or_else(|| taken(name))?;
        self.deploy(&app, None).await?;
        Ok(app)
    }

    /// Changes where the next deploy gets the code.
    pub async fn set_source(&self, app: &App, source: Source) -> Result<()> {
        if app.repo.is_none() {
            return Err(Error::Conflict(format!(
                "{} runs an image, not a repository.",
                app.name
            )));
        }
        let source = self.resolve(source).await?;
        sqlx::query(
            "UPDATE apps SET repo = ?, branch = ?, installation_id = ?, root_dir = ?,
             dockerfile = ?, auto_deploy = ? WHERE id = ?",
        )
        .bind(source.repo)
        .bind(source.branch)
        .bind(source.installation_id)
        .bind(source.root_dir)
        .bind(source.dockerfile)
        .bind(source.auto_deploy)
        .bind(app.id)
        .execute(&self.db)
        .await?;
        self.changed.notify_one();
        Ok(())
    }

    /// Checks a source, including that the repository and branch exist, which
    /// is better to know now than in the middle of a deploy.
    async fn resolve(&self, mut source: Source) -> Result<Source> {
        source.repo = normalize_repo(&source.repo)?;
        source.root_dir = normalize_path(&source.root_dir)?;
        source.dockerfile = source
            .dockerfile
            .map(|path| normalize_path(&path))
            .transpose()?
            .filter(|path| !path.is_empty());
        let repo = Repo {
            name: source.repo.clone(),
            connected: source.installation_id.is_some(),
        };
        source.branch = source.branch.trim().to_owned();
        if source.branch.is_empty() {
            source.branch = self.github.default_branch(&repo).await?;
        }
        self.github.head(&repo, &source.branch).await?;
        Ok(source)
    }

    pub async fn stop(&self, app: &App) -> Result<()> {
        let _guard = self.lock(app).await?;
        // The intention is saved first. Otherwise the monitor would see the
        // container exit and report a crash.
        self.set_stopped(app, true).await?;
        let stopped = async {
            // Without the proxy there are no visitors to send elsewhere.
            let _ = self.proxy.sync().await;
            if let Some(container) = self.container(app.id).await? {
                self.end(&container).await?;
            }
            Ok(())
        }
        .await;
        if stopped.is_err() {
            self.set_stopped(app, false).await?;
            let _ = self.bring_back(app).await;
            let _ = self.proxy.sync().await;
        }
        self.changed.notify_one();
        stopped
    }

    pub async fn delete(&self, app: &App) -> Result<()> {
        let _guard = self.lock(app).await?;
        // Otherwise its end would look like a crash.
        self.set_stopped(app, true).await?;
        self.remove_containers(|c| c.app_id == app.id).await?;
        let volumes: Vec<String> = sqlx::query_scalar("SELECT name FROM volumes WHERE app_id = ?")
            .bind(app.id)
            .fetch_all(&self.db)
            .await?;
        for volume in &volumes {
            self.engine.free_volume(volume).await?;
        }
        self.forget_volumes(volumes).await?;
        let deploys: Vec<Deploy> = sqlx::query_as("SELECT * FROM deploys WHERE app_id = ?")
            .bind(app.id)
            .fetch_all(&self.db)
            .await?;
        let forgotten = async {
            self.remove_images(&deploys, &HashSet::new()).await?;
            self.remove_unknown_images(app).await
        };
        if let Err(err) = forgotten.await {
            // Its data is already gone, so there is no way back from here.
            eprintln!("error: could not remove the images of {}: {err}", app.name);
        }
        for deploy in &deploys {
            self.journals.remove(deploy.id);
        }
        sqlx::query("DELETE FROM apps WHERE id = ?")
            .bind(app.id)
            .execute(&self.db)
            .await?;
        self.locks.lock().unwrap().remove(&app.id);
        self.changed.notify_one();
        // The app is gone either way, and the proxy keeps trying.
        let _ = self.proxy.sync().await;
        Ok(())
    }

    /// Saves the settings and replaces the running version with one that uses
    /// them. A stopped app uses them when it starts.
    pub async fn configure(&self, app: &App, settings: &Settings) -> Result<()> {
        settings.validate()?;
        app.kind.valid_memory(settings.memory_mb)?;
        let guard = self.lock(app).await?;
        sqlx::query(
            "UPDATE apps SET memory_mb = ?, cpu_millis = ?, port = ?, health_path = ? WHERE id = ?",
        )
        .bind(settings.memory_mb)
        .bind(settings.cpu_millis)
        .bind(settings.port)
        .bind(&settings.health_path)
        .bind(app.id)
        .execute(&self.db)
        .await?;
        self.apply(guard, app).await
    }

    pub async fn env(&self, app: &App) -> Result<Vec<Variable>> {
        let rows: Vec<(String, Vec<u8>)> =
            sqlx::query_as("SELECT key, value FROM env WHERE app_id = ? ORDER BY key")
                .bind(app.id)
                .fetch_all(&self.db)
                .await?;
        rows.into_iter()
            .map(|(key, value)| {
                let value = self.secrets.decrypt(&env_context(app, &key), &value)?;
                Ok(Variable { key, value })
            })
            .collect()
    }

    /// Replaces all the variables, and applies them like `configure`.
    pub async fn set_env(&self, app: &App, variables: &[Variable]) -> Result<()> {
        refuse_database(app)?;
        validate_env(variables)?;
        let guard = self.lock(app).await?;
        let mut tx = self.db.begin().await?;
        sqlx::query("DELETE FROM env WHERE app_id = ?")
            .bind(app.id)
            .execute(&mut *tx)
            .await?;
        for Variable { key, value } in variables {
            sqlx::query("INSERT INTO env (app_id, key, value) VALUES (?, ?, ?)")
                .bind(app.id)
                .bind(key)
                .bind(self.secrets.encrypt(&env_context(app, key), value)?)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        self.apply(guard, app).await
    }

    async fn apply(&self, guard: OwnedMutexGuard<()>, app: &App) -> Result<()> {
        let app = self.get(&app.name).await?;
        if app.stopped {
            return Ok(());
        }
        self.repeat(guard, &app).await
    }

    /// The ones that open the app come first.
    pub async fn domains(&self, app: &App) -> Result<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT name FROM domains WHERE app_id = ? ORDER BY redirect_to IS NOT NULL, name",
        )
        .bind(app.id)
        .fetch_all(&self.db)
        .await?)
    }

    /// Where the domains that only redirect send their visitors.
    pub async fn redirects(&self, app: &App) -> Result<HashMap<String, String>> {
        let redirects: Vec<(String, String)> = sqlx::query_as(
            "SELECT name, redirect_to FROM domains WHERE app_id = ? AND redirect_to IS NOT NULL",
        )
        .bind(app.id)
        .fetch_all(&self.db)
        .await?;
        Ok(redirects.into_iter().collect())
    }

    pub async fn all_domains(&self) -> Result<HashMap<i64, Vec<String>>> {
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT app_id, name FROM domains WHERE app_id IS NOT NULL
             ORDER BY redirect_to IS NOT NULL, name",
        )
        .fetch_all(&self.db)
        .await?;
        let mut domains: HashMap<_, Vec<_>> = HashMap::new();
        for (app_id, name) in rows {
            domains.entry(app_id).or_default().push(name);
        }
        Ok(domains)
    }

    /// Adds a domain that opens the app, or sends its visitors to another one.
    pub async fn add_domain(
        &self,
        app: &App,
        domain: &str,
        redirect_to: Option<&str>,
    ) -> Result<()> {
        refuse_database(app)?;
        let domain = normalize_domain(domain)?;
        let current = self.current_deploys().await?.remove(&app.id);
        // Versions from before domains existed did not record their port.
        if let Some(deploy) = current.filter(|deploy| deploy.port.is_none()) {
            let port = self.engine.exposed_port(&deploy.image).await?;
            sqlx::query("UPDATE deploys SET port = ? WHERE id = ?")
                .bind(port.ok_or_else(no_port)?)
                .bind(deploy.id)
                .execute(&self.db)
                .await?;
        }
        let mut tx = self.db.begin().await?;
        insert_domain(&mut tx, Some(app.id), &domain).await?;
        if let Some(target) = redirect_to {
            point(&mut tx, app, &domain, &normalize_domain(target)?).await?;
        }
        tx.commit().await?;
        self.changed.notify_one();
        self.proxy.sync().await
    }

    /// Makes a domain send its visitors to another one of the same app, or open
    /// the app again.
    pub async fn redirect_domain(
        &self,
        app: &App,
        domain: &str,
        target: Option<&str>,
    ) -> Result<()> {
        let mut tx = self.db.begin().await?;
        if let Some(target) = target {
            point(&mut tx, app, domain, &normalize_domain(target)?).await?;
        } else {
            let changed =
                sqlx::query("UPDATE domains SET redirect_to = NULL WHERE name = ? AND app_id = ?")
                    .bind(domain)
                    .bind(app.id)
                    .execute(&mut *tx)
                    .await?;
            if changed.rows_affected() == 0 {
                return Err(no_domain(app, domain));
            }
        }
        tx.commit().await?;
        self.changed.notify_one();
        self.proxy.sync().await
    }

    pub async fn remove_domain(&self, app: &App, domain: &str) -> Result<()> {
        sqlx::query("DELETE FROM domains WHERE name = ? AND app_id = ?")
            .bind(domain)
            .bind(app.id)
            .execute(&self.db)
            .await?;
        self.changed.notify_one();
        self.proxy.sync().await
    }

    /// The domain of the panel itself.
    pub async fn panel_domain(&self) -> Result<Option<String>> {
        Ok(
            sqlx::query_scalar("SELECT name FROM domains WHERE app_id IS NULL")
                .fetch_optional(&self.db)
                .await?,
        )
    }

    pub async fn set_panel_domain(&self, domain: Option<&str>) -> Result<()> {
        let domain = domain.map(normalize_domain).transpose()?;
        if self.panel_domain().await? != domain {
            if let Some(domain) = &domain {
                insert_domain(&mut *self.db.acquire().await?, None, domain).await?;
            }
            sqlx::query("DELETE FROM domains WHERE app_id IS NULL AND name IS NOT ?")
                .bind(&domain)
                .execute(&self.db)
                .await?;
        }
        let synced = self.proxy.sync().await;
        if let Some(domain) = &domain {
            self.github.move_to(domain).await.map_err(|err| {
                Error::Internal(format!(
                    "The domain was saved, but GitHub still sends pushes to the old one. Save it \
                     again to tell GitHub. {err}"
                ))
            })?;
        }
        synced
    }

    /// Cleans up after a panel that stopped in the middle of something. Only
    /// what can work a moment later is an error. What someone has to repair
    /// must not keep the other apps waiting.
    pub async fn recover(&self) -> Result<()> {
        // Reading the containers first means that nothing changes when Docker
        // is not available, and the next attempt still finds the work to do.
        let containers = self.engine.containers().await?;
        // An older copy of the database, after `revert`, does not know the last
        // containers, and new ones cannot have the same numbers.
        for (table, last) in [
            ("deploys", containers.iter().map(|c| c.deploy_id).max()),
            ("apps", containers.iter().map(|c| c.app_id).max()),
        ] {
            sqlx::query("UPDATE sqlite_sequence SET seq = ?1 WHERE name = ?2 AND seq < ?1")
                .bind(last.unwrap_or(0))
                .bind(table)
                .execute(&self.db)
                .await?;
        }
        sqlx::query(
            "UPDATE deploys SET status = 'failed', finished_at = ?,
             error = 'Plainship stopped during this deploy.' WHERE status = 'active'",
        )
        .bind(now())
        .execute(&self.db)
        .await?;
        // Uploads that nobody finished, and tests that nobody waits for.
        sqlx::query(
            "UPDATE backups SET status = CASE WHEN key IS NULL THEN 'failed' ELSE 'succeeded' END,
             error = CASE WHEN key IS NULL THEN 'Plainship stopped during this backup.' END,
             finished_at = ? WHERE status = 'active'",
        )
        .bind(now())
        .execute(&self.db)
        .await?;
        go_on("clean up", self.engine.clean_up(None).await)?;
        // A build nobody waits for anymore.
        go_on("stop the builder", self.engine.stop_builder().await)?;
        // Visitors must not be on a container that is about to go. If this
        // fails the panel shows why, and nobody is being served anyway.
        let _ = self.proxy.sync().await;
        let apps = self.list().await?;
        let current = self.current_deploys().await?;
        let is_current =
            |c: &Container| current.get(&c.app_id).is_some_and(|d| d.id == c.deploy_id);
        // Apps whose version is gone, while another one is still there. It
        // stays until the right one runs again.
        let lost: Vec<App> = apps
            .iter()
            .filter(|app| {
                let mut own = containers.iter().filter(|c| c.app_id == app.id).peekable();
                !app.stopped
                    && current.contains_key(&app.id)
                    && own.peek().is_some()
                    && !own.any(is_current)
            })
            .cloned()
            .collect();
        let (kept, leftover): (Vec<_>, Vec<_>) = containers
            .into_iter()
            .partition(|c| is_current(c) || lost.iter().any(|app| app.id == c.app_id));
        for container in kept.iter().filter(|c| c.paused) {
            go_on("resume an app", self.engine.resume(&container.id).await)?;
        }
        let removed = join_all(leftover.iter().map(|c| self.retire(c))).await;
        let mut stuck = HashSet::new();
        for (container, result) in leftover.iter().zip(removed) {
            if result.is_err() {
                stuck.insert(container.app_id);
            }
            go_on("remove an old container", result)?;
        }
        let unfinished: Vec<i64> = sqlx::query_scalar(
            "SELECT DISTINCT deploy_id FROM volumes WHERE deploy_id IS NOT NULL",
        )
        .fetch_all(&self.db)
        .await?;
        for deploy_id in unfinished {
            go_on("remove data", self.give_back_folders(deploy_id).await)?;
        }
        // One that was stopped for a new version that never came. Unless that
        // version may still be using the same data.
        for app in apps.iter().filter(|app| !stuck.contains(&app.id)) {
            let started = self.bring_back(app).await;
            go_on(&format!("start {} again", app.name), started)?;
        }
        self.ready.cancel();
        for app in lost {
            if let Err(err) = self.restart(&app).await {
                eprintln!("error: could not start {} again: {err}", app.name);
            }
        }
        let pushed: Vec<i64> = self.pushes.lock().unwrap().iter().copied().collect();
        for app in apps.iter().filter(|app| pushed.contains(&app.id)) {
            self.deploy_pushed(&app.name).await;
        }
        Ok(())
    }

    pub fn is_ready(&self) -> bool {
        self.ready.is_cancelled()
    }

    /// Waits until the panel cleaned up after its last run.
    pub async fn wait_until_ready(&self) -> Result<()> {
        let ready = timeout(LOCK_TIMEOUT, self.ready.cancelled()).await;
        ready.map_err(|_| {
            Error::Conflict(
                "Plainship just started, and is still looking at the apps. Try again in a moment."
                    .into(),
            )
        })
    }

    async fn remove_containers(&self, matches: impl Fn(&Container) -> bool) -> Result<()> {
        for container in self.engine.containers().await? {
            if matches(&container) {
                self.retire(&container).await?;
            }
        }
        Ok(())
    }

    /// Lets a container finish what it is doing, and removes it.
    async fn retire(&self, container: &Container) -> Result<()> {
        self.end(container).await?;
        self.engine.remove(&container.id).await?;
        self.ending.lock().unwrap().remove(&container.id);
        Ok(())
    }

    async fn end(&self, container: &Container) -> Result<()> {
        self.ending.lock().unwrap().insert(container.id.clone());
        if container.paused {
            // It would not hear that it has to stop.
            self.engine.resume(&container.id).await?;
        }
        self.engine.stop(&container.id).await
    }

    pub fn is_ending(&self, container_id: &str) -> bool {
        self.ending.lock().unwrap().contains(container_id)
    }

    /// Starts the current version again if it is down and should not be.
    async fn bring_back(&self, app: &App) -> Result<()> {
        let app = self.get(&app.name).await?;
        let Some(container) = self.container(app.id).await?.filter(|_| !app.stopped) else {
            return Ok(());
        };
        if self.is_ending(&container.id) {
            // Docker may still be stopping it, and would win.
            self.engine.stop(&container.id).await?;
        } else if container.running {
            return Ok(());
        }
        self.engine.start(&container.id).await?;
        self.ending.lock().unwrap().remove(&container.id);
        Ok(())
    }

    async fn set_stopped(&self, app: &App, stopped: bool) -> Result<()> {
        sqlx::query("UPDATE apps SET stopped = ? WHERE id = ?")
            .bind(stopped)
            .bind(app.id)
            .execute(&self.db)
            .await?;
        Ok(())
    }

    /// Refuses at once during a deploy, which can take minutes. Anything else
    /// is short, like the old version shutting down, so it waits its turn.
    pub async fn lock(&self, app: &App) -> Result<OwnedMutexGuard<()>> {
        let busy = || {
            Error::Conflict(format!(
                "{} is busy with another operation. Try again when it finishes.",
                app.name
            ))
        };
        self.wait_until_ready().await?;
        let deploying: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM deploys WHERE app_id = ? AND status = 'active')",
        )
        .bind(app.id)
        .fetch_one(&self.db)
        .await?;
        if deploying {
            return Err(busy());
        }
        let lock = self
            .locks
            .lock()
            .unwrap()
            .entry(app.id)
            .or_default()
            .clone();
        let guard = timeout(LOCK_TIMEOUT, lock.lock_owned())
            .await
            .map_err(|_| busy())?;
        // Any of them can stop or change what is being copied.
        self.refuse_during_backup(app).await?;
        Ok(guard)
    }

    fn set_step(&self, app: &App, step: Step) {
        self.steps.lock().unwrap().insert(app.id, step);
        self.changed.notify_one();
    }

    /// Whether something is going on that a restart of the panel would end.
    pub async fn is_busy(&self) -> Result<bool> {
        let found = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM deploys WHERE status = 'active')
             OR EXISTS (SELECT 1 FROM backups WHERE status = 'active')
             OR EXISTS (SELECT 1 FROM recovery WHERE status IN ('waiting', 'active'))",
        );
        Ok(found.fetch_one(&self.db).await?)
    }

    /// The images that Plainship brought to this server for some app.
    pub async fn own_images(&self) -> Result<HashSet<String>> {
        let found: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT image_id FROM deploys WHERE own_image = 1 AND image_id IS NOT NULL",
        )
        .fetch_all(&self.db)
        .await?;
        Ok(found.into_iter().collect())
    }

    pub fn step(&self, app_id: i64) -> Option<Step> {
        self.steps.lock().unwrap().get(&app_id).copied()
    }
}

impl Settings {
    pub fn validate(&self) -> Result<()> {
        valid_memory(self.memory_mb)?;
        if self
            .cpu_millis
            .is_some_and(|cpu| !(100..=256_000).contains(&cpu))
        {
            return Err(Error::Invalid(
                "Give the app from a tenth of a CPU core to 256 cores.".into(),
            ));
        }
        if self.port.is_some_and(|port| !(1..=65_535).contains(&port)) {
            return Err(Error::Invalid(
                "The port is a number from 1 to 65535.".into(),
            ));
        }
        let valid_path = |path: &String| {
            path.starts_with('/') && path.len() <= 200 && path.bytes().all(|b| b.is_ascii_graphic())
        };
        if !self.health_path.as_ref().is_none_or(valid_path) {
            return Err(Error::Invalid(
                "The health check path starts with a slash, like /health.".into(),
            ));
        }
        Ok(())
    }
}

fn valid_memory(memory_mb: i64) -> Result<()> {
    if (MIN_MEMORY_MB..=MAX_MEMORY_MB).contains(&memory_mb) {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "Give the app from {MIN_MEMORY_MB} to {MAX_MEMORY_MB} MB of memory."
        )))
    }
}

pub fn validate_env(variables: &[Variable]) -> Result<()> {
    if variables.len() > MAX_ENV {
        return Err(Error::Invalid(format!(
            "An app can have up to {MAX_ENV} variables."
        )));
    }
    let mut seen = HashSet::new();
    for Variable { key, value } in variables {
        let valid = key.len() <= 200
            && key.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !valid {
            return Err(Error::Invalid(format!(
                "\"{key}\" is not a valid name. Use letters, numbers, and underscores."
            )));
        }
        if !seen.insert(key) {
            return Err(Error::Invalid(format!("{key} is there twice.")));
        }
        if value.len() > MAX_ENV_VALUE {
            return Err(Error::Invalid(format!("The value of {key} is too long.")));
        }
        if value.contains('\0') {
            return Err(Error::Invalid(format!(
                "The value of {key} has a character that no program can receive."
            )));
        }
    }
    Ok(())
}

/// A path inside a repository, without slashes at the ends.
fn normalize_path(path: &str) -> Result<String> {
    let path = path.trim().trim_start_matches("./").trim_matches('/');
    let path = if path == "." { "" } else { path };
    let valid = path.len() <= 200
        && !path.starts_with('-')
        && !path.contains([',', '\\'])
        && !path.chars().any(char::is_control)
        && path.split('/').all(|part| part != ".." && part != ".");
    if valid {
        Ok(path.to_owned())
    } else {
        Err(Error::Invalid(format!(
            "\"{path}\" is not a path inside the repository."
        )))
    }
}

async fn insert_domain(db: &mut SqliteConnection, app_id: Option<i64>, domain: &str) -> Result<()> {
    let inserted = sqlx::query(
        "INSERT INTO domains (name, app_id) VALUES (?, ?) ON CONFLICT (name) DO NOTHING",
    )
    .bind(domain)
    .bind(app_id)
    .execute(db)
    .await?;
    if inserted.rows_affected() == 0 {
        return Err(Error::Conflict(format!("{domain} is already in use here.")));
    }
    Ok(())
}

/// Makes a domain redirect to another one, which then opens the app itself.
/// Whatever led to the first one goes straight to the other, so there is never
/// a redirect to a redirect.
async fn point(db: &mut SqliteConnection, app: &App, domain: &str, target: &str) -> Result<()> {
    if domain == target {
        return Err(Error::Invalid(
            "A domain cannot redirect to itself.".to_owned(),
        ));
    }
    let found = sqlx::query("UPDATE domains SET redirect_to = NULL WHERE name = ? AND app_id = ?")
        .bind(target)
        .bind(app.id)
        .execute(&mut *db)
        .await?;
    if found.rows_affected() == 0 {
        return Err(no_domain(app, target));
    }
    sqlx::query("UPDATE domains SET redirect_to = ? WHERE redirect_to = ? AND app_id = ?")
        .bind(target)
        .bind(domain)
        .bind(app.id)
        .execute(&mut *db)
        .await?;
    let changed = sqlx::query("UPDATE domains SET redirect_to = ? WHERE name = ? AND app_id = ?")
        .bind(target)
        .bind(domain)
        .bind(app.id)
        .execute(&mut *db)
        .await?;
    if changed.rows_affected() == 0 {
        return Err(no_domain(app, domain));
    }
    Ok(())
}

fn no_domain(app: &App, domain: &str) -> Error {
    Error::NotFound(format!("{domain} is not a domain of {}.", app.name))
}

/// Reports what did not work, unless trying everything again can help.
fn go_on(what: &str, result: Result<()>) -> Result<()> {
    match result {
        Err(err) if !err.is_temporary() => {
            eprintln!("error: could not {what}: {err}");
            Ok(())
        }
        result => result,
    }
}

fn taken(name: &str) -> Error {
    Error::Conflict(format!("You already have an app called {name}."))
}

fn env_context(app: &App, key: &str) -> String {
    format!("env/{}/{key}", app.id)
}

pub fn refuse_database(app: &App) -> Result<()> {
    if app.kind == Kind::App {
        Ok(())
    } else {
        Err(Error::Invalid(format!(
            "{} is a database, so Plainship takes care of that.",
            app.name
        )))
    }
}

fn no_port() -> Error {
    Error::Invalid(
        "Plainship cannot tell which port this app uses, because its image does not say. Set the \
         port in Settings."
            .into(),
    )
}

/// Explains why a container ended, for someone who does not know exit codes.
pub fn crash_reason(exit_code: i64, out_of_memory: bool, memory_mb: i64) -> String {
    match exit_code {
        _ if out_of_memory => format!("It used all of its {memory_mb} MB of memory."),
        0 => "It finished and exited, but an app must keep running.".to_owned(),
        code => format!("It exited with code {code}."),
    }
}

/// The name becomes part of container names and domains, so it follows the
/// stricter rules of the two.
pub fn valid_name(name: &str) -> Result<()> {
    let valid = (1..=32).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && !name.ends_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if valid {
        Ok(())
    } else {
        Err(Error::Invalid(
            "Use lowercase letters, numbers, and hyphens in the name, starting with a letter. \
             The limit is 32 characters."
                .into(),
        ))
    }
}

/// Adds the default tag. Without one, Docker would download every tag.
pub fn normalize_image(image: &str) -> Result<String> {
    let image = image.trim();
    let valid = !image.is_empty()
        && image.len() <= 255
        && image.starts_with(|c: char| c.is_ascii_alphanumeric())
        && image
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-/:@".contains(c));
    if !valid {
        return Err(Error::Invalid(
            "Enter an image name, like nginx or ghcr.io/user/app:1.2.".into(),
        ));
    }
    // A colon before the last slash is a registry port, not a tag.
    let last = image.rsplit('/').next().unwrap_or(image);
    if last.contains([':', '@']) {
        Ok(image.to_owned())
    } else {
        Ok(format!("{image}:latest"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_safe_for_containers_and_domains() {
        for name in ["a", "shop", "shop-2", &"a".repeat(32)] {
            assert!(valid_name(name).is_ok(), "{name}");
        }
        for name in [
            "",
            "2shop",
            "-shop",
            "shop-",
            "Shop",
            "my shop",
            "a.b",
            "a/b",
            "é",
            &"a".repeat(33),
        ] {
            assert!(valid_name(name).is_err(), "{name}");
        }
    }

    #[tokio::test]
    async fn redirects_never_lead_to_each_other() {
        let dir = std::env::temp_dir().join(format!("plainship-domains-{}", std::process::id()));
        let db = crate::db::open(&dir).await.unwrap();
        let app = |name: &'static str| {
            sqlx::query_as::<_, App>(
                "INSERT INTO apps (name, image, memory_mb, created_at)
                 VALUES (?, 'nginx:1', 64, 0) RETURNING *",
            )
            .bind(name)
            .fetch_one(&db)
        };
        let (shop, other) = (app("shop").await.unwrap(), app("other").await.unwrap());
        let mut tx = db.begin().await.unwrap();
        for domain in ["a.com", "www.a.com", "old.com"] {
            insert_domain(&mut tx, Some(shop.id), domain).await.unwrap();
        }
        insert_domain(&mut tx, Some(other.id), "b.com")
            .await
            .unwrap();
        let taken = insert_domain(&mut tx, Some(other.id), "a.com").await;
        assert!(matches!(taken, Err(Error::Conflict(_))));

        point(&mut tx, &shop, "www.a.com", "a.com").await.unwrap();
        point(&mut tx, &shop, "old.com", "a.com").await.unwrap();
        // The opposite of what there was, so everything follows.
        point(&mut tx, &shop, "a.com", "www.a.com").await.unwrap();
        tx.commit().await.unwrap();
        let redirects = async || -> Vec<(String, Option<String>)> {
            sqlx::query_as("SELECT name, redirect_to FROM domains WHERE app_id = ? ORDER BY name")
                .bind(shop.id)
                .fetch_all(&db)
                .await
                .unwrap()
        };
        let main = || Some("www.a.com".to_owned());
        assert_eq!(
            redirects().await,
            [
                ("a.com".into(), main()),
                ("old.com".into(), main()),
                ("www.a.com".into(), None)
            ]
        );

        for (domain, target) in [
            ("a.com", "a.com"),
            ("a.com", "b.com"),
            ("b.com", "a.com"),
            ("a.com", "nothing.com"),
        ] {
            let mut tx = db.begin().await.unwrap();
            let refused = point(&mut tx, &shop, domain, target).await;
            assert!(refused.is_err(), "{domain} to {target}");
        }

        // Without their target they open the app.
        sqlx::query("DELETE FROM domains WHERE name = 'www.a.com'")
            .execute(&db)
            .await
            .unwrap();
        assert_eq!(
            redirects().await,
            [("a.com".into(), None), ("old.com".into(), None)]
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn paths_stay_inside_the_repository() {
        for (input, expected) in [
            ("", ""),
            (".", ""),
            ("/apps/web/", "apps/web"),
            ("./docker/Dockerfile.prod", "docker/Dockerfile.prod"),
        ] {
            assert_eq!(normalize_path(input).unwrap(), expected);
        }
        for input in ["../etc", "apps/../../etc", "--help", "a,b", "a\nb"] {
            assert!(normalize_path(input).is_err(), "{input}");
        }
    }

    #[test]
    fn images_always_have_a_tag_or_digest() {
        let digest = format!("nginx@sha256:{}", "a".repeat(64));
        for (input, expected) in [
            ("nginx", "nginx:latest"),
            (" nginx:1.29 ", "nginx:1.29"),
            ("ghcr.io/acme/shop", "ghcr.io/acme/shop:latest"),
            ("localhost:5000/shop", "localhost:5000/shop:latest"),
            ("localhost:5000/shop:2", "localhost:5000/shop:2"),
            (&digest, &digest),
        ] {
            assert_eq!(normalize_image(input).unwrap(), expected);
        }
        for input in ["", "-v", "nginx; rm -rf /", "a b", "$(id)"] {
            assert!(normalize_image(input).is_err(), "{input}");
        }
    }
}
