//! Well-known apps that anyone can install without knowing how they work.
//! What each one needs is in `catalog.json`, and nothing here is about only
//! one of them.

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::sleep;

use crate::{
    apps::{
        App, Apps, Settings, Step, Variable,
        data::Kind,
        install::{NewApp, Reserved, database_name},
    },
    auth,
    error::{Error, Result},
    logs::Logs,
    monitor::Monitor,
};

static DEFINITIONS: LazyLock<Vec<Definition>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("catalog.json")).expect("the tests read the same file")
});

const RETRY: Duration = Duration::from_secs(5);
/// Installations that failed, until someone tries again.
const MAX_FAILURES: usize = 20;
const MAX_ANSWER: usize = 200;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    id: String,
    name: String,
    category: String,
    description: String,
    /// The page of the project.
    url: String,
    /// Always a version, so that everyone gets what was tested.
    image: String,
    #[serde(skip_serializing)]
    command: Option<Vec<String>>,
    #[serde(skip_serializing)]
    port: i64,
    /// Answers with success as soon as the app works, and not with a redirect
    /// to another domain.
    #[serde(skip_serializing)]
    health_path: String,
    /// The least that it works well with.
    memory_mb: i64,
    #[serde(default, skip_serializing)]
    folders: Vec<String>,
    database: Option<Database>,
    /// Values can have `{secret}`, `{password}`, `{url}`, `{domain}`,
    /// `{database.…}`, `{value.…}` for an answer, and `{env.…}` for the value
    /// of another variable.
    #[serde(default, skip_serializing)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    questions: Vec<Question>,
    /// Where to begin, when it is not the first page.
    open: Option<String>,
    login: Option<Login>,
    /// What to do once it runs.
    after: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Database {
    kind: String,
    /// Any of these works, from the best one.
    #[serde(skip_serializing)]
    versions: Vec<String>,
    memory_mb: i64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Question {
    key: String,
    label: String,
    hint: String,
    kind: QuestionKind,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum QuestionKind {
    Email,
}

/// The first user, written here or in a variable.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Login {
    user: Option<String>,
    user_in: Option<String>,
    password: Option<String>,
    password_in: Option<String>,
}

/// What the interface shows of a definition.
#[derive(Serialize)]
pub struct Offer {
    #[serde(flatten)]
    definition: &'static Definition,
    needs_domain: bool,
    /// The variables that have to change together with the domain.
    address_in: Vec<&'static str>,
}

#[derive(Debug, Deserialize)]
pub struct Request {
    pub name: String,
    domain: Option<String>,
    #[serde(default)]
    values: BTreeMap<String, String>,
}

/// How an installation is going.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Progress {
    status: &'static str,
    step: Option<Step>,
    /// What the database is doing, while the app waits for it.
    database_step: Option<Step>,
    error: Option<String>,
    /// What it printed before it failed.
    log: Vec<String>,
}

/// How to reach the database of an app.
struct Connection {
    url: Url,
}

impl Definition {
    /// The database to create, or nothing when this panel cannot run it.
    fn engine(&self) -> Option<Option<(Kind, &str, i64)>> {
        let Some(wanted) = &self.database else {
            return Some(None);
        };
        let kind: Kind = serde_json::from_value(Value::String(wanted.kind.clone())).ok()?;
        let version = wanted
            .versions
            .iter()
            .find(|version| kind.versions().contains(&version.as_str()))?;
        Some(Some((kind, version, wanted.memory_mb)))
    }

    /// The variables that have the address of the app.
    fn address_in(&self) -> Vec<&str> {
        let has_address = |value: &str| value.contains("{url}") || value.contains("{domain}");
        self.env
            .iter()
            .filter(|(_, value)| has_address(value))
            .map(|(key, _)| key.as_str())
            .collect()
    }

    fn check(&self, request: &Request) -> Result<()> {
        if request.domain.is_none() && !self.address_in().is_empty() {
            return Err(Error::Invalid(format!(
                "{} has to know its own address, so give it a domain.",
                self.name
            )));
        }
        for Question {
            key, label, kind, ..
        } in &self.questions
        {
            let answer = request.values.get(key).map_or("", |answer| answer.trim());
            let valid = match kind {
                QuestionKind::Email => answer.split_once('@').is_some_and(|(user, host)| {
                    !user.is_empty() && host.contains('.') && !host.contains('@')
                }),
            };
            let plain = answer.len() <= MAX_ANSWER && answer.bytes().all(|b| b.is_ascii_graphic());
            if !valid || !plain {
                return Err(Error::Invalid(format!("“{label}” is not right yet.")));
            }
        }
        Ok(())
    }

