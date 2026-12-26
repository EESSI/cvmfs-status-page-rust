use crate::templating::{RepoStatus, ServerStatus, StatusInfo};
use anyhow::Context;
use serde::Serialize;
use serde_json::Value;
use status_application::config::ConfigFile;
use status_domain::derived::{RepoDerived, ServerDerived};
pub use status_domain::models::*;
use status_domain::observations::ServerType;
use std::collections::BTreeMap;
#[derive(Serialize)]
pub struct StatusPageData {
    pub title: String,
    pub eessi_status: EESSIStatus,
    pub contact_email: String,
    pub last_update: String,
    pub legend: Vec<StatusInfo>,
    pub stratum0: StratumStatus,
    pub stratum1: StratumStatus,
    pub syncservers: StratumStatus,
    pub repositories_status: RepoStatus,
    pub repositories: Vec<RepoStatus>,
    pub config: ConfigFile,
    pub servers: Vec<ServerStatus>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<StatusSummary>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub repositories_enriched: Vec<RepositoryEnriched>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub servers_enriched: Vec<ServerEnriched>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history_meta: Option<HistoryMeta>,
    pub trends_url: String,
    pub history_url: String,
    pub asset_base_url: String,
}

/// Apply the opt-in v1 field allowlists. Fail closed if a status list or
/// configuration section changes shape and can no longer be filtered.
pub(crate) fn redacted_status(status: &impl Serialize) -> anyhow::Result<Value> {
    let mut data = serde_json::to_value(status)?;
    let config = data
        .get_mut("config")
        .and_then(Value::as_object_mut)
        .context("missing status configuration")?;
    config.retain(|key, _| {
        matches!(
            key.as_str(),
            "meta"
                | "servers"
                | "repositories"
                | "ignored_repositories"
                | "limit_scraping_to_repositories"
                | "replication_grace_seconds"
                | "rules"
                | "history"
        )
    });
    let history = config
        .get_mut("history")
        .and_then(Value::as_object_mut)
        .context("missing history settings")?;
    history.retain(|key, _| {
        matches!(
            key.as_str(),
            "enabled" | "retention_days_raw" | "retention_days_daily" | "bucket_window_days"
        )
    });

    for path in [
        "/servers",
        "/stratum0/servers",
        "/stratum1/servers",
        "/syncservers/servers",
    ] {
        let servers = data
            .pointer_mut(path)
            .and_then(Value::as_array_mut)
            .with_context(|| format!("missing server list {path}"))?;
        for server in servers {
            let metadata = server
                .get_mut("metadata")
                .context("missing metadata field")?;
            if let Value::Object(fields) = metadata {
                fields.retain(|key, value| match key.as_str() {
                    "schema_version" => value.is_null() || value.is_u64(),
                    "os_id" | "os_version_id" | "os_pretty_name" | "cvmfs_version"
                    | "last_geodb_update" | "organisation" => value.is_null() || value.is_string(),
                    _ => false,
                });
            } else {
                *metadata = Value::Null;
            }
        }
    }
    Ok(data)
}

#[derive(Debug, Serialize, Clone)]
pub struct HistoryMeta {
    pub url: String,
    pub bucket_window_days: u32,
    pub snapshots_raw: usize,
    pub snapshots_daily: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub earliest_snapshot: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_snapshot: Option<i64>,
    pub schema_version: u8,
}

#[derive(Debug, Serialize, Clone)]
pub struct HistoryJson<'a> {
    pub v: u8,
    pub generated_at: i64,
    pub bucket_window_days: u32,
    pub servers: &'a BTreeMap<String, ServerDerived>,
    pub repositories: &'a BTreeMap<String, RepoDerived>,
}

#[derive(Debug, Serialize, Clone)]
pub struct TrendsPageData {
    pub v: u8,
    pub generated_at: i64,
    pub back_url: String,
    pub status_json_url: String,
    pub trends_json_url: String,
    pub asset_base_url: String,
    pub title: String,
    pub contact_email: String,
    pub external_metrics_configured: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_metrics: Option<ExternalMetricsJson>,
}

#[derive(Debug, Serialize, Clone)]
pub struct ExternalMetricsJson {
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fetched_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sampled_at: Option<i64>,
    pub fallback_from_history: bool,
    pub stratum1_disk_usage: DiskUsageJson,
}

#[derive(Debug, Serialize, Clone)]
pub struct DiskUsageJson {
    pub unit: String,
    pub current_bytes: u64,
    pub current_human: String,
    pub max_bytes_52w: u64,
    pub max_human_52w: String,
    // Keep the v1 default payload stable. The legacy peak keys refer to the
    // requested window even when that window differs from 52 weeks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range_weeks: Option<u32>,
    pub series: Vec<DiskUsagePoint>,
}

#[derive(Serialize)]
pub struct EESSIStatus {
    pub status: Status,
    pub class: String,
    pub text: String,
    pub description: String,
}

#[derive(Serialize)]
pub struct StratumStatus {
    pub status: Status,
    pub status_class: String,
    pub details: Vec<String>,
    pub servers: Vec<ServerStatus>,
}

pub trait ServerPresentation {
    fn to_server_status(&self) -> ServerStatus;
}
impl ServerPresentation for Server {
    fn to_server_status(&self) -> ServerStatus {
        ServerStatus {
            name: self.hostname.to_string(),
            failed_repositories: self.failed_repositories.clone(),
            status: self.status,
            metadata: self.metadata.clone(),
            update_class: self.status.class().to_string(),
            geoapi_class: self.geoapi_status.class().to_string(),
            geoapi_status: self.geoapi_status,
            geoapi_description: self.geoapi_status.description().to_string(),
            replication_details: self
                .repositories
                .iter()
                .filter_map(|repo| {
                    repo.replication_grace.as_ref().map(|grace| {
                        format!(
                            "{}: Catching up ({} revisions behind S0; {}s grace remaining)",
                            repo.name, grace.revisions_behind, grace.remaining_seconds
                        )
                    })
                })
                .collect(),
        }
    }
}

pub trait StatusPresentation {
    fn get_server_status_for_all(&self) -> Vec<ServerStatus>;
    fn get_server_status_for_all_by_type(&self, server_type: ServerType) -> Vec<ServerStatus>;
    fn details_repositories(&self) -> Vec<RepoStatus>;
}
impl StatusPresentation for StatusManager {
    fn get_server_status_for_all(&self) -> Vec<ServerStatus> {
        self.servers.iter().map(Server::to_server_status).collect()
    }
    fn get_server_status_for_all_by_type(&self, server_type: ServerType) -> Vec<ServerStatus> {
        self.servers
            .iter()
            .filter(|server| server.server_type == server_type)
            .map(Server::to_server_status)
            .collect()
    }
    fn details_repositories(&self) -> Vec<RepoStatus> {
        self.repositories()
            .iter()
            .map(|repo| RepoStatus {
                name: repo.name.clone(),
                status: repo.status,
                revision_class: repo.status.class().to_string(),
                snapshot_class: Status::OK.class().to_string(),
            })
            .collect()
    }
}
