//! What the hand-off verbs need from the PR list, apart from sockets and
//! sessions: the current row of a PR, the facts a notice may use, the told and
//! link records, and the suggestions "Start a session…" prefills.
//!
//! Nothing here logs: a PR's repo, number, check names, logins, focus names and
//! the message text never reach a log line. The one exception is the audit line
//! of a focus's acknowledgement (`authored-pr acknowledged` / `acknowledge
//! refused`): the focus tag, repo, number, the first 8 hex of the head and the
//! outcome or code, never a title, comment or other text.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tokio::sync::watch;

use super::auto_tell;
use super::github::{ApiError, Target};
use super::links::{key_string, AckBy, AuthoredPrStore, ClaimRefusal, NotSaved, ToldSource};
use super::memory::FocusMemory;
use super::merge::MergeBook;
use super::notice::{compose, digest};
use super::ownership::PrKey;
use super::snapshot::{valid_repo, AuthoredPr, AuthoredPrsSnapshot, Lifecycle, OwnerKind, Via};
use super::verdicts::{short_sha, Verdict, VerdictRecord, VerdictStore};
use super::wire::{AuthoredPrResult, LastTold, StartOk};
use super::working_copy::{find_transcript, first_cwd, working_copy_at};
use super::{ApiSlot, Clock, DemandBoard, HeadBook};
use crate::mother::origin::SessionHistory;

const REMEMBERED_STARTS: usize = 64;
/// How long a delivered preview stays spent, and how many are remembered.
const SENT_TTL_SECS: i64 = 600;
const REMEMBERED_SENDS: usize = 64;

/// One delivered preview: the PR, who it went to (`new` for a new session),
/// and the digest of the text.
struct SentMark {
    pr: String,
    target: String,
    digest: String,
    at: chrono::DateTime<chrono::Utc>,
}

/// Who acknowledges a PR's comments and threads (`mark_handled`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Acker {
    /// The operator, from the app's Mark as handled.
    Operator,
    /// A focus (by tag), through `nostromo.mark_pr_handled`.
    Focus(String),
}

/// What a session's claim (or release) came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimOutcome {
    /// The PR is now this focus's by claim (or already was).
    Claimed,
    /// The focus already owns it by stronger evidence (`mother_job`, `linked`).
    AlreadyOwner(&'static str),
    /// A release: whether there was a claim to remove.
    Released(bool),
}

/// Why a claim was refused: a code, and by what kind of evidence another
/// owner holds the PR (never who).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClaimError {
    pub code: &'static str,
    pub owner_via: Option<&'static str>,
}

impl ClaimError {
    fn new(code: &'static str) -> Self {
        ClaimError {
            code,
            owner_via: None,
        }
    }

    fn owned(via: &'static str) -> Self {
        ClaimError {
            code: "already_owned",
            owner_via: Some(via),
        }
    }
}

pub struct AuthoredPrActions {
    board: Arc<DemandBoard>,
    pub(super) snapshot: watch::Receiver<Option<AuthoredPrsSnapshot>>,
    store: Arc<AuthoredPrStore>,
    memory: Arc<FocusMemory>,
    projects_root: PathBuf,
    agents_dir: PathBuf,
    pub(super) clock: Arc<dyn Clock>,
    /// Perri's verdicts on PR heads.
    pub(super) verdicts: Arc<VerdictStore>,
    /// The engine's GitHub client: the Merge verb uses the same token.
    pub(super) api: ApiSlot,
    /// The full heads the engine holds. Without it (a test that feeds the
    /// snapshot itself) only the row's first 8 digits are compared.
    heads: Option<HeadBook>,
    /// Owners whose repos no verb takes: they are not in the list.
    exclude: super::exclude::ExcludedOrgs,
    /// Merges in flight and answered.
    pub(super) merges: MergeBook,
    /// The waits before each further read of a PR whose mergeability GitHub
    /// is still computing (`merge::MERGEABILITY_WAITS`).
    pub(super) mergeability_waits: Vec<std::time::Duration>,
    /// Until when the verbs' own live reads stay quiet: GitHub answered one
    /// with a rate limit and said to wait (see `remember_rate_limit`).
    pub(super) read_wait: Mutex<Option<chrono::DateTime<chrono::Utc>>>,
    starts: Mutex<VecDeque<(String, AuthoredPrResult<StartOk>)>>,
    /// Previews already sent, so a replayed send (a dropped connection and a
    /// second press) delivers nothing. A new preview of the PR re-arms it.
    sent: Mutex<VecDeque<SentMark>>,
    /// Held for a whole "start a session", so two requests with one id cannot
    /// both create a focus.
    pub start_gate: tokio::sync::Mutex<()>,
}

