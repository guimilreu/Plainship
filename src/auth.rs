//! First-run setup, passwords, and sessions.

use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::{self, Write},
    net::{IpAddr, Ipv6Addr, SocketAddr},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use tokio::{
    sync::{Notify, Semaphore, SemaphorePermit},
    time::timeout,
};

use crate::{
    db::now,
    error::{Error, Result},
};

pub const SESSION_SECONDS: i64 = 30 * 24 * 60 * 60;
const MIN_PASSWORD: usize = 12;
// Hashing cost grows with nothing but memory, but an unbounded body would
// still be copied around for no reason.
const MAX_PASSWORD: usize = 256;
pub const SETUP_FILE: &str = "setup-link";

pub struct Auth {
    db: SqlitePool,
    /// Present only while the panel has no administrator. It lives in memory
    /// and changes on every start.
    setup_token: Mutex<Option<String>>,
    /// Where the setup link is, for whoever can read the files of the panel.
    setup_file: PathBuf,
    attempts: Attempts,
    /// Tells the open streams to look at their session again.
    ended: Notify,
    /// Each hash takes about 19 MB, so parallel attempts are limited to keep
    /// the panel small.
    hashing: Semaphore,
}

impl Auth {
    pub async fn new(db: SqlitePool, data: &Path) -> Result<Self> {
        let users: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
            .fetch_one(&db)
            .await?;
        let setup_token = if users == 0 { Some(token()?) } else { None };
        Ok(Self {
            db,
            setup_token: Mutex::new(setup_token),
            setup_file: data.join(SETUP_FILE),
            attempts: Attempts::default(),
            ended: Notify::new(),
            hashing: Semaphore::new(2),
        })
    }

    pub fn setup_token(&self) -> Option<String> {
        self.setup_token.lock().unwrap().clone()
    }

