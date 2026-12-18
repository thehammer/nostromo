//! What "the author responded" means on a queue row, and what it costs to know.
//!
//! `new_activity` used to fire on any `updated_at` bump more than 30 seconds
//! after the operator's review: the operator's own later comment, another
//! reviewer's review and any bot comment all read as "the author responded",
//! so `changes_req` rows lit up for nothing.  It now means exactly one thing:
//! the PR author pushed, commented or replied after the operator's last
//! review.  Another human's review is reported separately as `others_reviewed`.
//!
//! Three layers are defended here:
//!
//! 1. `ActivityFacts::compute` — the pure derivation, as a table.
//! 2. The query — it must never ask GitHub for comment text.
//! 3. The poll — `PerriQueueNativeSource::fetch` against a fake GitHub: which
//!    rows appear, and, as important, how many activity requests the poll
//!    spends (once per changed `updated_at`, capped per poll, never for a
//!    candidate the cheap 30-second gate already rejects).
//!
//! The relay (targeted) side is covered in `perri_targeted_relay.rs`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use wiremock::matchers::{body_string_contains, method, path, path_regex, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use nostromo::config::Config;
use nostromo::data::github_client::GithubClient;
use nostromo::data::perri_activity::{
    parse_activity, ActivityFacts, ReviewEntry, TimelineEvent, TimelineKind, PR_ACTIVITY_QUERY,
};
use nostromo::data::perri_queue::{PrQueueItem, PrQueueSnapshot};
use nostromo::data::perri_queue_native::{
    PerriQueueNativeSource, QueueCaches, API_BASE_OVERRIDE, MAX_ACTIVITY_READS_PER_POLL,
};
use nostromo::data::perri_suppress::SuppressStore;

const ME: &str = "operator";
const AUTHOR: &str = "alice";
const REPO: &str = "example-org/app";

// Fixed instants.  Everything is relative to the operator's review at `REVIEWED`.
const BEFORE: &str = "2026-06-07T10:00:00Z";
const REVIEWED: &str = "2026-06-07T11:00:00Z";
const AFTER: &str = "2026-06-07T11:30:00Z";
const HEAD: &str = "sha-reviewed";

// ═════════════════════════════════════════════════════════════════════════════
// ActivityFacts::compute — the pure derivation
// ═════════════════════════════════════════════════════════════════════════════

fn event(kind: TimelineKind, actor: &str, at: &str) -> TimelineEvent {
    TimelineEvent {
        kind,
        actor: actor.to_owned(),
        at: at.to_owned(),
    }
}

fn review(state: &str, author: &str, at: &str, oid: &str) -> ReviewEntry {
    ReviewEntry {
        state: state.to_owned(),
        submitted_at: Some(at.to_owned()),
        author: author.to_owned(),
        author_is_bot: false,
        commit_oid: oid.to_owned(),
    }
}

fn bot_review(state: &str, author: &str, at: &str, oid: &str) -> ReviewEntry {
    ReviewEntry {
        author_is_bot: true,
        ..review(state, author, at, oid)
    }
}

/// The operator's own review at `REVIEWED`, made on `HEAD`.
fn my_review() -> ReviewEntry {
    review("CHANGES_REQUESTED", ME, REVIEWED, HEAD)
}

fn compute(
    timeline: &[TimelineEvent],
    reviews: &[ReviewEntry],
    head: &str,
    author: &str,
) -> ActivityFacts {
    ActivityFacts::compute(timeline, reviews, head, ME, author)
}

struct Case {
    label: &'static str,
    timeline: Vec<TimelineEvent>,
    reviews: Vec<ReviewEntry>,
    head: &'static str,
    author: &'static str,
    author_responded: bool,
    others_reviewed: bool,
}