/// What a message is composed from, with the row it came from.
pub struct Composed {
    pub text: String,
    pub digest: String,
    pub row: AuthoredPr,
}

impl AuthoredPrActions {
    pub fn new(
        handle: &super::AuthoredPrsHandle,
        projects_root: PathBuf,
        agents_dir: PathBuf,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self::from_parts(
            Arc::clone(&handle.demand),
            handle.snapshot.clone(),
            Arc::clone(&handle.store),
            Arc::clone(&handle.memory),
            projects_root,
            agents_dir,
            clock,
        )
        .with_merge(Arc::clone(&handle.verdicts), Arc::clone(&handle.api))
        .with_heads(Arc::clone(&handle.heads))
        .with_exclusions(handle.exclude.clone())
    }

    /// Refuse the verbs for these owners' repos.
    pub fn with_exclusions(mut self, exclude: super::exclude::ExcludedOrgs) -> Self {
        self.exclude = exclude;
        self
    }

    /// Compare a verdict's head with the engine's full head, not just the 8
    /// digits a row carries.
    pub fn with_heads(mut self, heads: HeadBook) -> Self {
        self.heads = Some(heads);
        self
    }

    /// Share Perri's verdicts and the engine's GitHub client with the verbs
    /// (`from_parts` starts with an empty verdict store and no client).
    pub fn with_merge(mut self, verdicts: Arc<VerdictStore>, api: ApiSlot) -> Self {
        self.verdicts = verdicts;
        self.api = api;
        self
    }

    /// Other waits for a PR whose mergeability is still being computed (none:
    /// read once).
    pub fn with_mergeability_waits(mut self, waits: Vec<std::time::Duration>) -> Self {
        self.mergeability_waits = waits;
        self
    }

    /// The same from its parts, for a test that feeds the snapshot itself.
    pub fn from_parts(
        board: Arc<DemandBoard>,
        snapshot: watch::Receiver<Option<AuthoredPrsSnapshot>>,
        store: Arc<AuthoredPrStore>,
        memory: Arc<FocusMemory>,
        projects_root: PathBuf,
        agents_dir: PathBuf,
        clock: Arc<dyn Clock>,
    ) -> Self {
        AuthoredPrActions {
            board,
            snapshot,
            store,
            memory,
            projects_root,
            agents_dir,
            clock,
            verdicts: Arc::new(VerdictStore::in_memory()),
            api: Arc::new(Mutex::new(None)),
            heads: None,
            exclude: super::exclude::ExcludedOrgs::default(),
            merges: MergeBook::default(),
            mergeability_waits: super::merge::MERGEABILITY_WAITS.to_vec(),
            read_wait: Mutex::new(None),
            starts: Mutex::new(VecDeque::new()),
            sent: Mutex::new(VecDeque::new()),
            start_gate: tokio::sync::Mutex::new(()),
        }
    }

    pub fn store(&self) -> &Arc<AuthoredPrStore> {
        &self.store
    }

    /// The open PR `repo#number` in the latest snapshot (repo compared
    /// case-insensitively).
    pub fn row(&self, repo: &str, number: u64) -> Option<AuthoredPr> {
        let snap = self.snapshot.borrow();
        snap.as_ref()?
            .prs
            .iter()
            .find(|p| {
                p.number == number
                    && p.repo.eq_ignore_ascii_case(repo)
                    && p.lifecycle == Lifecycle::Open
            })
            .cloned()
    }

    pub fn verdicts(&self) -> &Arc<VerdictStore> {
        &self.verdicts
    }

