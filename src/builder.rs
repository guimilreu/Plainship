//! Turns source code into an image. BuildKit runs in its own container, with
//! limits, so that a heavy build does not take the apps down with it.

use std::{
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
    docker::Engine,
    error::{Error, Result},
    journal::Journal,
};

const IMAGE: &str = "moby/buildkit:v0.35.2";
/// Builds repositories that have no Dockerfile.
const RAILPACK: &str = "ghcr.io/railwayapp/railpack-frontend:v0.46.2";
const WORK: &str = "/work";
const TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// BuildKit uses memory even when it has nothing to do.
const IDLE: Duration = Duration::from_secs(10 * 60);

#[derive(Clone)]
pub struct Builder {
    engine: Engine,
    /// One build at a time. Two would double the memory they need.
    turn: Arc<Semaphore>,
    builds: Arc<AtomicU64>,
}

pub struct Source<'a> {
    /// The name of the image to create.
    pub tag: &'a str,
    pub root_dir: &'a str,
    pub dockerfile: Option<&'a str>,
    pub env: &'a [Variable],
}

/// Ends the build if the deploy that wanted it is gone, and lets the next one
/// start only after that.
struct Running {
    engine: Engine,
    container: String,
    turn: Option<OwnedSemaphorePermit>,
    finished: bool,
}

impl Drop for Running {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let (engine, container) = (self.engine.clone(), std::mem::take(&mut self.container));
        let turn = self.turn.take();
        tokio::spawn(async move {
            for program in ["buildctl", "railpack"] {
                let _ = engine.exec(&container, &["pkill", program]).await;
            }
            drop(turn);
        });
    }
}

impl Builder {
    pub fn new(engine: Engine) -> Self {
        Self {
            engine,
            turn: Arc::new(Semaphore::new(1)),
            builds: Arc::default(),
        }
    }

    /// Waits until no other build is running.
    pub async fn turn(&self) -> Result<OwnedSemaphorePermit> {
        let turn = self.turn.clone().acquire_owned().await;
        turn.map_err(|err| Error::Internal(err.to_string()))
    }

    /// Builds the code in `archive`, a compressed tar as GitHub makes them.
    pub async fn build(
        &self,
        turn: OwnedSemaphorePermit,
        source: &Source<'_>,
        archive: impl Stream<Item = io::Result<Bytes>> + Send + 'static,
        journal: &Journal,
    ) -> Result<()> {
        let builds = self.builds.fetch_add(1, Ordering::Relaxed) + 1;
        let container = self.engine.builder(IMAGE, RAILPACK).await?;
        let mut running = Running {
            engine: self.engine.clone(),
            container: container.clone(),
            turn: Some(turn),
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
        self.stop_when_idle(container, builds);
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
        // Whatever the last build left there.
        engine.exec(container, &["rm", "-rf", WORK]).await?;
        engine.exec(container, &["mkdir", "-p", WORK]).await?;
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
            // A Dockerfile only gets the ones it declares with ARG.
            for Variable { key, value } in source.env {
                arg("--opt", format!("build-arg:{key}={value}"));
            }
        } else {
            journal.write("There is no Dockerfile, so Railpack finds out how to build it");
            self.plan(container, &dir, source, journal).await?;
            arg("--frontend", "gateway.v0".into());
            arg("--opt", format!("source={RAILPACK}"));
            arg("--local", format!("dockerfile={WORK}/plan"));
            arg("--opt", "filename=railpack-plan.json".into());
        }
        for Variable { key, .. } in source.env {
            arg("--secret", format!("id={key},env={key}"));
        }
        self.load(container, &command, source.env, journal).await
    }

    async fn plan(
        &self,
        container: &str,
        dir: &str,
        source: &Source<'_>,
        journal: &Journal,
    ) -> Result<()> {
        let plan = format!("{WORK}/plan/railpack-plan.json");
        let mut command = vec![
            "railpack".to_owned(),
            "prepare".into(),
            dir.into(),
            "--plan-out".into(),
            plan,
            "--error-missing-start".into(),
        ];
        for Variable { key, value } in source.env {
            command.extend(["--env".to_owned(), format!("{key}={value}")]);
        }
        let env = ["NO_COLOR=1".to_owned()];
        let (exec, mut output) = self.engine.stream(container, &command, &env).await?;
        while let Some(chunk) = output.try_next().await? {
            let text = String::from_utf8_lossy(&chunk.into_bytes()).into_owned();
            let lines = text.lines().map(without_colors);
            for line in lines.filter(|line| !line.trim().is_empty()) {
                journal.write(&line);
            }
        }
        if self.engine.exit_code(&exec).await? == 0 {
            Ok(())
        } else {
            Err(Error::Invalid(
                "Railpack could not find out how to build or start this app. Add a Dockerfile, \
                 or a start command in railpack.json."
                    .into(),
            ))
        }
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
        let env: Vec<String> = env
            .iter()
            .map(|Variable { key, value }| format!("{key}={value}"))
            .collect();
        let (exec, mut output) = self.engine.stream(container, command, &env).await?;
        let (sender, receiver) = mpsc::channel::<Bytes>(16);
        let image = stream::unfold(receiver, |mut receiver| async {
            Some((Ok(receiver.recv().await?), receiver))
        });
        let engine = self.engine.clone();
        let mut loading = Some(tokio::spawn(async move { engine.load_image(image).await }));
        let mut partial = String::new();
        let mut disk_is_full = false;
        let read = async {
            while let Some(chunk) = output.try_next().await? {
                match chunk {
                    LogOutput::StdOut { message } => {
                        if sender.send(message).await.is_err() {
                            break;
                        }
                    }
                    other => {
                        partial.push_str(&String::from_utf8_lossy(&other.into_bytes()));
                        while let Some((line, rest)) = partial.split_once('\n') {
                            disk_is_full |= line.to_lowercase().contains("no space left on device");
                            if let Some(line) = readable(line) {
                                journal.write(line);
                            }
                            partial = rest.to_owned();
                        }
                    }
                }
            }
            Ok::<_, Error>(())
        }
        .await;
        drop(sender);
        let loaded = loading.take().expect("it was just started").await;
        read?;
        if self.engine.exit_code(&exec).await? != 0 {
            return Err(Error::Internal(
                if disk_is_full {
                    "The build failed because the disk of this server is full."
                } else {
                    "The build failed. Its log says where."
                }
                .into(),
            ));
        }
        loaded.map_err(|err| Error::Internal(err.to_string()))?
    }

    fn stop_when_idle(&self, container: String, builds: u64) {
        let builder = self.clone();
        tokio::spawn(async move {
            sleep(IDLE).await;
            // Taking the turn keeps a build from starting halfway through.
            let Ok(_turn) = builder.turn.try_acquire() else {
                return;
            };
            if builder.builds.load(Ordering::Relaxed) == builds {
                let _ = builder.engine.stop(&container).await;
            }
        });
    }
}

/// BuildKit reports each megabyte it downloads, which hides everything else.
fn readable(line: &str) -> Option<&str> {
    let line = line.trim_end();
    let progress = line.contains("sha256:") && (line.contains(" / ") || line.ends_with(" done"));
    (!line.is_empty() && !progress).then_some(line)
}

fn without_colors(line: &str) -> String {
    let mut parts = line.split('\x1b');
    let mut text = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        text.push_str(part.split_once('m').map_or("", |(_, rest)| rest));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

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
    }
}
