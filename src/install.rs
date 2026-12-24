//! Installs this binary as a service, and replaces an earlier version in a way
//! that can be reverted.
//!
//! An upgrade only downloads the new version, which then installs itself. So
//! the steps are always the ones that the new version needs.

use std::{
    env, fs, io,
    os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread::sleep,
    time::Duration,
};

use flate2::read::GzDecoder;
use reqwest::Client;

use crate::{auth, db};

pub const DATA: &str = "/var/lib/plainship";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const BINARY: &str = "/usr/local/bin/plainship";
const UNIT: &str = "/etc/systemd/system/plainship.service";
/// For downloads and the previous version. Only root can write here, because
/// root runs what is inside.
const LIBRARY: &str = "/usr/local/lib/plainship";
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
        db::copy(&state(), &self.state).await
    }

    fn forget(&self) -> io::Result<()> {
        [&self.binary, &self.unit, &self.state]
            .into_iter()
            .try_for_each(|file| remove(file))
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
    let installed = Command::new(&next).arg("install").status()?.success();
    remove(&next)?;
    if installed {
        Ok(())
    } else {
        Err(io::Error::other("The upgrade was not finished."))
    }
}

/// Goes back to the version before the last upgrade.
pub async fn revert() -> io::Result<()> {
    let _lock = prepare()?;
    let previous = Previous::new();
    let Some(version) = version_of(&previous.binary) else {
        return Err(io::Error::other(
            "There is no earlier version to go back to.",
        ));
    };
    run("systemctl", &["stop", "plainship"])?;
    go_back(&previous).await?;
    println!("Plainship {version} is running again.");
    Ok(())
}

async fn go_back(previous: &Previous) -> io::Result<()> {
    // Fails when it is not running, which is fine.
    succeeds("systemctl", &["stop", "plainship"]);
    // An earlier version does not know how to read newer data.
    if db::version(&state()).await? != db::version(&previous.state).await? {
        let newer = Path::new(DATA).join("plainship.db.newer");
        fs::rename(state(), &newer)?;
        for ending in ["-wal", "-shm"] {
            remove(&Path::new(DATA).join(format!("plainship.db{ending}")))?;
        }
        fs::copy(&previous.state, state())?;
        own_data()?;
        println!(
            "The apps and settings of the panel are as they were before the upgrade. The newer ones are in {}.",
            newer.display()
        );
    }
    replace(&previous.binary, BINARY)?;
    fs::copy(&previous.unit, UNIT)?;
    start()?;
    previous.forget()
}

/// Checks what every command needs, and keeps two from running at once.
fn prepare() -> io::Result<fs::File> {
    let is_root = fs::metadata("/proc/self").is_ok_and(|process| process.uid() == 0);
    if !is_root {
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
    Ok(lock)
}

fn put_in_place() -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(DATA)?;
    own_data()?;
    replace(&env::current_exe()?, BINARY)?;
    fs::write(UNIT, include_str!("plainship.service"))
}

/// The service says when it is ready, so this fails when it is not.
fn start() -> io::Result<()> {
    run("systemctl", &["daemon-reload"])?;
    run("systemctl", &["enable", "--quiet", "plainship"])?;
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
    // The journal can take a moment to have the line.
    let link = (0..20).find_map(|_| {
        let link = journal().lines().find_map(|line| {
            let link = line.split_whitespace().last()?;
            link.contains("#setup=").then(|| link.to_owned())
        });
        if link.is_none() {
            sleep(Duration::from_millis(250));
        }
        link
    });
    println!("It only listens on this server. From your computer, run:\n");
    println!("  ssh -L 4600:127.0.0.1:4600 root@<address of this server>\n");
    match link {
        Some(link) => println!("Then create your account at:\n\n  {link}\n"),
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

fn remove(file: &Path) -> io::Result<()> {
    match fs::remove_file(file) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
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
    let output = Command::new(program).args(args).output()?;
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
