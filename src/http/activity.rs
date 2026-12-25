//! Writes down every request that changes something, as a sentence.

use std::{net::SocketAddr, sync::Arc};

use axum::{
    Json,
    extract::{
        ConnectInfo, MatchedPath, Query, RawPathParams, Request, State,
        rejection::RawPathParamsRejection,
    },
    http::Method,
    middleware::Next,
    response::Response,
};

use super::{Actor, Panel};
use crate::{
    activity::{Entry, Filter, Recorded, Who},
    error::Result,
};

/// Names are shorter, but a request can have anything in their place.
const MAX_NAME: usize = 100;

/// An answer has it as an extension when the address of the request does not
/// say which app it is about, like when it creates one.
#[derive(Clone)]
pub struct About(pub String);

impl From<Actor> for Who {
    fn from(actor: Actor) -> Self {
        match actor {
            Actor::Person => Self::Person,
            Actor::Assistant => Self::Assistant,
            Actor::Mcp => Self::Mcp,
        }
    }
}

pub async fn list(
    State(panel): State<Arc<Panel>>,
    Query(filter): Query<Filter>,
) -> Result<Json<Vec<Recorded>>> {
    Ok(Json(panel.activity.list(&filter).await?))
}

/// What a request did. `{name}` is the app, and an empty sentence means that
/// there is nothing to write down. Every private route that changes something
/// needs one here, and a test checks it.
fn sentence(method: &Method, route: &str) -> Option<&'static str> {
    Some(match (method.as_str(), route) {
        ("POST", "/api/sign-out") => "Signed out",
        ("PUT", "/api/password") => "Changed the password",
        ("POST", "/api/two-factor") => "Asked for a two-factor key",
        ("POST", "/api/two-factor/confirm") => "Turned on two-factor sign-in",
        ("POST", "/api/two-factor/codes") => "Made new recovery codes",
        ("POST", "/api/two-factor/off") => "Turned off two-factor sign-in",

        ("POST", "/api/apps") => "Created {name}",
        ("DELETE", "/api/apps/{name}") => "Deleted {name}",
        ("PUT", "/api/apps/{name}/settings") => "Changed the settings of {name}",
        ("PUT", "/api/apps/{name}/env") => "Changed the variables of {name}",
        ("POST", "/api/apps/{name}/domains") => "Added a domain to {name}",
        ("PUT", "/api/apps/{name}/domains/{domain}") => "Changed where {domain} of {name} leads",
        ("DELETE", "/api/apps/{name}/domains/{domain}") => "Removed {domain} from {name}",
        ("POST", "/api/apps/{name}/deploy") => "Deployed {name}",
        ("POST", "/api/apps/{name}/restart") => "Restarted {name}",
        ("POST", "/api/apps/{name}/start") => "Started {name}",
        ("POST", "/api/apps/{name}/stop") => "Stopped {name}",
        ("PUT", "/api/apps/{name}/source") => "Changed where the code of {name} comes from",
        ("POST", "/api/apps/{name}/cancel") => "Canceled a deploy of {name}",
        ("POST", "/api/apps/{name}/retry") => "Tried the last deploy of {name} again",
        ("POST", "/api/apps/{name}/rollback") => "Went back to an earlier version of {name}",
        ("PUT", "/api/apps/{name}/folders") => "Changed the folders of {name}",
        ("POST", "/api/apps/{name}/backups") => "Backed up {name}",
        ("PUT", "/api/apps/{name}/backups") => "Changed when {name} is backed up",
        ("POST", "/api/apps/{name}/backups/cancel") => "Canceled a backup of {name}",
        ("POST", "/api/apps/{name}/restore") => "Restored a backup into {name}",
        ("POST", "/api/apps/{name}/restore/undo") => "Took back a restore of {name}",

        ("POST", "/api/apps/{name}/commands") => "Ran a command in {name}",
        ("POST", "/api/apps/{name}/terminals") => "Opened a terminal in {name}",
        ("DELETE", "/api/apps/{name}/terminals/{id}") => "Closed a terminal in {name}",
        // Every key that someone presses there can be a request.
        ("POST", "/api/apps/{name}/terminals/{id}/input")
        | ("PUT", "/api/apps/{name}/terminals/{id}/size") => "",
        // It only reads, but what it reads leaves the server.
        ("GET", "/api/apps/{name}/files/download") => "Downloaded a file of {name}",
        ("POST", "/api/apps/{name}/tasks") => "Added a scheduled task to {name}",
        ("PUT", "/api/apps/{name}/tasks/{id}") => "Changed a scheduled task of {name}",
        ("DELETE", "/api/apps/{name}/tasks/{id}") => "Deleted a scheduled task of {name}",
        ("POST", "/api/apps/{name}/tasks/{id}/run") => "Ran a scheduled task of {name} now",
        ("POST", "/api/apps/{name}/tasks/{id}/cancel") => "Stopped a scheduled task of {name}",

        ("POST", "/api/catalog/{id}") => "Created {name} from the catalog",
        ("DELETE", "/api/apps/{name}/steps") => "Hid the first steps of {name}",

        ("PUT", "/api/panel/domain") => "Changed the address of the panel",
        ("PUT", "/api/panel/backup") => "Changed the backup of the panel",
        ("POST", "/api/panel/backup/run") => "Backed up the panel",
        ("POST", "/api/disk/clean") => "Freed space on the disk",
        ("POST", "/api/upgrade") => "Started to install another version of Plainship",
        ("PUT", "/api/upgrade") => "Changed whether Plainship looks for new versions",
        ("DELETE", "/api/recovery") => "Closed the report of the recovery",
        ("POST", "/api/recovery/apps/{name}") => "Tried to bring back {name} again",
        ("PUT", "/api/alerts") => "Changed the alerts",
        ("POST", "/api/alerts/test") => "Sent a test alert",
        ("PUT", "/api/retention") => "Changed how long logs are kept",
        ("PUT", "/api/backups") => "Changed where backups go",
        ("DELETE", "/api/backups") => "Stopped using the backup storage",
        ("POST", "/api/github/manifest") => "Started to connect GitHub",
        ("POST", "/api/github/connect") => "Connected GitHub",
        ("DELETE", "/api/github") => "Disconnected GitHub",

        ("PUT", "/api/assistant") => "Changed the assistant",
        ("DELETE", "/api/assistant") => "Disconnected the assistant",
        ("POST", "/api/assistant/approvals/{id}/confirm") => "Confirmed a request",
        ("POST", "/api/assistant/approvals/{id}/cancel") => "Refused a request",
        ("POST", "/api/assistant/tokens") => "Created an MCP token",
        ("DELETE", "/api/assistant/tokens/{id}") => "Revoked an MCP token",
        ("DELETE", "/api/assistant/conversations/{id}") => "Deleted a conversation",
        // What the assistant does has entries of its own.
        ("POST", "/api/assistant/models")
        | ("POST", "/api/assistant/conversations")
        | ("POST", "/api/assistant/conversations/{id}/messages")
        | ("POST", "/api/assistant/conversations/{id}/stop") => "",
        _ => return None,
    })
}

