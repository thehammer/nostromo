//! Behaviour of the sharing half of the sensitive-tag registry: the reasons a
//! session is held, the operator's Share and Keep and what survives a restart,
//! the way every one of them fails closed, the devices' view of the registry
//! and the one-time back-fill of reasons.
//!
//! The pure rule (`device_access`) is table-tested in `device_sharing_tests.rs`;
//! these tests go through the registry the daemon actually runs, and read the
//! files it leaves on disk.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use chrono::{DateTime, TimeZone, Utc};
use serde::Deserialize;
use serde_json::Value;

use super::{choices_path_beside, SensitiveTags};
use crate::ipc::device_sharing::{BlockerCode, MarkCode, MarkReason, SharedKind, SharingSetting};
use crate::ipc::peer::{RegistryWriter, SharingError};
use crate::terminal::audit::AuditLog;

// ── fixtures ─────────────────────────────────────────────────────────────────

fn t(secs: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_800_000_000 + secs, 0).unwrap()
}

fn off() -> SharingSetting {
    SharingSetting::default()
}

fn on() -> SharingSetting {
    SharingSetting {
        share_sessions_with_devices: true,
        ..SharingSetting::default()
    }
}

fn on_with_remote() -> SharingSetting {
    SharingSetting {
        share_sessions_with_devices: true,
        also_share_remote_shell_sessions: true,
        ..SharingSetting::default()
    }
}

fn work_item(secs: i64) -> MarkReason {
    MarkReason::new(MarkCode::WorkItem, t(secs))
}

fn remote_shell(secs: i64) -> MarkReason {
    MarkReason::remote_shell(Some("production".into()), t(secs))
}

/// A directory standing in for `~/.nostromo`: the registry, the choices file
/// beside it and the sharing audit.
struct Fx {
    dir: tempfile::TempDir,
}

impl Fx {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn registry(&self) -> PathBuf {
        self.dir.path().join("sensitive-tags.json")
    }

    fn choices(&self) -> PathBuf {
        choices_path_beside(&self.registry())
    }

    fn sentinel(&self) -> PathBuf {
        self.dir.path().join("session-sharing.dirty")
    }

    fn audit(&self) -> PathBuf {
        self.dir.path().join("audit").join("sharing.jsonl")
    }

    fn terminal_audit(&self) -> PathBuf {
        self.dir.path().join("audit").join("terminal.jsonl")
    }

    /// The registry as a restarted daemon would open it, sharing configured.
    fn open(&self, setting: SharingSetting) -> SensitiveTags {
        let tags = SensitiveTags::persisted(self.registry());
        self.configure(&tags, setting);
        tags
    }

    fn configure(&self, tags: &SensitiveTags, setting: SharingSetting) {
        let audit = AuditLog::open(&self.audit()).unwrap();
        tags.configure_sharing(setting, self.choices(), Arc::new(audit));
    }

    fn registry_json(&self) -> Value {
        read_json(&self.registry())
    }

    fn choices_json(&self) -> Value {
        read_json(&self.choices())
    }

    fn audit_events(&self) -> Vec<Value> {
        std::fs::read_to_string(self.audit())
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).expect("an audit line is JSON"))
            .collect()
    }

    fn audit_events_named(&self, name: &str) -> Vec<Value> {
        self.audit_events()
            .into_iter()
            .filter(|e| e["event"] == name)
            .collect()
    }

    fn write_terminal_audit(&self, lines: &[String]) {
        std::fs::create_dir_all(self.terminal_audit().parent().unwrap()).unwrap();
        std::fs::write(self.terminal_audit(), lines.join("\n") + "\n").unwrap();
    }
}

fn read_json(path: &std::path::Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).unwrap_or_else(|e| panic!("{path:?}: {e}")))
        .unwrap()
}

fn counting_writer(count: Arc<AtomicUsize>) -> RegistryWriter {
    Arc::new(move |path, bytes| {
        count.fetch_add(1, Ordering::SeqCst);
        std::fs::write(path, bytes)
    })
}

/// A disk that fails while `failing` is set.
fn flaky_writer(failing: Arc<AtomicBool>) -> RegistryWriter {
    Arc::new(move |path, bytes| {
        if failing.load(Ordering::SeqCst) {
            Err(std::io::Error::other("disk full"))
        } else {
            std::fs::write(path, bytes)
        }
    })
}

fn reason_codes(tags: &SensitiveTags, tag: &str) -> Vec<MarkCode> {
    tags.sharing_view(tag, "cody")
        .reasons
        .iter()
        .map(|r| r.code)
        .collect()
}

fn withheld(tags: &SensitiveTags, tag: &str) -> bool {
    tags.device_access(tag, "cody").withheld
}

// ── reasons ──────────────────────────────────────────────────────────────────

#[test]
fn a_reason_is_recorded_on_a_tag_that_is_already_registered() {
    let fx = Fx::new();
    let tags = fx.open(off());
    tags.mark_tag_for("cody-1", work_item(0));
    tags.mark_tag_for("cody-1", remote_shell(5));

    assert_eq!(
        reason_codes(&tags, "cody-1"),
        [MarkCode::WorkItem, MarkCode::RemoteShell]
    );
    let on_disk = &fx.registry_json()["reasons"]["cody-1"];
    assert_eq!(on_disk.as_array().unwrap().len(), 2, "{on_disk}");
    assert_eq!(on_disk[1]["code"], "remote_shell");
    assert_eq!(on_disk[1]["env"], "production");
}

#[test]
fn reasons_survive_a_restart() {
    let fx = Fx::new();
    {
        let tags = fx.open(off());
        tags.mark_tag_for("cody-1", work_item(0));
        tags.mark_tag_for("cody-1", remote_shell(5));
    }
    let tags = fx.open(off());
    assert_eq!(
        reason_codes(&tags, "cody-1"),
        [MarkCode::WorkItem, MarkCode::RemoteShell]
    );
}

