//! What the notice engine keeps on disk: `~/.nostromo/mother-notices.json`
//! (`0600`, written atomically, a bad file kept as a `.bak` before anything
//! writes over it; see `origin::load_json`).
//!
//! It holds the global switch, each focus's mode, what waits for it (and why),
//! its cap and loop-guard counters, and per job the last state seen, the last
//! state accounted for (told, dropped or not sent) and the notice record the
//! feed shows. Titles and PR URLs of waiting items are in it, as in Mother's
//! own records; nothing here is ever logged. PR notices that wait (a PR a
//! focus opened itself: repository, number, URL and the one-line reason) are
//! kept per focus under `pr_focuses`, a key absent until one waits. The PRs a
//! focus owns and claims (`pr_claims`, by PR subject) are kept the same way:
//! absent while there are none, and only ever written with PR routing on.
//! What waits in the review lane (a review requested of the user, told to the
//! built-in Perri focus) is kept per focus under `review_focuses`, likewise
//! absent while empty and only ever written with `perri_review_wake` on.
//! What waits in the subscription lane (an event a focus subscribed to in the
//! user's configuration) is kept per focus under `subscription_focuses`,
//! likewise absent while empty and only ever written with `focus_subscriptions`
//! on. Per focus it holds the lane's counters and, per waiting (or handed-over,
//! not yet written) item, exactly: the derived subject (`subscription://<name>/`
//! then the calendar subject: the account label and hashed keys), the kinds, and
//! the facts `subscription` (the configuration's name for it), `definition` (a
//! hash of the subscription), `start` and `announced_at` (instants; an item
//! written before `announced_at` was kept has only the first three and is
//! restored without it). `announced_at` is validated on load as an instant and,
//! at confirmation, against the due rule's window (`start - lead <= it < start`,
//! and not after now) or the item is dropped `invalid`: someone who can edit this
//! file can choose that instant within the lead window and nothing else, so it
//! carries no text. Never a Graph id, a title or an instruction: after a restart every other fact is rebuilt from a
//! calendar read and the instruction from the configuration in force then, so
//! this file is not a source of text for anyone (see `State::confirm`).
//! The calendar entries already announced as starting soon (`calendar_announced`)
//! are kept the same way: absent while empty and only ever written with Fred's
//! calendar monitor on. Each holds the account label, the hashed instance key,
//! the start instant, the lead in minutes and the retracted and round markers;
//! never a Graph id.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use jonesy_core::EventItem;

use super::calendar_source::Announced;
use super::element::NoticeItem;
use super::pr_claims::PrClaimRecord;
use super::NoticeView;
use crate::mother::origin::{load_json_checked, write_private, NotifyLevel};

/// The file's name beside the session store.
pub const STORE_FILE: &str = "mother-notices.json";

/// `~/.nostromo/mother-notices.json`'s sibling of `store_path`.
pub fn path_beside(store_path: &Path) -> PathBuf {
    store_path.with_file_name(STORE_FILE)
}

fn on() -> bool {
    true
}

/// The whole file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Store {
    /// The global switch ("Notify sessions").
    #[serde(default = "on")]
    pub enabled: bool,
    #[serde(default)]
    pub focuses: BTreeMap<String, FocusRecord>,
    /// What waits for each focus in the PR lane (notices about a PR the focus
    /// opened itself), and that lane's cap and loop-guard counters. The switch
    /// is `focuses`' own: `mode` here is never read.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pr_focuses: BTreeMap<String, FocusRecord>,
    /// What waits for each focus in the review lane (a review requested of
    /// the user, told to the built-in Perri focus), and that lane's cap and
    /// loop-guard counters. Written only with `perri_review_wake` on; the
    /// switch is `focuses`' own.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub review_focuses: BTreeMap<String, FocusRecord>,
    /// What waits for each focus in the subscription lane, and that lane's cap
    /// and loop-guard counters. Written only with `focus_subscriptions` on; the
    /// switch is `focuses`' own.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub subscription_focuses: BTreeMap<String, FocusRecord>,
    /// The PRs a focus claimed (it opened them itself), by PR subject.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pr_claims: BTreeMap<String, PrClaimRecord>,
    /// Calendar entries already announced as starting soon (hashed keys).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub calendar_announced: Vec<Announced>,
    #[serde(default)]
    pub jobs: BTreeMap<String, JobRecord>,
}

impl Default for Store {
    fn default() -> Self {
        Self {
            enabled: true,
            focuses: BTreeMap::new(),
            pr_focuses: BTreeMap::new(),
            review_focuses: BTreeMap::new(),
            subscription_focuses: BTreeMap::new(),
            pr_claims: BTreeMap::new(),
            calendar_announced: Vec::new(),
            jobs: BTreeMap::new(),
        }
    }
}

