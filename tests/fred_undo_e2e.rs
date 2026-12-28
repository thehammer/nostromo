//! Undoing a Fred archive end to end: operator apps on the wire, the assembled
//! daemon parts, and a fake Graph (see `support/fred_archive_world.rs`).
//!
//! Every case checks both which folder Graph holds the message in and what
//! `FredState` shows. Commit and request times are set in the requests, so no
//! test sleeps through the undo window.

#[path = "support/fake_graph.rs"]
mod fake_graph;
#[path = "support/fred_archive_world.rs"]
mod fred_archive_world;

use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use fake_graph::{FakeGraph, FakeMail, Folder, MoveOutcome};
use fred_archive_world::{App, FredArchiveWorld, WorldOptions, WAIT};
use nostromo::data::fred_mailbox::MailboxSnapshot;
use nostromo::ipc::fred_archive_verbs::{FredArchiveRow, FredArchiveState};
use nostromo::ipc::protocol::ServerMsg;

const TARGET: &str = "AAMk-target-7f3a=";
/// Unread messages beyond the listed ones.
const ELSEWHERE: u64 = 40;

/// A mailbox with the target in the middle of the list.
struct Seeds {
    fake: FakeGraph,
    /// Listed ids, in the order the pane shows them.
    order: Vec<String>,
    unread: usize,
}

/// Unread messages show first, then newest first: the target is third of five
/// whether it is read or not.
async fn seeds(target_read: bool) -> Seeds {
    let now: DateTime<Utc> = Utc::now();
    let fake = FakeGraph::start().await;
    let mail = [
        ("AAMk-first-11=", "Budget", 5, false),
        ("AAMk-second-22=", "Lunch", 10, target_read),
        (TARGET, "Archive me", 20, target_read),
        ("AAMk-fourth-44=", "Minutes", 30, target_read),
        ("AAMk-fifth-55=", "Old news", 40, true),
    ];
    let mut unread = ELSEWHERE as usize;
    for (id, subject, age_mins, is_read) in mail {
        unread += usize::from(!is_read);
        fake.seed(
            Folder::Inbox,
            FakeMail {
                id: id.into(),
                subject: subject.into(),
                sender: "alice@example.com".into(),
                is_read,
                received: now - chrono::Duration::minutes(age_mins),
            },
        );
    }
    Seeds {
        fake,
        order: mail.iter().map(|m| m.0.to_owned()).collect(),
        unread,
    }
}

async fn world(fake: FakeGraph) -> FredArchiveWorld {
    let options = WorldOptions {
        archive_rows: true,
        ..Default::default()
    };
    FredArchiveWorld::build_with(fake, ELSEWHERE, options).await
}

fn ids(mailbox: &MailboxSnapshot) -> Vec<String> {
    mailbox.items.iter().map(|i| i.id.clone()).collect()
}

/// `order` with the target under `id`.
fn with_target_as(order: &[String], id: &str) -> Vec<String> {
    order
        .iter()
        .map(|o| if o == TARGET { id } else { o }.to_owned())
        .collect()
}

fn without_target(order: &[String]) -> Vec<String> {
    order.iter().filter(|o| *o != TARGET).cloned().collect()
}

fn parts(frame: &ServerMsg) -> (&MailboxSnapshot, &[FredArchiveRow]) {
    match frame {
        ServerMsg::FredState {
            mailbox, archive, ..
        } => (mailbox, archive),
        other => panic!("not a FredState: {other:?}"),
    }
}

fn row(state: FredArchiveState) -> Vec<FredArchiveRow> {
    vec![FredArchiveRow {
        message_id: TARGET.into(),
        state,
    }]
}

fn result_of(msg: &ServerMsg) -> Option<(&str, bool)> {
    match msg {
        ServerMsg::FredArchiveResult { request_id, ok, .. } => Some((request_id, *ok)),
        _ => None,
    }
}

fn has_result(app: &App, request: &str) -> bool {
    app.log
        .iter()
        .any(|m| result_of(m).is_some_and(|(id, _)| id == request))
}

/// Wait for the result of `request`, which must be a success. It may already
/// have been taken in while waiting for something else.
async fn succeeded(app: &mut App, request: &str) {
    if !has_result(app, request) {
        app.wait_for(request, |m| {
            result_of(m).is_some_and(|(id, _)| id == request)
        })
        .await;
    }
    let results: Vec<_> = app
        .log
        .iter()
        .filter(|m| result_of(m).is_some_and(|(id, _)| id == request))
        .collect();
    assert_eq!(results.len(), 1, "results of {request}: {results:?}");
    assert!(
        result_of(results[0]).unwrap().1,
        "{request} failed: {:?}",
        results[0]
    );
}

