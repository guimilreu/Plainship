//! Turns source code into an image. BuildKit runs in its own container, with
//! limits, so that a heavy build does not take the apps down with it.

use std::{
    collections::HashSet,
    io,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use axum::body::Bytes;
use bollard::container::LogOutput;
use futures_util::{Stream, TryStreamExt, stream};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore, mpsc},
    time::{sleep, timeout},
};

use crate::{
    apps::Variable,
    auth,
    docker::{Engine, Helper},
    error::{Error, Result},
    journal::Journal,
};

pub const IMAGE: &str = "moby/buildkit:v0.35.2-rootless";
/// Builds repositories that have no Dockerfile.
pub const RAILPACK: &str = "ghcr.io/railwayapp/railpack-frontend:v0.46.2";
const WORK: &str = "/work";
/// The task of the container that plans a build.
const PLAN: &str = "plan";
const TIMEOUT: Duration = Duration::from_secs(30 * 60);
const DISK_IS_FULL: &str = "The build failed because the disk of this server is full.";
/// More than any Dockerfile that someone wrote.
const MAX_DOCKERFILE: &str = "1048576";
/// A line that never ends is cut here.
const MAX_LINE: usize = 64 * 1024;
/// BuildKit uses memory even when it has nothing to do.
const IDLE: Duration = Duration::from_secs(10 * 60);

#[derive(Clone)]
pub struct Builder {
    engine: Engine,
    /// One build at a time. Two would double the memory they need.
    turn: Arc<Semaphore>,
    builds: Arc<AtomicU64>,
    /// Goes into the hash of the variables, which other users of the server can
    /// see, so that nobody can guess what is in them.
    salt: Arc<str>,
}

pub struct Source<'a> {
    pub app: &'a str,
    /// The name of the image to create.
    pub tag: &'a str,
    pub root_dir: &'a str,
    pub dockerfile: Option<&'a str>,
    pub env: &'a [Variable],
}

/// Ends the build if the deploy that wanted it is gone, and lets the next one
/// start only after that.
struct Running {
    builder: Builder,
    container: String,
    turn: Option<OwnedSemaphorePermit>,
    /// How many builds there were, with this one.
    number: u64,
    finished: bool,
}

impl Drop for Running {
    fn drop(&mut self) {
        let (builder, container) = (self.builder.clone(), std::mem::take(&mut self.container));
        let (turn, number, finished) = (self.turn.take(), self.number, self.finished);
        tokio::spawn(async move {
            if !finished {
                let engine = &builder.engine;
                // The next build uses the same directory, so this one has to be
                // over before that.
                let end = "pkill buildctl; for _ in $(seq 50); do \
                           pgrep buildctl > /dev/null || exit; sleep 0.1; done; \
                           pkill -9 buildctl";
                let _ = engine.exec(&container, &["sh", "-c", end]).await;
                let _ = engine.clean_up(Some(PLAN)).await;
            }
            drop(turn);
            builder.stop_when_idle(&container, number).await;
        });
    }
}

impl Builder {
    pub fn new(engine: Engine) -> Result<Self> {
        Ok(Self {
            engine,
            turn: Arc::new(Semaphore::new(1)),
            builds: Arc::default(),
            salt: auth::token()?.into(),
        })
    }

    /// Waits until no other build is running.
    pub async fn turn(&self) -> Result<OwnedSemaphorePermit> {
        let turn = self.turn.clone().acquire_owned().await;
        turn.map_err(|err| Error::Internal(err.to_string()))
    }

    /// Removes what earlier builds left to make the next ones faster. Returns
    /// whether it could, because it does not wait for a build.
    pub async fn forget(&self) -> Result<bool> {
        let Ok(_turn) = self.turn.clone().try_acquire_owned() else {
            return Ok(false);
        };
        self.engine.forget_builder().await?;
        Ok(true)
    }

    /// Builds the code in `archive`, a compressed tar as GitHub makes them.
    pub async fn build(
        &self,
        turn: OwnedSemaphorePermit,
        source: &Source<'_>,
        archive: impl Stream<Item = io::Result<Bytes>> + Send + 'static,
        journal: &Journal,
    ) -> Result<()> {
        let number = self.builds.fetch_add(1, Ordering::Relaxed) + 1;
        let container = self.engine.builder(IMAGE).await?;
        let mut running = Running {
            builder: self.clone(),
            container: container.clone(),
            turn: Some(turn),
            number,
            finished: false,
        };
        let result = timeout(TIMEOUT, self.run(&container, source, archive, journal))
            .await
            .unwrap_or_else(|_| {
                Err(Error::Internal(
                    "The build took more than 30 minutes and was stopped.".into(),
                ))
            });
        running.finished = result.is_ok();
        result
    }

