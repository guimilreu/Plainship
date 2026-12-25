//! Installs this binary as a service, and replaces an earlier version in a way
//! that can be reverted.
//!
//! An upgrade only downloads the new version, which then installs itself. So
//! the steps are always the ones that the new version needs.

use std::{
    env, fs, io,
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use flate2::read::GzDecoder;
use reqwest::Client;
use tokio::signal::unix::{SignalKind, signal};

use crate::{
    auth::{self, SETUP_FILE},
    db::{self, now, remove},
    upgrade::{REPORT_FILE, REQUEST_FILE, Report, ReportState, Request, Version, reports},
};

pub const DATA: &str = "/var/lib/plainship";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const BINARY: &str = "/usr/local/bin/plainship";
const UNIT: &str = "/etc/systemd/system/plainship.service";
/// Where the panel asks for another version, as `UNIT` says.
const REQUESTS: &str = "/run/plainship";
/// What starts `requested`, and with which rights.
const UPGRADE_UNITS: [(&str, &str); 2] = [
    (
        "/etc/systemd/system/plainship-upgrade.path",
        include_str!("plainship-upgrade.path"),
    ),
    (
        "/etc/systemd/system/plainship-upgrade.service",
        include_str!("plainship-upgrade.service"),
    ),
];
const APPARMOR: &str = "/etc/apparmor.d/plainship-builder";
/// For downloads and the previous version. Only root can write here, because
/// root runs what is inside.
const LIBRARY: &str = "/usr/local/lib/plainship";
/// Tells the panel, which cannot look in there, which version it can go back to.
pub const PREVIOUS_VERSION: &str = "/usr/local/lib/plainship.previous";
const USER: &str = "plainship";
const RELEASES: &str = "https://github.com/guimilreu/Plainship/releases";

/// What is kept of the version before an upgrade.
struct Previous {
    binary: PathBuf,
    unit: PathBuf,
    state: PathBuf,
}

impl Previous {
    fn new() -> Self {
        let library = Path::new(LIBRARY);
        Self {
            binary: library.join("previous"),
            unit: library.join("previous.service"),
            state: library.join("previous.db"),
        }
    }

    async fn keep(&self) -> io::Result<()> {
        create_library()?;
        fs::copy(BINARY, &self.binary)?;
        fs::copy(UNIT, &self.unit)?;
        remove(&self.state)?;
        db::copy(&state(), &self.state).await?;
        let version = version_of(&self.binary).unwrap_or_default();
        fs::write(PREVIOUS_VERSION, format!("{version}\n"))?;
        fs::set_permissions(PREVIOUS_VERSION, fs::Permissions::from_mode(0o644))
    }

    fn is_whole(&self) -> bool {
        [&self.binary, &self.unit, &self.state]
            .into_iter()
            .all(|file| file.metadata().is_ok_and(|file| file.len() > 0))
    }

    fn forget(&self) -> io::Result<()> {
        [
            Path::new(PREVIOUS_VERSION),
            &self.binary,
            &self.unit,
            &self.state,
        ]
        .into_iter()
        .try_for_each(remove)
    }
}

/// Installs or upgrades to this version, and starts it.
pub async fn install() -> io::Result<()> {
    let _lock = prepare()?;
    if !succeeds("getent", &["group", "docker"]) {
        return Err(io::Error::other(
            "Docker is not installed, or it has no docker group. See https://docs.docker.com/engine/install/",
        ));
    }
    if !succeeds("id", &[USER]) {
        run(
            "useradd",
            &[
                "--system",
                "--user-group",
                "--home-dir",
                DATA,
                "--no-create-home",
                "--shell",
                "/usr/sbin/nologin",
                USER,
            ],
        )?;
    }

    let installed = Path::new(UNIT).exists().then(installed_version).flatten();
    let previous = Previous::new();
    // Installing the same version again repairs it, and the one before stays.
    // Both programs are asked in the same way, because tests change the version
    // of a finished one, where a comparison with a constant would not notice.
    let is_upgrade = installed.is_some() && installed != version_of(&env::current_exe()?);
    if installed.is_some() {
        run("systemctl", &["stop", "plainship"])?;
    }
    if is_upgrade && let Err(err) = previous.keep().await {
        run("systemctl", &["start", "plainship"])?;
        // Half of one version and half of another is nothing to go back to.
        previous.forget()?;
        return Err(err);
    }

    let result = put_in_place().and_then(|()| start());
    match (result, installed) {
        (Ok(()), Some(before)) if is_upgrade => {
            println!("Plainship went from {before} to {VERSION}.");
            println!("To go back, run: sudo plainship revert");
            Ok(())
        }
        (Ok(()), Some(_)) => {
            println!("Plainship {VERSION} is running.");
            Ok(())
        }
        (Ok(()), None) => {
            greet();
            Ok(())
        }
        (Err(err), Some(before)) if is_upgrade => {
            go_back(&previous).await?;
            Err(io::Error::other(format!(
                "Plainship {VERSION} did not start, so {before} is running again. {err}"
            )))
        }
        (Err(err), _) => Err(err),
    }
}

/// Downloads a version, the latest one by default, and lets it install itself.
pub async fn upgrade(version: Option<&str>) -> io::Result<()> {
    let lock = prepare()?;
    let version = version.map(|version| version.trim_start_matches('v'));
    let is_valid = |version: &str| {
        let allowed = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-');
        !version.is_empty() && version.chars().all(allowed)
    };
    if version.is_some_and(|version| !is_valid(version)) {
        return Err(io::Error::other("That is not a version, like 1.0.0."));
    }
    let base = env::var("PLAINSHIP_RELEASES").unwrap_or_else(|_| RELEASES.to_owned());
    let base = match version {
        Some(version) => format!("{base}/download/v{version}"),
        None => format!("{base}/latest/download"),
    };
    let archive = format!("plainship-{}-unknown-linux-musl.tar.gz", env::consts::ARCH);

    let client = Client::builder()
        .user_agent("plainship")
        // Not even when the answer is to look somewhere else.
        .https_only(base.starts_with("https://"))
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(600))
        .build()
        .map_err(io::Error::other)?;
    let sums = download(&client, &format!("{base}/SHA256SUMS")).await?;
    let content = download(&client, &format!("{base}/{archive}")).await?;
    if !is_listed(&String::from_utf8_lossy(&sums), &archive, &content) {
        return Err(io::Error::other(
            "The download is damaged, so nothing was changed. Try again.",
        ));
    }

    create_library()?;
    let next = Path::new(LIBRARY).join("next");
    remove(&next)?;
    unpack(&content, &next)?;
    let found = version_of(&next)
        .ok_or_else(|| io::Error::other("The new version does not run on this server."))?;
    if Some(&found) == installed_version().as_ref() {
        remove(&next)?;
        println!("Plainship {found} is already installed.");
        return Ok(());
    }
    println!("Installing Plainship {found}.");
    drop(lock);
    let output = Command::new(&next)
        .arg("install")
        .stdout(Stdio::inherit())
        .output()?;
    remove(&next)?;
    if output.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&output.stderr);
    let said = said.trim();
    Err(io::Error::other(match said.strip_prefix("error: ") {
        Some(reason) => reason,
        None if said.is_empty() => "The upgrade was not finished.",
        None => said,
    }))
}