#[test]
fn a_second_remote_shell_mark_within_a_minute_writes_nothing() {
    let fx = Fx::new();
    let writes = Arc::new(AtomicUsize::new(0));
    let tags = SensitiveTags::persisted_with_writer(fx.registry(), counting_writer(writes.clone()));
    fx.configure(&tags, off());

    tags.mark_tag_for("cody-1", remote_shell(0));
    let after_first = writes.load(Ordering::SeqCst);
    let bytes_first = std::fs::read(fx.registry()).unwrap();

    tags.mark_tag_for("cody-1", remote_shell(30));
    assert_eq!(
        writes.load(Ordering::SeqCst),
        after_first,
        "a repeat 30 s later must not rewrite the registry"
    );
    assert_eq!(std::fs::read(fx.registry()).unwrap(), bytes_first);

    // Past the minute the latest entry is refreshed, and that is written.
    tags.mark_tag_for("cody-1", remote_shell(120));
    assert_eq!(writes.load(Ordering::SeqCst), after_first + 1);
    let reasons = fx.registry_json()["reasons"]["cody-1"].clone();
    assert!(reasons.as_array().unwrap().iter().any(|r| {
        r["at"]
            .as_str()
            .and_then(|s| s.parse::<DateTime<Utc>>().ok())
            == Some(t(120))
    }));
}

#[test]
fn a_new_reason_code_is_written_at_once_even_within_a_minute() {
    let fx = Fx::new();
    let writes = Arc::new(AtomicUsize::new(0));
    let tags = SensitiveTags::persisted_with_writer(fx.registry(), counting_writer(writes.clone()));
    fx.configure(&tags, off());
    tags.mark_tag_for("cody-1", remote_shell(0));
    let before = writes.load(Ordering::SeqCst);

    tags.mark_tag_for("cody-1", work_item(1));
    assert_eq!(writes.load(Ordering::SeqCst), before + 1);
    assert_eq!(
        reason_codes(&tags, "cody-1"),
        [MarkCode::RemoteShell, MarkCode::WorkItem]
    );
}

#[test]
fn a_repeat_that_adds_remote_shell_text_to_a_propagated_mark_is_not_lost_to_the_throttle() {
    let fx = Fx::new();
    let tags = fx.open(on());
    tags.mark_tag_for("cody-1", MarkReason::new(MarkCode::Propagated, t(0)));
    assert!(
        !withheld(&tags, "cody-1"),
        "text from a local sensitive session opens with the setting on"
    );

    tags.mark_tag_for(
        "cody-1",
        MarkReason::new(MarkCode::Propagated, t(10)).with_from_remote_shell(true),
    );
    let view = tags.sharing_view("cody-1", "cody");
    assert!(view.reasons.iter().any(|r| r.from_remote_shell));
    assert!(
        view.access.withheld,
        "once the propagated text came from a remote shell the session is held: {:?}",
        view.access
    );
}

#[test]
fn at_most_sixteen_reasons_are_kept_per_tag_and_the_first_and_latest_of_each_code_survive() {
    let fx = Fx::new();
    let tags = fx.open(off());
    tags.mark_tag_for("cody-1", work_item(0));
    for n in 0..60 {
        tags.mark_tag_for("cody-1", remote_shell(100 + n * 100));
    }
    let view = tags.sharing_view("cody-1", "cody");
    assert!(view.reasons.len() <= 16, "{}", view.reasons.len());
    assert_eq!(view.reasons[0].code, MarkCode::WorkItem);
    assert_eq!(
        view.reasons
            .iter()
            .rev()
            .find(|r| r.code == MarkCode::RemoteShell)
            .unwrap()
            .at,
        t(100 + 59 * 100)
    );
}

#[test]
fn a_registry_written_before_reasons_existed_still_loads() {
    let fx = Fx::new();
    std::fs::write(
        fx.registry(),
        r#"{"tags":{"cody-old":"focus-0123456789abcdef"},"jobs":["job-1"]}"#,
    )
    .unwrap();
    let tags = fx.open(off());

    let (registry_unreadable, _, _) = tags.sharing_health();
    assert!(!registry_unreadable, "an old-shape registry is readable");
    assert!(tags.tag_is_sensitive("cody-old"));
    assert!(tags.job_is_sensitive("job-1"));
    assert!(tags.sharing_view("cody-old", "cody").reasons.is_empty());
}

/// What the previous daemon's registry looked like: only these two fields.
#[derive(Deserialize)]
struct OldRegistered {
    #[serde(default)]
    tags: BTreeMap<String, String>,
    #[serde(default)]
    jobs: BTreeSet<String>,
}

#[test]
fn a_registry_with_reasons_still_parses_as_the_old_shape() {
    let fx = Fx::new();
    let tags = fx.open(on());
    tags.mark_tag_for("cody-1", remote_shell(0));
    tags.mark_tag_for("cody-2", work_item(0));
    tags.mark_job("job-9");

    let old: OldRegistered = serde_json::from_slice(&std::fs::read(fx.registry()).unwrap())
        .expect("an older daemon can still read the registry");
    assert_eq!(
        old.tags.keys().cloned().collect::<Vec<_>>(),
        ["cody-1", "cody-2"]
    );
    assert!(old.tags.values().all(|id| id.starts_with("focus-")));
    assert!(old.jobs.contains("job-9"));
}

#[test]
fn shows_remote_shell_is_true_for_a_remote_reason_or_a_held_remote_shell_only() {
    let fx = Fx::new();
    let tags = fx.open(on());
    tags.mark_tag_for("local", work_item(0));
    tags.mark_tag_for("remote", remote_shell(0));
    assert!(!tags.shows_remote_shell("local"));
    assert!(tags.shows_remote_shell("remote"));

    assert!(!tags.shows_remote_shell("following"));
    let hold = tags.hold_sensitive("following");
    assert!(tags.shows_remote_shell("following"));
    drop(hold);
    assert!(!tags.shows_remote_shell("following"));
}

// ── derived marks carry the source's reasons ─────────────────────────────────

fn derive(tags: &SensitiveTags, source: &str, into: &str) {
    tags.mark_tag_with(into, tags.derived_reasons(source, MarkCode::Propagated));
}

#[test]
fn a_derived_mark_from_a_work_item_source_opens() {
    let fx = Fx::new();
    let tags = fx.open(on());
    tags.mark_tag_for("src", work_item(0));
    derive(&tags, "src", "dst");
    assert!(!withheld(&tags, "dst"));
    assert!(reason_codes(&tags, "dst").contains(&MarkCode::WorkItem));
}

