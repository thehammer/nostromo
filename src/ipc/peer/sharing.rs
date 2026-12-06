//! The sharing half of [`SensitiveTags`]: the setting, the operator's per-tag
//! Share and Keep, their file and sentinel, and the one-time back-fill of
//! reasons. The decisions themselves are `device_sharing::device_access`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use tracing::warn;

use super::{is_builtin_focus, Registered, SensitiveTags, SharingError};
use crate::ipc::device_sharing::{
    load_choices, write_private_atomic, BackfillRecord, BlockerCode, DeviceAccess, Evidence,
    EvidenceScanner, MarkCode, MarkReason, SharingAuditEvent, SharingSetting,
};
#[cfg(test)]
use crate::ipc::peer::RegistryWriter;
use crate::terminal::audit::AuditLog;

/// One tag's sharing facts for the state frame.
pub struct SharingView {
    pub access: DeviceAccess,
    pub reasons: Vec<MarkReason>,
    pub shared_at: Option<DateTime<Utc>>,
    pub kept_at: Option<DateTime<Utc>>,
}

impl SensitiveTags {
    /// Load the sharing setting, the choices file and the audit. Call once at
    /// start, before the uplink and before anything is cloned out to a task
    /// that answers a device. An unreadable file, or a present
    /// `session-sharing.dirty` sentinel, withholds every session from devices.
    pub fn configure_sharing(&self, setting: SharingSetting, path: PathBuf, audit: Arc<AuditLog>) {
        let mut g = self.inner.write().unwrap();
        let sentinel = sentinel_beside(&path);
        let loaded = load_choices(&path);
        let dirty = sentinel.exists();
        g.sharing.setting = setting;
        g.sharing.audit = Some(audit);
        g.sharing.path = Some(path.clone());
        match loaded {
            Ok(Some(c)) => g.sharing.choices = c,
            Ok(None) => {}
            Err(e) => {
                warn!(path = %path.display(), "session-sharing.json unreadable ({e}); no session is shared with devices");
                g.sharing.unreadable = true;
            }
        }
        if dirty {
            warn!("session-sharing.dirty present: a keep may have been lost; no session is shared with devices");
            g.sharing.unreadable = true;
        }
        if g.sharing.unreadable {
            Self::audit_locked(&g, SharingAuditEvent::SharingChoicesUnreadable {});
            drop(g);
            self.bump_changes();
            return;
        }
        let last = g.sharing.choices.last_setting.unwrap_or_default();
        if last != setting {
            Self::audit_locked(
                &g,
                SharingAuditEvent::SettingChanged {
                    share_sessions_with_devices: setting.share_sessions_with_devices,
                    also_share_remote_shell_sessions: setting.also_share_remote_shell_sessions,
                    also_share_unreasoned_marks: setting.also_share_unreasoned_marks,
                    gesture: None,
                    via: "config",
                },
            );
        }
        if g.sharing.choices.last_setting != Some(setting) {
            g.sharing.choices.last_setting = Some(setting);
            self.save_choices_locked(&mut g, false);
        }
        drop(g);
        self.bump_changes();
    }

    /// Start device sharing: the setting, the choices file and the audit
    /// beside the registry, then the one-time back-fill of reasons. Does
    /// nothing for a registry that is not persisted.
    ///
    /// On a host whose uplink egress is `work` the setting has no effect at
    /// all: nothing about a sensitive session leaves a work host, so the
    /// configured keys are ignored (one audit line says so when any is set).
    pub fn start_sharing(&self, setting: SharingSetting, work_egress: bool) {
        self.start_sharing_in(
            setting,
            work_egress,
            &crate::terminal::audit::default_path(),
        );
    }

