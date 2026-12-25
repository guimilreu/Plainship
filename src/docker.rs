//! Every call to Docker goes through here, so a change in its API or in the
//! client library stays in one file.

use std::{collections::HashMap, io, path::Path, pin::Pin, time::Duration};

use axum::body::Bytes;

use bollard::{
    Docker, body_full, body_try_stream,
    container::LogOutput,
    errors::Error as DockerError,
    exec::{StartExecOptions, StartExecResults},
    models::{
        ContainerBlkioStatEntry, ContainerCreateBody, ContainerInspectResponse,
        ContainerNetworkStats, ContainerStateStatusEnum, ContainerSummary,
        ContainerSummaryStateEnum, EndpointSettings, EventMessage, ExecConfig, HostConfig,
        HostConfigLogConfig, Mount, MountType, NetworkCreateRequest, NetworkingConfig, PortBinding,
        RestartPolicy, RestartPolicyNameEnum, VolumeCreateRequest,
    },
    query_parameters::{
        CreateContainerOptionsBuilder, CreateImageOptionsBuilder,
        DownloadFromContainerOptionsBuilder, EventsOptionsBuilder, ImportImageOptionsBuilder,
        InspectImageOptions, ListContainersOptionsBuilder, ListImagesOptionsBuilder,
        ListVolumesOptionsBuilder, LogsOptionsBuilder, RemoveContainerOptionsBuilder,
        RemoveImageOptions, RemoveVolumeOptions, ResizeExecOptionsBuilder, StatsOptionsBuilder,
        StopContainerOptions, UploadToContainerOptionsBuilder,
    },
};
use futures_util::{Stream, StreamExt, TryStreamExt, stream};
use tokio::{
    io::{AsyncWrite, AsyncWriteExt},
    time::sleep,
};

use crate::{
    error::{Error, Result},
    proxy::container_name,
};

const NETWORK: &str = "plainship";
const LABEL_INSTANCE: &str = "plainship.instance";
const LABEL_APP: &str = "plainship.app";
const LABEL_DEPLOY: &str = "plainship.deploy";
/// Marks the container that runs Caddy, with how it was created.
const LABEL_PROXY: &str = "plainship.proxy";
/// Marks the container that runs BuildKit, with how it was created.
const LABEL_BUILDER: &str = "plainship.builder";
/// Marks what exists only for one task, like testing a backup, with the name of
/// the task. Whatever is found when the panel starts is a leftover.
const LABEL_TASK: &str = "plainship.task";
/// How long something with data has to write it all to the disk when it stops.
/// Docker gives everything else 10 seconds.
const STOP_WITH_DATA_SECONDS: i64 = 60;
/// The last words of a version that did not start.
const LAST_LOGS: &str = "50";
/// Lets the builder create user namespaces, where only some programs can.
const BUILDER_PROFILE: &str = "plainship-builder";
/// What BuildKit complains about when nothing does.
const RESTRICTION: &str = "apparmor_restrict_unprivileged_userns";
/// What BuildKit keeps so that the next build is faster.
const BUILD_CACHE_MB: &str = "4000";
const GB: i64 = 1024 * 1024 * 1024;
/// PostgreSQL shares memory between its processes, and Docker's 64 MB are not
/// enough for large queries. What is used counts for the limit of the app.
const SHARED_MEMORY: i64 = 256 * 1024 * 1024;
/// Docker only answers a request that carries files after it has all of them,
/// and a build sends its image while it is still building.
const SEND_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);
/// How many programs a container can run at once. The server has a limit too,
/// and nothing works once that is reached.
const MAX_PROCESSES: i64 = 2048;
/// More than any program that is run for its answer prints.
const MAX_ANSWER: usize = 4 * 1024 * 1024;

#[derive(Clone)]
pub struct Engine {
    docker: Docker,
    /// The same connection, for requests that carry files.
    sending: Docker,
    /// Marks the containers of this installation. Plainship must never touch
    /// a container it did not create, nor one from another installation.
    instance: String,
}

/// What to run for one version of an app.
pub struct Spec<'a> {
    pub app_id: i64,
    pub app_name: &'a str,
    pub deploy_id: i64,
    pub image: &'a str,
    pub memory_mb: i64,
    pub cpu_millis: Option<i64>,
    /// `NAME=value` pairs.
    pub env: Vec<String>,
    /// Runs this instead of what the image says.
    pub command: Option<Vec<String>>,
    pub folders: &'a [Folder],
}

/// A Docker volume, and where it appears inside a container.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct Folder {
    pub name: String,
    pub path: String,
}

/// A container for one task on some folders. It has no network, unless it is a
/// sandbox.
pub struct Helper<'a> {
    pub task: &'a str,
    pub image: &'a str,
    pub memory_mb: i64,
    pub env: Vec<String>,
    pub command: Option<Vec<String>>,
    pub folders: &'a [Folder],
    /// For a program that reads the code of other people. It can reach the
    /// internet and nothing else, and `command` replaces what the image runs.
    pub sandbox: bool,
}

pub struct ProxySpec<'a> {
    pub image: &'a str,
    pub command: &'a [&'a str],
    pub http_port: u16,
    pub https_port: u16,
    /// A directory on the server, and where it appears in the container.
    pub sockets: (&'a Path, &'a str),
}

impl ProxySpec<'_> {
    /// Changes when the container has to be created again.
    pub fn version(&self) -> String {
        let sockets = self.sockets.0.display();
        format!(
            "{} {} {} {sockets}",
            self.image, self.http_port, self.https_port
        )
    }
}

/// A container that Plainship itself needs, like the proxy.
pub struct Service {
    pub id: String,
    pub running: bool,
    pub version: String,
}

/// A program that someone uses through a terminal.
pub struct Terminal {
    pub exec: String,
    pub output: Pin<Box<dyn Stream<Item = Result<Bytes>> + Send>>,
    pub input: Pin<Box<dyn AsyncWrite + Send>>,
}

/// Totals that grow for as long as a container runs, except memory.
#[derive(Debug, Clone, Copy, Default)]
pub struct Counters {
    pub cpu_ns: i64,
    pub memory: i64,
    pub received: i64,
    pub sent: i64,
    pub read: i64,
    pub written: i64,
}

