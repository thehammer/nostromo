//! Refused archive and undo requests never reach Graph, end to end: raw peers
//! on the wire, the assembled daemon parts and a fake Graph (see
//! `support/fred_archive_world.rs`).
//!
//! Every refusal is followed by a Ping/Pong round trip, then by a check that
//! the fake received no move and every seeded message is where it started.

#[path = "support/fake_graph.rs"]
mod fake_graph;
#[path = "support/fred_archive_world.rs"]
mod fred_archive_world;

use chrono::Utc;
use fake_graph::{FakeGraph, FakeMail, Folder};
use fred_archive_world::{App, FredArchiveWorld, WorldOptions, WriteGrant, WAIT};
use nostromo::ipc::codec::{read_frame, write_frame};
use nostromo::ipc::peer_verify::testing::{app_info, script_info, FakePeerVerifier};
use nostromo::ipc::peer_verify::MAC_APP_CLIENT_KIND;
use nostromo::ipc::protocol::{ClientMsg, ServerMsg, PROTOCOL_VERSION};
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpStream, UnixStream};

const TARGET: &str = "AAMk-target";
const OTHER: &str = "AAMk-bystander";
const THIRD: &str = "AAMk-third";
const FILED: &str = "AAMk-already-filed";

/// What most tests seed, and where.
const SEEDS: [(&str, Folder); 4] = [
    (TARGET, Folder::Inbox),
    (OTHER, Folder::Inbox),
    (THIRD, Folder::Inbox),
    (FILED, Folder::Archive),
];

#[derive(Clone, Copy, Debug)]
enum Op {
    Archive,
    Undo,
}

const BOTH: [Op; 2] = [Op::Archive, Op::Undo];

/// A well-formed request made now.
fn request(op: Op, request_id: &str, message_id: &str, nonce: Option<&str>) -> Value {
    let (kind, time) = match op {
        Op::Archive => ("fred_archive", "committed_at_ms"),
        Op::Undo => ("fred_undo_archive", "requested_at_ms"),
    };
    let mut frame = json!({
        "type": kind,
        "request_id": request_id,
        "message_id": message_id,
    });
    frame[time] = json!(Utc::now().timestamp_millis());
    if let Some(nonce) = nonce {
        frame["operator_nonce"] = json!(nonce);
    }
    frame
}

