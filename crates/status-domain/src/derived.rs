use jiff::{civil::Date, SignedDuration, Timestamp};
use serde::Serialize;
use std::collections::BTreeMap;

use crate::history::{
    day_start_ts, fraction, utc_date, DayStats, HistoryView, Reference, RepositoryHistory,
    ServerHistory, Snapshot, DAY,
};
use crate::models::{HistoryBar, Incident, RevisionPoint, ServerUptime, Status};

#[derive(Debug, Serialize, Clone, Default)]
pub struct DerivedMetrics {
    pub servers: BTreeMap<String, ServerDerived>,
    pub repositories: BTreeMap<String, RepoDerived>,
}

#[derive(Debug, Serialize, Clone, Default)]
pub struct ServerDerived {
    pub server_type: String,
    pub uptime: ServerUptime,
    pub bars: Vec<HistoryBar>,
    pub incidents_90d: Vec<Incident>,
}

#[derive(Debug, Serialize, Clone, Default)]
pub struct RepoDerived {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sync_lag_p50_30d: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sync_lag_p95_30d: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sync_lag_max_30d: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revisions_per_week_30d: Option<f64>,
    pub revision_series: Vec<RevisionPoint>,
}

/// Compute rolling reliability and repository statistics independently of the bar count.
/// The view must be in chronological order, as produced by [`HistoryView::finish`].
#[must_use]
pub fn derive(view: &HistoryView, now: Timestamp, bucket_window_days: u32) -> DerivedMetrics {
    let today = utc_date(now);
    let days: Vec<_> = (0..bucket_window_days)
        .rev()
        .map(|offset| {
            let date = today.saturating_sub(SignedDuration::from_secs(i64::from(offset) * DAY));
            (date, day_start_ts(date))
        })
        .collect();
    let cutoff = now.as_second() - 90 * DAY;
    let start = days.first().map_or(cutoff, |&(_, t)| t.min(cutoff));
    // Older observations may be present solely to supply a longer disk chart.
    let servers = view
        .servers
        .iter()
        .filter(|(_, series)| {
            series.raw.last().is_some_and(|(t, _)| *t >= start)
                || series
                    .daily
                    .last_key_value()
                    .is_some_and(|(&d, _)| day_start_ts(d) >= start)
        })
        .map(|(host, series)| {
            let (uptime, incidents_90d) = reliability(series, now.as_second());
            (
                host.clone(),
                ServerDerived {
                    server_type: series.server_type.clone(),
                    uptime,
                    incidents_90d,
                    bars: bars(series, &days),
                },
            )
        })
        .collect();
    let repositories = view
        .repositories
        .iter()
        .map(|(name, series)| (name.clone(), repository_metrics(series)))
        .collect();
    DerivedMetrics {
        servers,
        repositories,
    }
}

fn reliability(series: &ServerHistory, now: i64) -> (ServerUptime, Vec<Incident>) {
    let cutoff_30 = now - 30 * DAY;
    let cutoff_90 = now - 90 * DAY;
    let raw = &series.raw[series.raw.partition_point(|(t, _)| *t < cutoff_90)..];
    let mut uptime = ServerUptime {
        observed_samples_90d: raw.len(),
        ..ServerUptime::default()
    };
    let mut ok_30 = 0;
    let mut ok_90 = 0;
    let mut incidents = Vec::<Incident>::new();
    for &(t, status) in raw {
        if t >= cutoff_30 {
            uptime.observed_samples_30d += 1;
            ok_30 += usize::from(status == Status::OK);
        }
        let open = incidents
            .last_mut()
            .filter(|incident| incident.end.is_none());
        if status == Status::OK {
            ok_90 += 1;
            uptime.last_ok_at = Some(t);
            if let Some(incident) = open {
                incident.end = Some(t);
                incident.duration_seconds = t - incident.start;
            }
        } else {
            uptime.last_failure_at = Some(t);
            if let Some(incident) = open {
                incident.status = incident.status.max(status);
            } else {
                incidents.push(Incident {
                    start: t,
                    end: None,
                    duration_seconds: now - t,
                    status,
                });
            }
        }
    }

    // Daily rollups preserve counts for complete UTC days, but cannot
    // identify the exact start or end of an outage.
    for (&date, day) in &series.daily {
        let t = day_start_ts(date);
        if t >= cutoff_90 {
            uptime.observed_samples_90d += day.observed;
            ok_90 += day.ok_count;
        }
        if t >= cutoff_30 {
            uptime.observed_samples_30d += day.observed;
            ok_30 += day.ok_count;
        }
    }
    uptime.pct_30d = fraction(ok_30, uptime.observed_samples_30d);
    uptime.pct_90d = fraction(ok_90, uptime.observed_samples_90d);
    let mut recovered = 0;
    let mut total = 0;
    for incident in &incidents {
        uptime.longest_outage_seconds_90d = uptime
            .longest_outage_seconds_90d
            .max(incident.duration_seconds);
        if incident.end.is_some() {
            recovered += 1;
            total += incident.duration_seconds;
        }
    }
    uptime.mttr_seconds_90d = total.checked_div(recovered);
    (uptime, incidents)
}

