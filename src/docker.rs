//! Every call to Docker goes through here, so a change in its API or in the
//! client library stays in one file.

use std::{collections::HashMap, io, path::Path, time::Duration};

use axum::body::Bytes;

use bollard::{
    Docker, body_full, body_try_stream,
    container::LogOutput,
    errors::Error as DockerError,
    exec::StartExecResults,
    models::{
        ContainerBlkioStatEntry, ContainerCreateBody, ContainerInspectResponse,
        ContainerNetworkStats, ContainerStateStatusEnum, ContainerSummary,
        ContainerSummaryStateEnum, EventMessage, ExecConfig, HostConfig, HostConfigLogConfig,
        NetworkCreateRequest, PortBinding, RestartPolicy, RestartPolicyNameEnum,
    },
    query_parameters::{
        CreateContainerOptionsBuilder, CreateImageOptionsBuilder,
        DownloadFromContainerOptionsBuilder, EventsOptionsBuilder, ImportImageOptionsBuilder,
        InspectImageOptions, ListContainersOptionsBuilder, LogsOptionsBuilder,
        RemoveContainerOptionsBuilder, RemoveImageOptions, StatsOptionsBuilder,
        StopContainerOptionsBuilder, UploadToContainerOptionsBuilder,
    },
};
use futures_util::{Stream, StreamExt, TryStreamExt};
use tokio::time::sleep;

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
const STOP_SECONDS: i32 = 10;
/// The last words of a version that did not start.
const LAST_LOGS: &str = "50";
/// What BuildKit keeps so that the next build is faster.
const BUILD_CACHE_MB: &str = "4000";
const GB: i64 = 1024 * 1024 * 1024;

#[derive(Clone)]
pub struct Engine {
    docker: Docker,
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
    pub restarts: i64,
    pub exit_code: i64,
    pub out_of_memory: bool,
}

impl Engine {
    pub fn connect(instance: String) -> Result<Self> {
        Ok(Self {
            docker: Docker::connect_with_defaults()?,
            instance,
        })
    }

    pub async fn pull(&self, image: &str) -> Result<()> {
        let options = CreateImageOptionsBuilder::default()
            .from_image(image)
            .build();
        let pulled = self
            .docker
            .create_image(Some(options), None, None)
            .try_for_each(|_| async { Ok(()) })
            .await;
        match pulled {
            Ok(()) => Ok(()),
            // An image built on this server is in no registry.
            Err(_) if self.image_id(image).await?.is_some() => Ok(()),
            Err(err) => Err(err.into()),
        }
    }

