//! The connection to GitHub. Each server registers a GitHub App of its own, so
//! no third party ever holds access to anyone's code.

use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::body::Bytes;
use futures_util::{Stream, TryStreamExt};
use hmac::{Hmac, KeyInit, Mac};
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode, Url};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::Sha256;
use tokio::time::sleep;

use crate::{
    auth,
    db::now,
    error::{Error, Result},
    settings::Sealed,
};

const API: &str = "https://api.github.com";
const REGISTRATION: &str = "github";
const PAGE: usize = 100;
const MAX_PAGES: usize = 10;
/// How many times to look for GitHub before saying that it is not there.
const TRIES: usize = 3;

#[derive(Clone)]
pub struct GitHub(Arc<Inner>);

struct Inner {
    settings: Sealed,
    http: Client,
    api: String,
    /// Proves that the answer from GitHub belongs to a question from here.
    state: Mutex<Option<String>>,
    /// Access tokens by installation, with when they expire.
    tokens: Mutex<HashMap<i64, (String, i64)>>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Registration {
    id: i64,
    slug: String,
    html_url: String,
    pem: String,
    webhook_secret: String,
}

#[derive(Serialize)]
pub struct Connection {
    pub name: String,
    pub url: String,
}

#[derive(Serialize)]
pub struct Manifest {
    pub manifest: String,
    pub state: String,
}

#[derive(Serialize)]
pub struct Repository {
    pub name: String,
    pub private: bool,
    pub branch: String,
    pub installation_id: i64,
    pub pushed_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Commit {
    pub sha: String,
    pub message: String,
}

/// Which code, and how to get access to it.
#[derive(Debug, Clone)]
pub struct Repo {
    pub name: String,
    /// Whether the app of this server on GitHub gives access to it. A public
    /// repository does not need that.
    pub connected: bool,
}

#[derive(Debug, Deserialize)]
pub struct Push {
    #[serde(rename = "ref")]
    reference: String,
    #[serde(default)]
    deleted: bool,
    repository: PushRepository,
}

#[derive(Debug, Deserialize)]
struct PushRepository {
    full_name: String,
}

impl Push {
    /// The repository and branch that changed, unless the branch is gone.
    pub fn target(&self) -> Option<(&str, &str)> {
        let branch = self.reference.strip_prefix("refs/heads/")?;
        (!self.deleted).then_some((&self.repository.full_name, branch))
    }
}

impl GitHub {
    pub fn new(settings: Sealed) -> Result<Self> {
        let http = Client::builder()
            // GitHub requires a name, and this one says nothing about whose
            // server it is.
            .user_agent("deploy-panel")
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(60))
            .build()
            .map_err(|err| Error::Internal(err.to_string()))?;
        // The tests have their own GitHub.
        let api = std::env::var("PLAINSHIP_GITHUB_API").unwrap_or_else(|_| API.to_owned());
        Ok(Self(Arc::new(Inner {
            settings,
            http,
            api,
            state: Mutex::default(),
            tokens: Mutex::default(),
        })))
    }

    async fn registration(&self) -> Result<Option<Registration>> {
        self.0.settings.get(REGISTRATION).await
    }

    pub async fn connection(&self) -> Result<Option<Connection>> {
        Ok(self.registration().await?.map(|app| Connection {
            name: app.slug,
            url: app.html_url,
        }))
    }

    /// What GitHub needs to create the app of this server.
    pub fn manifest(&self, domain: &str) -> Result<Manifest> {
        let state = auth::token()?;
        *self.0.state.lock().unwrap() = Some(state.clone());
        let page = format!("https://{domain}/github");
        // GitHub limits the name to 34 characters, and it must be unique.
        let name: String = format!("Plainship {domain}").chars().take(34).collect();
        let manifest = json!({
            "name": name,
            "url": format!("https://{domain}"),
            "hook_attributes": {
                "url": webhook(domain),
                "active": true,
            },
            "redirect_url": page,
            "setup_url": page,
            "public": false,
            "default_permissions": { "contents": "read", "metadata": "read" },
            "default_events": ["push"],
        });
        Ok(Manifest {
            manifest: manifest.to_string(),
            state,
        })
    }

    /// Finishes the registration, and returns where to choose repositories.
    pub async fn connect(&self, code: &str, state: &str) -> Result<String> {
        // A wrong one must not end a registration that is still going on.
        let started = |expected: &mut String| auth::same(expected, state);
        if self.0.state.lock().unwrap().take_if(started).is_none() {
            return Err(expired());
        }
        let url = self.url(&["app-manifests", code, "conversions"])?;
        let app: Registration = match self.send(self.0.http.post(url)).await {
            Err(Error::NotFound(_)) => return Err(expired()),
            answer => answer?,
        };
        self.0.settings.set(REGISTRATION, &app).await?;
        self.0.tokens.lock().unwrap().clear();
        Ok(format!("{}/installations/new", app.html_url))
    }

