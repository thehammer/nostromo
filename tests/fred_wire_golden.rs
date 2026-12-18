//! The golden frames of Fred's "Needs you" wire, daemon to the Mac app, and the
//! compatibility rules around them.
//!
//! `tests/fixtures/fred/*.json` is the exact bytes serde produces for the values
//! built below (pretty JSON, a trailing newline, fixed times, nothing that varies
//! run to run). The Kit and Mac tests read the same files, so they are never
//! edited by hand: after an intended change to the wire shape, regenerate them
//! with
//!
//!   UPDATE_FIXTURES=1 cargo test --test fred_wire_golden
//!
//! and review the diff (the Swift side must still decode them).
//!
//! Every addition to `FredState` and `WorkRefresh` is optional on the wire, so an
//! older Mac app decodes a new frame, a newer one decodes an old frame, and a word
//! it does not know decodes to `Unknown` instead of failing the frame.

use std::path::PathBuf;

use chrono::{DateTime, TimeZone, Utc};
use nostromo::data::fred_calendar::{CalendarEvent, CalendarSnapshot};
use nostromo::data::fred_mailbox::{AccountStatus, MailboxItem, MailboxSnapshot};
use nostromo::data::fred_needs_you::{
    needs_you, FredSourceKind, FredSourceState, FredSourceStatus, Freshness, NeedsYouKind,
    NeedsYouSnapshot, NeedsYouSummary, SourceInputs, WakeFlags,
};
use nostromo::data::fred_refresh::FredRefreshReason;
use nostromo::data::work::model::SourceState;
use nostromo::ipc::protocol::{ClientMsg, ServerMsg};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fred")
}

fn at(day: u32, h: u32, m: u32, s: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, day, h, m, s).unwrap()
}

/// "Now" for every frame below.
fn now() -> DateTime<Utc> {
    at(10, 15, 0, 0)
}

/// serde's rendering of `value`, as a fixture file holds it.
fn rendered<T: Serialize>(value: &T) -> String {
    let mut text = serde_json::to_string_pretty(value).expect("serialise");
    text.push('\n');
    text
}

/// Compare `value`'s rendering with the committed file, or write the file when
/// `UPDATE_FIXTURES=1`. The file must also decode back into a `T` that renders
/// the same: a shape the daemon can write is a shape it can read.
fn check_golden<T: Serialize + DeserializeOwned>(name: &str, value: &T) {
    let want = rendered(value);
    let path = dir().join(name);
    if std::env::var("UPDATE_FIXTURES").as_deref() == Ok("1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &want).unwrap_or_else(|e| panic!("write {path:?}: {e}"));
        return;
    }
    let have = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!("{path:?} is missing ({e}); generate it with UPDATE_FIXTURES=1 on this test file")
    });
    assert!(
        have == want,
        "{name} drifted from what serde produces; if the change is intended, regenerate it \
         with UPDATE_FIXTURES=1 and review the diff\n--- file\n{have}\n--- serde\n{want}"
    );
    assert!(
        have.ends_with('\n') && !have.ends_with("\n\n"),
        "{name}: one trailing newline"
    );
    let decoded: T = serde_json::from_str(&have).unwrap_or_else(|e| panic!("{name}: {e}"));
    assert_eq!(
        serde_json::to_value(&decoded).unwrap(),
        serde_json::from_str::<Value>(&have).unwrap(),
        "{name}: does not round-trip"
    );
}

// ── The values ────────────────────────────────────────────────────────────────

fn mail_item(
    id: &str,
    from: &str,
    subject: &str,
    vip: bool,
    read: bool,
    mins_ago: i64,
) -> MailboxItem {
    MailboxItem {
        id: id.into(),
        from: from.into(),
        subject: subject.into(),
        received_at: Some(now() - chrono::Duration::minutes(mins_ago)),
        vip,
        is_read: read,
        web_link: Some(format!("https://mail.example.test/item/{id}")),
        ..Default::default()
    }
}

fn event(id: &str, title: &str, start: DateTime<Utc>, response: &str) -> CalendarEvent {
    CalendarEvent {
        id: id.into(),
        start: Some(start),
        end: Some(start + chrono::Duration::minutes(30)),
        title: title.into(),
        status: response.into(),
        response_status: response.into(),
        organizer: Some("Sam Organizer".into()),
        web_link: Some(format!("https://calendar.example.test/event/{id}")),
        ..Default::default()
    }
}

