//! Apps that are created with everything they need at once, and leave nothing
//! behind when they do not work.

use std::time::Duration;

use tokio::{sync::OwnedMutexGuard, time::sleep};
use tokio_util::sync::CancellationToken;

use super::{
    App, Apps, Deploy, Settings, Step, Variable, data::Kind, deploy::Active, env_context,
    normalize_image, taken, valid_name, validate_env,
};
use crate::{
    db::now,
    error::{Error, Result},
    proxy::normalize_domain,
};

const RECHECK: Duration = Duration::from_millis(300);
/// What goes after the name of an app in the name of its database.
const DATABASE: &str = "-db";
/// How many of the last words of a version help to understand its end.
const LAST_LINES: usize = 12;

/// An app that does not exist yet.
pub struct NewApp<'a> {
    pub name: &'a str,
    /// Which one of the catalog it is.
    pub catalog: &'a str,
    pub image: &'a str,
    pub command: Option<&'a [String]>,
    pub settings: Settings,
    pub folders: &'a [String],
    pub domain: Option<&'a str>,
    pub has_database: bool,
}

/// An app that waits for something before its first deploy. Nothing else can
/// change it meanwhile.
pub struct Reserved {
    pub app: App,
    guard: OwnedMutexGuard<()>,
    /// Ends when someone cancels it.
    pub canceled: CancellationToken,
}

pub fn database_name(app: &str) -> String {
    format!("{app}{DATABASE}")
}

impl App {
    pub(super) fn own_command(&self) -> Option<Vec<String>> {
        serde_json::from_str(self.command.as_deref()?).ok()
    }
}