    pub async fn disconnect(&self) -> Result<()> {
        *self.0.state.lock().unwrap() = None;
        self.0.tokens.lock().unwrap().clear();
        self.0.settings.remove(REGISTRATION).await
    }

    /// Every repository that the app of this server can read.
    pub async fn repositories(&self) -> Result<Vec<Repository>> {
        #[derive(Deserialize)]
        struct Installation {
            id: i64,
        }
        #[derive(Deserialize)]
        struct Page {
            repositories: Vec<Found>,
        }
        #[derive(Deserialize)]
        struct Found {
            full_name: String,
            private: bool,
            default_branch: String,
            pushed_at: Option<String>,
        }
        let app = self.registration().await?.ok_or_else(not_connected)?;
        let request = self.0.http.get(self.url(&["app", "installations"])?);
        let request = request.bearer_auth(app.token()?);
        let installations: Vec<Installation> = self.send(request).await?;
        let mut repositories = Vec::new();
        for Installation { id } in installations {
            for page in 1..=MAX_PAGES {
                let mut url = self.url(&["installation", "repositories"])?;
                url.query_pairs_mut()
                    .append_pair("per_page", &PAGE.to_string())
                    .append_pair("page", &page.to_string());
                let request = self.0.http.get(url).bearer_auth(self.access(id).await?);
                let found = self.send::<Page>(request).await?.repositories;
                let last = found.len() < PAGE;
                repositories.extend(found.into_iter().map(|repo| Repository {
                    name: repo.full_name,
                    private: repo.private,
                    branch: repo.default_branch,
                    installation_id: id,
                    pushed_at: repo.pushed_at,
                }));
                if last {
                    break;
                }
            }
        }
        // RFC 3339 in UTC sorts as text.
        repositories.sort_by(|a, b| b.pushed_at.cmp(&a.pushed_at));
        Ok(repositories)
    }

    pub async fn default_branch(&self, repo: &Repo) -> Result<String> {
        #[derive(Deserialize)]
        struct Details {
            default_branch: String,
        }
        let details: Details = self.send(self.request(repo, &[]).await?).await?;
        Ok(details.default_branch)
    }

    /// What a repository is called now. GitHub also finds it by an old name.
    pub async fn current_name(&self, repo: &Repo) -> Result<String> {
        #[derive(Deserialize)]
        struct Details {
            full_name: String,
        }
        let details: Details = self.send(self.request(repo, &[]).await?).await?;
        Ok(details.full_name)
    }

    /// Tells GitHub that the panel has another domain, so that it hears about
    /// pushes there.
    pub async fn move_to(&self, domain: &str) -> Result<()> {
        let Some(app) = self.registration().await? else {
            return Ok(());
        };
        let request = self.0.http.patch(self.url(&["app", "hook", "config"])?);
        let request = request
            .bearer_auth(app.token()?)
            .json(&json!({ "url": webhook(domain) }));
        self.send::<Value>(request).await.map(|_| ())
    }

    /// The last commit of a branch.
    pub async fn head(&self, repo: &Repo, branch: &str) -> Result<Commit> {
        let reference = format!("heads/{branch}");
        let request = self.request(repo, &["commits", &reference]).await?;
        let response = deliver(request).await?;
        // What GitHub says when the repository exists and the branch does not.
        if response.status() == StatusCode::UNPROCESSABLE_ENTITY {
            return Err(Error::NotFound(format!(
                "{} has no branch called {branch}.",
                repo.name
            )));
        }
        let found: Value = self.read(response).await?;
        let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
        let sha = text(&found["sha"]);
        if sha.is_empty() || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(Error::Internal("GitHub sent an unexpected answer.".into()));
        }
        let message = text(&found["commit"]["message"]);
        Ok(Commit {
            sha,
            message: message.lines().next().unwrap_or_default().to_owned(),
        })
    }

    /// The code of a commit, as a compressed tar.
    pub async fn code(
        &self,
        repo: &Repo,
        sha: &str,
    ) -> Result<impl Stream<Item = io::Result<Bytes>> + Send + use<>> {
        let request = self.request(repo, &["tarball", sha]).await?;
        let response = self.check(deliver(request).await?).await?;
        Ok(response.bytes_stream().map_err(io::Error::other))
    }

    /// Whether a message really comes from the app of this server on GitHub.
    pub async fn is_authentic(&self, signature: &str, body: &[u8]) -> Result<bool> {
        let Some(app) = self.registration().await? else {
            return Ok(false);
        };
        Ok(is_signed(&app.webhook_secret, signature, body))
    }

