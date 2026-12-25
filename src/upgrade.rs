//! Tells about new versions, and asks for one to be installed.
//!
//! The panel has no right to replace itself. It leaves a request in a file, and
//! systemd starts a program that has the right, which reads the request, checks
//! it again, and accepts nothing else. See `install::requested`.

use std::{
    env, fmt,
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::time::{MissedTickBehavior, interval};

use crate::{
    db::now,
    error::{Error, Result},
    install::PREVIOUS_VERSION,
    settings::Sealed,
};

const RELEASES: &str = "https://api.github.com/repos/guimilreu/Plainship/releases";
/// Where the service writes requests. The service file sets it, so without it
/// nobody would read them.
const REQUESTS: &str = "PLAINSHIP_REQUESTS";
pub const REQUEST_FILE: &str = "request";
pub const REPORT_FILE: &str = "report";
/// The directory of the reports, next to the one of the requests. Only root
/// writes there.
const REPORTS: &str = "plainship-upgrade";
const SETTINGS: &str = "upgrades";
const REFRESH: Duration = Duration::from_secs(10 * 60);
const DAY: i64 = 86_400;
const MAX_ANSWER: usize = 2 * 1024 * 1024;
const MAX_NOTES: usize = 10_000;
const MAX_RELEASES: usize = 10;
/// More than any request has.
const MAX_REQUEST: u64 = 64;
const MAX_REPORT: u64 = 64 * 1024;
/// How long until someone reads a request, unless nobody does.
const UNREAD_SECONDS: i64 = 30;
/// The service file gives it half an hour.
const UNFINISHED_SECONDS: i64 = 31 * 60;

/// Three numbers, like `1.1.0`. Test versions are not for this.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version([u32; 3]);

/// All that the panel can ask for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Request {
    Upgrade(Version),
    Revert,
}

/// What became of a request.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Report {
    pub state: ReportState,
    /// Whether it was about going back.
    pub reverts: bool,
    /// The version that is installed.
    pub version: String,
    /// Why it did not work.
    pub error: Option<String>,
    pub at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReportState {
    Active,
    Succeeded,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Release {
    version: String,
    /// What changed, as it was written for GitHub.
    notes: String,
    at: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct Saved {
    check: bool,
    checked_at: Option<i64>,
    error: Option<String>,
    releases: Vec<Release>,
}

impl Default for Saved {
    fn default() -> Self {
        Self {
            check: true,
            checked_at: None,
            error: None,
            releases: Vec::new(),
        }
    }
}

#[derive(Serialize)]
pub struct Status {
    version: &'static str,
    /// Whether the panel can ask for an upgrade.
    managed: bool,
    /// Whether it looks for new versions.
    check: bool,
    checked_at: Option<i64>,
    /// Why the last look did not work.
    error: Option<String>,
    /// The ones after this version, from the newest.
    releases: Vec<Release>,
    /// The version to go back to, if there is one.
    previous: Option<String>,
    report: Option<Report>,
}

impl Version {
    pub fn parse(text: &str) -> Option<Self> {
        let number = |part: &str| {
            let digits = (1..=5).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit());
            digits.then(|| part.parse().ok()).flatten()
        };
        let parts: Option<Vec<u32>> = text.split('.').map(number).collect();
        Some(Self(parts?.try_into().ok()?))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [major, minor, patch] = self.0;
        write!(f, "{major}.{minor}.{patch}")
    }
}

impl Request {
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim_end().split_once(' ') {
            Some(("upgrade", version)) => Version::parse(version).map(Self::Upgrade),
            None if text.trim_end() == "revert" => Some(Self::Revert),
            _ => None,
        }
    }

    /// Takes the request that is in `from`, which someone with fewer rights
    /// controls, to `to`, which nobody else can write. Moving it follows no
    /// links, and after that nobody can put another file in its place.
    pub fn take(from: &Path, to: &Path) -> io::Result<Self> {
        remove_anything(to)?;
        fs::rename(from, to)?;
        let request = Self::read(to);
        remove_anything(to)?;
        request
    }

    fn read(file: &Path) -> io::Result<Self> {
        let invalid = || io::Error::other("That is not a request that Plainship makes.");
        // Opening something else, like a pipe or a device, can already do harm.
        let found = fs::symlink_metadata(file)?;
        if !found.is_file() || found.len() > MAX_REQUEST {
            return Err(invalid());
        }
        let mut text = String::new();
        File::open(file)?
            .take(MAX_REQUEST)
            .read_to_string(&mut text)
            .map_err(|_| invalid())?;
        Self::parse(&text).ok_or_else(invalid)
    }
}

