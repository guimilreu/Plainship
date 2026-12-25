//! What the server and each app use, now and over time.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;
use tokio::{
    process::Command,
    time::{Instant, MissedTickBehavior, interval},
};

use crate::{
    apps::Apps,
    db::now,
    docker::{Counters, Engine},
    error::{Error, Result},
};

/// The target of the samples about the whole server.
pub const SERVER: i64 = 0;
const SAMPLE: Duration = Duration::from_secs(10);
/// How detailed the samples are, in seconds, and for how long.
const LEVELS: [(i64, i64); 3] = [(10, 86_400), (60, 14 * 86_400), (600, 90 * 86_400)];
const DAY: i64 = 86_400;
/// How long something has to be high before it is a problem.
const MEMORY_PATIENCE: i64 = 2 * 60;
const CPU_PATIENCE: i64 = 5 * 60;
/// Drops this much below the threshold before it is over, so that a value
/// around the threshold does not alternate.
const MARGIN: f64 = 0.05;

/// When usage is high enough to say so, in percent.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct Thresholds {
    pub cpu: u8,
    pub memory: u8,
    pub disk: u8,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            cpu: 90,
            memory: 90,
            disk: 85,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, sqlx::FromRow)]
pub struct Usage {
    /// Thousandths of a CPU core.
    pub cpu: i64,
    pub cpu_limit: i64,
    /// Bytes.
    pub memory: i64,
    pub memory_limit: i64,
    pub disk: i64,
    pub disk_limit: i64,
    /// Bytes per second.
    pub received: i64,
    pub sent: i64,
    pub read: i64,
    pub written: i64,
}

/// A part of a chart, or `None` where nothing was recorded.
pub type Point = Option<Usage>;

#[derive(Clone)]
pub struct Metrics(Arc<Inner>);

struct Inner {
    db: SqlitePool,
    data: PathBuf,
    latest: Mutex<HashMap<i64, Usage>>,
    pressure: Mutex<HashMap<(i64, Kind), Pressure>>,
    thresholds: Mutex<Thresholds>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Cpu,
    Memory,
    Disk,
}

#[derive(Debug, Clone, Copy)]
struct Pressure {
    since: i64,
    share: f64,
}

/// The counters of one sample, to compare the next one with.
#[derive(Clone, Copy)]
struct Before {
    at: Instant,
    counters: Counters,
}

impl Metrics {
    pub fn new(db: SqlitePool, data: &Path) -> Self {
        Self(Arc::new(Inner {
            db,
            data: data.to_owned(),
            latest: Mutex::default(),
            pressure: Mutex::default(),
            thresholds: Mutex::default(),
        }))
    }

    pub fn latest(&self, target: i64) -> Option<Usage> {
        self.0.latest.lock().unwrap().get(&target).copied()
    }

    pub fn set_thresholds(&self, thresholds: Thresholds) {
        *self.0.thresholds.lock().unwrap() = thresholds;
    }

    /// Whether the disk is almost full, in words. It is apart from the rest,
    /// because a busy CPU must not hide it.
    pub fn disk_problem(&self) -> Option<String> {
        let share = self
            .0
            .pressure
            .lock()
            .unwrap()
            .get(&(SERVER, Kind::Disk))
            .map(|pressure| (pressure.share * 100.0).round())?;
        let usage = self.latest(SERVER)?;
        let free = bytes(usage.disk_limit - usage.disk);
        Some(format!(
            "The disk is {share}% full, with {free} free. Apps and databases stop working when it \
             fills up. Open Settings and look at Disk, which says what uses it and can remove what \
             nobody needs. If that is not enough, get a larger disk."
        ))
    }

    /// What else is running out, in words, if anything has been for a while.
    pub fn problem(&self, target: i64) -> Option<String> {
        let pressure = self.0.pressure.lock().unwrap();
        let usage = self.latest(target)?;
        let long = |kind, patience| {
            pressure
                .get(&(target, kind))
                .filter(|pressure| now() - pressure.since >= patience)
                .map(|pressure| (pressure.share * 100.0).round())
        };
        let what = if target == SERVER { "The server" } else { "It" };
        if let Some(share) = long(Kind::Memory, MEMORY_PATIENCE) {
            let limit = bytes(usage.memory_limit);
            return Some(format!("{what} uses {share}% of its {limit} of memory."));
        }
        let share = long(Kind::Cpu, CPU_PATIENCE)?;
        Some(format!(
            "{what} has used {share}% of its CPU for more than {} minutes.",
            CPU_PATIENCE / 60
        ))
    }

