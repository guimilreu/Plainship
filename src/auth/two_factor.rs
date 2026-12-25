//! The second step of signing in: codes from an authenticator app, as RFC 6238
//! describes them, and recovery codes for when there is no app.

use std::{
    net::IpAddr,
    time::{Duration, Instant},
};

use hmac::{Hmac, KeyInit, Mac};
use serde::Serialize;
use sha1::Sha1;
use sqlx::{Sqlite, Transaction};

use super::{Auth, end_access, hash, internal, same};
use crate::{
    db::now,
    error::{Error, Result},
};

const STEP_SECONDS: i64 = 30;
/// How far the clock of a phone can be from the one of the server, in steps.
const TOLERANCE: i64 = 1;
const SECRET_BYTES: usize = 20;
const RECOVERY_CODES: usize = 10;
/// 80 random bits, which nobody can find from a hash.
const RECOVERY_BYTES: usize = 10;
/// How long someone has to scan the code and write the first one.
const PENDING: Duration = Duration::from_secs(15 * 60);
/// How many codes the account can try, from all addresses together.
const MAX_CODES: usize = 20;
const CODES_WINDOW: Duration = Duration::from_secs(60 * 60);
const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/// A key that no code proved yet.
pub(super) struct Pending {
    /// The session that asked for it.
    session: [u8; 32],
    secret: [u8; SECRET_BYTES],
    since: Instant,
}

#[derive(Serialize)]
pub struct NewKey {
    /// As text, for who cannot scan it.
    secret: String,
    /// What the app shows next to the codes.
    account: String,
}

#[derive(Debug, PartialEq, Serialize)]
pub struct Status {
    pub enabled: bool,
    pub recovery_codes: i64,
}

#[derive(Debug, PartialEq)]
pub(super) enum Second {
    /// The password is enough.
    NotNeeded,
    Missing,
    Wrong,
    App,
    Recovery,
}

