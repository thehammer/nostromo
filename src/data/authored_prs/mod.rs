//! The author's side of GitHub: every open PR the token's user wrote, kept
//! current inside a GitHub budget the feature measures, with the focus that
//! owns each one worked out, published on the local-only `authored_prs` topic.
//!
//! Carefeed's PRs arrive live from the github relay; every other repo is
//! polled, at a cadence set by who is looking (see [`budget`]). With nobody
//! looking the feature makes **no request at all**, and a Mac that never sends
//! the demand verb counts as nobody. See `docs/authored-prs.md`.
//!
//! Privacy: this module logs counts, durations, error classes and posture
//! changes only; never a title, branch, check name, login, repo, PR number,
//! URL or token. The in-memory head branch and SHA never leave the process.

pub mod actions;
pub mod auto_tell;
pub mod budget;
pub mod classify;
mod engine;
pub mod exclude;
pub mod github;
pub mod links;
pub mod memory;
pub mod merge;
pub mod notice;
pub mod ownership;
pub mod readiness;
pub(crate) mod safe_read;
pub mod snapshot;
pub mod usage;
pub mod verdicts;
pub mod wire;
pub mod working_copy;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use ownership::PrKey;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use crate::data::github_client::GithubClient;
use crate::data::relay_client::{QueueSignal, RelayStatus};
use crate::mother::MotherJob;

pub use actions::{AuthoredPrActions, ClaimError, ClaimOutcome};
pub use budget::Demand;
pub use snapshot::AuthoredPrsSnapshot;

/// Wall-clock time, injectable. Scheduling uses `tokio::time::Instant`, which
/// a test pauses; this supplies the timestamps that appear in the snapshot.
pub trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

/// The real wall clock. Production uses this one: unlike [`TokioClock`] it keeps
/// up when the Mac sleeps (a monotonic clock stops), so `generated_at`,
/// `checked_at`, `retry_at`, `resumes_at` and the rate-limit reset comparison
/// stay true.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// Wall time anchored at construction and advanced by tokio's clock, so it
/// follows `tokio::time::pause` and `advance` in a test. Tests only: it stops
/// while the Mac sleeps.
pub struct TokioClock {
    wall: DateTime<Utc>,
    mono: Instant,
}

impl TokioClock {
    pub fn new(start: DateTime<Utc>) -> Self {
        TokioClock {
            wall: start,
            mono: Instant::now(),
        }
    }
}

impl Clock for TokioClock {
    fn now(&self) -> DateTime<Utc> {
        let elapsed = Instant::now().saturating_duration_since(self.mono);
        self.wall + chrono::Duration::from_std(elapsed).unwrap_or_default()
    }
}

/// Who is looking: the highest level any live operator connection has asked
/// for. A connection that never said anything is not in the map, so with no
/// entry the demand is `idle`.
pub struct DemandBoard {
    levels: Mutex<HashMap<String, Demand>>,
    tx: watch::Sender<Demand>,
    refresh_tx: mpsc::UnboundedSender<()>,
    told_tx: mpsc::UnboundedSender<PrKey>,
    acked_tx: mpsc::UnboundedSender<PrKey>,
    merged_tx: mpsc::UnboundedSender<MergedInto>,
    look_tx: mpsc::UnboundedSender<()>,
}

/// The one key paired devices' demand is held under. Not a connection key.
const DEVICE_DEMAND: &str = "\0devices";

/// What the engine can tell a device that the Mac's snapshot does not.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceStatus {
    /// No check is made before this (GitHub's limits, the hourly cap, or the
    /// bound on looks).
    pub limited_until: Option<chrono::DateTime<chrono::Utc>>,
    /// The last request failed.
    pub failing: bool,
}

/// A PR was merged into `base` of `repo` by the Merge verb: the engine
/// re-checks the merge-ready PRs on that repo and base for conflicts.
pub(crate) struct MergedInto {
    pub repo: String,
    pub base: String,
}

