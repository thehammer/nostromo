//! What the daemon keeps of a peer message a hosted session received: facts
//! only, never its text.
//!
//! Claude Code's own transport carries a message from one session to another;
//! the daemon is not on that path. It hears the message on the receiving
//! session's stdout and reduces the raw line, here, to a [`PeerReceipt`]: who
//! sent it (a focus, by the kernel-verified pid of the sender's process, and
//! only if the daemon spawned that process), how long it was, how long its
//! hop chain was, and whether it began a turn. The receipt type has no field
//! that can hold text, a name, a socket or a session id.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::Value;

/// The longest hop chain the CLI keeps; a reported chain is capped to it.
const MAX_HOPS: usize = 32;

/// Facts about one peer message a hosted session received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerReceipt {
    /// The focus that sent it: `Some` only when the verified sender pid is a
    /// running child this daemon spawned. `None` is outside.
    pub from: Option<String>,
    /// The CLI's message id, when it is exactly a uuid.
    pub msg_id: Option<String>,
    /// UTF-8 length of the line's message text, wrapper included.
    pub bytes: u64,
    /// Length of the hop chain the sender reported (display only).
    pub hops: u8,
    /// The session was not mid-turn when the message arrived.
    pub began_turn: bool,
    /// The line carried no usable verified sender pid at all (absent, or not
    /// an integer in `1..=i32::MAX`). A pid that is present but names no
    /// hosted session is a genuine outside sender, not this. Carries no pid.
    pub unverified: bool,
}

#[derive(Default)]
struct BookInner {
    observing: AtomicBool,
    pids: Mutex<HashMap<u32, String>>,
}

/// The pids of the `claude` children this daemon runs, by focus tag, and
/// whether peer observation is on. Cheap to clone.
#[derive(Clone, Default)]
pub struct PeerBook {
    inner: Arc<BookInner>,
}

impl PeerBook {
    pub fn record(&self, pid: u32, tag: &str) {
        self.pids().insert(pid, tag.to_owned());
    }

    /// Forget `pid`, only if it still names `tag`.
    pub fn forget(&self, pid: u32, tag: &str) {
        let mut pids = self.pids();
        if pids.get(&pid).is_some_and(|t| t == tag) {
            pids.remove(&pid);
        }
    }

    pub fn tag_of(&self, pid: u32) -> Option<String> {
        self.pids().get(&pid).cloned()
    }

    /// Is a `claude` with this focus tag running now?
    pub fn has_tag(&self, tag: &str) -> bool {
        self.pids().values().any(|t| t == tag)
    }

    pub fn observing(&self) -> bool {
        self.inner.observing.load(Ordering::Relaxed)
    }

    pub fn set_observing(&self) {
        self.inner.observing.store(true, Ordering::Relaxed);
    }