fn bars(series: &ServerHistory, days: &[(Date, i64)]) -> Vec<HistoryBar> {
    days.iter()
        .map(|&(date, start)| {
            let first = series.raw.partition_point(|(t, _)| *t < start);
            let end = series.raw.partition_point(|(t, _)| *t < start + DAY);
            let stats =
                series.daily.get(&date).copied().or_else(|| {
                    (first < end).then(|| DayStats::from_samples(&series.raw[first..end]))
                });
            HistoryBar {
                d: date.to_string(),
                s: stats.map_or_else(|| "NODATA".to_owned(), |s| s.worst.to_string()),
                ok_fraction: stats.map(|s| s.ok_fraction),
                transitions: stats.map_or(0, |s| s.transitions),
            }
        })
        .collect()
}

impl HistoryView {
    pub(super) fn record_repositories(&mut self, snap: &Snapshot) {
        // New records preserve the configured origin. Legacy logs use the
        // first by hostname. Fall back to the highest replica if necessary.
        let mut references = BTreeMap::new();
        for (host, server) in &snap.servers {
            let origin = match server.server_type.as_str() {
                "stratum0" => true,
                "stratum1" => false,
                _ => continue,
            };
            for (name, repo) in &server.repos {
                let candidate = (host, repo, origin);
                let selected = references.entry(name.as_str()).or_insert(candidate);
                let chosen = origin && snap.origin_overrides.get(name) == Some(host);
                if chosen || (!selected.2 && (origin || repo.r > selected.1.r)) {
                    *selected = candidate;
                }
            }
        }
        for (&name, &(host, repo, origin)) in &references {
            let series = self.repositories.entry(name.to_owned()).or_default();
            let point = Reference {
                source: host.clone(),
                origin,
                revision: repo.r,
            };
            if let Some(previous) = series.revisions.insert(snap.t, point) {
                // Later samples in one second replace the reference for
                // rate calculation. The chart still shows both observations.
                if previous.revision != repo.r {
                    series
                        .additional_revisions
                        .insert((snap.t, previous.revision));
                }
            }
        }
        for server in snap.servers.values() {
            for (name, repo) in &server.repos {
                let reference = references.get(name.as_str());
                let lag = match reference {
                    Some((_, origin, true)) if server.server_type == "stratum1" => origin
                        .ts
                        .zip(repo.ts)
                        .map(|(t0, t1)| t0.saturating_sub(t1).max(0)),
                    _ => None,
                };
                let divergent = reference.is_none_or(|(_, selected, _)| selected.r != repo.r);
                if divergent || lag.is_some() {
                    let series = self.repositories.entry(name.clone()).or_default();
                    series.lags.extend(lag);
                    if divergent {
                        series.additional_revisions.insert((snap.t, repo.r));
                    }
                }
            }
        }
    }
}

