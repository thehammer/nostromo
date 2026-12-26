//! Archiving mail on the local wire: the types the archive verbs carry, and
//! the service that carries them out.
//!
//! Nothing here holds mail content, only message ids and closed words.

use std::sync::{Arc, RwLock};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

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

/// How a request ended. A duplicate archive is `ok` with no reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FredArchiveOutcome {
    pub ok: bool,
    pub reason: Option<FredArchiveReason>,
}

/// Moves mail to the Archive folder and back.
///
/// The service audits every request it is given, whatever the outcome.
/// `message_id` is the id shown in the pane, including its account label in
/// merged mode. Each method returns the final outcome.
#[async_trait::async_trait]
pub trait FredArchiveService: Send + Sync {
    async fn archive(&self, message_id: &str, committed_at_ms: i64) -> FredArchiveOutcome;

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
}