#[test]
fn activity_facts_table() {
    use TimelineKind::*;

    let cases = vec![
        // (a) the operator talking to herself is not the author responding.
        Case {
            label: "(a) only the operator commented after her review",
            timeline: vec![event(IssueComment, ME, AFTER)],
            reviews: vec![my_review()],
            head: HEAD,
            author: AUTHOR,
            author_responded: false,
            others_reviewed: false,
        },
        Case {
            label: "(a) only the operator reviewed again (a COMMENTED review)",
            timeline: vec![event(Review, ME, AFTER)],
            reviews: vec![my_review(), review("COMMENTED", ME, AFTER, HEAD)],
            head: HEAD,
            author: AUTHOR,
            author_responded: false,
            others_reviewed: false,
        },
        // (b) another human reviewing is its own fact, whatever the verdict.
        Case {
            label: "(b) another human approved after",
            timeline: vec![event(Review, "bob", AFTER)],
            reviews: vec![my_review(), review("APPROVED", "bob", AFTER, HEAD)],
            head: HEAD,
            author: AUTHOR,
            author_responded: false,
            others_reviewed: true,
        },
        Case {
            label: "(b) another human requested changes after",
            timeline: vec![],
            reviews: vec![my_review(), review("CHANGES_REQUESTED", "bob", AFTER, HEAD)],
            head: HEAD,
            author: AUTHOR,
            author_responded: false,
            others_reviewed: true,
        },
        Case {
            label: "(b) another human left a COMMENTED review after",
            timeline: vec![],
            reviews: vec![my_review(), review("COMMENTED", "bob", AFTER, HEAD)],
            head: HEAD,
            author: AUTHOR,
            author_responded: false,
            others_reviewed: true,
        },
        Case {
            label: "(b) another human's review before mine does not count",
            timeline: vec![],
            reviews: vec![review("APPROVED", "bob", BEFORE, HEAD), my_review()],
            head: HEAD,
            author: AUTHOR,
            author_responded: false,
            others_reviewed: false,
        },
        // (c) a CI bot that is not the author is noise.
        Case {
            label: "(c) a CI bot commented after",
            timeline: vec![event(IssueComment, "ci-bot[bot]", AFTER)],
            reviews: vec![my_review()],
            head: HEAD,
            author: AUTHOR,
            author_responded: false,
            others_reviewed: false,
        },
        Case {
            label: "(c) a CI bot reviewed after",
            timeline: vec![event(Review, "ci-bot[bot]", AFTER)],
            reviews: vec![
                my_review(),
                bot_review("COMMENTED", "ci-bot[bot]", AFTER, HEAD),
            ],
            head: HEAD,
            author: AUTHOR,
            author_responded: false,
            others_reviewed: false,
        },
        // (d) the author talking.
        Case {
            label: "(d) the author commented after",
            timeline: vec![event(IssueComment, AUTHOR, AFTER)],
            reviews: vec![my_review()],
            head: HEAD,
            author: AUTHOR,
            author_responded: true,
            others_reviewed: false,
        },
        Case {
            label: "(d) logins compare case-insensitively",
            timeline: vec![event(IssueComment, "Alice", AFTER)],
            reviews: vec![my_review()],
            head: HEAD,
            author: "alice",
            author_responded: true,
            others_reviewed: false,
        },
        // (e) a reply in a review thread is a review by the author.
        Case {
            label: "(e) the author's review (a thread reply) after",
            timeline: vec![],
            reviews: vec![my_review(), review("COMMENTED", AUTHOR, AFTER, HEAD)],
            head: HEAD,
            author: AUTHOR,
            author_responded: true,
            others_reviewed: false,
        },
        Case {
            label: "(e) the author's review shows only on the timeline",
            timeline: vec![event(Review, AUTHOR, AFTER)],
            reviews: vec![my_review()],
            head: HEAD,
            author: AUTHOR,
            author_responded: true,
            others_reviewed: false,
        },
        // (f) pushing.
        Case {
            label: "(f) the head moved past the commit the review was made on",
            timeline: vec![],
            reviews: vec![my_review()],
            head: "sha-newer",
            author: AUTHOR,
            author_responded: true,
            others_reviewed: false,
        },
        Case {
            label: "(f) an unknown head is not evidence of a push",
            timeline: vec![],
            reviews: vec![my_review()],
            head: "",
            author: AUTHOR,
            author_responded: false,
            others_reviewed: false,
        },
        // (g) a force push that lands on the same tree still moved the branch.
        Case {
            label: "(g) the author force-pushed to the same head",
            timeline: vec![event(ForcePush, AUTHOR, AFTER)],
            reviews: vec![my_review()],
            head: HEAD,
            author: AUTHOR,
            author_responded: true,
            others_reviewed: false,
        },
        // (h) a bot author's own comments are the author responding.
        Case {
            label: "(h) a bot author commented as dependabot[bot]",
            timeline: vec![event(IssueComment, "dependabot[bot]", AFTER)],
            reviews: vec![my_review()],
            head: HEAD,
            author: "dependabot[bot]",
            author_responded: true,
            others_reviewed: false,
        },
        Case {
            label: "(h) a bot author commented as plain dependabot",
            timeline: vec![event(IssueComment, "dependabot", AFTER)],
            reviews: vec![my_review()],
            head: HEAD,
            author: "dependabot[bot]",
            author_responded: true,
            others_reviewed: false,
        },
        Case {
            label: "(h) a human commenting on a bot's PR is not the author responding",
            timeline: vec![event(IssueComment, "bob", AFTER)],
            reviews: vec![my_review()],
            head: HEAD,
            author: "dependabot[bot]",
            author_responded: false,
            others_reviewed: false,
        },
        // (j) the review time is the line; at or before it does not count.
        Case {
            label: "(j) an author comment at the very instant of the review",
            timeline: vec![event(IssueComment, AUTHOR, REVIEWED)],
            reviews: vec![my_review()],
            head: HEAD,
            author: AUTHOR,
            author_responded: false,
            others_reviewed: false,
        },
        Case {
            label: "(j) author activity before the review",
            timeline: vec![
                event(IssueComment, AUTHOR, BEFORE),
                event(ForcePush, AUTHOR, BEFORE),
                event(Review, AUTHOR, BEFORE),
            ],
            reviews: vec![review("COMMENTED", AUTHOR, BEFORE, HEAD), my_review()],
            head: HEAD,
            author: AUTHOR,
            author_responded: false,
            others_reviewed: false,
        },
        // (j) with several reviews of hers, the newest is the baseline,
        // wherever it sits in the list.
        Case {
            label: "(j) author commented between her old and new review: not after the newest",
            timeline: vec![event(IssueComment, AUTHOR, "2026-06-07T10:30:00Z")],
            reviews: vec![
                my_review(), // newest listed first on purpose
                review("COMMENTED", ME, BEFORE, "sha-old"),
            ],
            head: HEAD,
            author: AUTHOR,
            author_responded: false,
            others_reviewed: false,
        },
        Case {
            label: "(j) author commented after her newest of several reviews",
            timeline: vec![event(IssueComment, AUTHOR, AFTER)],
            reviews: vec![review("COMMENTED", ME, BEFORE, "sha-old"), my_review()],
            head: HEAD,
            author: AUTHOR,
            author_responded: true,
            others_reviewed: false,
        },
        Case {
            label: "(j) another human reviewed between her reviews: before the newest, so not new",
            timeline: vec![],
            reviews: vec![
                review("COMMENTED", ME, BEFORE, "sha-old"),
                review("APPROVED", "bob", "2026-06-07T10:30:00Z", "sha-old"),
                my_review(),
            ],
            head: HEAD,
            author: AUTHOR,
            author_responded: false,
            others_reviewed: false,
        },
        Case {
            label: "(j) a head equal to her older review's commit still differs from the newest's",
            timeline: vec![],
            reviews: vec![review("COMMENTED", ME, BEFORE, "sha-old"), my_review()],
            head: "sha-old",
            author: AUTHOR,
            author_responded: true,
            others_reviewed: false,
        },
        // Both at once.
        Case {
            label: "author and another human both responded",
            timeline: vec![event(IssueComment, AUTHOR, AFTER)],
            reviews: vec![my_review(), review("APPROVED", "bob", AFTER, HEAD)],
            head: HEAD,
            author: AUTHOR,
            author_responded: true,
            others_reviewed: true,
        },
    ];

    for c in cases {
        let got = compute(&c.timeline, &c.reviews, c.head, c.author);
        assert_eq!(
            (got.author_responded, got.others_reviewed),
            (c.author_responded, c.others_reviewed),
            "{}: got {got:?}",
            c.label
        );
        // The baseline is her newest review, whatever order the list is in.
        let newest = c
            .reviews
            .iter()
            .filter(|r| r.author == ME)
            .max_by_key(|r| r.submitted_at.clone())
            .unwrap();
        let mine = got.my_last_review.as_ref().unwrap_or_else(|| {
            panic!(
                "{}: the operator reviewed, so my_last_review is set",
                c.label
            )
        });
        assert_eq!(
            Some(mine.submitted_at.as_str()),
            newest.submitted_at.as_deref(),
            "{}: baseline is her newest review",
            c.label
        );
        assert_eq!(mine.state, newest.state, "{}", c.label);
        assert_eq!(mine.commit_oid, newest.commit_oid, "{}", c.label);
    }
}

