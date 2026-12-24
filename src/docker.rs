//! Every call to Docker goes through here, so a change in its API or in the
//! client library stays in one file.

use std::collections::HashMap;

use bollard::{
    Docker,
    container::LogOutput,
    errors::Error as DockerError,
    models::{
        ContainerCreateBody, ContainerInspectResponse, ContainerStateStatusEnum, EventMessage,
        HostConfig, HostConfigLogConfig, NetworkCreateRequest, RestartPolicy,
        RestartPolicyNameEnum,
    },
    query_parameters::{
        CreateContainerOptionsBuilder, CreateImageOptionsBuilder, EventsOptionsBuilder,
        InspectImageOptions, ListContainersOptionsBuilder, LogsOptionsBuilder,
        RemoveContainerOptionsBuilder, StopContainerOptionsBuilder,
    },
};
use futures_util::{Stream, StreamExt, TryStreamExt};

use crate::error::{Error, Result};

const NETWORK: &str = "plainship";
const LABEL_INSTANCE: &str = "plainship.instance";
const LABEL_APP: &str = "plainship.app";
const LABEL_DEPLOY: &str = "plainship.deploy";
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
            Err(_)
                if self
                    .docker
                    .inspect_image(image, None::<InspectImageOptions>)
                    .await
                    .is_ok() =>
            {
                Ok(())
            }
            Err(err) => Err(err.into()),
        }
    }

    /// Creates and starts a container, and returns its id.
    pub async fn run(&self, spec: &Spec<'_>) -> Result<String> {
        self.ensure_network().await?;
        let name = format!("plainship-{}-{}", spec.app_name, spec.deploy_id);
        let memory = spec.memory_mb * 1024 * 1024;
        let body = ContainerCreateBody {
            image: Some(spec.image.to_owned()),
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
                pids_limit: Some(2048),
                init: Some(true),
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