#[test]
fn a_derived_mark_from_a_source_with_no_positive_reason_is_held() {
    let fx = Fx::new();
    let tags = fx.open(on());
    tags.mark_tag_for(
        "unreasoned",
        MarkReason::new(MarkCode::NoReasonRecorded, t(0)),
    );
    tags.mark_tag_for("recovered", MarkReason::new(MarkCode::RecordRecovery, t(0)));
    for src in ["unreasoned", "recovered", "unknown"] {
        let dst = format!("dst-{src}");
        derive(&tags, src, &dst);
        assert!(withheld(&tags, &dst), "{src}");
        assert!(reason_codes(&tags, &dst).contains(&MarkCode::NoReasonRecorded));
    }
}

#[test]
fn a_derived_mark_is_remote_shell_class_when_any_source_reason_is() {
    let fx = Fx::new();
    let tags = fx.open(on_with_remote());
    tags.mark_tag_for("src", work_item(0));
    tags.mark_tag_for("src", remote_shell(1));
    derive(&tags, "src", "dst");
    let view = tags.sharing_view("dst", "cody");
    assert!(view.reasons.iter().any(|r| r.is_remote_shell_class()));
    // A remote shell followed right now counts too.
    let _hold = tags.hold_sensitive("following");
    derive(&tags, "following", "dst2");
    assert!(tags
        .sharing_view("dst2", "cody")
        .reasons
        .iter()
        .any(|r| r.is_remote_shell_class()));
}

// ── the devices' view versus the raw registry ────────────────────────────────

#[test]
fn nothing_is_shared_by_default() {
    let fx = Fx::new();
    let tags = fx.open(SharingSetting::default());
    tags.mark_tag_for("cody-1", work_item(0));
    let devices = tags.for_devices();
    assert!(devices.tag_is_sensitive("cody-1"));
    assert!(devices.focus_is_sensitive("cody-1", "cody"));
    assert!(!tags.sharing_setting().share_sessions_with_devices);
}

#[test]
fn the_devices_view_says_open_while_the_raw_registry_still_says_sensitive() {
    let fx = Fx::new();
    let tags = fx.open(on());
    tags.mark_tag_for("cody-1", work_item(0));
    let devices = tags.for_devices();

    assert!(!devices.tag_is_sensitive("cody-1"));
    assert!(!devices.focus_is_sensitive("cody-1", "cody"));
    // Every other holder (MCP gating, the TCP and network filters) still sees
    // the work-derived session as sensitive.
    assert!(tags.tag_is_sensitive("cody-1"));
    assert!(tags.focus_is_sensitive("cody-1", "cody"));
}

#[test]
fn a_share_opens_the_session_to_devices_and_not_to_the_raw_registry() {
    let fx = Fx::new();
    let tags = fx.open(off());
    tags.mark_tag_for("cody-1", remote_shell(0));
    let devices = tags.for_devices();
    assert!(devices.tag_is_sensitive("cody-1"));

    tags.share_session("cody-1", "cody").unwrap();

    assert!(!devices.tag_is_sensitive("cody-1"), "the view is live");
    assert!(
        tags.tag_is_sensitive("cody-1"),
        "the raw registry is unchanged"
    );
    assert_eq!(
        tags.device_access("cody-1", "cody").shared,
        SharedKind::ByYou
    );
}

#[test]
fn the_built_in_focuses_are_withheld_from_devices_whatever_is_shared() {
    let fx = Fx::new();
    let tags = fx.open(on_with_remote());
    let devices = tags.for_devices();
    for (tag, agent) in [
        ("fred", "fred"),
        ("teri", "teri"),
        ("mother", "mother"),
        ("perri", "perri"),
        ("huey", "huey"),
        ("teri-picks", "claude"),
        ("some-tag", "teri:teri"),
    ] {
        assert!(
            devices.device_access(tag, agent).withheld,
            "{tag}/{agent} is a built-in"
        );
        // Perri's and Mother's dedicated tabs keep their data (the raw
        // registry decides); everything that holds Teri, Fred or Huey data,
        // and the picks session, stays withheld in the devices view too.
        let tab_data_flows = matches!(tag, "mother" | "perri");
        assert_eq!(
            devices.focus_is_sensitive(tag, agent),
            !tab_data_flows,
            "{tag}/{agent}"
        );
        assert_eq!(
            tags.share_session(tag, agent),
            Err(SharingError::NotOverridable),
            "{tag}/{agent} cannot be shared"
        );
    }
}

#[test]
fn a_session_following_a_remote_shell_is_withheld_while_it_follows_and_released_after() {
    let fx = Fx::new();
    let tags = fx.open(on());
    let devices = tags.for_devices();
    assert!(
        !devices.tag_is_sensitive("cody-1"),
        "an unmarked session is open"
    );

    let hold = tags.hold_sensitive("cody-1");
    assert!(devices.tag_is_sensitive("cody-1"));
    assert_eq!(
        tags.device_access("cody-1", "cody").blockers[0].code,
        BlockerCode::RemoteShellFollowing
    );
    drop(hold);
    assert!(!devices.tag_is_sensitive("cody-1"));
}

#[test]
fn a_session_following_a_remote_shell_is_open_with_the_sub_option_on() {
    let fx = Fx::new();
    let tags = fx.open(on_with_remote());
    let _hold = tags.hold_sensitive("cody-1");
    assert!(!tags.for_devices().tag_is_sensitive("cody-1"));
}

#[test]
fn a_hold_and_its_release_each_signal_a_change() {
    let fx = Fx::new();
    let tags = fx.open(on());
    let mut changes = tags.subscribe_changes();
    changes.borrow_and_update();

    let hold = tags.hold_sensitive("cody-1");
    assert!(changes.has_changed().unwrap(), "the hold was not signalled");
    changes.borrow_and_update();
    drop(hold);
    assert!(
        changes.has_changed().unwrap(),
        "the release was not signalled"
    );
}

#[test]
fn an_unreadable_registry_withholds_every_session_from_devices() {
    let fx = Fx::new();
    std::fs::write(fx.registry(), b"{ this is not json").unwrap();
    let tags = fx.open(on_with_remote());
    assert!(tags.sharing_health().0);
    assert!(tags.for_devices().tag_is_sensitive("never-registered"));
    assert_eq!(
        tags.share_session("never-registered", "cody"),
        Err(SharingError::NotOverridable)
    );
}

// ── share and keep ───────────────────────────────────────────────────────────