/// (i) With no review of hers there is nothing to have responded to.
#[test]
fn mentions_carry_the_times_the_operator_was_mentioned_and_nobody_elses() {
    use TimelineKind::*;
    let timeline = [
        event(Mentioned, ME, BEFORE),
        event(Mentioned, "someone-else", AFTER),
        event(Mentioned, ME, AFTER),
        // Not a mention.
        event(IssueComment, ME, AFTER),
        // A mention with no actor GitHub could name is nobody's.
        event(Mentioned, "", AFTER),
    ];
    let reviewed = compute(&timeline, &[my_review()], HEAD, AUTHOR);
    assert_eq!(reviewed.mentions, vec![BEFORE.to_owned(), AFTER.to_owned()]);

    // Whether or not the operator reviewed.
    let never_reviewed = compute(&timeline, &[], HEAD, AUTHOR);
    assert_eq!(
        never_reviewed.mentions,
        vec![BEFORE.to_owned(), AFTER.to_owned()]
    );

    let nobody = compute(
        &[event(Mentioned, "someone-else", AFTER)],
        &[],
        HEAD,
        AUTHOR,
    );
    assert!(nobody.mentions.is_empty());
}

#[test]
fn without_a_review_by_the_operator_nothing_responded_and_no_baseline() {
    use TimelineKind::*;

    let facts = compute(
        &[event(IssueComment, AUTHOR, AFTER)],
        &[review("APPROVED", "bob", AFTER, HEAD)],
        "sha-newer",
        AUTHOR,
    );
    assert!(!facts.author_responded, "{facts:?}");
    assert!(!facts.others_reviewed, "{facts:?}");
    assert_eq!(facts.my_last_review, None);

    let empty = compute(&[], &[], HEAD, AUTHOR);
    assert_eq!(empty.my_last_review, None);
    assert!(!empty.author_responded && !empty.others_reviewed);
}

/// Nit: the comparison is strict.  An author comment in the very second of the
/// review does not count; a push in that second still does (head check).
#[test]
fn a_comment_in_the_same_second_as_the_review_does_not_count_but_a_push_does() {
    use TimelineKind::*;

    let same_second = compute(
        &[event(IssueComment, AUTHOR, REVIEWED)],
        &[my_review()],
        HEAD,
        AUTHOR,
    );
    assert!(!same_second.author_responded, "{same_second:?}");

    let pushed = compute(&[], &[my_review()], "sha-newer", AUTHOR);
    assert!(pushed.author_responded, "{pushed:?}");
}

/// Item 5: a bot never counts for `others_reviewed`, for reviews as for comments.
#[test]
fn a_bot_review_after_mine_is_not_others_reviewed() {
    let facts = compute(
        &[],
        &[
            my_review(),
            bot_review("COMMENTED", "review-bot", AFTER, HEAD),
        ],
        HEAD,
        AUTHOR,
    );
    assert!(!facts.others_reviewed, "{facts:?}");
    assert!(!facts.author_responded, "{facts:?}");
}

// ═════════════════════════════════════════════════════════════════════════════
// parse_activity: what a GraphQL answer means
// ═════════════════════════════════════════════════════════════════════════════

/// Item 3: the reviews window is the last 100 entries, and thread replies
/// count as reviews.  When the operator's review fell out of it the facts are
/// unknown (`None`, so the row is shown), not "nothing happened".
#[test]
fn an_operator_review_outside_the_reviews_window_means_unknown_facts() {
    let replies: Vec<Value> = (0..100)
        .map(|_| gql_review(AUTHOR, "User", "COMMENTED", AFTER))
        .collect();
    let body = activity_answer(
        (AUTHOR, "User"),
        replies,
        vec![gql_comment(AUTHOR, "User", AFTER)],
    )
    .to_string();

    assert_eq!(parse_activity(&body, ME), None);
}

#[test]
fn an_operator_review_inside_the_window_gives_facts() {
    let body = activity_answer(
        (AUTHOR, "User"),
        vec![gql_my_review()],
        vec![gql_comment(ME, "User", AFTER)],
    )
    .to_string();

    let facts = parse_activity(&body, ME).expect("facts");
    assert!(
        !facts.author_responded && !facts.others_reviewed,
        "{facts:?}"
    );
    assert!(facts.my_last_review.is_some());
}

/// Item 4: an edit of an old comment is not a response.  Only `createdAt` is
/// read, and the query never asks for `updatedAt`.
#[test]
fn an_edited_old_comment_does_not_count() {
    let edited = json!({
        "__typename": "IssueComment", "author": gql_actor(AUTHOR, "User"),
        "createdAt": BEFORE, "updatedAt": AFTER
    });
    let body = activity_answer((AUTHOR, "User"), vec![gql_my_review()], vec![edited]).to_string();

    let facts = parse_activity(&body, ME).expect("facts");
    assert!(!facts.author_responded, "{facts:?}");
}

#[test]
fn activity_query_never_asks_for_updated_at() {
    assert!(
        !PR_ACTIVITY_QUERY.contains("updatedAt"),
        "{PR_ACTIVITY_QUERY}"
    );
}

