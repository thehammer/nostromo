//! Guard: nothing the live Slack channel touches (the user token, the app-level
//! token, the socket URL and its ticket, person names, channel names, message
//! text, Slack's own error strings) may reach a log line, at TRACE, in any flow
//! the channel has: events, edits, deletes, acks, duplicates, drops, refused
//! opens, a silent socket, a handover, a wake, Socket Mode switched off, a
//! refused app token, a revoked sign-in.
//!
//! This is its OWN test binary with ONE test and a process-wide subscriber (like
//! `slack_source_log_guard.rs`): a thread-local subscriber in a binary with
//! parallel tests lets another test's first visit to a call site cache "never
//! log", and the guard then passes without seeing the line. `try_init` also
//! installs the `log` -> `tracing` bridge, so reqwest's and hyper's own lines are
//! captured; tungstenite's are held to errors exactly as the daemon does. Time is a manual clock shared with the
//! channel; nothing reaches the real Slack.

use std::io::Write;
use std::sync::{Arc, Mutex};

use nostromo::data::fred_needs_you::FredSourceState;
use nostromo::data::slack::credentials::{SlackCredentials, SlackSecret};
use serde_json::{json, Value};

#[path = "support/fake_slack.rs"]
mod fake_slack;
#[path = "support/slack_socket_rig.rs"]
mod live;
#[path = "support/slack_source_rig.rs"]
mod rig;

use fake_slack::{conversation, message_event, ConvKind, FakeMessage, FakeSlack, FakeUserGroup};
use live::{real_ms, until, Live, Opts};
use rig::{msg, seed, ts};

#[derive(Clone, Default)]
struct LogBuf(Arc<Mutex<Vec<u8>>>);

impl Write for LogBuf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuf {
    type Writer = LogBuf;
    fn make_writer(&'a self) -> LogBuf {
        self.clone()
    }
}

fn changed(channel: &str, user: &str, text: &str, n: u64) -> Value {
    json!({
        "type": "message", "subtype": "message_changed", "hidden": true,
        "channel": channel, "channel_type": "im", "event_ts": ts(n + 1),
        "message": {"type": "message", "user": user, "text": text, "ts": ts(n),
            "edited": {"user": user, "ts": ts(n + 1)}},
    })
}

fn deleted(channel: &str, n: u64) -> Value {
    json!({
        "type": "message", "subtype": "message_deleted", "hidden": true,
        "channel": channel, "channel_type": "im", "deleted_ts": ts(n), "event_ts": ts(n + 1),
    })
}