#[test]
fn a_share_overrides_the_setting_and_survives_a_restart() {
    let fx = Fx::new();
    {
        let tags = fx.open(off());
        tags.mark_tag_for("cody-1", work_item(0));
        assert!(withheld(&tags, "cody-1"));
        let overridden = tags.share_session("cody-1", "cody").unwrap();
        assert_eq!(overridden, [BlockerCode::WorkItem]);
        assert!(!withheld(&tags, "cody-1"));
    }
    // A new registry over the same files.
    let tags = fx.open(off());
    let view = tags.sharing_view("cody-1", "cody");
    assert!(
        !view.access.withheld,
        "the share did not survive: {:?}",
        view.access
    );
    assert_eq!(view.access.shared, SharedKind::ByYou);
    assert!(view.shared_at.is_some());
}

#[test]
fn sharing_a_session_that_is_already_open_changes_nothing() {
    let fx = Fx::new();
    let tags = fx.open(on());
    tags.mark_tag_for("cody-1", work_item(0));
    assert_eq!(tags.share_session("cody-1", "cody"), Ok(Vec::new()));
    assert!(fx.choices_json()["shared"].as_object().unwrap().is_empty());
}

#[test]
fn a_keep_withholds_an_open_session_and_survives_a_restart() {
    let fx = Fx::new();
    {
        let tags = fx.open(on());
        tags.mark_tag_for("cody-1", work_item(0));
        assert!(!withheld(&tags, "cody-1"));
        tags.keep_session("cody-1").unwrap();
        let access = tags.device_access("cody-1", "cody");
        assert!(access.withheld);
        assert_eq!(access.blockers[0].code, BlockerCode::KeptByYou);
    }
    let tags = fx.open(on());
    let view = tags.sharing_view("cody-1", "cody");
    assert!(view.access.withheld);
    assert!(view.kept_at.is_some());
}

#[test]
fn keeping_a_session_that_is_not_sensitive_withholds_it_too() {
    let fx = Fx::new();
    let tags = fx.open(on());
    assert!(!withheld(&tags, "plain-1"));
    tags.keep_session("plain-1").unwrap();
    assert!(tags.for_devices().tag_is_sensitive("plain-1"));
}

#[test]
fn a_share_replaces_a_keep_and_a_keep_replaces_a_share() {
    let fx = Fx::new();
    let tags = fx.open(on());
    tags.mark_tag_for("cody-1", work_item(0));
    tags.keep_session("cody-1").unwrap();
    assert!(withheld(&tags, "cody-1"));

    tags.share_session("cody-1", "cody").unwrap();
    assert!(!withheld(&tags, "cody-1"));
    let choices = fx.choices_json();
    assert!(choices["kept"].get("cody-1").is_none(), "{choices}");
    assert!(choices["shared"].get("cody-1").is_some(), "{choices}");

    tags.keep_session("cody-1").unwrap();
    assert!(withheld(&tags, "cody-1"));
    let choices = fx.choices_json();
    assert!(choices["shared"].get("cody-1").is_none(), "{choices}");
    assert!(choices["kept"].get("cody-1").is_some(), "{choices}");
}

