//! A stateful fake of the Microsoft Graph mail writes Fred makes, on
//! `wiremock`. It serves message moves between Inbox and Archive and records
//! every write. No test calls the real Graph.
//!
//! Include with `#[path = "support/fake_graph.rs"] mod fake_graph;`.
//!
//! Point both `GraphOptions::graph_base` and `login_base` at [`FakeGraph::uri`].
//! The fake answers only non-GET requests, at the lowest mock priority, so a
//! test's own mocks on [`FakeGraph::server`] (extra reads, OAuth answers) win.
#![allow(dead_code)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use percent_encoding::percent_decode_str;
use serde_json::{json, Value};
use wiremock::http::Method;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

/// Longer than any client limit a test would set.
const NEVER: Duration = Duration::from_secs(3600);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Folder {
    Inbox,
    Archive,
}

impl Folder {
    /// The well-known folder name, as sent in `destinationId`.
    pub fn name(self) -> &'static str {
        match self {
            Folder::Inbox => "inbox",
            Folder::Archive => "archive",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        [Folder::Inbox, Folder::Archive]
            .into_iter()
            .find(|f| f.name() == name)
    }
}

#[derive(Clone, Debug)]
pub struct FakeMail {
    pub id: String,
    pub subject: String,
    /// The sender's address.
    pub sender: String,
    pub is_read: bool,
    pub received: DateTime<Utc>,
}

/// What the next move does instead of behaving normally. Every variant but
/// `Delay` leaves the message where it was.
#[derive(Clone, Debug)]
pub enum MoveOutcome {
    /// The normal answer, late. The move IS applied, so a delay past the
    /// client's limit is a timeout that hides a successful move.
    Delay(Duration),
    /// 401.
    Unauthorized,
    /// 403 `ErrorAccessDenied`.
    Forbidden,
    /// 404 with this error code.
    NotFound(String),
    /// 429, with `Retry-After` in seconds when given.
    Throttled(Option<u64>),
    /// Any 5xx status.
    ServerError(u16),
    /// No answer within any client limit, and the move is not applied.
    Timeout,
}

/// One non-GET request the server received, whoever answered it.
#[derive(Clone, Debug)]
pub struct Write {
    pub method: String,
    /// As sent, still percent-encoded.
    pub path: String,
    pub body: String,
    pub authorization: Option<String>,
    pub prefer: Option<String>,
}

impl Write {
    /// A token or device-code POST, as opposed to a Graph write.
    pub fn is_oauth(&self) -> bool {
        self.method == "POST"
            && (self.path.ends_with("/oauth2/v2.0/token")
                || self.path.ends_with("/oauth2/v2.0/devicecode"))
    }
}

struct Stored {
    seed_id: String,
    folder: Folder,
    /// `id` is the current one.
    mail: FakeMail,
}

#[derive(Default)]
struct State {
    messages: Vec<Stored>,
    outcomes: VecDeque<MoveOutcome>,
    moves: u64,
    /// How late every unscripted move and scripted refusal answers.
    latency: Duration,
    /// The sender name and body preview a moved message is answered with.
    sender: Option<(String, String)>,
}

impl State {
    fn seeded(&self, seed_id: &str) -> &Stored {
        self.messages
            .iter()
            .find(|m| m.seed_id == seed_id)
            .unwrap_or_else(|| panic!("no fake message {seed_id}"))
    }

    /// Move `id` to `to` under a new id, as Graph does.
    fn apply_move(&mut self, id: &str, to: Folder) -> ResponseTemplate {
        let sender = self.sender.clone();
        let Some(m) = self.messages.iter_mut().find(|m| m.mail.id == id) else {
            return error(404, "ErrorItemNotFound");
        };
        self.moves += 1;
        m.mail.id = format!("AAMkfake-moved-{}=", self.moves);
        m.folder = to;
        let mut body = resource(m);
        if let Some((name, preview)) = sender {
            body["from"]["emailAddress"]["name"] = name.into();
            body["bodyPreview"] = preview.into();
        }
        ResponseTemplate::new(201).set_body_json(body)
    }
}

fn resource(m: &Stored) -> Value {
    json!({
        "id": m.mail.id,
        "subject": m.mail.subject,
        "from": {"emailAddress": {"name": m.mail.sender, "address": m.mail.sender}},
        "isRead": m.mail.is_read,
        "receivedDateTime": m.mail.received.to_rfc3339_opts(SecondsFormat::Secs, true),
        "parentFolderId": m.folder.name(),
    })
}

fn error(status: u16, code: &str) -> ResponseTemplate {
    ResponseTemplate::new(status)
        .set_body_json(json!({"error": {"code": code, "message": format!("fake Graph: {code}")}}))
}

/// The decoded message id of a `/me/messages/{id}/move` path.
fn move_target(path: &str) -> Option<String> {
    let id = path.strip_prefix("/me/messages/")?.strip_suffix("/move")?;
    if id.is_empty() || id.contains('/') {
        return None;
    }
    Some(percent_decode_str(id).decode_utf8().ok()?.into_owned())
}

struct FakeResponder {
    state: Arc<Mutex<State>>,
}

impl Respond for FakeResponder {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        // Refusals come first: they never change state or use up an outcome.
        let Some(id) = move_target(req.url.path()).filter(|_| req.method == Method::POST) else {
            return error(405, "UnsupportedByFake");
        };
        let destination = serde_json::from_slice::<Value>(&req.body)
            .ok()
            .and_then(|b| b["destinationId"].as_str().and_then(Folder::from_name));
        let Some(to) = destination else {
            return error(400, "ErrorInvalidRequest");
        };

