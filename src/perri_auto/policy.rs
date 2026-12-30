//! Auto mode's rules, pure, and the only place its host-level rules live:
//! [`consider`] says what to do with one newly proposed decision.
//!
//! The decision-level rules are `perri_decisions::auto_answer`; the live ones
//! (head, CI, the operator's own review, the kill switch) are the posting
//! engine's. No rule here is about the repository or about how many reviews were
//! posted: auto mode acts on any repository the token can review and has no
//! rate limit of its own.

use super::text::review_text_ok;
use super::{AutoStatus, HostEgress, Lapse};
use crate::data::perri_decisions::{
    auto_answer, review_for, Answer, AutoSkip, DecisionPr, PerriDecision,
};

/// The standing permission as the rules read it: the store's own view, with the
/// grant and the login no wire ever carries.
#[derive(Clone, PartialEq, Eq)]
pub struct Permission {
    pub status: AutoStatus,
    pub armed_at_ms: Option<i64>,
    /// The token's GitHub login when it was armed.
    pub login: Option<String>,
    pub grant_id: Option<String>,
}

/// What this Mac is.
#[derive(Clone, PartialEq, Eq)]
pub struct HostFacts {
    /// Not a rule: it decides only the card's redaction and `device_arm`.
    pub egress: HostEgress,
    /// The token's GitHub login now; `None` when GitHub would not say.
    pub login: Option<String>,
    pub rules_version: u32,
}

/// One PR's live facts (`github.rs`), in the order of the decision's `prs`.
#[derive(Clone, PartialEq, Eq)]
pub struct PrFacts {
    /// `None` when the read failed.
    pub author: Option<AuthorFacts>,
    /// The queue saw the operator's own review on the decision's head. `false`
    /// proves nothing: the engine asks GitHub before it posts.
    pub reviewed_by_me: bool,
}

/// GitHub's `author_association`, `user.login` and `user.type`.
#[derive(Clone, PartialEq, Eq)]
pub struct AuthorFacts {
    pub login: String,
    pub association: String,
    pub user_type: String,
}

/// What to do with a decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Consider {
    Post { answer: Answer, grant_id: String },
    Skip(AutoSkip),
    Lapse(Lapse),
    Ignore,
}

/// Step 1 on its own: is `d` one auto mode looks at, given `p`? The runner asks
/// it first, so nothing is read from GitHub for a decision that is not.
pub fn in_scope(p: &Permission, d: &PerriDecision) -> bool {
    p.status.is_armed()
        && p.armed_at_ms
            .is_some_and(|at| d.created_at.timestamp_millis() >= at)
}

/// May auto mode review this author's PR: an owner, a member or a collaborator,
/// or dependabot itself (the app's bot account, not a user of that name).
pub fn author_trusted(a: &AuthorFacts) -> bool {
    matches!(a.association.as_str(), "OWNER" | "MEMBER" | "COLLABORATOR")
        || (a.login == "dependabot[bot]" && a.user_type == "Bot")
}

/// Is this PR `me`'s own, by the decision's record or by the live read?
pub fn is_own(me: &str, pr: &DecisionPr, live: Option<&PrFacts>) -> bool {
    pr.author.eq_ignore_ascii_case(me)
        || live
            .and_then(|f| f.author.as_ref())
            .is_some_and(|a| a.login.eq_ignore_ascii_case(me))
}

