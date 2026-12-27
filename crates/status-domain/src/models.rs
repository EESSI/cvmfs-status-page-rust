use std::collections::BTreeMap;

use rhai::Scope;
use serde::{Deserialize, Serialize};
use strum::{AsRefStr, EnumIter, IntoEnumIterator};

use crate::observations::{
    Hostname, Manifest, PopulatedRepositoryOrReplica, RepositoryFailure, ScrapedServer,
    ServerBackendType, ServerMetadata, ServerType,
};

use crate::replication::{ReplicationGrace, ReplicationTracker};

#[allow(clippy::upper_case_acronyms)]
/// Declaration order is the severity order used when aggregating observations.
#[derive(
    Serialize, Deserialize, PartialEq, PartialOrd, Ord, Debug, Clone, Copy, Eq, EnumIter, AsRefStr,
)]
#[strum(ascii_case_insensitive)]
pub enum Status {
    OK,
    DEGRADED,
    WARNING,
    FAILED,
    MAINTENANCE,
}

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}", self.as_ref())
    }
}

impl Status {
    pub fn all() -> Vec<Status> {
        Status::iter().collect()
    }

    pub fn class(&self) -> &str {
        match self {
            Status::OK => "status-ok fas fa-check",
            Status::DEGRADED => "status-degraded fas fa-minus-square",
            Status::WARNING => "status-warning fas fa-exclamation-triangle",
            Status::FAILED => "status-failed fas fa-times-circle",
            Status::MAINTENANCE => "status-maintenance fas fa-hammer",
        }
    }

    pub fn text(&self) -> &str {
        match self {
            Status::OK => "Normal service",
            Status::DEGRADED => "Degraded",
            Status::WARNING => "Warning",
            Status::FAILED => "Failed",
            Status::MAINTENANCE => "Maintenance",
        }
    }

    pub fn description(&self) -> &str {
        match self {
            Status::OK => "EESSI services operating without issues.",
            Status::DEGRADED => {
                "EESSI services are operational and may be used as expected, but performance may be affected."
            }
            Status::WARNING => {
                "EESSI services are operational, but some systems may be unavailable or out of sync."
            }
            Status::FAILED => "EESSI services have failed.",
            Status::MAINTENANCE => "EESSI services are unavailable due to scheduled maintenance.",
        }
    }

    /// Check if the repository is in sync
    ///
    /// If we scraped a stratum0 check against its version of the repo with the same name.
    /// If we did not scrape a stratum0, check against same repo on the other stratum1.
    ///
    /// If the revision is the same, return OK.
    /// If the revision is off by 1, return WARNING.
    /// If the revision is off by more than 1, return FAILED.
    pub fn get_repo_revision_status(
        repo: &PopulatedRepositoryOrReplica,
        scraped_servers: &[ScrapedServer],
    ) -> Self {
        repository_facts(scraped_servers)
            .get(repo.name.as_str())
            .map_or(Self::OK, |facts| facts.revision_status(repo.revision()))
    }
}

#[derive(Debug, Serialize, Clone, Default)]
pub struct StatusSummary {
    pub stratum0_count: usize,
    pub stratum1_count: usize,
    pub syncserver_count: usize,
    pub repo_count: usize,
    pub total_catalogue_size_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worst_sync_lag_seconds: Option<i64>,
    pub geographic_spread: GeographicSpread,
}

#[derive(Debug, Serialize, Clone, Default)]
pub struct GeographicSpread {
    pub stratum1_countries: Vec<String>,
}

#[derive(Debug, Serialize, Clone)]
pub struct RepositoryEnriched {
    pub name: String,
    pub status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stratum0_revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stratum0_timestamp: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stratum1_min_revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stratum1_max_revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub divergence: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sync_lag_seconds: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalogue_size_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl_seconds: Option<i64>,
}

#[derive(Debug, Serialize, Clone)]
pub struct ServerEnriched {
    pub hostname: String,
    pub server_type: String,
    pub status: Status,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub geo: Option<ServerGeo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uptime: Option<ServerUptime>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub incidents_90d: Vec<Incident>,
    pub repositories: Vec<ServerRepositoryEnriched>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failed_repositories: Vec<RepositoryFailure>,
}

