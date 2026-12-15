//! The in-memory model of Fred's Slack conversations. It is never written to
//! disk: only ids and timestamps survive a restart (see `local_state.rs`).
//!
//! Debug output of the content-bearing types prints counts and ids' lengths,
//! never text, names or ids.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;

use chrono::{DateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};

/// Most messages kept per conversation; older ones are dropped.
pub const MAX_RECENT: usize = 200;
/// Most tracked threads; the least recent are evicted.
pub const MAX_TRACKED_THREADS: usize = 300;
/// Most cached user display names.
pub const MAX_USERS: usize = 5_000;

/// A Slack timestamp (`1700000000.000100`): seconds and microseconds, ordered
/// numerically. Slack uses it as a message id too.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Ts {
    secs: u64,
    micros: u32,
}

impl Ts {
    pub const ZERO: Ts = Ts { secs: 0, micros: 0 };
    pub const MAX: Ts = Ts {
        secs: u64::MAX,
        micros: 999_999,
    };

    pub fn parse(s: &str) -> Option<Ts> {
        let (secs, frac) = s.split_once('.').unwrap_or((s, ""));
        let secs: u64 = secs.parse().ok()?;
        let micros = if frac.is_empty() {
            0
        } else if frac.len() <= 6 && frac.bytes().all(|b| b.is_ascii_digit()) {
            frac.parse::<u32>().ok()? * 10u32.pow(6 - frac.len() as u32)
        } else {
            return None;
        };
        Some(Ts { secs, micros })
    }

    pub fn from_secs(secs: u64) -> Ts {
        Ts { secs, micros: 0 }
    }

    pub fn secs(self) -> u64 {
        self.secs
    }

    pub fn to_utc(self) -> DateTime<Utc> {
        Utc.timestamp_opt(
            self.secs.min(i64::MAX as u64 / 1000) as i64,
            self.micros * 1000,
        )
        .single()
        .unwrap_or_default()
    }

    /// The timestamp just before this one (a microsecond earlier).
    pub fn prev(self) -> Ts {
        match (self.secs, self.micros) {
            (0, 0) => Ts::ZERO,
            (s, 0) => Ts {
                secs: s - 1,
                micros: 999_999,
            },
            (s, m) => Ts {
                secs: s,
                micros: m - 1,
            },
        }
    }
}

impl fmt::Display for Ts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{:06}", self.secs, self.micros)
    }
}

impl fmt::Debug for Ts {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl Serialize for Ts {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Ts {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Ts::parse(&s).ok_or_else(|| serde::de::Error::custom("not a Slack timestamp"))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConvKind {
    Im,
    Mpim,
    Public,
    Private,
}

impl ConvKind {
    pub fn is_dm(self) -> bool {
        matches!(self, ConvKind::Im | ConvKind::Mpim)
    }
}

/// Where a conversation's read position comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadCursor {
    /// Slack's own `last_read` (plus a local mark when Mark read could not
    /// reach Slack).
    Slack,
    /// Slack does not expose `last_read` for this conversation: a Nostromo-local
    /// marker, set by Mark read and by the first sight of the conversation.
    Local,
}

#[derive(Clone, PartialEq, Eq)]
pub struct FileRef {
    pub name: String,
    pub filetype: String,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Message {
    pub ts: Ts,
    pub user: String,
    pub text: String,
    pub thread_ts: Option<Ts>,
    pub reply_count: u32,
    pub edited: bool,
    pub subtype: Option<String>,
    pub files: Vec<FileRef>,
}

impl fmt::Debug for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Message")
            .field("ts", &self.ts)
            .finish_non_exhaustive()
    }
}

impl Message {
    /// A thread reply that was not also sent to the channel.
    pub fn is_hidden_thread_reply(&self) -> bool {
        self.thread_ts.is_some_and(|t| t != self.ts)
            && self.subtype.as_deref() != Some("thread_broadcast")
    }

