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
use nostromo::ipc::fred_archive_verbs::FredArchiveOp;
use nostromo::ipc::protocol::ServerMsg;
use nostromo::model::activity::ACTIVITY_PATH_ENV;
use serde_json::Value;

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

/// Wait for the answer to `request`, and check that it is an ok `op`.
async fn assert_ok_result(app: &mut App, request: &str, op: FredArchiveOp) {
    let result = app.wait_for(request, is_result).await;
    let ServerMsg::FredArchiveResult {
        request_id,
        op: answered,
        ok,
        reason,
        ..
    } = result
    else {
        unreachable!()
    };
    assert_eq!((request_id.as_str(), answered), (request, op));
    assert!(ok, "{request} failed: {reason:?}");
}

#[tokio::test]
async fn an_undo_inside_the_window_puts_the_message_back_in_the_inbox_and_the_app() {
    let fake = FakeGraph::start().await;
    fake.seed(Folder::Inbox, mail(TARGET, "Archive me", 5));
    fake.seed(Folder::Inbox, mail(OTHER, "Keep me", 10));
    let world = FredArchiveWorld::build(fake, 40).await;
    // The world's temporary log, never the real one.
    let activity = std::env::var(ACTIVITY_PATH_ENV).expect("the world sets the activity log");
    let mut app = world.connect_app().await;
    app.wait_state("the unread message", |s, m| {
        names(s, TARGET) && m.unread_count == 42
    })
    .await;

    app.archive("req-1", TARGET).await;
    assert_ok_result(&mut app, "req-1", FredArchiveOp::Archive).await;
    let archived_id = world.fake.current_id(TARGET);
    assert_eq!(world.folder_of(TARGET), Folder::Archive);
    app.wait_state("the row to leave", |s, _| !names(s, TARGET))
        .await;

    app.undo("req-2", TARGET).await;
    assert_ok_result(&mut app, "req-2", FredArchiveOp::Undo).await;

    assert_eq!(world.folder_of(TARGET), Folder::Inbox);
    assert_eq!(world.folder_of(OTHER), Folder::Inbox);
    assert_eq!(
        world.moves().await,
        [
            (TARGET.replace('=', "%3D"), "archive".to_owned()),
            (archived_id.replace('=', "%3D"), "inbox".to_owned()),
        ]
    );

    // The row is back, under the id the message has now.
    let restored_id = world.fake.current_id(TARGET);
    world.trigger_poll();
    world.wait_for_reads(3).await;
    app.wait_state("the row to return", |_, m| {
        m.unread_count == 42 && m.items.len() == 2 && m.items.iter().any(|i| i.id == restored_id)
    })
    .await;

    let activity = std::fs::read_to_string(activity).expect("the activity log");
    let audited: Vec<(String, String)> = activity
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).expect("a JSON activity line"))
        .filter(|l| l["kind"] == "fred_archive")
        .map(|l| {
            let text = |key: &str| l[key].as_str().unwrap().to_owned();
            (text("action"), text("outcome"))
        })
        .collect();
    let expected = [("archive", "ok"), ("undo", "ok")].map(|(a, o)| (a.to_owned(), o.to_owned()));
    assert_eq!(audited, expected);
}