    /// Writes down the link that creates the account, if there is none. It does
    /// not go to the output, because more people can read the system journal.
    pub fn write_setup_link(&self, addr: SocketAddr) -> io::Result<Option<&Path>> {
        self.remove_setup_link()?;
        let Some(token) = self.setup_token() else {
            return Ok(None);
        };
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&self.setup_file)?;
        // After the #, so it never reaches a server log or another site.
        writeln!(file, "http://{addr}/#setup={token}")?;
        Ok(Some(&self.setup_file))
    }

    fn remove_setup_link(&self) -> io::Result<()> {
        match fs::remove_file(&self.setup_file) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
            _ => Ok(()),
        }
    }

    /// Creates the administrator and signs them in.
    pub async fn set_up(
        &self,
        ip: IpAddr,
        token: &str,
        email: &str,
        password: &str,
    ) -> Result<String> {
        let email = valid_email(email)?;
        valid_password(password)?;
        let expected = self.setup_token().ok_or_else(|| {
            Error::Conflict("Plainship is already set up. Sign in instead.".into())
        })?;
        self.attempts.check(ip)?;
        if !same(token, &expected) {
            return Err(Error::Forbidden(
                "This setup link is not valid. Restart Plainship to get another one.",
            ));
        }

        let password_hash = self.hash_password(password).await?;
        // The guard decides who wins if two people open the link at once.
        let inserted = sqlx::query_scalar::<_, i64>(
            "INSERT INTO users (email, password_hash, created_at)
             SELECT ?, ?, ? WHERE NOT EXISTS (SELECT 1 FROM users) RETURNING id",
        )
        .bind(email)
        .bind(password_hash)
        .bind(now())
        .fetch_optional(&self.db)
        .await?
        .ok_or_else(|| Error::Conflict("Plainship is already set up. Sign in instead.".into()))?;
        *self.setup_token.lock().unwrap() = None;
        if let Err(err) = self.remove_setup_link() {
            // It leads nowhere now.
            eprintln!("error: could not remove the setup link: {err}");
        }
        self.attempts.succeeded(ip);
        self.open_session(inserted).await
    }

    pub async fn sign_in(&self, ip: IpAddr, email: &str, password: &str) -> Result<String> {
        self.attempts.check(ip)?;
        let user: Option<(i64, String, String)> =
            sqlx::query_as("SELECT id, email, password_hash FROM users LIMIT 1")
                .fetch_optional(&self.db)
                .await?;
        let Some((id, known_email, password_hash)) = user else {
            return Err(Error::Conflict(
                "Plainship is not set up yet. Open the setup link first.".into(),
            ));
        };

        // The password is checked even when the email is wrong. Otherwise the
        // response time would reveal which emails exist.
        let password_matches =
            password.len() <= MAX_PASSWORD && self.verify_password(password, password_hash).await?;
        if !password_matches || !known_email.eq_ignore_ascii_case(email.trim()) {
            return Err(Error::Unauthorized("Wrong email or password."));
        }
        self.attempts.succeeded(ip);
        self.open_session(id).await
    }

    /// Waits until some session ends.
    pub async fn session_ended(&self) {
        self.ended.notified().await;
    }

    /// Returns the email of the signed-in user.
    pub async fn session(&self, token: &str) -> Result<Option<String>> {
        Ok(sqlx::query_scalar(
            "SELECT users.email FROM sessions
             JOIN users ON users.id = sessions.user_id
             WHERE sessions.token_hash = ? AND sessions.expires_at > ?",
        )
        .bind(hash(token).as_slice())
        .bind(now())
        .fetch_optional(&self.db)
        .await?)
    }

    /// Every other device has to sign in again. This one gets a new session,
    /// because someone may have a copy of the old one.
    pub async fn change_password(
        &self,
        ip: IpAddr,
        session: &str,
        current: &str,
        new: &str,
    ) -> Result<String> {
        valid_password(new)?;
        self.attempts.check(ip)?;
        let (id, password_hash): (i64, String) = sqlx::query_as(
            "SELECT users.id, users.password_hash FROM sessions
             JOIN users ON users.id = sessions.user_id WHERE sessions.token_hash = ?",
        )
        .bind(hash(session).as_slice())
        .fetch_one(&self.db)
        .await?;
        if current.len() > MAX_PASSWORD || !self.verify_password(current, password_hash).await? {
            return Err(Error::Invalid("The current password is not right.".into()));
        }
        self.attempts.succeeded(ip);
        self.set_password(id, new).await?;
        self.open_session(id).await
    }

    /// For someone who can no longer sign in, but controls the server.
    pub async fn reset_password(&self) -> Result<(String, String)> {
        let user: Option<(i64, String)> = sqlx::query_as("SELECT id, email FROM users LIMIT 1")
            .fetch_optional(&self.db)
            .await?;
        let Some((id, email)) = user else {
            return Err(Error::Conflict(
                "There is no account yet. Restart Plainship to get a setup link.".into(),
            ));
        };
        let password = token()?[..24].to_owned();
        self.set_password(id, &password).await?;
        Ok((email, password))
    }

    async fn set_password(&self, user_id: i64, new: &str) -> Result<()> {
        let password_hash = self.hash_password(new).await?;
        let mut tx = self.db.begin().await?;
        sqlx::query("UPDATE users SET password_hash = ? WHERE id = ?")
            .bind(password_hash)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM sessions WHERE user_id = ?")
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        self.ended.notify_waiters();
        Ok(())
    }

    pub async fn sign_out(&self, token: &str) -> Result<()> {
        sqlx::query("DELETE FROM sessions WHERE token_hash = ?")
            .bind(hash(token).as_slice())
            .execute(&self.db)
            .await?;
        self.ended.notify_waiters();
        Ok(())
    }

    async fn open_session(&self, user_id: i64) -> Result<String> {
        let token = token()?;
        sqlx::query("DELETE FROM sessions WHERE expires_at <= ?")
            .bind(now())
            .execute(&self.db)
            .await?;
        sqlx::query("INSERT INTO sessions (token_hash, user_id, expires_at) VALUES (?, ?, ?)")
            .bind(hash(&token).as_slice())
            .bind(user_id)
            .bind(now() + SESSION_SECONDS)
            .execute(&self.db)
            .await?;
        Ok(token)
    }

    /// Many addresses can guess at once, and nobody should wait behind them.
    async fn hashing_turn(&self) -> Result<SemaphorePermit<'_>> {
        let turn = timeout(Duration::from_secs(5), self.hashing.acquire()).await;
        turn.map_err(|_| Error::TooManyAttempts)?.map_err(internal)
    }

    async fn hash_password(&self, password: &str) -> Result<String> {
        let _turn = self.hashing_turn().await?;
        let password = password.to_owned();
        tokio::task::spawn_blocking(move || {
            Argon2::default()
                .hash_password(password.as_bytes())
                .map(|hash| hash.to_string())
        })
        .await
        .map_err(internal)?
        .map_err(internal)
    }

    async fn verify_password(&self, password: &str, hash: String) -> Result<bool> {
        let _turn = self.hashing_turn().await?;
        let password = password.to_owned();
        tokio::task::spawn_blocking(move || {
            let hash = PasswordHash::new(&hash).map_err(internal)?;
            Ok(Argon2::default()
                .verify_password(password.as_bytes(), &hash)
                .is_ok())
        })
        .await
        .map_err(internal)?
    }
}

