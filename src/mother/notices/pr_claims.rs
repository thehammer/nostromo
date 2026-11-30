//! Claims on PRs a focus owns, and what the relay's events about them mean to
//! their owner.
//!
//! A focus that opened a PR itself (the authored-PR list knows it by a link or
//! by the focus being on its branch) **claims** the PR's subject. The relay's
//! reviews, pushes and finished checks on that PR are then told to it in the PR
//! lane, as they happen. This module is the pure part: the records kept, the
//! "told already" ledger, and the decisions (tell, self-echo, duplicate, not
//! for the owner). It holds no lock and does no I/O.
//!
//! Everything here reads **facts only**: kind, repository, number, `head_sha`,
//! `reviewer`, `review_state`, `ci_state`, `check`, `author`. The PR title
//! (the relay's only content) is never looked at.

use std::collections::{BTreeMap, BTreeSet};

use jonesy_core::{Entry, Event};
use jonesy_github::fact;
use serde::{Deserialize, Serialize};

/// A push is self-echo while its claimant is in a turn, and for this long
/// after the turn ended: the window in which the focus itself pushes.
pub const SELF_ECHO_GRACE_MS: i64 = 120_000;

/// Entry fact names (what a per-event item's entries carry).
pub const E_REVIEWER: &str = "reviewer";
pub const E_REVIEW_STATE: &str = "review_state";
pub const E_CHECK: &str = "check";
pub const E_CI_STATE: &str = "ci_state";
pub const E_HEAD8: &str = "head8";
/// The relay's delivery id, on a review entry whose event had one.
pub const E_EVENT_ID: &str = "event_id";
/// A JSON `true` on a check entry whose head differs from the head last told.
pub const E_NEW_HEAD: &str = "new_head";

/// The relay sends every check suite as a `ci.completed` named this, beside
/// one per check run (github-relay `normalize.FromCheckSuiteEvent`). It is a
/// summary of the runs, not a check of its own: told or counted, it would
/// double them.
const CHECK_SUITE: &str = "check_suite";
const CHANGES_REQUESTED: &str = "changes_requested";
const COMMENTED: &str = "commented";
const APPROVED: &str = "approved";
const FAILURE: &str = "failure";
const SUCCESS: &str = "success";

/// One claimed PR, as kept in the store (`pr_claims`, by PR subject).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrClaimRecord {
    /// The focus that claimed it.
    pub tag: String,
    /// `owner/name`, as the authored-PR list spells it.
    pub repo: String,
    pub number: u64,
    /// The first eight hex digits of the head commit the claim knows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub head8: Option<String>,
    /// The PR author's login, as learned from a relay event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// Heads a relay push moved the claim off (newest last, at most
    /// [`SUPERSEDED_MAX`]): a list read before that push still shows one of
    /// them, and must not move the head back.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relay_superseded: Vec<String>,
    /// When a snapshot last asserted the claim (as last written to the store).
    pub asserted_ms: i64,
}

/// How many superseded heads a claim remembers.
pub const SUPERSEDED_MAX: usize = 8;

impl PrClaimRecord {
    /// A relay event says the PR's head is now `head`: the head it had goes
    /// to the superseded list.
    pub fn move_head(&mut self, head: String) {
        if self.head8.as_deref() == Some(head.as_str()) {
            return;
        }
        if let Some(old) = self.head8.replace(head.clone()) {
            self.relay_superseded.retain(|h| *h != old);
            self.relay_superseded.push(old);
            let excess = self.relay_superseded.len().saturating_sub(SUPERSEDED_MAX);
            self.relay_superseded.drain(..excess);
        }
        self.relay_superseded.retain(|h| *h != head);
    }
}

/// What the authored-PR list says about one PR a focus owns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrClaim {
    pub tag: String,
    /// `owner/name`.
    pub repo: String,
    pub number: u64,
    /// `head_sha_short` of the row.
    pub head8: Option<String>,
}

/// The structured facts a summarised PR notice was composed from.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PrNoticeFacts {
    pub head8: Option<String>,
    pub failing_checks: Vec<String>,
    pub change_requesters: Vec<String>,
}

/// What was told about a PR already (see [`Ledger`]).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PrTold {
    /// Failing checks: `(head8 when known, check name)`.
    pub failing: Vec<(Option<String>, String)>,
    /// Change requests: `(login lowercased, head8 when known)`.
    pub requesters: Vec<(String, Option<String>)>,
}