pub(crate) struct DemandInputs {
    pub demand_rx: watch::Receiver<Demand>,
    pub refresh_rx: mpsc::UnboundedReceiver<()>,
    pub told_rx: mpsc::UnboundedReceiver<PrKey>,
    pub acked_rx: mpsc::UnboundedReceiver<PrKey>,
    pub merged_rx: mpsc::UnboundedReceiver<MergedInto>,
    pub look_rx: mpsc::UnboundedReceiver<()>,
}

impl DemandBoard {
    pub(crate) fn new() -> (Arc<DemandBoard>, DemandInputs) {
        let (tx, demand_rx) = watch::channel(Demand::Idle);
        let (refresh_tx, refresh_rx) = mpsc::unbounded_channel();
        let (told_tx, told_rx) = mpsc::unbounded_channel();
        let (acked_tx, acked_rx) = mpsc::unbounded_channel();
        let (merged_tx, merged_rx) = mpsc::unbounded_channel();
        let (look_tx, look_rx) = mpsc::unbounded_channel();
        (
            Arc::new(DemandBoard {
                levels: Mutex::new(HashMap::new()),
                tx,
                refresh_tx,
                told_tx,
                acked_tx,
                merged_tx,
                look_tx,
            }),
            DemandInputs {
                demand_rx,
                refresh_rx,
                told_rx,
                acked_rx,
                merged_rx,
                look_rx,
            },
        )
    }

    fn publish(&self, levels: &HashMap<String, Demand>) {
        let top = levels.values().copied().max().unwrap_or(Demand::Idle);
        self.tx.send_if_modified(|cur| {
            let changed = *cur != top;
            *cur = top;
            changed
        });
    }

    /// Connection `conn` now asks for `level` (`"visible"`, `"hidden"`,
    /// `"idle"`; anything else counts as hidden).
    pub fn set(&self, conn: &str, level: &str) {
        let mut levels = self.levels.lock().unwrap_or_else(|e| e.into_inner());
        levels.insert(conn.to_owned(), Demand::from_wire(level));
        self.publish(&levels);
    }

    /// Connection `conn` closed: its level is gone.
    pub fn remove(&self, conn: &str) {
        let mut levels = self.levels.lock().unwrap_or_else(|e| e.into_inner());
        if levels.remove(conn).is_some() {
            self.publish(&levels);
        }
    }

    /// Paired devices are (`live`) or are no longer looking. Held apart from
    /// every connection's level, so it cannot change what the Mac app asks for.
    pub fn set_device(&self, live: bool) {
        let mut levels = self.levels.lock().unwrap_or_else(|e| e.into_inner());
        if live {
            levels.insert(DEVICE_DEMAND.to_owned(), Demand::Visible);
        } else {
            levels.remove(DEVICE_DEMAND);
        }
        self.publish(&levels);
    }

    /// A device just started looking, or asked again: check now if the list is
    /// more than [`budget::LOOK_SEARCH_GAP`] old and the bounds allow it.
    pub fn look(&self) {
        let _ = self.look_tx.send(());
    }

    /// Ask for a full reconcile now (the engine may refuse, and says so in the snapshot).
    pub fn refresh(&self) {
        let _ = self.refresh_tx.send(());
    }

    /// A link or told record for this PR changed: the engine reads it again and
    /// publishes now.
    pub fn pr_changed(&self, key: PrKey) {
        let _ = self.told_tx.send(key);
    }

    /// The comments and threads of this PR were acknowledged: the engine
    /// publishes now. Reads nothing: the acknowledgement is applied to the
    /// comment facts the engine already holds when it builds the row.
    pub fn pr_acked(&self, key: PrKey) {
        let _ = self.acked_tx.send(key);
    }

    /// A PR was merged into `base` of `repo` (the Merge verb's direct merge):
    /// the engine re-checks the merge-ready PRs there for conflicts.
    pub fn merged_into(&self, repo: &str, base: &str) {
        let _ = self.merged_tx.send(MergedInto {
            repo: repo.to_owned(),
            base: base.to_owned(),
        });
    }

    /// What this Mac's own connections ask for (devices not included).
    pub fn current(&self) -> Demand {
        let levels = self.levels.lock().unwrap_or_else(|e| e.into_inner());
        levels
            .iter()
            .filter(|(k, _)| k.as_str() != DEVICE_DEMAND)
            .map(|(_, v)| *v)
            .max()
            .unwrap_or(Demand::Idle)
    }
}