    /// Creates and starts a container, and returns its id.
    pub async fn run(&self, spec: &Spec<'_>) -> Result<String> {
        self.ensure_network().await?;
        let name = container_name(spec.app_name, spec.deploy_id);
        let memory = spec.memory_mb * 1024 * 1024;
        let body = ContainerCreateBody {
            image: Some(spec.image.to_owned()),
            env: Some(spec.env.clone()),
            labels: Some(HashMap::from([
                (LABEL_INSTANCE.to_owned(), self.instance.clone()),
                (LABEL_APP.to_owned(), spec.app_id.to_string()),
                (LABEL_DEPLOY.to_owned(), spec.deploy_id.to_string()),
            ])),
            host_config: Some(HostConfig {
                memory: Some(memory),
                // Equal to the memory limit, which means no swap. An app that
                // swaps slows down every other app on the server.
                memory_swap: Some(memory),
                nano_cpus: spec.cpu_millis.map(|millis| millis * 1_000_000),
                pids_limit: Some(2048),
                init: Some(true),
                ..common_config()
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
            Err(err) if is_missing(&err) => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    /// Returns whether the image is gone. It stays while a container needs it.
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

    /// Adds an image from the tar that a build made.
    pub async fn load_image(
        &self,
        image: impl Stream<Item = io::Result<Bytes>> + Send + 'static,
    ) -> Result<()> {
        let options = ImportImageOptionsBuilder::default().quiet(true).build();
        self.docker
            .import_image(options, body_try_stream(image), None)
            .try_for_each(|_| async { Ok(()) })
            .await?;
        Ok(())
    }

    /// The port that the image says it uses. The lowest one when there are
    /// several, because that is where images put HTTP.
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
            .min())
    }

    pub async fn proxy(&self) -> Result<Option<Service>> {
        self.service(LABEL_PROXY).await
    }

    async fn service(&self, kind: &str) -> Result<Option<Service>> {
        let label = format!("{LABEL_INSTANCE}={}", self.instance);
        let options = ListContainersOptionsBuilder::default()
            .all(true)
            .filters(&HashMap::from([("label", vec![label.as_str(), kind])]))
            .build();
        let found = self.docker.list_containers(Some(options)).await?;
        Ok(found.into_iter().next().and_then(|summary| {
            Some(Service {
                id: summary.id?,
                running: summary.state == Some(ContainerSummaryStateEnum::RUNNING),
                version: summary.labels?.remove(kind)?,
            })
        }))
    }

    /// Starts BuildKit if it is not running, and returns its container.
    /// `railpack` is the image with the program that plans builds.
    pub async fn builder(&self, image: &str, railpack: &str) -> Result<String> {
        let version = format!("{image} {railpack} {BUILD_CACHE_MB}");
        match self.service(LABEL_BUILDER).await? {
            Some(builder) if builder.version == version => {
                if !builder.running {
                    self.start(&builder.id).await?;
                    self.wait_for_builder(&builder.id).await?;
                }
                return Ok(builder.id);
            }
            Some(builder) => self.remove(&builder.id).await?,
            None => {}
        }
        for image in [image, railpack] {
            if self.image_id(image).await?.is_none() {
                self.pull(image).await?;
            }
        }
        let total = self.docker.info().await?.mem_total.unwrap_or(4 * GB);
        let body = ContainerCreateBody {
            image: Some(image.to_owned()),
            cmd: Some(vec![
                "--oci-worker-gc".into(),
                "--oci-worker-gc-keepstorage".into(),
                BUILD_CACHE_MB.into(),
            ]),
            labels: Some(HashMap::from([
                (LABEL_INSTANCE.to_owned(), self.instance.clone()),
                (LABEL_BUILDER.to_owned(), version),
            ])),
            host_config: Some(HostConfig {
                // BuildKit creates containers of its own, and only they run
                // the code of the app.
                privileged: Some(true),
                // Builds stay away from the network of the apps.
                network_mode: Some("bridge".to_owned()),
                security_opt: None,
                memory: Some((total / 2).max(total.min(GB))),
                // The apps go first when there is not enough for everyone.
                cpu_shares: Some(256),
                oom_score_adj: Some(500),
                restart_policy: None,
                binds: Some(vec![format!(
                    "plainship-builds-{}:/var/lib/buildkit",
                    self.instance
                )]),
                ..common_config()
            }),
            ..Default::default()
        };
        let name = format!("plainship-builder-{}", self.instance);
        let options = CreateContainerOptionsBuilder::default().name(&name).build();
        let id = self.docker.create_container(Some(options), body).await?.id;
        let ready = async {
            self.copy_program(railpack, "/railpack", &id, "/usr/bin")
                .await?;
            self.start(&id).await?;
            self.wait_for_builder(&id).await
        }
        .await;
        if let Err(err) = ready {
            // Half a builder would look like a good one next time.
            self.remove(&id).await?;
            return Err(err);
        }
        Ok(id)
    }

    pub async fn stop_builder(&self) -> Result<()> {
        match self.service(LABEL_BUILDER).await? {
            Some(builder) if builder.running => self.stop(&builder.id).await,
            _ => Ok(()),
        }
    }

    async fn wait_for_builder(&self, id: &str) -> Result<()> {
        for _ in 0..60 {
            if self.exec(id, &["buildctl", "debug", "workers"]).await?.0 == 0 {
                return Ok(());
            }
            sleep(Duration::from_millis(500)).await;
        }
        Err(Error::Internal("BuildKit did not start.".into()))
    }

    /// Copies a file out of an image, without running anything from it.
    async fn copy_program(&self, image: &str, path: &str, to: &str, dir: &str) -> Result<()> {
        let body = ContainerCreateBody {
            image: Some(image.to_owned()),
            labels: Some(HashMap::from([(
                LABEL_INSTANCE.to_owned(),
                self.instance.clone(),
            )])),
            ..Default::default()
        };
        let source = self.docker.create_container(None, body).await?.id;
        let options = DownloadFromContainerOptionsBuilder::default()
            .path(path)
            .build();
        let file = self
            .docker
            .download_from_container(&source, Some(options))
            .map_err(io::Error::other);
        let copied = self.unpack(to, dir, file).await;
        self.remove(&source).await?;
        copied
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
            labels: Some(HashMap::from([
                (LABEL_INSTANCE.to_owned(), self.instance.clone()),
                (LABEL_PROXY.to_owned(), spec.version()),
            ])),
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
        self.docker
            .upload_to_container(id, Some(options), body_try_stream(archive))
            .await?;
        Ok(())
    }

    /// Runs a program inside a container, and returns its exit code and output.
    pub async fn exec(&self, id: &str, command: &[&str]) -> Result<(i64, String)> {
        let command: Vec<_> = command.iter().map(|&arg| arg.to_owned()).collect();
        let (exec, mut output) = self.stream(id, &command, &[]).await?;
        let mut text = String::new();
        while let Some(chunk) = output.try_next().await? {
            text.push_str(&String::from_utf8_lossy(&chunk.into_bytes()));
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
        let config = ExecConfig {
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

    pub async fn start(&self, id: &str) -> Result<()> {
        self.docker.start_container(id, None).await?;
        Ok(())
    }

    pub async fn stop(&self, id: &str) -> Result<()> {
        let options = StopContainerOptionsBuilder::default()
            .t(STOP_SECONDS)
            .build();
        ignore_missing(self.docker.stop_container(id, Some(options)).await)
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

/// What every container gets, whatever it runs.
fn common_config() -> HostConfig {
    HostConfig {
        network_mode: Some(NETWORK.to_owned()),
        restart_policy: Some(RestartPolicy {
            name: Some(RestartPolicyNameEnum::UNLESS_STOPPED),
            maximum_retry_count: None,
        }),
        security_opt: Some(vec!["no-new-privileges".to_owned()]),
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
        running: state.status == Some(ContainerStateStatusEnum::RUNNING),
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
}
