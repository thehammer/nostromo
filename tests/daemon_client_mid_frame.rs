//! The command line must hear the daemon's answer to `nostromo perri auto off`,
//! whatever else the daemon was sending when the operator typed it.
//!
//! A daemon broadcasts all the time, so a command can be sent while a frame is
//! still arriving. The half that has arrived must not be thrown away: if it is,
//! the rest of the frame is read as a length, the connection is dropped, and the
//! command reports "the daemon did not answer" for a stop that did happen.
//!
//! The daemon here is a fake on a socket in a temp dir, so the frame is always
//! split at the same place and the test does not depend on a race.

#![cfg(unix)]

use std::time::Duration;

use nostromo::ipc::client::DaemonClient;
use nostromo::ipc::codec::{read_frame, write_frame};
use nostromo::ipc::protocol::{ClientMsg, ServerMsg, PROTOCOL_VERSION};
use nostromo::perri_auto::cli;
use tokio::io::AsyncWriteExt;
use tokio::net::{UnixListener, UnixStream};

fn frame(msg: &ServerMsg) -> Vec<u8> {
    let body = serde_json::to_vec(msg).unwrap();
    let mut out = (body.len() as u32).to_be_bytes().to_vec();
    out.extend(body);
    out
}

async fn next(stream: &mut UnixStream) -> ClientMsg {
    serde_json::from_slice(&read_frame(stream).await.unwrap()).unwrap()
}

/// Accept one client and take it through the handshake.
async fn accept(listener: UnixListener) -> UnixStream {
    let (mut stream, _) = listener.accept().await.unwrap();
    assert!(matches!(next(&mut stream).await, ClientMsg::Hello { .. }));
    let welcome = ServerMsg::Welcome {
        protocol_version: PROTOCOL_VERSION,
        daemon_pid: 1,
        features: vec![],
        operator_nonce: None,
        enabled_agents: None,
        disabled_agents: None,
        seq_epoch: None,
        host: None,
    };
    write_frame(&mut stream, &serde_json::to_vec(&welcome).unwrap())
        .await
        .unwrap();
    assert!(matches!(
        next(&mut stream).await,
        ClientMsg::Subscribe { .. }
    ));
    stream
}

/// `perri auto off` against a daemon that has sent `sent` bytes of another frame
/// when the command arrives, and finishes that frame before it answers.
async fn off_with_a_frame_part_way(sent: usize) -> anyhow::Result<(i32, String)> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("d.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let (arriving_tx, arriving) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let mut stream = accept(listener).await;
        let other = frame(&ServerMsg::Error {
            message: "something else the daemon had to say".into(),
        });
        stream.write_all(&other[..sent]).await.unwrap();
        stream.flush().await.unwrap();
        arriving_tx.send(()).unwrap();
        let ClientMsg::PerriAutoSet {
            request_id,
            enabled: false,
            ..
        } = next(&mut stream).await
        else {
            panic!("the daemon was not asked to turn it off");
        };
        stream.write_all(&other[sent..]).await.unwrap();
        stream
            .write_all(&frame(&ServerMsg::PerriAutoState {
                request_id: Some(request_id),
                auto: None,
                error: None,
            }))
            .await
            .unwrap();
        // Keep the connection until the client hangs up.
        let _ = read_frame(&mut stream).await;
    });
    let client = DaemonClient::connect(&path).await.unwrap();
    arriving.await.unwrap();
    // Let the client take in what has arrived of the frame.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut out = Vec::new();
    let code = cli::off(&client, &mut out).await?;
    Ok((code, String::from_utf8(out).unwrap()))
}

#[tokio::test]
async fn auto_off_hears_its_answer_when_no_other_frame_is_arriving() {
    let (code, said) = off_with_a_frame_part_way(0).await.unwrap();
    assert_eq!(code, 0, "{said}");
}

#[tokio::test]
async fn auto_off_hears_its_answer_when_sent_while_another_frame_is_arriving() {
    let quiet = off_with_a_frame_part_way(0).await.unwrap();
    // Part of the length, the length alone, and part of the body.
    for sent in [2, 4, 20] {
        let got = off_with_a_frame_part_way(sent)
            .await
            .unwrap_or_else(|e| panic!("with {sent} bytes of another frame in: {e:#}"));
        assert_eq!(got, quiet, "with {sent} bytes of another frame in");
    }
}
