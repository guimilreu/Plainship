//! Runs commands inside the containers of apps, on a schedule.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tokio::time::{MissedTickBehavior, interval, sleep, timeout};
use tokio_util::sync::CancellationToken;

use crate::{
    apps::{App, Step},
    cron::Cron,
    db::now,
    error::{Error, Result},
    programs::{End, Limits, Programs, Ran, session},
};

const LOOK: Duration = Duration::from_secs(5);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(10);
const RECORD_AGAIN: Duration = Duration::from_secs(5);
const MAX_TASKS: i64 = 20;
/// At the same time, in the whole panel. The others wait for their turn.
const MAX_ACTIVE: usize = 8;
const MAX_NAME: usize = 60;
const MAX_COMMAND: usize = 4_000;
const MAX_MINUTES: i64 = 24 * 60;
const MAX_OUTPUT: usize = 16 * 1024;
const KEPT_RUNS: i64 = 30;
const STOPPED: &str = "Plainship stopped during this run.";

#[derive(Debug, Clone, Deserialize)]
pub struct Plan {
    pub name: String,
    pub command: String,
    /// In UTC.
    pub cron: String,
    #[serde(default = "an_hour")]
    pub minutes: i64,
    #[serde(default)]
    pub paused: bool,
}

fn an_hour() -> i64 {
    60
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Task {
    pub id: i64,
    #[serde(skip)]
    pub app_id: i64,
    pub name: String,
    pub command: String,
    pub cron: String,
    pub minutes: i64,
    pub paused: bool,
    pub next_at: i64,
    pub created_at: i64,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct Run {
    pub id: i64,
    #[serde(skip)]
    pub task_id: i64,
    pub scheduled: bool,
    pub status: String,
    pub times: i64,
    #[serde(skip)]
    pub container: String,
    #[serde(skip)]
    pub session: String,
    pub exit_code: Option<i64>,
    pub output: String,
    pub truncated: bool,
    pub error: Option<String>,
    pub started_at: i64,
    pub finished_at: Option<i64>,
}

#[derive(Serialize)]
pub struct Listed {
    #[serde(flatten)]
    pub task: Task,
    /// The last one, without its output.
    pub last: Option<Run>,
}

/// How a task ended the last time that it ran.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct LastResult {
    pub app_id: i64,
    pub id: i64,
    pub name: String,
    /// Why it failed, or nothing when it worked.
    pub error: Option<String>,
}

impl LastResult {
    pub fn problem(&self) -> Option<String> {
        let error = self.error.as_ref()?;
        Some(format!("The task “{}” failed. {error}", self.name))
    }
}

#[derive(Clone)]
pub struct Tasks(Arc<Inner>);

struct Inner {
    db: SqlitePool,
    programs: Programs,
    /// The runs that this panel takes care of, by task.
    active: Mutex<HashMap<i64, CancellationToken>>,
    closing: CancellationToken,
}

impl Tasks {
    pub fn new(db: SqlitePool, programs: Programs) -> Self {
        Self(Arc::new(Inner {
            db,
            programs,
            active: Mutex::default(),
            closing: CancellationToken::new(),
        }))
    }

    pub async fn list(&self, app: &App) -> Result<Vec<Listed>> {
        let tasks: Vec<Task> = sqlx::query_as("SELECT * FROM tasks WHERE app_id = ? ORDER BY name")
            .bind(app.id)
            .fetch_all(&self.0.db)
            .await?;
        let last: Vec<Run> = sqlx::query_as(
            "SELECT * FROM task_runs WHERE id IN
             (SELECT max(task_runs.id) FROM task_runs JOIN tasks ON tasks.id = task_id
              WHERE app_id = ? GROUP BY task_id)",
        )
        .bind(app.id)
        .fetch_all(&self.0.db)
        .await?;
        let mut last: HashMap<_, _> = last
            .into_iter()
            .map(|run| {
                let output = String::new();
                (run.task_id, Run { output, ..run })
            })
            .collect();
        let listed = tasks.into_iter().map(|task| Listed {
            last: last.remove(&task.id),
            task,
        });
        Ok(listed.collect())
    }

    pub async fn get(&self, app: &App, id: i64) -> Result<Task> {
        sqlx::query_as("SELECT * FROM tasks WHERE id = ? AND app_id = ?")
            .bind(id)
            .bind(app.id)
            .fetch_optional(&self.0.db)
            .await?
            .ok_or_else(|| Error::NotFound(format!("{} has no such task.", app.name)))
    }

    pub async fn create(&self, app: &App, plan: Plan) -> Result<Task> {
        let (plan, cron) = plan.validate()?;
        let created = sqlx::query_as(
            "INSERT INTO tasks (app_id, name, command, cron, minutes, paused, next_at, created_at)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8
             WHERE (SELECT count(*) FROM tasks WHERE app_id = ?1) < ?9 RETURNING *",
        )
        .bind(app.id)
        .bind(&plan.name)
        .bind(&plan.command)
        .bind(&plan.cron)
        .bind(plan.minutes)
        .bind(plan.paused)
        .bind(upcoming(&cron, now())?)
        .bind(now())
        .bind(MAX_TASKS)
        .fetch_optional(&self.0.db)
        .await
        .map_err(|err| same_name(err, &plan.name))?;
        created.ok_or_else(|| Error::Conflict(format!("An app can have up to {MAX_TASKS} tasks.")))
    }

    pub async fn change(&self, app: &App, id: i64, plan: Plan) -> Result<()> {
        let (plan, cron) = plan.validate()?;
        let task = self.get(app, id).await?;
        // One that is due right now stays so.
        let next_at = if task.cron == plan.cron && !task.paused {
            task.next_at
        } else {
            upcoming(&cron, now())?
        };
        sqlx::query(
            "UPDATE tasks SET name = ?, command = ?, cron = ?, minutes = ?, paused = ?,
             next_at = ? WHERE id = ?",
        )
        .bind(&plan.name)
        .bind(&plan.command)
        .bind(&plan.cron)
        .bind(plan.minutes)
        .bind(plan.paused)
        .bind(next_at)
        .bind(task.id)
        .execute(&self.0.db)
        .await
        .map_err(|err| same_name(err, &plan.name))?;
        Ok(())
    }

    pub async fn delete(&self, app: &App, id: i64) -> Result<()> {
        let task = self.get(app, id).await?;
        sqlx::query("DELETE FROM tasks WHERE id = ?")
            .bind(task.id)
            .execute(&self.0.db)
            .await?;
        if let Some(active) = self.0.active.lock().unwrap().get(&task.id) {
            active.cancel();
        }
        self.0.programs.apps.changed.notify_one();
        Ok(())
    }

    pub async fn runs(&self, app: &App, id: i64) -> Result<Vec<Run>> {
        let task = self.get(app, id).await?;
        let runs = sqlx::query_as("SELECT * FROM task_runs WHERE task_id = ? ORDER BY id DESC");
        Ok(runs.bind(task.id).fetch_all(&self.0.db).await?)
    }

    pub async fn run_now(&self, app: &App, id: i64) -> Result<()> {
        let task = self.get(app, id).await?;
        let container = self.0.programs.container(app).await?;
        if self.0.active.lock().unwrap().len() >= MAX_ACTIVE {
            return Err(Error::Conflict(
                "Too many tasks are running. Try again when one of them ends.".into(),
            ));
        }
        if self.begin(app, &task, container, None).await? {
            Ok(())
        } else {
            Err(Error::Conflict(format!(
                "{} is already running.",
                task.name
            )))
        }
    }

    pub async fn cancel(&self, app: &App, id: i64) -> Result<()> {
        let task = self.get(app, id).await?;
        match self.0.active.lock().unwrap().get(&task.id) {
            Some(active) => {
                active.cancel();
                Ok(())
            }
            None => Err(Error::Conflict(format!("{} is not running.", task.name))),
        }
    }

    /// How every task that ever ran ended.
    pub async fn results(&self) -> Result<Vec<LastResult>> {
        Ok(sqlx::query_as(
            "SELECT tasks.app_id, tasks.id, tasks.name, task_runs.error FROM tasks
             JOIN task_runs ON task_runs.id =
                 (SELECT max(id) FROM task_runs
                  WHERE task_id = tasks.id AND status IN ('succeeded', 'failed'))
             ORDER BY tasks.name",
        )
        .fetch_all(&self.0.db)
        .await?)
    }

    /// Runs what is due, for as long as the panel runs.
    pub async fn watch(self) {
        self.0.programs.sweep().await;
        let mut look = interval(LOOK);
        look.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            look.tick().await;
            if self.0.closing.is_cancelled() {
                return;
            }
            if let Err(err) = self.start_due(now()).await {
                eprintln!("error: could not start the tasks that are due: {err}");
            }
        }
    }

    async fn start_due(&self, now: i64) -> Result<()> {
        self.end_abandoned().await?;
        let tasks: Vec<Task> = sqlx::query_as("SELECT * FROM tasks WHERE NOT paused")
            .fetch_all(&self.0.db)
            .await?;
        let mut apps: Option<HashMap<i64, App>> = None;
        for task in tasks {
            let next = upcoming(&Cron::parse(&task.cron)?, now)?;
            if task.next_at > now {
                // The clock was ahead for a while.
                if task.next_at > next {
                    self.move_on(&task, next).await?;
                }
                continue;
            }
            let apps = match &mut apps {
                Some(apps) => apps,
                None => {
                    let list = self.0.programs.apps.list().await?;
                    apps.insert(list.into_iter().map(|app| (app.id, app)).collect())
                }
            };
            let Some(app) = apps.get(&task.app_id) else {
                continue;
            };
            if let Err(err) = self.start(app, &task, next, now).await {
                eprintln!("error: could not run {} of {}: {err}", task.name, app.name);
            }
        }
        Ok(())
    }

    /// Runs a task that is due, or says why not. Without either, it is still
    /// due the next time.
    async fn start(&self, app: &App, task: &Task, next: i64, now: i64) -> Result<()> {
        let name = &app.name;
        let is_active = self.0.active.lock().unwrap().contains_key(&task.id);
        if is_active {
            let reason = "The run before it had not finished.";
            return self.skip(task, reason, next, now).await;
        }
        if app.stopped {
            let reason = format!("{name} was stopped.");
            return self.skip(task, &reason, next, now).await;
        }
        let programs = &self.0.programs;
        // The container is about to be replaced by another one.
        let step = programs.apps.step(app.id);
        if matches!(
            step,
            Some(Step::Starting | Step::Checking | Step::Restoring)
        ) {
            return Ok(());
        }
        match programs.apps.container(app.id).await? {
            Some(container) if container.paused => Ok(()),
            Some(container) if container.running => {
                if self.0.active.lock().unwrap().len() < MAX_ACTIVE {
                    self.begin(app, task, container.id, Some(next)).await?;
                }
                Ok(())
            }
            _ => {
                let reason = format!("{name} was not running.");
                self.skip(task, &reason, next, now).await
            }
        }
    }

    async fn move_on(&self, task: &Task, next: i64) -> Result<()> {
        sqlx::query("UPDATE tasks SET next_at = ? WHERE id = ? AND next_at = ?")
            .bind(next)
            .bind(task.id)
            .bind(task.next_at)
            .execute(&self.0.db)
            .await?;
        Ok(())
    }

    /// Writes down that its time came and it did not run. An app that is
    /// stopped for a week must not push out the runs that say something.
    async fn skip(&self, task: &Task, reason: &str, next: i64, now: i64) -> Result<()> {
        let mut tx = self.0.db.begin().await?;
        sqlx::query("UPDATE tasks SET next_at = ? WHERE id = ?")
            .bind(next)
            .bind(task.id)
            .execute(&mut *tx)
            .await?;
        let again = sqlx::query(
            "UPDATE task_runs SET times = times + 1, finished_at = ?1
             WHERE id = (SELECT max(id) FROM task_runs WHERE task_id = ?2)
             AND status = 'skipped' AND error = ?3",
        )
        .bind(now)
        .bind(task.id)
        .bind(reason)
        .execute(&mut *tx)
        .await?;
        if again.rows_affected() == 0 {
            sqlx::query(
                "INSERT INTO task_runs
                 (task_id, scheduled, status, container, session, error, started_at, finished_at)
                 VALUES (?1, 1, 'skipped', '', '', ?2, ?3, ?3)",
            )
            .bind(task.id)
            .bind(reason)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        self.forget_old(task.id).await
    }

    /// Starts a run, unless there is one. `next` is for one that was due.
    async fn begin(
        &self,
        app: &App,
        task: &Task,
        container: String,
        next: Option<i64>,
    ) -> Result<bool> {
        let session = session()?;
        let mut tx = self.0.db.begin().await?;
        if let Some(next) = next {
            let moved = sqlx::query("UPDATE tasks SET next_at = ? WHERE id = ? AND next_at = ?")
                .bind(next)
                .bind(task.id)
                .bind(task.next_at)
                .execute(&mut *tx)
                .await?;
            if moved.rows_affected() == 0 {
                return Ok(false);
            }
        }
        let id: Option<i64> = sqlx::query_scalar(
            "INSERT INTO task_runs (task_id, scheduled, status, container, session, started_at)
             VALUES (?, ?, 'active', ?, ?, ?) ON CONFLICT DO NOTHING RETURNING id",
        )
        .bind(task.id)
        .bind(next.is_some())
        .bind(&container)
        .bind(&session)
        .bind(now())
        .fetch_optional(&mut *tx)
        .await?;
        let Some(id) = id else {
            return Ok(false);
        };
        let cancel = self.0.closing.child_token();
        self.0
            .active
            .lock()
            .unwrap()
            .insert(task.id, cancel.clone());
        if let Err(err) = tx.commit().await {
            self.0.active.lock().unwrap().remove(&task.id);
            return Err(err.into());
        }
        let (tasks, app, task) = (self.clone(), app.name.clone(), task.clone());
        tokio::spawn(async move {
            let limits = Limits {
                time: Duration::from_secs(task.minutes as u64 * 60),
                output: MAX_OUTPUT,
            };
            let programs = &tasks.0.programs;
            let ran = programs
                .run(&container, &session, &task.command, &limits, &cancel)
                .await;
            let is_closing = tasks.0.closing.is_cancelled();
            let outcome = Outcome::new(ran, &app, task.minutes, is_closing);
            tasks.record(id, &outcome).await;
            tasks.0.active.lock().unwrap().remove(&task.id);
            tasks.0.programs.apps.changed.notify_one();
            if let Err(err) = tasks.forget_old(task.id).await {
                eprintln!("error: could not remove old runs of a task: {err}");
            }
        });
        Ok(true)
    }

    /// While this is not written down, the task cannot run again.
    async fn record(&self, run: i64, outcome: &Outcome) {
        let finished_at = now();
        while let Err(err) = sqlx::query(
            "UPDATE task_runs SET status = ?, exit_code = ?, output = ?, truncated = ?, error = ?,
             finished_at = ? WHERE id = ?",
        )
        .bind(outcome.status)
        .bind(outcome.exit_code)
        .bind(&outcome.output)
        .bind(outcome.truncated)
        .bind(&outcome.error)
        .bind(finished_at)
        .bind(run)
        .execute(&self.0.db)
        .await
        {
            eprintln!("error: could not record the run of a task: {err}");
            sleep(RECORD_AGAIN).await;
        }
    }

    /// Runs of a panel that died. Their programs may still be there, and only
    /// once they are gone can the task run again.
    async fn end_abandoned(&self) -> Result<()> {
        let runs: Vec<Run> = sqlx::query_as("SELECT * FROM task_runs WHERE status = 'active'")
            .fetch_all(&self.0.db)
            .await?;
        for run in runs {
            let mut active = self.0.active.lock().unwrap();
            if active.contains_key(&run.task_id) {
                continue;
            }
            active.insert(run.task_id, CancellationToken::new());
            drop(active);
            let tasks = self.clone();
            tokio::spawn(async move {
                if tasks.0.programs.end(&run.container, &run.session).await {
                    let outcome = Outcome::failed(STOPPED.into());
                    tasks.record(run.id, &outcome).await;
                }
                tasks.0.active.lock().unwrap().remove(&run.task_id);
                tasks.0.programs.apps.changed.notify_one();
            });
        }
        Ok(())
    }

    /// The last one that ran stays in any case, because it says how the task is.
    async fn forget_old(&self, task_id: i64) -> Result<()> {
        sqlx::query(
            "DELETE FROM task_runs WHERE task_id = ?1 AND status != 'active'
             AND id NOT IN (SELECT id FROM task_runs WHERE task_id = ?1 ORDER BY id DESC LIMIT ?2)
             AND id != (SELECT coalesce(max(id), 0) FROM task_runs
                        WHERE task_id = ?1 AND status IN ('succeeded', 'failed'))",
        )
        .bind(task_id)
        .bind(KEPT_RUNS)
        .execute(&self.0.db)
        .await?;
        Ok(())
    }

    /// Ends every run, before the panel stops.
    pub async fn close(&self) {
        self.0.closing.cancel();
        let ended = async {
            while !self.0.active.lock().unwrap().is_empty() {
                sleep(Duration::from_millis(100)).await;
            }
        };
        let _ = timeout(CLOSE_TIMEOUT, ended).await;
    }
}

struct Outcome {
    status: &'static str,
    exit_code: Option<i64>,
    output: String,
    truncated: bool,
    error: Option<String>,
}

impl Outcome {
    fn failed(error: String) -> Self {
        Self {
            status: "failed",
            exit_code: None,
            output: String::new(),
            truncated: false,
            error: Some(error),
        }
    }

    fn new(ran: Result<Ran>, app: &str, minutes: i64, is_closing: bool) -> Self {
        let ran = match ran {
            Ok(ran) => ran,
            Err(err) => return Self::failed(err.to_string()),
        };
        let (status, error) = match (ran.end, ran.exit_code) {
            (End::Finished, Some(0)) => ("succeeded", None),
            (End::Finished, code) => {
                let last = ran.output.lines().map(str::trim).rfind(|l| !l.is_empty());
                let last: String = last.unwrap_or_default().chars().take(200).collect();
                let error = format!("It ended with code {}. {last}", code.unwrap_or(-1));
                ("failed", Some(error.trim_end().to_owned()))
            }
            (End::TimedOut, _) => {
                let plural = if minutes == 1 { "" } else { "s" };
                let error = format!("It took more than {minutes} minute{plural}, so it was ended.");
                ("failed", Some(error))
            }
            (End::AppStopped, _) => {
                let error = format!("{app} stopped or was updated during this run.");
                ("failed", Some(error))
            }
            (End::Canceled, _) if is_closing => ("failed", Some(STOPPED.into())),
            (End::Canceled, _) => ("canceled", None),
        };
        Self {
            status,
            exit_code: ran.exit_code,
            output: ran.output,
            truncated: ran.truncated,
            error,
        }
    }
}

impl Plan {
    fn validate(mut self) -> Result<(Self, Cron)> {
        self.name = self.name.trim().to_owned();
        self.command = self.command.trim().to_owned();
        if self.name.is_empty()
            || self.name.chars().count() > MAX_NAME
            || self.name.contains(char::is_control)
        {
            return Err(Error::Invalid(format!(
                "Give the task a name with up to {MAX_NAME} letters."
            )));
        }
        validate_command(&self.command)?;
        if !(1..=MAX_MINUTES).contains(&self.minutes) {
            return Err(Error::Invalid(format!(
                "A run can take from 1 to {MAX_MINUTES} minutes."
            )));
        }
        let cron = Cron::parse(&self.cron)?;
        self.cron = self
            .cron
            .split_ascii_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        Ok((self, cron))
    }
}

pub fn validate_command(command: &str) -> Result<()> {
    if command.trim().is_empty() || command.contains('\0') {
        return Err(Error::Invalid("Write the command to run.".into()));
    }
    if command.len() > MAX_COMMAND {
        return Err(Error::Invalid(format!(
            "A command can have up to {MAX_COMMAND} characters. Put a longer one in a file of \
             the app."
        )));
    }
    Ok(())
}

fn upcoming(cron: &Cron, now: i64) -> Result<i64> {
    cron.next(now)
        .ok_or_else(|| Error::Invalid("That schedule never comes.".into()))
}

fn same_name(err: sqlx::Error, name: &str) -> Error {
    match err.as_database_error() {
        Some(database) if database.is_unique_violation() => {
            Error::Conflict(format!("There is a task called {name} already."))
        }
        _ => err.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        apps::Apps, db::test_pool, docker::Engine, github::GitHub, journal::Journals, proxy::Proxy,
        secrets::Secrets, settings::Sealed,
    };

    const NOON: i64 = 1_798_113_600;

    async fn tasks() -> (Tasks, App) {
        let db = test_pool().await;
        let engine = Engine::unreachable();
        let proxy = Proxy::new(db.clone(), engine.clone(), (80, 443), "/nowhere".into());
        let github = GitHub::new(Sealed::new(db.clone(), Secrets::test())).unwrap();
        let journals = Journals::open(std::env::temp_dir()).unwrap();
        let secrets = Secrets::test();
        let apps = Apps::new(db.clone(), engine.clone(), secrets, proxy, github, journals).unwrap();
        sqlx::query(
            "INSERT INTO apps (name, image, memory_mb, stopped, created_at)
             VALUES ('shop', 'shop:latest', 512, 1, 0)",
        )
        .execute(&db)
        .await
        .unwrap();
        let app = apps.get("shop").await.unwrap();
        (Tasks::new(db, Programs::new(engine, apps)), app)
    }

    fn plan(name: &str, cron: &str) -> Plan {
        Plan {
            name: name.into(),
            command: "true".into(),
            cron: cron.into(),
            minutes: 60,
            paused: false,
        }
    }

    async fn due_at(tasks: &Tasks, id: i64, at: i64) {
        sqlx::query("UPDATE tasks SET next_at = ? WHERE id = ?")
            .bind(at)
            .bind(id)
            .execute(&tasks.0.db)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_stopped_app_is_one_line_of_history() {
        let (tasks, app) = tasks().await;
        let task = tasks
            .create(&app, plan("clean", " 0  * * * * "))
            .await
            .unwrap();
        assert_eq!(task.cron, "0 * * * *");
        due_at(&tasks, task.id, NOON).await;
        tasks.start_due(NOON - 1).await.unwrap();
        assert!(tasks.runs(&app, task.id).await.unwrap().is_empty());
        for at in [NOON + 2, NOON + 7, NOON + 3600, NOON + 5 * 3600] {
            tasks.start_due(at).await.unwrap();
        }
        let runs = tasks.runs(&app, task.id).await.unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!((runs[0].status.as_str(), runs[0].times), ("skipped", 3));
        assert_eq!(runs[0].error.as_deref(), Some("shop was stopped."));
        assert_eq!(runs[0].started_at, NOON + 2);
        assert_eq!(runs[0].finished_at, Some(NOON + 5 * 3600));
        let next = tasks.get(&app, task.id).await.unwrap().next_at;
        assert_eq!(next, NOON + 6 * 3600);
        // It never ran, so nothing is wrong with it.
        assert!(tasks.results().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_clock_that_was_ahead_does_not_stop_a_task() {
        let (tasks, app) = tasks().await;
        let task = tasks.create(&app, plan("clean", "0 * * * *")).await;
        let id = task.unwrap().id;
        due_at(&tasks, id, NOON + 400 * 86_400).await;
        tasks.start_due(NOON).await.unwrap();
        assert_eq!(tasks.get(&app, id).await.unwrap().next_at, NOON + 3600);
    }

    #[tokio::test]
    async fn one_time_that_came_is_one_run() {
        let (tasks, app) = tasks().await;
        let task = tasks.create(&app, plan("clean", "0 * * * *")).await;
        let id = task.unwrap().id;
        due_at(&tasks, id, NOON).await;
        let task = tasks.get(&app, id).await.unwrap();
        // The same task, as two looks at the database saw it.
        let next = Some(NOON + 3600);
        let begin = |next| tasks.begin(&app, &task, "none".into(), next);
        assert!(begin(next).await.unwrap());
        assert!(!begin(next).await.unwrap());
        while !tasks.0.active.lock().unwrap().is_empty() {
            sleep(Duration::from_millis(10)).await;
        }
        assert!(!begin(next).await.unwrap());
        assert_eq!(tasks.runs(&app, id).await.unwrap().len(), 1);
        assert_eq!(tasks.get(&app, id).await.unwrap().next_at, NOON + 3600);
        assert!(tasks.results().await.unwrap()[0].error.is_some());
    }

    #[tokio::test]
    async fn a_plan_has_limits() {
        let (tasks, app) = tasks().await;
        let wrong = |change: fn(&mut Plan)| {
            let mut plan = plan("clean", "0 * * * *");
            change(&mut plan);
            plan
        };
        for wrong in [
            wrong(|plan| plan.name = " ".into()),
            wrong(|plan| plan.name = "a\nb".into()),
            wrong(|plan| plan.name = "a".repeat(61)),
            wrong(|plan| plan.command = "\n".into()),
            wrong(|plan| plan.command = "a".repeat(4001)),
            wrong(|plan| plan.command = "a\0b".into()),
            wrong(|plan| plan.minutes = 0),
            wrong(|plan| plan.minutes = 1441),
            wrong(|plan| plan.cron = "never".into()),
        ] {
            assert!(tasks.create(&app, wrong).await.is_err());
        }
        for number in 0..MAX_TASKS {
            let plan = plan(&number.to_string(), "0 * * * *");
            tasks.create(&app, plan).await.unwrap();
        }
        assert!(tasks.create(&app, plan("more", "0 * * * *")).await.is_err());
        let first = tasks.list(&app).await.unwrap()[0].task.id;
        let taken = tasks.change(&app, first, plan("5", "0 * * * *")).await;
        assert!(matches!(taken, Err(Error::Conflict(_))));
    }

    #[test]
    fn a_failure_says_what_happened() {
        let ran = |end, exit_code, output: &str| {
            Ok(Ran {
                exit_code,
                output: output.into(),
                truncated: false,
                end,
            })
        };
        let error = |ran, is_closing| {
            let outcome = Outcome::new(ran, "shop", 1, is_closing);
            (outcome.status, outcome.error.unwrap_or_default())
        };
        assert_eq!(
            error(ran(End::Finished, Some(0), "x"), false),
            ("succeeded", String::new())
        );
        assert_eq!(
            error(ran(End::Finished, Some(2), "a\nno such table\n\n"), false),
            ("failed", "It ended with code 2. no such table".into())
        );
        assert_eq!(
            error(ran(End::TimedOut, None, ""), false).1,
            "It took more than 1 minute, so it was ended."
        );
        assert_eq!(error(ran(End::Canceled, None, ""), false).0, "canceled");
        assert_eq!(error(ran(End::Canceled, None, ""), true).0, "failed");
    }
}