    /// Samples everything until the panel stops.
    pub async fn watch(self, engine: Engine, apps: Apps) {
        let mut before = HashMap::new();
        let mut timer = interval(SAMPLE);
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        // What the previous run of the panel did not summarize. The oldest
        // hour is left alone, because part of it is already gone.
        let mut rolled_up = now() - DAY + 3600;
        let mut disk = (0, 0);
        let mut samples = 0_u64;
        loop {
            timer.tick().await;
            // It changes slowly, and asking starts a program.
            if samples.is_multiple_of(6) {
                disk = disk_usage(&self.0.data).await.unwrap_or(disk);
            }
            samples += 1;
            let now = now();
            let stored = async {
                if now - rolled_up >= 60 {
                    self.roll_up(rolled_up, now).await?;
                    rolled_up = now;
                }
                let limits = apps.list().await?;
                let limits = limits.iter().map(|app| (app.id, app.cpu_millis)).collect();
                self.sample(&engine, &limits, &mut before, disk, now).await
            };
            // When Docker does not answer, the panel already says so.
            match stored.await {
                Ok(()) | Err(Error::Docker(_)) => {}
                Err(err) => eprintln!("error: could not record metrics: {err}"),
            }
            apps.changed.notify_one();
        }
    }

    async fn sample(
        &self,
        engine: &Engine,
        cpu_limits: &HashMap<i64, Option<i64>>,
        before: &mut HashMap<String, Before>,
        disk: (i64, i64),
        now: i64,
    ) -> Result<()> {
        let mut found: HashMap<i64, Usage> = HashMap::new();
        let mut current = HashMap::new();
        if let Some((counters, cores, memory_limit)) = server_counters() {
            let sample = Before {
                at: Instant::now(),
                counters,
            };
            let mut usage = since(before.get("server"), &sample);
            usage.cpu_limit = cores * 1000;
            usage.memory_limit = memory_limit;
            (usage.disk, usage.disk_limit) = disk;
            current.insert("server".to_owned(), sample);
            found.insert(SERVER, usage);
        }

        // What the server uses matters even more when Docker does not answer.
        let (listed, answer) = match engine.list_apps().await {
            Ok(listed) => (listed, Ok(())),
            Err(err) => (Vec::new(), Err(err)),
        };
        let read = stream::iter(listed.into_iter().filter(|container| container.running))
            .map(|container| async move { (engine.usage(&container.id).await, container) })
            .buffer_unordered(8)
            .collect::<Vec<_>>()
            .await;
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get() as i64);
        for (counters, container) in read {
            // It may have ended since the list was made.
            let Ok(Some((counters, memory_limit))) = counters else {
                continue;
            };
            let sample = Before {
                at: Instant::now(),
                counters,
            };
            let usage = since(before.get(&container.id), &sample);
            current.insert(container.id, sample);
            // During a deploy there are two versions, and both use memory.
            let total = found.entry(container.app_id).or_default();
            total.cpu += usage.cpu;
            total.memory += usage.memory;
            total.received += usage.received;
            total.sent += usage.sent;
            total.read += usage.read;
            total.written += usage.written;
            // Each one can use all of it, and only one stays.
            total.memory_limit = total.memory_limit.max(memory_limit);
            total.cpu_limit = cpu_limits
                .get(&container.app_id)
                .copied()
                .flatten()
                .unwrap_or(cores * 1000);
        }
        *before = current;

