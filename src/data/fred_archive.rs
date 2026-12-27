//! The ledger of messages being archived, and the decision to accept, refuse
//! or call duplicate a request to archive one. Makes no Graph calls and writes
//! no audit entry.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use tokio::time::Instant;

use crate::config::{FredAccounts, FredProvider};
use crate::data::fred_archive_overlay::ArchiveOverlay;
use crate::ipc::fred_archive_verbs::FredArchiveReason;

/// How long after its commit a move may still be accepted, and is held before
/// being sent.
const COMMIT_WINDOW: Duration = Duration::from_secs(10);
/// How long an archived entry is kept.
const FORGET_AFTER: Duration = Duration::from_secs(30 * 60);

/// How shown ids relate to the Microsoft account's native Graph ids.
enum AccountIds {
    /// Single account: shown ids are native.
    Native,
    /// Shown ids are `<label>:<native id>`.
    Labelled(String),
    /// No Microsoft account: nothing can be archived.
    NoMicrosoft,
}

impl AccountIds {
    fn new(accounts: &FredAccounts) -> Self {
        match accounts {
            FredAccounts::Legacy => Self::Native,
            FredAccounts::Configured(list) => list
                .iter()
                .find(|a| a.provider == FredProvider::Microsoft)
                .map_or(Self::NoMicrosoft, |a| Self::Labelled(a.label.clone())),
        }
    }