    fn variables(&self, request: &Request, database: Option<&Connection>) -> Result<Vec<Variable>> {
        let mut ready: BTreeMap<&str, String> = BTreeMap::new();
        // The ones that repeat another one come after it.
        let (repeating, plain): (Vec<_>, Vec<_>) = self
            .env
            .iter()
            .partition(|(_, value)| value.contains("{env."));
        for (key, template) in plain.into_iter().chain(repeating) {
            let value = fill(template, |name| {
                if let Some(other) = name.strip_prefix("env.") {
                    return Ok(ready.get(other).cloned());
                }
                if let Some(question) = name.strip_prefix("value.") {
                    let answer = request.values.get(question);
                    return Ok(answer.map(|answer| answer.trim().to_owned()));
                }
                if let Some(part) = name.strip_prefix("database.") {
                    return Ok(database.and_then(|database| database.part(part)));
                }
                let domain = request.domain.as_deref();
                Ok(match name {
                    "secret" => Some(auth::token()?),
                    "password" => Some(password()?),
                    "domain" => domain.map(str::to_owned),
                    "url" => domain.map(|domain| format!("https://{domain}")),
                    _ => None,
                })
            })?;
            ready.insert(key, value);
        }
        let variable = |(key, value): (&str, String)| Variable {
            key: key.to_owned(),
            value,
        };
        Ok(ready.into_iter().map(variable).collect())
    }
}

impl Connection {
    fn new(address: &str) -> Result<Self> {
        Url::parse(address)
            .map(|url| Self { url })
            .map_err(|_| Error::Internal("The address of the database is not valid.".into()))
    }

    fn part(&self, name: &str) -> Option<String> {
        let url = &self.url;
        match name {
            "url" => Some(url.to_string()),
            "host" => url.host_str().map(str::to_owned),
            "port" => url.port().map(|port| port.to_string()),
            "user" => Some(url.username().to_owned()),
            "password" => url.password().map(str::to_owned),
            "name" => Some(url.path().trim_start_matches('/').to_owned()),
            _ => None,
        }
        .filter(|part| !part.is_empty())
    }
}

/// Replaces every `{name}` in a text.
fn fill(template: &str, find: impl Fn(&str) -> Result<Option<String>>) -> Result<String> {
    let (mut filled, mut rest) = (String::new(), template);
    while let Some((before, after)) = rest.split_once('{') {
        let (name, after) = after.split_once('}').unwrap_or((after, ""));
        let value = find(name)?
            .ok_or_else(|| Error::Internal(format!("Nothing says what {{{name}}} is.")))?;
        filled.push_str(before);
        filled.push_str(&value);
        rest = after;
    }
    filled.push_str(rest);
    Ok(filled)
}

/// One that a person can type, and that apps with rules for passwords accept.
fn password() -> Result<String> {
    let token = auth::token()?;
    let (first, second) = (&token[..8], &token[8..16]);
    Ok(format!("Ship-{first}-{second}-{}7", &token[16..23]))
}

/// The ones that this panel can install.
fn available() -> impl Iterator<Item = &'static Definition> {
    DEFINITIONS.iter().filter(|found| found.engine().is_some())
}

pub fn offers() -> Vec<Offer> {
    let offer = |definition: &'static Definition| {
        let address_in = definition.address_in();
        Offer {
            needs_domain: !address_in.is_empty(),
            address_in,
            definition,
        }
    };
    available().map(offer).collect()
}

#[derive(Clone)]
pub struct Catalog {
    apps: Apps,
    logs: Logs,
    monitor: Monitor,
    failures: Arc<Mutex<VecDeque<(String, Progress)>>>,
}

impl Catalog {
    pub fn new(apps: Apps, logs: Logs, monitor: Monitor) -> Self {
        Self {
            apps,
            logs,
            monitor,
            failures: Arc::default(),
        }
    }