        let mut tx = self.0.db.begin().await?;
        for (target, usage) in &found {
            sqlx::query(
                "INSERT OR REPLACE INTO samples (target, resolution, at, cpu, cpu_peak, cpu_limit,
                 memory, memory_peak, memory_limit, disk, disk_limit, received, sent, read, written)
                 VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            )
            .bind(target)
            .bind(LEVELS[0].0)
            .bind(now / LEVELS[0].0 * LEVELS[0].0)
            .bind(usage.cpu)
            .bind(usage.cpu_limit)
            .bind(usage.memory)
            .bind(usage.memory_limit)
            .bind(usage.disk)
            .bind(usage.disk_limit)
            .bind(usage.received)
            .bind(usage.sent)
            .bind(usage.read)
            .bind(usage.written)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        self.measure_pressure(&found, now);
        *self.0.latest.lock().unwrap() = found;
        answer
    }

    fn measure_pressure(&self, found: &HashMap<i64, Usage>, now: i64) {
        let thresholds = self.0.thresholds.lock().unwrap().clone();
        let mut pressure = self.0.pressure.lock().unwrap();
        pressure.retain(|(target, _), _| found.contains_key(target));
        for (&target, usage) in found {
            for (kind, value, limit, threshold) in [
                (Kind::Cpu, usage.cpu, usage.cpu_limit, thresholds.cpu),
                (
                    Kind::Memory,
                    usage.memory,
                    usage.memory_limit,
                    thresholds.memory,
                ),
                (Kind::Disk, usage.disk, usage.disk_limit, thresholds.disk),
            ] {
                let share = share(value, limit);
                let threshold = f64::from(threshold) / 100.0;
                let key = (target, kind);
                let high = match pressure.get(&key) {
                    Some(_) => share >= threshold - MARGIN,
                    None => share >= threshold,
                };
                if high {
                    let entry = pressure
                        .entry(key)
                        .or_insert(Pressure { since: now, share });
                    entry.share = share;
                } else {
                    pressure.remove(&key);
                }
            }
        }
    }

    /// Summarizes the samples between two moments, and forgets old ones.
    async fn roll_up(&self, from: i64, to: i64) -> Result<()> {
        // Jumps from one target to the next, instead of reading every row.
        let targets: Vec<i64> = sqlx::query_scalar(
            "WITH RECURSIVE found (target) AS (
               SELECT min(target) FROM samples UNION ALL
               SELECT (SELECT min(target) FROM samples WHERE target > found.target)
               FROM found WHERE found.target IS NOT NULL)
             SELECT target FROM found WHERE target IS NOT NULL",
        )
        .fetch_all(&self.0.db)
        .await?;
        for target in targets {
            for [(fine, _), (coarse, _)] in LEVELS.array_windows() {
                // Whole periods only. The current one comes with the next call.
                sqlx::query(
                    "INSERT OR REPLACE INTO samples
                     SELECT target, ?1, at / ?1 * ?1,
                     CAST(avg(cpu) AS INTEGER), max(cpu_peak), max(cpu_limit),
                     CAST(avg(memory) AS INTEGER), max(memory_peak), max(memory_limit),
                     max(disk), max(disk_limit),
                     CAST(avg(received) AS INTEGER), CAST(avg(sent) AS INTEGER),
                     CAST(avg(read) AS INTEGER), CAST(avg(written) AS INTEGER)
                     FROM samples WHERE target = ?5 AND resolution = ?2 AND at >= ?3 AND at < ?4
                     GROUP BY target, at / ?1",
                )
                .bind(coarse)
                .bind(fine)
                .bind((from - coarse) / coarse * coarse)
                .bind(to / coarse * coarse)
                .bind(target)
                .execute(&self.0.db)
                .await?;
            }
            for (resolution, kept) in LEVELS {
                sqlx::query("DELETE FROM samples WHERE target = ? AND resolution = ? AND at < ?")
                    .bind(target)
                    .bind(resolution)
                    .bind(to - kept)
                    .execute(&self.0.db)
                    .await?;
            }
        }
        Ok(())
    }

    /// The usage between two moments, in `points` parts. Each has the highest
    /// CPU and memory of its part.
    pub async fn series(&self, target: i64, from: i64, to: i64, points: i64) -> Result<Vec<Point>> {
        #[derive(sqlx::FromRow)]
        struct Row {
            part: i64,
            #[sqlx(flatten)]
            usage: Usage,
        }
        let resolution = resolution(from, (to - from) / points, now());
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT (at - ?3) * ?5 / (?4 - ?3) AS part, max(cpu_peak) AS cpu,
             max(cpu_limit) AS cpu_limit, max(memory_peak) AS memory,
             max(memory_limit) AS memory_limit, max(disk) AS disk, max(disk_limit) AS disk_limit,
             CAST(avg(received) AS INTEGER) AS received, CAST(avg(sent) AS INTEGER) AS sent,
             CAST(avg(read) AS INTEGER) AS read, CAST(avg(written) AS INTEGER) AS written
             FROM samples WHERE target = ?1 AND resolution = ?2 AND at >= ?3 AND at < ?4
             GROUP BY part",
        )
        .bind(target)
        .bind(resolution)
        .bind(from)
        .bind(to)
        .bind(points)
        .fetch_all(&self.0.db)
        .await?;
        let mut series = vec![None; points as usize];
        for row in rows {
            if let Some(point) = series.get_mut(row.part as usize) {
                *point = Some(row.usage);
            }
        }
        Ok(series)
    }

    /// What a target was using at a moment in the past.
    pub async fn at(&self, target: i64, at: i64) -> Result<Point> {
        let resolution = resolution(at, 0, now());
        Ok(sqlx::query_as(
            "SELECT * FROM samples WHERE target = ? AND resolution = ? AND at <= ? AND at > ?
             ORDER BY at DESC LIMIT 1",
        )
        .bind(target)
        .bind(resolution)
        .bind(at)
        // Longer ago than this, nothing was recorded at that moment.
        .bind(at - 3 * resolution.max(20))
        .fetch_optional(&self.0.db)
        .await?)
    }

    pub async fn forget(&self, app_id: i64) -> Result<()> {
        sqlx::query("DELETE FROM samples WHERE target = ?")
            .bind(app_id)
            .execute(&self.0.db)
            .await?;
        Ok(())
    }
}

