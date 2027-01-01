//! What to show of a raw Microsoft [`MailboxSnapshot`] while messages are being
//! archived or moved back. Makes no Graph calls. All ids are native Graph ids
//! (no account label).
//!
//! Every instant is passed in by the caller. The "now" of [`ArchiveOverlay::apply`]
//! is the time the snapshot's unread count read began.

use std::collections::HashSet;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use crate::data::{
    fred_mailbox::{MailboxItem, MailboxSnapshot},
    fred_mailbox_native::MAX_SNAPSHOT_ITEMS,
    work::model::SourceState,
};

/// An unread read must begin this long after a confirmation to reflect it.
pub(crate) const RECONCILE_AFTER: Duration = Duration::from_secs(2);
/// How long a final entry keeps hiding its ids.
const FORGET_AFTER: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryState {
    Pending,
    Archived,
    MovingBack,
    Restored,
    Gone,
    /// Its move back ended in doubt: shown like `MovingBack` until a count
    /// read has caught up, and from then on only as the raw Inbox lists it.
    Unconfirmed,
}

/// One change of a message's place, which an unread count may or may not
/// include.
#[derive(Clone, Copy)]
struct Move {
    committed_at: Instant,
    confirmed_at: Option<Instant>,
    /// Whether the count already included the message before `committed_at`.
    counted_before: bool,
}

impl Move {
    /// Whether a count read that began at `read_start` includes this move.
    fn reflected_by(self, read_start: Instant) -> bool {
        self.confirmed_at
            .is_some_and(|at| read_start >= at + RECONCILE_AFTER)
    }
}

/// One message being archived or moved back.
#[derive(Clone)]
pub struct ArchiveEntry {
    /// The saved row. Never printed by `Debug`.
    pub item: MailboxItem,
    pub original_id: String,
    /// Id in the Archive folder, once known.
    pub archive_id: Option<String>,
    /// New Inbox id, once restored.
    pub inbox_id: Option<String>,
    /// Start of the latest move.
    pub committed_at: Instant,
    pub confirmed_at: Option<Instant>,
    pub state: EntryState,
    /// Whether the count already included the message before `committed_at`.
    counted_before: bool,
    /// An unread read has caught up with the confirmation.
    reconciled: bool,
    /// Moves before the latest, oldest first. A count read older than one of
    /// them may still be the one being adjusted.
    earlier: Vec<Move>,
    /// The raw snapshot has listed `inbox_id`; never insert the row again.
    listed: bool,
    /// Ids of other messages that looked like this one when it turned
    /// `MovingBack`; they are never taken for its new id.
    lookalikes: HashSet<String>,
}

impl fmt::Debug for ArchiveEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ArchiveEntry")
            .field("original_id", &self.original_id)
            .field("archive_id", &self.archive_id)
            .field("inbox_id", &self.inbox_id)
            .field("state", &self.state)
            .field("committed_at", &self.committed_at)
            .field("confirmed_at", &self.confirmed_at)
            .finish_non_exhaustive()
    }
}

impl ArchiveEntry {
    /// Whether the message belongs in the Inbox.
    fn in_inbox(&self) -> bool {
        matches!(
            self.state,
            EntryState::MovingBack | EntryState::Restored | EntryState::Unconfirmed
        )
    }

    /// Whether the row is shown under its original id, listed or not.
    fn shown_as_original(&self) -> bool {
        match self.state {
            EntryState::MovingBack => true,
            EntryState::Unconfirmed => !self.reconciled,
            _ => false,
        }
    }

    /// Ids that must not be listed: all of them, except the one it is shown under.
    fn hidden_ids(&self) -> impl Iterator<Item = &str> {
        let back_as_original =
            matches!(self.state, EntryState::MovingBack | EntryState::Unconfirmed);
        let original = (!back_as_original).then_some(&self.original_id);
        original
            .into_iter()
            .chain(&self.archive_id)
            .map(String::as_str)
            .filter(|id| Some(*id) != self.inbox_id.as_deref())
    }

    /// Whether `other` could be this message under another id. Graph gives a
    /// message a new id on every move, so only its content can tell.
    fn looks_like(&self, other: &MailboxItem) -> bool {
        other.id != self.original_id && self.same_content(other)
    }

    /// Whether `other` has this message's time, sender and subject.
    fn same_content(&self, other: &MailboxItem) -> bool {
        self.item.received_at.is_some()
            && other.received_at == self.item.received_at
            && other.from == self.item.from
            && other.subject == self.item.subject
    }

    fn latest_move(&self) -> Move {
        Move {
            committed_at: self.committed_at,
            confirmed_at: self.confirmed_at,
            counted_before: self.counted_before,
        }
    }

    /// Every move, oldest first.
    fn moves(&self) -> impl Iterator<Item = Move> + '_ {
        self.earlier.iter().copied().chain([self.latest_move()])
    }

    /// Keep the latest move before it is overwritten.
    fn save_move(&mut self) {
        let latest = self.latest_move();
        self.earlier.push(latest);
    }

    /// Once the count has caught up with the latest move, a further change is
    /// a move of its own, starting at `at`. Until then it is part of the one
    /// still outstanding. Call before changing `confirmed_at`.
    fn new_move_if_reconciled(&mut self, at: Instant, counted_before: bool) {
        if self.reconciled {
            self.save_move();
            self.committed_at = at;
            self.counted_before = counted_before;
            self.reconciled = false;
        }
    }

    fn expired(&self, now: Instant) -> bool {
        self.state != EntryState::MovingBack
            && self
                .confirmed_at
                .is_some_and(|at| now.saturating_duration_since(at) >= FORGET_AFTER)
    }
}

/// A raw unread count and when its read began.
#[derive(Clone, Copy)]
struct Reading {
    started: Instant,
    count: usize,
}

#[derive(Default)]
struct Inner {
    entries: Vec<ArchiveEntry>,
    /// Oldest first: the latest reading, plus the latest before each commit.
    readings: Vec<Reading>,
    /// Items of the latest raw snapshot, hidden rows included.
    raw_items: Vec<MailboxItem>,
}

impl Inner {
    fn observe(&mut self, new: Reading) {
        let at = self.readings.partition_point(|r| r.started < new.started);
        match self.readings.get_mut(at) {
            Some(r) if r.started == new.started => *r = new,
            _ => self.readings.insert(at, new),
        }
        let mut next = None;
        for i in (0..self.readings.len()).rev() {
            let started = self.readings[i].started;
            let needed = next.is_none_or(|next| {
                self.moves()
                    .any(|m| started < m.committed_at && m.committed_at <= next)
            });
            next = Some(started);
            if !needed {
                self.readings.remove(i);
            }
        }
    }

