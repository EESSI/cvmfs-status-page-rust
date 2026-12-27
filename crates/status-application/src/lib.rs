//! Collection and generation use cases. Storage and renderer adapters are injected.
pub mod config;
pub mod publication;
use anyhow::{Context, Result};
use futures::future::BoxFuture;
use jiff::Timestamp;
use status_domain::observations::ScrapedServer;
use status_domain::{
    derived::{self, DerivedMetrics},
    history::Snapshot,
    models::{DiskUsagePoint, StatusManager},
    Health,
};
use status_storage::{
    HistoryRequest, HistoryResult, PublicBundle, PublicPath, ReplicationRequest, Storage,
};
use std::{sync::Arc, time::Duration};

#[derive(Debug, Clone)]
pub struct ExternalSnapshot {
    pub source: String,
    pub fetched_at: Timestamp,
    pub stratum1_disk_usage: Vec<DiskUsagePoint>,
}
/// A complete batch of domain observations and optional external measurements.
pub struct Observations {
    servers: Vec<ScrapedServer>,
    external: Option<ExternalSnapshot>,
}
impl Observations {
    pub fn new(servers: Vec<ScrapedServer>, external: Option<ExternalSnapshot>) -> Result<Self> {
        Ok(Self { servers, external })
    }
}
pub trait Source: Send + Sync {
    fn collect(&self, deadline: Duration) -> BoxFuture<'_, Result<Observations>>;
}
pub trait Renderer: Send + Sync {
    fn render(&self, evaluation: &Evaluation, compatibility: &str) -> Result<PublicBundle>;
}
#[derive(Clone, Debug, serde::Serialize)]
pub struct OutputPaths {
    html: PublicPath,
    json: PublicPath,
    trends_html: PublicPath,
    trends_json: PublicPath,
    metrics: bool,
}
impl OutputPaths {
    pub fn new(
        html: String,
        json: String,
        trends_html: String,
        trends_json: String,
        metrics: bool,
    ) -> Result<Self> {
        let paths = Self {
            html: PublicPath::new(html)?,
            json: PublicPath::new(json)?,
            trends_html: PublicPath::new(trends_html)?,
            trends_json: PublicPath::new(trends_json)?,
            metrics,
        };
        let names = [
            paths.html(),
            paths.json(),
            paths.trends_html(),
            paths.trends_json(),
            "history.json",
            "history-summary.json",
            "metrics",
        ];
        for (i, a) in names.iter().enumerate() {
            for b in &names[i + 1..] {
                anyhow::ensure!(
                    a != b && !a.starts_with(&format!("{b}/")) && !b.starts_with(&format!("{a}/")),
                    "conflicting public paths {a} and {b}"
                );
            }
        }
        Ok(paths)
    }
    pub fn html(&self) -> &str {
        self.html.as_str()
    }
    pub fn json(&self) -> &str {
        self.json.as_str()
    }
    pub fn trends_html(&self) -> &str {
        self.trends_html.as_str()
    }
    pub fn trends_json(&self) -> &str {
        self.trends_json.as_str()
    }
    pub fn metrics(&self) -> bool {
        self.metrics
    }
}
impl Default for OutputPaths {
    fn default() -> Self {
        Self::new(
            "index.html".into(),
            "status.json".into(),
            "trends.html".into(),
            "trends.json".into(),
            false,
        )
        .unwrap()
    }
}
pub struct Evaluation {
    config: config::ConfigManager,
    manager: StatusManager,
    health: Health,
    history: Option<HistoryResult>,
    derived: Option<DerivedMetrics>,
    external: Option<ExternalSnapshot>,
    run_start: Timestamp,
    evaluated_at: Timestamp,
    warnings: Vec<String>,
    storage_degraded: bool,
}
impl Evaluation {
    pub fn config(&self) -> &config::ConfigManager {
        &self.config
    }
    pub fn manager(&self) -> &StatusManager {
        &self.manager
    }
    pub fn health(&self) -> &Health {
        &self.health
    }
    pub fn history(&self) -> Option<&HistoryResult> {
        self.history.as_ref()
    }
    pub fn derived(&self) -> Option<&DerivedMetrics> {
        self.derived.as_ref()
    }
    pub fn external(&self) -> Option<&ExternalSnapshot> {
        self.external.as_ref()
    }
    pub fn run_start(&self) -> Timestamp {
        self.run_start
    }
    pub fn evaluated_at(&self) -> Timestamp {
        self.evaluated_at
    }
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }
}
/// Record observed facts before invoking any renderer.
pub fn evaluate(
    config: &config::ConfigManager,
    storage: &Storage,
    observations: Observations,
    run_start: Timestamp,
    now: Timestamp,
) -> Result<Evaluation> {
    let cfg = config.config();
    let mut warnings = vec![];
    let mut storage_degraded = false;
    let manager = if cfg.replication_grace_seconds > 0 {
        let with_grace = || -> Result<StatusManager> {
            let mut tracker = storage.load_replication(ReplicationRequest::new(
                cfg.replication_grace_seconds,
                now.as_second(),
            ))?;
            let manager = StatusManager::new(&observations.servers, Some(&mut tracker));
            storage.save_replication(&tracker)?;
            Ok(manager)
        };
        match with_grace() {
            Ok(manager) => manager,
            Err(err) => {
                storage_degraded = true;
                warnings.push(format!(
                    "replication grace unavailable; using immediate checks: {err:#}"
                ));
                StatusManager::new(&observations.servers, None)
            }
        }
    } else {
        StatusManager::new(&observations.servers, None)
    };
    let health = config.health(&manager);
    let history = if cfg.history.enabled {
        let point = observations
            .external
            .as_ref()
            .and_then(|s| s.stratum1_disk_usage.last().copied());
        let mut sample = Snapshot::from_current_state(&health, &manager, run_start, now, point);
        sample.freeze_serving(&config.expected_repositories());
        // Daily bars, uptime/incident statistics and disk trends use independent windows.
        let trend_days = match &cfg.external_metrics {
            Some(config::ExternalMetricsConfig::Grafana(g)) => {
                g.stratum1_disk_usage.range_weeks * 7
            }
            None => 0,
        };
        match storage.record_history(HistoryRequest::new(
            sample,
            now,
            cfg.history.bucket_window_days.max(90).max(trend_days),
        )) {
            Ok(history) => {
                if let Some(h) = &history {
                    storage_degraded |= !h.warnings().is_empty();
                    warnings.extend_from_slice(h.warnings());
                }
                history
            }
            Err(err) => {
                storage_degraded = true;
                warnings.push(format!("history unavailable: {err}"));
                None
            }
        }
    } else {
        None
    };
    let derived = history
        .as_ref()
        .map(|h| derived::derive(h.view(), now, cfg.history.bucket_window_days));
    for warning in &warnings {
        log::warn!("{warning}");
    }
    Ok(Evaluation {
        config: config.clone(),
        manager,
        health,
        history,
        derived,
        external: observations.external,
        run_start,
        evaluated_at: now,
        warnings,
        storage_degraded,
    })
}
#[derive(Clone)]
pub struct Generator {
    config: config::ConfigManager,
    storage: Storage,
    source: Arc<dyn Source>,
    renderer: Arc<dyn Renderer>,
    compatibility: String,
}
pub struct Generation {
    bundle: PublicBundle,
    warnings: Vec<String>,
    storage_degraded: bool,
}
impl Generation {
    /// Whether a persistence error or quarantined record affected this publication.
    pub fn storage_degraded(&self) -> bool {
        self.storage_degraded
    }
    pub fn into_parts(self) -> (PublicBundle, Vec<String>) {
        (self.bundle, self.warnings)
    }
}
impl Generator {
    pub fn new(
        config: config::ConfigManager,
        storage: Storage,
        source: Arc<dyn Source>,
        renderer: Arc<dyn Renderer>,
        compatibility: String,
    ) -> Self {
        Self {
            config,
            storage,
            source,
            renderer,
            compatibility,
        }
    }
    pub fn recover(&self) -> Result<Option<PublicBundle>> {
        Ok(self.storage.recover(&self.compatibility)?)
    }
    pub async fn generate(&self, deadline: Duration) -> Result<Generation> {
        let run_start = Timestamp::now();
        let observations = self.source.collect(deadline).await?;
        self.generate_observed(observations, run_start).await
    }
    /// Embedding entry point for callers that already own collection.
    pub async fn generate_observed(
        &self,
        observations: Observations,
        run_start: Timestamp,
    ) -> Result<Generation> {
        let generator = self.clone();
        tokio::task::spawn_blocking(move || {
            let evaluation = evaluate(
                &generator.config,
                &generator.storage,
                observations,
                run_start,
                Timestamp::now(),
            )?;
            let bundle = generator
                .renderer
                .render(&evaluation, &generator.compatibility)?;
            generator.storage.commit(&bundle)?;
            Ok(Generation {
                bundle,
                warnings: evaluation.warnings,
                storage_degraded: evaluation.storage_degraded,
            })
        })
        .await
        .context("generation worker panicked")?
    }
}