#[derive(Debug, Serialize, Clone)]
pub struct ServerGeo {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lat: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lon: Option<f64>,
}

#[derive(Debug, Serialize, Clone, Default)]
pub struct ServerUptime {
    pub pct_30d: f64,
    pub pct_90d: f64,
    pub observed_samples_30d: usize,
    pub observed_samples_90d: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_ok_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_failure_at: Option<i64>,
    pub longest_outage_seconds_90d: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mttr_seconds_90d: Option<i64>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct Incident {
    pub start: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<i64>,
    pub duration_seconds: i64,
    pub status: Status,
}

#[derive(Debug, Serialize, Clone)]
pub struct ServerRepositoryEnriched {
    pub name: String,
    pub revision: u64,
    pub timestamp: Option<i64>,
    pub catalogue_size_bytes: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replication_grace: Option<ReplicationGrace>,
}

#[derive(Debug, Serialize, Clone)]
pub struct HistoryBar {
    pub d: String,
    pub s: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ok_fraction: Option<f64>,
    pub transitions: usize,
}

#[derive(Debug, Serialize, Clone)]
pub struct RevisionPoint {
    pub t: i64,
    pub r: u64,
}

#[derive(Debug, Serialize, Deserialize, Clone, Copy, PartialEq, Eq)]
pub struct DiskUsagePoint {
    pub t: i64,
    pub bytes: u64,
}

#[derive(Debug, Serialize, Clone)]
pub struct Repositories {
    pub name: String,
    pub revision: u64,
    pub manifest: Manifest,
    pub status: Status,
    /// Is the revision in sync with either the stratum0 or the stratum1s?
    pub status_revision: Status,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replication_grace: Option<ReplicationGrace>,
}

#[derive(Debug, Serialize, Clone)]
pub struct Server {
    pub server_type: ServerType,
    pub backend_type: ServerBackendType,
    pub backend_detected: Option<ServerBackendType>,
    pub hostname: Hostname,
    pub repositories: Vec<Repositories>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failed_repositories: Vec<RepositoryFailure>,
    pub status: Status,
    pub metadata: Option<ServerMetadata>,
    pub geoapi_status: GeoapiStatus,
}

#[derive(Debug, Serialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GeoapiStatus {
    Available,
    Unavailable,
    NotApplicable,
}

impl From<&ScrapedServer> for GeoapiStatus {
    fn from(server: &ScrapedServer) -> Self {
        match server {
            ScrapedServer::Populated(server)
                if server.server_type == ServerType::Stratum0
                    || server.backend_detected == ServerBackendType::S3 =>
            {
                Self::NotApplicable
            }
            ScrapedServer::Failed(server)
                if server.server_type == ServerType::Stratum0
                    || server.backend_type == ServerBackendType::S3 =>
            {
                Self::NotApplicable
            }
            ScrapedServer::Populated(server) if server.geoapi_available => Self::Available,
            _ => Self::Unavailable,
        }
    }
}

impl GeoapiStatus {
    pub fn class(self) -> &'static str {
        match self {
            Self::Available => Status::OK.class(),
            Self::Unavailable => "muted fas fa-question-circle",
            Self::NotApplicable => "muted fas fa-minus",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Available => "GeoAPI response received",
            Self::Unavailable => "GeoAPI result unavailable",
            Self::NotApplicable => "GeoAPI not applicable",
        }
    }
}

pub trait ToEESSILabel {
    fn to_label(&self) -> &str;
}

impl ToEESSILabel for ServerType {
    fn to_label(&self) -> &str {
        match self {
            ServerType::Stratum0 => "stratum0",
            ServerType::Stratum1 => "stratum1",
            ServerType::SyncServer => "syncserver",
        }
    }
}

#[derive(Clone)]
pub struct StatusManager {
    pub servers: Vec<Server>,
    repositories: Vec<RepositoryEnriched>,
}

