//! Filesystem adapter: exclusive ownership, legacy state formats and durable bundles.
mod bundle;
mod history;
mod replication;
use anyhow::{Context, Result};
use fs2::FileExt;
use history::{HistoryConfig, HistoryStore};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use status_domain::replication::ReplicationTracker;
use status_storage::{
    digest, Backend, HistoryRequest, HistoryResult, PublicBundle, ReplicationRequest, Storage,
    StorageError,
};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Component, Path, PathBuf},
    sync::Mutex,
};

const STAGING_SUFFIX_LENGTH: usize = 6;

#[derive(Debug, thiserror::Error)]
enum FileError {
    #[error("writer lock at {0}")]
    Locked(PathBuf),
    #[error(transparent)]
    Io(#[from] anyhow::Error),
}
impl From<FileError> for StorageError {
    fn from(err: FileError) -> Self {
        match err {
            FileError::Locked(path) => Self::Locked(path.display().to_string()),
            FileError::Io(err) => Self::Unavailable(format!("{err:#}")),
        }
    }
}
fn boundary<T>(value: Result<T>) -> status_storage::Result<T> {
    value.map_err(|e| FileError::Io(e).into())
}

pub struct HistoryOptions {
    directory: PathBuf,
    retention_raw: u32,
    retention_daily: u32,
    repositories: Vec<String>,
}
impl HistoryOptions {
    #[must_use]
    pub fn new(
        directory: PathBuf,
        retention_raw: u32,
        retention_daily: u32,
        repositories: Vec<String>,
    ) -> Self {
        Self {
            directory,
            retention_raw,
            retention_daily,
            repositories,
        }
    }
}
struct FileStore {
    root: PathBuf,
    history: std::result::Result<Option<HistoryConfig>, String>,
    _locks: Vec<File>,
    mutation: Mutex<()>,
}

/// Create an export directory if necessary and hold its writer lock until drop.
///
/// # Errors
/// Returns an error if the directory cannot be created or exclusively locked.
pub fn lock_directory(root: &Path) -> status_storage::Result<File> {
    boundary(create_directories(root))?;
    lock(root)
}

// A configured state root may itself live under a system alias such as /tmp.
// Check only the relative components the history setting adds to it.
fn history_directory(root: &Path, configured: &Path) -> Result<PathBuf> {
    let relative = if configured.is_absolute() {
        let Ok(suffix) = configured.strip_prefix(std::path::absolute(root)?) else {
            return Ok(configured.to_path_buf());
        };
        suffix
    } else {
        configured
    };
    let mut directory = root.to_path_buf();
    for component in relative.components() {
        let name = match component {
            Component::Normal(name) => name,
            Component::CurDir => continue,
            _ => anyhow::bail!("relative history.directory must stay inside the state directory"),
        };
        if directory == root {
            let reserved = [
                "generations",
                ".writer.lock",
                "committed.json",
                "previous-committed.json",
                "replication-state.json",
            ];
            anyhow::ensure!(
                !reserved
                    .iter()
                    .any(|entry| name.eq_ignore_ascii_case(std::ffi::OsStr::new(entry))),
                "history.directory overlaps reserved state"
            );
        }
        directory.push(name);
        reject_symlink(&directory)?;
    }
    Ok(directory)
}

fn reject_symlink(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Ok(meta) => anyhow::ensure!(
            !meta.is_symlink(),
            "symlink in state path {}",
            path.display()
        ),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
    }
    Ok(())
}