    fn pids(&self) -> std::sync::MutexGuard<'_, HashMap<u32, String>> {
        self.inner.pids.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The receipt for the raw stream line `line`, or `None` when it is not a
/// message from another session (a hand-back or an in-process subagent's
/// message is not). Reads only the verified pid, the message id, the length
/// of the hop chain and the length of the message text.
pub(super) fn receipt_of(line: &str, began_turn: bool, book: &PeerBook) -> Option<PeerReceipt> {
    let value: Value = serde_json::from_str(line).ok()?;
    let origin = value
        .get("origin")
        .or_else(|| value.get("attachment").and_then(|a| a.get("origin")))?;
    if origin.get("kind").and_then(Value::as_str) != Some("peer") {
        return None;
    }
    if origin
        .get("handback")
        .is_some_and(|v| !v.is_null() && v != &Value::Bool(false))
        || origin.get("senderTaskId").is_some_and(|v| !v.is_null())
    {
        return None;
    }
    let pid = origin
        .get("verifiedPeerPid")
        .and_then(Value::as_i64)
        .filter(|pid| (1..=i64::from(i32::MAX)).contains(pid));
    let from = pid.and_then(|pid| book.tag_of(pid as u32));
    let msg_id = origin
        .get("msg_id")
        .and_then(Value::as_str)
        .filter(|id| is_uuid(id))
        .map(str::to_owned);
    let hops = ["fullHopChain", "hopChain"]
        .iter()
        .find_map(|key| origin.get(*key).and_then(Value::as_array))
        .map_or(0, |chain| chain.len().min(MAX_HOPS)) as u8;
    Some(PeerReceipt {
        from,
        msg_id,
        bytes: message_len(&value) as u64,
        hops,
        began_turn,
        unverified: pid.is_none(),
    })
}

fn is_uuid(id: &str) -> bool {
    id.len() == 36
        && id.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// UTF-8 length of the message text of a user line (a string, or the text
/// parts of a content array), or of a queued-command attachment's prompt.
fn message_len(value: &Value) -> usize {
    let text_len = |v: &Value| -> usize {
        match v {
            Value::String(s) => s.len(),
            Value::Array(parts) => parts
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .map(str::len)
                .sum(),
            _ => 0,
        }
    };
    if let Some(content) = value.get("message").and_then(|m| m.get("content")) {
        return text_len(content);
    }
    value
        .get("attachment")
        .and_then(|a| a.get("prompt"))
        .map_or(0, text_len)
}

impl crate::env_access::watcher::AgentSessions for PeerBook {
    fn tag_of_pid(&self, pid: u32) -> Option<String> {
        self.tag_of(pid)
    }

    fn is_live_tag(&self, tag: &str) -> bool {
        self.has_tag(tag)
    }
}

#[cfg(test)]
mod tests {
    //! What a raw stream line is reduced to: the sender (only a pid this
    //! daemon spawned), the message id (only a uuid), the lengths, and nothing
    //! of the text.

    use super::*;
    use serde_json::json;

    const A_PID: u32 = 4242;
    const UUID: &str = "0b9c7a52-3a1e-4c52-9d1f-6f0a1b2c3d4e";

    fn book() -> PeerBook {
        let book = PeerBook::default();
        book.record(A_PID, "a");
        book
    }

    /// A live peer line: the wrapper text, and the CLI's own `origin`.
    fn line_with(origin: Value, text: &str) -> String {
        json!({
            "type": "user",
            "message": {"role": "user", "content": text},
            "origin": origin,
        })
        .to_string()
    }

    fn peer_origin(pid: Value) -> Value {
        json!({"kind": "peer", "verifiedPeerPid": pid, "msg_id": UUID})
    }

    fn receipt(origin: Value) -> Option<PeerReceipt> {
        receipt_of(&line_with(origin, "hello"), true, &book())
    }

    // ── where the origin is read ──────────────────────────────────────────────

    #[test]
    fn the_origin_is_read_from_the_top_level_of_a_user_line() {
        let got = receipt(peer_origin(json!(A_PID))).expect("a receipt");
        assert_eq!(got.from.as_deref(), Some("a"));
        assert_eq!(got.msg_id.as_deref(), Some(UUID));
        assert!(got.began_turn);
    }

    #[test]
    fn the_origin_is_read_from_a_queued_command_attachment() {
        let line = json!({
            "type": "attachment",
            "attachment": {
                "type": "queued_command",
                "prompt": "mid-turn hello",
                "origin": peer_origin(json!(A_PID)),
            },
        })
        .to_string();

        let got = receipt_of(&line, false, &book()).expect("a receipt");

        assert_eq!(got.from.as_deref(), Some("a"));
        assert_eq!(got.msg_id.as_deref(), Some(UUID));
        assert_eq!(got.bytes, "mid-turn hello".len() as u64);
        assert!(!got.began_turn, "the caller's began_turn is carried as is");
    }

    #[test]
    fn a_line_that_is_not_json_or_has_no_origin_is_no_receipt() {
        assert_eq!(receipt_of("not json", true, &book()), None);
        let plain = json!({"type":"user","message":{"role":"user","content":"hi"}}).to_string();
        assert_eq!(receipt_of(&plain, true, &book()), None);
    }

    #[test]
    fn an_origin_of_another_kind_is_no_receipt() {
        for kind in ["user", "task-notification", "channel", ""] {
            let origin = json!({"kind": kind, "verifiedPeerPid": A_PID, "msg_id": UUID});
            assert_eq!(receipt(origin), None, "kind {kind:?}");
        }
        assert_eq!(receipt(json!({"verifiedPeerPid": A_PID})), None, "no kind");
    }

    // ── who sent it ───────────────────────────────────────────────────────────

    #[test]
    fn a_pid_in_the_book_names_that_focus() {
        let book = PeerBook::default();
        book.record(10, "a");
        book.record(11, "b");
        let line = line_with(peer_origin(json!(11)), "hi");
        assert_eq!(
            receipt_of(&line, true, &book).unwrap().from.as_deref(),
            Some("b")
        );
    }

    #[test]
    fn a_pid_not_in_the_book_is_outside() {
        let got = receipt(peer_origin(json!(A_PID + 1))).expect("a receipt");
        assert_eq!(got.from, None);
    }

    #[test]
    fn a_line_without_a_pid_is_outside() {
        let got = receipt(json!({"kind": "peer", "msg_id": UUID})).expect("a receipt");
        assert_eq!(got.from, None);
        let got = receipt(json!({"kind": "peer", "verifiedPeerPid": null})).expect("a receipt");
        assert_eq!(got.from, None);
    }

    #[test]
    fn only_a_missing_or_unusable_pid_is_unverified() {
        let flag = |pid: Value| receipt(peer_origin(pid)).unwrap().unverified;
        assert!(!flag(json!(A_PID)), "a hosted focus");
        assert!(!flag(json!(A_PID + 1)), "a pid that is no hosted session");
        assert!(flag(Value::Null));
        assert!(flag(json!("12")));
        assert!(flag(json!(0)));
        assert!(flag(json!(-4)));
        assert!(flag(json!(i64::from(i32::MAX) + 1)));
        let got = receipt(json!({"kind": "peer", "msg_id": UUID})).unwrap();
        assert!(got.unverified, "no pid field at all");
    }

    #[test]
    fn a_forgotten_pid_is_outside() {
        let book = PeerBook::default();
        book.record(A_PID, "a");
        book.forget(A_PID, "a");
        let line = line_with(peer_origin(json!(A_PID)), "hi");
        assert_eq!(receipt_of(&line, true, &book).unwrap().from, None);
        assert_eq!(book.tag_of(A_PID), None);
    }

    #[test]
    fn forgetting_a_pid_for_another_tag_leaves_the_entry() {
        let book = PeerBook::default();
        book.record(A_PID, "a");
        book.forget(A_PID, "not-a");
        assert_eq!(book.tag_of(A_PID).as_deref(), Some("a"));
        let line = line_with(peer_origin(json!(A_PID)), "hi");
        assert_eq!(
            receipt_of(&line, true, &book).unwrap().from.as_deref(),
            Some("a")
        );
    }

    #[test]
    fn a_pid_that_is_not_a_plain_positive_number_is_outside_even_if_the_book_holds_it() {
        let book = PeerBook::default();
        // The values a hostile or confused line could carry, each recorded
        // under the focus it would wrongly name.
        book.record(0, "zero");
        book.record(u32::MAX, "minus-one");
        book.record(i32::MAX as u32 + 1, "too-big");
        book.record(A_PID, "a");
        let cases = [
            ("a string", json!(A_PID.to_string())),
            ("zero", json!(0)),
            ("negative", json!(-1)),
            ("above i32::MAX", json!(i64::from(i32::MAX) + 1)),
            ("a float", json!(4242.5)),
            ("a bool", json!(true)),
        ];
        for (what, pid) in cases {
            let line = line_with(peer_origin(pid), "hi");
            let got = receipt_of(&line, true, &book).expect("still a receipt");
            assert_eq!(got.from, None, "{what}");
        }
    }

    #[test]
    fn the_largest_valid_pid_still_names_its_focus() {
        let book = PeerBook::default();
        book.record(i32::MAX as u32, "big");
        let line = line_with(peer_origin(json!(i32::MAX)), "hi");
        assert_eq!(
            receipt_of(&line, true, &book).unwrap().from.as_deref(),
            Some("big")
        );
    }

    #[test]
    fn a_name_or_socket_in_the_line_never_identifies_the_sender() {
        let origin = json!({
            "kind": "peer",
            "msg_id": UUID,
            "name": "a",
            "from": "uds:/tmp/a.sock",
            "from-name": "a",
        });
        let text = "<cross-session-message from=\"uds:/tmp/a.sock\" from-name=\"a\">x</cross-session-message>";
        let got = receipt_of(&line_with(origin, text), true, &book()).expect("a receipt");
        assert_eq!(got.from, None);
    }

    // ── the message id ────────────────────────────────────────────────────────

    #[test]
    fn the_message_id_is_kept_only_when_it_is_a_uuid() {
        for (id, kept) in [
            (json!(UUID), true),
            (json!("not-a-uuid"), false),
            (json!(""), false),
            (json!(format!("{UUID}0")), false),
            (json!("0b9c7a52-3a1e-4c52-9d1f-6f0a1b2c3d4g"), false),
            (json!("0b9c7a523a1e4c529d1f6f0a1b2c3d4e"), false),
            (json!("/tmp/secret"), false),
            (json!(42), false),
            (json!(null), false),
        ] {
            let origin = json!({"kind": "peer", "verifiedPeerPid": A_PID, "msg_id": id.clone()});
            let got = receipt(origin).expect("a receipt");
            assert_eq!(got.msg_id.is_some(), kept, "{id}");
            if kept {
                assert_eq!(got.msg_id, id.as_str().map(str::to_owned));
            }
        }
        let origin = json!({"kind": "peer", "verifiedPeerPid": A_PID});
        assert_eq!(receipt(origin).unwrap().msg_id, None, "no id at all");
    }

    // ── hops ──────────────────────────────────────────────────────────────────

    fn chain(n: usize) -> Value {
        Value::Array((0..n).map(|i| json!(format!("hop-{i}"))).collect())
    }

    #[test]
    fn the_hop_count_is_the_length_of_the_reported_chain() {
        let origin = json!({"kind": "peer", "verifiedPeerPid": A_PID, "hopChain": chain(3)});
        assert_eq!(receipt(origin).unwrap().hops, 3);
        let origin = json!({"kind": "peer", "verifiedPeerPid": A_PID});
        assert_eq!(receipt(origin).unwrap().hops, 0, "no chain, no hops");
    }

    #[test]
    fn the_full_hop_chain_is_preferred_over_the_hop_chain() {
        let origin = json!({
            "kind": "peer",
            "verifiedPeerPid": A_PID,
            "fullHopChain": chain(5),
            "hopChain": chain(2),
        });
        assert_eq!(receipt(origin).unwrap().hops, 5);
    }

    #[test]
    fn a_hop_chain_longer_than_the_cli_keeps_is_capped_at_32() {
        let origin = json!({"kind": "peer", "verifiedPeerPid": A_PID, "fullHopChain": chain(40)});
        assert_eq!(receipt(origin).unwrap().hops, 32);
        let origin = json!({"kind": "peer", "verifiedPeerPid": A_PID, "hopChain": chain(40)});
        assert_eq!(receipt(origin).unwrap().hops, 32);
    }

    // ── bytes ─────────────────────────────────────────────────────────────────

    #[test]
    fn bytes_is_the_utf8_length_of_the_message_text() {
        let text = "héllo → 日本語 😀";
        assert_ne!(text.len(), text.chars().count(), "the text is multibyte");
        let got = receipt_of(&line_with(peer_origin(json!(A_PID)), text), true, &book())
            .expect("a receipt");
        assert_eq!(got.bytes, text.len() as u64);
    }

    #[test]
    fn bytes_counts_the_wrapper_as_well_as_the_body() {
        let text =
            "<cross-session-message from=\"x\" from-name=\"a\">\nbody\n</cross-session-message>";
        let got = receipt_of(&line_with(peer_origin(json!(A_PID)), text), true, &book())
            .expect("a receipt");
        assert_eq!(got.bytes, text.len() as u64);
    }

    #[test]
    fn bytes_of_an_attachment_is_the_length_of_its_prompt() {
        let prompt = "mid-turn → 日本";
        let line = json!({
            "type": "attachment",
            "attachment": {
                "type": "queued_command",
                "prompt": prompt,
                "origin": peer_origin(json!(A_PID)),
            },
        })
        .to_string();
        assert_eq!(
            receipt_of(&line, false, &book()).unwrap().bytes,
            prompt.len() as u64
        );
    }

    // ── what is not a message from another session ───────────────────────────

    #[test]
    fn a_hand_back_is_no_receipt() {
        let origin = json!({
            "kind": "peer", "verifiedPeerPid": A_PID, "msg_id": UUID, "handback": true,
        });
        assert_eq!(receipt(origin), None);
    }

    #[test]
    fn a_subagent_message_is_no_receipt() {
        let origin = json!({
            "kind": "peer", "verifiedPeerPid": A_PID, "msg_id": UUID, "senderTaskId": "task-1",
        });
        assert_eq!(receipt(origin), None);
    }

    #[test]
    fn a_handback_marker_of_false_does_not_make_it_a_hand_back() {
        let origin = json!({
            "kind": "peer", "verifiedPeerPid": A_PID, "msg_id": UUID, "handback": false,
        });
        assert!(receipt(origin).is_some());
    }

    // ── the receipt holds no text ─────────────────────────────────────────────

    #[test]
    fn the_receipt_shows_nothing_of_the_text_a_name_a_socket_or_a_session() {
        let origin = json!({
            "kind": "peer",
            "verifiedPeerPid": A_PID,
            "msg_id": UUID,
            "name": "CANARY-NAME",
            "from": "uds:/tmp/CANARY-SOCKET.sock",
            "from-session": "CANARY-FROM-SESSION",
            "fullHopChain": ["CANARY-HOP-1", "CANARY-HOP-2"],
        });
        let text = "<cross-session-message from=\"uds:/tmp/CANARY-SOCKET.sock\" \
                    from-session=\"CANARY-FROM-SESSION\" from-name=\"CANARY-NAME\">\
                    CANARY-BODY</cross-session-message>";
        let got = receipt_of(&line_with(origin, text), true, &book()).expect("a receipt");

        let shown = format!("{got:?} {:#?}", got.clone());
        for canary in [
            "CANARY-BODY",
            "CANARY-NAME",
            "CANARY-SOCKET",
            "CANARY-FROM-SESSION",
            "CANARY-HOP",
            "cross-session-message",
        ] {
            assert!(!shown.contains(canary), "{canary} survived in {shown}");
        }
    }
}