impl fmt::Display for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Upgrade(version) => write!(f, "upgrade {version}"),
            Self::Revert => f.write_str("revert"),
        }
    }
}

fn remove_anything(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(found) if found.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

#[derive(Clone)]
pub struct Upgrades(Arc<Inner>);

struct Inner {
    sealed: Sealed,
    http: Client,
    releases: String,
    /// Where requests go, when someone reads them.
    requests: Option<PathBuf>,
}

impl Upgrades {
    pub fn new(sealed: Sealed) -> Result<Self> {
        let http = Client::builder()
            // GitHub requires a name. Neither the version nor anything else
            // about this server is its business.
            .user_agent("plainship")
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|err| Error::Internal(err.to_string()))?;
        Ok(Self(Arc::new(Inner {
            sealed,
            http,
            // The tests have their own GitHub.
            releases: env::var("PLAINSHIP_RELEASES_API").unwrap_or_else(|_| RELEASES.to_owned()),
            requests: env::var_os(REQUESTS).map(PathBuf::from),
        })))
    }

    async fn saved(&self) -> Result<Saved> {
        Ok(self.0.sealed.get(SETTINGS).await?.unwrap_or_default())
    }

    pub async fn status(&self) -> Result<Status> {
        let saved = self.saved().await?;
        let previous = fs::read_to_string(PREVIOUS_VERSION).ok();
        Ok(Status {
            version: env!("CARGO_PKG_VERSION"),
            managed: self.0.requests.is_some(),
            check: saved.check,
            checked_at: saved.checked_at,
            error: saved.error,
            releases: newer(saved.releases, env!("CARGO_PKG_VERSION")),
            previous: previous
                .and_then(|text| Version::parse(text.trim()))
                .map(|version| version.to_string()),
            report: self.report(),
        })
    }

    pub async fn set_check(&self, check: bool) -> Result<()> {
        let mut saved = self.saved().await?;
        saved.check = check;
        self.0.sealed.set(SETTINGS, &saved).await?;
        self.look_if_due().await
    }

    /// Leaves a request for the program that can install versions.
    pub async fn request(&self, request: Request) -> Result<()> {
        let Some(dir) = &self.0.requests else {
            return Err(Error::Conflict(
                "This panel does not run as a service, so it cannot replace itself.".into(),
            ));
        };
        let status = self.status().await?;
        if status
            .report
            .is_some_and(|report| report.state == ReportState::Active)
        {
            return Err(Error::Conflict(
                "Another version is being installed right now.".into(),
            ));
        }
        let known = match request {
            Request::Upgrade(version) => {
                let version = version.to_string();
                status.releases.iter().any(|r| r.version == version)
            }
            Request::Revert => status.previous.is_some(),
        };
        if !known {
            return Err(Error::NotFound(
                "Plainship does not know that version. Reload the page and choose again.".into(),
            ));
        }
        let write = || {
            // Whoever reads it finds all of it or nothing.
            let next = dir.join("request.next");
            remove_anything(&next)?;
            let mut file = File::options()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&next)?;
            writeln!(file, "{request}")?;
            // What came of the one before is not about this one.
            fs::rename(next, dir.join(REQUEST_FILE))
        };
        write().map_err(|err| Error::Internal(format!("Could not ask for it: {err}")))
    }

    /// What became of the last request since the server started.
    fn report(&self) -> Option<Report> {
        let dir = self.0.requests.as_ref()?;
        let failed = |at, error: &str| Report {
            state: ReportState::Failed,
            reverts: false,
            version: env!("CARGO_PKG_VERSION").into(),
            error: Some(error.into()),
            at,
        };
        if let Ok(request) = fs::symlink_metadata(dir.join(REQUEST_FILE)) {
            let at = request
                .modified()
                .ok()
                .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |at| at.as_secs() as i64);
            if now() - at > UNREAD_SECONDS {
                return Some(failed(
                    at,
                    "Nothing on the server answered. Run `sudo plainship install` there to \
                     repair the service, and try again.",
                ));
            }
            return Some(Report {
                state: ReportState::Active,
                error: None,
                ..failed(at, "")
            });
        }
        let mut text = String::new();
        File::open(reports(dir).join(REPORT_FILE))
            .ok()?
            .take(MAX_REPORT)
            .read_to_string(&mut text)
            .ok()?;
        let report: Report = serde_json::from_str(&text).ok()?;
        if report.state == ReportState::Active && now() - report.at > UNFINISHED_SECONDS {
            return Some(failed(
                report.at,
                "It took too long and was stopped. The server has more details, in \
                 `journalctl -u plainship-upgrade`.",
            ));
        }
        Some(report)
    }

    /// Looks for new versions once a day, for as long as the panel runs.
    pub async fn watch(self) {
        let mut refresh = interval(REFRESH);
        refresh.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            refresh.tick().await;
            if let Err(err) = self.look_if_due().await {
                eprintln!("error: could not look for new versions: {err}");
            }
        }
    }

    async fn look_if_due(&self) -> Result<()> {
        let mut saved = self.saved().await?;
        let is_recent = |at: i64| (0..DAY).contains(&(now() - at));
        if !saved.check || saved.checked_at.is_some_and(is_recent) {
            return Ok(());
        }
        // Written down before it is known how it ends, because a panel that
        // starts again and again must not ask every time.
        saved.checked_at = Some(now());
        self.0.sealed.set(SETTINGS, &saved).await?;
        let found = self.look().await;
        // Someone may have turned it off in the meantime.
        let mut saved = self.saved().await?;
        match found {
            Ok(releases) => (saved.releases, saved.error) = (releases, None),
            Err(err) => saved.error = Some(err),
        }
        self.0.sealed.set(SETTINGS, &saved).await
    }

    async fn look(&self) -> Result<Vec<Release>, String> {
        let request = self.0.http.get(format!("{}?per_page=30", self.0.releases));
        let response = request
            .header("accept", "application/vnd.github+json")
            .send()
            .await
            .and_then(reqwest::Response::error_for_status);
        let mut response =
            response.map_err(|err| format!("GitHub did not answer: {}", err.without_url()))?;
        let mut text = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|err| err.to_string())? {
            text.extend_from_slice(&chunk);
            if text.len() > MAX_ANSWER {
                return Err("The answer of GitHub is too long.".into());
            }
        }
        parse(&text).ok_or_else(|| "The answer of GitHub makes no sense.".into())
    }
}

