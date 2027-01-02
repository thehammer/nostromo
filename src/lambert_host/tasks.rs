//! The daemon's Lambert background work: a warm-up, the status sync and the
//! pull-request refresher (states, then contents: [`pr_refresh`]). Each only schedules calls into the engine and the
//! caches; no Lambert rule lives here.
//!
//! Logs carry counts and error text only: never a PR url, a PR title or a node
//! title.

use std::sync::Arc;
use std::time::Duration;

use lambert_core::clock::SystemClock;
use lambert_core::engine::{Engine, EngineConfig, EngineError};
use lambert_core::links::link_all;
use lambert_core::scan::Repository;
use lambert_core::tree::Tree;
use tokio::sync::watch;
use tokio::time::{interval_at, Instant, MissedTickBehavior};
use tracing::{info, warn};

use super::{pr_refresh, ApiFactory, Availability, LambertHost};
use crate::config::Config;
use crate::data::github_client::{GithubClient, GITHUB_API_BASE};
use crate::data::pr_contents::PrContents;
use crate::data::pr_states::{PrRef, PrStateCache, PrStatus};
use crate::mother::history::JobHistory;
use crate::mother::plan_fingerprint::FingerprintCache;
use crate::mother::plan_sources::PlanSourceLedger;
use crate::mother::MotherJob;

/// How often every node's status is recomputed from the jobs and written back.
pub const SYNC_EVERY: Duration = Duration::from_secs(60);
/// When the pull-request refresher first runs after start.
pub const PR_FIRST_RUN: Duration = Duration::from_secs(30);
/// How often it runs after that.
pub const PR_EVERY: Duration = Duration::from_secs(10 * 60);
/// Longest one refresh may take.
pub const PR_TIMEOUT: Duration = Duration::from_secs(60);
/// Most pull requests fetched per refresh, and per batch of a catch-up.
const PR_BUDGET: usize = 50;
/// Most one refresh fetches while merged pull requests nobody has checked
/// remain (they were cached before the check existed), or while the cache is
/// rebuilding.
const PR_CATCH_UP_BUDGET: usize = 500;

/// Builds the host for this daemon from its config. `ledger` is the enqueue
/// ledger (`state.plan_sources`). Fails only when the engine cannot open.
pub fn build_host(
    config: &Config,
    ledger: Option<Arc<PlanSourceLedger>>,
) -> Result<LambertHost, EngineError> {
    let root = config.lambert_root();
    let state_dir = crate::mcp::views::config::nostromo_dir().join("lambert");
    let engine = Engine::open(EngineConfig {
        root: root.clone(),
        state_dir: state_dir.clone(),
        clock: Arc::new(SystemClock),
        settings: config.lambert_settings(),
    })?;
    let uplink_url = config.uplink.as_ref().map_or("", |u| u.url.as_str());
    let availability =
        Availability::resolve(config.resolved_mode(), uplink_url, &root, engine.has_tree());
    let token_path = config.github_token_path.clone();
    let api: ApiFactory = Arc::new(move || {
        let c = GithubClient::new(token_path.as_deref()).ok()?;
        Some(crate::data::authored_prs::github::Api::new(
            c.http.clone(),
            c.token().to_owned(),
            GITHUB_API_BASE.to_owned(),
        ))
    });
    let contents = PrContents::open(state_dir.clone());
    Ok(LambertHost::new(
        engine,
        availability,
        JobHistory::new(crate::mother::mother_root()),
        FingerprintCache::default(),
        ledger,
        PrStateCache::open(state_dir),
        Some(api),
        Arc::new(|| crate::approvals::guard::process_snapshot().ok()),
    )
    .with_pr_contents(contents))
}

/// Starts the background work when this host serves the tree; otherwise does
/// nothing. Runs left `running` by a previous process are failed first.
pub fn start(host: Arc<LambertHost>, live: watch::Receiver<Vec<MotherJob>>) {
    // Not `check()`: a host rebuilding its PR states still needs the refresher.
    if host.availability != Availability::Available {
        return;
    }
    let now = host.engine.clock().now();
    match host.engine.runs().fail_leftovers("daemon_restarted", now) {
        Ok(0) => {}
        Ok(n) => info!(runs = n, "failed runs left running by the previous daemon"),
        Err(e) => warn!(error = %e, "could not fail leftover runs"),
    }
    spawn_background(host, live);
}