impl PrTold {
    /// `facts` without what was told already: failing checks told at the same
    /// head (or with either head unknown) and change requests told by the same
    /// login at the same head.
    ///
    /// The two differ on an unknown head on purpose. A failing check that is
    /// named again is most likely the same failure, so either side unknown
    /// agrees (decision 9). A change request is covered only when the heads
    /// are both known and equal, or both unknown: a second request on a newer
    /// head must not be swallowed, and the cost of being strict is at most one
    /// repeat.
    pub fn uncovered(&self, facts: &PrNoticeFacts) -> PrNoticeFacts {
        PrNoticeFacts {
            head8: facts.head8.clone(),
            failing_checks: facts
                .failing_checks
                .iter()
                .filter(|name| {
                    !self.failing.iter().any(|(h, n)| {
                        n == *name && heads_agree(h.as_deref(), facts.head8.as_deref())
                    })
                })
                .cloned()
                .collect(),
            change_requesters: facts
                .change_requesters
                .iter()
                .filter(|l| {
                    let login = l.to_ascii_lowercase();
                    !self
                        .requesters
                        .iter()
                        .any(|(r, h)| *r == login && *h == facts.head8)
                })
                .cloned()
                .collect(),
        }
    }
}

/// Two heads agree when either is unknown or they are the same.
fn heads_agree(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

/// The first eight hex digits of `sha`, lowercased; `None` unless `sha` starts
/// with a hex digit and is all hex.
pub fn head8_of(sha: &str) -> Option<String> {
    let sha = sha.trim();
    (!sha.is_empty() && sha.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| sha.chars().take(8).collect::<String>().to_ascii_lowercase())
}

/// Where a claimant's session is, as far as its turns tell.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TurnMark {
    pub in_turn: bool,
    pub ended_ms: Option<i64>,
}

impl TurnMark {
    /// In a turn, or one ended less than [`SELF_ECHO_GRACE_MS`] ago.
    fn is_recent(&self, now: i64) -> bool {
        self.in_turn
            || self
                .ended_ms
                .is_some_and(|ended| now - ended < SELF_ECHO_GRACE_MS)
    }
}

/// What a relay event is to a PR's owner.
#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    /// Tell it: `entry` is what the update says, `waking` whether it opens a
    /// batch window or rides along.
    Tell { entry: Entry, waking: bool },
    /// The owner's own action coming back.
    SelfEcho,
    /// Told already (a relay repeat, or a summary covered it).
    Duplicate,
    /// A summary covered this review without knowing its id: not told, but
    /// `entry` is recorded so the next review with another id is a second one.
    Covered { entry: Entry },
    /// Not news to the owner, or not about this claim.
    NotForOwner,
}

fn fact_str<'a>(event: &'a Event, key: &str) -> Option<&'a str> {
    event
        .facts
        .get(key)
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
}

/// The head `event` is about, as eight hex digits.
pub fn event_head8(event: &Event) -> Option<String> {
    fact_str(event, fact::HEAD_SHA).and_then(head8_of)
}

fn entry_of(event: &Event, facts: &[(&str, Option<&str>)]) -> Entry {
    let mut map = jonesy_core::Facts::new();
    for (key, value) in facts {
        if let Some(v) = value {
            map.insert((*key).to_owned(), (*v).into());
        }
    }
    Entry {
        kind: event.kind.clone(),
        time_ms: event.time_ms,
        facts: map,
        content: None,
    }
}

