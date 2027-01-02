//! The host side of Lambert, the plan tree.
//!
//! Lambert's logic lives in its own repo (`github.com/thehammer/lambert`) as
//! the crate `lambert-core`, pinned in `Cargo.toml` by git `rev`, the way Hudson
//! and Jonesy are. Everything under this module is **host-side** (B13):
//! Nostromo translates its own facts (Mother's jobs, the cached pull-request
//! states, the plan files on disk) into the crate's host-neutral types, guards
//! the calls and wires them to the daemon. **No Lambert rule lives here**: how
//! a node's status is derived, how a job links to a node, what a gate is, all
//! belong to `lambert-core`. If the crate lacks something or a rule looks
//! wrong, the fix is a change in the lambert repo and a new pin, not code here.
//!
//! To bump the pin, change the `rev` on the `lambert-core` line in
//! `Cargo.toml` to the full SHA of a commit on lambert `main`, then refresh
//! `Cargo.lock` (`rwx sandbox exec -- cargo update -p lambert-core`).
//!
//! * [`caller`]: who may write the tree. A Mother worker may not (B6).
//! * [`sources`]: [`sources::NostromoSources`], the adapter that implements
//!   the crate's `LinkSources` trait over Nostromo's Mother and GitHub facts.
//! * [`LambertHost`] (here): the engine plus the caches the adapter reads, the
//!   availability answer (B7) and the process table the write guard consults.
//!
//! **Threading.** The engine does synchronous file I/O (scan, front-matter
//! write-back, its own state files). Async callers must run engine calls,
//! [`LambertHost::warm`] included, under `tokio::task::spawn_blocking`.

pub mod caller;
pub mod cli;
pub mod notifier;
pub mod runner;
pub mod sources;
pub mod tasks;

use std::path::Path;
use std::sync::Arc;

use lambert_core::engine::Engine;
use lambert_core::events::summarize::Summarizer;
use lambert_core::framer::claude::ClaudeStepper;
use lambert_core::framer::runner::HeadlessRunner;
use lambert_core::framer::summarizer::ClaudeSummarizer;
use lambert_core::framer::{FrameEngine, FrameNotifier, FrameStepper, RunNotice};
use serde_json::{json, Value};

use crate::config::DaemonMode;
use crate::data::authored_prs::github::Api;
use crate::data::pr_states::PrStateCache;
use crate::env_access::broker::ProcessSource;
use crate::mother::history::JobHistory;
use crate::mother::plan_fingerprint::FingerprintCache;
use crate::mother::plan_sources::PlanSourceLedger;
use crate::mother::MotherJob;
use crate::terminal::offers::OfferCaller;

use notifier::{NoticePort, SessionNotifier};
use runner::ProcessRunner;
use sources::NostromoSources;

/// Builds a GitHub client for refreshing pull-request states, or `None` when
/// there is no token.
pub type ApiFactory = Arc<dyn Fn() -> Option<Api> + Send + Sync>;

/// Whether this daemon serves the tree (B7): only the primary does, and only
/// when the lambert root has a place for root nodes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    Available,
    /// Every `lambert.*` tool answers `not_on_this_host` with this detail.
    NotOnThisHost {
        detail: String,
    },
}

impl Availability {
    /// `uplink_url` is `[uplink] url`, the primary's address on a satellite.
    pub fn resolve(mode: DaemonMode, uplink_url: &str, root: &Path, has_tree: bool) -> Self {
        match mode {
            DaemonMode::Satellite if has_tree => Self::Available,
            DaemonMode::Satellite => Self::NotOnThisHost {
                detail: format!(
                    "the plan tree lives on {}",
                    uplink_host(uplink_url).unwrap_or("the primary")
                ),
            },
            DaemonMode::Primary if !has_tree => Self::NotOnThisHost {
                detail: format!(
                    "no docs/prds or .claude/prds under {}; set [lambert] root",
                    root.display()
                ),
            },
            DaemonMode::Primary => Self::Available,
        }
    }
}

/// The host part of `ws://<host>[:port][/path]`, if there is one.
fn uplink_host(url: &str) -> Option<&str> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit_once('@').map_or(authority, |(_, a)| a);
    let host = match authority.strip_prefix('[') {
        // `[::1]:47101`
        Some(v6) => v6.split_once(']')?.0,
        None => authority.split(':').next()?,
    };
    (!host.is_empty() && !host.contains(char::is_whitespace)).then_some(host)
}