/// The warm-up, the sync tick and the PR refresher, each on its own task.
pub fn spawn_background(host: Arc<LambertHost>, live: watch::Receiver<Vec<MotherJob>>) {
    {
        let (host, live) = (Arc::clone(&host), live.clone());
        tokio::spawn(async move {
            let jobs = live.borrow().clone();
            if let Err(e) = tokio::task::spawn_blocking(move || host.warm(&jobs)).await {
                warn!(error = %e, "plan tree warm-up task failed");
            }
        });
    }
    {
        let (host, live) = (Arc::clone(&host), live.clone());
        tokio::spawn(async move {
            let mut tick = interval_at(Instant::now() + SYNC_EVERY, SYNC_EVERY);
            tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                if host.prs.is_rebuilding() {
                    info!("plan tree status sync held: PR states not available yet");
                    continue;
                }
                match read_open_prs(&host, &live).await {
                    Ok(urls) => info!(open_prs = urls.len(), "plan tree status sync"),
                    Err(e) => warn!(error = %e, "plan tree status sync failed"),
                }
            }
        });
    }
    tokio::spawn(async move {
        let mut tick = interval_at(Instant::now() + PR_FIRST_RUN, PR_EVERY);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            refresh_prs(&host, &live).await;
            let jobs = live.borrow().clone();
            pr_refresh::refresh(&host, &jobs).await;
        }
    });
}

/// One read of the tree on a blocking thread; the open PR urls it found. While
/// the PR-state cache is rebuilding: every linked PR url, writing nothing.
async fn read_open_prs(
    host: &Arc<LambertHost>,
    live: &watch::Receiver<Vec<MotherJob>>,
) -> Result<Vec<String>, String> {
    let jobs = live.borrow().clone();
    let host = Arc::clone(host);
    tokio::task::spawn_blocking(move || {
        if host.prs.is_rebuilding() {
            return Ok(linked_pr_urls(&host, &jobs));
        }
        host.engine
            .read_view(&host.sources(&jobs))
            .inspect(|v| host.remember_checks(v))
            .map(|v| v.open_pr_urls())
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Every pull request linked anywhere in the tree, found without the engine's
/// read, which writes statuses back.
fn linked_pr_urls(host: &LambertHost, jobs: &[MotherJob]) -> Vec<String> {
    let root = host.engine.root();
    let tree = Tree::build(&Repository::new(root.to_path_buf()).scan());
    let links = link_all(&tree, &host.sources(jobs), root);
    let mut urls: Vec<String> = tree
        .nodes()
        .iter()
        .filter_map(|f| links.node(&f.node.node_id))
        .flat_map(|l| l.prs.iter().map(|p| p.url.clone()))
        .collect();
    urls.sort();
    urls.dedup();
    urls
}

async fn refresh_prs(host: &Arc<LambertHost>, live: &watch::Receiver<Vec<MotherJob>>) {
    let Some(factory) = host.api.as_ref() else {
        return;
    };
    let Some(api) = factory() else {
        warn!("pull-request refresh skipped: no GitHub token");
        return;
    };
    let urls = match read_open_prs(host, live).await {
        Ok(u) => u,
        Err(e) => {
            warn!(error = %e, "pull-request refresh could not read the tree");
            return;
        }
    };
    host.prs.finish_rebuild(&urls);
    let mut stale = host.prs.stale(&urls, host.engine.clock().now());
    // `prs:` may hold other text, which must not use up the budget.
    stale.retain(|url| PrRef::parse(url).is_some());
    if stale.is_empty() {
        return;
    }
    // Open and new ones first, then the unchecked, then merged ones due a recheck.
    let rank = |url: &String| match host.prs.get(url) {
        Some(s) if s.is_unchecked() => 1,
        Some(s) if s.status == PrStatus::Merged => 2,
        _ => 0,
    };
    // Longest waiting first within a rank (never fetched before all), so PRs
    // that stay stale cannot hold the same slots every run.
    stale.sort_by_cached_key(|url| (rank(url), host.prs.get(url).map(|s| s.fetched_at)));
    let through_unchecked = stale
        .iter()
        .rposition(|u| rank(u) == 1)
        .map_or(0, |i| i + 1);
    stale.truncate(if host.prs.is_rebuilding() {
        PR_CATCH_UP_BUDGET
    } else {
        through_unchecked.clamp(PR_BUDGET, PR_CATCH_UP_BUDGET)
    });

    let mut fetched = 0;
    for batch in stale.chunks(PR_BUDGET) {
        let refresh = host.prs.refresh(&api, batch, PR_BUDGET);
        let Ok(report) = tokio::time::timeout(PR_TIMEOUT, refresh).await else {
            warn!(fetched, "pull-request refresh timed out");
            return;
        };
        fetched += report.fetched;
        if report.rate_limited {
            warn!(fetched, "pull-request refresh rate limited");
            return;
        }
        if report.failed {
            break;
        }
    }
    host.prs.finish_rebuild(&urls);
    if fetched < stale.len() {
        warn!(
            fetched,
            wanted = stale.len(),
            "pull-request refresh incomplete; retrying next interval"
        );
    } else {
        info!(fetched, "pull-request states refreshed");
    }
}
