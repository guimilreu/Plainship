//! Every call to Docker goes through here, so a change in its API or in the
//! client library stays in one file.

use std::{collections::HashMap, path::Path};

use bollard::{
    Docker, body_full,
    container::LogOutput,
    errors::Error as DockerError,
    exec::StartExecResults,
    models::{
        ContainerCreateBody, ContainerInspectResponse, ContainerStateStatusEnum,
        ContainerSummaryStateEnum, EventMessage, ExecConfig, HostConfig, HostConfigLogConfig,
        NetworkCreateRequest, PortBinding, RestartPolicy, RestartPolicyNameEnum,
    },
    query_parameters::{
        CreateContainerOptionsBuilder, CreateImageOptionsBuilder, EventsOptionsBuilder,
        InspectImageOptions, ListContainersOptionsBuilder, LogsOptionsBuilder,
        RemoveContainerOptionsBuilder, StopContainerOptionsBuilder,
        UploadToContainerOptionsBuilder,
    },
};
use futures_util::{Stream, StreamExt, TryStreamExt};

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
const STOP_SECONDS: i32 = 10;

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

pub struct ProxyContainer {
    pub id: String,
    pub running: bool,
    pub version: String,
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
            Err(_) if self.has_image(image).await? => Ok(()),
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

    pub async fn has_image(&self, image: &str) -> Result<bool> {
        match self
            .docker
            .inspect_image(image, None::<InspectImageOptions>)
            .await
        {
            Ok(_) => Ok(true),
            Err(err) if is_missing(&err) => Ok(false),
            Err(err) => Err(err.into()),
        }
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

    pub async fn proxy(&self) -> Result<Option<ProxyContainer>> {
        let label = format!("{LABEL_INSTANCE}={}", self.instance);
        let options = ListContainersOptionsBuilder::default()
            .all(true)
            .filters(&HashMap::from([(
                "label",
                vec![label.as_str(), LABEL_PROXY],
            )]))
            .build();
        let found = self.docker.list_containers(Some(options)).await?;
        Ok(found.into_iter().next().and_then(|summary| {
            Some(ProxyContainer {
                id: summary.id?,
                running: summary.state == Some(ContainerSummaryStateEnum::RUNNING),
                version: summary.labels?.remove(LABEL_PROXY)?,
            })
        }))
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

    /// Runs a program inside a container, and returns its exit code and output.
    pub async fn exec(&self, id: &str, command: &[&str]) -> Result<(i64, String)> {
        let config = ExecConfig {
            attach_stdout: Some(true),
            attach_stderr: Some(true),
            cmd: Some(command.iter().map(|&arg| arg.to_owned()).collect()),
            ..Default::default()
        };
        let exec = self.docker.create_exec(id, config).await?.id;
        let mut text = String::new();
        if let StartExecResults::Attached { mut output, .. } =
            self.docker.start_exec(&exec, None).await?
        {
            while let Some(chunk) = output.try_next().await? {
                text.push_str(&String::from_utf8_lossy(&chunk.into_bytes()));
            }
        }
        let code = self.docker.inspect_exec(&exec).await?.exit_code;
        Ok((code.unwrap_or(-1), text))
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

    /// The last `tail` lines, then new ones as they are written.
    pub fn follow_logs(&self, id: &str, tail: u32) -> impl Stream<Item = Result<LogLine>> + use<> {
        let options = LogsOptionsBuilder::default()
            .follow(true)
            .stdout(true)
            .stderr(true)
            .timestamps(true)
            .tail(&tail.to_string())
            .build();
        let docker = self.docker.clone();
        docker
            .logs(id, Some(options))
            .map(|chunk| Ok(LogLine::from(chunk?)))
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
