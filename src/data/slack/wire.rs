//! Slack on the local wire: the types the `slack_*` frames carry, and the
//! mapping from the source's [`SlackView`] and [`Message`]s into them.
//!
//! Every frame built here is `ServerClass::Sensitive`: it goes to the operator
//! app on this Mac and nowhere else. `Debug` on every type prints counts and
//! closed words, never a name, a text or a token.

use std::fmt;

use chrono::{DateTime, Timelike, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::credentials::SlackSecret;
use super::model::{ConvKind, FileRef, Message, Model, Ts};
use super::render::{self, Segment};
use super::source::{LiveOffReason, SignedOutReason, SlackView};
use crate::data::fred_needs_you::{
    FredSourceKind, FredSourceState, FredSourceStatus, FredStateReason, SlackInput,
};

/// Most conversations a `slack_state` frame carries.
pub const MAX_CONVERSATION_ROWS: usize = 500;
/// Most messages a `slack_conversation` frame carries.
pub const MAX_MESSAGES: usize = 50;

// ── the sign-in secret ───────────────────────────────────────────────────────

/// A token inside a `slack_sign_in` frame: moved into a [`SlackSecret`] when the
/// frame is decoded, `Debug` prints `<redacted>`, and nothing else can read it
/// but [`SignInToken::into_secret`].
#[derive(Clone, PartialEq, Eq)]
pub struct SignInToken(SlackSecret);

impl SignInToken {
    pub fn new(value: String) -> Self {
        Self(SlackSecret::new(value))
    }

    pub fn into_secret(self) -> SlackSecret {
        self.0
    }

    pub fn expose(&self) -> &str {
        self.0.expose()
    }
}

impl fmt::Debug for SignInToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// The only `Serialize` for a token: a client building the sign-in frame.
impl Serialize for SignInToken {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.0.expose())
    }
}

impl<'de> Deserialize<'de> for SignInToken {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d).map(Self::new)
    }
}

// ── closed vocabularies ──────────────────────────────────────────────────────

/// What a `slack_result` was about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlackOp {
    MarkRead,
    SignIn,
    SignOut,
    Conversation,
    #[serde(other)]
    Unknown,
}

/// Why a Slack request was refused. Closed; `Unknown` is a newer daemon's word.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlackRefusal {
    NotOperatorApp,
    NotSignedIn,
    BadTokenFormat,
    AuthFailed,
    MissingScopes,
    UnexpectedWriteScopes,
    KeychainDenied,
    KeychainUnavailable,
    UnsupportedHost,
    RateLimited,
    BeyondNewest,
    /// Mark read refused: older than what Slack already shows as read.
    MarkReadOlder,
    NotFound,
    Network,
    /// Mark read is not offered: the sign-in has no write permission. A local
    /// mark may still have been kept.
    MarkReadUnavailable,
    Other,
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlackConvKind {
    Im,
    Mpim,
    Public,
    Private,
    #[serde(other)]
    Unknown,
}

impl From<ConvKind> for SlackConvKind {
    fn from(k: ConvKind) -> Self {
        match k {
            ConvKind::Im => Self::Im,
            ConvKind::Mpim => Self::Mpim,
            ConvKind::Public => Self::Public,
            ConvKind::Private => Self::Private,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlackSection {
    Dms,
    Unread,
    Channels,
    #[serde(other)]
    Unknown,
}

// ── frames' parts ────────────────────────────────────────────────────────────

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackWorkspace {
    pub name: String,
    pub domain: String,
    pub team_id: String,
}

impl fmt::Debug for SlackWorkspace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SlackWorkspace(..)")
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackMe {
    pub user_id: String,
    #[serde(default)]
    pub name: String,
}

impl fmt::Debug for SlackMe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SlackMe(..)")
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackConversationRow {
    pub id: String,
    pub kind: SlackConvKind,
    pub name: String,
    #[serde(default)]
    pub is_ext_shared: bool,
    pub unread: u32,
    pub mentions: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_at: Option<Ts>,
    pub section: SlackSection,
}

impl fmt::Debug for SlackConversationRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlackConversationRow")
            .field("kind", &self.kind)
            .field("unread", &self.unread)
            .field("mentions", &self.mentions)
            .field("section", &self.section)
            .finish_non_exhaustive()
    }
}

/// A file named on a message: its name and type, never its contents or a link.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackFileWire {
    pub name: String,
    pub filetype: String,
}

