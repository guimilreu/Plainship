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
    activity::Activity,
    builder::{self, without_colors},
    db::now,
    docker::{Folder, Spec},
    error::{Error, Result},
    github::Repo,
    journal::Journal,
    logs::parse_time,
    proxy::container_name,
};

/// How long a new version must stay up before it replaces the old one.
const SETTLE: Duration = Duration::from_secs(3);
/// How long a new version has to start answering. Some need minutes on a small
/// server, and one that crashes does not wait for this.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(300);
/// How long the old version has to finish the requests it already received.
const DRAIN: Duration = Duration::from_secs(10);
/// Where an app built from code listens, unless something says otherwise.
const DEFAULT_PORT: i64 = 3000;
/// Versions that can come back at once, because their image is still here.
const KEPT_IMAGES: usize = 5;
/// The same, after someone asked for more space.
const SPARED_IMAGES: usize = 2;
const KEPT_DEPLOYS: i64 = 50;
/// How long to wait before trying again what has to work in the end.
const RETRY: Duration = Duration::from_secs(5);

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
    /// What another data replaced at this moment.
    Before(i64),
    /// What it has, in other folders.
    Folders(Vec<String>),
}

/// A deploy in progress, and the way to end it.
pub(super) struct Active {
    cancel: CancellationToken,
    /// Whether it is making a version from code that a newer push replaces.
    builds: bool,
}

impl Active {
    /// For an app that is not deploying yet, but can be canceled.
    pub(super) fn waiting(cancel: CancellationToken) -> Self {
        Self {
            cancel,
            builds: false,
        }
    }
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

    /// Does what the last deploy wanted to do and could not.
    pub async fn retry(&self, app: &App) -> Result<()> {
        let last = self.latest_deploys(i64::MAX).await?.remove(&app.id);
        let last = last
            .filter(|last| matches!(last.status.as_str(), "failed" | "canceled"))
            .ok_or_else(|| Error::Conflict("The last deploy did not fail.".into()))?;
        match last.kind.as_str() {
            // What was pushed since then may be the correction.
            "deploy" if app.repo.is_some() => self.deploy(app, None).await,
            "deploy" => {
                let guard = self.lock(app).await?;
                self.begin(guard, app, Work::Pull(last.image)).await
            }
            "rollback" => {
                let wanted: Option<i64> = sqlx::query_scalar(
                    "SELECT max(id) FROM deploys WHERE app_id = ? AND status = 'succeeded'
                     AND image = ? AND commit_sha IS ?",
                )
                .bind(app.id)
                .bind(&last.image)
                .bind(&last.commit_sha)
                .fetch_one(&self.db)
                .await?;
                // There is no deploy with this number, and it says so.
                self.roll_back(app, wanted.unwrap_or(0)).await
            }
            "restart" => self.restart(app).await,
            _ => Err(Error::Conflict(
                "Choose the data again in the backups of this app.".into(),
            )),
        }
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
        let gone = || Error::NotFound("That version is not on the server anymore.".to_owned());
        let deploy = found.ok_or_else(gone)?;
        // Its name may point to another version by now. Code can be built again.
        if let Some(id) = &deploy.image_id
            && app.repo.is_none()
            && self.engine.image_id(id).await?.is_none()
        {
            return Err(gone());
        }
        let guard = self.lock(app).await?;
        self.begin(guard, app, Work::Repeat(Box::new(deploy), Data::Current))
            .await
    }

    /// Replaces the data of an app with what a backup has. The current data
    /// stays for a few days, and `undo_restore` can bring it back.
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

    /// Switches to the data that was replaced at a moment.
    pub async fn undo_restore(&self, app: &App, replaced_at: i64) -> Result<()> {
        self.change_data(app, Data::Before(replaced_at)).await
    }