/// Where the reports are, when requests go to `requests`.
pub fn reports(requests: &Path) -> PathBuf {
    requests.with_file_name(REPORTS)
}

fn parse(answer: &[u8]) -> Option<Vec<Release>> {
    #[derive(Deserialize)]
    struct Found {
        tag_name: String,
        body: Option<String>,
        #[serde(default)]
        draft: bool,
        #[serde(default)]
        prerelease: bool,
        published_at: Option<String>,
    }
    let found: Vec<Found> = serde_json::from_slice(answer).ok()?;
    let releases = found.into_iter().filter(|r| !r.draft && !r.prerelease);
    let releases = releases.filter_map(|release| {
        let version = release.tag_name.strip_prefix('v')?;
        let mut notes = release.body.unwrap_or_default();
        notes.truncate(notes.floor_char_boundary(MAX_NOTES));
        Some(Release {
            version: Version::parse(version)?.to_string(),
            notes,
            at: release.published_at.unwrap_or_default(),
        })
    });
    Some(releases.collect())
}

fn newer(releases: Vec<Release>, than: &str) -> Vec<Release> {
    let version = |release: &Release| Version::parse(&release.version);
    let mut releases = releases;
    releases.retain(|release| version(release) > Version::parse(than));
    releases.sort_by_key(|release| std::cmp::Reverse(version(release)));
    releases.truncate(MAX_RELEASES);
    releases
}

