use super::*;
use chrono::TimeZone;

fn t(s: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_800_000_000 + s, 0).unwrap()
}

fn setting(on: bool, remote: bool, unreasoned: bool) -> SharingSetting {
    SharingSetting {
        share_sessions_with_devices: on,
        also_share_remote_shell_sessions: remote,
        also_share_unreasoned_marks: unreasoned,
    }
}

fn base<'a>(reasons: &'a [MarkReason], s: &'a SharingSetting) -> AccessInput<'a> {
    AccessInput {
        registry_unreadable: false,
        choices_unreadable: false,
        builtin: false,
        kept: None,
        shared: None,
        raw_sensitive: true,
        held: false,
        reasons,
        setting: s,
    }
}

fn r(code: MarkCode) -> MarkReason {
    MarkReason::new(code, t(0))
}

fn codes(a: &DeviceAccess) -> Vec<BlockerCode> {
    a.blockers.iter().map(|b| b.code).collect()
}

/// (name, reasons, held, withheld with setting ON / sub-option OFF)
fn classes() -> Vec<(&'static str, Vec<MarkReason>, bool, bool)> {
    vec![
        (
            "M1-M4 remote_shell",
            vec![r(MarkCode::RemoteShell)],
            false,
            true,
        ),
        (
            "M5 propagated local",
            vec![r(MarkCode::Propagated)],
            false,
            false,
        ),
        (
            "M5 propagated remote",
            vec![r(MarkCode::Propagated).with_from_remote_shell(true)],
            false,
            true,
        ),
        ("M6 work_item", vec![r(MarkCode::WorkItem)], false, false),
        ("M7 seeded", vec![r(MarkCode::Seeded)], false, false),
        ("M8 restricted", vec![r(MarkCode::Restricted)], false, true),
        (
            "M9 built_in_agent",
            vec![r(MarkCode::BuiltInAgent)],
            false,
            true,
        ),
        (
            "M10 resumed local",
            vec![r(MarkCode::ResumedSensitive)],
            false,
            false,
        ),
        (
            "M10 resumed remote",
            vec![r(MarkCode::ResumedSensitive).with_from_remote_shell(true)],
            false,
            true,
        ),
        (
            "M11 record_recovery",
            vec![r(MarkCode::RecordRecovery)],
            false,
            true,
        ),
        ("held only", vec![], true, true),
        (
            "pre-reason",
            vec![r(MarkCode::NoReasonRecorded)],
            false,
            true,
        ),
        ("no reasons", vec![], false, true),
        ("unknown code", vec![r(MarkCode::Unknown)], false, true),
    ]
}

#[test]
fn setting_on_sub_option_off_matches_the_spec_rows() {
    let s = setting(true, false, false);
    for (name, reasons, held, withheld) in classes() {
        let mut i = base(&reasons, &s);
        i.held = held;
        assert_eq!(device_access(&i).withheld, withheld, "{name}");
    }
}

#[test]
fn setting_off_withholds_every_marked_class_but_shareably() {
    let s = setting(false, false, false);
    for (name, reasons, held, _) in classes() {
        let mut i = base(&reasons, &s);
        i.held = held;
        let a = device_access(&i);
        assert!(a.withheld, "{name}");
        let never = reasons.iter().any(|r| r.never_shared());
        assert_eq!(a.shareable(), !never, "{name}");
    }
}

#[test]
fn sub_option_on_opens_remote_classes_but_not_never_shared() {
    let s = setting(true, true, false);
    for (name, reasons, held, _) in classes() {
        let mut i = base(&reasons, &s);
        i.held = held;
        let never = reasons.iter().any(|r| r.never_shared());
        let unreasoned = !held
            && (reasons.is_empty() || reasons.iter().any(|r| r.code.is_evidence_free()));
        let unknown = reasons.iter().any(|r| r.code == MarkCode::Unknown);
        assert_eq!(
            device_access(&i).withheld,
            never || unreasoned || unknown,
            "{name}"
        );
    }
}

#[test]
fn unreasoned_marks_open_only_with_their_key() {
    let reasons = [r(MarkCode::NoReasonRecorded)];
    let s = setting(true, false, true);
    assert!(!device_access(&base(&reasons, &s)).withheld);
    assert!(!device_access(&base(&[], &s)).withheld);
    let remote = [r(MarkCode::RemoteShell)];
    assert!(device_access(&base(&remote, &s)).withheld);
}

