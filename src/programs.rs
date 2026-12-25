//! Runs programs inside the containers of apps, and makes sure that they end.

use std::{collections::VecDeque, time::Duration};

use futures_util::{TryStreamExt, future::join_all};
use serde::Serialize;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;

use crate::{
    apps::{App, Apps},
    auth,
    docker::Engine,
    error::{Error, Result},
};

/// Docker cannot end a program that it started inside a container. This
/// variable, which its children get too, says which ones to look for.
const MARK: &str = "PLAINSHIP_SESSION";
/// Sends a signal to every program with a mark, and to what they started. It
/// ends with 0 when there are none. Reading `/proc` with nothing but the shell
/// works in every image that could have started them.
const END: &str = r#"
found=" "
again=1
while [ "$again" ]; do
  again=
  for dir in /proc/[0-9]*; do
    pid=${dir#/proc/}
    [ "$pid" = $$ ] && continue
    case "$found" in *" $pid "*) continue ;; esac
    parent= group= state=
    while read -r key value rest; do
      case "$key" in
        State:) state=$value ;;
        PPid:) parent=$value ;;
        NSsid:) group=$value; break ;;
      esac
    done 2>/dev/null <"$dir/status"
    case "$state" in ""|Z|X) continue ;; esac
    mine=
    case "$found" in *" $parent "*|*" $group "*) mine=1 ;; esac
    if [ -z "$mine" ]; then
      while IFS= read -r line || [ "$line" ]; do
        case "$line" in *"$2"*) mine=1; break ;; esac
        line=
      done 2>/dev/null <"$dir/environ"
    fi
    if [ "$mine" ]; then found="$found$pid "; again=1; fi
  done
done
[ "$found" = " " ] && exit 0
kill -s "$1" $found 2>/dev/null
exit 1
"#;
/// Enough to outlast a backup that pauses the app.
const ATTEMPTS: usize = 80;
const PAUSED: Duration = Duration::from_secs(5);
/// What ran when the panel died, which nobody waits for anymore.
const SWEEP_TIMEOUT: Duration = Duration::from_secs(30);
const READY_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Clone)]
pub struct Programs {
    pub engine: Engine,
    pub apps: Apps,
    /// Canceled once nothing from the last run of the panel is left.
    ready: CancellationToken,
}

pub struct Limits {
    pub time: Duration,
    /// Bytes of output that are kept.
    pub output: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum End {
    /// On its own, with an exit code.
    Finished,
    TimedOut,
    Canceled,
    /// The container stopped before the program was done.
    AppStopped,
}

#[derive(Debug, Serialize)]
pub struct Ran {
    /// Nothing when it did not end on its own.
    pub exit_code: Option<i64>,
    pub output: String,
    /// Whether the middle of the output is missing.
    pub truncated: bool,
    pub end: End,
}

impl Programs {
    pub fn new(engine: Engine, apps: Apps) -> Self {
        Self {
            engine,
            apps,
            ready: CancellationToken::new(),
        }
    }

    /// The container of an app, if programs can run in it now.
    pub async fn container(&self, app: &App) -> Result<String> {
        let ready = timeout(READY_TIMEOUT, self.ready.cancelled()).await;
        ready.map_err(|_| {
            Error::Conflict(
                "Plainship just started, and is still looking at the apps. Try again in a moment."
                    .into(),
            )
        })?;
        let name = &app.name;
        if app.stopped {
            return Err(Error::Conflict(format!(
                "{name} is stopped. Start it first."
            )));
        }
        match self.apps.container(app.id).await? {
            Some(container) if container.paused => Err(Error::Conflict(format!(
                "{name} is paused while its files are copied. Try again in a moment."
            ))),
            Some(container) if container.running => Ok(container.id),
            _ => Err(Error::Conflict(format!("{name} is not running."))),
        }
    }

    /// Ends what the last run of the panel left behind. Nothing starts before.
    pub async fn sweep(&self) {
        while !self.apps.is_ready() {
            sleep(Duration::from_millis(200)).await;
        }
        let swept = async {
            let containers = self.engine.containers().await?;
            let running = containers.iter().filter(|container| container.running);
            join_all(running.map(async |container| {
                let has_programs = self.engine.has_programs(&container.id).await;
                if has_programs.is_ok_and(|has_programs| has_programs) {
                    self.end(&container.id, "").await;
                }
            }))
            .await;
            Ok::<_, Error>(())
        };
        if let Ok(Err(err)) = timeout(SWEEP_TIMEOUT, swept).await {
            eprintln!("error: could not look for programs that were left behind: {err}");
        }
        self.ready.cancel();
    }

    /// What a program needs in its environment, so that `end` finds it.
    pub fn mark(session: &str) -> String {
        format!("{MARK}={session}")
    }

