//! The live facts the rules need about each PR of a decision: who its author is
//! to the repository, from one `GET /repos/{owner}/{repo}/pulls/{n}` through the
//! posting engine's own client (its token, its base URL, its respect for a rate
//! limit), and whether the queue saw the operator's own review on that head.
//! The queue only saves a read: a row that is missing, stale or has no reviewed
//! head says nothing, and the engine reads GitHub's own list before it posts.
//! Nothing GitHub says is logged.

use super::policy::{AuthorFacts, PrFacts};
use crate::data::perri_decisions::post::ApiError;
use crate::data::perri_decisions::{Engine, PerriDecision};
use crate::data::perri_queue::PrQueueItem;

/// [`PrFacts`] for each of `d`'s PRs, in order. After a read that failed the
/// rest are not read: one unknown author already skips the whole decision.
/// The second value says GitHub answered with a rate limit.
pub async fn pr_facts(
    engine: &Engine,
    d: &PerriDecision,
    queue: &[PrQueueItem],
) -> (Vec<PrFacts>, bool) {
    let mut facts = Vec::with_capacity(d.prs.len());
    let mut failed: Option<ApiError> = None;
    for pr in &d.prs {
        let author = match failed {
            Some(_) => None,
            None => match engine.live_author(&pr.repo, pr.number).await {
                Ok(a) => Some(AuthorFacts {
                    login: a.login,
                    association: a.association,
                    user_type: a.user_type,
                }),
                Err(e) => {
                    failed = Some(e);
                    None
                }
            },
        };
        let reviewed_by_me = queue.iter().any(|i| {
            i.number == pr.number
                && i.repo.eq_ignore_ascii_case(&pr.repo)
                && i.my_last_reviewed_head
                    .as_deref()
                    .is_some_and(|h| h.eq_ignore_ascii_case(&pr.head_sha))
        });
        facts.push(PrFacts {
            author,
            reviewed_by_me,
        });
    }
    (facts, failed == Some(ApiError::RateLimited))
}
