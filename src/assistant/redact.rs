//! Keeps secrets on this server. Everything that a model or an MCP client reads
//! goes through here first.

use serde_json::Value;

/// Shorter values are words, numbers and switches like `true` or `3000`. To
/// hide them would make every answer useless and protect nothing.
const SHORTEST: usize = 6;
/// When the name says that it is a secret, only what is too short to be one is
/// let through.
const SHORTEST_SECRET: usize = 3;
/// A line of a key in several lines, which logs show one by one.
const SHORTEST_LINE: usize = 12;

pub const HIDDEN: &str = "[hidden]";

#[derive(Default)]
pub struct Redactor {
    /// Each value in all the ways it can be written, the longest first.
    values: Vec<String>,
}

impl Redactor {
    /// Hides `value`, which is known as `name`.
    pub fn hide(&mut self, name: &str, value: &str) {
        let shortest = if is_secret_name(name) {
            SHORTEST_SECRET
        } else {
            SHORTEST
        };
        self.add(value, shortest);
        let mut lines = value.lines();
        if lines.nth(1).is_some() {
            for line in value.lines() {
                self.add(line, SHORTEST_LINE);
            }
        }
        // Programs print the parts of an address apart.
        if let Some(password) = password_in(value) {
            self.add(password, SHORTEST_SECRET);
            self.add(&decode(password), SHORTEST_SECRET);
        }
    }

    fn add(&mut self, value: &str, shortest: usize) {
        let value = value.trim();
        if value.len() < shortest {
            return;
        }
        let quoted = Value::from(value).to_string();
        let quoted = quoted[1..quoted.len() - 1].to_owned();
        let mut ways = vec![value.to_owned(), quoted, percent(value)];
        if value.len() >= SHORTEST {
            // It looks different after a text like `user:`.
            for skipped in 0..3 {
                ways.extend(base64(&value.as_bytes()[skipped..]));
            }
        }
        for way in ways {
            if !self.values.contains(&way) {
                self.values.push(way);
            }
        }
        self.values
            .sort_by_key(|value| std::cmp::Reverse(value.len()));
    }

    pub fn text(&self, text: &str) -> String {
        let mut clean = text.to_owned();
        for value in &self.values {
            if clean.contains(value.as_str()) {
                clean = clean.replace(value.as_str(), HIDDEN);
            }
        }
        hide_known_shapes(&clean)
    }