    /// Runs a command with the shell of the container. What it leaves in the
    /// background ends with it, or it would be there twice after the next run.
    pub async fn run(
        &self,
        container: &str,
        session: &str,
        command: &str,
        limits: &Limits,
        cancel: &CancellationToken,
    ) -> Result<Ran> {
        let command = ["sh", "-c", command].map(str::to_owned);
        let env = [Self::mark(session)];
        let started = self.engine.stream(container, &command, &env).await;
        let (exec, mut output) = started.map_err(explain)?;
        let mut clip = Clip::new(limits.output);
        let finished = async {
            let read = async {
                while let Some(chunk) = output.try_next().await? {
                    clip.push(&chunk.into_bytes());
                }
                Ok::<_, Error>(())
            };
            // Something that it left in the background can hold the output.
            let left = async {
                while self.engine.ended(&exec).await?.is_none() {
                    sleep(Duration::from_secs(1)).await;
                }
                sleep(Duration::from_secs(1)).await;
                Ok::<_, Error>(())
            };
            tokio::select! {
                read = read => read?,
                left = left => left?,
            }
            loop {
                if let Some(code) = self.engine.ended(&exec).await? {
                    return Ok::<_, Error>(code);
                }
                sleep(Duration::from_millis(100)).await;
            }
        };
        let (mut end, code) = tokio::select! {
            finished = finished => match finished {
                Ok(code) => (End::Finished, Some(code)),
                Err(err) if self.is_running(container).await => {
                    self.end(container, session).await;
                    return Err(err);
                }
                Err(_) => (End::AppStopped, None),
            },
            () = sleep(limits.time) => (End::TimedOut, None),
            () = cancel.cancelled() => (End::Canceled, None),
        };
        if end != End::AppStopped {
            self.end(container, session).await;
        }
        let (output, truncated) = clip.finish();
        if matches!(code, Some(126 | 127)) && output.starts_with("OCI runtime exec failed") {
            return Err(no_shell());
        }
        if code.is_some_and(|code| code != 0) && !self.is_running(container).await {
            end = End::AppStopped;
        }
        Ok(Ran {
            exit_code: code.filter(|_| end == End::Finished),
            output,
            truncated,
            end,
        })
    }

    async fn is_running(&self, container: &str) -> bool {
        // When Docker does not answer, it may be.
        let found = self.engine.container(container).await;
        !matches!(found, Ok(None)) && !found.is_ok_and(|c| c.is_some_and(|c| !c.running))
    }

    /// Ends every program of a session, politely at first. Returns whether they
    /// are gone.
    pub async fn end(&self, container: &str, session: &str) -> bool {
        let mark = Self::mark(session);
        for attempt in 0..ATTEMPTS {
            let (signal, wait) = match attempt {
                // What a shell expects when its terminal is gone.
                0 => ("HUP", 200),
                1..=4 => ("TERM", 500),
                _ => ("KILL", 200),
            };
            let command = ["sh", "-c", END, "sh", signal, &mark];
            match self.engine.exec(container, &command).await {
                // Without a shell, nothing could have started.
                Ok((0 | 126 | 127, _)) => return true,
                Ok(_) => sleep(Duration::from_millis(wait)).await,
                Err(_) if !self.is_running(container).await => return true,
                Err(_) => sleep(PAUSED).await,
            }
        }
        eprintln!("error: a program inside a container does not end");
        false
    }

    /// The best shell that a container has.
    pub async fn shell(&self, container: &str) -> Result<String> {
        let look = "command -v bash || command -v zsh || command -v ash || command -v sh";
        let found = self.engine.exec(container, &["sh", "-c", look]).await;
        let (code, output) = found.map_err(explain)?;
        let path = output.lines().next().unwrap_or_default().trim();
        if code == 0 && path.starts_with('/') {
            return Ok(path.to_owned());
        }
        Err(no_shell())
    }
}

/// A name for what a program belongs to, which nobody can guess.
pub fn session() -> Result<String> {
    Ok(auth::token()?[..16].to_owned())
}

fn no_shell() -> Error {
    Error::Conflict(
        "The image of this app has no shell, so nothing can be run inside it. Images made to be \
         small, like distroless ones, often leave it out."
            .into(),
    )
}

/// Some versions of Docker refuse to start a program that is not there.
fn explain(err: Error) -> Error {
    let text = err.to_string();
    if text.contains("executable file not found") || text.contains("no such file or directory") {
        no_shell()
    } else {
        err
    }
}

/// Keeps how an output begins and how it ends, which say the most.
struct Clip {
    half: usize,
    head: Vec<u8>,
    tail: VecDeque<u8>,
    dropped: usize,
}

impl Clip {
    fn new(limit: usize) -> Self {
        Self {
            half: limit / 2,
            head: Vec::new(),
            tail: VecDeque::new(),
            dropped: 0,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        let room = self.half - self.head.len();
        let (first, rest) = bytes.split_at(bytes.len().min(room));
        self.head.extend(first);
        self.tail.extend(rest);
        let extra = self.tail.len().saturating_sub(self.half);
        self.tail.drain(..extra);
        self.dropped += extra;
    }

    fn finish(mut self) -> (String, bool) {
        if self.dropped == 0 {
            self.head.extend(self.tail);
            return (String::from_utf8_lossy(&self.head).into_owned(), false);
        }
        // A cut in the middle of a letter leaves pieces of it.
        let is_piece = |byte: &u8| byte & 0xc0 == 0x80;
        while self.tail.front().is_some_and(is_piece) {
            self.tail.pop_front();
            self.dropped += 1;
        }
        let head = String::from_utf8_lossy(&self.head);
        let head = head.trim_end_matches('\u{fffd}');
        let tail = String::from_utf8_lossy(self.tail.make_contiguous());
        let text = format!("{head}\n[{} bytes are missing here]\n{tail}", self.dropped);
        (text, true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_output_keeps_both_ends() {
        let clipped = |limit, parts: &[&str]| {
            let mut clip = Clip::new(limit);
            parts.iter().for_each(|part| clip.push(part.as_bytes()));
            assert!(clip.head.len() + clip.tail.len() <= limit);
            clip.finish()
        };
        assert_eq!(clipped(8, &["abc", "defgh"]), ("abcdefgh".into(), false));
        let (text, truncated) = clipped(8, &["abcdef", "ghijkl", "mnopqrstuv"]);
        assert_eq!(text, "abcd\n[14 bytes are missing here]\nstuv");
        assert!(truncated);
        // Each of these letters takes two bytes.
        let (text, _) = clipped(6, &["áéíóúáéíóú"]);
        assert_eq!(text, "á\n[15 bytes are missing here]\nú");
    }
}
