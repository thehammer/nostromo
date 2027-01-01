//! The auto-start book, its validation and the start policy
//! (`docs/session-autostart.md`): what is kept, what is refused, and the one
//! decision the policy gives for one attempt.
//!
//! Pure: tempdirs for the book's folders and file, an injected agent check,
//! fixed timestamps. Nothing here reads the clock, `~/.nostromo` or the
//! machine's memory.

use super::*;

use chrono::TimeZone as _;

// ── rig ──────────────────────────────────────────────────────────────────────

fn at(minutes: i64) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, 20, 12, 0, 0).unwrap() + Duration::minutes(minutes)
}

/// The agents "installed on this machine": `cody` and `claudia`.
fn validator() -> Validator {
    Validator {
        agent_exists: Arc::new(|name| matches!(name, "cody" | "claudia" | "plug:cody")),
    }
}

fn meta(tag: &str, agent: &str, cwd: Option<&Path>) -> FocusMeta {
    FocusMeta {
        tag: tag.into(),
        display_name: format!("Name of {tag}"),
        agent_name: agent.into(),
        project_name: None,
        org: None,
        is_built_in: false,
        session_summary: None,
        label: None,
        project_path: None,
        select_for_client: None,
        initial_model: None,
        initial_effort: None,
        no_codebase: None,
        cwd: cwd.map(|p| p.to_string_lossy().into_owned()),
        keep_running: None,
        started_from: None,
    }
}

fn entry(tag: &str, cwd: &Path) -> BookEntry {
    BookEntry {
        tag: tag.into(),
        agent_name: "cody".into(),
        view_name: format!("View of {tag}"),
        cwd: cwd.to_string_lossy().into_owned(),
        no_codebase: false,
        keep_running: true,
        extra: Map::new(),
    }
}

fn book_of(tags: &[&str], cwd: &Path) -> Book {
    Book {
        registry: tags.iter().map(|t| entry(t, cwd)).collect(),
        ..Book::default()
    }
}

/// A world where nothing stands in the way of a start.
fn world() -> World {
    World {
        now: at(0),
        alive_autostarted: 0,
        max: 30,
        registry_known: false,
        in_registry: false,
        live: false,
        user_stopped: false,
        memory: MemorySignal::Normal,
    }
}

fn state_of<'a>(book: &'a Book, tag: &str) -> &'a TagState {
    book.state.get(tag).expect("the tag has recorded state")
}

// ── the policy: one rule at a time ───────────────────────────────────────────

#[test]
fn a_focus_that_is_not_in_the_book_is_not_eligible() {
    let dir = tempfile::tempdir().unwrap();
    let book = book_of(&["a"], dir.path());
    assert_eq!(decide(&book, "other", &world()), Decision::NotEligible);
}

#[test]
fn an_eligible_focus_with_nothing_in_the_way_starts() {
    let dir = tempfile::tempdir().unwrap();
    let book = book_of(&["a"], dir.path());
    assert_eq!(decide(&book, "a", &world()), Decision::Start);
}

#[test]
fn once_the_app_has_pushed_a_registry_a_focus_missing_from_it_is_not_eligible() {
    let dir = tempfile::tempdir().unwrap();
    let book = book_of(&["a"], dir.path());
    let w = World {
        registry_known: true,
        in_registry: false,
        ..world()
    };
    assert_eq!(decide(&book, "a", &w), Decision::NotEligible);
}

#[test]
fn a_focus_present_in_the_pushed_registry_is_eligible() {
    let dir = tempfile::tempdir().unwrap();
    let book = book_of(&["a"], dir.path());
    let w = World {
        registry_known: true,
        in_registry: true,
        ..world()
    };
    assert_eq!(decide(&book, "a", &w), Decision::Start);
}

#[test]
fn an_opted_out_focus_is_never_started() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = book_of(&["a"], dir.path());
    book.registry[0].keep_running = false;
    assert_eq!(decide(&book, "a", &world()), Decision::OptedOut);
}

#[test]
fn a_focus_that_already_has_a_live_session_is_already_running() {
    let dir = tempfile::tempdir().unwrap();
    let book = book_of(&["a"], dir.path());
    let w = World {
        live: true,
        ..world()
    };
    assert_eq!(decide(&book, "a", &w), Decision::AlreadyRunning);
}

