//! Apps and the operations an administrator can run on them.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tokio::{
    sync::{Notify, OwnedMutexGuard},
    time::{Instant, sleep, timeout},
};

use crate::{
    db::now,
    docker::{Container, Engine, Spec},
    error::{Error, Result},
    proxy::{Proxy, container_name, normalize_domain},
    secrets::Secrets,
};

const MIN_MEMORY_MB: i64 = 64;
/// 4 TB, only so that the number of bytes always fits.
const MAX_MEMORY_MB: i64 = 4 * 1024 * 1024;
/// How long a new version must stay up before it replaces the old one.
const SETTLE: Duration = Duration::from_secs(3);
/// How long a new version has to start answering.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(120);
/// How long the old version has to finish the requests it already received.
const DRAIN: Duration = Duration::from_secs(10);
const LOCK_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_ENV: usize = 200;
/// Linux refuses to start a program with a longer value than this.
const MAX_ENV_VALUE: usize = 100_000;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct App {
    pub id: i64,
    pub name: String,
    pub image: String,
    pub memory_mb: i64,
    pub cpu_millis: Option<i64>,
    pub port: Option<i64>,
    pub health_path: Option<String>,
    pub stopped: bool,
    pub created_at: i64,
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
    pub image: String,
    pub status: String,
    pub error: Option<String>,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    #[serde(skip)]
    pub port: Option<i64>,
}

/// What a deploy is doing right now.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Downloading,
    Starting,
    Checking,
}

#[derive(Clone)]
pub struct Apps {
    db: SqlitePool,
    engine: Engine,
    secrets: Secrets,
    pub proxy: Proxy,
    /// Two operations on the same app would fight over its container.
    locks: Arc<Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>>>,
    steps: Arc<Mutex<HashMap<i64, Step>>>,
    /// Wakes the monitor when something changed that Docker does not report.
    pub changed: Arc<Notify>,
}

