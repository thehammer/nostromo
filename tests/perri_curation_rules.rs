//! The pure curation rules: which group a PR is in, and why.
//!
//! No GitHub, no clock: `curate` takes facts and returns a verdict.  The order
//! of the rules is the behaviour, so each precedence edge has its own case.

use nostromo::data::perri_activity::{ActivityFacts, MyLastVerdict, MyReview};
use nostromo::data::perri_curation::rules::{curate, CandidateFacts};
use nostromo::data::perri_curation::{AlsoReviewed, Curated, QueueGroup, QueueReason};
use nostromo::data::perri_queue::CiState;

const ME: &str = "operator";
const HEAD: &str = "sha-head";

fn base<'a>() -> CandidateFacts<'a> {
    CandidateFacts {
        author: "alice",
        title: "feat: a thing",
        head_ref: "feature/a-thing",
        head_sha: HEAD,
        draft: false,
        closed_or_merged: false,
        ci_state: CiState::Success,
        requested: false,
        listed: true,
        my_review: None,
        activity: None,
        coarse_author_responded: false,
        facts_stale: false,
        foreign_commits: None,
    }
}

fn reviewed(verdict: MyLastVerdict, head: &str) -> ActivityFacts {
    ActivityFacts {
        my_last_verdict: verdict,
        my_last_reviewed_head: head.to_owned(),
        head_oid: HEAD.to_owned(),
        my_last_review: Some(MyReview {
            state: "X".into(),
            submitted_at: "2026-12-14T10:00:00Z".into(),
            commit_oid: head.to_owned(),
        }),
        ..Default::default()
    }
}

fn verdict(f: &CandidateFacts<'_>) -> Option<(QueueGroup, QueueReason)> {
    curate(f, ME, &[]).map(|c| (c.group, c.reason))
}

#[test]
fn closed_draft_and_own_prs_are_absent() {
    assert_eq!(
        verdict(&CandidateFacts {
            closed_or_merged: true,
            ..base()
        }),
        None
    );
    assert_eq!(
        verdict(&CandidateFacts {
            draft: true,
            ..base()
        }),
        None
    );
    assert_eq!(
        verdict(&CandidateFacts {
            author: ME,
            ..base()
        }),
        None
    );
}

#[test]
fn a_listed_pr_never_reviewed_is_new_and_a_requested_one_says_so() {
    assert_eq!(
        verdict(&base()),
        Some((QueueGroup::NeedsYou, QueueReason::NewPr))
    );
    assert_eq!(
        verdict(&CandidateFacts {
            requested: true,
            ..base()
        }),
        Some((QueueGroup::NeedsYou, QueueReason::ReviewRequested))
    );
}

#[test]
fn a_pr_github_does_not_list_and_i_never_reviewed_is_absent() {
    assert_eq!(
        verdict(&CandidateFacts {
            listed: false,
            ..base()
        }),
        None
    );
}

#[test]
fn no_facts_is_shown_when_listed() {
    let f = CandidateFacts {
        activity: None,
        ..base()
    };
    assert_eq!(verdict(&f).map(|v| v.0), Some(QueueGroup::NeedsYou));
}

#[test]
fn approved_at_the_current_head_is_absent_until_something_resurfaces() {
    let a = reviewed(MyLastVerdict::Approved, HEAD);
    assert_eq!(
        verdict(&CandidateFacts {
            activity: Some(&a),
            ..base()
        }),
        None
    );

    let moved = reviewed(MyLastVerdict::Approved, "sha-older");
    assert_eq!(
        verdict(&CandidateFacts {
            activity: Some(&moved),
            ..base()
        }),
        Some((QueueGroup::NeedsYou, QueueReason::NewCommits)),
        "a new head brings it back"
    );
}

#[test]
fn a_comment_or_a_change_request_at_this_head_waits_on_the_author() {
    let c = reviewed(MyLastVerdict::Commented, HEAD);
    assert_eq!(
        verdict(&CandidateFacts {
            activity: Some(&c),
            ..base()
        }),
        Some((QueueGroup::AwaitingAuthor, QueueReason::WaitingCommented))
    );
    let cr = reviewed(MyLastVerdict::ChangesRequested, HEAD);
    assert_eq!(
        verdict(&CandidateFacts {
            activity: Some(&cr),
            ..base()
        }),
        Some((
            QueueGroup::AwaitingAuthor,
            QueueReason::WaitingChangesRequested
        ))
    );
}

#[test]
fn also_reviewed_reports_other_reviewers() {
    let mut f = reviewed(MyLastVerdict::Commented, HEAD);
    f.others_reviewed = true;
    let c = curate(
        &CandidateFacts {
            activity: Some(&f),
            ..base()
        },
        ME,
        &[],
    )
    .unwrap();
    assert_eq!(c.also_reviewed, AlsoReviewed::Reviewed);
    f.others_requested_changes = true;
    let c = curate(
        &CandidateFacts {
            activity: Some(&f),
            ..base()
        },
        ME,
        &[],
    )
    .unwrap();
    assert_eq!(c.also_reviewed, AlsoReviewed::ChangesRequested);
    // Another reviewer alone does not bring a waiting PR back.
    assert_eq!(c.group, QueueGroup::AwaitingAuthor);
}

