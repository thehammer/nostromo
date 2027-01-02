//! Lambert slice NS1: the Nostromo adapter behind `lambert_core`'s link sources.
//!
//! `NostromoSources` answers Lambert's four questions (the jobs, a plan's
//! print, a PR's canonical URL, a PR's state) from what Nostromo already
//! holds: Mother's job history and live feed, the plan fingerprint cache, the
//! enqueue ledger and the PR-state cache. Read from the outside, through the
//! `LinkSources` trait. The static tree is `tests/fixtures/lambert/mother_root/`
//! (see `lambert_link_sources.rs` for its job table); nothing here touches
//! `~/.mother` or `~/.nostromo`, the network, or the environment.

use std::path::{Path, PathBuf};

use lambert_core::loose_ends::ASKED_MARKER;
use lambert_core::sources::{
    JobFacts, JobState, Landed, LinkSources, LooseEndsFact, PrNamesFact, PrStatus,
};
use nostromo::data::pr_contents::PrContents;
use nostromo::data::pr_states::Landed as CachedLanded;
use nostromo::data::pr_states::PrStatus as CachedPrStatus;
use nostromo::data::pr_states::{PrState, PrStateCache};
use nostromo::lambert_host::sources::NostromoSources;
use nostromo::mother::history::{HistorySnapshot, JobHistory};
use nostromo::mother::plan_fingerprint::FingerprintCache;
use nostromo::mother::plan_sources::PlanSourceLedger;
use nostromo::mother::MotherJob;
use serde_json::json;
use tempfile::TempDir;

fn fixture_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/lambert/mother_root")
}

fn snapshot() -> HistorySnapshot {
    JobHistory::new(fixture_root()).all()
}

fn live_job(id: &str, state: &str) -> MotherJob {
    serde_json::from_value(json!({
        "id": id,
        "state": state,
        "title": "from the live feed",
        "repo": "demo",
    }))
    .expect("a MotherJob")
}

/// Sources over the fixture history with the given live feed, no ledger, an
/// empty PR cache.
fn sources_with_live(live: &[MotherJob]) -> NostromoSources<'static> {
    let prs_dir = TempDir::new().unwrap();
    NostromoSources::build(
        &snapshot(),
        live,
        None,
        leaked(FingerprintCache::default()),
        leaked(PrStateCache::open(prs_dir.path())),
    )
}

/// The sources borrow their caches; a test helper that returns them leaks the
/// (tiny, test-process-lifetime) caches rather than threading them through.
fn leaked<T>(value: T) -> &'static T {
    Box::leak(Box::new(value))
}

fn job(sources: &NostromoSources<'_>, id: &str) -> JobFacts {
    sources
        .jobs()
        .iter()
        .find(|j| j.id == id)
        .unwrap_or_else(|| panic!("no job {id} in the sources"))
        .clone()
}

const FIXTURE_IDS: [&str; 7] = [
    "job-live-1",
    "job-live-2",
    "job-live-3",
    "job-arch-1",
    "job-arch-2",
    "job-arch-3",
    "job-arch-4",
];

// ═════════════════════════════════════════════════════════════════════════════
// NS1-3  jobs
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn every_archived_and_live_job_appears_exactly_once() {
    let sources = sources_with_live(&[]);

    let mut ids: Vec<&str> = sources.jobs().iter().map(|j| j.id.as_str()).collect();
    ids.sort_unstable();
    let mut want = FIXTURE_IDS.to_vec();
    want.sort_unstable();
    assert_eq!(ids, want);
}

#[test]
fn a_live_feed_state_wins_over_the_history_record_for_the_same_job() {
    // History has job-live-1 running and job-live-2 queued.
    let live = [
        live_job("job-live-1", "awaiting"),
        live_job("job-live-2", "failed"),
    ];
    let sources = sources_with_live(&live);

    assert_eq!(job(&sources, "job-live-1").state, JobState::Awaiting);
    assert_eq!(job(&sources, "job-live-2").state, JobState::Failed);
    // Overlaid, not duplicated.
    assert_eq!(
        sources
            .jobs()
            .iter()
            .filter(|j| j.id == "job-live-1" || j.id == "job-live-2")
            .count(),
        2
    );
    // Jobs the live feed does not mention keep their history state.
    assert_eq!(job(&sources, "job-live-3").state, JobState::Failed);
}