impl Apps {
    /// Creates an app without starting it.
    pub async fn reserve(&self, new: &NewApp<'_>) -> Result<Reserved> {
        self.wait_until_ready().await?;
        valid_name(new.name)?;
        new.settings.validate()?;
        let image = normalize_image(new.image)?;
        let domain = new.domain.map(normalize_domain).transpose()?;
        let database = database_name(new.name);
        if new.has_database && valid_name(&database).is_err() {
            return Err(Error::Invalid(
                "Use a name with up to 29 characters, because its database gets the same name with \
                 -db at the end."
                    .into(),
            ));
        }
        let command = new
            .command
            .map(serde_json::to_string)
            .transpose()
            .map_err(|err| Error::Internal(err.to_string()))?;

        let mut tx = self.db.begin().await?;
        let app: App = sqlx::query_as(
            "INSERT INTO apps (name, image, memory_mb, cpu_millis, port, health_path, command,
             catalog, installing, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 1, ?)
             ON CONFLICT (name) DO NOTHING RETURNING *",
        )
        .bind(new.name)
        .bind(image)
        .bind(new.settings.memory_mb)
        .bind(new.settings.cpu_millis)
        .bind(new.settings.port)
        .bind(&new.settings.health_path)
        .bind(command)
        .bind(new.catalog)
        .bind(now())
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| taken(new.name))?;
        let database_exists: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM apps WHERE name = ?)")
                .bind(&database)
                .fetch_one(&mut *tx)
                .await?;
        if new.has_database && database_exists {
            return Err(Error::Conflict(format!(
                "You already have an app called {database}, which is the name that the database of \
                 {} would get. Choose another name.",
                new.name
            )));
        }
        for path in new.folders {
            sqlx::query("INSERT INTO volumes (name, app_id, path) VALUES (?, ?, ?)")
                .bind(self.new_volume(&app)?)
                .bind(app.id)
                .bind(path)
                .execute(&mut *tx)
                .await?;
        }
        if let Some(domain) = &domain {
            let inserted = sqlx::query(
                "INSERT INTO domains (name, app_id) VALUES (?, ?) ON CONFLICT (name) DO NOTHING",
            )
            .bind(domain)
            .bind(app.id)
            .execute(&mut *tx)
            .await?;
            if inserted.rows_affected() == 0 {
                return Err(Error::Conflict(format!("{domain} is already in use here.")));
            }
        }
        tx.commit().await?;

        let guard = self.lock(&app).await?;
        let canceled = CancellationToken::new();
        let active = Active::waiting(canceled.clone());
        self.active.lock().unwrap().insert(app.id, active);
        if new.has_database {
            self.set_step(&app, Step::Database);
        }
        Ok(Reserved {
            app,
            guard,
            canceled,
        })
    }

    /// Starts the first deploy of a reserved app, with these variables.
    pub async fn launch(&self, reserved: Reserved, env: &[Variable]) -> Result<()> {
        let Reserved { app, guard, .. } = reserved;
        validate_env(env)?;
        let mut tx = self.db.begin().await?;
        for Variable { key, value } in env {
            sqlx::query("INSERT INTO env (app_id, key, value) VALUES (?, ?, ?)")
                .bind(app.id)
                .bind(key)
                .bind(self.secrets.encrypt(&env_context(&app, key), value)?)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        self.repeat(guard, &app).await
    }

    /// Waits until the last deploy of an app ends, and fails if it did.
    pub async fn wait_for_deploy(&self, app: &App) -> Result<()> {
        loop {
            let last = self.last_deploy(app).await?.ok_or_else(|| {
                Error::NotFound(format!("{} was deleted in the meantime.", app.name))
            })?;
            match last.status.as_str() {
                "active" => sleep(RECHECK).await,
                "succeeded" => return Ok(()),
                _ => return Err(Error::Internal(last.error.unwrap_or_default())),
            }
        }
    }

    async fn last_deploy(&self, app: &App) -> Result<Option<Deploy>> {
        Ok(
            sqlx::query_as("SELECT * FROM deploys WHERE app_id = ? ORDER BY id DESC LIMIT 1")
                .bind(app.id)
                .fetch_optional(&self.db)
                .await?,
        )
    }

    /// What the last version of an app printed before it ended.
    pub async fn last_words(&self, app: &App) -> Vec<String> {
        let Ok(Some(deploy)) = self.last_deploy(app).await else {
            return Vec::new();
        };
        let (mut words, mut offset) = (Vec::new(), 0);
        while let Ok((lines, next)) = self.journals.read(deploy.id, offset)
            && !lines.is_empty()
        {
            let said = lines.iter().filter_map(|line| line.text.strip_prefix("> "));
            words.extend(
                said.filter(|text| !text.trim().is_empty())
                    .map(str::to_owned),
            );
            offset = next;
        }
        words.split_off(words.len().saturating_sub(LAST_LINES))
    }

    pub async fn finish_install(&self, app: &App) -> Result<()> {
        sqlx::query("UPDATE apps SET installing = 0 WHERE id = ?")
            .bind(app.id)
            .execute(&self.db)
            .await?;
        self.changed.notify_one();
        Ok(())
    }

    /// Lets go of an app that will not have its first deploy.
    pub fn give_up(&self, reserved: Reserved) {
        self.active.lock().unwrap().remove(&reserved.app.id);
        self.steps.lock().unwrap().remove(&reserved.app.id);
    }

    /// The apps whose installation did not end.
    pub async fn unfinished_installs(&self) -> Result<Vec<App>> {
        Ok(sqlx::query_as("SELECT * FROM apps WHERE installing = 1")
            .fetch_all(&self.db)
            .await?)
    }

    /// The database that was created together with an app. One with that name
    /// from before the app is something else.
    pub async fn own_database(&self, app: &App) -> Result<Option<App>> {
        Ok(
            sqlx::query_as("SELECT * FROM apps WHERE name = ? AND id > ? AND kind <> ?")
                .bind(database_name(&app.name))
                .bind(app.id)
                .bind(Kind::App)
                .fetch_optional(&self.db)
                .await?,
        )
    }

    /// Stops showing the first steps of an app.
    pub async fn dismiss_steps(&self, app: &App) -> Result<()> {
        sqlx::query("UPDATE apps SET catalog = NULL WHERE id = ?")
            .bind(app.id)
            .execute(&self.db)
            .await?;
        self.changed.notify_one();
        Ok(())
    }
}