/// A frame with every kind of row and both sources read a moment ago.
fn fred_state_with_every_row() -> ServerMsg {
    let read_at = now() - chrono::Duration::seconds(10);
    let mailbox = MailboxSnapshot {
        generated_at: Some(read_at),
        unread_count: 2,
        items: vec![
            mail_item(
                "m1",
                "Pat Lee <pat@example.test>",
                "Contract for review",
                true,
                false,
                4,
            ),
            mail_item(
                "m2",
                "build@example.test",
                "Weekly digest",
                false,
                false,
                30,
            ),
            mail_item(
                "m3",
                "Casey <casey@example.test>",
                "Already handled",
                false,
                true,
                90,
            ),
        ],
        state: SourceState::Fresh,
        updated_at: Some(read_at),
        ..Default::default()
    };
    let mut standup = event(
        "e1",
        "Team standup",
        now() + chrono::Duration::minutes(5),
        "accepted",
    );
    standup.online_meeting_url = Some("https://meet.example.test/join/abc".into());
    let invite = event("e2", "Planning review", at(11, 16, 0, 0), "notResponded");
    let calendar = CalendarSnapshot {
        events: vec![standup],
        pending_invites: vec![invite],
        sweater: "amber".into(),
        generated_at: Some(read_at),
        state: SourceState::Fresh,
        updated_at: Some(read_at),
        ..Default::default()
    };
    let (list, sources) = needs_you(
        &SourceInputs {
            mailbox: Some(&mailbox),
            calendar: Some(&calendar),
        },
        now(),
        &WakeFlags::default(),
        &Freshness::default(),
    );
    ServerMsg::FredState {
        mailbox,
        calendar,
        needs_you: Some(list),
        sources,
    }
}

/// One status per state, each with and without `checked_at`.
fn every_source_state() -> Vec<FredSourceStatus> {
    use FredSourceState::*;
    let checked = Some(now() - chrono::Duration::minutes(3));
    [
        Live,
        Checked,
        CatchingUp,
        LiveOff,
        Stale,
        RateLimited,
        SignedOut,
        NotSetUp,
    ]
    .into_iter()
    .flat_map(|state| {
        [true, false].map(|with_checked_at| FredSourceStatus {
            source: if with_checked_at {
                FredSourceKind::Mail
            } else {
                FredSourceKind::Calendar
            },
            state,
            checked_at: with_checked_at.then_some(checked).flatten(),
            retry_at: (state == RateLimited).then(|| now() + chrono::Duration::minutes(2)),
            failing_accounts: if state == Stale && with_checked_at {
                vec!["work".into()]
            } else {
                Vec::new()
            },
            has_data: with_checked_at,
            reason: None,
        })
    })
    .collect()
}

fn work_refreshes() -> Vec<ClientMsg> {
    vec![
        ClientMsg::WorkRefresh {
            source: None,
            fred: true,
            fred_source: Some(FredSourceKind::Calendar),
            fred_reason: Some(FredRefreshReason::Opened),
        },
        ClientMsg::WorkRefresh {
            source: None,
            fred: true,
            fred_source: Some(FredSourceKind::Mail),
            fred_reason: Some(FredRefreshReason::Retry),
        },
    ]
}

// ── Golden files ──────────────────────────────────────────────────────────────

#[test]
fn the_fred_state_frame_with_every_row_is_the_golden_file() {
    check_golden("fred-state-needs-you.json", &fred_state_with_every_row());
}

#[test]
fn every_source_state_with_and_without_checked_at_is_the_golden_file() {
    check_golden("fred-source-states.json", &every_source_state());
}

#[test]
fn the_per_source_work_refresh_frames_are_the_golden_file() {
    check_golden("work-refresh-fred-source.json", &work_refreshes());
}