/// The timeline's commit dates are git dates (skew-prone); the head check is
/// the push signal, so the query no longer asks for them.
#[test]
fn activity_query_does_not_read_timeline_commits() {
    assert!(!PR_ACTIVITY_QUERY.contains("PULL_REQUEST_COMMIT"));
    assert!(!PR_ACTIVITY_QUERY.contains("committedDate"));
}

// ═════════════════════════════════════════════════════════════════════════════
// The query asks for facts, never text
// ═════════════════════════════════════════════════════════════════════════════

/// The queue is metadata.  A comment's text has no business in this read, and a
/// stray `body` field is how it would creep in.
#[test]
fn activity_query_never_asks_for_comment_text() {
    assert!(!PR_ACTIVITY_QUERY.contains("body"), "{PR_ACTIVITY_QUERY}");
    assert!(
        !PR_ACTIVITY_QUERY.contains("bodyText"),
        "{PR_ACTIVITY_QUERY}"
    );
}

/// The read covers the last 100 of each: enough to see past a long thread.
#[test]
fn activity_query_reads_the_last_hundred_reviews_and_timeline_items() {
    assert!(
        PR_ACTIVITY_QUERY.contains("reviews(last: 100)"),
        "{PR_ACTIVITY_QUERY}"
    );
    assert!(
        PR_ACTIVITY_QUERY.contains("timelineItems(last: 100"),
        "{PR_ACTIVITY_QUERY}"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// Poll level harness
// ═════════════════════════════════════════════════════════════════════════════

struct Harness {
    source: PerriQueueNativeSource,
    client: GithubClient,
    suppress: Arc<Mutex<SuppressStore>>,
    caches: QueueCaches,
    _dir: tempfile::TempDir,
}

impl Harness {
    fn new(server: &MockServer) -> Self {
        API_BASE_OVERRIDE.with(|c| *c.borrow_mut() = Some(server.uri()));

        let dir = tempfile::tempdir().unwrap();
        let hosts_path = dir.path().join("hosts.yml");
        std::fs::write(
            &hosts_path,
            "github.com:\n  oauth_token: test-token\n  user: operator\n  git_protocol: https\n",
        )
        .unwrap();
        std::env::remove_var("GITHUB_TOKEN");

        let config = Config {
            github_token_path: Some(hosts_path.clone()),
            perri_state: Some(dir.path().to_path_buf()),
            ..Default::default()
        };
        let client = GithubClient::new(Some(&hosts_path)).unwrap();
        let suppress = Arc::new(Mutex::new(SuppressStore::new(
            dir.path().join("approvals-state.json"),
            Duration::from_secs(900),
        )));

        Harness {
            source: PerriQueueNativeSource::new(config),
            client,
            suppress,
            caches: QueueCaches::default(),
            _dir: dir,
        }
    }

    async fn fetch(&mut self) -> PrQueueSnapshot {
        self.source
            .fetch(&self.client, ME, &mut self.caches, &self.suppress)
            .await
            .expect("fetch() should succeed")
    }
}

fn search_item(number: u64, author: &str, updated_at: &str) -> Value {
    json!({
        "number": number,
        "title": format!("PR {number}"),
        "html_url": format!("https://github.com/{REPO}/pull/{number}"),
        "repository_url": format!("https://api.github.com/repos/{REPO}"),
        "user": { "login": author },
        "draft": false,
        "updated_at": updated_at,
    })
}

async fn mount_searches(
    server: &MockServer,
    requested: Vec<Value>,
    needs: Vec<Value>,
    reviewed: Vec<Value>,
) {
    for (q, items) in [
        (
            "is:open is:pr review-requested:@me org:Carefeed archived:false",
            requested,
        ),
        (
            "is:open is:pr review:required org:Carefeed archived:false",
            needs,
        ),
        (
            "is:open is:pr reviewed-by:@me org:Carefeed archived:false",
            reviewed,
        ),
    ] {
        Mock::given(method("GET"))
            .and(path("/search/issues"))
            .and(query_param("q", q))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items": items})))
            .mount(server)
            .await;
    }
}

/// The REST side of a poll for every PR number: the operator's last review is a
/// CHANGES_REQUESTED at `REVIEWED`, the head is `HEAD`, CI is green.
async fn mount_rest_for_all_prs(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path_regex(r"^/repos/example-org/app/pulls/\d+/reviews$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!([
            {"state": "CHANGES_REQUESTED", "submitted_at": REVIEWED, "user": {"login": ME}}
        ])))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(r"^/repos/example-org/app/pulls/\d+$"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"head": {"sha": HEAD}, "state": "open", "merged_at": null})),
        )
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex(r".*/commits/.*/check-runs"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "check_runs": [{
                "name": "build", "status": "completed", "conclusion": "success",
                "id": 1, "app": { "slug": "github-actions" }, "output": {}
            }]
        })))
        .mount(server)
        .await;
}

// ── GraphQL activity answers ──────────────────────────────────────────────────

fn gql_actor(login: &str, typename: &str) -> Value {
    json!({"login": login, "__typename": typename})
}

/// The operator's review, as GraphQL reports it.
fn gql_my_review() -> Value {
    json!({
        "state": "CHANGES_REQUESTED", "submittedAt": REVIEWED,
        "author": gql_actor(ME, "User"), "commit": {"oid": HEAD}
    })
}

fn gql_review(login: &str, typename: &str, state: &str, at: &str) -> Value {
    json!({
        "state": state, "submittedAt": at,
        "author": gql_actor(login, typename), "commit": {"oid": HEAD}
    })
}

fn gql_comment(login: &str, typename: &str, at: &str) -> Value {
    json!({"__typename": "IssueComment", "author": gql_actor(login, typename), "createdAt": at})
}

fn gql_timeline_review(login: &str, typename: &str, at: &str) -> Value {
    json!({"__typename": "PullRequestReview", "author": gql_actor(login, typename), "submittedAt": at})
}