        let mut state = self.state.lock().unwrap();
        let latency = state.latency;
        match state.outcomes.pop_front() {
            None => state.apply_move(&id, to).set_delay(latency),
            Some(MoveOutcome::Delay(d)) => state.apply_move(&id, to).set_delay(d),
            Some(MoveOutcome::Timeout) => error(504, "GatewayTimeout").set_delay(NEVER),
            Some(refusal) => refuse(refusal).set_delay(latency),
        }
    }
}

/// The answer of an outcome that refuses the move.
fn refuse(outcome: MoveOutcome) -> ResponseTemplate {
    match outcome {
        MoveOutcome::Unauthorized => error(401, "InvalidAuthenticationToken"),
        MoveOutcome::Forbidden => error(403, "ErrorAccessDenied"),
        MoveOutcome::NotFound(code) => error(404, &code),
        MoveOutcome::Throttled(secs) => {
            let r = error(429, "TooManyRequests");
            match secs {
                Some(s) => r.insert_header("Retry-After", s.to_string().as_str()),
                None => r,
            }
        }
        MoveOutcome::ServerError(status) => error(status, "InternalServerError"),
        MoveOutcome::Delay(_) | MoveOutcome::Timeout => unreachable!("not a refusal"),
    }
}

pub struct FakeGraph {
    server: MockServer,
    state: Arc<Mutex<State>>,
}

impl FakeGraph {
    pub async fn start() -> Self {
        let state = Arc::new(Mutex::new(State::default()));
        let server = MockServer::start().await;
        Mock::given(|r: &Request| r.method != Method::GET)
            .respond_with(FakeResponder {
                state: state.clone(),
            })
            .with_priority(u8::MAX)
            .mount(&server)
            .await;
        Self { server, state }
    }

    /// Both `graph_base` and `login_base`.
    pub fn uri(&self) -> String {
        self.server.uri()
    }

    /// For mounting a test's own reads and OAuth answers.
    pub fn server(&self) -> &MockServer {
        &self.server
    }

    /// The messages in the Inbox now, under their current ids, for a test's own
    /// read mocks. Holds the state only, so a mock mounted on
    /// [`server`](Self::server) may own it.
    pub fn inbox_reader(&self) -> impl Fn() -> Vec<FakeMail> + Clone + Send + Sync + 'static {
        let state = self.state.clone();
        move || {
            let state = state.lock().unwrap();
            state
                .messages
                .iter()
                .filter(|m| m.folder == Folder::Inbox)
                .map(|m| m.mail.clone())
                .collect()
        }
    }

    pub fn seed(&self, folder: Folder, mail: FakeMail) {
        let mut state = self.state.lock().unwrap();
        assert!(
            state
                .messages
                .iter()
                .all(|m| m.seed_id != mail.id && m.mail.id != mail.id),
            "fake message {} already seeded",
            mail.id
        );
        state.messages.push(Stored {
            seed_id: mail.id.clone(),
            folder,
            mail,
        });
    }

    /// Where the message seeded as `seed_id` is now.
    pub fn folder_of(&self, seed_id: &str) -> Folder {
        self.state.lock().unwrap().seeded(seed_id).folder
    }

    /// The id Graph knows the message seeded as `seed_id` by now.
    pub fn current_id(&self, seed_id: &str) -> String {
        self.state.lock().unwrap().seeded(seed_id).mail.id.clone()
    }

    /// Answer moves from now on with this sender name (in place of the
    /// address) and this `bodyPreview`, as real Graph carries both.
    pub fn set_move_sender(&self, name: &str, preview: &str) {
        self.state.lock().unwrap().sender = Some((name.into(), preview.into()));
    }

    /// Make unscripted moves and refusals answer this late from now on.
    pub fn set_move_latency(&self, latency: Duration) {
        self.state.lock().unwrap().latency = latency;
    }

    /// Move the message seeded as `seed_id` as another mail client would: it
    /// gets a new id, and no write is recorded.
    pub fn move_elsewhere(&self, seed_id: &str, to: Folder) {
        let mut state = self.state.lock().unwrap();
        let id = state.seeded(seed_id).mail.id.clone();
        state.apply_move(&id, to);
    }

    /// Whether a message is known by a given id now, for a test's own read
    /// mock. Holds the state only, like [`inbox_reader`](Self::inbox_reader).
    pub fn id_reader(&self) -> impl Fn(&str) -> bool + Send + Sync + 'static {
        let state = self.state.clone();
        move |id| {
            state
                .lock()
                .unwrap()
                .messages
                .iter()
                .any(|m| m.mail.id == id)
        }
    }

    /// Queue an outcome for an upcoming move; used in order, then moves are
    /// normal again.
    pub fn script_move(&self, outcome: MoveOutcome) {
        if let MoveOutcome::ServerError(status) = outcome {
            assert!((500..600).contains(&status), "{status} is not a 5xx");
        }
        self.state.lock().unwrap().outcomes.push_back(outcome);
    }

    /// Every non-GET request so far, supported or not, in order.
    pub async fn writes(&self) -> Vec<Write> {
        let requests = self
            .server
            .received_requests()
            .await
            .expect("request recording is on");
        requests
            .into_iter()
            .filter(|r| r.method != Method::GET)
            .map(|r| {
                let header = |name: &str| {
                    r.headers
                        .get(name)
                        .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned())
                };
                Write {
                    method: r.method.to_string(),
                    path: r.url.path().to_owned(),
                    body: String::from_utf8_lossy(&r.body).into_owned(),
                    authorization: header("authorization"),
                    prefer: header("prefer"),
                }
            })
            .collect()
    }

    /// [`writes`](Self::writes) without the OAuth POSTs: empty means no Graph
    /// write happened.
    pub async fn graph_writes(&self) -> Vec<Write> {
        let mut writes = self.writes().await;
        writes.retain(|w| !w.is_oauth());
        writes
    }
}
