//! The unread, mention and Needs-you rules: pure functions over the model.
//!
//! * **Unread** (conversation): a DM or group DM uses Slack's
//!   `unread_count_display` when given (never below what the messages held
//!   show); a channel counts messages newer than its cursor except his own,
//!   thread replies not sent to the channel, and join/leave/topic/bot-admin
//!   subtypes.
//! * **Mentions**: unread messages containing `<@ME>` or `<!subteam^G>` for one
//!   of his groups. `@here`, `@channel` and `@everyone` never count.
//! * **Rows**: `slack_dm` (a DM or group DM with unread), `slack_mention` (an
//!   unread mentioning channel message), `slack_thread` (a tracked thread with
//!   a reply, not his, newer than the local marker).

use crate::data::fred_needs_you::{FredSourceKind, NeedsYouKind, NeedsYouRow};

use super::model::{Conversation, Me, Message, Model, Ts};
use super::render;

/// Longest title of a row, in characters.
pub const TITLE_CHARS: usize = 140;

const SKIPPED_SUBTYPES: [&str; 8] = [
    "channel_join",
    "channel_leave",
    "group_join",
    "group_leave",
    "channel_topic",
    "channel_purpose",
    "bot_add",
    "bot_remove",
];

/// Does `text` mention him, directly or through one of his user groups?
/// `@here`, `@channel` and `@everyone` never do.
pub fn mentions_me(text: &str, me: &Me) -> bool {
    let direct =
        |id: &str| text.contains(&format!("<@{id}>")) || text.contains(&format!("<@{id}|"));
    let group = |g: &str| {
        text.contains(&format!("<!subteam^{g}>")) || text.contains(&format!("<!subteam^{g}|"))
    };
    direct(&me.user_id) || me.groups.iter().any(|g| group(g))
}

/// Would this message count as unread if it is newer than the cursor? (Not his
/// own, not a thread reply kept out of the channel, not a join/leave/topic.)
pub fn counts_as_unread(m: &Message, me: &Me) -> bool {
    m.user != me.user_id
        && !m.is_hidden_thread_reply()
        && !m
            .subtype
            .as_deref()
            .is_some_and(|s| SKIPPED_SUBTYPES.contains(&s))
}

/// The unread messages of a conversation, oldest first.
pub fn unread_messages<'a>(c: &'a Conversation, me: &'a Me) -> impl Iterator<Item = &'a Message> {
    let cursor = c.effective_cursor();
    c.recent
        .iter()
        .filter(move |m| m.ts > cursor && counts_as_unread(m, me))
}

/// `(unread, mentions)` for a conversation.
pub fn counts(c: &Conversation, me: &Me) -> (u32, u32) {
    let held = unread_messages(c, me).count() as u32;
    let mentions = unread_messages(c, me)
        .filter(|m| mentions_me(&m.text, me))
        .count() as u32;
    let unread = if c.kind.is_dm() {
        // Slack's own count, unless a local mark has moved past what it knew.
        let slack_count_valid = c
            .local_mark
            .is_none_or(|m| c.last_read.is_some_and(|l| m <= l));
        match c.info_unread {
            Some(n) if slack_count_valid => n.max(held),
            _ => held,
        }
    } else {
        held
    };
    (unread, mentions)
}

/// Refresh `unread` and `mentions` of one conversation.
pub fn recount(c: &mut Conversation, me: &Me) {
    (c.unread, c.mentions) = counts(c, me);
}

/// Refresh `unread` and `mentions` of every conversation.
pub fn recompute(model: &mut Model) {
    let Some(me) = model.me.clone() else { return };
    for c in model.conversations.values_mut() {
        recount(c, &me);
    }
}

/// How much of a message is rendered for a title: markup shrinks (a mention
/// becomes a short name), so a few times the title, and no more, so hostile text
/// of tens of thousands of characters costs the same as an ordinary message.
const TITLE_INPUT_CHARS: usize = 4 * TITLE_CHARS;