    /// The native id behind `shown`, if it belongs to the Microsoft account.
    fn native<'a>(&self, shown: &'a str) -> Option<&'a str> {
        match self {
            Self::Native => Some(shown),
            Self::Labelled(label) => shown.strip_prefix(label.as_str())?.strip_prefix(':'),
            Self::NoMicrosoft => None,
        }
    }

    /// `native` as the pane shows it.
    fn shown(&self, native: &str) -> Option<String> {
        match self {
            Self::Native => Some(native.to_owned()),
            Self::Labelled(label) => Some(format!("{label}:{native}")),
            Self::NoMicrosoft => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LedgerPhase {
    Pending,
    Archived,
}

/// One message being archived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LedgerEntry {
    /// Native Graph id before the move.
    pub original_id: String,
    /// Native Graph id in the Archive folder, once known.
    pub new_id: Option<String>,
    /// The client's commit time (never later than when it was accepted).
    pub committed_at_ms: i64,
    /// [`COMMIT_WINDOW`] after the commit.
    pub deadline: Instant,
    /// Whether the move has been sent to Graph.
    pub move_sent: bool,
    pub phase: LedgerPhase,
    /// When it was archived.
    finished_at: Option<Instant>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveDecision {
    Accepted,
    /// Already pending or archived.
    Duplicate,
    Refused(FredArchiveReason),
}

/// The entries, keyed by native Graph id.
pub struct ArchiveLedger {
    ids: AccountIds,
    overlay: ArchiveOverlay,
    entries: Mutex<HashMap<String, LedgerEntry>>,
}

impl ArchiveLedger {
    pub fn new(accounts: &FredAccounts, overlay: ArchiveOverlay) -> Self {
        Self {
            ids: AccountIds::new(accounts),
            overlay,
            entries: Mutex::default(),
        }
    }

    /// The native id behind a shown id, if it belongs to the Microsoft account.
    pub fn native_id<'a>(&self, shown: &'a str) -> Option<&'a str> {
        self.ids.native(shown)
    }

    /// The shown form of a native id; `None` with no Microsoft account.
    pub fn shown_id(&self, native: &str) -> Option<String> {
        self.ids.shown(native)
    }

    /// Decide on a request to archive `shown_id`, committed by the client at
    /// `committed_at_ms`. `has_write_grant` must describe Nostromo's own write
    /// grant, never a borrowed m365 CLI token.
    pub fn accept(
        &self,
        shown_id: &str,
        committed_at_ms: i64,
        now_ms: i64,
        has_write_grant: bool,
    ) -> ArchiveDecision {
        use ArchiveDecision::{Accepted, Duplicate, Refused};

        let Some(native) = self.native_id(shown_id) else {
            return Refused(FredArchiveReason::NotMicrosoft);
        };
        // Held to the end, so two requests cannot both be accepted.
        let mut entries = self.lock();
        // Before the Inbox check: the raw Inbox may already have dropped it.
        if entries.contains_key(native) {
            return Duplicate;
        }
        if !has_write_grant {
            return Refused(FredArchiveReason::NeedsPermission);
        }
        let committed_at_ms = committed_at_ms.min(now_ms);
        let age = Duration::from_millis(now_ms.saturating_sub(committed_at_ms).unsigned_abs());
        let Some(remaining) = COMMIT_WINDOW.checked_sub(age) else {
            return Refused(FredArchiveReason::InvalidRequest);
        };
        let Some(item) = self
            .overlay
            .raw_items()
            .into_iter()
            .find(|i| i.id == native)
        else {
            return Refused(FredArchiveReason::NotInInbox);
        };
        let now = Instant::now();
        // The move has not been sent, so every count read so far includes the
        // message: the overlay's commit is now, not the client's.
        if !self.overlay.begin(item, now.into_std()) {
            return Refused(FredArchiveReason::NotInInbox);
        }
        entries.insert(
            native.to_owned(),
            LedgerEntry {
                original_id: native.to_owned(),
                new_id: None,
                committed_at_ms,
                deadline: now + remaining,
                move_sent: false,
                phase: LedgerPhase::Pending,
                finished_at: None,
            },
        );
        Accepted
    }

    /// The entry for a native id.
    pub fn entry(&self, native_id: &str) -> Option<LedgerEntry> {
        self.lock().get(native_id).cloned()
    }

    /// `Pending` -> `Archived` under `new_id`. False if there is no pending entry.
    pub fn archived(&self, native_id: &str, new_id: &str) -> bool {
        let mut entries = self.lock();
        let Some(entry) = entries
            .get_mut(native_id)
            .filter(|e| e.phase == LedgerPhase::Pending)
        else {
            return false;
        };
        entry.phase = LedgerPhase::Archived;
        entry.new_id = Some(new_id.to_owned());
        entry.finished_at = Some(Instant::now());
        true
    }

    /// The entries, without the archived ones that are old enough to drop.
    fn lock(&self) -> MutexGuard<'_, HashMap<String, LedgerEntry>> {
        let mut entries = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        // Only archived entries have a finishing time.
        entries.retain(|_, e| e.finished_at.is_none_or(|at| at.elapsed() < FORGET_AFTER));
        entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::FredAccount;
    use crate::data::fred_archive_overlay::EntryState;
    use crate::data::fred_mailbox::{MailboxItem, MailboxSnapshot};
    use crate::data::work::model::SourceState;

    use ArchiveDecision::{Accepted, Duplicate, Refused};
    use FredArchiveReason::{InvalidRequest, NeedsPermission, NotInInbox, NotMicrosoft};

    const NOW_MS: i64 = 1_800_000_000_000;

    fn account(label: &str, provider: FredProvider) -> FredAccount {
        FredAccount {
            label: label.into(),
            provider,
            email: None,
            token_cache: "unused".into(),
        }
    }

    fn configured() -> FredAccounts {
        FredAccounts::Configured(vec![
            account("home", FredProvider::Google),
            account("work", FredProvider::Microsoft),
        ])
    }

    fn item(id: &str) -> MailboxItem {
        MailboxItem {
            id: id.into(),
            is_read: false,
            ..Default::default()
        }
    }

    /// An Inbox of two unread messages, `a` and `b`.
    fn inbox() -> MailboxSnapshot {
        let when = chrono::Utc::now();
        MailboxSnapshot {
            generated_at: Some(when),
            updated_at: Some(when),
            unread_count: 2,
            items: vec![item("a"), item("b")],
            state: SourceState::Fresh,
            ..Default::default()
        }
    }

    /// A ledger over an overlay that has read [`inbox`] a minute ago.
    fn ledger_for(accounts: &FredAccounts) -> (ArchiveLedger, ArchiveOverlay) {
        let overlay = ArchiveOverlay::new();
        let read_at = std::time::Instant::now() - Duration::from_secs(60);
        overlay.apply(&inbox(), read_at);
        (ArchiveLedger::new(accounts, overlay.clone()), overlay)
    }

    fn ledger() -> (ArchiveLedger, ArchiveOverlay) {
        ledger_for(&FredAccounts::Legacy)
    }

    /// A request committed `age_ms` ago, with the write grant.
    fn accept_aged(ledger: &ArchiveLedger, id: &str, age_ms: i64) -> ArchiveDecision {
        ledger.accept(id, NOW_MS - age_ms, NOW_MS, true)
    }

    fn accept(ledger: &ArchiveLedger, id: &str) -> ArchiveDecision {
        accept_aged(ledger, id, 0)
    }

    /// The row ids and unread count shown for [`inbox`].
    fn shown(overlay: &ArchiveOverlay) -> (Vec<String>, usize) {
        let snap = overlay.apply(&inbox(), std::time::Instant::now());
        let ids = snap.items.into_iter().map(|i| i.id).collect();
        (ids, snap.unread_count)
    }

    fn assert_untouched(ledger: &ArchiveLedger, overlay: &ArchiveOverlay) {
        assert_eq!(ledger.entry("a"), None);
        assert!(overlay.entry("a").is_none());
        assert_eq!(shown(overlay), (vec!["a".into(), "b".into()], 2));
    }

    // ── Which ids are Microsoft's ───────────────────────────────────────────

    #[test]
    fn with_a_single_legacy_account_shown_ids_are_native_ids() {
        let (l, _) = ledger();
        assert_eq!(l.native_id("a"), Some("a"));
        assert_eq!(l.shown_id("a").as_deref(), Some("a"));
        assert_eq!(accept(&l, "a"), Accepted);
    }

    #[test]
    fn with_configured_accounts_the_microsoft_label_is_stripped_and_restored() {
        let (l, o) = ledger_for(&configured());
        assert_eq!(l.native_id("work:a"), Some("a"));
        assert_eq!(l.shown_id("a").as_deref(), Some("work:a"));
        assert_eq!(accept(&l, "work:a"), Accepted);
        assert_eq!(l.entry("a").unwrap().original_id, "a");
        assert_eq!(shown(&o), (vec!["b".into()], 1));
    }

    #[test]
    fn ids_that_are_not_the_microsoft_accounts_are_refused() {
        let (l, o) = ledger_for(&configured());
        // A Google id, an unknown label, and no label at all.
        for id in ["home:a", "other:a", "a"] {
            assert_eq!(l.native_id(id), None, "{id}");
            assert_eq!(accept(&l, id), Refused(NotMicrosoft), "{id}");
        }
        assert_untouched(&l, &o);
    }

    #[test]
    fn with_no_microsoft_account_nothing_can_be_archived() {
        let google_only = FredAccounts::Configured(vec![account("home", FredProvider::Google)]);
        let (l, o) = ledger_for(&google_only);
        for id in ["a", "home:a", "work:a"] {
            assert_eq!(accept(&l, id), Refused(NotMicrosoft), "{id}");
        }
        assert_eq!(l.shown_id("a"), None);
        assert_untouched(&l, &o);
    }

    // ── Refusals ────────────────────────────────────────────────────────────

    #[test]
    fn without_the_write_grant_the_request_needs_permission() {
        let (l, o) = ledger();
        assert_eq!(
            l.accept("a", NOW_MS, NOW_MS, false),
            Refused(NeedsPermission)
        );
        // The missing grant is reported ahead of an old commit time.
        assert_eq!(
            l.accept("a", NOW_MS - 60_000, NOW_MS, false),
            Refused(NeedsPermission)
        );
        assert_untouched(&l, &o);
    }

    #[test]
    fn a_commit_more_than_ten_seconds_old_is_refused() {
        let (l, o) = ledger();
        assert_eq!(accept_aged(&l, "a", 10_001), Refused(InvalidRequest));
        assert_untouched(&l, &o);
    }

    #[test]
    fn a_message_not_in_the_latest_raw_inbox_is_refused() {
        let (l, o) = ledger();
        assert_eq!(accept(&l, "zzz"), Refused(NotInInbox));
        assert_eq!(l.entry("zzz"), None);
        assert!(o.entry("zzz").is_none());

        let mut without_a = inbox();
        without_a.items.remove(0);
        o.apply(&without_a, std::time::Instant::now());
        assert_eq!(accept(&l, "a"), Refused(NotInInbox));
        assert_eq!(l.entry("a"), None);
        assert!(o.entry("a").is_none());
    }

    #[test]
    fn a_message_the_overlay_will_not_begin_is_not_in_the_inbox() {
        let (l, o) = ledger();
        assert!(o.begin(item("a"), std::time::Instant::now()));
        assert_eq!(accept(&l, "a"), Refused(NotInInbox));
        assert_eq!(l.entry("a"), None);
    }

    // ── Accepting ───────────────────────────────────────────────────────────

    #[tokio::test(start_paused = true)]
    async fn accepting_records_a_pending_move_and_removes_the_row_and_unread_at_once() {
        let (l, o) = ledger();
        assert_eq!(accept_aged(&l, "a", 4_000), Accepted);

        let e = l.entry("a").unwrap();
        assert_eq!(e.original_id, "a");
        assert_eq!(e.phase, LedgerPhase::Pending);
        assert_eq!(e.new_id, None);
        assert!(!e.move_sent);
        assert_eq!(e.committed_at_ms, NOW_MS - 4_000);
        assert_eq!(e.deadline, Instant::now() + Duration::from_secs(6));
        assert_eq!(o.entry("a").unwrap().state, EntryState::Pending);
        assert_eq!(shown(&o), (vec!["b".into()], 1));
    }

    #[test]
    fn a_commit_exactly_ten_seconds_old_is_accepted() {
        let (l, _) = ledger();
        assert_eq!(accept_aged(&l, "a", 10_000), Accepted);
    }

    #[tokio::test(start_paused = true)]
    async fn a_commit_time_in_the_future_counts_as_now() {
        let (l, _) = ledger();
        assert_eq!(accept_aged(&l, "a", -3_600_000), Accepted);
        let e = l.entry("a").unwrap();
        assert_eq!(e.committed_at_ms, NOW_MS);
        assert_eq!(e.deadline, Instant::now() + Duration::from_secs(10));
    }

    // ── Duplicates and completion ───────────────────────────────────────────

    #[test]
    fn a_repeat_request_is_a_duplicate_while_pending_and_after_archiving() {
        let (l, o) = ledger();
        assert_eq!(accept(&l, "a"), Accepted);
        let first = l.entry("a");

        // Even once it has left the raw Inbox, with no grant and an old time.
        let mut gone = inbox();
        gone.items.remove(0);
        o.apply(&gone, std::time::Instant::now());
        let repeat = || l.accept("a", NOW_MS - 60_000, NOW_MS, false);
        assert_eq!(repeat(), Duplicate);
        assert_eq!(accept(&l, "a"), Duplicate);
        assert_eq!(l.entry("a"), first);

        assert!(l.archived("a", "arch-a"));
        assert_eq!(repeat(), Duplicate);
        assert_eq!(accept(&l, "a"), Duplicate);
    }

    #[test]
    fn archived_completes_only_a_pending_entry() {
        let (l, _) = ledger();
        assert!(!l.archived("a", "arch-a"));
        assert_eq!(l.entry("a"), None);

        assert_eq!(accept(&l, "a"), Accepted);
        assert!(l.archived("a", "arch-a"));
        assert!(!l.archived("a", "other"));
        let e = l.entry("a").unwrap();
        assert_eq!(e.phase, LedgerPhase::Archived);
        assert_eq!(e.new_id.as_deref(), Some("arch-a"));
    }

    #[tokio::test(start_paused = true)]
    async fn archived_entries_are_dropped_thirty_minutes_after_they_finish() {
        let (l, _) = ledger();
        assert_eq!(accept(&l, "a"), Accepted);
        assert_eq!(accept(&l, "b"), Accepted);
        tokio::time::advance(Duration::from_secs(20 * 60)).await;
        assert!(l.archived("a", "arch-a"));

        tokio::time::advance(Duration::from_secs(30 * 60 - 1)).await;
        assert!(l.entry("a").is_some());
        tokio::time::advance(Duration::from_secs(2)).await;
        assert_eq!(l.entry("a"), None);
        // Still pending after fifty minutes.
        assert_eq!(l.entry("b").unwrap().phase, LedgerPhase::Pending);
    }
}