fn repository_metrics(series: &RepositoryHistory) -> RepoDerived {
    let revisions = &series.revisions;
    let rate = || {
        let (&first_t, first) = revisions.first_key_value()?;
        let (&last_t, last) = revisions.last_key_value()?;
        // A change of reference or a revision reset breaks continuity.
        if first_t == last_t
            || !revisions.values().is_sorted_by(|a, b| {
                a.origin == b.origin && a.source == b.source && a.revision <= b.revision
            })
        {
            return None;
        }
        let seconds = u32::try_from(last_t - first_t).ok()?;
        #[expect(
            clippy::cast_precision_loss,
            reason = "weekly rates are approximate, revision points retain exact u64 values"
        )]
        let published = (last.revision - first.revision) as f64;
        Some(published * 604_800.0 / f64::from(seconds))
    };
    let mut revision_series: Vec<_> = revisions
        .iter()
        .map(|(&t, point)| RevisionPoint {
            t,
            r: point.revision,
        })
        .collect();
    if !series.additional_revisions.is_empty() {
        revision_series.extend(
            series
                .additional_revisions
                .iter()
                .map(|&(t, r)| RevisionPoint { t, r }),
        );
        revision_series.sort_unstable_by_key(|p| (p.t, p.r));
        revision_series.dedup_by_key(|p| (p.t, p.r));
    }
    RepoDerived {
        sync_lag_p50_30d: percentile(&series.lags, 50),
        sync_lag_p95_30d: percentile(&series.lags, 95),
        sync_lag_max_30d: series.lags.last().copied(),
        revisions_per_week_30d: rate(),
        revision_series,
    }
}

