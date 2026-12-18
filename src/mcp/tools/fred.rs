//! Fred-scoped MCP tool handlers.
//!
//! ## Tools
//! - `fred.list_unread_emails()` — unread items from `fred_mailbox_rx`
//! - `fred.list_calendar_events({ date? })` — events from `fred_calendar_rx`
//! - `fred.get_state()` — composite mailbox + calendar summary
//! - `fred.list_slack()` / `fred.read_slack_conversation({ conversation, thread_ts?, limit? })`
//!   — Slack, read only, and answered to Fred's own session alone (see
//!   [`slack_caller_allowed`]). No tool marks read, signs in or out, or posts.

use chrono::{DateTime, NaiveDate, Utc};
use serde_json::{json, Value};

use crate::data::{
    fred_calendar::CalendarSnapshot,
    fred_mailbox::{AccountStatus, MailboxSnapshot},
    fred_needs_you::{needs_you, read_wake_flags, Freshness, SourceInputs},
    graph_client::DeviceFlowPrompt,
    work::model::SourceState,
};
use crate::mcp::state::McpSharedState;

/// Input for `fred.list_calendar_events`.
#[derive(serde::Deserialize, Default)]
pub struct CalendarEventsInput {
    /// Optional ISO date to filter events.  Omit for today's events.
    pub date: Option<String>,
}

/// State of a Fred source, read straight from its snapshot.
struct SourceView {
    state: SourceState,
    updated_at: Option<DateTime<Utc>>,
    reason: Option<String>,
    auth: Option<Value>,
    /// Per-account status in multi-account mode; empty in legacy mode.
    accounts: Vec<Value>,
}

impl SourceView {
    fn loading() -> Self {
        SourceView {
            state: SourceState::Loading,
            updated_at: None,
            reason: None,
            auth: None,
            accounts: Vec::new(),
        }
    }
}

/// The sign-in prompt as MCP shows it — never a token.
///
/// A browser (Google) prompt's URL carries `state`, `login_hint` (the email),
/// `client_id` and the PKCE challenge, so the agent gets `kind` and `account`
/// instead. Device-code prompts are unchanged: URL, code and expiry only.
fn auth_json(p: &DeviceFlowPrompt) -> Value {
    if p.kind != "browser" {
        return json!({
            "verification_uri": p.verification_uri,
            "user_code": p.user_code,
            "expires_at": p.expires_at,
        });
    }
    let mut out = json!({ "kind": p.kind, "expires_at": p.expires_at });
    if let Some(a) = &p.account {
        out["account"] = json!(a);
    }
    out
}

fn accounts_json(accounts: &[AccountStatus]) -> Vec<Value> {
    accounts
        .iter()
        .map(|a| {
            json!({
                "label": a.account,
                "provider": a.provider,
                "state": a.state,
                "error": a.error,
                "retry_at": a.retry_at,
            })
        })
        .collect()
}

fn mailbox_view(snap: Option<&MailboxSnapshot>) -> SourceView {
    let Some(snap) = snap else {
        return SourceView::loading();
    };
    SourceView {
        state: snap.state,
        updated_at: snap.updated_at,
        reason: snap.error.clone(),
        auth: snap.auth_prompt.as_ref().map(auth_json),
        accounts: accounts_json(&snap.accounts),
    }
}

fn calendar_view(snap: Option<&CalendarSnapshot>) -> SourceView {
    let Some(snap) = snap else {
        return SourceView::loading();
    };
    SourceView {
        state: snap.state,
        updated_at: snap.updated_at,
        reason: snap.error.clone(),
        auth: snap.auth_prompt.as_ref().map(auth_json),
        accounts: accounts_json(&snap.accounts),
    }
}

fn severity(state: SourceState) -> u8 {
    state.severity()
}