    /// Decode one message of a `history` / `replies` answer.
    pub fn from_json(v: &serde_json::Value) -> Option<Message> {
        let ts = Ts::parse(v.get("ts")?.as_str()?)?;
        let s = |k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_owned);
        Some(Message {
            ts,
            user: s("user").or_else(|| s("bot_id")).unwrap_or_default(),
            text: s("text").unwrap_or_default(),
            thread_ts: s("thread_ts").and_then(|t| Ts::parse(&t)),
            reply_count: v
                .get("reply_count")
                .and_then(|x| x.as_u64())
                .unwrap_or(0)
                .min(u32::MAX as u64) as u32,
            edited: v.get("edited").is_some(),
            subtype: s("subtype"),
            files: v
                .get("files")
                .and_then(|f| f.as_array())
                .map(|files| {
                    files
                        .iter()
                        .map(|f| FileRef {
                            name: f
                                .get("name")
                                .and_then(|x| x.as_str())
                                .unwrap_or_default()
                                .to_owned(),
                            filetype: f
                                .get("filetype")
                                .and_then(|x| x.as_str())
                                .unwrap_or_default()
                                .to_owned(),
                        })
                        .collect()
                })
                .unwrap_or_default(),
        })
    }
}

#[derive(Clone)]
pub struct Conversation {
    pub id: String,
    pub kind: ConvKind,
    /// The channel name, or the other members' display names for a DM.
    pub name: String,
    /// The other person of a 1:1 DM (a user id), to resolve `name`.
    pub peer: Option<String>,
    pub is_ext_shared: bool,
    /// Slack's own cursor.
    pub last_read: Option<Ts>,
    /// Nostromo-local mark (Mark read without write scopes, or the cursor of a
    /// channel Slack gives no `last_read` for).
    pub local_mark: Option<Ts>,
    pub latest_seen: Option<Ts>,
    pub unread: u32,
    pub mentions: u32,
    /// `unread_count_display` from the last `conversations.info`, when given.
    pub info_unread: Option<u32>,
    /// Newest first is not guaranteed; kept sorted oldest → newest.
    pub recent: VecDeque<Message>,
    pub cursor: ReadCursor,
    /// `conversations.info` has answered at least once.
    pub informed: bool,
}

impl fmt::Debug for Conversation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Conversation")
            .field("kind", &self.kind)
            .field("unread", &self.unread)
            .field("mentions", &self.mentions)
            .finish_non_exhaustive()
    }
}

impl Conversation {
    pub fn new(id: &str, kind: ConvKind) -> Self {
        Conversation {
            id: id.to_owned(),
            kind,
            name: String::new(),
            peer: None,
            is_ext_shared: false,
            last_read: None,
            local_mark: None,
            latest_seen: None,
            unread: 0,
            mentions: 0,
            info_unread: None,
            recent: VecDeque::new(),
            cursor: ReadCursor::Slack,
            informed: false,
        }
    }

    /// Messages with a timestamp above this are unread.
    pub fn effective_cursor(&self) -> Ts {
        match self.cursor {
            ReadCursor::Slack => self
                .last_read
                .unwrap_or(Ts::ZERO)
                .max(self.local_mark.unwrap_or(Ts::ZERO)),
            // No mark yet: nothing is unread until the first sight sets one.
            ReadCursor::Local => self.local_mark.unwrap_or(Ts::MAX),
        }
    }

    /// Add (or replace) messages, keep the window sorted and bounded, and move
    /// `latest_seen`.
    pub fn absorb(&mut self, msgs: impl IntoIterator<Item = Message>) {
        for m in msgs {
            if self.latest_seen.is_none_or(|l| m.ts > l) && m.thread_ts.is_none_or(|t| t == m.ts) {
                self.latest_seen = Some(m.ts);
            }
            match self.recent.iter().position(|x| x.ts == m.ts) {
                Some(i) => self.recent[i] = m,
                None => self.recent.push_back(m),
            }
        }
        self.recent.make_contiguous().sort_by_key(|m| m.ts);
        while self.recent.len() > MAX_RECENT {
            self.recent.pop_front();
        }
    }