#[test]
fn the_choices_file_is_private_to_the_owner() {
    use std::os::unix::fs::PermissionsExt;
    let fx = Fx::new();
    let tags = fx.open(on());
    tags.keep_session("cody-1").unwrap();
    let mode = std::fs::metadata(fx.choices())
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn a_share_whose_save_fails_is_not_applied() {
    let fx = Fx::new();
    let failing = Arc::new(AtomicBool::new(false));
    let tags = fx.open(off());
    tags.set_choices_writer(flaky_writer(failing.clone()));
    tags.mark_tag_for("cody-1", work_item(0));

    failing.store(true, Ordering::SeqCst);
    assert_eq!(
        tags.share_session("cody-1", "cody"),
        Err(SharingError::NotSaved)
    );
    assert!(
        withheld(&tags, "cody-1"),
        "a share nobody can remember is not made"
    );
    assert!(tags.sharing_health().2, "the failed write is reported");
    assert!(
        !fx.sentinel().exists(),
        "a loosening leaves no sentinel: nothing is lost by not applying it"
    );

    failing.store(false, Ordering::SeqCst);
    assert!(tags.share_session("cody-1", "cody").is_ok());
    assert!(!withheld(&tags, "cody-1"));
    assert!(!tags.sharing_health().2);
}

#[test]
fn a_share_whose_save_fails_leaves_an_existing_keep_in_force() {
    let fx = Fx::new();
    let failing = Arc::new(AtomicBool::new(false));
    let tags = fx.open(on());
    tags.set_choices_writer(flaky_writer(failing.clone()));
    tags.mark_tag_for("cody-1", work_item(0));
    tags.keep_session("cody-1").unwrap();

    failing.store(true, Ordering::SeqCst);
    assert_eq!(
        tags.share_session("cody-1", "cody"),
        Err(SharingError::NotSaved)
    );
    let access = tags.device_access("cody-1", "cody");
    assert!(access.withheld);
    assert_eq!(access.blockers[0].code, BlockerCode::KeptByYou);
}

#[test]
fn a_keep_whose_save_fails_is_applied_and_leaves_the_sentinel() {
    let fx = Fx::new();
    let failing = Arc::new(AtomicBool::new(false));
    let tags = fx.open(on());
    tags.set_choices_writer(flaky_writer(failing.clone()));
    tags.mark_tag_for("cody-1", work_item(0));
    assert!(!withheld(&tags, "cody-1"));

    failing.store(true, Ordering::SeqCst);
    assert_eq!(tags.keep_session("cody-1"), Err(SharingError::NotSaved));
    assert!(
        withheld(&tags, "cody-1"),
        "a keep is applied even when it cannot be saved"
    );
    assert!(
        fx.sentinel().exists(),
        "the lost keep leaves session-sharing.dirty"
    );
    assert!(tags.sharing_health().2);
}

#[test]
fn after_a_lost_keep_the_next_start_withholds_every_session() {
    let fx = Fx::new();
    {
        let failing = Arc::new(AtomicBool::new(true));
        let tags = fx.open(on());
        tags.set_choices_writer(flaky_writer(failing));
        assert_eq!(tags.keep_session("cody-1"), Err(SharingError::NotSaved));
    }
    let tags = fx.open(on_with_remote());
    assert!(
        tags.sharing_health().1,
        "the sentinel makes the choices unreadable"
    );
    // Every session, including one nothing ever marked.
    for tag in ["cody-1", "cody-2", "never-heard-of"] {
        let access = tags.device_access(tag, "cody");
        assert!(access.withheld, "{tag}");
        assert_eq!(
            access.blockers[0].code,
            BlockerCode::SharingChoicesUnreadable
        );
    }
    assert_eq!(
        tags.share_session("cody-2", "cody"),
        Err(SharingError::NotOverridable)
    );
}

#[test]
fn a_later_successful_save_clears_the_sentinel_and_the_failure() {
    let fx = Fx::new();
    let failing = Arc::new(AtomicBool::new(true));
    let tags = fx.open(on());
    tags.set_choices_writer(flaky_writer(failing.clone()));
    let _ = tags.keep_session("cody-1");
    assert!(fx.sentinel().exists());

    failing.store(false, Ordering::SeqCst);
    tags.apply_setting(true, false);
    assert!(!fx.sentinel().exists());
    assert!(!tags.sharing_health().2);
    assert!(
        fx.choices_json()["kept"].get("cody-1").is_some(),
        "the keep reached the disk"
    );
}

#[test]
fn a_present_sentinel_at_start_withholds_every_session() {
    let fx = Fx::new();
    std::fs::write(fx.sentinel(), b"left by a previous run").unwrap();
    let tags = fx.open(on());
    assert!(tags.sharing_health().1);
    assert!(tags.for_devices().tag_is_sensitive("plain-1"));
    assert_eq!(fx.audit_events_named("sharing_choices_unreadable").len(), 1);
}

#[test]
fn a_corrupt_choices_file_withholds_every_session_and_is_never_overwritten() {
    let fx = Fx::new();
    std::fs::write(fx.choices(), b"{ definitely not json").unwrap();
    let tags = fx.open(on_with_remote());

    assert!(tags.sharing_health().1);
    assert!(tags.for_devices().tag_is_sensitive("plain-1"));
    assert_eq!(fx.audit_events_named("sharing_choices_unreadable").len(), 1);

    // Nothing the operator does replaces the file with one that forgot it.
    let _ = tags.keep_session("plain-1");
    tags.apply_setting(true, true);
    assert_eq!(
        std::fs::read(fx.choices()).unwrap(),
        b"{ definitely not json"
    );
}

// ── a mark revokes an operator share ─────────────────────────────────────────

#[test]
fn a_remote_shell_mark_revokes_an_operator_share_in_the_same_step() {
    let fx = Fx::new();
    let tags = fx.open(on());
    tags.mark_tag_for("cody-1", remote_shell(0));
    tags.share_session("cody-1", "cody").unwrap();
    assert!(!withheld(&tags, "cody-1"));
    let mut changes = tags.subscribe_changes();
    changes.borrow_and_update();

    tags.mark_tag_for("cody-1", remote_shell(200));

    assert!(withheld(&tags, "cody-1"), "the share is gone");
    assert!(fx.choices_json()["shared"].get("cody-1").is_none());
    assert!(
        changes.has_changed().unwrap(),
        "the revoke was not signalled"
    );
}

#[test]
fn a_remote_shell_mark_repeated_within_a_minute_still_revokes_a_share() {
    let fx = Fx::new();
    let tags = fx.open(on());
    tags.mark_tag_for("cody-1", remote_shell(0));
    tags.share_session("cody-1", "cody").unwrap();
    // Throttled as a record, not as a revocation.
    tags.mark_tag_for("cody-1", remote_shell(10));
    assert!(withheld(&tags, "cody-1"));
}

#[test]
fn the_revoke_is_audited_as_auto_rekept_under_the_opaque_id() {
    let fx = Fx::new();
    let tags = fx.open(on());
    tags.mark_tag_for("project-secret-tag", remote_shell(0));
    tags.share_session("project-secret-tag", "cody").unwrap();
    tags.mark_tag_for("project-secret-tag", remote_shell(200));

    let events = fx.audit_events_named("auto_rekept");
    assert_eq!(events.len(), 1, "{:?}", fx.audit_events());
    let opaque = fx.registry_json()["tags"]["project-secret-tag"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(events[0]["tag"], opaque);
    assert_eq!(events[0]["new"], serde_json::json!(["remote_shell"]));
    let raw_audit = std::fs::read_to_string(fx.audit()).unwrap();
    assert!(
        !raw_audit.contains("project-secret-tag"),
        "the sharing audit names a sensitive session by its opaque id only"
    );
}

#[test]
fn a_local_class_mark_does_not_revoke_a_share_while_the_setting_is_on() {
    let fx = Fx::new();
    let tags = fx.open(on());
    tags.mark_tag_for("cody-1", remote_shell(0));
    tags.share_session("cody-1", "cody").unwrap();

    tags.mark_tag_for("cody-1", work_item(10));
    assert!(!withheld(&tags, "cody-1"));
    assert!(fx.audit_events_named("auto_rekept").is_empty());
}

#[test]
fn a_remote_shell_mark_does_not_revoke_a_share_when_remote_shell_sessions_are_shared() {
    let fx = Fx::new();
    let tags = fx.open(on_with_remote());
    tags.mark_tag_for("cody-1", remote_shell(0));
    tags.share_session("cody-1", "cody").unwrap_or_default();
    tags.mark_tag_for("cody-1", remote_shell(200));
    assert!(!withheld(&tags, "cody-1"));
    assert!(fx.audit_events_named("auto_rekept").is_empty());
}

#[test]
fn any_mark_revokes_a_share_while_the_setting_is_off() {
    let fx = Fx::new();
    let tags = fx.open(off());
    tags.mark_tag_for("cody-1", work_item(0));
    tags.share_session("cody-1", "cody").unwrap();
    assert!(!withheld(&tags, "cody-1"));

    tags.mark_tag_for("cody-1", work_item(10));
    assert!(withheld(&tags, "cody-1"));
    assert_eq!(fx.audit_events_named("auto_rekept").len(), 1);
}

#[test]
fn a_revoked_share_stays_revoked_after_a_restart() {
    let fx = Fx::new();
    {
        let tags = fx.open(on());
        tags.mark_tag_for("cody-1", remote_shell(0));
        tags.share_session("cody-1", "cody").unwrap();
        tags.mark_tag_for("cody-1", remote_shell(200));
    }
    let tags = fx.open(on());
    assert!(withheld(&tags, "cody-1"));
}

// ── back-fill ────────────────────────────────────────────────────────────────

const OPAQUE_A: &str = "focus-aaaaaaaaaaaaaaaa";
const OPAQUE_D: &str = "focus-dddddddddddddddd";
const OPAQUE_F: &str = "focus-ffffffffffffffff";

/// A registry as the previous daemon wrote it (no `reasons`), except `cody-f`,
/// which already carries one.
fn write_old_registry(fx: &Fx) {
    std::fs::write(
        fx.registry(),
        format!(
            r#"{{"tags":{{
                "cody-a":"{OPAQUE_A}","cody-b":"focus-bbbbbbbbbbbbbbbb",
                "cody-c":"focus-cccccccccccccccc","cody-d":"{OPAQUE_D}",
                "cody-e":"focus-eeeeeeeeeeeeeeee","cody-f":"{OPAQUE_F}",
                "mother":"focus-1111111111111111","teri-picks":"focus-2222222222222222"}},
              "jobs":[],
              "reasons":{{"cody-f":[{{"code":"seeded","at":"2026-10-01T00:00:00Z"}}]}}}}"#
        ),
    )
    .unwrap();
}