    /// Creates an app and its database, and returns while they start.
    pub async fn install(&self, id: &str, mut request: Request) -> Result<()> {
        let definition = available()
            .find(|definition| definition.id == id)
            .ok_or_else(|| Error::NotFound(format!("There is no {id} in the catalog.")))?;
        request.domain = request
            .domain
            .filter(|domain| !domain.trim().is_empty())
            .map(|domain| crate::proxy::normalize_domain(&domain))
            .transpose()?;
        definition.check(&request)?;
        let reserved = self
            .apps
            .reserve(&NewApp {
                name: &request.name,
                catalog: &definition.id,
                image: &definition.image,
                command: definition.command.as_deref(),
                settings: Settings {
                    memory_mb: definition.memory_mb,
                    cpu_millis: None,
                    port: Some(definition.port),
                    health_path: Some(definition.health_path.clone()),
                },
                folders: &definition.folders,
                domain: request.domain.as_deref(),
                has_database: definition.database.is_some(),
            })
            .await?;
        self.forget_failure(&request.name);
        let catalog = self.clone();
        tokio::spawn(async move { catalog.finish(definition, request, reserved).await });
        Ok(())
    }

    async fn finish(self, definition: &Definition, request: Request, reserved: Reserved) {
        let app = reserved.app.clone();
        let Err(error) = self.build(definition, &request, reserved).await else {
            while let Err(err) = self.apps.finish_install(&app).await {
                eprintln!("error: could not finish installing {}: {err}", app.name);
                sleep(RETRY).await;
            }
            return;
        };
        let mut log = self.apps.last_words(&app).await;
        if log.is_empty()
            && let Ok(Some(database)) = self.apps.own_database(&app).await
        {
            log = self.apps.last_words(&database).await;
        }
        // Before the app is gone, so that there is always an answer about it.
        self.remember_failure(&app.name, error.to_string(), log);
        self.undo(&app).await;
        self.apps.changed.notify_one();
    }

    async fn build(
        &self,
        definition: &Definition,
        request: &Request,
        reserved: Reserved,
    ) -> Result<()> {
        let app = reserved.app.clone();
        let canceled = reserved.canceled.clone();
        let prepared = tokio::select! {
            prepared = self.prepare(definition, request, &app) => prepared,
            () = canceled.cancelled() => Err(Error::Conflict("It was canceled.".into())),
        };
        let env = match prepared {
            Ok(env) => env,
            Err(err) => {
                self.apps.give_up(reserved);
                return Err(err);
            }
        };
        self.apps.launch(reserved, &env).await?;
        self.apps.wait_for_deploy(&app).await
    }

    /// Starts the database, and finds out every value that the app needs.
    async fn prepare(
        &self,
        definition: &Definition,
        request: &Request,
        app: &App,
    ) -> Result<Vec<Variable>> {
        let engine = definition.engine().flatten();
        let connection = match engine {
            None => None,
            Some((kind, version, memory_mb)) => {
                let name = database_name(&app.name);
                let database = self
                    .apps
                    .create_database(&name, kind, version, memory_mb)
                    .await?;
                self.apps
                    .wait_for_deploy(&database)
                    .await
                    .map_err(|err| Error::Internal(format!("Its database did not start. {err}")))?;
                let address = self.apps.connection(&database).await?;
                address.as_deref().map(Connection::new).transpose()?
            }
        };
        definition.variables(request, connection.as_ref())
    }

    /// Removes what an installation created. If the panel stops before this
    /// works, its next start does it.
    async fn undo(&self, app: &App) {
        while let Err(err) = self.try_undo(app).await {
            eprintln!("error: could not undo installing {}: {err}", app.name);
            if matches!(err, Error::NotFound(_)) {
                return;
            }
            sleep(RETRY).await;
        }
    }

    async fn try_undo(&self, app: &App) -> Result<()> {
        // The app goes last, because it says that there is something to undo.
        if let Some(database) = self.apps.own_database(app).await? {
            // Its deploy may still be going on when someone cancels.
            let _ = self.apps.cancel(&database);
            let _ = self.apps.wait_for_deploy(&database).await;
            self.remove(&database).await?;
        }
        self.remove(app).await
    }

