//! Backend-neutral persistence contract. All operations are blocking.
//!
//! A configured store owns its writable locations exclusively. Replication saves
//! are durable before returning; loading never renews observed deadlines. History
//! records facts independently of publication, and maintenance is restartable.
//! Commit returns only after a complete bundle is durable. Recovery returns only
//! compatible committed bundles, including the previous commit after corruption.
//! There is deliberately no transaction spanning collection and publication.
use jiff::Timestamp;
use status_domain::{
    history::{HistoryView, Snapshot},
    replication::ReplicationTracker,
};
use std::sync::Arc;

pub use status_publication::{digest, Artifact, PublicBundle, PublicPath, Result, StorageError};
#[derive(Clone)]
pub struct Storage(Arc<dyn Backend>);
impl Storage {
    pub fn new(backend: impl Backend + 'static) -> Self {
        Self(Arc::new(backend))
    }
    /// Restore publication deadlines for repository revisions.
    ///
    /// # Errors
    /// The saved state cannot be read or validated.
    pub fn load_replication(&self, request: ReplicationRequest) -> Result<ReplicationTracker> {
        self.0.load_replication(request)
    }
    /// Persist the latest replication observations.
    ///
    /// # Errors
    /// The observations could not be committed durably.
    pub fn save_replication(&self, tracker: &ReplicationTracker) -> Result<()> {
        self.0.save_replication(tracker)
    }
    /// Record a sample and return its history window, or `None` when disabled.
    ///
    /// # Errors
    /// Appending or maintaining history failed. An appended sample may already be durable.
    pub fn record_history(&self, request: HistoryRequest) -> Result<Option<HistoryResult>> {
        self.0.record_history(request)
    }
    /// Publish a complete bundle durably.
    ///
    /// # Errors
    /// The publication could not be committed.
    pub fn commit(&self, bundle: &PublicBundle) -> Result<()> {
        self.0.commit(bundle)
    }
    /// Find the latest intact compatible publication.
    ///
    /// # Errors
    /// The backend could not complete recovery.
    pub fn recover(&self, compatibility: &str) -> Result<Option<PublicBundle>> {
        self.0.recover(compatibility)
    }
}
/// Each production adapter implements the complete persistence contract.
pub trait Backend: Send + Sync {
    /// See [`Storage::load_replication`].
    ///
    /// # Errors
    /// The saved state cannot be read or validated.
    fn load_replication(&self, request: ReplicationRequest) -> Result<ReplicationTracker>;
    /// See [`Storage::save_replication`].
    ///
    /// # Errors
    /// The observations could not be committed durably.
    fn save_replication(&self, tracker: &ReplicationTracker) -> Result<()>;
    /// See [`Storage::record_history`].
    ///
    /// # Errors
    /// Appending or maintaining history failed. An appended sample may already be durable.
    fn record_history(&self, request: HistoryRequest) -> Result<Option<HistoryResult>>;
    /// See [`Storage::commit`].
    ///
    /// # Errors
    /// The publication could not be committed.
    fn commit(&self, bundle: &PublicBundle) -> Result<()>;
    /// See [`Storage::recover`].
    ///
    /// # Errors
    /// The backend could not complete recovery.
    fn recover(&self, compatibility: &str) -> Result<Option<PublicBundle>>;
}
#[derive(Clone, Copy)]
pub struct ReplicationRequest {
    grace_seconds: u64,
    now: i64,
}
impl ReplicationRequest {
    #[must_use]
    pub fn new(grace_seconds: u64, now: i64) -> Self {
        Self { grace_seconds, now }
    }
    #[must_use]
    pub fn grace_seconds(self) -> u64 {
        self.grace_seconds
    }
    #[must_use]
    pub fn now(self) -> i64 {
        self.now
    }
}
pub struct HistoryRequest {
    sample: Snapshot,
    now: Timestamp,
    days: u32,
}
impl HistoryRequest {
    #[must_use]
    pub fn new(sample: Snapshot, now: Timestamp, days: u32) -> Self {
        Self { sample, now, days }
    }
    #[must_use]
    pub fn sample(&self) -> &Snapshot {
        &self.sample
    }
    #[must_use]
    pub fn now(&self) -> Timestamp {
        self.now
    }
    /// Minimum lookback requested for metrics, bars and external data.
    #[must_use]
    pub fn days(&self) -> u32 {
        self.days
    }
}
pub struct HistoryResult {
    view: HistoryView,
    counts: (usize, usize),
    warnings: Vec<String>,
}
impl HistoryResult {
    #[must_use]
    pub fn new(view: HistoryView, counts: (usize, usize), warnings: Vec<String>) -> Self {
        Self {
            view,
            counts,
            warnings,
        }
    }
    #[must_use]
    pub fn view(&self) -> &HistoryView {
        &self.view
    }
    /// Total retained raw observations and daily rollups, including earlier days outside the view.
    #[must_use]
    pub fn counts(&self) -> (usize, usize) {
        self.counts
    }
    #[must_use]
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }
}

/// Shared behavioral suite for every production backend. Test fixtures supply a
/// configured complete store with history enabled and can reopen it after drop.
pub mod contract_tests {
    use super::{
        Artifact, HistoryRequest, PublicBundle, PublicPath, ReplicationRequest, Snapshot, Storage,
        Timestamp,
    };
    use std::collections::BTreeMap;

    /// Exercise persistence and recovery after reopening the same store.
    ///
    /// # Panics
    /// Panics if the fixture fails to open or violates a storage guarantee.
    pub fn exercise(open: impl Fn() -> Storage) {
        let store = open();
        assert!(store.recover("contract").unwrap().is_none());
        let mut tracker = store
            .load_replication(ReplicationRequest::new(600, 1000))
            .unwrap();
        tracker.observe_stratum0("repo", 12);
        store.save_replication(&tracker).unwrap();
        let bundle = PublicBundle::new(
            "contract".into(),
            1000,
            BTreeMap::from([(
                PublicPath::new("index.html").unwrap(),
                Artifact::new("text/html", b"first".to_vec()).unwrap(),
            )]),
        )
        .unwrap();
        store.commit(&bundle).unwrap();
        assert!(store.recover("incompatible").unwrap().is_none());
        let sample = Snapshot {
            v: 1,
            t: 1000,
            run_duration_ms: 0,
            overall: status_domain::models::Status::FAILED,
            categories: BTreeMap::new(),
            servers: BTreeMap::new(),
            origin_overrides: BTreeMap::new(),
            ext: None,
        };
        let now = Timestamp::from_second(1000).unwrap();
        let history = store
            .record_history(HistoryRequest::new(sample, now, 90))
            .unwrap()
            .unwrap();
        assert_eq!(history.counts(), (1, 0));
        drop(store);
        let store = open();
        let tracker = store
            .load_replication(ReplicationRequest::new(600, 1600))
            .unwrap();
        assert!(tracker.grace_for("repo", 10, Some(12)).is_none());
        let recovered = store.recover("contract").unwrap().unwrap();
        assert_eq!(recovered.generated_at(), 1000);
        assert_eq!(recovered.get("index.html").unwrap().body(), b"first");
    }
}