/// The least detailed samples that are still enough, and that still exist.
fn resolution(from: i64, part: i64, now: i64) -> i64 {
    let exists = |(_, kept): &&(i64, i64)| from >= now - kept;
    let existing: Vec<_> = LEVELS.iter().filter(exists).map(|level| level.0).collect();
    let enough = existing.iter().rev().find(|&&level| level * 10 <= part);
    let finest = existing.first().copied().unwrap_or(LEVELS[2].0);
    enough.copied().unwrap_or(finest)
}

fn share(value: i64, limit: i64) -> f64 {
    if limit > 0 {
        value as f64 / limit as f64
    } else {
        0.0
    }
}

/// Turns counters that only grow into usage per second.
fn since(before: Option<&Before>, now: &Before) -> Usage {
    let mut usage = Usage {
        memory: now.counters.memory,
        ..Usage::default()
    };
    let Some(before) = before else {
        return usage;
    };
    let seconds = now.at.duration_since(before.at).as_secs_f64().max(0.001);
    // A counter starts again when the container does.
    let rate = |old: i64, new: i64| ((new - old).max(0) as f64 / seconds) as i64;
    let (old, new) = (&before.counters, &now.counters);
    usage.cpu = rate(old.cpu_ns, new.cpu_ns) / 1_000_000;
    usage.received = rate(old.received, new.received);
    usage.sent = rate(old.sent, new.sent);
    usage.read = rate(old.read, new.read);
    usage.written = rate(old.written, new.written);
    usage
}

/// The counters of the server, how many cores it has, and its memory. Nothing
/// on systems that are not Linux.
fn server_counters() -> Option<(Counters, i64, i64)> {
    let read = |name| std::fs::read_to_string(format!("/proc/{name}")).ok();
    let (cpu_ns, cores) = parse_cpu(&read("stat")?)?;
    let (memory, memory_limit) = parse_memory(&read("meminfo")?)?;
    let (received, sent) = parse_network(&read("net/dev")?);
    let counters = Counters {
        cpu_ns,
        memory,
        received,
        sent,
        read: 0,
        written: 0,
    };
    Some((counters, cores, memory_limit))
}