/// The overall state of Fred: the worse of the two sources. When both are
/// healthy but differ (fresh + empty), something is there: `fresh`.
fn composite_state(mailbox: &SourceView, calendar: &SourceView) -> SourceState {
    let worst = if severity(calendar.state) > severity(mailbox.state) {
        calendar
    } else {
        mailbox
    };
    if severity(worst.state) == 0 && mailbox.state != calendar.state {
        SourceState::Fresh
    } else {
        worst.state
    }
}

/// `(overall state, unread count, today's event count)` read straight from the
/// snapshots — for summaries that must not serialise the whole mailbox.
pub(crate) fn summary(state: &McpSharedState) -> (SourceState, usize, usize) {
    let mailbox = state.fred_mailbox_rx.borrow();
    let calendar = state.fred_calendar_rx.borrow();
    let overall = composite_state(
        &mailbox_view(mailbox.as_ref()),
        &calendar_view(calendar.as_ref()),
    );
    (
        overall,
        mailbox.as_ref().map_or(0, |s| s.unread_count),
        calendar.as_ref().map_or(0, meeting_count),
    )
}

/// Today's meetings: cancelled events are listed but not counted.
fn meeting_count(snap: &CalendarSnapshot) -> usize {
    snap.events
        .iter()
        .filter(|e| !e.is_cancelled && e.status != "cancelled")
        .count()
}

fn ser<T: serde::Serialize>(v: &T) -> Value {
    serde_json::to_value(v)
        .unwrap_or_else(|e| json!({ "error": "serialization_failed", "detail": e.to_string() }))
}

/// Handle `fred.list_unread_emails()`.
///
/// Returns `{ state, updated_at, reason?, auth?, unread_count, items }`.
/// `items` are the unread `MailboxItem`s. A fetch that failed or has not
/// completed is reported through `state`, never as an empty list alone.
pub fn list_unread_emails(state: &McpSharedState) -> Value {
    let borrow = state.fred_mailbox_rx.borrow();
    let view = mailbox_view(borrow.as_ref());
    let (unread_count, items) = match borrow.as_ref() {
        Some(snap) => (
            snap.unread_count,
            snap.items.iter().filter(|i| !i.is_read).collect(),
        ),
        None => (0, Vec::new()),
    };
    let mut out = json!({
        "state": view.state,
        "updated_at": view.updated_at,
        "unread_count": unread_count,
        "items": ser(&items),
    });
    insert_reason_auth(&mut out, &view);
    out
}

/// Handle `fred.list_calendar_events({ date? })`.
///
/// - If `date` is omitted, returns all events in today's calendar snapshot.
/// - If `date` is provided, parses it as `YYYY-MM-DD` and filters to events
///   whose `start` date matches.  Bad dates return `{"error": "bad_date"}`.
///
/// Returns `{ state, updated_at, reason?, events }`.
pub fn list_calendar_events(state: &McpSharedState, input: &CalendarEventsInput) -> Value {
    let target_date: Option<NaiveDate> = match &input.date {
        Some(d) => match NaiveDate::parse_from_str(d, "%Y-%m-%d") {
            Ok(nd) => Some(nd),
            Err(_) => return json!({ "error": "bad_date", "provided": d }),
        },
        None => None,
    };

    let borrow = state.fred_calendar_rx.borrow();
    let view = calendar_view(borrow.as_ref());
    let events: Vec<_> = borrow
        .as_ref()
        .map(|snap| {
            snap.events
                .iter()
                .filter(|ev| match target_date {
                    Some(td) => ev.start.map(|s| s.date_naive() == td).unwrap_or(false),
                    None => true,
                })
                .collect()
        })
        .unwrap_or_default();
    let mut out = json!({
        "state": view.state,
        "updated_at": view.updated_at,
        "events": ser(&events),
    });
    insert_reason_auth(&mut out, &view);
    out
}

