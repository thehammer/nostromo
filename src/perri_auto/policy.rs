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
use crate::data::perri_decisions::{auto_answer, review_for, Answer, AutoSkip, PerriDecision};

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
    /// The queue saw the operator's own review on the decision's head.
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
    let own = |login: &str| login.eq_ignore_ascii_case(me);
    if d.prs.iter().any(|pr| own(&pr.author))
        || prs
            .iter()
            .any(|f| f.author.as_ref().is_some_and(|a| own(&a.login)))
    {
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
    // 7. The operator has not reviewed that head.
    if prs.iter().any(|f| f.reviewed_by_me) {
        return Consider::Skip(AutoSkip::AlreadyReviewed);
    }
    // 8.
    Consider::Post { answer, grant_id }
}