#[test]
fn a_focus_held_as_a_crash_loop_is_not_started() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = book_of(&["a"], dir.path());
    for _ in 0..CRASH_HOLD_AFTER {
        book.record_failure("a", Some(AutostartTrigger::Boot), at(0));
    }
    // Long after any floor.
    let w = World {
        now: at(24 * 60),
        ..world()
    };
    assert_eq!(decide(&book, "a", &w), Decision::CrashLoop);
}

#[test]
fn a_focus_the_operator_stopped_this_run_is_not_started() {
    let dir = tempfile::tempdir().unwrap();
    let book = book_of(&["a"], dir.path());
    let w = World {
        user_stopped: true,
        ..world()
    };
    assert_eq!(decide(&book, "a", &w), Decision::StoppedByUser);
}

#[test]
fn a_focus_whose_last_start_was_clean_is_started_at_once_on_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = book_of(&["a"], dir.path());
    book.record_started("a", AutostartTrigger::Boot, at(0));
    let w = World {
        now: at(1),
        ..world()
    };
    assert_eq!(
        decide(&book, "a", &w),
        Decision::Start,
        "no failure, no floor"
    );
}

#[test]
fn a_focus_is_not_started_again_within_five_minutes_of_a_failed_start() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = book_of(&["a"], dir.path());
    book.record_started("a", AutostartTrigger::Boot, at(0));
    book.record_failure("a", None, at(0) + Duration::seconds(10));
    let before = World {
        now: at(5) - Duration::seconds(1),
        ..world()
    };
    let after = World {
        now: at(5),
        ..world()
    };
    assert_eq!(decide(&book, "a", &before), Decision::Floor);
    assert_eq!(decide(&book, "a", &after), Decision::Start);
}

#[test]
fn the_floor_grows_with_each_failure_in_a_row_up_to_an_hour() {
    let waits: Vec<i64> = (0..=7).map(|n| floor_for(n).num_minutes()).collect();
    assert_eq!(waits, [5, 5, 10, 20, 40, 60, 60, 60]);
}

#[test]
fn the_floor_after_a_failure_run_is_measured_from_the_last_start() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = book_of(&["a"], dir.path());
    book.record_started("a", AutostartTrigger::Boot, at(0));
    book.record_failure("a", None, at(0) + Duration::seconds(10));
    book.record_started("a", AutostartTrigger::Notice, at(5));
    book.record_failure("a", None, at(5) + Duration::seconds(10));
    // Two failures in a row: ten minutes after the second start.
    let inside = World {
        now: at(15) - Duration::seconds(1),
        ..world()
    };
    let outside = World {
        now: at(15),
        ..world()
    };
    assert_eq!(decide(&book, "a", &inside), Decision::Floor);
    assert_eq!(decide(&book, "a", &outside), Decision::Start);
}

#[test]
fn an_attempt_that_ended_without_a_start_does_not_move_the_floor() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = book_of(&["a"], dir.path());
    book.record_started("a", AutostartTrigger::Boot, at(0));
    book.record_outcome(
        "a",
        AutostartTrigger::Notice,
        AutostartOutcome::Floor,
        at(4),
    );
    let w = World {
        now: at(5),
        ..world()
    };
    assert_eq!(decide(&book, "a", &w), Decision::Start);
}

#[test]
fn no_more_than_max_auto_started_sessions_are_alive_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let book = book_of(&["a"], dir.path());
    let under = World {
        alive_autostarted: 29,
        max: 30,
        ..world()
    };
    let at_max = World {
        alive_autostarted: 30,
        max: 30,
        ..world()
    };
    assert_eq!(decide(&book, "a", &under), Decision::Start);
    assert_eq!(decide(&book, "a", &at_max), Decision::Limit);
}

#[test]
fn memory_pressure_defers_a_start_but_an_unreadable_signal_does_not() {
    let dir = tempfile::tempdir().unwrap();
    let book = book_of(&["a"], dir.path());
    let elevated = World {
        memory: MemorySignal::Elevated,
        ..world()
    };
    let unknown = World {
        memory: MemorySignal::Unknown,
        ..world()
    };
    assert_eq!(decide(&book, "a", &elevated), Decision::DeferredLowMemory);
    assert_eq!(decide(&book, "a", &unknown), Decision::Start);
}

// ── the policy: the first rule that applies wins ─────────────────────────────