fn parse_cpu(stat: &str) -> Option<(i64, i64)> {
    // user nice system idle iowait irq softirq steal, in hundredths of a second
    let line = stat.lines().next()?.strip_prefix("cpu ")?;
    let ticks: Vec<i64> = line
        .split_whitespace()
        .map_while(|value| value.parse().ok())
        .collect();
    let busy: i64 = [0, 1, 2, 5, 6, 7]
        .iter()
        .filter_map(|&i| ticks.get(i))
        .sum();
    let is_core = |line: &&str| {
        line.strip_prefix("cpu")
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
    };
    let cores = stat.lines().filter(is_core).count();
    Some((busy * 10_000_000, cores as i64))
}

/// What is in use, without what Linux gives back when an app needs it.
fn parse_memory(meminfo: &str) -> Option<(i64, i64)> {
    let value = |name: &str| -> Option<i64> {
        let line = meminfo.lines().find_map(|line| line.strip_prefix(name))?;
        let kilobytes: i64 = line.split_whitespace().next()?.parse().ok()?;
        Some(kilobytes * 1024)
    };
    let total = value("MemTotal:")?;
    Some((total - value("MemAvailable:")?, total))
}

/// Only what goes in and out of the server, and not between its containers.
fn parse_network(dev: &str) -> (i64, i64) {
    let mut total = (0, 0);
    for line in dev.lines() {
        let Some((name, values)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim();
        if ["lo", "veth", "docker", "br-", "tun", "tap"]
            .iter()
            .any(|internal| name.starts_with(internal))
        {
            continue;
        }
        let values: Vec<i64> = values
            .split_whitespace()
            .map(|value| value.parse().unwrap_or(0))
            .collect();
        total.0 += values.first().unwrap_or(&0);
        total.1 += values.get(8).unwrap_or(&0);
    }
    total
}

pub async fn disk_usage(path: &Path) -> Option<(i64, i64)> {
    let output = Command::new("df")
        .arg("-Pk")
        .arg(path)
        .output()
        .await
        .ok()?;
    parse_disk(&String::from_utf8(output.stdout).ok()?)
}

pub fn parse_disk(df: &str) -> Option<(i64, i64)> {
    // Counted from the end, because the name of the disk can have spaces.
    let values: Vec<&str> = df.lines().nth(1)?.split_whitespace().rev().collect();
    let kilobytes = |i: usize| values.get(i)?.parse::<i64>().ok();
    let (used, free) = (kilobytes(3)?, kilobytes(2)?);
    // Linux reserves a part that apps cannot use, so it is not in the total.
    Some((used * 1024, (used + free) * 1024))
}

pub fn bytes(value: i64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let mb = value.max(0) as f64 / MB;
    if mb >= 1024.0 {
        format!("{:.1} GB", mb / 1024.0)
    } else {
        format!("{mb:.0} MB")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_store;

    #[test]
    fn linux_files_are_understood() {
        let stat = "cpu  100 0 50 800 20 0 10 5 0 0\ncpu0 50 0 25 400 10 0 5 2 0 0\ncpu1 50 0 25\n";
        assert_eq!(parse_cpu(stat), Some((1_650_000_000, 2)));
        let meminfo = "MemTotal:  2000 kB\nMemFree: 100 kB\nMemAvailable:  1500 kB\n";
        assert_eq!(parse_memory(meminfo), Some((512_000, 2_048_000)));
        let dev = "Inter-| Receive | Transmit\n face |bytes packets\n\
                   lo: 9 0 0 0 0 0 0 0 9 0\n  eth0:1000 1 0 0 0 0 0 0 200 1\nveth1: 5 0 0 0 0 0 0 0 5\n";
        assert_eq!(parse_network(dev), (1000, 200));
        let df = "Filesystem 1024-blocks Used Available Capacity Mounted on\n\
                  /dev/my disk 1000 300 600 34% /\n";
        assert_eq!(parse_disk(df), Some((307_200, 921_600)));
    }

    #[test]
    fn old_and_long_periods_use_fewer_samples() {
        let now = 1_000 * DAY;
        assert_eq!(resolution(now - 3600, 80, now), 10);
        assert_eq!(resolution(now - DAY, 2000, now), 60);
        assert_eq!(resolution(now - 7 * DAY, 14_000, now), 600);
        assert_eq!(resolution(now - 5 * DAY, 80, now), 60);
        assert_eq!(resolution(now - 30 * DAY, 80, now), 600);
        assert_eq!(resolution(now - 300 * DAY, 80, now), 600);
    }

    async fn insert(metrics: &Metrics, at: i64, memory: i64) {
        sqlx::query(
            "INSERT INTO samples VALUES (1, 10, ?1, 100, 100, 1000, ?2, ?2, 1000, 0, 0, 0, 0, 0, 0)",
        )
        .bind(at)
        .bind(memory)
        .execute(&metrics.0.db)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn summaries_keep_the_peak_and_charts_keep_the_gaps() {
        let metrics = Metrics::new(test_store("metrics").await, Path::new("/"));
        let start = now() / 600 * 600 - 7200;
        for (after, memory) in [(0, 100), (10, 900), (20, 200), (70, 300)] {
            insert(&metrics, start + after, memory).await;
        }
        metrics.roll_up(start, start + 1200).await.unwrap();
        let rows: Vec<(i64, i64, i64, i64)> = sqlx::query_as(
            "SELECT resolution, at, memory, memory_peak FROM samples
             WHERE resolution > 10 ORDER BY resolution, at",
        )
        .fetch_all(&metrics.0.db)
        .await
        .unwrap();
        let expected = [
            (60, start, 400, 900),
            (60, start + 60, 300, 300),
            (600, start, 350, 900),
        ];
        assert_eq!(rows, expected);

        let series = metrics.series(1, start, start + 120, 4).await.unwrap();
        let memory: Vec<_> = series.iter().map(|p| p.map(|p| p.memory)).collect();
        assert_eq!(memory, [Some(900), None, Some(300), None]);
        assert_eq!(
            metrics.at(1, start + 15).await.unwrap().unwrap().memory,
            900
        );
        assert_eq!(metrics.at(1, start - 5).await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_full_disk_is_a_problem_of_its_own() {
        let metrics = Metrics::new(test_store("metrics").await, Path::new("/"));
        let measure = |disk: i64| {
            let usage = Usage {
                memory: 95,
                memory_limit: 100,
                disk: disk << 30,
                disk_limit: 100 << 30,
                ..Usage::default()
            };
            let found = HashMap::from([(SERVER, usage)]);
            metrics.measure_pressure(&found, now() - MEMORY_PATIENCE);
            *metrics.0.latest.lock().unwrap() = found;
        };
        measure(84);
        assert_eq!(metrics.disk_problem(), None);
        measure(86);
        let problem = metrics.disk_problem().unwrap();
        assert!(problem.starts_with("The disk is 86% full, with 14.0 GB free."));
        assert!(metrics.problem(SERVER).unwrap().contains("memory"));
        measure(70);
        assert_eq!(metrics.disk_problem(), None);
    }

    #[tokio::test]
    async fn high_usage_is_a_problem_only_when_it_lasts() {
        let metrics = Metrics::new(test_store("metrics").await, Path::new("/"));
        let measure = |memory: i64, at: i64| {
            let usage = Usage {
                memory,
                memory_limit: 100 * 1024 * 1024,
                ..Usage::default()
            };
            let found = HashMap::from([(1, usage)]);
            metrics.measure_pressure(&found, at);
            *metrics.0.latest.lock().unwrap() = found;
        };
        let (high, near, low) = (95 << 20, 87 << 20, 50 << 20);
        measure(high, now() - 30);
        assert_eq!(metrics.problem(1), None);
        measure(low, now() - 20);
        measure(near, now() - 10);
        assert!(metrics.0.pressure.lock().unwrap().is_empty());
        measure(high, now() - MEMORY_PATIENCE);
        measure(near, now());
        let problem = metrics.problem(1).unwrap();
        assert_eq!(problem, "It uses 87% of its 100 MB of memory.");
    }
}