    /// Every move of every entry.
    fn moves(&self) -> impl Iterator<Item = Move> + '_ {
        self.entries.iter().flat_map(ArchiveEntry::moves)
    }

    /// The reading to adjust while any entry is unreconciled: one that began
    /// before the oldest unreconciled commit, and either fully reflects or
    /// wholly predates every other move.
    fn baseline(&self) -> Option<Reading> {
        let mut commit = self
            .entries
            .iter()
            .filter(|e| !e.reconciled)
            .map(|e| e.committed_at)
            .min()?;
        loop {
            let reading = *self.readings.iter().rev().find(|r| r.started < commit)?;
            let straddled = self
                .moves()
                .filter(|m| m.committed_at < commit && !m.reflected_by(reading.started))
                .map(|m| m.committed_at)
                .min();
            match straddled {
                Some(earlier) => commit = earlier,
                None => return Some(reading),
            }
        }
    }

    /// Drop the rows that are a message moving back, already listed under its
    /// new id: one row per entry. The unread count needs no change, as
    /// [`unread_count`](Self::unread_count) counts the entry itself.
    fn hide_early_arrivals(&self, items: &mut Vec<MailboxItem>) {
        // Ids already known to belong to an entry are not anyone's new id.
        let known: HashSet<&str> = self
            .entries
            .iter()
            .flat_map(|e| [Some(&e.original_id), e.inbox_id.as_ref()])
            .flatten()
            .map(String::as_str)
            .collect();
        for e in &self.entries {
            if !e.shown_as_original() {
                continue;
            }
            let arrival = items.iter().position(|i| {
                e.looks_like(i) && !e.lookalikes.contains(&i.id) && !known.contains(i.id.as_str())
            });
            if let Some(at) = arrival {
                items.remove(at);
            }
        }
    }

    /// Add the rows that belong in the Inbox but are not in `items`, then
    /// restore the snapshot's order and cap.
    fn insert_returning(&self, items: &mut Vec<MailboxItem>, hidden: &HashSet<&str>) {
        let mut inserted = false;
        for e in &self.entries {
            let id = match e.state {
                _ if e.shown_as_original() => Some(&e.original_id),
                EntryState::Restored if !e.listed => e.inbox_id.as_ref(),
                _ => None,
            };
            let Some(id) = id else { continue };
            if hidden.contains(id.as_str()) || items.iter().any(|i| &i.id == id) {
                continue;
            }
            items.push(MailboxItem {
                id: id.clone(),
                ..e.item.clone()
            });
            inserted = true;
        }
        if inserted {
            // Unread first, then newest received.
            items.sort_by(|a, b| {
                a.is_read
                    .cmp(&b.is_read)
                    .then_with(|| b.received_at.cmp(&a.received_at))
            });
            items.truncate(MAX_SNAPSHOT_ITEMS);
        }
    }

    /// The unread count to show in place of `raw`.
    fn unread_count(&self, raw: usize) -> usize {
        let Some(base) = self.baseline() else {
            return raw;
        };
        self.entries
            .iter()
            .filter(|e| !e.item.is_read)
            // The oldest move the baseline lacks says whether it counts the
            // message; with none, the baseline is already right.
            .filter_map(|e| {
                let missed = e.moves().find(|m| !m.reflected_by(base.started))?;
                Some((missed.counted_before, e.in_inbox()))
            })
            .fold(base.count, |count, change| match change {
                (true, false) => count.saturating_sub(1),
                (false, true) => count.saturating_add(1),
                _ => count,
            })
    }
}

/// Cloneable handle; clones share the same entries.
#[derive(Clone)]
pub struct ArchiveOverlay {
    inner: Arc<Mutex<Inner>>,
    changes: Arc<watch::Sender<u64>>,
    rereads: Arc<watch::Sender<u64>>,
}

impl fmt::Debug for ArchiveOverlay {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ArchiveOverlay")
            .field("entries", &self.lock().entries)
            .finish()
    }
}

impl Default for ArchiveOverlay {
    fn default() -> Self {
        Self::new()
    }
}

impl ArchiveOverlay {
    /// An empty overlay, independent of [`shared`](Self::shared).
    pub fn new() -> Self {
        Self {
            inner: Arc::default(),
            changes: Arc::new(watch::channel(0).0),
            rereads: Arc::new(watch::channel(0).0),
        }
    }

    /// The process-wide instance.
    pub fn shared() -> Self {
        static SHARED: OnceLock<ArchiveOverlay> = OnceLock::new();
        SHARED.get_or_init(Self::new).clone()
    }

    /// Changes whenever an entry changes (not on `apply`).
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    /// Changes whenever a move is confirmed (or ends), so the unread count
    /// should be read again.
    pub fn subscribe_rereads(&self) -> watch::Receiver<u64> {
        self.rereads.subscribe()
    }

    /// Items of the latest raw snapshot given to [`apply`](Self::apply),
    /// including rows the overlay hides.
    pub fn raw_items(&self) -> Vec<MailboxItem> {
        self.lock().raw_items.clone()
    }

    pub fn entry(&self, original_id: &str) -> Option<ArchiveEntry> {
        self.lock()
            .entries
            .iter()
            .find(|e| e.original_id == original_id)
            .cloned()
    }

    /// The ids among `listed`, read from the Inbox, that could be the message
    /// `original_id` moved back there: the same time, sender and subject, not
    /// listed there before the move back, and not another entry's.
    pub fn arrivals(&self, original_id: &str, listed: &[MailboxItem]) -> Vec<String> {
        let inner = self.lock();
        let Some(entry) = inner.entries.iter().find(|e| e.original_id == original_id) else {
            return Vec::new();
        };
        let taken = |id: &str| {
            inner.entries.iter().any(|e| {
                e.original_id != original_id
                    && (e.original_id == id || e.inbox_id.as_deref() == Some(id))
            })
        };
        listed
            .iter()
            .filter(|i| entry.same_content(i) && !entry.lookalikes.contains(&i.id) && !taken(&i.id))
            .map(|i| i.id.clone())
            .collect()
    }

    /// An archive was committed for `item` (keyed by `item.id`): `Pending`.
    /// False if that id is already being archived, is archived, moving back or gone.
    pub fn begin(&self, item: MailboxItem, at: Instant) -> bool {
        let mut inner = self.lock();
        let mut entry = ArchiveEntry {
            original_id: item.id.clone(),
            item,
            archive_id: None,
            inbox_id: None,
            committed_at: at,
            confirmed_at: None,
            state: EntryState::Pending,
            counted_before: true,
            reconciled: false,
            earlier: Vec::new(),
            listed: false,
            lookalikes: HashSet::new(),
        };
        if let Some(i) = inner
            .entries
            .iter()
            .position(|e| e.original_id == entry.original_id)
        {
            let old = &mut inner.entries[i];
            if !matches!(old.state, EntryState::Restored | EntryState::Unconfirmed) {
                return false;
            }
            if old.reconciled {
                old.save_move();
            } else {
                // Back under the same id and not yet counted: still one move.
                entry.committed_at = old.committed_at;
                entry.counted_before = old.counted_before;
            }
            entry.earlier = std::mem::take(&mut old.earlier);
            inner.entries.remove(i);
        }
        inner.entries.push(entry);
        drop(inner);
        self.notify();
        true
    }

