//! Archiving mail on the local wire: the types the archive verbs carry, and
//! the service that carries them out.
//!
//! Nothing here holds mail content, only message ids and closed words.

use std::path::Path;
use std::sync::{Arc, RwLock};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tokio::sync::mpsc::UnboundedSender;

use crate::data::fred_archive_audit::{
    self, ArchiveAction, ArchiveAudit, ArchiveOrigin, ArchiveOutcome,
};
use crate::ipc::peer::PeerTrust;
use crate::ipc::protocol::ServerMsg;
use crate::model::activity::activity_path;

/// Longest message id accepted, in bytes.
const MAX_MESSAGE_ID_BYTES: usize = 1024;

// ── closed vocabularies ──────────────────────────────────────────────────────

/// What an archive request asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FredArchiveOp {
    Archive,
    Undo,
    #[serde(other)]
    Unknown,
}

/// Why an archive or undo did not happen. Closed; `Unknown` is a newer
/// daemon's word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FredArchiveReason {
    NotOperatorApp,
    InvalidRequest,
    NotInInbox,
    NotMicrosoft,
    UndoNotAllowed,
    NeedsPermission,
    AlreadyGone,
    Throttled,
    ServerError,
    Network,
    SignInExpired,
    /// An undo gave up: the message is still in the Archive folder.
    InArchiveFolder,
    /// Nothing could tell whether the message is in the Inbox or the Archive
    /// folder. Its row is back until the Inbox is read again.
    Unconfirmed,
    #[serde(other)]
    Unknown,
}

/// Where a message being archived has got to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FredArchiveState {
    Pending,
    Archived,
    MovingBack,
    #[serde(other)]
    Unknown,
}

// ── wire types ───────────────────────────────────────────────────────────────

/// One message's archive state. Holds no mail content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FredArchiveRow {
    pub message_id: String,
    pub state: FredArchiveState,
}

/// A message id as a client sent it.
///
/// Deserializing never fails: anything but a non-empty string of at most
/// 1024 bytes is [`Invalid`](Self::Invalid). A frame naming, say, several
/// messages therefore still decodes, reaches the handler, and is refused and
/// audited rather than dropped. `Invalid` serializes as null.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum FredArchiveMessageId {
    Valid(String),
    #[default]
    Invalid,
}

impl Serialize for FredArchiveMessageId {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Valid(id) => s.serialize_str(id),
            Self::Invalid => s.serialize_none(),
        }
    }
}

impl<'de> Deserialize<'de> for FredArchiveMessageId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        // Take any JSON value whole, so a wrong shape is consumed, not refused.
        Ok(match serde_json::Value::deserialize(d)? {
            serde_json::Value::String(id) if !id.is_empty() && id.len() <= MAX_MESSAGE_ID_BYTES => {
                Self::Valid(id)
            }
            _ => Self::Invalid,
        })
    }
}

// ── the service ──────────────────────────────────────────────────────────────

/// An archive or undo request, as received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FredArchiveRequest {
    pub op: FredArchiveOp,
    pub request_id: String,
    pub message_id: FredArchiveMessageId,
    /// The client's clock, in ms: `committed_at_ms` for an archive,
    /// `requested_at_ms` for an undo.
    pub client_time_ms: i64,
}

/// How a request ended. For a request already being handled, `ok` only means
/// that: see [`FredArchiveService`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FredArchiveOutcome {
    pub ok: bool,
    pub reason: Option<FredArchiveReason>,
}

/// Moves mail to the Archive folder and back.
///
/// `message_id` is the id shown in the pane, including its account label in
/// merged mode.
///
/// The request that starts an archive or undo gets its final outcome. A repeat
/// of one gets `ok` at once, meaning "accepted: this is already being handled",
/// not "it worked":
///
/// - an archive of a message that is being archived, is archived, or was found
///   to be gone;
/// - an undo of a message that is already moving back.
///
/// The repeat is not told if the first request then fails. Every window learns
/// that from `FredState.archive` and the rows of `FredState`: the row returns
/// or stays hidden.
///
/// The service writes one audit entry per request, with two exceptions that
/// write none: such a repeat, and an archive undone before anything was sent
/// (only the undo is recorded, since no archive took place).
#[async_trait::async_trait]
pub trait FredArchiveService: Send + Sync {
    /// Archive `message_id`; `ok` for a repeat (see above).
    async fn archive(&self, message_id: &str, committed_at_ms: i64) -> FredArchiveOutcome;