/// Every app shows the whole list.
async fn all_listed(app: &mut App, order: &[String], unread: usize) {
    app.wait_state("the whole list", |_, m| {
        ids(m) == order && m.unread_count == unread
    })
    .await;
}

/// The frame in which the target has left the list.
async fn target_gone(app: &mut App, order: &[String]) -> ServerMsg {
    let left = without_target(order);
    app.wait_state("the row to leave", |_, m| ids(m) == left)
        .await
}

/// The first frame listing as many rows as before the archive.
async fn row_returned(app: &mut App, rows: usize) -> ServerMsg {
    app.wait_state("the row to return", |_, m| m.items.len() == rows)
        .await
}

/// Change Graph's own unread count and wait for each app to show it, so the
/// frame returned is one built after everything that came before and from a
/// fresh read of the Inbox.
async fn settled<const N: usize>(
    world: &FredArchiveWorld,
    apps: [&mut App; N],
    elsewhere: u64,
) -> Vec<ServerMsg> {
    world.set_elsewhere(elsewhere);
    let count = world.fake_unread();
    world.trigger_poll();
    let mut frames = Vec::new();
    for app in apps {
        frames.push(
            app.wait_state("Graph's own count", |_, m| m.unread_count == count)
                .await,
        );
    }
    frames
}

/// The target is back in the Inbox, under its new id, where it was.
fn assert_restored(world: &FredArchiveWorld, frame: &ServerMsg, order: &[String], read: bool) {
    assert_eq!(world.folder_of(TARGET), Folder::Inbox);
    let new_id = world.fake.current_id(TARGET);
    let (mailbox, archive) = parts(frame);
    assert_eq!(ids(mailbox), with_target_as(order, &new_id));
    let item = mailbox.items.iter().find(|i| i.id == new_id).unwrap();
    assert_eq!(item.is_read, read, "the read state changed");
    assert_eq!(item.subject, "Archive me");
    assert!(archive.is_empty(), "archive rows left over: {archive:?}");
}

/// One move to Archive under the original id, then one back under the id the
/// first move returned.
async fn assert_moved_there_and_back(world: &FredArchiveWorld) {
    assert_eq!(
        world.moves().await,
        [
            (TARGET.replace('=', "%3D"), "archive".to_owned()),
            ("AAMkfake-moved-1%3D".to_owned(), "inbox".to_owned()),
        ]
    );
}

async fn undo_after_a_confirmed_archive(target_read: bool) {
    let Seeds {
        fake,
        order,
        unread,
    } = seeds(target_read).await;
    let world = world(fake).await;
    let mut app = world.connect_app().await;
    all_listed(&mut app, &order, unread).await;

    let committed = Utc::now().timestamp_millis() - 3_000;
    app.archive_at("archive", TARGET, committed).await;
    let gone = target_gone(&mut app, &order).await;
    let archived_unread = unread - usize::from(!target_read);
    assert_eq!(parts(&gone).0.unread_count, archived_unread);
    succeeded(&mut app, "archive").await;
    assert_eq!(world.folder_of(TARGET), Folder::Archive);

    // Graph's reads now keep showing the message archived: only the daemon's
    // own knowledge of the undo can bring the row back.
    world.freeze_reads();
    app.drain();
    app.undo_at("undo", TARGET, committed + 4_000).await;
    let back = row_returned(&mut app, order.len()).await;
    let (mailbox, _) = parts(&back);
    let shown_as = if ids(mailbox).contains(&TARGET.to_owned()) {
        TARGET.to_owned()
    } else {
        world.fake.current_id(TARGET)
    };
    assert_eq!(ids(mailbox), with_target_as(&order, &shown_as));
    assert_eq!(mailbox.unread_count, unread);
    succeeded(&mut app, "undo").await;
    assert_moved_there_and_back(&world).await;

    world.thaw_reads();
    let frames = settled(&world, [&mut app], ELSEWHERE + 100).await;
    assert_restored(&world, &frames[0], &order, target_read);
    assert_eq!(parts(&frames[0]).0.unread_count, unread + 100);
}

#[tokio::test]
async fn undo_returns_an_unread_message_to_its_place_and_its_unread_count() {
    undo_after_a_confirmed_archive(false).await;
}

#[tokio::test]
async fn undo_returns_a_read_message_to_its_place_without_changing_the_unread_count() {
    undo_after_a_confirmed_archive(true).await;
}