/// An activity answer: the PR's author, its reviews and its timeline.  Head is
/// the commit the operator reviewed, so only the timeline and other reviews
/// can speak.
fn activity_answer(author: (&str, &str), reviews: Vec<Value>, timeline: Vec<Value>) -> Value {
    json!({"data": {"repository": {"pullRequest": {
        "headRefOid": HEAD,
        "author": gql_actor(author.0, author.1),
        "reviews": {"nodes": reviews},
        "timelineItems": {"nodes": timeline},
    }}}})
}

/// Mount an activity answer for one PR number.
async fn mount_activity_for(server: &MockServer, number: u64, answer: Value) {
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_string_contains("PrActivity"))
        .and(body_string_contains(format!("\"number\":{number}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(answer))
        .mount(server)
        .await;
}

/// Mount one activity answer for every PR.
async fn mount_activity_any(server: &MockServer, answer: Value) {
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_string_contains("PrActivity"))
        .respond_with(ResponseTemplate::new(200).set_body_json(answer))
        .mount(server)
        .await;
}

/// Every activity request that reached the fake GitHub, as its body text.
async fn activity_requests(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|r| r.url.path() == "/graphql")
        .map(|r| String::from_utf8_lossy(&r.body).into_owned())
        .filter(|b| b.contains("PrActivity"))
        .collect()
}

/// PR `number` as a CHANGES_REQUESTED PR in the reviewed-by-me search only,
/// updated well past the 30-second gate.
fn reviewed_pr(number: u64, author: &str) -> Value {
    search_item(number, author, "2026-06-07T12:00:00Z")
}

fn find(items: &[PrQueueItem], number: u64) -> Option<&PrQueueItem> {
    items.iter().find(|i| i.number == number)
}

// ═════════════════════════════════════════════════════════════════════════════
// Q1-1 .. Q1-4: which rows the poll shows
// ═════════════════════════════════════════════════════════════════════════════

/// Q1-1: the operator replying on her own PR review is not the author
/// responding.  The activity read ran (so this is the new rule, not luck) and
/// the PR stays out of the queue.
#[tokio::test]
async fn only_the_operators_later_comment_does_not_put_the_pr_in_changes_req() {
    let server = MockServer::start().await;
    let mut h = Harness::new(&server);
    mount_searches(&server, vec![], vec![], vec![reviewed_pr(42, AUTHOR)]).await;
    mount_rest_for_all_prs(&server).await;
    mount_activity_any(
        &server,
        activity_answer(
            (AUTHOR, "User"),
            vec![gql_my_review()],
            vec![gql_comment(ME, "User", AFTER)],
        ),
    )
    .await;

    let items = h.fetch().await.items;

    assert_eq!(
        activity_requests(&server).await.len(),
        1,
        "the PR passed the cheap gate, so its activity is read once"
    );
    assert!(
        find(&items, 42).is_none(),
        "no one but the operator spoke; got {items:?}"
    );
}

/// Q1-2: the author commenting is the author responding.
#[tokio::test]
async fn an_author_comment_after_the_review_shows_a_changes_req_row_with_author_responded() {
    let server = MockServer::start().await;
    let mut h = Harness::new(&server);
    mount_searches(&server, vec![], vec![], vec![reviewed_pr(42, AUTHOR)]).await;
    mount_rest_for_all_prs(&server).await;
    mount_activity_any(
        &server,
        activity_answer(
            (AUTHOR, "User"),
            vec![gql_my_review()],
            vec![gql_comment(AUTHOR, "User", AFTER)],
        ),
    )
    .await;

    let items = h.fetch().await.items;

    let row = find(&items, 42).unwrap_or_else(|| panic!("row expected; got {items:?}"));
    assert_eq!(row.bucket, "changes_req");
    assert!(row.author_responded, "{row:?}");
    assert!(
        row.new_activity,
        "new_activity equals author_responded: {row:?}"
    );
    assert!(!row.others_reviewed, "{row:?}");
}

/// Q1-3: another human reviewing is not the author responding.
#[tokio::test]
async fn only_another_human_reviewer_does_not_put_the_pr_in_changes_req() {
    let server = MockServer::start().await;
    let mut h = Harness::new(&server);
    mount_searches(&server, vec![], vec![], vec![reviewed_pr(42, AUTHOR)]).await;
    mount_rest_for_all_prs(&server).await;
    mount_activity_any(
        &server,
        activity_answer(
            (AUTHOR, "User"),
            vec![
                gql_my_review(),
                gql_review("bob", "User", "APPROVED", AFTER),
            ],
            vec![gql_timeline_review("bob", "User", AFTER)],
        ),
    )
    .await;

    let items = h.fetch().await.items;

    assert_eq!(activity_requests(&server).await.len(), 1);
    assert!(find(&items, 42).is_none(), "got {items:?}");
}

/// Q1-3: a `changes_req` row where both happened says both. (Reading reviews
/// for `requested`/`needs_review` rows is a later slice.)
#[tokio::test]
async fn a_changes_req_row_reports_others_reviewed_alongside_author_responded() {
    let server = MockServer::start().await;
    let mut h = Harness::new(&server);
    mount_searches(&server, vec![], vec![], vec![reviewed_pr(42, AUTHOR)]).await;
    mount_rest_for_all_prs(&server).await;
    mount_activity_any(
        &server,
        activity_answer(
            (AUTHOR, "User"),
            vec![
                gql_my_review(),
                gql_review("bob", "User", "APPROVED", AFTER),
            ],
            vec![
                gql_timeline_review("bob", "User", AFTER),
                gql_comment(AUTHOR, "User", AFTER),
            ],
        ),
    )
    .await;

    let items = h.fetch().await.items;

    let row = find(&items, 42).unwrap_or_else(|| panic!("row expected; got {items:?}"));
    assert_eq!(row.bucket, "changes_req");
    assert!(row.others_reviewed, "{row:?}");
    assert!(row.author_responded, "{row:?}");
}