    pub fn json(&self, value: &mut Value) {
        match value {
            Value::String(text) => *text = self.text(text),
            Value::Array(values) => values.iter_mut().for_each(|value| self.json(value)),
            Value::Object(fields) => {
                for (name, value) in fields {
                    if is_secret_name(name) && value.is_string() {
                        *value = HIDDEN.into();
                    } else {
                        self.json(value);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Whether a variable or a field with this name usually holds a secret.
pub fn is_secret_name(name: &str) -> bool {
    let name = name.to_lowercase();
    // The key of a backup is where it is, and models need it to restore one.
    if name == "key" || name.contains("public") {
        return false;
    }
    [
        "password",
        "passwd",
        "passphrase",
        "secret",
        "token",
        "credential",
        "private",
        "webhook",
        "connection",
        "dsn",
        "salt",
        "cookie",
        "database_url",
    ]
    .iter()
    .any(|part| name.contains(part))
        || ["key", "pass", "pwd", "auth"]
            .iter()
            .any(|word| name.split(['_', '-', '.', ' ']).any(|part| part == *word))
        || name.ends_with("apikey")
}

/// What a person is about to send, when it looks like a secret.
pub fn looks_secret(text: &str) -> bool {
    if hide_known_shapes(text) != text {
        return true;
    }
    let words: Vec<_> = text.split_whitespace().collect();
    words.iter().enumerate().any(|(index, word)| {
        // Like "PASSWORD=abc" and "senha: abc".
        let named = word
            .split_once(['=', ':'])
            .is_some_and(|(name, value)| names_secret(name) && value.len() >= 4)
            || names_secret(word)
                && words[index + 1..]
                    .iter()
                    .find(|word| !["is", "é", "es", "to", "=", ":", "para", "como"].contains(word))
                    .is_some_and(|word| looks_random(word, 6));
        named || looks_random(word, 24)
    })
}

fn names_secret(word: &str) -> bool {
    let word = word
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase();
    is_secret_name(&word)
        || [
            "key",
            "senha",
            "chave",
            "contraseña",
            "clave",
            "segredo",
            "secreto",
        ]
        .contains(&word.as_str())
}

/// Letters and digits together, in one word that is not an address, a commit or
/// a name with hyphens.
fn looks_random(word: &str, shortest: usize) -> bool {
    let word = word.trim_matches(|c: char| ".,;:!?\"'`()".contains(c));
    let count = |test: fn(&char) -> bool| word.chars().filter(test).count();
    let hex = word.chars().all(|c| c.is_ascii_hexdigit());
    word.len() >= shortest
        && !word.contains("://")
        && !word.contains('/')
        && !(hex && word.len() == 40)
        && count(char::is_ascii_digit) >= 2
        && count(char::is_ascii_alphabetic) >= 2
        && word
            .split(['-', '.', '_', ':', '@'])
            .any(|part| part.len() >= shortest)
}

/// Secrets that Plainship does not know, but whose shape says what they are.
fn hide_known_shapes(text: &str) -> String {
    const STARTS: [&str; 18] = [
        "sk-",
        "sk_live_",
        "sk_test_",
        "rk_live_",
        "whsec_",
        "ghp_",
        "gho_",
        "ghs_",
        "ghu_",
        "github_pat_",
        "glpat-",
        "xoxb-",
        "xoxp-",
        "AKIA",
        "AIza",
        "gsk_",
        "xai-",
        "eyJ",
    ];
    let mut clean = String::with_capacity(text.len());
    let mut rest = text;
    let is_part = |c: char| c.is_ascii_alphanumeric() || "-_.".contains(c);
    while let Some(start) = rest.find(is_part) {
        clean += &rest[..start];
        rest = &rest[start..];
        let end = rest.find(|c| !is_part(c)).unwrap_or(rest.len());
        let word = &rest[..end];
        let known = word.len() >= 20
            && STARTS.iter().any(|start| word.starts_with(start))
            && word.bytes().any(|byte| byte.is_ascii_digit());
        clean += if known { HIDDEN } else { word };
        rest = &rest[end..];
    }
    clean += rest;
    hide_blocks(&hide_passwords(&clean))
}

/// `postgres://user:password@host` with the password hidden.
fn hide_passwords(text: &str) -> String {
    let mut clean = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let (before, after) = rest.split_at(at + 3);
        clean += before;
        let end = after
            .find(|c: char| c.is_whitespace() || "/\"'<>`".contains(c))
            .unwrap_or(after.len());
        rest = after;
        if let Some((user, _)) = after[..end].rsplit_once('@')
            && let Some((name, password)) = user.split_once(':')
            && !password.is_empty()
        {
            clean += name;
            clean.push(':');
            clean += HIDDEN;
            rest = &after[user.len()..];
        }
    }
    clean + rest
}

fn hide_blocks(text: &str) -> String {
    let mut clean = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("-----BEGIN ") {
        clean += &rest[..start];
        let block = &rest[start..];
        let end = block.find("-----END ").map_or(block.len(), |end| {
            let after = &block[end + 9..];
            end + 9 + after.find("-----").map_or(after.len(), |end| end + 5)
        });
        // Certificates are public.
        let is_secret = block[..block.find('\n').unwrap_or(end).min(end)].contains("PRIVATE");
        clean += if is_secret { HIDDEN } else { &block[..end] };
        rest = &block[end..];
    }
    clean + rest
}

fn password_in(value: &str) -> Option<&str> {
    let (_, rest) = value.split_once("://")?;
    let (user, _) = rest.rsplit_once('@')?;
    let (_, password) = user.split_once(':')?;
    Some(password)
}

fn percent(value: &str) -> String {
    value
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

fn decode(value: &str) -> String {
    let mut bytes = Vec::new();
    let mut rest = value.as_bytes();
    while let Some((first, after)) = rest.split_first() {
        let code = after
            .get(..2)
            .filter(|_| *first == b'%')
            .and_then(|code| u8::from_str_radix(std::str::from_utf8(code).ok()?, 16).ok());
        bytes.push(code.unwrap_or(*first));
        rest = if code.is_some() { &after[2..] } else { after };
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Both alphabets, without the characters at the end, which depend on what
/// comes after.
fn base64(bytes: &[u8]) -> [String; 2] {
    ["+/", "-_"].map(|last| {
        let alphabet: Vec<char> = ('A'..='Z')
            .chain('a'..='z')
            .chain('0'..='9')
            .chain(last.chars())
            .collect();
        let mut text = String::new();
        for chunk in bytes.as_chunks::<3>().0 {
            let bits = u32::from_be_bytes([0, chunk[0], chunk[1], chunk[2]]);
            for shift in [18, 12, 6, 0] {
                text.push(alphabet[(bits >> shift & 63) as usize]);
            }
        }
        text
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn redactor() -> Redactor {
        let mut redactor = Redactor::default();
        redactor.hide("NODE_ENV", "live");
        redactor.hide("PORT", "3000");
        redactor.hide("ADMIN_PASSWORD", "h\"nter2\\");
        redactor.hide("PIN_SECRET", "4711");
        redactor.hide("GREETING", "good morning");
        redactor.hide("DATABASE_URL", "postgres://shop:p%40ssword@db:5432/shop");
        redactor.hide("SIGNING", "first line of it\nsecond line of it\nend");
        redactor
    }

    #[test]
    fn known_values_are_hidden_however_they_are_written() {
        let redactor = redactor();
        for text in [
            "password is h\"nter2\\ ok",
            r#"{"password":"h\"nter2\\"}"#,
            "?p=h%22nter2%5C",
            "code 4711",
            "good morning",
            "connecting to postgres://shop:p%40ssword@db:5432/shop",
            "with p%40ssword",
            "with p@ssword",
            "app | second line of it",
        ] {
            let clean = redactor.text(text);
            assert!(clean.contains(HIDDEN), "{text} -> {clean}");
            for secret in ["nter2", "4711", "morning", "40ssword", "p@ss", "second"] {
                assert!(!clean.contains(secret), "{text} -> {clean}");
            }
        }
        // "good morning" in base64.
        assert_eq!(redactor.text("Z29vZCBtb3JuaW5n"), HIDDEN);
        // "me:good morning" in base64.
        assert_eq!(redactor.text("bWU6Z29vZCBtb3JuaW5n"), "bWU6[hidden]");
        assert_eq!(redactor.text("live on port 3000"), "live on port 3000");
    }

    #[test]
    fn fields_that_hold_secrets_are_hidden_whatever_is_in_them() {
        let mut answer = json!({
            "connection": "x",
            "secret_key": "short",
            "records": [{ "key": "backups/shop/1.dump", "note": "says good morning" }],
            "password": null,
            "ready": true,
        });
        redactor().json(&mut answer);
        assert_eq!(
            answer,
            json!({
                "connection": HIDDEN,
                "secret_key": HIDDEN,
                "records": [{ "key": "backups/shop/1.dump", "note": "says [hidden]" }],
                "password": null,
                "ready": true,
            })
        );
    }

    #[test]
    fn unknown_secrets_are_hidden_by_their_shape() {
        let clean = Redactor::default();
        let key = format!("ghp_{}", "a1b2c3d4".repeat(4));
        let block = "-----BEGIN PRIVATE KEY-----\nabc\n-----END PRIVATE KEY-----";
        for (text, expected) in [
            (format!("token={key};"), "token=[hidden];".to_owned()),
            (
                "mysql://root:abc@db/x and more".into(),
                "mysql://root:[hidden]@db/x and more".into(),
            ),
            (format!("a {block} b"), "a [hidden] b".into()),
            (
                "https://shop.example.com:8080/a@b é ok".into(),
                "https://shop.example.com:8080/a@b é ok".into(),
            ),
            (
                "sk-learn and eyJ stay".into(),
                "sk-learn and eyJ stay".into(),
            ),
        ] {
            assert_eq!(clean.text(&text), expected);
        }
    }

    #[test]
    fn a_secret_in_a_message_is_noticed() {
        for text in [
            "set STRIPE_API_KEY=abcd1234",
            "a senha é tr0ub4dor3",
            "my password is hunter22",
            "use 9f8e7d6c5b4a39281706f5e4d3c2b1a0",
            "DATABASE_URL to postgres://a:b@c/d",
        ] {
            assert!(looks_secret(text), "{text}");
        }
        for text in [
            "why did shop crash?",
            "how do I change my password in the panel?",
            "where do I put the API key of Stripe?",
            "put https://github.com/acme/shop-2026-website online",
            "deploy commit 4d45e17",
            "add shop.example2026.com to my-long-app-name-2026",
            "what is a token: explain please",
            "",
        ] {
            assert!(!looks_secret(text), "{text}");
        }
    }
}
