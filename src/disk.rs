//! What uses the disk of the server, in words that people understand, and how
//! to get some of it back.

use std::{
    collections::{HashMap, HashSet},
    env, fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use reqwest::Client;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::{
    apps::Apps,
    builder,
    docker::Engine,
    error::{Error, Result},
    metrics::disk_usage,
    proxy,
};

/// Docker looks at every file of every volume to answer.
const TIMEOUT: Duration = Duration::from_secs(120);
const SOCKET: &str = "/var/run/docker.sock";

/// Bytes. Together with `free` they are the whole disk.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Parts {
    /// The versions that run, and what they wrote outside of their folders.
    apps: i64,
    old_versions: i64,
    builds: i64,
    data: i64,
    /// Logs, usage over time, and what else the panel keeps.
    panel: i64,
    other_docker: i64,
    everything_else: i64,
}

/// What can go without anyone missing it.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Spare {
    old_versions: i64,
    /// How many of them.
    versions: usize,
    builds: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Report {
    total: i64,
    free: i64,
    parts: Parts,
    spare: Spare,
}

#[derive(Serialize)]
pub struct Cleaned {
    freed: i64,
    /// What stayed, and why.
    skipped: Vec<String>,
    report: Report,
}

/// The answer of Docker. The names changed in its API 1.52, and both are here
/// because servers have old and new ones.
#[derive(Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
struct Answer {
    layers_size: Option<i64>,
    images: Option<Vec<Image>>,
    containers: Option<Vec<Container>>,
    volumes: Option<Vec<Volume>>,
    build_cache: Option<Vec<Cache>>,
    image_usage: Usage<Image>,
    container_usage: Usage<Container>,
    volume_usage: Usage<Volume>,
    build_cache_usage: Usage<Cache>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Usage<T> {
    total_size: Option<i64>,
    items: Option<Vec<T>>,
}

impl<T> Default for Usage<T> {
    fn default() -> Self {
        Self {
            total_size: None,
            items: None,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Image {
    id: String,
    repo_tags: Option<Vec<String>>,
    #[serde(default)]
    size: i64,
    /// The part of it that other images have too. -1 when nobody counted.
    #[serde(default)]
    shared_size: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Container {
    #[serde(rename = "ImageID", default)]
    image_id: String,
    labels: Option<HashMap<String, String>>,
    size_rw: Option<i64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Volume {
    name: String,
    usage_data: Option<VolumeUsage>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct VolumeUsage {
    size: i64,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Cache {
    #[serde(default)]
    size: i64,
    #[serde(default)]
    shared: bool,
}

#[derive(Clone)]
pub struct Disk(Arc<Inner>);

struct Inner {
    engine: Engine,
    apps: Apps,
    data: PathBuf,
    http: Client,
    address: String,
    /// It is a lot of work for the disk, so not twice at the same time.
    turn: Mutex<()>,
}

impl Disk {
    pub fn new(engine: Engine, apps: Apps, data: &Path) -> Result<Self> {
        // The client library only understands the newest answer.
        let host = env::var("DOCKER_HOST").unwrap_or_else(|_| format!("unix://{SOCKET}"));
        let http = Client::builder().timeout(TIMEOUT);
        let (http, address) = match host.strip_prefix("unix://") {
            Some(socket) => (
                http.unix_socket(PathBuf::from(socket)),
                "http://docker".into(),
            ),
            None => (http, host.replacen("tcp://", "http://", 1)),
        };
        Ok(Self(Arc::new(Inner {
            engine,
            apps,
            data: data.to_owned(),
            http: http
                .build()
                .map_err(|err| Error::Internal(err.to_string()))?,
            address,
            turn: Mutex::default(),
        })))
    }

    pub async fn report(&self) -> Result<Report> {
        let _turn = self.0.turn.lock().await;
        self.measure().await
    }

    /// Removes what is only there to save time later: old versions of apps, and
    /// what builds keep. Data and what others made never go.
    pub async fn clean(&self) -> Result<Cleaned> {
        let _turn = self.0.turn.try_lock().map_err(|_| {
            Error::Conflict("Plainship is still looking at the disk. Try again in a moment.".into())
        })?;
        let before = self.measure().await?;
        let mut skipped = Vec::new();
        for app in self.0.apps.list().await? {
            // An app that is busy is no reason to leave the others.
            if let Err(err) = self.0.apps.forget_spare_images(&app).await {
                skipped.push(format!("Old versions of {}: {err}", app.name));
            }
        }
        match self.0.apps.builder.forget().await {
            Ok(true) => {}
            Ok(false) => skipped.push("What builds keep: an app is being built.".into()),
            Err(err) => skipped.push(format!("What builds keep: {err}")),
        }
        let report = self.measure().await?;
        // What Docker says, because apps write to the disk at the same time.
        let used = |r: &Report| r.parts.apps + r.parts.old_versions + r.parts.builds;
        Ok(Cleaned {
            freed: (used(&before) - used(&report)).max(0),
            skipped,
            report,
        })
    }

    async fn measure(&self) -> Result<Report> {
        let answer = self.ask().await?;
        let current = self.0.apps.current_deploys().await?;
        let current = current.into_values().filter_map(|deploy| deploy.image_id);
        let spare = self.0.apps.spare_images().await?;
        let own = self.0.apps.own_images().await?;
        let data = self.0.data.clone();
        let panel = tokio::task::spawn_blocking(move || size_of(&data))
            .await
            .map_err(|err| Error::Internal(err.to_string()))?;
        let (used, total) = disk_usage(&self.0.data)
            .await
            .ok_or_else(|| Error::Internal("Could not find out how large the disk is.".into()))?;
        let (mut parts, spare) = divide(
            answer,
            self.0.engine.instance(),
            &current.collect(),
            &own,
            &spare,
        );
        parts.panel += panel;
        let known = parts.apps
            + parts.old_versions
            + parts.builds
            + parts.data
            + parts.panel
            + parts.other_docker;
        parts.everything_else = (used - known).max(0);
        Ok(Report {
            total,
            free: total - used,
            parts,
            spare,
        })
    }

    async fn ask(&self) -> Result<Answer> {
        let failed = |err: reqwest::Error| {
            Error::Internal(format!(
                "Docker did not say what uses the disk: {}",
                err.without_url()
            ))
        };
        let url = format!("{}/system/df?verbose=true", self.0.address);
        let response = self.0.http.get(url).send().await.map_err(failed)?;
        let response = response.error_for_status().map_err(failed)?;
        response.json().await.map_err(failed)
    }
}

/// Says to whom each thing belongs. `own` are the images that Plainship brought
/// here for an app, and `spare` the ones among them that can go.
fn divide(
    answer: Answer,
    instance: &str,
    current: &HashSet<String>,
    own: &HashSet<String>,
    spare: &HashSet<String>,
) -> (Parts, Spare) {
    let images = answer.images.or(answer.image_usage.items);
    let images = images.unwrap_or_default();
    let containers = answer.containers.or(answer.container_usage.items);
    let volumes = answer.volumes.or(answer.volume_usage.items);
    let caches = answer.build_cache.or(answer.build_cache_usage.items);
    let (mut parts, mut can_go) = (Parts::default(), Spare::default());

    let mut used = current.clone();
    for container in containers.unwrap_or_default() {
        let labels = container.labels.unwrap_or_default();
        let written = container.size_rw.unwrap_or(0);
        if labels.get("plainship.instance").map(String::as_str) != Some(instance) {
            parts.other_docker += written;
        } else if labels.contains_key("plainship.builder") {
            parts.builds += written;
        } else {
            parts.apps += written;
            used.insert(container.image_id);
        }
    }

    let built_here = format!("plainship-{instance}/");
    let (mut separate, mut largest_shared) = (0, 0);
    for image in &images {
        let shared = image.shared_size.max(0);
        let size = (image.size - shared).max(0);
        separate += size;
        largest_shared = largest_shared.max(shared);
        let tags = image.repo_tags.as_deref().unwrap_or_default();
        let is = |name: &str| tags.iter().any(|tag| tag == name);
        let part = if used.contains(&image.id) || is(proxy::IMAGE) {
            &mut parts.apps
        } else if own.contains(&image.id) || tags.iter().any(|tag| tag.starts_with(&built_here)) {
            &mut parts.old_versions
        } else if is(builder::IMAGE) || is(builder::RAILPACK) {
            &mut parts.builds
        } else {
            &mut parts.other_docker
        };
        *part += size;
        if spare.contains(&image.id) && !used.contains(&image.id) {
            can_go.old_versions += size;
            can_go.versions += 1;
        }
    }
    // What several images have in common is there once, and stays for as long as
    // one of them does.
    let total = answer.layers_size.or(answer.image_usage.total_size);
    let shared = total.map_or(largest_shared, |total| (total - separate).max(0));
    if used.is_empty() {
        parts.other_docker += shared;
    } else {
        parts.apps += shared;
    }

    for volume in volumes.unwrap_or_default() {
        let size = volume.usage_data.map_or(0, |usage| usage.size.max(0));
        let is = |kind: &str| volume.name == format!("plainship-{kind}-{instance}");
        if volume
            .name
            .starts_with(&format!("plainship-data-{instance}-"))
        {
            parts.data += size;
        } else if is("builder") {
            parts.builds += size;
            can_go.builds += size;
        } else if is("certificates") {
            parts.panel += size;
        } else {
            parts.other_docker += size;
        }
    }
    let caches = caches.unwrap_or_default();
    let caches = caches.iter().filter(|cache| !cache.shared);
    parts.other_docker += caches.map(|cache| cache.size).sum::<i64>();
    (parts, can_go)
}

/// The bytes of the files in a directory, without following links.
fn size_of(dir: &Path) -> i64 {
    let Ok(entries) = fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|entry| Some((entry.metadata().ok()?, entry.path())))
        .map(|(found, path)| {
            if found.is_dir() {
                size_of(&path)
            } else {
                found.len() as i64
            }
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn set(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|&id| id.to_owned()).collect()
    }

    /// The same server, as an old Docker and as a new one describe it.
    fn answers() -> [Value; 2] {
        let image = |id: &str, tag: &str, size: i64, shared: i64| json!({ "Id": id, "RepoTags": [tag], "Size": size, "SharedSize": shared });
        let images = json!([
            image("now", "plainship-abc/shop:9", 100, 70),
            image("before", "plainship-abc/shop:8", 90, 70),
            image("old", "plainship-abc/shop:7", 95, 70),
            image("buildkit", builder::IMAGE, 300, 0),
            image("caddy", proxy::IMAGE, 50, -1),
            image("theirs", "wordpress:6", 500, 0),
            { "Id": "nameless", "RepoTags": null, "Size": 5, "SharedSize": 0 },
        ]);
        let containers = json!([
            { "ImageID": "now", "SizeRw": 3,
              "Labels": { "plainship.instance": "abc", "plainship.app": "1" } },
            { "ImageID": "buildkit", "SizeRw": 2,
              "Labels": { "plainship.instance": "abc", "plainship.builder": "1" } },
            { "ImageID": "theirs", "SizeRw": 4, "Labels": {} },
            { "ImageID": "theirs", "Labels": { "plainship.instance": "other" } },
        ]);
        let volume = |name: &str, size: i64| json!({ "Name": name, "UsageData": { "Size": size } });
        let volumes = json!([
            volume("plainship-data-abc-shop-12345678", 1000),
            volume("plainship-data-other-shop-12345678", 40),
            volume("plainship-builder-abc", 700),
            volume("plainship-certificates-abc", 1),
            volume("their-data", -1),
        ]);
        let cache = json!([{ "Size": 9, "Shared": false }, { "Size": 8, "Shared": true }]);
        let total = 30 + 20 + 25 + 300 + 50 + 500 + 5 + 70;
        [
            json!({ "LayersSize": total, "Images": images, "Containers": containers,
                    "Volumes": volumes, "BuildCache": cache }),
            json!({ "ImageUsage": { "TotalSize": total, "Items": images },
                    "ContainerUsage": { "Items": containers },
                    "VolumeUsage": { "Items": volumes }, "BuildCacheUsage": { "Items": cache } }),
        ]
    }

    #[test]
    fn everything_belongs_to_someone_and_only_our_own_can_go() {
        for answer in answers() {
            let answer = serde_json::from_value(answer).unwrap();
            let own = set(&["now", "before", "old"]);
            let (parts, spare) = divide(answer, "abc", &set(&["now"]), &own, &set(&["old"]));
            let expected = Parts {
                apps: 30 + 50 + 70 + 3,
                old_versions: 20 + 25,
                builds: 300 + 700 + 2,
                data: 1000,
                panel: 1,
                other_docker: 500 + 5 + 40 + 4 + 9,
                everything_else: 0,
            };
            assert_eq!(parts, expected);
            let expected = Spare {
                old_versions: 25,
                versions: 1,
                builds: 700,
            };
            assert_eq!(spare, expected);
        }
    }

    #[test]
    fn a_docker_with_nothing_is_fine() {
        let answer = serde_json::from_value(json!({ "BuildCacheUsage": {} })).unwrap();
        let none = HashSet::new();
        let (parts, spare) = divide(answer, "abc", &none, &none, &none);
        assert_eq!((parts, spare), (Parts::default(), Spare::default()));
    }
}
