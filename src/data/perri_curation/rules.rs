//! The automatic part of the curated queue: a pure decision per PR.
//!
//! No I/O and no clock.  The inputs are what the daemon already knows about a
//! candidate; the output is the group, the one reason chip and whether another
//! reviewer weighed in, or `None` when the PR is absent from the queue.
//!
//! Precedence, in order (the order *is* the behaviour):
//!
//! 1. Closed, merged, draft, or the operator's own PR: absent.
//! 2. Fresh facts (read at the PR's current `updated_at`) carry my approval,
//!    the head is the one I approved and nothing re-surfaced: absent.  This is
//!    the only candidate that is absent on purpose.  A doubtful approval (no
//!    facts, stale facts, an unknown head) is shown: `facts_missing` before the
//!    checks when `updated_at` moved since the approval, else as the later
//!    rules place it.
//! 3. A review request of me on a human's PR: `needs_you`, over failing checks.
//! 4. Failing checks (any PR), or unfinished checks on a dependabot PR:
//!    `ci_not_ready`.  A dependabot PR whose checks are unknown is `needs_you`
//!    (`facts_missing`) unless a hold on known facts applies (step 5).
//! 5. Dependabot: a **hold** (major, GitHub Actions, our commits, a group
//!    update) applies only on known facts and survives rebases and the bot's
//!    own comments; only a re-request or a mention lifts it.  A new target
//!    version re-judges the PR and shows the change as the chip.
//!    Known-clean: `bumps_ready`.  Facts that cannot be read: `needs_you`
//!    (`facts_missing`), never held and never ready.
//! 6. A **re-surface event** since my last review (new head, author replied,
//!    mentioned, dismissed, ready again, re-requested): `needs_you`.
//! 7. My newest review is a comment or a change request at this head:
//!    `awaiting_author`.
//! 8. Never absent: a candidate (GitHub lists it, or its `reviewed-by:@me`
//!    search returns it) that no rule above placed is `needs_you`: `new_pr`
//!    when I never reviewed it, `review_dismissed` for a dismissed review, else
//!    `facts_missing`.  A review of mine that no facts know of (none read, or
//!    read before it) is `author_replied` when `updated_at` moved since it.
//!
//! Unknown is shown: a candidate with no facts is `needs_you`; an unreadable
//! update type, ecosystem or commit author is `facts_missing`, not a hold.

use chrono::{DateTime, Duration, Utc};

use crate::data::{
    perri_activity::{ActivityFacts, MyLastVerdict},
    perri_curation::{
        audit::{AuditCause, AuditEvent},
        dependabot,
        store::HiddenEntry,
        validate, AlsoReviewed, Curated, DependabotFacts, Ecosystem, ManualState, QueueGroup,
        QueueReason, UpdateType,
    },
    perri_queue::CiState,
    perri_queue_targeted::logins_match,
};

/// Everything [`curate`] reads about one candidate.
#[derive(Debug, Clone)]
pub struct CandidateFacts<'a> {
    pub author: &'a str,
    pub title: &'a str,
    pub head_ref: &'a str,
    pub head_sha: &'a str,
    pub draft: bool,
    pub closed_or_merged: bool,
    pub ci_state: CiState,
    /// In `review-requested:@me`.
    pub requested: bool,
    /// GitHub lists it for me: it needs review, or the rule path says so.
    pub listed: bool,
    /// GitHub's `reviewed-by:@me` search returned it: the operator reviewed
    /// it, whether or not a read has told us the verdict.
    pub reviewed_by_me: bool,
    /// My newest review from the reviews API, `(state, submitted_at)`; used
    /// only to place a row whose activity facts are missing.
    pub my_review: Option<(&'a str, Option<&'a str>)>,
    /// The activity read, only while it describes the PR's current state.
    pub activity: Option<&'a ActivityFacts>,
    /// The coarse rule's answer: `updated_at` moved more than the grace window
    /// after my newest review.  Judges a candidate with no facts and one whose
    /// facts are older than its `updated_at`.
    pub coarse_author_responded: bool,
    /// The facts describe an earlier state than the PR's current `updated_at`
    /// (not yet re-read: over budget, or the read failed).  They are kept, but
    /// cannot support hiding a PR the author may since have answered.
    pub facts_stale: bool,
    /// A commit by someone other than dependabot is on a dependabot PR's
    /// branch.  `None` unless the facts that say so are fresh and describe the
    /// current head, and the commit authors were identifiable: anything but a
    /// known answer shows the row as `facts_missing`.
    pub foreign_commits: Option<bool>,
    /// The target version this PR had when it was first placed in `held`
    /// (kept by the daemon, per PR).  `None` when nothing was recorded.
    pub held_target: Option<&'a str>,
}