    async fn run(
        &self,
        container: &str,
        source: &Source<'_>,
        archive: impl Stream<Item = io::Result<Bytes>> + Send + 'static,
        journal: &Journal,
    ) -> Result<()> {
        let engine = &self.engine;
        // The code belongs to root, so BuildKit can only read it.
        let empty = format!("rm -rf {WORK} && mkdir {WORK}");
        let (code, said) = engine
            .exec_as(Some("0"), container, &["sh", "-c", &empty])
            .await?;
        if code != 0 {
            // It would build what the last one left there.
            return Err(Error::Internal(format!(
                "Could not remove the code of the last build. {}",
                said.trim()
            )));
        }
        journal.write("Downloading the code");
        engine.unpack(container, WORK, archive).await?;
        // GitHub puts everything inside one directory, named after the commit.
        let find = ["find", WORK, "-mindepth", "1", "-maxdepth", "1"];
        let (_, found) = engine.exec(container, &find).await?;
        let top = found.lines().next().unwrap_or(WORK);
        let dir = match source.root_dir {
            "" => top.to_owned(),
            root => format!("{top}/{root}"),
        };
        if engine.exec(container, &["test", "-d", &dir]).await?.0 != 0 {
            return Err(Error::Invalid(format!(
                "The repository has no directory called {}.",
                source.root_dir
            )));
        }
        // A link in the repository can point to anywhere in this container.
        let inside = async |path: &str, name: &str| {
            let (_, real) = engine.exec(container, &["realpath", path]).await?;
            let real = real.trim_end();
            if real == top || real.starts_with(&format!("{top}/")) {
                Ok(real.to_owned())
            } else {
                Err(Error::Invalid(format!(
                    "{name} is a link that leaves the repository."
                )))
            }
        };
        let dir = inside(&dir, source.root_dir).await?;

        let dockerfile = source.dockerfile.unwrap_or("Dockerfile");
        let has_dockerfile = engine
            .exec(container, &["test", "-f", &format!("{dir}/{dockerfile}")])
            .await?
            .0
            == 0;
        if !has_dockerfile && source.dockerfile.is_some() {
            return Err(Error::Invalid(format!(
                "The repository has no file called {dockerfile}."
            )));
        }

        let mut command: Vec<String> = ["buildctl", "build", "--progress=plain"]
            .map(str::to_owned)
            .into();
        let mut arg = |name: &str, value: String| command.extend([name.to_owned(), value]);
        arg("--output", format!("type=docker,name={}", source.tag));
        arg("--local", format!("context={dir}"));
        if has_dockerfile {
            journal.write(&format!("Building with {dockerfile}"));
            arg("--frontend", "dockerfile.v0".into());
            arg("--local", format!("dockerfile={dir}"));
            arg("--opt", format!("filename={dockerfile}"));
            let cache = format!("build-arg:BUILDKIT_CACHE_MOUNT_NS={}", source.app);
            arg("--opt", cache);
            // Other users of the server can see the arguments of a program, so
            // only what the Dockerfile asks for goes there.
            let path = inside(&format!("{dir}/{dockerfile}"), dockerfile).await?;
            let read = ["head", "-c", MAX_DOCKERFILE, &path];
            let (_, text) = engine.exec(container, &read).await?;
            // BuildKit reuses a step of another app that runs the same command,
            // also when that one used a secret. The name of the machine is part
            // of what it compares. It never sees the secrets themselves, so
            // their hash is there too, or a new value would change nothing.
            let hostname = if uses_secrets(&text) {
                let hash = self.hash(source.env);
                format!("{}-{}", source.app, &hash[..16])
            } else {
                source.app.to_owned()
            };
            arg("--opt", format!("hostname={hostname}"));
            let wanted = declared(&text);
            for Variable { key, value } in source.env {
                if wanted.contains(key.as_str()) {
                    arg("--opt", format!("build-arg:{key}={value}"));
                }
            }
        } else {
            journal.write("There is no Dockerfile, so Railpack finds out how to build it");
            self.plan(container, &dir, source, journal).await?;
            arg("--frontend", "gateway.v0".into());
            arg("--opt", format!("source={RAILPACK}"));
            arg("--local", format!("dockerfile={WORK}/plan"));
            arg("--opt", "filename=railpack-plan.json".into());
            arg("--opt", format!("build-arg:cache-key={}", source.app));
            // Without this, a new value would get the result of the old one.
            let hash = self.hash(source.env);
            arg("--opt", format!("build-arg:secrets-hash={hash}"));
        }
        for Variable { key, .. } in source.env {
            arg("--secret", format!("id={key},env={key}"));
        }
        self.load(container, &command, source.env, journal).await
    }

    /// Changes with the variables, and says nothing about them.
    fn hash(&self, env: &[Variable]) -> String {
        let values = [&[self.salt.to_string()][..], &pairs(env)].concat();
        auth::digest(values.join("\0").as_bytes())
    }