    async fn remove(&self, app: &App) -> Result<()> {
        self.apps.delete(app).await?;
        self.logs.forget(app.id).await?;
        self.monitor.metrics.forget(app.id).await?;
        self.monitor.history.forget(app.id).await
    }

    /// Undoes the installations that a panel left when it stopped.
    pub async fn clean_up(self, unfinished: Vec<App>) {
        for app in unfinished {
            while !self.apps.is_ready() {
                sleep(Duration::from_millis(200)).await;
            }
            let works = self.apps.current_deploys().await;
            if works.is_ok_and(|current| current.contains_key(&app.id)) {
                let _ = self.apps.finish_install(&app).await;
                continue;
            }
            let error = "Plainship stopped in the middle of it, so it was undone.".to_owned();
            self.remember_failure(&app.name, error, Vec::new());
            self.undo(&app).await;
        }
    }

    pub async fn progress(&self, name: &str) -> Result<Progress> {
        let app = match self.apps.get(name).await {
            Err(Error::NotFound(missing)) => {
                let failures = self.failures.lock().unwrap();
                let failure = failures.iter().find(|(failed, _)| failed == name);
                return failure
                    .map(|(_, failure)| failure.clone())
                    .ok_or(Error::NotFound(missing));
            }
            app => app?,
        };
        if !app.installing {
            return Ok(Progress {
                status: "succeeded",
                ..Progress::default()
            });
        }
        let database = self.apps.own_database(&app).await?;
        Ok(Progress {
            status: "active",
            step: self.apps.step(app.id),
            database_step: database.and_then(|database| self.apps.step(database.id)),
            ..Progress::default()
        })
    }

    fn forget_failure(&self, name: &str) {
        self.failures
            .lock()
            .unwrap()
            .retain(|(failed, _)| failed != name);
    }