#[test]
fn a_focus_outside_the_registry_is_not_eligible_whatever_else_is_true() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = book_of(&["a"], dir.path());
    book.registry[0].keep_running = false;
    let w = World {
        registry_known: true,
        in_registry: false,
        live: true,
        user_stopped: true,
        ..world()
    };
    assert_eq!(decide(&book, "a", &w), Decision::NotEligible);
}

#[test]
fn opted_out_wins_over_everything_below_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = book_of(&["a"], dir.path());
    book.registry[0].keep_running = false;
    let w = World {
        live: true,
        user_stopped: true,
        memory: MemorySignal::Elevated,
        alive_autostarted: 99,
        ..world()
    };
    assert_eq!(decide(&book, "a", &w), Decision::OptedOut);
}

#[test]
fn a_live_session_wins_over_a_hold_a_stop_the_floor_the_cap_and_memory() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = book_of(&["a"], dir.path());
    for _ in 0..CRASH_HOLD_AFTER {
        book.record_failure("a", None, at(0));
    }
    let w = World {
        live: true,
        user_stopped: true,
        alive_autostarted: 99,
        memory: MemorySignal::Elevated,
        ..world()
    };
    assert_eq!(decide(&book, "a", &w), Decision::AlreadyRunning);
}

#[test]
fn a_crash_loop_hold_wins_over_a_user_stop() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = book_of(&["a"], dir.path());
    for _ in 0..CRASH_HOLD_AFTER {
        book.record_failure("a", None, at(0));
    }
    let w = World {
        user_stopped: true,
        ..world()
    };
    assert_eq!(decide(&book, "a", &w), Decision::CrashLoop);
}

#[test]
fn a_user_stop_wins_over_the_floor_the_cap_and_memory() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = book_of(&["a"], dir.path());
    book.record_started("a", AutostartTrigger::Boot, at(0));
    let w = World {
        now: at(1),
        user_stopped: true,
        alive_autostarted: 99,
        memory: MemorySignal::Elevated,
        ..world()
    };
    assert_eq!(decide(&book, "a", &w), Decision::StoppedByUser);
}

#[test]
fn the_floor_wins_over_the_cap_and_memory_and_the_cap_wins_over_memory() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = book_of(&["a"], dir.path());
    book.record_started("a", AutostartTrigger::Boot, at(0));
    book.record_failure("a", None, at(0) + Duration::seconds(10));
    let floor = World {
        now: at(1),
        alive_autostarted: 99,
        memory: MemorySignal::Elevated,
        ..world()
    };
    assert_eq!(decide(&book, "a", &floor), Decision::Floor);
    let capped = World {
        now: at(10),
        alive_autostarted: 99,
        memory: MemorySignal::Elevated,
        ..world()
    };
    assert_eq!(decide(&book, "a", &capped), Decision::Limit);
}

#[test]
fn every_decision_is_recorded_under_the_outcome_with_its_name() {
    let pairs = [
        (Decision::Start, AutostartOutcome::Started),
        (Decision::NotEligible, AutostartOutcome::NotEligible),
        (Decision::OptedOut, AutostartOutcome::OptedOut),
        (Decision::AlreadyRunning, AutostartOutcome::AlreadyRunning),
        (Decision::CrashLoop, AutostartOutcome::CrashLoop),
        (Decision::StoppedByUser, AutostartOutcome::StoppedByUser),
        (Decision::Floor, AutostartOutcome::Floor),
        (Decision::Limit, AutostartOutcome::Limit),
        (
            Decision::DeferredLowMemory,
            AutostartOutcome::DeferredLowMemory,
        ),
    ];
    for (decision, outcome) in pairs {
        assert_eq!(decision.outcome(), outcome, "{decision:?}");
    }
}

// ── recording ────────────────────────────────────────────────────────────────

#[test]
fn three_failures_in_a_row_hold_the_focus_as_a_crash_loop() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = book_of(&["a"], dir.path());

    assert!(!book.record_failure("a", Some(AutostartTrigger::Boot), at(0)));
    assert_eq!(
        state_of(&book, "a").last_outcome,
        Some(AutostartOutcome::Failed)
    );
    assert_eq!(state_of(&book, "a").held, None);

    assert!(!book.record_failure("a", None, at(1)));
    assert_eq!(state_of(&book, "a").held, None);

    assert!(book.record_failure("a", None, at(2)));
    let s = state_of(&book, "a");
    assert_eq!(s.held, Some(AutostartHold::CrashLoop));
    assert_eq!(s.last_outcome, Some(AutostartOutcome::CrashLoop));
    assert_eq!(s.failures, 3);
    assert_eq!(s.last_attempt_at, Some(at(2)));
}