    /// Undo the archive of `message_id`; `ok` for a repeat while the first is
    /// in progress (see above). Once it has ended, a repeat is refused.
    async fn undo(&self, message_id: &str, requested_at_ms: i64) -> FredArchiveOutcome;
}

// ── the installed service ────────────────────────────────────────────────────

static SERVICE: RwLock<Option<Arc<dyn FredArchiveService>>> = RwLock::new(None);

/// Install (or, with `None`, remove) this daemon's archive service.
pub fn install_fred_archive_service(service: Option<Arc<dyn FredArchiveService>>) {
    *SERVICE.write().unwrap_or_else(|e| e.into_inner()) = service;
}

pub fn fred_archive_service() -> Option<Arc<dyn FredArchiveService>> {
    SERVICE.read().unwrap_or_else(|e| e.into_inner()).clone()
}

// ── the handler ──────────────────────────────────────────────────────────────

/// Answer an archive or undo request on `reply`: refuse and audit it, or hand
/// it to the installed service, which does its own auditing.
pub fn handle(
    request: FredArchiveRequest,
    trust: PeerTrust,
    answer_check: Option<Result<(), String>>,
    reply: UnboundedSender<ServerMsg>,
) {
    handle_with(
        request,
        trust,
        answer_check,
        reply,
        &activity_path(),
        fred_archive_service(),
    );
}

fn handle_with(
    request: FredArchiveRequest,
    trust: PeerTrust,
    answer_check: Option<Result<(), String>>,
    reply: UnboundedSender<ServerMsg>,
    audit_path: &Path,
    service: Option<Arc<dyn FredArchiveService>>,
) {
    let refuse = |frame: ServerMsg, outcome: ArchiveOutcome| {
        audit_refusal(&request, trust, outcome, audit_path);
        let _ = reply.send(frame);
    };
    let refused = |reason| result_frame(&request, refusal(reason));

    if trust != PeerTrust::OperatorApp || !matches!(answer_check, Some(Ok(()))) {
        return refuse(
            not_operator_app_result(&request),
            ArchiveOutcome::NotOperatorApp,
        );
    }
    let FredArchiveMessageId::Valid(message_id) = &request.message_id else {
        return refuse(
            refused(FredArchiveReason::InvalidRequest),
            ArchiveOutcome::MalformedId,
        );
    };
    if request.op == FredArchiveOp::Unknown {
        return refuse(
            refused(FredArchiveReason::InvalidRequest),
            ArchiveOutcome::UnknownRequest,
        );
    }
    let Some(service) = service else {
        return refuse(
            refused(FredArchiveReason::NeedsPermission),
            ArchiveOutcome::NotReady,
        );
    };

    let message_id = message_id.clone();
    tokio::spawn(async move {
        let time = request.client_time_ms;
        let outcome = match request.op {
            FredArchiveOp::Archive => service.archive(&message_id, time).await,
            FredArchiveOp::Undo => service.undo(&message_id, time).await,
            FredArchiveOp::Unknown => return, // refused above
        };
        let _ = reply.send(result_frame(&request, outcome));
    });
}

/// The answer to a caller that is not the operator app.
pub fn not_operator_app_result(request: &FredArchiveRequest) -> ServerMsg {
    result_frame(request, refusal(FredArchiveReason::NotOperatorApp))
}

/// Audit the refusal of a network peer's request. Sends nothing.
pub fn audit_network_refusal(request: &FredArchiveRequest, trust: PeerTrust) {
    audit_network_refusal_at(request, trust, &activity_path());
}

