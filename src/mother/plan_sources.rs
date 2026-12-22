//! The enqueue ledger: which plan file each job the daemon enqueued came from.
//!
//! Mother keeps a copy of a plan, not its path. For jobs queued through
//! `mother.enqueue_job` the daemon knows the path and appends it here, one JSON
//! line `{ job_id, plan_path, at }` per job in `<dir>/job-plan-sources.jsonl`.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};

const FILE: &str = "job-plan-sources.jsonl";

#[derive(Serialize, Deserialize)]
struct Line {
    job_id: String,
    plan_path: PathBuf,
    at: chrono::DateTime<chrono::Utc>,
}

#[derive(Default)]
struct Loaded {
    stamp: Option<(SystemTime, u64)>,
    map: HashMap<String, PathBuf>,
}

pub struct PlanSourceLedger {
    dir: PathBuf,
    loaded: Mutex<Loaded>,
}

impl PlanSourceLedger {
    pub fn open(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            loaded: Mutex::new(Loaded::default()),
        }
    }

    /// Append `job_id → plan_path` (canonicalised when possible), creating the directory.
    pub fn record(&self, job_id: &str, plan_path: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let plan_path = plan_path
            .canonicalize()
            .unwrap_or_else(|_| plan_path.to_path_buf());
        let mut line = serde_json::to_string(&Line {
            job_id: job_id.to_owned(),
            plan_path,
            at: chrono::Utc::now(),
        })
        .map_err(std::io::Error::other)?;
        line.push('\n');
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.dir.join(FILE))?;
        f.write_all(line.as_bytes())
    }

    /// The plan file a job was enqueued from; the last line for an id wins.
    pub fn get(&self, job_id: &str) -> Option<PathBuf> {
        let path = self.dir.join(FILE);
        let meta = std::fs::metadata(&path).ok()?;
        let stamp = (meta.modified().ok()?, meta.len());
        let mut loaded = self.loaded.lock().unwrap();
        if loaded.stamp != Some(stamp) {
            let text = std::fs::read_to_string(&path).ok()?;
            loaded.map = text
                .lines()
                .filter_map(|l| serde_json::from_str::<Line>(l).ok())
                .map(|l| (l.job_id, l.plan_path))
                .collect();
            loaded.stamp = Some(stamp);
        }
        loaded.map.get(job_id).cloned()
    }
}