/// What the engine needs to know about one open focus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusInfo {
    pub tag: String,
    pub name: String,
    /// The persona the focus runs (`cody`); empty when unknown.
    pub agent_name: String,
    pub session_id: Option<String>,
    /// The directory the session was spawned in.
    pub spawn_cwd: Option<PathBuf>,
    /// The focus's project path from the registry.
    pub project_path: Option<PathBuf>,
    /// One of the app's built-in focuses (Fred, Teri, Huey, Mother, Perri).
    pub built_in: bool,
}

impl FocusInfo {
    /// May the hand-off write to this focus? See [`is_tellable_focus`].
    pub fn tellable(&self) -> bool {
        is_tellable_focus(self.built_in, &self.agent_name)
    }
}

/// The one rule for which open focuses a PR notice may be sent to, shared by
/// the verbs (which refuse the rest), the pill (never raised for an owner that
/// cannot be told) and, through the shared fixture
/// `tests/fixtures/authored_prs/tellable_focuses.json`, the Mac's picker and
/// Tell button. Conservative on purpose: never a built-in focus and never one
/// running a Fred, Teri or Huey agent, since those hold mail, calendar or
/// personal notes and a PR notice has no business there.
pub fn is_tellable_focus(built_in: bool, agent_name: &str) -> bool {
    !built_in
        && !crate::ipc::peer::is_teri_or_fred_agent(agent_name)
        && !crate::ipc::peer::is_huey_agent(agent_name)
}

/// Lists the open focuses. Built from the session manager in `nostromd`.
pub type FocusProvider = Arc<dyn Fn() -> Vec<FocusInfo> + Send + Sync>;

/// Looks for a GitHub token again (reads files); `None` when there is still none.
pub type TokenResolver = Arc<dyn Fn() -> Option<GithubClient> + Send + Sync>;

/// Everything the engine reads, all injectable: no network, no home directory.
pub struct Deps {
    /// `https://api.github.com` in production; a local mock in a test. A
    /// constructor argument, not Perri's thread-local override.
    pub api_base: String,
    /// `None` when no token could be resolved: the feature then runs in
    /// `token: missing` and makes no request.
    pub github: Option<GithubClient>,
    /// Re-checked (at most every five minutes, only while someone watches) when
    /// `github` is `None`, so a token that appears later is picked up without
    /// a restart.
    pub token_resolver: Option<TokenResolver>,
    pub relay_status: Arc<RelayStatus>,
    /// `relay_url` and `relay_token` are both configured.
    pub relay_configured: bool,
    /// This feature's channel on the `RelayHub`, registered before the relay spawns.
    pub relay_rx: Option<mpsc::UnboundedReceiver<QueueSignal>>,
    pub jobs_rx: watch::Receiver<Vec<MotherJob>>,
    pub focuses: FocusProvider,
    /// `~/.claude/projects` in production.
    pub projects_root: PathBuf,
    pub clock: Arc<dyn Clock>,
    /// Where links, told records and the focus memory persist; `None` keeps
    /// them in memory only (tests).
    pub state_root: Option<PathBuf>,
    /// Owners (`authored_prs_exclude_orgs`) whose PRs never enter the list.
    /// Empty changes nothing.
    pub exclude_orgs: exclude::ExcludedOrgs,
    /// Work out whether each PR is ready to merge, to tell its owner
    /// (`authored_prs_auto_tell`). Off: the queries are unchanged.
    pub ready_notice: bool,
}

/// The GitHub client the engine currently holds (it can find a token after it
/// started), shared with the merge verb so both use the one token.
pub type ApiSlot = Arc<Mutex<Option<github::Api>>>;

/// The full head commit of each PR the engine holds, as of its last publish.
/// In memory, shared with the verbs only: it never reaches the wire or a log
/// (a row carries only the first 8 digits).
pub type HeadBook = Arc<Mutex<HashMap<PrKey, HeldPr>>>;