/// What `event` (a relay event on the claimed PR, or on a commit that is its
/// head) is to the owner described by `claim`. `mark` is the owner's turn
/// state and `ledger` what it was told already.
pub fn decide(
    event: &Event,
    claim: &PrClaimRecord,
    mark: Option<&TurnMark>,
    ledger: Option<&Ledger>,
    now: i64,
) -> Decision {
    let empty = Ledger::default();
    let ledger = ledger.unwrap_or(&empty);
    let head = event_head8(event);
    match event.kind.as_str() {
        jonesy_github::REVIEW_SUBMITTED => {
            let Some(state) = fact_str(event, fact::REVIEW_STATE) else {
                return Decision::NotForOwner;
            };
            let waking = match state {
                CHANGES_REQUESTED | COMMENTED => true,
                APPROVED => false,
                _ => return Decision::NotForOwner,
            };
            let reviewer = fact_str(event, fact::REVIEWER);
            let author = fact_str(event, fact::AUTHOR).or(claim.author.as_deref());
            if let (Some(reviewer), Some(author)) = (reviewer, author) {
                if reviewer.eq_ignore_ascii_case(author) {
                    return Decision::SelfEcho;
                }
            }
            let head = head.or_else(|| claim.head8.clone());
            let entry = entry_of(
                event,
                &[
                    (E_REVIEWER, reviewer),
                    (E_REVIEW_STATE, Some(state)),
                    (E_HEAD8, head.as_deref()),
                    (E_EVENT_ID, event.id.as_deref()),
                ],
            );
            match ledger.review_cover(&entry) {
                ReviewCover::None => Decision::Tell { entry, waking },
                ReviewCover::Untagged if event.id.is_some() => Decision::Covered { entry },
                ReviewCover::SameId | ReviewCover::Untagged => Decision::Duplicate,
            }
        }
        jonesy_github::CI_COMPLETED => {
            let waking = match fact_str(event, fact::CI_STATE) {
                Some(FAILURE) => true,
                Some(SUCCESS) => false,
                _ => return Decision::NotForOwner,
            };
            let (Some(name), Some(head)) = (fact_str(event, fact::CHECK), head) else {
                return Decision::NotForOwner;
            };
            if name == CHECK_SUITE {
                return Decision::NotForOwner;
            }
            // A result for a head the claim no longer has is stale.
            if claim
                .head8
                .as_deref()
                .is_some_and(|known| !head.starts_with(known) && !known.starts_with(&head))
            {
                return Decision::NotForOwner;
            }
            let mut entry = entry_of(
                event,
                &[
                    (E_CHECK, Some(name)),
                    (E_CI_STATE, fact_str(event, fact::CI_STATE)),
                    (E_HEAD8, Some(head.as_str())),
                ],
            );
            if ledger.has(&entry) {
                return Decision::Duplicate;
            }
            // A result for a head other than the last one told says so.
            if ledger
                .last_head()
                .is_some_and(|told| !head.starts_with(told) && !told.starts_with(&head))
            {
                entry.facts.insert(E_NEW_HEAD.to_owned(), true.into());
            }
            Decision::Tell { entry, waking }
        }
        jonesy_github::PULL_SYNCHRONIZED => {
            if mark.is_some_and(|m| m.is_recent(now)) {
                return Decision::SelfEcho;
            }
            let entry = entry_of(event, &[(E_HEAD8, head.as_deref())]);
            if ledger.has(&entry) {
                return Decision::Duplicate;
            }
            Decision::Tell {
                entry,
                waking: false,
            }
        }
        _ => Decision::NotForOwner,
    }
}

/// The subjects of the claimed PRs whose head is the commit `sha` of `repo`
/// (case-insensitive): a check result is reported on the commit, not the PR.
pub fn claims_for_commit(
    claims: &BTreeMap<String, PrClaimRecord>,
    repo: &str,
    sha: &str,
) -> Vec<String> {
    let sha = sha.to_ascii_lowercase();
    claims
        .iter()
        .filter(|(_, c)| {
            c.repo.eq_ignore_ascii_case(repo)
                && c.head8.as_deref().is_some_and(|h| sha.starts_with(h))
        })
        .map(|(subject, _)| subject.clone())
        .collect()
}

/// How the ledger covers a review entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReviewCover {
    /// Not told: tell it.
    None,
    /// Told by this very id, or the entry has no id to tell it apart.
    SameId,
    /// Told by a summary or an id-less event, so the entry's id is unknown to
    /// the ledger.
    Untagged,
}

/// What a PR's owner was told, for no repeat in either direction (relay event
/// after a summary, summary after a relay event, a relay repeat). In memory
/// only: lost on a restart and when the claim is released.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Ledger {
    failing: BTreeSet<(Option<String>, String)>,
    /// `(login lowercased, head8)`.
    requesters: BTreeSet<(String, Option<String>)>,
    /// `(reviewer lowercased, review_state, head8)`.
    /// The value is the id of the relay review that told it (`None`: a summary
    /// or an event without an id).
    reviews: BTreeMap<(String, String, Option<String>), Option<String>>,
    commits: BTreeSet<String>,
    passed: BTreeSet<(Option<String>, String)>,
    /// The head of the newest summary, told push or told check result.
    last_head: Option<String>,
}

impl Ledger {
    /// Was this entry's news told already?
    pub fn has(&self, entry: &Entry) -> bool {
        let text = |key: &str| entry.facts.get(key).and_then(|v| v.as_str());
        let head = text(E_HEAD8).map(str::to_owned);
        match entry.kind.as_str() {
            jonesy_github::REVIEW_SUBMITTED => self.review_cover(entry) != ReviewCover::None,
            jonesy_github::CI_COMPLETED => {
                let Some(name) = text(E_CHECK) else {
                    return false;
                };
                let set = if text(E_CI_STATE) == Some(FAILURE) {
                    &self.failing
                } else {
                    &self.passed
                };
                set.iter()
                    .any(|(h, n)| n == name && heads_agree(h.as_deref(), head.as_deref()))
            }
            jonesy_github::PULL_SYNCHRONIZED => head.is_some_and(|h| self.commits.contains(&h)),
            _ => false,
        }
    }