/// [`Segment`] as it goes on the wire: `{ "t": "text", … }`. `Debug` is the
/// variant's word only: a segment is message text.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum SegmentWire {
    Text {
        text: String,
    },
    Mention {
        name: String,
    },
    Group {
        name: String,
    },
    Channel {
        name: String,
    },
    Link {
        url: String,
        label: String,
    },
    Emoji {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unicode: Option<String>,
        name: String,
    },
    Code {
        text: String,
    },
    Pre {
        text: String,
    },
    Bold {
        children: Vec<SegmentWire>,
    },
    Italic {
        children: Vec<SegmentWire>,
    },
    Strike {
        children: Vec<SegmentWire>,
    },
    #[serde(other)]
    Unknown,
}

impl fmt::Debug for SegmentWire {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Text { .. } => "Text(..)",
            Self::Mention { .. } => "Mention(..)",
            Self::Group { .. } => "Group(..)",
            Self::Channel { .. } => "Channel(..)",
            Self::Link { .. } => "Link(..)",
            Self::Emoji { .. } => "Emoji(..)",
            Self::Code { .. } => "Code(..)",
            Self::Pre { .. } => "Pre(..)",
            Self::Bold { .. } => "Bold(..)",
            Self::Italic { .. } => "Italic(..)",
            Self::Strike { .. } => "Strike(..)",
            Self::Unknown => "Unknown",
        })
    }
}

impl From<&Segment> for SegmentWire {
    fn from(s: &Segment) -> Self {
        let kids = |v: &[Segment]| v.iter().map(SegmentWire::from).collect();
        match s {
            Segment::Text(t) => Self::Text { text: t.clone() },
            Segment::Mention { name } => Self::Mention { name: name.clone() },
            Segment::Group { name } => Self::Group { name: name.clone() },
            Segment::Channel { name } => Self::Channel { name: name.clone() },
            Segment::Link { url, label } => Self::Link {
                url: url.clone(),
                label: label.clone(),
            },
            Segment::Emoji { unicode, name } => Self::Emoji {
                unicode: unicode.clone(),
                name: name.clone(),
            },
            Segment::Code(t) => Self::Code { text: t.clone() },
            Segment::Pre(t) => Self::Pre { text: t.clone() },
            Segment::Bold(v) => Self::Bold { children: kids(v) },
            Segment::Italic(v) => Self::Italic { children: kids(v) },
            Segment::Strike(v) => Self::Strike { children: kids(v) },
        }
    }
}

impl SegmentWire {
    /// The plain text of a segment list (what the Fred agent reads).
    pub fn plain(segments: &[SegmentWire]) -> String {
        let mut out = String::new();
        for s in segments {
            match s {
                Self::Text { text } | Self::Code { text } | Self::Pre { text } => {
                    out.push_str(text)
                }
                Self::Mention { name } => {
                    out.push('@');
                    out.push_str(name);
                }
                Self::Group { name } => {
                    out.push('@');
                    out.push_str(name);
                }
                Self::Channel { name } => {
                    out.push('#');
                    out.push_str(name);
                }
                Self::Link { label, .. } => out.push_str(label),
                Self::Emoji { unicode, name } => match unicode {
                    Some(u) => out.push_str(u),
                    None => {
                        out.push(':');
                        out.push_str(name);
                        out.push(':');
                    }
                },
                Self::Bold { children } | Self::Italic { children } | Self::Strike { children } => {
                    out.push_str(&Self::plain(children))
                }
                Self::Unknown => {}
            }
        }
        out
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlackMessageWire {
    pub ts: Ts,
    pub user_name: String,
    pub at: DateTime<Utc>,
    pub segments: Vec<SegmentWire>,
    #[serde(default)]
    pub edited: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_ts: Option<Ts>,
    #[serde(default)]
    pub reply_count: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<SlackFileWire>,
    #[serde(default)]
    pub mentions_me: bool,
}

impl fmt::Debug for SlackMessageWire {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlackMessageWire")
            .field("segments", &self.segments.len())
            .finish_non_exhaustive()
    }
}

// ── frames' bodies the server builds ─────────────────────────────────────────

/// What `slack_state` carries besides the status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlackStateBody {
    pub status: FredSourceStatus,
    pub workspace: Option<SlackWorkspace>,
    pub me: Option<SlackMe>,
    pub elsewhere_host: Option<String>,
    pub mark_read_available: bool,
    pub conversations: Vec<SlackConversationRow>,
}