/// For a route that nobody wrote a sentence for.
fn fallback(method: &Method, route: &str) -> String {
    let route = route.trim_start_matches("/api/");
    let (route, ending) = match route.strip_prefix("apps/{name}/") {
        Some(rest) => (rest, " of {name}"),
        None => (route, ""),
    };
    let words: Vec<_> = route
        .split('/')
        .filter(|part| !part.starts_with('{'))
        .map(|part| part.replace(['-', '_'], " "))
        .collect();
    let what = words.join(", ");
    match method.as_str() {
        "DELETE" => format!("Deleted something in {what}{ending}"),
        "PUT" | "PATCH" => format!("Changed {what}{ending}"),
        _ => format!("Did something in {what}{ending}"),
    }
}

/// Only looks at the route, and never at what was sent, which can be secret.
pub async fn record(
    State(panel): State<Arc<Panel>>,
    matched: MatchedPath,
    params: Result<RawPathParams, RawPathParamsRejection>,
    request: Request,
    next: Next,
) -> Response {
    let (method, route) = (request.method().clone(), matched.as_str());
    let sentence = match sentence(&method, route) {
        Some(sentence) => sentence.to_owned(),
        None if matches!(method, Method::GET | Method::HEAD) => String::new(),
        None => fallback(&method, route),
    };
    if sentence.is_empty() {
        return next.run(request).await;
    }
    let who = request.extensions().get::<Actor>().copied();
    let address = request.extensions().get::<ConnectInfo<SocketAddr>>();
    let address = address.map(|ConnectInfo(peer)| peer.ip());

    let response = next.run(request).await;

    let mut values: Vec<(String, String)> = params
        .iter()
        .flatten()
        .map(|(key, value)| (key.to_owned(), readable(value)))
        .collect();
    if let Some(About(name)) = response.extensions().get() {
        values.push(("name".into(), readable(name)));
    }
    let app = values.iter().find(|(key, _)| key == "name");
    let status = response.status();
    let entry = Entry {
        who: who.unwrap_or(Actor::Person).into(),
        address,
        app: app.map(|(_, name)| name.as_str()),
        text: &fill(&sentence, &values),
        worked: !status.is_client_error() && !status.is_server_error(),
    };
    panel.activity.record(entry).await;
    response
}

