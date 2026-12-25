//! Tells the administrator about problems, by email and webhook.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use lettre::{
    AsyncSmtpTransport, AsyncTransport, Message as Email, Tokio1Executor,
    message::{Mailbox, header::ContentType},
    transport::smtp::{
        authentication::Credentials,
        client::{Tls, TlsParameters},
    },
};
use reqwest::{Client, Url, redirect::Policy};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use tokio::time::sleep;

use crate::{
    address::is_private,
    apps::Apps,
    error::{Error, Result},
    metrics::{SERVER, Thresholds},
    monitor::{Overview, State},
    settings::Sealed,
};

const SETTINGS: &str = "alerts";
/// How long a problem has to be gone before it is over. An app that crashes
/// again and again is one problem, and not a new one each time.
const QUIET: i64 = 5 * 60;
/// Docker and the proxy can be away for a moment while something restarts.
const PATIENCE: i64 = 60;
const TIMEOUT: Duration = Duration::from_secs(15);
const RETRIES: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_secs(30),
    Duration::from_secs(5 * 60),
];

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
pub struct Settings {
    pub email: Option<Mail>,
    /// Slack and Discord addresses get the format that they expect.
    pub webhook: Option<String>,
    pub rules: Rules,
    pub thresholds: Thresholds,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Mail {
    pub to: String,
    pub from: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    /// Never sent to the browser. `None` from there means "the saved one".
    pub password: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Rules {
    pub crashes: bool,
    pub deploys: bool,
    pub usage: bool,
    #[serde(default = "yes")]
    pub backups: bool,
    #[serde(default = "yes")]
    pub tasks: bool,
}

/// For settings from before backups existed.
fn yes() -> bool {
    true
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            crashes: true,
            deploys: true,
            usage: true,
            backups: true,
            tasks: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Crash,
    Deploy,
    Usage,
    Backup,
    Task,
}

#[derive(Debug, Clone, PartialEq)]
struct Problem {
    key: String,
    kind: Kind,
    app: Option<String>,
    title: String,
    text: String,
    /// How long it has to last before anyone hears about it.
    patience: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
struct Message {
    /// `problem` or `resolved`.
    status: &'static str,
    kind: Kind,
    app: Option<String>,
    title: String,
    text: String,
    at: i64,
    url: Option<String>,
}

struct Open {
    title: String,
    /// Since when it seems to be over.
    well_since: Option<i64>,
}

#[derive(Clone)]
pub struct Alerts(Arc<Inner>);

struct Inner {
    db: SqlitePool,
    sealed: Sealed,
    http: Client,
    open: Mutex<HashMap<String, Open>>,
    /// Since when a problem exists that nobody heard about yet.
    pending: Mutex<HashMap<String, i64>>,
    /// Why the last message did not arrive.
    failure: Mutex<Option<String>>,
}

impl Alerts {
    pub async fn open(db: SqlitePool, sealed: Sealed) -> Result<Self> {
        let rows: Vec<(String, String)> = sqlx::query_as("SELECT key, title FROM open_alerts")
            .fetch_all(&db)
            .await?;
        let open = rows
            .into_iter()
            .map(|(key, title)| {
                let open = Open {
                    title,
                    well_since: None,
                };
                (key, open)
            })
            .collect();
        let http = Client::builder()
            .timeout(TIMEOUT)
            .redirect(Policy::none())
            .build()
            .map_err(|err| Error::Internal(err.to_string()))?;
        Ok(Self(Arc::new(Inner {
            db,
            sealed,
            http,
            open: Mutex::new(open),
            pending: Mutex::default(),
            failure: Mutex::default(),
        })))
    }

    pub async fn settings(&self) -> Result<Settings> {
        Ok(self.0.sealed.get(SETTINGS).await?.unwrap_or_default())
    }

    pub fn failure(&self) -> Option<String> {
        self.0.failure.lock().unwrap().clone()
    }

    pub async fn set(&self, mut settings: Settings) -> Result<Settings> {
        if let Some(webhook) = &mut settings.webhook
            && webhook.ends_with('…')
        {
            // The browser only knows this much of the address that is saved.
            let saved = self.settings().await?.webhook;
            let saved = saved.filter(|saved| without_path(saved) == *webhook);
            *webhook = saved
                .ok_or_else(|| Error::Invalid("Enter the whole address of the webhook.".into()))?;
        }
        settings.validate()?;
        if let Some(mail) = &mut settings.email
            && mail.password.is_none()
            && !mail.user.is_empty()
        {
            // Only for the same account, or whoever can open the panel could
            // send the saved password to a server of their own.
            let saved = self.settings().await?.email.filter(|saved| {
                (&saved.host, saved.port, &saved.user) == (&mail.host, mail.port, &mail.user)
            });
            mail.password = saved.and_then(|saved| saved.password);
            if mail.password.is_none() {
                return Err(Error::Invalid("Enter the password of the email.".into()));
            }
        }
        self.0.sealed.set(SETTINGS, &settings).await?;
        *self.0.failure.lock().unwrap() = None;
        Ok(settings)
    }

    /// Sends a message now, and says what went wrong if it does not arrive.
    pub async fn test(&self, now: i64) -> Result<()> {
        let settings = self.settings().await?;
        if settings.email.is_none() && settings.webhook.is_none() {
            return Err(Error::Invalid(
                "There is nowhere to send alerts yet.".into(),
            ));
        }
        let message = Message {
            status: "problem",
            kind: Kind::Crash,
            app: None,
            title: "This is a test".into(),
            text: "Alerts from Plainship arrive here.".into(),
            at: now,
            url: None,
        };
        self.0
            .send(&settings, &message)
            .await
            .map_err(Error::Invalid)?;
        *self.0.failure.lock().unwrap() = None;
        Ok(())
    }

    /// Compares what is wrong now with what was told before.
    pub async fn update(&self, overview: &Overview, apps: &Apps, now: i64) -> Result<()> {
        let messages = self.compare(overview, now).await?;
        if messages.is_empty() {
            return Ok(());
        }
        let settings = self.settings().await?;
        let domain = apps.panel_domain().await?;
        for (key, mut message) in messages {
            let wanted = match message.kind {
                Kind::Crash => settings.rules.crashes,
                Kind::Deploy => settings.rules.deploys,
                Kind::Usage => settings.rules.usage,
                Kind::Backup => settings.rules.backups,
                Kind::Task => settings.rules.tasks,
            };
            if !wanted || (settings.email.is_none() && settings.webhook.is_none()) {
                if message.status == "problem" {
                    self.remember(&key, &message).await?;
                }
                continue;
            }
            message.url = domain.as_ref().map(|domain| match &message.app {
                Some(app) => format!("https://{domain}/apps/{app}"),
                None => format!("https://{domain}/"),
            });
            let (alerts, settings) = (self.clone(), settings.clone());
            tokio::spawn(async move { alerts.deliver(settings, key, message).await });
        }
        Ok(())
    }

    /// `key` is the problem that this message is about.
    async fn deliver(&self, settings: Settings, key: String, message: Message) {
        let (mut mail, mut hook) = (Ok(()), Ok(()));
        for (attempt, delay) in RETRIES.into_iter().enumerate() {
            sleep(delay).await;
            // Whoever got it does not need it again.
            let (mailed, hooked) = tokio::join!(
                async {
                    match &mail {
                        Ok(()) if attempt > 0 => Ok(()),
                        _ => self.0.mail(&settings, &message).await,
                    }
                },
                async {
                    match &hook {
                        Ok(()) if attempt > 0 => Ok(()),
                        _ => self.0.hook(&settings, &message).await,
                    }
                }
            );
            (mail, hook) = (mailed, hooked);
            if mail.is_ok() && hook.is_ok() {
                break;
            }
        }
        // If nobody heard about it, it is news again after a restart.
        if message.status == "problem"
            && (mail.is_ok() && settings.email.is_some()
                || hook.is_ok() && settings.webhook.is_some())
            && let Err(err) = self.remember(&key, &message).await
        {
            eprintln!("error: could not record an alert: {err}");
        }
        let result = both(mail, hook);
        if let Err(err) = &result {
            eprintln!("error: could not send an alert: {err}");
        }
        *self.0.failure.lock().unwrap() = result.err();
    }

    /// So that a restart of the panel does not tell it again.
    async fn remember(&self, key: &str, message: &Message) -> Result<()> {
        let is_open = || self.0.open.lock().unwrap().contains_key(key);
        if !is_open() {
            return Ok(());
        }
        sqlx::query("INSERT OR REPLACE INTO open_alerts VALUES (?, ?, ?)")
            .bind(key)
            .bind(&message.title)
            .bind(message.at)
            .execute(&self.0.db)
            .await?;
        // It can end while that is written.
        if !is_open() {
            self.forget(key).await?;
        }
        Ok(())
    }

    async fn forget(&self, key: &str) -> Result<()> {
        sqlx::query("DELETE FROM open_alerts WHERE key = ?")
            .bind(key)
            .execute(&self.0.db)
            .await?;
        Ok(())
    }

    async fn compare(&self, overview: &Overview, now: i64) -> Result<Vec<(String, Message)>> {
        let problems = problems(overview);
        let mut messages = Vec::new();
        {
            let mut open = self.0.open.lock().unwrap();
            let mut pending = self.0.pending.lock().unwrap();
            pending.retain(|key, _| problems.iter().any(|problem| problem.key == *key));
            for problem in &problems {
                if let Some(open) = open.get_mut(&problem.key) {
                    open.well_since = None;
                    continue;
                }
                let since = *pending.entry(problem.key.clone()).or_insert(now);
                if now - since < problem.patience {
                    continue;
                }
                pending.remove(&problem.key);
                messages.push((
                    problem.key.clone(),
                    Some(Message {
                        status: "problem",
                        kind: problem.kind,
                        app: problem.app.clone(),
                        title: problem.title.clone(),
                        text: problem.text.clone(),
                        at: now,
                        url: None,
                    }),
                ));
            }
            for (key, open) in open.iter_mut() {
                // Without Docker, nobody knows how the apps are.
                let is_unknown = overview.docker_error.is_some() && key.contains(':');
                if is_unknown || problems.iter().any(|problem| problem.key == *key) {
                    continue;
                }
                let since = *open.well_since.get_or_insert(now);
                let once = ["deploy:", "backup:", "task:"];
                let once = once.iter().any(|kind| key.starts_with(kind));
                let quiet = if once { 0 } else { QUIET };
                if now - since >= quiet {
                    messages.push((key.clone(), None));
                }
            }
        }
        let mut result = Vec::new();
        for (key, message) in messages {
            if let Some(message) = message {
                let open = Open {
                    title: message.title.clone(),
                    well_since: None,
                };
                self.0.open.lock().unwrap().insert(key.clone(), open);
                result.push((key, message));
            } else {
                let open = self.0.open.lock().unwrap().remove(&key);
                self.forget(&key).await?;
                let message = open.and_then(|open| resolved(overview, &key, &open.title, now));
                result.extend(message.map(|message| (key, message)));
            }
        }
        Ok(result)
    }
}

impl Inner {
    async fn send(&self, settings: &Settings, message: &Message) -> Result<(), String> {
        // One that does not work must not stop the other.
        let (mail, hook) = tokio::join!(self.mail(settings, message), self.hook(settings, message));
        both(mail, hook)
    }

    async fn mail(&self, settings: &Settings, message: &Message) -> Result<(), String> {
        match &settings.email {
            Some(mail) => send_mail(mail, message)
                .await
                .map_err(|err| format!("The email was not sent. {err}")),
            None => Ok(()),
        }
    }

    async fn hook(&self, settings: &Settings, message: &Message) -> Result<(), String> {
        match &settings.webhook {
            Some(url) => self
                .post(url, message)
                .await
                .map_err(|err| format!("The webhook did not work. {err}")),
            None => Ok(()),
        }
    }

    async fn post(&self, url: &str, message: &Message) -> Result<(), String> {
        let response = self
            .http
            .post(url)
            .json(&body(url, message))
            .send()
            .await
            // The address is a secret for most services.
            .map_err(|err| describe(&err.without_url()))?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(format!("It answered {}.", response.status()))
        }
    }
}

impl Settings {
    /// Without what the browser must not have.
    pub fn redacted(mut self) -> Self {
        if let Some(mail) = &mut self.email {
            mail.password = None;
        }
        self.webhook = self.webhook.as_deref().map(without_path);
        self
    }

    fn validate(&self) -> Result<()> {
        if let Some(mail) = &self.email {
            for address in mail.to.split(',').chain([mail.from.as_str()]) {
                address.trim().parse::<Mailbox>().map_err(|_| {
                    Error::Invalid(format!("“{}” is not an email address.", address.trim()))
                })?;
            }
            if mail.host.is_empty() || mail.host.contains(|c: char| c.is_whitespace() || c == '/') {
                return Err(Error::Invalid(
                    "Enter the server that sends the email, like smtp.example.com.".into(),
                ));
            }
        }
        if let Some(webhook) = &self.webhook
            && !Url::parse(webhook).is_ok_and(|url| is_private(&url))
        {
            return Err(Error::Invalid(
                "The webhook must be an address that starts with https://, unless it is on \
                     your own network."
                    .into(),
            ));
        }
        let Thresholds { cpu, memory, disk } = self.thresholds;
        if [cpu, memory, disk].iter().any(|t| !(10..=100).contains(t)) {
            return Err(Error::Invalid(
                "Use from 10% to 100% for each limit.".into(),
            ));
        }
        Ok(())
    }
}

fn both(mail: Result<(), String>, hook: Result<(), String>) -> Result<(), String> {
    match (mail, hook) {
        (Err(mail), Err(hook)) => Err(format!("{mail} {hook}")),
        (mail, hook) => mail.and(hook),
    }
}

/// Everything that is wrong right now.
fn problems(overview: &Overview) -> Vec<Problem> {
    let general = |key: &str, title: &str, text: &Option<String>, kind, patience| {
        text.as_ref().map(|text| Problem {
            key: key.into(),
            kind,
            app: None,
            title: title.into(),
            text: text.clone(),
            patience,
        })
    };
    let mut problems: Vec<_> = [
        general(
            "docker",
            "Docker is not answering",
            &overview.docker_error,
            Kind::Crash,
            PATIENCE,
        ),
        general(
            "proxy",
            "Domains are not working",
            &overview.proxy_error,
            Kind::Crash,
            PATIENCE,
        ),
        general(
            "disk",
            "The disk is almost full",
            &overview.disk_problem,
            Kind::Usage,
            0,
        ),
        // The key has no colon, because Docker says nothing about this one.
        general(
            "panel",
            "The panel has no good backup",
            &overview.backup_problem,
            Kind::Backup,
            0,
        ),
        general(
            &format!("usage:{SERVER}"),
            "The server is running out of room",
            &overview.server_problem,
            Kind::Usage,
            0,
        ),
    ]
    .into_iter()
    .flatten()
    .collect();
    // What it says about the apps is then from before.
    if overview.docker_error.is_some() {
        return problems;
    }
    for app in &overview.apps {
        let name = &app.name;
        problems.extend(app.backup_problem.as_ref().map(|problem| Problem {
            key: format!("backup:{}", app.id),
            kind: Kind::Backup,
            app: Some(name.clone()),
            title: format!("{name} has no good backup"),
            text: problem.clone(),
            patience: 0,
        }));
        problems.extend(app.tasks.iter().filter_map(|task| {
            Some(Problem {
                key: format!("task:{}:{}", app.id, task.id),
                kind: Kind::Task,
                app: Some(name.clone()),
                title: format!("The task “{}” of {name} failed", task.name),
                text: task.error.clone()?,
                patience: 0,
            })
        }));
        let (key, kind, title) = match app.state {
            State::Crashed => (
                format!("crash:{}", app.id),
                Kind::Crash,
                format!("{name} crashed"),
            ),
            State::HighUsage => (
                format!("usage:{}", app.id),
                Kind::Usage,
                format!("{name} is close to its limit"),
            ),
            State::DeployFailed => {
                let failed = app
                    .deploy
                    .as_ref()
                    .filter(|deploy| deploy.status == "failed");
                let Some(deploy) = failed else { continue };
                (
                    format!("deploy:{}:{}", app.id, deploy.id),
                    Kind::Deploy,
                    if app.up {
                        format!("{name} was not updated")
                    } else {
                        format!("{name} did not launch")
                    },
                )
            }
            State::Running | State::Deploying | State::Stopped => continue,
        };
        problems.push(Problem {
            key,
            kind,
            app: Some(name.clone()),
            title,
            text: app.reason.clone().unwrap_or_default(),
            patience: 0,
        });
    }
    problems
}

/// Good news, unless the problem went away because someone removed or stopped
/// the app.
fn resolved(overview: &Overview, key: &str, before: &str, now: i64) -> Option<Message> {
    let (kind, id) = key.split_once(':').unwrap_or((key, "0"));
    let kind = match kind {
        "deploy" => return None,
        "usage" | "disk" => Kind::Usage,
        "backup" | "panel" => Kind::Backup,
        "task" => return task_resolved(overview, id, before, now),
        _ => Kind::Crash,
    };
    let id: i64 = id.parse().ok()?;
    let app = if id == SERVER {
        None
    } else {
        let found = overview.apps.iter().find(|app| app.id == id);
        // A backup is as good when the app does not run.
        Some(found.filter(|app| app.up || kind == Kind::Backup)?)
    };
    Some(Message {
        status: "resolved",
        kind,
        app: app.map(|app| app.name.clone()),
        title: match (app, kind) {
            (Some(app), Kind::Crash) => format!("{} is running again", app.name),
            (Some(app), Kind::Backup) => format!("{} has a good backup again", app.name),
            (Some(app), _) => format!("{} is back within its limits", app.name),
            (None, Kind::Backup) => "The panel has a good backup again".into(),
            (None, _) if key == "disk" => "The disk has room again".into(),
            (None, _) => "The server is fine again".into(),
        },
        text: format!("Before: {before}."),
        at: now,
        url: None,
    })
}

/// Only a run that worked is good news, and not that someone deleted the task.
fn task_resolved(overview: &Overview, ids: &str, before: &str, now: i64) -> Option<Message> {
    let (app, task) = ids.split_once(':')?;
    let (app, task): (i64, i64) = (app.parse().ok()?, task.parse().ok()?);
    let app = overview.apps.iter().find(|found| found.id == app)?;
    let task = app.tasks.iter().find(|found| found.id == task)?;
    Some(Message {
        status: "resolved",
        kind: Kind::Task,
        app: Some(app.name.clone()),
        title: format!("The task “{}” of {} works again", task.name, app.name),
        text: format!("Before: {before}."),
        at: now,
        url: None,
    })
}

/// Where a webhook goes, without the part that lets anyone use it.
fn without_path(url: &str) -> String {
    match Url::parse(url) {
        Ok(url) => format!("{}/…", url.origin().ascii_serialization()),
        Err(_) => "…".into(),
    }
}

/// What a service expects to receive.
fn body(url: &str, message: &Message) -> Value {
    let host = Url::parse(url).ok();
    let host = host.as_ref().and_then(Url::host_str).unwrap_or_default();
    let text = || {
        let link = message.url.as_deref().unwrap_or_default();
        format!("{}\n{}\n{link}", message.title, message.text)
            .trim_end()
            .to_owned()
    };
    match host {
        "hooks.slack.com" => json!({ "text": text() }),
        "discord.com" | "discordapp.com" => json!({ "content": text() }),
        _ => json!(message),
    }
}

async fn send_mail(mail: &Mail, message: &Message) -> Result<(), String> {
    let mut email = Email::builder()
        .from(mail.from.trim().parse().map_err(|err| describe(&err))?)
        .subject(&message.title)
        .header(ContentType::TEXT_PLAIN);
    for to in mail.to.split(',') {
        email = email.to(to.trim().parse().map_err(|err| describe(&err))?);
    }
    let link = message.url.as_deref().unwrap_or_default();
    let text = format!("{}\n\n{link}", message.text);
    let email = email
        .body(text.trim_end().to_owned())
        .map_err(|err| describe(&err))?;
    transport(mail)?
        .send(email)
        .await
        .map(|_| ())
        .map_err(|err| describe(&err))
}

fn transport(mail: &Mail) -> Result<AsyncSmtpTransport<Tokio1Executor>, String> {
    let parameters = || TlsParameters::new(mail.host.clone()).map_err(|err| describe(&err));
    let local = matches!(mail.host.as_str(), "localhost" | "127.0.0.1" | "::1");
    let tls = if local {
        Tls::None
    } else if mail.port == 465 {
        Tls::Wrapper(parameters()?)
    } else if mail.user.is_empty() {
        Tls::Opportunistic(parameters()?)
    } else {
        // A password never travels in the open.
        Tls::Required(parameters()?)
    };
    let mut builder = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(&mail.host)
        .port(mail.port)
        .tls(tls)
        .timeout(Some(TIMEOUT));
    if let Some(password) = mail.password.clone().filter(|_| !mail.user.is_empty()) {
        builder = builder.credentials(Credentials::new(mail.user.clone(), password));
    }
    Ok(builder.build())
}

/// An error and what caused it, because the first part alone says little.
fn describe(err: &dyn std::error::Error) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(err) = source {
        let cause = err.to_string();
        if !text.contains(&cause) {
            text = format!("{text}: {cause}");
        }
        source = err.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        db::{test_pool, test_store},
        monitor::status,
        secrets::Secrets,
        tasks::LastResult,
    };

    async fn alerts() -> Alerts {
        let sealed = Sealed::new(test_pool().await, Secrets::test());
        let db = test_store("metrics").await;
        Alerts::open(db, sealed).await.unwrap()
    }

    fn overview(state: State, reason: Option<&str>) -> Overview {
        Overview {
            apps: vec![status(1, state, reason)],
            ..Overview::default()
        }
    }

    #[tokio::test]
    async fn an_app_that_crashes_again_and_again_is_one_problem() {
        let alerts = alerts().await;
        let crashed = overview(State::Crashed, Some("It ran out of memory."));
        let running = overview(State::Running, None);
        let mut told = Vec::new();
        for (at, overview) in [
            (0, &running),
            (10, &crashed),
            (15, &crashed),
            (30, &running),
            (90, &crashed),
            (100, &running),
            (100 + QUIET - 1, &running),
            (100 + QUIET, &running),
            (101 + QUIET, &running),
        ] {
            for (_, message) in alerts.compare(overview, at).await.unwrap() {
                told.push((at, message.status, message.title));
            }
        }
        let expected = [
            (10, "problem", "app-1 crashed".to_owned()),
            (100 + QUIET, "resolved", "app-1 is running again".to_owned()),
        ];
        assert_eq!(told, expected);
    }

    #[tokio::test]
    async fn stopping_an_app_is_not_good_news_and_a_restart_forgets_nothing() {
        let first = alerts().await;
        let crashed = overview(State::Crashed, Some("It exited with code 1."));
        let told = first.compare(&crashed, 0).await.unwrap();
        // Until someone heard about it, a restart tells it again.
        let unheard = Alerts::open(first.0.db.clone(), first.0.sealed.clone())
            .await
            .unwrap();
        assert_eq!(unheard.compare(&crashed, 1).await.unwrap().len(), 1);
        let (key, message) = &told[0];
        first.remember(key, message).await.unwrap();
        let again = Alerts::open(first.0.db.clone(), first.0.sealed.clone())
            .await
            .unwrap();
        assert!(again.compare(&crashed, 5).await.unwrap().is_empty());
        let stopped = overview(State::Stopped, None);
        assert!(again.compare(&stopped, 10).await.unwrap().is_empty());
        let later = again.compare(&stopped, 10 + QUIET).await.unwrap();
        assert!(later.is_empty());
        assert!(again.0.open.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_good_backup_is_told_as_one() {
        let alerts = alerts().await;
        let mut bad = overview(State::Stopped, None);
        bad.apps[0].backup_problem = Some("The last backup failed.".into());
        let told = alerts.compare(&bad, 0).await.unwrap();
        assert_eq!(told[0].1.title, "app-1 has no good backup");
        let good = overview(State::Stopped, None);
        let told = alerts.compare(&good, 1).await.unwrap();
        assert_eq!(told[0].1.title, "app-1 has a good backup again");
        assert_eq!(told[0].1.kind, Kind::Backup);
    }

    #[tokio::test]
    async fn a_task_that_failed_is_over_when_it_works() {
        let alerts = alerts().await;
        let with = |state, results: &[(i64, Option<&str>)]| {
            let mut overview = overview(state, None);
            let task = |(id, error): &(i64, Option<&str>)| LastResult {
                app_id: 1,
                id: *id,
                name: format!("job-{id}"),
                error: error.map(Into::into),
            };
            overview.apps[0].tasks = results.iter().map(task).collect();
            overview
        };
        let failed = Some("It ended with code 1.");
        let mut told = Vec::new();
        for (at, overview) in [
            (0, with(State::Running, &[(7, None), (8, None)])),
            (1, with(State::Running, &[(7, failed), (8, failed)])),
            (2, with(State::Running, &[(7, failed), (8, failed)])),
            (3, with(State::Stopped, &[(7, None), (8, failed)])),
            // Someone deleted the other one.
            (4, with(State::Running, &[(7, None)])),
        ] {
            for (_, message) in alerts.compare(&overview, at).await.unwrap() {
                assert_eq!(message.kind, Kind::Task);
                told.push((at, message.status, message.title));
            }
        }
        let expected = [
            (1, "problem", "The task “job-7” of app-1 failed".to_owned()),
            (1, "problem", "The task “job-8” of app-1 failed".to_owned()),
            (
                3,
                "resolved",
                "The task “job-7” of app-1 works again".to_owned(),
            ),
        ];
        assert_eq!(told, expected);
    }

    #[tokio::test]
    async fn the_disk_is_told_apart_from_the_rest() {
        let alerts = alerts().await;
        let busy = Overview {
            server_problem: Some("The server uses 95% of its memory.".into()),
            ..Overview::default()
        };
        let full = Overview {
            disk_problem: Some("The disk is 90% full.".into()),
            backup_problem: Some("The last backup of the panel failed.".into()),
            ..busy.clone()
        };
        let mut told = Vec::new();
        for (at, overview) in [(0, &busy), (5, &full), (10, &busy), (10 + QUIET, &busy)] {
            for (_, message) in alerts.compare(overview, at).await.unwrap() {
                told.push((at, message.title));
            }
        }
        let expected = [
            (0, "The server is running out of room"),
            (5, "The disk is almost full"),
            (5, "The panel has no good backup"),
            (10 + QUIET, "The disk has room again"),
            (10 + QUIET, "The panel has a good backup again"),
        ];
        let expected = expected.map(|(at, title)| (at, title.to_owned()));
        told.sort();
        let mut expected = expected.to_vec();
        expected.sort();
        assert_eq!(told, expected);
    }

    #[tokio::test]
    async fn docker_can_be_away_for_a_moment() {
        let alerts = alerts().await;
        let away = Overview {
            docker_error: Some("Docker: connection refused".into()),
            ..overview(State::Crashed, Some("old"))
        };
        assert!(alerts.compare(&away, 0).await.unwrap().is_empty());
        assert!(alerts.compare(&away, 59).await.unwrap().is_empty());
        let told = alerts.compare(&away, 60).await.unwrap();
        assert_eq!(told.len(), 1);
        assert_eq!(told[0].1.title, "Docker is not answering");
    }

    #[tokio::test]
    async fn an_app_is_not_fine_because_docker_is_away() {
        let alerts = alerts().await;
        let crashed = overview(State::Crashed, Some("It exited with code 1."));
        assert_eq!(alerts.compare(&crashed, 0).await.unwrap().len(), 1);
        let away = Overview {
            docker_error: Some("Docker: connection refused".into()),
            ..overview(State::Crashed, Some("old"))
        };
        for at in [10, 40, 60, 60 + QUIET, 60 + 2 * QUIET] {
            for (_, message) in alerts.compare(&away, at).await.unwrap() {
                assert_eq!(message.title, "Docker is not answering");
            }
        }
        let later = 60 + 2 * QUIET + 5;
        assert!(alerts.compare(&crashed, later).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_saved_password_stays_with_its_server() {
        let alerts = alerts().await;
        let mail = |host: &str, password: Option<&str>| Settings {
            email: Some(Mail {
                to: "ops@example.com, dev@example.com".into(),
                from: "Plainship <panel@example.com>".into(),
                host: host.into(),
                port: 587,
                user: "panel".into(),
                password: password.map(Into::into),
            }),
            ..Settings::default()
        };
        assert!(alerts.set(mail("smtp.example.com", None)).await.is_err());
        let first = mail("smtp.example.com", Some("secret"));
        alerts.set(first.clone()).await.unwrap();
        let kept = alerts.set(mail("smtp.example.com", None)).await.unwrap();
        assert_eq!(kept, first);
        assert!(kept.redacted().email.unwrap().password.is_none());
        assert!(alerts.set(mail("evil.example.com", None)).await.is_err());
        for bad in ["", "not an address", "a@b.c, "] {
            let mut settings = first.clone();
            settings.email.as_mut().unwrap().to = bad.into();
            assert!(settings.validate().is_err(), "{bad}");
        }
    }

    #[tokio::test]
    async fn the_browser_does_not_get_the_address_of_a_webhook() {
        let alerts = alerts().await;
        let to = |webhook: &str| Settings {
            webhook: Some(webhook.into()),
            ..Settings::default()
        };
        let secret = to("https://hooks.slack.com/services/T0/B0/token");
        alerts.set(secret.clone()).await.unwrap();
        let shown = secret.clone().redacted();
        assert_eq!(shown.webhook.as_deref(), Some("https://hooks.slack.com/…"));
        assert_eq!(alerts.set(shown).await.unwrap(), secret);
        assert!(alerts.set(to("https://example.com/…")).await.is_err());
        assert_eq!(alerts.settings().await.unwrap(), secret);
    }

    #[test]
    fn each_service_gets_its_format() {
        let message = Message {
            status: "problem",
            kind: Kind::Crash,
            app: Some("shop".into()),
            title: "shop crashed".into(),
            text: "It ran out of memory.".into(),
            at: 5,
            url: None,
        };
        let text = "shop crashed\nIt ran out of memory.";
        let slack = body("https://hooks.slack.com/services/x", &message);
        assert_eq!(slack, json!({ "text": text }));
        let discord = body("https://discord.com/api/webhooks/x", &message);
        assert_eq!(discord, json!({ "content": text }));
        let other = body("https://example.com/hook", &message);
        assert_eq!(other["kind"], "crash");
        assert_eq!(other["status"], "problem");
    }
}
