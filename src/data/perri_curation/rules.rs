//! The automatic part of the curated queue: a pure decision per PR.
//!
//! No I/O and no clock.  The inputs are what the daemon already knows about a
//! candidate; the output is the group, the one reason chip and whether another
//! reviewer weighed in, or `None` when the PR is absent from the queue.
//!
//! Precedence, in order (the order *is* the behaviour):
//!
//! 1. Closed, merged, draft, or the operator's own PR: absent.
//! 2. A **re-surface event** since my last review (new head, author replied,
//!    mentioned, dismissed, ready again, re-requested) forces `needs_you`.
//! 3. My newest verdict is an approval at the current head and nothing
//!    re-surfaced: absent.
//! 4. Failing checks (any PR), or unfinished checks on a dependabot PR:
//!    `ci_not_ready`.
//! 5. Dependabot: held by rule, else `bumps_ready`.
//! 6. My newest review is a comment or a change request at this head:
//!    `awaiting_author`.
//! 7. GitHub lists the PR for me: `needs_you`.
//!
//! Unknown is shown: a candidate with no facts is `needs_you` when GitHub
//! lists it for me; an unreadable update type, or a branch not known to be
//! dependabot's alone, is held by rule rather than offered for approval.

use crate::data::{
    perri_activity::{ActivityFacts, MyLastVerdict},
    perri_curation::{
        dependabot, AlsoReviewed, Curated, DependabotFacts, Ecosystem, QueueGroup, QueueReason,
        UpdateType,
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
    /// current head: anything but a known `false` holds the row.
    pub foreign_commits: Option<bool>,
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

    // 3. Approved at this head, and nothing since: not on the queue at all.
    if verdict == MyLastVerdict::Approved && resurface.is_none() && !new_head {
        return None;
    }

    let is_dependabot = dependabot::is_dependabot(f.author);

    // 4. Checks.
    let ci_not_ready = match f.ci_state {
        CiState::Failure => Some(QueueReason::ChecksFailing),
        CiState::Pending | CiState::Unknown if is_dependabot => Some(QueueReason::ChecksRunning),
        _ => None,
    };
    if let Some(reason) = ci_not_ready {
        return Some(Curated {
            group: QueueGroup::CiNotReady,
            reason,
            also_reviewed,
        });
    }

    // 2. Something happened since I last looked.
    if let Some(reason) = resurface {
        return Some(needs_you(reason, also_reviewed));
    }

    // 5. Dependabot.
    if is_dependabot {
        let d = dependabot::facts(f.title, f.head_ref, f.foreign_commits);
        if let Some(reason) = held_by_rule(&d) {
            return Some(Curated {
                group: QueueGroup::Held,
                reason,
                also_reviewed,
            });
        }
        if !(reviewed && same_head) {
            return Some(Curated {
                group: QueueGroup::BumpsReady,
                reason: QueueReason::BumpReady,
                also_reviewed,
            });
        }
    }

    // 6. I reviewed this head and said something: the author's turn.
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

    // The coarse rule, for a PR I asked changes on whose facts are missing: the
    // author's `updated_at` has moved (shown), or has not (their turn).
    if act.is_none() && verdict == MyLastVerdict::ChangesRequested {
        return Some(if f.coarse_author_responded {
            needs_you(QueueReason::AuthorReplied, also_reviewed)
        } else {
            Curated {
                group: QueueGroup::AwaitingAuthor,
                reason: QueueReason::WaitingChangesRequested,
                also_reviewed,
            }
        });
    }

    // 7. Does GitHub list it for me?
    if f.requested {
        return Some(needs_you(QueueReason::ReviewRequested, also_reviewed));
    }
    if f.listed {
        let reason = if reviewed {
            QueueReason::NewCommits
        } else {
            QueueReason::NewPr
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
    let Some(a) = act else {
        return None;
    };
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

/// Why a dependabot PR is held on purpose, if it is.
pub fn held_by_rule(d: &DependabotFacts) -> Option<QueueReason> {
    match d.update_type {
        Some(UpdateType::Major) => Some(QueueReason::HeldRuleMajor),
        None | Some(UpdateType::Unknown) => Some(QueueReason::HeldRuleUnknownUpdate),
        _ if d.ecosystem == Ecosystem::Actions => Some(QueueReason::HeldRuleActions),
        _ if d.has_foreign_commits != Some(false) => Some(QueueReason::HeldRuleOurCommits),
        _ => None,
    }
}