    pub(super) async fn deploy_folders(
        &self,
        guard: OwnedMutexGuard<()>,
        app: &App,
        current: Deploy,
        paths: Vec<String>,
    ) -> Result<()> {
        let work = Work::Repeat(Box::new(current), Data::Folders(paths));
        self.begin(guard, app, work).await
    }

    async fn change_data(&self, app: &App, data: Data) -> Result<()> {
        let guard = self.lock(app).await?;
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
        self.follow_new_name(repo).await?;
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

    /// Finds the apps of a repository that has another name on GitHub now.
    async fn follow_new_name(&self, new: &str) -> Result<()> {
        let known: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT repo FROM apps WHERE repo IS NOT NULL AND installation_id IS NOT NULL",
        )
        .fetch_all(&self.db)
        .await?;
        if known.iter().any(|name| name.eq_ignore_ascii_case(new)) {
            return Ok(());
        }
        for name in known {
            let repo = Repo {
                name,
                connected: true,
            };
            // It may be gone, or not be for the app of this server anymore.
            let current = self.github.current_name(&repo).await;
            if current.is_ok_and(|current| current.eq_ignore_ascii_case(new)) {
                sqlx::query("UPDATE apps SET repo = ? WHERE repo = ?")
                    .bind(new)
                    .bind(&repo.name)
                    .execute(&self.db)
                    .await?;
            }
        }
        Ok(())
    }

    /// Deploys what was pushed while the app was busy, if anything was.
    ///
    /// Boxed because it starts a deploy, and a deploy ends by calling it.
    pub fn deploy_pushed<'a>(&'a self, name: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            // The app may have been deleted or changed in the meantime.
            let Ok(app) = self.get(name).await else {
                return;
            };
            if !self.pushes.lock().unwrap().remove(&app.id) || !app.auto_deploy || app.stopped {
                return;
            }
            let deployed = self.deploy(&app, None).await;
            if !matches!(deployed, Err(Error::Conflict(_))) {
                let text = format!("Deployed {name} after a push");
                let activity = Activity::new(self.db.clone());
                let worked = deployed.is_ok();
                activity.record_own(Some(name), &text, worked).await;
            }
            match deployed {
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
                    Data::Current if !same => "rollback",
                    Data::Current | Data::Folders(_) => "restart",
                    Data::Backup(_) => "restore",
                    Data::Before(_) => "undo",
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
            let succeeded = matches!(outcome, Some(Ok(_)));
            apps.finish(&app, &deploy, outcome).await;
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
    /// proved that it works. Returns the folders that it uses.
    async fn replace(&self, app: &App, deploy: &Deploy, work: Work) -> Result<Vec<Folder>> {
        let env = self.env(app).await?;
        let secrets = env.iter().map(|variable| variable.value.clone()).collect();
        let journal = self
            .journals
            .start(deploy.id, secrets)
            .map_err(|err| Error::Internal(format!("Could not write the deploy log: {err}")))?;
        let result = self.try_replace(app, deploy, work, env, &journal).await;
        match &result {
            Ok(_) => journal.write("This version is running"),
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
    ) -> Result<Vec<Folder>> {
        let (work, data) = match work {
            Work::Repeat(from, data) => (Work::Repeat(from, Data::Current), data),
            work => (work, Data::Current),
        };
        let image = self.image(app, deploy, work, &env, journal).await?;
        let mut new = Vec::new();
        let folders = match data {
            Data::Current => self.folders(app.id).await?,
            Data::Backup(backup) => {
                self.set_step(app, Step::Restoring);
                self.restore_into_new(app, deploy, &image, &backup, journal)
                    .await?
            }
            Data::Before(at) => self.take_retired(app, deploy, at).await?,
            Data::Folders(paths) => {
                let (folders, empty) = self.change_folders(app, deploy, paths).await?;
                new = empty;
                folders
            }
        };
        self.set_step(app, Step::Starting);
        let port = match (app.port, &app.repo) {
            (Some(port), _) => Some(port),
            (None, None) => self.engine.exposed_port(&image).await?,
            // An app built from code listens where PORT says.
            (None, Some(_)) => match chosen_port(&env) {
                Some(port) => Some(port),
                None => {
                    let exposed = self.engine.exposed_port(&image).await?;
                    exposed.or(Some(DEFAULT_PORT))
                }
            },
        };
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
        self.refuse_without_data(app, &folders).await?;
        self.make_room(app, &folders, journal).await?;
        self.copy_files(app, deploy, &image, &new, journal).await?;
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
                command: app
                    .own_command()
                    .or_else(|| data::command(app.kind, app.memory_mb)),
                folders: &folders,
            })
            .await?;
        self.set_step(app, Step::Checking);
        let checked = self.check(app, deploy, &id, port, journal).await;
        if checked.is_err() {
            // The reason is usually in what it printed before it ended.
            for line in self.engine.last_logs(&id).await.unwrap_or_default() {
                let at = parse_time(&line.at).map_or_else(now, |at| at / 1_000_000_000);
                journal.write_at(at, &format!("> {}", without_colors(&line.text)));
            }
        }
        checked.map(|()| folders)
    }