impl Auth {
    pub async fn two_factor(&self) -> Result<Status> {
        let (enabled, recovery_codes) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM two_factor), (SELECT count(*) FROM recovery_codes)",
        )
        .fetch_one(&self.db)
        .await?;
        Ok(Status {
            enabled,
            recovery_codes,
        })
    }

    /// Makes a key. Nothing changes until `confirm_two_factor`, because the app
    /// may not have it.
    pub async fn start_two_factor(
        &self,
        ip: IpAddr,
        session: &str,
        password: &str,
    ) -> Result<NewKey> {
        self.check_password(ip, session, password).await?;
        if self.two_factor().await?.enabled {
            return Err(already_on());
        }
        let account = self.session(session).await?.unwrap_or_default();
        let secret = random()?;
        *self.pending.lock().unwrap() = Some(Pending {
            session: hash(session),
            secret,
            since: Instant::now(),
        });
        Ok(NewKey {
            secret: base32(&secret),
            account,
        })
    }

    /// Turns it on, and signs out every other device. Returns a new session
    /// for this one, and the recovery codes, which cannot be seen again.
    pub async fn confirm_two_factor(
        &self,
        ip: IpAddr,
        session: &str,
        code: &str,
    ) -> Result<(String, Vec<String>)> {
        self.attempts.check(ip)?;
        let (user_id, _) = self.user_of(session).await?;
        let secret = {
            let pending = self.pending.lock().unwrap();
            pending
                .as_ref()
                .filter(|p| p.session == hash(session) && p.since.elapsed() < PENDING)
                .map(|pending| pending.secret)
        };
        let secret = secret.ok_or_else(|| {
            Error::Conflict("That took too long. Start again to get another key.".into())
        })?;
        let step = step_of(&secret, code, now(), 0).ok_or_else(|| {
            Error::Invalid(
                "That code is not right. Check that the clock of your phone is right, and write \
                 the newest one."
                    .into(),
            )
        })?;
        let sealed = self.secrets.encrypt(&context(user_id), &base32(&secret))?;

        let mut tx = self.db.begin().await?;
        let added = sqlx::query(
            "INSERT INTO two_factor (user_id, secret, last_step) VALUES (?, ?, ?)
             ON CONFLICT DO NOTHING",
        )
        .bind(user_id)
        .bind(sealed)
        .bind(step)
        .execute(&mut *tx)
        .await?;
        if added.rows_affected() == 0 {
            return Err(already_on());
        }
        let codes = replace_codes(&mut tx, user_id).await?;
        end_access(&mut tx, user_id).await?;
        tx.commit().await?;
        *self.pending.lock().unwrap() = None;
        self.ended.notify_waiters();
        self.attempts.succeeded(ip);
        Ok((self.open_session(user_id).await?, codes))
    }

    /// The codes from before stop working.
    pub async fn renew_recovery_codes(
        &self,
        ip: IpAddr,
        session: &str,
        password: &str,
    ) -> Result<Vec<String>> {
        let user_id = self.check_password(ip, session, password).await?;
        if !self.two_factor().await?.enabled {
            return Err(Error::Conflict(
                "Two-factor sign-in is off, so there are no recovery codes.".into(),
            ));
        }
        let mut tx = self.db.begin().await?;
        let codes = replace_codes(&mut tx, user_id).await?;
        tx.commit().await?;
        Ok(codes)
    }

    pub async fn turn_off_two_factor(
        &self,
        ip: IpAddr,
        session: &str,
        password: &str,
    ) -> Result<()> {
        let user_id = self.check_password(ip, session, password).await?;
        let mut tx = self.db.begin().await?;
        forget(&mut tx, user_id).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Checks what came with the right password. A code that is right does not
    /// work again after this.
    pub(super) async fn use_code(&self, user_id: i64, code: Option<&str>) -> Result<Second> {
        let stored: Option<(Vec<u8>, i64)> =
            sqlx::query_as("SELECT secret, last_step FROM two_factor WHERE user_id = ?")
                .bind(user_id)
                .fetch_optional(&self.db)
                .await?;
        let Some((sealed, last_step)) = stored else {
            return Ok(Second::NotNeeded);
        };
        let Some(code) = code.filter(|code| !code.trim().is_empty()) else {
            return Ok(Second::Missing);
        };
        if let Some(code) = recovery_code(code) {
            let used =
                sqlx::query("DELETE FROM recovery_codes WHERE user_id = ? AND code_hash = ?")
                    .bind(user_id)
                    .bind(hash(&code).as_slice())
                    .execute(&self.db)
                    .await?;
            return Ok(match used.rows_affected() {
                0 => Second::Wrong,
                _ => Second::Recovery,
            });
        }
        // Only someone with the password gets here, so a stranger cannot use this
        // to keep the owner out. The recovery codes above are too long to guess.
        self.count_code()?;
        let secret = self.secrets.decrypt(&context(user_id), &sealed)?;
        let secret = from_base32(&secret)
            .ok_or_else(|| Error::Internal("The stored two-factor key is damaged.".into()))?;
        let Some(step) = step_of(&secret, code, now(), last_step) else {
            return Ok(Second::Wrong);
        };
        // The condition decides who wins if two people use it at once.
        let used = sqlx::query(
            "UPDATE two_factor SET last_step = ?1 WHERE user_id = ?2 AND last_step < ?1",
        )
        .bind(step)
        .bind(user_id)
        .execute(&self.db)
        .await?;
        Ok(match used.rows_affected() {
            0 => Second::Wrong,
            _ => {
                self.wrong_codes.lock().unwrap().clear();
                Second::App
            }
        })
    }

    /// Counts a code before it is known whether it is right, like `Attempts`.
    /// Many addresses together must not get more tries than one.
    fn count_code(&self) -> Result<()> {
        let mut codes = self.wrong_codes.lock().unwrap();
        codes.retain(|at| at.elapsed() < CODES_WINDOW);
        if codes.len() >= MAX_CODES {
            return Err(Error::Conflict(
                "Too many wrong codes. Try again in an hour, or use a recovery code.".into(),
            ));
        }
        codes.push(Instant::now());
        Ok(())
    }
}

/// Whether it was on.
pub(super) async fn forget(tx: &mut Transaction<'_, Sqlite>, user_id: i64) -> Result<bool> {
    sqlx::query("DELETE FROM recovery_codes WHERE user_id = ?")
        .bind(user_id)
        .execute(&mut **tx)
        .await?;
    let removed = sqlx::query("DELETE FROM two_factor WHERE user_id = ?")
        .bind(user_id)
        .execute(&mut **tx)
        .await?;
    Ok(removed.rows_affected() > 0)
}