/// The outcome plus what the render needs beside it.
pub fn curate(f: &CandidateFacts<'_>, me: &str, my_teams: &[String]) -> Option<Curated> {
    if f.closed_or_merged || f.draft || logins_match(f.author, me) {
        return None;
    }

    let act = f.activity;
    // The facts' verdict when they have one, else the reviews API's.
    let from_api = f
        .my_review
        .map_or(MyLastVerdict::None, |(state, _)| match state {
            "APPROVED" => MyLastVerdict::Approved,
            "CHANGES_REQUESTED" => MyLastVerdict::ChangesRequested,
            "COMMENTED" => MyLastVerdict::Commented,
            "DISMISSED" => MyLastVerdict::Dismissed,
            _ => MyLastVerdict::None,
        });
    let verdict = match act {
        Some(a) if a.my_last_verdict != MyLastVerdict::None => a.my_last_verdict,
        _ => from_api,
    };
    let reviewed = verdict != MyLastVerdict::None;
    let reviewed_head = act.map_or("", |a| a.my_last_reviewed_head.as_str());
    let head = if f.head_sha.is_empty() {
        act.map_or("", |a| a.head_oid.as_str())
    } else {
        f.head_sha
    };
    let new_head = !head.is_empty() && !reviewed_head.is_empty() && head != reviewed_head;
    let same_head = !head.is_empty() && head == reviewed_head;

    let also_reviewed = match act {
        Some(a) if a.others_requested_changes => AlsoReviewed::ChangesRequested,
        Some(a) if a.others_reviewed => AlsoReviewed::Reviewed,
        _ => AlsoReviewed::None,
    };

    let resurface = if reviewed {
        resurface_reason(f, act, new_head, my_teams).or_else(|| {
            let hideable = matches!(
                verdict,
                MyLastVerdict::ChangesRequested | MyLastVerdict::Commented
            );
            (act.is_some() && f.facts_stale && f.coarse_author_responded && hideable)
                .then_some(QueueReason::AuthorReplied)
        })
    } else {
        None
    };

    // 2. Approved at this head, and nothing since: not on the queue at all.
    // The only candidate that is absent on purpose, and only on fresh facts:
    // they were read at the PR's current `updated_at`, they carry my approval,
    // and the head (the PR's own, else the one they read) is the one I
    // approved.  Anything less is doubtful and shown (below).
    let facts_fresh = act.is_some() && !f.facts_stale;
    let approved_in_facts = act.is_some_and(|a| a.my_last_verdict == MyLastVerdict::Approved);
    if approved_in_facts && facts_fresh && same_head && resurface.is_none() {
        return None;
    }
    let head_known_same = same_head && (facts_fresh || !f.head_sha.is_empty());
    // Approved, but the head is not known to be the one I approved, and the PR
    // changed since: a push may be hiding behind a failed read.  Shown, and the
    // reason is not claimed (the head is unknown).  If `updated_at` has not
    // moved, the later rules place it (checks, a hold), else it is shown at the
    // end as `facts_missing`.
    let approval_doubtful = verdict == MyLastVerdict::Approved
        && resurface.is_none()
        && !new_head
        && !head_known_same
        && f.coarse_author_responded;
    if approval_doubtful {
        return Some(needs_you(QueueReason::FactsMissing, also_reviewed));
    }

    let is_dependabot = dependabot::is_dependabot(f.author);

    // 3. A new review request wins over failing checks on a human's PR.
    if f.requested && !is_dependabot {
        let reason = if reviewed {
            QueueReason::ReviewRequestedAgain
        } else {
            QueueReason::ReviewRequested
        };
        return Some(needs_you(reason, also_reviewed));
    }

    let bump = is_dependabot.then(|| {
        let d = dependabot::facts(f.title, f.head_ref, f.foreign_commits);
        bump_verdict(&d, dependabot::is_group_title(f.title))
    });

    // 4. Checks.  A failed or missing CI read is not evidence of red checks:
    // only a KNOWN failure or pending state hides a row.  Unknown checks show
    // a bump that would otherwise be ready (or whose facts are missing); a
    // hold rests on known facts and stays held.
    if f.ci_state == CiState::Unknown && matches!(bump, Some(Bump::Ready | Bump::Missing)) {
        return Some(needs_you(QueueReason::FactsMissing, also_reviewed));
    }
    let ci_not_ready = match f.ci_state {
        CiState::Failure => Some(QueueReason::ChecksFailing),
        CiState::Pending if is_dependabot => Some(QueueReason::ChecksRunning),
        _ => None,
    };
    if let Some(reason) = ci_not_ready {
        return Some(Curated {
            group: QueueGroup::CiNotReady,
            reason,
            also_reviewed,
        });
    }

    // 5. Dependabot.
    let mut dependabot_ready = false;
    if let Some(bump) = bump {
        match bump {
            Bump::Held(reason) => {
                // A hold survives a rebase and the bot's own comments, even on
                // a PR I reviewed; only these lift it.
                if reviewed {
                    if let Some(lift) = hold_lift_reason(f, act, my_teams) {
                        return Some(needs_you(lift, also_reviewed));
                    }
                }
                // A different target version than the one the hold began at is
                // judged again (the verdict above is that judgement) and the
                // change is shown as the chip.
                let version_moved = matches!(
                    (f.held_target, dependabot::target_version(f.title, f.head_ref)),
                    (Some(was), Some(now)) if was != now
                );
                let reason = if version_moved {
                    QueueReason::NewTargetVersion
                } else {
                    reason
                };
                return Some(Curated {
                    group: QueueGroup::Held,
                    reason,
                    also_reviewed,
                });
            }
            Bump::Missing => {
                let reason = resurface.unwrap_or(QueueReason::FactsMissing);
                return Some(needs_you(reason, also_reviewed));
            }
            Bump::Ready => dependabot_ready = true,
        }
    }

    // 6. Something happened since I last looked.
    // Approved at the head I approved, fresh facts, and the author's reply is
    // the only thing since: a quiet group, outside Needs you's count.  Every
    // other cause outranks `AuthorReplied` inside `resurface_reason`; the
    // coarse stale-facts fallback is doubtful and stays in Needs you.
    if verdict == MyLastVerdict::Approved
        && same_head
        && facts_fresh
        && resurface == Some(QueueReason::AuthorReplied)
    {
        return Some(Curated {
            group: QueueGroup::ApprovedReplies,
            reason: QueueReason::AuthorReplied,
            also_reviewed,
        });
    }
    if let Some(reason) = resurface {
        return Some(needs_you(reason, also_reviewed));
    }

    if dependabot_ready && !(reviewed && same_head) {
        return Some(Curated {
            group: QueueGroup::BumpsReady,
            reason: QueueReason::BumpReady,
            also_reviewed,
        });
    }

    // 7. I reviewed this head and said something: the author's turn.
    if same_head {
        match verdict {
            MyLastVerdict::ChangesRequested => {
                return Some(Curated {
                    group: QueueGroup::AwaitingAuthor,
                    reason: QueueReason::WaitingChangesRequested,
                    also_reviewed,
                })
            }
            MyLastVerdict::Commented => {
                return Some(Curated {
                    group: QueueGroup::AwaitingAuthor,
                    reason: QueueReason::WaitingCommented,
                    also_reviewed,
                })
            }
            _ => {}
        }
    }

    // I reviewed it (any verdict but an approval, which rule 2 and the
    // doubtful-approval case above own) and no facts that know my verdict were
    // read (the read failed or was skipped, or the facts were read before my
    // review): nothing says it is the author's turn, so it is shown.
    // Deliberately every verdict, so a state GitHub adds later cannot reopen
    // the hole.
    let no_verdict_read = act.is_none_or(|a| a.my_last_verdict == MyLastVerdict::None);
    if no_verdict_read && reviewed && verdict != MyLastVerdict::Approved {
        let reason = if verdict == MyLastVerdict::Dismissed {
            QueueReason::ReviewDismissed
        } else if f.coarse_author_responded {
            QueueReason::AuthorReplied
        } else {
            QueueReason::FactsMissing
        };
        return Some(needs_you(reason, also_reviewed));
    }

    // 8. Does GitHub list it for me?
    if f.requested {
        return Some(needs_you(QueueReason::ReviewRequested, also_reviewed));
    }
    // Never absent: a candidate (GitHub lists it, or says I reviewed it) that
    // no rule above placed is shown.  Every hiding outcome is an explicit
    // `return` above; this is the golden rule for whatever they miss.  A new
    // head reaching here is not known (rule 6 owns a known one), so no push is
    // claimed.
    if f.listed || f.reviewed_by_me {
        let reason = if f.listed && !reviewed {
            QueueReason::NewPr
        } else if verdict == MyLastVerdict::Dismissed {
            QueueReason::ReviewDismissed
        } else {
            QueueReason::FactsMissing
        };
        return Some(needs_you(reason, also_reviewed));
    }
    None
}

