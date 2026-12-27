pub use crate::prometheus::generate_prometheus_metrics;
use crate::{
    models::{
        DiskUsageJson, DiskUsagePoint, EESSIStatus, ExternalMetricsJson, Status, StatusManager,
        StatusPageData, StatusPresentation, StratumStatus, TrendsPageData,
    },
    templating::{RepoStatus, StatusInfo},
};
use anyhow::Result;
use jiff::Timestamp;
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use status_application::{config, ExternalSnapshot, OutputPaths};
use status_domain::observations::ServerType;
use status_domain::{derived::DerivedMetrics, history::HistoryView};
use std::{
    collections::BTreeMap,
    path::{Component, Path},
};

/// Project the current evaluation into the v1 status page and JSON model.
///
/// # Errors
/// Conversion is currently infallible. The return type preserves the existing
/// interface for generator callers.
pub fn generate_status_page_data(
    config_manager: &config::ConfigManager,
    status_manager: &StatusManager,
    health: &status_domain::Health,
    now: Timestamp,
) -> Result<StatusPageData> {
    let config = config_manager.config().clone();

    Ok(StatusPageData {
        title: config.meta.title.clone(),
        eessi_status: create_eessi_status(health.overall),
        contact_email: config.meta.contact_email.clone(),
        last_update: format!("{now:.0}"),
        legend: StatusInfo::all(),
        stratum0: create_stratum_status(health.stratum0, status_manager, ServerType::Stratum0),
        stratum1: create_stratum_status(health.stratum1, status_manager, ServerType::Stratum1),
        syncservers: create_stratum_status(
            health.syncservers,
            status_manager,
            ServerType::SyncServer,
        ),
        repositories_status: create_repo_status(status_manager),
        repositories: status_manager.details_repositories(),
        config,
        servers: status_manager.get_server_status_for_all(),
        summary: Some(status_manager.current_summary()),
        repositories_enriched: status_manager.repositories().to_vec(),
        servers_enriched: status_manager.servers_enriched(),
        history_meta: None,
        trends_url: "trends.html".to_string(),
        history_url: "history.json".to_string(),
        asset_base_url: String::new(),
    })
}

pub(crate) fn apply_urls(paths: &OutputPaths, data: &mut StatusPageData) {
    let status = Path::new(paths.html());
    data.trends_url = relative_url_from_file(status, Path::new(paths.trends_html()));
    data.history_url = relative_url_from_file(status, Path::new("history.json"));
    data.asset_base_url = asset_base_from_file(status);
}

pub(crate) fn enrich_status_with_history(data: &mut StatusPageData, derived: &DerivedMetrics) {
    for server in &mut data.servers_enriched {
        if let Some(d) = derived.servers.get(&server.hostname) {
            server.uptime = Some(d.uptime.clone());
            server.incidents_90d = d.incidents_90d.clone();
        }
    }
}

pub(crate) fn build_trends_data(
    paths: &OutputPaths,
    status_page_data: &StatusPageData,
    history: Option<&HistoryView>,
    external_snapshot: Option<&ExternalSnapshot>,
    now: Timestamp,
) -> TrendsPageData {
    let trends = Path::new(paths.trends_html());
    let config = &status_page_data.config;
    let external_metrics = build_external_metrics(config, history, external_snapshot, now);
    TrendsPageData {
        v: 1,
        generated_at: now.as_second(),
        back_url: relative_url_from_file(trends, Path::new(paths.html())),
        status_json_url: relative_url_from_file(trends, Path::new(paths.json())),
        trends_json_url: relative_url_from_file(trends, Path::new(paths.trends_json())),
        asset_base_url: asset_base_from_file(trends),
        title: "EESSI trends!".to_string(),
        contact_email: status_page_data.contact_email.clone(),
        external_metrics_configured: config.external_metrics.is_some(),
        external_metrics,
    }
}

fn build_external_metrics(
    config: &config::ConfigFile,
    history: Option<&HistoryView>,
    external_snapshot: Option<&ExternalSnapshot>,
    now: Timestamp,
) -> Option<ExternalMetricsJson> {
    let config::ExternalMetricsConfig::Grafana(cfg) = config.external_metrics.as_ref()?;
    let weeks = cfg.stratum1_disk_usage.range_weeks;
    // Keep the inclusive start of the Grafana request even if the parallel
    // server scrape takes several seconds to finish.
    let live = external_snapshot.filter(|s| !s.stratum1_disk_usage.is_empty());
    let window = cfg
        .stratum1_disk_usage
        .sample_window(live.map_or(now, |s| s.fetched_at.min(now)));

    // One value per original observation, with live samples winning ties.
    let mut points = BTreeMap::new();
    for point in history.into_iter().flat_map(HistoryView::disk_points) {
        if window.contains(&point.t) {
            points.insert(point.t, point.bytes);
        }
    }
    let mut fetched_at = None;
    if let Some(snapshot) = live {
        for point in &snapshot.stratum1_disk_usage {
            if window.contains(&point.t) {
                points.insert(point.t, point.bytes);
                fetched_at = Some(snapshot.fetched_at.as_second());
            }
        }
    }
    let (&sampled_at, &current) = points.last_key_value()?;
    let max = *points.values().max()?;
    let series = points
        .into_iter()
        .map(|(t, bytes)| DiskUsagePoint { t, bytes })
        .collect();
    Some(ExternalMetricsJson {
        source: live.map_or_else(|| "grafana".into(), |s| s.source.clone()),
        fetched_at,
        sampled_at: Some(sampled_at),
        fallback_from_history: fetched_at.is_none(),
        stratum1_disk_usage: DiskUsageJson {
            unit: "bytes".into(),
            current_bytes: current,
            current_human: format_bytes(current),
            max_bytes_52w: max,
            max_human_52w: format_bytes(max),
            range_weeks: (weeks != 52).then_some(weeks),
            series,
        },
    })
}