async fn replace_codes(tx: &mut Transaction<'_, Sqlite>, user_id: i64) -> Result<Vec<String>> {
    sqlx::query("DELETE FROM recovery_codes WHERE user_id = ?")
        .bind(user_id)
        .execute(&mut **tx)
        .await?;
    let mut codes = Vec::new();
    for _ in 0..RECOVERY_CODES {
        let code = base32(&random::<RECOVERY_BYTES>()?).to_lowercase();
        sqlx::query("INSERT INTO recovery_codes (code_hash, user_id) VALUES (?, ?)")
            .bind(hash(&code).as_slice())
            .bind(user_id)
            .execute(&mut **tx)
            .await?;
        let groups = [&code[..4], &code[4..8], &code[8..12], &code[12..]];
        codes.push(groups.join("-"));
    }
    Ok(codes)
}

fn already_on() -> Error {
    Error::Conflict("Two-factor sign-in is already on.".into())
}

fn context(user_id: i64) -> String {
    format!("two-factor/{user_id}")
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(internal)?;
    Ok(bytes)
}

/// A recovery code as it was made, however someone writes it. Nothing for what
/// cannot be one, like a code from an app.
fn recovery_code(text: &str) -> Option<String> {
    let code: String = text
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_lowercase())
        .take(RECOVERY_BYTES * 8 / 5 + 1)
        .collect();
    (code.len() == RECOVERY_BYTES * 8 / 5).then_some(code)
}

/// The step that `code` is for, among the ones around now and after `last`.
fn step_of(secret: &[u8], code: &str, now: i64, last: i64) -> Option<i64> {
    let code: String = code
        .chars()
        .filter(|c| !c.is_whitespace())
        .take(7)
        .collect();
    let current = now.div_euclid(STEP_SECONDS);
    (current - TOLERANCE..=current + TOLERANCE)
        .filter(|&step| step > last)
        .find(|&step| same(&code, &format!("{:06}", number(secret, step) % 1_000_000)))
}

/// The number of RFC 4226, before it is cut to some digits.
fn number(secret: &[u8], step: i64) -> u32 {
    let mut mac = Hmac::<Sha1>::new_from_slice(secret).expect("HMAC takes keys of any size");
    mac.update(&step.to_be_bytes());
    let digest = mac.finalize().into_bytes();
    let start = usize::from(digest[digest.len() - 1] & 0xf);
    let bytes = [
        digest[start],
        digest[start + 1],
        digest[start + 2],
        digest[start + 3],
    ];
    u32::from_be_bytes(bytes) & 0x7fff_ffff
}

/// For sizes that are a multiple of 5, which need no padding.
fn base32(bytes: &[u8]) -> String {
    let mut text = String::new();
    for chunk in bytes.chunks(5) {
        let bits = chunk.iter().fold(0u64, |bits, &b| bits << 8 | u64::from(b));
        for index in (0..8).rev() {
            text.push(char::from(ALPHABET[(bits >> (index * 5) & 31) as usize]));
        }
    }
    text
}

