//! May a paired device read this session's conversation? The one decision
//! both paths use: a satellite's `Forwarder` for a routed attach, and the
//! primary for a session it hosts itself.
//!
//! The verbs that read a conversation are `SessionAttach`,
//! `ActivitySnapshotRequest` and `SessionModelGet` ([`conversation_read_tag`]).
//! In order:
//!
//! 1. An opaque id is mapped back to the tag it stands for, to decide and to
//!    say why. It is never attached: the read is refused whatever the tag's
//!    state, naming only the id that was sent (a held session is published
//!    under its id; an id this registry never issued is an unknown tag).
//! 2. On a satellite only, what its `[uplink]` table adds: a focus the
//!    registry does not hold or one in a protected repo (`phi_repos` minus
//!    `phi_repos_exempt`) is refused with no reason, and a host with
//!    `share_transcripts = false` with `host_not_sharing`. The primary applies
//!    neither (operator decision, 2026-12-06: no protected repos on Tokyo).
//! 3. A built-in focus, by its tag or by the agent its session really runs
//!    (all seven tags; Mother and Perri too), is refused with no reason. Their
//!    dedicated tabs' frames are not reads and still flow (`tab_data_flows`).
//! 4. The sharing rule (`device_access` on the devices view): a held session
//!    is refused with its reason. A host with no Share surface (the primary)
//!    never calls a reason shareable.

use crate::ipc::device_sharing::KeptWire;
use crate::ipc::peer::{is_builtin_focus, SensitiveTags};
use crate::ipc::protocol::{AttachRefusal, ClientMsg, ServerMsg};
use crate::ipc::uplink::PhiScope;

/// The host serving the read, and what it adds to the rule.
#[derive(Clone, Copy)]
pub enum ReadHost<'a> {
    /// The primary, for a session it hosts itself: no protected repos, no
    /// `share_transcripts`, and no Keep or Share.
    Primary,
    /// A personal satellite's `Forwarder`, with its `[uplink]` settings.
    Satellite {
        phi: &'a PhiScope,
        share_transcripts: bool,
    },
}

/// A read refused: the reason a device may be told, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadRefusal {
    pub kept: Option<KeptWire>,
}

impl ReadRefusal {
    /// The typed refusal of an attach of `requested` (the tag or id the device
    /// sent), from `host` (`None`: the daemon's own session).
    pub fn frame(self, requested: &str, host: Option<String>) -> ServerMsg {
        ServerMsg::SessionAttachRefused {
            tag: requested.to_string(),
            host,
            reason: AttachRefusal::StaysOnHost,
            kept: self.kept,
        }
    }
}

/// The tag a conversation read names, or `None` for any other message.
pub fn conversation_read_tag(msg: &ClientMsg) -> Option<&str> {
    match msg {
        ClientMsg::SessionAttach { tag, .. }
        | ClientMsg::ActivitySnapshotRequest { tag, .. }
        | ClientMsg::SessionModelGet { tag, .. } => Some(tag),
        _ => None,
    }
}

/// May a paired device read the conversation of `requested` on this host?
/// `Ok` with the tag to serve, or the refusal. `devices` is the registry's
/// devices view; `agent_of` names the agent a tag's session runs. See the
/// module doc for the order.
pub fn device_read_decision(
    devices: &SensitiveTags,
    host: ReadHost<'_>,
    agent_of: &dyn Fn(&str) -> Option<String>,
    requested: &str,
) -> Result<String, ReadRefusal> {
    let mapped = devices.tag_for_opaque(requested);
    let by_id = mapped.is_some();
    let tag = mapped.unwrap_or_else(|| requested.to_string());
    let refused = |kept| Err(ReadRefusal { kept });
    let has_share = match host {
        ReadHost::Primary => false,
        ReadHost::Satellite {
            phi,
            share_transcripts,
        } => {
            if !phi.tag_is_shareable(&tag) {
                return refused(None);
            }
            if !share_transcripts {
                return refused(Some(KeptWire {
                    reason: "host_not_sharing".to_string(),
                    shareable: false,
                }));
            }
            true
        }
    };
    let agent = agent_of(&tag).unwrap_or_default();
    if is_builtin_focus(&tag, &agent) {
        return refused(None);
    }
    let access = devices.device_access(&tag, &agent);
    if access.withheld || by_id {
        let kept = access.kept_wire().map(|k| KeptWire {
            shareable: k.shareable && has_share,
            ..k
        });
        return refused(kept);
    }
    Ok(tag)
}