#[test]
fn a_live_feed_state_also_wins_over_an_archived_record() {
    // job-arch-1 is "merged" (Unknown) in the archive.
    let sources = sources_with_live(&[live_job("job-arch-1", "succeeded")]);

    assert_eq!(job(&sources, "job-arch-1").state, JobState::Succeeded);
    assert_eq!(
        sources
            .jobs()
            .iter()
            .filter(|j| j.id == "job-arch-1")
            .count(),
        1
    );
}

#[test]
fn a_live_job_missing_from_history_is_added() {
    let sources = sources_with_live(&[live_job("job-live-9", "queued")]);

    assert_eq!(job(&sources, "job-live-9").state, JobState::Queued);
    assert_eq!(sources.jobs().len(), FIXTURE_IDS.len() + 1);
}

#[test]
fn mothers_state_words_map_to_job_states_and_anything_else_is_unknown() {
    let cases = [
        ("queued", JobState::Queued),
        ("ready", JobState::Ready),
        ("running", JobState::Running),
        ("awaiting", JobState::Awaiting),
        ("succeeded", JobState::Succeeded),
        ("failed", JobState::Failed),
        ("cancelled", JobState::Cancelled),
        ("merged", JobState::Unknown),
        ("bogus", JobState::Unknown),
    ];
    let live: Vec<MotherJob> = cases
        .iter()
        .enumerate()
        .map(|(i, (word, _))| live_job(&format!("job-state-{i}"), word))
        .collect();
    let sources = sources_with_live(&live);

    for (i, (word, want)) in cases.iter().enumerate() {
        assert_eq!(
            job(&sources, &format!("job-state-{i}")).state,
            *want,
            "state word {word:?}"
        );
    }
}

#[test]
fn archived_records_in_the_merged_state_are_unknown() {
    let sources = sources_with_live(&[]);

    for id in ["job-arch-1", "job-arch-2", "job-arch-4"] {
        assert_eq!(job(&sources, id).state, JobState::Unknown, "{id}");
    }
    assert_eq!(job(&sources, "job-arch-3").state, JobState::Failed);
    assert_eq!(job(&sources, "job-live-1").state, JobState::Running);
    assert_eq!(job(&sources, "job-live-2").state, JobState::Queued);
}

#[test]
fn retry_and_escalation_counts_are_copied() {
    let sources = sources_with_live(&[]);

    let retried = job(&sources, "job-live-2");
    assert_eq!((retried.retry_count, retried.escalation_count), (1, 0));
    let escalated = job(&sources, "job-live-3");
    assert_eq!((escalated.retry_count, escalated.escalation_count), (0, 1));
    let plain = job(&sources, "job-arch-1");
    assert_eq!((plain.retry_count, plain.escalation_count), (0, 0));
}

#[test]
fn titles_timestamps_and_the_pr_url_are_copied() {
    let sources = sources_with_live(&[]);

    let running = job(&sources, "job-live-1");
    assert_eq!(running.title, "Add the widget cache");
    assert!(running.created_at.is_some());
    assert!(running.started_at.is_some());
    assert!(running.finished_at.is_none());
    assert_eq!(running.pr_url, None);

    let merged = job(&sources, "job-arch-1");
    assert!(merged.finished_at.is_some());
    assert_eq!(
        merged.pr_url.as_deref(),
        Some("https://github.com/o/r/pull/101")
    );
}

#[test]
fn a_job_carries_the_fingerprint_of_its_plan_copy() {
    let sources = sources_with_live(&[]);

    let with_node = job(&sources, "job-live-1").plan.expect("a plan print");
    assert_eq!(with_node.node_ids, vec!["demo.task-a"]);
    assert!(with_node.first_heading.is_some());
    assert_eq!(
        job(&sources, "job-arch-1")
            .plan
            .expect("a plan print")
            .node_ids,
        vec!["demo.task-a"]
    );

    let no_node = job(&sources, "job-live-2").plan.expect("a plan print");
    assert!(no_node.node_ids.is_empty());

    // Same bytes as the print `doc_print` gives for that file.
    let copy = fixture_root().join("events/job-live-1-plan.md");
    assert_eq!(Some(with_node), sources.doc_print(&copy));
}

#[test]
fn a_job_without_a_plan_copy_has_no_plan_print() {
    let sources = sources_with_live(&[]);

    assert_eq!(job(&sources, "job-live-3").plan, None);
    assert_eq!(job(&sources, "job-arch-4").plan, None);
}

#[test]
fn the_plan_source_is_the_records_string_when_the_ledger_is_silent() {
    let sources = sources_with_live(&[]);

    assert_eq!(
        job(&sources, "job-arch-2").plan_source,
        Some(PathBuf::from("/Users/someone/plans/config-loader.md"))
    );
    assert_eq!(job(&sources, "job-live-1").plan_source, None);
    assert_eq!(job(&sources, "job-arch-4").plan_source, None);
}