#[test]
fn a_session_that_lived_past_the_settle_time_ends_the_failure_run() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = book_of(&["a"], dir.path());
    book.record_failure("a", None, at(0));
    book.record_failure("a", None, at(1));
    book.record_settled("a");
    assert!(
        !book.record_failure("a", None, at(2)),
        "the run started over: this is the first failure again"
    );
    let s = state_of(&book, "a");
    assert_eq!(s.held, None);
    assert_eq!(s.failures, 3, "the lifetime count is kept");
    assert_eq!(s.consecutive_failures, 1);
}

#[test]
fn settling_a_focus_with_no_record_records_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = book_of(&["a"], dir.path());
    book.record_settled("a");
    assert!(book.state.is_empty());
}

#[test]
fn a_failure_keeps_the_trigger_of_the_attempt_when_it_is_not_told_one() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = book_of(&["a"], dir.path());
    book.record_started("a", AutostartTrigger::Notice, at(0));
    book.record_failure("a", None, at(1));
    assert_eq!(
        state_of(&book, "a").last_trigger,
        Some(AutostartTrigger::Notice)
    );
}

#[test]
fn a_start_records_when_it_happened_and_why() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = book_of(&["a"], dir.path());
    book.record_started("a", AutostartTrigger::Boot, at(3));
    let s = state_of(&book, "a");
    assert_eq!(s.last_started_at, Some(at(3)));
    assert_eq!(s.last_attempt_at, Some(at(3)));
    assert_eq!(s.last_trigger, Some(AutostartTrigger::Boot));
    assert_eq!(s.last_outcome, Some(AutostartOutcome::Started));
}

#[test]
fn the_operator_starting_the_focus_clears_the_hold_the_failures_and_the_floor() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = book_of(&["a"], dir.path());
    book.record_started("a", AutostartTrigger::Boot, at(0));
    for _ in 0..CRASH_HOLD_AFTER {
        book.record_failure("a", None, at(0));
    }
    assert_eq!(state_of(&book, "a").held, Some(AutostartHold::CrashLoop));

    book.record_manual_start("a");

    let s = state_of(&book, "a");
    assert_eq!(s.held, None);
    assert_eq!(s.failures, 0);
    assert_eq!(s.consecutive_failures, 0);
    assert_eq!(s.last_started_at, None);
    let w = World {
        now: at(1),
        ..world()
    };
    assert_eq!(
        decide(&book, "a", &w),
        Decision::Start,
        "no hold and no floor stand in the way any more"
    );
}

// ── what the app is shown ────────────────────────────────────────────────────

#[test]
fn the_state_frame_has_one_entry_per_focus_in_book_order() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = book_of(&["c", "a", "b"], dir.path());
    book.registry[1].keep_running = false;
    let states = book.entry_states();
    let tags: Vec<&str> = states.iter().map(|s| s.tag.as_str()).collect();
    assert_eq!(tags, ["c", "a", "b"]);
    let eligible: Vec<bool> = states.iter().map(|s| s.eligible).collect();
    assert_eq!(eligible, [true, false, true]);
}

#[test]
fn a_focus_never_attempted_shows_no_facts() {
    let dir = tempfile::tempdir().unwrap();
    let book = book_of(&["a"], dir.path());
    let s = &book.entry_states()[0];
    assert_eq!(s.last_attempt_at, None);
    assert_eq!(s.last_started_at, None);
    assert_eq!(s.last_trigger, None);
    assert_eq!(s.last_outcome, None);
    assert_eq!(s.held, None);
    assert_eq!(s.failures, 0);
    assert_eq!(s.next_attempt_after, None);
}