/// A row title: the message's text without markup, cut to [`TITLE_CHARS`].
fn title_of(m: &Message, model: &Model) -> String {
    let names = |id: &str| model.user_name(id).map(str::to_owned);
    let head = render::truncate_chars(&m.text, TITLE_INPUT_CHARS);
    let plain = render::to_plain(&render::render(&head, &names));
    let plain = plain.split_whitespace().collect::<Vec<_>>().join(" ");
    render::truncate_chars(&plain, TITLE_CHARS)
}

fn sender_of(m: &Message, model: &Model) -> String {
    model
        .user_name(&m.user)
        .map(str::to_owned)
        .unwrap_or_else(|| "someone".to_owned())
}

fn row(id: String, kind: NeedsYouKind, title: String, from: String, at: Ts) -> NeedsYouRow {
    NeedsYouRow {
        id,
        source: FredSourceKind::Slack,
        kind,
        title,
        from: Some(from),
        at: Some(at.to_utc()),
        account: None,
        web_link: None,
        join_url: None,
        dimmed: false,
    }
}

/// The Needs-you rows the model holds, unsorted (the Needs-you rules order them).
pub fn needs_you_rows(model: &Model) -> Vec<NeedsYouRow> {
    let Some(me) = &model.me else {
        return Vec::new();
    };
    let mut rows = Vec::new();
    for c in model.conversations.values() {
        if c.kind.is_dm() {
            if c.unread == 0 {
                continue;
            }
            let newest = unread_messages(c, me).last();
            let (title, from, at) = match newest {
                Some(m) => (title_of(m, model), sender_of(m, model), m.ts),
                None => (
                    String::new(),
                    c.peer
                        .as_deref()
                        .and_then(|p| model.user_name(p))
                        .unwrap_or("someone")
                        .to_owned(),
                    c.latest_seen.unwrap_or(Ts::ZERO),
                ),
            };
            rows.push(row(
                format!("slack:{}", c.id),
                NeedsYouKind::SlackDm,
                title,
                from,
                at,
            ));
        } else {
            for m in unread_messages(c, me).filter(|m| mentions_me(&m.text, me)) {
                rows.push(row(
                    format!("slack:{}:{}", c.id, m.ts),
                    NeedsYouKind::SlackMention,
                    title_of(m, model),
                    sender_of(m, model),
                    m.ts,
                ));
            }
        }
    }
    for t in &model.threads {
        if !(t.mine || t.mentioned) {
            continue;
        }
        let Some(c) = model.conversations.get(&t.conversation) else {
            continue;
        };
        let newest = c.recent.iter().rfind(|m| {
            m.thread_ts == Some(t.thread_ts)
                && m.ts != t.thread_ts
                && m.ts > t.marker
                && m.user != me.user_id
        });
        if let Some(m) = newest {
            rows.push(row(
                format!("slack:{}:{}:thread", t.conversation, t.thread_ts),
                NeedsYouKind::SlackThread,
                title_of(m, model),
                sender_of(m, model),
                m.ts,
            ));
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::slack::model::{ConvKind, ReadCursor};

    fn me() -> Me {
        Me {
            user_id: "UME".into(),
            groups: vec!["SGRP".into()],
        }
    }

    fn msg(secs: u64, user: &str, text: &str) -> Message {
        Message {
            ts: Ts::from_secs(secs),
            user: user.into(),
            text: text.into(),
            thread_ts: None,
            reply_count: 0,
            edited: false,
            subtype: None,
            files: vec![],
        }
    }

    fn chan(last_read: u64, msgs: Vec<Message>) -> Conversation {
        let mut c = Conversation::new("C1", ConvKind::Public);
        c.last_read = Some(Ts::from_secs(last_read));
        c.absorb(msgs);
        c
    }

    #[test]
    fn mentions_direct_and_group_with_or_without_label() {
        let m = me();
        assert!(mentions_me("hi <@UME>", &m));
        assert!(mentions_me("hi <@UME|me>", &m));
        assert!(mentions_me("ping <!subteam^SGRP>", &m));
        assert!(mentions_me("ping <!subteam^SGRP|@oncall>", &m));
        assert!(!mentions_me("ping <!subteam^SOTHER>", &m));
        assert!(!mentions_me("<@UMEXTRA>", &m));
        for broadcast in ["<!here>", "<!channel>", "<!everyone>", "<!here|here>"] {
            assert!(!mentions_me(broadcast, &m), "{broadcast}");
        }
    }

    #[test]
    fn channel_unread_excludes_own_hidden_replies_and_noise() {
        let m = me();
        let mut reply = msg(13, "UX", "in thread");
        reply.thread_ts = Some(Ts::from_secs(5));
        let mut broadcast = msg(14, "UX", "also to channel");
        broadcast.thread_ts = Some(Ts::from_secs(5));
        broadcast.subtype = Some("thread_broadcast".into());
        let mut join = msg(15, "UX", "joined");
        join.subtype = Some("channel_join".into());
        let c = chan(
            10,
            vec![
                msg(9, "UX", "old"),
                msg(11, "UX", "counts"),
                msg(12, "UME", "mine"),
                reply,
                broadcast,
                join,
            ],
        );
        assert_eq!(counts(&c, &m), (2, 0));
    }

    #[test]
    fn channel_mentions_count_only_unread_mentions() {
        let m = me();
        let c = chan(
            10,
            vec![
                msg(9, "UX", "<@UME> old"),
                msg(11, "UX", "<@UME> new"),
                msg(12, "UX", "<!here> hello"),
                msg(13, "UX", "<!subteam^SGRP> team"),
                msg(14, "UME", "<@UME> my own"),
            ],
        );
        assert_eq!(counts(&c, &m), (3, 2));
    }

    #[test]
    fn dm_uses_slacks_count_but_never_less_than_held_messages() {
        let m = me();
        let mut c = Conversation::new("D1", ConvKind::Im);
        c.last_read = Some(Ts::from_secs(10));
        c.info_unread = Some(4);
        c.absorb([msg(11, "UX", "a")]);
        assert_eq!(counts(&c, &m).0, 4);
        c.info_unread = Some(0);
        assert_eq!(counts(&c, &m).0, 1, "a message newer than Slack's count");
        c.info_unread = None;
        assert_eq!(counts(&c, &m).0, 1);
    }

    #[test]
    fn local_mark_never_hides_a_newer_slack_message() {
        let m = me();
        let mut c = chan(10, vec![msg(11, "UX", "a"), msg(21, "UX", "b")]);
        c.local_mark = Some(Ts::from_secs(15));
        assert_eq!(counts(&c, &m).0, 1, "only the message after the mark");
        // Slack's cursor moved past the local mark: Slack wins.
        c.last_read = Some(Ts::from_secs(30));
        assert_eq!(counts(&c, &m).0, 0);
        // A message newer than both is unread.
        c.absorb([msg(31, "UX", "c")]);
        assert_eq!(counts(&c, &m).0, 1);
    }

    #[test]
    fn dm_local_mark_overrides_a_stale_slack_count() {
        let m = me();
        let mut c = Conversation::new("D1", ConvKind::Im);
        c.last_read = Some(Ts::from_secs(10));
        c.info_unread = Some(2);
        c.absorb([msg(11, "UX", "a"), msg(12, "UX", "b")]);
        c.local_mark = Some(Ts::from_secs(12));
        assert_eq!(counts(&c, &m).0, 0);
    }

    #[test]
    fn local_cursor_conversations_start_read_and_follow_the_mark() {
        let m = me();
        let mut c = chan(0, vec![msg(11, "UX", "a")]);
        c.cursor = ReadCursor::Local;
        assert_eq!(counts(&c, &m).0, 0, "no mark yet: nothing is unread");
        c.local_mark = Some(Ts::from_secs(10));
        assert_eq!(counts(&c, &m).0, 1);
        c.local_mark = Some(Ts::from_secs(11));
        assert_eq!(counts(&c, &m).0, 0);
    }

    fn model_with(c: Conversation) -> Model {
        let mut model = Model::default();
        model.me = Some(me());
        model.cache_user("UX", "Pat");
        model.conversations.insert(c.id.clone(), c);
        recompute(&mut model);
        model
    }

    #[test]
    fn rows_for_dm_mention_and_thread_and_none_for_noise() {
        let mut dm = Conversation::new("D1", ConvKind::Im);
        dm.last_read = Some(Ts::from_secs(10));
        dm.absorb([msg(11, "UX", "first"), msg(12, "UX", "*newest* <@UME>")]);
        let mut model = model_with(dm);
        let mut ch = chan(
            10,
            vec![
                msg(11, "UX", "<@UME> look"),
                msg(12, "UX", "<!here> hi"),
                msg(13, "UX", "plain"),
                msg(14, "UME", "<@UME> own"),
            ],
        );
        ch.id = "C2".into();
        model.conversations.insert("C2".into(), ch);
        // A thread he replied in, with a foreign reply after his marker.
        let mut c3 = chan(10, vec![]);
        c3.id = "C3".into();
        let mut r1 = msg(21, "UX", "reply");
        r1.thread_ts = Some(Ts::from_secs(5));
        let mut r2 = msg(22, "UME", "mine");
        r2.thread_ts = Some(Ts::from_secs(5));
        c3.absorb([r1, r2]);
        model.conversations.insert("C3".into(), c3);
        model.track_thread("C3", Ts::from_secs(5), true, false, Ts::from_secs(20));
        recompute(&mut model);

        let mut rows = needs_you_rows(&model);
        rows.sort_by(|a, b| a.id.cmp(&b.id));
        let ids: Vec<(&str, NeedsYouKind)> = rows.iter().map(|r| (r.id.as_str(), r.kind)).collect();
        assert_eq!(
            ids,
            vec![
                ("slack:C2:11.000000", NeedsYouKind::SlackMention),
                ("slack:C3:5.000000:thread", NeedsYouKind::SlackThread),
                ("slack:D1", NeedsYouKind::SlackDm),
            ]
        );
        let dm_row = rows.iter().find(|r| r.id == "slack:D1").unwrap();
        assert_eq!(dm_row.title, "newest @someone");
        assert_eq!(dm_row.from.as_deref(), Some("Pat"));
        assert!(rows.iter().all(|r| r.source == FredSourceKind::Slack));
    }

    #[test]
    fn rows_leave_when_the_cursor_or_marker_passes_them() {
        let mut model = model_with(chan(10, vec![msg(11, "UX", "<@UME> look")]));
        assert_eq!(needs_you_rows(&model).len(), 1);
        model.conversations.get_mut("C1").unwrap().last_read = Some(Ts::from_secs(11));
        recompute(&mut model);
        assert!(needs_you_rows(&model).is_empty());

        let mut c = chan(10, vec![]);
        let mut r = msg(21, "UX", "reply");
        r.thread_ts = Some(Ts::from_secs(5));
        c.absorb([r]);
        let mut model = model_with(c);
        model.track_thread("C1", Ts::from_secs(5), true, false, Ts::from_secs(20));
        assert_eq!(needs_you_rows(&model).len(), 1);
        model.thread_mut("C1", Ts::from_secs(5)).unwrap().marker = Ts::from_secs(21);
        assert!(needs_you_rows(&model).is_empty());
    }

    #[test]
    fn title_is_cut_to_140_characters() {
        let long = "é".repeat(300);
        let mut dm = Conversation::new("D1", ConvKind::Im);
        dm.absorb([msg(11, "UX", &long)]);
        let model = model_with(dm);
        let rows = needs_you_rows(&model);
        assert_eq!(rows[0].title.chars().count(), TITLE_CHARS);
    }

    #[test]
    fn untracked_or_unmentioned_threads_make_no_row() {
        let mut c = chan(10, vec![]);
        let mut r = msg(21, "UX", "reply");
        r.thread_ts = Some(Ts::from_secs(5));
        c.absorb([r]);
        let mut model = model_with(c);
        assert!(needs_you_rows(&model).is_empty());
        model.track_thread("C1", Ts::from_secs(5), false, false, Ts::from_secs(0));
        assert!(needs_you_rows(&model).is_empty());
    }
}