/// Handle `fred.get_state()`.
///
/// Returns `{ state, updated_at, reason?, auth?, unread_count,
/// today_event_count, mailbox, calendar, mailbox_state, calendar_state,
/// needs_you, sources }`.
/// `state` is the worse of the mailbox and calendar states.
pub fn get_state(state: &McpSharedState) -> Value {
    let mailbox_borrow = state.fred_mailbox_rx.borrow();
    let mailbox = mailbox_view(mailbox_borrow.as_ref());
    let (unread_count, mailbox_items) = match mailbox_borrow.as_ref() {
        Some(snap) => (snap.unread_count, ser(&snap.items)),
        None => (0, Value::Array(vec![])),
    };
    drop(mailbox_borrow);

    let calendar_borrow = state.fred_calendar_rx.borrow();
    let calendar = calendar_view(calendar_borrow.as_ref());
    let (today_event_count, calendar_events) = match calendar_borrow.as_ref() {
        Some(snap) => (meeting_count(snap), ser(&snap.events)),
        None => (0, Value::Array(vec![])),
    };
    drop(calendar_borrow);

    let (mailbox_state, calendar_state) = (mailbox.state, calendar.state);
    let (mailbox_accounts, calendar_accounts) =
        (mailbox.accounts.clone(), calendar.accounts.clone());
    let composite = composite_state(&mailbox, &calendar);
    let worst = if severity(calendar_state) > severity(mailbox_state) {
        calendar
    } else {
        mailbox
    };
    let (needs_you, sources) = needs_you_view(state);
    let mut out = json!({
        "state": composite,
        "updated_at": worst.updated_at,
        "unread_count": unread_count,
        "today_event_count": today_event_count,
        "mailbox": mailbox_items,
        "calendar": calendar_events,
        "mailbox_state": mailbox_state,
        "calendar_state": calendar_state,
        "needs_you": needs_you,
        "sources": sources,
    });
    insert_reason_auth(&mut out, &worst);
    // Both sources' per-account status, whichever one is "worst".
    if let Some(obj) = out.as_object_mut() {
        obj.remove("accounts");
        if !mailbox_accounts.is_empty() {
            obj.insert("accounts".into(), json!(mailbox_accounts));
        }
        if !calendar_accounts.is_empty() {
            obj.insert("calendar_accounts".into(), json!(calendar_accounts));
        }
    }
    out
}

/// The Needs-you list (rows, badge count, summary) and each source's state in
/// the closed vocabulary, computed by the same rules as the frame the Mac gets.
fn needs_you_view(state: &McpSharedState) -> (Value, Value) {
    let mailbox = state.fred_mailbox_rx.borrow();
    let calendar = state.fred_calendar_rx.borrow();
    let (list, sources) = needs_you(
        &SourceInputs {
            mailbox: mailbox.as_ref(),
            calendar: calendar.as_ref(),
        },
        Utc::now(),
        &read_wake_flags(&state.fred_waking),
        &Freshness::daemon(),
    );
    (
        json!({
            "rows": ser(&list.rows),
            "count": list.count,
            "summary": list.summary,
        }),
        ser(&sources),
    )
}

fn insert_reason_auth(out: &mut Value, view: &SourceView) {
    let Some(obj) = out.as_object_mut() else {
        return;
    };
    if let Some(r) = &view.reason {
        obj.insert("reason".into(), json!(r));
    }
    if let Some(a) = &view.auth {
        obj.insert("auth".into(), a.clone());
    }
    if !view.accounts.is_empty() {
        obj.insert("accounts".into(), json!(view.accounts));
    }
}

// ── Slack (read only; Fred's own session only) ────────────────────────────────

/// The tag of Fred's own session.
const FRED_TAG: &str = "fred";

/// What a refused Slack tool call says.
pub const SLACK_ONLY_FRED: &str = "Slack is only available to Fred";

/// Is the caller Fred's own session? The tag is the caller's own `pty_id`;
/// unlike the focus-scoped tools there is no `view_id` to name another one.
pub fn slack_caller_allowed(pty_id: Option<&str>) -> bool {
    pty_id == Some(FRED_TAG)
}

fn slack_refused() -> Value {
    json!({ "error": SLACK_ONLY_FRED })
}