pub struct Listed {
    pub id: String,
    pub app_id: i64,
    pub deploy_id: i64,
    pub running: bool,
}

#[derive(Debug, Clone)]
pub struct Container {
    pub id: String,
    pub app_id: i64,
    pub deploy_id: i64,
    pub running: bool,
    /// Waiting while its folders are copied. It counts as running.
    pub paused: bool,
    pub restarts: i64,
    pub exit_code: i64,
    pub out_of_memory: bool,
}

impl Engine {
    pub fn connect(instance: String) -> Result<Self> {
        let docker = Docker::connect_with_defaults()?;
        Ok(Self {
            sending: docker.clone().with_timeout(SEND_TIMEOUT),
            docker,
            instance,
        })
    }

    /// For tests of what does not need Docker.
    #[cfg(test)]
    pub fn unreachable() -> Self {
        let version = bollard::API_DEFAULT_VERSION;
        let docker = Docker::connect_with_http("http://127.0.0.1:1", 1, version).unwrap();
        Self {
            sending: docker.clone(),
            docker,
            instance: "test".into(),
        }
    }

    /// What tells this installation from others on the same Docker.
    pub fn instance(&self) -> &str {
        &self.instance
    }

    /// Downloads an image. When that fails and the image is already here,
    /// returns why it failed, because an image built on this server is in no
    /// registry.
    pub async fn pull(&self, image: &str) -> Result<Option<Error>> {
        let options = CreateImageOptionsBuilder::default()
            .from_image(image)
            .build();
        let pulled = self
            .docker
            .create_image(Some(options), None, None)
            .try_for_each(|_| async { Ok(()) })
            .await;
        match pulled {
            Ok(()) => Ok(None),
            Err(err) if self.image_id(image).await?.is_some() => Ok(Some(err.into())),
            Err(err) => Err(err.into()),
        }
    }

    /// Creates and starts a container, and returns its id.
    pub async fn run(&self, spec: &Spec<'_>) -> Result<String> {
        self.ensure_network().await?;
        let name = container_name(spec.app_name, spec.deploy_id);
        let memory = spec.memory_mb * 1024 * 1024;
        let has_data = !spec.folders.is_empty();
        for folder in spec.folders {
            self.create_volume(&folder.name, None).await?;
        }
        let body = ContainerCreateBody {
            image: Some(spec.image.to_owned()),
            cmd: spec.command.clone(),
            env: Some(spec.env.clone()),
            labels: Some(
                self.labels(
                    spec.image,
                    &[
                        (LABEL_APP, spec.app_id.to_string()),
                        (LABEL_DEPLOY, spec.deploy_id.to_string()),
                    ],
                )
                .await?,
            ),
            host_config: Some(HostConfig {
                memory: Some(memory),
                // Equal to the memory limit, which means no swap. An app that
                // swaps slows down every other app on the server.
                memory_swap: Some(memory),
                nano_cpus: spec.cpu_millis.map(|millis| millis * 1_000_000),
                pids_limit: Some(MAX_PROCESSES),
                init: Some(true),
                mounts: Some(mounts(spec.folders)),
                shm_size: Some(SHARED_MEMORY),
                ..common_config()
            }),
            stop_timeout: has_data.then_some(STOP_WITH_DATA_SECONDS),
            // Two versions never run at the same time when there is data, so
            // the name of the app always leads to the right one.
            networking_config: has_data.then(|| NetworkingConfig {
                endpoints_config: Some(HashMap::from([(
                    NETWORK.to_owned(),
                    EndpointSettings {
                        aliases: Some(vec![spec.app_name.to_owned()]),
                        ..Default::default()
                    },
                )])),
            }),
            ..Default::default()
        };
        let options = CreateContainerOptionsBuilder::default().name(&name).build();
        let id = self.docker.create_container(Some(options), body).await?.id;
        if let Err(err) = self.docker.start_container(&id, None).await {
            // A container that cannot start is of no use, and would hold its
            // name forever.
            self.remove(&id).await?;
            return Err(err.into());
        }
        Ok(id)
    }

    /// What an image built here for a deploy is called.
    pub fn image_name(&self, app_name: &str, deploy_id: i64) -> String {
        format!("plainship-{}/{app_name}:{deploy_id}", self.instance)
    }