#[test]
fn a_started_focus_shows_when_the_floor_lets_it_be_tried_again() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = book_of(&["a"], dir.path());
    book.record_started("a", AutostartTrigger::Boot, at(0));
    let s = &book.entry_states()[0];
    assert_eq!(s.last_outcome, Some(AutostartOutcome::Started));
    assert_eq!(s.next_attempt_after, None, "a clean start sets no floor");
    book.record_failure("a", None, at(0) + Duration::seconds(10));
    assert_eq!(book.entry_states()[0].next_attempt_after, Some(at(5)));
    book.record_failure("a", None, at(1));
    let s = &book.entry_states()[0];
    assert_eq!(s.failures, 2);
    assert_eq!(
        s.next_attempt_after,
        Some(at(10)),
        "two in a row: ten minutes"
    );
}

#[test]
fn a_crash_loop_focus_shows_its_hold() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = book_of(&["a"], dir.path());
    for _ in 0..CRASH_HOLD_AFTER {
        book.record_failure("a", Some(AutostartTrigger::Notice), at(0));
    }
    let s = &book.entry_states()[0];
    assert_eq!(s.held, Some(AutostartHold::CrashLoop));
    assert_eq!(s.last_outcome, Some(AutostartOutcome::CrashLoop));
    assert_eq!(s.last_trigger, Some(AutostartTrigger::Notice));
    assert_eq!(s.failures, 3);
}

// ── the configuration ────────────────────────────────────────────────────────

#[test]
fn the_defaults_are_thirty_sessions_three_seconds_apart() {
    assert_eq!(
        AutostartConfig::default(),
        AutostartConfig {
            max: 30,
            stagger_secs: 3
        }
    );
    let (cfg, changed) = AutostartConfig::clamped(None, None);
    assert_eq!(cfg, AutostartConfig::default());
    assert!(!changed);
}

#[test]
fn configured_values_in_range_are_used_as_they_are() {
    let (cfg, changed) = AutostartConfig::clamped(Some(100), Some(1));
    assert_eq!(
        cfg,
        AutostartConfig {
            max: 100,
            stagger_secs: 1
        }
    );
    assert!(!changed);
}

#[test]
fn configured_values_out_of_range_are_clamped_and_reported() {
    let (cfg, changed) = AutostartConfig::clamped(Some(0), Some(500));
    assert_eq!(
        cfg,
        AutostartConfig {
            max: 1,
            stagger_secs: 30
        }
    );
    assert!(changed);

    let (cfg, changed) = AutostartConfig::clamped(Some(10_000), Some(-4));
    assert_eq!(
        cfg,
        AutostartConfig {
            max: 100,
            stagger_secs: 1
        }
    );
    assert!(changed);
}

// ── validation: what may be kept ─────────────────────────────────────────────

#[test]
fn a_pushed_project_focus_is_kept_as_pushed() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = Book::default();
    let added = book.upsert(&[meta("proj-1", "cody", Some(dir.path()))], &validator());
    assert_eq!(added, ["proj-1"]);
    let e = book.entry("proj-1").unwrap();
    assert_eq!(e.agent_name, "cody");
    assert_eq!(e.view_name, "Name of proj-1");
    assert_eq!(e.cwd, dir.path().to_string_lossy());
    assert!(e.keep_running);
    assert!(!e.no_codebase);
}

#[test]
fn a_no_codebase_focus_and_an_opted_out_one_keep_their_flags() {
    let dir = tempfile::tempdir().unwrap();
    let mut no_code = meta("nc", "claudia", Some(dir.path()));
    no_code.no_codebase = Some(true);
    let mut opted_out = meta("quiet", "cody", Some(dir.path()));
    opted_out.keep_running = Some(false);

    let mut book = Book::default();
    let added = book.upsert(&[no_code, opted_out], &validator());

    assert_eq!(added, ["nc"], "an opted-out focus is stored but not queued");
    assert!(book.entry("nc").unwrap().no_codebase);
    assert!(!book.entry("quiet").unwrap().keep_running);
    let eligible: Vec<&str> = book.eligible().map(|e| e.tag.as_str()).collect();
    assert_eq!(eligible, ["nc"]);
}

#[test]
fn a_focus_opted_back_in_is_reported_as_newly_eligible() {
    let dir = tempfile::tempdir().unwrap();
    let mut out = meta("quiet", "cody", Some(dir.path()));
    out.keep_running = Some(false);
    let mut book = Book::default();
    assert!(book.upsert(&[out], &validator()).is_empty());

    let back_in = meta("quiet", "cody", Some(dir.path()));
    assert_eq!(
        book.upsert(std::slice::from_ref(&back_in), &validator()),
        ["quiet"]
    );
    assert!(
        book.upsert(&[back_in], &validator()).is_empty(),
        "only the change is news"
    );
}

