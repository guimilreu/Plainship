//! How a version of an app gets built, started, and replaced.

use std::{collections::HashSet, time::Duration};

use futures_util::future::BoxFuture;
use tokio::{
    sync::OwnedMutexGuard,
    time::{Instant, sleep},
};
use tokio_util::sync::CancellationToken;

use super::{
    App, Apps, Deploy, Step, Variable, crash_reason,
    data::{self, Backup},
    no_port, normalize_image, refuse_database,
};
use crate::{
    builder,
    db::now,
    docker::{Folder, Spec},
    error::{Error, Result},
    github::Repo,
    journal::Journal,
    proxy::container_name,
};

/// How long a new version must stay up before it replaces the old one.
const SETTLE: Duration = Duration::from_secs(3);
/// How long a new version has to start answering.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(120);
/// How long the old version has to finish the requests it already received.
const DRAIN: Duration = Duration::from_secs(10);
/// Where an app built from code listens, unless something says otherwise.
const DEFAULT_PORT: i64 = 3000;
/// Versions that can come back at once, because their image is still here.
const KEPT_IMAGES: usize = 5;
const KEPT_DEPLOYS: i64 = 50;

enum Work {
    /// Download this image, even if there is one with the same name here.
    Pull(String),
    /// Build the last commit.
    Build,
    /// Run what an earlier deploy ran.
    Repeat(Box<Deploy>, Data),
}

/// Which data the new version finds in its folders.
enum Data {
    Current,
    /// What a backup has.
    Backup(Box<Backup>),
    /// What was there before the last restore.
    Before,
}

/// A deploy in progress, and the way to end it.
pub(super) struct Active {
    cancel: CancellationToken,
    /// Whether it is making a version from code that a newer push replaces.
    builds: bool,
}

impl Apps {
    /// Gets the newest version and replaces the running one with it.
    pub async fn deploy(&self, app: &App, image: Option<&str>) -> Result<()> {
        if image.is_some() {
            // Another version may not understand the data.
            refuse_database(app)?;
        }
        let work = match image {
            Some(_) if app.repo.is_some() => {
                return Err(Error::Invalid(
                    "This app is built from a repository, so it cannot run another image.".into(),
                ));
            }
            Some(image) => Work::Pull(normalize_image(image)?),
            None if app.repo.is_some() => Work::Build,
            None => Work::Pull(app.image.clone()),
        };
        let guard = self.lock(app).await?;
        self.begin(guard, app, work).await
    }

    /// Replaces the container with a new one of the same version.
    pub async fn restart(&self, app: &App) -> Result<()> {
        let guard = self.lock(app).await?;
        self.repeat(guard, app).await
    }

    pub(super) async fn repeat(&self, guard: OwnedMutexGuard<()>, app: &App) -> Result<()> {
        let work = match self.current_deploys().await?.remove(&app.id) {
            Some(current) => Work::Repeat(Box::new(current), Data::Current),
            // It never ran, so there is nothing to repeat.
            None if app.repo.is_some() => Work::Build,
            None => Work::Pull(app.image.clone()),
        };
        self.begin(guard, app, work).await
    }

    /// Goes back to the version of an earlier deploy, with the variables and
    /// limits of today.
    pub async fn roll_back(&self, app: &App, deploy_id: i64) -> Result<()> {
        let found: Option<Deploy> = sqlx::query_as(
            "SELECT * FROM deploys WHERE id = ? AND app_id = ? AND status = 'succeeded'
             AND (image_id IS NOT NULL OR commit_sha IS NOT NULL)",
        )
        .bind(deploy_id)
        .bind(app.id)
        .fetch_optional(&self.db)
        .await?;
        let deploy = found.ok_or_else(|| {
            Error::NotFound("That version is not on the server anymore.".to_owned())
        })?;
        let guard = self.lock(app).await?;
        self.begin(guard, app, Work::Repeat(Box::new(deploy), Data::Current))
            .await
    }

    /// Replaces the data of an app with what a backup has. The current data
    /// stays for a few days, and `undo_restore` brings it back.
    pub async fn restore(&self, app: &App, backup: Backup) -> Result<()> {
        if !backup.key.ends_with(app.kind.extension()) {
            return Err(Error::Invalid(
                "That is a backup of something else.".to_owned(),
            ));
        }
        if self.folders(app.id).await?.is_empty() {
            return Err(Error::Invalid(format!(
                "{} has no folder to put the backup in. Add one in Settings first.",
                app.name
            )));
        }
        self.change_data(app, Data::Backup(Box::new(backup))).await
    }

