//! The pure curation rules: which group a PR is in, and why.
//!
//! No GitHub, no clock: `curate` takes facts and returns a verdict.  The order
//! of the rules is the behaviour, so each precedence edge has its own case.

use nostromo::data::perri_activity::{ActivityFacts, MyLastVerdict, MyReview};
use nostromo::data::perri_curation::rules::{curate, CandidateFacts};
use nostromo::data::perri_curation::{AlsoReviewed, Curated, QueueGroup, QueueReason};
use nostromo::data::perri_queue::CiState;
use nostromo::data::perri_queue_native::{classify, curate_candidate, Candidate};
use nostromo::data::perri_suppress::SuppressStore;
use nostromo::data::ticket_keys::TicketScope;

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
        held_target: None,
        reviewed_by_me: false,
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
        held_target: None,
        ..base()
    };
    assert_eq!(
        verdict(&bot),
        Some((QueueGroup::CiNotReady, QueueReason::ChecksRunning))
    );
    // An unreadable CI state is not evidence of unfinished checks: shown.
    let unknown = CandidateFacts {
        ci_state: CiState::Unknown,
        ..bot.clone()
    };
    assert_eq!(
        verdict(&unknown),
        Some((QueueGroup::NeedsYou, QueueReason::FactsMissing))
    );
}

fn bot<'a>(title: &'a str, head_ref: &'a str, foreign: Option<bool>) -> CandidateFacts<'a> {
    CandidateFacts {
        author: "dependabot[bot]",
        title,
        head_ref,
        foreign_commits: foreign,
        held_target: None,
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
            QueueGroup::NeedsYou,
            FactsMissing,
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
fn a_change_request_with_no_facts_is_shown() {
    let f = CandidateFacts {
        my_review: Some(("CHANGES_REQUESTED", Some("2026-12-14T10:00:00Z"))),
        listed: false,
        coarse_author_responded: true,
        ..base()
    };
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::NeedsYou, QueueReason::AuthorReplied))
    );
    let f = CandidateFacts {
        coarse_author_responded: false,
        ..f
    };
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::NeedsYou, QueueReason::FactsMissing)),
        "an unmoved updated_at is not evidence that it is the author's turn"
    );
}

#[test]
fn a_comment_with_no_facts_is_shown_listed_or_not() {
    for listed in [true, false] {
        let f = CandidateFacts {
            my_review: Some(("COMMENTED", Some("2026-12-14T10:00:00Z"))),
            listed,
            coarse_author_responded: true,
            ..base()
        };
        assert_eq!(
            verdict(&f),
            Some((QueueGroup::NeedsYou, QueueReason::AuthorReplied)),
            "listed={listed}"
        );
        let f = CandidateFacts {
            coarse_author_responded: false,
            ..f
        };
        assert_eq!(
            verdict(&f),
            Some((QueueGroup::NeedsYou, QueueReason::FactsMissing)),
            "listed={listed}: an unmoved updated_at says nothing"
        );
    }
}

#[test]
fn a_dismissed_review_with_no_facts_is_shown_listed_or_not() {
    for listed in [true, false] {
        for coarse in [true, false] {
            let f = CandidateFacts {
                my_review: Some(("DISMISSED", Some("2026-12-14T10:00:00Z"))),
                listed,
                coarse_author_responded: coarse,
                ..base()
            };
            let (group, reason) = verdict(&f).expect("shown");
            assert_eq!(group, QueueGroup::NeedsYou);
            // A listed PR is not asked about my review in production; the
            // rules, given the review, name the dismissal either way.
            assert_eq!(reason, QueueReason::ReviewDismissed, "listed={listed}");
        }
    }
}

#[test]
fn no_verdict_of_mine_can_hide_a_pr_when_no_facts_were_read() {
    // Every state the reviews API reports, and one GitHub has not told us of.
    for state in [
        "CHANGES_REQUESTED",
        "COMMENTED",
        "DISMISSED",
        "PENDING",
        "SOMETHING_NEW",
    ] {
        for coarse in [true, false] {
            let f = CandidateFacts {
                my_review: Some((state, Some("2026-12-14T10:00:00Z"))),
                listed: false,
                coarse_author_responded: coarse,
                reviewed_by_me: true,
                ..base()
            };
            assert!(
                verdict(&f).is_some_and(|(g, _)| g == QueueGroup::NeedsYou),
                "{state} coarse={coarse}: a PR I reviewed, with no facts read, must be shown"
            );
        }
    }
}

// ── Perri round 1 ────────────────────────────────────────────────────────────

fn stale<'a>(a: &'a ActivityFacts) -> CandidateFacts<'a> {
    CandidateFacts {
        activity: Some(a),
        facts_stale: true,
        ..base()
    }
}

#[test]
fn an_approval_hides_only_on_fresh_facts_at_a_known_equal_head() {
    let approved = reviewed(MyLastVerdict::Approved, HEAD);

    // Fresh facts at the reviewed head: hidden, even with the PR's own head
    // unknown (the facts know it).
    let f = CandidateFacts {
        activity: Some(&approved),
        head_sha: "",
        ..base()
    };
    assert_eq!(verdict(&f), None, "head unknown, facts fresh");

    // Stale facts, head unknown: the PR may have moved since.  It is shown, but
    // no push is known, so the row does not claim "new commits".
    let f = CandidateFacts {
        head_sha: "",
        ..stale(&approved)
    };
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::NeedsYou, QueueReason::FactsMissing)),
        "stale facts and an unknown head"
    );

    // Stale facts, even with the PR's own head known and the approved one: the
    // facts are older than the PR, so the row is shown (no push is claimed).
    assert_eq!(
        verdict(&stale(&approved)),
        NEEDS_YOU_FACTS_MISSING,
        "head known and equal, facts stale"
    );

    // Head known and different: back, whatever the facts' age.
    let f = CandidateFacts {
        head_sha: "sha-moved",
        ..stale(&approved)
    };
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::NeedsYou, QueueReason::NewCommits)),
        "head known and different"
    );
}

#[test]
fn an_approval_known_only_from_the_reviews_api_is_not_trusted_to_hide() {
    // No facts: no reviewed head to compare, so a listed PR is shown.
    let f = CandidateFacts {
        my_review: Some(("APPROVED", Some("2026-12-14T10:00:00Z"))),
        activity: None,
        head_sha: "",
        ..base()
    };
    assert_eq!(verdict(&f).map(|v| v.0), Some(QueueGroup::NeedsYou));
    // Even with a known head: nothing says which head was approved.
    let f = CandidateFacts {
        head_sha: HEAD,
        ..f
    };
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::NeedsYou, QueueReason::FactsMissing)),
        "shown, and no push is claimed: the reviewed head is unknown"
    );
    // Not listed by GitHub, `updated_at` moved since the approval: the head is
    // unknown, a push may have happened, so it is shown without a claim.
    let moved = CandidateFacts {
        listed: false,
        coarse_author_responded: true,
        ..f.clone()
    };
    assert_eq!(
        verdict(&moved),
        Some((QueueGroup::NeedsYou, QueueReason::FactsMissing))
    );
    // `updated_at` has not moved and GitHub does not list it: still shown.  An
    // approval read only from the reviews API never hides a PR I reviewed.
    let f = CandidateFacts {
        listed: false,
        reviewed_by_me: true,
        ..f
    };
    assert_eq!(verdict(&f), NEEDS_YOU_FACTS_MISSING);
}

#[test]
fn a_new_review_request_beats_failing_checks_on_a_human_pr() {
    let f = CandidateFacts {
        requested: true,
        ci_state: CiState::Failure,
        ..base()
    };
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::NeedsYou, QueueReason::ReviewRequested))
    );
    let a = reviewed(MyLastVerdict::Commented, HEAD);
    let f = CandidateFacts {
        activity: Some(&a),
        ..f
    };
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::NeedsYou, QueueReason::ReviewRequestedAgain))
    );
    // Without the request the checks win, as before.
    let f = CandidateFacts {
        requested: false,
        ..f
    };
    assert_eq!(verdict(&f).unwrap().0, QueueGroup::CiNotReady);
}