/// Open a private store. Relative history paths are resolved under the state root.
///
/// # Errors
/// Returns an error if the state directory is unavailable, a path is unsafe or another writer
/// holds either lock. Other history-specific failures surface on the first append.
pub fn open(root: &Path, history: Option<HistoryOptions>) -> status_storage::Result<Storage> {
    boundary(reject_symlink(&root.join("generations")))?;
    let history = history
        .map(|mut options| {
            options.directory = boundary(history_directory(root, &options.directory))?;
            Ok::<_, StorageError>(options)
        })
        .transpose()?;
    let mut locks = vec![lock_directory(root)?];
    let history = (|| -> status_storage::Result<Option<HistoryConfig>> {
        Ok(match history {
            Some(options) => {
                let directory = options.directory;
                boundary(create_directories(&directory))?;
                // A shared absolute history directory must also have one writer.
                if boundary(fs::canonicalize(&directory).map_err(Into::into))?
                    != boundary(fs::canonicalize(root).map_err(Into::into))?
                {
                    locks.push(lock(&directory)?);
                }
                Some(HistoryConfig {
                    directory,
                    retention_days_raw: options.retention_raw,
                    retention_days_daily: options.retention_daily,
                    expected_repositories: options.repositories,
                })
            }
            None => None,
        })
    })();
    let history = match history {
        Err(err @ StorageError::Locked(_)) => return Err(err),
        result => result.map_err(|err| err.to_string()),
    };
    Ok(Storage::new(FileStore {
        root: root.to_path_buf(),
        history,
        _locks: locks,
        mutation: Mutex::new(()),
    }))
}
// Both the lock and the raw observation log must have a single stable name.
fn check_private_file(path: &Path) -> Result<()> {
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(err.into()),
    };
    anyhow::ensure!(meta.is_file(), "expected regular file {}", path.display());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        anyhow::ensure!(
            meta.nlink() == 1,
            "refusing hard-linked file {}",
            path.display()
        );
    }
    Ok(())
}

fn lock(root: &Path) -> status_storage::Result<File> {
    let path = root.join(".writer.lock");
    boundary(check_private_file(&path))?;
    let file = boundary((|| {
        let mut options = OpenOptions::new();
        options.create(true).truncate(false).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        Ok(options.open(&path)?)
    })())?;
    file.try_lock_exclusive().map_err(|err| {
        if err.kind() == std::io::ErrorKind::WouldBlock {
            StorageError::from(FileError::Locked(path))
        } else {
            StorageError::from(FileError::Io(err.into()))
        }
    })?;
    Ok(file)
}
/// Persist newly created directory entries, including a new state root's entry
/// in its parent. Synchronizing files inside a directory alone is insufficient.
pub(crate) fn create_directories(path: &Path) -> Result<()> {
    let missing = path
        .ancestors()
        .take_while(|p| !p.as_os_str().is_empty() && !p.exists())
        .map(Path::to_path_buf)
        .collect::<Vec<_>>();
    fs::create_dir_all(path)?;
    for directory in missing {
        File::open(&directory)?.sync_all()?;
        let parent = directory
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        File::open(parent)?.sync_all()?;
    }
    Ok(())
}
pub(crate) fn atomic_write(path: &Path, contents: &[u8]) -> Result<()> {
    let parent = path.parent().context("missing parent")?;
    create_directories(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(contents)?;
    persist(tmp, path)
}

fn persist(tmp: tempfile::NamedTempFile, path: &Path) -> Result<()> {
    let parent = path.parent().context("missing parent")?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}
#[derive(Clone, Serialize, Deserialize)]
struct Generation {
    #[serde(default)]
    format: bundle::Format,
    directory: String,
    checksum: String,
}
#[derive(Default, Serialize, Deserialize)]
struct Manifest {
    current: Option<Generation>,
    previous: Option<Generation>,
}

// Cleanup must never remove an arbitrary tree named "generation-..." or
// ".staging-...". Verify both the writer's naming scheme and directory contents.
fn cleanup_generation(path: &Path, name: &str) -> Result<()> {
    let suffix = name.strip_prefix(".staging-").or_else(|| {
        let (time, suffix) = name.strip_prefix("generation-")?.split_once("-staging-")?;
        time.parse::<i64>().ok()?;
        Some(suffix)
    });
    if !suffix.is_some_and(|s| {
        s.len() == STAGING_SUFFIX_LENGTH && s.bytes().all(|b| b.is_ascii_alphanumeric())
    }) || !path.symlink_metadata()?.is_dir()
    {
        return Ok(());
    }
    let mut file = None;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if file.is_some()
            || !entry.file_type()?.is_file()
            || (entry.file_name() != "bundle.json" && entry.file_name() != "bundle.bin")
        {
            return Ok(());
        }
        file = Some(entry.path());
    }
    if let Some(file) = file {
        fs::remove_file(file)?;
    }
    fs::remove_dir(path)?;
    Ok(())
}

