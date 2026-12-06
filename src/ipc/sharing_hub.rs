//! The Mac app's side of device sharing: the three verbs, the state frame, and
//! the push of that frame to operator apps. Decisions are
//! `device_sharing::device_access`; state lives in `SensitiveTags`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::mpsc;
use tracing::warn;

use super::device_sharing::{
    write_private_atomic, AccessWire, ActionWire, AvailableWire, Blocker, BlockerCode,
    DeviceSharingStateWire, HealthWire, MarkWire, SessionSharingWire, SharedKind, SharingAction,
    SharingAuditEvent,
};
use super::devices::Egress;
use super::peer::{is_builtin_focus, PeerTrust, SensitiveTags, SharingError};
use super::protocol::{ClientMsg, FocusMeta, ServerMsg};
use super::session_manager::SessionManager;
use super::uplink::UplinkRelay;

type LocalTx = mpsc::UnboundedSender<ServerMsg>;

/// The least time between two pushes of the state frame.
const PUSH_MIN_GAP: Duration = Duration::from_millis(500);
/// How often the state is looked at when nothing signalled a change (the
/// focus list, the uplink and the acceptances change without a signal here).
const PUSH_POLL: Duration = Duration::from_secs(1);

pub struct SharingHub {
    sensitive: SensitiveTags,
    session_mgr: Arc<Mutex<SessionManager>>,
    config_path: Mutex<Option<PathBuf>>,
    followers: Mutex<HashMap<String, LocalTx>>,
}

impl SharingHub {
    pub fn new(sensitive: SensitiveTags, session_mgr: Arc<Mutex<SessionManager>>) -> Arc<Self> {
        Arc::new(Self {
            sensitive,
            session_mgr,
            config_path: Mutex::new(None),
            followers: Mutex::new(HashMap::new()),
        })
    }

    /// The `config.toml` the daemon loaded: where `device_sharing_set` writes.
    pub fn set_config_path(&self, path: PathBuf) {
        *self.config_path.lock().unwrap() = Some(path);
    }

    /// Push `device_sharing_state` to every operator app that asked for it,
    /// when it changed, at most every [`PUSH_MIN_GAP`].
    pub fn spawn_pusher(
        self: &Arc<Self>,
        relay: impl Fn() -> Option<Arc<UplinkRelay>> + Send + 'static,
    ) {
        let hub = Arc::clone(self);
        let mut changes = hub.sensitive.subscribe_changes();
        tokio::spawn(async move {
            let mut last: Option<DeviceSharingStateWire> = None;
            loop {
                tokio::select! {
                    r = changes.changed() => { if r.is_err() { break; } }
                    _ = tokio::time::sleep(PUSH_POLL) => {}
                }
                if hub.followers.lock().unwrap().is_empty() {
                    last = None;
                    continue;
                }
                let state = hub.state(relay().as_deref());
                if last.as_ref() != Some(&state) {
                    let frame = ServerMsg::DeviceSharingState {
                        state: state.clone(),
                    };
                    hub.followers
                        .lock()
                        .unwrap()
                        .retain(|_, tx| tx.send(frame.clone()).is_ok());
                    last = Some(state);
                }
                tokio::time::sleep(PUSH_MIN_GAP).await;
            }
        });
    }