    fn url(&self, path: &[&str]) -> Result<Url> {
        let mut url = Url::parse(&self.0.api).map_err(|err| Error::Internal(err.to_string()))?;
        // Each part is encoded, so none can change which endpoint this is.
        url.path_segments_mut()
            .map_err(|()| Error::Internal("The address of GitHub is not valid.".into()))?
            .pop_if_empty()
            .extend(path);
        Ok(url)
    }

    async fn request(&self, repo: &Repo, path: &[&str]) -> Result<RequestBuilder> {
        let (owner, name) = repo.name.split_once('/').unwrap_or_default();
        let path = [&["repos", owner, name], path].concat();
        let request = self.0.http.request(Method::GET, self.url(&path)?);
        if !repo.connected {
            return Ok(request);
        }
        #[derive(Deserialize)]
        struct Installation {
            id: i64,
        }
        // Asked every time, because it changes when someone connects GitHub or
        // installs the app again.
        let app = self.registration().await?.ok_or_else(not_connected)?;
        let url = self.url(&["repos", owner, name, "installation"])?;
        let found = self.0.http.get(url).bearer_auth(app.token()?);
        let Installation { id } = self.send(found).await?;
        Ok(request.bearer_auth(self.access(id).await?))
    }

    /// A token for the repositories of one installation. They last an hour.
    async fn access(&self, installation_id: i64) -> Result<String> {
        #[derive(Deserialize)]
        struct Access {
            token: String,
        }
        let known = self.0.tokens.lock().unwrap().get(&installation_id).cloned();
        if let Some((token, expires)) = known
            && expires > now()
        {
            return Ok(token);
        }
        let app = self.registration().await?.ok_or_else(not_connected)?;
        let id = installation_id.to_string();
        let url = self.url(&["app", "installations", &id, "access_tokens"])?;
        let request = self.0.http.post(url).bearer_auth(app.token()?);
        let Access { token } = self.send(request).await?;
        let entry = (token.clone(), now() + 50 * 60);
        self.0.tokens.lock().unwrap().insert(installation_id, entry);
        Ok(token)
    }

    async fn send<T: DeserializeOwned>(&self, request: RequestBuilder) -> Result<T> {
        self.read(deliver(request).await?).await
    }

    async fn read<T: DeserializeOwned>(&self, response: Response) -> Result<T> {
        self.check(response)
            .await?
            .json()
            .await
            .map_err(|_| Error::Internal("GitHub sent an unexpected answer.".into()))
    }

    async fn check(&self, response: Response) -> Result<Response> {
        let limited = response
            .headers()
            .get("x-ratelimit-remaining")
            .is_some_and(|left| left == "0");
        match response.status() {
            status if status.is_success() => Ok(response),
            StatusCode::NOT_FOUND => Err(Error::NotFound(
                "GitHub does not know this repository or branch, or Plainship has no access to it."
                    .into(),
            )),
            StatusCode::FORBIDDEN | StatusCode::TOO_MANY_REQUESTS if limited => {
                Err(Error::Internal(
                    "GitHub is limiting requests from this server. Connect GitHub in Settings to \
                     get a higher limit, or try again in an hour."
                        .into(),
                ))
            }
            StatusCode::UNAUTHORIZED => Err(Error::Internal(
                "GitHub refused the access of Plainship. Connect GitHub again in Settings.".into(),
            )),
            status => Err(Error::Internal(format!("GitHub answered {status}."))),
        }
    }
}

impl Registration {
    /// Proves to GitHub that this is the app. Valid for a few minutes.
    fn token(&self) -> Result<String> {
        let unusable = |_| {
            Error::Internal(
                "The key of the GitHub app cannot be used. Connect GitHub again.".into(),
            )
        };
        let key = jsonwebtoken::EncodingKey::from_rsa_pem(self.pem.as_bytes()).map_err(unusable)?;
        let claims = json!({ "iat": now() - 60, "exp": now() + 9 * 60, "iss": self.id });
        let header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
        jsonwebtoken::encode(&header, &claims, &key).map_err(unusable)
    }
}

/// Where GitHub tells about pushes.
fn webhook(domain: &str) -> String {
    format!("https://{domain}/api/github/webhook")
}

fn is_signed(secret: &str, signature: &str, body: &[u8]) -> bool {
    let Some(signature) = signature.strip_prefix("sha256=").and_then(decode_hex) else {
        return false;
    };
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else {
        return false;
    };
    mac.update(body);
    mac.verify_slice(&signature).is_ok()
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    let digit = |byte: &u8| char::from(*byte).to_digit(16);
    let (pairs, rest) = text.as_bytes().as_chunks::<2>();
    let bytes = pairs
        .iter()
        .map(|[high, low]| u8::try_from(digit(high)? * 16 + digit(low)?).ok())
        .collect::<Option<_>>()?;
    rest.is_empty().then_some(bytes)
}