#[test]
fn the_ledger_plan_source_beats_the_records_and_fills_in_where_the_record_has_none() {
    let plans = TempDir::new().unwrap();
    let ledger_dir = TempDir::new().unwrap();
    let ledger = PlanSourceLedger::open(ledger_dir.path());
    let a = plans.path().join("a.md");
    let b = plans.path().join("b.md");
    std::fs::write(&a, "# a\n").unwrap();
    std::fs::write(&b, "# b\n").unwrap();
    ledger.record("job-arch-2", &a).unwrap(); // the record has its own
    ledger.record("job-live-1", &b).unwrap(); // the record has none
    let prs_dir = TempDir::new().unwrap();

    let fingerprints = FingerprintCache::default();
    let prs = PrStateCache::open(prs_dir.path());
    let sources = NostromoSources::build(&snapshot(), &[], Some(&ledger), &fingerprints, &prs);

    assert_eq!(
        job(&sources, "job-arch-2").plan_source,
        ledger.get("job-arch-2")
    );
    assert_eq!(
        job(&sources, "job-live-1").plan_source,
        ledger.get("job-live-1")
    );
    assert!(job(&sources, "job-arch-2").plan_source.is_some());
    assert_ne!(
        job(&sources, "job-arch-2").plan_source,
        Some(PathBuf::from("/Users/someone/plans/config-loader.md"))
    );
    // A job the ledger does not know falls back as before.
    assert_eq!(job(&sources, "job-live-2").plan_source, None);
    assert_eq!(job(&sources, "job-arch-4").plan_source, None);
}

// ═════════════════════════════════════════════════════════════════════════════
// NS1-4  doc_print, canonical_pr, pr
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn doc_print_fingerprints_a_file_and_is_none_for_a_missing_one() {
    let dir = TempDir::new().unwrap();
    let p = dir.path().join("plan.md");
    std::fs::write(&p, "# The plan\n\nNode: demo.x\n").unwrap();
    let sources = sources_with_live(&[]);

    let print = sources.doc_print(&p).expect("a readable file");
    assert_eq!(print.first_heading.as_deref(), Some("The plan"));
    assert_eq!(print.node_ids, vec!["demo.x"]);
    let expected = FingerprintCache::default().of(&p).unwrap();
    assert_eq!(print.sha256, expected.sha256);

    assert_eq!(sources.doc_print(&dir.path().join("missing.md")), None);
}

#[test]
fn canonical_pr_gives_one_url_for_every_spelling_and_none_for_garbage() {
    let sources = sources_with_live(&[]);
    let want = Some("https://github.com/o/r/pull/5".to_owned());

    assert_eq!(sources.canonical_pr("o/r#5"), want);
    assert_eq!(sources.canonical_pr("https://github.com/o/r/pull/5"), want);
    assert_eq!(
        sources.canonical_pr("https://github.com/o/r/pull/5/files#diff-1"),
        want
    );
    assert_eq!(sources.canonical_pr("not a pr"), None);
    assert_eq!(sources.canonical_pr(""), None);
}

fn seeded_pr_cache(dir: &Path, states: &[PrState]) -> PrStateCache {
    let map: std::collections::HashMap<String, &PrState> =
        states.iter().map(|s| (s.url.clone(), s)).collect();
    std::fs::write(
        dir.join("pr-states.json"),
        serde_json::to_vec(&map).unwrap(),
    )
    .unwrap();
    PrStateCache::open(dir)
}

fn cached(n: u64, status: CachedPrStatus) -> PrState {
    let t = |s: &str| s.parse().unwrap();
    PrState {
        url: format!("https://github.com/o/r/pull/{n}"),
        number: n,
        repo: "o/r".to_owned(),
        title: format!("title {n}"),
        status,
        merged_at: (status == CachedPrStatus::Merged).then(|| t("2026-12-01T00:00:00Z")),
        updated_at: Some(t("2026-12-02T00:00:00Z")),
        fetched_at: t("2026-12-03T00:00:00Z"),
        landed: None,
    }
}