    /// [`Self::start_sharing`] with the terminal audit's live path given (the
    /// sharing audit sits beside it).
    pub fn start_sharing_in(
        &self,
        setting: SharingSetting,
        work_egress: bool,
        terminal_audit: &Path,
    ) {
        let Some(registry) = self.path.clone() else {
            return;
        };
        let audit_path = terminal_audit.with_file_name("sharing.jsonl");
        let audit = AuditLog::open(&audit_path).unwrap_or_else(|e| {
            warn!("sharing audit unavailable: {e}");
            AuditLog::disabled()
        });
        let effective = if work_egress {
            SharingSetting::default()
        } else {
            setting
        };
        self.configure_sharing(effective, choices_path_beside(&registry), Arc::new(audit));
        if work_egress && setting != SharingSetting::default() {
            Self::audit_locked(
                &self.inner.read().unwrap(),
                SharingAuditEvent::SettingIgnored {
                    reason: "work_egress",
                },
            );
        }
        self.backfill_reasons(terminal_audit);
    }

    /// Tests inject a failing disk for the choices file.
    #[cfg(test)]
    pub(crate) fn set_choices_writer(&self, writer: RegistryWriter) {
        self.inner.write().unwrap().sharing.writer = Some(writer);
    }

    /// Has `tag` shown remote-shell output, or is it following a remote shell
    /// now? What text that came from it carries into whoever reads it.
    pub fn shows_remote_shell(&self, tag: &str) -> bool {
        let g = self.inner.read().unwrap();
        g.held.contains_key(tag)
            || g.reasons
                .get(tag)
                .is_some_and(|r| r.iter().any(MarkReason::is_remote_shell_class))
    }

    /// The reasons a session derived from `source` (resumed from it, or sent
    /// text by it) carries: the derived `code` (remote-shell class when ANY
    /// reason of the source is), the source's own reasons carried over, and
    /// `no_reason_recorded` when the source gives no positive reason (none,
    /// only evidence-free ones, or not in the registry). Absence of evidence
    /// never opens a session, and a derived session is no exception.
    pub fn derived_reasons(&self, source: &str, code: MarkCode) -> Vec<MarkReason> {
        let g = self.inner.read().unwrap();
        let now = Utc::now();
        let from_remote = g.held.contains_key(source)
            || g.reasons
                .get(source)
                .is_some_and(|r| r.iter().any(MarkReason::is_remote_shell_class));
        let carried: Vec<MarkReason> = g
            .reasons
            .get(source)
            .map(|r| r.iter().filter(|r| !r.never_shared()).cloned().collect())
            .unwrap_or_default();
        let positive = from_remote || carried.iter().any(|r| !r.code.is_evidence_free());
        let mut out = vec![MarkReason::new(code, now).with_from_remote_shell(from_remote)];
        out.extend(carried);
        if !positive {
            out.push(MarkReason::new(MarkCode::NoReasonRecorded, now));
        }
        out
    }

    /// Mark `tag` with every reason in `reasons`.
    pub fn mark_tag_with(&self, tag: &str, reasons: Vec<MarkReason>) {
        for reason in reasons {
            self.mark_tag_for(tag, reason);
        }
    }

    pub fn sharing_setting(&self) -> SharingSetting {
        self.inner.read().unwrap().sharing.setting
    }

    /// `(registry unreadable, choices unreadable, last choices write failed)`.
    pub fn sharing_health(&self) -> (bool, bool, bool) {
        let g = self.inner.read().unwrap();
        (g.unreadable, g.sharing.unreadable, g.sharing.save_failed)
    }

    pub fn sharing_view(&self, tag: &str, agent: &str) -> SharingView {
        let g = self.inner.read().unwrap();
        SharingView {
            access: self.access_locked(&g, tag, agent),
            reasons: g.reasons.get(tag).cloned().unwrap_or_default(),
            shared_at: g.sharing.choices.shared.get(tag).copied(),
            kept_at: g.sharing.choices.kept.get(tag).copied(),
        }
    }