impl Apps {
    pub fn new(db: SqlitePool, engine: Engine, secrets: Secrets, proxy: Proxy) -> Self {
        Self {
            db,
            engine,
            secrets,
            proxy,
            locks: Arc::default(),
            steps: Arc::default(),
            changed: Arc::default(),
        }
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

    /// The most recent deploy of every app, whatever its result.
    pub async fn latest_deploys(&self) -> Result<HashMap<i64, Deploy>> {
        self.deploys_by_app(
            "SELECT * FROM deploys WHERE id IN (SELECT max(id) FROM deploys GROUP BY app_id)",
        )
        .await
    }

    /// The deploy whose container is the app, for every app that has one.
    pub async fn current_deploys(&self) -> Result<HashMap<i64, Deploy>> {
        self.deploys_by_app(
            "SELECT * FROM deploys WHERE id IN
             (SELECT max(id) FROM deploys WHERE status = 'succeeded' GROUP BY app_id)",
        )
        .await
    }

    async fn deploys_by_app(&self, query: &'static str) -> Result<HashMap<i64, Deploy>> {
        let deploys: Vec<Deploy> = sqlx::query_as(query).fetch_all(&self.db).await?;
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
        .ok_or_else(|| Error::Conflict(format!("You already have an app called {name}.")))?;
        self.deploy(&app, None).await?;
        Ok(app)
    }

    /// Gets the image again and replaces the running version with it.
    pub async fn deploy(&self, app: &App, image: Option<&str>) -> Result<()> {
        let image = match image {
            Some(image) => normalize_image(image)?,
            None => app.image.clone(),
        };
        let guard = self.lock(app).await?;
        self.begin(guard, app, image, true).await
    }

    /// Replaces the container with a new one from the image that is already on
    /// the server.
    pub async fn restart(&self, app: &App) -> Result<()> {
        let guard = self.lock(app).await?;
        self.begin(guard, app, app.image.clone(), false).await
    }

    async fn begin(
        &self,
        guard: OwnedMutexGuard<()>,
        app: &App,
        image: String,
        pull: bool,
    ) -> Result<()> {
        let deploy: Deploy = sqlx::query_as(
            "INSERT INTO deploys (app_id, image, status, started_at)
             VALUES (?, ?, 'active', ?) RETURNING *",
        )
        .bind(app.id)
        .bind(&image)
        .bind(now())
        .fetch_one(&self.db)
        .await?;
        self.changed.notify_one();

        let (apps, app) = (self.clone(), app.clone());
        tokio::spawn(async move {
            let result = apps.replace(&app, &deploy, pull).await;
            let succeeded = result.is_ok();
            if let Err(err) = apps.finish(&app, &deploy, result).await {
                eprintln!("error: could not record deploy {}: {err}", deploy.id);
            }
            apps.steps.lock().unwrap().remove(&app.id);
            drop(guard);
            apps.changed.notify_one();
            if succeeded {
                apps.retire_before(&app, deploy.id).await;
            }
        });
        Ok(())
    }

    /// Starts the new version and removes the old one only after the new one
    /// proved that it stays up.
    async fn replace(&self, app: &App, deploy: &Deploy, pull: bool) -> Result<()> {
        if pull || !self.engine.has_image(&deploy.image).await? {
            self.set_step(app, Step::Downloading);
            self.engine.pull(&deploy.image).await?;
        }
        self.set_step(app, Step::Starting);
        let port = match app.port {
            Some(port) => Some(port),
            None => self.engine.exposed_port(&deploy.image).await?,
        };
        sqlx::query("UPDATE deploys SET port = ? WHERE id = ?")
            .bind(port)
            .bind(deploy.id)
            .execute(&self.db)
            .await?;
        let mut env = self.env(app).await?;
        if let Some(port) = app.port
            && !env.iter().any(|variable| variable.key == "PORT")
        {
            env.push(Variable {
                key: "PORT".into(),
                value: port.to_string(),
            });
        }
        let id = self
            .engine
            .run(&Spec {
                app_id: app.id,
                app_name: &app.name,
                deploy_id: deploy.id,
                image: &deploy.image,
                memory_mb: app.memory_mb,
                cpu_millis: app.cpu_millis,
                env: env
                    .into_iter()
                    .map(|Variable { key, value }| format!("{key}={value}"))
                    .collect(),
            })
            .await?;
        self.set_step(app, Step::Checking);
        let checked = self.check(app, deploy, &id, port).await;
        if checked.is_err() {
            self.engine.remove(&id).await?;
        }
        checked
    }

    /// Returns once the new version is ready to replace the old one.
    async fn check(&self, app: &App, deploy: &Deploy, id: &str, port: Option<i64>) -> Result<()> {
        let domains = self.domains(app).await?;
        let must_answer = app.health_path.is_some() || !domains.is_empty();
        if must_answer && port.is_none() {
            return Err(no_port());
        }
        let host = container_name(&app.name, deploy.id);
        let started = Instant::now();
        let mut answered = false;
        loop {
            sleep(Duration::from_millis(500)).await;
            let problem = match self.engine.container(id).await? {
                Some(container) if container.running && container.restarts == 0 => None,
                Some(container) => Some(crash_reason(
                    container.exit_code,
                    container.out_of_memory,
                    app.memory_mb,
                )),
                None => Some("Its container was removed while it was starting.".to_owned()),
            };
            if let Some(problem) = problem {
                return Err(Error::Internal(format!("It did not stay up. {problem}")));
            }
            let Some(port) = port.filter(|_| must_answer && !answered) else {
                if started.elapsed() >= SETTLE {
                    return Ok(());
                }
                continue;
            };
            let path = app.health_path.as_deref();
            let domain = domains.first().map(String::as_str);
            answered = self.proxy.probe(&host, port, path, domain).await?;
            if !answered && started.elapsed() >= ANSWER_TIMEOUT {
                let what = path.map_or_else(String::new, |path| format!(" at {path}"));
                return Err(Error::Internal(format!(
                    "It is running, but nothing answers on port {port}{what}. Check the port in \
                     Settings."
                )));
            }
        }
    }

    async fn finish(&self, app: &App, deploy: &Deploy, result: Result<()>) -> Result<()> {
        let (status, error) = match &result {
            Ok(()) => ("succeeded", None),
            Err(err) => ("failed", Some(err.to_string())),
        };
        let mut tx = self.db.begin().await?;
        sqlx::query("UPDATE deploys SET status = ?, error = ?, finished_at = ? WHERE id = ?")
            .bind(status)
            .bind(error)
            .bind(now())
            .bind(deploy.id)
            .execute(&mut *tx)
            .await?;
        if result.is_ok() {
            sqlx::query("UPDATE apps SET image = ?, stopped = 0 WHERE id = ?")
                .bind(&deploy.image)
                .bind(app.id)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        if result.is_err() {
            self.remove_containers(|c| c.app_id == app.id && c.deploy_id == deploy.id)
                .await?;
        }
        Ok(())
    }

    /// Removes the versions that `deploy_id` replaced, once visitors are
    /// going to the new one.
    async fn retire_before(&self, app: &App, deploy_id: i64) {
        while let Err(err) = self.proxy.sync().await {
            eprintln!("error: visitors still go to the old {}: {err}", app.name);
            sleep(Duration::from_secs(5)).await;
        }
        let result = async {
            if !self.domains(app).await?.is_empty() {
                sleep(DRAIN).await;
            }
            self.remove_containers(|c| c.app_id == app.id && c.deploy_id < deploy_id)
                .await
        };
        if let Err(err) = result.await {
            // The next deploy, or the next start of the panel, removes them.
            eprintln!("error: could not remove the old {}: {err}", app.name);
        }
    }

    pub async fn stop(&self, app: &App) -> Result<()> {
        let _guard = self.lock(app).await?;
        // The intention is saved first. Otherwise the monitor would see the
        // container exit and report a crash.
        self.set_stopped(app, true).await?;
        let stopped = async {
            self.proxy.sync().await?;
            if let Some(container) = self.container(app.id).await? {
                self.engine.stop(&container.id).await?;
            }
            Ok(())
        }
        .await;
        if stopped.is_err() {
            self.set_stopped(app, false).await?;
            self.proxy.sync().await?;
        }
        self.changed.notify_one();
        stopped
    }

    pub async fn delete(&self, app: &App) -> Result<()> {
        let _guard = self.lock(app).await?;
        // Otherwise its end would look like a crash.
        self.set_stopped(app, true).await?;
        self.remove_containers(|c| c.app_id == app.id).await?;
        sqlx::query("DELETE FROM apps WHERE id = ?")
            .bind(app.id)
            .execute(&self.db)
            .await?;
        self.changed.notify_one();
        // The app is gone either way, and the proxy keeps trying.
        let _ = self.proxy.sync().await;
        Ok(())
    }

    /// Saves the settings and replaces the running version with one that uses
    /// them. A stopped app uses them when it starts.
    pub async fn configure(&self, app: &App, settings: &Settings) -> Result<()> {
        settings.validate()?;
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
        self.begin(guard, &app, app.image.clone(), false).await
    }

    pub async fn domains(&self, app: &App) -> Result<Vec<String>> {
        Ok(
            sqlx::query_scalar("SELECT name FROM domains WHERE app_id = ? ORDER BY name")
                .bind(app.id)
                .fetch_all(&self.db)
                .await?,
        )
    }

    pub async fn all_domains(&self) -> Result<HashMap<i64, Vec<String>>> {
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT app_id, name FROM domains WHERE app_id IS NOT NULL ORDER BY name",
        )
        .fetch_all(&self.db)
        .await?;
        let mut domains: HashMap<_, Vec<_>> = HashMap::new();
        for (app_id, name) in rows {
            domains.entry(app_id).or_default().push(name);
        }
        Ok(domains)
    }

    pub async fn add_domain(&self, app: &App, domain: &str) -> Result<()> {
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
        self.insert_domain(Some(app.id), &domain).await?;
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
        if self.panel_domain().await? == domain {
            return Ok(());
        }
        if let Some(domain) = &domain {
            self.insert_domain(None, domain).await?;
        }
        sqlx::query("DELETE FROM domains WHERE app_id IS NULL AND name IS NOT ?")
            .bind(domain)
            .execute(&self.db)
            .await?;
        self.proxy.sync().await
    }

    async fn insert_domain(&self, app_id: Option<i64>, domain: &str) -> Result<()> {
        let inserted = sqlx::query(
            "INSERT INTO domains (name, app_id) VALUES (?, ?) ON CONFLICT (name) DO NOTHING",
        )
        .bind(domain)
        .bind(app_id)
        .execute(&self.db)
        .await?;
        if inserted.rows_affected() == 0 {
            return Err(Error::Conflict(format!("{domain} is already in use here.")));
        }
        Ok(())
    }

    /// Cleans up after a panel that stopped in the middle of something.
    pub async fn recover(&self) -> Result<()> {
        // Reading the containers first means that nothing changes when Docker
        // is not available, and the next attempt still finds the work to do.
        let containers = self.engine.containers().await?;
        sqlx::query(
            "UPDATE deploys SET status = 'failed', finished_at = ?,
             error = 'Plainship stopped during this deploy.' WHERE status = 'active'",
        )
        .bind(now())
        .execute(&self.db)
        .await?;
        // Visitors must not be on a container that is about to go. If this
        // fails the panel shows why, and nobody is being served anyway.
        let _ = self.proxy.sync().await;
        let current = self.current_deploys().await?;
        for container in containers {
            let wanted = current.get(&container.app_id).map(|deploy| deploy.id);
            if wanted != Some(container.deploy_id) {
                self.engine.remove(&container.id).await?;
            }
        }
        Ok(())
    }

    async fn remove_containers(&self, matches: impl Fn(&Container) -> bool) -> Result<()> {
        for container in self.engine.containers().await? {
            if matches(&container) {
                self.engine.stop(&container.id).await?;
                self.engine.remove(&container.id).await?;
            }
        }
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
    async fn lock(&self, app: &App) -> Result<OwnedMutexGuard<()>> {
        let busy = || {
            Error::Conflict(format!(
                "{} is busy with another operation. Try again when it finishes.",
                app.name
            ))
        };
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
        timeout(LOCK_TIMEOUT, lock.lock_owned())
            .await
            .map_err(|_| busy())
    }

    fn set_step(&self, app: &App, step: Step) {
        self.steps.lock().unwrap().insert(app.id, step);
        self.changed.notify_one();
    }

    pub fn step(&self, app_id: i64) -> Option<Step> {
        self.steps.lock().unwrap().get(&app_id).copied()
    }
}

impl Settings {
    fn validate(&self) -> Result<()> {
        valid_memory(self.memory_mb)?;
        if self
            .cpu_millis
            .is_some_and(|cpu| !(100..=256_000).contains(&cpu))
        {
            return Err(Error::Invalid(
                "Give the app at least a tenth of a CPU core.".into(),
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
            "Give the app at least {MIN_MEMORY_MB} MB of memory."
        )))
    }
}

fn validate_env(variables: &[Variable]) -> Result<()> {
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
        if value.len() > MAX_ENV_VALUE || value.contains('\0') {
            return Err(Error::Invalid(format!("The value of {key} is too long.")));
        }
    }
    Ok(())
}

fn env_context(app: &App, key: &str) -> String {
    format!("env/{}/{key}", app.id)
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
fn valid_name(name: &str) -> Result<()> {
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
fn normalize_image(image: &str) -> Result<String> {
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
