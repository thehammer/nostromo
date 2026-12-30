//! Every way Graph can fail an archive, end to end. Mail is never lost
//! silently: after each, what `FredState` shows matches where the message
//! really is (see `support/fred_archive_world.rs`).

#[path = "support/fake_graph.rs"]
mod fake_graph;
#[path = "support/fred_archive_world.rs"]
mod fred_archive_world;

use std::time::Duration;

use chrono::Utc;
use fake_graph::{FakeGraph, FakeMail, Folder, MoveOutcome};
use fred_archive_world::{App, FredArchiveWorld, WorldOptions, WriteGrant};
use nostromo::data::fred_archive::ArchiveTiming;
use nostromo::ipc::fred_archive_verbs::FredArchiveReason as Reason;
use nostromo::ipc::protocol::ServerMsg;
use percent_encoding::percent_decode_str;
use serde_json::json;
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, Request, ResponseTemplate};

const NEWER: &str = "AAMk-newer-1b0d=";
const TARGET: &str = "AAMk-target-7f3a=";
const OLDER: &str = "AAMk-older-c219=";

/// Unread messages beyond the listed window.
const ELSEWHERE: u64 = 40;

/// Refusals answer this late, so the row is seen to leave before it returns.
const LATENCY: Duration = Duration::from_millis(600);

/// What Graph does to the archive.
enum Graph {
    /// The moves answer with these, in order.
    Moves(Vec<MoveOutcome>),
    /// These moves, and reading the message back fails too.
    MovesAndNoReadBack(Vec<MoveOutcome>),
    /// The write token has expired and its refresh answers this status.
    RefreshFails(u16),
    /// Another client has moved the message away; the daemon has not noticed.
    AlreadyMovedElsewhere,
}

struct Case {
    graph: Graph,
    target_is_read: bool,
    /// Run with a commit window of a few seconds instead of production's.
    short_window: bool,
    /// `None` for success.
    reason: Option<Reason>,
    /// Where the message really ends up.
    folder: Folder,
    /// Move requests Graph receives.
    moves: usize,
}

impl Case {
    /// A failed move that leaves an unread message in the Inbox.
    fn failed(graph: Graph, reason: Reason) -> Self {
        Self {
            graph,
            target_is_read: false,
            short_window: false,
            reason: Some(reason),
            folder: Folder::Inbox,
            moves: 1,
        }
    }
}

fn mail(id: &str, is_read: bool, age_mins: i64) -> FakeMail {
    FakeMail {
        id: id.into(),
        subject: format!("subject of {id}"),
        sender: "alice@example.com".into(),
        is_read,
        received: Utc::now() - chrono::Duration::minutes(age_mins),
    }
}

/// The listed rows as `(id, is read)`, in order, and the unread count.
type View = (Vec<(String, bool)>, usize);

fn view(msg: &ServerMsg) -> Option<View> {
    match msg {
        ServerMsg::FredState { mailbox, .. } => Some((
            mailbox
                .items
                .iter()
                .map(|i| (i.id.clone(), i.is_read))
                .collect(),
            mailbox.unread_count,
        )),
        _ => None,
    }
}

fn shows_target(view: &View) -> bool {
    view.0.iter().any(|(id, _)| id == TARGET)
}

fn is_result(msg: &ServerMsg) -> bool {
    matches!(msg, ServerMsg::FredArchiveResult { .. })
}

/// Let the source read Graph again, and return what the app shows then.
async fn settled(world: &FredArchiveWorld, app: &mut App) -> View {
    world.trigger_poll();
    world.wait_for_reads(3).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    app.drain();
    app.log.iter().rev().find_map(view).expect("a FredState")
}