/// Q1-4: a bot that is not the author is noise; a bot that *is* the author
/// responding is the author responding.
#[tokio::test]
async fn a_non_author_bot_comment_shows_nothing() {
    let server = MockServer::start().await;
    let mut h = Harness::new(&server);
    mount_searches(&server, vec![], vec![], vec![reviewed_pr(42, AUTHOR)]).await;
    mount_rest_for_all_prs(&server).await;
    mount_activity_any(
        &server,
        activity_answer(
            (AUTHOR, "User"),
            vec![
                gql_my_review(),
                gql_review("ci-bot", "Bot", "COMMENTED", AFTER),
            ],
            vec![
                gql_comment("ci-bot", "Bot", AFTER),
                gql_timeline_review("ci-bot", "Bot", AFTER),
            ],
        ),
    )
    .await;

    let items = h.fetch().await.items;

    assert_eq!(activity_requests(&server).await.len(), 1);
    assert!(find(&items, 42).is_none(), "got {items:?}");
}

#[tokio::test]
async fn a_dependabot_pr_with_a_dependabot_comment_after_the_review_has_author_responded() {
    let server = MockServer::start().await;
    let mut h = Harness::new(&server);
    mount_searches(
        &server,
        vec![],
        vec![],
        vec![
            reviewed_pr(10, "dependabot[bot]"),
            // A held major whose facts were read: a person's comment does not
            // lift the hold, and facts that cannot be read are shown instead.
            {
                let mut p = reviewed_pr(11, "dependabot[bot]");
                p["title"] = json!("Bump x from 1.0.0 to 2.0.0");
                p
            },
        ],
    )
    .await;
    mount_rest_for_all_prs(&server).await;
    // 10: the bot author itself commented (GraphQL spells its login without
    // the `[bot]` suffix).
    mount_activity_for(
        &server,
        10,
        activity_answer(
            ("dependabot", "Bot"),
            vec![gql_my_review()],
            vec![gql_comment("dependabot", "Bot", AFTER)],
        ),
    )
    .await;
    // 11: only a human commented on the bot's PR.
    let mut answer = activity_answer(
        ("dependabot", "Bot"),
        vec![gql_my_review()],
        vec![gql_comment("bob", "User", AFTER)],
    );
    answer["data"]["repository"]["pullRequest"]["headRefName"] = json!("dependabot/npm_and_yarn/x");
    mount_activity_for(&server, 11, answer).await;

    let items = h.fetch().await.items;

    let row = find(&items, 10).unwrap_or_else(|| panic!("row 10 expected; got {items:?}"));
    assert_eq!(row.bucket, "dependabot");
    assert!(row.author_responded, "{row:?}");
    assert!(
        find(&items, 11).is_none(),
        "a human comment on a bot PR is not the bot responding; got {items:?}"
    );
}

// ═════════════════════════════════════════════════════════════════════════════
// Q1-6: what the poll spends, and what it does when the read fails
// ═════════════════════════════════════════════════════════════════════════════