#[test]
fn each_resurface_event_forces_needs_you_with_its_reason() {
    type Tweak = fn(&mut ActivityFacts);
    let cases: [(Tweak, QueueReason); 6] = [
        (|a| a.author_responded = true, QueueReason::AuthorReplied),
        (|a| a.mentioned_me = true, QueueReason::MentionedYou),
        (|a| a.review_dismissed = true, QueueReason::ReviewDismissed),
        (|a| a.ready_again = true, QueueReason::ReadyAgain),
        (|a| a.rerequested = true, QueueReason::ReviewRequestedAgain),
        (
            |a| a.rerequested_teams = vec!["42".into()],
            QueueReason::ReviewRequestedAgain,
        ),
    ];
    for (tweak, reason) in cases {
        let mut a = reviewed(MyLastVerdict::ChangesRequested, HEAD);
        tweak(&mut a);
        let f = CandidateFacts {
            activity: Some(&a),
            ..base()
        };
        let got = curate(&f, ME, &["42".to_owned()]).map(|c| (c.group, c.reason));
        assert_eq!(got, Some((QueueGroup::NeedsYou, reason)));
    }
    // A request of a team the operator is not in does not resurface it.
    let mut a = reviewed(MyLastVerdict::ChangesRequested, HEAD);
    a.rerequested_teams = vec!["99".into()];
    let f = CandidateFacts {
        activity: Some(&a),
        ..base()
    };
    assert_eq!(
        curate(&f, ME, &["42".to_owned()]).map(|c| c.group),
        Some(QueueGroup::AwaitingAuthor)
    );
}

#[test]
fn resurface_reasons_have_a_priority() {
    let mut a = reviewed(MyLastVerdict::ChangesRequested, "sha-older");
    a.author_responded = true;
    let f = |a: &ActivityFacts| {
        verdict(&CandidateFacts {
            activity: Some(a),
            ..base()
        })
    };
    assert_eq!(f(&a).unwrap().1, QueueReason::NewCommits);
    a.ready_again = true;
    assert_eq!(f(&a).unwrap().1, QueueReason::ReadyAgain);
    a.mentioned_me = true;
    assert_eq!(f(&a).unwrap().1, QueueReason::MentionedYou);
    a.review_dismissed = true;
    assert_eq!(f(&a).unwrap().1, QueueReason::ReviewDismissed);
    a.rerequested = true;
    assert_eq!(f(&a).unwrap().1, QueueReason::ReviewRequestedAgain);
}

#[test]
fn a_pending_request_of_me_after_a_review_is_a_re_request() {
    let a = reviewed(MyLastVerdict::Commented, HEAD);
    let f = CandidateFacts {
        activity: Some(&a),
        requested: true,
        ..base()
    };
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::NeedsYou, QueueReason::ReviewRequestedAgain))
    );
}

#[test]
fn failing_checks_beat_every_other_group_including_a_resurface() {
    let f = CandidateFacts {
        ci_state: CiState::Failure,
        ..base()
    };
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::CiNotReady, QueueReason::ChecksFailing))
    );

    let mut a = reviewed(MyLastVerdict::Commented, HEAD);
    a.author_responded = true;
    let f = CandidateFacts {
        ci_state: CiState::Failure,
        activity: Some(&a),
        ..base()
    };
    assert_eq!(verdict(&f).unwrap().0, QueueGroup::CiNotReady);

    // …but not an approval at this head: that is absent first.
    let approved = reviewed(MyLastVerdict::Approved, HEAD);
    let f = CandidateFacts {
        ci_state: CiState::Failure,
        activity: Some(&approved),
        ..base()
    };
    assert_eq!(verdict(&f), None);
}

#[test]
fn unfinished_checks_hold_only_a_dependabot_pr() {
    let human = CandidateFacts {
        ci_state: CiState::Pending,
        ..base()
    };
    assert_eq!(verdict(&human).unwrap().0, QueueGroup::NeedsYou);
    let bot = CandidateFacts {
        author: "dependabot[bot]",
        title: "Bump left-pad from 1.0.0 to 1.0.1",
        head_ref: "dependabot/npm_and_yarn/left-pad-1.0.1",
        ci_state: CiState::Pending,
        foreign_commits: Some(false),
        ..base()
    };
    assert_eq!(
        verdict(&bot),
        Some((QueueGroup::CiNotReady, QueueReason::ChecksRunning))
    );
    let unknown = CandidateFacts {
        ci_state: CiState::Unknown,
        ..bot.clone()
    };
    assert_eq!(verdict(&unknown).unwrap().0, QueueGroup::CiNotReady);
}

