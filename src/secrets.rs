//! Encrypts what must not be readable in a copy of the database.

use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};

use crate::error::{Error, Result};

const NONCE_BYTES: usize = 24;

#[derive(Clone)]
pub struct Secrets(XChaCha20Poly1305);

impl Secrets {
    /// Reads the key in `dir`, creating it the first time.
    pub fn open(dir: &Path) -> io::Result<Self> {
        let path = dir.join("secret.key");
        let key = match fs::read(&path) {
            Ok(key) => key,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let key = random::<32>()?;
                // Half a key would look like a damaged one from then on.
                let next = dir.join("secret.key.next");
                let mut file = OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .mode(0o600)
                    .open(&next)?;
                file.write_all(&key)?;
                file.sync_all()?;
                fs::rename(next, &path)?;
                fs::File::open(dir)?.sync_all()?;
                key.to_vec()
            }
            Err(err) => return Err(err),
        };
        let cipher = XChaCha20Poly1305::new_from_slice(&key)
            .map_err(|_| io::Error::other(format!("{} is damaged", path.display())))?;
        Ok(Self(cipher))
    }

    pub fn from_key(key: [u8; 32]) -> Self {
        Self(XChaCha20Poly1305::new(&key.into()))
    }

    #[cfg(test)]
    pub fn test() -> Self {
        Self(XChaCha20Poly1305::new(&[7; 32].into()))
    }

    /// `context` says what the value is for. Decrypting requires the same one,
    /// so a value moved to another place in the database is refused.
    pub fn encrypt(&self, context: &str, value: &str) -> Result<Vec<u8>> {
        self.seal(context.as_bytes(), value.as_bytes())
    }

    /// The same, for what is not text.
    pub fn seal(&self, context: &[u8], value: &[u8]) -> Result<Vec<u8>> {
        let nonce = random::<NONCE_BYTES>().map_err(|err| Error::Internal(err.to_string()))?;
        let payload = Payload {
            msg: value,
            aad: context,
        };
        let encrypted = self
            .0
            .encrypt(&XNonce::from(nonce), payload)
            .map_err(|_| Error::Internal("Could not encrypt a secret.".into()))?;
        Ok([&nonce[..], &encrypted].concat())
    }

    pub fn decrypt(&self, context: &str, stored: &[u8]) -> Result<String> {
        let unreadable = || {
            Error::Internal(
                "A stored secret cannot be read. Check that secret.key in the data directory is \
                 the original one."
                    .into(),
            )
        };
        let value = self
            .open_sealed(context.as_bytes(), stored)
            .ok_or_else(unreadable)?;
        String::from_utf8(value).map_err(|_| unreadable())
    }

    /// What `seal` returned, unless the key or the context is another one.
    pub fn open_sealed(&self, context: &[u8], stored: &[u8]) -> Option<Vec<u8>> {
        let (nonce, encrypted) = stored.split_first_chunk::<NONCE_BYTES>()?;
        let payload = Payload {
            msg: encrypted,
            aad: context,
        };
        self.0.decrypt(&XNonce::from(*nonce), payload).ok()
    }
}

pub fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_only_open_with_their_key_and_in_their_place() {
        let dir = std::env::temp_dir().join(format!("plainship-secrets-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let secrets = Secrets::open(&dir).unwrap();
        let stored = secrets.encrypt("env/1/TOKEN", "hunter2").unwrap();
        assert!(!stored.windows(7).any(|part| part == b"hunter2"));

        let again = Secrets::open(&dir).unwrap();
        assert_eq!(again.decrypt("env/1/TOKEN", &stored).unwrap(), "hunter2");
        assert!(again.decrypt("env/2/TOKEN", &stored).is_err());
        assert!(again.decrypt("env/1/TOKEN", b"short").is_err());

        fs::remove_file(dir.join("secret.key")).unwrap();
        let other = Secrets::open(&dir).unwrap();
        assert!(other.decrypt("env/1/TOKEN", &stored).is_err());
        fs::remove_dir_all(&dir).unwrap();
    }
}