    /// How a review entry's news is covered by what was told. A second review
    /// by one reviewer in one state at one head has another relay id than the
    /// one told, so it is not covered.
    fn review_cover(&self, entry: &Entry) -> ReviewCover {
        let text = |key: &str| entry.facts.get(key).and_then(|v| v.as_str());
        let (Some(reviewer), Some(state)) = (text(E_REVIEWER), text(E_REVIEW_STATE)) else {
            return ReviewCover::None;
        };
        let reviewer = reviewer.to_ascii_lowercase();
        let head = text(E_HEAD8);
        let id = text(E_EVENT_ID);
        let mut cover = ReviewCover::None;
        for ((r, s, h), told_id) in &self.reviews {
            if *r != reviewer || s != state || !heads_agree(h.as_deref(), head) {
                continue;
            }
            match (id, told_id.as_deref()) {
                (None, _) => return ReviewCover::SameId,
                (Some(id), Some(told)) if id == told => return ReviewCover::SameId,
                (Some(_), None) => cover = ReviewCover::Untagged,
                (Some(_), Some(_)) => {}
            }
        }
        cover
    }

    /// The head of the newest summary, told push or told check result.
    pub fn last_head(&self) -> Option<&str> {
        self.last_head.as_deref()
    }

    /// Note that this entry's news was told.
    pub fn record(&mut self, entry: &Entry) {
        let text = |key: &str| entry.facts.get(key).and_then(|v| v.as_str());
        let head = text(E_HEAD8).map(str::to_owned);
        if matches!(
            entry.kind.as_str(),
            jonesy_github::PULL_SYNCHRONIZED | jonesy_github::CI_COMPLETED
        ) && head.is_some()
        {
            self.last_head = head.clone();
        }
        match entry.kind.as_str() {
            jonesy_github::REVIEW_SUBMITTED => {
                let (Some(reviewer), Some(state)) = (text(E_REVIEWER), text(E_REVIEW_STATE)) else {
                    return;
                };
                let reviewer = reviewer.to_ascii_lowercase();
                // A reviewer's latest state replaces their earlier one at the
                // same head: "changes, approved, changes again" tells the third.
                self.reviews.retain(|(r, s, h), _| {
                    !(*r == reviewer && s != state && heads_agree(h.as_deref(), head.as_deref()))
                });
                if state == CHANGES_REQUESTED {
                    self.requesters.insert((reviewer.clone(), head.clone()));
                } else {
                    self.requesters.retain(|(r, h)| {
                        !(*r == reviewer && heads_agree(h.as_deref(), head.as_deref()))
                    });
                }
                let key = (reviewer, state.to_owned(), head);
                match text(E_EVENT_ID) {
                    Some(id) => {
                        self.reviews.insert(key, Some(id.to_owned()));
                    }
                    None => {
                        self.reviews.entry(key).or_insert(None);
                    }
                }
            }
            jonesy_github::CI_COMPLETED => {
                let Some(name) = text(E_CHECK) else { return };
                if text(E_CI_STATE) == Some(FAILURE) {
                    self.failing.insert((head, name.to_owned()));
                } else {
                    self.passed.insert((head, name.to_owned()));
                }
            }
            jonesy_github::PULL_SYNCHRONIZED => {
                if let Some(head) = head {
                    self.commits.insert(head);
                }
            }
            _ => {}
        }
    }

    /// Note that a summarised notice with `facts` was handed over.
    pub fn record_summary(&mut self, facts: &PrNoticeFacts) {
        if facts.head8.is_some() {
            self.last_head = facts.head8.clone();
        }
        for name in &facts.failing_checks {
            self.failing.insert((facts.head8.clone(), name.clone()));
        }
        for login in &facts.change_requesters {
            let login = login.to_ascii_lowercase();
            self.requesters.insert((login.clone(), facts.head8.clone()));
            self.reviews
                .entry((login, CHANGES_REQUESTED.to_owned(), facts.head8.clone()))
                .or_insert(None);
        }
    }