fn evidence_audit() -> Vec<String> {
    [
        // A remote terminal, its environment, and a local one.
        r#"{"ts":"2026-10-27T09:00:00Z","event":"opened","terminal_id":"T-ecs","kind":"ecs"}"#,
        r#"{"ts":"2026-10-27T09:00:01Z","event":"connected","terminal_id":"T-ecs","target":{"environment":"production"}}"#,
        r#"{"ts":"2026-10-27T09:00:02Z","event":"opened","terminal_id":"T-local","kind":"local"}"#,
        // cody-a, by the opaque id its follower used. The earlier time is later in the file.
        r#"{"ts":"2026-10-27T10:05:00Z","event":"delivery","terminal_id":"T-ecs","follower":"focus-aaaaaaaaaaaaaaaa","bytes":10}"#,
        r#"{"ts":"2026-10-27T10:01:00Z","event":"screen_read","terminal_id":"T-ecs","focus":"focus-aaaaaaaaaaaaaaaa"}"#,
        // cody-b, by its real tag.
        r#"{"ts":"2026-10-27T11:00:00Z","event":"delivery","terminal_id":"T-ecs","follower":"cody-b","bytes":3}"#,
        // An ephemeral id that maps to no registered tag.
        r#"{"ts":"2026-10-27T11:01:00Z","event":"delivery","terminal_id":"T-ecs","follower":"focus-9999999999999999","bytes":3}"#,
        // cody-d reached only a local terminal.
        r#"{"ts":"2026-10-27T11:02:00Z","event":"delivery","terminal_id":"T-local","follower":"focus-dddddddddddddddd","bytes":3}"#,
        // cody-e: staging and a selection on the remote terminal name no tag.
        r#"{"ts":"2026-10-27T11:03:00Z","event":"staging_inserted","terminal_id":"T-ecs"}"#,
        r#"{"ts":"2026-10-27T11:04:00Z","event":"selection_sent","terminal_id":"T-ecs"}"#,
        "this line is not JSON",
        // cody-f already has a reason, a built-in has no business with one.
        r#"{"ts":"2026-10-27T11:05:00Z","event":"delivery","terminal_id":"T-ecs","follower":"focus-ffffffffffffffff","bytes":3}"#,
        r#"{"ts":"2026-10-27T11:06:00Z","event":"delivery","terminal_id":"T-ecs","follower":"mother","bytes":3}"#,
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

fn at(day: u32, h: u32, m: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, day, h, m, 0).unwrap()
}

fn backfilled() -> (Fx, SensitiveTags) {
    let fx = Fx::new();
    write_old_registry(&fx);
    fx.write_terminal_audit(&evidence_audit());
    let tags = fx.open(off());
    tags.backfill_reasons(&fx.terminal_audit());
    (fx, tags)
}

#[test]
fn back_fill_attributes_remote_shell_output_by_opaque_id_and_by_real_tag() {
    let (_fx, tags) = backfilled();

    let a = tags.sharing_view("cody-a", "cody").reasons;
    assert_eq!(a.len(), 1, "{a:?}");
    assert_eq!(a[0].code, MarkCode::RemoteShell);
    assert_eq!(a[0].env.as_deref(), Some("production"));
    assert_eq!(
        a[0].at,
        at(27, 10, 1),
        "the earliest evidence, whatever the file's order"
    );

    let b = tags.sharing_view("cody-b", "cody").reasons;
    assert_eq!(b.len(), 1, "{b:?}");
    assert_eq!(b[0].code, MarkCode::RemoteShell);
    assert_eq!(b[0].env.as_deref(), Some("production"));
    assert_eq!(b[0].at, at(27, 11, 0));
}

#[test]
fn back_fill_gives_everything_else_no_reason_recorded() {
    let (_fx, tags) = backfilled();
    for tag in ["cody-c", "cody-d", "cody-e"] {
        assert_eq!(
            reason_codes(&tags, tag),
            [MarkCode::NoReasonRecorded],
            "{tag}: an ephemeral id that maps to nothing, a local terminal and \
             staging or a selection are not evidence"
        );
    }
}

#[test]
fn back_fill_leaves_a_tag_that_already_has_reasons_alone() {
    let (_fx, tags) = backfilled();
    assert_eq!(reason_codes(&tags, "cody-f"), [MarkCode::Seeded]);
}

#[test]
fn back_fill_skips_the_built_in_focuses() {
    let (fx, tags) = backfilled();
    for tag in ["mother", "teri-picks"] {
        assert!(tags.sharing_view(tag, "").reasons.is_empty(), "{tag}");
        assert!(
            fx.registry_json()["reasons"].get(tag).is_none(),
            "{tag} got a reason on disk"
        );
    }
}

#[test]
fn back_fill_counts_what_it_did_in_the_choices_file_and_the_audit() {
    let (fx, _tags) = backfilled();
    let record = &fx.choices_json()["backfill"];
    assert_eq!(record["remote_shell"], 2, "{record}");
    assert_eq!(record["no_reason"], 3, "{record}");
    assert!(record["done_at"].is_string());

    let events = fx.audit_events_named("reasons_backfilled");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["remote_shell"], 2);
    assert_eq!(events[0]["no_reason"], 3);
}

#[test]
fn back_fill_reasons_are_on_disk() {
    let (fx, _tags) = backfilled();
    let reopened = fx.open(off());
    assert_eq!(reason_codes(&reopened, "cody-a"), [MarkCode::RemoteShell]);
    assert_eq!(
        reason_codes(&reopened, "cody-c"),
        [MarkCode::NoReasonRecorded]
    );
}

