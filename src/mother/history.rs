//! Read-only reader of Mother's job records, live and archived, with their plan copies.
//!
//! This reads Mother's on-disk layout, and that layout is a contract like
//! `tests/fixtures/mother-contract/`:
//!
//! * live record `<root>/jobs/<id>.json`, plan copy `<root>/events/<id>-plan.md`;
//! * archived record `<root>/archive/<YYYY-MM>/<id>.json`, plan copy
//!   `<root>/archive/<YYYY-MM>/<id>.plan.md`.
//!
//! A retry reuses the job id and bumps `retry_count` on the record; escalation
//! bumps `escalation_count`. Neither is on [`MotherJob`], so they are read from
//! the raw JSON, as is `plan_source` when Mother writes one. Nothing is written.
//!
//! Archived records never change, so each is decoded once per `JobHistory`
//! ([`JobHistory::archived_decodes`] counts those decodes). Live records are
//! re-read when their mtime or length changes.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use super::MotherJob;

#[derive(Debug, Clone)]
pub struct HistoricJob {
    pub job: MotherJob,
    /// Mother's copy of the plan; `Some` only when the file exists.
    pub plan_copy: Option<PathBuf>,
    pub plan_source: Option<String>,
    pub retry_count: u32,
    pub escalation_count: u32,
    pub archived: bool,
}

#[derive(Debug, Clone, Default)]
pub struct HistorySnapshot {
    pub jobs: Vec<HistoricJob>,
    /// Record files that could not be decoded.
    pub skipped: usize,
}

type Stamp = (SystemTime, u64);

#[derive(Default)]
struct Cache {
    /// Archived records by path: decoded once (`None` = undecodable).
    archived: HashMap<PathBuf, Option<HistoricJob>>,
    live: HashMap<PathBuf, (Stamp, Option<HistoricJob>)>,
    archived_decodes: usize,
}

pub struct JobHistory {
    root: PathBuf,
    cache: Mutex<Cache>,
}

impl JobHistory {
    /// `crate::mother::mother_root()` in production.
    pub fn new(mother_root: impl Into<PathBuf>) -> Self {
        Self {
            root: mother_root.into(),
            cache: Mutex::new(Cache::default()),
        }
    }

    pub fn all(&self) -> HistorySnapshot {
        let mut cache = self.cache.lock().unwrap();
        let mut snap = HistorySnapshot::default();
        let mut push = |job: Option<HistoricJob>| match job {
            Some(j) => snap.jobs.push(j),
            None => snap.skipped += 1,
        };
        for path in json_files(&self.root.join("jobs")) {
            push(self.live_job(&mut cache, &path));
        }
        for month in sorted_entries(&self.root.join("archive")) {
            for path in json_files(&month) {
                push(self.archived_job(&mut cache, &path));
            }
        }
        snap
    }

    /// Live record first, then the archive. `None` for an unknown or undecodable id.
    pub fn find(&self, id: &str) -> Option<HistoricJob> {
        if !id_is_plain(id) {
            return None;
        }
        let mut cache = self.cache.lock().unwrap();
        let live = self.root.join("jobs").join(format!("{id}.json"));
        if live.is_file() {
            return self.live_job(&mut cache, &live);
        }
        for month in sorted_entries(&self.root.join("archive")) {
            let path = month.join(format!("{id}.json"));
            if path.is_file() {
                return self.archived_job(&mut cache, &path);
            }
        }
        None
    }

    /// How many archived records have been decoded so far (cumulative).
    pub fn archived_decodes(&self) -> usize {
        self.cache.lock().unwrap().archived_decodes
    }

    fn live_job(&self, cache: &mut Cache, path: &Path) -> Option<HistoricJob> {
        let stamp = std::fs::metadata(path)
            .ok()
            .and_then(|m| Some((m.modified().ok()?, m.len())));
        if let (Some(stamp), Some((seen, job))) = (stamp, cache.live.get(path)) {
            if *seen == stamp {
                return job.clone();
            }
        }
        let job = decode(path, false, |id| {
            let copy = self.root.join("events").join(format!("{id}-plan.md"));
            copy.is_file().then_some(copy)
        });
        if let Some(stamp) = stamp {
            cache.live.insert(path.to_path_buf(), (stamp, job.clone()));
        }
        job
    }

    fn archived_job(&self, cache: &mut Cache, path: &Path) -> Option<HistoricJob> {
        if let Some(job) = cache.archived.get(path) {
            return job.clone();
        }
        cache.archived_decodes += 1;
        let job = decode(path, true, |id| {
            let copy = path.with_file_name(format!("{id}.plan.md"));
            copy.is_file().then_some(copy)
        });
        cache.archived.insert(path.to_path_buf(), job.clone());
        job
    }
}

fn decode(
    path: &Path,
    archived: bool,
    plan_copy: impl FnOnce(&str) -> Option<PathBuf>,
) -> Option<HistoricJob> {
    let value: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let count = |key: &str| {
        value
            .get(key)
            .and_then(|v| v.as_u64())
            .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX))
    };
    let plan_source = value
        .get("plan_source")
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let (retry_count, escalation_count) = (count("retry_count"), count("escalation_count"));
    let job: MotherJob = serde_json::from_value(value).ok()?;
    if !id_is_plain(&job.id) {
        return None;
    }
    Some(HistoricJob {
        plan_copy: plan_copy(&job.id),
        job,
        plan_source,
        retry_count,
        escalation_count,
        archived,
    })
}

/// An id that is one path segment: it names files under the root.
fn id_is_plain(id: &str) -> bool {
    !id.is_empty() && !id.contains(['/', '\\']) && id != "." && id != ".."
}

fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .collect();
    paths.sort();
    paths
}

fn json_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = sorted_entries(dir);
    files.retain(|p| p.extension().is_some_and(|e| e == "json") && p.is_file());
    files
}
