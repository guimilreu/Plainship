//! Copies what the panel itself knows to the storage of the backups, so that
//! another server can take the place of this one.
//!
//! It holds the secrets of every app. So it is encrypted with a code that only
//! the administrator has, and the storage never sees anything that opens it.

use std::{
    fs::{self, File},
    io::{self, BufWriter, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use axum::body::Bytes;
use flate2::{Compression, bufread::GzDecoder, write::GzEncoder};
use futures_util::{TryStreamExt, stream};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tokio::{
    sync::Mutex,
    time::{MissedTickBehavior, interval},
};
use tokio_util::sync::CancellationToken;

use crate::{
    apps::Apps,
    auth,
    backups::{Backups, utc},
    db::{self, now},
    error::{Error, Result},
    secrets::{Secrets, random},
    settings::Sealed,
    storage::{Found, Storage},
};

/// No app can have this name, so its backups never mix with theirs.
const FOLDER: &str = "_panel";
const EXTENSION: &str = "panel";
/// Says what the file is. A format that this version cannot read has another
/// number.
const MAGIC: &str = "plainship panel backup ";
const FORMAT: &str = "1";
const MAX_HEADER: usize = 1024;
const MB: u64 = 1024 * 1024;
/// Far more than a panel with hundreds of apps needs. All of it is in memory
/// for a moment.
const MAX_BYTES: usize = 64 * 1024 * 1024;
const KEY: &str = "panel-backup";
const LAST: &str = "panel-backup-last";
const KEPT: usize = 14;
const REFRESH: Duration = Duration::from_secs(60);
const DAY: i64 = 86_400;
/// After the backups of the apps, which are at three in the morning unless
/// someone chose another time.
const AT: i64 = 4 * 3600 + 30 * 60;
const RETRY_SECONDS: i64 = 60 * 60;
/// Without the letters that look like a number.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
const CODE_LETTERS: usize = 32;

/// What opens a backup of the panel. The administrator has it as a code.
#[derive(Clone, Deserialize, Serialize)]
pub struct Key {
    code_hash: String,
}

/// What a backup says about itself without being opened.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Header {
    /// The version that made it.
    pub plainship: String,
    /// The last change to the structure of its database.
    pub schema: i64,
    pub at: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
pub struct Last {
    at: i64,
    error: Option<String>,
    good_at: Option<i64>,
    size: Option<i64>,
}

#[derive(Serialize)]
pub struct Status {
    enabled: bool,
    /// Whether there is a place for it.
    ready: bool,
    last: Option<Last>,
}

/// One that is in the storage.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Copy {
    pub key: String,
    /// Like `2026-12-24T03:00:00Z`.
    pub at: String,
}

impl Key {
    /// A new one, with the code that leads to it. The code has 160 random bits,
    /// so nobody can guess it, however fast they try.
    pub fn create() -> Result<(Self, String)> {
        let bytes: [u8; CODE_LETTERS] = random().map_err(|err| Error::Internal(err.to_string()))?;
        let letters: Vec<u8> = bytes
            .iter()
            .map(|byte| ALPHABET[usize::from(byte % 32)])
            .collect();
        let groups: Vec<_> = letters.chunks(4).map(String::from_utf8_lossy).collect();
        let code = groups.join("-");
        Ok((Self::from_code(&code)?, code))
    }

    /// Forgives how someone copied it by hand.
    pub fn from_code(code: &str) -> Result<Self> {
        let letters: String = code
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .map(|c| match c.to_ascii_uppercase() {
                'O' => '0',
                'I' | 'L' => '1',
                c => c,
            })
            .collect();
        let known = |c: char| c.is_ascii() && ALPHABET.contains(&(c as u8));
        if letters.chars().count() != CODE_LETTERS || !letters.chars().all(known) {
            return Err(Error::Invalid(format!(
                "A recovery code has {CODE_LETTERS} letters and numbers, in groups of four. \
                 Check that all of it is there."
            )));
        }
        Ok(Self {
            code_hash: auth::digest(format!("plainship recovery code {letters}").as_bytes()),
        })
    }

    fn secrets(&self) -> Secrets {
        Secrets::from_key(auth::hash(&format!("encrypts {}", self.code_hash)))
    }

    /// Where its backups are. It says nothing about the code.
    fn folder(&self) -> String {
        let id = auth::digest(format!("names {}", self.code_hash).as_bytes());
        format!("{FOLDER}/{}/", &id[..16])
    }
}

/// Encrypts the database in `file` and the key of its secrets.
fn pack(key: &Key, header: &Header, secret_key: &[u8; 32], file: &Path) -> Result<Vec<u8>> {
    let mut encoder = GzEncoder::new(secret_key.to_vec(), Compression::new(6));
    let mut file = File::open(file).map_err(internal)?;
    // It is all in memory, so it has to stop before it is too much.
    while encoder.get_ref().len() <= MAX_BYTES {
        let read = io::copy(&mut (&mut file).take(MB), &mut encoder).map_err(internal)?;
        if read == 0 {
            break;
        }
    }
    let content = encoder.finish().map_err(internal)?;
    if content.len() > MAX_BYTES {
        return Err(Error::Internal(
            "The panel knows too much for one backup. Delete apps that you do not use.".into(),
        ));
    }
    let header = serde_json::to_string(header).map_err(internal)?;
    let start = format!("{MAGIC}{FORMAT}\n{header}\n").into_bytes();
    let sealed = key.secrets().seal(&start, &content)?;
    Ok([start, sealed].concat())
}

/// Opens a backup, and writes its database and the key of its secrets into
/// `dir`, which must be empty.
pub fn unpack(key: &Key, backup: &[u8], dir: &Path) -> Result<Header> {
    let damaged = || Error::Invalid("This backup of the panel is damaged.".into());
    let line = |from: usize| {
        let rest = &backup[from..];
        let end = rest.iter().take(MAX_HEADER).position(|&b| b == b'\n')?;
        Some((std::str::from_utf8(&rest[..end]).ok()?, from + end + 1))
    };
    let (magic, next) = line(0).ok_or_else(damaged)?;
    let format = magic.strip_prefix(MAGIC).ok_or_else(damaged)?;
    if format != FORMAT {
        return Err(newer("a newer version of Plainship"));
    }
    let (header, start) = line(next).ok_or_else(damaged)?;
    let header: Header = serde_json::from_str(header).map_err(|_| damaged())?;
    // Nothing that it says can be trusted before this.
    let content = key
        .secrets()
        .open_sealed(&backup[..start], &backup[start..])
        .ok_or_else(|| {
            Error::Invalid(
                "The recovery code does not open this backup, or the backup is damaged.".into(),
            )
        })?;
    if header.schema > db::latest() {
        return Err(newer(&format!("Plainship {}", header.plainship)));
    }
    let (secret_key, database) = content.split_first_chunk::<32>().ok_or_else(damaged)?;
    write(&dir.join("secret.key"), &mut &secret_key[..])?;
    write(&dir.join(db::FILE), &mut GzDecoder::new(database))?;
    Ok(header)
}

fn write(file: &Path, content: &mut impl Read) -> Result<()> {
    let file = File::options()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(file)
        .map_err(internal)?;
    let mut file = BufWriter::new(file);
    io::copy(content, &mut file).map_err(internal)?;
    file.flush().map_err(internal)
}

fn newer(version: &str) -> Error {
    Error::Invalid(format!(
        "This backup was made by {version}, and this server has {}. Install that version here, or \
         a newer one, and try again.",
        env!("CARGO_PKG_VERSION")
    ))
}

fn internal(err: impl std::fmt::Display) -> Error {
    Error::Internal(err.to_string())
}

/// The backups of the panel that this key opens, from the newest.
pub async fn copies(storage: &Storage, key: &Key) -> Result<Vec<Copy>> {
    let found = storage.list_in(&key.folder()).await?;
    Ok(sorted(found, &storage.key(&key.folder())))
}

/// Whether there is any, which other codes may open.
pub async fn any(storage: &Storage) -> Result<bool> {
    Ok(!storage.list_in(&format!("{FOLDER}/")).await?.is_empty())
}

fn sorted(found: Vec<Found>, folder: &str) -> Vec<Copy> {
    let parse = |file: Found| {
        let name = file.key.strip_prefix(folder)?;
        let (at, _) = name.strip_suffix(EXTENSION)?.split_once("Z-")?;
        let (day, time) = at.split_once('T')?;
        (day.len() == 10 && time.len() == 8).then(|| Copy {
            at: format!("{day}T{}Z", time.replace('-', ":")),
            key: file.key.clone(),
        })
    };
    let mut copies: Vec<_> = found.into_iter().filter_map(parse).collect();
    copies.sort_by(|a, b| b.at.cmp(&a.at));
    copies
}

pub async fn download(storage: &Storage, key: &str) -> Result<Vec<u8>> {
    let mut content = storage.download(key).await?;
    let mut backup = Vec::new();
    while let Some(chunk) = content.try_next().await? {
        backup.extend_from_slice(&chunk);
        if backup.len() > MAX_BYTES + 2 * MAX_HEADER {
            return Err(Error::Invalid(
                "That is too large to be a backup of a panel.".into(),
            ));
        }
    }
    Ok(backup)
}

#[derive(Clone)]
pub struct PanelBackups(Arc<Inner>);

struct Inner {
    db: SqlitePool,
    data: PathBuf,
    sealed: Sealed,
    apps: Apps,
    backups: Backups,
    turn: Mutex<()>,
}

impl PanelBackups {
    pub fn new(db: SqlitePool, data: &Path, sealed: Sealed, apps: Apps, backups: Backups) -> Self {
        Self(Arc::new(Inner {
            db,
            data: data.to_owned(),
            sealed,
            apps,
            backups,
            turn: Mutex::default(),
        }))
    }

    pub async fn status(&self) -> Result<Status> {
        Ok(Status {
            enabled: self.key().await?.is_some(),
            ready: self.0.backups.destination().await?.is_some(),
            last: self.0.sealed.get(LAST).await?,
        })
    }

    async fn key(&self) -> Result<Option<Key>> {
        self.0.sealed.get(KEY).await
    }

    /// Returns the recovery code, which nobody can see again.
    pub async fn turn_on(&self) -> Result<String> {
        // Says what to do when there is no storage yet.
        self.0.backups.storage().await?;
        let (key, code) = Key::create()?;
        self.0.sealed.set(KEY, &key).await?;
        self.0.sealed.remove(LAST).await?;
        Ok(code)
    }

    pub async fn turn_off(&self) -> Result<()> {
        self.0.sealed.remove(KEY).await?;
        self.0.sealed.remove(LAST).await
    }

    /// Why another server could not take the place of this one.
    pub async fn problem(&self) -> Result<Option<String>> {
        if self.key().await?.is_none() {
            return Ok(None);
        }
        let last: Last = self.0.sealed.get(LAST).await?.unwrap_or_default();
        if let Some(error) = last.error {
            return Ok(Some(format!(
                "The last backup of the panel failed. {error}"
            )));
        }
        let days = last.good_at.map_or(0, |at| (now() - at) / DAY);
        Ok((days >= 2).then(|| format!("The last backup of the panel is {days} days old.")))
    }

    pub async fn run(&self) -> Result<()> {
        let _turn =
            self.0.turn.try_lock().map_err(|_| {
                Error::Conflict("A backup of the panel is already being made.".into())
            })?;
        let key = self
            .key()
            .await?
            .ok_or_else(|| Error::Conflict("Turn on the backup of the panel first.".into()))?;
        if self.is_recovering().await? {
            return Err(Error::Conflict(
                "The apps are still coming back from a backup. Wait until that ends.".into(),
            ));
        }
        let made = self.make(&key).await;
        let before: Last = self.0.sealed.get(LAST).await?.unwrap_or_default();
        let last = match &made {
            Ok(size) => Last {
                at: now(),
                error: None,
                good_at: Some(now()),
                size: Some(*size),
            },
            Err(err) => Last {
                at: now(),
                error: Some(err.to_string()),
                ..before
            },
        };
        self.0.sealed.set(LAST, &last).await?;
        self.0.apps.changed.notify_one();
        made.map(|_| ())
    }

    /// Half of what is on its way would be missing on the next server.
    async fn is_recovering(&self) -> Result<bool> {
        let found = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM recovery WHERE status IN ('waiting', 'active'))",
        );
        Ok(found.fetch_one(&self.0.db).await?)
    }

    async fn make(&self, key: &Key) -> Result<i64> {
        let storage = self.0.backups.storage().await?;
        let backup = self.pack(key).await?;
        let digest = auth::digest(&backup);
        let size = backup.len() as i64;
        let name = format!(
            "{}{}-{}.{EXTENSION}",
            key.folder(),
            utc(now()).replace(':', "-"),
            &auth::token()?[..6]
        );
        let name = storage.key(&name);
        let content = stream::iter([Ok(Bytes::from(backup))]);
        storage
            .upload(&name, content, &CancellationToken::new())
            .await?;
        // It is only a backup if it comes back as it was.
        if auth::digest(&download(&storage, &name).await?) != digest {
            return Err(Error::Internal(
                "The storage did not return what was sent to it.".into(),
            ));
        }
        for old in copies(&storage, key).await?.iter().skip(KEPT) {
            if let Err(err) = storage.delete(&old.key).await {
                eprintln!("error: could not delete an old backup of the panel: {err}");
            }
        }
        Ok(size)
    }

    async fn pack(&self, key: &Key) -> Result<Vec<u8>> {
        let copy = self.0.data.join("panel-backup.db");
        let secret_key = fs::read(self.0.data.join("secret.key")).map_err(internal)?;
        let secret_key: [u8; 32] = secret_key
            .try_into()
            .map_err(|_| Error::Internal("secret.key is damaged.".into()))?;
        db::remove(&copy).map_err(internal)?;
        // While other things go on, and as it was at one moment.
        let copied = sqlx::query("VACUUM INTO ?")
            .bind(copy.to_str())
            .execute(&self.0.db)
            .await;
        let header = Header {
            plainship: env!("CARGO_PKG_VERSION").into(),
            schema: db::latest(),
            at: now(),
        };
        let (key, file) = (key.clone(), copy.clone());
        let copied = match copied {
            Ok(_) => db::leave_out_conversations(&copy).await,
            Err(err) => Err(err),
        };
        let packed = match copied {
            Ok(_) => tokio::task::spawn_blocking(move || pack(&key, &header, &secret_key, &file))
                .await
                .map_err(internal)
                .flatten(),
            Err(err) => Err(Error::Internal(format!(
                "Could not copy what the panel knows: {err}"
            ))),
        };
        db::remove(&copy).map_err(internal)?;
        packed
    }

    /// Makes one every day, for as long as the panel runs.
    pub async fn watch(self) {
        let mut refresh = interval(REFRESH);
        refresh.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            refresh.tick().await;
            if let Err(err) = self.run_if_due().await {
                eprintln!("error: could not back up the panel: {err}");
            }
        }
    }

    async fn run_if_due(&self) -> Result<()> {
        if !self.0.apps.is_ready()
            || self.key().await?.is_none()
            || self.0.backups.destination().await?.is_none()
            || self.is_recovering().await?
        {
            return Ok(());
        }
        let last: Option<Last> = self.0.sealed.get(LAST).await?;
        if is_due(last.as_ref(), now()) {
            self.run().await?;
        }
        Ok(())
    }
}