fn needs_you(reason: QueueReason, also_reviewed: AlsoReviewed) -> Curated {
    Curated {
        group: QueueGroup::NeedsYou,
        reason,
        also_reviewed,
    }
}

/// The reason a reviewed PR is back in front of the operator, if any.
/// Priority: re-requested, dismissed, mentioned, ready again, new commits,
/// author replied.
fn resurface_reason(
    f: &CandidateFacts<'_>,
    act: Option<&ActivityFacts>,
    new_head: bool,
    my_teams: &[String],
) -> Option<QueueReason> {
    // A pending request of me after I reviewed *is* a re-request: GitHub drops
    // the request when the review lands.
    if f.requested {
        return Some(QueueReason::ReviewRequestedAgain);
    }
    let a = act?;
    let team_asked = a
        .rerequested_teams
        .iter()
        .any(|t| my_teams.iter().any(|m| m.eq_ignore_ascii_case(t)));
    if a.rerequested || team_asked {
        Some(QueueReason::ReviewRequestedAgain)
    } else if a.review_dismissed {
        Some(QueueReason::ReviewDismissed)
    } else if a.mentioned_me {
        Some(QueueReason::MentionedYou)
    } else if a.ready_again {
        Some(QueueReason::ReadyAgain)
    } else if new_head {
        Some(QueueReason::NewCommits)
    } else if a.author_responded {
        Some(QueueReason::AuthorReplied)
    } else {
        None
    }
}

