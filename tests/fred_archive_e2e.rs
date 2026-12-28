//! Archiving a Fred message end to end: two operator apps on the wire, the
//! assembled daemon parts, and a fake Graph (see `support/fred_archive_world.rs`).

#[path = "support/fake_graph.rs"]
mod fake_graph;
#[path = "support/fred_archive_world.rs"]
mod fred_archive_world;

use std::time::{Duration, Instant};

use chrono::Utc;
use fake_graph::{FakeGraph, FakeMail, Folder, MoveOutcome};
use fred_archive_world::{App, FredArchiveWorld};
use nostromo::ipc::protocol::ServerMsg;

/// Neither id is part of the other, or of anything else on the wire.
const TARGET: &str = "AAMk-target-7f3a=";
const OTHER: &str = "AAMk-bystander-c219=";

/// How long the fake sits on the move before answering.
const MOVE_DELAY: Duration = Duration::from_secs(3);

fn mail(id: &str, subject: &str, age_mins: i64) -> FakeMail {
    FakeMail {
        id: id.into(),
        subject: subject.into(),
        sender: "alice@example.com".into(),
        is_read: false,
        received: Utc::now() - chrono::Duration::minutes(age_mins),
    }
}

fn names(state: &ServerMsg, id: &str) -> bool {
    serde_json::to_string(state).unwrap().contains(id)
}

fn is_result(msg: &ServerMsg) -> bool {
    matches!(msg, ServerMsg::FredArchiveResult { .. })
}

/// `(names the target, unread count)` of every `FredState` from frame `from` on.
fn views(app: &App, from: usize) -> Vec<(bool, usize)> {
    app.log[from..]
        .iter()
        .filter_map(|m| match m {
            ServerMsg::FredState { mailbox, .. } => Some((names(m, TARGET), mailbox.unread_count)),
            _ => None,
        })
        .collect()
}

/// The views, with repeats collapsed.
fn changes(app: &App, from: usize) -> Vec<(bool, usize)> {
    let mut views = views(app, from);
    views.dedup();
    views
}

#[tokio::test]
async fn an_archived_message_leaves_every_app_before_graph_answers_and_never_comes_back() {
    let fake = FakeGraph::start().await;
    fake.seed(Folder::Inbox, mail(TARGET, "Archive me", 5));
    fake.seed(Folder::Inbox, mail(OTHER, "Keep me", 10));
    fake.script_move(MoveOutcome::Delay(MOVE_DELAY));
    let world = FredArchiveWorld::build(fake, 40).await;

    let mut apps = [world.connect_app().await, world.connect_app().await];
    let mut marks = [0; 2];
    for (app, mark) in apps.iter_mut().zip(&mut marks) {
        app.wait_state("the unread message", |s, m| {
            names(s, TARGET) && m.unread_count == 42
        })
        .await;
        app.drain();
        *mark = app.log.len();
    }

    // Graph's reads go on listing the message, and counting it, until thawed:
    // only the daemon's own knowledge of the archive can take it away.
    world.freeze_reads();
    let sent = Instant::now();
    apps[0].archive("req-1", TARGET).await;

    for app in &mut apps {
        app.wait_state("the row to leave", |s, _| !names(s, TARGET))
            .await;
        assert!(
            sent.elapsed() < MOVE_DELAY,
            "the row left only after {:?}, when Graph may already have answered",
            sent.elapsed()
        );
        assert!(
            !app.log.iter().any(is_result),
            "the row left only once the archive had been answered"
        );
    }

    let result = apps[0].wait_for("the archive result", is_result).await;
    match result {
        ServerMsg::FredArchiveResult {
            request_id,
            ok,
            reason,
            ..
        } => {
            assert_eq!(request_id, "req-1");
            assert!(ok, "the archive failed: {reason:?}");
        }
        _ => unreachable!(),
    }
    assert_eq!(
        world.moves().await,
        [(TARGET.replace('=', "%3D"), "archive".to_owned())]
    );
    assert_eq!(world.folder_of(TARGET), Folder::Archive);
    assert_eq!(world.folder_of(OTHER), Folder::Inbox);

    // Confirmed, and Graph's reads still show the old Inbox.
    world.trigger_poll();
    world.wait_for_reads(3).await;
    for (app, mark) in apps.iter_mut().zip(marks) {
        app.drain();
        let changes = changes(app, mark);
        assert!(
            changes == [(true, 42), (false, 41)] || changes == [(false, 41)],
            "after the archive the row must go and the count drop by exactly one, \
             and stay so while Graph is behind; (row shown, unread) went {changes:?}"
        );
    }

    // Graph catches up, with a count of its own that is not 41.
    world.set_elsewhere(46);
    let graphs_count = world.fake_unread();
    assert_eq!(graphs_count, 47);
    let thawed = apps.each_ref().map(|app| app.log.len());
    world.thaw_reads();
    world.trigger_poll();
    for (app, from) in apps.iter_mut().zip(thawed) {
        app.wait_state("Graph's own count", |_, m| m.unread_count == graphs_count)
            .await;
        let changes = changes(app, from);
        assert!(
            changes == [(false, 41), (false, graphs_count)] || changes == [(false, graphs_count)],
            "once Graph caught up, (row shown, unread) went {changes:?}"
        );
    }
    assert_eq!(world.moves().await.len(), 1);
}