    /// What was told about failing checks and change requesters.
    pub fn told(&self) -> PrTold {
        PrTold {
            failing: self.failing.iter().cloned().collect(),
            requesters: self.requesters.iter().cloned().collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::relay_client::RelayEvent;
    use crate::data::relay_source::event_of;

    const NOW: i64 = 10_000_000;

    fn claim() -> PrClaimRecord {
        PrClaimRecord {
            tag: "focus-a".into(),
            repo: "Acme/App".into(),
            number: 7,
            head8: Some("abc12345".into()),
            author: None,
            relay_superseded: Vec::new(),
            asserted_ms: NOW,
        }
    }

    fn relay(event_type: &str) -> RelayEvent {
        RelayEvent {
            event_type: event_type.into(),
            repo: Some("Acme/App".into()),
            number: Some(7),
            ..Default::default()
        }
    }

    fn review(state: &str, reviewer: &str) -> Event {
        event_of(
            &RelayEvent {
                review_state: Some(state.into()),
                reviewer: Some(reviewer.into()),
                ..relay("pr.review_submitted")
            },
            NOW,
        )
    }

    fn check(state: &str, sha: &str) -> Event {
        event_of(
            &RelayEvent {
                number: None,
                ci_state: Some(state.into()),
                name: Some("build".into()),
                head_sha: Some(sha.into()),
                ..relay("ci.completed")
            },
            NOW,
        )
    }

    fn push(sha: &str) -> Event {
        event_of(
            &RelayEvent {
                head_sha: Some(sha.into()),
                ..relay("pr.synchronize")
            },
            NOW,
        )
    }

    fn waking(d: &Decision) -> Option<bool> {
        match d {
            Decision::Tell { waking, .. } => Some(*waking),
            _ => None,
        }
    }

    #[test]
    fn reviews_that_ask_something_wake_and_an_approval_rides_along() {
        let c = claim();
        let d = |state| decide(&review(state, "bob"), &c, None, None, NOW);
        assert_eq!(waking(&d("changes_requested")), Some(true));
        assert_eq!(waking(&d("commented")), Some(true));
        assert_eq!(waking(&d("approved")), Some(false));
        assert_eq!(d("dismissed"), Decision::NotForOwner);
    }

    #[test]
    fn a_failed_check_wakes_a_passed_one_is_quiet_and_a_pending_one_is_not_told() {
        let c = claim();
        let d = |state| decide(&check(state, "abc12345ffff"), &c, None, None, NOW);
        assert_eq!(waking(&d("failure")), Some(true));
        assert_eq!(waking(&d("success")), Some(false));
        assert_eq!(d("pending"), Decision::NotForOwner);
    }

    #[test]
    fn a_check_for_another_head_is_stale() {
        let d = decide(&check("failure", "99999999aaaa"), &claim(), None, None, NOW);
        assert_eq!(d, Decision::NotForOwner);
    }

    #[test]
    fn a_check_reported_on_the_commit_maps_to_the_pr_with_that_head() {
        let mut claims = BTreeMap::new();
        claims.insert("github://acme/app/pull/7".to_owned(), claim());
        let found = |repo, sha| claims_for_commit(&claims, repo, sha);
        assert_eq!(
            found("acme/APP", "ABC12345ffff"),
            ["github://acme/app/pull/7"]
        );
        assert!(found("acme/app", "99999999").is_empty());
        assert!(found("acme/other", "abc12345ffff").is_empty());
    }

    #[test]
    fn a_push_is_quiet_unless_the_owner_is_in_a_turn_or_just_left_one() {
        let c = claim();
        let push = push("def67890aaaa");
        let tell = |mark: Option<&TurnMark>| decide(&push, &c, mark, None, NOW);
        assert_eq!(waking(&tell(None)), Some(false));
        let in_turn = TurnMark {
            in_turn: true,
            ended_ms: None,
        };
        assert_eq!(tell(Some(&in_turn)), Decision::SelfEcho);
        let just_ended = TurnMark {
            in_turn: false,
            ended_ms: Some(NOW - SELF_ECHO_GRACE_MS + 1),
        };
        assert_eq!(tell(Some(&just_ended)), Decision::SelfEcho);
        let long_ago = TurnMark {
            in_turn: false,
            ended_ms: Some(NOW - SELF_ECHO_GRACE_MS),
        };
        assert_eq!(waking(&tell(Some(&long_ago))), Some(false));
    }

    #[test]
    fn a_review_by_the_author_is_self_echo_from_the_event_or_the_claim() {
        let mut c = claim();
        let mut ev = review("commented", "Bob");
        ev.facts.insert("author".into(), "bob".into());
        assert_eq!(decide(&ev, &c, None, None, NOW), Decision::SelfEcho);
        let ev = review("commented", "bob");
        assert!(
            waking(&decide(&ev, &c, None, None, NOW)).is_some(),
            "author unknown"
        );
        c.author = Some("BOB".into());
        assert_eq!(decide(&ev, &c, None, None, NOW), Decision::SelfEcho);
    }

    #[test]
    fn what_was_told_is_not_told_again() {
        let c = claim();
        let mut ledger = Ledger::default();
        for ev in [
            check("failure", "abc12345ffff"),
            review("changes_requested", "bob"),
            push("def67890aaaa"),
        ] {
            let Decision::Tell { entry, .. } = decide(&ev, &c, None, Some(&ledger), NOW) else {
                panic!("told once");
            };
            ledger.record(&entry);
            assert_eq!(
                decide(&ev, &c, None, Some(&ledger), NOW),
                Decision::Duplicate,
                "{}",
                ev.kind
            );
        }
        // A new head is new news.
        let again = decide(
            &check("failure", "def67890aaaa"),
            &c,
            None,
            Some(&ledger),
            NOW,
        );
        assert_eq!(waking(&again), None, "stale for the claim's head");
        let told = ledger.told();
        assert_eq!(
            told.requesters,
            [("bob".to_owned(), Some("abc12345".to_owned()))]
        );
        assert_eq!(
            told.failing,
            [(Some("abc12345".to_owned()), "build".to_owned())]
        );
    }

    #[test]
    fn a_summary_covers_what_it_named_and_only_that() {
        let mut ledger = Ledger::default();
        ledger.record_summary(&PrNoticeFacts {
            head8: Some("abc12345".into()),
            failing_checks: vec!["build".into()],
            change_requesters: vec!["Bob".into()],
        });
        let c = claim();
        assert_eq!(
            decide(
                &check("failure", "abc12345ffff"),
                &c,
                None,
                Some(&ledger),
                NOW
            ),
            Decision::Duplicate
        );
        assert_eq!(
            decide(
                &review("changes_requested", "bob"),
                &c,
                None,
                Some(&ledger),
                NOW
            ),
            Decision::Duplicate
        );
        let left = ledger.told().uncovered(&PrNoticeFacts {
            head8: Some("abc12345".into()),
            failing_checks: vec!["build".into(), "lint".into()],
            change_requesters: vec!["BOB".into(), "carol".into()],
        });
        assert_eq!(left.failing_checks, ["lint"]);
        assert_eq!(left.change_requesters, ["carol"]);
        let other_head = ledger.told().uncovered(&PrNoticeFacts {
            head8: Some("00000000".into()),
            failing_checks: vec!["build".into()],
            change_requesters: Vec::new(),
        });
        assert_eq!(other_head.failing_checks, ["build"], "a new head");
    }

    fn requested(head8: Option<&str>, logins: &[&str]) -> PrNoticeFacts {
        PrNoticeFacts {
            head8: head8.map(Into::into),
            failing_checks: Vec::new(),
            change_requesters: logins.iter().map(|l| (*l).to_owned()).collect(),
        }
    }

    fn told_requests(head8: Option<&str>) -> PrTold {
        let mut ledger = Ledger::default();
        ledger.record_summary(&requested(head8, &["bob"]));
        ledger.told()
    }

    #[test]
    fn a_second_request_by_the_same_login_on_a_newer_head_is_uncovered() {
        let told = told_requests(Some("abc12345"));
        let left = told.uncovered(&requested(Some("def67890"), &["Bob"]));
        assert_eq!(left.change_requesters, ["Bob"]);
        let same = told.uncovered(&requested(Some("abc12345"), &["Bob"]));
        assert!(same.change_requesters.is_empty(), "a pure repeat");
    }

    #[test]
    fn a_request_with_the_head_unknown_on_one_side_only_is_uncovered() {
        let known = told_requests(Some("abc12345"));
        assert_eq!(
            known
                .uncovered(&requested(None, &["bob"]))
                .change_requesters,
            ["bob"]
        );
        let unknown = told_requests(None);
        assert_eq!(
            unknown
                .uncovered(&requested(Some("abc12345"), &["bob"]))
                .change_requesters,
            ["bob"]
        );
        assert!(unknown
            .uncovered(&requested(None, &["bob"]))
            .change_requesters
            .is_empty());
    }

    #[test]
    fn a_flip_back_to_changes_requested_after_an_approval_at_one_head_is_told() {
        let c = claim();
        let mut ledger = Ledger::default();
        for state in ["changes_requested", "approved"] {
            let Decision::Tell { entry, .. } =
                decide(&review(state, "bob"), &c, None, Some(&ledger), NOW)
            else {
                panic!("{state} told");
            };
            ledger.record(&entry);
        }
        assert!(
            ledger.told().requesters.is_empty(),
            "the approval replaced the request"
        );
        let again = decide(
            &review("changes_requested", "bob"),
            &c,
            None,
            Some(&ledger),
            NOW,
        );
        assert_eq!(waking(&again), Some(true), "{again:?}");
        let Decision::Tell { entry, .. } = again else {
            unreachable!()
        };
        ledger.record(&entry);
        assert_eq!(
            decide(
                &review("changes_requested", "bob"),
                &c,
                None,
                Some(&ledger),
                NOW
            ),
            Decision::Duplicate
        );
    }

    #[test]
    fn the_suite_summary_the_relay_sends_beside_the_runs_is_not_for_the_owner() {
        let suite = event_of(
            &RelayEvent {
                number: None,
                ci_state: Some("failure".into()),
                name: Some("check_suite".into()),
                head_sha: Some("abc12345ffff".into()),
                ..relay("ci.completed")
            },
            NOW,
        );
        assert_eq!(
            decide(&suite, &claim(), None, None, NOW),
            Decision::NotForOwner
        );
    }

    #[test]
    fn a_head_is_eight_lowercase_hex_digits() {
        assert_eq!(head8_of("ABC123DEF456").as_deref(), Some("abc123de"));
        assert_eq!(head8_of("abc").as_deref(), Some("abc"));
        assert_eq!(head8_of(""), None);
        assert_eq!(head8_of("xyz"), None);
    }

    // ── the last head the owner was told, and a check on a newer one ────────

    fn at_head(head8: &str) -> PrClaimRecord {
        PrClaimRecord {
            head8: Some(head8.into()),
            ..claim()
        }
    }

    fn told_summary_at(ledger: &mut Ledger, head8: Option<&str>) {
        ledger.record_summary(&PrNoticeFacts {
            head8: head8.map(Into::into),
            failing_checks: vec!["build".into()],
            change_requesters: Vec::new(),
        });
    }

    fn record_decided(ledger: &mut Ledger, ev: &Event, c: &PrClaimRecord) {
        let Decision::Tell { entry, .. } = decide(ev, c, None, Some(ledger), NOW) else {
            panic!("{} is told", ev.kind);
        };
        ledger.record(&entry);
    }

    #[test]
    fn the_last_told_head_follows_summaries_pushes_and_check_results_and_ignores_reviews() {
        let mut ledger = Ledger::default();
        assert_eq!(ledger.last_head(), None, "nothing told yet");

        // A summary that knows no head says nothing about it.
        let mut headless = Ledger::default();
        told_summary_at(&mut headless, None);
        assert_eq!(headless.last_head(), None);

        told_summary_at(&mut ledger, Some("abc12345"));
        assert_eq!(ledger.last_head(), Some("abc12345"));

        // A push moves it.
        let c = at_head("def67890");
        record_decided(&mut ledger, &push("def67890aaaa"), &c);
        assert_eq!(ledger.last_head(), Some("def67890"));

        // A review, even one carrying another head, does not.
        let other = at_head("11112222");
        record_decided(&mut ledger, &review("changes_requested", "bob"), &other);
        assert_eq!(
            ledger.last_head(),
            Some("def67890"),
            "a review is no commit"
        );

        // A check result moves it to the commit it ran on.
        let c = at_head("33334444");
        record_decided(&mut ledger, &check("failure", "33334444ffff"), &c);
        assert_eq!(ledger.last_head(), Some("33334444"));
    }

    #[test]
    fn a_check_on_a_head_other_than_the_last_told_is_flagged_new_head_and_one_on_it_is_not() {
        let flagged_as = |state: &str, ledger: &Ledger, c: &PrClaimRecord, sha: &str| match decide(
            &check(state, sha),
            c,
            None,
            Some(ledger),
            NOW,
        ) {
            Decision::Tell { entry, .. } => {
                entry.facts.get(E_NEW_HEAD).and_then(|v| v.as_bool()) == Some(true)
            }
            other => panic!("told: {other:?}"),
        };

        let flagged =
            |ledger: &Ledger, c: &PrClaimRecord, sha: &str| flagged_as("failure", ledger, c, sha);

        let mut ledger = Ledger::default();
        told_summary_at(&mut ledger, Some("abc12345"));
        // (The summary's failing "build" is a duplicate at its own head, so
        // the same-head case is a passed result.)
        assert!(!flagged_as(
            "success",
            &ledger,
            &at_head("abc12345"),
            "abc12345ffff"
        ));
        assert!(flagged(&ledger, &at_head("def67890"), "def67890ffff"));

        // Passed results are flagged the same way as failed ones.
        let passed = decide(
            &check("success", "def67890ffff"),
            &at_head("def67890"),
            None,
            Some(&ledger),
            NOW,
        );
        let Decision::Tell { entry, .. } = passed else {
            panic!("told: {passed:?}")
        };
        assert_eq!(
            entry.facts.get(E_NEW_HEAD).and_then(|v| v.as_bool()),
            Some(true)
        );

        // Nothing told yet: there is no head to differ from.
        assert!(!flagged(
            &Ledger::default(),
            &at_head("def67890"),
            "def67890ffff"
        ));
    }

    #[test]
    fn a_seven_digit_told_head_is_the_same_head_as_its_eight_digit_form() {
        let mut ledger = Ledger::default();
        told_summary_at(&mut ledger, Some("abc1234"));
        let d = decide(
            &check("failure", "abc12345ffff"),
            &at_head("abc12345"),
            None,
            Some(&ledger),
            NOW,
        );
        let Decision::Tell { entry, .. } = d else {
            panic!("told: {d:?}")
        };
        assert_ne!(
            entry.facts.get(E_NEW_HEAD).and_then(|v| v.as_bool()),
            Some(true),
            "the same commit, spelled shorter"
        );

        // And the other way round: a told eight-digit head, a seven-digit event.
        let mut ledger = Ledger::default();
        told_summary_at(&mut ledger, Some("abc12345"));
        let d = decide(
            &check("failure", "abc1234"),
            &at_head("abc1234"),
            None,
            Some(&ledger),
            NOW,
        );
        let Decision::Tell { entry, .. } = d else {
            panic!("told: {d:?}")
        };
        assert_ne!(
            entry.facts.get(E_NEW_HEAD).and_then(|v| v.as_bool()),
            Some(true)
        );
    }

    #[test]
    fn only_a_check_result_is_ever_flagged_new_head() {
        let mut ledger = Ledger::default();
        told_summary_at(&mut ledger, Some("abc12345"));
        let c = at_head("def67890");
        for ev in [push("def67890aaaa"), review("changes_requested", "bob")] {
            let Decision::Tell { entry, .. } = decide(&ev, &c, None, Some(&ledger), NOW) else {
                panic!("{} is told", ev.kind);
            };
            assert!(
                entry.facts.get(E_NEW_HEAD).is_none(),
                "{} carries {:?}",
                ev.kind,
                entry.facts
            );
        }
    }

    fn review_id(state: &str, reviewer: &str, id: Option<&str>) -> Event {
        let mut e = review(state, reviewer);
        e.id = id.map(str::to_owned);
        e
    }

    fn tell(ledger: &mut Ledger, ev: &Event) {
        let d = decide(ev, &claim(), None, Some(&*ledger), NOW);
        let Decision::Tell { entry, .. } = d else {
            panic!("told: {d:?}")
        };
        ledger.record(&entry);
    }

    #[test]
    fn two_reviews_with_different_ids_are_both_told_and_the_same_id_is_a_duplicate() {
        let c = claim();
        let mut ledger = Ledger::default();
        let first = review_id("commented", "bob", Some("d1-rev-sub"));
        tell(&mut ledger, &first);
        tell(
            &mut ledger,
            &review_id("commented", "bob", Some("d2-rev-sub")),
        );
        // The latest id told is the one remembered.
        assert_eq!(
            decide(
                &review_id("commented", "bob", Some("d2-rev-sub")),
                &c,
                None,
                Some(&ledger),
                NOW
            ),
            Decision::Duplicate
        );
    }

    #[test]
    fn the_same_id_again_is_a_duplicate() {
        let mut ledger = Ledger::default();
        tell(
            &mut ledger,
            &review_id("commented", "bob", Some("d1-rev-sub")),
        );
        assert_eq!(
            decide(
                &review_id("commented", "bob", Some("d1-rev-sub")),
                &claim(),
                None,
                Some(&ledger),
                NOW
            ),
            Decision::Duplicate
        );
    }

    #[test]
    fn an_id_less_repeat_of_a_told_review_is_a_duplicate() {
        let mut ledger = Ledger::default();
        tell(
            &mut ledger,
            &review_id("commented", "bob", Some("d1-rev-sub")),
        );
        assert_eq!(
            decide(
                &review("commented", "bob"),
                &claim(),
                None,
                Some(&ledger),
                NOW
            ),
            Decision::Duplicate
        );
        let mut ledger = Ledger::default();
        tell(&mut ledger, &review("commented", "bob"));
        assert_eq!(
            decide(
                &review("commented", "bob"),
                &claim(),
                None,
                Some(&ledger),
                NOW
            ),
            Decision::Duplicate
        );
    }

    #[test]
    fn a_review_a_summary_covered_is_covered_and_the_next_one_with_another_id_is_told() {
        let c = claim();
        let mut ledger = Ledger::default();
        ledger.record_summary(&PrNoticeFacts {
            head8: Some("abc12345".into()),
            change_requesters: vec!["bob".into()],
            ..Default::default()
        });
        let d1 = review_id("changes_requested", "bob", Some("d1"));
        let d = decide(&d1, &c, None, Some(&ledger), NOW);
        let Decision::Covered { entry } = d else {
            panic!("covered: {d:?}")
        };
        ledger.record(&entry);
        assert_eq!(
            decide(&d1, &c, None, Some(&ledger), NOW),
            Decision::Duplicate
        );
        let d2 = review_id("changes_requested", "bob", Some("d2"));
        assert!(matches!(
            decide(&d2, &c, None, Some(&ledger), NOW),
            Decision::Tell { .. }
        ));
    }

    #[test]
    fn a_summary_after_a_relay_told_review_keeps_the_reviews_id() {
        let c = claim();
        let mut ledger = Ledger::default();
        let d1 = review_id("changes_requested", "bob", Some("d1"));
        tell(&mut ledger, &d1);
        ledger.record_summary(&PrNoticeFacts {
            head8: Some("abc12345".into()),
            change_requesters: vec!["bob".into()],
            ..Default::default()
        });
        assert_eq!(
            decide(&d1, &c, None, Some(&ledger), NOW),
            Decision::Duplicate
        );
        assert!(matches!(
            decide(
                &review_id("changes_requested", "bob", Some("d2")),
                &c,
                None,
                Some(&ledger),
                NOW
            ),
            Decision::Tell { .. }
        ));
    }
}