/// What the dependabot rules say about a bump.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bump {
    /// Held on purpose, on known facts.
    Held(QueueReason),
    /// Known clean: safe to approve in a sweep.
    Ready,
    /// A fact could not be read: never held, never ready.
    Missing,
}

/// Judge a dependabot PR.  `group` is a title the daemon recognises as a group
/// update, which is a known shape with no single version.
pub fn bump_verdict(d: &DependabotFacts, group: bool) -> Bump {
    if d.ecosystem == Ecosystem::Unknown {
        return Bump::Missing;
    }
    if d.update_type == Some(UpdateType::Major) {
        return Bump::Held(QueueReason::HeldRuleMajor);
    }
    if d.ecosystem == Ecosystem::Actions {
        return Bump::Held(QueueReason::HeldRuleActions);
    }
    match d.update_type {
        None if group => return Bump::Held(QueueReason::HeldRuleUnknownUpdate),
        None | Some(UpdateType::Unknown) => return Bump::Missing,
        _ => {}
    }
    match d.has_foreign_commits {
        Some(true) => Bump::Held(QueueReason::HeldRuleOurCommits),
        Some(false) => Bump::Ready,
        None => Bump::Missing,
    }
}

/// What lifts a hold on a PR I reviewed: a request of me (or my team) or a
/// mention.  Not a push, a rebase or the bot's own comment: a dependabot PR has
/// no human author to reply.  A new target version does not move the row out
/// of `held` either: the rules judge it again and the row says so
/// (`new_target_version`).
fn hold_lift_reason(
    f: &CandidateFacts<'_>,
    act: Option<&ActivityFacts>,
    my_teams: &[String],
) -> Option<QueueReason> {
    if f.requested {
        return Some(QueueReason::ReviewRequestedAgain);
    }
    let a = act?;
    let team_asked = a
        .rerequested_teams
        .iter()
        .any(|t| my_teams.iter().any(|m| m.eq_ignore_ascii_case(t)));
    if a.rerequested || team_asked {
        Some(QueueReason::ReviewRequestedAgain)
    } else if a.mentioned_me {
        Some(QueueReason::MentionedYou)
    } else {
        None
    }
}

