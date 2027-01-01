//! New session from a device: the pure parts of the signed `session_create`
//! verb (`docs/new-session-from-devices.md`).
//!
//! The body is every field of the request but the host (which the signature
//! already names), in the order agent, project, model, effort, label. An absent
//! field is `"-\n"`; a present one is `"{byte length}:{value}\n"`, so absent
//! differs from empty and no value can run into the next. Signed with tag
//! [`SESSION_CREATE_TAG`].

use std::path::PathBuf;

use super::ActRefusal;
use crate::ipc::protocol::NewSessionGate;
use crate::model::ModelTarget;

/// The `tag` a `session_create` is signed for: there is no session yet.
pub const SESSION_CREATE_TAG: &str = "new_session";

/// The longest agent name a request may carry, in bytes.
const MAX_AGENT: usize = 64;
/// The longest project (a folder name) and model.
const MAX_NAME: usize = 256;
/// The longest effort word.
const MAX_EFFORT: usize = 32;
/// The longest label before it is cleaned and cut.
const MAX_LABEL: usize = 1024;

/// What a `DeviceActSessionCreate` names.
#[derive(Debug, Clone, Copy)]
pub struct SessionCreateBody<'a> {
    pub agent: &'a str,
    /// `None`: no codebase.
    pub project: Option<&'a str>,
    /// `None`: untouched.
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub label: Option<&'a str>,
    /// The frame held a field this verb does not have: `malformed`, since the
    /// signature does not cover it.
    pub has_extra: bool,
}

/// The bytes a `session_create`'s body hash covers.
pub fn session_create_body(b: &SessionCreateBody<'_>) -> String {
    [Some(b.agent), b.project, b.model, b.effort, b.label]
        .into_iter()
        .map(|field| match field {
            Some(value) => format!("{}:{value}\n", value.len()),
            None => "-\n".to_string(),
        })
        .collect()
}

/// An agent name, every field within its bound, and nothing else. Whether the
/// choices are on offer is the satellite's `choices_changed` to say.
pub fn session_create_shape_ok(b: &SessionCreateBody<'_>) -> bool {
    let within = |v: Option<&str>, max: usize| v.is_none_or(|v| v.len() <= max);
    is_agent_name(b.agent)
        && within(b.project, MAX_NAME)
        && within(b.model, MAX_NAME)
        && within(b.effort, MAX_EFFORT)
        && within(b.label, MAX_LABEL)
        && !b.has_extra
}

/// A name `create_focus` takes: 1 to 64 ASCII letters, digits, `:`, `_` or `-`.
pub fn is_agent_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_AGENT
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b":_-".contains(&b))
}

/// A tag the daemon made for a device's session: a short, plain slug.
pub fn is_session_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 80
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// What a device asked for, as the satellite checks it against what is on offer.
#[derive(Debug, Clone, Copy)]
pub struct SessionChoice<'a> {
    pub agent: &'a str,
    pub project: Option<&'a str>,
    pub model: Option<&'a str>,
    pub effort: Option<&'a str>,
    pub label: Option<&'a str>,
    /// The device's name, from this Mac's own acceptance record.
    pub device_name: &'a str,
}

/// A checked choice, ready to be started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionPlan {
    /// The tag proposed for the session: never derived from anything typed.
    pub tag: String,
    pub agent: String,
    /// The project folder; `None`: no codebase.
    pub project: Option<PathBuf>,
    /// The model to record for the focus; `None`: untouched.
    pub target: Option<ModelTarget>,
    /// The cleaned label.
    pub label: Option<String>,
    pub started_from: String,
}

type Finish = Box<dyn FnOnce(Result<String, ActRefusal>) + Send>;
type Recheck = Box<dyn Fn() -> Option<ActRefusal> + Send>;

/// Told how a start ended: the session's tag, or why there is none. Dropped
/// without being told (a panic, a shutdown), it says `may_have_reached`, which
/// the device is told as `lost`.
pub struct SessionDone(Option<Finish>, Option<Recheck>);

impl SessionDone {
    pub fn new(f: impl FnOnce(Result<String, ActRefusal>) + Send + 'static) -> Self {
        Self(Some(Box::new(f)), None)
    }

    /// Ask `gate` again when the start is about to make something.
    pub fn rechecked_by(mut self, gate: impl Fn() -> Option<ActRefusal> + Send + 'static) -> Self {
        self.1 = Some(Box::new(gate));
        self
    }

    /// May the session still be made? Preparing it can take seconds, long
    /// enough to switch the feature off or revoke the device.
    pub fn still_allowed(&self) -> Result<(), ActRefusal> {
        self.1.as_ref().and_then(|gate| gate()).map_or(Ok(()), Err)
    }

    pub fn finish(mut self, result: Result<String, ActRefusal>) {
        if let Some(f) = self.0.take() {
            f(result);
        }
    }
}

impl Drop for SessionDone {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f(Err(ActRefusal::MayHaveReached));
        }
    }
}

impl NewSessionGate {
    /// The refusal a verb is told, `None` when open.
    pub fn refusal(self) -> Option<ActRefusal> {
        match self {
            NewSessionGate::Open => None,
            NewSessionGate::SwitchedOff | NewSessionGate::Unknown => Some(ActRefusal::SessionsOff),
            NewSessionGate::NotPersonal => Some(ActRefusal::EgressMetadata),
            NewSessionGate::NotAccepted => Some(ActRefusal::NotAccepted),
        }
    }
}