#[test]
fn pr_maps_a_cached_state_and_is_none_for_a_pr_not_in_the_cache() {
    let dir = TempDir::new().unwrap();
    let states = [
        cached(1, CachedPrStatus::Open),
        cached(2, CachedPrStatus::Closed),
        cached(3, CachedPrStatus::Merged),
        cached(4, CachedPrStatus::Unknown),
    ];
    let cache = seeded_pr_cache(dir.path(), &states);
    let fingerprints = FingerprintCache::default();
    let sources = NostromoSources::build(&snapshot(), &[], None, &fingerprints, &cache);

    for (n, want) in [
        (1, PrStatus::Open),
        (2, PrStatus::Closed),
        (3, PrStatus::Merged),
        (4, PrStatus::Unknown),
    ] {
        let url = format!("https://github.com/o/r/pull/{n}");
        let facts = sources.pr(&url).unwrap_or_else(|| panic!("PR {n}"));
        let state = &states[n as usize - 1];
        assert_eq!(facts.url, url);
        assert_eq!(facts.status, want, "PR {n}");
        assert_eq!(facts.title.as_deref(), Some(state.title.as_str()));
        assert_eq!(facts.merged_at, state.merged_at);
        assert_eq!(facts.updated_at, state.updated_at);
    }

    assert_eq!(sources.pr("https://github.com/o/r/pull/999"), None);
}

#[test]
fn pr_says_whether_merged_work_reached_the_default_branch_and_not_checked_yet_when_unasked() {
    let merged = |n: u64, landed: Option<CachedLanded>| PrState {
        landed,
        ..cached(n, CachedPrStatus::Merged)
    };
    let states = [
        merged(1, Some(CachedLanded::Yes)),
        merged(
            2,
            Some(CachedLanded::No {
                branch: Some("stack/part-1".to_owned()),
            }),
        ),
        merged(
            3,
            Some(CachedLanded::Unknown {
                why: "GitHub did not answer".to_owned(),
            }),
        ),
        // Written by a daemon that did not ask.
        merged(4, None),
    ];
    let dir = TempDir::new().unwrap();
    let cache = seeded_pr_cache(dir.path(), &states);
    let fingerprints = FingerprintCache::default();
    let sources = NostromoSources::build(&snapshot(), &[], None, &fingerprints, &cache);
    let landed = |n: u64| {
        sources
            .pr(&format!("https://github.com/o/r/pull/{n}"))
            .expect("cached")
            .landed
    };

    assert_eq!(landed(1), Landed::Yes);
    assert_eq!(
        landed(2),
        Landed::No {
            branch: Some("stack/part-1".to_owned())
        }
    );
    assert_eq!(
        landed(3),
        Landed::Unknown {
            why: "GitHub did not answer".to_owned()
        }
    );
    assert_eq!(
        landed(4),
        Landed::Unknown {
            why: "not checked yet".to_owned()
        }
    );
}

#[test]
fn pr_is_none_for_everything_when_the_cache_is_empty() {
    let sources = sources_with_live(&[]);

    assert_eq!(sources.pr("https://github.com/o/r/pull/101"), None);
}

// ═════════════════════════════════════════════════════════════════════════════
// what a pull request holds, and whether a plan asked for the list
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn with_nothing_cached_a_prs_names_are_not_checked_and_its_list_not_fetched() {
    let dir = TempDir::new().unwrap();
    let contents = PrContents::open(dir.path());
    let history = snapshot();
    let fingerprints = FingerprintCache::default();
    let prs = PrStateCache::open(dir.path());
    let url = "https://github.com/o/r/pull/101";

    let without = NostromoSources::build(&history, &[], None, &fingerprints, &prs);
    let with =
        NostromoSources::build(&history, &[], None, &fingerprints, &prs).with_contents(&contents);

    for sources in [&without, &with] {
        assert!(matches!(
            sources.pr_names(url),
            PrNamesFact::NotChecked { .. }
        ));
        assert!(matches!(
            sources.loose_ends(url),
            LooseEndsFact::NotFetched { .. }
        ));
    }
}

#[test]
fn a_plan_print_says_whether_the_plan_asked_for_what_was_left() {
    let dir = TempDir::new().unwrap();
    let asked = dir.path().join("asked.md");
    std::fs::write(&asked, format!("# The plan\n\n{ASKED_MARKER}\n")).unwrap();
    // The marker is a whole line; quoting it in a sentence asks for nothing.
    let not_asked = dir.path().join("not-asked.md");
    std::fs::write(
        &not_asked,
        format!("# The plan\n\nThe line `{ASKED_MARKER}` is not used here.\n"),
    )
    .unwrap();
    let sources = sources_with_live(&[]);

    assert!(sources.doc_print(&asked).unwrap().asks_for_loose_ends);
    assert!(!sources.doc_print(&not_asked).unwrap().asks_for_loose_ends);
}
