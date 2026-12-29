//! Perri's **auto mode** (`docs/perri-auto-mode.md`): a standing, revocable
//! permission, one per Mac and off by default, to post her recommendation
//! without a person answering each PR.
//!
//! - [`policy`] and [`text`]: the rules, pure.
//! - [`store`]: the permission itself, its transitions and its file.
//! - [`audit`]: the append-only record of what it did.
//! - [`github`]: the one live read the rules need.
//! - [`runner`]: [`PerriAuto`], the service: it considers each new decision,
//!   follows the engine's outcomes, trips, lapses and tells followers.
//! - [`card`]: the closed-vocabulary status a device may see.
//!
//! Nothing here posts. A post is job 1's engine, through `answer_auto`, which
//! asks [`PerriAuto`] (its `AutoGate`) immediately before each POST.

pub mod audit;
pub mod card;
pub mod cli;
pub mod github;
pub mod policy;
pub mod runner;
pub mod store;
pub mod text;

pub use audit::{AuditEvent, AuditRow};
pub use card::AutoCard;
pub use runner::{PerriAuto, PerriAutoDeps};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::data::perri_decisions::wire_enum;

/// The version of the rules that say what may post. Bump it whenever they
/// change: a permission given under another version lapses, and must be given
/// again at the Mac.
pub const AUTO_RULES_VERSION: u32 = 1;

/// The bytes a scope digest is over.
pub fn scope_bytes(rules_version: u32) -> Vec<u8> {
    format!("nostromo-perri-auto-scope/2\n{rules_version}\n").into_bytes()
}

/// What a person agrees to when turning auto mode on, as a digest: base64url
/// (no padding) of SHA-256 of [`scope_bytes`]. 43 characters.
pub fn scope_digest(rules_version: u32) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(Sha256::digest(scope_bytes(rules_version)))
}

/// The wall clock auto mode reads. A test's runs on tokio's paused time.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> i64;
}

/// The machine's own.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        chrono::Utc::now().timestamp_millis()
    }
}

wire_enum!(
    /// Where the permission stands.
    AutoStatus {
        Off => "off",
        On => "on",
        /// Still posting; a person must keep it on before `lapses_at`.
        ReconfirmDue => "reconfirm_due",
        /// It turned itself off (`trip` says why).
        Tripped => "tripped",
        /// It ended without a person's word (`lapse` says why).
        Lapsed => "lapsed",
        /// It cannot be turned on here (`why_unavailable`).
        Unavailable => "unavailable",
    }
);

impl AutoStatus {
    /// Does it post?
    pub fn is_armed(self) -> bool {
        matches!(self, AutoStatus::On | AutoStatus::ReconfirmDue)
    }
}

wire_enum!(
    /// Why auto mode cannot be turned on here.
    Unavailable { PerriDisabled => "perri_disabled", NoLogin => "no_login" }
);

wire_enum!(
    /// Why auto mode turned itself off.
    Trip {
        GithubRefused => "github_refused",
        GithubRateLimited => "github_rate_limited",
        OutcomeUnknown => "outcome_unknown",
        RepeatedFailures => "repeated_failures",
    }
);

wire_enum!(
    /// Why the permission lapsed.
    Lapse {
        NotReconfirmed => "not_reconfirmed",
        IdentityChanged => "identity_changed",
        RulesChanged => "rules_changed",
    }
);

wire_enum!(
    /// What kind of hand turned it on or off.
    ByKind {
        Mac => "mac",
        Device => "device",
        /// A local process: `nostromo perri auto off`.
        Local => "local",
        Trip => "trip",
        Lapse => "lapse",
    }
);

wire_enum!(
    /// This Mac's uplink egress. `standalone` has no uplink and counts as
    /// personal.
    HostEgress { Personal => "personal", Work => "work", Standalone => "standalone" }
);