#[cfg(test)]
mod tests {
    use std::os::unix::{fs::symlink, net::UnixListener};

    use super::*;

    #[test]
    fn only_two_requests_exist() {
        let version = |text| Version::parse(text).unwrap();
        for (text, expected) in [
            ("upgrade 1.2.3\n", Request::Upgrade(version("1.2.3"))),
            ("revert\n", Request::Revert),
            ("revert", Request::Revert),
        ] {
            assert_eq!(Request::parse(text), Some(expected));
            let written = expected.to_string();
            assert_eq!(Request::parse(&written), Some(expected));
        }
        for text in [
            "",
            "install",
            "upgrade",
            "upgrade ",
            "upgrade latest",
            "upgrade v1.2.3",
            "upgrade 1.2",
            "upgrade 1.2.3.4",
            "upgrade 1.2.3 4",
            "upgrade  1.2.3",
            "upgrade 1.2.+3",
            "upgrade 1.2.-3",
            "upgrade 1.2.123456",
            "upgrade 1.2.3-beta",
            "upgrade ../../1.2.3",
            "upgrade 1.2.3\nrevert",
            "revert now",
            " revert",
            "revert\nupgrade 1.2.3",
        ] {
            assert_eq!(Request::parse(text), None, "{text:?}");
        }
        assert!(version("1.10.0") > version("1.9.9"));
    }

    #[test]
    fn a_request_is_a_small_file_and_nothing_else() {
        let dir = env::temp_dir().join(format!("plainship-request-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let (from, to) = (dir.join("request"), dir.join("taken"));
        let secret = dir.join("secret");
        fs::write(&secret, "revert\n").unwrap();

        fs::write(&from, "revert\n").unwrap();
        assert_eq!(Request::take(&from, &to).unwrap(), Request::Revert);
        assert!(!from.exists() && !to.exists());
        assert!(Request::take(&from, &to).is_err());

        // Even when what it leads to has the right words.
        symlink(&secret, &from).unwrap();
        assert!(Request::take(&from, &to).is_err());
        assert!(fs::symlink_metadata(&from).is_err());
        assert_eq!(fs::read_to_string(&secret).unwrap(), "revert\n");

        // One left by an attempt that was interrupted.
        symlink(&secret, &to).unwrap();
        fs::write(&from, "upgrade 1.2.3").unwrap();
        assert!(Request::take(&from, &to).is_ok());
        assert_eq!(fs::read_to_string(&secret).unwrap(), "revert\n");

        fs::create_dir(&from).unwrap();
        fs::write(from.join("request"), "revert\n").unwrap();
        assert!(Request::take(&from, &to).is_err());
        assert!(!to.exists());

        fs::write(&from, format!("revert{}", " ".repeat(100))).unwrap();
        assert!(Request::take(&from, &to).is_err());
        fs::write(&from, [0xff, 0xfe]).unwrap();
        assert!(Request::take(&from, &to).is_err());

        let _socket = UnixListener::bind(&from).unwrap();
        assert!(Request::take(&from, &to).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_finished_versions_after_this_one_are_news() {
        let answer = br#"[
            {"tag_name": "v1.10.0", "body": "- Faster", "published_at": "2027-01-02T00:00:00Z"},
            {"tag_name": "v2.0.0-beta.1", "body": "", "prerelease": true},
            {"tag_name": "v3.0.0", "draft": true},
            {"tag_name": "v1.11.0", "body": null},
            {"tag_name": "v1.9.0"}, {"tag_name": "v1.8.0"}, {"tag_name": "nightly"}
        ]"#;
        let releases = newer(parse(answer).unwrap(), "1.9.0");
        let versions: Vec<_> = releases.iter().map(|r| r.version.as_str()).collect();
        assert_eq!(versions, ["1.11.0", "1.10.0"]);
        assert_eq!(releases[1].notes, "- Faster");
        assert!(parse(b"{\"message\": \"rate limit\"}").is_none());
    }
}