impl StatusManager {
    pub fn new(
        scraped_servers: &[ScrapedServer],
        mut replication: Option<&mut ReplicationTracker>,
    ) -> Self {
        let mut summaries = repository_facts(scraped_servers);
        if let Some(tracker) = replication.as_deref_mut() {
            for (name, facts) in &summaries {
                if let Some(origin) = facts.origin {
                    tracker.observe_stratum0(name, origin.revision());
                }
            }
        }
        let servers: Vec<Server> = scraped_servers
            .iter()
            .map(|scraped| match scraped {
                ScrapedServer::Populated(server) => {
                    let repositories: Vec<Repositories> = server
                        .repositories
                        .iter()
                        .map(|repo| {
                            let facts = summaries
                                .get_mut(repo.name.as_str())
                                .expect("observed repository");
                            let replication_grace = if server.server_type == ServerType::Stratum1 {
                                replication.as_deref().and_then(|tracker| {
                                    tracker.grace_for(
                                        &repo.name,
                                        repo.revision(),
                                        facts.origin.map(PopulatedRepositoryOrReplica::revision),
                                    )
                                })
                            } else {
                                None
                            };
                            let status_revision = if replication_grace.is_some() {
                                Status::OK
                            } else {
                                facts.revision_status(repo.revision())
                            };
                            facts.status =
                                Some(facts.status.unwrap_or(Status::OK).max(status_revision));
                            Repositories {
                                name: repo.name.clone(),
                                revision: repo.revision(),
                                manifest: repo.manifest.clone(),
                                status: status_revision,
                                status_revision,
                                replication_grace,
                            }
                        })
                        .collect();

                    let overall_status = if !server.failed_repositories.is_empty() {
                        Status::FAILED
                    } else {
                        repositories
                            .iter()
                            .map(|repo| repo.status)
                            .max()
                            .unwrap_or(Status::FAILED)
                    };

                    Server {
                        server_type: server.server_type,
                        backend_type: server.backend_type,
                        backend_detected: Some(server.backend_detected),
                        hostname: server.hostname.clone(),
                        repositories,
                        failed_repositories: server.failed_repositories.clone(),
                        status: overall_status,
                        metadata: Some(server.metadata.clone()),
                        geoapi_status: GeoapiStatus::from(scraped),
                    }
                }
                ScrapedServer::Failed(server) => Server {
                    server_type: server.server_type,
                    backend_type: server.backend_type,
                    backend_detected: None,
                    hostname: server.hostname.clone(),
                    repositories: Vec::new(),
                    failed_repositories: Vec::new(),
                    status: Status::FAILED,
                    metadata: None,
                    geoapi_status: GeoapiStatus::from(scraped),
                },
            })
            .collect();

        let repositories = summaries
            .into_iter()
            .map(|(name, facts)| facts.summary(name))
            .collect();
        StatusManager {
            servers,
            repositories,
        }
    }

    pub fn get_by_type(&self, server_type: ServerType) -> Vec<&Server> {
        self.servers
            .iter()
            .filter(|s| s.server_type == server_type)
            .collect()
    }

    pub fn get_by_type_ok(&self, server_type: ServerType) -> Vec<&Server> {
        self.servers
            .iter()
            .filter(|s| s.server_type == server_type && s.status == Status::OK)
            .collect()
    }

    pub fn current_summary(&self) -> StatusSummary {
        let count = |kind| {
            self.servers
                .iter()
                .filter(|s| s.server_type == kind)
                .count()
        };
        let total_catalogue_size_bytes = self
            .servers
            .iter()
            .flat_map(|s| s.repositories.iter())
            .map(|r| r.manifest.b)
            .fold(0, u64::saturating_add);

        StatusSummary {
            stratum0_count: count(ServerType::Stratum0),
            stratum1_count: count(ServerType::Stratum1),
            syncserver_count: count(ServerType::SyncServer),
            repo_count: self.repositories.len(),
            total_catalogue_size_bytes,
            worst_sync_lag_seconds: self.worst_sync_lag_seconds(),
            geographic_spread: GeographicSpread::default(),
        }
    }