    fn remember_failure(&self, name: &str, error: String, log: Vec<String>) {
        self.forget_failure(name);
        let mut failures = self.failures.lock().unwrap();
        failures.push_back((
            name.to_owned(),
            Progress {
                status: "failed",
                error: Some(error),
                log,
                ..Progress::default()
            },
        ));
        if failures.len() > MAX_FAILURES {
            failures.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::apps::{data::normalize_folders, normalize_image, valid_name, validate_env};

    /// Databases that the catalog can ask for, whether this panel has them.
    const DATABASES: [&str; 5] = ["postgres", "redis", "mysql", "mariadb", "mongodb"];

    fn request(definition: &Definition) -> Request {
        let answer = |question: &Question| (question.key.clone(), "ana@example.com".to_owned());
        Request {
            name: definition.id.clone(),
            domain: Some("app.example.com".into()),
            values: definition.questions.iter().map(answer).collect(),
        }
    }

    fn connection() -> Connection {
        Connection::new("postgres://someone:hidden@app-db:5432/app").unwrap()
    }

    #[test]
    fn every_definition_can_be_installed() {
        let mut ids = HashSet::new();
        for definition in DEFINITIONS.iter() {
            let id = &definition.id;
            assert!(ids.insert(id), "{id} is there twice");
            assert!(valid_name(id).is_ok(), "{id}");
            assert!(valid_name(&database_name(id)).is_ok(), "{id}");
            assert!(!definition.name.is_empty(), "{id}");
            assert!(definition.description.ends_with('.'), "{id}");
            assert!(definition.description.len() <= 100, "{id}");
            assert!(definition.url.starts_with("https://"), "{id}");
            assert!(
                [
                    "websites",
                    "files",
                    "productivity",
                    "communication",
                    "data",
                    "tools"
                ]
                .contains(&definition.category.as_str()),
                "{id}"
            );
            assert!(!definition.after.is_empty(), "{id}");

            // A version, and not something that changes from one day to the next.
            let image = &definition.image;
            assert_eq!(&normalize_image(image).unwrap(), image, "{id}");
            let tag = image.rsplit([':', '@']).next().unwrap();
            assert!(tag.contains('.') || image.contains("@sha256:"), "{id}");

            let settings = Settings {
                memory_mb: definition.memory_mb,
                cpu_millis: None,
                port: Some(definition.port),
                health_path: Some(definition.health_path.clone()),
            };
            settings.validate().unwrap();
            let mut folders = definition.folders.clone();
            folders.sort();
            assert_eq!(normalize_folders(&folders).unwrap(), folders, "{id}");
            if let Some(database) = &definition.database {
                assert!(DATABASES.contains(&database.kind.as_str()), "{id}");
                assert!(!database.versions.is_empty(), "{id}");
                assert!(database.memory_mb >= 256, "{id}");
            }
            if let Some(path) = &definition.open {
                assert!(path.starts_with('/'), "{id}");
            }
        }
    }

    #[test]
    fn every_value_is_filled_in() {
        for definition in DEFINITIONS.iter() {
            let id = &definition.id;
            let request = request(definition);
            definition.check(&request).unwrap();
            let database = definition.database.as_ref().map(|_| connection());
            let env = definition.variables(&request, database.as_ref()).unwrap();
            validate_env(&env).unwrap();
            assert_eq!(env.len(), definition.env.len(), "{id}");
            for Variable { key, value } in &env {
                assert!(!value.is_empty(), "{id}: {key}");
                assert!(!value.contains(['{', '}']), "{id}: {key} is {value}");
            }
            // Nobody else can have the same secrets.
            let again = definition.variables(&request, database.as_ref()).unwrap();
            for (first, second) in env.iter().zip(&again) {
                let template = &definition.env[&first.key];
                let is_secret = ["{secret}", "{password}", "{env."]
                    .iter()
                    .any(|name| template.contains(name));
                assert_eq!(first != second, is_secret, "{id}: {}", first.key);
            }
            if let Some(login) = &definition.login {
                for key in login.user_in.iter().chain(&login.password_in) {
                    assert!(definition.env.contains_key(key), "{id}: {key}");
                }
                assert!(
                    login.password.is_some() != login.password_in.is_some(),
                    "{id}"
                );
            }
            // The text tells people to change it.
            for word in definition.after.iter().flat_map(|text| text.split(' ')) {
                let word = word.trim_end_matches(['.', ',']);
                if word.contains('_') && !word.starts_with('/') {
                    assert!(definition.env.contains_key(word), "{id}: {word}");
                }
            }
        }
    }

    #[test]
    fn answers_are_checked_before_anything_is_created() {
        let definition = DEFINITIONS.iter().find(|d| d.id == "directus").unwrap();
        let with = |domain: Option<&str>, email: &str| Request {
            name: "cms".into(),
            domain: domain.map(str::to_owned),
            values: BTreeMap::from([("email".to_owned(), email.to_owned())]),
        };
        let domain = Some("cms.example.com");
        assert!(definition.check(&with(domain, "ana@example.com")).is_ok());
        assert!(definition.check(&with(None, "ana@example.com")).is_err());
        for email in ["", "ana", "@example.com", "a b@example.com", "a@b@c.com"] {
            assert!(definition.check(&with(domain, email)).is_err(), "{email}");
        }
    }

    #[test]
    fn a_connection_has_every_part() {
        let connection = connection();
        for (part, expected) in [
            ("host", "app-db"),
            ("port", "5432"),
            ("user", "someone"),
            ("password", "hidden"),
            ("name", "app"),
            ("url", "postgres://someone:hidden@app-db:5432/app"),
        ] {
            assert_eq!(connection.part(part).as_deref(), Some(expected));
        }
        assert_eq!(connection.part("other"), None);
        assert!(fill("{other}", |_| Ok(None)).is_err());
    }

    #[test]
    fn only_apps_whose_database_is_known_are_offered() {
        let mut definition: Definition = serde_json::from_value(
            serde_json::to_value(serde_json::json!({
                "id": "a", "name": "A", "category": "tools", "description": "A.",
                "url": "https://example.com", "image": "a:1.0", "port": 80, "health_path": "/",
                "memory_mb": 64, "after": ["Open it."],
                "database": { "kind": "oracle", "versions": ["17"], "memory_mb": 256 },
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(definition.engine().is_none());
        definition.database.as_mut().unwrap().kind = "postgres".into();
        assert_eq!(definition.engine(), Some(Some((Kind::Postgres, "17", 256))));
        definition.database.as_mut().unwrap().versions = vec!["1".into()];
        assert!(definition.engine().is_none());
        definition.database = None;
        assert_eq!(definition.engine(), Some(None));
    }
}