fn from_base32(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    for chunk in text.as_bytes().chunks(8) {
        let mut bits = 0u64;
        for letter in chunk {
            bits = bits << 5 | ALPHABET.iter().position(|a| a == letter)? as u64;
        }
        bytes.extend_from_slice(&bits.to_be_bytes()[3..]);
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::{
        super::{
            Attempts, SignIn, reset_password,
            tests::{EMAIL, IP, PASSWORD, ready},
        },
        *,
    };
    use crate::activity::{Activity, Filter, Who};

    /// The code that an app would show some steps from now.
    fn code(secret: &str, ahead: i64) -> String {
        let step = now() / STEP_SECONDS + ahead;
        let number = number(&from_base32(secret).unwrap(), step);
        format!("{:06}", number % 1_000_000)
    }

    async fn turned_on() -> (Auth, String, String, Vec<String>) {
        let (auth, session) = ready().await;
        let key = auth.start_two_factor(IP, &session, PASSWORD).await.unwrap();
        // The earliest one that works, to leave the later ones for the test.
        let first = code(&key.secret, -1);
        let confirmed = auth.confirm_two_factor(IP, &session, &first).await;
        let (session, codes) = confirmed.unwrap();
        (auth, session, key.secret, codes)
    }

    #[test]
    fn codes_are_the_ones_of_the_rfc() {
        let secret = b"12345678901234567890";
        for (time, expected) in [
            (59, 94_287_082),
            (1_111_111_109, 7_081_804),
            (1_111_111_111, 14_050_471),
            (1_234_567_890, 89_005_924),
            (2_000_000_000, 69_279_037),
            (20_000_000_000, 65_353_130),
        ] {
            assert_eq!(number(secret, time / 30) % 100_000_000, expected);
            let short = format!("{:06}", expected % 1_000_000);
            assert_eq!(step_of(secret, &short, time, 0), Some(time / 30));
            assert_eq!(step_of(secret, &short, time + 30, 0), Some(time / 30));
            assert_eq!(step_of(secret, &short, time - 30, 0), Some(time / 30));
            assert_eq!(step_of(secret, &short, time + 60, 0), None);
            assert_eq!(step_of(secret, &short, time - 60, 0), None);
            assert_eq!(step_of(secret, &short, time, time / 30), None);
        }
    }

    #[test]
    fn keys_are_written_like_apps_read_them() {
        assert_eq!(base32(b"foobafooba"), "MZXW6YTBMZXW6YTB");
        assert_eq!(from_base32("MZXW6YTBMZXW6YTB").unwrap(), b"foobafooba");
        assert_eq!(
            recovery_code(" ABCD-efgh ijkl-mnop").as_deref(),
            Some("abcdefghijklmnop")
        );
        assert!(recovery_code("123 456").is_none());
        assert!(recovery_code(&"a".repeat(10_000)).is_none());
    }

    #[tokio::test]
    async fn turning_it_on_needs_the_password_and_a_code() {
        let (auth, session) = ready().await;
        let other = match auth.sign_in(IP, EMAIL, PASSWORD, None).await.unwrap() {
            SignIn::Done(session) => session,
            SignIn::NeedsCode => panic!("it is not on yet"),
        };
        assert!(auth.start_two_factor(IP, &session, "wrong").await.is_err());
        let key = auth.start_two_factor(IP, &session, PASSWORD).await.unwrap();
        let first = code(&key.secret, 0);
        // Only whoever gave the password can go on.
        assert!(auth.confirm_two_factor(IP, &other, &first).await.is_err());
        let far = code(&key.secret, 5);
        assert!(auth.confirm_two_factor(IP, &session, &far).await.is_err());
        assert!(!auth.two_factor().await.unwrap().enabled);

        let confirmed = auth.confirm_two_factor(IP, &session, &first).await;
        let (new, codes) = confirmed.unwrap();
        assert_eq!(codes.len(), RECOVERY_CODES);
        for ended in [&session, &other] {
            assert!(auth.session(ended).await.unwrap().is_none());
        }
        assert!(auth.session(&new).await.unwrap().is_some());

        let stored: Vec<u8> = sqlx::query_scalar("SELECT secret FROM two_factor")
            .fetch_one(&auth.db)
            .await
            .unwrap();
        let secret = key.secret.as_bytes();
        assert!(!stored.windows(secret.len()).any(|part| part == secret));
    }

    #[tokio::test]
    async fn a_code_opens_one_session() {
        let (auth, _, secret, codes) = turned_on().await;
        let count = async || {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM sessions")
                .fetch_one(&auth.db)
                .await
                .unwrap()
        };
        assert_eq!(count().await, 1);
        let asked = auth.sign_in(IP, EMAIL, PASSWORD, None).await.unwrap();
        assert!(matches!(asked, SignIn::NeedsCode));
        assert_eq!(count().await, 1);

        let next = code(&secret, 0);
        let wrong = auth.sign_in(IP, EMAIL, "not the one", Some(&next)).await;
        assert!(matches!(wrong, Err(Error::Unauthorized(_))));
        let both = futures_util::future::join_all(
            (0..2).map(|_| auth.sign_in(IP, EMAIL, PASSWORD, Some(&next))),
        )
        .await;
        assert_eq!(both.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(count().await, 2);

        let recovery = Some(codes[3].as_str());
        auth.sign_in(IP, EMAIL, PASSWORD, recovery).await.unwrap();
        let again = auth.sign_in(IP, EMAIL, PASSWORD, recovery).await;
        assert!(matches!(again, Err(Error::Unauthorized(_))));
        assert_eq!(auth.two_factor().await.unwrap().recovery_codes, 9);
    }

    #[tokio::test]
    async fn guessing_codes_is_slowed_down_with_the_password() {
        let (auth, _, secret, _) = turned_on().await;
        auth.sign_in(IP, EMAIL, PASSWORD, None).await.unwrap();
        for _ in 1..Attempts::ALLOWED {
            // The right password in between does not start the count again.
            let guess = auth.sign_in(IP, EMAIL, PASSWORD, Some("12345")).await;
            assert!(matches!(guess, Err(Error::Unauthorized(_))));
        }
        let right = code(&secret, 0);
        for (password, code) in [(PASSWORD, None), ("wrong", None), (PASSWORD, Some(&*right))] {
            let refused = auth.sign_in(IP, EMAIL, password, code).await;
            assert!(matches!(refused, Err(Error::TooManyAttempts)));
        }
        let visitor = Filter {
            who: Some(Who::Visitor),
            ..Filter::default()
        };
        let activity = Activity::new(auth.db.clone());
        let entries = activity.list(&visitor).await.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].times, i64::from(Attempts::ALLOWED) - 1);
    }

    #[tokio::test]
    async fn many_addresses_get_no_more_tries_than_one() {
        let (auth, _, _, recovery) = turned_on().await;
        let wrong = |n: usize| {
            let from = IpAddr::from([10, 0, 0, n as u8]);
            auth.sign_in(from, EMAIL, PASSWORD, Some("000000"))
        };
        for n in 0..MAX_CODES {
            assert!(matches!(wrong(n).await, Err(Error::Unauthorized(_))));
        }
        assert!(matches!(wrong(MAX_CODES).await, Err(Error::Conflict(_))));
        let entered = auth.sign_in(IP, EMAIL, PASSWORD, Some(&recovery[0])).await;
        assert!(matches!(entered.unwrap(), SignIn::Done(_)));
    }

    #[tokio::test]
    async fn a_new_password_ends_the_access_of_programs() {
        let (auth, ..) = turned_on().await;
        sqlx::query(
            "INSERT INTO access_tokens (name, token_hash, created_at) VALUES ('x', x'00', 0)",
        )
        .execute(&auth.db)
        .await
        .unwrap();
        reset_password(&auth.db).await.unwrap();
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM access_tokens")
            .fetch_one(&auth.db)
            .await
            .unwrap();
        assert_eq!(left, 0);
    }

    #[tokio::test]
    async fn new_codes_replace_the_old_and_there_is_a_way_back_in() {
        let (auth, session, _, old) = turned_on().await;
        assert!(
            auth.renew_recovery_codes(IP, &session, "wrong")
                .await
                .is_err()
        );
        let new = auth.renew_recovery_codes(IP, &session, PASSWORD).await;
        let new = new.unwrap();
        let refused = auth.sign_in(IP, EMAIL, PASSWORD, Some(&old[0])).await;
        assert!(refused.is_err());
        let entered = auth.sign_in(IP, EMAIL, PASSWORD, Some(&new[0])).await;
        entered.unwrap();

        assert!(
            auth.turn_off_two_factor(IP, &session, "wrong")
                .await
                .is_err()
        );
        auth.turn_off_two_factor(IP, &session, PASSWORD)
            .await
            .unwrap();
        let entered = auth.sign_in(IP, EMAIL, PASSWORD, None).await.unwrap();
        assert!(matches!(entered, SignIn::Done(_)));

        let (auth, ..) = turned_on().await;
        let reset = reset_password(&auth.db).await.unwrap();
        assert!(reset.had_two_factor);
        let entered = auth.sign_in(IP, EMAIL, &reset.password, None).await;
        assert!(matches!(entered.unwrap(), SignIn::Done(_)));
        let status = auth.two_factor().await.unwrap();
        assert_eq!((status.enabled, status.recovery_codes), (false, 0));
        assert!(!reset_password(&auth.db).await.unwrap().had_two_factor);
    }
}