wire_enum!(
    /// Whether an accepted Act iPhone or iPad could turn it on or keep it on
    /// here now, and if not why not.
    DeviceArm {
        Allowed => "allowed",
        /// A work-egress Mac, or one no device's verb reaches.
        AtMacOnly => "at_mac_only",
        /// "Perri from devices" is off.
        SwitchedOff => "switched_off",
        /// Perri is not set up here.
        PerriOff => "perri_off",
        /// These rules were never agreed to at this Mac.
        NotConfiguredAtMac => "not_configured_at_mac",
        Unavailable => "unavailable",
    }
);

wire_enum!(
    /// Why a `perri_auto_set` changed nothing.
    AutoSetError {
        NotOperatorApp => "not_operator_app",
        ScopeChanged => "scope_changed",
        /// It cannot be turned on here now, or there is nothing to keep on.
        Unavailable => "unavailable",
        SaveFailed => "save_failed",
    }
);

wire_enum!(
    /// What a signed `device_act_perri_auto` asks for.
    AutoOp { Arm => "arm", Reconfirm => "reconfirm" }
);

/// Who turned it on or off.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct By {
    pub kind: ByKind,
    /// The Mac's or the device's name; empty for a trip or a lapse, and always
    /// empty on a work-egress Mac's card.
    pub name: String,
}

impl HostEgress {
    /// By this Mac's uplink; `None` when it has none.
    pub fn of_uplink(egress: Option<crate::ipc::devices::Egress>) -> HostEgress {
        match egress {
            None => HostEgress::Standalone,
            Some(crate::ipc::devices::Egress::Personal) => HostEgress::Personal,
            // The stricter reading of anything else.
            Some(_) => HostEgress::Work,
        }
    }
}

impl By {
    pub fn mac(name: &str) -> By {
        By::new(ByKind::Mac, name)
    }

    pub fn device(name: &str) -> By {
        By::new(ByKind::Device, name)
    }

    pub fn local(name: &str) -> By {
        By::new(ByKind::Local, name)
    }

    fn new(kind: ByKind, name: &str) -> By {
        By {
            kind,
            name: name.to_string(),
        }
    }
}

/// Auto mode on this Mac, in full. **Local only**: the operator app and local
/// peers are sent it, no network peer ever is. The grant id is not in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoState {
    pub state: AutoStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why_unavailable: Option<Unavailable>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trip: Option<Trip>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lapse: Option<Lapse>,
    /// The latest arming, kept after it ended.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub armed_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_at_ms: Option<i64>,
    /// While it is on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconfirm_due_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lapses_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub armed_by: Option<By>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_by: Option<By>,
    #[serde(default)]
    pub posts_since_armed: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_post_at_ms: Option<i64>,
    pub rules_version: u32,
    pub scope_digest: String,
    /// This rules version was turned on at this Mac once.
    #[serde(default)]
    pub configured_at_mac: bool,
    /// The token's GitHub login; empty until GitHub said.
    #[serde(default)]
    pub account: String,
    pub host_egress: HostEgress,
    pub device_arm: DeviceArm,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scope_digest_is_43_characters_and_differs_by_rules_version() {
        let v1 = scope_digest(1);
        assert_eq!(v1.len(), 43);
        assert!(crate::approvals::device::is_b64url(&v1, 43));
        assert_ne!(v1, scope_digest(2));
        assert_eq!(scope_bytes(1), b"nostromo-perri-auto-scope/2\n1\n");
    }

    #[test]
    fn an_unknown_word_decodes_as_unknown_and_is_never_armed() {
        let s: AutoStatus = serde_json::from_str("\"paused\"").unwrap();
        assert_eq!(s, AutoStatus::Unknown);
        assert!(!s.is_armed());
        assert!(AutoStatus::On.is_armed() && AutoStatus::ReconfirmDue.is_armed());
        assert_eq!(AutoStatus::ALL.iter().filter(|s| s.is_armed()).count(), 2);
    }

    #[test]
    fn a_by_with_an_extra_field_is_not_a_by() {
        let ok = r#"{"kind":"mac","name":""}"#;
        assert!(serde_json::from_str::<By>(ok).is_ok());
        let extra = r#"{"kind":"mac","name":"","note":"x"}"#;
        assert!(serde_json::from_str::<By>(extra).is_err());
    }
}