    /// The id of an image, when it is on this server.
    pub async fn image_id(&self, image: &str) -> Result<Option<String>> {
        match self
            .docker
            .inspect_image(image, None::<InspectImageOptions>)
            .await
        {
            Ok(details) => Ok(details.id),
            // While Docker removes an image, it describes one without layers.
            Err(DockerError::JsonDataError { .. }) => Ok(None),
            Err(err) if is_missing(&err) => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    /// Removes a name of an image, or an image by its id. Returns whether it is
    /// gone. It stays while a container needs it, and an id also stays while
    /// the image has several names.
    pub async fn remove_image(&self, id: &str) -> Result<bool> {
        match self
            .docker
            .remove_image(id, None::<RemoveImageOptions>, None)
            .await
        {
            Ok(_) => Ok(true),
            Err(err) if is_missing(&err) => Ok(true),
            Err(DockerError::DockerResponseServerError {
                status_code: 409, ..
            }) => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    /// The names of the images that were built here for an app.
    pub async fn built_images(&self, app_name: &str) -> Result<Vec<String>> {
        let name = format!("plainship-{}/{app_name}", self.instance);
        let options = ListImagesOptionsBuilder::default()
            .filters(&HashMap::from([("reference", vec![name.as_str()])]))
            .build();
        let found = self.docker.list_images(Some(options)).await?;
        let names = found.into_iter().flat_map(|image| image.repo_tags);
        // An image can have names that are not from here.
        let ours = format!("{name}:");
        Ok(names.filter(|name| name.starts_with(&ours)).collect())
    }

    /// Adds an image from the tar that a build made.
    pub async fn load_image(
        &self,
        image: impl Stream<Item = io::Result<Bytes>> + Send + 'static,
    ) -> Result<()> {
        let options = ImportImageOptionsBuilder::default().quiet(true).build();
        self.sending
            .import_image(options, body_try_stream(image), None)
            .try_for_each(|_| async { Ok(()) })
            .await?;
        Ok(())
    }

    /// The port that the image says it uses. The lowest one when there are
    /// several, because that is where images put HTTP, except for SSH.
    pub async fn exposed_port(&self, image: &str) -> Result<Option<i64>> {
        let details = self
            .docker
            .inspect_image(image, None::<InspectImageOptions>)
            .await?;
        let ports = details.config.and_then(|config| config.exposed_ports);
        Ok(ports
            .unwrap_or_default()
            .iter()
            .filter_map(|port| port.strip_suffix("/tcp")?.parse().ok())
            .filter(|port| *port != 22 && (1..=65_535).contains(port))
            .min())
    }

    /// The labels of a new container. An image can bring labels of its own, and
    /// one that means something here loses its value. Otherwise an app could
    /// pretend to be the builder, and get the code and the secrets of the
    /// others.
    async fn labels(&self, image: &str, own: &[(&str, String)]) -> Result<HashMap<String, String>> {
        let details = self
            .docker
            .inspect_image(image, None::<InspectImageOptions>)
            .await?;
        let brought = details.config.and_then(|config| config.labels);
        let mut labels: HashMap<_, _> = brought
            .unwrap_or_default()
            .into_keys()
            .filter(|name| name.starts_with("plainship."))
            .map(|name| (name, String::new()))
            .collect();
        labels.insert(LABEL_INSTANCE.to_owned(), self.instance.clone());
        labels.extend(
            own.iter()
                .map(|(name, value)| ((*name).to_owned(), value.clone())),
        );
        Ok(labels)
    }

    /// The folders that an image says it keeps data in.
    pub async fn image_folders(&self, image: &str) -> Result<Vec<String>> {
        let details = self
            .docker
            .inspect_image(image, None::<InspectImageOptions>)
            .await?;
        let mut folders = details
            .config
            .and_then(|config| config.volumes)
            .unwrap_or_default();
        folders.sort();
        Ok(folders)
    }

    fn proxy_name(&self) -> String {
        format!("plainship-proxy-{}", self.instance)
    }

    fn builder_name(&self) -> String {
        format!("plainship-builder-{}", self.instance)
    }

    pub async fn proxy(&self) -> Result<Option<Service>> {
        self.service(&self.proxy_name(), LABEL_PROXY).await
    }

    /// A container that Plainship needs, by its name. No app can have that
    /// name, whatever its image says.
    async fn service(&self, name: &str, kind: &str) -> Result<Option<Service>> {
        let details = match self.docker.inspect_container(name, None).await {
            Ok(details) => details,
            Err(err) if is_missing(&err) => return Ok(None),
            Err(err) => return Err(err.into()),
        };
        let labels = details.config.and_then(|config| config.labels);
        let version = labels.and_then(|mut labels| labels.remove(kind));
        let state = details.state.and_then(|state| state.status);
        Ok(details.id.map(|id| Service {
            id,
            running: state == Some(ContainerStateStatusEnum::RUNNING),
            version: version.unwrap_or_default(),
        }))
    }

    /// Starts BuildKit if it is not running, and returns its container.
    pub async fn builder(&self, image: &str) -> Result<String> {
        let version = format!("{image} {BUILD_CACHE_MB} {MAX_PROCESSES}");
        if let Some(builder) = self.service(&self.builder_name(), LABEL_BUILDER).await? {
            if builder.version == version
                && (builder.running || self.start_builder(&builder.id).await.is_ok())
            {
                return Ok(builder.id);
            }
            self.remove(&builder.id).await?;
        }
        self.pull_if_missing(image).await?;
        match self.new_builder(image, &version, BUILDER_PROFILE).await {
            // `plainship install` was never here, or the server has no use for
            // the profile.
            Err(Error::Docker(DockerError::DockerResponseServerError { message, .. }))
                if message.to_lowercase().contains("apparmor") =>
            {
                self.new_builder(image, &version, "unconfined").await
            }
            result => result,
        }
    }

    /// BuildKit runs as a user that is nobody on the server. It creates the
    /// containers of the builds in a user namespace of its own, which is what
    /// the usual limits do not allow, and the reason for the ones that are off.
    async fn new_builder(&self, image: &str, version: &str, profile: &str) -> Result<String> {
        let total = self.docker.info().await?.mem_total.unwrap_or(4 * GB);
        let body = ContainerCreateBody {
            image: Some(image.to_owned()),
            cmd: Some(vec![
                "--oci-worker-gc".into(),
                "--oci-worker-gc-keepstorage".into(),
                BUILD_CACHE_MB.into(),
            ]),
            labels: Some(
                self.labels(image, &[(LABEL_BUILDER, version.to_owned())])
                    .await?,
            ),
            host_config: Some(HostConfig {
                security_opt: Some(vec![
                    "seccomp=unconfined".to_owned(),
                    format!("apparmor={profile}"),
                ]),
                // Each build gets a /proc of its own, which the kernel refuses
                // when a part of this one is hidden.
                masked_paths: Some(Vec::new()),
                readonly_paths: Some(Vec::new()),
                cap_drop: Some(vec!["ALL".to_owned()]),
                // To become the other users that an image has.
                cap_add: Some(vec!["SETUID".to_owned(), "SETGID".to_owned()]),
                // Builds stay away from the network of the apps.
                network_mode: Some("bridge".to_owned()),
                memory: Some((total / 2).max(total.min(GB))),
                // The apps go first when there is not enough for everyone.
                cpu_shares: Some(256),
                oom_score_adj: Some(500),
                pids_limit: Some(MAX_PROCESSES),
                restart_policy: None,
                binds: Some(vec![format!(
                    "plainship-builder-{}:/home/user/.local/share/buildkit",
                    self.instance
                )]),
                ..common_config()
            }),
            ..Default::default()
        };
        let name = self.builder_name();
        let options = CreateContainerOptionsBuilder::default().name(&name).build();
        let id = self.docker.create_container(Some(options), body).await?.id;
        if let Err(err) = self.start_builder(&id).await {
            // Half a builder would look like a good one next time.
            self.remove(&id).await?;
            return Err(err);
        }
        Ok(id)
    }

    async fn start_builder(&self, id: &str) -> Result<()> {
        self.start(id).await?;
        for _ in 0..60 {
            let workers = self.exec(id, &["buildctl", "debug", "workers"]).await;
            if workers.is_ok_and(|(code, _)| code == 0) {
                return Ok(());
            }
            let details = self.docker.inspect_container(id, None).await?;
            if details.state.and_then(|state| state.running) != Some(true) {
                break;
            }
            sleep(Duration::from_millis(500)).await;
        }
        let said = self.last_logs(id).await.unwrap_or_default();
        if said.iter().any(|line| line.text.contains(RESTRICTION)) {
            return Err(Error::Internal(
                "This server does not let builds run without privileges. Install Plainship as a \
                 service, which allows it for the builder alone."
                    .into(),
            ));
        }
        let last = said.last().map_or("", |line| line.text.trim());
        Err(Error::Internal(format!("BuildKit did not start. {last}")))
    }

    pub async fn pull_if_missing(&self, image: &str) -> Result<()> {
        match self.image_id(image).await? {
            Some(_) => Ok(()),
            None => self.pull(image).await.map(|_| ()),
        }
    }

    pub async fn stop_builder(&self) -> Result<()> {
        match self.service(&self.builder_name(), LABEL_BUILDER).await? {
            Some(builder) if builder.running => self.stop(&builder.id).await,
            _ => Ok(()),
        }
    }

    /// What BuildKit keeps between builds is only there to make them faster. Not
    /// to be called during one.
    pub async fn forget_builder(&self) -> Result<()> {
        if let Some(builder) = self.service(&self.builder_name(), LABEL_BUILDER).await? {
            self.remove(&builder.id).await?;
        }
        self.remove_volume(&self.builder_name()).await
    }

    pub async fn create_proxy(&self, spec: &ProxySpec<'_>) -> Result<String> {
        self.ensure_network().await?;
        let bind = |port: u16| {
            Some(vec![PortBinding {
                host_ip: None,
                host_port: Some(port.to_string()),
            }])
        };
        let ports = ["80/tcp", "443/tcp", "443/udp"].map(str::to_owned);
        let (sockets, inside) = spec.sockets;
        let body = ContainerCreateBody {
            image: Some(spec.image.to_owned()),
            cmd: Some(spec.command.iter().map(|&arg| arg.to_owned()).collect()),
            exposed_ports: Some(ports.to_vec()),
            labels: Some(
                self.labels(spec.image, &[(LABEL_PROXY, spec.version())])
                    .await?,
            ),
            host_config: Some(HostConfig {
                port_bindings: Some(HashMap::from([
                    (ports[0].clone(), bind(spec.http_port)),
                    (ports[1].clone(), bind(spec.https_port)),
                    (ports[2].clone(), bind(spec.https_port)),
                ])),
                binds: Some(vec![
                    // Certificates outlive the container.
                    format!("plainship-certificates-{}:/data", self.instance),
                    format!("{}:{inside}", sockets.display()),
                ]),
                ..common_config()
            }),
            ..Default::default()
        };
        let name = format!("plainship-proxy-{}", self.instance);
        let options = CreateContainerOptionsBuilder::default().name(&name).build();
        Ok(self.docker.create_container(Some(options), body).await?.id)
    }

    /// Writes files into a container, which does not have to be running.
    pub async fn put_files(&self, id: &str, dir: &str, files: &[(String, &str)]) -> Result<()> {
        let mut archive = tar::Builder::new(Vec::new());
        for (name, content) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(content.len() as u64);
            header.set_mode(0o600);
            archive
                .append_data(&mut header, name, content.as_bytes())
                .map_err(|err| Error::Internal(err.to_string()))?;
        }
        let archive = archive
            .into_inner()
            .map_err(|err| Error::Internal(err.to_string()))?;
        let options = UploadToContainerOptionsBuilder::default().path(dir).build();
        self.docker
            .upload_to_container(id, Some(options), body_full(archive.into()))
            .await?;
        Ok(())
    }

    /// Unpacks a tar, which can be compressed, inside a container.
    pub async fn unpack(
        &self,
        id: &str,
        dir: &str,
        archive: impl Stream<Item = io::Result<Bytes>> + Send + 'static,
    ) -> Result<()> {
        let options = UploadToContainerOptionsBuilder::default().path(dir).build();
        self.sending
            .upload_to_container(id, Some(options), body_try_stream(archive))
            .await?;
        Ok(())
    }

    /// Runs a program inside a container, and returns its exit code and output.
    pub async fn exec(&self, id: &str, command: &[&str]) -> Result<(i64, String)> {
        self.exec_as(None, id, command).await
    }

    /// The same, as a user that may not be the one of the container.
    pub async fn exec_as(
        &self,
        user: Option<&str>,
        id: &str,
        command: &[&str],
    ) -> Result<(i64, String)> {
        let command: Vec<_> = command.iter().map(|&arg| arg.to_owned()).collect();
        let (exec, mut output) = self.stream_as(user, id, &command, &[]).await?;
        let mut text = String::new();
        while let Some(chunk) = output.try_next().await? {
            if text.len() < MAX_ANSWER {
                text.push_str(&String::from_utf8_lossy(&chunk.into_bytes()));
            }
        }
        Ok((self.exit_code(&exec).await?, text))
    }

    /// Runs a program inside a container, and returns its output as it comes.
    /// `exit_code` tells how it ended, after the output does.
    pub async fn stream(
        &self,
        id: &str,
        command: &[String],
        env: &[String],
    ) -> Result<(
        String,
        impl Stream<Item = Result<LogOutput>> + Unpin + use<>,
    )> {
        self.stream_as(None, id, command, env).await
    }

    async fn stream_as(
        &self,
        user: Option<&str>,
        id: &str,
        command: &[String],
        env: &[String],
    ) -> Result<(
        String,
        impl Stream<Item = Result<LogOutput>> + Unpin + use<>,
    )> {
        let config = ExecConfig {
            user: user.map(str::to_owned),
            attach_stdout: Some(true),
            attach_stderr: Some(true),
            cmd: Some(command.to_vec()),
            env: Some(env.to_vec()),
            ..Default::default()
        };
        let exec = self.docker.create_exec(id, config).await?.id;
        match self.docker.start_exec(&exec, None).await? {
            StartExecResults::Attached { output, .. } => Ok((exec, output.map_err(Error::from))),
            StartExecResults::Detached => Err(Error::Internal(
                "Docker did not attach to the program.".into(),
            )),
        }
    }

    pub async fn exit_code(&self, exec: &str) -> Result<i64> {
        let code = self.docker.inspect_exec(exec).await?.exit_code;
        Ok(code.unwrap_or(-1))
    }

    /// The exit code of a program inside a container, or nothing while it runs.
    pub async fn ended(&self, exec: &str) -> Result<Option<i64>> {
        let details = self.docker.inspect_exec(exec).await?;
        // For a moment, it does not run anymore and has no code yet.
        let is_running = details.running != Some(false);
        Ok(details.exit_code.filter(|_| !is_running))
    }

    /// Whether something runs in a container besides what it was made for.
    pub async fn has_programs(&self, id: &str) -> Result<bool> {
        let details = self.docker.inspect_container(id, None).await?;
        Ok(details.exec_ids.is_some_and(|ids| !ids.is_empty()))
    }

    /// Runs a program inside a container with a terminal of its own, and returns
    /// what it shows and where to type.
    pub async fn open_terminal(
        &self,
        id: &str,
        command: &[&str],
        env: Vec<String>,
        (columns, rows): (u16, u16),
    ) -> Result<Terminal> {
        let config = ExecConfig {
            attach_stdin: Some(true),
            attach_stdout: Some(true),
            attach_stderr: Some(true),
            tty: Some(true),
            console_size: Some(vec![rows.into(), columns.into()]),
            cmd: Some(command.iter().map(|&arg| arg.to_owned()).collect()),
            env: Some(env),
            ..Default::default()
        };
        let exec = self.docker.create_exec(id, config).await?.id;
        let options = StartExecOptions {
            tty: true,
            ..Default::default()
        };
        match self.docker.start_exec(&exec, Some(options)).await? {
            StartExecResults::Attached { output, input } => Ok(Terminal {
                exec,
                output: Box::pin(output.map(|chunk| Ok(chunk?.into_bytes()))),
                input,
            }),
            StartExecResults::Detached => Err(Error::Internal(
                "Docker did not attach to the program.".into(),
            )),
        }
    }

    pub async fn resize_terminal(&self, exec: &str, (columns, rows): (u16, u16)) -> Result<()> {
        let options = ResizeExecOptionsBuilder::default()
            .w(columns.into())
            .h(rows.into())
            .build();
        Ok(self.docker.resize_exec(exec, options).await?)
    }

    pub async fn start(&self, id: &str) -> Result<()> {
        self.docker.start_container(id, None).await?;
        Ok(())
    }

    pub async fn stop(&self, id: &str) -> Result<()> {
        let stopped = self.docker.stop_container(id, None::<StopContainerOptions>);
        ignore_missing(stopped.await)
    }

    /// Freezes every program of a container, until `resume`.
    pub async fn pause(&self, id: &str) -> Result<()> {
        self.docker.pause_container(id).await?;
        Ok(())
    }

    pub async fn resume(&self, id: &str) -> Result<()> {
        match self.docker.unpause_container(id).await {
            // It stopped or resumed in the meantime.
            Err(DockerError::DockerResponseServerError {
                status_code: 409 | 500,
                ..
            }) => Ok(()),
            result => ignore_missing(result),
        }
    }

    /// `task` marks a volume that is not the data of any app.
    pub async fn create_volume(&self, name: &str, task: Option<&str>) -> Result<()> {
        let mut labels = HashMap::from([(LABEL_INSTANCE.to_owned(), self.instance.clone())]);
        labels.extend(task.map(|task| (LABEL_TASK.to_owned(), task.to_owned())));
        // Docker returns the existing one when there is one.
        let request = VolumeCreateRequest {
            name: Some(name.to_owned()),
            labels: Some(labels),
            ..Default::default()
        };
        self.docker.create_volume(request).await?;
        Ok(())
    }

    pub async fn has_volume(&self, name: &str) -> Result<bool> {
        match self.docker.inspect_volume(name).await {
            Ok(_) => Ok(true),
            Err(err) if is_missing(&err) => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    pub async fn remove_volume(&self, name: &str) -> Result<()> {
        let removed = self
            .docker
            .remove_volume(name, None::<RemoveVolumeOptions>)
            .await;
        ignore_missing(removed)
    }

    /// Ends the tasks that use a volume, like a download of its files.
    pub async fn free_volume(&self, name: &str) -> Result<()> {
        for _ in 0..25 {
            let options = ListContainersOptionsBuilder::default()
                .all(true)
                .filters(&HashMap::from([("volume", vec![name])]))
                .build();
            let mut found = self.docker.list_containers(Some(options)).await?;
            found.retain(|container| {
                let labels = container.labels.as_ref();
                labels.is_some_and(|l| l.contains_key(LABEL_TASK) && !l.contains_key(LABEL_APP))
            });
            if found.is_empty() {
                break;
            }
            for id in found.into_iter().filter_map(|container| container.id) {
                // It fails when the task is just being removed by itself.
                let _ = self.remove(&id).await;
            }
            sleep(Duration::from_millis(200)).await;
        }
        Ok(())
    }

    /// A new name for the data of an app.
    pub fn volume_name(&self, app_name: &str, id: &str) -> String {
        format!("plainship-data-{}-{app_name}-{id}", self.instance)
    }

    /// Creates a container for a task, without starting it.
    pub async fn create_helper(&self, helper: &Helper<'_>) -> Result<String> {
        let memory = helper.memory_mb * 1024 * 1024;
        let body = ContainerCreateBody {
            image: Some(helper.image.to_owned()),
            entrypoint: helper.command.clone().filter(|_| helper.sandbox),
            cmd: helper.command.clone().filter(|_| !helper.sandbox),
            user: helper.sandbox.then(|| "65534:65534".to_owned()),
            env: Some(helper.env.clone()),
            labels: Some(
                self.labels(helper.image, &[(LABEL_TASK, helper.task.to_owned())])
                    .await?,
            ),
            host_config: Some(HostConfig {
                memory: Some(memory),
                memory_swap: Some(memory),
                shm_size: Some(SHARED_MEMORY),
                // The apps go first when there is not enough for everyone.
                cpu_shares: Some(256),
                oom_score_adj: Some(500),
                init: Some(true),
                pids_limit: Some(MAX_PROCESSES),
                mounts: Some(mounts(helper.folders)),
                network_mode: Some(if helper.sandbox { "bridge" } else { "none" }.to_owned()),
                cap_drop: if helper.sandbox {
                    Some(vec!["ALL".to_owned()])
                } else {
                    common_config().cap_drop
                },
                restart_policy: None,
                ..common_config()
            }),
            stop_timeout: Some(STOP_WITH_DATA_SECONDS),
            ..Default::default()
        };
        Ok(self.docker.create_container(None, body).await?.id)
    }

    /// Removes the containers and volumes of a task, or of all of them.
    pub async fn clean_up(&self, task: Option<&str>) -> Result<()> {
        let instance = format!("{LABEL_INSTANCE}={}", self.instance);
        let task = task.map_or(LABEL_TASK.to_owned(), |task| format!("{LABEL_TASK}={task}"));
        let filters = HashMap::from([("label", vec![instance.as_str(), task.as_str()])]);
        let options = ListContainersOptionsBuilder::default()
            .all(true)
            .filters(&filters)
            .build();
        for container in self.docker.list_containers(Some(options)).await? {
            let labels = container.labels.unwrap_or_default();
            let value = |name| labels.get(name).filter(|value| !value.is_empty());
            // An app from before each label had a value may bring one like it.
            let is_task = value(LABEL_TASK).is_some() && value(LABEL_APP).is_none();
            if let Some(id) = container.id.filter(|_| is_task) {
                self.remove(&id).await?;
            }
        }
        let options = ListVolumesOptionsBuilder::default()
            .filters(&filters)
            .build();
        let found = self.docker.list_volumes(Some(options)).await?;
        for volume in found.volumes.unwrap_or_default() {
            self.remove_volume(&volume.name).await?;
        }
        Ok(())
    }

    /// Everything under a path of a container, as a tar.
    pub fn archive(
        &self,
        id: &str,
        path: &str,
    ) -> impl Stream<Item = Result<Bytes>> + Send + Unpin + use<> {
        let options = DownloadFromContainerOptionsBuilder::default()
            .path(path)
            .build();
        let docker = self.docker.clone();
        let archive = docker.download_from_container(id, Some(options));
        Box::pin(archive.map_err(Error::from))
    }

    /// The same, or nothing when the container does not have that path.
    pub async fn archive_if_there(
        &self,
        id: &str,
        path: &str,
    ) -> Result<Option<impl Stream<Item = Result<Bytes>> + Send + Unpin + use<>>> {
        let mut archive = self.archive(id, path);
        match archive.try_next().await {
            Ok(Some(first)) => Ok(Some(stream::iter([Ok(first)]).chain(archive))),
            Ok(None) => Ok(None),
            Err(Error::Docker(err)) if is_missing(&err) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// What was added to a container outside of its folders.
    pub async fn added_files(&self, id: &str) -> Result<Vec<String>> {
        let changes = self.docker.container_changes(id).await?;
        let paths = changes.unwrap_or_default().into_iter();
        Ok(paths.map(|change| change.path).collect())
    }

    /// What a program inside a container prints. It ends with an error when
    /// the program does.
    pub async fn output(
        &self,
        id: &str,
        command: &[&str],
    ) -> Result<impl Stream<Item = Result<Bytes>> + Send + Unpin + use<>> {
        let command: Vec<_> = command.iter().map(|&arg| arg.to_owned()).collect();
        let (exec, output) = self.stream(id, &command, &[]).await?;
        let state = Some((self.clone(), exec, output, String::new()));
        Ok(Box::pin(stream::try_unfold(state, |state| async move {
            let Some((engine, exec, mut output, mut errors)) = state else {
                return Ok(None);
            };
            while let Some(chunk) = output.try_next().await? {
                match chunk {
                    LogOutput::StdErr { message } => {
                        keep_end(&mut errors, &String::from_utf8_lossy(&message));
                    }
                    chunk => {
                        let bytes = chunk.into_bytes();
                        return Ok(Some((bytes, Some((engine, exec, output, errors)))));
                    }
                }
            }
            match engine.exit_code(&exec).await? {
                0 => Ok(None),
                code => Err(failure(code, &errors)),
            }
        })))
    }

    /// Where Docker keeps everything, on the computer that it runs on.
    pub async fn root_dir(&self) -> Result<Option<String>> {
        Ok(self.docker.info().await?.docker_root_dir)
    }

    /// Runs a program inside a container with `input`, and fails if it does.
    /// Returns the end of what it printed.
    pub async fn feed(
        &self,
        id: &str,
        command: &[&str],
        mut input: impl Stream<Item = Result<Bytes>> + Unpin,
    ) -> Result<String> {
        let config = ExecConfig {
            attach_stdin: Some(true),
            attach_stdout: Some(true),
            attach_stderr: Some(true),
            cmd: Some(command.iter().map(|&arg| arg.to_owned()).collect()),
            ..Default::default()
        };
        let exec = self.docker.create_exec(id, config).await?.id;
        let StartExecResults::Attached {
            mut output,
            input: mut stdin,
        } = self.docker.start_exec(&exec, None).await?
        else {
            return Err(Error::Internal(
                "Docker did not attach to the program.".into(),
            ));
        };
        let mut printed = String::new();
        let write = async {
            while let Some(chunk) = input.try_next().await? {
                if stdin.write_all(&chunk).await.is_err() {
                    // The program ended early, and its exit code says why.
                    return Ok(());
                }
            }
            let _ = stdin.shutdown().await;
            Ok::<_, Error>(())
        };
        // Reading at the same time, or a program that prints a lot would wait
        // forever.
        let read = async {
            while let Some(chunk) = output.try_next().await? {
                keep_end(&mut printed, &String::from_utf8_lossy(&chunk.into_bytes()));
            }
            Ok::<_, Error>(())
        };
        tokio::pin!(write, read);
        tokio::select! {
            result = &mut write => {
                result?;
                read.await?;
            }
            // It ended without waiting for the rest of the input.
            result = &mut read => result?,
        }
        match self.exit_code(&exec).await? {
            0 => Ok(printed),
            code => Err(failure(code, &printed)),
        }
    }

    pub async fn remove(&self, id: &str) -> Result<()> {
        let options = RemoveContainerOptionsBuilder::default()
            .force(true)
            .v(true)
            .build();
        ignore_missing(self.docker.remove_container(id, Some(options)).await)
    }

    pub async fn containers(&self) -> Result<Vec<Container>> {
        let label = format!("{LABEL_INSTANCE}={}", self.instance);
        let options = ListContainersOptionsBuilder::default()
            .all(true)
            .filters(&HashMap::from([("label", vec![label.as_str()])]))
            .build();
        let mut containers = Vec::new();
        for summary in self.docker.list_containers(Some(options)).await? {
            let Some(id) = summary.id else { continue };
            // It may have been removed since the list was made.
            if let Some(container) = self.container(&id).await? {
                containers.push(container);
            }
        }
        Ok(containers)
    }

    pub async fn container(&self, id: &str) -> Result<Option<Container>> {
        match self.docker.inspect_container(id, None).await {
            Ok(details) => Ok(parse(details)),
            Err(err) if is_missing(&err) => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    /// Container lifecycle events of this installation.
    pub fn events(&self) -> impl Stream<Item = Result<EventMessage>> + use<> {
        let label = format!("{LABEL_INSTANCE}={}", self.instance);
        let options = EventsOptionsBuilder::default()
            .filters(&HashMap::from([
                ("type", vec!["container"]),
                ("label", vec![label.as_str()]),
            ]))
            .build();
        let docker = self.docker.clone();
        docker.events(Some(options)).map_err(Error::from)
    }

    /// Every container of an app: its id, app, deploy, and whether it runs.
    /// Cheaper than `containers`, which asks about each one.
    pub async fn list_apps(&self) -> Result<Vec<Listed>> {
        let label = format!("{LABEL_INSTANCE}={}", self.instance);
        let filters = HashMap::from([("label", vec![label.as_str(), LABEL_APP])]);
        let options = ListContainersOptionsBuilder::default()
            .all(true)
            .filters(&filters)
            .build();
        let found = self.docker.list_containers(Some(options)).await?;
        let parse = |summary: ContainerSummary| {
            let labels = summary.labels?;
            Some(Listed {
                id: summary.id?,
                app_id: labels.get(LABEL_APP)?.parse().ok()?,
                deploy_id: labels.get(LABEL_DEPLOY)?.parse().ok()?,
                running: summary.state == Some(ContainerSummaryStateEnum::RUNNING),
            })
        };
        Ok(found.into_iter().filter_map(parse).collect())
    }

    /// What a container used since it started, and its memory limit. `None`
    /// when it is not running anymore.
    pub async fn usage(&self, id: &str) -> Result<Option<(Counters, i64)>> {
        let options = StatsOptionsBuilder::default()
            .stream(false)
            .one_shot(true)
            .build();
        let mut stats = Box::pin(self.docker.stats(id, Some(options)));
        let Some(stats) = stats.try_next().await? else {
            return Ok(None);
        };
        let memory = stats.memory_stats.unwrap_or_default();
        let Some(used) = memory.usage else {
            return Ok(None);
        };
        // Files that Linux keeps in memory while nobody needs the space.
        let details = memory.stats.unwrap_or_default();
        let cached = ["inactive_file", "total_inactive_file"]
            .iter()
            .find_map(|name| details.get(*name))
            .copied()
            .unwrap_or(0);
        let cpu = stats.cpu_stats.and_then(|cpu| cpu.cpu_usage?.total_usage);
        let networks = stats.networks.unwrap_or_default();
        let network = |field: fn(&ContainerNetworkStats) -> Option<u64>| {
            networks.values().filter_map(field).sum::<u64>() as i64
        };
        let blocks = stats
            .blkio_stats
            .and_then(|io| io.io_service_bytes_recursive)
            .unwrap_or_default();
        let disk = |name: &str| {
            let wanted = |entry: &&ContainerBlkioStatEntry| {
                let op = entry.op.as_deref();
                op.is_some_and(|op| op.eq_ignore_ascii_case(name))
            };
            let values = blocks.iter().filter(wanted);
            values.filter_map(|entry| entry.value).sum::<u64>() as i64
        };
        let counters = Counters {
            cpu_ns: cpu.unwrap_or(0) as i64,
            memory: used.saturating_sub(cached) as i64,
            received: network(|n| n.rx_bytes),
            sent: network(|n| n.tx_bytes),
            read: disk("read"),
            written: disk("write"),
        };
        Ok(Some((counters, memory.limit.unwrap_or(0) as i64)))
    }

    /// The lines since a moment, in seconds, then new ones as they are written.
    pub fn follow_logs(&self, id: &str, since: i64) -> impl Stream<Item = Result<LogLine>> + use<> {
        let options = LogsOptionsBuilder::default()
            .follow(true)
            .stdout(true)
            .stderr(true)
            .timestamps(true)
            .since(i32::try_from(since).unwrap_or(0))
            .build();
        let docker = self.docker.clone();
        docker
            .logs(id, Some(options))
            .map(|chunk| Ok(LogLine::from(chunk?)))
    }

    pub async fn last_logs(&self, id: &str) -> Result<Vec<LogLine>> {
        let options = LogsOptionsBuilder::default()
            .stdout(true)
            .stderr(true)
            .timestamps(true)
            .tail(LAST_LOGS)
            .build();
        self.docker
            .logs(id, Some(options))
            .map(|chunk| Ok(LogLine::from(chunk?)))
            .try_collect()
            .await
    }

    async fn ensure_network(&self) -> Result<()> {
        if self.docker.inspect_network(NETWORK, None).await.is_ok() {
            return Ok(());
        }
        let request = NetworkCreateRequest {
            name: NETWORK.to_owned(),
            driver: Some("bridge".to_owned()),
            ..Default::default()
        };
        match self.docker.create_network(request).await {
            Ok(_) => Ok(()),
            // Another deploy created it first.
            Err(DockerError::DockerResponseServerError {
                status_code: 409, ..
            }) => Ok(()),
            Err(err) => Err(err.into()),
        }
    }
}

fn mounts(folders: &[Folder]) -> Vec<Mount> {
    let mount = |folder: &Folder| Mount {
        typ: Some(MountType::VOLUME),
        source: Some(folder.name.clone()),
        target: Some(folder.path.clone()),
        ..Default::default()
    };
    folders.iter().map(mount).collect()
}

/// Adds to a text that only matters for its last lines.
fn keep_end(text: &mut String, more: &str) {
    const KEPT: usize = 2_000;
    text.push_str(more);
    if text.len() > KEPT {
        let start = text.ceil_char_boundary(text.len() - KEPT);
        text.drain(..start);
    }
}

fn failure(code: i64, printed: &str) -> Error {
    let mut lines = printed.lines().map(str::trim);
    let last = lines.rfind(|line| !line.is_empty());
    Error::Internal(match last {
        Some(line) => line.to_owned(),
        None => format!("The program ended with code {code}."),
    })
}

/// What every container gets, whatever it runs.
fn common_config() -> HostConfig {
    HostConfig {
        network_mode: Some(NETWORK.to_owned()),
        restart_policy: Some(RestartPolicy {
            name: Some(RestartPolicyNameEnum::UNLESS_STOPPED),
            maximum_retry_count: None,
        }),
        security_opt: Some(vec!["no-new-privileges".to_owned()]),
        // With it, an app could pretend to be another one on their network.
        cap_drop: Some(vec!["NET_RAW".to_owned()]),
        // Docker keeps logs forever by default, which fills the disk.
        log_config: Some(HostConfigLogConfig {
            typ: Some("json-file".to_owned()),
            config: Some(HashMap::from([
                ("max-size".to_owned(), "10m".to_owned()),
                ("max-file".to_owned(), "3".to_owned()),
            ])),
        }),
        ..Default::default()
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct LogLine {
    /// RFC 3339, or empty when Docker sent a line without a time.
    pub at: String,
    pub text: String,
    pub error: bool,
}

impl From<LogOutput> for LogLine {
    fn from(output: LogOutput) -> Self {
        let error = matches!(output, LogOutput::StdErr { .. });
        let bytes = output.into_bytes();
        let line = String::from_utf8_lossy(&bytes);
        let line = line.trim_end_matches(['\n', '\r']);
        let (at, text) = match line.split_once(' ') {
            Some((at, text)) if is_timestamp(at) => (at, text),
            None if is_timestamp(line) => (line, ""),
            _ => ("", line),
        };
        Self {
            at: at.to_owned(),
            text: text.to_owned(),
            error,
        }
    }
}

fn is_timestamp(text: &str) -> bool {
    text.len() >= 20
        && text.as_bytes()[10] == b'T'
        && text.starts_with(|c: char| c.is_ascii_digit())
}

fn parse(details: ContainerInspectResponse) -> Option<Container> {
    let labels = details.config?.labels?;
    let state = details.state?;
    Some(Container {
        id: details.id?,
        app_id: labels.get(LABEL_APP)?.parse().ok()?,
        deploy_id: labels.get(LABEL_DEPLOY)?.parse().ok()?,
        running: matches!(
            state.status,
            Some(ContainerStateStatusEnum::RUNNING | ContainerStateStatusEnum::PAUSED)
        ),
        paused: state.status == Some(ContainerStateStatusEnum::PAUSED),
        restarts: details.restart_count.unwrap_or(0),
        exit_code: state.exit_code.unwrap_or(0),
        out_of_memory: state.oom_killed.unwrap_or(false),
    })
}

fn is_missing(err: &DockerError) -> bool {
    matches!(
        err,
        DockerError::DockerResponseServerError {
            status_code: 404,
            ..
        }
    )
}

fn ignore_missing<T>(result: std::result::Result<T, DockerError>) -> Result<()> {
    match result {
        Ok(_) => Ok(()),
        Err(err) if is_missing(&err) => Ok(()),
        Err(err) => Err(err.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_lines_keep_their_time_and_stream() {
        let line = |text: &'static str| {
            LogLine::from(LogOutput::StdErr {
                message: text.as_bytes().into(),
            })
        };
        let parsed = line("2026-12-24T17:28:00.5Z out of memory\n");
        assert_eq!(parsed.at, "2026-12-24T17:28:00.5Z");
        assert_eq!(parsed.text, "out of memory");
        assert!(parsed.error);

        assert_eq!(line("2026-12-24T17:28:00.5Z\n").text, "");
        assert_eq!(line("no time here").text, "no time here");
        assert_eq!(line("").text, "");
    }

    /// What Docker 29 answers about an image while it removes it.
    #[tokio::test]
    async fn an_image_that_is_leaving_is_not_here() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let _ = socket.read(&mut [0; 4096]).await.unwrap();
            let body = r#"{"Id":"sha256:5f10","Config":{},"RootFS":{}}"#;
            let length = body.len();
            let answer = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {length}\r\n\r\n{body}"
            );
            socket.write_all(answer.as_bytes()).await.unwrap();
        });
        let mut engine = Engine::unreachable();
        engine.docker = Docker::connect_with_http(&url, 5, bollard::API_DEFAULT_VERSION).unwrap();
        assert_eq!(engine.image_id("nginx:1").await.unwrap(), None);
    }
}