/// Handle `fred.list_slack()`: Slack's state, the conversations with their
/// counts and the Slack rows of Needs you.
pub fn list_slack(pty_id: Option<&str>) -> Value {
    if !slack_caller_allowed(pty_id) {
        return slack_refused();
    }
    let Some(service) = crate::data::slack::service::slack_service() else {
        return json!({ "error": "unsupported_host" });
    };
    let body = service.state();
    let input = service.needs_you_input();
    json!({
        "state": body.status.state,
        "reason": body.status.reason,
        "checked_at": body.status.checked_at,
        "workspace": body.workspace.as_ref().map(|w| &w.name),
        "elsewhere_host": body.elsewhere_host,
        "conversations": body.conversations.iter().map(|c| json!({
            "id": c.id,
            "kind": c.kind,
            "name": c.name,
            "unread": c.unread,
            "mentions": c.mentions,
            "section": c.section,
        })).collect::<Vec<_>>(),
        "needs_you": ser(&input.rows),
    })
}

/// Most characters of one message `fred.read_slack_conversation` returns: with
/// the 50-message cap it bounds the tool's output.
pub const SLACK_MESSAGE_CHAR_CAP: usize = 4000;

/// `text` cut to [`SLACK_MESSAGE_CHAR_CAP`] characters, with an ellipsis when cut.
fn capped_message_text(text: String) -> String {
    match text.char_indices().nth(SLACK_MESSAGE_CHAR_CAP) {
        None => text,
        Some((cut, _)) => format!("{}…", &text[..cut]),
    }
}

/// Input for `fred.read_slack_conversation`.
#[derive(serde::Deserialize)]
pub struct SlackConversationInput {
    pub conversation: String,
    #[serde(default)]
    pub thread_ts: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
}

/// Handle `fred.read_slack_conversation`: the latest messages of a
/// conversation (or thread), oldest first, as plain text.
pub async fn read_slack_conversation(
    input: &SlackConversationInput,
    pty_id: Option<&str>,
) -> Value {
    use crate::data::slack::service::ConversationRead;
    use crate::data::slack::wire::SegmentWire;
    if !slack_caller_allowed(pty_id) {
        return slack_refused();
    }
    let Some(service) = crate::data::slack::service::slack_service() else {
        return json!({ "error": "unsupported_host" });
    };
    let limit = input.limit.unwrap_or(20).clamp(1, 50) as usize;
    match service
        .read_conversation(&input.conversation, input.thread_ts.as_deref(), None, limit)
        .await
    {
        ConversationRead::Refused(reason) => json!({ "error": reason }),
        ConversationRead::Messages {
            messages, has_more, ..
        } => json!({
            "conversation": input.conversation,
            "has_more": has_more,
            "messages": messages.iter().map(|m| json!({
                "ts": m.ts,
                "from": m.user_name,
                "at": m.at,
                "text": capped_message_text(SegmentWire::plain(&m.segments)),
                "edited": m.edited,
                "thread_ts": m.thread_ts,
                "reply_count": m.reply_count,
                "files": m.files.iter().map(|f| json!({"name": f.name, "filetype": f.filetype})).collect::<Vec<_>>(),
                "mentions_me": m.mentions_me,
            })).collect::<Vec<_>>(),
        }),
    }
}

#[cfg(test)]
mod slack_cap_tests {
    use super::*;

    #[test]
    fn one_message_is_cut_to_the_character_cap_and_a_short_one_is_not() {
        let short = "short ünïcode text".to_string();
        assert_eq!(capped_message_text(short.clone()), short);

        let exactly = "é".repeat(SLACK_MESSAGE_CHAR_CAP);
        assert_eq!(capped_message_text(exactly.clone()), exactly);

        let long = "é".repeat(SLACK_MESSAGE_CHAR_CAP * 5);
        let cut = capped_message_text(long);
        assert_eq!(cut.chars().count(), SLACK_MESSAGE_CHAR_CAP + 1);
        assert!(cut.ends_with('…'));
    }
}