#[test]
fn a_re_request_on_a_dependabot_pr_with_red_checks_keeps_the_checks_rule() {
    let a = reviewed(MyLastVerdict::Commented, HEAD);
    let f = CandidateFacts {
        requested: true,
        ci_state: CiState::Failure,
        activity: Some(&a),
        ..bot(
            "Bump x from 1.2.3 to 1.2.4",
            "dependabot/npm_and_yarn/x",
            Some(false),
        )
    };
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::CiNotReady, QueueReason::ChecksFailing))
    );
}

fn held_major<'a>() -> CandidateFacts<'a> {
    bot(
        "Bump x from 1.2.3 to 3.0.0",
        "dependabot/npm_and_yarn/x",
        Some(false),
    )
}

#[test]
fn a_hold_survives_a_rebase_and_the_bots_comments_even_after_i_reviewed_it() {
    let mut a = reviewed(MyLastVerdict::Commented, "sha-older");
    a.author_responded = true; // dependabot rebased and commented
    let f = CandidateFacts {
        activity: Some(&a),
        ..held_major()
    };
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::Held, QueueReason::HeldRuleMajor))
    );
    // Also when the stale-facts fallback would have said the author replied.
    let f = CandidateFacts {
        activity: Some(&a),
        facts_stale: true,
        coarse_author_responded: true,
        ..held_major()
    };
    assert_eq!(verdict(&f).unwrap().0, QueueGroup::Held);
}

#[test]
fn only_a_request_or_a_mention_lifts_a_hold() {
    let lifted = |edit: &dyn Fn(&mut ActivityFacts), requested: bool| {
        let mut a = reviewed(MyLastVerdict::Commented, HEAD);
        edit(&mut a);
        verdict(&CandidateFacts {
            activity: Some(&a),
            requested,
            ..held_major()
        })
    };
    assert_eq!(
        lifted(&|_| {}, true),
        Some((QueueGroup::NeedsYou, QueueReason::ReviewRequestedAgain))
    );
    assert_eq!(
        lifted(&|a| a.rerequested = true, false),
        Some((QueueGroup::NeedsYou, QueueReason::ReviewRequestedAgain))
    );
    assert_eq!(
        lifted(&|a| a.mentioned_me = true, false),
        Some((QueueGroup::NeedsYou, QueueReason::MentionedYou))
    );
    // Not lifts: a dismissal, a ready-again event, a new head, the bot's own
    // reply.
    for edit in [
        (&|a: &mut ActivityFacts| a.review_dismissed = true) as &dyn Fn(&mut ActivityFacts),
        &|a| a.ready_again = true,
        &|a| a.author_responded = true,
        &|a| a.head_oid = "sha-new".into(),
    ] {
        assert_eq!(lifted(edit, false).unwrap().0, QueueGroup::Held);
    }
}

#[test]
fn a_hold_needs_known_facts() {
    // The rule never matched on known facts, so there is nothing to hold.
    for (title, head_ref, foreign) in [
        (
            "Bump x from 1.2.3 to 1.2.4",
            "dependabot/npm_and_yarn/x",
            None,
        ),
        ("Bump x from 1.2.3 to 1.2.4", "", Some(false)),
        ("Bump x from 1.2.3 to 3.0.0", "", Some(false)),
        ("Bump x from 1.2.3 to 3.0.0", "feature/x", Some(false)),
        (
            "Bump x from 1a2b3c4 to 9f8e7d6",
            "dependabot/npm_and_yarn/x",
            Some(false),
        ),
        ("Fix the thing", "dependabot/npm_and_yarn/x", Some(false)),
    ] {
        assert_eq!(
            verdict(&bot(title, head_ref, foreign)),
            Some((QueueGroup::NeedsYou, QueueReason::FactsMissing)),
            "{title} {head_ref:?} {foreign:?}"
        );
    }
}

#[test]
fn an_unknown_ecosystem_is_never_ready() {
    // An Actions patch bump whose branch name was not read.
    let f = bot(
        "Bump actions/checkout from v4.1.0 to v4.1.1",
        "",
        Some(false),
    );
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::NeedsYou, QueueReason::FactsMissing))
    );
    // Read, it is held as Actions.
    let f = bot(
        "Bump actions/checkout from v4.1.0 to v4.1.1",
        "dependabot/github_actions/actions/checkout-4.1.1",
        Some(false),
    );
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::Held, QueueReason::HeldRuleActions))
    );
}

#[test]
fn an_unknown_author_is_not_a_bot_and_is_shown() {
    let f = CandidateFacts {
        author: "",
        ..base()
    };
    assert_eq!(verdict(&f).map(|v| v.0), Some(QueueGroup::NeedsYou));
}

#[test]
fn curate_returns_a_plain_value() {
    let c: Curated = curate(&base(), ME, &[]).unwrap();
    assert_eq!(c.also_reviewed, AlsoReviewed::None);
}

// ── A doubtful approval is shown, and says so ────────────────────────────────

const NEEDS_YOU_FACTS_MISSING: Option<(QueueGroup, QueueReason)> =
    Some((QueueGroup::NeedsYou, QueueReason::FactsMissing));

#[test]
fn a_stale_approval_with_an_unknown_head_is_shown_as_facts_missing_once_the_pr_moved() {
    // The facts are older than the PR and the PR's own head was not read: the
    // approved head cannot be compared with the current one.
    let equal_but_stale = reviewed(MyLastVerdict::Approved, HEAD);
    let mut head_unknown = reviewed(MyLastVerdict::Approved, HEAD);
    head_unknown.head_oid = String::new();

    for listed in [false, true] {
        for (label, a) in [
            ("stale facts, same head on record", &equal_but_stale),
            ("stale facts, no head on record", &head_unknown),
        ] {
            let moved = CandidateFacts {
                listed,
                head_sha: "",
                coarse_author_responded: true,
                ..stale(a)
            };
            assert_eq!(
                verdict(&moved),
                NEEDS_YOU_FACTS_MISSING,
                "{label}, listed {listed}: updated_at moved after the approval"
            );
        }
    }
}

#[test]
fn a_stale_approval_with_an_unknown_head_and_no_movement_is_shown_as_facts_missing() {
    let a = reviewed(MyLastVerdict::Approved, HEAD);
    // Listed or not, `updated_at` unmoved or not: the facts are older than the
    // PR and its head is unknown, so it is shown, never as new commits.
    for listed in [false, true] {
        let f = CandidateFacts {
            listed,
            reviewed_by_me: true,
            head_sha: "",
            coarse_author_responded: false,
            ..stale(&a)
        };
        assert_eq!(verdict(&f), NEEDS_YOU_FACTS_MISSING, "listed {listed}");
    }
}

#[test]
fn a_stale_approval_is_shown_and_only_a_known_new_head_says_new_commits() {
    let a = reviewed(MyLastVerdict::Approved, HEAD);
    for listed in [false, true] {
        // Known and the approved one, but the facts are stale: shown, with no
        // push claimed.
        let same = CandidateFacts {
            listed,
            reviewed_by_me: true,
            coarse_author_responded: true,
            ..stale(&a)
        };
        assert_eq!(verdict(&same), NEEDS_YOU_FACTS_MISSING, "listed {listed}");
        // Known and different: a push, and the row says so.
        let pushed = CandidateFacts {
            listed,
            head_sha: "sha-moved",
            coarse_author_responded: true,
            ..stale(&a)
        };
        assert_eq!(
            verdict(&pushed),
            Some((QueueGroup::NeedsYou, QueueReason::NewCommits)),
            "listed {listed}"
        );
    }
}