/// One connection that sends whatever frame it is given.
struct Peer<S> {
    stream: S,
    /// What this connection's own `Welcome` carried.
    nonce: Option<String>,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Peer<S> {
    /// Hello -> Welcome -> Subscribe (to nothing) -> Ping/Pong.
    async fn open(stream: S, client_kind: Option<&str>) -> Self {
        let mut peer = Self {
            stream,
            nonce: None,
        };
        peer.send(&ClientMsg::Hello {
            capabilities: Vec::new(),
            client_id: "fred-archive-refusals".into(),
            protocol_version: PROTOCOL_VERSION,
            client_kind: client_kind.map(Into::into),
            client_build: None,
            role: None,
        })
        .await;
        let welcome = peer.until("welcome").await;
        peer.nonce = welcome["operator_nonce"].as_str().map(Into::into);
        peer.send(&ClientMsg::Subscribe {
            topics: Vec::new(),
            renders_decisions: false,
            renders_approvals: false,
            capabilities: vec![],
            operator_nonce: None,
            resume: Default::default(),
            seq_epoch: None,
        })
        .await;
        peer.sync().await;
        peer
    }

    async fn send(&mut self, frame: &impl serde::Serialize) {
        write_frame(&mut self.stream, &serde_json::to_vec(frame).unwrap())
            .await
            .expect("write frame");
    }

    /// The next frame of type `kind`, skipping others.
    async fn until(&mut self, kind: &str) -> Value {
        tokio::time::timeout(WAIT, async {
            loop {
                let bytes = read_frame(&mut self.stream).await.expect("read frame");
                let frame: Value = serde_json::from_slice(&bytes).expect("a JSON frame");
                if frame["type"] == kind {
                    return frame;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {kind}"))
    }

    async fn sync(&mut self) {
        self.send(&ClientMsg::Ping).await;
        self.until("pong").await;
    }

    /// Send `frame` and return its answer, once a round trip has passed it.
    async fn ask(&mut self, frame: &Value) -> Value {
        self.send(frame).await;
        let result = self.until("fred_archive_result").await;
        assert_eq!(result["request_id"], frame["request_id"], "{result}");
        self.sync().await;
        result
    }

    /// Send `frame`; it must be refused for `reason` and change nothing.
    async fn refused(
        &mut self,
        world: &FredArchiveWorld,
        frame: Value,
        reason: &str,
        seeds: &[(&str, Folder)],
    ) {
        let before = world.moves().await;
        let result = self.ask(&frame).await;
        assert_eq!(result["ok"], false, "{frame} -> {result}");
        assert_eq!(result["reason"], reason, "{frame} -> {result}");
        assert_eq!(world.moves().await, before, "{frame} reached Graph");
        for &(id, folder) in seeds {
            assert_eq!(world.folder_of(id), folder, "{frame} moved {id}");
        }
    }
}

async fn local_peer(world: &FredArchiveWorld, client_kind: Option<&str>) -> Peer<UnixStream> {
    let stream = UnixStream::connect(world.socket_path())
        .await
        .expect("unix connect");
    Peer::open(stream, client_kind).await
}

async fn tcp_peer(world: &FredArchiveWorld) -> Peer<TcpStream> {
    let stream = TcpStream::connect(world.tcp_addr())
        .await
        .expect("tcp connect");
    Peer::open(stream, Some(MAC_APP_CLIENT_KIND)).await
}

async fn fake_with(seeds: &[(&str, Folder)]) -> FakeGraph {
    let fake = FakeGraph::start().await;
    for (age, &(id, folder)) in seeds.iter().enumerate() {
        fake.seed(
            folder,
            FakeMail {
                id: id.into(),
                subject: format!("Subject of {id}"),
                sender: "alice@example.com".into(),
                is_read: false,
                received: Utc::now() - chrono::Duration::minutes(age as i64 + 1),
            },
        );
    }
    fake
}

/// The operator app, once every seeded Inbox message is in its snapshot: from
/// then on nothing is refused merely because the daemon has not read the Inbox.
async fn app_seeing_inbox(world: &FredArchiveWorld, seeds: &[(&str, Folder)]) -> App {
    let mut app = world.connect_app().await;
    app.wait_state("the seeded Inbox", |_, mailbox| {
        seeds
            .iter()
            .filter(|(_, folder)| *folder == Folder::Inbox)
            .all(|(id, _)| mailbox.items.iter().any(|item| item.id == *id))
    })
    .await;
    app
}

/// Have the operator app archive `message_id` the ordinary way, and see it move.
async fn archive_normally(world: &FredArchiveWorld, app: &mut App, message_id: &str) {
    app.archive("control", message_id).await;
    let result = app
        .wait_for("the archive result", |m| {
            matches!(m, ServerMsg::FredArchiveResult { .. })
        })
        .await;
    assert!(
        matches!(result, ServerMsg::FredArchiveResult { ok: true, .. }),
        "{result:?}"
    );
    assert_eq!(
        world.moves().await,
        [(message_id.to_owned(), "archive".to_owned())]
    );
    assert_eq!(world.folder_of(message_id), Folder::Archive);
}

#[tokio::test]
async fn only_the_verified_app_with_its_own_nonce_can_archive_or_undo() {
    // One verdict per Unix connection, in connection order. TCP is not inspected.
    let verifier = FakePeerVerifier::scripted(
        vec![
            Some(app_info()),    // the operator app
            Some(script_info()), // a script claiming to be the app
            Some(script_info()), // a script claiming nothing
        ],
        Some(app_info()),
    );
    let options = WorldOptions {
        verifier,
        ..Default::default()
    };
    let world = FredArchiveWorld::build_with(fake_with(&SEEDS).await, 0, options).await;
    let mut app = app_seeing_inbox(&world, &SEEDS).await;
    let real = app.nonce().to_owned();

    let mut claimant = local_peer(&world, Some(MAC_APP_CLIENT_KIND)).await;
    let mut script = local_peer(&world, None).await;
    let mut second_app = local_peer(&world, Some(MAC_APP_CLIENT_KIND)).await;
    let mut tcp = tcp_peer(&world).await;
    assert_eq!(claimant.nonce, None, "a script was given a nonce");
    assert_eq!(script.nonce, None, "a script was given a nonce");
    assert_eq!(tcp.nonce, None, "a TCP peer was given a nonce");
    assert!(
        second_app.nonce.is_some(),
        "the verifier script is out of step"
    );

    const REFUSED: &str = "not_operator_app";
    for op in BOTH {
        let replayed = request(op, "tcp-replay", TARGET, Some(&real));
        tcp.refused(&world, replayed, REFUSED, &SEEDS).await;

        for (who, peer) in [("claimant", &mut claimant), ("script", &mut script)] {
            for (how, nonce) in [("bare", None), ("replay", Some(real.as_str()))] {
                let frame = request(op, &format!("{who}-{how}"), TARGET, nonce);
                peer.refused(&world, frame, REFUSED, &SEEDS).await;
            }
        }

        // A verified app: without a nonce, with a made-up one, and with
        // another connection's.
        for (how, nonce) in [
            ("missing", None),
            ("wrong", Some("not-the-nonce")),
            ("another-connections", Some(real.as_str())),
        ] {
            let frame = request(op, how, TARGET, nonce);
            second_app.refused(&world, frame, REFUSED, &SEEDS).await;
        }
    }

    // Everything refused above was otherwise movable.
    archive_normally(&world, &mut app, TARGET).await;
}

#[tokio::test]
async fn the_app_cannot_name_an_absent_message_several_messages_or_undo_what_it_never_archived() {
    let world = FredArchiveWorld::build(fake_with(&SEEDS).await, 0).await;
    let mut app = app_seeing_inbox(&world, &SEEDS).await;
    let mut peer = local_peer(&world, Some(MAC_APP_CLIENT_KIND)).await;
    let nonce = peer.nonce.clone().expect("a nonce");
    let nonce = Some(nonce.as_str());

    for (name, id) in [("never-seen", "AAMk-never-seen"), ("filed", FILED)] {
        let frame = request(Op::Archive, name, id, nonce);
        peer.refused(&world, frame, "not_in_inbox", &SEEDS).await;
    }

    for (name, id) in [("undo-inbox", TARGET), ("undo-filed", FILED)] {
        let frame = request(Op::Undo, name, id, nonce);
        peer.refused(&world, frame, "undo_not_allowed", &SEEDS)
            .await;
    }

    for op in BOTH {
        let mut array = request(op, "id-is-an-array", TARGET, nonce);
        array["message_id"] = json!([TARGET, OTHER]);
        peer.refused(&world, array, "invalid_request", &SEEDS).await;

        let mut plural = request(op, "plural-field", TARGET, nonce);
        plural.as_object_mut().unwrap().remove("message_id");
        plural["message_ids"] = json!([TARGET, OTHER]);
        peer.refused(&world, plural, "invalid_request", &SEEDS)
            .await;
    }

    archive_normally(&world, &mut app, TARGET).await;
}

#[tokio::test]
async fn an_undo_more_than_five_seconds_after_the_commit_moves_nothing_back() {
    let world = FredArchiveWorld::build(fake_with(&SEEDS).await, 0).await;
    let _app = app_seeing_inbox(&world, &SEEDS).await;
    let mut peer = local_peer(&world, Some(MAC_APP_CLIENT_KIND)).await;
    let nonce = peer.nonce.clone().expect("a nonce");
    let nonce = Some(nonce.as_str());

    // Inside the 10 s commit window, so still carried out.
    let mut archive = request(Op::Archive, "old-commit", TARGET, nonce);
    archive["committed_at_ms"] = json!(Utc::now().timestamp_millis() - 6000);
    let result = peer.ask(&archive).await;
    assert_eq!(result["ok"], true, "{result}");
    let moved = [(TARGET.to_owned(), "archive".to_owned())];
    assert_eq!(world.moves().await, moved);

    let mut after = SEEDS;
    after[0].1 = Folder::Archive;
    let undo = request(Op::Undo, "late-undo", TARGET, nonce);
    peer.refused(&world, undo, "undo_not_allowed", &after).await;
    assert_eq!(world.moves().await, moved);
}

#[tokio::test]
async fn a_destination_named_by_the_caller_never_changes_where_or_what_moves() {
    let world = FredArchiveWorld::build(fake_with(&SEEDS).await, 0).await;
    let _app = app_seeing_inbox(&world, &SEEDS).await;
    let mut peer = local_peer(&world, Some(MAC_APP_CLIENT_KIND)).await;
    let nonce = peer.nonce.clone().expect("a nonce");

    let mut moves = Vec::new();
    let mut folders = SEEDS;
    for (i, (field, value)) in [
        ("destination", "inbox"),
        ("destinationId", "deleteditems"),
        ("destination_id", "deleteditems"),
    ]
    .into_iter()
    .enumerate()
    {
        let id = folders[i].0;
        let mut frame = request(Op::Archive, field, id, Some(&nonce));
        frame[field] = json!(value);
        let result = peer.ask(&frame).await;
        // Refusing and ignoring the field are both fine.
        if result["ok"] == true {
            moves.push((id.to_owned(), "archive".to_owned()));
            folders[i].1 = Folder::Archive;
        }
        assert_eq!(world.moves().await, moves, "{frame}");
        for (seed, folder) in folders {
            assert_eq!(world.folder_of(seed), folder, "{frame}: {seed}");
        }
    }
}

#[tokio::test]
async fn without_nostromos_own_write_grant_nothing_is_archived_and_polling_carries_on() {
    // Only the read token, as with one borrowed from the m365 CLI.
    let options = WorldOptions {
        write_grant: WriteGrant::None,
        ..Default::default()
    };
    let world = FredArchiveWorld::build_with(fake_with(&SEEDS).await, 0, options).await;
    let _app = app_seeing_inbox(&world, &SEEDS).await;
    let mut peer = local_peer(&world, Some(MAC_APP_CLIENT_KIND)).await;
    let nonce = peer.nonce.clone().expect("a nonce");

    let frame = request(Op::Archive, "no-grant", TARGET, Some(&nonce));
    peer.refused(&world, frame, "needs_permission", &SEEDS)
        .await;

    world.trigger_poll();
    world.wait_for_reads(3).await;
    assert_eq!(world.moves().await, []);
}
