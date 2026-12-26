//! CVMFS and Grafana network adapters. No persistence or rendering occurs here.
mod external;
use anyhow::{Context, Result};
use cvmfs_server_scraper::{
    GeoapiOutcome, OptionalFetch, RequestTimeout, ScrapeOptions, ScrapedServer, Scraper,
    ScraperCommon, ValidatedAndReady,
};
pub use external::validate as validate_external_metrics;
use futures::{future::BoxFuture, FutureExt};
use status_application::{config::ConfigManager, Observations, Source};
use status_domain::observations as domain;
use std::{sync::Arc, time::Duration};

#[derive(Clone)]
pub struct NetworkSource {
    config: ConfigManager,
    scraper: Option<Arc<Scraper<ValidatedAndReady>>>,
    redact_metadata: bool,
}

impl NetworkSource {
    /// Validate once at startup. All deadlines share the same client and request budget.
    pub fn new(config: &ConfigManager, redact_metadata: bool) -> Result<Self> {
        let servers = &config.config().servers;
        let scraper = if servers.is_empty() {
            None
        } else {
            let options =
                ScrapeOptions::default().with_selection(config.repository_selection().clone());
            Some(Arc::new(
                Scraper::new()
                    .options(options)
                    .with_servers(servers.iter().map(|s| s.scraper_server().clone()).collect())
                    .validate()?,
            ))
        };
        Ok(Self {
            config: config.clone(),
            scraper,
            redact_metadata,
        })
    }
}
impl Source for NetworkSource {
    fn collect(&self, deadline: Duration) -> BoxFuture<'_, Result<Observations>> {
        async move {
            let config = self.config.config();
            let timeout = RequestTimeout::new(deadline)?;
            let servers = async {
                match &self.scraper {
                    // Completed repositories survive a per-server timeout.
                    Some(scraper) => scraper.scrape_with_server_timeout(timeout).await,
                    None => Vec::new(),
                }
            };
            let external = async {
                let cfg = config.external_metrics.as_ref()?;
                match tokio::time::timeout(deadline, external::fetch(cfg)).await {
                    Ok(Ok(snapshot)) => Some(snapshot),
                    Ok(Err(err)) => {
                        log::warn!("external metrics unavailable: {err}");
                        None
                    }
                    Err(_) => {
                        log::warn!("external metrics deadline exceeded");
                        None
                    }
                }
            };
            let (servers, external) = tokio::join!(servers, external);
            Observations::new(observations(servers, self.redact_metadata)?, external)
        }
        .boxed()
    }
}

/// Convert each repository independently so invalid facts do not discard successes.
fn observations(
    servers: Vec<ScrapedServer>,
    redact_metadata: bool,
) -> Result<Vec<domain::ScrapedServer>> {
    servers
        .into_iter()
        .map(|server| match server {
            ScrapedServer::Failed(server) => {
                log::warn!(
                    "collection failed for {}: {}",
                    server.hostname(),
                    server.error()
                );
                Ok(domain::ScrapedServer::failed(identity(server.server())?))
            }
            ScrapedServer::Collected(server) => {
                let mut repos = Vec::new();
                let mut failures = server
                    .failed_repositories()
                    .iter()
                    .map(|failure| {
                        domain::RepositoryFailure::new(
                            failure.name().to_string(),
                            failure.error().to_string(),
                        )
                    })
                    .collect::<Result<Vec<_>>>()?;
                for repo in server.repositories() {
                    let convert = || -> Result<_> {
                        let timestamp = repo
                            .published_at_seconds()
                            .context("invalid publication timestamp")?;
                        domain::PopulatedRepositoryOrReplica::new(
                            repo.name().to_string(),
                            domain::Manifest::new(
                                repo.revision().get(),
                                timestamp,
                                repo.catalog_size().get(),
                                repo.ttl().get(),
                            )?,
                        )
                    };
                    match convert() {
                        Ok(repo) => repos.push(repo),
                        Err(error) => failures.push(domain::RepositoryFailure::new(
                            repo.name().to_string(),
                            format!("{error:#}"),
                        )?),
                    }
                }
                failures.sort_unstable_by(|a, b| a.name().cmp(b.name()));
                for failure in &failures {
                    log::warn!(
                        "{} / {}: {}",
                        server.hostname(),
                        failure.name(),
                        failure.error()
                    );
                }
                if let OptionalFetch::Failed(error) = server.contact() {
                    log::warn!("{} contact metadata: {error}", server.hostname());
                }
                if let GeoapiOutcome::Failed(error) = server.geoapi() {
                    log::warn!("{} GeoAPI: {error}", server.hostname());
                }
                domain::ScrapedServer::populated(
                    identity(server.server())?,
                    if server.backend().is_s3() {
                        domain::ServerBackendType::S3
                    } else {
                        domain::ServerBackendType::CVMFS
                    },
                    repos,
                    failures,
                    serde_json::to_value(if redact_metadata {
                        server.public_metadata()
                    } else {
                        server.combined_metadata()
                    })?,
                    matches!(server.geoapi(), GeoapiOutcome::Available(_)),
                )
            }
        })
        .collect()
}

fn identity(server: &cvmfs_server_scraper::Server) -> Result<domain::ServerIdentity> {
    use cvmfs_server_scraper::ServerType as Raw;
    let kind = match server.server_type() {
        Raw::Stratum0 => domain::ServerType::Stratum0,
        Raw::Stratum1 => domain::ServerType::Stratum1,
        Raw::SyncServer => domain::ServerType::SyncServer,
    };
    Ok(domain::ServerIdentity::new(
        server.hostname().parse()?,
        kind,
        backend(server.backend_type()),
    ))
}
fn backend(raw: cvmfs_server_scraper::ServerBackendType) -> domain::ServerBackendType {
    use cvmfs_server_scraper::ServerBackendType as Raw;
    match raw {
        Raw::CVMFS => domain::ServerBackendType::CVMFS,
        Raw::S3 => domain::ServerBackendType::S3,
        Raw::AutoDetect => domain::ServerBackendType::AutoDetect,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn source_clones_reuse_the_validated_scraper() {
        let config = serde_json::from_str(include_str!("../../../config.json")).unwrap();
        let config = ConfigManager::try_from_config(config).unwrap();
        let source = NetworkSource::new(&config, false).unwrap();
        let clone = source.clone();
        assert!(Arc::ptr_eq(
            source.scraper.as_ref().unwrap(),
            clone.scraper.as_ref().unwrap()
        ));
    }
}
