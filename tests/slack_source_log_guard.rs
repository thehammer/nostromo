//! Guard: nothing the Slack source touches (tokens, person names, channel
//! names, conversation ids, message text, file names, a team name, Slack's own
//! error strings) may reach a log line, at TRACE, in any of the flows the source
//! has.
//!
//! This is its OWN test binary with ONE test and a process-wide subscriber (like
//! `slack_log_guard.rs`): a thread-local subscriber in a binary with parallel
//! tests lets another test's first visit to a call site cache "never log", and
//! the guard then passes without seeing the line. `try_init` also installs the
//! `log` -> `tracing` bridge, so reqwest's and hyper's own lines are captured.
//! Time is a manual clock; nothing sleeps and nothing reaches the real Slack.

use std::io::Write;
use std::sync::{Arc, Mutex};

use nostromo::data::fred_needs_you::FredSourceState;
use nostromo::data::slack::credentials::{MemoryStore, SlackCredentialStore};
use nostromo::data::slack::source::{SlackCommand, SlackEvent};

#[path = "support/fake_slack.rs"]
mod fake_slack;
#[path = "support/slack_source_rig.rs"]
mod rig;

use fake_slack::{conversation, ConvKind, FakeMessage, FakeSlack, FakeUserGroup};
use rig::{creds_with, model_msg, msg, seed, t, ts, Opts, Rig};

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

#[tokio::test]
async fn a_trace_log_of_every_source_flow_holds_no_token_name_id_text_or_file() {
    // Every planted string carries "LEAK" so one needle finds them all.
    const TOKEN: &str = "xoxp-LEAKTOKEN-9f3a";
    let buf = LogBuf::default();
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(buf.clone())
        .with_ansi(false)
        .try_init()
        .expect("this binary installs the only global subscriber (and the log bridge)");

    let fake = FakeSlack::start().await;
    fake.with(|w| {
        w.user_token = TOKEN.into();
        w.team_name = "LEAKTEAM-acme".into();
        w.users.push(("U0ZED".into(), "LEAKPERSON Zebra".into()));
        w.usergroups.push(FakeUserGroup {
            id: "S0LEAK".into(),
            handle: "leakgroup-oncall".into(),
            users: vec!["U0ME".into()],
        });
    });
    let mut dm = conversation("D0LEAKDM", ConvKind::Im, "");
    dm.peer = Some("U0ZED".into());
    dm.messages = vec![FakeMessage::new(&ts(1), "U0ZED", "LEAKTEXT earlier dm")];
    dm.last_read = ts(1);
    fake.add_conversation(dm);
    seed(
        &fake,
        "C0LEAKCHAN",
        ConvKind::Public,
        "LEAKCHANNEL-general",
        vec![msg(1, "U0ZED", "LEAKTEXT old channel text")],
        &ts(1),
    );
    seed(
        &fake,
        "G0LEAKGRP",
        ConvKind::Private,
        "LEAKCHANNEL-private",
        vec![msg(1, "U0ZED", "LEAKTEXT old private text")],
        &ts(1),
    );
    seed(
        &fake,
        "C0LEAKTHR",
        ConvKind::Public,
        "LEAKCHANNEL-threads",
        vec![
            msg(2, "U0ZED", "LEAKTEXT thread parent"),
            msg(3, "U0ME", "LEAKTEXT my reply").reply_to(&ts(2)),
        ],
        "0",
    );

    let store = MemoryStore::new();
    store.save(&creds_with(TOKEN)).unwrap();
    let mut rig = Rig::with(
        fake,
        Opts {
            state_file: true,
            store: Some(Arc::new(store)),
            ..Default::default()
        },
    )
    .await;
    let mut facts = rig.src.subscribe_facts();
    rig.settle().await;
    assert_eq!(
        rig.state(),
        FredSourceState::Checked,
        "the scenario must really run"
    );

    // New things arrive: a DM, a mention, a group mention, a file, a thread reply.
    let mut with_file = FakeMessage::new(&ts(12), "U0ZED", "LEAKTEXT file <@U0ME>");
    with_file.files = vec![("LEAKFILE-report.pdf".into(), "pdf".into())];
    rig.fake
        .deliver("D0LEAKDM", msg(10, "U0ZED", "LEAKTEXT new dm"));
    rig.fake
        .deliver("C0LEAKCHAN", msg(11, "U0ZED", "LEAKTEXT <@U0ME> mention"));
    rig.fake.deliver("C0LEAKCHAN", with_file);
    rig.fake.deliver(
        "G0LEAKGRP",
        msg(
            13,
            "U0ZED",
            "LEAKTEXT <!subteam^S0LEAK|@leakgroup-oncall> group",
        ),
    );
    rig.fake.deliver(
        "C0LEAKTHR",
        msg(14, "U0ZED", "LEAKTEXT a reply").reply_to(&ts(2)),
    );
    rig.minute().await;
    assert!(
        rig.rows().len() >= 4,
        "rows exist to be logged about: {:?}",
        rig.rows()
    );
    while facts.try_recv().is_ok() {}

    // Reading, marking, opening, live events.
    rig.src
        .mark_read("C0LEAKCHAN", None, t(12))
        .await
        .expect("marked");
    rig.src
        .mark_read("C0LEAKTHR", Some(t(2)), t(14))
        .await
        .expect("marked");
    let shown = rig.messages("C0LEAKCHAN", None, None, 20).await;
    assert!(!shown.is_empty());
    rig.src.apply_event(SlackEvent::Message {
        conversation: "D0LEAKDM".into(),
        message: model_msg(20, "U0ZED", "LEAKTEXT live dm"),
    });
    rig.src.apply_event(SlackEvent::MessageChanged {
        conversation: "D0LEAKDM".into(),
        message: model_msg(20, "U0ZED", "LEAKTEXT edited live dm"),
    });
    rig.src.apply_event(SlackEvent::MessageDeleted {
        conversation: "D0LEAKDM".into(),
        ts: t(20),
    });

    // Failure paths: a rate limit, an odd error string, a read elsewhere.
    rig.fake.rate_limit("conversations.history", 90);
    rig.minute().await;
    rig.fake.fail_with("conversations.info", "LEAKERR-code");
    rig.fake.mark_read_elsewhere("D0LEAKDM", &ts(10));
    rig.run_for(180, 5).await;

    // The sign-in ends, comes back, and is signed out on purpose.
    rig.fake.revoke();
    rig.run_for(120, 5).await;
    assert_eq!(rig.state(), FredSourceState::SignedOut);
    rig.fake.restore();
    rig.store.save(&creds_with(TOKEN)).unwrap();
    rig.src.handle(SlackCommand::CredentialsChanged).await;
    rig.settle().await;
    assert_eq!(rig.state(), FredSourceState::Checked);
    rig.src.handle(SlackCommand::SignOut { reply: None }).await;
    assert_eq!(rig.state(), FredSourceState::NotSetUp);

    let log = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
    assert!(
        !log.is_empty(),
        "the capture saw nothing; the test proves nothing"
    );
    for needle in ["LEAK", "xoxp-", "xapp-", TOKEN] {
        assert!(!log.contains(needle), "the log leaked {needle:?}:\n{log}");
    }
}
