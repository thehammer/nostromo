//! `NostromoSources`: Nostromo's answer to `lambert_core::sources::LinkSources`.
//!
//! A straight translation of facts Nostromo already holds into the crate's
//! host-neutral types. It decides nothing about status, links or gates; that is
//! `lambert-core`'s. Nothing here reaches the network: pull-request facts come
//! from the cache the daemon refreshes elsewhere.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use lambert_core::sources::{
    DocPrint, JobFacts, JobState, Landed, LinkSources, LooseEndsFact, PrFacts, PrNamesFact,
    PrStatus,
};

use super::LambertHost;
use crate::data::pr_contents::PrContents;
use crate::data::pr_states::{self, PrRef, PrStateCache};
use crate::mother::history::{HistoricJob, HistorySnapshot};
use crate::mother::plan_fingerprint::{Fingerprint, FingerprintCache};
use crate::mother::plan_sources::PlanSourceLedger;
use crate::mother::MotherJob;

/// What an adapter given no cache of pull-request contents answers from.
static NO_CONTENTS: LazyLock<PrContents> = LazyLock::new(PrContents::default);

/// The job and pull-request facts Lambert links work through, as of the moment
/// it was built. Jobs are translated up front; plan and PR lookups answer from
/// the borrowed caches.
pub struct NostromoSources<'a> {
    jobs: Vec<JobFacts>,
    fingerprints: &'a FingerprintCache,
    prs: &'a PrStateCache,
    contents: &'a PrContents,
}

impl<'a> NostromoSources<'a> {
    /// `history` is every record Mother holds (live and archived); `live` is
    /// the freshest feed, which wins by id over the record on disk and adds any
    /// job the history has not seen yet.
    pub fn build(
        history: &HistorySnapshot,
        live: &[MotherJob],
        ledger: Option<&PlanSourceLedger>,
        fingerprints: &'a FingerprintCache,
        prs: &'a PrStateCache,
    ) -> Self {
        let mut seen = HashSet::new();
        let mut jobs = Vec::with_capacity(history.jobs.len() + live.len());
        for historic in &history.jobs {
            if !seen.insert(historic.job.id.as_str()) {
                continue;
            }
            let fresh = live.iter().find(|j| j.id == historic.job.id);
            jobs.push(job_facts(historic, fresh, ledger, fingerprints));
        }
        for job in live {
            if !seen.insert(job.id.as_str()) {
                continue;
            }
            let bare = HistoricJob {
                job: job.clone(),
                plan_copy: None,
                plan_source: None,
                retry_count: 0,
                escalation_count: 0,
                archived: false,
            };
            jobs.push(job_facts(&bare, None, ledger, fingerprints));
        }
        Self {
            jobs,
            fingerprints,
            prs,
            contents: &NO_CONTENTS,
        }
    }

    /// Answers what pull requests hold from `contents`.
    pub fn with_contents(mut self, contents: &'a PrContents) -> Self {
        self.contents = contents;
        self
    }
}

impl LinkSources for NostromoSources<'_> {
    fn jobs(&self) -> &[JobFacts] {
        &self.jobs
    }

    fn doc_print(&self, path: &Path) -> Option<DocPrint> {
        self.fingerprints.of(path).map(doc_print)
    }

    fn canonical_pr(&self, raw: &str) -> Option<String> {
        canonical_pr(raw)
    }

    fn pr(&self, canonical_url: &str) -> Option<PrFacts> {
        pr_facts(self.prs, canonical_url)
    }

    fn pr_names(&self, canonical_url: &str) -> PrNamesFact {
        self.contents.pr_names(canonical_url)
    }

    fn loose_ends(&self, canonical_url: &str) -> LooseEndsFact {
        self.contents.loose_ends(canonical_url)
    }
}

/// The same facts as [`NostromoSources`], but owning its hold on the host's
/// caches, so a framer run that outlives the tool call can keep using it.
pub struct OwnedSources {
    host: Arc<LambertHost>,
    jobs: Vec<JobFacts>,
}