    /// The reply to a sharing verb, or `None` for any other message.
    /// `answer_check` is the nonce check of an operator-app frame.
    pub fn reply(
        &self,
        msg: &ClientMsg,
        trust: PeerTrust,
        answer_check: Option<Result<(), String>>,
        relay: Option<&Arc<UplinkRelay>>,
        conn_key: &str,
        tx: &LocalTx,
    ) -> Option<ServerMsg> {
        let request_id = match msg {
            ClientMsg::DeviceSharingGet { .. } => String::new(),
            ClientMsg::DeviceSharingSet { request_id, .. }
            | ClientMsg::SessionSharingSet { request_id, .. } => request_id.clone(),
            _ => return None,
        };
        if trust.is_network() {
            return None;
        }
        let gesture = match msg {
            ClientMsg::DeviceSharingSet { gesture, .. }
            | ClientMsg::SessionSharingSet { gesture, .. } => *gesture,
            _ => None,
        };
        let tag = match msg {
            ClientMsg::SessionSharingSet { tag, .. } => Some(tag.as_str()),
            _ => None,
        };
        let result = |code: Option<&str>| ServerMsg::DeviceSharingResult {
            request_id: request_id.clone(),
            ok: code.is_none(),
            code: code.map(str::to_string),
        };
        let refuse = |code: &str| {
            self.sensitive
                .audit_sharing(SharingAuditEvent::ShareRefused {
                    tag: tag.map(|t| self.sensitive.audit_id(t)),
                    code: code.to_string(),
                    gesture,
                });
            Some(result(Some(code)))
        };
        if trust != PeerTrust::OperatorApp || !matches!(answer_check, Some(Ok(()))) {
            warn!(
                ?trust,
                "a device sharing verb was refused: not the verified operator app"
            );
            return refuse("not_operator_app");
        }
        match msg {
            ClientMsg::DeviceSharingGet { .. } => {
                self.followers
                    .lock()
                    .unwrap()
                    .insert(conn_key.to_string(), tx.clone());
                Some(ServerMsg::DeviceSharingState {
                    state: self.state(relay.map(|r| &**r)),
                })
            }
            ClientMsg::DeviceSharingSet {
                share_sessions_with_devices: share,
                also_share_remote_shell_sessions: also,
                ..
            } => {
                self.followers
                    .lock()
                    .unwrap()
                    .insert(conn_key.to_string(), tx.clone());
                let now = self.sensitive.sharing_setting();
                let loosens = (*share && !now.share_sessions_with_devices)
                    || (*also && !now.also_share_remote_shell_sessions);
                if loosens {
                    if gesture.is_none() {
                        return refuse("gesture_required");
                    }
                    if let Some(code) = Self::unavailable(relay) {
                        return refuse(code);
                    }
                }
                let saved = self.write_config(*share, *also);
                if let (true, Err(code)) = (loosens, saved) {
                    // A loosening that cannot be remembered is not made.
                    return refuse(code);
                }
                self.sensitive.apply_setting(*share, *also);
                self.sensitive
                    .audit_sharing(SharingAuditEvent::SettingChanged {
                        share_sessions_with_devices: *share,
                        also_share_remote_shell_sessions: *also,
                        also_share_unreasoned_marks: self
                            .sensitive
                            .sharing_setting()
                            .also_share_unreasoned_marks,
                        gesture,
                        via: "app",
                    });
                Some(result(saved.err()))
            }
            ClientMsg::SessionSharingSet { tag, action, .. } => {
                self.followers
                    .lock()
                    .unwrap()
                    .insert(conn_key.to_string(), tx.clone());
                let Some(meta) = self.focus(tag) else {
                    return refuse("unknown_focus");
                };
                match action {
                    SharingAction::Keep => {
                        let saved = self.sensitive.keep_session(tag);
                        self.sensitive
                            .audit_sharing(SharingAuditEvent::SessionKept {
                                tag: self.sensitive.audit_id(tag),
                            });
                        Some(result(saved.is_err().then_some("not_saved")))
                    }
                    SharingAction::Share => {
                        if gesture.is_none() {
                            return refuse("gesture_required");
                        }
                        if let Some(code) = Self::unavailable(relay) {
                            return refuse(code);
                        }
                        let row = self.session_row(&meta, relay.map(|r| &**r));
                        if row.action != ActionWire::Share {
                            // Already open, or held for a reason Share cannot undo.
                            return if row.access != AccessWire::MacOnly {
                                Some(result(None))
                            } else {
                                refuse("not_overridable")
                            };
                        }
                        match self.sensitive.share_session(tag, &meta.agent_name) {
                            Ok(overridden) => {
                                self.sensitive
                                    .audit_sharing(SharingAuditEvent::SessionShared {
                                        tag: self.sensitive.audit_id(tag),
                                        overridden,
                                        gesture,
                                    });
                                Some(result(None))
                            }
                            Err(SharingError::NotOverridable) => refuse("not_overridable"),
                            Err(SharingError::NotSaved) => refuse("not_saved"),
                        }
                    }
                }
            }
            _ => None,
        }
    }