    /// `Pending` -> `Archived`, confirmed at `at`.
    pub fn archived(&self, original_id: &str, archive_id: &str, at: Instant) -> bool {
        self.confirm(original_id, |e| {
            (e.state == EntryState::Pending).then(|| {
                e.state = EntryState::Archived;
                e.archive_id = Some(archive_id.to_owned());
                e.confirmed_at = Some(at);
            })
        })
    }

    /// The archive failed: drop a `Pending` entry, or one already asked to
    /// move back that never reached Archive.
    pub fn archive_failed(&self, original_id: &str) -> bool {
        let mut inner = self.lock();
        let before = inner.entries.len();
        inner.entries.retain(|e| {
            let unmoved = e.state == EntryState::Pending
                || (e.state == EntryState::MovingBack && e.archive_id.is_none());
            e.original_id != original_id || !unmoved
        });
        let removed = inner.entries.len() != before;
        drop(inner);
        if removed {
            self.notify();
        }
        removed
    }

    /// `Archived` -> `MovingBack`.
    pub fn move_back(&self, original_id: &str, at: Instant) -> bool {
        self.start_moving_back(original_id, EntryState::Archived, at)
    }

    /// `Pending` -> `MovingBack`: undone while the archive is still in flight.
    pub fn move_back_in_flight(&self, original_id: &str, at: Instant) -> bool {
        self.start_moving_back(original_id, EntryState::Pending, at)
    }

    /// The archive of an entry already `MovingBack` landed under `archive_id`.
    pub fn archive_landed(&self, original_id: &str, archive_id: &str) -> bool {
        self.update(original_id, |e| {
            (e.state == EntryState::MovingBack && e.archive_id.is_none())
                .then(|| e.archive_id = Some(archive_id.to_owned()))
        })
    }

    fn start_moving_back(&self, original_id: &str, from: EntryState, at: Instant) -> bool {
        let raw_items = self.raw_items();
        self.update(original_id, |e| {
            (e.state == from).then(|| {
                e.lookalikes = raw_items
                    .iter()
                    .filter(|i| e.looks_like(i))
                    .map(|i| i.id.clone())
                    .collect();
                e.new_move_if_reconciled(at, false);
                e.state = EntryState::MovingBack;
                e.confirmed_at = None;
            })
        })
    }

    /// `MovingBack` -> `Restored` under `inbox_id`, confirmed at `at`.
    pub fn restored(&self, original_id: &str, inbox_id: &str, at: Instant) -> bool {
        self.confirm(original_id, |e| {
            (e.state == EntryState::MovingBack).then(|| {
                e.state = EntryState::Restored;
                e.inbox_id = Some(inbox_id.to_owned());
                e.confirmed_at = Some(at);
            })
        })
    }

    /// The move back failed: `MovingBack` -> `Archived`, confirmed at `at`.
    pub fn move_back_failed(&self, original_id: &str, at: Instant) -> bool {
        self.confirm(original_id, |e| {
            (e.state == EntryState::MovingBack).then(|| {
                e.state = EntryState::Archived;
                e.confirmed_at = Some(at);
            })
        })
    }

    /// Nothing could tell where the move back left it: `MovingBack` ->
    /// `Unconfirmed`, settled at `at`.
    pub fn unconfirmed(&self, original_id: &str, at: Instant) -> bool {
        self.confirm(original_id, |e| {
            (e.state == EntryState::MovingBack).then(|| {
                e.state = EntryState::Unconfirmed;
                e.confirmed_at = Some(at);
            })
        })
    }

    /// The message no longer exists: `Gone`, confirmed at `at`.
    pub fn gone(&self, original_id: &str, at: Instant) -> bool {
        self.confirm(original_id, |e| {
            (e.state != EntryState::Gone).then(|| {
                // An archived message has already left the count's Inbox.
                if e.state != EntryState::Archived {
                    e.new_move_if_reconciled(at, true);
                    e.confirmed_at = Some(at);
                }
                e.state = EntryState::Gone;
            })
        })
    }

    /// What to show for `raw`, whose unread count read began at `read_start`.
    pub fn apply(&self, raw: &MailboxSnapshot, read_start: Instant) -> MailboxSnapshot {
        let mut inner = self.lock();
        inner.entries.retain(|e| !e.expired(read_start));
        inner.raw_items.clone_from(&raw.items);
        let mut shown = raw.clone();
        // Without a successful fetch there is no count and there are no rows.
        let has_data = raw.updated_at.is_some();
        if has_data {
            inner.observe(Reading {
                started: read_start,
                count: raw.unread_count,
            });
            for e in &mut inner.entries {
                e.reconciled |= e.latest_move().reflected_by(read_start);
                e.listed |= raw.items.iter().any(|i| Some(&i.id) == e.inbox_id.as_ref());
            }
        }
        if inner.entries.is_empty() {
            return shown;
        }

        let hidden: HashSet<&str> = inner
            .entries
            .iter()
            .flat_map(ArchiveEntry::hidden_ids)
            .collect();
        shown.items.retain(|i| !hidden.contains(i.id.as_str()));

        inner.hide_early_arrivals(&mut shown.items);

        if has_data {
            inner.insert_returning(&mut shown.items, &hidden);
            shown.unread_count = inner.unread_count(raw.unread_count);
        }

        // Only the two healthy states depend on what is left to show.
        if matches!(shown.state, SourceState::Fresh | SourceState::Empty) {
            shown.state = if shown.items.is_empty() && shown.unread_count == 0 {
                SourceState::Empty
            } else {
                SourceState::Fresh
            };
        }
        shown
    }

    /// [`update`](Self::update), then ask for a fresh unread count.
    fn confirm(
        &self,
        original_id: &str,
        change: impl FnOnce(&mut ArchiveEntry) -> Option<()>,
    ) -> bool {
        let changed = self.update(original_id, change);
        if changed {
            self.rereads.send_modify(|v| *v = v.wrapping_add(1));
        }
        changed
    }

    /// Run `change` on the entry; `None` means the transition is not allowed.
    fn update(
        &self,
        original_id: &str,
        change: impl FnOnce(&mut ArchiveEntry) -> Option<()>,
    ) -> bool {
        let changed = self
            .lock()
            .entries
            .iter_mut()
            .find(|e| e.original_id == original_id)
            .and_then(change)
            .is_some();
        if changed {
            self.notify();
        }
        changed
    }

