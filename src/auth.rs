//! First-run setup, passwords, and sessions.

mod two_factor;

use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::{self, Write},
    net::{IpAddr, Ipv6Addr, SocketAddr},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use sha2::{Digest, Sha256};
use sqlx::{Sqlite, SqlitePool, Transaction};
use tokio::{
    sync::{Notify, Semaphore, SemaphorePermit},
    time::timeout,
};

use self::two_factor::Second;
pub use self::two_factor::{NewKey, Status};
use crate::{
    activity::{Activity, Entry, Who},
    db::now,
    error::{Error, Result},
    secrets::Secrets,
};

pub const SESSION_SECONDS: i64 = 30 * 24 * 60 * 60;
const MIN_PASSWORD: usize = 12;
// Hashing cost grows with nothing but memory, but an unbounded body would
// still be copied around for no reason.
const MAX_PASSWORD: usize = 256;
pub const SETUP_FILE: &str = "setup-link";

/// How far someone got with an email and a password.
pub enum SignIn {
    /// With the new session.
    Done(String),
    /// They are right, and a code has to come with them.
    NeedsCode,
}

/// What `plainship reset-password` did.
pub struct Reset {
    pub email: String,
    pub password: String,
    pub had_two_factor: bool,
}

pub struct Auth {
    db: SqlitePool,
    secrets: Secrets,
    activity: Activity,
    /// Present only while the panel has no administrator. It lives in memory
    /// and changes on every start.
    setup_token: Mutex<Option<String>>,
    /// Where the setup link is, for whoever can read the files of the panel.
    setup_file: PathBuf,
    /// Whether another panel is about to take the place of this one.
    replaced: AtomicBool,
    attempts: Attempts,
    /// When someone with the right password wrote a wrong code, from anywhere.
    wrong_codes: Mutex<Vec<Instant>>,
    /// The two-factor key that someone is adding to an app right now.
    pending: Mutex<Option<two_factor::Pending>>,
    /// Tells the open streams to look at their session again.
    ended: Notify,
    /// Each hash takes about 19 MB, so parallel attempts are limited to keep
    /// the panel small.
    hashing: Semaphore,
}