fn format_bytes(bytes: u64) -> String {
    // Round in decimal units without losing precision for large counters.
    let rounded = |unit: u64| bytes / unit + u64::from(bytes % unit >= unit / 2);
    if bytes >= 1_000_000_000_000 {
        let value = rounded(10_000_000_000);
        format!("{}.{:02} TB", value / 100, value % 100)
    } else if bytes >= 1_000_000_000 {
        let value = rounded(100_000_000);
        format!("{}.{} GB", value / 10, value % 10)
    } else {
        format!("{bytes} B")
    }
}

#[must_use]
pub fn relative_url_from_file(from_file: &Path, to: &Path) -> String {
    const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'_')
        .remove(b'.')
        .remove(b'~');
    let path = to
        .components()
        .filter_map(|part| match part {
            Component::Normal(name) => {
                Some(utf8_percent_encode(&name.to_string_lossy(), SEGMENT).to_string())
            }
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/");
    format!("{}{}", asset_base_from_file(from_file), path)
}

#[must_use]
pub fn asset_base_from_file(from_file: &Path) -> String {
    let from_parent = from_file.parent().unwrap_or_else(|| Path::new(""));
    let up_count = from_parent
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .count();
    "../".repeat(up_count)
}

fn create_eessi_status(status: Status) -> EESSIStatus {
    EESSIStatus {
        status,
        class: status.class().to_string(),
        text: status.text().to_string(),
        description: status.description().to_string(),
    }
}

fn create_stratum_status(
    status: Status,
    status_manager: &StatusManager,
    server_type: ServerType,
) -> StratumStatus {
    StratumStatus {
        status,
        status_class: status.class().to_string(),
        details: if status == Status::FAILED
            && server_type == ServerType::Stratum0
            && status_manager
                .get_by_type(ServerType::Stratum0)
                .iter()
                .all(|server| {
                    server.repositories.is_empty() && server.failed_repositories.is_empty()
                }) {
            vec!["Stratum0 servers are not reachable!".to_string()]
        } else {
            status_manager.details_stratum0()
        },
        servers: status_manager.get_server_status_for_all_by_type(server_type),
    }
}

fn create_repo_status(status_manager: &StatusManager) -> RepoStatus {
    RepoStatus::new(
        "Repositories".to_owned(),
        status_manager.repository_status(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use status_application::config::ConfigFile;

    fn config() -> ConfigFile {
        let mut cfg: ConfigFile =
            serde_json::from_str(include_str!("../../../config.json")).unwrap();
        cfg.external_metrics = Some(
            serde_json::from_value(json!({
                "kind": "grafana", "url": "https://grafana.example.org",
                "datasource_uid": "example", "token_env": "GRAFANA_TOKEN",
                "stratum1_disk_usage": {"query": "disk", "instance_regex": ".*", "range_weeks": 2}
            }))
            .unwrap(),
        );
        cfg
    }

    #[test]
    fn v1_configuration_keys_require_explicit_review_before_publication() -> anyhow::Result<()> {
        fn check_keys(object: &serde_json::Value, expected: &str) {
            use std::collections::BTreeSet;
            let keys = object
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect::<BTreeSet<_>>();
            assert_eq!(keys, expected.split_whitespace().collect());
        }

        let manager = config::ConfigManager::try_from_config(config())?;
        let servers = StatusManager::new(&[], None);
        let health = status_domain::Health {
            overall: Status::FAILED,
            stratum0: Status::FAILED,
            stratum1: Status::FAILED,
            syncservers: Status::FAILED,
        };
        let data = generate_status_page_data(&manager, &servers, &health, Timestamp::now())?;
        let status = serde_json::to_value(data)?;
        let public = &status["config"];
        check_keys(public, "meta servers repositories limit_scraping_to_repositories replication_grace_seconds ignored_repositories rules history external_metrics");
        check_keys(
            &public["meta"],
            "title logging_level contact_email repo_url repo_url_text",
        );
        check_keys(&public["servers"][0], "hostname server_type backend_type");
        check_keys(
            &public["history"],
            "enabled directory retention_days_raw retention_days_daily bucket_window_days",
        );
        check_keys(&public["rules"][0], "id description conditions");
        check_keys(&public["rules"][0]["conditions"][0], "status when");
        let external = &public["external_metrics"];
        check_keys(
            external,
            "kind url datasource_uid token_env timeout_seconds stratum1_disk_usage",
        );
        check_keys(
            &external["stratum1_disk_usage"],
            "query range_weeks step instance_regex",
        );
        assert_eq!(external["token_env"], "GRAFANA_TOKEN");
        Ok(())
    }

    #[test]
    fn repeated_observations_keep_their_source_time_across_fetches_and_fallback() {
        let cfg = config();
        let now = Timestamp::from_second(2_000_000).unwrap();
        let first = DiskUsagePoint {
            t: now.as_second() - 14 * 86_400,
            bytes: 500,
        };
        let latest = DiskUsagePoint {
            t: now.as_second() - 3600,
            bytes: 400,
        };
        let stale = DiskUsagePoint {
            t: first.t - 1,
            bytes: 900,
        };
        let future = DiskUsagePoint {
            t: now.as_second() + 1,
            bytes: 1000,
        };
        let mut snapshot = ExternalSnapshot {
            source: "grafana".into(),
            fetched_at: now,
            stratum1_disk_usage: vec![stale, latest, first, future],
        };
        let mut history = HistoryView {
            // The out-of-range peak must be excluded and a live correction at
            // the same source time takes precedence over the saved daily peak.
            daily_disk: BTreeMap::from([
                (jiff::civil::date(1970, 1, 9), vec![stale]),
                (
                    jiff::civil::date(1970, 1, 10),
                    vec![DiskUsagePoint {
                        bytes: 800,
                        ..first
                    }],
                ),
            ]),
            disk_points: vec![
                DiskUsagePoint {
                    bytes: 123,
                    ..latest
                },
                future,
            ],
            ..HistoryView::default()
        };
        let generated = Timestamp::from_second(now.as_second() + 10).unwrap();
        let live =
            build_external_metrics(&cfg, Some(&history), Some(&snapshot), generated).unwrap();
        assert_eq!(live.stratum1_disk_usage.series, [first, latest]);
        assert_eq!(live.stratum1_disk_usage.max_bytes_52w, 500);
        assert_eq!(live.stratum1_disk_usage.current_bytes, 400);
        assert_eq!(live.sampled_at, Some(latest.t));
        assert_eq!(live.fetched_at, Some(now.as_second()));
        assert!(!live.fallback_from_history);

        history.disk_points.extend([first, latest, latest]);
        snapshot.stratum1_disk_usage.clear();
        for fetch in [Some(&snapshot), None] {
            let fallback = build_external_metrics(&cfg, Some(&history), fetch, now).unwrap();
            assert!(fallback.fallback_from_history);
            assert_eq!(fallback.sampled_at, Some(latest.t));
            assert_eq!(fallback.fetched_at, None);
            assert_eq!(fallback.stratum1_disk_usage.series, [first, latest]);
        }
        snapshot.stratum1_disk_usage.push(stale);
        assert!(build_external_metrics(&cfg, None, Some(&snapshot), now).is_none());
        assert!(build_external_metrics(&cfg, None, None, now).is_none());
    }

    #[test]
    fn preserve_v1_peak_names_and_default_data_shape() {
        let mut cfg = config();
        let now = Timestamp::now();
        let snapshot = ExternalSnapshot {
            source: "grafana".into(),
            fetched_at: now,
            stratum1_disk_usage: vec![DiskUsagePoint {
                t: now.as_second(),
                bytes: 456,
            }],
        };
        for range in [2, 52] {
            let Some(config::ExternalMetricsConfig::Grafana(ref mut grafana)) =
                cfg.external_metrics
            else {
                unreachable!()
            };
            grafana.stratum1_disk_usage.range_weeks = range;
            let result = build_external_metrics(&cfg, None, Some(&snapshot), now).unwrap();
            let mut disk = serde_json::to_value(result.stratum1_disk_usage).unwrap();
            assert_eq!(
                disk.as_object_mut().unwrap().remove("range_weeks"),
                (range != 52).then_some(json!(range))
            );
            assert_eq!(
                disk,
                json!({
                    "unit": "bytes", "current_bytes": 456, "current_human": "456 B",
                    "max_bytes_52w": 456, "max_human_52w": "456 B",
                    "series": [{"t": now.as_second(), "bytes": 456}]
                })
            );
        }
    }

    #[test]
    fn nested_output_links_encode_individual_path_segments() {
        assert_eq!(
            relative_url_from_file(
                Path::new("one/two/status.html"),
                Path::new("disk usage/å+&.json")
            ),
            "../../disk%20usage/%C3%A5%2B%26.json"
        );
    }

    #[test]
    fn decimal_byte_display_rounds_without_overflow() {
        assert_eq!(format_bytes(123), "123 B");
        assert_eq!(format_bytes(1_050_000_000), "1.1 GB");
        assert_eq!(format_bytes(1_123_456_789_123), "1.12 TB");
        assert_eq!(format_bytes(u64::MAX), "18446744.07 TB");
    }
}