fn is_due(last: Option<&Last>, now: i64) -> bool {
    let turn = |at: i64| (at - AT).div_euclid(DAY);
    last.is_none_or(|last| {
        turn(last.at) != turn(now) || (last.error.is_some() && now - last.at >= RETRY_SECONDS)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(schema: i64) -> Header {
        Header {
            plainship: "9.0.0".into(),
            schema,
            at: 5,
        }
    }

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let name = format!("plainship-{name}-{}", std::process::id());
            let dir = std::env::temp_dir().join(name);
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_code_survives_being_copied_by_hand() {
        let (key, code) = Key::create().unwrap();
        assert_eq!(code.len(), 39);
        let by_hand = code.to_lowercase().replace('-', " ").replace('0', "o");
        let by_hand = by_hand.replace('1', "l");
        for text in [code.clone(), by_hand, code.replace('-', "")] {
            assert_eq!(Key::from_code(&text).unwrap().code_hash, key.code_hash);
        }
        for wrong in ["", "ABCD", &code[1..], &format!("{code}A"), &"é".repeat(32)] {
            assert!(Key::from_code(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_backup_only_opens_with_its_code_and_when_it_is_whole() {
        let dir = Dir::new("pack");
        let file = dir.0.join("source");
        fs::write(&file, b"the whole database, with a password").unwrap();
        let (key, _) = Key::create().unwrap();
        let (other, _) = Key::create().unwrap();
        let backup = pack(&key, &header(1), &[7; 32], &file).unwrap();
        let contains = |what: &[u8]| backup.windows(what.len()).any(|part| part == what);
        assert!(!contains(b"password") && !contains(&[7; 32]));

        let to = dir.0.join("to");
        let open = |key: &Key, backup: &[u8]| {
            let _ = fs::remove_dir_all(&to);
            fs::create_dir(&to).unwrap();
            let opened = unpack(key, backup, &to);
            if opened.is_err() {
                assert_eq!(fs::read_dir(&to).unwrap().count(), 0, "nothing is left");
            }
            opened
        };
        assert_eq!(open(&key, &backup).unwrap(), header(1));
        assert_eq!(fs::read(to.join("secret.key")).unwrap(), [7; 32]);
        let database = fs::read(to.join(db::FILE)).unwrap();
        assert_eq!(database, b"the whole database, with a password");

        assert!(open(&other, &backup).is_err());
        assert!(open(&key, &backup[..backup.len() - 1]).is_err());
        assert!(open(&key, b"").is_err());
        assert!(open(&key, b"something else\n\n").is_err());
        // What it says about itself cannot be changed either.
        let text = String::from_utf8_lossy(&backup[..80]).replace("9.0.0", "9.0.1");
        let changed = [text.as_bytes(), &backup[80..]].concat();
        assert!(open(&key, &changed).is_err());

        let newer = pack(&key, &header(i64::MAX), &[7; 32], &file).unwrap();
        let said = open(&key, &newer).unwrap_err().to_string();
        assert!(said.contains("made by Plainship 9.0.0"), "{said}");
        let another = [b"plainship panel backup 2\n", &backup[25..]].concat();
        let said = open(&key, &another).unwrap_err().to_string();
        assert!(said.contains("newer version"), "{said}");
    }

    #[test]
    fn the_newest_copy_comes_first() {
        let file = |name: &str| Found {
            key: format!("a/_panel/1/{name}"),
            size: 1,
        };
        let found = vec![
            file("2026-12-23T04-30-00Z-aaaaaa.panel"),
            file("2026-12-24T04-30-00Z-bbbbbb.panel"),
            file("notes.txt"),
        ];
        let copies = sorted(found, "a/_panel/1/");
        let times: Vec<_> = copies.iter().map(|copy| copy.at.as_str()).collect();
        assert_eq!(times, ["2026-12-24T04:30:00Z", "2026-12-23T04:30:00Z"]);
    }

    #[test]
    fn it_is_due_every_day_and_soon_after_a_failure() {
        let last = |at, error: Option<&str>| Last {
            at,
            error: error.map(Into::into),
            ..Last::default()
        };
        let turn = 100 * DAY + AT;
        assert!(is_due(None, turn));
        assert!(!is_due(Some(&last(turn, None)), turn + DAY - 1));
        assert!(is_due(Some(&last(turn, None)), turn + DAY));
        assert!(!is_due(Some(&last(turn, Some("away"))), turn + 60));
        assert!(is_due(
            Some(&last(turn, Some("away"))),
            turn + RETRY_SECONDS
        ));
    }
}