    /// Record Perri's verdict on `head_sha` of `repo#number`. It only records:
    /// it never merges.
    ///
    /// An `approved` is only taken for the PR's **live** head, read from GitHub
    /// once, right now, the way the Merge verb reads it (the engine's snapshot
    /// is not used: its poller sleeps while no Overview is showing, so it can
    /// hold a head several pushes old). A verdict for a commit nobody has
    /// pushed would count the moment that commit became the head, and an
    /// approval that could not be checked is not taken. A `changes_requested`
    /// or `comment` can only block, so it is recorded for any head without a
    /// read; whether it is for the current head is then answered best-effort
    /// from the snapshot.
    ///
    /// Ok: whether the verdict is for the PR's current head. Error: a code,
    /// `invalid` (`repo`, `number` or `head_sha` is not valid), `pr_unknown`
    /// (GitHub has no such PR), `head_not_current`, or `unreachable` /
    /// `rate_limited` (an approval that could not be checked; nothing is
    /// recorded). A repo of an excluded owner (`authored_prs_exclude_orgs`) that
    /// passes the argument checks gets `pr_unknown` with no read, no write and
    /// no echo.
    pub async fn record_verdict(
        &self,
        repo: &str,
        number: u64,
        head_sha: &str,
        verdict: Verdict,
        by: Option<&str>,
        note: Option<&str>,
    ) -> Result<bool, &'static str> {
        let rec = VerdictRecord::new(repo, number, head_sha, verdict, self.clock.now(), by, note)
            .ok_or("invalid")?;
        // An excluded owner's PR is refused with `pr_unknown`: no read, no write,
        // no echo. Unlike an unknown repo, a `changes_requested` or `comment` for
        // it is not recorded (that would write the name to disk), so a local
        // caller can tell the two apart; that is accepted.
        if self.exclude.covers_repo(repo) {
            return Err("pr_unknown");
        }
        let current = if verdict == Verdict::Approved {
            self.live_head_is(repo, number, head_sha).await?;
            true
        } else {
            self.is_current_head(repo, number, head_sha) == Some(true)
        };
        self.verdicts.record(rec);
        // The row shows the verdict when the poller is active: publish (the
        // engine reads the PR again).
        self.board.pr_changed(PrKey {
            repo: repo.to_ascii_lowercase(),
            number,
        });
        Ok(current)
    }

    /// One live read of the PR: is `head_sha` its head on GitHub right now?
    /// Never from the snapshot. It honours the engine's rate-limit pause, and
    /// the wait GitHub gave the verbs' own last read (so a looping agent
    /// cannot spend the allowance), and reuses the Merge verb's read.
    async fn live_head_is(
        &self,
        repo: &str,
        number: u64,
        head_sha: &str,
    ) -> Result<(), &'static str> {
        if self.rate_limited_now() {
            return Err("rate_limited");
        }
        let api = self
            .api
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .ok_or("unreachable")?;
        let target = Target {
            repo: repo.to_owned(),
            number,
        };
        match api.detail_for_merge(&target).await {
            Ok(Some(live)) if live.head_ref_oid == head_sha => Ok(()),
            Ok(Some(_)) => Err("head_not_current"),
            Ok(None) => Err("pr_unknown"),
            Err(f) => Err(match f.error {
                ApiError::RateLimited { .. } => {
                    self.remember_rate_limit(&f);
                    "rate_limited"
                }
                _ => "unreachable",
            }),
        }
    }

    /// Is `head_sha` the head the snapshot holds for `repo#number`? `None`: the
    /// PR is not in the snapshot.
    fn is_current_head(&self, repo: &str, number: u64, head_sha: &str) -> Option<bool> {
        let row = self.row_any(repo, number)?;
        Some(match &self.heads {
            Some(book) => {
                let key = PrKey {
                    repo: row.repo.to_ascii_lowercase(),
                    number,
                };
                let book = book.lock().unwrap_or_else(|e| e.into_inner());
                book.get(&key).is_some_and(|held| held.head == head_sha)
            }
            None => match (row.head_sha_short.as_deref(), short_sha(head_sha)) {
                (Some(held), Some(given)) => held == given,
                _ => false,
            },
        })
    }

    /// Compose the message from the current facts. Error: a wire code.
    pub fn compose_for(&self, repo: &str, number: u64) -> Result<Composed, &'static str> {
        let row = self.row(repo, number).ok_or("unknown_pr")?;
        let facts = auto_tell::facts_of(&row);
        let text = compose(&facts).map_err(|e| e.code())?;
        Ok(Composed {
            digest: digest(&text),
            text,
            row,
        })
    }

    pub fn last_told(row: &AuthoredPr) -> Option<LastTold> {
        row.told.as_ref().map(|t| LastTold {
            name: t.name.clone(),
            at: t.at,
        })
    }

    pub(super) fn changed(&self, row: &AuthoredPr) {
        self.board.pr_changed(PrKey {
            repo: row.repo.to_ascii_lowercase(),
            number: row.number,
        });
    }

    /// A PR was merged into `base` of `repo` by the Merge verb: the engine
    /// checks the merge-ready PRs on that base for conflicts.
    pub(super) fn merged_into(&self, repo: &str, base: &str) {
        self.board.merged_into(repo, base);
    }

    /// The operator told the owner of `row` (a Tell click): remember it, and
    /// acknowledge the PR's comments and threads in the same write, then publish.
    pub fn record_told(&self, row: &AuthoredPr, tag: &str) {
        let head = self.full_head(row);
        let now = self.clock.now();
        self.store.told_by_operator(
            &key_string(&row.repo, row.number),
            tag,
            now,
            &row.attention_key,
            self.read_time(row).min(now),
            head.as_deref(),
        );
        self.changed(row);
    }

    /// The owner of the PR was told about the state `attention_key` names
    /// (by the notice engine, without a click): remember it and publish, as
    /// [`record_told`](Self::record_told) does for a click, but acknowledge
    /// nothing: the operator has seen nothing. The key is the one the notice
    /// was made from, which may no longer be the row's.
    pub fn record_told_key(&self, repo: &str, number: u64, tag: &str, attention_key: &str) {
        self.store.told(
            &key_string(repo, number),
            tag,
            self.clock.now(),
            attention_key,
            ToldSource::Auto,
        );
        self.board.pr_changed(PrKey {
            repo: repo.to_ascii_lowercase(),
            number,
        });
    }

    /// The owner of the PR was told it is ready to merge at `head`: remember
    /// it and publish. Reads nothing from GitHub.
    pub fn record_ready_told(&self, repo: &str, number: u64, tag: &str, head: &str) {
        self.store
            .ready_told(&key_string(repo, number), tag, head, self.clock.now());
        // Not `pr_changed`: that would cost a GitHub read.
        self.board.pr_acked(PrKey {
            repo: repo.to_ascii_lowercase(),
            number,
        });
    }

    /// Acknowledge the open PR's comments and threads: what they hold of it in
    /// Needs you stops holding it until something new arrives. Reads nothing
    /// from GitHub, writes nothing there, tells no focus and leaves the told
    /// record alone. Error: a wire code. `Ok(true)` when the acknowledgement
    /// advanced, `Ok(false)` when an existing one already covers everything
    /// this caller may acknowledge.
    ///
    /// The acknowledgement is dated by what the daemon had read of the PR (its
    /// last successful detail read), never later, so a review submitted after
    /// that read is not swallowed.
    ///
    /// `seen` is, for the operator, the (new comments, unresolved threads) the
    /// app showed: when the row differs now the answer is `changed` and nothing
    /// is written. A focus may only handle a PR it owns (`not_your_pr`), and
    /// only activity up to the last time THAT focus was told about the PR (an
    /// operator Tell click or an auto-tell to its tag): a focus never told is
    /// `not_told`, and the acknowledgement is dated no later than that tell.
    /// A claim alone is no tell. A failed save of the record is `not_saved`
    /// and changes nothing.
    pub fn mark_handled(
        &self,
        repo: &str,
        number: u64,
        by: Acker,
        seen: Option<(u32, u32)>,
    ) -> Result<bool, &'static str> {
        // An excluded owner's repo is not in the list: no write, no echo, no log.
        if self.exclude.covers_repo(repo) {
            return Err("unknown_pr");
        }
        let result = self.acknowledge_row(repo, number, &by, seen);
        if let Acker::Focus(tag) = &by {
            let row = self.row(repo, number);
            let head = row.as_ref().and_then(|r| self.full_head(r));
            log_acknowledgement(tag, row.as_ref(), head.as_deref(), &result);
        }
        result
    }

    fn acknowledge_row(
        &self,
        repo: &str,
        number: u64,
        by: &Acker,
        seen: Option<(u32, u32)>,
    ) -> Result<bool, &'static str> {
        let row = self.row(repo, number).ok_or("unknown_pr")?;
        let key = key_string(&row.repo, row.number);
        let read = self.read_time(&row);
        let (ack_by, tag, at) = match by {
            Acker::Operator => {
                if seen.is_some_and(|s| s != (row.new_comments, row.unresolved_threads)) {
                    return Err("changed");
                }
                (AckBy::Operator, None, read.min(self.clock.now()))
            }
            Acker::Focus(tag) => {
                let owns = row.owner.tag.as_deref() == Some(tag.as_str())
                    && matches!(
                        row.owner.kind,
                        OwnerKind::MotherJob | OwnerKind::Linked | OwnerKind::OnBranch
                    );
                if !owns {
                    return Err("not_your_pr");
                }
                let told = self
                    .store
                    .get(&key)
                    .and_then(|e| e.told)
                    .filter(|t| t.tag == *tag)
                    .ok_or("not_told")?;
                (AckBy::Focus, Some(tag.as_str()), read.min(told.at))
            }
        };
        let head = self.full_head(&row);
        let advanced = self
            .store
            .acknowledge(&key, ack_by, tag, at, head.as_deref())
            .map_err(|NotSaved| "not_saved")?;
        self.board.pr_acked(PrKey {
            repo: row.repo.to_ascii_lowercase(),
            number: row.number,
        });
        Ok(advanced)
    }

    /// The full head SHA the engine holds for `row`, when it holds one.
    fn full_head(&self, row: &AuthoredPr) -> Option<String> {
        let book = self.heads.as_ref()?;
        let key = PrKey {
            repo: row.repo.to_ascii_lowercase(),
            number: row.number,
        };
        book.lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .map(|held| held.head.clone())
    }

    /// What the daemon had read of `row`: the time the request behind its last
    /// successful detail read was sent. An acknowledgement is never dated later,
    /// so a review submitted after that read is not swallowed. Without the
    /// engine's book (a test that feeds the verbs alone) it is the clock; with
    /// it and no read yet, the epoch (nothing was read, so nothing is covered).
    fn read_time(&self, row: &AuthoredPr) -> chrono::DateTime<chrono::Utc> {
        let Some(book) = self.heads.as_ref() else {
            return self.clock.now();
        };
        let key = PrKey {
            repo: row.repo.to_ascii_lowercase(),
            number: row.number,
        };
        book.lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .and_then(|held| held.read_at)
            .unwrap_or(chrono::DateTime::UNIX_EPOCH)
    }

    /// Link the PR to `tag`, or unlink it (`None`). `false` when the PR is not
    /// in the list.
    pub fn set_link(&self, repo: &str, number: u64, tag: Option<&str>) -> bool {
        let Some(row) = self.row(repo, number) else {
            return false;
        };
        let key = key_string(&row.repo, row.number);
        match tag {
            Some(tag) => self.store.link(&key, tag, self.clock.now()),
            None => {
                self.store.unlink(&key, self.clock.now());
            }
        }
        self.changed(&row);
        true
    }

    /// A session's claim on `repo#number` for `tag` (`claim: true`), or its
    /// release (`claim: false`). Reads nothing from GitHub. A claim never
    /// takes a PR from another owner and never undoes the user's choice; the
    /// rules, in order, are in `docs/authored-prs.md`.
    pub fn claim_pr(
        &self,
        repo: &str,
        number: u64,
        tag: &str,
        claim: bool,
    ) -> Result<ClaimOutcome, ClaimError> {
        // An excluded owner's repo is not in the list: no write, no echo.
        if self.exclude.covers_repo(repo) {
            return Err(ClaimError::new("pr_unknown"));
        }
        let key = key_string(repo, number);
        let pr_key = PrKey {
            repo: repo.to_ascii_lowercase(),
            number,
        };
        if !claim {
            return match self.store.release_claim(&key, tag) {
                Ok(released) => {
                    if released {
                        self.board.pr_changed(pr_key);
                    }
                    Ok(ClaimOutcome::Released(released))
                }
                Err(_) => Err(ClaimError::new("not_your_claim")),
            };
        }
        let row = self
            .row(repo, number)
            .ok_or(ClaimError::new("pr_unknown"))?;
        let entry = self.store.get(&key).unwrap_or_default();
        let owned = |via| ClaimError::owned(via);
        if let Some(l) = &entry.link {
            return if l.tag == tag {
                Ok(ClaimOutcome::AlreadyOwner("linked"))
            } else {
                Err(owned("linked"))
            };
        }
        if entry.withdrawn.is_some() {
            return Err(ClaimError::new("released_by_user"));
        }
        let owner = &row.owner;
        let same = owner.tag.as_deref() == Some(tag);
        let mut replaceable = None;
        match owner.kind {
            OwnerKind::MotherJob if same => return Ok(ClaimOutcome::AlreadyOwner("mother_job")),
            OwnerKind::MotherJob => return Err(owned("mother_job")),
            OwnerKind::Ambiguous => return Err(ClaimError::new("ambiguous")),
            OwnerKind::OnBranch if !same => return Err(owned("on_branch")),
            OwnerKind::Closed => match owner.via {
                Some(Via::Claimed) => replaceable = owner.tag.as_deref(),
                Some(Via::MotherJob) => return Err(owned("mother_job")),
                _ => return Err(owned("linked")),
            },
            OwnerKind::Linked if owner.via == Some(Via::Claimed) => {
                return if same {
                    Ok(ClaimOutcome::Claimed)
                } else {
                    Err(owned("claimed"))
                };
            }
            OwnerKind::Linked => return Err(owned("linked")),
            OwnerKind::OnBranch | OwnerKind::Unknown => {}
        }
        match self.store.claim(&key, tag, self.clock.now(), replaceable) {
            Ok(wrote) => {
                if wrote {
                    self.board.pr_changed(pr_key);
                }
                Ok(ClaimOutcome::Claimed)
            }
            Err(ClaimRefusal::Linked { same_tag: true }) => {
                Ok(ClaimOutcome::AlreadyOwner("linked"))
            }
            Err(ClaimRefusal::Linked { same_tag: false }) => Err(owned("linked")),
            Err(ClaimRefusal::Withdrawn) => Err(ClaimError::new("released_by_user")),
            Err(ClaimRefusal::ClaimedByOther) => Err(owned("claimed")),
        }
    }

    /// The result an earlier `start` with this id gave.
    pub fn remembered_start(&self, request_id: &str) -> Option<AuthoredPrResult<StartOk>> {
        self.starts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(id, _)| id == request_id)
            .map(|(_, r)| r.clone())
    }

    pub fn remember_start(&self, request_id: &str, result: &AuthoredPrResult<StartOk>) {
        let mut g = self.starts.lock().unwrap_or_else(|e| e.into_inner());
        g.push_back((request_id.to_owned(), result.clone()));
        while g.len() > REMEMBERED_STARTS {
            g.pop_front();
        }
    }

    /// Spend the preview (`repo#number`, `target`, `digest`) before delivering
    /// it. `false` when it was already spent in the last ten minutes and not
    /// previewed again since: the caller answers `already_sent` and delivers
    /// nothing. Taken and checked in one step, so two sends at once cannot
    /// both pass. Give it back with [`release_send`](Self::release_send) when
    /// the delivery fails.
    pub fn claim_send(&self, repo: &str, number: u64, target: &str, digest: &str) -> bool {
        let now = self.clock.now();
        let pr = key_string(repo, number);
        let mut g = self.sent.lock().unwrap_or_else(|e| e.into_inner());
        g.retain(|m| now - m.at < chrono::Duration::seconds(SENT_TTL_SECS));
        if g.iter()
            .any(|m| m.pr == pr && m.target == target && m.digest == digest)
        {
            return false;
        }
        g.push_back(SentMark {
            pr,
            target: target.to_owned(),
            digest: digest.to_owned(),
            at: now,
        });
        while g.len() > REMEMBERED_SENDS {
            g.pop_front();
        }
        true
    }

    /// Undo [`claim_send`](Self::claim_send): nothing was delivered.
    pub fn release_send(&self, repo: &str, number: u64, target: &str, digest: &str) {
        let pr = key_string(repo, number);
        self.sent
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|m| !(m.pr == pr && m.target == target && m.digest == digest));
    }

    /// The PR was previewed again: its earlier sends are no longer spent.
    pub fn rearm_sends(&self, repo: &str, number: u64) {
        let pr = key_string(repo, number);
        self.sent
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|m| m.pr != pr);
    }

    /// Is `agent` a name `~/.claude/agents` offers?
    pub fn agent_is_known(&self, agent: &str) -> bool {
        !agent.is_empty()
            && agent
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            && self.agents_dir.join(format!("{agent}.md")).is_file()
    }

    /// A folder to offer for a new session, only when sure: the closed owner's
    /// starting folder, or an open focus's checkout, and only when its origin
    /// is the PR's repo. `open_projects` are the open focuses' project paths.
    pub fn suggest_folder(
        &self,
        row: &AuthoredPr,
        history: &SessionHistory,
        open_projects: &[PathBuf],
    ) -> Option<String> {
        let repo = row.repo.to_ascii_lowercase();
        let is_repo = |p: &Path| working_copy_at(p).repo.as_deref() == Some(repo.as_str());
        if row.owner.kind == OwnerKind::Closed {
            if let Some(tag) = row.owner.tag.as_deref() {
                let newest = history
                    .entries()
                    .into_iter()
                    .filter(|(t, _, _)| t == tag)
                    .max_by_key(|(_, _, seen)| *seen);
                let folder = newest
                    .and_then(|(_, sid, _)| find_transcript(&self.projects_root, &sid))
                    .and_then(|t| first_cwd(&t))
                    .filter(|p| is_repo(p));
                if let Some(folder) = folder {
                    return Some(folder.to_string_lossy().into_owned());
                }
            }
        }
        open_projects
            .iter()
            .find(|p| p.is_absolute() && p.is_dir() && is_repo(p))
            .map(|p| p.to_string_lossy().into_owned())
    }

    /// The closed owner's agent, from the focus memory.
    pub fn suggest_agent(&self, row: &AuthoredPr) -> Option<String> {
        if row.owner.kind != OwnerKind::Closed {
            return None;
        }
        self.memory
            .get(row.owner.tag.as_deref()?)
            .map(|m| m.agent_name)
            .filter(|a| self.agent_is_known(a))
    }
}

/// The audit line of a focus's acknowledgement. Closed facts only: the focus
/// tag (cleaned), the repo and number of a listed PR, the first 8 hex of its
/// head and the outcome or refusal code; never a title, comment or other text.
fn log_acknowledgement(
    tag: &str,
    row: Option<&AuthoredPr>,
    head: Option<&str>,
    result: &Result<bool, &'static str>,
) {
    let tag = Some(tag)
        .filter(|t| {
            !t.is_empty()
                && t.len() <= 64
                && t.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        })
        .unwrap_or("invalid");
    let (repo, number) = row
        .filter(|r| valid_repo(&r.repo))
        .map_or(("none", 0), |r| (r.repo.as_str(), r.number));
    let head = head
        .and_then(|h| h.get(..8))
        .filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))
        .unwrap_or("none");
    match result {
        Ok(advanced) => tracing::info!(
            focus = %tag,
            repo = %repo,
            number,
            head = %head,
            outcome = if *advanced { "acknowledged" } else { "unchanged" },
            "authored-pr acknowledged"
        ),
        Err(code) => tracing::info!(
            focus = %tag,
            repo = %repo,
            number,
            head = %head,
            code = *code,
            "authored-pr acknowledge refused"
        ),
    }
}