#[test]
fn a_stale_approval_with_a_resurface_event_names_that_event_not_missing_facts() {
    let mut a = reviewed(MyLastVerdict::Approved, HEAD);
    a.mentioned_me = true;
    let f = CandidateFacts {
        listed: false,
        head_sha: "",
        coarse_author_responded: true,
        ..stale(&a)
    };
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::NeedsYou, QueueReason::MentionedYou))
    );
}

#[test]
fn an_approval_known_only_from_the_reviews_api_is_always_shown() {
    let api_only = |listed: bool, head_sha: &'static str, moved: bool| CandidateFacts {
        my_review: Some(("APPROVED", Some("2026-12-14T10:00:00Z"))),
        activity: None,
        listed,
        reviewed_by_me: true,
        head_sha,
        coarse_author_responded: moved,
        ..base()
    };
    for head_sha in ["", HEAD] {
        // `updated_at` moved after the approval: a push may have happened.
        for listed in [false, true] {
            assert_eq!(
                verdict(&api_only(listed, head_sha, true)),
                NEEDS_YOU_FACTS_MISSING,
                "listed {listed}, head {head_sha:?}"
            );
        }
        // Not moved and not listed: still shown.  Nothing says which head I
        // approved, so the approval cannot hide the PR.
        assert_eq!(
            verdict(&api_only(false, head_sha, false)),
            NEEDS_YOU_FACTS_MISSING,
            "head {head_sha:?}"
        );
        // Not moved but GitHub lists it: shown, with no push claimed.
        assert_eq!(
            verdict(&api_only(true, head_sha, false)),
            NEEDS_YOU_FACTS_MISSING
        );
    }
}

// ── A dependabot PR whose checks cannot be read ──────────────────────────────

fn clean_patch<'a>() -> CandidateFacts<'a> {
    bot(
        "Bump x from 1.2.3 to 1.2.4",
        "dependabot/npm_and_yarn/x-1.2.4",
        Some(false),
    )
}

#[test]
fn a_dependabot_pr_with_unreadable_checks_is_shown_never_hidden_or_ready() {
    let commented = reviewed(MyLastVerdict::Commented, HEAD);
    let cases = [
        ("never reviewed", None, false),
        ("never reviewed, review requested", None, true),
        ("reviewed", Some(&commented), false),
        ("reviewed, re-requested", Some(&commented), true),
    ];
    for (label, activity, requested) in cases {
        let f = CandidateFacts {
            ci_state: CiState::Unknown,
            activity,
            requested,
            ..clean_patch()
        };
        assert_eq!(verdict(&f), NEEDS_YOU_FACTS_MISSING, "{label}");
    }
}

#[test]
fn unreadable_checks_on_a_dependabot_pr_still_yield_to_an_approval_at_this_head() {
    let approved = reviewed(MyLastVerdict::Approved, HEAD);
    let f = CandidateFacts {
        ci_state: CiState::Unknown,
        activity: Some(&approved),
        ..clean_patch()
    };
    assert_eq!(verdict(&f), None);
}

#[test]
fn known_unfinished_or_failing_checks_on_a_dependabot_pr_stay_not_ready() {
    let commented = reviewed(MyLastVerdict::Commented, HEAD);
    for (ci_state, reason) in [
        (CiState::Pending, QueueReason::ChecksRunning),
        (CiState::Failure, QueueReason::ChecksFailing),
    ] {
        for (label, activity, requested) in [
            ("never reviewed", None, false),
            ("requested", None, true),
            ("reviewed", Some(&commented), false),
        ] {
            let f = CandidateFacts {
                ci_state,
                activity,
                requested,
                ..clean_patch()
            };
            assert_eq!(
                verdict(&f),
                Some((QueueGroup::CiNotReady, reason)),
                "{ci_state:?}, {label}"
            );
        }
    }
}

#[test]
fn unreadable_checks_do_not_hide_a_human_pr() {
    let f = CandidateFacts {
        ci_state: CiState::Unknown,
        ..base()
    };
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::NeedsYou, QueueReason::NewPr))
    );
}

// ── A held bump that moves to another version is judged again ────────────────

fn held_at<'a>(
    title: &'a str,
    head_ref: &'a str,
    foreign: Option<bool>,
    held_target: Option<&'a str>,
) -> CandidateFacts<'a> {
    CandidateFacts {
        held_target,
        ..bot(title, head_ref, foreign)
    }
}

const PKG_5: (&str, &str) = (
    "Bump pkg from 3.0.0 to 5.0.0",
    "dependabot/npm_and_yarn/pkg-5.0.0",
);

#[test]
fn a_held_major_that_moves_to_another_version_stays_held_and_shows_the_change() {
    let f = held_at(PKG_5.0, PKG_5.1, Some(false), Some("4.0.0"));
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::Held, QueueReason::NewTargetVersion))
    );
}

#[test]
fn a_bump_held_for_our_commits_at_a_minor_and_then_a_major_shows_the_change() {
    // First seen: a minor bump with a person's commit on it.
    let first = held_at(
        "Bump pkg from 1.0.0 to 1.1.0",
        "dependabot/npm_and_yarn/pkg-1.1.0",
        Some(true),
        None,
    );
    assert_eq!(
        verdict(&first),
        Some((QueueGroup::Held, QueueReason::HeldRuleOurCommits))
    );
    // Dependabot then moves it to a major.
    let later = held_at(
        "Bump pkg from 1.0.0 to 2.0.0",
        "dependabot/npm_and_yarn/pkg-2.0.0",
        Some(true),
        Some("1.1.0"),
    );
    assert_eq!(
        verdict(&later),
        Some((QueueGroup::Held, QueueReason::NewTargetVersion))
    );
}

#[test]
fn an_actions_bump_held_at_one_version_and_moved_to_another_shows_the_change() {
    let f = held_at(
        "Bump actions/checkout from v3.1.0 to v3.2.0",
        "dependabot/github_actions/actions/checkout-3.2.0",
        Some(false),
        Some("3.1.5"),
    );
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::Held, QueueReason::NewTargetVersion))
    );
}

#[test]
fn the_version_is_read_from_the_branch_when_the_title_has_none() {
    let f = held_at(
        "Update actions/checkout",
        "dependabot/github_actions/actions/checkout-4.0.0",
        Some(false),
        Some("3.9.0"),
    );
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::Held, QueueReason::NewTargetVersion))
    );
    let same = CandidateFacts {
        held_target: Some("4.0.0"),
        ..f
    };
    assert_eq!(
        verdict(&same),
        Some((QueueGroup::Held, QueueReason::HeldRuleActions))
    );
}

#[test]
fn a_rebase_at_the_same_version_keeps_the_normal_hold_reason() {
    let cases = [
        (
            "major",
            held_at(PKG_5.0, PKG_5.1, Some(false), Some("5.0.0")),
            QueueReason::HeldRuleMajor,
        ),
        (
            "major, tag written with a v",
            held_at(
                "Bump a/b from v3 to v5",
                "dependabot/github_actions/a/b-5",
                Some(false),
                Some("5"),
            ),
            QueueReason::HeldRuleMajor,
        ),
        (
            "our commits",
            held_at(
                "Bump pkg from 1.0.0 to 1.1.0",
                "dependabot/npm_and_yarn/pkg-1.1.0",
                Some(true),
                Some("1.1.0"),
            ),
            QueueReason::HeldRuleOurCommits,
        ),
        (
            "actions",
            held_at(
                "Bump actions/checkout from v3.1.0 to v3.2.0",
                "dependabot/github_actions/actions/checkout-3.2.0",
                Some(false),
                Some("3.2.0"),
            ),
            QueueReason::HeldRuleActions,
        ),
    ];
    for (label, f, reason) in cases {
        assert_eq!(verdict(&f), Some((QueueGroup::Held, reason)), "{label}");
    }
}