    /// Finds out how to build the code. This reads files that can say anything,
    /// so it happens far from BuildKit, which has the code of the other apps.
    async fn plan(
        &self,
        builder: &str,
        dir: &str,
        source: &Source<'_>,
        journal: &Journal,
    ) -> Result<()> {
        let engine = &self.engine;
        engine.pull_if_missing(RAILPACK).await?;
        let helper = Helper {
            task: PLAN,
            image: RAILPACK,
            memory_mb: 1024,
            env: vec!["HOME=/tmp".into()],
            command: Some(vec!["sleep".into(), TIMEOUT.as_secs().to_string()]),
            folders: &[],
            sandbox: true,
        };
        let container = engine.create_helper(&helper).await?;
        engine.start(&container).await?;
        let code = engine.archive(builder, dir).map_err(io::Error::other);
        engine.unpack(&container, "/srv", code).await?;
        let name = dir.rsplit('/').next().unwrap_or_default();

        let mut command = [
            "/railpack",
            "prepare",
            &format!("/srv/{name}"),
            "--plan-out",
            "/tmp/plan/railpack-plan.json",
            "--error-missing-start",
        ]
        .map(str::to_owned)
        .to_vec();
        for Variable { key, .. } in source.env {
            command.extend(["--env".to_owned(), key.clone()]);
        }
        let mut env = pairs(source.env);
        env.push("NO_COLOR=1".into());
        let (exec, mut output) = engine.stream(&container, &command, &env).await?;
        let mut disk_is_full = false;
        let mut write = |line: &str| {
            disk_is_full |= is_about_a_full_disk(line);
            let line = without_colors(line);
            if !line.trim().is_empty() {
                journal.write(&line);
            }
        };
        let mut partial = String::new();
        while let Some(chunk) = output.try_next().await? {
            whole_lines(&mut partial, &chunk.into_bytes(), &mut write);
        }
        write(&partial);
        if engine.exit_code(&exec).await? != 0 {
            if disk_is_full {
                return Err(Error::Internal(DISK_IS_FULL.into()));
            }
            return Err(Error::Invalid(
                "Railpack could not find out how to build or start this app. Add a Dockerfile, \
                 or a start command in railpack.json."
                    .into(),
            ));
        }
        // Without its directory, which belongs to another user, so the next
        // build could not remove it.
        let plan = engine
            .archive(&container, "/tmp/plan/railpack-plan.json")
            .map_err(io::Error::other);
        let to = format!("{WORK}/plan");
        engine.exec_as(Some("0"), builder, &["mkdir", &to]).await?;
        engine.unpack(builder, &to, plan).await?;
        engine.clean_up(Some(PLAN)).await
    }

    /// Runs the build and hands the image to Docker as it is produced, so it
    /// never takes space twice.
    async fn load(
        &self,
        container: &str,
        command: &[String],
        env: &[Variable],
        journal: &Journal,
    ) -> Result<()> {
        let env = pairs(env);
        let (exec, mut output) = self.engine.stream(container, command, &env).await?;
        let (sender, receiver) = mpsc::channel::<Bytes>(16);
        let image = stream::unfold(receiver, |mut receiver| async {
            Some((Ok(receiver.recv().await?), receiver))
        });
        let engine = self.engine.clone();
        let loading = tokio::spawn(async move { engine.load_image(image).await });
        let mut partial = String::new();
        let mut disk_is_full = false;
        let mut refused = false;
        let read = async {
            while let Some(chunk) = output.try_next().await? {
                match chunk {
                    LogOutput::StdOut { message } => {
                        if sender.send(message).await.is_err() {
                            refused = true;
                            break;
                        }
                    }
                    other => whole_lines(&mut partial, &other.into_bytes(), |line| {
                        disk_is_full |= is_about_a_full_disk(line);
                        if let Some(line) = readable(line) {
                            journal.write(line);
                        }
                    }),
                }
            }
            Ok::<_, Error>(())
        }
        .await;
        drop(sender);
        let loaded = loading
            .await
            .map_err(|err| Error::Internal(err.to_string()))?;
        read?;
        if let Err(err) = &loaded {
            disk_is_full |= is_about_a_full_disk(&err.to_string());
            // The build had no problem until Docker stopped taking its image.
            if refused && !disk_is_full {
                return loaded;
            }
        }
        if refused || self.engine.exit_code(&exec).await? != 0 {
            return Err(Error::Internal(
                if disk_is_full {
                    DISK_IS_FULL
                } else {
                    "The build failed. Its log says where."
                }
                .into(),
            ));
        }
        match loaded {
            Err(_) if disk_is_full => Err(Error::Internal(DISK_IS_FULL.into())),
            loaded => loaded,
        }
    }