#[test]
fn a_plugin_qualified_agent_is_checked_as_pushed() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = Book::default();
    book.upsert(&[meta("p", "plug:cody", Some(dir.path()))], &validator());
    assert!(book.entry("p").is_some());
}

#[test]
fn entries_that_fail_validation_are_never_stored() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a-file");
    std::fs::write(&file, "x").unwrap();
    let missing = dir.path().join("gone");
    let dotdot = format!("{}/../{}", dir.path().display(), "elsewhere");
    let mut control_view = meta("ctl", "cody", Some(dir.path()));
    control_view.display_name = "bad\u{7}name".into();
    let mut long_view = meta("long", "cody", Some(dir.path()));
    long_view.display_name = "x".repeat(257);
    let mut dotted = meta("dotted", "cody", None);
    dotted.cwd = Some(dotdot);
    let mut empty_cwd = meta("empty-cwd", "cody", None);
    empty_cwd.cwd = Some(String::new());
    let mut relative = meta("relative", "cody", None);
    relative.cwd = Some("some/where".into());

    let pushed = [
        meta("unknown-agent", "no-such-agent", Some(dir.path())),
        relative,
        meta("missing-dir", "cody", Some(&missing)),
        meta("not-a-dir", "cody", Some(&file)),
        meta("no-cwd", "cody", None),
        dotted,
        empty_cwd,
        meta("has space", "cody", Some(dir.path())),
        meta("slash/tag", "cody", Some(dir.path())),
        meta("", "cody", Some(dir.path())),
        meta("fred", "cody", Some(dir.path())),
        meta("teri", "cody", Some(dir.path())),
        meta("mother", "cody", Some(dir.path())),
        meta("perri", "cody", Some(dir.path())),
        meta("huey", "cody", Some(dir.path())),
        meta("huey-run", "cody", Some(dir.path())),
        meta("teri-picks", "cody", Some(dir.path())),
        meta("custom-fred", "fred", Some(dir.path())),
        meta("custom-perri", "plug:perri", Some(dir.path())),
        control_view,
        long_view,
        meta("good", "cody", Some(dir.path())),
    ];

    let mut book = Book::default();
    let added = book.upsert(&pushed, &validator());

    let kept: Vec<&str> = book.registry.iter().map(|e| e.tag.as_str()).collect();
    assert_eq!(kept, ["good"], "only the valid focus is stored");
    assert_eq!(added, ["good"]);
}

#[test]
fn a_focus_pushed_again_is_updated_and_keeps_the_fields_it_did_not_know() {
    let dir = tempfile::tempdir().unwrap();
    let other = tempfile::tempdir().unwrap();
    let mut book = Book::default();
    book.upsert(&[meta("a", "cody", Some(dir.path()))], &validator());
    book.registry[0]
        .extra
        .insert("future_field".into(), Value::from(7));

    let mut again = meta("a", "claudia", Some(other.path()));
    again.keep_running = Some(false);
    let added = book.upsert(&[again], &validator());

    assert!(added.is_empty(), "it was in the book already");
    assert_eq!(book.registry.len(), 1);
    let e = book.entry("a").unwrap();
    assert_eq!(e.agent_name, "claudia");
    assert_eq!(e.cwd, other.path().to_string_lossy());
    assert!(!e.keep_running);
    assert_eq!(e.extra.get("future_field"), Some(&Value::from(7)));
}

#[test]
fn a_push_never_removes_a_focus_the_book_already_has() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = book_of(&["a", "b"], dir.path());
    book.upsert(&[meta("c", "cody", Some(dir.path()))], &validator());
    let tags: Vec<&str> = book.registry.iter().map(|e| e.tag.as_str()).collect();
    assert_eq!(tags, ["a", "b", "c"], "only a close removes (see `remove`)");
}

#[test]
fn a_push_that_is_invalid_for_a_known_focus_leaves_its_entry_alone() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = book_of(&["a"], dir.path());
    let before = book.clone();
    book.upsert(
        &[meta("a", "no-such-agent", Some(dir.path()))],
        &validator(),
    );
    book.upsert(&[meta("a", "cody", None)], &validator());
    assert_eq!(book, before);
}