fn bot<'a>(title: &'a str, head_ref: &'a str, foreign: Option<bool>) -> CandidateFacts<'a> {
    CandidateFacts {
        author: "dependabot[bot]",
        title,
        head_ref,
        foreign_commits: foreign,
        ..base()
    }
}

#[test]
fn dependabot_is_held_by_rule_or_ready_to_batch() {
    use QueueReason::*;
    let npm = "dependabot/npm_and_yarn/x";
    let actions = "dependabot/github_actions/x";
    let cases = [
        (
            "Bump x from 1.2.3 to 2.0.0",
            npm,
            Some(false),
            QueueGroup::Held,
            HeldRuleMajor,
        ),
        (
            "Bump x from 0.3.1 to 0.4.0",
            npm,
            Some(false),
            QueueGroup::Held,
            HeldRuleMajor,
        ),
        (
            "Bump the group with 3 updates",
            npm,
            Some(false),
            QueueGroup::Held,
            HeldRuleUnknownUpdate,
        ),
        (
            "Bump a/b from v3.1.0 to v3.2.0",
            actions,
            Some(false),
            QueueGroup::Held,
            HeldRuleActions,
        ),
        (
            "Bump x from 1.2.3 to 1.2.4",
            npm,
            Some(true),
            QueueGroup::Held,
            HeldRuleOurCommits,
        ),
        (
            "Bump x from 1.2.3 to 1.2.4",
            npm,
            None,
            QueueGroup::Held,
            HeldRuleOurCommits,
        ),
        (
            "Bump x from 1.2.3 to 1.3.0",
            npm,
            Some(false),
            QueueGroup::BumpsReady,
            BumpReady,
        ),
        (
            "Bump x from 1.2.3 to 1.2.4",
            npm,
            Some(false),
            QueueGroup::BumpsReady,
            BumpReady,
        ),
    ];
    for (title, head_ref, foreign, group, reason) in cases {
        assert_eq!(
            verdict(&bot(title, head_ref, foreign)),
            Some((group, reason)),
            "{title} {head_ref} {foreign:?}"
        );
    }
}

#[test]
fn only_dependabot_itself_follows_the_dependabot_rules() {
    let f = CandidateFacts {
        author: "carefeed-ci[bot]",
        title: "Bump x from 1.0.0 to 9.0.0",
        ..base()
    };
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::NeedsYou, QueueReason::NewPr))
    );
}

#[test]
fn a_dependabot_pr_i_reviewed_at_this_head_waits_unless_held() {
    let a = reviewed(MyLastVerdict::Commented, HEAD);
    let f = CandidateFacts {
        activity: Some(&a),
        ..bot(
            "Bump x from 1.2.3 to 1.2.4",
            "dependabot/npm_and_yarn/x",
            Some(false),
        )
    };
    assert_eq!(verdict(&f).unwrap().0, QueueGroup::AwaitingAuthor);
    let major = CandidateFacts {
        activity: Some(&a),
        ..bot(
            "Bump x from 1.2.3 to 3.0.0",
            "dependabot/npm_and_yarn/x",
            Some(false),
        )
    };
    assert_eq!(
        verdict(&major).unwrap().0,
        QueueGroup::Held,
        "held comes first"
    );
}

#[test]
fn stale_facts_cannot_hide_a_pr_the_author_may_have_answered() {
    let a = reviewed(MyLastVerdict::ChangesRequested, HEAD);
    let stale = CandidateFacts {
        activity: Some(&a),
        facts_stale: true,
        coarse_author_responded: true,
        ..base()
    };
    assert_eq!(
        verdict(&stale),
        Some((QueueGroup::NeedsYou, QueueReason::AuthorReplied))
    );
    let quiet = CandidateFacts {
        coarse_author_responded: false,
        ..stale.clone()
    };
    assert_eq!(verdict(&quiet).unwrap().0, QueueGroup::AwaitingAuthor);
}

#[test]
fn a_change_request_with_no_facts_follows_the_coarse_rule() {
    let f = CandidateFacts {
        my_review: Some(("CHANGES_REQUESTED", Some("2026-12-14T10:00:00Z"))),
        listed: false,
        coarse_author_responded: true,
        ..base()
    };
    assert_eq!(verdict(&f).unwrap().0, QueueGroup::NeedsYou);
    let f = CandidateFacts {
        coarse_author_responded: false,
        ..f
    };
    assert_eq!(verdict(&f).unwrap().0, QueueGroup::AwaitingAuthor);
}

#[test]
fn curate_returns_a_plain_value() {
    let c: Curated = curate(&base(), ME, &[]).unwrap();
    assert_eq!(c.also_reviewed, AlsoReviewed::None);
}