/// Tries again when there was no connection, because losing one answer about the
/// name of GitHub is enough for that. GitHub did not receive anything then, so
/// nothing happens twice.
async fn deliver(request: RequestBuilder) -> Result<Response> {
    for _ in 1..TRIES {
        let Some(again) = request.try_clone() else {
            break;
        };
        match again.send().await {
            Err(err) if err.is_connect() => sleep(Duration::from_secs(1)).await,
            result => return result.map_err(unreachable),
        }
    }
    request.send().await.map_err(unreachable)
}

fn unreachable(err: reqwest::Error) -> Error {
    // The first ones only say which library noticed.
    let mut cause: &dyn std::error::Error = &err;
    while let Some(source) = cause.source() {
        cause = source;
    }
    eprintln!("error: GitHub cannot be reached: {cause}");
    Error::Internal("GitHub cannot be reached from this server.".into())
}

fn expired() -> Error {
    Error::Invalid("This link from GitHub has expired. Start again in Settings.".into())
}

fn not_connected() -> Error {
    Error::Conflict("Connect GitHub in Settings first.".into())
}

/// Accepts `owner/name`, or the address of the repository.
pub fn normalize_repo(text: &str) -> Result<String> {
    let text = text.trim().trim_end_matches('/');
    let text = text
        .strip_prefix("https://")
        .or_else(|| text.strip_prefix("http://"))
        .unwrap_or(text);
    let text = text.strip_prefix("github.com/").unwrap_or(text);
    let text = text.strip_suffix(".git").unwrap_or(text);
    let valid = |part: &str| {
        (1..=100).contains(&part.len())
            && !part.starts_with('.')
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    };
    match text.split_once('/') {
        Some((owner, name)) if valid(owner) && valid(name) => Ok(text.to_owned()),
        _ => Err(Error::Invalid(
            "Enter a GitHub repository, like owner/name.".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread,
    };

    use super::*;

    #[tokio::test]
    async fn github_can_be_away_for_a_moment() {
        // Nobody listens there at first.
        let addr = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let request = Client::new().get(format!("http://{addr}"));
        let server = thread::spawn(move || {
            thread::sleep(Duration::from_millis(300));
            let (mut visitor, _) = TcpListener::bind(addr).unwrap().accept().unwrap();
            // Closing without reading it all would end the connection too soon.
            assert!(visitor.read(&mut [0; 4096]).unwrap() > 0);
            visitor
                .write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
                .unwrap();
        });
        assert_eq!(
            deliver(request).await.unwrap().status(),
            StatusCode::NO_CONTENT
        );
        server.join().unwrap();
    }

    #[test]
    fn repositories_are_recognized_and_nothing_else() {
        for input in [
            "acme/shop",
            " https://github.com/acme/shop ",
            "https://github.com/acme/shop.git",
            "github.com/acme/shop/",
        ] {
            assert_eq!(normalize_repo(input).unwrap(), "acme/shop", "{input}");
        }
        for input in [
            "",
            "shop",
            "acme/",
            "acme/../secrets",
            "acme/shop/tree/main",
            "https://example.com/acme/shop",
            "acme/sh op",
        ] {
            assert!(normalize_repo(input).is_err(), "{input}");
        }
    }

    #[test]
    fn only_signed_messages_are_authentic() {
        // The example in GitHub's documentation.
        let (secret, body) = ("It's a Secret to Everybody", b"Hello, World!");
        let signature = "sha256=757107ea0eb2509fc211221cce984b8a37570b6d7586c22c46f4379c8b043e17";
        assert!(is_signed(secret, signature, body));
        assert!(!is_signed(secret, signature, b"Hello, World?"));
        assert!(!is_signed("another secret", signature, body));
        for signature in ["", "sha256=", "sha256=75", "sha256=zz", "sha1=757107"] {
            assert!(!is_signed(secret, signature, body), "{signature}");
        }
    }

    #[test]
    fn a_push_names_a_branch_that_still_exists() {
        let push = |reference: &str, deleted: bool| -> Push {
            let repository = json!({ "full_name": "acme/shop" });
            let push = json!({ "ref": reference, "deleted": deleted, "repository": repository });
            serde_json::from_value(push).unwrap()
        };
        let target = |reference, deleted| {
            push(reference, deleted)
                .target()
                .map(|(repo, branch)| format!("{repo} {branch}"))
        };
        assert_eq!(
            target("refs/heads/feat/x", false).unwrap(),
            "acme/shop feat/x"
        );
        assert_eq!(target("refs/heads/main", true), None);
        assert_eq!(target("refs/tags/v1", false), None);
    }
}