    /// `number` is the last build that there was.
    async fn stop_when_idle(&self, container: &str, number: u64) {
        sleep(IDLE).await;
        // Taking the turn keeps a build from starting halfway through.
        let Ok(_turn) = self.turn.try_acquire() else {
            return;
        };
        if self.builds.load(Ordering::Relaxed) == number {
            let _ = self.engine.stop(container).await;
        }
    }
}

/// Calls `each` with the lines that `chunk` completes. What comes after them
/// waits in `partial`, so that a secret is never seen in two halves.
fn whole_lines(partial: &mut String, chunk: &[u8], mut each: impl FnMut(&str)) {
    partial.push_str(&String::from_utf8_lossy(chunk));
    if let Some(end) = partial.rfind('\n') {
        partial[..end].split('\n').for_each(&mut each);
        partial.drain(..=end);
    }
    if partial.len() > MAX_LINE {
        each(partial);
        partial.clear();
    }
}

fn is_about_a_full_disk(text: &str) -> bool {
    text.to_lowercase().contains("no space left on device")
}

fn pairs(env: &[Variable]) -> Vec<String> {
    let pair = |Variable { key, value }: &Variable| format!("{key}={value}");
    env.iter().map(pair).collect()
}

/// Whether a Dockerfile may give secrets to a step. It is fine to be wrong when
/// it does not, because then the step only runs more often.
fn uses_secrets(dockerfile: &str) -> bool {
    let plain = dockerfile.replace(|c: char| !c.is_ascii_alphanumeric(), "");
    plain.to_lowercase().contains("secret")
}

/// The names that a Dockerfile declares with ARG.
fn declared(dockerfile: &str) -> HashSet<String> {
    let whole = dockerfile.replace("\\\r\n", " ").replace("\\\n", " ");
    let mut names = HashSet::new();
    for line in whole.lines() {
        let mut words = line.split_whitespace();
        if words
            .next()
            .is_some_and(|word| word.eq_ignore_ascii_case("ARG"))
        {
            names.extend(words.filter_map(|word| Some(word.split('=').next()?.to_owned())));
        }
    }
    names
}

/// BuildKit reports each megabyte it downloads, which hides everything else.
fn readable(line: &str) -> Option<&str> {
    let line = line.trim_end();
    let progress = line.contains("sha256:") && (line.contains(" / ") || line.ends_with(" done"));
    (!line.is_empty() && !progress).then_some(line)
}

/// Leaves out what only a terminal understands, like colors.
pub fn without_colors(line: &str) -> String {
    let mut parts = line.split('\x1b');
    let mut text = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let rest = match part.strip_prefix('[') {
            // Numbers, and then the letter that says what to do with them.
            Some(code) => code
                .find(|c: char| ('@'..='~').contains(&c))
                .map_or("", |end| &code[end + 1..]),
            None => part.get(1..).unwrap_or_default(),
        };
        text.push_str(rest);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dockerfile_only_gets_what_it_asks_for() {
        let names = declared(
            "FROM node AS build\narg A=1 B\nARG \\\n  C=\"x y\"\n# ARG D\nRUN echo ARG $E\n",
        );
        for name in ["A", "B", "C"] {
            assert!(names.contains(name), "{name}");
        }
        assert!(!names.contains("D") && !names.contains("E"));
    }

    #[test]
    fn a_step_with_a_secret_is_noticed_however_it_is_written() {
        for text in [
            "RUN --mount=type=secret,id=KEY ./install",
            "RUN --mount=\"type=SECRET\",id=KEY ./install",
            "RUN --mount=type=sec\\\nret,id=KEY ./install",
        ] {
            assert!(uses_secrets(text), "{text}");
        }
        assert!(!uses_secrets("FROM node\nRUN npm ci"));
    }

    #[test]
    fn lines_come_whole_however_they_are_sent() {
        let (mut partial, mut lines) = (String::new(), Vec::new());
        for chunk in ["one\ntw", "o", "\n\nthree"] {
            whole_lines(&mut partial, chunk.as_bytes(), |line| {
                lines.push(line.to_owned());
            });
        }
        assert_eq!(lines, ["one", "two", ""]);
        assert_eq!(partial, "three");
    }

    #[test]
    fn the_build_log_keeps_what_a_person_would_read() {
        assert_eq!(
            readable("#7 0.512 added 3 packages  "),
            Some("#7 0.512 added 3 packages")
        );
        assert_eq!(readable("#2 sha256:16d8 2.10MB / 8.31MB 0.6s"), None);
        assert_eq!(readable("#2 sha256:16d8 8.31MB / 8.31MB 1.0s done"), None);
        assert_eq!(readable(""), None);
        assert_eq!(without_colors("\x1b[1;32mNode\x1b[0m 26"), "Node 26");
        assert_eq!(without_colors("\x1b[2K\x1b[1Gsome mode"), "some mode");
    }
}