    pub fn servers_enriched(&self) -> Vec<ServerEnriched> {
        self.servers
            .iter()
            .map(|server| ServerEnriched {
                failed_repositories: server.failed_repositories.clone(),
                hostname: server.hostname.to_string(),
                server_type: server.server_type.to_label().to_string(),
                status: server.status,
                geo: None,
                uptime: None,
                incidents_90d: Vec::new(),
                repositories: server
                    .repositories
                    .iter()
                    .map(|repo| ServerRepositoryEnriched {
                        name: repo.name.clone(),
                        revision: repo.revision,
                        timestamp: repo.manifest.t,
                        catalogue_size_bytes: repo.manifest.b,
                        replication_grace: repo.replication_grace.clone(),
                    })
                    .collect(),
            })
            .collect()
    }

    pub fn worst_sync_lag_seconds(&self) -> Option<i64> {
        self.repositories
            .iter()
            .filter_map(|repo| repo.sync_lag_seconds)
            .max()
    }

    pub fn details_stratum0(&self) -> Vec<String> {
        let stratum0s = self.get_by_type(ServerType::Stratum0);

        if stratum0s
            .iter()
            .all(|s| s.repositories.is_empty() && s.failed_repositories.is_empty())
        {
            return vec!["No stratum0 servers scraped!".to_string()];
        }

        stratum0s
            .iter()
            .flat_map(|stratum0| {
                stratum0
                    .repositories
                    .iter()
                    .map(|repo| format!("{}:{}", repo.name, repo.revision))
                    .chain(stratum0.failed_repositories.iter().map(|failure| {
                        format!("{}: {}: Unavailable", stratum0.hostname, failure.name())
                    }))
            })
            .collect()
    }

    /// Get the status of the repositories across all servers.
    ///
    /// We return the worst status of all repositories.
    pub fn repository_status(&self) -> Status {
        self.repositories
            .iter()
            .map(|repo| repo.status)
            .max()
            .unwrap_or(Status::FAILED)
    }

    pub fn repositories(&self) -> &[RepositoryEnriched] {
        &self.repositories
    }

    pub(crate) fn build_condition_scope(&self) -> Scope<'static> {
        let mut scope = Scope::new();

        for (server_type, legacy_key) in [
            (ServerType::Stratum0, "stratum0_servers"),
            (ServerType::Stratum1, "stratum1_servers"),
            (ServerType::SyncServer, "sync_servers"),
        ] {
            let mut total = 0;

            for status in Status::iter() {
                let count = self
                    .servers
                    .iter()
                    .filter(|s| s.status == status && s.server_type == server_type)
                    .count() as i64;
                let key = format!(
                    "{}_{}",
                    server_type.to_label(),
                    status.as_ref().to_lowercase()
                );
                if status == Status::OK {
                    scope.push(legacy_key, count);
                }
                total += count;
                scope.push(key, count);
            }

            scope.push(format!("{}_total", server_type.to_label()), total);
        }

        scope.push("repos_total", self.repositories.len() as i64);

        let not_ok_repos = self
            .repositories
            .iter()
            .filter(|r| r.status != Status::OK)
            .count() as i64;

        scope.push("repos_out_of_sync", not_ok_repos);

        scope
    }
}

/// Build one index for health, replication grace and the public summaries.
/// Each repository uses the first successful origin in configured order.
/// Without an origin, the two peer extremes determine the worst divergence.
#[derive(Default)]
struct RepositoryFacts<'a> {
    origin: Option<&'a PopulatedRepositoryOrReplica>,
    peers: Option<(u64, u64)>,
    oldest_replica: Option<i64>,
    first_size: Option<u64>,
    status: Option<Status>,
}