    /// Two versions that write to the same files would damage them, so the old
    /// one stops first. `finish` brings it back if the new one does not work.
    async fn make_room(&self, app: &App, folders: &[Folder], journal: &Journal) -> Result<()> {
        if folders.is_empty() {
            return Ok(());
        }
        // One that keeps crashing is not running right now, and Docker would
        // start it again at any moment.
        let mut containers = self.engine.containers().await?;
        containers.retain(|container| container.app_id == app.id);
        if !containers.is_empty() {
            journal.write("Stopping the current version, because it uses the same data");
        }
        for container in &containers {
            self.end(container).await?;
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
        if let Some(problem) = self.engine.pull(image).await? {
            journal.write(&format!(
                "Using the image that is already on this server, because the download failed: \
                 {problem}"
            ));
        }
        Ok(())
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
            connected: app.installation_id.is_some(),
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

    /// `outcome` is `None` when the deploy was canceled. This has to work in
    /// the end, or the app would look like it is deploying forever.
    async fn finish(&self, app: &App, deploy: &Deploy, outcome: Option<Result<Vec<Folder>>>) {
        let (status, error) = match &outcome {
            Some(Ok(_)) => ("succeeded", None),
            Some(Err(err)) => ("failed", Some(err.to_string())),
            None => ("canceled", Some("The deploy was canceled.".to_owned())),
        };
        // Before the status says that it ended, or what was running before would
        // look like it crashed.
        while status != "succeeded"
            && let Err(err) = self.go_back(app, deploy).await
        {
            eprintln!("error: could not undo deploy {}: {err}", deploy.id);
            if !err.is_temporary() {
                break;
            }
            sleep(RETRY).await;
        }
        let folders = outcome.and_then(Result::ok).unwrap_or_default();
        while let Err(err) = self
            .record(app, deploy, status, error.as_deref(), &folders)
            .await
        {
            eprintln!("error: could not record deploy {}: {err}", deploy.id);
            sleep(RETRY).await;
        }
    }

    async fn record(
        &self,
        app: &App,
        deploy: &Deploy,
        status: &str,
        error: Option<&str>,
        folders: &[Folder],
    ) -> Result<()> {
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
            // The folders that it uses are now the ones of the app.
            let names: Vec<_> = folders.iter().map(|folder| &folder.name).collect();
            let names =
                serde_json::to_string(&names).map_err(|err| Error::Internal(err.to_string()))?;
            sqlx::query(
                "UPDATE volumes SET retired_at = ? WHERE app_id = ? AND deploy_id IS NULL
                 AND retired_at IS NULL AND name NOT IN (SELECT value FROM json_each(?))",
            )
            .bind(now())
            .bind(app.id)
            .bind(names)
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
        Ok(())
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
        while self.has_visitors(app).await
            && let Err(err) = self.proxy.sync().await
        {
            eprintln!("error: visitors still go to the old {}: {err}", app.name);
            sleep(RETRY).await;
        }
        let result = async {
            if self.has_visitors(app).await {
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

    /// Whether anyone can reach the app through the proxy.
    async fn has_visitors(&self, app: &App) -> bool {
        !matches!(self.domains(app).await, Ok(domains) if domains.is_empty())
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

        let (deploys, kept) = self.deploys_with_images(app, KEPT_IMAGES).await?;
        self.remove_images(&deploys, &kept).await?;
        self.remove_unknown_images(app).await
    }

    /// The deploys whose image is here, and the images of the last `keep`
    /// versions among them.
    async fn deploys_with_images(
        &self,
        app: &App,
        keep: usize,
    ) -> Result<(Vec<Deploy>, HashSet<String>)> {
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
                "succeeded" => kept.len() < keep,
                _ => false,
            };
            if wanted {
                kept.extend(deploy.image_id.clone());
            }
        }
        Ok((deploys, kept))
    }

    /// The images that `forget_spare_images` would remove.
    pub async fn spare_images(&self) -> Result<HashSet<String>> {
        let (mut spare, mut needed) = (HashSet::new(), HashSet::new());
        for app in self.list().await? {
            let (deploys, kept) = self.deploys_with_images(&app, SPARED_IMAGES).await?;
            for deploy in deploys {
                let Some(id) = deploy.image_id else { continue };
                if deploy.own_image && !kept.contains(&id) {
                    spare.insert((app.id, id));
                } else {
                    needed.insert(id);
                }
            }
        }
        // One that another app also ran stays, whoever has it.
        let apps = |id: &str| spare.iter().filter(|(_, other)| other == id).count();
        let is_spare = |id: &&String| !needed.contains(*id) && apps(id) == 1;
        Ok(spare
            .iter()
            .map(|(_, id)| id)
            .filter(is_spare)
            .cloned()
            .collect())
    }

    /// Removes the versions that nobody needs soon, when the disk is full. The
    /// one that runs and the one before it stay.
    pub async fn forget_spare_images(&self, app: &App) -> Result<()> {
        // A deploy could be about to use one of them.
        let _guard = self.lock(app).await?;
        let (deploys, kept) = self.deploys_with_images(app, SPARED_IMAGES).await?;
        self.remove_images(&deploys, &kept).await
    }

    /// Removes images of deploys that were canceled while Docker stored them.
    pub(super) async fn remove_unknown_images(&self, app: &App) -> Result<()> {
        for name in self.engine.built_images(&app.name).await? {
            let Some(id) = name
                .rsplit(':')
                .next()
                .and_then(|id| id.parse::<i64>().ok())
            else {
                continue;
            };
            let known: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM deploys
                 WHERE id = ? AND (status = 'active' OR image_id IS NOT NULL))",
            )
            .bind(id)
            .fetch_one(&self.db)
            .await?;
            if !known {
                self.engine.remove_image(&name).await?;
            }
        }
        Ok(())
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
            if shared {
                continue;
            }
            for same in deploys {
                // The name may belong to a newer image by now.
                if same.image_id.as_ref() == Some(id)
                    && self.engine.image_id(&same.image).await?.as_ref() == Some(id)
                {
                    self.engine.remove_image(&same.image).await?;
                }
            }
            if self.engine.remove_image(id).await? {
                sqlx::query("UPDATE deploys SET image_id = NULL, own_image = 0 WHERE image_id = ?")
                    .bind(id)
                    .execute(&self.db)
                    .await?;
            }
        }
        Ok(())
    }
}

/// The port that the variables of an app choose.
fn chosen_port(env: &[Variable]) -> Option<i64> {
    let port = env.iter().find(|variable| variable.key == "PORT")?;
    let port = port.value.trim().parse().ok()?;
    (1..=65_535).contains(&port).then_some(port)
}