/// Where this daemon stands on holding Slack.
#[derive(Clone, PartialEq, Eq)]
pub enum SlackHosting {
    /// This Mac may hold Slack: the source runs here.
    Here,
    /// `[agents.fred] slack_host` names another host. The name is this host's
    /// own config; nothing is learned from a peer.
    Elsewhere(String),
    /// No Keychain here (Linux).
    Unsupported,
}

impl fmt::Debug for SlackHosting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Here => f.write_str("Here"),
            Self::Elsewhere(_) => f.write_str("Elsewhere(..)"),
            Self::Unsupported => f.write_str("Unsupported"),
        }
    }
}

/// The view as the frames show it. Hosting overrides the source: a host that
/// does not run Slack says why, from its own configuration.
pub fn state_body(view: &SlackView, hosting: &SlackHosting) -> SlackStateBody {
    match hosting {
        SlackHosting::Here => {}
        SlackHosting::Elsewhere(host) => return not_here(FredStateReason::Elsewhere, Some(host)),
        SlackHosting::Unsupported => return not_here(FredStateReason::Unsupported, None),
    }
    let status = status_of(view);
    let mut rows: Vec<SlackConversationRow> = view
        .conversations
        .iter()
        .map(|c| SlackConversationRow {
            id: c.id.clone(),
            kind: c.kind.into(),
            name: c.name.clone(),
            is_ext_shared: c.is_ext_shared,
            unread: c.unread,
            mentions: c.mentions,
            latest_at: c.latest,
            section: if c.kind.is_dm() {
                SlackSection::Dms
            } else if c.unread > 0 {
                SlackSection::Unread
            } else {
                SlackSection::Channels
            },
        })
        .collect();
    // DMs, then unread channels, then the rest; newest first inside each.
    rows.sort_by(|a, b| {
        let rank = |s: SlackSection| match s {
            SlackSection::Dms => 0,
            SlackSection::Unread => 1,
            _ => 2,
        };
        rank(a.section)
            .cmp(&rank(b.section))
            .then(b.latest_at.cmp(&a.latest_at))
            .then(a.id.cmp(&b.id))
    });
    rows.truncate(MAX_CONVERSATION_ROWS);
    SlackStateBody {
        status,
        workspace: view.team.as_ref().map(|t| SlackWorkspace {
            name: t.name.clone(),
            domain: t.domain.clone(),
            team_id: t.id.clone(),
        }),
        me: view.me.as_ref().map(|(id, name)| SlackMe {
            user_id: id.clone(),
            name: name.clone().unwrap_or_default(),
        }),
        elsewhere_host: None,
        mark_read_available: view.mark_read_available,
        conversations: rows,
    }
}

fn not_here(reason: FredStateReason, host: Option<&String>) -> SlackStateBody {
    SlackStateBody {
        status: FredSourceStatus {
            source: FredSourceKind::Slack,
            state: FredSourceState::NotSetUp,
            checked_at: None,
            retry_at: None,
            failing_accounts: Vec::new(),
            has_data: false,
            reason: Some(reason),
        },
        workspace: None,
        me: None,
        elsewhere_host: host.cloned(),
        mark_read_available: false,
        conversations: Vec::new(),
    }
}