#[tokio::test]
async fn undo_while_the_archive_is_in_flight_leaves_the_message_in_the_inbox() {
    let Seeds {
        fake,
        order,
        unread,
    } = seeds(false).await;
    fake.script_move(MoveOutcome::Delay(Duration::from_secs(4)));
    let world = world(fake).await;
    let mut app = world.connect_app().await;
    all_listed(&mut app, &order, unread).await;

    let committed = Utc::now().timestamp_millis();
    app.archive_at("archive", TARGET, committed).await;
    tokio::time::timeout(WAIT, async {
        while world.folder_of(TARGET) != Folder::Archive {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("Graph never received the move");
    target_gone(&mut app, &order).await;
    app.drain();
    assert!(
        !has_result(&app, "archive"),
        "the archive was answered before the undo could be sent"
    );

    app.undo_at("undo", TARGET, committed + 1_000).await;
    succeeded(&mut app, "undo").await;
    succeeded(&mut app, "archive").await;

    let frames = settled(&world, [&mut app], ELSEWHERE + 100).await;
    assert_restored(&world, &frames[0], &order, false);
    assert_eq!(parts(&frames[0]).0.unread_count, unread + 100);
    assert_moved_there_and_back(&world).await;
}

#[tokio::test]
async fn an_undo_asked_for_in_time_succeeds_and_shows_moving_back_until_graph_answers() {
    const UNDO_DELAY: Duration = Duration::from_secs(3);

    let Seeds {
        fake,
        order,
        unread,
    } = seeds(false).await;
    let world = world(fake).await;
    let mut app = world.connect_app().await;
    all_listed(&mut app, &order, unread).await;

    let committed = Utc::now().timestamp_millis() - 3_000;
    app.archive_at("archive", TARGET, committed).await;
    target_gone(&mut app, &order).await;
    succeeded(&mut app, "archive").await;

    world.fake.script_move(MoveOutcome::Delay(UNDO_DELAY));
    app.drain();
    let sent = Instant::now();
    app.undo_at("undo", TARGET, committed + 4_900).await;
    app.wait_for("the moving-back row", |m| {
        matches!(m, ServerMsg::FredState { archive, .. }
            if *archive == row(FredArchiveState::MovingBack))
    })
    .await;
    let from = app.log.len() - 1;

    // More reads, and the frames they bring, while the move is unanswered.
    world.trigger_poll();
    world.wait_for_reads(3).await;
    app.drain();
    assert!(
        sent.elapsed() < UNDO_DELAY,
        "Graph may already have answered after {:?}",
        sent.elapsed()
    );
    assert!(!has_result(&app, "undo"), "answered before Graph did");
    for frame in &app.log[from..] {
        if matches!(frame, ServerMsg::FredState { .. }) {
            let (mailbox, archive) = parts(frame);
            assert_eq!(archive, row(FredArchiveState::MovingBack));
            assert_eq!(ids(mailbox), order, "the row is shown while moving back");
            assert_eq!(mailbox.unread_count, unread);
        }
    }

    succeeded(&mut app, "undo").await;
    let frames = settled(&world, [&mut app], ELSEWHERE + 100).await;
    assert_restored(&world, &frames[0], &order, false);
    assert_moved_there_and_back(&world).await;
}

#[tokio::test]
async fn undo_from_one_app_restores_the_row_in_every_app() {
    let Seeds {
        fake,
        order,
        unread,
    } = seeds(false).await;
    let world = world(fake).await;
    let mut first = world.connect_app().await;
    let mut second = world.connect_app().await;
    all_listed(&mut first, &order, unread).await;
    all_listed(&mut second, &order, unread).await;

    let committed = Utc::now().timestamp_millis() - 3_000;
    first.archive_at("archive", TARGET, committed).await;
    target_gone(&mut first, &order).await;
    target_gone(&mut second, &order).await;
    succeeded(&mut first, "archive").await;

    // The other app, not the one that archived, undoes it.
    second.drain();
    first.drain();
    second.undo_at("undo", TARGET, committed + 4_000).await;
    for app in [&mut first, &mut second] {
        let back = row_returned(app, order.len()).await;
        assert_eq!(parts(&back).0.unread_count, unread);
    }
    succeeded(&mut second, "undo").await;

    let frames = settled(&world, [&mut first, &mut second], ELSEWHERE + 100).await;
    for frame in &frames {
        assert_restored(&world, frame, &order, false);
        assert_eq!(parts(frame).0.unread_count, unread + 100);
    }
    assert_moved_there_and_back(&world).await;
}