/// Q1-6(i): unknown is shown.  When the activity read fails the poll falls
/// back to the old rule (the PR was updated after the review) rather than
/// hiding a PR the author may well have answered.
#[tokio::test]
async fn a_failed_activity_read_falls_back_to_the_old_rule_and_shows_the_row() {
    let server = MockServer::start().await;
    let mut h = Harness::new(&server);
    mount_searches(&server, vec![], vec![], vec![reviewed_pr(42, AUTHOR)]).await;
    mount_rest_for_all_prs(&server).await;
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_string_contains("PrActivity"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;

    let items = h.fetch().await.items;

    assert_eq!(
        activity_requests(&server).await.len(),
        1,
        "the read was tried"
    );
    let row = find(&items, 42).unwrap_or_else(|| panic!("row expected; got {items:?}"));
    assert_eq!(row.bucket, "changes_req");
    assert!(row.new_activity, "{row:?}");
}

#[tokio::test]
async fn an_activity_answer_carrying_graphql_errors_falls_back_to_the_old_rule() {
    let server = MockServer::start().await;
    let mut h = Harness::new(&server);
    mount_searches(&server, vec![], vec![], vec![reviewed_pr(42, AUTHOR)]).await;
    mount_rest_for_all_prs(&server).await;
    mount_activity_any(
        &server,
        json!({"data": null, "errors": [{"message": "Something went wrong"}]}),
    )
    .await;

    let items = h.fetch().await.items;

    let row = find(&items, 42).unwrap_or_else(|| panic!("row expected; got {items:?}"));
    assert_eq!(row.bucket, "changes_req");
    assert!(row.new_activity, "{row:?}");
}

/// Q1-6(ii): the read costs one request per changed `updated_at`, not one per
/// poll.  A second poll over an unchanged PR spends nothing — and still shows
/// the same row.
#[tokio::test]
async fn a_second_poll_with_unchanged_updated_at_reads_no_activity_and_keeps_the_row() {
    let server = MockServer::start().await;
    let mut h = Harness::new(&server);
    mount_searches(&server, vec![], vec![], vec![reviewed_pr(42, AUTHOR)]).await;
    mount_rest_for_all_prs(&server).await;
    mount_activity_any(
        &server,
        activity_answer(
            (AUTHOR, "User"),
            vec![gql_my_review()],
            vec![gql_comment(AUTHOR, "User", AFTER)],
        ),
    )
    .await;

    let first = h.fetch().await.items;
    assert_eq!(activity_requests(&server).await.len(), 1);
    let second = h.fetch().await.items;

    assert_eq!(
        activity_requests(&server).await.len(),
        1,
        "the second poll must reuse the facts read at the same updated_at"
    );
    assert_eq!(second, first, "and show the same rows");
    assert!(find(&second, 42).is_some_and(|r| r.author_responded));
}

/// The same economy holds for a PR the poll found nothing on: not re-reading it
/// every minute is the point of caching a "no".
#[tokio::test]
async fn a_second_poll_with_unchanged_updated_at_does_not_reread_a_pr_with_no_author_response() {
    let server = MockServer::start().await;
    let mut h = Harness::new(&server);
    mount_searches(&server, vec![], vec![], vec![reviewed_pr(42, AUTHOR)]).await;
    mount_rest_for_all_prs(&server).await;
    mount_activity_any(
        &server,
        activity_answer(
            (AUTHOR, "User"),
            vec![gql_my_review()],
            vec![gql_comment(ME, "User", AFTER)],
        ),
    )
    .await;

    h.fetch().await;
    let second = h.fetch().await.items;

    assert_eq!(activity_requests(&server).await.len(), 1);
    assert!(find(&second, 42).is_none(), "got {second:?}");
}

/// Q1-6(ii), other half: a new `updated_at` makes the facts stale, so the PR is
/// read again and the author's reply surfaces.
#[tokio::test]
async fn a_changed_updated_at_reads_activity_again() {
    let server = MockServer::start().await;
    let mut h = Harness::new(&server);
    mount_searches(&server, vec![], vec![], vec![reviewed_pr(42, AUTHOR)]).await;
    mount_rest_for_all_prs(&server).await;
    mount_activity_any(
        &server,
        activity_answer(
            (AUTHOR, "User"),
            vec![gql_my_review()],
            vec![gql_comment(ME, "User", AFTER)],
        ),
    )
    .await;
    let first = h.fetch().await.items;
    assert!(find(&first, 42).is_none(), "nothing from the author yet");

    // The author replies; the PR's `updated_at` moves.  (`reset` also forgets
    // the requests so far, so the count below is this poll's alone.)
    server.reset().await;
    mount_searches(
        &server,
        vec![],
        vec![],
        vec![search_item(42, AUTHOR, "2026-06-07T12:30:00Z")],
    )
    .await;
    mount_rest_for_all_prs(&server).await;
    mount_activity_any(
        &server,
        activity_answer(
            (AUTHOR, "User"),
            vec![gql_my_review()],
            vec![
                gql_comment(ME, "User", AFTER),
                gql_comment(AUTHOR, "User", "2026-06-07T12:20:00Z"),
            ],
        ),
    )
    .await;

    let second = h.fetch().await.items;

    assert_eq!(activity_requests(&server).await.len(), 1);
    let row = find(&second, 42).unwrap_or_else(|| panic!("row expected; got {second:?}"));
    assert!(row.author_responded, "{row:?}");
}

/// Q1-6(iii): one busy poll cannot spend an unbounded number of GraphQL reads.
/// Candidates beyond the cap keep the old rule's verdict, so they are shown.
#[tokio::test]
async fn one_poll_reads_activity_for_at_most_the_per_poll_cap() {
    assert_eq!(MAX_ACTIVITY_READS_PER_POLL, 40, "the documented cap");

    let total = MAX_ACTIVITY_READS_PER_POLL as u64 + 5;
    let server = MockServer::start().await;
    let mut h = Harness::new(&server);
    mount_searches(
        &server,
        vec![],
        vec![],
        (100..100 + total).map(|n| reviewed_pr(n, AUTHOR)).collect(),
    )
    .await;
    mount_rest_for_all_prs(&server).await;
    mount_activity_any(
        &server,
        activity_answer(
            (AUTHOR, "User"),
            vec![gql_my_review()],
            vec![gql_comment(AUTHOR, "User", AFTER)],
        ),
    )
    .await;

    let items = h.fetch().await.items;

    let reads = activity_requests(&server).await.len();
    assert!(reads >= 1, "the poll did read activity");
    assert!(
        reads <= MAX_ACTIVITY_READS_PER_POLL,
        "{reads} activity reads in one poll; the cap is {MAX_ACTIVITY_READS_PER_POLL}"
    );
    assert_eq!(
        items.len() as u64,
        total,
        "PRs past the cap are unknown, and unknown is shown"
    );
}

/// Q2a: every candidate is read, but a draft and the operator's own PR cost
/// nothing, and do not stop a neighbour from being read.
#[tokio::test]
async fn a_draft_and_an_own_pr_cost_no_activity_request() {
    let server = MockServer::start().await;
    let mut h = Harness::new(&server);
    let mut draft = search_item(1, AUTHOR, "2026-06-07T12:00:00Z");
    draft["draft"] = json!(true);
    mount_searches(
        &server,
        vec![],
        vec![],
        vec![
            draft,
            search_item(3, ME, "2026-06-07T12:00:00Z"),
            search_item(2, AUTHOR, "2026-06-07T12:00:00Z"),
        ],
    )
    .await;
    mount_rest_for_all_prs(&server).await;
    mount_activity_any(
        &server,
        activity_answer(
            (AUTHOR, "User"),
            vec![gql_my_review()],
            vec![gql_comment(AUTHOR, "User", AFTER)],
        ),
    )
    .await;

    let items = h.fetch().await.items;

    let reads = activity_requests(&server).await;
    assert_eq!(reads.len(), 1, "only PR 2 is read; got {reads:?}");
    assert!(reads[0].contains("\"number\":2"), "{reads:?}");
    assert!(find(&items, 1).is_none(), "got {items:?}");
    assert!(find(&items, 3).is_none(), "got {items:?}");
    assert!(find(&items, 2).is_some(), "got {items:?}");
}

// ═════════════════════════════════════════════════════════════════════════════
// Perri round 1: an error never hides a row
// ═════════════════════════════════════════════════════════════════════════════

const LATER: &str = "2026-06-07T12:30:00Z";

/// Poll 1 reads "only the operator commented" at `updated_at` 12:00; the poll
/// then moves to 12:30 with the fake GitHub as given by `second`.
async fn poll_then_author_replies(
    server: &MockServer,
    h: &mut Harness,
    head_after: &str,
    second: impl FnOnce(&MockServer) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + '_>>,
) -> Vec<PrQueueItem> {
    mount_searches(server, vec![], vec![], vec![reviewed_pr(42, AUTHOR)]).await;
    mount_rest_for_all_prs(server).await;
    mount_activity_any(
        server,
        activity_answer(
            (AUTHOR, "User"),
            vec![gql_my_review()],
            vec![gql_comment(ME, "User", AFTER)],
        ),
    )
    .await;
    let first = h.fetch().await.items;
    assert!(find(&first, 42).is_none(), "poll 1 sees only the operator");

    server.reset().await;
    mount_searches(server, vec![], vec![], vec![search_item(42, AUTHOR, LATER)]).await;
    mount_rest_for_all_prs(server).await;
    if head_after != HEAD {
        Mock::given(method("GET"))
            .and(path_regex(r"^/repos/example-org/app/pulls/\d+$"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"head": {"sha": head_after}, "state": "open", "merged_at": null}),
            ))
            .with_priority(1)
            .mount(server)
            .await;
    }
    second(server).await;
    h.fetch().await.items
}