/// Does what the panel asked for, which runs with fewer rights than this. What
/// it wrote is only a wish: this decides again if it is a good one.
pub async fn requested() -> io::Result<()> {
    if !is_root() {
        return Err(io::Error::other("Only the service starts this."));
    }
    let requests = Path::new(REQUESTS);
    let reports = reports(requests);
    // How it went the last time is not an answer to this one.
    remove(&reports.join(REPORT_FILE))?;
    let request = Request::take(&requests.join(REQUEST_FILE), &reports.join(REQUEST_FILE))?;
    let report = |state, error| {
        let report = Report {
            state,
            reverts: request == Request::Revert,
            version: installed_version().unwrap_or_default(),
            error,
            at: now(),
        };
        write_report(&reports, &report)
    };
    report(ReportState::Active, None)?;
    let result = match request {
        Request::Revert => revert().await,
        Request::Upgrade(version) => {
            let installed = installed_version().and_then(|text| Version::parse(&text));
            if installed.is_some_and(|installed| installed >= version) {
                Err(io::Error::other(format!(
                    "Plainship {version} is not newer than the one that is installed."
                )))
            } else {
                upgrade(Some(&version.to_string())).await
            }
        }
    };
    match &result {
        Ok(()) => report(ReportState::Succeeded, None)?,
        Err(err) => report(ReportState::Failed, Some(err.to_string()))?,
    }
    result
}

/// Only root and the panel can read it, because it can have lines of its
/// journal.
fn write_report(dir: &Path, report: &Report) -> io::Result<()> {
    let next = dir.join("report.next");
    remove(&next)?;
    let mut file = fs::File::options()
        .write(true)
        .create_new(true)
        .mode(0o640)
        .open(&next)?;
    serde_json::to_writer(&mut file, report)?;
    run("chgrp", &[USER, &next.to_string_lossy()])?;
    fs::rename(next, dir.join(REPORT_FILE))
}

