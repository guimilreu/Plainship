//! Watches Docker and keeps one description of everything, which the panel
//! shows as it changes.

use std::{collections::HashMap, time::Duration};

use futures_util::{FutureExt, StreamExt};
use serde::Serialize;
use tokio::{
    sync::watch,
    time::{interval, sleep},
};

use crate::{
    alerts::Alerts,
    apps::{App, Apps, Deploy, Step, crash_reason, data::Kind},
    db::now,
    docker::{Container, Engine},
    error::Result,
    history::History,
    metrics::{Metrics, SERVER, Usage},
};

/// An app that crashes in a loop is "running" for a moment between crashes.
/// It counts as recovered only after staying up for this long.
const RECOVERY_SECONDS: i64 = 10;
const REFRESH: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Serialize, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(rename_all = "snake_case")]
pub enum State {
    Running,
    /// It works, but it is close to running out of memory or CPU.
    HighUsage,
    Deploying,
    DeployFailed,
    Crashed,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Crash {
    pub at: i64,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AppStatus {
    #[serde(skip)]
    pub id: i64,
    pub name: String,
    pub kind: Kind,
    pub image: String,
    /// `owner/name` on GitHub, when it is built from code.
    pub repo: Option<String>,
    pub branch: Option<String>,
    pub memory_mb: i64,
    pub state: State,
    /// Whether a version is up, even if a newer one failed to replace it.
    pub up: bool,
    /// Why it is in this state, when that needs an explanation.
    pub reason: Option<String>,
    /// Set while a deploy is in progress.
    pub step: Option<Step>,
    pub usage: Option<Usage>,
    pub last_crash: Option<Crash>,
    pub deploy: Option<Deploy>,
    pub domains: Vec<String>,
    /// Where it keeps data that outlives its containers.
    pub folders: Vec<String>,
    /// What is wrong with its last backup.
    pub backup_problem: Option<String>,
    pub created_at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Overview {
    /// Set when Docker does not answer. The apps are then the last known ones.
    pub docker_error: Option<String>,
    /// Set when domains are not being served.
    pub proxy_error: Option<String>,
    /// Set when the server is running out of something.
    pub server_problem: Option<String>,
    /// What the whole server uses.
    pub usage: Option<Usage>,
    pub apps: Vec<AppStatus>,
}

#[derive(Clone)]
pub struct Monitor {
    pub engine: Engine,
    pub apps: Apps,
    pub metrics: Metrics,
    pub history: History,
    pub alerts: Alerts,
}

impl Monitor {
    pub async fn watch(self, overview: watch::Sender<Overview>) {
        let mut recovered = false;
        let mut crashes = HashMap::new();
        loop {
            let result = self.follow(&overview, &mut crashes, &mut recovered).await;
            if let Err(err) = result {
                overview.send_if_modified(|current| {
                    let message = Some(err.to_string());
                    let changed = current.docker_error != message;
                    current.docker_error = message;
                    changed
                });
                self.tell(&overview).await;
            }
            sleep(Duration::from_secs(2)).await;
        }
    }

    async fn follow(
        &self,
        overview: &watch::Sender<Overview>,
        crashes: &mut HashMap<i64, Crash>,
        recovered: &mut bool,
    ) -> Result<()> {
        if !*recovered {
            self.apps.recover().await?;
            *recovered = true;
        }
        let mut events = Box::pin(self.engine.events());
        let mut refresh = interval(REFRESH);
        loop {
            let mut next = tokio::select! {
                event = events.next() => Some(event),
                () = self.apps.changed.notified() => events.next().now_or_never(),
                _ = refresh.tick() => events.next().now_or_never(),
            };
            // Everything that waits comes first. Otherwise an app that is back
            // up would seem fine until the event of its crash has its turn.
            while let Some(event) = next {
                // The stream ends when Docker restarts.
                let Some(event) = event.transpose()? else {
                    return Ok(());
                };
                if event.action.as_deref() == Some("die") {
                    let at = event.time.unwrap_or_else(now);
                    self.record_crash(event.actor.and_then(|a| a.id), at, crashes)
                        .await?;
                }
                next = events.next().now_or_never();
            }
            let current = self.describe(crashes).await?;
            if let Err(err) = self.history.record(&current.apps, now()).await {
                eprintln!("error: could not record the state of the apps: {err}");
            }
            overview.send_if_modified(|previous| {
                let changed = *previous != current;
                *previous = current;
                changed
            });
            self.tell(overview).await;
        }
    }

    async fn tell(&self, overview: &watch::Sender<Overview>) {
        let overview = overview.borrow().clone();
        if let Err(err) = self.alerts.update(&overview, &self.apps, now()).await {
            eprintln!("error: could not check for alerts: {err}");
        }
    }

    async fn record_crash(
        &self,
        container_id: Option<String>,
        at: i64,
        crashes: &mut HashMap<i64, Crash>,
    ) -> Result<()> {
        let Some(id) = container_id else {
            return Ok(());
        };
        let Some(container) = self.engine.container(&id).await? else {
            return Ok(());
        };
        if self.apps.is_ending(&id) {
            return Ok(());
        }
        // Containers also die when someone stops, replaces, or deletes the app.
        let current = self.apps.current_deploys().await?.remove(&container.app_id);
        if current.is_none_or(|deploy| deploy.id != container.deploy_id) {
            return Ok(());
        }
        let app = self
            .apps
            .list()
            .await?
            .into_iter()
            .find(|app| app.id == container.app_id);
        let Some(app) = app.filter(|app| !app.stopped) else {
            return Ok(());
        };
        let reason = crash_reason(container.exit_code, container.out_of_memory, app.memory_mb);
        crashes.insert(app.id, Crash { at, reason });
        Ok(())
    }

    async fn describe(&self, crashes: &HashMap<i64, Crash>) -> Result<Overview> {
        let apps = &self.apps;
        let containers = self.engine.containers().await?;
        let mut latest = apps.latest_deploys(i64::MAX).await?;
        let current = apps.current_deploys().await?;
        let mut domains = apps.all_domains().await?;
        let mut folders = apps.all_folders().await?;
        let mut backup_problems = apps.backup_problems().await?;
        let list = apps
            .list()
            .await?
            .into_iter()
            .map(|app| {
                let container = current
                    .get(&app.id)
                    .and_then(|deploy| containers.iter().find(|c| c.deploy_id == deploy.id));
                let deploy = latest.remove(&app.id);
                let crash = crashes.get(&app.id);
                let (mut state, mut reason) = state(&app, container, deploy.as_ref(), crash, now());
                if state == State::Running
                    && let Some(problem) = self.metrics.problem(app.id)
                {
                    (state, reason) = (State::HighUsage, Some(problem));
                }
                AppStatus {
                    id: app.id,
                    step: apps.step(app.id),
                    domains: domains.remove(&app.id).unwrap_or_default(),
                    folders: folders.remove(&app.id).unwrap_or_default(),
                    backup_problem: backup_problems.remove(&app.id),
                    name: app.name,
                    kind: app.kind,
                    image: app.image,
                    repo: app.repo,
                    branch: app.branch,
                    memory_mb: app.memory_mb,
                    state,
                    up: container.is_some_and(|container| container.running),
                    reason,
                    usage: self.metrics.latest(app.id),
                    last_crash: crash.cloned(),
                    deploy,
                    created_at: app.created_at,
                }
            })
            .collect();
        Ok(Overview {
            docker_error: None,
            proxy_error: apps.proxy.problem(),
            server_problem: self.metrics.problem(SERVER),
            usage: self.metrics.latest(SERVER),
            apps: list,
        })
    }

    /// The same description, for a moment in the past. It has the apps that
    /// still exist.
    pub async fn past(&self, at: i64) -> Result<Overview> {
        let mut events = self.history.at(at).await?;
        let mut deploys = self.apps.latest_deploys(at).await?;
        let mut domains = self.apps.all_domains().await?;
        let mut folders = self.apps.all_folders().await?;
        let mut apps = Vec::new();
        for app in self.apps.list().await? {
            let Some(event) = events.remove(&app.id) else {
                continue;
            };
            let deploy = deploys.remove(&app.id).map(|deploy| deploy.seen_at(at));
            apps.push(AppStatus {
                id: app.id,
                step: None,
                domains: domains.remove(&app.id).unwrap_or_default(),
                folders: folders.remove(&app.id).unwrap_or_default(),
                backup_problem: None,
                name: app.name,
                kind: app.kind,
                image: app.image,
                repo: app.repo,
                branch: app.branch,
                memory_mb: app.memory_mb,
                state: event.state,
                up: event.up,
                reason: event.reason,
                usage: self.metrics.at(app.id, at).await?,
                last_crash: None,
                deploy,
                created_at: app.created_at,
            });
        }
        Ok(Overview {
            usage: self.metrics.at(SERVER, at).await?,
            apps,
            ..Overview::default()
        })
    }
}

fn state(
    app: &App,
    container: Option<&Container>,
    deploy: Option<&Deploy>,
    crash: Option<&Crash>,
    now: i64,
) -> (State, Option<String>) {
    if deploy.is_some_and(|deploy| deploy.status == "active") {
        return (State::Deploying, None);
    }
    let failed = deploy.filter(|deploy| {
        // Canceling changes nothing, unless there was no version before.
        deploy.status == "failed" || (deploy.status == "canceled" && container.is_none())
    });
    if app.stopped {
        return (
            State::Stopped,
            failed.and_then(|deploy| deploy.error.clone()),
        );
    }
    match container {
        Some(container) if container.running => match crash {
            Some(crash) if now - crash.at < RECOVERY_SECONDS => {
                (State::Crashed, Some(crash.reason.clone()))
            }
            _ => match failed {
                Some(deploy) => (State::DeployFailed, deploy.error.clone()),
                None => (State::Running, None),
            },
        },
        Some(container) => (
            State::Crashed,
            Some(crash_reason(
                container.exit_code,
                container.out_of_memory,
                app.memory_mb,
            )),
        ),
        None => match failed {
            Some(deploy) => (State::DeployFailed, deploy.error.clone()),
            None => (
                State::Crashed,
                Some("Its container is gone. Deploy it again.".to_owned()),
            ),
        },
    }
}

#[cfg(test)]
pub fn status(id: i64, state: State, reason: Option<&str>) -> AppStatus {
    AppStatus {
        id,
        name: format!("app-{id}"),
        kind: Kind::App,
        image: "shop:latest".into(),
        repo: None,
        branch: None,
        memory_mb: 512,
        state,
        up: matches!(state, State::Running | State::HighUsage),
        reason: reason.map(Into::into),
        step: None,
        usage: None,
        last_crash: None,
        deploy: None,
        domains: Vec::new(),
        folders: Vec::new(),
        backup_problem: None,
        created_at: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_000;

    fn app(stopped: bool) -> App {
        App {
            id: 1,
            name: "shop".into(),
            kind: Kind::App,
            image: "shop:latest".into(),
            memory_mb: 512,
            cpu_millis: None,
            port: None,
            health_path: None,
            repo: None,
            branch: None,
            installation_id: None,
            root_dir: String::new(),
            dockerfile: None,
            auto_deploy: true,
            stopped,
            created_at: 0,
        }
    }

    fn container(running: bool) -> Container {
        Container {
            id: "c1".into(),
            app_id: 1,
            deploy_id: 1,
            running,
            paused: false,
            restarts: 0,
            exit_code: 1,
            out_of_memory: false,
        }
    }

    fn deploy(status: &str) -> Deploy {
        Deploy {
            id: 1,
            app_id: 1,
            kind: "deploy".into(),
            image: "shop:latest".into(),
            image_id: None,
            own_image: false,
            commit_sha: None,
            commit_message: None,
            status: status.into(),
            error: matches!(status, "failed" | "canceled").then(|| "It did not stay up.".into()),
            started_at: 0,
            finished_at: None,
            port: None,
        }
    }

    fn crash(at: i64) -> Crash {
        Crash {
            at,
            reason: "It exited with code 1.".into(),
        }
    }

    #[test]
    fn each_situation_has_one_state() {
        let (up, down) = (container(true), container(false));
        let (ok, active, failed) = (deploy("succeeded"), deploy("active"), deploy("failed"));
        let canceled = deploy("canceled");
        let (recent, old) = (crash(NOW - 2), crash(NOW - 60));
        for (expected, stopped, container, deploy, crash) in [
            (State::Running, false, Some(&up), &ok, None),
            (State::Running, false, Some(&up), &ok, Some(&old)),
            (State::Crashed, false, Some(&up), &ok, Some(&recent)),
            (State::Crashed, false, Some(&down), &ok, None),
            (State::Crashed, false, None, &ok, None),
            (State::Stopped, true, Some(&down), &ok, None),
            (State::Deploying, false, Some(&up), &active, None),
            (State::Deploying, true, Some(&down), &active, None),
            (State::DeployFailed, false, Some(&up), &failed, None),
            (State::DeployFailed, false, None, &failed, None),
            (State::Crashed, false, Some(&down), &failed, None),
            (State::Running, false, Some(&up), &canceled, None),
            (State::DeployFailed, false, None, &canceled, None),
        ] {
            let (actual, reason) = state(&app(stopped), container, Some(deploy), crash, NOW);
            assert_eq!(actual, expected);
            let needs_reason = matches!(actual, State::Crashed | State::DeployFailed);
            assert_eq!(reason.is_some(), needs_reason, "{actual:?}");
        }
    }
}