#[test]
fn the_book_keeps_at_most_two_hundred_focuses() {
    let dir = tempfile::tempdir().unwrap();
    let pushed: Vec<FocusMeta> = (0..MAX_ENTRIES + 5)
        .map(|i| meta(&format!("f-{i}"), "cody", Some(dir.path())))
        .collect();
    let mut book = Book::default();
    let added = book.upsert(&pushed, &validator());
    assert_eq!(book.registry.len(), 200);
    assert_eq!(added.len(), 200);
    assert!(book.entry("f-199").is_some());
    assert!(book.entry("f-200").is_none());
}

#[test]
fn forgetting_a_closed_focus_removes_it_and_what_was_recorded_about_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = book_of(&["a", "b"], dir.path());
    book.record_started("a", AutostartTrigger::Boot, at(0));
    book.record_started("b", AutostartTrigger::Boot, at(0));

    assert!(book.remove(&["a".to_owned()]));

    assert!(book.entry("a").is_none());
    assert!(!book.state.contains_key("a"));
    assert!(book.entry("b").is_some());
    assert!(book.state.contains_key("b"));
}

#[test]
fn forgetting_a_focus_the_book_does_not_have_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let mut book = book_of(&["a"], dir.path());
    let before = book.clone();
    assert!(!book.remove(&["nope".to_owned()]));
    assert!(!book.remove(&[]));
    assert_eq!(book, before);
}

// ── the file: loading ────────────────────────────────────────────────────────

#[test]
fn a_missing_file_is_an_empty_book() {
    let dir = tempfile::tempdir().unwrap();
    let book = Book::load(&dir.path().join(BOOK_FILE), &validator());
    assert_eq!(book, Book::default());
}

#[test]
fn a_book_saved_and_loaded_comes_back_the_same() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(BOOK_FILE);
    let mut book = book_of(&["a", "b"], dir.path());
    book.registry[1].keep_running = false;
    book.registry[0].no_codebase = true;
    book.record_started("a", AutostartTrigger::Boot, at(0));
    for _ in 0..CRASH_HOLD_AFTER {
        book.record_failure("b", Some(AutostartTrigger::Notice), at(1));
    }

    book.save(&path).unwrap();
    let loaded = Book::load(&path, &validator());

    assert_eq!(loaded, book);
}

#[test]
fn a_hand_edited_entry_with_a_missing_folder_is_skipped_at_load() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(BOOK_FILE);
    let mut book = book_of(&["keep", "lost"], dir.path());
    book.registry[1].cwd = dir.path().join("no-such-folder").to_string_lossy().into();
    book.record_started("lost", AutostartTrigger::Boot, at(0));
    book.save(&path).unwrap();

    let loaded = Book::load(&path, &validator());

    let tags: Vec<&str> = loaded.registry.iter().map(|e| e.tag.as_str()).collect();
    assert_eq!(tags, ["keep"]);
    let shown: Vec<String> = loaded.entry_states().into_iter().map(|s| s.tag).collect();
    assert_eq!(
        shown,
        ["keep"],
        "the app is never shown a focus that is not kept"
    );
}

#[test]
fn a_hand_edited_entry_with_a_relative_folder_an_unknown_agent_or_a_built_in_tag_is_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(BOOK_FILE);
    let mut book = book_of(&["keep", "rel", "agent", "fred"], dir.path());
    book.registry[1].cwd = "relative/dir".into();
    book.registry[2].agent_name = "no-such-agent".into();
    book.save(&path).unwrap();

    let loaded = Book::load(&path, &validator());

    let tags: Vec<&str> = loaded.registry.iter().map(|e| e.tag.as_str()).collect();
    assert_eq!(tags, ["keep"]);
}

#[test]
fn a_tag_listed_twice_in_the_file_is_kept_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(BOOK_FILE);
    let mut book = book_of(&["a", "a"], dir.path());
    book.registry[1].view_name = "second".into();
    book.save(&path).unwrap();

    let loaded = Book::load(&path, &validator());

    assert_eq!(loaded.registry.len(), 1);
    assert_eq!(loaded.registry[0].view_name, "View of a");
}