#[test]
fn back_fill_runs_once_in_the_same_run_and_after_a_restart() {
    let (fx, tags) = backfilled();
    let registry = fx.registry_json();
    let backfill = fx.choices_json()["backfill"].clone();

    // Same run, more evidence now.
    fx.write_terminal_audit(&evidence_audit());
    tags.mark_tag_for("cody-late", work_item(0)); // registered after the back-fill
    tags.backfill_reasons(&fx.terminal_audit());
    // After a restart.
    let reopened = fx.open(off());
    reopened.backfill_reasons(&fx.terminal_audit());

    let after = fx.registry_json();
    assert_eq!(after["reasons"]["cody-a"], registry["reasons"]["cody-a"]);
    assert_eq!(after["reasons"]["cody-c"], registry["reasons"]["cody-c"]);
    assert_eq!(after["reasons"]["cody-late"].as_array().unwrap().len(), 1);
    assert_eq!(
        fx.choices_json()["backfill"],
        backfill,
        "done_at is not restamped"
    );
    assert_eq!(fx.audit_events_named("reasons_backfilled").len(), 1);
}

#[test]
fn back_fill_with_no_terminal_audit_marks_everything_no_reason_recorded() {
    let fx = Fx::new();
    write_old_registry(&fx);
    let tags = fx.open(off());
    tags.backfill_reasons(&fx.terminal_audit()); // the file does not exist

    for tag in ["cody-a", "cody-b", "cody-c", "cody-d", "cody-e"] {
        assert_eq!(
            reason_codes(&tags, tag),
            [MarkCode::NoReasonRecorded],
            "{tag}"
        );
    }
    assert_eq!(reason_codes(&tags, "cody-f"), [MarkCode::Seeded]);
    assert_eq!(fx.choices_json()["backfill"]["remote_shell"], 0);
    assert_eq!(fx.choices_json()["backfill"]["no_reason"], 5);
}

#[test]
fn back_fill_with_an_unreadable_terminal_audit_marks_everything_no_reason_recorded() {
    let fx = Fx::new();
    write_old_registry(&fx);
    // A directory where the audit should be: it opens, and cannot be read.
    std::fs::create_dir_all(fx.terminal_audit()).unwrap();
    let tags = fx.open(off());
    tags.backfill_reasons(&fx.terminal_audit());

    for tag in ["cody-a", "cody-b", "cody-c", "cody-d", "cody-e"] {
        assert_eq!(
            reason_codes(&tags, tag),
            [MarkCode::NoReasonRecorded],
            "{tag}"
        );
    }
}

#[test]
fn back_fill_reads_past_a_line_that_is_not_valid_utf8() {
    let fx = Fx::new();
    write_old_registry(&fx);
    let mut bytes = Vec::new();
    for (i, line) in evidence_audit().iter().enumerate() {
        if i == 3 {
            // Invalid UTF-8 in the middle of the file, before the evidence.
            bytes.extend_from_slice(b"{\"ts\":\"2026-10-27T09:30:00Z\",\"note\":\"\xff\xfe\"}\n");
        }
        bytes.extend_from_slice(line.as_bytes());
        bytes.push(b'\n');
    }
    std::fs::create_dir_all(fx.terminal_audit().parent().unwrap()).unwrap();
    std::fs::write(fx.terminal_audit(), bytes).unwrap();
    let tags = fx.open(off());
    tags.backfill_reasons(&fx.terminal_audit());
    assert_eq!(reason_codes(&tags, "cody-a"), [MarkCode::RemoteShell]);
    assert_eq!(reason_codes(&tags, "cody-b"), [MarkCode::RemoteShell]);
    assert_eq!(fx.choices_json()["backfill"]["remote_shell"], 2);
    // The line that is not JSON is counted, not read, and does not stop the scan.
    let events = fx.audit_events_named("reasons_backfilled");
    assert_eq!(events[0]["skipped_lines"], 1, "{events:?}");
    assert_eq!(events[0]["incomplete"], false);
}

#[test]
fn back_fill_reads_the_rotated_files_as_well_as_the_live_one() {
    let fx = Fx::new();
    write_old_registry(&fx);
    let dir = fx.terminal_audit().parent().unwrap().to_path_buf();
    std::fs::create_dir_all(&dir).unwrap();
    let lines = evidence_audit();
    // The terminal opened in the oldest file, the first delivery in a later
    // rotated one, the rest in the live file.
    std::fs::write(
        dir.join("terminal-20261027T090000.jsonl"),
        lines[..3].join("\n") + "\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("terminal-20261027T100000.jsonl"),
        lines[3..5].join("\n") + "\n",
    )
    .unwrap();
    std::fs::write(fx.terminal_audit(), lines[5..].join("\n") + "\n").unwrap();
    let tags = fx.open(off());
    tags.backfill_reasons(&fx.terminal_audit());
    let a = tags.sharing_view("cody-a", "cody").reasons;
    assert_eq!(a[0].code, MarkCode::RemoteShell);
    assert_eq!(a[0].env.as_deref(), Some("production"));
    assert_eq!(a[0].at, at(27, 10, 1));
    assert_eq!(reason_codes(&tags, "cody-b"), [MarkCode::RemoteShell]);
}

#[test]
fn back_fill_that_cannot_read_a_file_in_full_leaves_every_old_mark_unreasoned_and_says_so() {
    let fx = Fx::new();
    write_old_registry(&fx);
    fx.write_terminal_audit(&evidence_audit());
    // A rotated "file" that opens and cannot be read.
    std::fs::create_dir_all(
        fx.terminal_audit()
            .with_file_name("terminal-20261001T000000.jsonl"),
    )
    .unwrap();
    let tags = fx.open(on_with_remote());
    tags.backfill_reasons(&fx.terminal_audit());
    for tag in ["cody-a", "cody-b", "cody-c", "cody-d", "cody-e"] {
        assert_eq!(
            reason_codes(&tags, tag),
            [MarkCode::NoReasonRecorded],
            "{tag}: evidence from a scan that was not complete is not applied"
        );
    }
    let record = &fx.choices_json()["backfill"];
    assert_eq!(record["incomplete"], true, "{record}");
    assert_eq!(record["remote_shell"], 0);
    let events = fx.audit_events_named("reasons_backfilled");
    assert_eq!(events[0]["incomplete"], true, "{events:?}");
    // And the setting being on opens none of them.
    assert!(withheld(&tags, "cody-a"));
    assert!(withheld(&tags, "cody-c"));
}

