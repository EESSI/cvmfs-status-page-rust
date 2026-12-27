use anyhow::{ensure, Context, Result};
use jiff::{civil::Date, SignedDuration, Timestamp};
use log::warn;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

use crate::atomic_write;
use status_domain::history::{utc_date, DailyRollup, HistoryView, PendingDay, Snapshot, DAY};

#[derive(Debug, Clone)]
pub struct HistoryConfig {
    pub directory: PathBuf,
    pub retention_days_raw: u32,
    pub retention_days_daily: u32,
    pub expected_repositories: Vec<String>,
}

pub struct HistoryStore {
    cfg: HistoryConfig,
    log: PathBuf,
    daily: PathBuf,
}

#[derive(Debug, Default)]
pub struct CompactionReport {
    pub view: HistoryView,
    pub invalid_lines: usize,
    pub raw_rolled_up: usize,
}

#[derive(Default)]
struct Rotation {
    save_legacy_selection: bool,
    days: BTreeMap<Date, PendingDay>,
    retained: BTreeSet<Date>,
    replacement: Option<BufWriter<NamedTempFile>>,
    rejected: Option<BufWriter<NamedTempFile>>,
}

impl HistoryStore {
    pub fn open(cfg: HistoryConfig) -> Result<Self> {
        let log = cfg.directory.join("snapshots.jsonl");
        let daily = cfg.directory.join("daily");
        crate::create_directories(&daily)
            .with_context(|| format!("creating {}", daily.display()))?;
        ensure!(
            daily.symlink_metadata()?.is_dir(),
            "expected private directory {}",
            daily.display()
        );
        Ok(Self { cfg, log, daily })
    }

    pub fn append(&self, snap: &Snapshot) -> Result<()> {
        snap.date()?;
        crate::check_private_file(&self.log)?;
        let path = &self.log;
        let mut options = fs::OpenOptions::new();
        options.create(true).append(true).read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(path)
            .with_context(|| format!("failed to open {}", path.display()))?;
        // A killed append may leave a truncated final line. Keep it separate
        // so the next complete observation survives recovery and compaction.
        let mut bytes = Vec::new();
        if file.metadata()?.len() > 0 {
            use std::io::{Seek, SeekFrom};
            file.seek(SeekFrom::End(-1))?;
            let mut tail = [0];
            file.read_exact(&mut tail)?;
            if tail[0] != b'\n' {
                bytes.push(b'\n');
            }
        }
        serde_json::to_writer(&mut bytes, snap)?;
        bytes.push(b'\n');
        file.write_all(&bytes)?;
        file.sync_all()?;
        File::open(&self.cfg.directory)?.sync_all()?;
        Ok(())
    }

    /// Parse raw facts once under the store lock. Replacing the raw log is
    /// safe only after all rollups and rejected records have been flushed.
    pub fn compact_and_rotate(&self, now: Timestamp, days: u32) -> Result<CompactionReport> {
        let today = utc_date(now);
        let raw_cutoff = today.checked_sub(SignedDuration::from_secs(
            i64::from(self.cfg.retention_days_raw) * DAY,
        ))?;
        let daily_cutoff = today.checked_sub(SignedDuration::from_secs(
            i64::from(self.cfg.retention_days_daily) * DAY,
        ))?;
        let now = now.as_second();
        let cutoff = now - i64::from(days.max(90)) * DAY;
        let mut report = CompactionReport::default();
        let mut rotation = self.scan(&mut report, raw_cutoff, now, cutoff)?;
        let expired = self.reconcile(&mut rotation, &mut report.view, daily_cutoff, now, cutoff)?;
        if let Some(rejected) = rotation.rejected {
            let rejected = rejected.into_inner()?;
            rejected.as_file().sync_all()?;
            rejected.keep()?;
            File::open(&self.cfg.directory)?.sync_all()?;
        }
        if let Some(replacement) = rotation.replacement {
            crate::persist(replacement.into_inner()?, &self.log)?;
        }
        if !expired.is_empty() {
            for path in expired {
                fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
            }
            File::open(&self.daily)?.sync_all()?;
        }
        report.view.finish();
        Ok(report)
    }