#[test]
fn the_golden_frame_carries_every_row_kind_and_both_sources() {
    let ServerMsg::FredState {
        needs_you: Some(list),
        sources,
        ..
    } = fred_state_with_every_row()
    else {
        panic!("a FredState with a needs_you")
    };
    let kinds: Vec<NeedsYouKind> = list.rows.iter().map(|r| r.kind).collect();
    assert_eq!(
        kinds,
        [
            NeedsYouKind::MeetingSoon,
            NeedsYouKind::VipMail,
            NeedsYouKind::Invite,
            NeedsYouKind::UnreadMail
        ]
    );
    assert_eq!(list.count, 4);
    assert_eq!(list.summary, NeedsYouSummary::HasItems);
    let kinds: Vec<FredSourceKind> = sources.iter().map(|s| s.source).collect();
    assert_eq!(kinds, [FredSourceKind::Mail, FredSourceKind::Calendar]);
}

#[test]
fn the_source_states_fixture_has_every_state_twice() {
    let all = every_source_state();
    assert_eq!(all.len(), 16);
    for state in [
        "live",
        "checked",
        "catching_up",
        "live_off",
        "stale",
        "rate_limited",
        "signed_out",
        "not_set_up",
    ] {
        let words: Vec<Value> = all
            .iter()
            .map(|s| serde_json::to_value(s.state).unwrap())
            .filter(|v| v == state)
            .collect();
        assert_eq!(words.len(), 2, "{state}");
    }
    assert!(all.iter().any(|s| s.checked_at.is_some()));
    assert!(all.iter().any(|s| s.checked_at.is_none()));
}

// ── Compatibility ─────────────────────────────────────────────────────────────

/// What an older Mac decodes a FredState into: no `needs_you`, no `sources`.
#[derive(Debug, Deserialize)]
struct OldFredState {
    mailbox: Value,
    calendar: Value,
}

#[test]
fn an_old_frame_without_the_new_fields_decodes() {
    let old = json!({
        "type": "fred_state",
        "mailbox": serde_json::to_value(MailboxSnapshot::default()).unwrap(),
        "calendar": serde_json::to_value(CalendarSnapshot::default()).unwrap(),
    });
    let msg: ServerMsg = serde_json::from_value(old).expect("old shape decodes");
    let ServerMsg::FredState {
        needs_you, sources, ..
    } = msg
    else {
        panic!("a FredState")
    };
    assert!(needs_you.is_none());
    assert!(sources.is_empty());
}

#[test]
fn a_new_frame_decodes_in_a_struct_without_the_new_fields() {
    let new = serde_json::to_value(fred_state_with_every_row()).unwrap();
    assert!(new.get("needs_you").is_some() && new.get("sources").is_some());
    let old: OldFredState = serde_json::from_value(new).expect("forward compatible");
    assert!(old.mailbox.is_object() && old.calendar.is_object());
}

#[test]
fn a_frame_without_pending_invites_or_is_organizer_still_decodes() {
    let calendar: CalendarSnapshot = serde_json::from_value(json!({
        "events": [{"start": null, "end": null, "title": "x", "status": "accepted", "is_now": false}],
        "next": null, "sweater": "sage", "stale": false, "error": null
    }))
    .expect("an older calendar snapshot");
    assert!(calendar.pending_invites.is_empty());
    assert!(!calendar.events[0].is_organizer);
    let json = serde_json::to_value(CalendarSnapshot::default()).unwrap();
    assert!(json.get("pending_invites").is_none(), "empty is not sent");
}

#[test]
fn an_old_work_refresh_decodes_and_a_new_one_leaves_the_old_shape_alone() {
    let old: ClientMsg =
        serde_json::from_value(json!({"type": "work_refresh", "fred": true})).unwrap();
    assert!(matches!(
        old,
        ClientMsg::WorkRefresh {
            fred: true,
            fred_source: None,
            fred_reason: None,
            ..
        }
    ));
    let plain = serde_json::to_value(ClientMsg::WorkRefresh {
        source: None,
        fred: true,
        fred_source: None,
        fred_reason: None,
    })
    .unwrap();
    assert!(plain.get("fred_source").is_none() && plain.get("fred_reason").is_none());
}