async fn mount_activity_failing(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_string_contains("PrActivity"))
        .respond_with(ResponseTemplate::new(502))
        .mount(server)
        .await;
}

/// Item 1 repro: facts read at an older `updated_at` said "no"; the author
/// replied; the new read fails.  The row must be shown.
#[tokio::test]
async fn a_failed_read_after_stale_no_facts_shows_the_row() {
    let server = MockServer::start().await;
    let mut h = Harness::new(&server);

    let items = poll_then_author_replies(&server, &mut h, HEAD, |s| {
        Box::pin(mount_activity_failing(s))
    })
    .await;

    let row = find(&items, 42).unwrap_or_else(|| panic!("row expected; got {items:?}"));
    assert_eq!(row.bucket, "changes_req");
    assert!(row.new_activity, "{row:?}");
}

/// The same with a head that moved since the stale facts were read.
#[tokio::test]
async fn a_failed_read_after_stale_facts_with_a_changed_head_shows_the_row() {
    let server = MockServer::start().await;
    let mut h = Harness::new(&server);

    let items = poll_then_author_replies(&server, &mut h, "sha-new", |s| {
        Box::pin(mount_activity_failing(s))
    })
    .await;

    assert!(find(&items, 42).is_some(), "got {items:?}");
}

/// Over budget with stale facts: 42 has stale "no" facts, 20 other PRs use the
/// whole budget first, so 42's read never happens.  42 must still be shown.
#[tokio::test]
async fn an_over_budget_pr_with_stale_no_facts_is_shown() {
    let server = MockServer::start().await;
    let mut h = Harness::new(&server);
    mount_searches(&server, vec![], vec![], vec![reviewed_pr(42, AUTHOR)]).await;
    mount_rest_for_all_prs(&server).await;
    mount_activity_any(
        &server,
        activity_answer(
            (AUTHOR, "User"),
            vec![gql_my_review()],
            vec![gql_comment(ME, "User", AFTER)],
        ),
    )
    .await;
    assert!(find(&h.fetch().await.items, 42).is_none());

    server.reset().await;
    let mut reviewed = vec![search_item(42, AUTHOR, LATER)];
    reviewed.extend(
        (100..100 + MAX_ACTIVITY_READS_PER_POLL as u64).map(|n| search_item(n, AUTHOR, LATER)),
    );
    mount_searches(&server, vec![], vec![], reviewed).await;
    // 42's review lookup is slow, so the others take the whole budget first.
    Mock::given(method("GET"))
        .and(path("/repos/example-org/app/pulls/42/reviews"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_millis(1500))
                .set_body_json(json!([
                    {"state": "CHANGES_REQUESTED", "submitted_at": REVIEWED, "user": {"login": ME}}
                ])),
        )
        .with_priority(1)
        .mount(&server)
        .await;
    mount_rest_for_all_prs(&server).await;
    mount_activity_any(
        &server,
        activity_answer(
            (AUTHOR, "User"),
            vec![gql_my_review()],
            vec![gql_comment(ME, "User", AFTER)],
        ),
    )
    .await;

    let items = h.fetch().await.items;

    assert_eq!(
        activity_requests(&server).await.len(),
        MAX_ACTIVITY_READS_PER_POLL,
        "the budget was spent, 42 not among the reads"
    );
    assert!(
        find(&items, 42).is_some(),
        "over budget means unknown, and unknown is shown; got {items:?}"
    );
}

/// Item 3 at poll level: the answer has no review by the operator (outside the
/// window), so the row is shown.
#[tokio::test]
async fn an_activity_answer_without_the_operators_review_shows_the_row() {
    let server = MockServer::start().await;
    let mut h = Harness::new(&server);
    mount_searches(&server, vec![], vec![], vec![reviewed_pr(42, AUTHOR)]).await;
    mount_rest_for_all_prs(&server).await;
    mount_activity_any(
        &server,
        activity_answer(
            (AUTHOR, "User"),
            (0..100)
                .map(|_| gql_review(AUTHOR, "User", "COMMENTED", AFTER))
                .collect(),
            vec![gql_comment(AUTHOR, "User", AFTER)],
        ),
    )
    .await;

    let items = h.fetch().await.items;

    assert!(find(&items, 42).is_some(), "got {items:?}");
}

/// Nit: facts carried between polls must not light the star on a row that
/// moved to `requested`.
#[tokio::test]
async fn carried_facts_never_set_author_responded_outside_changes_req() {
    let server = MockServer::start().await;
    let mut h = Harness::new(&server);
    mount_searches(&server, vec![], vec![], vec![reviewed_pr(42, AUTHOR)]).await;
    mount_rest_for_all_prs(&server).await;
    mount_activity_any(
        &server,
        activity_answer(
            (AUTHOR, "User"),
            vec![gql_my_review()],
            vec![gql_comment(AUTHOR, "User", AFTER)],
        ),
    )
    .await;
    let first = h.fetch().await.items;
    assert!(find(&first, 42).is_some_and(|r| r.bucket == "changes_req"));

    // The operator is asked to review again: the PR is in `requested`, same
    // `updated_at`, so the carried facts are still "fresh".
    server.reset().await;
    mount_searches(
        &server,
        vec![reviewed_pr(42, AUTHOR)],
        vec![],
        vec![reviewed_pr(42, AUTHOR)],
    )
    .await;
    mount_rest_for_all_prs(&server).await;

    let second = h.fetch().await.items;

    let row = find(&second, 42).unwrap_or_else(|| panic!("row expected; got {second:?}"));
    assert_eq!(row.bucket, "requested");
    assert!(!row.author_responded && !row.new_activity, "{row:?}");
}