/// Goes back to the version before the last upgrade.
pub async fn revert() -> io::Result<()> {
    let _lock = prepare()?;
    let previous = Previous::new();
    let version = version_of(&previous.binary).filter(|_| previous.is_whole());
    let Some(version) = version else {
        return Err(io::Error::other(
            "There is no earlier version to go back to.",
        ));
    };
    if let Err(err) = go_back(&previous).await {
        // Whichever version is there now is better than none.
        succeeds("systemctl", &["start", "plainship"]);
        return Err(err);
    }
    println!("Plainship {version} is running again.");
    Ok(())
}

async fn go_back(previous: &Previous) -> io::Result<()> {
    let before = db::version(&previous.state).await?;
    // Fails when it is not running, which is fine.
    succeeds("systemctl", &["stop", "plainship"]);
    // An earlier version does not know how to read newer data, and nobody can
    // read what is damaged.
    if db::version(&state()).await.ok() != Some(before) {
        // Whole before anything is moved, because the disk can be full.
        let next = Path::new(DATA).join("plainship.db.next");
        remove(&next)?;
        // The service can write in this directory, and must not be able to
        // choose, with a link, which file this replaces.
        let mut file = fs::File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&next)?;
        io::copy(&mut fs::File::open(&previous.state)?, &mut file)?;
        file.sync_all()?;
        let newer = Path::new(DATA).join("plainship.db.newer");
        fs::rename(state(), &newer)?;
        for ending in ["-wal", "-shm"] {
            remove(&Path::new(DATA).join(format!("plainship.db{ending}")))?;
        }
        fs::rename(&next, state())?;
        own_data()?;
        println!(
            "The apps and settings of the panel are as they were before the upgrade. The newer ones are in {}.",
            newer.display()
        );
    }
    replace(&previous.binary, BINARY)?;
    let next = format!("{UNIT}.next");
    fs::copy(&previous.unit, &next)?;
    fs::rename(next, UNIT)?;
    if !fs::read_to_string(UNIT)?.contains(REQUESTS) {
        // That version does not know what these are for.
        succeeds("systemctl", &["disable", "--now", "plainship-upgrade.path"]);
        for (file, _) in UPGRADE_UNITS {
            remove(Path::new(file))?;
        }
    }
    start()?;
    previous.forget()
}

fn is_root() -> bool {
    fs::metadata("/proc/self").is_ok_and(|process| process.uid() == 0)
}

/// Checks what every command needs, and keeps two from running at once.
fn prepare() -> io::Result<fs::File> {
    if !is_root() {
        return Err(io::Error::other("Run this as root, with sudo."));
    }
    if !Path::new("/run/systemd/system").exists() {
        return Err(io::Error::other(
            "This needs systemd. Without it, start `plainship serve` with what your system uses.",
        ));
    }
    let lock = fs::File::create("/run/plainship-install.lock")?;
    lock.try_lock()
        .map_err(|_| io::Error::other("Another install or upgrade is running."))?;
    // Losing the connection to the server must not leave this halfway. Asking
    // to hear about it is enough for the program to go on.
    let _ = signal(SignalKind::hangup())?;
    Ok(lock)
}

fn put_in_place() -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(DATA)?;
    own_data()?;
    allow_builder();
    replace(&env::current_exe()?, BINARY)?;
    for (file, content) in UPGRADE_UNITS {
        fs::write(file, content)?;
    }
    fs::write(UNIT, include_str!("plainship.service"))
}

/// Without it, Ubuntu does not let BuildKit work without privileges. Other
/// systems do not need it, and an old AppArmor does not even understand it.
fn allow_builder() {
    let profile = Path::new(APPARMOR);
    if !profile.parent().is_some_and(Path::is_dir)
        || fs::write(profile, include_str!("plainship-builder.apparmor")).is_err()
    {
        return;
    }
    if !succeeds("apparmor_parser", &["--replace", APPARMOR]) {
        // It would be an error every time that the server starts.
        let _ = fs::remove_file(profile);
    }
}

/// The service says when it is ready, so this fails when it is not.
fn start() -> io::Result<()> {
    run("systemctl", &["daemon-reload"])?;
    run("systemctl", &["enable", "--quiet", "plainship"])?;
    if Path::new(UPGRADE_UNITS[0].0).exists() {
        // The panel works without it, and says so when someone needs it.
        let path = "plainship-upgrade.path";
        succeeds("systemctl", &["enable", "--quiet", path]);
        succeeds("systemctl", &["reset-failed", path, "plainship-upgrade"]);
        succeeds("systemctl", &["restart", path]);
    }
    // Forgets earlier failures, after which systemd refuses to try.
    succeeds("systemctl", &["reset-failed", "plainship"]);
    if succeeds("systemctl", &["restart", "plainship"]) {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "This is what it said:\n{}",
        journal()
    )))
}