    pub async fn undo_restore(&self, app: &App) -> Result<()> {
        self.change_data(app, Data::Before).await
    }

    async fn change_data(&self, app: &App, data: Data) -> Result<()> {
        let guard = self.lock(app).await?;
        self.refuse_during_backup(app).await?;
        let current = self.current_deploys().await?.remove(&app.id);
        let current = current
            .ok_or_else(|| Error::Conflict(format!("{} has to run once before that.", app.name)))?;
        self.begin(guard, app, Work::Repeat(Box::new(current), data))
            .await
    }

    /// Ends the deploy in progress. The version that was running stays.
    pub fn cancel(&self, app: &App) -> Result<()> {
        match self.active.lock().unwrap().get(&app.id) {
            Some(active) => {
                active.cancel.cancel();
                Ok(())
            }
            None => Err(Error::Conflict(format!("{} is not deploying.", app.name))),
        }
    }

    /// Deploys the apps that follow a branch that just changed.
    pub async fn pushed(&self, repo: &str, branch: &str) -> Result<()> {
        // GitHub ignores case in names of repositories, but not of branches.
        let apps: Vec<App> = sqlx::query_as(
            "SELECT * FROM apps WHERE repo = ? COLLATE NOCASE AND branch = ?
             AND auto_deploy = 1 AND stopped = 0",
        )
        .bind(repo)
        .bind(branch)
        .fetch_all(&self.db)
        .await?;
        for app in apps {
            self.pushes.lock().unwrap().insert(app.id);
            let deploying = {
                let active = self.active.lock().unwrap();
                let active = active.get(&app.id);
                // Nobody needs a version that is already old.
                if let Some(active) = active.filter(|active| active.builds) {
                    active.cancel.cancel();
                }
                active.is_some()
            };
            if !deploying {
                self.deploy_pushed(&app.name).await;
            }
        }
        Ok(())
    }