/// The rules, in order; the first that decides wins.
pub fn consider(p: &Permission, host: &HostFacts, d: &PerriDecision, prs: &[PrFacts]) -> Consider {
    // 1. On, and proposed since (never retroactive).
    if !in_scope(p, d) {
        return Consider::Ignore;
    }
    let Some(grant_id) = p.grant_id.clone() else {
        return Consider::Ignore;
    };
    // 2. The account that armed it is the account that would post.
    let me = match (&host.login, &p.login) {
        (Some(now), Some(armed)) if now.eq_ignore_ascii_case(armed) => now,
        _ => return Consider::Lapse(Lapse::IdentityChanged),
    };
    // 3. Never the operator's own PR, by the record and by the live read.
    if (d.prs.iter().enumerate()).any(|(i, pr)| is_own(me, pr, prs.get(i))) {
        return Consider::Skip(AutoSkip::OwnPr);
    }
    // 4. The decision's own rules.
    let answer = match auto_answer(d) {
        Ok(answer) => answer,
        Err(skip) => return Consider::Skip(skip),
    };
    // 5. Exactly what would be posted carries no mention, link, image or HTML.
    if !review_for(d, answer).is_some_and(|r| review_text_ok(&r)) {
        return Consider::Skip(AutoSkip::UnsafeText);
    }
    // 6. Every author is trusted; one that is not skips the whole batch.
    if prs.len() != d.prs.len()
        || !prs
            .iter()
            .all(|f| f.author.as_ref().is_some_and(author_trusted))
    {
        return Consider::Skip(AutoSkip::AuthorNotTrusted);
    }
    // 7. The queue saw no review of the operator's on that head (the engine
    // checks GitHub's own list).
    if prs.iter().any(|f| f.reviewed_by_me) {
        return Consider::Skip(AutoSkip::AlreadyReviewed);
    }
    // 8.
    Consider::Post { answer, grant_id }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::perri_decisions::{
        Confidence, DecisionKind, DecisionState, Recommendation, ReviewDraft, ReviewEvent,
    };
    use chrono::{DateTime, Utc};

    const ARMED: i64 = 1_700_000_000_000;

    fn pr(number: u64) -> DecisionPr {
        DecisionPr {
            repo: "owner/repo".into(),
            number,
            head_sha: "a".repeat(40),
            title: "t".into(),
            author: "someone".into(),
            changed_lines: None,
            ci: Default::default(),
            protected: false,
        }
    }

    fn decision() -> PerriDecision {
        PerriDecision {
            id: "d".repeat(22),
            nonce: "n".repeat(22),
            offered_at_ms: ARMED,
            created_at: DateTime::<Utc>::from_timestamp_millis(ARMED).unwrap(),
            run_id: None,
            kind: DecisionKind::Single,
            prs: vec![pr(1)],
            recommendation: Recommendation::Approve,
            confidence: Confidence::High,
            checks_incomplete: false,
            denied_commands: 0,
            draft_secret: false,
            auto_skip: None,
            counts: Default::default(),
            reasoning: String::new(),
            reasoning_redacted: false,
            draft: Some(ReviewDraft {
                event: ReviewEvent::Approve,
                body: "Looks good.".into(),
                comments: Vec::new(),
            }),
            batch_label: None,
            state: DecisionState::Open,
            stale_reason: None,
            answered: None,
            outcome: None,
            ended_at: None,
        }
    }

    fn author(association: &str, login: &str, user_type: &str) -> AuthorFacts {
        AuthorFacts {
            login: login.into(),
            association: association.into(),
            user_type: user_type.into(),
        }
    }

    /// Everything `consider` reads, all of it good.
    struct Case {
        p: Permission,
        host: HostFacts,
        d: PerriDecision,
        prs: Vec<PrFacts>,
    }

    fn good() -> Case {
        Case {
            p: Permission {
                status: AutoStatus::On,
                armed_at_ms: Some(ARMED),
                login: Some("operator".into()),
                grant_id: Some("g".repeat(22)),
            },
            host: HostFacts {
                egress: HostEgress::Work,
                login: Some("Operator".into()),
                rules_version: 1,
            },
            d: decision(),
            prs: vec![PrFacts {
                author: Some(author("MEMBER", "someone", "User")),
                reviewed_by_me: false,
            }],
        }
    }

    fn verdict(change: impl FnOnce(&mut Case)) -> Consider {
        let mut c = good();
        change(&mut c);
        consider(&c.p, &c.host, &c.d, &c.prs)
    }

    fn post() -> Consider {
        Consider::Post {
            answer: Answer::Approve,
            grant_id: "g".repeat(22),
        }
    }

    #[test]
    fn everything_good_posts_the_recommendation_on_any_mac_and_when_reconfirm_is_due() {
        assert_eq!(verdict(|_| {}), post());
        assert_eq!(verdict(|c| c.p.status = AutoStatus::ReconfirmDue), post());
        for egress in [HostEgress::Personal, HostEgress::Standalone] {
            assert_eq!(verdict(|c| c.host.egress = egress), post());
        }
        assert_eq!(verdict(|c| c.d.prs[0].repo = "another/one".into()), post());
    }

    #[test]
    fn step_1_ignores_what_is_not_on_and_what_was_proposed_before() {
        for status in AutoStatus::ALL.iter().filter(|s| !s.is_armed()) {
            assert_eq!(verdict(|c| c.p.status = *status), Consider::Ignore);
        }
        assert_eq!(
            verdict(|c| c.p.armed_at_ms = Some(ARMED + 1)),
            Consider::Ignore,
            "never retroactive"
        );
        assert_eq!(verdict(|c| c.p.armed_at_ms = None), Consider::Ignore);
        assert_eq!(verdict(|c| c.p.grant_id = None), Consider::Ignore);
    }

    #[test]
    fn step_2_lapses_when_the_account_changed_or_is_not_known() {
        let lapse = Consider::Lapse(Lapse::IdentityChanged);
        assert_eq!(verdict(|c| c.host.login = Some("other".into())), lapse);
        assert_eq!(verdict(|c| c.host.login = None), lapse);
        assert_eq!(verdict(|c| c.p.login = None), lapse);
    }

    #[test]
    fn step_3_never_posts_on_the_operators_own_pr() {
        let own = Consider::Skip(AutoSkip::OwnPr);
        assert_eq!(verdict(|c| c.d.prs[0].author = "OPERATOR".into()), own);
        assert_eq!(
            verdict(|c| c.prs[0].author = Some(author("OWNER", "operator", "User"))),
            own
        );
    }

    #[test]
    fn step_4_gives_the_decisions_own_reason() {
        type Change = fn(&mut Case);
        let table: [(Change, AutoSkip); 6] = [
            (
                |c| c.d.confidence = Confidence::Medium,
                AutoSkip::LowConfidence,
            ),
            (
                |c| c.d.confidence = Confidence::Low,
                AutoSkip::LowConfidence,
            ),
            (
                |c| c.d.recommendation = Recommendation::Discuss,
                AutoSkip::Recommendation,
            ),
            (|c| c.d.checks_incomplete = true, AutoSkip::ChecksIncomplete),
            (|c| c.d.denied_commands = 1, AutoSkip::CommandsDenied),
            (|c| c.d.draft_secret = true, AutoSkip::SecretInDraft),
        ];
        for (change, want) in table {
            assert_eq!(verdict(change), Consider::Skip(want));
        }
    }

    #[test]
    fn step_5_judges_exactly_what_would_be_posted() {
        let body = |c: &mut Case| c.d.draft.as_mut().unwrap().body = "cc @someone".into();
        assert_eq!(verdict(body), Consider::Skip(AutoSkip::UnsafeText));
        // Her reasoning is never posted, so it is not judged.
        assert_eq!(verdict(|c| c.d.reasoning = "cc @someone".into()), post());
    }

    #[test]
    fn step_6_trusts_members_and_dependabot_itself_and_skips_a_batch_whole() {
        for a in ["OWNER", "MEMBER", "COLLABORATOR"] {
            assert!(author_trusted(&author(a, "x", "User")), "{a}");
        }
        for a in [
            "CONTRIBUTOR",
            "FIRST_TIME_CONTRIBUTOR",
            "FIRST_TIMER",
            "MANNEQUIN",
            "NONE",
            "member",
            "",
        ] {
            assert!(!author_trusted(&author(a, "x", "User")), "{a}");
        }
        assert!(author_trusted(&author("NONE", "dependabot[bot]", "Bot")));
        assert!(!author_trusted(&author("NONE", "dependabot[bot]", "User")));
        assert!(!author_trusted(&author("NONE", "dependabot", "Bot")));

        let no = Consider::Skip(AutoSkip::AuthorNotTrusted);
        assert_eq!(verdict(|c| c.prs[0].author = None), no, "a failed read");
        assert_eq!(verdict(|c| c.prs.clear()), no, "facts for every PR");
        let batch = |second: &'static str| {
            move |c: &mut Case| {
                c.d.kind = DecisionKind::Batch;
                c.d.draft = None;
                c.d.prs.push(pr(2));
                c.prs.push(PrFacts {
                    author: Some(author(second, "y", "User")),
                    reviewed_by_me: false,
                });
            }
        };
        assert_eq!(verdict(batch("COLLABORATOR")), post());
        assert_eq!(verdict(batch("CONTRIBUTOR")), no);
    }

    #[test]
    fn step_7_leaves_a_head_the_operator_reviewed() {
        assert_eq!(
            verdict(|c| c.prs[0].reviewed_by_me = true),
            Consider::Skip(AutoSkip::AlreadyReviewed)
        );
    }

    /// Each case breaks its own step and every later one: the earliest decides.
    #[test]
    fn the_first_step_that_fails_decides() {
        type Break = fn(&mut Case);
        let steps: [(Break, Consider); 7] = [
            (|c| c.p.status = AutoStatus::Off, Consider::Ignore),
            (
                |c| c.p.login = Some("other".into()),
                Consider::Lapse(Lapse::IdentityChanged),
            ),
            (
                |c| c.d.prs[0].author = "operator".into(),
                Consider::Skip(AutoSkip::OwnPr),
            ),
            (
                |c| c.d.checks_incomplete = true,
                Consider::Skip(AutoSkip::ChecksIncomplete),
            ),
            (
                |c| c.d.draft.as_mut().unwrap().body = "https://x".into(),
                Consider::Skip(AutoSkip::UnsafeText),
            ),
            (
                |c| c.prs[0].author = None,
                Consider::Skip(AutoSkip::AuthorNotTrusted),
            ),
            (
                |c| c.prs[0].reviewed_by_me = true,
                Consider::Skip(AutoSkip::AlreadyReviewed),
            ),
        ];
        for (first, (_, want)) in steps.iter().enumerate() {
            let got = verdict(|c| steps[first..].iter().for_each(|(b, _)| b(c)));
            assert_eq!(&got, want, "step {}", first + 1);
        }
    }

    /// The three words kept for older readers are produced nowhere here.
    #[test]
    fn the_retired_skip_words_are_never_produced() {
        let rules = include_str!("policy.rs");
        let rules = rules.split("#[cfg(test)]").next().unwrap();
        for (name, code) in [("policy", rules), ("runner", include_str!("runner.rs"))] {
            for word in ["RepoNotAllowed", "AutoSkip::RateLimit", "WorkHost"] {
                assert!(!code.contains(word), "{name} produces {word}");
            }
        }
    }
}