fn valid_email(email: &str) -> Result<&str> {
    let email = email.trim();
    let valid = email.len() <= 254
        && !email.contains(char::is_whitespace)
        && email
            .split_once('@')
            .is_some_and(|(user, host)| !user.is_empty() && !host.is_empty());
    if valid {
        Ok(email)
    } else {
        Err(Error::Invalid(
            "Enter an email address, like you@example.com.".into(),
        ))
    }
}

fn valid_password(password: &str) -> Result<()> {
    if password.chars().count() < MIN_PASSWORD {
        return Err(Error::Invalid(format!(
            "Use at least {MIN_PASSWORD} characters in the password."
        )));
    }
    if password.len() > MAX_PASSWORD {
        return Err(Error::Invalid(format!(
            "Use at most {MAX_PASSWORD} characters in the password."
        )));
    }
    Ok(())
}

/// 256 random bits, as text that is safe in a URL or cookie.
pub fn token() -> Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(internal)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Compares two tokens without revealing, through the time it takes, how much
/// of a wrong one is right.
pub fn same(a: &str, b: &str) -> bool {
    hash(a) == hash(b)
}

/// The SHA-256 of `content`, as programs usually write it.
pub fn digest(content: &[u8]) -> String {
    let digest = Sha256::digest(content);
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn hash(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

fn internal(err: impl std::fmt::Display) -> Error {
    Error::Internal(err.to_string())
}

/// Slows down password guessing, per address.
#[derive(Default)]
struct Attempts(Mutex<HashMap<IpAddr, (u32, Instant)>>);

impl Attempts {
    const ALLOWED: u32 = 5;
    const WINDOW: Duration = Duration::from_secs(60);

    /// Counts the attempt before it is known how it ends. Otherwise many could
    /// start at once and none would be refused.
    fn check(&self, ip: IpAddr) -> Result<()> {
        let mut attempts = self.0.lock().unwrap();
        // Forgetting old entries keeps the map from growing with every address
        // that ever failed.
        attempts.retain(|_, (_, last)| last.elapsed() < Self::WINDOW);
        let (count, last) = attempts.entry(network(ip)).or_insert((0, Instant::now()));
        if *count >= Self::ALLOWED {
            return Err(Error::TooManyAttempts);
        }
        *count += 1;
        *last = Instant::now();
        Ok(())
    }

    fn succeeded(&self, ip: IpAddr) {
        self.0.lock().unwrap().remove(&network(ip));
    }
}

/// With IPv6, everyone has more addresses than could ever be counted. All of
/// them are in the same network, and a provider gives nobody a larger one.
pub fn network(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(ip) => Ipv6Addr::from_bits(ip.to_bits() & !(u128::MAX >> 48)).into(),
        ip => ip,
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use std::os::unix::fs::PermissionsExt;

    use super::*;
    use crate::db::test_pool;

    const IP: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    const EMAIL: &str = "ana@example.com";
    const PASSWORD: &str = "a long enough password";
    const NOWHERE: &str = "/there/is/no/such/directory";

    async fn ready() -> (Auth, String) {
        let auth = Auth::new(test_pool().await, Path::new(NOWHERE))
            .await
            .unwrap();
        let setup = auth.setup_token().unwrap();
        let session = auth.set_up(IP, &setup, EMAIL, PASSWORD).await.unwrap();
        (auth, session)
    }

    #[tokio::test]
    async fn guessing_at_once_is_guessing_too() {
        let auth = Auth::new(test_pool().await, Path::new(NOWHERE))
            .await
            .unwrap();
        let setup = auth.setup_token().unwrap();
        auth.set_up(IP, &setup, EMAIL, PASSWORD).await.unwrap();
        let guesses = (0..20).map(|_| auth.sign_in(IP, EMAIL, "not the password"));
        let refused = futures_util::future::join_all(guesses).await;
        let checked = refused
            .iter()
            .filter(|result| matches!(result, Err(Error::Unauthorized(_))));
        // On a busy machine some of them give up waiting for their turn.
        assert!((1..=Attempts::ALLOWED as usize).contains(&checked.count()));

        let near = ["2001:db8::1", "2001:db8:0:1::1"].map(|ip| network(ip.parse().unwrap()));
        assert_eq!(near[0], near[1]);
        assert_ne!(near[0], network("2001:db8:1::1".parse().unwrap()));
        assert_eq!(network("::ffff:127.0.0.1".parse().unwrap()), IP);
    }

    #[tokio::test]
    async fn a_new_password_ends_the_other_sessions() {
        let auth = Auth::new(test_pool().await, Path::new(NOWHERE))
            .await
            .unwrap();
        let setup = auth.setup_token().unwrap();
        let other = auth.set_up(IP, &setup, EMAIL, PASSWORD).await.unwrap();
        let mine = auth.sign_in(IP, EMAIL, PASSWORD).await.unwrap();
        let new = "a completely new one";
        let wrong = auth.change_password(IP, &mine, "not the one", new).await;
        assert!(matches!(wrong, Err(Error::Invalid(_))));
        assert!(auth.session(&other).await.unwrap().is_some());

        let changed = auth.change_password(IP, &mine, PASSWORD, new).await;
        let copied = mine;
        let mine = changed.unwrap();
        assert!(auth.session(&mine).await.unwrap().is_some());
        assert!(auth.session(&copied).await.unwrap().is_none());
        assert!(auth.session(&other).await.unwrap().is_none());
        assert!(auth.sign_in(IP, EMAIL, PASSWORD).await.is_err());
        auth.sign_in(IP, EMAIL, new).await.unwrap();

        let (email, password) = auth.reset_password().await.unwrap();
        assert_eq!(email, EMAIL);
        assert!(auth.session(&mine).await.unwrap().is_none());
        auth.sign_in(IP, EMAIL, &password).await.unwrap();
    }

    #[tokio::test]
    async fn only_the_owner_reads_the_setup_link_until_it_is_used() {
        let dir = std::env::temp_dir().join(format!("plainship-setup-{}", token().unwrap()));
        fs::create_dir(&dir).unwrap();
        let auth = Auth::new(test_pool().await, &dir).await.unwrap();
        let addr = "127.0.0.1:4600".parse().unwrap();
        // Whatever an earlier run left there is replaced.
        fs::write(dir.join(SETUP_FILE), "old").unwrap();
        let file = auth.write_setup_link(addr).unwrap().unwrap();
        assert_eq!(
            fs::metadata(file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let link = fs::read_to_string(file).unwrap();
        let (_, setup) = link.trim().split_once("/#setup=").unwrap();
        auth.set_up(IP, setup, EMAIL, PASSWORD).await.unwrap();
        assert!(!file.exists());
        assert!(auth.write_setup_link(addr).unwrap().is_none());
        fs::remove_dir(dir).unwrap();
    }

    #[tokio::test]
    async fn setup_works_once() {
        let auth = Auth::new(test_pool().await, Path::new(NOWHERE))
            .await
            .unwrap();
        let setup = auth.setup_token().unwrap();

        let wrong = auth.set_up(IP, "wrong", EMAIL, PASSWORD).await;
        assert!(matches!(wrong, Err(Error::Forbidden(_))));

        auth.set_up(IP, &setup, EMAIL, PASSWORD).await.unwrap();
        assert!(auth.setup_token().is_none());
        let again = auth.set_up(IP, &setup, "eve@example.com", PASSWORD).await;
        assert!(matches!(again, Err(Error::Conflict(_))));

        let restarted = Auth::new(auth.db.clone(), Path::new(NOWHERE))
            .await
            .unwrap();
        assert!(restarted.setup_token().is_none());
    }

    #[tokio::test]
    async fn sessions_end_on_sign_out_and_expiry() {
        let (auth, session) = ready().await;
        assert_eq!(auth.session(&session).await.unwrap().unwrap(), EMAIL);
        assert!(auth.session("unknown").await.unwrap().is_none());

        auth.sign_out(&session).await.unwrap();
        assert!(auth.session(&session).await.unwrap().is_none());

        let session = auth.sign_in(IP, EMAIL, PASSWORD).await.unwrap();
        sqlx::query("UPDATE sessions SET expires_at = ?")
            .bind(now() - 1)
            .execute(&auth.db)
            .await
            .unwrap();
        assert!(auth.session(&session).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn guessing_is_slowed_down_per_address() {
        let (auth, _) = ready().await;
        for _ in 0..Attempts::ALLOWED {
            let guess = auth.sign_in(IP, EMAIL, "not the password").await;
            assert!(matches!(guess, Err(Error::Unauthorized(_))));
        }
        let correct = auth.sign_in(IP, EMAIL, PASSWORD).await;
        assert!(matches!(correct, Err(Error::TooManyAttempts)));

        let elsewhere = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
        assert!(auth.sign_in(elsewhere, EMAIL, PASSWORD).await.is_ok());
    }

    #[test]
    fn weak_input_is_refused() {
        assert!(valid_password("short").is_err());
        assert!(valid_password(&"a".repeat(MAX_PASSWORD + 1)).is_err());
        for email in ["", "ana", "@example.com", "ana@", "a na@example.com"] {
            assert!(valid_email(email).is_err(), "{email}");
        }
    }
}