/// The engine and everything the host side feeds it.
pub struct LambertHost {
    pub engine: Arc<Engine>,
    /// `lambert.frame`. Without a stepper it still validates and answers
    /// `not_supported`.
    pub framer: FrameEngine,
    /// What `lambert.summarize_lineage` calls; `None` when there is no
    /// `claude` CLI on this host.
    pub summarizer: Option<Arc<dyn Summarizer>>,
    pub availability: Availability,
    pub jobs: JobHistory,
    pub fingerprints: FingerprintCache,
    pub ledger: Option<Arc<PlanSourceLedger>>,
    pub prs: PrStateCache,
    pub api: Option<ApiFactory>,
    pub processes: ProcessSource,
}

impl LambertHost {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        engine: impl Into<Arc<Engine>>,
        availability: Availability,
        jobs: JobHistory,
        fingerprints: FingerprintCache,
        ledger: Option<Arc<PlanSourceLedger>>,
        prs: PrStateCache,
        api: Option<ApiFactory>,
        processes: ProcessSource,
    ) -> Self {
        let engine = engine.into();
        Self {
            framer: FrameEngine::new(
                Arc::clone(&engine),
                None,
                Arc::new(NoNotifier),
                None,
                engine.settings().clone(),
            ),
            summarizer: None,
            engine,
            availability,
            jobs,
            fingerprints,
            ledger,
            prs,
            api,
            processes,
        }
    }

    /// Gives the host a framer: `runner` is the `claude` CLI runner, or why
    /// there is none. With no CLI one `warn!` is logged and the host keeps no
    /// stepper and no summarizer: `lambert.frame` and
    /// `lambert.summarize_lineage` then answer `not_supported`. `port` carries
    /// the notice a finished run leaves for the session that started it.
    pub fn with_claude(
        mut self,
        runner: anyhow::Result<ProcessRunner>,
        port: Arc<dyn NoticePort>,
    ) -> Self {
        let (stepper, summarizer) = match runner {
            Ok(runner) => {
                let runner: Arc<dyn HeadlessRunner> = Arc::new(runner);
                let settings = self.engine.settings();
                let root = self.engine.root().to_path_buf();
                let stepper: Arc<dyn FrameStepper> = Arc::new(ClaudeStepper::new(
                    Arc::clone(&runner),
                    settings,
                    root.clone(),
                ));
                let summarizer: Arc<dyn Summarizer> =
                    Arc::new(ClaudeSummarizer::new(runner, settings, root));
                (Some(stepper), Some(summarizer))
            }
            Err(e) => {
                tracing::warn!(error = %e, "no claude CLI found: lambert.frame and lambert.summarize_lineage are off");
                (None, None)
            }
        };
        self.framer = FrameEngine::new(
            Arc::clone(&self.engine),
            stepper,
            Arc::new(SessionNotifier::new(port)),
            summarizer.clone(),
            self.engine.settings().clone(),
        );
        self.summarizer = summarizer;
        self
    }

    /// `Ok` when this host serves the tree and can do so now; otherwise the
    /// `{ "error", "detail" }` answer every tool gives: `not_on_this_host`, or
    /// `pr_states_not_available` while the PR-state cache is rebuilding (any
    /// read of the tree writes statuses back).
    pub fn check(&self) -> Result<(), Value> {
        match &self.availability {
            Availability::Available if self.prs.is_rebuilding() => Err(json!({
                "error": "pr_states_not_available",
                "detail": "PR states not available yet",
            })),
            Availability::Available => Ok(()),
            Availability::NotOnThisHost { detail } => {
                Err(json!({ "error": "not_on_this_host", "detail": detail }))
            }
        }
    }

    /// Refuses a Mother worker's write; see [`caller::require_write`].
    pub fn require_write(&self, caller: &OfferCaller) -> Result<(), Value> {
        caller::require_write(&self.processes, caller)
    }

    /// The adapter over every job Mother holds, with `live` (the freshest
    /// feed) winning by id.
    pub fn sources(&self, live: &[MotherJob]) -> NostromoSources<'_> {
        NostromoSources::build(
            &self.jobs.all(),
            live,
            self.ledger.as_deref(),
            &self.fingerprints,
            &self.prs,
        )
    }

    /// One full read of the tree, so the first tool call does not fingerprint
    /// every plan copy. A failure is logged: the next real call will meet it.
    /// Skipped while the PR-state cache is rebuilding.
    pub fn warm(&self, live: &[MotherJob]) {
        if self.prs.is_rebuilding() {
            return;
        }
        if let Err(e) = self.engine.read_view(&self.sources(live)) {
            tracing::warn!(error = %e, "could not warm the plan tree");
        }
    }
}

/// The notifier of a host with no framer wired: nothing is ever started, so
/// nothing finishes.
struct NoNotifier;

impl FrameNotifier for NoNotifier {
    fn run_finished(&self, _tag: Option<&str>, _notice: RunNotice) -> Result<(), String> {
        Ok(())
    }
}