#[test]
fn a_file_with_more_than_two_hundred_entries_keeps_the_first_two_hundred() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(BOOK_FILE);
    let tags: Vec<String> = (0..MAX_ENTRIES + 5).map(|i| format!("f-{i}")).collect();
    let refs: Vec<&str> = tags.iter().map(String::as_str).collect();
    book_of(&refs, dir.path()).save(&path).unwrap();

    let loaded = Book::load(&path, &validator());

    assert_eq!(loaded.registry.len(), 200);
    assert_eq!(loaded.registry[199].tag, "f-199");
}

#[test]
fn a_file_that_is_not_a_book_is_set_aside_and_the_book_is_empty() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(BOOK_FILE);
    std::fs::write(&path, "{ this is not json").unwrap();

    let loaded = Book::load(&path, &validator());

    assert_eq!(loaded, Book::default());
    assert!(
        !path.exists(),
        "the unreadable file is moved out of the way"
    );
    let aside: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".bad"))
        .collect();
    assert_eq!(aside.len(), 1, "kept as a .bad file: {aside:?}");
}

#[test]
fn a_file_over_256_kilobytes_is_set_aside_and_the_book_is_empty() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(BOOK_FILE);
    let mut book = book_of(&["a"], dir.path());
    book.extra.insert(
        "padding".into(),
        Value::String("x".repeat(MAX_BOOK_BYTES as usize + 1)),
    );
    // Written directly: `save` is what an honest daemon uses, this is not it.
    std::fs::write(&path, serde_json::to_vec(&book).unwrap()).unwrap();
    assert!(std::fs::metadata(&path).unwrap().len() > 256 * 1024);

    let loaded = Book::load(&path, &validator());

    assert_eq!(loaded, Book::default());
    assert!(!path.exists());
    assert!(
        std::fs::read_dir(dir.path()).unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".bad")),
        "the oversize file is renamed .bad"
    );
}

// ── the file: saving ─────────────────────────────────────────────────────────

#[test]
fn keys_the_daemon_does_not_know_survive_a_save_and_load() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(BOOK_FILE);
    let text = serde_json::json!({
        "version": 1,
        "future_top": {"nested": [1, 2]},
        "registry": [{
            "tag": "a",
            "agent_name": "cody",
            "view_name": "A",
            "cwd": dir.path().to_string_lossy(),
            "future_entry": "kept",
        }],
        "state": {"a": {"failures": 1, "future_state": true}},
    });
    std::fs::write(&path, text.to_string()).unwrap();

    let book = Book::load(&path, &validator());
    book.save(&path).unwrap();
    let again: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();

    assert_eq!(again["future_top"], serde_json::json!({"nested": [1, 2]}));
    assert_eq!(again["registry"][0]["future_entry"], "kept");
    assert_eq!(again["state"]["a"]["future_state"], true);
    assert_eq!(again["registry"][0]["keep_running"], true, "the default");
}

#[cfg(unix)]
#[test]
fn the_book_file_is_readable_by_this_user_only() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(BOOK_FILE);
    book_of(&["a"], dir.path()).save(&path).unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    // And again over the existing file.
    book_of(&["a", "b"], dir.path()).save(&path).unwrap();
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn a_save_leaves_no_temporary_file_behind() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(BOOK_FILE);
    for _ in 0..3 {
        book_of(&["a"], dir.path()).save(&path).unwrap();
    }
    let others: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n != BOOK_FILE)
        .collect();
    assert!(others.is_empty(), "left behind: {others:?}");
}

#[test]
fn a_temporary_file_left_by_a_crashed_save_does_not_corrupt_the_book() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(BOOK_FILE);
    let good = book_of(&["a"], dir.path());
    good.save(&path).unwrap();
    // A save that died half way: a half-written sibling.
    let stale = dir.path().join(format!(".{BOOK_FILE}.1.1.tmp"));
    std::fs::write(&stale, "{\"version\": 1, \"registry\": [").unwrap();

    assert_eq!(Book::load(&path, &validator()), good, "load ignores it");

    let newer = book_of(&["a", "b"], dir.path());
    newer.save(&path).unwrap();
    assert_eq!(
        Book::load(&path, &validator()),
        newer,
        "save works around it"
    );
}

#[test]
fn saving_creates_the_folder_the_book_lives_in() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("new-dir").join(BOOK_FILE);
    book_of(&["a"], dir.path()).save(&path).unwrap();
    assert_eq!(Book::load(&path, &validator()).registry.len(), 1);
}