#[test]
fn held_blocks_unless_sub_option_and_beats_a_share() {
    let s = setting(true, false, false);
    let mut i = base(&[], &s);
    i.held = true;
    i.shared = Some(t(1));
    let a = device_access(&i);
    assert_eq!(codes(&a), vec![BlockerCode::RemoteShellFollowing]);
    assert!(a.shareable());
    let s2 = setting(true, true, false);
    i.setting = &s2;
    assert!(!device_access(&i).withheld);
}

#[test]
fn share_opens_over_reasons_with_setting_off() {
    let s = setting(false, false, false);
    let reasons = [r(MarkCode::RemoteShell)];
    let mut i = base(&reasons, &s);
    i.shared = Some(t(1));
    let a = device_access(&i);
    assert!(!a.withheld);
    assert_eq!(a.shared, SharedKind::ByYou);
}

#[test]
fn kept_beats_share_and_setting_and_is_shareable() {
    let s = setting(true, true, true);
    let mut i = base(&[], &s);
    i.raw_sensitive = false;
    i.kept = Some(t(1));
    i.shared = Some(t(2));
    let a = device_access(&i);
    assert_eq!(codes(&a), vec![BlockerCode::KeptByYou]);
    assert!(a.shareable());
}

#[test]
fn built_in_unreadable_and_unreadable_choices_beat_everything() {
    let s = setting(true, true, true);
    let mut i = base(&[], &s);
    i.builtin = true;
    i.shared = Some(t(1));
    i.kept = Some(t(1));
    let a = device_access(&i);
    assert!(a.withheld && !a.shareable());
    assert!(a.kept_wire().is_none());

    let mut i = base(&[], &s);
    i.choices_unreadable = true;
    i.raw_sensitive = false;
    let a = device_access(&i);
    assert_eq!(codes(&a), vec![BlockerCode::SharingChoicesUnreadable]);
    assert!(!a.shareable());

    i.registry_unreadable = true;
    assert_eq!(
        codes(&device_access(&i)),
        vec![BlockerCode::SensitiveListUnreadable]
    );
}

#[test]
fn not_sensitive_is_open_when_nothing_else_applies() {
    let s = setting(false, false, false);
    let mut i = base(&[], &s);
    i.raw_sensitive = false;
    let a = device_access(&i);
    assert!(!a.withheld);
    assert_eq!(a.shared, SharedKind::None);
}

#[test]
fn open_by_default_when_setting_on() {
    let s = setting(true, false, false);
    let reasons = [r(MarkCode::WorkItem)];
    assert_eq!(
        device_access(&base(&reasons, &s)).shared,
        SharedKind::ByDefault
    );
}

#[test]
fn kept_wire_prefers_non_shareable_and_maps_remote_class() {
    let a = DeviceAccess {
        withheld: true,
        shared: SharedKind::None,
        blockers: vec![
            Blocker::bare(BlockerCode::WorkItem),
            Blocker::bare(BlockerCode::SharingChoicesUnreadable),
        ],
    };
    let k = a.kept_wire().unwrap();
    assert_eq!(
        (k.reason.as_str(), k.shareable),
        ("sharing_choices_unreadable", false)
    );
    let s = setting(true, false, false);
    let reasons = [r(MarkCode::Propagated).with_from_remote_shell(true)];
    let k = device_access(&base(&reasons, &s)).kept_wire().unwrap();
    assert_eq!((k.reason.as_str(), k.shareable), ("remote_shell", true));
}

#[test]
fn protected_repo_blocker_gets_no_kept() {
    let mut a = DeviceAccess {
        withheld: true,
        shared: SharedKind::None,
        blockers: vec![Blocker::bare(BlockerCode::WorkItem)],
    };
    a.blockers
        .push(Blocker::protected_repo("admin-portal".into()));
    assert!(a.kept_wire().is_none());
    assert!(!a.shareable());
}

