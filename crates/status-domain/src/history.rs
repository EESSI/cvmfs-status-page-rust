//! Compact history observations, serving policy and durable v1 data types.
use anyhow::{ensure, Context, Result};
use jiff::{
    civil::{date, Date},
    tz::Offset,
    Timestamp,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

use crate::models::{DiskUsagePoint, Status, StatusManager, ToEESSILabel};
use crate::observations::ServerType;
use crate::Health;

pub const HISTORY_SCHEMA_VERSION: u8 = 1;
pub const DAY: i64 = 86_400;

#[must_use]
pub fn utc_date(timestamp: Timestamp) -> Date {
    Offset::UTC.to_datetime(timestamp).date()
}

pub(crate) fn day_start_ts(day: Date) -> i64 {
    day.duration_since(date(1970, 1, 1)).as_secs()
}

// Keep only what the charts, incident calculation and lag statistics need.
// In particular, discard full repository manifests after each input line.
#[derive(Debug, Default, Clone)]
pub struct HistoryView {
    pub raw_count: usize,
    pub daily_count: usize,
    pub earliest_snapshot: Option<i64>,
    pub latest_snapshot: Option<i64>,
    pub servers: BTreeMap<String, ServerHistory>,
    pub repositories: BTreeMap<String, RepositoryHistory>,
    pub disk_points: Vec<DiskUsagePoint>,
    pub daily_disk: BTreeMap<Date, Vec<DiskUsagePoint>>,
}

#[derive(Debug, Default, Clone)]
pub struct ServerHistory {
    pub server_type: String,
    pub latest_raw: Option<i64>,
    pub raw: Vec<(i64, Status)>,
    pub daily: BTreeMap<Date, DayStats>,
}

#[derive(Debug, Default, Clone)]
pub struct RepositoryHistory {
    pub revisions: BTreeMap<i64, Reference>,
    // The v1 chart includes every distinct revision, even if it is
    // not the publication reference. Usually this set stays empty.
    pub additional_revisions: BTreeSet<(i64, u64)>,
    pub lags: Vec<i64>,
}

#[derive(Debug, Clone)]
pub struct Reference {
    pub source: String,
    pub origin: bool,
    pub revision: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Snapshot {
    pub v: u8,
    pub t: i64,
    pub run_duration_ms: u64,
    pub overall: Status,
    pub categories: BTreeMap<String, Status>,
    pub servers: BTreeMap<String, SnapshotServer>,
    // BTreeMap loses configured host order. Persist only choices that
    // differ from the lexicographic first published origin in older logs.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub origin_overrides: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ext: Option<SnapshotExt>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SnapshotServer {
    #[serde(rename = "type")]
    pub server_type: String,
    pub s: Status,
    /// Availability under the repository selection in effect during collection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub serving_at_collection: Option<Status>,
    pub repos: BTreeMap<String, SnapshotRepo>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub failed_repositories: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SnapshotRepo {
    pub r: u64,
    pub ts: Option<i64>,
    pub cb: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SnapshotExt {
    pub s1_disk_bytes: u64,
    // Earlier v1 records only stored the generation time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sampled_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DailyRollup {
    pub v: u8,
    #[serde(deserialize_with = "canonical_date")]
    pub date: Date,
    pub snapshots_count: usize,
    pub overall: DailyStatusRollup,
    pub servers: BTreeMap<String, DailyServerRollup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ext: Option<DailyExtRollup>,
}

// Jiff also accepts dates with an offset or time component. The on-disk
// rollup schema uses exactly the day printed in the filename.
fn canonical_date<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Date, D::Error> {
    let text = String::deserialize(input)?;
    let day = text.parse::<Date>().map_err(serde::de::Error::custom)?;
    if day.to_string() != text {
        return Err(serde::de::Error::custom("noncanonical rollup date"));
    }
    Ok(day)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DailyStatusRollup {
    pub worst: Status,
    pub ok_fraction: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DailyServerRollup {
    pub server_type: String,
    pub worst: Status,
    pub ok_fraction: f64,
    pub observed: usize,
    pub ok_count: usize,
    pub transitions: usize,
    pub last_repos: BTreeMap<String, SnapshotRepo>,
}

impl DailyServerRollup {
    fn stats(&self) -> DayStats {
        DayStats {
            worst: self.worst,
            ok_fraction: self.ok_fraction,
            observed: self.observed,
            ok_count: self.ok_count,
            transitions: self.transitions,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct DayStats {
    pub worst: Status,
    pub ok_fraction: f64,
    pub observed: usize,
    pub ok_count: usize,
    pub transitions: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DailyExtRollup {
    pub s1_disk_bytes_last: u64,
    pub s1_disk_bytes_max: u64,
    pub sampled_at: i64,
    /// Source time of the maximum. Older rollups only timestamped the last reading.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_sampled_at: Option<i64>,
}

impl Snapshot {
    /// Freeze availability separately from revision health before persisting a new sample.
    pub fn freeze_serving(&mut self, expected: &[String]) {
        for server in self.servers.values_mut() {
            server.serving_at_collection = Some(server.serving_status(expected));
        }
    }

    fn disk_point(&self) -> Option<DiskUsagePoint> {
        self.ext.as_ref().map(|ext| DiskUsagePoint {
            t: ext.sampled_at.unwrap_or(self.t),
            bytes: ext.s1_disk_bytes,
        })
    }

    /// Validate the record before assigning it to a rotation bucket.
    ///
    /// # Errors
    /// Rejects unknown versions and timestamps outside the supported calendar.
    pub fn date(&self) -> Result<Date> {
        ensure!(
            self.v == HISTORY_SCHEMA_VERSION,
            "unsupported snapshot schema {}",
            self.v
        );
        for (name, host) in &self.origin_overrides {
            ensure!(
                self.servers.get(host).is_some_and(|server| {
                    server.server_type == "stratum0" && server.repos.contains_key(name)
                }),
                "history references an unavailable origin"
            );
        }
        if let Some(point) = self.disk_point() {
            Timestamp::from_second(point.t).context("invalid disk sample time")?;
        }
        Ok(utc_date(Timestamp::from_second(self.t)?))
    }

    #[must_use]
    pub fn from_current_state(
        health: &Health,
        status_manager: &StatusManager,
        run_start: Timestamp,
        now: Timestamp,
        disk_point: Option<DiskUsagePoint>,
    ) -> Self {
        let mut first_origins = BTreeMap::new();
        let mut origin_overrides = BTreeMap::new();
        for server in status_manager
            .servers
            .iter()
            .filter(|server| server.server_type == ServerType::Stratum0)
        {
            let host = server.hostname.to_str();
            for repo in &server.repositories {
                let first = *first_origins.entry(&repo.name).or_insert(host);
                if host < first {
                    origin_overrides
                        .entry(repo.name.clone())
                        .or_insert_with(|| first.to_owned());
                }
            }
        }
        let servers = status_manager
            .servers
            .iter()
            .map(|server| {
                (
                    server.hostname.to_string(),
                    SnapshotServer {
                        server_type: server.server_type.to_label().to_string(),
                        s: server.status,
                        serving_at_collection: None,
                        failed_repositories: server
                            .failed_repositories
                            .iter()
                            .map(|r| r.name().to_owned())
                            .collect(),
                        repos: server
                            .repositories
                            .iter()
                            .map(|repo| {
                                (
                                    repo.name.clone(),
                                    SnapshotRepo {
                                        r: repo.revision,
                                        ts: repo.manifest.t,
                                        cb: repo.manifest.b,
                                    },
                                )
                            })
                            .collect(),
                    },
                )
            })
            .collect();

        Self {
            v: HISTORY_SCHEMA_VERSION,
            t: now.as_second(),
            run_duration_ms: u64::try_from(now.duration_since(run_start).as_millis())
                .unwrap_or_default(),
            overall: health.overall,
            categories: BTreeMap::from([
                ("stratum0".to_string(), health.stratum0),
                ("stratum1".to_string(), health.stratum1),
                ("syncservers".to_string(), health.syncservers),
            ]),
            servers,
            origin_overrides,
            ext: disk_point.map(|p| SnapshotExt {
                s1_disk_bytes: p.bytes,
                sampled_at: Some(p.t),
            }),
        }
    }
}

impl HistoryView {
    /// Sort once after the last input record, before computing metrics.
    pub fn finish(&mut self) {
        for series in self.servers.values_mut() {
            series.raw.sort_by_key(|(t, _)| *t);
        }
        for series in self.repositories.values_mut() {
            series.lags.sort_unstable();
        }
    }

    /// Rolled observations contribute to uptime, but cannot identify outage times.
    #[must_use]
    pub fn has_rolled_samples_90d(&self, now: Timestamp) -> bool {
        let cutoff = now.as_second() - 90 * DAY;
        self.servers.values().any(|series| {
            series
                .daily
                .last_key_value()
                .is_some_and(|(&day, _)| day_start_ts(day) >= cutoff)
        })
    }

    pub fn disk_points(&self) -> impl Iterator<Item = DiskUsagePoint> + '_ {
        // More recent runs can correct a sample with the same source time.
        self.daily_disk
            .values()
            .flatten()
            .chain(&self.disk_points)
            .copied()
    }

    fn record_time(&mut self, t: i64) {
        self.earliest_snapshot = Some(self.earliest_snapshot.map_or(t, |earliest| earliest.min(t)));
        self.latest_snapshot = Some(self.latest_snapshot.map_or(t, |latest| latest.max(t)));
    }

    /// Count the retained record and index only observations inside the working window.
    /// Call [`Self::finish`] after recording all raw and daily inputs.
    pub fn record_raw(&mut self, snap: &Snapshot, expected: &[String], now: i64, cutoff: i64) {
        self.raw_count += 1;
        self.record_time(snap.t);
        if !(cutoff..=now).contains(&snap.t) {
            return;
        }
        self.disk_points.extend(snap.disk_point());
        for (host, server) in &snap.servers {
            let series = self.servers.entry(host.clone()).or_default();
            if series.latest_raw.is_none_or(|t| t <= snap.t) {
                series.latest_raw = Some(snap.t);
                series.server_type.clone_from(&server.server_type);
            }
            series.raw.push((snap.t, server.serving_status(expected)));
        }
        if snap.t >= now - 30 * DAY {
            self.record_repositories(snap);
        }
    }

    /// Incorporate counts and timestamped disk samples from a validated UTC day.
    pub fn record_daily(&mut self, daily: DailyRollup, now: i64, cutoff: i64) {
        self.daily_count += 1;
        let t = day_start_ts(daily.date);
        self.record_time(t);
        if t + DAY <= cutoff || t > now {
            return;
        }
        if let Some(ext) = daily.ext {
            let mut points = Vec::with_capacity(2);
            if let Some(t) = ext.peak_sampled_at.filter(|&t| t != ext.sampled_at) {
                points.push(DiskUsagePoint {
                    t,
                    bytes: ext.s1_disk_bytes_max,
                });
            }
            points.push(DiskUsagePoint {
                t: ext.sampled_at,
                bytes: ext.s1_disk_bytes_last,
            });
            self.daily_disk.insert(daily.date, points);
        }
        for (host, server) in daily.servers {
            let stats = server.stats();
            let series = self.servers.entry(host).or_default();
            if series.raw.is_empty()
                && series
                    .daily
                    .last_key_value()
                    .is_none_or(|(date, _)| *date < daily.date)
            {
                series.server_type = server.server_type;
            }
            series.daily.insert(daily.date, stats);
        }
    }
}

impl SnapshotServer {
    fn serving_status(&self, expected: &[String]) -> Status {
        if let Some(status) = self.serving_at_collection {
            return status;
        }
        if self.s == Status::MAINTENANCE {
            Status::MAINTENANCE
        } else if self.repos.is_empty()
            || !self.failed_repositories.is_empty()
            || expected.iter().any(|repo| !self.repos.contains_key(repo))
        {
            Status::FAILED
        } else {
            Status::OK
        }
    }
}

impl DayStats {
    #[must_use]
    pub fn from_samples(samples: &[(i64, Status)]) -> Self {
        let observed = samples.len();
        let ok_count = samples
            .iter()
            .filter(|(_, status)| *status == Status::OK)
            .count();
        Self {
            worst: samples
                .iter()
                .map(|(_, status)| *status)
                .max()
                .unwrap_or(Status::OK),
            observed,
            ok_count,
            ok_fraction: fraction(ok_count, observed),
            transitions: samples.windows(2).filter(|w| w[0].1 != w[1].1).count(),
        }
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "uptime is a ratio and sample counts remain separate exact integers"
)]
pub(crate) fn fraction(ok: usize, observed: usize) -> f64 {
    if observed == 0 {
        0.0
    } else {
        ok as f64 / observed as f64
    }
}

// During rotation keep the last manifests and compact status samples per
// day. Sorting by timestamp also handles logs written after a clock change.
#[derive(Default)]
pub struct PendingDay {
    count: usize,
    ok: usize,
    worst: Option<Status>,
    servers: BTreeMap<String, PendingServer>,
    disk: BTreeMap<i64, u64>,
    legacy_peak: u64,
}

struct PendingServer {
    latest: (i64, SnapshotServer),
    samples: Vec<(i64, Status)>,
}

impl PendingDay {
    pub fn push(&mut self, snap: Snapshot, expected: &[String]) {
        self.count += 1;
        self.ok += usize::from(snap.overall == Status::OK);
        self.worst = self.worst.max(Some(snap.overall));
        if let Some(point) = snap.disk_point() {
            // A later scrape can correct an earlier value at the same source time.
            self.legacy_peak = self.legacy_peak.max(point.bytes);
            self.disk.insert(point.t, point.bytes);
        }
        for (host, server) in snap.servers {
            let sample = (snap.t, server.serving_status(expected));
            if let Some(entry) = self.servers.get_mut(&host) {
                entry.samples.push(sample);
                if snap.t >= entry.latest.0 {
                    entry.latest = (snap.t, server);
                }
            } else {
                self.servers.insert(
                    host,
                    PendingServer {
                        latest: (snap.t, server),
                        samples: vec![sample],
                    },
                );
            }
        }
    }

    /// Compare interrupted rotations using the original peak policy for legacy files.
    pub fn matches_stored(self, stored: &DailyRollup) -> Result<bool> {
        let legacy_peak = self.legacy_peak;
        let mut computed = self.finish(stored.date);
        if let (Some(old), Some(new)) = (&stored.ext, &mut computed.ext) {
            if old.peak_sampled_at.is_none() {
                // Previous versions counted superseded readings at the same source time.
                new.s1_disk_bytes_max = legacy_peak;
            }
        }
        stored.matches(&computed)
    }

    #[must_use]
    pub fn finish(self, date: Date) -> DailyRollup {
        let servers = self
            .servers
            .into_iter()
            .map(|(name, mut server)| {
                server.samples.sort_by_key(|(t, _)| *t);
                let stats = DayStats::from_samples(&server.samples);
                (
                    name,
                    DailyServerRollup {
                        server_type: server.latest.1.server_type,
                        worst: stats.worst,
                        ok_fraction: stats.ok_fraction,
                        observed: stats.observed,
                        ok_count: stats.ok_count,
                        transitions: stats.transitions,
                        last_repos: server.latest.1.repos,
                    },
                )
            })
            .collect();
        DailyRollup {
            v: HISTORY_SCHEMA_VERSION,
            date,
            snapshots_count: self.count,
            overall: DailyStatusRollup {
                worst: self.worst.unwrap_or(Status::OK),
                ok_fraction: fraction(self.ok, self.count),
            },
            servers,
            ext: self.disk.last_key_value().map(|(&sampled_at, &last)| {
                let (&peak, &max) = self
                    .disk
                    .iter()
                    .max_by_key(|(_, bytes)| *bytes)
                    .expect("a nonempty disk series has a maximum");
                DailyExtRollup {
                    sampled_at,
                    s1_disk_bytes_last: last,
                    s1_disk_bytes_max: max,
                    peak_sampled_at: Some(peak),
                }
            }),
        }
    }
}

impl DailyRollup {
    /// Check both the filename and each set of counters before accepting a rollup.
    ///
    /// # Errors
    /// Returns an error for incompatible schemas, dates or inconsistent counts.
    pub fn validate(&self, day: Date) -> Result<()> {
        ensure!(
            self.v == HISTORY_SCHEMA_VERSION,
            "unsupported daily schema {}",
            self.v
        );
        ensure!(self.date == day, "rollup date does not match filename");
        ensure!(
            (1..=u32::MAX as usize).contains(&self.snapshots_count)
                && (0.0..=1.0).contains(&self.overall.ok_fraction)
                && (self.overall.worst == Status::OK) == (self.overall.ok_fraction >= 1.0),
            "invalid daily sample count or fraction"
        );
        for server in self.servers.values() {
            let stats = server.stats();
            ensure!(
                stats.observed <= self.snapshots_count
                    && stats.ok_count <= stats.observed
                    && stats.transitions < stats.observed
                    && (stats.worst == Status::OK) == (stats.ok_count == stats.observed)
                    && (0.0..=1.0).contains(&stats.ok_fraction)
                    && (stats.ok_fraction - fraction(stats.ok_count, stats.observed)).abs()
                        <= f64::EPSILON,
                "inconsistent daily serving counts"
            );
        }
        if let Some(ext) = &self.ext {
            Timestamp::from_second(ext.sampled_at)?;
            if let Some(peak) = ext.peak_sampled_at {
                Timestamp::from_second(peak)?;
                ensure!(
                    peak <= ext.sampled_at
                        && (peak != ext.sampled_at
                            || ext.s1_disk_bytes_max == ext.s1_disk_bytes_last),
                    "inconsistent daily disk peak time"
                );
            }
            ensure!(
                ext.s1_disk_bytes_last <= ext.s1_disk_bytes_max,
                "inconsistent daily disk usage"
            );
        }
        Ok(())
    }

    /// The JSON parser may read a fraction one ULP away from its computed
    /// value. Compare the same JSON round trip when replaying an interrupted run.
    ///
    /// # Errors
    /// Returns an error if the computed rollup cannot round-trip through JSON.
    pub fn matches(&self, computed: &Self) -> Result<bool> {
        let mut replay: Self = serde_json::from_slice(&serde_json::to_vec(computed)?)?;
        // Pre-upgrade interrupted rotations have no timestamp for the maximum.
        if let (Some(stored), Some(new)) = (&self.ext, &mut replay.ext) {
            if stored.peak_sampled_at.is_none() {
                new.peak_sampled_at = None;
            }
        }
        Ok(*self == replay)
    }
}

/// Summarize an in-memory batch with the same policy as streaming rotation.
#[must_use]
pub fn roll_up(day: Date, snapshots: &[Snapshot], expected_repositories: &[String]) -> DailyRollup {
    let mut pending = PendingDay::default();
    for sample in snapshots {
        pending.push(sample.clone(), expected_repositories);
    }
    pending.finish(day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_origin_overrides_retain_configured_order_only_where_needed() -> Result<()> {
        use crate::observations::{
            Manifest, PopulatedRepositoryOrReplica, ScrapedServer, ServerBackendType,
            ServerIdentity,
        };
        let repo = |name: &str, revision, t| {
            PopulatedRepositoryOrReplica::new(
                name.into(),
                Manifest::new(revision, Some(t), 1, 60).unwrap(),
            )
            .unwrap()
        };
        let server = |host: &str, role, repos| {
            ScrapedServer::populated(
                ServerIdentity::new(host.parse().unwrap(), role, ServerBackendType::CVMFS),
                ServerBackendType::CVMFS,
                repos,
                vec![],
                serde_json::json!({}),
                false,
            )
            .unwrap()
        };
        let mut servers = [
            server(
                "z.test",
                ServerType::Stratum0,
                vec![repo("common", 42, 1000)],
            ),
            server(
                "a.test",
                ServerType::Stratum0,
                vec![repo("common", 11, 500), repo("other", 25, 850)],
            ),
            server(
                "replica.test",
                ServerType::Stratum1,
                vec![repo("common", 40, 980)],
            ),
        ];
        let now = Timestamp::from_second(1_700_000_000)?;
        let health = Health {
            overall: Status::OK,
            stratum0: Status::OK,
            stratum1: Status::OK,
            syncservers: Status::OK,
        };
        let make = |observations: &[ScrapedServer]| {
            Snapshot::from_current_state(
                &health,
                &StatusManager::new(observations, None),
                now,
                now,
                None,
            )
        };
        let encoded = serde_json::to_value(make(&servers))?;
        assert_eq!(
            encoded["origin_overrides"],
            serde_json::json!({"common":"z.test"})
        );
        let snap: Snapshot = serde_json::from_value(encoded)?;
        let mut view = HistoryView::default();
        view.record_raw(&snap, &[], now.as_second(), 0);
        assert_eq!(view.repositories["common"].lags, [20]);
        assert_eq!(view.repositories["common"].revisions[&snap.t].revision, 42);
        assert_eq!(view.repositories["other"].revisions[&snap.t].revision, 25);
        servers.swap(0, 1);
        assert!(serde_json::to_value(make(&servers))?
            .get("origin_overrides")
            .is_none());
        Ok(())
    }

    #[test]
    fn partial_discovery_is_an_outage_in_daily_rollups() {
        let snapshot: Snapshot = serde_json::from_value(serde_json::json!({
            "v":1, "t":1_781_740_800, "run_duration_ms":1, "overall":"FAILED",
            "categories":{}, "servers":{"s1.test":{
                "type":"stratum1", "s":"FAILED",
                "repos":{"good.test":{"r":u64::MAX,"ts":null,"cb":1}},
                "failed_repositories":["bad.test"]
            }}
        }))
        .unwrap();
        let rollup = roll_up(date(2026, 6, 18), &[snapshot], &[]);
        let server = &rollup.servers["s1.test"];
        assert_eq!(server.worst, Status::FAILED);
        assert_eq!(server.ok_count, 0);
        assert_eq!(server.last_repos["good.test"].r, u64::MAX);
        assert_eq!(server.last_repos["good.test"].ts, None);
    }
}