impl Auth {
    pub async fn new(db: SqlitePool, data: &Path, secrets: Secrets) -> Result<Self> {
        let users: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
            .fetch_one(&db)
            .await?;
        let setup_token = if users == 0 { Some(token()?) } else { None };
        Ok(Self {
            activity: Activity::new(db.clone()),
            db,
            secrets,
            setup_token: Mutex::new(setup_token),
            setup_file: data.join(SETUP_FILE),
            replaced: AtomicBool::new(false),
            attempts: Attempts::default(),
            wrong_codes: Mutex::default(),
            pending: Mutex::default(),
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
        self.check_setup(ip, token)?;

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
        self.record(Who::Person, ip, "Created the account").await;
        self.open_session(inserted).await
    }

    /// Whether someone has the setup link, and it still leads somewhere.
    pub fn check_setup(&self, ip: IpAddr, token: &str) -> Result<()> {
        let expected = self.setup_token().ok_or_else(|| {
            Error::Conflict("Plainship is already set up. Sign in instead.".into())
        })?;
        self.attempts.check(ip)?;
        if !same(token, &expected) {
            return Err(Error::Forbidden(
                "This setup link is not valid. Restart Plainship to get another one.",
            ));
        }
        self.attempts.succeeded(ip);
        if self.replaced.load(Ordering::SeqCst) {
            return Err(Error::Conflict(
                "Another panel is coming back here. Wait a moment, and sign in.".into(),
            ));
        }
        Ok(())
    }

    /// Nobody can create an account that would be lost a moment later.
    pub fn set_replaced(&self, replaced: bool) {
        self.replaced.store(replaced, Ordering::SeqCst);
    }

    /// Opens no session until everything is right. The password comes again with
    /// the code, so there is nothing to remember about someone in between.
    pub async fn sign_in(
        &self,
        ip: IpAddr,
        email: &str,
        password: &str,
        code: Option<&str>,
    ) -> Result<SignIn> {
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
            let text = "Tried to sign in with a wrong email or password";
            self.record(Who::Visitor, ip, text).await;
            return Err(Error::Unauthorized("Wrong email or password."));
        }
        let text = match self.use_code(id, code).await? {
            Second::NotNeeded | Second::App => "Signed in",
            Second::Recovery => "Signed in with a recovery code",
            // It still counts as an attempt, or knowing the password would be
            // enough to guess codes forever.
            Second::Missing => return Ok(SignIn::NeedsCode),
            Second::Wrong => {
                let text = "Tried to sign in with the right password and a wrong code";
                self.record(Who::Visitor, ip, text).await;
                return Err(Error::Unauthorized(
                    "That code is not right, or it was used before. Write the newest one.",
                ));
            }
        };
        self.attempts.succeeded(ip);
        let session = self.open_session(id).await?;
        self.record(Who::Person, ip, text).await;
        Ok(SignIn::Done(session))
    }

    async fn record(&self, who: Who, ip: IpAddr, text: &str) {
        let entry = Entry {
            who,
            address: Some(ip),
            app: None,
            text,
            worked: who != Who::Visitor,
        };
        self.activity.record(entry).await;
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
        let id = self.check_password(ip, session, current).await?;
        let password_hash = self.hash_password(new).await?;
        let mut tx = self.db.begin().await?;
        set_password(&mut tx, id, &password_hash).await?;
        tx.commit().await?;
        self.ended.notify_waiters();
        self.open_session(id).await
    }

    /// Asks someone who is signed in for the password again. Returns who it is.
    async fn check_password(&self, ip: IpAddr, session: &str, password: &str) -> Result<i64> {
        self.attempts.check(ip)?;
        let (id, password_hash) = self.user_of(session).await?;
        if password.len() > MAX_PASSWORD || !self.verify_password(password, password_hash).await? {
            return Err(Error::Invalid("The current password is not right.".into()));
        }
        self.attempts.succeeded(ip);
        Ok(id)
    }

    /// The assistant and MCP clients have no session, so they get no further.
    async fn user_of(&self, session: &str) -> Result<(i64, String)> {
        sqlx::query_as(
            "SELECT users.id, users.password_hash FROM sessions
             JOIN users ON users.id = sessions.user_id
             WHERE sessions.token_hash = ? AND sessions.expires_at > ?",
        )
        .bind(hash(session).as_slice())
        .bind(now())
        .fetch_optional(&self.db)
        .await?
        .ok_or(Error::Unauthorized("Sign in to continue."))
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
        hash_password(password).await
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

/// For someone who can no longer sign in, but controls the server. It needs
/// nothing else to work, not even the key that opens the secrets.
pub async fn reset_password(db: &SqlitePool) -> Result<Reset> {
    let user: Option<(i64, String)> = sqlx::query_as("SELECT id, email FROM users LIMIT 1")
        .fetch_optional(db)
        .await?;
    let Some((id, email)) = user else {
        return Err(Error::Conflict(
            "There is no account yet. Restart Plainship to get a setup link.".into(),
        ));
    };
    let password = token()?[..24].to_owned();
    let password_hash = hash_password(&password).await?;
    let mut tx = db.begin().await?;
    set_password(&mut tx, id, &password_hash).await?;
    let had_two_factor = two_factor::forget(&mut tx, id).await?;
    tx.commit().await?;
    let text = if had_two_factor {
        "Reset the password and turned off two-factor sign-in"
    } else {
        "Reset the password"
    };
    let entry = Entry {
        who: Who::Person,
        address: None,
        app: None,
        text,
        worked: true,
    };
    Activity::new(db.clone()).record(entry).await;
    Ok(Reset {
        email,
        password,
        had_two_factor,
    })
}

async fn hash_password(password: &str) -> Result<String> {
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

/// Ends every session too, and the access of other programs. Whoever got in
/// before could have left one of those behind.
async fn set_password(
    tx: &mut Transaction<'_, Sqlite>,
    user_id: i64,
    password_hash: &str,
) -> Result<()> {
    sqlx::query("UPDATE users SET password_hash = ? WHERE id = ?")
        .bind(password_hash)
        .bind(user_id)
        .execute(&mut **tx)
        .await?;
    end_access(tx, user_id).await
}

async fn end_access(tx: &mut Transaction<'_, Sqlite>, user_id: i64) -> Result<()> {
    sqlx::query("DELETE FROM sessions WHERE user_id = ?")
        .bind(user_id)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM access_tokens")
        .execute(&mut **tx)
        .await?;
    Ok(())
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

pub fn hash(token: &str) -> [u8; 32] {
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

    pub const IP: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    pub const EMAIL: &str = "ana@example.com";
    pub const PASSWORD: &str = "a long enough password";
    const NOWHERE: &str = "/there/is/no/such/directory";

    pub async fn ready() -> (Auth, String) {
        let auth = Auth::new(test_pool().await, Path::new(NOWHERE), Secrets::test())
            .await
            .unwrap();
        let setup = auth.setup_token().unwrap();
        let session = auth.set_up(IP, &setup, EMAIL, PASSWORD).await.unwrap();
        (auth, session)
    }

    /// Signs in without two-factor.
    async fn enter(auth: &Auth, ip: IpAddr, password: &str) -> Result<String> {
        match auth.sign_in(ip, EMAIL, password, None).await? {
            SignIn::Done(session) => Ok(session),
            SignIn::NeedsCode => panic!("two-factor is off"),
        }
    }

    #[tokio::test]
    async fn guessing_at_once_is_guessing_too() {
        let auth = Auth::new(test_pool().await, Path::new(NOWHERE), Secrets::test())
            .await
            .unwrap();
        let setup = auth.setup_token().unwrap();
        auth.set_up(IP, &setup, EMAIL, PASSWORD).await.unwrap();
        let guesses = (0..20).map(|_| enter(&auth, IP, "not the password"));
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
        let auth = Auth::new(test_pool().await, Path::new(NOWHERE), Secrets::test())
            .await
            .unwrap();
        let setup = auth.setup_token().unwrap();
        let other = auth.set_up(IP, &setup, EMAIL, PASSWORD).await.unwrap();
        let mine = enter(&auth, IP, PASSWORD).await.unwrap();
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
        assert!(enter(&auth, IP, PASSWORD).await.is_err());
        enter(&auth, IP, new).await.unwrap();

        let reset = reset_password(&auth.db).await.unwrap();
        assert_eq!(reset.email, EMAIL);
        assert!(auth.session(&mine).await.unwrap().is_none());
        enter(&auth, IP, &reset.password).await.unwrap();
    }

    #[tokio::test]
    async fn only_the_owner_reads_the_setup_link_until_it_is_used() {
        let dir = std::env::temp_dir().join(format!("plainship-setup-{}", token().unwrap()));
        fs::create_dir(&dir).unwrap();
        let auth = Auth::new(test_pool().await, &dir, Secrets::test())
            .await
            .unwrap();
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
        let auth = Auth::new(test_pool().await, Path::new(NOWHERE), Secrets::test())
            .await
            .unwrap();
        let setup = auth.setup_token().unwrap();

        let wrong = auth.set_up(IP, "wrong", EMAIL, PASSWORD).await;
        assert!(matches!(wrong, Err(Error::Forbidden(_))));

        auth.set_up(IP, &setup, EMAIL, PASSWORD).await.unwrap();
        assert!(auth.setup_token().is_none());
        let again = auth.set_up(IP, &setup, "eve@example.com", PASSWORD).await;
        assert!(matches!(again, Err(Error::Conflict(_))));

        let restarted = Auth::new(auth.db.clone(), Path::new(NOWHERE), Secrets::test())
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

        let session = enter(&auth, IP, PASSWORD).await.unwrap();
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
            let guess = enter(&auth, IP, "not the password").await;
            assert!(matches!(guess, Err(Error::Unauthorized(_))));
        }
        let correct = enter(&auth, IP, PASSWORD).await;
        assert!(matches!(correct, Err(Error::TooManyAttempts)));

        let elsewhere = IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1));
        assert!(enter(&auth, elsewhere, PASSWORD).await.is_ok());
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