/// What Fred's Needs-you list reads from Slack: the status (with this host's
/// own reason when it does not run Slack) and, only when it does, the rows.
pub fn needs_you_input(view: &SlackView, hosting: &SlackHosting) -> SlackInput {
    let body = state_body(view, hosting);
    let rows = match hosting {
        SlackHosting::Here => view.input.rows.clone(),
        _ => Vec::new(),
    };
    SlackInput {
        status: body.status,
        rows,
    }
}

/// The source's status with its reason as the closed wire word.
pub fn status_of(view: &SlackView) -> FredSourceStatus {
    let mut status = view.input.status.clone();
    status.reason = view
        .reason
        .map(|r| match r {
            SignedOutReason::SignInEnded | SignedOutReason::ScopesRefused => {
                FredStateReason::SignInEnded
            }
            SignedOutReason::KeychainDenied => FredStateReason::KeychainDenied,
        })
        // "Live updates off" says why when Slack did (the view carries it only
        // in that state).
        .or(view.live_reason.map(|r| match r {
            LiveOffReason::SocketModeOff => FredStateReason::SocketModeOff,
            LiveOffReason::AppTokenInvalid => FredStateReason::AppTokenInvalid,
        }));
    status
}

// ── messages ─────────────────────────────────────────────────────────────────

/// One message as the Mac draws it. `model` resolves names; `me` is the
/// operator's user id (for `mentions_me`).
pub fn message_wire(m: &Message, model: &Model) -> SlackMessageWire {
    let names = |id: &str| model.user_name(id).map(str::to_owned);
    let segments = render::render(&m.text, &names)
        .iter()
        .map(SegmentWire::from)
        .collect();
    let mentions_me = model
        .me
        .as_ref()
        .is_some_and(|me| m.text.contains(&format!("<@{}", me.user_id)));
    SlackMessageWire {
        ts: m.ts,
        user_name: model
            .user_name(&m.user)
            .map(str::to_owned)
            .unwrap_or_else(|| "someone".to_owned()),
        // Whole seconds, like every other instant on the wire (a Swift decoder
        // without fractional seconds would refuse the frame).
        at: m
            .ts
            .to_utc()
            .with_nanosecond(0)
            .unwrap_or_else(|| m.ts.to_utc()),
        segments,
        edited: m.edited,
        thread_ts: m.thread_ts,
        reply_count: m.reply_count,
        files: m
            .files
            .iter()
            .map(|FileRef { name, filetype }| SlackFileWire {
                name: name.clone(),
                filetype: filetype.clone(),
            })
            .collect(),
        mentions_me,
    }
}

/// The scope names a refused sign-in lacks or has too many of. Scope names are
/// not secret.
pub fn scope_names(check: &super::client::ScopeCheck) -> (Vec<String>, Vec<String>) {
    (
        check.missing.iter().map(|s| (*s).to_owned()).collect(),
        check.unexpected.clone(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_debug_is_redacted_and_round_trips() {
        let t = SignInToken::new("xoxp-FAKE-1".into());
        assert_eq!(
            format!("{t:?} {:?}", Some(&t)),
            "<redacted> Some(<redacted>)"
        );
        let json = serde_json::to_string(&t).unwrap();
        let back: SignInToken = serde_json::from_str(&json).unwrap();
        assert_eq!(back.expose(), "xoxp-FAKE-1");
    }

    #[test]
    fn segments_use_the_t_tag() {
        let s = SegmentWire::Bold {
            children: vec![SegmentWire::Text { text: "x".into() }],
        };
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["t"], "bold");
        assert_eq!(SegmentWire::plain(&[s]), "x");
        let unknown: SegmentWire = serde_json::from_str(r#"{"t":"hologram"}"#).unwrap();
        assert_eq!(unknown, SegmentWire::Unknown);
    }
}