    pub fn remove(&mut self, ts: Ts) {
        self.recent.retain(|m| m.ts != ts);
    }

    /// Newest message the model holds, thread replies included.
    pub fn newest_held(&self) -> Option<Ts> {
        self.recent.back().map(|m| m.ts)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedThread {
    pub conversation: String,
    pub thread_ts: Ts,
    /// He started the thread or replied in it.
    pub mine: bool,
    /// He was mentioned in it.
    pub mentioned: bool,
    /// Nostromo-local read marker.
    pub marker: Ts,
    pub latest_reply: Ts,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Me {
    pub user_id: String,
    pub groups: Vec<String>,
}

#[derive(Clone, PartialEq, Eq, Default)]
pub struct Team {
    pub id: String,
    pub name: String,
    pub domain: String,
}

/// `Debug` prints the group count only: the user id is not for logs.
impl fmt::Debug for Me {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Me")
            .field("groups", &self.groups.len())
            .finish_non_exhaustive()
    }
}

/// `Debug` prints nothing of the workspace (not its name, domain or id).
impl fmt::Debug for Team {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Team").finish_non_exhaustive()
    }
}

#[derive(Default)]
pub struct Model {
    pub me: Option<Me>,
    pub team: Option<Team>,
    pub conversations: BTreeMap<String, Conversation>,
    pub threads: Vec<TrackedThread>,
    users: HashMap<String, String>,
    user_order: VecDeque<String>,
    /// Custom emoji names (no urls).
    pub emoji: HashSet<String>,
}

impl fmt::Debug for Model {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Model")
            .field("conversations", &self.conversations.len())
            .field("threads", &self.threads.len())
            .finish_non_exhaustive()
    }
}

impl Model {
    pub fn user_name(&self, id: &str) -> Option<&str> {
        self.users.get(id).map(String::as_str)
    }

    pub fn has_user(&self, id: &str) -> bool {
        self.users.contains_key(id)
    }

    pub fn cache_user(&mut self, id: &str, name: &str) {
        if self.users.insert(id.to_owned(), name.to_owned()).is_none() {
            self.user_order.push_back(id.to_owned());
            while self.users.len() > MAX_USERS {
                if let Some(old) = self.user_order.pop_front() {
                    self.users.remove(&old);
                }
            }
        }
    }

    pub fn users_len(&self) -> usize {
        self.users.len()
    }

    /// Drop every piece of Slack content: conversations, names, emoji, the
    /// workspace. Tracked threads and their markers are ids and timestamps
    /// only, and stay.
    pub fn reset_content(&mut self) {
        self.me = None;
        self.team = None;
        self.conversations.clear();
        self.users.clear();
        self.user_order.clear();
        self.emoji.clear();
    }

    pub fn thread_mut(&mut self, conv: &str, thread_ts: Ts) -> Option<&mut TrackedThread> {
        self.threads
            .iter_mut()
            .find(|t| t.conversation == conv && t.thread_ts == thread_ts)
    }

