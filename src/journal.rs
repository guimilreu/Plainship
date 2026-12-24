//! What happened during a deploy, line by line: the build, and the last words
//! of a version that did not start.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Seek, SeekFrom, Write},
    path::PathBuf,
    sync::{Arc, Mutex},
};

use crate::{db::now, docker::LogLine};

/// A build that prints forever must not fill the disk.
const MAX_BYTES: usize = 5 * 1024 * 1024;
/// Hiding shorter values would also hide ordinary words, like "true".
const MIN_SECRET: usize = 6;

#[derive(Clone)]
pub struct Journals {
    dir: PathBuf,
}

/// The journal of one deploy, while it happens.
#[derive(Clone)]
pub struct Journal(Arc<Inner>);

struct Inner {
    file: Mutex<(File, usize)>,
    secrets: Vec<String>,
}

impl Journals {
    pub fn open(dir: PathBuf) -> io::Result<Self> {
        fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    fn path(&self, deploy_id: i64) -> PathBuf {
        self.dir.join(format!("{deploy_id}.log"))
    }

    /// `secrets` are values that must not appear in it.
    pub fn start(&self, deploy_id: i64, secrets: Vec<String>) -> io::Result<Journal> {
        let file = OpenOptions::new()
            .create(true)
            // After `revert`, a deploy can get the number of a forgotten one.
            .truncate(true)
            .write(true)
            .open(self.path(deploy_id))?;
        // A key has many lines, and so has whatever prints it.
        let lines = secrets.iter().flat_map(|secret| secret.lines());
        let mut secrets: Vec<String> = lines
            .map(|line| line.trim().to_owned())
            .filter(|line| line.len() >= MIN_SECRET)
            .collect();
        // A secret can contain a shorter one.
        secrets.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
        Ok(Journal(Arc::new(Inner {
            file: Mutex::new((file, 0)),
            secrets,
        })))
    }

    /// Reads whole lines from `offset`, and returns where to continue.
    pub fn read(&self, deploy_id: i64, offset: u64) -> io::Result<(Vec<LogLine>, u64)> {
        let mut file = match File::open(self.path(deploy_id)) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok((Vec::new(), offset)),
            Err(err) => return Err(err),
        };
        file.seek(SeekFrom::Start(offset))?;
        let mut reader = BufReader::new(file);
        let (mut lines, mut next) = (Vec::new(), offset);
        let mut line = Vec::new();
        while lines.len() < 1000 {
            line.clear();
            let bytes = reader.read_until(b'\n', &mut line)?;
            if line.pop() != Some(b'\n') {
                break;
            }
            next += bytes as u64;
            let line = String::from_utf8_lossy(&line);
            let (at, text) = line.split_once(' ').unwrap_or(("", &line));
            lines.push(LogLine {
                at: at.to_owned(),
                text: text.to_owned(),
                error: false,
            });
        }
        Ok((lines, next))
    }

    pub fn remove(&self, deploy_id: i64) {
        // It may not exist, and there is nothing to do if it cannot go.
        let _ = fs::remove_file(self.path(deploy_id));
    }
}

impl Journal {
    pub fn write(&self, text: &str) {
        self.write_at(now(), text);
    }

    /// For what happened before it is written down.
    pub fn write_at(&self, at: i64, text: &str) {
        if self.0.file.lock().unwrap().1 > MAX_BYTES {
            return;
        }
        let mut text = text.trim_end().replace(['\n', '\r'], " ");
        for secret in &self.0.secrets {
            if text.contains(secret.as_str()) {
                text = text.replace(secret.as_str(), "[hidden]");
            }
        }
        let mut guard = self.0.file.lock().unwrap();
        let (file, written) = &mut *guard;
        // With the time and the end of the line.
        *written += text.len() + 12;
        if *written > MAX_BYTES {
            "The rest is not shown, because it is too long.".clone_into(&mut text);
        }
        // Losing a line of the journal must not fail the deploy.
        let _ = writeln!(file, "{at} {text}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_hidden_and_reading_continues_where_it_stopped() {
        let dir = std::env::temp_dir().join(format!("plainship-journal-{}", std::process::id()));
        let journals = Journals::open(dir.clone()).unwrap();
        let journal = journals
            .start(
                7,
                vec![
                    "hunter22".into(),
                    "on".into(),
                    "hunter22-long\nsecond line\n".into(),
                ],
            )
            .unwrap();
        journal.write("token=hunter22-long and hunter22, on\n");
        let (lines, next) = journals.read(7, 0).unwrap();
        assert_eq!(lines[0].text, "token=[hidden] and [hidden], on");
        assert!(journals.read(7, next).unwrap().0.is_empty());
        journal.write("the second line\nand more");
        let lines = journals.read(7, next).unwrap().0;
        assert_eq!(lines[0].text, "the [hidden] and more");
        journals.remove(7);
        assert!(journals.read(7, 0).unwrap().0.is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }
}