    /// Why a loosening cannot be made on this daemon right now.
    fn unavailable(relay: Option<&Arc<UplinkRelay>>) -> Option<&'static str> {
        match relay.and_then(|r| r.uplink_facts()) {
            None => Some("no_uplink"),
            Some(f) if f.egress == Egress::Work => Some("work_egress"),
            Some(_) => None,
        }
    }

    fn focus(&self, tag: &str) -> Option<FocusMeta> {
        self.session_mgr
            .lock()
            .unwrap()
            .focus_registry()
            .into_iter()
            .find(|f| f.tag == tag)
    }

    /// Write the two verb-switched keys to the config the daemon loaded,
    /// keeping everything else in the file. Err is a `device_sharing_result`
    /// code.
    fn write_config(&self, share: bool, also: bool) -> Result<(), &'static str> {
        let path = self
            .config_path
            .lock()
            .unwrap()
            .clone()
            .ok_or("sharing_unavailable")?;
        write_config_keys(&path, share, also).map_err(|e| {
            warn!(path = %path.display(), "device sharing: config not written: {e}");
            "not_saved"
        })
    }

    /// The state frame: every focus the sidebar shows except built-ins.
    pub fn state(&self, relay: Option<&UplinkRelay>) -> DeviceSharingStateWire {
        let focuses = self.session_mgr.lock().unwrap().focus_registry();
        let (registry_unreadable, choices_unreadable, save_failed) =
            self.sensitive.sharing_health();
        let facts = relay.and_then(|r| r.uplink_facts());
        let available = match &facts {
            None => AvailableWire::NoUplink,
            Some(f) if f.egress == Egress::Work => AvailableWire::WorkEgress,
            Some(_) => AvailableWire::Yes,
        };
        let health = if registry_unreadable {
            HealthWire::SensitiveListUnreadable
        } else if choices_unreadable {
            HealthWire::SharingChoicesUnreadable
        } else if save_failed {
            HealthWire::NotSaved
        } else {
            HealthWire::Ok
        };
        let mut sessions: Vec<SessionSharingWire> = focuses
            .iter()
            .filter(|f| !is_builtin_focus(&f.tag, &f.agent_name))
            .map(|f| self.session_row(f, relay))
            .collect();
        sessions.sort_by(|a, b| a.tag.cmp(&b.tag));
        DeviceSharingStateWire {
            setting: self.sensitive.sharing_setting(),
            available,
            health,
            uplink_connected: relay.is_some_and(|r| r.is_up()),
            sessions,
        }
    }

    fn session_row(&self, meta: &FocusMeta, relay: Option<&UplinkRelay>) -> SessionSharingWire {
        let view = self.sensitive.sharing_view(&meta.tag, &meta.agent_name);
        let facts = relay.and_then(|r| r.uplink_facts());
        let mut blockers: Vec<Blocker> = view.access.blockers.clone();
        if let Some(f) = &facts {
            if f.egress == Egress::Work {
                blockers.push(Blocker::bare(BlockerCode::WorkEgress));
            } else {
                if !f.share_transcripts {
                    blockers.push(Blocker::bare(BlockerCode::HostNotSharing));
                }
                let mut phi = f.phi.clone();
                phi.refresh(std::slice::from_ref(meta));
                if let Some(repo) = phi.protected_repo(meta) {
                    blockers.push(Blocker::protected_repo(repo));
                }
            }
        }
        let withheld = view.access.withheld || !blockers.is_empty();
        let open = !withheld;
        let mut send_blockers = Vec::new();
        let access = if withheld {
            AccessWire::MacOnly
        } else {
            if !relay.is_some_and(|r| r.any_device_accepted()) {
                send_blockers.push("no_device_accepted".to_string());
            }
            if !relay.is_none_or(|r| r.device_gate(&meta.tag)) {
                send_blockers.push("focus_switch_off".to_string());
            }
            if send_blockers.is_empty() {
                AccessWire::Send
            } else {
                AccessWire::Read
            }
        };
        let action = if open {
            ActionWire::Keep
        } else if blockers.iter().all(Blocker::shareable) {
            ActionWire::Share
        } else {
            ActionWire::None
        };
        let mut marks: Vec<MarkWire> = Vec::new();
        for r in &view.reasons {
            let wire = MarkWire::from_reason(r);
            match marks.iter_mut().find(|m| m.code == wire.code) {
                Some(slot) => *slot = wire,
                None => marks.push(wire),
            }
        }
        let shared = if open {
            view.access.shared
        } else {
            SharedKind::None
        };
        SessionSharingWire {
            tag: meta.tag.clone(),
            access,
            shared,
            shared_at: (shared == SharedKind::ByYou)
                .then_some(view.shared_at)
                .flatten(),
            kept_at: view.kept_at,
            action,
            blockers,
            marks,
            send_blockers: if open { send_blockers } else { Vec::new() },
        }
    }
}

/// Set the two verb keys under `[device_sharing]`, keeping the rest of the
/// file (comments included), as an atomic 0600 write.
pub fn write_config_keys(path: &Path, share: bool, also: bool) -> std::io::Result<()> {
    use toml_edit::{value, DocumentMut, Item, Table};
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let mut doc: DocumentMut = text
        .parse()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let table = doc
        .as_table_mut()
        .entry("device_sharing")
        .or_insert_with(|| Item::Table(Table::new()))
        .as_table_mut()
        .ok_or_else(|| std::io::Error::other("device_sharing is not a table"))?;
    table["share_sessions_with_devices"] = value(share);
    table["also_share_remote_shell_sessions"] = value(also);
    write_private_atomic(path, doc.to_string().as_bytes())
}

#[cfg(test)]
#[path = "sharing_hub_tests.rs"]
pub(crate) mod tests;