    /// Apply the two verb-switched setting keys in memory (the caller has
    /// already written `config.toml`). Remembers the setting so a later hand
    /// edit of the file is seen as a change.
    pub fn apply_setting(&self, share: bool, also_remote: bool) {
        let mut g = self.inner.write().unwrap();
        g.sharing.setting.share_sessions_with_devices = share;
        g.sharing.setting.also_share_remote_shell_sessions = also_remote;
        g.sharing.choices.last_setting = Some(g.sharing.setting);
        self.save_choices_locked(&mut g, false);
        drop(g);
        self.bump_changes();
    }

    /// Share `tag` with devices. Not applied unless every blocker is
    /// shareable and the file is written. Returns the blockers overridden.
    pub fn share_session(&self, tag: &str, agent: &str) -> Result<Vec<BlockerCode>, SharingError> {
        let mut g = self.inner.write().unwrap();
        let access = self.access_locked(&g, tag, agent);
        if !access.withheld {
            return Ok(Vec::new());
        }
        if !access.shareable() {
            return Err(SharingError::NotOverridable);
        }
        let overridden: Vec<BlockerCode> = access.blockers.iter().map(|b| b.code).collect();
        let was_kept = g.sharing.choices.kept.remove(tag);
        g.sharing.choices.shared.insert(tag.to_string(), Utc::now());
        if !self.save_choices_locked(&mut g, false) {
            // Not applied: a loosening that cannot be remembered is not made.
            g.sharing.choices.shared.remove(tag);
            if let Some(at) = was_kept {
                g.sharing.choices.kept.insert(tag.to_string(), at);
            }
            return Err(SharingError::NotSaved);
        }
        drop(g);
        self.bump_changes();
        Ok(overridden)
    }

    /// Keep `tag` on this Mac. Applied even when the file cannot be written:
    /// the sentinel then makes the next start fail closed.
    pub fn keep_session(&self, tag: &str) -> Result<(), SharingError> {
        let mut g = self.inner.write().unwrap();
        g.sharing.choices.shared.remove(tag);
        g.sharing.choices.kept.insert(tag.to_string(), Utc::now());
        let saved = self.save_choices_locked(&mut g, true);
        drop(g);
        self.bump_changes();
        if saved {
            Ok(())
        } else {
            Err(SharingError::NotSaved)
        }
    }

    /// Write the choices. On failure a `session-sharing.dirty` sentinel is
    /// left (`tightening`: the in-memory state is stricter than the file);
    /// a later success clears it. An unreadable file is never overwritten.
    pub(super) fn save_choices_locked(&self, g: &mut Registered, tightening: bool) -> bool {
        let Some(path) = g.sharing.path.clone() else {
            return true;
        };
        if g.sharing.unreadable {
            g.sharing.save_failed = true;
            return false;
        }
        let writer = g
            .sharing
            .writer
            .clone()
            .unwrap_or_else(|| Arc::new(write_private_atomic));
        let json = match serde_json::to_vec(&g.sharing.choices) {
            Ok(j) => j,
            Err(e) => {
                warn!("session-sharing: serialise failed: {e}");
                return false;
            }
        };
        for attempt in 0..3u32 {
            match writer(&path, &json) {
                Ok(()) => {
                    let _ = std::fs::remove_file(sentinel_beside(&path));
                    g.sharing.save_failed = false;
                    return true;
                }
                Err(e) => {
                    warn!(path = %path.display(), attempt, "session-sharing: write failed: {e}");
                    if attempt < 2 {
                        std::thread::sleep(std::time::Duration::from_millis(5 << attempt));
                    }
                }
            }
        }
        g.sharing.save_failed = true;
        if tightening {
            if let Err(e) = std::fs::write(
                sentinel_beside(&path),
                b"a keep may be missing from session-sharing.json\n",
            ) {
                warn!("session-sharing: could not write the sentinel: {e}");
            }
        }
        false
    }