impl OwnedSources {
    /// The job facts as of now (see [`LambertHost::sources`]).
    pub fn build(host: &Arc<LambertHost>, live: &[MotherJob]) -> Self {
        Self {
            jobs: host.sources(live).jobs().to_vec(),
            host: Arc::clone(host),
        }
    }
}

impl LinkSources for OwnedSources {
    fn jobs(&self) -> &[JobFacts] {
        &self.jobs
    }

    fn doc_print(&self, path: &Path) -> Option<DocPrint> {
        self.host.fingerprints.of(path).map(doc_print)
    }

    fn canonical_pr(&self, raw: &str) -> Option<String> {
        canonical_pr(raw)
    }

    fn pr(&self, canonical_url: &str) -> Option<PrFacts> {
        pr_facts(&self.host.prs, canonical_url)
    }

    fn pr_names(&self, canonical_url: &str) -> PrNamesFact {
        self.host.contents.pr_names(canonical_url)
    }

    fn loose_ends(&self, canonical_url: &str) -> LooseEndsFact {
        self.host.contents.loose_ends(canonical_url)
    }
}

fn canonical_pr(raw: &str) -> Option<String> {
    PrRef::parse(raw).map(|p| p.url())
}

fn pr_facts(prs: &PrStateCache, canonical_url: &str) -> Option<PrFacts> {
    let state = prs.get(canonical_url)?;
    Some(PrFacts {
        url: state.url,
        title: Some(state.title),
        status: match state.status {
            pr_states::PrStatus::Open => PrStatus::Open,
            pr_states::PrStatus::Merged => PrStatus::Merged,
            pr_states::PrStatus::Closed => PrStatus::Closed,
            pr_states::PrStatus::Unknown => PrStatus::Unknown,
        },
        merged_at: state.merged_at,
        updated_at: state.updated_at,
        landed: match state.landed {
            Some(pr_states::Landed::Yes) => Landed::Yes,
            Some(pr_states::Landed::No { branch }) => Landed::No { branch },
            Some(pr_states::Landed::Unknown { why }) => Landed::Unknown { why },
            None => Landed::Unknown {
                why: "not checked yet".to_string(),
            },
        },
    })
}

/// One job's facts: the live record when there is one (it is fresher), with
/// the history's plan copy, counts and plan source.
fn job_facts(
    historic: &HistoricJob,
    fresh: Option<&MotherJob>,
    ledger: Option<&PlanSourceLedger>,
    fingerprints: &FingerprintCache,
) -> JobFacts {
    let job = fresh.unwrap_or(&historic.job);
    JobFacts {
        id: job.id.clone(),
        title: job.title.clone(),
        state: job_state(&job.state),
        created_at: job.created_at,
        started_at: job.started_at,
        finished_at: job.finished_at,
        pr_url: job
            .pr_url
            .as_deref()
            .and_then(PrRef::parse)
            .map(|p| p.url()),
        retry_count: historic.retry_count,
        escalation_count: historic.escalation_count,
        plan: historic
            .plan_copy
            .as_deref()
            .and_then(|p| fingerprints.of(p))
            .map(doc_print),
        plan_source: ledger
            .and_then(|l| l.get(&job.id))
            .or_else(|| historic.plan_source.as_deref().map(PathBuf::from)),
    }
}

fn job_state(state: &str) -> JobState {
    match state {
        "queued" => JobState::Queued,
        "ready" => JobState::Ready,
        "running" => JobState::Running,
        "awaiting" => JobState::Awaiting,
        "succeeded" => JobState::Succeeded,
        "failed" => JobState::Failed,
        "cancelled" => JobState::Cancelled,
        _ => JobState::Unknown,
    }
}

fn doc_print(fp: Fingerprint) -> DocPrint {
    DocPrint {
        sha256: fp.sha256,
        first_heading: fp.first_heading,
        node_ids: fp.node_ids,
        asks_for_loose_ends: fp.asks_for_loose_ends,
    }
}