#[test]
fn a_held_bump_with_no_recorded_version_has_its_normal_reason() {
    let f = held_at(PKG_5.0, PKG_5.1, Some(false), None);
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::Held, QueueReason::HeldRuleMajor))
    );
}

#[test]
fn a_version_that_cannot_be_read_never_counts_as_a_change() {
    let cases = [
        (
            "a pinned SHA in the title",
            "Bump a/b from 3.1.0 to 9f8e7d6",
            "dependabot/github_actions/a/b-9f8e7d6",
            QueueReason::HeldRuleActions,
        ),
        (
            "a SHA only in the branch",
            "Update a/b",
            "dependabot/github_actions/a/b-9f8e7d6",
            QueueReason::HeldRuleActions,
        ),
        (
            "a group update",
            "Bump the npm_and_yarn group across 1 directory with 3 updates",
            "dependabot/npm_and_yarn/multi-5.0.0",
            QueueReason::HeldRuleUnknownUpdate,
        ),
        (
            "a group update with a hash",
            "Bump the group with 3 updates",
            "dependabot/npm_and_yarn/multi-abc123",
            QueueReason::HeldRuleUnknownUpdate,
        ),
    ];
    for (label, title, head_ref, reason) in cases {
        let f = held_at(title, head_ref, Some(false), Some("4.0.0"));
        assert_eq!(verdict(&f), Some((QueueGroup::Held, reason)), "{label}");
    }
}

#[test]
fn a_version_change_shows_on_a_held_pr_i_reviewed_and_a_request_still_lifts_it() {
    let commented = reviewed(MyLastVerdict::Commented, HEAD);
    let f = CandidateFacts {
        activity: Some(&commented),
        ..held_at(PKG_5.0, PKG_5.1, Some(false), Some("4.0.0"))
    };
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::Held, QueueReason::NewTargetVersion)),
        "reviewed at this head, version moved: still held, with the chip"
    );
    let same = CandidateFacts {
        held_target: Some("5.0.0"),
        ..f.clone()
    };
    assert_eq!(
        verdict(&same),
        Some((QueueGroup::Held, QueueReason::HeldRuleMajor)),
        "reviewed at this head, same version"
    );
    let asked = CandidateFacts {
        requested: true,
        ..f.clone()
    };
    assert_eq!(
        verdict(&asked),
        Some((QueueGroup::NeedsYou, QueueReason::ReviewRequestedAgain)),
        "a request lifts the hold whatever the version"
    );
    let mut mentioned = commented.clone();
    mentioned.mentioned_me = true;
    let f = CandidateFacts {
        activity: Some(&mentioned),
        ..f
    };
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::NeedsYou, QueueReason::MentionedYou))
    );
}

#[test]
fn a_recorded_version_does_not_matter_once_the_bump_is_no_longer_held() {
    // Lowered to a clean patch: judged again, ready, no chip.
    let f = held_at(
        "Bump x from 1.4.2 to 1.4.4",
        "dependabot/npm_and_yarn/x-1.4.4",
        Some(false),
        Some("2.0.0"),
    );
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::BumpsReady, QueueReason::BumpReady))
    );
    // A human's PR has no target version.
    let f = CandidateFacts {
        held_target: Some("2.0.0"),
        ..base()
    };
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::NeedsYou, QueueReason::NewPr))
    );
}

// ── Unknown checks must not un-hold a held bump ──────────────────────────────

#[test]
fn unknown_checks_do_not_un_hold_a_bump_held_on_known_facts() {
    let commented = reviewed(MyLastVerdict::Commented, "sha-old");
    let holds: [(&str, CandidateFacts<'_>, QueueReason); 3] = [
        ("major", held_major(), QueueReason::HeldRuleMajor),
        (
            "actions",
            bot(
                "Bump a/b from 3.1.0 to 3.2.0",
                "dependabot/github_actions/a/b-3.2.0",
                Some(false),
            ),
            QueueReason::HeldRuleActions,
        ),
        (
            "our commits",
            bot(
                "Bump x from 1.2.3 to 1.2.4",
                "dependabot/npm_and_yarn/x-1.2.4",
                Some(true),
            ),
            QueueReason::HeldRuleOurCommits,
        ),
    ];
    for (label, hold, reason) in holds {
        // Never reviewed.
        let f = CandidateFacts {
            ci_state: CiState::Unknown,
            ..hold.clone()
        };
        assert_eq!(
            verdict(&f),
            Some((QueueGroup::Held, reason)),
            "{label}, never reviewed"
        );
        // Reviewed at an older head: rebased before GitHub created any checks.
        let f = CandidateFacts {
            ci_state: CiState::Unknown,
            activity: Some(&commented),
            ..hold
        };
        assert_eq!(
            verdict(&f),
            Some((QueueGroup::Held, reason)),
            "{label}, reviewed at an older head"
        );
    }
}

#[test]
fn a_re_request_still_lifts_a_hold_whose_checks_are_unknown() {
    let commented = reviewed(MyLastVerdict::Commented, "sha-old");
    let f = CandidateFacts {
        ci_state: CiState::Unknown,
        requested: true,
        activity: Some(&commented),
        ..held_major()
    };
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::NeedsYou, QueueReason::ReviewRequestedAgain))
    );
}

#[test]
fn unknown_checks_on_a_bump_that_would_be_ready_or_has_missing_facts_are_facts_missing() {
    // Would be ready.
    let f = CandidateFacts {
        ci_state: CiState::Unknown,
        ..clean_patch()
    };
    assert_eq!(verdict(&f), NEEDS_YOU_FACTS_MISSING, "clean patch");
    // Facts already missing.
    for (label, f) in [
        (
            "unreadable versions",
            bot("Fix the thing", "dependabot/npm_and_yarn/x", Some(false)),
        ),
        (
            "commit authors unknown",
            bot(
                "Bump x from 1.2.3 to 1.2.4",
                "dependabot/npm_and_yarn/x-1.2.4",
                None,
            ),
        ),
        (
            "branch unread",
            bot("Bump x from 1.2.3 to 3.0.0", "", Some(false)),
        ),
    ] {
        let f = CandidateFacts {
            ci_state: CiState::Unknown,
            ..f
        };
        assert_eq!(verdict(&f), NEEDS_YOU_FACTS_MISSING, "{label}");
    }
}

#[test]
fn known_pending_or_failing_checks_still_come_before_a_hold() {
    for (ci_state, reason) in [
        (CiState::Pending, QueueReason::ChecksRunning),
        (CiState::Failure, QueueReason::ChecksFailing),
    ] {
        let f = CandidateFacts {
            ci_state,
            ..held_major()
        };
        assert_eq!(verdict(&f), Some((QueueGroup::CiNotReady, reason)));
    }
}

// ── Reviewed by me, verdict unknown, no facts ────────────────────────────────

#[test]
fn a_pr_i_reviewed_whose_verdict_and_facts_are_unknown_is_shown() {
    let f = CandidateFacts {
        reviewed_by_me: true,
        listed: false,
        requested: false,
        my_review: None,
        activity: None,
        ..base()
    };
    assert_eq!(verdict(&f), NEEDS_YOU_FACTS_MISSING);
}

// ── A digits-only token is not a version ─────────────────────────────────────