    fn notify(&self) {
        self.changes.send_modify(|v| *v = v.wrapping_add(1));
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    fn at(base: Instant, secs: u64) -> Instant {
        base + Duration::from_secs(secs)
    }

    /// `minute` orders rows: larger is newer.
    fn item(id: &str, minute: u32, is_read: bool) -> MailboxItem {
        MailboxItem {
            id: id.into(),
            from: format!("Sender {id} <{id}@secret.example>"),
            subject: format!("Secret subject {id}"),
            web_link: Some(format!("https://outlook.example/secret-link/{id}")),
            received_at: Some(Utc.with_ymd_and_hms(2026, 10, 1, 12, minute, 0).unwrap()),
            is_read,
            ..Default::default()
        }
    }

    fn unread(id: &str, minute: u32) -> MailboxItem {
        item(id, minute, false)
    }

    fn read(id: &str, minute: u32) -> MailboxItem {
        item(id, minute, true)
    }

    fn raw(unread_count: usize, items: &[MailboxItem]) -> MailboxSnapshot {
        let when = Utc.with_ymd_and_hms(2026, 10, 1, 13, 0, 0).unwrap();
        MailboxSnapshot {
            generated_at: Some(when),
            updated_at: Some(when),
            unread_count,
            items: items.to_vec(),
            state: SourceState::Fresh,
            ..Default::default()
        }
    }

    fn ids(snap: &MailboxSnapshot) -> Vec<&str> {
        snap.items.iter().map(|i| i.id.as_str()).collect()
    }

    /// An overlay with a baseline read of `snap` at `base`.
    fn primed(snap: &MailboxSnapshot, base: Instant) -> ArchiveOverlay {
        let overlay = ArchiveOverlay::new();
        overlay.apply(snap, base);
        overlay
    }

    /// Commit at +1 s, confirm at +`confirmed` s.
    fn archive(o: &ArchiveOverlay, it: MailboxItem, base: Instant) {
        let id = it.id.clone();
        assert!(o.begin(it, at(base, 1)));
        assert!(o.archived(&id, &format!("arch-{id}"), at(base, 10)));
    }

    // ── Rows ────────────────────────────────────────────────────────────────

    #[test]
    fn a_snapshot_with_no_entries_passes_through_unchanged() {
        let mut snap = raw(7, &[read("r", 9), unread("u", 1)]);
        snap.state = SourceState::Stale;
        snap.stale = true;
        snap.error = Some("boom".into());
        let shown = ArchiveOverlay::new().apply(&snap, Instant::now());
        assert_eq!(
            serde_json::to_value(&shown).unwrap(),
            serde_json::to_value(&snap).unwrap()
        );
    }

    #[test]
    fn a_pending_archive_hides_the_row_even_though_raw_still_lists_it() {
        let base = Instant::now();
        let snap = raw(2, &[unread("a", 2), unread("b", 1)]);
        let o = primed(&snap, base);
        assert!(o.begin(unread("a", 2), at(base, 1)));
        assert_eq!(ids(&o.apply(&snap, at(base, 2))), ["b"]);
    }

    #[test]
    fn an_archived_message_stays_hidden_under_both_its_ids_after_reconciliation() {
        let base = Instant::now();
        let o = primed(&raw(2, &[unread("a", 2), unread("b", 1)]), base);
        archive(&o, unread("a", 2), base);
        let lagging = raw(1, &[unread("arch-a", 3), unread("a", 2), unread("b", 1)]);
        assert_eq!(ids(&o.apply(&lagging, at(base, 60))), ["b"]);
    }

    #[test]
    fn a_gone_message_is_hidden_and_no_longer_counted() {
        let base = Instant::now();
        let snap = raw(2, &[unread("a", 2), unread("b", 1)]);
        let o = primed(&snap, base);
        assert!(o.begin(unread("a", 2), at(base, 1)));
        assert!(o.gone("a", at(base, 2)));
        let shown = o.apply(&snap, at(base, 3));
        assert_eq!(ids(&shown), ["b"]);
        assert_eq!(shown.unread_count, 1);
    }

    #[test]
    fn a_failed_archive_brings_the_row_and_count_back() {
        let base = Instant::now();
        let snap = raw(2, &[unread("a", 2), unread("b", 1)]);
        let o = primed(&snap, base);
        assert!(o.begin(unread("a", 2), at(base, 1)));
        assert!(o.archive_failed("a"));
        let shown = o.apply(&snap, at(base, 3));
        assert_eq!(ids(&shown), ["a", "b"]);
        assert_eq!(shown.unread_count, 2);
        assert!(o.entry("a").is_none());
    }

    #[test]
    fn a_message_moving_back_shows_once_in_order_under_its_original_id() {
        let base = Instant::now();
        let without = raw(1, &[unread("new", 9), read("r", 8)]);
        let o = primed(&without, base);
        archive(&o, unread("a", 5), base);
        o.apply(&without, at(base, 20));
        assert!(o.move_back("a", at(base, 30)));

        assert_eq!(ids(&o.apply(&without, at(base, 31))), ["new", "a", "r"]);
        let lagging = raw(1, &[unread("new", 9), unread("a", 5), read("r", 8)]);
        assert_eq!(ids(&o.apply(&lagging, at(base, 32))), ["new", "a", "r"]);
    }

    /// `of` as Graph lists it after a move: new id and link, same message.
    fn moved(of: &MailboxItem, id: &str) -> MailboxItem {
        MailboxItem {
            id: id.into(),
            web_link: Some(format!("https://outlook.example/moved/{id}")),
            ..of.clone()
        }
    }

    /// `it` archived, gone from the latest snapshot `without`, then moving back.
    fn moving_back(without: &MailboxSnapshot, it: MailboxItem, base: Instant) -> ArchiveOverlay {
        let o = primed(without, base);
        let id = it.id.clone();
        archive(&o, it, base);
        o.apply(without, at(base, 20));
        assert!(o.move_back(&id, at(base, 30)));
        o
    }

    #[test]
    fn a_new_inbox_id_listed_while_moving_back_is_not_shown_as_a_second_row() {
        let base = Instant::now();
        let a = read("a", 5);
        let o = moving_back(&raw(0, &[read("r", 1)]), a.clone(), base);
        let polled = raw(0, &[moved(&a, "a2"), read("r", 1)]);
        assert_eq!(ids(&o.apply(&polled, at(base, 31))), ["a", "r"]);
        assert_eq!(ids(&o.apply(&polled, at(base, 32))), ["a", "r"]);
    }

    #[test]
    fn an_unread_message_listed_under_its_new_id_while_moving_back_is_counted_once() {
        let base = Instant::now();
        let a = unread("a", 2);
        let o = moving_back(&raw(4, &[]), a.clone(), base);
        let shown = o.apply(&raw(5, &[moved(&a, "a2")]), at(base, 31));
        assert_eq!(ids(&shown), ["a"]);
        assert_eq!(shown.unread_count, 5);
    }

    #[test]
    fn a_look_alike_listed_before_the_move_back_stays_visible_beside_the_returning_message() {
        let base = Instant::now();
        let a = read("a", 5);
        let twin = moved(&a, "twin");
        let o = moving_back(&raw(0, std::slice::from_ref(&twin)), a.clone(), base);
        let polled = raw(0, &[twin, moved(&a, "a2")]);
        for secs in [31, 32] {
            let shown = o.apply(&polled, at(base, secs));
            let mut shown = ids(&shown);
            shown.sort_unstable();
            assert_eq!(shown, ["a", "twin"]);
        }
    }

    #[test]
    fn a_message_listed_early_under_its_new_id_is_one_row_with_that_id_once_restored() {
        let base = Instant::now();
        let a = read("a", 5);
        let o = moving_back(&raw(0, &[]), a.clone(), base);
        let polled = raw(0, &[moved(&a, "a2")]);
        assert_eq!(ids(&o.apply(&polled, at(base, 31))), ["a"]);
        assert!(o.restored("a", "a2", at(base, 32)));
        assert_eq!(ids(&o.apply(&polled, at(base, 33))), ["a2"]);
    }

    #[test]
    fn a_message_with_no_received_time_is_never_matched_to_another_id() {
        let base = Instant::now();
        let a = MailboxItem {
            received_at: None,
            ..read("a", 5)
        };
        let o = moving_back(&raw(0, &[]), a.clone(), base);
        let shown = o.apply(&raw(0, &[moved(&a, "other")]), at(base, 31));
        let mut shown = ids(&shown);
        shown.sort_unstable();
        assert_eq!(shown, ["a", "other"]);
    }

    #[test]
    fn a_twin_restored_during_another_move_back_is_not_hidden_as_its_new_id() {
        let base = Instant::now();
        let a = read("a", 5);
        let b = moved(&a, "b");
        let o = primed(&raw(0, &[a.clone(), b.clone()]), base);
        archive(&o, a.clone(), base);
        archive(&o, b, base);
        o.apply(&raw(0, &[]), at(base, 20));
        assert!(o.move_back("a", at(base, 30)));
        assert!(o.move_back("b", at(base, 30)));
        assert!(o.restored("a", "a2", at(base, 31)));
        let polled = raw(0, &[moved(&a, "a2")]);
        let shown = o.apply(&polled, at(base, 32));
        let mut shown = ids(&shown);
        shown.sort_unstable();
        assert_eq!(shown, ["a2", "b"]);
    }

    #[test]
    fn two_identical_looking_messages_moving_back_show_exactly_two_rows() {
        let base = Instant::now();
        let a = read("a", 5);
        let b = moved(&a, "b");
        let o = primed(&raw(0, &[a.clone(), b.clone()]), base);
        archive(&o, a.clone(), base);
        archive(&o, b.clone(), base);
        o.apply(&raw(0, &[]), at(base, 20));
        assert!(o.move_back("a", at(base, 30)));
        assert!(o.move_back("b", at(base, 30)));
        let polled = raw(0, &[moved(&a, "a2"), moved(&b, "b2")]);
        let shown = o.apply(&polled, at(base, 31));
        let mut shown = ids(&shown);
        shown.sort_unstable();
        assert_eq!(shown, ["a", "b"]);
    }

    #[test]
    fn a_read_message_moving_back_sorts_after_unread_and_by_newest_first() {
        let base = Instant::now();
        let snap = raw(1, &[unread("u", 1), read("newer", 9), read("older", 2)]);
        let o = primed(&snap, base);
        archive(&o, read("a", 5), base);
        assert!(o.move_back("a", at(base, 30)));
        assert_eq!(
            ids(&o.apply(&snap, at(base, 31))),
            ["u", "newer", "a", "older"]
        );
    }

    #[test]
    fn inserting_a_moved_back_row_respects_the_snapshot_cap() {
        let base = Instant::now();
        let items: Vec<_> = (0..MAX_SNAPSHOT_ITEMS)
            .map(|n| read(&format!("m{n}"), 1))
            .collect();
        let snap = raw(0, &items);
        let o = primed(&snap, base);
        archive(&o, unread("a", 5), base);
        assert!(o.move_back("a", at(base, 30)));
        let shown = o.apply(&snap, at(base, 31));
        assert_eq!(shown.items.len(), MAX_SNAPSHOT_ITEMS);
        assert_eq!(shown.items[0].id, "a");
    }

    #[test]
    fn a_restored_message_shows_only_under_its_new_id_and_is_never_reinserted() {
        let base = Instant::now();
        let without = raw(0, &[read("r", 1)]);
        let o = primed(&without, base);
        archive(&o, read("a", 5), base);
        assert!(o.move_back("a", at(base, 30)));
        assert!(o.restored("a", "a2", at(base, 31)));

        // Delta has not caught up, and may still list the old ids.
        let lagging = raw(0, &[read("a", 5), read("r", 1)]);
        assert_eq!(ids(&o.apply(&lagging, at(base, 32))), ["a2", "r"]);

        let caught_up = raw(0, &[read("a2", 5), read("a", 5), read("r", 1)]);
        assert_eq!(ids(&o.apply(&caught_up, at(base, 40))), ["a2", "r"]);

        // The user then deletes it elsewhere.
        assert_eq!(ids(&o.apply(&without, at(base, 50))), ["r"]);
    }

    #[test]
    fn a_failed_move_back_hides_the_message_again() {
        let base = Instant::now();
        let without = raw(4, &[unread("b", 1)]);
        let o = primed(&raw(5, &[unread("a", 2), unread("b", 1)]), base);
        archive(&o, unread("a", 2), base);
        o.apply(&without, at(base, 20));
        assert!(o.move_back("a", at(base, 30)));
        assert!(o.move_back_failed("a", at(base, 31)));
        let shown = o.apply(&without, at(base, 32));
        assert_eq!(ids(&shown), ["b"]);
        assert_eq!(shown.unread_count, 4);
        assert_eq!(o.entry("a").unwrap().state, EntryState::Archived);
    }

    #[test]
    fn an_archived_id_is_hidden_for_thirty_minutes_after_confirmation_then_forgotten() {
        let base = Instant::now();
        let snap = raw(0, &[read("a", 2)]);
        let o = primed(&snap, base);
        archive(&o, read("a", 2), base); // confirmed at +10 s

        assert!(o.apply(&snap, at(base, 10 + 29 * 60)).items.is_empty());
        assert!(o.entry("a").is_some());
        assert_eq!(ids(&o.apply(&snap, at(base, 10 + 31 * 60))), ["a"]);
        assert!(o.entry("a").is_none());
    }

    #[test]
    fn an_unconfirmed_archive_is_never_forgotten() {
        let base = Instant::now();
        let snap = raw(0, &[read("a", 2)]);
        let o = primed(&snap, base);
        assert!(o.begin(read("a", 2), at(base, 1)));
        assert!(o.apply(&snap, at(base, 2 * 60 * 60)).items.is_empty());
        assert!(o.entry("a").is_some());
    }

    // ── A move back left in doubt ───────────────────────────────────────────

    /// [`moving_back`] an unread `a` out of an Inbox counting 4, then unable to
    /// tell at +40 s where it is.
    fn left_unconfirmed(base: Instant) -> (ArchiveOverlay, MailboxItem) {
        let a = unread("a", 2);
        let o = moving_back(&raw(4, &[]), a.clone(), base);
        assert!(o.unconfirmed("a", at(base, 40)));
        assert_eq!(o.entry("a").unwrap().state, EntryState::Unconfirmed);
        (o, a)
    }

    #[test]
    fn an_unconfirmed_message_stays_shown_and_counted_until_the_count_is_read_again() {
        let base = Instant::now();
        let (o, _) = left_unconfirmed(base);
        let without = raw(4, &[]);
        let early = base + Duration::from_millis(41_999);
        for read_start in [at(base, 41), early] {
            let shown = o.apply(&without, read_start);
            assert_eq!(ids(&shown), ["a"]);
            assert_eq!(shown.unread_count, 5);
        }

        let shown = o.apply(&without, at(base, 42));
        assert!(shown.items.is_empty());
        assert_eq!(shown.unread_count, 4);
    }

    #[test]
    fn once_read_again_an_unconfirmed_message_is_shown_only_as_the_inbox_lists_it() {
        let base = Instant::now();
        let a = unread("a", 2);
        let b = unread("b", 1);
        // Under its old id, under a new one, and not at all.
        for listed in [
            raw(5, &[a.clone(), b.clone()]),
            raw(5, &[moved(&a, "a2"), b.clone()]),
            raw(4, std::slice::from_ref(&b)),
        ] {
            let (o, _) = left_unconfirmed(base);
            for read_start in [at(base, 42), at(base, 90)] {
                let shown = o.apply(&listed, read_start);
                assert_eq!(ids(&shown), ids(&listed));
                assert_eq!(shown.unread_count, listed.unread_count);
            }
        }
    }

    #[test]
    fn a_new_inbox_id_listed_while_unconfirmed_is_not_shown_as_a_second_row() {
        let base = Instant::now();
        let (o, a) = left_unconfirmed(base);
        let shown = o.apply(&raw(5, &[moved(&a, "a2")]), at(base, 41));
        assert_eq!(ids(&shown), ["a"]);
        assert_eq!(shown.unread_count, 5);
    }

    #[test]
    fn a_move_back_left_in_doubt_asks_for_the_count_to_be_read_again() {
        let base = Instant::now();
        let o = moving_back(&raw(0, &[]), read("a", 2), base);
        let mut changes = o.subscribe();
        let mut rereads = o.subscribe_rereads();
        changes.borrow_and_update();
        rereads.borrow_and_update();

        assert!(o.unconfirmed("a", at(base, 40)));

        assert!(changes.has_changed().unwrap());
        assert!(rereads.has_changed().unwrap());
    }

    #[test]
    fn only_a_message_moving_back_can_be_left_unconfirmed() {
        let now = Instant::now();
        let o = ArchiveOverlay::new();
        assert!(!o.unconfirmed("a", now), "no entry");
        assert!(o.begin(unread("a", 2), now));
        assert!(!o.unconfirmed("a", now), "pending");
        assert!(o.archived("a", "arch-a", now));
        assert!(!o.unconfirmed("a", now), "archived");
        assert!(o.move_back("a", now));
        assert!(o.unconfirmed("a", now));
        assert!(!o.unconfirmed("a", now), "already");
        assert!(!o.restored("a", "a2", now));
        assert!(!o.move_back_failed("a", now));

        assert!(o.begin(unread("g", 1), now));
        assert!(o.gone("g", now));
        assert!(!o.unconfirmed("g", now), "gone");
    }

    #[test]
    fn an_unconfirmed_message_can_be_archived_again() {
        let base = Instant::now();

        // Before the count has been read again.
        let (o, a) = left_unconfirmed(base);
        assert!(o.begin(a, at(base, 41)));
        assert!(o.apply(&raw(4, &[]), at(base, 41)).items.is_empty());

        // And after it, with the Inbox listing the message.
        let (o, a) = left_unconfirmed(base);
        let listed = raw(5, std::slice::from_ref(&a));
        o.apply(&listed, at(base, 50));
        assert!(o.begin(a, at(base, 51)));
        let shown = o.apply(&listed, at(base, 52));
        assert!(shown.items.is_empty());
        assert_eq!(shown.unread_count, 4);
    }

    // ── Unread count ────────────────────────────────────────────────────────

    #[test]
    fn archiving_an_unread_message_lowers_the_count_at_once_and_a_read_one_does_not() {
        let base = Instant::now();
        let snap = raw(5, &[unread("a", 2), read("r", 1)]);

        let o = primed(&snap, base);
        assert!(o.begin(unread("a", 2), at(base, 1)));
        assert_eq!(o.apply(&snap, at(base, 2)).unread_count, 4);

        let o = primed(&snap, base);
        assert!(o.begin(read("r", 1), at(base, 1)));
        assert_eq!(o.apply(&snap, at(base, 2)).unread_count, 5);
    }

    #[test]
    fn the_count_is_not_dropped_twice_when_raw_already_reflects_the_move() {
        let base = Instant::now();
        let a = unread("a", 2);
        let o = primed(&raw(5, std::slice::from_ref(&a)), base);
        let moved = raw(4, &[]);

        assert!(o.begin(a, at(base, 1)));
        assert_eq!(o.apply(&moved, at(base, 3)).unread_count, 4);
        assert!(o.archived("a", "arch-a", at(base, 10)));
        assert_eq!(o.apply(&moved, at(base, 11)).unread_count, 4);
        assert_eq!(o.apply(&moved, at(base, 13)).unread_count, 4);
    }

    #[test]
    fn reads_between_commit_and_confirmation_neither_double_count_nor_bounce() {
        let base = Instant::now();
        let a = unread("a", 2);
        let o = primed(&raw(5, std::slice::from_ref(&a)), base);
        assert!(o.begin(a.clone(), at(base, 1)));

        // Read in flight: raw still includes the message, then reflects it.
        assert_eq!(
            o.apply(&raw(5, std::slice::from_ref(&a)), at(base, 3))
                .unread_count,
            4
        );
        assert_eq!(o.apply(&raw(4, &[]), at(base, 5)).unread_count, 4);
        assert!(o.archived("a", "arch-a", at(base, 10)));
        assert_eq!(o.apply(&raw(5, &[a]), at(base, 11)).unread_count, 4);
        assert_eq!(o.apply(&raw(4, &[]), at(base, 20)).unread_count, 4);
    }

    #[test]
    fn the_adjustment_starts_from_the_last_read_before_the_commit() {
        let base = Instant::now();
        let a = unread("a", 2);
        let o = primed(&raw(5, std::slice::from_ref(&a)), base);
        o.apply(&raw(8, std::slice::from_ref(&a)), at(base, 1));
        assert!(o.begin(a, at(base, 2)));
        assert_eq!(o.apply(&raw(7, &[]), at(base, 3)).unread_count, 7);
    }

    #[test]
    fn graphs_count_is_used_from_the_first_read_two_seconds_after_confirmation() {
        let base = Instant::now();
        let a = unread("a", 2);
        let o = primed(&raw(5, std::slice::from_ref(&a)), base);
        archive(&o, a, base); // confirmed at +10 s
        let newer = raw(9, &[]);
        let early = base + Duration::from_millis(11_999);
        assert_eq!(o.apply(&newer, early).unread_count, 4);
        assert_eq!(o.apply(&newer, at(base, 12)).unread_count, 9);
        assert_eq!(o.apply(&raw(3, &[]), at(base, 40)).unread_count, 3);
    }

    #[test]
    fn a_newer_entry_reconciling_does_not_disturb_an_older_pending_one() {
        let base = Instant::now();
        let (a, b) = (unread("a", 2), unread("b", 1));
        let o = primed(&raw(5, &[a.clone(), b.clone()]), base);
        assert!(o.begin(a.clone(), at(base, 1)));
        assert!(o.begin(b, at(base, 2)));
        assert_eq!(o.apply(&raw(5, &[]), at(base, 3)).unread_count, 3);
        assert!(o.archived("b", "arch-b", at(base, 4)));

        // b is reconciled; a is still pending.
        assert_eq!(
            o.apply(&raw(4, std::slice::from_ref(&a)), at(base, 10))
                .unread_count,
            3
        );
        assert_eq!(o.apply(&raw(4, &[a]), at(base, 15)).unread_count, 3);

        assert!(o.archived("a", "arch-a", at(base, 20)));
        assert_eq!(o.apply(&raw(3, &[]), at(base, 21)).unread_count, 3);
        assert_eq!(o.apply(&raw(7, &[]), at(base, 30)).unread_count, 7);
    }

    #[test]
    fn the_count_never_goes_negative() {
        let base = Instant::now();
        let a = unread("a", 2);
        let o = primed(&raw(0, std::slice::from_ref(&a)), base);
        assert!(o.begin(a, at(base, 1)));
        assert_eq!(o.apply(&raw(0, &[]), at(base, 2)).unread_count, 0);
    }

    #[test]
    fn a_read_taken_while_a_reconciled_move_was_in_flight_is_not_the_baseline() {
        let base = Instant::now();
        let (a, b) = (unread("a", 2), unread("b", 1));
        let o = primed(&raw(5, &[a.clone(), b.clone()]), base);
        assert!(o.begin(a, at(base, 10)));
        o.apply(&raw(5, &[]), at(base, 11));
        assert!(o.begin(b, at(base, 12)));
        assert!(o.archived("a", "arch-a", at(base, 12)));
        assert_eq!(o.apply(&raw(4, &[]), at(base, 15)).unread_count, 3);
    }

    #[test]
    fn an_archived_message_later_found_gone_does_not_change_the_count_again() {
        let base = Instant::now();
        let a = unread("a", 2);
        let o = primed(&raw(5, std::slice::from_ref(&a)), base);
        archive(&o, a, base);
        o.apply(&raw(4, &[]), at(base, 20));
        assert!(o.gone("a", at(base, 30)));
        assert_eq!(o.apply(&raw(6, &[]), at(base, 31)).unread_count, 6);
    }

    #[test]
    fn moving_back_a_reconciled_unread_message_raises_the_count_once() {
        let base = Instant::now();
        let a = unread("a", 2);
        let o = primed(&raw(5, std::slice::from_ref(&a)), base);
        archive(&o, a.clone(), base);
        assert_eq!(o.apply(&raw(4, &[]), at(base, 20)).unread_count, 4);

        assert!(o.move_back("a", at(base, 30)));
        assert_eq!(o.apply(&raw(4, &[]), at(base, 31)).unread_count, 5);
        // Graph reflects the move before we have confirmed it.
        assert_eq!(o.apply(&raw(5, &[]), at(base, 32)).unread_count, 5);
        assert!(o.restored("a", "a2", at(base, 33)));
        assert_eq!(o.apply(&raw(5, &[]), at(base, 34)).unread_count, 5);
        assert_eq!(o.apply(&raw(6, &[]), at(base, 40)).unread_count, 6);
    }

    #[test]
    fn moving_back_before_reconciliation_restores_the_original_count() {
        let base = Instant::now();
        let a = unread("a", 2);
        let snap = raw(5, std::slice::from_ref(&a));
        let o = primed(&snap, base);
        assert!(o.begin(a, at(base, 1)));
        assert!(o.archived("a", "arch-a", at(base, 2)));
        assert!(o.move_back("a", at(base, 3)));
        assert_eq!(o.apply(&snap, at(base, 3)).unread_count, 5);
    }

    #[test]
    fn moving_back_while_another_archive_is_settling_is_counted_once() {
        let base = Instant::now();
        let (a, b) = (unread("a", 2), unread("b", 1));
        let o = primed(&raw(5, &[a.clone(), b.clone()]), base);
        let shown = |count: usize, items: &[MailboxItem], secs: u64| {
            o.apply(&raw(count, items), at(base, secs)).unread_count
        };
        assert!(o.begin(a.clone(), at(base, 1)));
        assert!(o.archived("a", "arch-a", at(base, 2)));
        assert!(o.begin(b.clone(), at(base, 3)));
        assert_eq!(shown(4, std::slice::from_ref(&b), 5), 3);

        assert!(o.move_back("a", at(base, 6)));
        assert_eq!(shown(4, std::slice::from_ref(&b), 7), 4);

        assert!(o.archived("b", "arch-b", at(base, 8)));
        assert_eq!(shown(3, &[], 9), 4);
        assert!(o.restored("a", "a2", at(base, 9)));
        // Everything has settled: Graph's count is shown as it is.
        assert_eq!(shown(7, &[moved(&a, "a2")], 12), 7);
    }

    #[test]
    fn a_count_read_during_a_move_does_not_replace_the_one_from_before_it() {
        let base = Instant::now();
        let (a, b) = (unread("a", 2), unread("b", 1));
        let o = primed(&raw(5, &[a.clone(), b.clone()]), base);
        let shown = |count: usize, items: &[MailboxItem], secs: u64| {
            o.apply(&raw(count, items), at(base, secs)).unread_count
        };
        assert!(o.begin(a.clone(), at(base, 1)));
        assert_eq!(shown(5, &[a, b.clone()], 2), 4);
        assert!(o.begin(b.clone(), at(base, 3)));
        assert!(o.archived("a", "arch-a", at(base, 3)));
        assert_eq!(shown(4, std::slice::from_ref(&b), 5), 3);

        assert!(o.move_back("a", at(base, 6)));
        assert_eq!(shown(3, &[], 7), 4);
    }

    #[test]
    fn archiving_a_returned_message_again_while_another_archive_is_settling_is_counted_once() {
        let base = Instant::now();
        let (a, b) = (unread("a", 2), unread("b", 1));
        let o = primed(&raw(5, &[a.clone(), b.clone()]), base);
        let shown = |count: usize, items: &[MailboxItem], secs: u64| {
            o.apply(&raw(count, items), at(base, secs)).unread_count
        };
        assert!(o.begin(a.clone(), at(base, 1)));
        assert!(o.archived("a", "arch-a", at(base, 2)));
        assert_eq!(shown(4, std::slice::from_ref(&b), 4), 4);
        assert!(o.begin(b.clone(), at(base, 5)));
        assert!(o.move_back("a", at(base, 6)));
        assert!(o.restored("a", "a", at(base, 7)));
        assert_eq!(shown(5, &[a.clone(), b.clone()], 9), 4);

        assert!(o.begin(a.clone(), at(base, 10)));
        assert_eq!(shown(5, &[a, b], 11), 3);
    }

    // ── State ───────────────────────────────────────────────────────────────

    #[test]
    fn hiding_the_last_row_and_last_unread_reads_as_empty() {
        let base = Instant::now();
        let a = unread("a", 2);
        let snap = raw(1, std::slice::from_ref(&a));
        let o = primed(&snap, base);
        assert!(o.begin(a, at(base, 1)));
        assert_eq!(o.apply(&snap, at(base, 2)).state, SourceState::Empty);
    }

    #[test]
    fn hiding_every_row_is_not_empty_while_unread_mail_remains() {
        let base = Instant::now();
        let a = unread("a", 2);
        let snap = raw(3, std::slice::from_ref(&a));
        let o = primed(&snap, base);
        assert!(o.begin(a, at(base, 1)));
        assert_eq!(o.apply(&snap, at(base, 2)).state, SourceState::Fresh);
    }

    #[test]
    fn hiding_rows_never_turns_an_unhealthy_snapshot_healthy() {
        let base = Instant::now();
        let a = unread("a", 2);
        for state in [
            SourceState::Stale,
            SourceState::Error,
            SourceState::RateLimited,
            SourceState::Unauthenticated,
            SourceState::NotConfigured,
        ] {
            let mut snap = raw(1, std::slice::from_ref(&a));
            let o = primed(&snap, base);
            assert!(o.begin(a.clone(), at(base, 1)));
            snap.state = state;
            snap.error = Some("boom".into());
            let shown = o.apply(&snap, at(base, 2));
            assert_eq!(shown.state, state);
            assert_eq!(shown.error.as_deref(), Some("boom"));
        }
    }

    #[test]
    fn a_snapshot_with_a_moved_back_row_is_not_empty() {
        let base = Instant::now();
        let mut empty = raw(0, &[]);
        empty.state = SourceState::Empty;
        let o = primed(&empty, base);
        archive(&o, read("a", 2), base);
        assert!(o.move_back("a", at(base, 30)));
        let shown = o.apply(&empty, at(base, 31));
        assert_eq!(ids(&shown), ["a"]);
        assert_eq!(shown.state, SourceState::Fresh);
    }

    // ── Entries, handles, privacy ───────────────────────────────────────────

    #[test]
    fn an_entry_records_its_progress() {
        let base = Instant::now();
        let o = ArchiveOverlay::new();
        assert!(o.begin(unread("a", 2), at(base, 1)));
        let e = o.entry("a").unwrap();
        assert_eq!(e.state, EntryState::Pending);
        assert_eq!(e.original_id, "a");
        assert_eq!(e.committed_at, at(base, 1));
        assert!(e.archive_id.is_none() && e.confirmed_at.is_none());

        assert!(o.archived("a", "arch-a", at(base, 2)));
        let e = o.entry("a").unwrap();
        assert_eq!(e.state, EntryState::Archived);
        assert_eq!(e.archive_id.as_deref(), Some("arch-a"));
        assert_eq!(e.confirmed_at, Some(at(base, 2)));

        assert!(o.move_back("a", at(base, 3)));
        assert_eq!(o.entry("a").unwrap().state, EntryState::MovingBack);

        assert!(o.restored("a", "a2", at(base, 4)));
        let e = o.entry("a").unwrap();
        assert_eq!(e.state, EntryState::Restored);
        assert_eq!(e.inbox_id.as_deref(), Some("a2"));
        assert_eq!(e.confirmed_at, Some(at(base, 4)));
    }

    #[test]
    fn transitions_from_the_wrong_state_are_refused() {
        let now = Instant::now();
        let o = ArchiveOverlay::new();
        assert!(!o.archived("a", "x", now));
        assert!(!o.archive_failed("a"));
        assert!(!o.move_back("a", now));

        assert!(o.begin(unread("a", 2), now));
        assert!(!o.begin(unread("a", 2), now));
        assert!(!o.move_back("a", now));
        assert!(!o.restored("a", "a2", now));
        assert!(!o.move_back_failed("a", now));

        assert!(o.archived("a", "arch-a", now));
        assert!(!o.begin(unread("a", 2), now));
        assert!(!o.archive_failed("a"));
        assert!(!o.restored("a", "a2", now));

        assert!(o.move_back("a", now));
        assert!(!o.begin(unread("a", 2), now));

        assert!(o.begin(unread("g", 1), now));
        assert!(o.gone("g", now));
        assert!(!o.begin(unread("g", 1), now));
    }

    #[test]
    fn clones_share_entries_and_new_overlays_do_not() {
        let o = ArchiveOverlay::new();
        let clone = o.clone();
        assert!(o.begin(unread("a", 2), Instant::now()));
        assert!(clone.entry("a").is_some());
        assert!(ArchiveOverlay::new().entry("a").is_none());
    }

    #[test]
    fn subscribers_hear_of_each_successful_mutation_only() {
        let now = Instant::now();
        let o = ArchiveOverlay::new();
        let mut rx = o.subscribe();
        rx.borrow_and_update();
        let mut changed = || {
            let c = rx.has_changed().unwrap();
            rx.borrow_and_update();
            c
        };

        assert!(o.begin(unread("f", 1), now) && changed());
        assert!(o.archive_failed("f") && changed());
        assert!(o.begin(unread("a", 2), now) && changed());
        assert!(o.archived("a", "arch-a", now) && changed());
        assert!(o.move_back("a", now) && changed());
        assert!(o.move_back_failed("a", now) && changed());
        assert!(o.move_back("a", now) && changed());
        assert!(o.restored("a", "a2", now) && changed());
        assert!(o.begin(unread("g", 1), now) && changed());
        assert!(o.gone("g", now) && changed());

        assert!(!o.archive_failed("nope"));
        o.apply(&raw(0, &[]), now);
        assert!(!changed());
    }

    #[test]
    fn debug_output_never_contains_message_content() {
        let o = ArchiveOverlay::new();
        assert!(o.begin(unread("a", 2), Instant::now()));
        let printed = format!("{:?} {:#?}", o.entry("a").unwrap(), o);
        for secret in ["Secret subject", "Sender", "secret.example", "secret-link"] {
            assert!(!printed.contains(secret), "leaked {secret}: {printed}");
        }
    }
}