#[tokio::test]
async fn a_trace_log_of_every_live_channel_flow_holds_no_token_ticket_name_or_text() {
    // Every planted string carries "LEAK" so one needle finds them all.
    const TOKEN: &str = "xoxp-LEAKTOKEN-9f3a";
    const APP: &str = "xapp-LEAKAPP-1b2c";
    let buf = LogBuf::default();
    // The filter `nostromd` runs with `RUST_LOG=trace`: tungstenite at TRACE
    // prints the upgrade request (the ticket URL) and every message it reads,
    // so the daemon holds it to errors (`quiet_wire_libraries`). Everything
    // else, hyper and reqwest included, is at TRACE.
    let filter =
        nostromo::ipc::tls::quiet_wire_libraries(tracing_subscriber::EnvFilter::new("trace"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(buf.clone())
        .with_ansi(false)
        .try_init()
        .expect("this binary installs the only global subscriber (and the log bridge)");

    let fake = FakeSlack::start().await;
    fake.with(|w| {
        w.user_token = TOKEN.into();
        w.app_token = APP.into();
        w.team_name = "LEAKTEAM-acme".into();
        w.me = "U0LEAKME".into();
        w.users.retain(|(id, _)| id != "U0ME");
        w.users.push(("U0LEAKME".into(), "LEAKPERSON Me".into()));
        w.users
            .push(("U0LEAKZED".into(), "LEAKPERSON Zebra".into()));
        w.usergroups.push(FakeUserGroup {
            id: "S0LEAK".into(),
            handle: "leakgroup-oncall".into(),
            users: vec!["U0LEAKME".into()],
        });
    });
    let mut dm = conversation("D0LEAKDM", ConvKind::Im, "");
    dm.peer = Some("U0LEAKZED".into());
    dm.messages = vec![FakeMessage::new(&ts(1), "U0LEAKZED", "LEAKTEXT earlier dm")];
    dm.last_read = ts(1);
    fake.add_conversation(dm);
    seed(
        &fake,
        "C0LEAKCHAN",
        ConvKind::Public,
        "LEAKCHANNEL-general",
        vec![msg(1, "U0LEAKZED", "LEAKTEXT old channel text")],
        &ts(1),
    );
    seed(
        &fake,
        "G0LEAKGRP",
        ConvKind::Private,
        "LEAKCHANNEL-private",
        vec![msg(1, "U0LEAKZED", "LEAKTEXT old private text")],
        &ts(1),
    );
    fake.with(|w| {
        for c in &mut w.conversations {
            c.members = ["U0LEAKME".to_string()].into_iter().collect();
        }
    });

    let creds = SlackCredentials {
        user_token: SlackSecret::new(TOKEN.into()),
        app_token: Some(SlackSecret::new(APP.into())),
        team_id: "T0FAKE".into(),
        user_id: "U0LEAKME".into(),
    };
    let ticket_url = fake.socket_url();
    assert!(ticket_url.contains("FAKE-TICKET"));

    let mut live = Live::engine(
        fake,
        Opts {
            creds: Some(creds),
            ..Default::default()
        },
    )
    .await;
    live.start_channel(live::fast_timing());
    assert!(
        until(|| live.state() == FredSourceState::Live, 8_000).await,
        "the scenario must really run (state {:?})",
        live.state()
    );

    // Events: a DM, a mention, a group mention, an edit, a delete, a duplicate,
    // a bot-authorised one, ones with no use, and a DM in an unlisted conversation.
    let f = &live.fake;
    let first = f.deliver_event(message_event(
        "D0LEAKDM",
        "im",
        "U0LEAKZED",
        "LEAKTEXT new dm",
        &ts(10),
    ));
    f.deliver_event(message_event(
        "C0LEAKCHAN",
        "channel",
        "U0LEAKZED",
        "LEAKTEXT <@U0LEAKME> mention",
        &ts(11),
    ));
    f.deliver_event(message_event(
        "G0LEAKGRP",
        "group",
        "U0LEAKZED",
        "LEAKTEXT <!subteam^S0LEAK|@leakgroup-oncall> group",
        &ts(12),
    ));
    assert!(
        live.advance_until(|| live.rows().len() >= 3, 5)
            .await
            .is_some(),
        "rows exist to be logged about: {:?}",
        live.rows()
    );
    f.deliver_event(changed("D0LEAKDM", "U0LEAKZED", "LEAKTEXT edited dm", 10));
    f.resend_envelope(&first);
    f.deliver_event_authorized(
        message_event(
            "D0LEAKDM",
            "im",
            "U0LEAKZED",
            "LEAKTEXT bot authorised",
            &ts(13),
        ),
        true,
    );
    f.deliver_event(
        json!({"type": "message", "subtype": "channel_join", "channel": "C0LEAKCHAN",
        "channel_type": "channel", "user": "U0LEAKZED", "text": "LEAKTEXT joined", "ts": ts(14)}),
    );
    f.deliver_event(json!({"type": "channel_marked", "channel": "D0LEAKDM", "ts": ts(5)}));
    let mut unlisted = conversation("D0LEAKNEW", ConvKind::Im, "");
    unlisted.peer = Some("U0LEAKZED".into());
    unlisted.members = ["U0LEAKME".to_string()].into_iter().collect();
    f.add_conversation(unlisted);
    f.deliver_event(message_event(
        "D0LEAKNEW",
        "im",
        "U0LEAKZED",
        "LEAKTEXT new person",
        &ts(15),
    ));
    live.advance(5).await;
    f.deliver_event(deleted("D0LEAKDM", 10));
    live.advance(5).await;
    assert!(
        live.has_row("slack:D0LEAKNEW"),
        "the unlisted DM must have become a row: {:?}",
        live.rows()
    );

    // A drop, a refused app-level call with an odd error string, then a good one.
    live.fake.app_token_error(Some("LEAKERR-code"));
    live.fake.drop_connection();
    live.advance_by(200, 2).await;
    live.fake.app_token_error(None);
    live.fake.refuse_opens(2);
    live.retry().await;
    live.advance_until_by(|| live.state() == FredSourceState::Live, 300, 2)
        .await
        .expect("back to Live after the refusals");

    // A silent socket, found by the read deadline.
    live.fake.ping();
    real_ms(60).await;
    live.fake.silent_drop();
    live.advance(65).await;
    live.advance_until_by(|| live.state() == FredSourceState::Live, 400, 5)
        .await
        .expect("back to Live after the silence");

    // Handovers, a wake.
    live.fake.disconnect("warning");
    live.advance(2).await;
    live.fake.disconnect("refresh_requested");
    live.advance(2).await;
    live.wake();
    live.advance(5).await;
    assert!(until(|| live.state() == FredSourceState::Live, 5_000).await);

    // Socket Mode off, Retry, a refused app token, Retry.
    live.fake.disconnect("link_disabled");
    real_ms(200).await;
    live.advance(2).await;
    live.retry().await;
    live.advance(2).await;
    assert!(until(|| live.state() == FredSourceState::Live, 5_000).await);
    live.fake.app_token_error(Some("invalid_auth"));
    live.fake.drop_connection();
    live.advance_by(60, 2).await;
    live.fake.app_token_error(None);
    live.retry().await;
    live.advance(2).await;
    assert!(until(|| live.state() == FredSourceState::Live, 5_000).await);

    // An envelope for someone else, an oversize frame, a hostile socket URL.
    live.fake.deliver_event_for(
        message_event(
            "D0LEAKDM",
            "im",
            "U0LEAKZED",
            "LEAKTEXT for someone else",
            &ts(16),
        ),
        "U0LEAKOTHER",
        "T0LEAKOTHER",
    );
    live.advance(3).await;
    live.fake.send_text(format!(
        "{{\"type\":\"events_api\",\"envelope_id\":\"LEAKENV\",\"pad\":\"LEAKOVERSIZE{}\"}}",
        "x".repeat(2 << 20)
    ));
    live.advance_until_by(|| live.state() == FredSourceState::Live, 400, 5)
        .await
        .expect("back to Live after the oversize frame");
    live.fake
        .set_socket_url(Some("wss://LEAKHOST.evil.example/link/?ticket=LEAKTICKET"));
    live.fake.drop_connection();
    live.advance_by(200, 5).await;
    live.fake.set_socket_url(None);
    live.retry().await;
    live.advance_until_by(|| live.state() == FredSourceState::Live, 400, 5)
        .await
        .expect("back to Live after the hostile URL");

    // The sign-in ends.
    live.fake.revoke();
    live.advance_until_by(|| live.state() == FredSourceState::SignedOut, 150, 5)
        .await
        .expect("signed out");
    real_ms(200).await;

    let log = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
    assert!(
        !log.is_empty(),
        "the capture saw nothing; the test proves nothing"
    );
    for needle in [
        "LEAK",
        "xoxp-",
        "xapp-",
        TOKEN,
        APP,
        "FAKE-TICKET",
        "ticket=",
        ticket_url.as_str(),
    ] {
        assert!(!log.contains(needle), "the log leaked {needle:?}:\n{log}");
    }
}