    /// Give every registered tag with no reasons one, once. See
    /// `docs/device-sharing.md`: the audit proves only positive evidence, so a
    /// tag with none gets `no_reason_recorded` and stays held.
    ///
    /// Every terminal-audit file is read (the rotated ones as well as the live
    /// one), with no lock held. If any file cannot be read in full no evidence
    /// is applied: every old mark is left `no_reason_recorded`, and the record
    /// and the audit line say so. "Done" is recorded only after the registry
    /// write succeeded; a failed write is retried at the next start.
    pub fn backfill_reasons(&self, terminal_audit: &Path) {
        // Read: is there anything to do, and which ids map to which tags?
        let by_id: BTreeMap<String, String> = {
            let g = self.inner.read().unwrap();
            if g.unreadable || g.sharing.unreadable || g.sharing.choices.backfill.is_some() {
                return;
            }
            g.tags
                .iter()
                .map(|(t, id)| (id.clone(), t.clone()))
                .collect()
        };
        let registered: BTreeSet<String> = by_id.values().cloned().collect();
        // Scan, holding nothing.
        let mut scanner = EvidenceScanner::new();
        let mut complete = true;
        match crate::terminal::audit::all_files(terminal_audit) {
            Ok(files) => {
                for file in files {
                    let read = std::fs::File::open(&file)
                        .and_then(|f| scanner.feed(std::io::BufReader::new(f)));
                    if let Err(e) = read {
                        warn!(file = %file.display(), "back-fill: terminal audit not read in full ({e}); every old mark stays unreasoned");
                        complete = false;
                    }
                }
            }
            Err(e) => {
                warn!("back-fill: terminal audit directory not listed ({e}); every old mark stays unreasoned");
                complete = false;
            }
        }
        let skipped_lines = scanner.skipped_lines;
        let evidence = if complete {
            scanner.finish(|id| {
                by_id
                    .get(id)
                    .cloned()
                    .or_else(|| registered.contains(id).then(|| id.to_string()))
            })
        } else {
            Evidence::new()
        };
        // Apply.
        let mut g = self.inner.write().unwrap();
        if g.unreadable || g.sharing.unreadable || g.sharing.choices.backfill.is_some() {
            return;
        }
        let todo: Vec<String> = g
            .tags
            .keys()
            .filter(|t| !is_builtin_focus(t, "") && g.reasons.get(*t).is_none_or(|r| r.is_empty()))
            .cloned()
            .collect();
        let now = Utc::now();
        let (mut remote_n, mut none_n) = (0, 0);
        for tag in todo {
            let reason = match evidence.get(&tag) {
                Some((env, at)) => {
                    remote_n += 1;
                    MarkReason::remote_shell(env.clone(), *at)
                }
                None => {
                    none_n += 1;
                    MarkReason::new(MarkCode::NoReasonRecorded, now)
                }
            };
            g.reasons.entry(tag).or_default().push(reason);
        }
        if remote_n + none_n > 0 && !self.persist(&mut g) {
            // Held in memory; not recorded as done, so the next start tries again.
            warn!(
                "back-fill: the registry could not be written; it will run again at the next start"
            );
            drop(g);
            self.bump_changes();
            return;
        }
        g.sharing.choices.backfill = Some(BackfillRecord {
            done_at: now,
            remote_shell: remote_n,
            no_reason: none_n,
            incomplete: !complete,
        });
        self.save_choices_locked(&mut g, false);
        Self::audit_locked(
            &g,
            SharingAuditEvent::ReasonsBackfilled {
                remote_shell: remote_n,
                no_reason: none_n,
                skipped_lines,
                incomplete: !complete,
            },
        );
        drop(g);
        self.bump_changes();
    }
}

fn sentinel_beside(choices: &Path) -> PathBuf {
    choices.with_file_name("session-sharing.dirty")
}

/// Where the choices file sits beside a registry.
pub fn choices_path_beside(registry: &Path) -> PathBuf {
    registry.with_file_name("session-sharing.json")
}

#[cfg(test)]
#[path = "sharing_tests.rs"]
mod sharing_tests;
