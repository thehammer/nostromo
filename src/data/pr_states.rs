//! Lambert's PR-state cache: whether each linked PR is open, merged or closed.
//!
//! Mother has no merged state (a record has only `pr_url`), so state comes from
//! GitHub through [`Api::pr_states`], batched by [`MAX_ALIASES`] and cached on
//! disk at `<dir>/pr-states.json`. `Open` and `Unknown` entries go stale after
//! ten minutes, and `Closed` ones never. A `Merged` PR is also asked whether
//! its work reached the default branch ([`Landed`]): a yes is final, a no is
//! asked again after an hour (a branch can reach it later), no answer after ten
//! minutes, and an entry never asked is stale at once.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::data::authored_prs::github::{Api, ApiError, RawPrState, Target, MAX_ALIASES};
use crate::data::authored_prs::snapshot::safe_segment;

const FILE: &str = "pr-states.json";

fn stale_after() -> Duration {
    Duration::minutes(10)
}

/// How long a "merged, not on the default branch" answer stands.
fn not_landed_stale_after() -> Duration {
    Duration::hours(1)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrRef {
    pub owner: String,
    pub repo: String,
    pub number: u64,
}

impl PrRef {
    /// `https://github.com/<o>/<r>/pull/<n>` (optionally followed by `/…`, `#…`
    /// or `?…`) or `<o>/<r>#<n>`.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        let (owner, repo, number) = if let Some(rest) = s.strip_prefix("https://github.com/") {
            let mut it = rest.splitn(4, '/');
            let (owner, repo, pull, tail) = (it.next()?, it.next()?, it.next()?, it.next()?);
            if pull != "pull" {
                return None;
            }
            let end = tail.find(['/', '#', '?']).unwrap_or(tail.len());
            (owner, repo, &tail[..end])
        } else {
            let (path, number) = s.split_once('#')?;
            let (owner, repo) = path.split_once('/')?;
            (owner, repo, number)
        };
        if !safe_segment(owner) || !safe_segment(repo) {
            return None;
        }
        if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some(Self {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            number: number.parse().ok().filter(|n| *n > 0)?,
        })
    }

    /// The canonical URL; what L6 stores for an `owner/repo#N` link.
    pub fn url(&self) -> String {
        format!(
            "https://github.com/{}/{}/pull/{}",
            self.owner, self.repo, self.number
        )
    }

    fn target(&self) -> Target {
        Target {
            repo: format!("{}/{}", self.owner, self.repo),
            number: self.number,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrStatus {
    Open,
    Merged,
    Closed,
    Unknown,
}

/// Whether a merged pull request's work reached the repository's default branch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Landed {
    Yes,
    /// Merged somewhere else; `branch` is the pull request's base.
    No {
        branch: Option<String>,
    },
    Unknown {
        why: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrState {
    pub url: String,
    pub number: u64,
    /// `owner/name`.
    pub repo: String,
    pub title: String,
    pub status: PrStatus,
    pub merged_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    pub fetched_at: DateTime<Utc>,
    /// Only for a merged pull request; `None` until it has been checked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub landed: Option<Landed>,
}

impl PrState {
    fn from_raw(pr: &PrRef, raw: &RawPrState, now: DateTime<Utc>) -> Self {
        let status = if raw.merged || raw.state == "MERGED" {
            PrStatus::Merged
        } else {
            match raw.state.as_str() {
                "CLOSED" => PrStatus::Closed,
                "OPEN" => PrStatus::Open,
                _ => PrStatus::Unknown,
            }
        };
        Self {
            url: pr.url(),
            number: pr.number,
            repo: format!("{}/{}", pr.owner, pr.repo),
            title: raw.title.clone(),
            status,
            merged_at: raw.merged_at,
            updated_at: raw.updated_at,
            fetched_at: now,
            landed: None,
        }
    }

    fn unknown(pr: &PrRef, now: DateTime<Utc>) -> Self {
        Self {
            url: pr.url(),
            number: pr.number,
            repo: format!("{}/{}", pr.owner, pr.repo),
            title: String::new(),
            status: PrStatus::Unknown,
            merged_at: None,
            updated_at: None,
            fetched_at: now,
            landed: None,
        }
    }

    fn is_stale(&self, now: DateTime<Utc>) -> bool {
        let age = now - self.fetched_at;
        match (self.status, &self.landed) {
            (PrStatus::Open | PrStatus::Unknown, _) => age > stale_after(),
            (PrStatus::Closed, _) | (PrStatus::Merged, Some(Landed::Yes)) => false,
            (PrStatus::Merged, None) => true,
            (PrStatus::Merged, Some(Landed::No { .. })) => age > not_landed_stale_after(),
            (PrStatus::Merged, Some(Landed::Unknown { .. })) => age > stale_after(),
        }
    }

    /// Merged, and never asked where its work went.
    pub fn is_unchecked(&self) -> bool {
        self.status == PrStatus::Merged && self.landed.is_none()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RefreshReport {
    /// PRs whose state was written this refresh.
    pub fetched: usize,
    pub rate_limited: bool,
    /// A state request failed (a rate limit included): the run stopped there.
    pub failed: bool,
}

fn unknown_landing(why: &str) -> Landed {
    Landed::Unknown {
        why: why.to_owned(),
    }
}

/// Whether merged `pr`'s work is on the default branch, asking GitHub to
/// compare only when it was merged into another one. `Err` is a rate limit; any
/// other failure is an unknown answer.
async fn landing(api: &Api, pr: &PrRef, raw: &RawPrState) -> Result<Landed, ApiError> {
    let default = raw
        .repository
        .as_ref()
        .and_then(|r| r.default_branch_ref.as_ref())
        .map(|b| b.name.as_str());
    let Some(default) = default else {
        return Ok(unknown_landing("GitHub reported no default branch"));
    };
    if raw.base_ref_name.as_deref() == Some(default) {
        return Ok(Landed::Yes);
    }
    let oid = raw
        .merge_commit
        .as_ref()
        .map(|c| c.oid.as_str())
        .filter(|o| matches!(o.len(), 40 | 64) && o.bytes().all(|b| b.is_ascii_hexdigit()));
    let Some(oid) = oid else {
        return Ok(unknown_landing("GitHub reported no merge commit"));
    };
    match api.compare_status(&pr.owner, &pr.repo, default, oid).await {
        Ok(status) => Ok(match status.as_deref() {
            Some("identical" | "behind") => Landed::Yes,
            Some("ahead" | "diverged") => Landed::No {
                branch: raw.base_ref_name.clone(),
            },
            _ => unknown_landing("GitHub's comparison was not understood"),
        }),
        Err(f) if matches!(f.error, ApiError::RateLimited { .. }) => Err(f.error),
        Err(_) => Ok(unknown_landing("the comparison with main failed")),
    }
}

pub struct PrStateCache {
    path: PathBuf,
    states: Mutex<HashMap<String, PrState>>,
}

impl PrStateCache {
    /// Loads `<dir>/pr-states.json` when it exists and parses.
    pub fn open(dir: impl Into<PathBuf>) -> Self {
        let path = dir.into().join(FILE);
        let states = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            path,
            states: Mutex::new(states),
        }
    }

    pub fn get(&self, url: &str) -> Option<PrState> {
        self.states.lock().unwrap().get(url).cloned()
    }

    /// The urls that need a fetch at `now`: never fetched, or old enough for
    /// what is stored (see the module docs).
    pub fn stale(&self, urls: &[String], now: DateTime<Utc>) -> Vec<String> {
        let states = self.states.lock().unwrap();
        urls.iter()
            .filter(|u| states.get(*u).is_none_or(|s| s.is_stale(now)))
            .cloned()
            .collect()
    }

    /// Fetch the stale ones among `urls`, at most `budget` PRs, in batches of
    /// [`MAX_ALIASES`], persisting after each batch; stops at a rate limit (or a
    /// failed state request) keeping what was fetched. A PR GitHub returns
    /// nothing for becomes `Unknown`, unless it was already known to be merged.
    pub async fn refresh(&self, api: &Api, urls: &[String], budget: usize) -> RefreshReport {
        let now = Utc::now();
        let mut seen = std::collections::HashSet::new();
        let wanted: Vec<PrRef> = self
            .stale(urls, now)
            .iter()
            .filter_map(|u| PrRef::parse(u))
            .filter(|p| seen.insert(p.url()))
            .take(budget)
            .collect();
        let mut report = RefreshReport::default();
        for batch in wanted.chunks(MAX_ALIASES) {
            let targets: Vec<Target> = batch.iter().map(PrRef::target).collect();
            let raws = match api.pr_states(&targets).await {
                Ok(raws) => raws,
                Err(f) => {
                    report.rate_limited = matches!(f.error, ApiError::RateLimited { .. });
                    report.failed = true;
                    break;
                }
            };
            let mut fetched = Vec::with_capacity(batch.len());
            for (pr, raw) in batch.iter().zip(raws) {
                let Some(raw) = raw else {
                    fetched.push(PrState::unknown(pr, now));
                    continue;
                };
                let mut state = PrState::from_raw(pr, &raw, now);
                if state.status == PrStatus::Merged {
                    // After a rate limit, what needs no compare is still kept.
                    match landing(api, pr, &raw).await {
                        Ok(landed) => state.landed = Some(landed),
                        Err(_) => {
                            report.rate_limited = true;
                            report.failed = true;
                            continue;
                        }
                    }
                }
                fetched.push(state);
            }
            report.fetched += fetched.len();
            self.store(fetched);
            if report.failed {
                break;
            }
        }
        report
    }

    /// Writes `fetched` over what is held and persists. Merged is final, so a
    /// missing answer never takes it back, and a yes is never replaced.
    fn store(&self, fetched: Vec<PrState>) {
        if fetched.is_empty() {
            return;
        }
        let mut states = self.states.lock().unwrap();
        for mut new in fetched {
            if let Some(old) = states.get(&new.url) {
                if old.status == PrStatus::Merged {
                    if old.landed == Some(Landed::Yes) && new.landed != Some(Landed::Yes) {
                        continue;
                    }
                    if new.status == PrStatus::Unknown {
                        new = PrState {
                            landed: Some(unknown_landing("GitHub did not answer")),
                            fetched_at: new.fetched_at,
                            ..old.clone()
                        };
                    }
                }
            }
            states.insert(new.url.clone(), new);
        }
        if let Err(e) = self.persist(&states) {
            tracing::warn!(error = %e, "could not persist the PR-state cache");
        }
    }

    fn persist(&self, states: &HashMap<String, PrState>) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(
            &tmp,
            serde_json::to_vec(states).map_err(std::io::Error::other)?,
        )?;
        std::fs::rename(&tmp, &self.path)
    }
}