    // Legacy rows did not record availability. Pin their original interpretation
    // before publishing any daily file, including on an interrupted rotation.
    fn legacy_repositories(&self, rotation: &mut Rotation) -> Result<Vec<String>> {
        let path = self.cfg.directory.join("legacy-repositories.json");
        crate::check_private_file(&path)?;
        match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("reading {}", path.display())),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                rotation.save_legacy_selection = true;
                Ok(self.cfg.expected_repositories.clone())
            }
            Err(err) => Err(err.into()),
        }
    }

    fn scan(
        &self,
        report: &mut CompactionReport,
        raw_cutoff: Date,
        now: i64,
        cutoff: i64,
    ) -> Result<Rotation> {
        let mut rotation = Rotation::default();
        crate::check_private_file(&self.log)?;
        let mut reader = BufReader::new(File::open(&self.log)?);
        let mut line = Vec::new();
        let mut prefix = 0;
        let mut line_number = 0;
        let mut legacy = None;
        while reader.read_until(b'\n', &mut line)? != 0 {
            line_number += 1;
            let location = || format!("{} line {}", self.log.display(), line_number);
            let record = match serde_json::from_slice::<Snapshot>(&line) {
                Ok(snap) => Some((snap.date().with_context(location)?, snap)),
                // A syntactically complete document with an incompatible
                // schema may belong to another version. Never rotate it away.
                Err(e) if serde_json::from_slice::<serde_json::Value>(&line).is_ok() => {
                    return Err(e).with_context(location);
                }
                Err(e) => {
                    warn!("quarantining {}: {e}", location());
                    report.invalid_lines += 1;
                    None
                }
            };
            if legacy.is_none()
                && record.as_ref().is_some_and(|(_, snap)| {
                    snap.servers
                        .values()
                        .any(|server| server.serving_at_collection.is_none())
                })
            {
                legacy = Some(self.legacy_repositories(&mut rotation)?);
            }
            let expected = legacy.as_deref().unwrap_or_default();
            if let Some((day, snap)) = record.as_ref().filter(|(day, _)| *day >= raw_cutoff) {
                if let Some(tmp) = &mut rotation.replacement {
                    tmp.write_all(&line)?;
                } else {
                    prefix += line.len() as u64;
                }
                rotation.retained.insert(*day);
                report.view.record_raw(snap, expected, now, cutoff);
            } else {
                if rotation.replacement.is_none() {
                    // Usually the oldest observation is first. Copy earlier
                    // retained bytes only for out-of-order or damaged logs.
                    let mut tmp = BufWriter::new(NamedTempFile::new_in(&self.cfg.directory)?);
                    if prefix > 0 {
                        let written = io::copy(&mut File::open(&self.log)?.take(prefix), &mut tmp)?;
                        ensure!(written == prefix, "history log changed while rotating");
                    }
                    rotation.replacement = Some(tmp);
                }
                if let Some((day, snap)) = record {
                    report.raw_rolled_up += 1;
                    rotation.days.entry(day).or_default().push(snap, expected);
                } else {
                    let file = if let Some(file) = &mut rotation.rejected {
                        file
                    } else {
                        let rejected = tempfile::Builder::new()
                            .prefix("rejected-")
                            .suffix(".jsonl")
                            .tempfile_in(&self.cfg.directory)?;
                        rotation.rejected.insert(BufWriter::new(rejected))
                    };
                    file.write_all(&line)?;
                }
            }
            line.clear();
        }
        Ok(rotation)
    }

    fn daily_path(&self, day: Date) -> PathBuf {
        self.daily.join(format!("{day}.json"))
    }

    fn daily_date(&self, path: &Path) -> Option<Date> {
        let day = path.file_stem()?.to_str()?.parse::<Date>().ok()?;
        (self.daily_path(day) == path).then_some(day)
    }

    fn load_daily(path: &Path, day: Date) -> Result<DailyRollup> {
        let rollup: DailyRollup = serde_json::from_slice(&fs::read(path)?)?;
        rollup.validate(day)?;
        Ok(rollup)
    }

    // Never infer success from file existence. A crash after writing a
    // rollup and before replacing the log must be safe to replay.
    fn reconcile(
        &self,
        rotation: &mut Rotation,
        view: &mut HistoryView,
        daily_cutoff: Date,
        now: i64,
        cutoff: i64,
    ) -> Result<Vec<PathBuf>> {
        let mut expired = Vec::new();
        for entry in fs::read_dir(&self.daily)? {
            let entry = entry?;
            let path = entry.path();
            let Some(day) = self.daily_date(&path) else {
                warn!("ignoring unrecognized history entry {}", path.display());
                continue;
            };
            let pending = rotation.days.remove(&day);
            if !entry.file_type()?.is_file() {
                ensure!(pending.is_none(), "cannot rotate over {}", path.display());
                warn!("ignoring non-regular history entry {}", path.display());
                continue;
            }
            let rollup = match Self::load_daily(&path, day) {
                Ok(rollup) => rollup,
                Err(err) if pending.is_none() && day < daily_cutoff => {
                    warn!("ignoring {}: {err}", path.display());
                    continue;
                }
                Err(err) => {
                    return Err(err)
                        .with_context(|| format!("invalid daily rollup {}", path.display()))
                }
            };
            if let Some(raw) = pending {
                ensure!(
                    raw.matches_stored(&rollup)?,
                    "{} conflicts with raw history",
                    path.display()
                );
            }
            ensure!(
                !rotation.retained.contains(&day),
                "{} overlaps retained raw history",
                path.display()
            );
            if day < daily_cutoff {
                expired.push(path);
            } else {
                view.record_daily(rollup, now, cutoff);
            }
        }
        // Let a failed migration retry with the original configuration. Only
        // pin the selection after all existing rollups have been reconciled.
        if rotation.save_legacy_selection {
            atomic_write(
                &self.cfg.directory.join("legacy-repositories.json"),
                &serde_json::to_vec(&self.cfg.expected_repositories)?,
            )?;
        }
        for (day, raw) in std::mem::take(&mut rotation.days) {
            if day >= daily_cutoff {
                let path = self.daily_path(day);
                // A noncanonical filename can alias this path on a
                // case-insensitive filesystem. Do not replace it.
                ensure!(
                    matches!(path.symlink_metadata(), Err(e) if e.kind() == io::ErrorKind::NotFound),
                    "cannot safely create {}",
                    path.display()
                );
                let rollup = raw.finish(day);
                atomic_write(&path, &serde_json::to_vec_pretty(&rollup)?)?;
                view.record_daily(rollup, now, cutoff);
            }
        }
        Ok(expired)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use status_domain::{
        derived::derive,
        history::{roll_up, SnapshotExt, SnapshotRepo, SnapshotServer, HISTORY_SCHEMA_VERSION},
        models::Status,
    };
    use tempfile::tempdir;

    fn raw(store: &HistoryStore) -> Result<Vec<Snapshot>> {
        fs::read_to_string(&store.log)?
            .lines()
            .map(|line| Ok(serde_json::from_str(line)?))
            .collect()
    }

    fn snapshot(t: i64) -> Snapshot {
        Snapshot {
            v: HISTORY_SCHEMA_VERSION,
            t,
            run_duration_ms: 1,
            overall: Status::OK,
            categories: BTreeMap::new(),
            servers: BTreeMap::new(),
            origin_overrides: BTreeMap::new(),
            ext: None,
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
                .map(|repo| {
                    (
                        (*repo).to_string(),
                        SnapshotRepo {
                            r: 1,
                            ts: Some(1),
                            cb: 1,
                        },
                    )
                })
                .collect(),
        }
    }

    #[yare::parameterized(
        ascii = { b"{\"v\":1,\"t\":" as &[u8] },
        unicode = { b"{\"v\":1,\"servers\":{\"\xc3" as &[u8] }
    )]
    fn interrupted_append_preserves_the_next_complete_sample(tail: &[u8]) -> Result<()> {
        let dir = tempdir()?;
        let store = HistoryStore::open(HistoryConfig {
            directory: dir.path().to_owned(),
            retention_days_raw: 90,
            retention_days_daily: 90,
            expected_repositories: vec![],
        })?;
        fs::write(&store.log, tail)?;
        store.append(&snapshot(1_700_000_000))?;
        store.compact_and_rotate(Timestamp::from_second(1_700_000_100)?, 90)?;
        assert_eq!(raw(&store)?.len(), 1);
        Ok(())
    }
    #[test]
    fn interrupted_compaction_is_idempotent() -> Result<()> {
        let dir = tempdir()?;
        let store = HistoryStore::open(HistoryConfig {
            directory: dir.path().to_owned(),
            retention_days_raw: 1,
            retention_days_daily: 90,
            expected_repositories: vec![],
        })?;
        let old = snapshot(1_700_000_000);
        store.append(&old)?;
        // Simulate termination after the daily rollup was committed but before
        // replacing raw history. Recovery must not double-count that day.
        let date = old.date()?;
        atomic_write(
            &store.daily_path(date),
            &serde_json::to_vec_pretty(&roll_up(date, &[old], &[]))?,
        )?;
        let now = Timestamp::from_second(1_700_000_000 + 3 * DAY)?;
        store.compact_and_rotate(now, 90)?;
        let view = store.compact_and_rotate(now, 90)?.view;
        assert_eq!(view.raw_count, 0);
        assert_eq!(fs::read(&store.log)?, b"");
        assert_eq!(view.daily_count, 1);
        assert_eq!(
            HistoryStore::load_daily(&store.daily_path(date), date)?.snapshots_count,
            1
        );
        Ok(())
    }

    #[test]
    fn compaction_quarantines_bad_lines() -> Result<()> {
        let dir = tempdir()?;
        let store = HistoryStore::open(HistoryConfig {
            directory: dir.path().join("history"),
            retention_days_raw: 14,
            retention_days_daily: 90,
            expected_repositories: Vec::new(),
        })?;
        store.append(&snapshot(1_700_000_000))?;
        std::fs::OpenOptions::new()
            .append(true)
            .open(&store.log)?
            .write_all(b"not json\n")?;
        let report = store.compact_and_rotate(Timestamp::from_second(1_700_000_100)?, 90)?;
        assert_eq!(report.invalid_lines, 1);
        let contents = std::fs::read_to_string(&store.log)?;
        assert!(!contents.contains("not json"));
        let rejected = fs::read_dir(&store.cfg.directory)?
            .flatten()
            .find(|entry| entry.file_name().to_string_lossy().starts_with("rejected-"))
            .expect("unparseable row must be recoverable");
        assert_eq!(fs::read(rejected.path())?, b"not json\n");
        assert_eq!(raw(&store)?.len(), 1);
        Ok(())
    }

    #[test]
    fn compaction_keeps_cutoff_day_in_raw_history() -> Result<()> {
        let dir = tempdir()?;
        let store = HistoryStore::open(HistoryConfig {
            directory: dir.path().join("history"),
            retention_days_raw: 1,
            retention_days_daily: 90,
            expected_repositories: Vec::new(),
        })?;
        let cutoff_day_snapshot: Timestamp = "2026-06-13T00:01:00Z".parse()?;
        let older_snapshot: Timestamp = "2026-06-12T23:59:00Z".parse()?;
        store.append(&snapshot(cutoff_day_snapshot.as_second()))?;
        store.append(&snapshot(older_snapshot.as_second()))?;

        let report = store.compact_and_rotate("2026-06-14T12:00:00Z".parse()?, 90)?;
        assert_eq!(report.raw_rolled_up, 1);
        let raw = raw(&store)?;
        assert_eq!(raw.len(), 1);
        assert_eq!(raw[0].t, cutoff_day_snapshot.as_second());
        assert!(store.daily_path(utc_date(older_snapshot)).exists());
        assert!(!store.daily_path(utc_date(cutoff_day_snapshot)).exists());
        Ok(())
    }

    #[test]
    fn daily_rollup_uses_serving_status_instead_of_revision_status() {
        let date = jiff::civil::date(2026, 6, 13);
        let mut failed_but_serving = snapshot(1_781_337_600);
        failed_but_serving.servers.insert(
            "s1.example.org".to_string(),
            server(Status::FAILED, &["software.eessi.io", "dev.eessi.io"]),
        );

        let rollup = roll_up(
            date,
            &[failed_but_serving],
            &["software.eessi.io".to_string(), "dev.eessi.io".to_string()],
        );

        let server = rollup.servers.get("s1.example.org").unwrap();
        assert_eq!(server.worst, Status::OK);
        assert_eq!(server.ok_count, 1);
        assert_eq!(server.ok_fraction, 1.0);
    }

    #[test]
    fn daily_rollup_marks_missing_expected_repo_failed() {
        let date = jiff::civil::date(2026, 6, 13);
        let mut missing_repo = snapshot(1_781_337_600);
        missing_repo.servers.insert(
            "s1.example.org".to_string(),
            server(Status::OK, &["software.eessi.io"]),
        );

        let rollup = roll_up(
            date,
            &[missing_repo],
            &["software.eessi.io".to_string(), "dev.eessi.io".to_string()],
        );

        let server = rollup.servers.get("s1.example.org").unwrap();
        assert_eq!(server.worst, Status::FAILED);
        assert_eq!(server.ok_count, 0);
        assert_eq!(server.ok_fraction, 0.0);
    }
    fn clock() -> Timestamp {
        "2026-06-14T12:00:00Z".parse().unwrap()
    }

    fn store(root: &Path, raw_days: u32) -> Result<HistoryStore> {
        HistoryStore::open(HistoryConfig {
            directory: root.to_path_buf(),
            retention_days_raw: raw_days,
            retention_days_daily: 90,
            expected_repositories: vec!["repo".to_owned()],
        })
    }

    fn sample(offset: i64) -> Snapshot {
        let mut sample = snapshot(clock().as_second() + offset);
        sample
            .servers
            .insert("s1".into(), server(Status::FAILED, &["repo"]));
        sample
    }
    fn seed(store: &HistoryStore, snapshots: &[Snapshot]) -> Result<()> {
        let mut file = File::create(&store.log)?;
        for snap in snapshots {
            serde_json::to_writer(&mut file, snap)?;
            file.write_all(b"\n")?;
        }
        Ok(())
    }

    fn daily(offset: i64) -> DailyRollup {
        let snap = sample(offset);
        let day = snap.date().unwrap();
        roll_up(day, &[snap], &[])
    }

    #[test]
    fn retention_only_removes_recognized_expired_files() -> Result<()> {
        let root = tempdir()?;
        let store = store(root.path(), 0)?;
        let valid_old = daily(-99 * DAY);
        let cutoff = daily(-90 * DAY);
        let mut unsupported = daily(-98 * DAY);
        unsupported.v += 1;
        let mut inconsistent = daily(-97 * DAY);
        inconsistent.servers.get_mut("s1").unwrap().ok_count = 2;
        for rollup in [&valid_old, &cutoff, &unsupported, &inconsistent] {
            fs::write(store.daily_path(rollup.date), serde_json::to_vec(rollup)?)?;
        }
        let wrong_date = store.daily.join("2020-01-02.json");
        fs::write(&wrong_date, serde_json::to_vec(&valid_old)?)?;
        let mut noncanonical = serde_json::to_value(&valid_old)?;
        noncanonical["date"] = "2020-01-04T01:00:00+00".into();
        fs::write(
            store.daily.join("2020-01-04.json"),
            serde_json::to_vec(&noncanonical)?,
        )?;
        for name in [
            "000-not-a-rollup.json",
            "2020-1-01.json",
            "2020-02-30.json",
            "2020-02-01.json",
        ] {
            fs::write(store.daily.join(name), b"{")?;
        }
        fs::create_dir(store.daily.join("2020-01-01.json"))?;
        #[cfg(unix)]
        {
            use std::os::unix::{ffi::OsStrExt, fs::symlink};
            let bad_name = store.daily.join(std::ffi::OsStr::from_bytes(b"\xff.json"));
            assert_eq!(store.daily_date(&bad_name), None);
            symlink(&wrong_date, store.daily.join("2020-01-03.json"))?;
        }
        let before = fs::read_dir(&store.daily)?.count();
        store.append(&sample(0))?;
        let view = store.compact_and_rotate(clock(), 90)?.view;
        assert_eq!(view.daily_count, 1);
        assert!(store.daily_path(cutoff.date).exists());
        assert!(!store.daily_path(valid_old.date).exists());
        assert_eq!(fs::read_dir(&store.daily)?.count(), before - 1);
        Ok(())
    }

    #[test]
    fn invalid_retained_rollup_aborts_even_without_overlapping_raw_samples() -> Result<()> {
        let root = tempdir()?;
        let store = store(root.path(), 0)?;
        let mut unsupported = daily(-DAY);
        unsupported.v += 1;
        let path = store.daily_path(unsupported.date);
        store.append(&sample(0))?;
        for invalid in [b"{".to_vec(), serde_json::to_vec(&unsupported)?] {
            fs::write(&path, &invalid)?;
            let err = store.compact_and_rotate(clock(), 90).unwrap_err();
            assert!(err.to_string().contains("2026-06-13.json"));
            assert_eq!(fs::read(&path)?, invalid);
            assert_eq!(raw(&store)?, vec![sample(0)]);
        }
        Ok(())
    }

    #[test]
    fn incompatible_records_abort_rotation_without_modifying_the_log() -> Result<()> {
        let root = tempdir()?;
        let store = store(root.path(), 0)?;
        let mut future = sample(-DAY);
        future.v = 2;
        let mut invalid_date = sample(-2 * DAY);
        invalid_date.t = i64::MAX;
        for bad in [
            b"{\"v\":2}".to_vec(),
            serde_json::to_vec(&future)?,
            serde_json::to_vec(&invalid_date)?,
        ] {
            seed(&store, &[sample(-DAY)])?;
            File::options()
                .append(true)
                .open(&store.log)?
                .write_all(&bad)?;
            let before = fs::read(&store.log)?;
            let err = store.compact_and_rotate(clock(), 90).unwrap_err();
            assert!(err.to_string().contains("line 2"));
            assert_eq!(fs::read(&store.log)?, before);
            assert_eq!(fs::read_dir(&store.daily)?.count(), 0);
        }
        Ok(())
    }

    #[test]
    fn rotation_keeps_cutoff_day_and_separates_unterminated_lines() -> Result<()> {
        let root = tempdir()?;
        let store = store(root.path(), 1)?;
        let midnight = sample(-DAY - DAY / 2);
        let before_midnight = sample(-DAY - DAY / 2 - 1);
        let last = sample(-60);
        seed(&store, &[midnight.clone(), before_midnight])?;
        File::options()
            .append(true)
            .open(&store.log)?
            .write_all(&serde_json::to_vec(&last)?)?;
        store.append(&sample(0))?;
        let view = store.compact_and_rotate(clock(), 90)?.view;
        assert_eq!((view.raw_count, view.daily_count), (3, 1));
        let raw = fs::read_to_string(&store.log)?
            .lines()
            .map(serde_json::from_str)
            .collect::<Result<Vec<Snapshot>, _>>()?;
        assert_eq!(raw, [midnight, last.clone(), sample(0)]);
        assert!(store.daily.join("2026-06-12.json").exists());
        fs::write(&store.log, serde_json::to_vec(&last)?)?;
        store.append(&sample(0))?;
        store.compact_and_rotate(clock(), 90)?;
        assert_eq!(fs::read_to_string(&store.log)?.lines().count(), 2);
        Ok(())
    }

    #[test]
    fn replay_requires_the_same_valid_rollup_before_replacing_raw() -> Result<()> {
        let root = tempdir()?;
        let store = store(root.path(), 0)?;
        let mut failed = sample(-DAY + 60);
        failed.servers.get_mut("s1").unwrap().repos.clear();
        seed(&store, &[sample(-DAY), failed, sample(-DAY + 120)])?;
        let original = fs::read(&store.log)?;
        let path = store.daily.join("2026-06-13.json");
        let mut wrong_version = daily(-DAY);
        wrong_version.v = 2;
        for conflict in [
            b"{}".to_vec(),
            serde_json::to_vec(&wrong_version)?,
            serde_json::to_vec(&daily(-2 * DAY))?,
            serde_json::to_vec(&daily(-DAY))?,
        ] {
            fs::write(&path, &conflict)?;
            assert!(store.compact_and_rotate(clock(), 90).is_err());
            assert_eq!(fs::read(&path)?, conflict);
            assert_eq!(fs::read(&store.log)?, original);
        }
        fs::remove_file(&path)?;
        store.append(&sample(0))?;
        store.compact_and_rotate(clock(), 90)?;
        let rollup = fs::read(&path)?;
        // Simulate interruption after the daily file was committed.
        fs::write(&store.log, &original)?;
        store.append(&sample(0))?;
        let view = store.compact_and_rotate(clock(), 90)?.view;
        assert_eq!((view.raw_count, view.daily_count), (1, 1));
        assert_eq!(fs::read(&path)?, rollup);
        assert_eq!(fs::read_to_string(&store.log)?.lines().count(), 1);
        assert_eq!(
            derive(&view, clock(), 2).servers["s1"]
                .uptime
                .observed_samples_90d,
            4
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinks_and_creates_private_logs() -> Result<()> {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let root = tempdir()?;
        let store = store(root.path(), 0)?;
        store.append(&sample(0))?;
        store.compact_and_rotate(clock(), 90)?;
        assert_eq!(
            fs::metadata(&store.log)?.permissions().mode() & 0o777,
            0o600
        );
        seed(&store, &[sample(-DAY)])?;
        let path = store.daily.join("2026-06-13.json");
        let outside = root.path().join("outside");
        let bytes = serde_json::to_vec(&daily(-DAY))?;
        fs::write(&outside, &bytes)?;
        symlink(&outside, &path)?;
        assert!(store.compact_and_rotate(clock(), 90).is_err());
        assert!(path.is_symlink());
        fs::remove_file(&store.log)?;
        symlink(&outside, &store.log)?;
        assert!(store.append(&sample(0)).is_err());
        fs::remove_file(&store.log)?;
        fs::hard_link(&outside, &store.log)?;
        assert!(store.append(&sample(0)).is_err());
        assert_eq!(fs::read(&outside)?, bytes);
        Ok(())
    }

    #[test]
    fn observations_keep_their_original_selection_in_both_directions() -> Result<()> {
        let root = tempdir()?;
        let mut history = store(root.path(), 90)?;
        for (offset, expected) in [
            (-3 * DAY, vec!["repo".into()]),
            (-3 * DAY + 1, vec!["added".into()]),
        ] {
            let mut snap = sample(offset);
            snap.freeze_serving(&expected);
            history.append(&snap)?;
        }
        let view = history.compact_and_rotate(clock(), 7)?.view;
        assert_eq!(
            view.servers["s1"]
                .raw
                .iter()
                .map(|&(_, status)| status)
                .collect::<Vec<_>>(),
            [Status::OK, Status::FAILED]
        );
        assert!(!root.path().join("legacy-repositories.json").exists());
        history.cfg.retention_days_raw = 1;
        history.cfg.expected_repositories.clear();
        let view = history.compact_and_rotate(clock(), 7)?.view;
        let day = sample(-3 * DAY).date()?;
        assert_eq!(view.servers["s1"].daily[&day].ok_count, 1);
        Ok(())
    }

    #[test]
    fn corrected_disk_values_and_undated_legacy_peaks_are_not_charted_as_new_samples() -> Result<()>
    {
        let mut first = sample(-3 * DAY);
        first.ext = Some(SnapshotExt {
            s1_disk_bytes: 999,
            sampled_at: Some(first.t),
        });
        let mut corrected = sample(-3 * DAY + 1);
        corrected.ext = Some(SnapshotExt {
            s1_disk_bytes: 12,
            sampled_at: Some(first.t),
        });
        let mut latest = sample(-3 * DAY + 2);
        latest.ext = Some(SnapshotExt {
            s1_disk_bytes: 10,
            sampled_at: Some(latest.t),
        });
        let day = first.date()?;
        let mut pending = PendingDay::default();
        for snap in [&first, &corrected, &latest] {
            pending.push(snap.clone(), &[]);
        }
        let rollup = roll_up(day, &[first, corrected, latest.clone()], &[]);
        let mut legacy = rollup.clone();
        let ext = legacy.ext.as_mut().unwrap();
        assert_eq!(ext.s1_disk_bytes_max, 12);
        ext.peak_sampled_at = None;
        assert!(legacy.matches(&rollup)?);
        legacy.ext.as_mut().unwrap().s1_disk_bytes_max = 999;
        assert!(pending.matches_stored(&legacy)?);
        let mut view = HistoryView::default();
        view.record_daily(legacy, clock().as_second(), 0);
        assert_eq!(
            view.disk_points()
                .map(|p| (p.t, p.bytes))
                .collect::<Vec<_>>(),
            [(latest.t, 10)]
        );
        Ok(())
    }

    #[test]
    fn failed_migration_can_retry_with_the_original_selection() -> Result<()> {
        let root = tempdir()?;
        let mut history = store(root.path(), 1)?;
        let old = sample(-3 * DAY);
        let day = old.date()?;
        seed(&history, std::slice::from_ref(&old))?;
        atomic_write(
            &history.daily_path(day),
            &serde_json::to_vec(&roll_up(day, &[old], &[]))?,
        )?;
        history.cfg.expected_repositories.push("new".into());
        assert!(history.compact_and_rotate(clock(), 7).is_err());
        assert!(!root.path().join("legacy-repositories.json").exists());
        history.cfg.expected_repositories.pop();
        assert_eq!(history.compact_and_rotate(clock(), 7)?.view.daily_count, 1);
        Ok(())
    }

    #[test]
    fn legacy_serving_survives_selection_changes_and_interrupted_rotation() -> Result<()> {
        let root = tempdir()?;
        let mut history = store(root.path(), 90)?;
        let old = sample(-3 * DAY);
        let day = old.date()?;
        seed(&history, std::slice::from_ref(&old))?;
        let before = history.compact_and_rotate(clock(), 7)?.view;
        assert_eq!(before.servers["s1"].raw, [(old.t, Status::OK)]);
        let daily = roll_up(day, &[old], &history.cfg.expected_repositories);
        history.cfg.expected_repositories.push("new".into());
        let after = history.compact_and_rotate(clock(), 7)?.view;
        assert_eq!(after.servers["s1"].raw, before.servers["s1"].raw);
        atomic_write(&history.daily_path(day), &serde_json::to_vec(&daily)?)?;
        history.cfg.retention_days_raw = 1;
        let rolled = history.compact_and_rotate(clock(), 7)?.view;
        assert_eq!(rolled.servers["s1"].daily[&day].ok_count, 1);
        assert_eq!(rolled.raw_count, 0);
        Ok(())
    }

    #[test]
    fn raw_and_daily_agree_on_serving_and_disk_sample_times() -> Result<()> {
        let root = tempdir()?;
        let mut store = store(root.path(), 90)?;
        let mut healthy = sample(-DAY);
        let original = healthy.t - 3600;
        healthy.ext = Some(SnapshotExt {
            s1_disk_bytes: 500,
            sampled_at: Some(original),
        });
        let mut stale = sample(-DAY + 60);
        stale.ext = Some(SnapshotExt {
            s1_disk_bytes: 600,
            sampled_at: Some(original - 60),
        });
        stale.servers.get_mut("s1").unwrap().repos.clear();
        let mut maintenance = sample(-DAY + 120);
        maintenance.servers.get_mut("s1").unwrap().s = Status::MAINTENANCE;
        let mut legacy = sample(-100);
        legacy.ext = Some(SnapshotExt {
            s1_disk_bytes: 222,
            sampled_at: None,
        });
        seed(&store, &[maintenance, healthy, stale, legacy.clone()])?;
        store.append(&sample(-1))?;
        let raw = store.compact_and_rotate(clock(), 7)?.view;
        let raw_summary = derive(&raw, clock(), 2);
        let yesterday = &raw_summary.servers["s1"].bars[0];
        assert_eq!(yesterday.s, "MAINTENANCE");
        assert_eq!(yesterday.transitions, 2);
        assert_eq!(yesterday.ok_fraction, Some(1.0 / 3.0));
        store.cfg.retention_days_raw = 0;
        store.append(&sample(0))?;
        let compacted = store.compact_and_rotate(clock(), 7)?.view;
        let derived = derive(&compacted, clock(), 2);
        let server = &derived.servers["s1"];
        assert_eq!(
            serde_json::to_value(&server.bars[0])?,
            serde_json::to_value(yesterday)?
        );
        assert_eq!(server.uptime.observed_samples_90d, 6);
        assert!(!raw.has_rolled_samples_90d(clock()));
        assert!(compacted.has_rolled_samples_90d(clock()));
        assert!(server.incidents_90d.is_empty());
        assert!(compacted
            .disk_points()
            .any(|p| p.t == original && p.bytes == 500));
        assert!(compacted
            .disk_points()
            .any(|p| p.t == legacy.t && p.bytes == 222));
        assert!(compacted
            .disk_points()
            .any(|p| p.t == original - 60 && p.bytes == 600));
        let file = store.daily.join("2026-06-13.json");
        let rollup: DailyRollup = serde_json::from_slice(&fs::read(file)?)?;
        assert_eq!(rollup.ext.unwrap().s1_disk_bytes_max, 600);
        Ok(())
    }
}
