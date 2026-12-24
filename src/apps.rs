//! Apps and the operations an administrator can run on them.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::Serialize;
use sqlx::SqlitePool;
use tokio::{
    sync::{Notify, OwnedMutexGuard},
    time::{sleep, timeout},
};

use crate::{
    db::now,
    docker::{Container, Engine, Spec},
    error::{Error, Result},
};

pub const MIN_MEMORY_MB: i64 = 64;
/// How long a new version must stay up before it replaces the old one.
const SETTLE: Duration = Duration::from_secs(3);
const LOCK_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct App {
    pub id: i64,
    pub name: String,
    pub image: String,
    pub memory_mb: i64,
    pub stopped: bool,
    pub created_at: i64,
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
    /// Two operations on the same app would fight over its container.
    locks: Arc<Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>>>,
    steps: Arc<Mutex<HashMap<i64, Step>>>,
    /// Wakes the monitor when something changed that Docker does not report.
    pub changed: Arc<Notify>,
}

impl Apps {
    pub fn new(db: SqlitePool, engine: Engine) -> Self {
        Self {
            db,
            engine,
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
        if memory_mb < MIN_MEMORY_MB {
            return Err(Error::Invalid(format!(
                "Give the app at least {MIN_MEMORY_MB} MB of memory."
            )));
        }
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
        self.begin(app, image, true).await
    }

    /// Replaces the container with a new one from the image that is already on
    /// the server.
    pub async fn restart(&self, app: &App) -> Result<()> {
        self.begin(app, app.image.clone(), false).await
    }

    async fn begin(&self, app: &App, image: String, pull: bool) -> Result<()> {
        let guard = self.lock(app).await?;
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
            if let Err(err) = apps.finish(&app, &deploy, result).await {
                eprintln!("error: could not record deploy {}: {err}", deploy.id);
            }
            apps.steps.lock().unwrap().remove(&app.id);
            drop(guard);
            apps.changed.notify_one();
        });
        Ok(())
    }

    /// Starts the new version and removes the old one only after the new one
    /// proved that it stays up.
    async fn replace(&self, app: &App, deploy: &Deploy, pull: bool) -> Result<()> {
        if pull {
            self.set_step(app, Step::Downloading);
            self.engine.pull(&deploy.image).await?;
        }
        self.set_step(app, Step::Starting);
        let id = self
            .engine
            .run(&Spec {
                app_id: app.id,
                app_name: &app.name,
                deploy_id: deploy.id,
                image: &deploy.image,
                memory_mb: app.memory_mb,
            })
            .await?;

        self.set_step(app, Step::Checking);
        sleep(SETTLE).await;
        let problem = match self.engine.container(&id).await? {
            Some(container) if container.running && container.restarts == 0 => None,
            Some(container) => Some(crash_reason(
                container.exit_code,
                container.out_of_memory,
                app.memory_mb,
            )),
            None => Some("Its container was removed while it was starting.".to_owned()),
        };
        if let Some(problem) = problem {
            self.engine.remove(&id).await?;
            return Err(Error::Internal(format!("It did not stay up. {problem}")));
        }
        Ok(())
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
        self.remove_containers(|c| {
            c.app_id == app.id && (c.deploy_id != deploy.id) == result.is_ok()
        })
        .await
    }

    pub async fn stop(&self, app: &App) -> Result<()> {
        let _guard = self.lock(app).await?;
        // The intention is saved first. Otherwise the monitor would see the
        // container exit and report a crash.
        self.set_stopped(app, true).await?;
        let stopped = async {
            if let Some(container) = self.container(app.id).await? {
                self.engine.stop(&container.id).await?;
            }
            Ok(())
        }
        .await;
        if stopped.is_err() {
            self.set_stopped(app, false).await?;
        }
        self.changed.notify_one();
        stopped
    }

    pub async fn start(&self, app: &App) -> Result<()> {
        let guard = self.lock(app).await?;
        if let Some(container) = self.container(app.id).await? {
            self.engine.start(&container.id).await?;
            self.set_stopped(app, false).await?;
            self.changed.notify_one();
            return Ok(());
        }
        drop(guard);
        self.deploy(app, None).await
    }

    pub async fn delete(&self, app: &App) -> Result<()> {
        let _guard = self.lock(app).await?;
        self.remove_containers(|c| c.app_id == app.id).await?;
        sqlx::query("DELETE FROM apps WHERE id = ?")
            .bind(app.id)
            .execute(&self.db)
            .await?;
        self.changed.notify_one();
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

    pub fn is_busy(&self, app_id: i64) -> bool {
        self.locks
            .lock()
            .unwrap()
            .get(&app_id)
            .is_some_and(|lock| lock.try_lock().is_err())
    }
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
