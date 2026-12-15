//! What survives a restart: Nostromo-local read marks and the threads he is in.
//! Ids and timestamps only, never a name, a channel name or a word of text.
//!
//! The file is `~/.nostromo/fred/slack-local.json` (0600, in a 0700 directory),
//! written through `token_store::persist` (atomic, unique temp names).

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::model::{Model, TrackedThread, Ts};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalThread {
    pub conversation: String,
    pub thread_ts: Ts,
    pub mine: bool,
    pub mentioned: bool,
    pub marker: Ts,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct LocalState {
    /// Conversation id to the local mark.
    #[serde(default)]
    pub cursors: BTreeMap<String, Ts>,
    #[serde(default)]
    pub threads: Vec<LocalThread>,
}

impl LocalState {
    /// Read the file; a missing or unreadable one is an empty state.
    pub fn load(path: &Path) -> LocalState {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        crate::data::token_store::persist(path, self)
    }

    /// The state the model holds now.
    pub fn of(model: &Model) -> LocalState {
        LocalState {
            cursors: model
                .conversations
                .values()
                .filter_map(|c| c.local_mark.map(|m| (c.id.clone(), m)))
                .collect(),
            threads: model
                .threads
                .iter()
                .map(|t| LocalThread {
                    conversation: t.conversation.clone(),
                    thread_ts: t.thread_ts,
                    mine: t.mine,
                    mentioned: t.mentioned,
                    marker: t.marker,
                })
                .collect(),
        }
    }

    /// Tracked threads for a fresh model.
    pub fn tracked_threads(&self) -> Vec<TrackedThread> {
        self.threads
            .iter()
            .map(|t| TrackedThread {
                conversation: t.conversation.clone(),
                thread_ts: t.thread_ts,
                mine: t.mine,
                mentioned: t.mentioned,
                marker: t.marker,
                latest_reply: t.marker.max(t.thread_ts),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::slack::model::{ConvKind, Conversation};
    use std::os::unix::fs::PermissionsExt;

    fn tmp() -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "nostromo-slack-local-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn round_trips_with_private_modes_and_no_content() {
        let dir = tmp().join("fred");
        let path = dir.join("slack-local.json");
        let mut m = Model::default();
        let mut c = Conversation::new("C1", ConvKind::Public);
        c.name = "NAME-SECRET".into();
        c.local_mark = Some(Ts::from_secs(77));
        m.conversations.insert("C1".into(), c);
        m.cache_user("U1", "PERSON-SECRET");
        m.track_thread("C1", Ts::from_secs(5), true, false, Ts::from_secs(9));
        let state = LocalState::of(&m);
        state.save(&path).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("SECRET"), "{text}");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(LocalState::load(&path), state);
        assert_eq!(state.tracked_threads().len(), 1);
        let _ = std::fs::remove_dir_all(tmp());
    }

    #[test]
    fn a_missing_or_corrupt_file_is_empty() {
        let dir = tmp();
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(
            LocalState::load(&dir.join("none.json")),
            LocalState::default()
        );
        std::fs::write(dir.join("bad.json"), "{not json").unwrap();
        assert_eq!(
            LocalState::load(&dir.join("bad.json")),
            LocalState::default()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