impl FileStore {
    // Only committed pointers are candidates. Never promote a staging directory.
    fn first_committed<T>(
        &self,
        mut accept: impl FnMut(&Generation, bytes::Bytes) -> Option<T>,
    ) -> Result<Option<T>> {
        for name in ["committed.json", "previous-committed.json"] {
            let data = match fs::read(self.root.join(name)) {
                Ok(data) => data,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            };
            let Ok(manifest) = serde_json::from_slice::<Manifest>(&data) else {
                log::warn!("invalid publication manifest {name}");
                continue;
            };
            for generation in [manifest.current, manifest.previous].into_iter().flatten() {
                if !generation.directory.starts_with("generation-")
                    || generation.directory.contains(['/', '\\', '.'])
                {
                    continue;
                }
                let path = self
                    .root
                    .join("generations")
                    .join(&generation.directory)
                    .join(generation.format.filename());
                let bytes = match fs::read(path) {
                    Ok(bytes) => bytes,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e.into()),
                };
                if digest(&bytes) == generation.checksum {
                    if let Some(value) = accept(&generation, bytes.into()) {
                        return Ok(Some(value));
                    }
                }
            }
        }
        Ok(None)
    }

    fn recover_inner(&self, compatibility: &str) -> Result<Option<PublicBundle>> {
        self.first_committed(|generation, bytes| {
            let bundle = bundle::decode(generation.format, bytes).ok()?;
            (bundle.compatibility() == compatibility).then_some(bundle)
        })
    }
    fn commit_inner(&self, bundle: &PublicBundle) -> Result<()> {
        let root = self.root.join("generations");
        reject_symlink(&root)?;
        create_directories(&root)?;
        // Verify the previous file before allocating its replacement. The v2
        // checksum covers both the validated writer index and every body.
        let previous = self.first_committed(|generation, bytes| {
            if matches!(generation.format, bundle::Format::Legacy) {
                bundle::decode(generation.format, bytes).ok()?;
            }
            Some(generation.clone())
        })?;
        let staging = tempfile::Builder::new()
            .prefix(".staging-")
            .rand_bytes(STAGING_SUFFIX_LENGTH)
            .tempdir_in(&root)?;
        let format = bundle::Format::Indexed;
        let bytes = bundle::encode(bundle)?;
        atomic_write(&staging.path().join(format.filename()), &bytes)?;
        let suffix = staging
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .replace('.', "");
        let directory = format!("generation-{}-{suffix}", Timestamp::now().as_microsecond());
        let generation = Generation {
            format,
            directory,
            checksum: digest(&bytes),
        };
        drop(bytes);
        fs::rename(staging.path(), root.join(&generation.directory))?;
        File::open(&root)?.sync_all()?;
        let backup = Manifest {
            current: previous.clone(),
            previous: None,
        };
        atomic_write(
            &self.root.join("previous-committed.json"),
            &serde_json::to_vec(&backup)?,
        )?;
        let manifest = Manifest {
            current: Some(generation.clone()),
            previous: previous.clone(),
        };
        atomic_write(
            &self.root.join("committed.json"),
            &serde_json::to_vec(&manifest)?,
        )?;
        // The commit point is durable. Cleanup is best effort and cannot undo it.
        if let Ok(entries) = fs::read_dir(&root) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name != generation.directory
                    && previous.as_ref().is_none_or(|p| name != p.directory)
                {
                    if let Err(err) = cleanup_generation(&entry.path(), &name) {
                        log::warn!("generation cleanup: {err}");
                    }
                }
            }
        }
        Ok(())
    }
}
impl Backend for FileStore {
    fn load_replication(
        &self,
        request: ReplicationRequest,
    ) -> status_storage::Result<ReplicationTracker> {
        boundary(replication::load(
            &self.root.join("replication-state.json"),
            request,
        ))
    }
    fn save_replication(&self, tracker: &ReplicationTracker) -> status_storage::Result<()> {
        let _guard = self
            .mutation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        boundary(atomic_write(
            &self.root.join("replication-state.json"),
            &boundary(replication::encode(tracker.state()))?,
        ))
    }
    fn record_history(
        &self,
        request: HistoryRequest,
    ) -> status_storage::Result<Option<HistoryResult>> {
        let cfg = match &self.history {
            Ok(Some(cfg)) => cfg,
            Ok(None) => return Ok(None),
            Err(message) => return Err(StorageError::Unavailable(message.clone())),
        };
        let _guard = self
            .mutation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        boundary((|| {
            let store = HistoryStore::open(cfg.clone())?;
            // Keep the observation even if later maintenance or publication
            // fails. A failed append or rotation must not present stale history.
            store.append(request.sample()).context("history append")?;
            let report = store
                .compact_and_rotate(request.now(), request.days())
                .context("history maintenance")?;
            let mut warnings = vec![];
            if report.invalid_lines != 0 {
                warnings.push(format!(
                    "history quarantined {} malformed records in rejected-*.jsonl",
                    report.invalid_lines
                ));
            }
            let view = report.view;
            if view.has_rolled_samples_90d(request.now()) {
                log::info!("Daily rollups contribute to 90-day uptime. Incident times and recovery metrics cover only retained raw observations.");
            }
            let counts = (view.raw_count, view.daily_count);
            Ok(Some(HistoryResult::new(view, counts, warnings)))
        })())
    }
    fn commit(&self, bundle: &PublicBundle) -> status_storage::Result<()> {
        let _guard = self
            .mutation
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        boundary(self.commit_inner(bundle))
    }
    fn recover(&self, compatibility: &str) -> status_storage::Result<Option<PublicBundle>> {
        boundary(self.recover_inner(compatibility))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_contract() {
        let dir = tempfile::tempdir().unwrap();
        status_storage::contract_tests::exercise(|| {
            open(
                dir.path(),
                Some(HistoryOptions::new("history".into(), 90, 90, vec![])),
            )
            .unwrap()
        });
    }
    #[test]
    fn exclusive_writer() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path(), None).unwrap();
        assert!(matches!(
            open(dir.path(), None),
            Err(StorageError::Locked(_))
        ));
        drop(store);
        assert!(open(dir.path(), None).is_ok());
    }

    #[test]
    fn private_state_conflicts_fail_before_history_creation() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "../outside",
            "history/../../outside",
            "generations/generation-123",
            "./previous-committed.json",
            "replication-state.json",
            ".writer.lock",
        ] {
            let state = dir.path().join("state");
            let history = HistoryOptions::new(name.into(), 30, 90, vec![]);
            assert!(open(&state, Some(history)).is_err(), "{name}");
            assert!(!state.exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn state_subtrees_cannot_redirect_writes_to_another_store() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), dir.path().join("link")).unwrap();
        let history = HistoryOptions::new("link/nested".into(), 30, 90, vec![]);
        assert!(open(dir.path(), Some(history)).is_err());
        assert!(!outside.path().join("nested").exists());
        symlink(outside.path(), dir.path().join("generations")).unwrap();
        assert!(open(dir.path(), None).is_err());
        symlink(outside.path().join("lock"), dir.path().join(".writer.lock")).unwrap();
        assert!(lock_directory(dir.path()).is_err());
        assert!(!outside.path().join("lock").exists());
    }

    #[test]
    fn history_warnings_cover_quarantine_but_exclude_routine_rotation() {
        let dir = tempfile::tempdir().unwrap();
        let history = HistoryOptions::new("history".into(), 0, 90, vec![]);
        let store = open(dir.path(), Some(history)).unwrap();
        let sample: status_domain::history::Snapshot = serde_json::from_value(serde_json::json!({
            "v":1, "t":1_700_000_000, "run_duration_ms":1, "overall":"OK",
            "categories":{}, "servers":{"host":{"type":"stratum1", "s":"FAILED", "repos":{}}}
        }))
        .unwrap();
        let path = dir.path().join("history/snapshots.jsonl");
        fs::write(
            &path,
            format!("{}\ntruncated", serde_json::to_string(&sample).unwrap()),
        )
        .unwrap();
        let mut current = sample;
        current.t += status_domain::history::DAY;
        let now = Timestamp::from_second(current.t).unwrap();
        let result = store
            .record_history(HistoryRequest::new(current, now, 7))
            .unwrap()
            .unwrap();
        assert_eq!(result.counts(), (1, 1));
        assert!(result
            .warnings()
            .iter()
            .any(|msg| msg.contains("quarantined 1")));
        assert_eq!(result.warnings().len(), 1);
        assert!(result.view().has_rolled_samples_90d(now));
    }

    #[test]
    fn shared_history_has_exclusive_writer() {
        let dir = tempfile::tempdir().unwrap();
        let history = dir.path().join("history");
        let _store = open(
            &dir.path().join("a"),
            Some(HistoryOptions::new(history.clone(), 90, 90, vec![])),
        )
        .unwrap();
        assert!(matches!(
            open(
                &dir.path().join("b"),
                Some(HistoryOptions::new(history, 90, 90, vec![]))
            ),
            Err(StorageError::Locked(_))
        ));
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use status_storage::{Artifact, PublicPath};
    use std::collections::BTreeMap;
    fn bundle(value: &str, compatibility: &str) -> PublicBundle {
        PublicBundle::new(
            compatibility.into(),
            1000,
            BTreeMap::from([(
                PublicPath::new("index.html").unwrap(),
                Artifact::new("text/html", value.as_bytes().to_vec()).unwrap(),
            )]),
        )
        .unwrap()
    }
    #[test]
    fn corrupted_current_recovers_previous_and_ignores_staging() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path(), None).unwrap();
        store.commit(&bundle("previous", "same")).unwrap();
        store.commit(&bundle("current", "same")).unwrap();
        let manifest: Manifest =
            serde_json::from_slice(&fs::read(dir.path().join("committed.json")).unwrap()).unwrap();
        fs::write(
            dir.path()
                .join("generations")
                .join(manifest.current.unwrap().directory)
                .join("bundle.bin"),
            b"incomplete",
        )
        .unwrap();
        fs::create_dir(dir.path().join("generations/.staging-uncommitted")).unwrap();
        assert_eq!(
            store
                .recover("same")
                .unwrap()
                .unwrap()
                .get("index.html")
                .unwrap()
                .body(),
            b"previous"
        );
        assert!(store.recover("other renderer").unwrap().is_none());
    }
    #[test]
    fn commit_after_losing_the_primary_preserves_the_valid_backup() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = open(dir.path(), None)?;
        store.commit(&bundle("first", "same"))?;
        store.commit(&bundle("second", "same"))?;
        let primary = dir.path().join("committed.json");
        fs::remove_file(&primary)?;
        store.commit(&bundle("third", "same"))?;
        let manifest: Manifest = serde_json::from_slice(&fs::read(&primary)?)?;
        let current = dir
            .path()
            .join("generations")
            .join(manifest.current.unwrap().directory);
        fs::remove_dir_all(current)?;
        let recovered = store
            .recover("same")?
            .expect("backup retained after commit");
        assert_eq!(recovered.get("index.html").unwrap().body(), b"first");
        Ok(())
    }

    #[test]
    fn legacy_json_generations_remain_recoverable_after_upgrade() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let store = open(dir.path(), None)?;
        let old = serde_json::to_vec(&bundle("old", "legacy"))?;
        let path = dir.path().join("generations/generation-123-staging-Xy1234");
        fs::create_dir_all(&path)?;
        fs::write(path.join("bundle.json"), &old)?;
        fs::write(
            dir.path().join("committed.json"),
            serde_json::to_vec(&serde_json::json!({
                "current": {"directory":"generation-123-staging-Xy1234", "checksum":digest(&old)},
                "previous": null
            }))?,
        )?;
        store.commit(&bundle("new", "new"))?;
        assert_eq!(
            store
                .recover("legacy")?
                .unwrap()
                .get("index.html")
                .unwrap()
                .body(),
            b"old"
        );
        assert_eq!(
            store
                .recover("new")?
                .unwrap()
                .get("index.html")
                .unwrap()
                .body(),
            b"new"
        );
        Ok(())
    }

    #[test]
    fn corrupted_manifest_uses_backup_pointer() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path(), None).unwrap();
        store.commit(&bundle("previous", "same")).unwrap();
        store.commit(&bundle("current", "same")).unwrap();
        fs::write(dir.path().join("committed.json"), b"truncated").unwrap();
        assert_eq!(
            store
                .recover("same")
                .unwrap()
                .unwrap()
                .get("index.html")
                .unwrap()
                .body(),
            b"previous"
        );
    }
    #[test]
    fn failed_commit_does_not_replace_previous_commit() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path(), None).unwrap();
        store.commit(&bundle("good", "same")).unwrap();
        fs::remove_file(dir.path().join("previous-committed.json")).unwrap();
        fs::create_dir(dir.path().join("previous-committed.json")).unwrap();
        assert!(store.commit(&bundle("bad", "same")).is_err());
        assert_eq!(
            store
                .recover("same")
                .unwrap()
                .unwrap()
                .get("index.html")
                .unwrap()
                .body(),
            b"good"
        );
    }
    #[test]
    fn unusable_history_degrades_without_disabling_publication() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("history"), b"not a directory").unwrap();
        let store = open(
            dir.path(),
            Some(HistoryOptions::new("history".into(), 90, 90, vec![])),
        )
        .unwrap();
        store.commit(&bundle("good", "same")).unwrap();
        let now = Timestamp::now();
        let snapshot = status_domain::history::Snapshot {
            v: 1,
            t: now.as_second(),
            run_duration_ms: 0,
            overall: status_domain::models::Status::FAILED,
            categories: BTreeMap::new(),
            servers: BTreeMap::new(),
            origin_overrides: BTreeMap::new(),
            ext: None,
        };
        assert!(store
            .record_history(HistoryRequest::new(snapshot, now, 90))
            .is_err());
    }
    #[test]
    fn keeps_only_two_committed_generations() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path(), None).unwrap();
        for value in ["one", "two", "three"] {
            store.commit(&bundle(value, "same")).unwrap();
        }
        assert_eq!(
            fs::read_dir(dir.path().join("generations"))
                .unwrap()
                .count(),
            2
        );
    }

    #[test]
    fn cleanup_preserves_unrecognized_names_and_unexpected_contents() {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path(), None).unwrap();
        let root = dir.path().join("generations");
        for name in [
            "generation-backup",
            ".staging-saved",
            "generation-123-staging-Abc123",
        ] {
            fs::create_dir_all(root.join(name)).unwrap();
            fs::write(root.join(name).join("notes"), b"private").unwrap();
        }
        let abandoned = root.join(".staging-K8tFg2");
        fs::create_dir(&abandoned).unwrap();
        fs::write(abandoned.join("bundle.json"), b"truncated").unwrap();
        store.commit(&bundle("new", "same")).unwrap();
        for name in [
            "generation-backup",
            ".staging-saved",
            "generation-123-staging-Abc123",
        ] {
            assert_eq!(fs::read(root.join(name).join("notes")).unwrap(), b"private");
        }
        assert!(!abandoned.exists());
    }
    #[cfg(unix)]
    #[test]
    fn private_publication_files_have_owner_only_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path(), None).unwrap();
        store.commit(&bundle("good", "same")).unwrap();
        assert_eq!(
            fs::metadata(dir.path().join("committed.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        let generation = fs::read_dir(dir.path().join("generations"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert_eq!(
            fs::metadata(generation.join("bundle.bin"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}