#[test]
fn a_digits_only_commit_hash_is_not_a_target_version() {
    use nostromo::data::perri_curation::dependabot::target_version;
    assert_eq!(target_version("Bump a/b from 3.1.0 to 1234567", ""), None);
    assert_eq!(
        target_version(
            "Bump a/b from 3.1.0 to 1234567",
            "dependabot/github_actions/a/b-1234567"
        ),
        None
    );
    assert_eq!(
        target_version("Update a/b", "dependabot/github_actions/a/b-1234567"),
        None
    );
    assert_eq!(
        target_version("Bump x from 1.0.0 to 2.0.0", ""),
        Some("2.0.0".to_owned())
    );
    // The dot must be in the core version, not in a pre-release suffix; a
    // bare major with a suffix is not read either.
    assert_eq!(target_version("Bump x from 1.0.0 to 5-beta.1", ""), None);
    // What the code returns today: a dotted core with a pre-release suffix
    // is a version, kept whole.
    assert_eq!(
        target_version("Bump x from 1.0.0 to 2.0.0-beta.1", ""),
        Some("2.0.0-beta.1".to_owned())
    );
}

#[test]
fn a_github_actions_major_tag_without_a_dot_is_a_target_version() {
    use nostromo::data::perri_curation::dependabot::target_version;
    assert_eq!(
        target_version("Bump actions/checkout from 4 to 5", ""),
        Some("5".to_owned())
    );
    assert_eq!(
        target_version("Bump actions/checkout from v4 to v5", ""),
        Some("5".to_owned())
    );
    assert_eq!(
        target_version(
            "Update actions/checkout",
            "dependabot/github_actions/actions/checkout-5"
        ),
        Some("5".to_owned())
    );
    // The chip shows once a hold's recorded target differs.
    let f = held_at(
        "Bump actions/checkout from 4 to 5",
        "dependabot/github_actions/actions/checkout-5",
        Some(false),
        Some("4"),
    );
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::Held, QueueReason::NewTargetVersion))
    );
}

#[test]
fn a_long_digit_run_is_a_hash_not_a_version() {
    use nostromo::data::perri_curation::dependabot::target_version;
    assert_eq!(
        target_version("Bump a/b from 3 to 123456", ""),
        Some("123456".to_owned())
    );
    for run in [
        "1234567",
        "12345678901234567890",
        "1234567890123456789012345678901234567890",
    ] {
        assert_eq!(
            target_version(&format!("Bump a/b from 3 to {run}"), ""),
            None,
            "{run}"
        );
    }
}

#[test]
fn a_digits_only_commit_hash_never_shows_as_a_version_change() {
    let f = held_at(
        "Bump a/b from 3.1.0 to 1234567",
        "dependabot/github_actions/a/b-1234567",
        Some(false),
        Some("4.0.0"),
    );
    // The update type still reads the digits as a major (a hold either way);
    // what matters is that no version change is claimed.
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::Held, QueueReason::HeldRuleMajor))
    );
    let f = held_at(
        "Update a/b",
        "dependabot/github_actions/a/b-1234567",
        Some(false),
        Some("4.0.0"),
    );
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::Held, QueueReason::HeldRuleActions))
    );
}

#[test]
fn a_pr_i_reviewed_whose_activity_facts_carry_no_verdict_of_mine_is_shown() {
    // Facts read while I was only requested: no review of mine in them.  I
    // have commented since, `updated_at` moved, and both re-reads failed.
    let no_verdict = ActivityFacts {
        my_last_verdict: MyLastVerdict::None,
        ..Default::default()
    };
    for (label, facts_stale) in [("stale facts", true), ("fresh facts", false)] {
        let f = CandidateFacts {
            reviewed_by_me: true,
            listed: false,
            requested: false,
            my_review: None,
            activity: Some(&no_verdict),
            facts_stale,
            ..base()
        };
        assert_eq!(verdict(&f), NEEDS_YOU_FACTS_MISSING, "{label}");
    }
}

// ── Facts read before my review ──────────────────────────────────────────────

#[test]
fn facts_read_before_my_review_do_not_hide_a_review_the_reviews_api_found() {
    // The facts were read while I had not reviewed yet: no verdict of mine, no
    // reviewed head, no review.  The reviews API has since found my review, the
    // PR is not listed for me (it may be unlisted: I reviewed it), and the
    // facts cannot be re-read (stale) or were never re-read after my review.
    let before_my_review = ActivityFacts {
        my_last_verdict: MyLastVerdict::None,
        head_oid: HEAD.to_owned(),
        ..Default::default()
    };
    for state in ["CHANGES_REQUESTED", "COMMENTED", "DISMISSED"] {
        for facts_stale in [false, true] {
            for listed in [false, true] {
                for coarse in [false, true] {
                    let f = CandidateFacts {
                        my_review: Some((state, Some("2026-12-14T10:00:00Z"))),
                        listed,
                        reviewed_by_me: true,
                        activity: Some(&before_my_review),
                        facts_stale,
                        coarse_author_responded: coarse,
                        ..base()
                    };
                    let reason = if state == "DISMISSED" {
                        QueueReason::ReviewDismissed
                    } else if coarse {
                        QueueReason::AuthorReplied
                    } else {
                        QueueReason::FactsMissing
                    };
                    assert_eq!(
                        verdict(&f),
                        Some((QueueGroup::NeedsYou, reason)),
                        "{state}, stale={facts_stale}, listed={listed}, coarse={coarse}"
                    );
                }
            }
        }
    }
}

// ── Never absent: every candidate combination ────────────────────────────────

/// The one candidate that is absent on purpose.
const ABSENT_ON_PURPOSE: &str = "approved at the current known head, fresh facts, nothing moved";

/// How the PR's head and the facts' head relate.
#[derive(Debug, Clone, Copy, PartialEq)]
enum HeadCase {
    /// The PR's head is the one I reviewed, and the facts read the same.
    Same,
    /// The PR's head moved on; the facts read the new one too.
    Different,
    /// Neither the PR's head nor the facts' head is known.
    Unknown,
    /// The PR's own head is unknown, but the facts know it (the reviewed one).
    PrUnknownFactsKnow,
}