fn repository_facts(servers: &[ScrapedServer]) -> BTreeMap<&str, RepositoryFacts<'_>> {
    let mut result = BTreeMap::<&str, RepositoryFacts>::new();
    for server in servers
        .iter()
        .filter_map(ScrapedServer::as_populated_server)
    {
        for failure in &server.failed_repositories {
            result.entry(failure.name()).or_default().status = Some(Status::FAILED);
        }
        for repo in &server.repositories {
            let facts = result.entry(&repo.name).or_default();
            facts.first_size.get_or_insert(repo.manifest.b);
            match server.server_type {
                ServerType::Stratum0 => {
                    facts.origin.get_or_insert(repo);
                }
                ServerType::Stratum1 => {
                    let revision = repo.revision();
                    let (min, max) = facts.peers.unwrap_or((revision, revision));
                    facts.peers = Some((min.min(revision), max.max(revision)));
                    if let Some(time) = repo.manifest.t {
                        facts.oldest_replica = Some(facts.oldest_replica.unwrap_or(time).min(time));
                    }
                }
                ServerType::SyncServer => {}
            }
        }
    }
    result
}

impl RepositoryFacts<'_> {
    fn revision_status(&self, revision: u64) -> Status {
        let difference = match (self.origin, self.peers) {
            (Some(origin), _) => revision.abs_diff(origin.revision()),
            (None, Some((min, max))) => revision.abs_diff(min).max(revision.abs_diff(max)),
            (None, None) => 0,
        };
        match difference {
            0 => Status::OK,
            1 => Status::WARNING,
            _ => Status::FAILED,
        }
    }

    fn summary(self, name: &str) -> RepositoryEnriched {
        let manifest = self.origin.map(|repo| &repo.manifest);
        let timestamp = manifest.and_then(|m| m.t);
        RepositoryEnriched {
            name: name.to_owned(),
            status: self.status.unwrap_or(Status::FAILED),
            stratum0_revision: manifest.map(|m| m.s),
            stratum0_timestamp: timestamp,
            stratum1_min_revision: self.peers.map(|(min, _)| min),
            stratum1_max_revision: self.peers.map(|(_, max)| max),
            divergence: self.peers.map(|(min, max)| max - min),
            sync_lag_seconds: timestamp
                .zip(self.oldest_replica)
                .map(|(published, replica)| (published - replica).max(0)),
            catalogue_size_bytes: manifest.map(|m| m.b).or(self.first_size),
            ttl_seconds: manifest.map(|m| i64::from(m.d)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use super::*;
    use yare::parameterized;

    use crate::observations::Hostname;
    use crate::rules::{Condition, Rule, Rules, GROUPS};

    fn evaluate(
        manager: &StatusManager,
        conditions: &[Condition],
    ) -> anyhow::Result<crate::Health> {
        let groups = GROUPS.map(|id| Rule {
            id: id.into(),
            description: String::new(),
            conditions: conditions.to_vec(),
        });
        Ok(Rules::compile(&groups)?.evaluate(manager))
    }

    #[test]
    fn missing_stratum0_repository_uses_peer_revisions_without_signed_overflow() {
        use crate::observations::ServerIdentity;
        let repo = |revision| {
            PopulatedRepositoryOrReplica::new(
                "repo.test".into(),
                Manifest::new(revision, None, 1, 60).unwrap(),
            )
            .unwrap()
        };
        let server = |host: &str, kind, repos, failures| {
            ScrapedServer::populated(
                ServerIdentity::new(host.parse().unwrap(), kind, ServerBackendType::CVMFS),
                ServerBackendType::CVMFS,
                repos,
                failures,
                serde_json::json!({}),
                false,
            )
            .unwrap()
        };
        let servers = vec![
            server(
                "s0.test",
                ServerType::Stratum0,
                vec![],
                vec![RepositoryFailure::new("repo.test".into(), "unavailable".into()).unwrap()],
            ),
            server(
                "s1.test",
                ServerType::Stratum1,
                vec![repo(u64::MAX)],
                vec![],
            ),
            server("s2.test", ServerType::Stratum1, vec![repo(0)], vec![]),
        ];
        assert_eq!(
            Status::get_repo_revision_status(&repo(u64::MAX), &servers),
            Status::FAILED
        );
        assert_eq!(
            Status::get_repo_revision_status(&repo(0), &servers),
            Status::FAILED
        );
    }

    fn create_status_manager() -> StatusManager {
        let servers = vec![
            Server {
                server_type: ServerType::Stratum0,
                backend_type: ServerBackendType::CVMFS,
                backend_detected: Some(ServerBackendType::CVMFS),
                hostname: Hostname::from_str("stratum0.example.com").unwrap(),
                repositories: vec![],
                failed_repositories: Vec::new(),
                status: Status::OK,
                metadata: None,
                geoapi_status: GeoapiStatus::Unavailable,
            },
            Server {
                server_type: ServerType::Stratum0,
                backend_type: ServerBackendType::CVMFS,
                backend_detected: Some(ServerBackendType::CVMFS),
                hostname: Hostname::from_str("stratum0-maintenance.example.com").unwrap(),
                repositories: vec![],
                failed_repositories: Vec::new(),
                status: Status::MAINTENANCE,
                metadata: None,
                geoapi_status: GeoapiStatus::Unavailable,
            },
            Server {
                server_type: ServerType::Stratum1,
                backend_type: ServerBackendType::AutoDetect,
                backend_detected: Some(ServerBackendType::CVMFS),
                hostname: Hostname::from_str("stratum1-auto-cvmfs-degraded.example.com").unwrap(),
                repositories: vec![],
                failed_repositories: Vec::new(),
                status: Status::DEGRADED,
                metadata: None,
                geoapi_status: GeoapiStatus::Unavailable,
            },
            Server {
                server_type: ServerType::Stratum1,
                backend_type: ServerBackendType::CVMFS,
                backend_detected: Some(ServerBackendType::CVMFS),
                hostname: Hostname::from_str("stratum1-cvmfs-cvmfs-ok.example.com").unwrap(),
                repositories: vec![],
                failed_repositories: Vec::new(),
                status: Status::OK,
                metadata: None,
                geoapi_status: GeoapiStatus::Unavailable,
            },
            Server {
                server_type: ServerType::SyncServer,
                backend_type: ServerBackendType::CVMFS,
                backend_detected: Some(ServerBackendType::CVMFS),
                hostname: Hostname::from_str("syncserver.example.com").unwrap(),
                repositories: vec![],
                failed_repositories: Vec::new(),
                status: Status::OK,
                metadata: None,
                geoapi_status: GeoapiStatus::Unavailable,
            },
        ];

        StatusManager {
            servers,
            repositories: Vec::new(),
        }
    }

    fn create_conditions_overall_legacy() -> Vec<Condition> {
        vec![
            Condition {
                when: "stratum0_servers >= 1 && stratum1_servers >= 2".to_string(),
                status: Status::OK,
            },
            Condition {
                when: "stratum0_servers >= 1 && stratum1_servers >= 1".to_string(),
                status: Status::DEGRADED,
            },
            Condition {
                when: "stratum0_servers >= 1".to_string(),
                status: Status::WARNING,
            },
        ]
    }

    fn create_conditions_overall_new() -> Vec<Condition> {
        vec![
            Condition {
                when: "stratum0_ok >= 1 && stratum1_ok >= 2".to_string(),
                status: Status::OK,
            },
            Condition {
                when: "stratum0_ok >= 1 && stratum1_ok >= 1".to_string(),
                status: Status::DEGRADED,
            },
            Condition {
                when: "stratum0_ok >= 1".to_string(),
                status: Status::WARNING,
            },
        ]
    }

    #[test]
    fn test_status_ordering() {
        assert!(Status::OK < Status::DEGRADED);
        assert!(Status::DEGRADED < Status::WARNING);
        assert!(Status::WARNING < Status::FAILED);
        assert!(Status::FAILED < Status::MAINTENANCE);
    }

    #[test]
    fn test_conditions_overall_legacy() {
        let status_manager = create_status_manager();
        let conditions = create_conditions_overall_legacy();
        let overall_status = evaluate(&status_manager, &conditions).unwrap().overall;
        assert_eq!(overall_status, Status::DEGRADED);
    }

    #[test]
    fn test_conditions_overall_new() {
        let status_manager = create_status_manager();
        let conditions = create_conditions_overall_new();
        let overall_status = evaluate(&status_manager, &conditions).unwrap().overall;
        assert_eq!(overall_status, Status::DEGRADED);
    }

    #[test]
    fn example_stratum1_thresholds_count_only_healthy_servers() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../../../config.json")).unwrap();
        let groups: Vec<Rule> = serde_json::from_value(config["rules"].clone()).unwrap();
        let rules = Rules::compile(&groups).unwrap();
        let mut manager = create_status_manager();
        for (healthy, expected) in [(0, Status::FAILED), (1, Status::WARNING), (2, Status::OK)] {
            for (index, server) in manager
                .servers
                .iter_mut()
                .filter(|server| server.server_type == ServerType::Stratum1)
                .enumerate()
            {
                server.status = if index < healthy {
                    Status::OK
                } else {
                    Status::DEGRADED
                };
            }
            assert_eq!(rules.evaluate(&manager).stratum1, expected);
        }
    }

    #[test]
    fn runtime_error_stops_the_group_before_a_healthy_fallback() {
        let manager = create_status_manager();
        let conditions = [
            Condition {
                when: "10 / (stratum1_total - 2) > 3".into(),
                status: Status::WARNING,
            },
            Condition {
                when: "true".into(),
                status: Status::OK,
            },
        ];
        assert_eq!(
            evaluate(&manager, &conditions).unwrap().overall,
            Status::FAILED
        );
    }

    #[test]
    fn test_stratum1_conditions_can_use_detailed_variables() {
        let status_manager = create_status_manager();
        let conditions = vec![
            Condition {
                when: "stratum1_degraded == 1 && stratum1_total == 2".to_string(),
                status: Status::DEGRADED,
            },
            Condition {
                when: "stratum1_ok == 1".to_string(),
                status: Status::OK,
            },
        ];

        assert_eq!(
            evaluate(&status_manager, &conditions).unwrap().stratum1,
            Status::DEGRADED
        );
    }

    #[test]
    fn test_stratum0_conditions_can_use_legacy_and_detailed_variables() {
        let status_manager = create_status_manager();
        let conditions = vec![Condition {
            when: "stratum0_servers == 1 && stratum0_maintenance == 1 && stratum0_total == 2"
                .to_string(),
            status: Status::WARNING,
        }];

        assert_eq!(
            evaluate(&status_manager, &conditions).unwrap().stratum0,
            Status::WARNING
        );
    }

    #[test]
    fn test_syncserver_conditions_can_use_detailed_variables() {
        let status_manager = create_status_manager();
        let conditions = vec![Condition {
            when: "syncserver_ok == 1 && syncserver_total == 1".to_string(),
            status: Status::OK,
        }];

        assert_eq!(
            evaluate(&status_manager, &conditions).unwrap().syncservers,
            Status::OK
        );
    }

    #[test]
    fn test_conditions_invalid_key_is_rejected() {
        let status_manager = create_status_manager();
        let conditions = vec![
            Condition {
                when: "invalid_key >= 1".to_string(),
                status: Status::OK,
            },
            Condition {
                when: "stratum0_ok <= 1".to_string(),
                status: Status::DEGRADED,
            },
        ];
        assert!(evaluate(&status_manager, &conditions).is_err());
    }

    #[parameterized(
        stratum0 = { "stratum0", 2 },
        stratum1 = { "stratum1", 2 },
        syncserver = { "syncserver", 1 }

    )]
    fn test_conditions_totals_equals_all_others(server_type: &str, count: usize) {
        let status_manager = create_status_manager();

        let when = format!(
            "{server_type}_ok + {server_type}_degraded + {server_type}_warning + {server_type}_failed + {server_type}_maintenance == {server_type}_total",
        );

        let conditions = vec![Condition {
            when,
            status: Status::OK,
        }];
        let overall_status = evaluate(&status_manager, &conditions).unwrap().overall;
        assert_eq!(overall_status, Status::OK);

        let when = format!("{count} == {server_type}_total",);
        let conditions = vec![Condition {
            when,
            status: Status::OK,
        }];
        let overall_status = evaluate(&status_manager, &conditions).unwrap().overall;
        assert_eq!(overall_status, Status::OK);
    }
}