#[test]
fn back_fill_is_not_recorded_as_done_until_the_registry_was_written() {
    let fx = Fx::new();
    write_old_registry(&fx);
    fx.write_terminal_audit(&evidence_audit());
    let failing = Arc::new(AtomicBool::new(true));
    let tags = SensitiveTags::persisted_with_writer(fx.registry(), flaky_writer(failing.clone()));
    fx.configure(&tags, off());
    tags.backfill_reasons(&fx.terminal_audit());
    // Held in memory, but not done.
    assert!(withheld(&tags, "cody-c"));
    assert!(
        fx.choices_json()
            .get("backfill")
            .is_none_or(|b| b.is_null()),
        "done was recorded for a registry that was not written"
    );
    assert!(fx.audit_events_named("reasons_backfilled").is_empty());

    // The disk recovers; the next start does it.
    failing.store(false, Ordering::SeqCst);
    let _ = std::fs::remove_file(fx.sentinel());
    let reopened = fx.open(off());
    reopened.backfill_reasons(&fx.terminal_audit());
    assert_eq!(reason_codes(&reopened, "cody-a"), [MarkCode::RemoteShell]);
    assert!(fx.choices_json()["backfill"].is_object());
}

#[test]
fn back_fill_scans_without_holding_the_registry_lock() {
    let fx = Fx::new();
    write_old_registry(&fx);
    let live = fx.terminal_audit();
    std::fs::create_dir_all(live.parent().unwrap()).unwrap();
    // The live audit is a pipe: the scan blocks reading it until we write.
    assert!(std::process::Command::new("mkfifo")
        .arg(&live)
        .status()
        .unwrap()
        .success());
    let tags = fx.open(off());
    let scan = {
        let tags = tags.clone();
        let live = live.clone();
        std::thread::spawn(move || tags.backfill_reasons(&live))
    };
    // While it is blocked, the registry still takes a write.
    std::thread::sleep(std::time::Duration::from_millis(300));
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    {
        let tags = tags.clone();
        std::thread::spawn(move || {
            tags.mark_tag_for("cody-live", work_item(0));
            let _ = done_tx.send(());
        });
    }
    let wrote = done_rx.recv_timeout(std::time::Duration::from_secs(3));
    // Release the scan either way, so a failure is a clean one.
    let writer = std::fs::OpenOptions::new().write(true).open(&live).unwrap();
    drop(writer);
    scan.join().unwrap();
    assert!(
        wrote.is_ok(),
        "the registry was locked for writing while the audit was being read"
    );
    assert_eq!(reason_codes(&tags, "cody-live"), [MarkCode::WorkItem]);
}

#[test]
fn back_fill_does_nothing_while_the_choices_file_is_unreadable() {
    let fx = Fx::new();
    write_old_registry(&fx);
    fx.write_terminal_audit(&evidence_audit());
    std::fs::write(fx.choices(), b"corrupt").unwrap();
    let tags = fx.open(off());
    let registry_before = std::fs::read(fx.registry()).unwrap();

    tags.backfill_reasons(&fx.terminal_audit());

    assert!(tags.sharing_view("cody-a", "cody").reasons.is_empty());
    assert_eq!(std::fs::read(fx.registry()).unwrap(), registry_before);
    assert_eq!(std::fs::read(fx.choices()).unwrap(), b"corrupt");
}

#[test]
fn after_back_fill_with_the_setting_on_unexplained_marks_stay_held_and_the_rest_open() {
    let fx = Fx::new();
    write_old_registry(&fx);
    fx.write_terminal_audit(&evidence_audit());
    let tags = fx.open(on());
    tags.backfill_reasons(&fx.terminal_audit());

    // Remote-shell evidence: held until the sub-option or a Share.
    assert!(withheld(&tags, "cody-a"));
    assert!(withheld(&tags, "cody-b"));
    // No evidence: held as no_reason_recorded, never guessed open.
    for tag in ["cody-c", "cody-d", "cody-e"] {
        let access = tags.device_access(tag, "cody");
        assert!(access.withheld, "{tag}");
        assert_eq!(access.blockers[0].code, BlockerCode::NoReasonRecorded);
        assert!(access.shareable());
    }
    // A seeded session is the ordinary open-by-default case.
    assert!(!withheld(&tags, "cody-f"));
    // The built-ins stay with the Mac.
    assert!(withheld(&tags, "mother"));
}

// ── SD-3: no text of a session reaches what the daemon records ───────────────

#[test]
fn nothing_of_a_sessions_transcript_or_terminal_output_reaches_the_files_the_daemon_writes() {
    let canary = format!("SD3CANARY-{}", uuid::Uuid::new_v4());
    let fx = Fx::new();
    write_old_registry(&fx);
    // A terminal audit whose lines carry session text in every field a careless
    // implementation might copy.
    let mut audit = evidence_audit();
    audit.push(format!(
        r#"{{"ts":"2026-10-27T11:07:00Z","event":"delivery","terminal_id":"T-ecs","follower":"cody-b","bytes":9,"text":"{canary}","output":"{canary}","transcript":"{canary}"}}"#
    ));
    audit.push(format!(
        r#"{{"ts":"2026-10-27T11:08:00Z","event":"screen_read","terminal_id":"T-ecs","focus":"cody-c","screen":"{canary}"}}"#
    ));
    fx.write_terminal_audit(&audit);

    let tags = fx.open(on());
    tags.backfill_reasons(&fx.terminal_audit());
    tags.mark_tag_for("cody-b", remote_shell(300));
    tags.mark_tag_for("cody-g", MarkReason::new(MarkCode::Seeded, t(0)));
    tags.share_session("cody-c", "cody").unwrap();
    tags.keep_session("cody-g").unwrap();
    tags.mark_tag_for("cody-c", remote_shell(400)); // an auto re-keep, audited

    for (what, path) in [
        ("the registry", fx.registry()),
        ("the choices file", fx.choices()),
        ("the sharing audit", fx.audit()),
    ] {
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains(&canary), "{what} holds session text");
        assert!(!text.contains("SD3CANARY"), "{what} holds session text");
    }
    assert!(
        fx.audit_events_named("auto_rekept").len() == 1,
        "the flow exercised the audit: {:?}",
        fx.audit_events()
    );
}