// ── the manual states ─────────────────────────────────────────────────────────

/// How far "not yet" a group is: the higher wins when a manual state meets an
/// automatic one (`ci_not_ready` > `held` > `deferred` > `ignored` >
/// `awaiting_author`).
fn not_yet_rank(group: QueueGroup) -> u8 {
    match group {
        QueueGroup::CiNotReady => 5,
        QueueGroup::Held => 4,
        QueueGroup::Deferred => 3,
        QueueGroup::Ignored => 2,
        QueueGroup::AwaitingAuthor | QueueGroup::ApprovedReplies => 1,
        QueueGroup::NeedsYou | QueueGroup::BumpsReady | QueueGroup::Unknown => 0,
    }
}

/// Fold a PR's manual state into what the automatic rules decided.  A held PR
/// with failing checks shows as checks failing, the hold kept under it; a
/// manual ignore on a PR the dependabot rule holds shows as held by rule.
/// `shown_by_hand` lifts only `awaiting_author`.  A state this build does not
/// know changes nothing.
pub fn fold_manual(auto: Curated, entry: Option<&HiddenEntry>) -> Curated {
    let Some(entry) = entry else {
        return auto;
    };
    let (group, reason) = match entry.state {
        ManualState::Held => (QueueGroup::Held, QueueReason::ManualHold),
        ManualState::Deferred => (QueueGroup::Deferred, QueueReason::ManualDefer),
        ManualState::Ignored => (QueueGroup::Ignored, QueueReason::ManualIgnore),
        ManualState::ShownByHand if auto.group == QueueGroup::AwaitingAuthor => {
            return Curated {
                group: QueueGroup::NeedsYou,
                reason: QueueReason::ShownByHand,
                ..auto
            };
        }
        ManualState::ShownByHand | ManualState::Unknown => return auto,
    };
    if not_yet_rank(auto.group) >= not_yet_rank(group) {
        auto
    } else {
        Curated {
            group,
            reason,
            ..auto
        }
    }
}

/// A review requested up to this long before a state was set counts as
/// requested after it: the daemon's clock may run a little ahead of GitHub's.
pub const REREQUEST_SKEW: Duration = Duration::minutes(2);

/// What the daemon knows now about a PR that has a manual state.
#[derive(Debug, Clone)]
pub struct ResurfaceFacts<'a> {
    pub now: DateTime<Utc>,
    /// The PR's current head; empty when unknown.
    pub head_sha: &'a str,
    /// When a review was requested of me (or a team of mine), as far as the
    /// timeline read knows (an older read's requests did happen too); `None`
    /// is a request whose time could not be read.
    pub requests: &'a [Option<DateTime<Utc>>],
    /// When I was mentioned, as far as the timeline read knows; `None` is a
    /// mention whose time could not be read.
    pub mentions: &'a [Option<DateTime<Utc>>],
    /// The timeline read describes the PR as it is now (read at its current
    /// `updated_at`).
    pub requests_fresh: bool,
    /// The `review-requested:@me` search lists the PR.
    pub listed_requested: bool,
    /// The PR's `updated_at` now; `None` when unknown.  With a timeline read
    /// that is not current, a PR that changed after the state was set may
    /// hold a request or a mention the read has not seen.
    pub updated_at: Option<DateTime<Utc>>,
    /// The version a dependabot bump now moves to, when one can be read.
    pub target_version: Option<&'a str>,
}