/// One focus: its switch (`mode`; `None` is the default, Wake), when it was
/// last in a registry push or touched by a notice (`last_seen_ms`), what
/// waits for it (`bucket`) and its cap and loop-guard counters (`limits`).
/// Jonesy's record of an actor, kept under the names this file always had.
pub type FocusRecord = jonesy_core::ActorRecord<EventItem>;

/// What a notice says about a job beyond its state, as last seen.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    #[serde(default)]
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
}

/// One job.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct JobRecord {
    /// Mother's state when last seen.
    pub state: String,
    #[serde(default)]
    pub has_pr: bool,
    #[serde(default)]
    pub last_seen_ms: i64,
    /// When Mother says the job finished (epoch ms); `None` while it runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_ms: Option<i64>,
    /// Mother's state of the job when it was last accounted for: told,
    /// dropped, not sent, or recorded silently (bootstrap, a job nobody is
    /// told about). Kept apart from the notice's event token, which names PR
    /// and retry events that are no Mother state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accounted_state: Option<String>,
    /// Read from a store written before `accounted_state` existed: it held the
    /// last event token, so it says nothing about Mother's state. Never
    /// written; the engine turns it into `accounted_state` on load.
    #[serde(default, skip_serializing)]
    pub last_notified: Option<String>,
    /// The verified focus that queued it, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focus: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify: Option<NotifyLevel>,
    #[serde(default)]
    pub snapshot: Snapshot,
    /// The PR's end, once announced (`true` merged, `false` closed). This is
    /// MF2b's `pr_merged_notified` / `pr_closed_seen`: set when `pr_event` is
    /// accepted, so a relay event, a poll and a restart announce a PR once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_final: Option<bool>,
    #[serde(default)]
    pub notice: NoticeView,
}

/// A waiting item as the file may hold it: Jonesy's event item, or the notice
/// item a build before Jonesy's hub wrote.
#[derive(Deserialize)]
#[serde(untagged)]
enum StoredItem {
    Event(EventItem),
    Notice(NoticeItem),
}

impl From<StoredItem> for EventItem {
    fn from(item: StoredItem) -> Self {
        match item {
            StoredItem::Event(item) => item,
            StoredItem::Notice(item) => item.into(),
        }
    }
}

/// The file as read: [`Store`], with either shape of waiting item.
#[derive(Deserialize)]
struct StoreFile {
    #[serde(default = "on")]
    enabled: bool,
    #[serde(default)]
    focuses: BTreeMap<String, jonesy_core::ActorRecord<StoredItem>>,
    #[serde(default)]
    pr_focuses: BTreeMap<String, FocusRecord>,
    #[serde(default)]
    review_focuses: BTreeMap<String, FocusRecord>,
    #[serde(default)]
    subscription_focuses: BTreeMap<String, FocusRecord>,
    #[serde(default)]
    pr_claims: BTreeMap<String, PrClaimRecord>,
    #[serde(default)]
    calendar_announced: Vec<Announced>,
    #[serde(default)]
    jobs: BTreeMap<String, JobRecord>,
}

impl Default for StoreFile {
    fn default() -> Self {
        Self {
            enabled: true,
            focuses: BTreeMap::new(),
            pr_focuses: BTreeMap::new(),
            review_focuses: BTreeMap::new(),
            subscription_focuses: BTreeMap::new(),
            pr_claims: BTreeMap::new(),
            calendar_announced: Vec::new(),
            jobs: BTreeMap::new(),
        }
    }
}

/// The store at `path` and whether it was loaded. A file that is missing, or
/// present but unreadable or unparseable (kept as a `.bak`), loads nothing: the
/// engine's first look at the feed is then silent, as on a first run.
pub fn load(path: &Path) -> (Store, bool) {
    let (file, existed): (StoreFile, bool) = load_json_checked(path);
    let store = Store {
        enabled: file.enabled,
        focuses: file
            .focuses
            .into_iter()
            .map(|(tag, focus)| (tag, focus.map_items(EventItem::from)))
            .collect(),
        pr_focuses: file.pr_focuses,
        review_focuses: file.review_focuses,
        subscription_focuses: file.subscription_focuses,
        pr_claims: file.pr_claims,
        calendar_announced: file.calendar_announced,
        jobs: file.jobs,
    };
    (store, existed)
}

/// Write `store` to `path`. A failure is logged without content.
pub fn save(path: &Path, store: &Store) {
    if write_private(path, store).is_err() {
        tracing::warn!("mother notice state could not be written");
    }
}