/// Answer the read of a message by id from what the fake really holds.
async fn mount_read_back(fake: &FakeGraph, broken: bool) {
    let exists = fake.id_reader();
    Mock::given(method("GET"))
        .and(path_regex("^/me/messages/[^/]+$"))
        .respond_with(move |req: &Request| {
            if broken {
                return ResponseTemplate::new(500);
            }
            let id = req.url.path().trim_start_matches("/me/messages/");
            let id = percent_decode_str(id).decode_utf8_lossy();
            if exists(&id) {
                ResponseTemplate::new(200).set_body_json(json!({"id": id}))
            } else {
                ResponseTemplate::new(404)
                    .set_body_json(json!({"error": {"code": "ErrorItemNotFound"}}))
            }
        })
        .mount(fake.server())
        .await;
}

async fn run(case: Case) {
    let fake = FakeGraph::start().await;
    let read = case.target_is_read;
    // A read target sits among read messages, so its place is between them.
    fake.seed(Folder::Inbox, mail(NEWER, read, 1));
    fake.seed(Folder::Inbox, mail(TARGET, read, 5));
    fake.seed(Folder::Inbox, mail(OLDER, read, 10));
    fake.set_move_latency(LATENCY);
    mount_read_back(&fake, matches!(case.graph, Graph::MovesAndNoReadBack(_))).await;

    let mut options = WorldOptions::default();
    if case.short_window {
        options.timing = ArchiveTiming {
            commit_window: Duration::from_secs(5),
            check_reserve: Duration::from_millis(1500),
            ..options.timing
        };
    }
    match &case.graph {
        Graph::Moves(outcomes) | Graph::MovesAndNoReadBack(outcomes) => {
            for outcome in outcomes {
                fake.script_move(outcome.clone());
            }
        }
        Graph::RefreshFails(status) => {
            options.write_grant = WriteGrant::ExpiresIn(-60);
            Mock::given(method("POST"))
                .and(path("/common/oauth2/v2.0/token"))
                .respond_with(
                    ResponseTemplate::new(*status)
                        .set_body_json(json!({"error": "invalid_grant"}))
                        .set_delay(LATENCY),
                )
                .mount(fake.server())
                .await;
        }
        Graph::AlreadyMovedElsewhere => {}
    }
    let world = FredArchiveWorld::build_with(fake, ELSEWHERE, options).await;
    let mut app = world.connect_app().await;

    let unread_before = ELSEWHERE as usize + if read { 0 } else { 3 };
    let first = app
        .wait_state("all three messages", |_, m| {
            m.items.len() == 3 && m.unread_count == unread_before
        })
        .await;
    let before = view(&first).unwrap();
    assert_eq!(
        before,
        (
            [NEWER, TARGET, OLDER]
                .map(|id| (id.to_owned(), read))
                .to_vec(),
            unread_before
        )
    );

    let elsewhere_first = matches!(case.graph, Graph::AlreadyMovedElsewhere);
    if elsewhere_first {
        world.freeze_reads();
        world.fake.move_elsewhere(TARGET, Folder::Archive);
    }
    app.drain();
    let mark = app.log.len();
    app.archive("req-1", TARGET).await;

    // It leaves first, so that a return below means something.
    app.wait_state("the row to leave", |s, _| !shows_target(&view(s).unwrap()))
        .await;
    assert!(
        !app.log[mark..].iter().any(is_result),
        "answered before the row left"
    );

    match app.wait_for("the archive result", is_result).await {
        ServerMsg::FredArchiveResult {
            request_id,
            ok,
            reason,
            ..
        } => {
            assert_eq!(request_id, "req-1");
            assert_eq!((ok, reason), (case.reason.is_none(), case.reason));
        }
        _ => unreachable!(),
    }
    assert_eq!(world.folder_of(TARGET), case.folder);
    assert_eq!(world.folder_of(NEWER), Folder::Inbox);
    assert_eq!(world.folder_of(OLDER), Folder::Inbox);
    assert_eq!(world.moves().await.len(), case.moves, "move requests");

    let mut expected = before;
    if case.folder == Folder::Archive {
        expected.0.retain(|(id, _)| id != TARGET);
        expected.1 -= usize::from(!read);
    }

    if elsewhere_first {
        // Graph's reads still list it: it must stay gone all the same.
        assert_eq!(settled(&world, &mut app).await, expected, "while stale");
        world.thaw_reads();
    }
    assert_eq!(settled(&world, &mut app).await, expected);
    assert_eq!(expected.1, world.fake_unread(), "Graph's own count");

    // A message that left the Inbox must not have flickered back on the way.
    if case.folder == Folder::Archive {
        let mut views = app.log[mark..].iter().filter_map(view);
        views.find(|v| !shows_target(v)).expect("the row left");
        assert!(views.all(|v| !shows_target(&v)), "the row reappeared");
    }
}