    /// Start tracking a thread (or update how it is tracked). A new thread
    /// starts with its marker at the newest reply seen, so history does not
    /// flood Needs you; `mine`/`mentioned` only ever turn on here.
    pub fn track_thread(
        &mut self,
        conv: &str,
        thread_ts: Ts,
        mine: bool,
        mentioned: bool,
        initial_marker: Ts,
    ) {
        if let Some(t) = self.thread_mut(conv, thread_ts) {
            t.mine |= mine;
            t.mentioned |= mentioned;
            return;
        }
        self.threads.push(TrackedThread {
            conversation: conv.to_owned(),
            thread_ts,
            mine,
            mentioned,
            marker: initial_marker,
            latest_reply: initial_marker.max(thread_ts),
        });
        if self.threads.len() > MAX_TRACKED_THREADS {
            // Least recent: the one whose newest activity is oldest.
            if let Some(i) = self
                .threads
                .iter()
                .enumerate()
                .min_by_key(|(_, t)| t.latest_reply.max(t.thread_ts))
                .map(|(i, _)| i)
            {
                self.threads.remove(i);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_of_me_and_team_prints_no_id_or_workspace_name() {
        let me = Me {
            user_id: "U0LEAKME".into(),
            groups: vec!["S0LEAK".into()],
        };
        let team = Team {
            id: "T0LEAK".into(),
            name: "LEAKTEAM".into(),
            domain: "leak-domain".into(),
        };
        for printed in [
            format!("{me:?}"),
            format!("{me:#?}"),
            format!("{team:?}"),
            format!("{team:#?}"),
        ] {
            assert!(!printed.contains("LEAK"), "Debug leaked: {printed}");
            assert!(!printed.contains("leak"), "Debug leaked: {printed}");
        }
    }

    #[test]
    fn ts_parses_orders_and_prints_canonically() {
        let a = Ts::parse("1700000000.000100").unwrap();
        let b = Ts::parse("1700000000.0001").unwrap();
        assert_eq!(a, b);
        assert_eq!(a.to_string(), "1700000000.000100");
        assert!(Ts::parse("1700000000.5").unwrap() > a);
        assert!(Ts::parse("9.9").unwrap() < Ts::parse("10.1").unwrap());
        assert_eq!(Ts::parse("0"), Some(Ts::ZERO));
        assert!(Ts::parse("nope").is_none());
        assert!(Ts::parse("1.1234567").is_none());
    }

    #[test]
    fn recent_is_bounded_and_sorted() {
        let mut c = Conversation::new("C1", ConvKind::Public);
        let msg = |n: u64| Message {
            ts: Ts::from_secs(n),
            user: "U1".into(),
            text: String::new(),
            thread_ts: None,
            reply_count: 0,
            edited: false,
            subtype: None,
            files: vec![],
        };
        c.absorb((1..=250).rev().map(msg));
        assert_eq!(c.recent.len(), MAX_RECENT);
        assert_eq!(c.recent.front().unwrap().ts, Ts::from_secs(51));
        assert_eq!(c.latest_seen, Some(Ts::from_secs(250)));
    }

    #[test]
    fn tracked_threads_are_bounded_least_recent_first() {
        let mut m = Model::default();
        for n in 1..=(MAX_TRACKED_THREADS as u64 + 5) {
            m.track_thread("C1", Ts::from_secs(n), true, false, Ts::from_secs(n));
        }
        assert_eq!(m.threads.len(), MAX_TRACKED_THREADS);
        assert!(m.thread_mut("C1", Ts::from_secs(1)).is_none());
        assert!(m.thread_mut("C1", Ts::from_secs(305)).is_some());
    }

    #[test]
    fn user_cache_is_bounded() {
        let mut m = Model::default();
        for n in 0..(MAX_USERS + 10) {
            m.cache_user(&format!("U{n}"), "x");
        }
        assert_eq!(m.users_len(), MAX_USERS);
        assert!(!m.has_user("U0"));
    }

    #[test]
    fn reset_keeps_thread_ids_and_drops_content() {
        let mut m = Model::default();
        m.cache_user("U1", "Pat");
        m.conversations
            .insert("C1".into(), Conversation::new("C1", ConvKind::Public));
        m.track_thread("C1", Ts::from_secs(5), true, false, Ts::from_secs(5));
        m.reset_content();
        assert!(m.conversations.is_empty() && !m.has_user("U1"));
        assert_eq!(m.threads.len(), 1);
    }

    #[test]
    fn debug_never_prints_text() {
        let msg = Message {
            ts: Ts::from_secs(1),
            user: "U-SECRET".into(),
            text: "TEXT-SECRET".into(),
            thread_ts: None,
            reply_count: 0,
            edited: false,
            subtype: None,
            files: vec![],
        };
        let s = format!("{msg:?}");
        assert!(!s.contains("SECRET"), "{s}");
    }
}