// Nearest rank on [0, len - 1], rounding half up as in the original charts.
fn percentile(sorted: &[i64], percent: usize) -> Option<i64> {
    let intervals = sorted.len().checked_sub(1)?;
    let index = (intervals.checked_mul(percent)?.checked_add(50)?) / 100;
    sorted.get(index).copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::{SnapshotRepo, SnapshotServer, HISTORY_SCHEMA_VERSION};

    fn clock() -> Timestamp {
        "2026-06-14T12:00:00Z".parse().unwrap()
    }

    fn history(samples: &[(i64, Status)]) -> HistoryView {
        let series = ServerHistory {
            server_type: "stratum1".to_string(),
            raw: samples
                .iter()
                .map(|&(offset, s)| (clock().as_second() + offset, s))
                .collect(),
            ..ServerHistory::default()
        };
        HistoryView {
            servers: BTreeMap::from([("s1".to_owned(), series)]),
            ..HistoryView::default()
        }
    }

    #[test]
    fn short_chart_preserves_reliability_and_open_outage_uses_supplied_clock() {
        let view = history(&[
            (-8 * DAY, Status::OK),
            (-120, Status::FAILED),
            (0, Status::FAILED),
        ]);
        let metrics = derive(&view, clock(), 7);
        let server = &metrics.servers["s1"];
        assert_eq!(server.bars.len(), 7);
        assert_eq!(server.bars[0].s, "NODATA");
        assert_eq!(server.uptime.observed_samples_30d, 3);
        assert_eq!(server.uptime.observed_samples_90d, 3);
        assert!((server.uptime.pct_30d - 1.0 / 3.0).abs() < f64::EPSILON);
        assert!((server.uptime.pct_90d - 1.0 / 3.0).abs() < f64::EPSILON);
        assert_eq!(server.incidents_90d.len(), 1);
        assert_eq!(server.incidents_90d[0].duration_seconds, 120);
        assert_eq!(server.uptime.longest_outage_seconds_90d, 120);
        let json = serde_json::to_value(&metrics).unwrap();
        assert!(json["servers"]["s1"]["uptime"]
            .get("mttr_seconds_90d")
            .is_none());
        assert!(json["servers"]["s1"]["incidents_90d"][0]
            .get("end")
            .is_none());
    }

    #[test]
    fn mttr_counts_only_completed_recoveries_in_the_window() {
        let view = history(&[
            (-91 * DAY, Status::FAILED),
            (-90 * DAY, Status::OK),
            (-31 * DAY, Status::FAILED),
            (-31 * DAY + 30, Status::OK),
            (-30 * DAY, Status::MAINTENANCE),
            (-30 * DAY + 60, Status::OK),
            (-100, Status::FAILED),
        ]);
        let metrics = derive(&view, clock(), 120);
        let server = &metrics.servers["s1"];
        assert_eq!(server.incidents_90d.len(), 3);
        assert_eq!(server.uptime.observed_samples_90d, 6);
        assert_eq!(server.uptime.observed_samples_30d, 3);
        assert_eq!(server.uptime.mttr_seconds_90d, Some(45));
        assert_eq!(server.uptime.longest_outage_seconds_90d, 100);
        assert_eq!(server.incidents_90d[1].status, Status::MAINTENANCE);
        assert_eq!(server.bars.len(), 120);
    }

    fn publisher(kind: &str, r: u64, ts: i64) -> SnapshotServer {
        SnapshotServer {
            serving_at_collection: None,
            server_type: kind.to_owned(),
            failed_repositories: Vec::new(),
            s: Status::OK,
            repos: BTreeMap::from([(
                "repo".into(),
                SnapshotRepo {
                    r,
                    ts: Some(ts),
                    cb: 1,
                },
            )]),
        }
    }

    fn record(view: &mut HistoryView, t: i64, revision: Option<u64>) {
        let mut servers = BTreeMap::from([
            ("replica-a".into(), publisher("stratum1", 80, 990)),
            ("replica-b".into(), publisher("stratum1", 90, 980)),
        ]);
        if let Some(r) = revision {
            servers.insert("origin-z".into(), publisher("stratum0", 2000, 5000));
            servers.insert("origin-a".into(), publisher("stratum0", r, 1000));
        }
        view.record_repositories(&Snapshot {
            v: 1,
            t,
            run_duration_ms: 0,
            overall: Status::OK,
            categories: BTreeMap::new(),
            servers,
            origin_overrides: BTreeMap::new(),
            ext: None,
        });
    }

    #[test]
    fn revision_rate_uses_one_origin_but_series_preserves_all_distinct_observations() {
        let mut view = HistoryView::default();
        record(&mut view, 7 * DAY, Some(100));
        record(&mut view, 0, Some(100));
        let repo = repository_metrics(&view.repositories["repo"]);
        assert_eq!(repo.revisions_per_week_30d, Some(0.0));
        assert_eq!(
            repo.revision_series.iter().map(|p| p.r).collect::<Vec<_>>(),
            [80, 90, 100, 2000, 80, 90, 100, 2000]
        );
        assert_eq!(view.repositories["repo"].lags, [10, 20, 10, 20]);
        record(&mut view, 7 * DAY, Some(103));
        let repo = repository_metrics(&view.repositories["repo"]);
        assert_eq!(repo.revisions_per_week_30d, Some(3.0));
        assert_eq!(
            repo.revision_series.iter().map(|p| p.r).collect::<Vec<_>>(),
            [80, 90, 100, 2000, 80, 90, 100, 103, 2000]
        );
    }

    #[test]
    fn v1_chart_keeps_one_point_per_distinct_revision_in_the_same_second() {
        let mut view = HistoryView::default();
        let mut snap = snapshot(1_700_000_000, publisher("stratum1", 10, 1234));
        snap.servers
            .insert("second".into(), publisher("stratum1", 10, 1234));
        snap.servers
            .insert("origin".into(), publisher("stratum0", 12, 1234));
        view.record_repositories(&snap);
        let summary = repository_metrics(&view.repositories["repo"]);
        assert_eq!(
            serde_json::to_value(summary).unwrap(),
            serde_json::json!({
                "sync_lag_p50_30d":0, "sync_lag_p95_30d":0, "sync_lag_max_30d":0,
                "revision_series":[{"t":1_700_000_000,"r":10},{"t":1_700_000_000,"r":12}]
            })
        );
        let mut aligned = HistoryView::default();
        snap.servers
            .insert("origin".into(), publisher("stratum0", 10, 1234));
        aligned.record_repositories(&snap);
        assert!(aligned.repositories["repo"].additional_revisions.is_empty());
    }

    #[test]
    fn resets_and_reference_changes_break_publication_rates() {
        let mut view = HistoryView::default();
        record(&mut view, 0, None);
        let fallback = repository_metrics(&view.repositories["repo"]);
        assert_eq!(view.repositories["repo"].revisions[&0].revision, 90);
        assert_eq!(fallback.revisions_per_week_30d, None);
        let json = serde_json::to_value(fallback).unwrap();
        assert!(json.get("sync_lag_max_30d").is_none());
        assert!(json.get("revisions_per_week_30d").is_none());
        record(&mut view, 7 * DAY, Some(100));
        assert_eq!(
            repository_metrics(&view.repositories["repo"]).revisions_per_week_30d,
            None
        );
        record(&mut view, 0, Some(99));
        record(&mut view, DAY, Some(5));
        assert_eq!(
            repository_metrics(&view.repositories["repo"]).revisions_per_week_30d,
            None
        );
    }

    #[test]
    fn nearest_percentiles_preserve_empty_and_even_sample_behavior() {
        assert_eq!(percentile(&[], 50), None);
        assert_eq!(percentile(&[1, 2, 5, 9], 50), Some(5));
        assert_eq!(percentile(&[1, 2, 5, 9], 95), Some(9));
        assert_eq!(percentile(&[99], 95), Some(99));
    }
    fn repo() -> SnapshotRepo {
        SnapshotRepo {
            r: 1,
            ts: Some(1),
            cb: 1,
        }
    }

    fn server(status: Status, repos: &[&str]) -> SnapshotServer {
        SnapshotServer {
            serving_at_collection: None,
            failed_repositories: Vec::new(),
            server_type: "stratum1".to_string(),
            s: status,
            repos: repos
                .iter()
                .map(|name| ((*name).to_string(), repo()))
                .collect(),
        }
    }

    fn snapshot(t: i64, server: SnapshotServer) -> Snapshot {
        Snapshot {
            v: HISTORY_SCHEMA_VERSION,
            t,
            run_duration_ms: 1,
            overall: Status::OK,
            categories: BTreeMap::new(),
            servers: BTreeMap::from([("s1.example.org".to_string(), server)]),
            origin_overrides: BTreeMap::new(),
            ext: None,
        }
    }

    fn derive_one(server: SnapshotServer, expected_repositories: &[String]) -> ServerDerived {
        let now = clock();
        let snap = snapshot(now.as_second() - DAY, server);
        let mut view = HistoryView::default();
        view.record_raw(
            &snap,
            expected_repositories,
            now.as_second(),
            now.as_second() - DAY,
        );
        view.finish();
        derive(&view, now, 2)
            .servers
            .remove("s1.example.org")
            .unwrap()
    }

    #[test]
    fn serving_server_is_ok_even_when_revision_status_failed() {
        let expected = vec!["software.eessi.io".to_string(), "dev.eessi.io".to_string()];
        let derived = derive_one(
            server(Status::FAILED, &["software.eessi.io", "dev.eessi.io"]),
            &expected,
        );

        assert_eq!(derived.uptime.pct_90d, 1.0);
        assert!(derived.incidents_90d.is_empty());
        assert_eq!(
            derived
                .bars
                .iter()
                .find(|bar| bar.d == "2026-06-13")
                .unwrap()
                .s,
            "OK"
        );
    }

    #[test]
    fn missing_expected_repo_is_failed() {
        let expected = vec!["software.eessi.io".to_string(), "dev.eessi.io".to_string()];
        let derived = derive_one(server(Status::OK, &["software.eessi.io"]), &expected);

        assert_eq!(derived.uptime.pct_90d, 0.0);
        assert_eq!(derived.incidents_90d.len(), 1);
        assert_eq!(derived.incidents_90d[0].status, Status::FAILED);
        assert_eq!(
            derived
                .bars
                .iter()
                .find(|bar| bar.d == "2026-06-13")
                .unwrap()
                .s,
            "FAILED"
        );
    }

    #[test]
    fn empty_expected_repo_set_accepts_any_non_empty_repo_set() {
        let derived = derive_one(server(Status::FAILED, &["software.eessi.io"]), &[]);

        assert_eq!(derived.uptime.pct_90d, 1.0);
        assert_eq!(
            derived
                .bars
                .iter()
                .find(|bar| bar.d == "2026-06-13")
                .unwrap()
                .s,
            "OK"
        );
    }

    #[test]
    fn maintenance_status_is_preserved() {
        let expected = vec!["software.eessi.io".to_string()];
        let derived = derive_one(
            server(Status::MAINTENANCE, &["software.eessi.io"]),
            &expected,
        );

        assert_eq!(derived.uptime.pct_90d, 0.0);
        assert_eq!(derived.incidents_90d[0].status, Status::MAINTENANCE);
        assert_eq!(
            derived
                .bars
                .iter()
                .find(|bar| bar.d == "2026-06-13")
                .unwrap()
                .s,
            "MAINTENANCE"
        );
    }
}