fn greet() {
    println!("Plainship {VERSION} is running.\n");
    // Only root and the service can read it, and it goes away once it is used.
    let link = fs::read_to_string(Path::new(DATA).join(SETUP_FILE)).ok();
    println!("It only listens on this server. From your computer, run:\n");
    let user = env::var("SUDO_USER").unwrap_or_else(|_| "root".into());
    println!("  ssh -L 4600:127.0.0.1:4600 {user}@<address of this server>\n");
    match link {
        Some(link) => println!("Then create your account at:\n\n  {}\n", link.trim()),
        None => println!("Then open http://127.0.0.1:4600\n"),
    }
}

fn journal() -> String {
    let args = ["-u", "plainship", "-n", "20", "-o", "cat", "--no-pager"];
    let output = Command::new("journalctl").args(args).output();
    output.map_or_else(
        |err| err.to_string(),
        |output| String::from_utf8_lossy(&output.stdout).into_owned(),
    )
}

fn state() -> PathBuf {
    Path::new(DATA).join("plainship.db")
}

fn own_data() -> io::Result<()> {
    run("chown", &["-R", &format!("{USER}:{USER}"), DATA])
}

fn create_library() -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(LIBRARY)?;
    // The copy of the state has encrypted secrets.
    fs::set_permissions(LIBRARY, fs::Permissions::from_mode(0o700))
}

/// Works while the program that is replaced is running.
fn replace(from: &Path, to: &str) -> io::Result<()> {
    let next = format!("{to}.next");
    fs::copy(from, &next)?;
    fs::set_permissions(&next, fs::Permissions::from_mode(0o755))?;
    fs::rename(next, to)
}

fn installed_version() -> Option<String> {
    version_of(Path::new(BINARY))
}

fn version_of(binary: &Path) -> Option<String> {
    let output = Command::new(binary).arg("version").output().ok()?;
    let version = String::from_utf8(output.stdout).ok()?;
    (output.status.success()).then(|| version.trim().to_owned())
}

fn run(program: &str, args: &[&str]) -> io::Result<()> {
    // In a group of its own, which the terminal does not end.
    let output = Command::new(program).args(args).process_group(0).output()?;
    if output.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&output.stderr);
    Err(io::Error::other(format!("{program}: {}", text.trim())))
}

fn succeeds(program: &str, args: &[&str]) -> bool {
    let mut command = Command::new(program);
    command
        .args(args)
        .process_group(0)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command.status().is_ok_and(|status| status.success())
}

async fn download(client: &Client, url: &str) -> io::Result<Vec<u8>> {
    let fail = |err| io::Error::other(format!("Could not download {url}: {err}"));
    let response = client.get(url).send().await.map_err(fail)?;
    let content = response.error_for_status().map_err(fail)?.bytes().await;
    Ok(content.map_err(fail)?.to_vec())
}

/// Whether `sums`, as `sha256sum` writes them, has this file with this content.
fn is_listed(sums: &str, name: &str, content: &[u8]) -> bool {
    let digest = auth::digest(content);
    sums.lines().any(|line| {
        line.split_once(char::is_whitespace)
            .is_some_and(|(sum, file)| sum == digest && file.trim_start_matches([' ', '*']) == name)
    })
}

fn unpack(archive: &[u8], to: &Path) -> io::Result<()> {
    let mut archive = tar::Archive::new(GzDecoder::new(archive));
    for entry in archive.entries()? {
        let mut entry = entry?;
        if entry.path()? == Path::new("plainship") && entry.header().entry_type().is_file() {
            io::copy(&mut entry, &mut fs::File::create(to)?)?;
            return fs::set_permissions(to, fs::Permissions::from_mode(0o755));
        }
    }
    Err(io::Error::other("The download has no Plainship in it."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_download_must_match_its_sum() {
        let sum = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        let sums = format!(
            "{}  other.tar.gz\n{sum}  plainship.tar.gz\n",
            "0".repeat(64)
        );
        assert!(is_listed(&sums, "plainship.tar.gz", b"hello"));
        assert!(!is_listed(&sums, "plainship.tar.gz", b"hello!"));
        assert!(!is_listed(&sums, "other.tar.gz", b"hello"));
        assert!(!is_listed("", "plainship.tar.gz", b"hello"));
    }
}