fn fill(sentence: &str, values: &[(String, String)]) -> String {
    let mut text = sentence.to_owned();
    for (key, value) in values {
        text = text.replace(&format!("{{{key}}}"), value);
    }
    // Nobody knows its name when it could not be created.
    text.replace("{name}", "an app")
}

fn readable(value: &str) -> String {
    let mut text: String = value
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME)
        .collect();
    if value.chars().count() > MAX_NAME {
        text.push('…');
    }
    text
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    /// The ones that work without a session. They write down what matters by
    /// themselves.
    const PUBLIC: [&str; 6] = [
        "/api/setup",
        "/api/sign-in",
        "/api/github/webhook",
        "/mcp",
        "/api/recovery/look",
        "/api/recovery/start",
    ];

    /// The routes in the source of a file that do more than read, because the
    /// router cannot be asked.
    fn changing(source: &str) -> Vec<(Method, String)> {
        let source = source.split("#[cfg(test)]").next().unwrap_or_default();
        let mut routes = Vec::new();
        for rest in source.split(".route(").skip(1) {
            let mut depth = 1;
            let end = rest.find(|c| {
                depth += i32::from(c == '(') - i32::from(c == ')');
                depth == 0
            });
            let call = &rest[..end.expect("the call ends")];
            let mut parts = call.splitn(3, '"').skip(1);
            let (path, handlers) = (parts.next().unwrap(), parts.next().unwrap());
            for (word, method) in [
                ("post", Method::POST),
                ("any", Method::POST),
                ("put", Method::PUT),
                ("patch", Method::PATCH),
                ("delete", Method::DELETE),
            ] {
                let used = handlers.match_indices(&format!("{word}(")).any(|(at, _)| {
                    let before = handlers[..at].chars().next_back();
                    !before.is_some_and(|c| c.is_alphanumeric() || c == '_')
                });
                if used {
                    routes.push((method, path.to_owned()));
                }
            }
        }
        routes
    }

    #[test]
    fn every_change_has_a_sentence() {
        let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/src/http");
        let mut routes = Vec::new();
        for file in fs::read_dir(folder).unwrap() {
            routes.extend(changing(&fs::read_to_string(file.unwrap().path()).unwrap()));
        }
        for known in [
            (Method::DELETE, "/api/apps/{name}"),
            (Method::PUT, "/api/apps/{name}/backups"),
            (Method::POST, "/api/apps/{name}/backups"),
        ] {
            assert!(routes.contains(&(known.0, known.1.to_owned())));
        }
        let missing: Vec<_> = routes
            .iter()
            .filter(|(_, route)| !PUBLIC.contains(&route.as_str()))
            .filter(|(method, route)| sentence(method, route).is_none())
            .collect();
        assert!(
            missing.is_empty(),
            "Write what these do in `sentence`, in src/http/activity.rs: {missing:?}"
        );
    }

    #[test]
    fn sentences_name_what_they_are_about() {
        let values = [
            ("name".to_owned(), "shop".to_owned()),
            ("domain".to_owned(), "shop.example.com".to_owned()),
        ];
        let route = "/api/apps/{name}/domains/{domain}";
        let removed = sentence(&Method::DELETE, route).unwrap();
        assert_eq!(fill(removed, &values), "Removed shop.example.com from shop");
        let created = sentence(&Method::POST, "/api/apps").unwrap();
        assert_eq!(fill(created, &[]), "Created an app");

        let unknown = fallback(&Method::PUT, "/api/apps/{name}/blue-prints/{id}");
        assert_eq!(fill(&unknown, &values), "Changed blue prints of shop");
        let unknown = fallback(&Method::POST, "/api/assistant/chats/{id}/messages");
        assert_eq!(unknown, "Did something in assistant, chats, messages");
        assert_eq!(readable("a\nb"), "ab");
        assert_eq!(readable(&"a".repeat(500)).chars().count(), MAX_NAME + 1);
    }
}