macro_rules! cases {
    ($($name:ident: $case:expr;)*) => {$(
        #[tokio::test]
        async fn $name() {
            run($case).await;
        }
    )*};
}

use Graph::{AlreadyMovedElsewhere, Moves, MovesAndNoReadBack, RefreshFails};
use MoveOutcome::{Delay, Forbidden, NotFound, ServerError, Throttled, Timeout};

/// Past any commit window: the move is applied and never answered.
const UNANSWERED: MoveOutcome = Delay(Duration::from_secs(60));

cases! {
    a_403_restores_the_row_and_count:
        Case::failed(Moves(vec![Forbidden]), Reason::NeedsPermission);

    a_403_restores_a_read_message_in_place_and_still_read:
        Case {
            target_is_read: true,
            ..Case::failed(Moves(vec![Forbidden]), Reason::NeedsPermission)
        };

    a_500_restores_the_row_and_count:
        Case::failed(Moves(vec![ServerError(500)]), Reason::ServerError);

    a_503_restores_the_row_and_count:
        Case::failed(Moves(vec![ServerError(503)]), Reason::ServerError);

    no_answer_within_the_window_restores_the_row_and_count:
        Case {
            short_window: true,
            ..Case::failed(Moves(vec![Timeout]), Reason::Network)
        };

    no_answer_to_a_move_that_happened_is_a_success:
        Case {
            graph: Moves(vec![UNANSWERED]),
            target_is_read: false,
            short_window: true,
            reason: None,
            folder: Folder::Archive,
            moves: 1,
        };

    an_unconfirmable_move_that_happened_does_not_leave_the_message_shown_in_the_inbox:
        Case {
            short_window: true,
            folder: Folder::Archive,
            ..Case::failed(MovesAndNoReadBack(vec![UNANSWERED]), Reason::Unconfirmed)
        };

    an_expired_write_token_whose_refresh_is_rejected_restores_the_row:
        Case {
            moves: 0,
            ..Case::failed(RefreshFails(400), Reason::SignInExpired)
        };

    an_expired_write_token_whose_refresh_is_unavailable_restores_the_row:
        Case {
            moves: 0,
            ..Case::failed(RefreshFails(503), Reason::Network)
        };

    a_throttle_longer_than_the_window_restores_the_row:
        Case::failed(Moves(vec![Throttled(Some(30))]), Reason::Throttled);

    throttles_that_outlast_the_window_restore_the_row:
        Case {
            short_window: true,
            moves: 2,
            ..Case::failed(
                Moves(vec![Throttled(Some(1)), Throttled(Some(30))]),
                Reason::Throttled,
            )
        };

    a_404_item_not_found_leaves_the_row_gone_as_already_gone:
        Case {
            folder: Folder::Archive,
            ..Case::failed(AlreadyMovedElsewhere, Reason::AlreadyGone)
        };

    a_404_for_a_missing_archive_folder_restores_the_row:
        Case::failed(
            Moves(vec![NotFound("ErrorFolderNotFound".into())]),
            Reason::ServerError,
        );

    a_short_throttle_then_success_never_shows_the_row_again:
        Case {
            graph: Moves(vec![Throttled(Some(2))]),
            target_is_read: false,
            short_window: false,
            reason: None,
            folder: Folder::Archive,
            moves: 2,
        };
}