impl HeadCase {
    /// `(the PR's own head, the head the facts read)`.
    fn shas(self) -> (&'static str, &'static str) {
        match self {
            HeadCase::Same => (HEAD, HEAD),
            HeadCase::Different => ("sha-new", "sha-new"),
            HeadCase::Unknown => ("", ""),
            HeadCase::PrUnknownFactsKnow => ("", HEAD),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum FactsCase {
    Absent,
    /// Read, but before any review of mine: no verdict, no reviewed head.
    NoVerdictOfMine,
    /// Read, and my newest review (at `HEAD`) is this verdict.
    Verdict(MyLastVerdict),
}

/// The operator's team, as the rules are told of it in the enumeration.
const MY_TEAM: &str = "42";

/// Something that happened since my review (one at a time; `Nothing` is the
/// quiet case).
#[derive(Debug, Clone, Copy, PartialEq)]
enum Moved {
    Nothing,
    /// A review is requested of me right now.
    Requested,
    /// The facts say a review was re-requested of me.
    RerequestedMe,
    /// The facts say a review was re-requested of my team.
    RerequestedMyTeam,
    Mentioned,
    DismissalFlag,
    ReadyAgain,
    /// The facts say the author replied (or pushed) after my review.
    AuthorReplied,
}

impl Moved {
    const ALL: [Moved; 8] = [
        Moved::Nothing,
        Moved::Requested,
        Moved::RerequestedMe,
        Moved::RerequestedMyTeam,
        Moved::Mentioned,
        Moved::DismissalFlag,
        Moved::ReadyAgain,
        Moved::AuthorReplied,
    ];

    /// The operator is asked again (of them, or of their team).
    fn asks_me_again(self) -> bool {
        matches!(
            self,
            Moved::Requested | Moved::RerequestedMe | Moved::RerequestedMyTeam
        )
    }

    /// Set the flag on the facts a read produced.
    fn apply(self, a: &mut ActivityFacts) {
        match self {
            Moved::Nothing | Moved::Requested => {}
            Moved::RerequestedMe => a.rerequested = true,
            Moved::RerequestedMyTeam => a.rerequested_teams = vec![MY_TEAM.into()],
            Moved::Mentioned => a.mentioned_me = true,
            Moved::DismissalFlag => a.review_dismissed = true,
            Moved::ReadyAgain => a.ready_again = true,
            Moved::AuthorReplied => a.author_responded = true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum AuthorCase {
    Human,
    DependabotCleanPatch,
    DependabotHeldMajor,
}

/// One point of the cross product, described by every dimension by name.
#[derive(Debug, Clone, Copy)]
struct Combo {
    listed: bool,
    reviewed_by_me: bool,
    api_review: Option<&'static str>,
    facts: FactsCase,
    /// Facts older than the PR's `updated_at` (never set when there are none).
    facts_stale: bool,
    head: HeadCase,
    coarse_author_responded: bool,
    ci_state: CiState,
    author: AuthorCase,
    moved: Moved,
}

impl Combo {
    fn is_candidate(&self) -> bool {
        self.listed || self.reviewed_by_me
    }

    fn activity(&self) -> Option<ActivityFacts> {
        let head_oid = self.head.shas().1.to_owned();
        let mut a = match self.facts {
            FactsCase::Absent => return None,
            FactsCase::NoVerdictOfMine => ActivityFacts {
                head_oid,
                ..Default::default()
            },
            FactsCase::Verdict(v) => ActivityFacts {
                head_oid,
                ..reviewed(v, HEAD)
            },
        };
        self.moved.apply(&mut a);
        Some(a)
    }

    /// The head the rules can know: the PR's own, else the facts'.
    fn known_head(&self) -> &'static str {
        let (sha, oid) = self.head.shas();
        if !sha.is_empty() || self.facts == FactsCase::Absent {
            sha
        } else {
            oid
        }
    }

    /// A head different from the one I reviewed is known.
    fn new_head_is_known(&self) -> bool {
        matches!(self.facts, FactsCase::Verdict(_))
            && !self.known_head().is_empty()
            && self.known_head() != HEAD
    }

    fn a_dismissal_is_given(&self) -> bool {
        self.api_review == Some("DISMISSED")
            || self.facts == FactsCase::Verdict(MyLastVerdict::Dismissed)
            || (self.facts != FactsCase::Absent && self.moved == Moved::DismissalFlag)
    }

    fn candidate_facts<'a>(&self, activity: Option<&'a ActivityFacts>) -> CandidateFacts<'a> {
        let author = match self.author {
            AuthorCase::Human => base(),
            AuthorCase::DependabotCleanPatch => clean_patch(),
            AuthorCase::DependabotHeldMajor => held_major(),
        };
        CandidateFacts {
            listed: self.listed,
            reviewed_by_me: self.reviewed_by_me,
            requested: self.moved == Moved::Requested,
            my_review: self.api_review.map(|s| (s, Some("2026-12-14T10:00:00Z"))),
            activity,
            facts_stale: self.facts_stale,
            head_sha: self.head.shas().0,
            coarse_author_responded: self.coarse_author_responded,
            ci_state: self.ci_state,
            ..author
        }
    }
}

/// The whole allow-list: a candidate absent on purpose, by name.  Anything not
/// named here must be shown.
fn absent_on_purpose(c: &Combo) -> Option<&'static str> {
    let approved_in_fresh_facts =
        c.facts == FactsCase::Verdict(MyLastVerdict::Approved) && !c.facts_stale;
    let at_the_known_head = matches!(c.head, HeadCase::Same | HeadCase::PrUnknownFactsKnow);
    let nothing_moved = c.moved == Moved::Nothing;
    (approved_in_fresh_facts && at_the_known_head && nothing_moved).then_some(ABSENT_ON_PURPOSE)
}

/// What is wrong with how `curate` treats this combination, if anything.
fn never_absent_problems(c: &Combo) -> Vec<String> {
    let activity = c.activity();
    let got = curate(
        &c.candidate_facts(activity.as_ref()),
        ME,
        &[MY_TEAM.to_owned()],
    )
    .map(|c| (c.group, c.reason));
    let tag = format!(
        "[facts {:?}, head {:?}, stale {}, moved {:?}]",
        c.facts, c.head, c.facts_stale, c.moved
    );
    let mut problems = Vec::new();
    match (absent_on_purpose(c), got) {
        (Some(_), None) => {}
        (Some(name), Some(_)) => problems.push(format!("allow-listed ({name}) but shown {tag}")),
        (None, None) => problems.push(format!("absent, but not allow-listed {tag}")),
        (None, Some(_)) => {}
    }
    // The one quiet derived group: only an approval at the known head, on fresh
    // facts, with an author reply as the sole cause.
    if let Some((QueueGroup::ApprovedReplies, reason)) = got {
        let only_a_reply = c.moved == Moved::AuthorReplied
            && c.facts == FactsCase::Verdict(MyLastVerdict::Approved)
            && !c.facts_stale
            && matches!(c.head, HeadCase::Same | HeadCase::PrUnknownFactsKnow)
            && reason == QueueReason::AuthorReplied;
        if !only_a_reply {
            problems.push(format!("approved_replies without its conditions {tag}"));
        }
    }
    if let Some((_, reason)) = got {
        let claim = |what: &str| format!("false claim of {what} {tag}");
        match reason {
            QueueReason::NewCommits if !c.new_head_is_known() => {
                problems.push(claim("new commits: no new head is known"))
            }
            QueueReason::AuthorReplied
                if !c.coarse_author_responded && c.moved != Moved::AuthorReplied =>
            {
                problems.push(claim("an author reply: nothing says the author replied"))
            }
            QueueReason::MentionedYou if c.moved != Moved::Mentioned => {
                problems.push(claim("a mention: none is given"))
            }
            QueueReason::ReadyAgain if c.moved != Moved::ReadyAgain => {
                problems.push(claim("ready again: the PR did not go back to ready"))
            }
            QueueReason::ReviewDismissed if !c.a_dismissal_is_given() => {
                problems.push(claim("a dismissed review: none is given"))
            }
            QueueReason::ReviewRequested if c.moved != Moved::Requested => {
                problems.push(claim("a review request: none exists"))
            }
            QueueReason::ReviewRequestedAgain if !c.moved.asks_me_again() => {
                problems.push(claim("a re-request: none exists"))
            }
            _ => {}
        }
    }
    problems
        .into_iter()
        .map(|p| format!("{p} | {c:?} -> {got:?}"))
        .collect()
}

/// One example per kind of failure, at most ~60 lines.
fn digest(failures: &[String]) -> String {
    let mut kinds: std::collections::BTreeMap<&str, (usize, &str)> = Default::default();
    for line in failures {
        let kind = line.split_once(" | ").map_or(line.as_str(), |(k, _)| k);
        kinds.entry(kind).or_insert((0, line.as_str())).0 += 1;
    }
    let mut lines: Vec<String> = kinds
        .values()
        .take(60)
        .map(|(n, first)| format!("{n} x {first}"))
        .collect();
    if kinds.len() > 60 {
        lines.push(format!("... and {} more kinds", kinds.len() - 60));
    }
    lines.join("\n")
}

#[test]
fn no_candidate_is_ever_absent_except_an_approval_at_the_known_head_on_fresh_facts() {
    let api_reviews = [
        None,
        Some("APPROVED"),
        Some("CHANGES_REQUESTED"),
        Some("COMMENTED"),
        Some("DISMISSED"),
        Some("PENDING"),
        Some("SOMETHING_NEW"),
    ];
    let verdicts = [
        MyLastVerdict::Approved,
        MyLastVerdict::ChangesRequested,
        MyLastVerdict::Commented,
        MyLastVerdict::Dismissed,
    ];
    let heads = [
        HeadCase::Same,
        HeadCase::Different,
        HeadCase::Unknown,
        HeadCase::PrUnknownFactsKnow,
    ];
    // (facts, stale, head).  Without facts there is nothing to be stale, and
    // "the facts know the head" has no meaning.
    let mut facts_cases = Vec::new();
    for head in &heads[..3] {
        facts_cases.push((FactsCase::Absent, false, *head));
    }
    let present = std::iter::once(FactsCase::NoVerdictOfMine)
        .chain(verdicts.into_iter().map(FactsCase::Verdict));
    for facts in present {
        for stale in [false, true] {
            for head in heads {
                facts_cases.push((facts, stale, head));
            }
        }
    }

    let mut candidates = 0usize;
    let mut allow_listed = 0usize;
    let mut failures: Vec<String> = Vec::new();
    for listed in [true, false] {
        for reviewed_by_me in [true, false] {
            for api_review in api_reviews {
                for (facts, facts_stale, head) in &facts_cases {
                    for coarse_author_responded in [false, true] {
                        for ci_state in [
                            CiState::Success,
                            CiState::Failure,
                            CiState::Pending,
                            CiState::Unknown,
                        ] {
                            for author in [
                                AuthorCase::Human,
                                AuthorCase::DependabotCleanPatch,
                                AuthorCase::DependabotHeldMajor,
                            ] {
                                for moved in Moved::ALL {
                                    let c = Combo {
                                        listed,
                                        reviewed_by_me,
                                        api_review,
                                        facts: *facts,
                                        facts_stale: *facts_stale,
                                        head: *head,
                                        coarse_author_responded,
                                        ci_state,
                                        author,
                                        moved,
                                    };
                                    // Events read from facts mean nothing without facts.
                                    let needs_facts =
                                        !matches!(moved, Moved::Nothing | Moved::Requested);
                                    if !c.is_candidate()
                                        || (needs_facts && c.facts == FactsCase::Absent)
                                    {
                                        continue;
                                    }
                                    candidates += 1;
                                    allow_listed += usize::from(absent_on_purpose(&c).is_some());
                                    failures.extend(never_absent_problems(&c));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // The enumeration itself must not silently shrink.
    assert!(
        candidates > 10_000,
        "only {candidates} candidates enumerated"
    );
    assert!(allow_listed > 0, "the allow-list entry is never exercised");
    assert!(
        failures.is_empty(),
        "{} combinations failed (of {candidates}); one example per kind:\n{}",
        failures.len(),
        digest(&failures)
    );
}

#[test]
fn an_approval_at_the_head_on_fresh_facts_comes_back_when_anything_happens() {
    // Quiet: the one absence.  Then each thing that can happen since the
    // approval, at the same head on fresh facts, puts it back with its reason.
    let expected = [
        (Moved::Nothing, None),
        (Moved::Requested, Some(QueueReason::ReviewRequestedAgain)),
        (
            Moved::RerequestedMe,
            Some(QueueReason::ReviewRequestedAgain),
        ),
        (
            Moved::RerequestedMyTeam,
            Some(QueueReason::ReviewRequestedAgain),
        ),
        (Moved::Mentioned, Some(QueueReason::MentionedYou)),
        (Moved::DismissalFlag, Some(QueueReason::ReviewDismissed)),
        (Moved::ReadyAgain, Some(QueueReason::ReadyAgain)),
        // The one cause that does not come back to Needs you: a reply alone
        // moves an approved PR to the quiet Approved replies group.
        (Moved::AuthorReplied, Some(QueueReason::AuthorReplied)),
    ];
    assert_eq!(expected.len(), Moved::ALL.len());
    for (moved, reason) in expected {
        for listed in [true, false] {
            let mut a = reviewed(MyLastVerdict::Approved, HEAD);
            moved.apply(&mut a);
            let f = CandidateFacts {
                activity: Some(&a),
                requested: moved == Moved::Requested,
                listed,
                reviewed_by_me: true,
                ..base()
            };
            let got = curate(&f, ME, &[MY_TEAM.to_owned()]).map(|c| (c.group, c.reason));
            assert_eq!(
                got,
                reason.map(|r| {
                    let group = if moved == Moved::AuthorReplied {
                        QueueGroup::ApprovedReplies
                    } else {
                        QueueGroup::NeedsYou
                    };
                    (group, r)
                }),
                "{moved:?}, listed={listed}"
            );
        }
    }
}

/// The second, time-limited absence.  `classify` hides a just-approved head for
/// `ttl` after the approval was recorded (a bridge over search-index lag), even
/// when the rules say the operator was asked again.  `curate` cannot see it, so
/// the enumeration above does not either: it is pinned here, at both sides of
/// the boundary, on an injected clock.
#[test]
fn the_fifteen_minute_approval_suppression_hides_a_reask_until_it_expires() {
    const TTL_SECS: u64 = 900;
    const APPROVED_AT: u64 = 1_000_000;
    let mut a = reviewed(MyLastVerdict::Approved, HEAD);
    a.mentioned_me = true;
    let candidate = Candidate {
        repo: "acme/widgets".into(),
        number: 7,
        seq: 0,
        title: "feat: a thing".into(),
        url: "https://example.invalid/acme/widgets/pull/7".into(),
        author: "alice".into(),
        is_bot: false,
        draft: false,
        updated_at: Some("2026-12-14T11:00:00Z".into()),
        head_sha: HEAD.into(),
        ci_state: CiState::Success,
        closed_or_merged: false,
        in_requested: false,
        in_needs_review: false,
        in_reviewed_by: true,
        my_review: Some(("APPROVED".into(), Some("2026-12-14T10:00:00Z".into()))),
        targeted_seen_at: None,
        head_ref: "feature/a-thing".into(),
        changed_lines: None,
        body_keys: Vec::new(),
        rule_review: false,
        activity: Some(a),
        activity_updated_at: Some("2026-12-14T11:00:00Z".into()),
        held_target: None,
    };
    let mut store = SuppressStore::new(
        std::env::temp_dir().join("perri-suppress-never-written.json"),
        std::time::Duration::from_secs(TTL_SECS),
    );
    store.record("acme/widgets", 7, HEAD, APPROVED_AT);
    let shown = |now: u64| {
        classify(
            &candidate,
            ME,
            &[],
            &store,
            now,
            &TicketScope::default(),
            None,
        )
        .map(|i| (i.group, i.reason))
    };

    // The rules alone put the mention back ...
    assert_eq!(
        curate_candidate(&candidate, ME, &[]).map(|c| (c.group, c.reason)),
        Some((QueueGroup::NeedsYou, QueueReason::MentionedYou))
    );
    // ... but not within the window: the last second inside it is hidden,
    assert_eq!(shown(APPROVED_AT + TTL_SECS - 1), None);
    // and from the moment it expires the row is shown, with its reason.
    assert_eq!(
        shown(APPROVED_AT + TTL_SECS),
        Some((Some(QueueGroup::NeedsYou), Some(QueueReason::MentionedYou)))
    );
}

#[test]
fn a_dismissal_the_facts_know_of_is_named_listed_or_not() {
    // The facts read my dismissed review at this head and nothing after it:
    // no rule hides it, and the row says why it is back.
    let a = reviewed(MyLastVerdict::Dismissed, HEAD);
    for listed in [true, false] {
        for facts_stale in [false, true] {
            let f = CandidateFacts {
                activity: Some(&a),
                facts_stale,
                listed,
                reviewed_by_me: true,
                ..base()
            };
            assert_eq!(
                verdict(&f),
                Some((QueueGroup::NeedsYou, QueueReason::ReviewDismissed)),
                "listed={listed} stale={facts_stale}"
            );
        }
    }
}

// ── Approved replies: approved here, and the author only replied since ──────

const APPROVED_REPLIES_AUTHOR_REPLIED: Option<(QueueGroup, QueueReason)> =
    Some((QueueGroup::ApprovedReplies, QueueReason::AuthorReplied));

fn approved_and_replied() -> ActivityFacts {
    let mut a = reviewed(MyLastVerdict::Approved, HEAD);
    a.author_responded = true;
    a
}

#[test]
fn an_approval_at_the_head_with_only_an_author_reply_since_is_approved_replies() {
    let a = approved_and_replied();
    for listed in [true, false] {
        for head_sha in [HEAD, ""] {
            let f = CandidateFacts {
                activity: Some(&a),
                listed,
                reviewed_by_me: true,
                head_sha,
                ..base()
            };
            assert_eq!(
                verdict(&f),
                APPROVED_REPLIES_AUTHOR_REPLIED,
                "listed={listed} head_sha={head_sha:?} (the facts know the head)"
            );
        }
    }
}

#[test]
fn approved_replies_keeps_what_other_reviewers_did() {
    for (others_reviewed, others_requested_changes, want) in [
        (false, false, AlsoReviewed::None),
        (true, false, AlsoReviewed::Reviewed),
        (true, true, AlsoReviewed::ChangesRequested),
    ] {
        let mut a = approved_and_replied();
        a.others_reviewed = others_reviewed;
        a.others_requested_changes = others_requested_changes;
        let c = curate(
            &CandidateFacts {
                activity: Some(&a),
                ..base()
            },
            ME,
            &[],
        )
        .unwrap();
        assert_eq!(c.group, QueueGroup::ApprovedReplies);
        assert_eq!(c.also_reviewed, want);
    }
}

#[test]
fn any_cause_besides_a_reply_puts_an_approved_pr_back_in_needs_you_even_with_a_reply() {
    type Tweak = fn(&mut ActivityFacts);
    let causes: [(&str, Tweak, QueueReason); 5] = [
        (
            "mention",
            |a| a.mentioned_me = true,
            QueueReason::MentionedYou,
        ),
        (
            "dismissal",
            |a| a.review_dismissed = true,
            QueueReason::ReviewDismissed,
        ),
        (
            "ready again",
            |a| a.ready_again = true,
            QueueReason::ReadyAgain,
        ),
        (
            "re-request of me",
            |a| a.rerequested = true,
            QueueReason::ReviewRequestedAgain,
        ),
        (
            "re-request of my team",
            |a| a.rerequested_teams = vec!["42".into()],
            QueueReason::ReviewRequestedAgain,
        ),
    ];
    for (label, tweak, reason) in causes {
        for with_reply in [false, true] {
            let mut a = reviewed(MyLastVerdict::Approved, HEAD);
            a.author_responded = with_reply;
            tweak(&mut a);
            let f = CandidateFacts {
                activity: Some(&a),
                ..base()
            };
            let got = curate(&f, ME, &["42".to_owned()]).map(|c| (c.group, c.reason));
            assert_eq!(
                got,
                Some((QueueGroup::NeedsYou, reason)),
                "{label}, with_reply={with_reply}"
            );
        }
    }
    // A pending request of me (not from the facts) is the same.
    let a = approved_and_replied();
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
fn a_new_head_beats_an_author_reply_on_an_approved_pr() {
    // The PR's own head moved.
    let a = approved_and_replied();
    let f = CandidateFacts {
        activity: Some(&a),
        head_sha: "sha-moved",
        ..base()
    };
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::NeedsYou, QueueReason::NewCommits))
    );
    // The facts' own head moved.
    let mut a = approved_and_replied();
    a.head_oid = "sha-moved".into();
    let f = CandidateFacts {
        activity: Some(&a),
        head_sha: "",
        ..base()
    };
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::NeedsYou, QueueReason::NewCommits))
    );
    // Approved at an older head: not the head I approved.
    let mut a = reviewed(MyLastVerdict::Approved, "sha-older");
    a.author_responded = true;
    let f = CandidateFacts {
        activity: Some(&a),
        ..base()
    };
    assert_eq!(
        verdict(&f),
        Some((QueueGroup::NeedsYou, QueueReason::NewCommits))
    );
}

#[test]
fn doubtful_facts_never_make_an_approved_reply_quiet() {
    // Stale facts, with and without the coarse fallback saying the author replied.
    for facts_reply in [false, true] {
        for coarse in [false, true] {
            for head_sha in [HEAD, ""] {
                let mut a = reviewed(MyLastVerdict::Approved, HEAD);
                a.author_responded = facts_reply;
                let f = CandidateFacts {
                    head_sha,
                    coarse_author_responded: coarse,
                    reviewed_by_me: true,
                    ..stale(&a)
                };
                assert_eq!(
                    verdict(&f).map(|v| v.0),
                    Some(QueueGroup::NeedsYou),
                    "stale facts, facts_reply={facts_reply} coarse={coarse} head_sha={head_sha:?}"
                );
            }
        }
    }
    // The coarse fallback by itself, on stale facts that know the same head.
    let a = reviewed(MyLastVerdict::Approved, HEAD);
    let f = CandidateFacts {
        coarse_author_responded: true,
        reviewed_by_me: true,
        ..stale(&a)
    };
    assert_eq!(verdict(&f), NEEDS_YOU_FACTS_MISSING);

    // An unknown head: neither the PR's nor the facts' is known.
    let mut a = approved_and_replied();
    a.head_oid = String::new();
    let f = CandidateFacts {
        activity: Some(&a),
        head_sha: "",
        reviewed_by_me: true,
        ..base()
    };
    assert_eq!(verdict(&f).map(|v| v.0), Some(QueueGroup::NeedsYou));

    // Missing facts: an approval known only from the reviews API, with the
    // author possibly having replied.
    for coarse in [false, true] {
        for listed in [false, true] {
            let f = CandidateFacts {
                my_review: Some(("APPROVED", Some("2026-12-14T10:00:00Z"))),
                activity: None,
                listed,
                reviewed_by_me: true,
                coarse_author_responded: coarse,
                ..base()
            };
            assert_eq!(
                verdict(&f).map(|v| v.0),
                Some(QueueGroup::NeedsYou),
                "no facts, coarse={coarse} listed={listed}"
            );
        }
    }
}

#[test]
fn an_author_reply_still_brings_back_a_pr_i_did_not_approve() {
    for v in [
        MyLastVerdict::ChangesRequested,
        MyLastVerdict::Commented,
        MyLastVerdict::Dismissed,
    ] {
        let mut a = reviewed(v, HEAD);
        a.author_responded = true;
        let f = CandidateFacts {
            activity: Some(&a),
            ..base()
        };
        let got = verdict(&f).unwrap();
        assert_eq!(got.0, QueueGroup::NeedsYou, "{v:?}");
        if v != MyLastVerdict::Dismissed {
            assert_eq!(got.1, QueueReason::AuthorReplied, "{v:?}");
        }
    }
}

#[test]
fn failing_checks_and_a_hold_still_outrank_an_approved_reply() {
    let a = approved_and_replied();
    let failing = CandidateFacts {
        ci_state: CiState::Failure,
        activity: Some(&a),
        ..base()
    };
    assert_eq!(verdict(&failing).unwrap().0, QueueGroup::CiNotReady);
    let held = CandidateFacts {
        activity: Some(&a),
        ..held_major()
    };
    assert_eq!(verdict(&held).unwrap().0, QueueGroup::Held);
}

#[test]
fn a_quiet_approval_is_still_absent_and_a_reply_is_the_only_thing_that_changes_that() {
    let quiet = reviewed(MyLastVerdict::Approved, HEAD);
    let f = CandidateFacts {
        activity: Some(&quiet),
        ..base()
    };
    assert_eq!(verdict(&f), None);
    let a = approved_and_replied();
    let f = CandidateFacts {
        activity: Some(&a),
        ..base()
    };
    assert_eq!(verdict(&f), APPROVED_REPLIES_AUTHOR_REPLIED);
}