/// What the engine holds of one PR for the verbs: its full head and when the
/// request behind its last successful detail read was sent.
#[derive(Debug, Clone)]
pub struct HeldPr {
    pub head: String,
    pub read_at: Option<chrono::DateTime<chrono::Utc>>,
}

pub struct AuthoredPrsHandle {
    pub demand: Arc<DemandBoard>,
    pub store: Arc<links::AuthoredPrStore>,
    pub memory: Arc<memory::FocusMemory>,
    /// Perri's verdicts on PR heads.
    pub verdicts: Arc<verdicts::VerdictStore>,
    /// The engine's GitHub client, for the merge verb.
    pub api: ApiSlot,
    /// The full heads the engine holds, for `perri.record_verdict`.
    pub heads: HeadBook,
    /// Owners that never enter the list; the verbs refuse their repos.
    pub exclude: exclude::ExcludedOrgs,
    /// The latest snapshot; `None` until the engine publishes its first.
    pub snapshot: watch::Receiver<Option<AuthoredPrsSnapshot>>,
    /// Limits and failures, for the devices' frame.
    pub device_status: watch::Receiver<DeviceStatus>,
    pub task: tokio::task::JoinHandle<()>,
}

pub struct AuthoredPrsSource;

impl AuthoredPrsSource {
    /// Start the engine task. Publishes on change only, debounced 250 ms.
    pub fn spawn(deps: Deps) -> AuthoredPrsHandle {
        let (demand, inputs) = DemandBoard::new();
        let (tx, rx) = watch::channel(None);
        let (status_tx, device_status) = watch::channel(DeviceStatus::default());
        let (store, memory, verdicts) = match &deps.state_root {
            Some(root) => (
                Arc::new(links::AuthoredPrStore::open(root)),
                Arc::new(memory::FocusMemory::open(root)),
                Arc::new(verdicts::VerdictStore::open(root)),
            ),
            None => (
                Arc::new(links::AuthoredPrStore::in_memory()),
                Arc::new(memory::FocusMemory::in_memory()),
                Arc::new(verdicts::VerdictStore::in_memory()),
            ),
        };
        // Persisted state of an excluded owner is never read back into the list.
        let forgotten = store.forget_excluded(&deps.exclude_orgs)
            + verdicts.forget_excluded(&deps.exclude_orgs);
        if forgotten > 0 {
            tracing::info!(
                forgotten,
                "authored-prs: excluded entries left out of saved state"
            );
        }
        let exclude = deps.exclude_orgs.clone();
        let api: ApiSlot = Arc::new(Mutex::new(None));
        let heads: HeadBook = Arc::new(Mutex::new(HashMap::new()));
        let task = tokio::spawn(
            engine::Engine::new(
                deps,
                inputs,
                tx,
                engine::Shared {
                    store: Arc::clone(&store),
                    memory: Arc::clone(&memory),
                    verdicts: Arc::clone(&verdicts),
                    api: Arc::clone(&api),
                    heads: Arc::clone(&heads),
                    status: status_tx,
                },
            )
            .run(),
        );
        AuthoredPrsHandle {
            demand,
            store,
            memory,
            verdicts,
            api,
            heads,
            exclude,
            snapshot: rx,
            device_status,
            task,
        }
    }
}

#[cfg(test)]
mod tellable_tests {
    use super::is_tellable_focus;

    /// The table the Mac's picker and Tell button are tested against too, so the
    /// two sides cannot drift: what the Mac offers is what the daemon accepts.
    #[test]
    fn the_shared_table_says_which_focuses_a_notice_may_go_to() {
        let table: Vec<serde_json::Value> = serde_json::from_str(include_str!(
            "../../../tests/fixtures/authored_prs/tellable_focuses.json"
        ))
        .unwrap();
        assert!(table.len() >= 10);
        for row in table {
            let built_in = row["built_in"].as_bool().unwrap();
            let agent = row["agent"].as_str().unwrap();
            assert_eq!(
                is_tellable_focus(built_in, agent),
                row["tellable"].as_bool().unwrap(),
                "built_in={built_in} agent={agent:?}"
            );
        }
    }
}