fn audit_network_refusal_at(request: &FredArchiveRequest, trust: PeerTrust, audit_path: &Path) {
    audit_refusal(request, trust, ArchiveOutcome::RefusedNetwork, audit_path);
}

fn refusal(reason: FredArchiveReason) -> FredArchiveOutcome {
    FredArchiveOutcome {
        ok: false,
        reason: Some(reason),
    }
}

fn result_frame(request: &FredArchiveRequest, outcome: FredArchiveOutcome) -> ServerMsg {
    ServerMsg::FredArchiveResult {
        request_id: request.request_id.clone(),
        op: request.op,
        ok: outcome.ok,
        reason: outcome.reason,
        message_id: valid_id(request),
    }
}

fn valid_id(request: &FredArchiveRequest) -> Option<String> {
    match &request.message_id {
        FredArchiveMessageId::Valid(id) => Some(id.clone()),
        FredArchiveMessageId::Invalid => None,
    }
}

/// One `refused` line; `append` warns, without the entry, if it cannot write.
fn audit_refusal(
    request: &FredArchiveRequest,
    trust: PeerTrust,
    outcome: ArchiveOutcome,
    audit_path: &Path,
) {
    let origin = match trust {
        PeerTrust::OperatorApp => ArchiveOrigin::App,
        PeerTrust::LocalOther => ArchiveOrigin::LocalOther,
        // A routed read carries exactly a TCP peer's policy.
        PeerTrust::Tcp | PeerTrust::Routed => ArchiveOrigin::Tcp,
        PeerTrust::Paired => ArchiveOrigin::Paired,
        PeerTrust::Satellite { .. } => ArchiveOrigin::Satellite,
    };
    fred_archive_audit::append(
        audit_path,
        &ArchiveAudit {
            action: ArchiveAction::Refused,
            outcome,
            message_id: valid_id(request),
            new_message_id: None,
            origin,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    use serde::de::DeserializeOwned;
    use serde::{Deserialize, Serialize};
    use serde_json::{json, Value};
    use std::sync::Arc;

    /// Each value has exactly this wire name, in both directions.
    fn assert_wire_names<T>(cases: &[(T, &str)])
    where
        T: Serialize + DeserializeOwned + Copy + PartialEq + std::fmt::Debug,
    {
        for &(value, name) in cases {
            assert_eq!(serde_json::to_value(value).unwrap(), json!(name));
            assert_eq!(serde_json::from_value::<T>(json!(name)).unwrap(), value);
        }
    }

    fn parse<T: DeserializeOwned>(value: Value) -> T {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn ops_have_snake_case_wire_names_and_tolerate_newer_ones() {
        use FredArchiveOp::*;
        assert_wire_names(&[(Archive, "archive"), (Undo, "undo"), (Unknown, "unknown")]);
        assert_eq!(parse::<FredArchiveOp>(json!("purge")), Unknown);
    }

    #[test]
    fn reasons_have_snake_case_wire_names_and_tolerate_newer_ones() {
        use FredArchiveReason::*;
        assert_wire_names(&[
            (NotOperatorApp, "not_operator_app"),
            (InvalidRequest, "invalid_request"),
            (NotInInbox, "not_in_inbox"),
            (NotMicrosoft, "not_microsoft"),
            (UndoNotAllowed, "undo_not_allowed"),
            (NeedsPermission, "needs_permission"),
            (AlreadyGone, "already_gone"),
            (Throttled, "throttled"),
            (ServerError, "server_error"),
            (Network, "network"),
            (SignInExpired, "sign_in_expired"),
            (InArchiveFolder, "in_archive_folder"),
            (Unconfirmed, "unconfirmed"),
            (Unknown, "unknown"),
        ]);
        assert_eq!(parse::<FredArchiveReason>(json!("quota_exceeded")), Unknown);
    }

    #[test]
    fn states_have_snake_case_wire_names_and_tolerate_newer_ones() {
        use FredArchiveState::*;
        assert_wire_names(&[
            (Pending, "pending"),
            (Archived, "archived"),
            (MovingBack, "moving_back"),
            (Unknown, "unknown"),
        ]);
        assert_eq!(parse::<FredArchiveState>(json!("shredded")), Unknown);
    }

    #[test]
    fn a_row_carries_only_the_message_id_and_state() {
        let row = FredArchiveRow {
            message_id: "AAMk-1".to_string(),
            state: FredArchiveState::MovingBack,
        };
        let wire = serde_json::to_value(&row).unwrap();

        assert_eq!(
            wire,
            json!({"message_id": "AAMk-1", "state": "moving_back"})
        );
        assert_eq!(parse::<FredArchiveRow>(wire), row);
    }

    #[test]
    fn a_non_empty_string_is_a_valid_message_id() {
        for id in ["a", "AAMkAGI2=_-/+"] {
            assert_eq!(
                parse::<FredArchiveMessageId>(json!(id)),
                FredArchiveMessageId::Valid(id.to_string())
            );
        }
    }

    #[test]
    fn the_message_id_limit_is_1024_bytes_not_characters() {
        // "é" is two bytes in UTF-8.
        for id in ["a".repeat(1024), "é".repeat(512)] {
            assert_eq!(
                parse::<FredArchiveMessageId>(json!(id)),
                FredArchiveMessageId::Valid(id)
            );
        }
        for id in ["a".repeat(1025), format!("{}a", "é".repeat(512))] {
            assert_eq!(
                parse::<FredArchiveMessageId>(json!(id)),
                FredArchiveMessageId::Invalid,
                "{} bytes",
                id.len()
            );
        }
    }

    #[test]
    fn a_malformed_message_id_is_invalid_rather_than_a_parse_error() {
        for bad in [
            json!(""),
            json!(null),
            json!(true),
            json!(0),
            json!(-7),
            json!(u64::MAX),
            json!(1.5),
            json!([]),
            json!(["AAMk-1", "AAMk-2"]),
            json!({}),
            json!({"id": {"nested": ["AAMk-1"]}}),
        ] {
            let parsed = serde_json::from_str::<FredArchiveMessageId>(&bad.to_string());
            assert_eq!(parsed.ok(), Some(FredArchiveMessageId::Invalid), "{bad}");
        }
    }

    #[test]
    fn a_message_id_defaults_to_invalid() {
        assert_eq!(
            FredArchiveMessageId::default(),
            FredArchiveMessageId::Invalid
        );
    }

    #[test]
    fn a_message_id_serializes_as_a_string_or_null() {
        let valid = FredArchiveMessageId::Valid("AAMk-1".to_string());
        assert_eq!(serde_json::to_value(valid).unwrap(), json!("AAMk-1"));
        assert_eq!(
            serde_json::to_value(FredArchiveMessageId::Invalid).unwrap(),
            Value::Null
        );
    }

    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    enum Tagged {
        Verb {
            #[serde(default)]
            message_id: FredArchiveMessageId,
            after: i64,
        },
    }

    #[test]
    fn a_bad_or_missing_message_id_does_not_spoil_the_enclosing_tagged_message() {
        let cases = [
            (
                Some(json!("AAMk-1")),
                FredArchiveMessageId::Valid("AAMk-1".into()),
            ),
            (None, FredArchiveMessageId::Invalid),
            (Some(json!(null)), FredArchiveMessageId::Invalid),
            (Some(json!(42)), FredArchiveMessageId::Invalid),
            (Some(json!(["AAMk-1"])), FredArchiveMessageId::Invalid),
            (Some(json!({"a": 1})), FredArchiveMessageId::Invalid),
            (Some(json!("x".repeat(1025))), FredArchiveMessageId::Invalid),
        ];
        for (sent, expected) in cases {
            let mut message = json!({"type": "verb", "after": 9});
            if let Some(id) = sent {
                message["message_id"] = id;
            }
            let parsed = serde_json::from_str::<Tagged>(&message.to_string());
            assert_eq!(
                parsed.ok(),
                Some(Tagged::Verb {
                    message_id: expected,
                    after: 9
                }),
                "{message}"
            );
        }
    }

    /// Answers each call with an outcome that identifies which method ran.
    struct StubService;

    #[async_trait::async_trait]
    impl FredArchiveService for StubService {
        async fn archive(&self, _message_id: &str, _committed_at_ms: i64) -> FredArchiveOutcome {
            FredArchiveOutcome {
                ok: true,
                reason: None,
            }
        }

        async fn undo(&self, _message_id: &str, _requested_at_ms: i64) -> FredArchiveOutcome {
            FredArchiveOutcome {
                ok: false,
                reason: Some(FredArchiveReason::UndoNotAllowed),
            }
        }
    }

    // One test on purpose: the installed service is process-global.
    #[tokio::test]
    async fn the_installed_service_is_the_one_handed_out_until_it_is_removed() {
        assert!(fred_archive_service().is_none(), "nothing installed yet");

        install_fred_archive_service(Some(Arc::new(StubService)));
        let service = fred_archive_service().expect("installed service");
        let archived = service.archive("AAMk-1", 1).await;
        assert!(archived.ok);
        assert_eq!(archived.reason, None);
        let undone = service.undo("AAMk-1", 2).await;
        assert!(!undone.ok);
        assert_eq!(undone.reason, Some(FredArchiveReason::UndoNotAllowed));

        install_fred_archive_service(None);
        assert!(fred_archive_service().is_none(), "removed");
    }

    // ── the request handler ─────────────────────────────────────────────────

    use std::path::PathBuf;
    use std::sync::Mutex;

    use tokio::sync::mpsc;

    use crate::ipc::devices::SatelliteAdmin;

    const OPS: [FredArchiveOp; 2] = [FredArchiveOp::Archive, FredArchiveOp::Undo];

    /// Records every call and answers each with `outcome`.
    struct FakeService {
        outcome: FredArchiveOutcome,
        calls: Mutex<Vec<(FredArchiveOp, String, i64)>>,
    }

    impl FakeService {
        fn answering(ok: bool, reason: Option<FredArchiveReason>) -> Arc<Self> {
            Arc::new(Self {
                outcome: FredArchiveOutcome { ok, reason },
                calls: Mutex::default(),
            })
        }

        fn record(&self, op: FredArchiveOp, id: &str, time_ms: i64) -> FredArchiveOutcome {
            self.calls
                .lock()
                .unwrap()
                .push((op, id.to_string(), time_ms));
            self.outcome
        }

        fn calls(&self) -> Vec<(FredArchiveOp, String, i64)> {
            self.calls.lock().unwrap().clone()
        }
    }

    #[async_trait::async_trait]
    impl FredArchiveService for FakeService {
        async fn archive(&self, message_id: &str, committed_at_ms: i64) -> FredArchiveOutcome {
            self.record(FredArchiveOp::Archive, message_id, committed_at_ms)
        }

        async fn undo(&self, message_id: &str, requested_at_ms: i64) -> FredArchiveOutcome {
            self.record(FredArchiveOp::Undo, message_id, requested_at_ms)
        }
    }

    fn request(op: FredArchiveOp, id: Option<&str>) -> FredArchiveRequest {
        FredArchiveRequest {
            op,
            request_id: "req-7".to_string(),
            message_id: id.map_or(FredArchiveMessageId::Invalid, |id| {
                FredArchiveMessageId::Valid(id.to_string())
            }),
            client_time_ms: 1_700_000_000_123,
        }
    }

    /// The `fred_archive_result` frame that should answer `request`.
    fn result_frame(
        request: &FredArchiveRequest,
        ok: bool,
        reason: Option<FredArchiveReason>,
    ) -> Value {
        let mut frame = json!({
            "type": "fred_archive_result",
            "request_id": request.request_id,
            "op": request.op,
            "ok": ok,
        });
        if let Some(reason) = reason {
            frame["reason"] = json!(reason);
        }
        if let FredArchiveMessageId::Valid(id) = &request.message_id {
            frame["message_id"] = json!(id);
        }
        frame
    }

    fn audit_lines(path: &Path) -> Vec<Value> {
        match std::fs::read_to_string(path) {
            Ok(text) => text
                .lines()
                .map(|l| serde_json::from_str(l).unwrap())
                .collect(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => panic!("unreadable audit log: {e}"),
        }
    }

    /// The single line at `path` records a refusal of `request`.
    fn assert_refusal_line(path: &Path, request: &FredArchiveRequest, outcome: &str, origin: &str) {
        let lines = audit_lines(path);
        assert_eq!(lines.len(), 1, "{lines:?}");
        let line = &lines[0];
        assert_eq!(line["action"], "refused", "{line}");
        assert_eq!(line["outcome"], outcome, "{line}");
        assert_eq!(line["origin"], origin, "{line}");
        match &request.message_id {
            FredArchiveMessageId::Valid(id) => assert_eq!(line["message_id"], *id, "{line}"),
            FredArchiveMessageId::Invalid => assert!(line.get("message_id").is_none(), "{line}"),
        }
    }

    fn temp_log() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("activity.jsonl");
        (dir, log)
    }

    /// Run one request and collect every frame sent until the handler lets go
    /// of the reply channel.
    async fn run(
        request: FredArchiveRequest,
        trust: PeerTrust,
        answer_check: Option<Result<(), String>>,
        log: &Path,
        service: Option<Arc<FakeService>>,
    ) -> Vec<Value> {
        let (tx, mut rx) = mpsc::unbounded_channel::<ServerMsg>();
        let service = service.map(|s| s as Arc<dyn FredArchiveService>);
        handle_with(request, trust, answer_check, tx, log, service);
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let mut frames = Vec::new();
            while let Some(msg) = rx.recv().await {
                frames.push(serde_json::to_value(msg).unwrap());
            }
            frames
        })
        .await
        .expect("the reply channel closes once the request is answered")
    }

    /// `request` is refused: one reply, one audit line, service untouched.
    async fn assert_refused(
        request: FredArchiveRequest,
        trust: PeerTrust,
        answer_check: Option<Result<(), String>>,
        service_ready: bool,
        (reason, outcome, origin): (FredArchiveReason, &str, &str),
    ) {
        let (_dir, log) = temp_log();
        let service = FakeService::answering(true, None);
        let context = format!("{request:?} from {trust:?}, check {answer_check:?}");

        let frames = run(
            request.clone(),
            trust,
            answer_check,
            &log,
            service_ready.then(|| service.clone()),
        )
        .await;

        assert_eq!(
            frames,
            [result_frame(&request, false, Some(reason))],
            "{context}"
        );
        assert_refusal_line(&log, &request, outcome, origin);
        assert_eq!(service.calls(), [], "{context}");
    }

    /// Every peer kind that is not the operator app, with its audit origin.
    fn untrusted_peers() -> [(PeerTrust, &'static str); 5] {
        [
            (PeerTrust::LocalOther, "local_other"),
            (PeerTrust::Tcp, "tcp"),
            (PeerTrust::Paired, "paired"),
            (
                PeerTrust::Satellite {
                    admin: SatelliteAdmin::Full,
                },
                "satellite",
            ),
            (PeerTrust::Routed, "tcp"),
        ]
    }

    const NOT_APP: (FredArchiveReason, &str) =
        (FredArchiveReason::NotOperatorApp, "not_operator_app");

    #[tokio::test]
    async fn only_the_operator_app_may_archive_or_undo() {
        for (trust, origin) in untrusted_peers() {
            for op in OPS {
                assert_refused(
                    request(op, Some("AAMk-1")),
                    trust,
                    Some(Ok(())),
                    true,
                    (NOT_APP.0, NOT_APP.1, origin),
                )
                .await;
            }
        }
    }

    #[tokio::test]
    async fn the_operator_app_is_refused_unless_its_answer_check_passed() {
        for check in [None, Some(Err("stale".to_string()))] {
            for op in OPS {
                assert_refused(
                    request(op, Some("AAMk-1")),
                    PeerTrust::OperatorApp,
                    check.clone(),
                    true,
                    (NOT_APP.0, NOT_APP.1, "app"),
                )
                .await;
            }
        }
    }

    #[tokio::test]
    async fn who_is_asking_is_checked_before_what_they_ask_or_whether_it_can_be_done() {
        for bad in [
            request(FredArchiveOp::Archive, None),
            request(FredArchiveOp::Unknown, Some("AAMk-1")),
        ] {
            assert_refused(
                bad,
                PeerTrust::Tcp,
                None,
                false,
                (NOT_APP.0, NOT_APP.1, "tcp"),
            )
            .await;
        }
    }

    #[tokio::test]
    async fn a_malformed_message_id_is_an_invalid_request_and_is_never_echoed() {
        for op in [
            FredArchiveOp::Archive,
            FredArchiveOp::Undo,
            FredArchiveOp::Unknown,
        ] {
            for service_ready in [true, false] {
                assert_refused(
                    request(op, None),
                    PeerTrust::OperatorApp,
                    Some(Ok(())),
                    service_ready,
                    (FredArchiveReason::InvalidRequest, "malformed_id", "app"),
                )
                .await;
            }
        }
    }

    #[tokio::test]
    async fn an_unknown_operation_is_an_invalid_request() {
        for service_ready in [true, false] {
            assert_refused(
                request(FredArchiveOp::Unknown, Some("AAMk-1")),
                PeerTrust::OperatorApp,
                Some(Ok(())),
                service_ready,
                (FredArchiveReason::InvalidRequest, "unknown_request", "app"),
            )
            .await;
        }
    }

    #[tokio::test]
    async fn without_an_archive_service_a_good_request_needs_permission() {
        for op in OPS {
            assert_refused(
                request(op, Some("AAMk-1")),
                PeerTrust::OperatorApp,
                Some(Ok(())),
                false,
                (FredArchiveReason::NeedsPermission, "not_ready", "app"),
            )
            .await;
        }
    }

    // The service audits what it is given, so the handler must not.
    #[tokio::test]
    async fn an_accepted_request_goes_to_the_service_and_its_outcome_is_sent_back() {
        let outcomes = [
            (true, None),
            (false, Some(FredArchiveReason::UndoNotAllowed)),
            (false, Some(FredArchiveReason::Throttled)),
        ];
        for op in OPS {
            for (ok, reason) in outcomes {
                let (_dir, log) = temp_log();
                let service = FakeService::answering(ok, reason);
                let asked = request(op, Some("work:AAMk-1"));

                let frames = run(
                    asked.clone(),
                    PeerTrust::OperatorApp,
                    Some(Ok(())),
                    &log,
                    Some(service.clone()),
                )
                .await;

                assert_eq!(frames, [result_frame(&asked, ok, reason)]);
                assert_eq!(
                    service.calls(),
                    [(op, "work:AAMk-1".to_string(), 1_700_000_000_123)]
                );
                assert_eq!(audit_lines(&log), Vec::<Value>::new());
            }
        }
    }

    #[test]
    fn a_network_refusal_is_audited_once_with_who_asked() {
        for (trust, origin) in untrusted_peers() {
            for id in [Some("AAMk-1"), None] {
                let (_dir, log) = temp_log();
                let asked = request(FredArchiveOp::Archive, id);

                audit_network_refusal_at(&asked, trust, &log);

                assert_refusal_line(&log, &asked, "refused_network", origin);
            }
        }
    }

    #[tokio::test]
    async fn the_not_operator_app_reply_is_the_one_the_handler_sends() {
        for op in OPS {
            for id in [Some("AAMk-1"), None] {
                let asked = request(op, id);
                let expected = result_frame(&asked, false, Some(FredArchiveReason::NotOperatorApp));

                let built = serde_json::to_value(not_operator_app_result(&asked)).unwrap();
                assert_eq!(built, expected);

                let (_dir, log) = temp_log();
                let sent = run(asked, PeerTrust::LocalOther, None, &log, None).await;
                assert_eq!(sent, [expected]);
            }
        }
    }
}