#[test]
fn reasons_throttle_and_cap() {
    let mut v = Vec::new();
    assert!(record_reason(
        &mut v,
        MarkReason::new(MarkCode::RemoteShell, t(0))
    ));
    assert!(!record_reason(
        &mut v,
        MarkReason::new(MarkCode::RemoteShell, t(30))
    ));
    assert!(record_reason(
        &mut v,
        MarkReason::new(MarkCode::RemoteShell, t(100))
    ));
    assert!(record_reason(
        &mut v,
        MarkReason::new(MarkCode::WorkItem, t(101))
    ));
    for n in 0..100 {
        record_reason(
            &mut v,
            MarkReason::new(MarkCode::RemoteShell, t(200 + n * 100)),
        );
    }
    assert!(v.len() <= MAX_REASONS_PER_TAG);
    assert_eq!(v.first().unwrap().at, t(0));
    assert_eq!(v.iter().filter(|r| r.code == MarkCode::WorkItem).count(), 1);
    assert_eq!(
        v.iter()
            .rev()
            .find(|r| r.code == MarkCode::RemoteShell)
            .unwrap()
            .at,
        t(200 + 99 * 100)
    );
}

#[test]
fn unknown_code_reads_back_as_unknown_and_counts_as_remote() {
    let r: MarkReason =
        serde_json::from_str(r#"{"code":"from_the_future","at":"2026-12-05T00:00:00Z"}"#).unwrap();
    assert_eq!(r.code, MarkCode::Unknown);
    assert!(r.is_remote_shell_class());
}

#[test]
fn audit_scan_maps_positive_evidence_only() {
    let audit = r#"{"ts":"2026-10-27T10:00:00Z","event":"opened","terminal_id":"T1","kind":"ecs","tag":"x"}
{"ts":"2026-10-27T10:00:01Z","event":"connected","terminal_id":"T1","kind":"ecs","target":{"environment":"production"}}
{"ts":"2026-10-27T10:00:02Z","event":"opened","terminal_id":"L1","kind":"local","tag":"x"}
not json
{"ts":"2026-10-28T10:00:00Z","event":"delivery","terminal_id":"T1","follower":"focus-aaaa","bytes":1}
{"ts":"2026-10-27T11:00:00Z","event":"screen_read","terminal_id":"T1","focus":"real-tag"}
{"ts":"2026-10-27T11:00:00Z","event":"delivery","terminal_id":"T1","follower":"focus-unmapped"}
{"ts":"2026-10-27T11:00:00Z","event":"delivery","terminal_id":"L1","follower":"focus-bbbb"}
{"ts":"2026-10-27T11:00:00Z","event":"staging_inserted","terminal_id":"T1"}
"#;
    let ev = scan_audit_evidence(audit.as_bytes(), |id| match id {
        "focus-aaaa" => Some("tag-a".into()),
        "real-tag" => Some("real-tag".into()),
        "focus-bbbb" => Some("tag-b".into()),
        _ => None,
    });
    assert_eq!(ev.len(), 2);
    assert_eq!(ev["tag-a"].0.as_deref(), Some("production"));
    assert!(!ev.contains_key("tag-b"));
    assert_eq!(ev["real-tag"].1.to_rfc3339(), "2026-10-27T11:00:00+00:00");
}

#[test]
fn any_unreasoned_mark_holds_beside_openable_ones() {
    let mixed = [r(MarkCode::NoReasonRecorded), r(MarkCode::WorkItem)];
    let s = setting(true, false, false);
    let a = device_access(&base(&mixed, &s));
    assert!(a.withheld);
    assert_eq!(codes(&a), vec![BlockerCode::NoReasonRecorded]);
    let recovered = [r(MarkCode::WorkItem), r(MarkCode::RecordRecovery)];
    let a = device_access(&base(&recovered, &s));
    assert_eq!(codes(&a), vec![BlockerCode::RecordRecovery]);
    // With the sub-option on, the mixed tag opens.
    let on = setting(true, false, true);
    assert!(!device_access(&base(&mixed, &on)).withheld);
    assert!(!device_access(&base(&recovered, &on)).withheld);
    // ... but not over a remote-shell mark.
    let with_remote = [r(MarkCode::NoReasonRecorded), r(MarkCode::RemoteShell)];
    assert!(device_access(&base(&with_remote, &on)).withheld);
}

#[test]
fn unknown_future_code_is_held_even_with_the_remote_shell_sub_option() {
    let reasons = [r(MarkCode::Unknown)];
    for unreasoned in [false, true] {
        let s = setting(true, true, unreasoned);
        assert!(device_access(&base(&reasons, &s)).withheld);
    }
    // A known remote-shell mark does open with the sub-option.
    let s = setting(true, true, false);
    assert!(!device_access(&base(&[r(MarkCode::RemoteShell)], &s)).withheld);
}