/// What a manual state does to its row now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManualVerdict {
    /// It places the row.
    Applies,
    /// It is kept, but a fact it depends on cannot be read: the row shows
    /// where the automatic rules put it until the fact is known again.
    InDoubt,
    /// An event cleared it, audited as given.
    Cleared(AuditEvent, AuditCause),
}

/// Judge a manual state against what is known now.  Doubt shows the row.
///
/// - A review requested after the state was set (the 2-minute margin of
///   [`REREQUEST_SKEW`] included) clears any state.
/// - A mention of me after the state was set (the same margin) clears a
///   defer, an ignore and a hold.  An author reply, a dismissal and "ready for
///   review again" do not.  A mention before the state does not count; one
///   whose time cannot be read puts the state in doubt.
/// - A `set_at` or `until` more than 30 days past now can only come from a
///   clock that ran ahead: the state is expired (`clock_ahead`).
/// - `until` passing clears it.
/// - A new head clears an ignore or a defer that comes back on one (a stored
///   head that was never known counts as old), and "shown by hand" (only
///   against a stored head that was known: the daemon stores the head into a
///   shown-by-hand state once it can read it).  A hold survives it.
/// - A different target version clears a hold.
/// - Otherwise a defer, ignore or hold is in doubt, and shows, while the
///   PR's head is unknown (when it would come back on a new one), while the
///   timeline read is not current and the review-requested search lists the
///   PR or the PR changed after the state was set (or when it changed is
///   unknown), while a request or a mention has a time that cannot be read,
///   or while a dependabot hold's target version cannot be read.
pub fn judge_manual(entry: &HiddenEntry, f: &ResurfaceFacts<'_>) -> ManualVerdict {
    let since = entry.set_at.min(f.now) - REREQUEST_SKEW;
    if f.requests.iter().flatten().any(|at| *at > since) {
        return ManualVerdict::Cleared(AuditEvent::Resurfaced, AuditCause::Rerequested);
    }
    let hides = matches!(
        entry.state,
        ManualState::Deferred | ManualState::Ignored | ManualState::Held
    );
    if hides && f.mentions.iter().flatten().any(|at| *at > since) {
        return ManualVerdict::Cleared(AuditEvent::Resurfaced, AuditCause::MentionedYou);
    }
    let cap = f.now + Duration::days(validate::MAX_UNTIL_DAYS);
    let ahead = entry.set_at > cap || entry.until.is_some_and(|u| u > cap);
    if ahead && entry.state != ManualState::ShownByHand {
        return ManualVerdict::Cleared(AuditEvent::Expired, AuditCause::ClockAhead);
    }
    if entry.until.is_some_and(|u| f.now >= u) {
        return ManualVerdict::Cleared(AuditEvent::Expired, AuditCause::Until);
    }
    let on_new_head = entry.resurface_on_new_head && entry.state != ManualState::Held;
    // An empty stored head is not a change for "shown by hand": it only ever
    // lifts a row, so clearing it on a guess would hide the row again.
    let stored_known = !entry.head_sha.is_empty() || entry.state != ManualState::ShownByHand;
    if on_new_head && stored_known && !f.head_sha.is_empty() && f.head_sha != entry.head_sha {
        return ManualVerdict::Cleared(AuditEvent::Resurfaced, AuditCause::NewHead);
    }
    let held = entry.state == ManualState::Held;
    if held {
        if let (Some(was), Some(now)) = (entry.target_version.as_deref(), f.target_version) {
            if was != now {
                return ManualVerdict::Cleared(AuditEvent::Resurfaced, AuditCause::TargetVersion);
            }
        }
    }
    // A read that is not current may have missed a request or a mention made
    // since the state was set: GitHub moves `updated_at` on each of them.
    let changed_since = f.updated_at.is_none_or(|at| at > since);
    let doubt = (on_new_head && f.head_sha.is_empty())
        || (!f.requests_fresh && (f.listed_requested || changed_since))
        || (held && entry.target_version.is_some() && f.target_version.is_none())
        || f.requests.iter().any(Option::is_none)
        || f.mentions.iter().any(Option::is_none);
    if hides && doubt {
        ManualVerdict::InDoubt
    } else {
        ManualVerdict::Applies
    }
}