    /// Deploys what was pushed while the app was busy, if anything was.
    ///
    /// Boxed because it starts a deploy, and a deploy ends by calling it.
    fn deploy_pushed<'a>(&'a self, name: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            // The app may have been deleted or changed in the meantime.
            let Ok(app) = self.get(name).await else {
                return;
            };
            if !self.pushes.lock().unwrap().remove(&app.id) || !app.auto_deploy || app.stopped {
                return;
            }
            match self.deploy(&app, None).await {
                // Whatever is happening looks for pushes when it ends.
                Err(Error::Conflict(_)) => {
                    self.pushes.lock().unwrap().insert(app.id);
                }
                Err(err) => eprintln!("error: could not deploy a push to {name}: {err}"),
                Ok(()) => {}
            }
        })
    }

    async fn begin(&self, guard: OwnedMutexGuard<()>, app: &App, work: Work) -> Result<()> {
        let (kind, image, from) = match &work {
            Work::Pull(image) => ("deploy", image.as_str(), None),
            Work::Build => ("deploy", "", None),
            Work::Repeat(from, data) => {
                let current = self.current_deploys().await?.remove(&app.id);
                let same = current.is_none_or(|current| current.id == from.id);
                let kind = match data {
                    Data::Current if same => "restart",
                    Data::Current => "rollback",
                    Data::Backup(_) => "restore",
                    Data::Before => "undo",
                };
                (kind, from.image.as_str(), Some(from))
            }
        };
        let deploy: Deploy = sqlx::query_as(
            "INSERT INTO deploys
             (app_id, kind, image, commit_sha, commit_message, status, started_at)
             VALUES (?, ?, ?, ?, ?, 'active', ?) RETURNING *",
        )
        .bind(app.id)
        .bind(kind)
        .bind(image)
        .bind(from.and_then(|from| from.commit_sha.as_deref()))
        .bind(from.and_then(|from| from.commit_message.as_deref()))
        .bind(now())
        .fetch_one(&self.db)
        .await?;
        let cancel = CancellationToken::new();
        let active = Active {
            cancel: cancel.clone(),
            builds: matches!(work, Work::Build),
        };
        self.active.lock().unwrap().insert(app.id, active);
        self.changed.notify_one();

        let (apps, app) = (self.clone(), app.clone());
        tokio::spawn(async move {
            let outcome = tokio::select! {
                result = apps.replace(&app, &deploy, work) => Some(result),
                () = cancel.cancelled() => None,
            };
            let succeeded = matches!(outcome, Some(Ok(())));
            if let Err(err) = apps.finish(&app, &deploy, outcome).await {
                eprintln!("error: could not record deploy {}: {err}", deploy.id);
            }
            apps.active.lock().unwrap().remove(&app.id);
            apps.steps.lock().unwrap().remove(&app.id);
            drop(guard);
            apps.changed.notify_one();
            apps.deploy_pushed(&app.name).await;
            if succeeded {
                apps.retire_before(&app, deploy.id).await;
            }
            if let Err(err) = apps.forget_old_versions(&app).await {
                eprintln!("error: could not clean up after {}: {err}", app.name);
            }
        });
        Ok(())
    }

    /// Starts the new version. The old one goes away only after the new one
    /// proved that it works.
    async fn replace(&self, app: &App, deploy: &Deploy, work: Work) -> Result<()> {
        let env = self.env(app).await?;
        let secrets = env.iter().map(|variable| variable.value.clone()).collect();
        let journal = self
            .journals
            .start(deploy.id, secrets)
            .map_err(|err| Error::Internal(format!("Could not write the deploy log: {err}")))?;
        let result = self.try_replace(app, deploy, work, env, &journal).await;
        match &result {
            Ok(()) => journal.write("This version is running"),
            Err(err) => journal.write(&err.to_string()),
        }
        result
    }

    async fn try_replace(
        &self,
        app: &App,
        deploy: &Deploy,
        work: Work,
        mut env: Vec<Variable>,
        journal: &Journal,
    ) -> Result<()> {
        let (work, data) = match work {
            Work::Repeat(from, data) => (Work::Repeat(from, Data::Current), data),
            work => (work, Data::Current),
        };
        let image = self.image(app, deploy, work, &env, journal).await?;
        let folders = match data {
            Data::Current => self.folders(app.id).await?,
            Data::Backup(backup) => {
                self.set_step(app, Step::Restoring);
                self.restore_into_new(app, deploy, &image, &backup, journal)
                    .await?
            }
            Data::Before => self.take_retired(app, deploy).await?,
        };
        self.set_step(app, Step::Starting);
        let mut port = app.port;
        if port.is_none() {
            port = self.engine.exposed_port(&image).await?;
        }
        if app.repo.is_some() {
            port = port.or(Some(DEFAULT_PORT));
        }
        sqlx::query("UPDATE deploys SET port = ? WHERE id = ?")
            .bind(port)
            .bind(deploy.id)
            .execute(&self.db)
            .await?;
        // A public image already knows its port, and may use PORT for
        // something else.
        if let Some(port) = port
            && (app.port.is_some() || app.repo.is_some())
            && !env.iter().any(|variable| variable.key == "PORT")
        {
            env.push(Variable {
                key: "PORT".into(),
                value: port.to_string(),
            });
        }
        self.make_room(app, &folders, journal).await?;
        journal.write("Starting the new version");
        let id = self
            .engine
            .run(&Spec {
                app_id: app.id,
                app_name: &app.name,
                deploy_id: deploy.id,
                image: &image,
                memory_mb: app.memory_mb,
                cpu_millis: app.cpu_millis,
                env: env
                    .into_iter()
                    .map(|Variable { key, value }| format!("{key}={value}"))
                    .collect(),
                command: data::command(app),
                folders: &folders,
            })
            .await?;
        self.set_step(app, Step::Checking);
        let checked = self.check(app, deploy, &id, port, journal).await;
        if checked.is_err() {
            // The reason is usually in what it printed before it ended.
            for line in self.engine.last_logs(&id).await.unwrap_or_default() {
                journal.write(&format!("> {}", line.text));
            }
            self.engine.remove(&id).await?;
        }
        checked
    }

    /// Two versions that write to the same files would damage them, so the old
    /// one stops first. `finish` brings it back if the new one does not work.
    async fn make_room(&self, app: &App, folders: &[Folder], journal: &Journal) -> Result<()> {
        if folders.is_empty() {
            return Ok(());
        }
        if let Some(container) = self.container(app.id).await?.filter(|c| c.running) {
            journal.write("Stopping the current version, because it uses the same data");
            self.end(&container).await?;
        }
        Ok(())
    }

    /// Makes sure that the image is on the server, and returns its id. A name
    /// can point to another image later, and the id cannot.
    async fn image(
        &self,
        app: &App,
        deploy: &Deploy,
        work: Work,
        env: &[Variable],
        journal: &Journal,
    ) -> Result<String> {
        let (name, own, before) = match work {
            Work::Repeat(from, _) => {
                if let Some(id) = from.image_id
                    && self.engine.image_id(&id).await?.is_some()
                {
                    self.set_image(deploy, &from.image, &id, from.own_image)
                        .await?;
                    return Ok(id);
                }
                if app.repo.is_some() {
                    let name = self
                        .build(app, deploy, from.commit_sha, env, journal)
                        .await?;
                    (name, true, None)
                } else {
                    let before = self.engine.image_id(&from.image).await?;
                    if before.is_none() {
                        self.pull(app, &from.image, journal).await?;
                    }
                    (from.image, false, before)
                }
            }
            Work::Pull(name) => {
                let before = self.engine.image_id(&name).await?;
                self.pull(app, &name, journal).await?;
                (name, false, before)
            }
            Work::Build => {
                let name = self.build(app, deploy, None, env, journal).await?;
                (name, true, None)
            }
        };
        let id = self.engine.image_id(&name).await?.ok_or_else(|| {
            Error::Internal(format!("The image {name} disappeared from this server."))
        })?;
        // An image that was already here may belong to someone else, so it is
        // never removed. Unless an earlier deploy brought it.
        let own = own
            || before.as_ref() != Some(&id)
            || sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM deploys WHERE image_id = ? AND own_image = 1)",
            )
            .bind(&id)
            .fetch_one(&self.db)
            .await?;
        self.set_image(deploy, &name, &id, own).await?;
        Ok(id)
    }

    async fn pull(&self, app: &App, image: &str, journal: &Journal) -> Result<()> {
        self.set_step(app, Step::Downloading);
        journal.write(&format!("Downloading {image}"));
        self.engine.pull(image).await
    }

    /// Builds a commit, or the last one, and returns the name of the image.
    async fn build(
        &self,
        app: &App,
        deploy: &Deploy,
        sha: Option<String>,
        env: &[Variable],
        journal: &Journal,
    ) -> Result<String> {
        let repo = Repo {
            name: app.repo.clone().unwrap_or_default(),
            installation_id: app.installation_id,
        };
        self.set_step(app, Step::Queued);
        let turn = self.builder.turn().await?;
        self.set_step(app, Step::Downloading);
        // Looked up only now, so that waiting does not make it old.
        let sha = match sha {
            Some(sha) => sha,
            None => {
                let branch = app.branch.as_deref().unwrap_or_default();
                let commit = self.github.head(&repo, branch).await?;
                sqlx::query("UPDATE deploys SET commit_sha = ?, commit_message = ? WHERE id = ?")
                    .bind(&commit.sha)
                    .bind(&commit.message)
                    .bind(deploy.id)
                    .execute(&self.db)
                    .await?;
                journal.write(&format!("Commit {:.7} {}", commit.sha, commit.message));
                commit.sha
            }
        };
        let code = self.github.code(&repo, &sha).await?;
        let tag = self.engine.image_name(&app.name, deploy.id);
        self.set_step(app, Step::Building);
        let source = builder::Source {
            app: &app.name,
            tag: &tag,
            root_dir: &app.root_dir,
            dockerfile: app.dockerfile.as_deref(),
            env,
        };
        self.builder.build(turn, &source, code, journal).await?;
        Ok(tag)
    }

    async fn set_image(&self, deploy: &Deploy, name: &str, id: &str, own: bool) -> Result<()> {
        sqlx::query("UPDATE deploys SET image = ?, image_id = ?, own_image = ? WHERE id = ?")
            .bind(name)
            .bind(id)
            .bind(own)
            .bind(deploy.id)
            .execute(&self.db)
            .await?;
        Ok(())
    }

    /// Returns once the new version is ready to replace the old one.
    async fn check(
        &self,
        app: &App,
        deploy: &Deploy,
        id: &str,
        port: Option<i64>,
        journal: &Journal,
    ) -> Result<()> {
        let domains = self.domains(app).await?;
        let must_answer = app.health_path.is_some() || !domains.is_empty();
        if must_answer && port.is_none() {
            return Err(no_port());
        }
        if let Some(port) = port.filter(|_| must_answer) {
            journal.write(&format!("Waiting for an answer on port {port}"));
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
                if !self.takes_connections(app.kind, id).await.unwrap_or(false) {
                    if started.elapsed() >= ANSWER_TIMEOUT {
                        return Err(Error::Internal(
                            "It is running, but it does not take connections.".into(),
                        ));
                    }
                } else if started.elapsed() >= SETTLE {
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

    /// `outcome` is `None` when the deploy was canceled.
    async fn finish(&self, app: &App, deploy: &Deploy, outcome: Option<Result<()>>) -> Result<()> {
        let (status, error) = match &outcome {
            Some(Ok(())) => ("succeeded", None),
            Some(Err(err)) => ("failed", Some(err.to_string())),
            None => ("canceled", Some("The deploy was canceled.".to_owned())),
        };
        // Before the status says that it ended, or what was running before would
        // look like it crashed.
        let cleaned = match status {
            "succeeded" => Ok(()),
            _ => self.go_back(app, deploy).await,
        };
        let mut tx = self.db.begin().await?;
        sqlx::query("UPDATE deploys SET status = ?, error = ?, finished_at = ? WHERE id = ?")
            .bind(status)
            .bind(error)
            .bind(now())
            .bind(deploy.id)
            .execute(&mut *tx)
            .await?;
        if status == "succeeded" {
            sqlx::query(
                "UPDATE apps SET stopped = 0,
                 image = (SELECT image FROM deploys WHERE id = ?) WHERE id = ?",
            )
            .bind(deploy.id)
            .bind(app.id)
            .execute(&mut *tx)
            .await?;
            // The folders that it brought are now the ones in use.
            sqlx::query(
                "UPDATE volumes SET retired_at = ?1 WHERE app_id = ?2 AND deploy_id IS NULL
                 AND retired_at IS NULL
                 AND path IN (SELECT path FROM volumes WHERE deploy_id = ?3)",
            )
            .bind(now())
            .bind(app.id)
            .bind(deploy.id)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE volumes SET deploy_id = NULL, retired_at = NULL WHERE deploy_id = ?",
            )
            .bind(deploy.id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        cleaned
    }

    /// Leaves everything as it was before a deploy that did not work.
    async fn go_back(&self, app: &App, deploy: &Deploy) -> Result<()> {
        self.remove_containers(|c| c.app_id == app.id && c.deploy_id == deploy.id)
            .await?;
        self.bring_back(app).await?;
        self.engine.clean_up(Some(&data::task(deploy))).await?;
        self.give_back_folders(deploy.id).await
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

    /// Frees the space of versions that are too old to go back to.
    async fn forget_old_versions(&self, app: &App) -> Result<()> {
        let forgotten: Vec<i64> = sqlx::query_scalar(
            "DELETE FROM deploys WHERE app_id = ?1
             AND id NOT IN (SELECT id FROM deploys WHERE app_id = ?1 ORDER BY id DESC LIMIT ?2)
             AND id < (SELECT max(id) FROM deploys WHERE app_id = ?1 AND status = 'succeeded')
             AND own_image = 0
             RETURNING id",
        )
        .bind(app.id)
        .bind(KEPT_DEPLOYS)
        .fetch_all(&self.db)
        .await?;
        for id in forgotten {
            self.journals.remove(id);
        }

        let deploys: Vec<Deploy> = sqlx::query_as(
            "SELECT * FROM deploys WHERE app_id = ? AND image_id IS NOT NULL ORDER BY id DESC",
        )
        .bind(app.id)
        .fetch_all(&self.db)
        .await?;
        let mut kept = HashSet::new();
        for deploy in &deploys {
            let wanted = match deploy.status.as_str() {
                "active" => true,
                "succeeded" => kept.len() < KEPT_IMAGES,
                _ => false,
            };
            if wanted {
                kept.extend(deploy.image_id.clone());
            }
        }
        self.remove_images(&deploys, &kept).await
    }

    /// Removes the images of these deploys, except the ones in `kept`, in use
    /// by other apps, or that were here before Plainship needed them.
    pub(super) async fn remove_images(
        &self,
        deploys: &[Deploy],
        kept: &HashSet<String>,
    ) -> Result<()> {
        let mut seen = HashSet::new();
        for deploy in deploys {
            let Some(id) = &deploy.image_id else { continue };
            if !deploy.own_image || kept.contains(id) || !seen.insert(id) {
                continue;
            }
            let shared: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM deploys WHERE image_id = ? AND app_id <> ?)",
            )
            .bind(id)
            .bind(deploy.app_id)
            .fetch_one(&self.db)
            .await?;
            if !shared && self.engine.remove_image(id).await? {
                sqlx::query("UPDATE deploys SET image_id = NULL, own_image = 0 WHERE image_id = ?")
                    .bind(id)
                    .execute(&self.db)
                    .await?;
            }
        }
        Ok(())
    }
}