#[test]
fn words_the_daemon_does_not_know_decode_to_unknown() {
    let kind: FredSourceKind = serde_json::from_value(json!("teams")).unwrap();
    assert_eq!(kind, FredSourceKind::Unknown);
    let state: FredSourceState = serde_json::from_value(json!("hibernating")).unwrap();
    assert_eq!(state, FredSourceState::Unknown);
    let row_kind: NeedsYouKind = serde_json::from_value(json!("slack_poll")).unwrap();
    assert_eq!(row_kind, NeedsYouKind::Unknown);
    for (word, known) in [
        ("slack_dm", NeedsYouKind::SlackDm),
        ("slack_mention", NeedsYouKind::SlackMention),
        ("slack_thread", NeedsYouKind::SlackThread),
    ] {
        let kind: NeedsYouKind = serde_json::from_value(json!(word)).unwrap();
        assert_eq!(kind, known);
        assert_eq!(serde_json::to_value(known).unwrap(), json!(word));
    }
    let summary: NeedsYouSummary = serde_json::from_value(json!("someday")).unwrap();
    assert_eq!(summary, NeedsYouSummary::Unknown);
    let reason: FredRefreshReason = serde_json::from_value(json!("hover")).unwrap();
    assert_eq!(reason, FredRefreshReason::Unknown);

    // Inside a whole frame an unknown word does not fail the frame.
    let msg: ClientMsg = serde_json::from_value(json!({
        "type": "work_refresh", "fred": true,
        "fred_source": "teams", "fred_reason": "hover"
    }))
    .unwrap();
    assert!(matches!(
        msg,
        ClientMsg::WorkRefresh {
            fred_source: Some(FredSourceKind::Unknown),
            fred_reason: Some(FredRefreshReason::Unknown),
            ..
        }
    ));
    let list: NeedsYouSnapshot = serde_json::from_value(json!({
        "rows": [{"id": "x:1", "source": "slack", "kind": "slack_reaction", "title": "t"}],
        "count": 1, "summary": "has_items"
    }))
    .unwrap();
    assert_eq!(list.rows[0].kind, NeedsYouKind::Unknown);
}

#[test]
fn a_status_without_the_optional_fields_decodes_with_their_defaults() {
    let status: FredSourceStatus =
        serde_json::from_value(json!({"source": "mail", "state": "checked"})).unwrap();
    assert!(status.checked_at.is_none() && status.retry_at.is_none());
    assert!(status.failing_accounts.is_empty() && !status.has_data);
}

#[test]
fn the_wire_words_are_the_documented_snake_case() {
    assert_eq!(
        serde_json::to_value(FredSourceState::CatchingUp).unwrap(),
        "catching_up"
    );
    assert_eq!(
        serde_json::to_value(FredSourceState::LiveOff).unwrap(),
        "live_off"
    );
    assert_eq!(
        serde_json::to_value(FredSourceState::NotSetUp).unwrap(),
        "not_set_up"
    );
    assert_eq!(
        serde_json::to_value(FredSourceState::SignedOut).unwrap(),
        "signed_out"
    );
    assert_eq!(
        serde_json::to_value(FredSourceKind::Slack).unwrap(),
        "slack"
    );
    assert_eq!(
        serde_json::to_value(NeedsYouKind::MeetingSoon).unwrap(),
        "meeting_soon"
    );
    assert_eq!(
        serde_json::to_value(NeedsYouKind::VipMail).unwrap(),
        "vip_mail"
    );
    assert_eq!(
        serde_json::to_value(NeedsYouSummary::HasItems).unwrap(),
        "has_items"
    );
}

#[test]
fn a_failing_account_label_is_the_only_account_text_in_a_status() {
    // `failing_accounts` carries configured labels, never content.
    let accounts = vec![AccountStatus {
        account: "work".into(),
        provider: "microsoft".into(),
        state: SourceState::Stale,
        error: Some("Mail fetch failed".into()),
        retry_at: None,
        updated_at: Some(now()),
    }];
    let mailbox = MailboxSnapshot {
        state: SourceState::Stale,
        updated_at: Some(now()),
        accounts,
        ..Default::default()
    };
    let (_, sources) = needs_you(
        &SourceInputs {
            mailbox: Some(&mailbox),
            calendar: None,
        },
        now(),
        &WakeFlags::default(),
        &Freshness::default(),
    );
    assert_eq!(sources[0].failing_accounts, ["work"]);
    let wire = serde_json::to_string(&sources[0]).unwrap();
    assert!(!wire.contains("Mail fetch failed"), "{wire}");
}
