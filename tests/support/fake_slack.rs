//! A stateful fake Slack Web API for the S1 tests, on `wiremock`. No test
//! calls the real Slack.
//!
//! Include with `#[path = "support/fake_slack.rs"] mod fake_slack;`.
#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, Respond, ResponseTemplate};

pub const USER_TOKEN: &str = "xoxp-fake-user-token";
pub const APP_TOKEN: &str = "xapp-fake-app-token";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConvKind {
    Im,
    Mpim,
    Public,
    Private,
}

#[derive(Clone, Debug)]
pub struct FakeMessage {
    pub ts: String,
    pub user: String,
    pub text: String,
    pub thread_ts: Option<String>,
    pub edited: bool,
    pub subtype: Option<String>,
    /// `(name, filetype)`
    pub files: Vec<(String, String)>,
}

impl FakeMessage {
    pub fn new(ts: &str, user: &str, text: &str) -> Self {
        Self {
            ts: ts.into(),
            user: user.into(),
            text: text.into(),
            thread_ts: None,
            edited: false,
            subtype: None,
            files: vec![],
        }
    }
    pub fn reply_to(mut self, parent_ts: &str) -> Self {
        self.thread_ts = Some(parent_ts.into());
        self
    }
}

#[derive(Clone, Debug)]
pub struct FakeConversation {
    pub id: String,
    pub kind: ConvKind,
    pub name: String,
    /// The other person, for an `im`.
    pub peer: Option<String>,
    pub is_ext_shared: bool,
    pub members: HashSet<String>,
    pub messages: Vec<FakeMessage>,
    pub last_read: String,
}

#[derive(Clone, Debug)]
pub struct FakeUserGroup {
    pub id: String,
    pub handle: String,
    pub users: Vec<String>,
}

pub struct FakeWorkspace {
    pub team_id: String,
    pub team_name: String,
    pub team_domain: String,
    /// The signed-in person.
    pub me: String,
    /// `(id, display name)`
    pub users: Vec<(String, String)>,
    pub usergroups: Vec<FakeUserGroup>,
    pub conversations: Vec<FakeConversation>,
    pub emoji: Vec<(String, String)>,
    /// Both step-0 answers: do channels carry `last_read` in `conversations.info`?
    pub channels_expose_last_read: bool,
    /// Slack's `updated` (milliseconds) per conversation id, in listings and
    /// `conversations.info`. A conversation with no entry carries no `updated`.
    pub updated: HashMap<String, u64>,
    pub scopes: Vec<String>,
    pub user_token: String,
    pub app_token: String,
    /// When set, every call answers this error code (HTTP 200).
    revoked_error: Option<String>,
    revoked_at_slack: bool,
    marks: Vec<(String, String)>,
    requests: HashMap<String, usize>,
    /// Requests per `(method, channel)`.
    channel_requests: HashMap<(String, String), usize>,
    /// One-shot: next call to the method answers 429 with this header (None = no header).
    http_429: HashMap<String, Option<String>>,
    /// One-shot: next call answers 200 `{"ok":false,"error":"ratelimited"}` (+ optional header).
    ratelimited_body: HashMap<String, Option<String>>,
    stalled: HashSet<String>,
    /// One-shot: next call answers 200 `{"ok":false,"error":<code>}`.
    forced_error: HashMap<String, String>,
    /// One-shot: next call answers a 302 to this location.
    redirects: HashMap<String, String>,
    /// What the fake refused as a protocol breach (wrong verb, token in the
    /// URL or form body), one line each. Never holds a token or a value.
    violations: Vec<String>,
    // --- Socket Mode (S1c) extends this struct and `FakeResponder::handle` here. ---
}

impl FakeWorkspace {
    fn new() -> Self {
        let scopes = [
            "channels:history",
            "channels:read",
            "groups:history",
            "groups:read",
            "im:history",
            "im:read",
            "mpim:history",
            "mpim:read",
            "users:read",
            "usergroups:read",
            "team:read",
            "emoji:read",
            "channels:write",
            "groups:write",
            "im:write",
            "mpim:write",
        ];
        Self {
            team_id: "T0FAKE".into(),
            team_name: "Fake Team".into(),
            team_domain: "fake-team".into(),
            me: "U0ME".into(),
            users: vec![
                ("U0ME".into(), "Me Myself".into()),
                ("U0PEER".into(), "Pat Peer".into()),
            ],
            usergroups: vec![],
            conversations: vec![],
            emoji: vec![("party".into(), "https://emoji.invalid/party.png".into())],
            channels_expose_last_read: true,
            updated: HashMap::new(),
            scopes: scopes.iter().map(|s| s.to_string()).collect(),
            user_token: USER_TOKEN.into(),
            app_token: APP_TOKEN.into(),
            revoked_error: None,
            revoked_at_slack: false,
            marks: vec![],
            requests: HashMap::new(),
            channel_requests: HashMap::new(),
            http_429: HashMap::new(),
            ratelimited_body: HashMap::new(),
            stalled: HashSet::new(),
            forced_error: HashMap::new(),
            redirects: HashMap::new(),
            violations: vec![],
        }
    }

    fn conv_mut(&mut self, id: &str) -> &mut FakeConversation {
        self.conversations
            .iter_mut()
            .find(|c| c.id == id)
            .unwrap_or_else(|| panic!("no fake conversation {id}"))
    }

    fn conv_json(&self, c: &FakeConversation, detail: bool) -> Value {
        let mut v = json!({
            "id": c.id,
            "is_im": c.kind == ConvKind::Im,
            "is_mpim": c.kind == ConvKind::Mpim,
            "is_channel": c.kind == ConvKind::Public,
            "is_group": c.kind == ConvKind::Private,
            "is_private": matches!(c.kind, ConvKind::Private | ConvKind::Im | ConvKind::Mpim),
            "is_ext_shared": c.is_ext_shared,
        });
        let o = v.as_object_mut().unwrap();
        if c.kind == ConvKind::Im {
            o.insert("user".into(), json!(c.peer));
        } else {
            o.insert("name".into(), json!(c.name));
        }
        if let Some(u) = self.updated.get(&c.id) {
            o.insert("updated".into(), json!(u));
        }
        if detail {
            if c.kind == ConvKind::Im {
                let n = unread(c, &self.me);
                o.insert("unread_count".into(), json!(n));
                o.insert("unread_count_display".into(), json!(n));
                o.insert("last_read".into(), json!(c.last_read));
            } else if self.channels_expose_last_read {
                o.insert("last_read".into(), json!(c.last_read));
            }
        }
        v
    }
}

fn unread(c: &FakeConversation, me: &str) -> usize {
    c.messages
        .iter()
        .filter(|m| m.user != me && m.thread_ts.is_none() && ts_gt(&m.ts, &c.last_read))
        .count()
}

fn ts_gt(a: &str, b: &str) -> bool {
    a.parse::<f64>().unwrap_or(0.0) > b.parse::<f64>().unwrap_or(0.0)
}

fn message_json(m: &FakeMessage) -> Value {
    let mut v = json!({"type": "message", "ts": m.ts, "user": m.user, "text": m.text});
    let o = v.as_object_mut().unwrap();
    if let Some(t) = &m.thread_ts {
        o.insert("thread_ts".into(), json!(t));
    }
    if m.edited {
        o.insert("edited".into(), json!({"user": m.user, "ts": m.ts}));
    }
    if let Some(s) = &m.subtype {
        o.insert("subtype".into(), json!(s));
    }
    if !m.files.is_empty() {
        let files: Vec<Value> = m
            .files
            .iter()
            .map(|(n, t)| json!({"name": n, "filetype": t}))
            .collect();
        o.insert("files".into(), json!(files));
    }
    v
}

/// A message as Slack returns it in a list: a thread parent also carries
/// `thread_ts`, `reply_count`, `reply_users` and `latest_reply`.
fn message_json_in(c: &FakeConversation, m: &FakeMessage) -> Value {
    let mut v = message_json(m);
    let is_parent = m.thread_ts.as_deref().is_none_or(|t| t == m.ts);
    if is_parent {
        let replies: Vec<&FakeMessage> = c
            .messages
            .iter()
            .filter(|r| r.thread_ts.as_deref() == Some(m.ts.as_str()) && r.ts != m.ts)
            .collect();
        if !replies.is_empty() {
            let mut users: Vec<String> = vec![];
            for r in &replies {
                if !users.contains(&r.user) {
                    users.push(r.user.clone());
                }
            }
            let latest = replies
                .iter()
                .map(|r| r.ts.clone())
                .max_by(|a, b| {
                    a.parse::<f64>()
                        .unwrap_or(0.0)
                        .total_cmp(&b.parse::<f64>().unwrap_or(0.0))
                })
                .unwrap_or_default();
            let o = v.as_object_mut().unwrap();
            o.insert("thread_ts".into(), json!(m.ts));
            o.insert("reply_count".into(), json!(replies.len()));
            o.insert("reply_users".into(), json!(users));
            o.insert("latest_reply".into(), json!(latest));
        }
    }
    v
}

pub struct FakeSlack {
    pub server: MockServer,
    state: Arc<Mutex<FakeWorkspace>>,
}

impl FakeSlack {
    pub async fn start() -> Self {
        let state = Arc::new(Mutex::new(FakeWorkspace::new()));
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(FakeResponder {
                state: state.clone(),
            })
            .mount(&server)
            .await;
        Self { server, state }
    }

    /// `base_url` for `SlackOptions` (ends with `/`).
    pub fn base_url(&self) -> String {
        format!("{}/", self.server.uri())
    }

    /// Edit the workspace directly (seed users, conversations, scopes, flags).
    pub fn with<R>(&self, f: impl FnOnce(&mut FakeWorkspace) -> R) -> R {
        f(&mut self.state.lock().unwrap())
    }

    pub fn add_conversation(&self, c: FakeConversation) {
        self.with(|w| w.conversations.push(c));
    }

    pub fn deliver(&self, conv: &str, msg: FakeMessage) {
        self.with(|w| w.conv_mut(conv).messages.push(msg));
    }

    pub fn edit(&self, conv: &str, ts: &str, text: &str) {
        self.with(|w| {
            let m = w
                .conv_mut(conv)
                .messages
                .iter_mut()
                .find(|m| m.ts == ts)
                .expect("message");
            m.text = text.into();
            m.edited = true;
        });
    }

    pub fn delete(&self, conv: &str, ts: &str) {
        self.with(|w| w.conv_mut(conv).messages.retain(|m| m.ts != ts));
    }

    /// The person read the conversation in another Slack client.
    pub fn mark_read_elsewhere(&self, conv: &str, ts: &str) {
        self.with(|w| w.conv_mut(conv).last_read = ts.into());
    }

    /// Every call now answers `token_revoked`.
    pub fn revoke(&self) {
        self.revoke_with("token_revoked");
    }

    /// Every call now answers the given auth error code (e.g. `invalid_auth`).
    pub fn revoke_with(&self, code: &str) {
        self.with(|w| w.revoked_error = Some(code.into()));
    }

    /// Undo `revoke` / `revoke_with`: the stored token is good again.
    pub fn restore(&self) {
        self.with(|w| w.revoked_error = None);
    }

    /// Next call to `method` answers HTTP 429 with `Retry-After: <secs>`.
    pub fn rate_limit(&self, method: &str, retry_after: u64) {
        self.rate_limit_header(method, Some(&retry_after.to_string()));
    }

    /// As `rate_limit`, with any (or no) header value, e.g. garbage.
    pub fn rate_limit_header(&self, method: &str, header: Option<&str>) {
        self.with(|w| w.http_429.insert(method.into(), header.map(String::from)));
    }

    /// Next call to `method` answers HTTP 200 `{"ok":false,"error":"ratelimited"}`.
    pub fn ratelimited_body(&self, method: &str) {
        self.ratelimited_body_header(method, None);
    }

    pub fn ratelimited_body_header(&self, method: &str, header: Option<&str>) {
        self.with(|w| {
            w.ratelimited_body
                .insert(method.into(), header.map(String::from))
        });
    }

    /// Next call to `method` answers `{"ok":false,"error":<code>}` (any string).
    pub fn fail_with(&self, method: &str, code: &str) {
        self.with(|w| w.forced_error.insert(method.into(), code.into()));
    }

    /// Next call to `method` answers `302 Location: <location>`.
    pub fn redirect(&self, method: &str, location: &str) {
        self.with(|w| w.redirects.insert(method.into(), location.into()));
    }

    /// Protocol breaches the fake saw (and answered with an error): a wrong
    /// HTTP verb, or a token anywhere but the bearer header. Empty when the
    /// client behaved.
    pub fn violations(&self) -> Vec<String> {
        self.with(|w| w.violations.clone())
    }

    /// Calls to `method` never answer (until `unstall`).
    pub fn stall(&self, method: &str) {
        self.with(|w| w.stalled.insert(method.into()));
    }

    pub fn unstall(&self, method: &str) {
        self.with(|w| w.stalled.remove(method));
    }

    /// Requests that reached the fake for `method` (a name like `conversations.info`).
    pub fn requests(&self, method: &str) -> usize {
        self.with(|w| w.requests.get(method).copied().unwrap_or(0))
    }

    /// Requests that reached the fake for `method` about one `channel`.
    pub fn requests_for(&self, method: &str, channel: &str) -> usize {
        self.with(|w| {
            w.channel_requests
                .get(&(method.to_string(), channel.to_string()))
                .copied()
                .unwrap_or(0)
        })
    }

    /// Every `conversations.mark` accepted: `(conversation, ts)`.
    pub fn marks(&self) -> Vec<(String, String)> {
        self.with(|w| w.marks.clone())
    }

    /// True after `auth.revoke` succeeded.
    pub fn revoked_at_slack(&self) -> bool {
        self.with(|w| w.revoked_at_slack)
    }

    pub fn last_read(&self, conv: &str) -> String {
        self.with(|w| w.conv_mut(conv).last_read.clone())
    }
}

pub fn conversation(id: &str, kind: ConvKind, name: &str) -> FakeConversation {
    FakeConversation {
        id: id.into(),
        kind,
        name: name.into(),
        peer: (kind == ConvKind::Im).then(|| "U0PEER".to_string()),
        is_ext_shared: false,
        members: ["U0ME".to_string()].into_iter().collect(),
        messages: vec![],
        last_read: "0".into(),
    }
}

struct FakeResponder {
    state: Arc<Mutex<FakeWorkspace>>,
}

fn ok(body: Value) -> ResponseTemplate {
    let mut v = body;
    v.as_object_mut().unwrap().insert("ok".into(), json!(true));
    ResponseTemplate::new(200).set_body_json(v)
}

fn err(code: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({"ok": false, "error": code}))
}

/// Page through `items` with Slack's cursor envelope. The cursor is the next index.
fn paginate(items: Vec<Value>, key: &str, p: &HashMap<String, String>) -> Value {
    let limit: usize = p
        .get("limit")
        .and_then(|v| v.parse().ok())
        .unwrap_or(100)
        .max(1);
    let start: usize = p
        .get("cursor")
        .and_then(|c| c.strip_prefix('c'))
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    let end = (start + limit).min(items.len());
    let page: Vec<Value> = items.get(start..end).unwrap_or(&[]).to_vec();
    let more = end < items.len();
    json!({
        key: page,
        "has_more": more,
        "response_metadata": {"next_cursor": if more { format!("c{end}") } else { String::new() }},
    })
}

impl Respond for FakeResponder {
    fn respond(&self, req: &Request) -> ResponseTemplate {
        let method = req.url.path().trim_start_matches('/').to_string();
        let mut params: HashMap<String, String> = req
            .url
            .query_pairs()
            .map(|(k, v)| (k.into(), v.into()))
            .collect();
        if !req.body.is_empty() {
            let form = format!("http://x/?{}", String::from_utf8_lossy(&req.body));
            if let Ok(u) = reqwest::Url::parse(&form) {
                params.extend(
                    u.query_pairs()
                        .map(|(k, v)| (k.into_owned(), v.into_owned())),
                );
            }
        }
        let bearer = req
            .headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .unwrap_or("")
            .to_string();

        let mut w = self.state.lock().unwrap();
        *w.requests.entry(method.clone()).or_default() += 1;
        if let Some(ch) = params.get("channel") {
            *w.channel_requests
                .entry((method.clone(), ch.clone()))
                .or_default() += 1;
        }

        // The verb per method, pinned here and independent of the client's table.
        let want_post = matches!(
            method.as_str(),
            "auth.revoke" | "conversations.mark" | "apps.connections.open"
        );
        let is_post = req.method == wiremock::http::Method::POST;
        if is_post != want_post {
            w.violations.push(format!("wrong verb for {method}"));
            return ResponseTemplate::new(405).set_body_string("method not allowed");
        }
        // A token only ever travels in the bearer header.
        let raw = format!("{}\n{}", req.url, String::from_utf8_lossy(&req.body));
        if params.contains_key("token")
            || [&w.user_token, &w.app_token]
                .iter()
                .any(|t| raw.contains(t.as_str()))
        {
            w.violations
                .push(format!("token outside the header for {method}"));
            return ResponseTemplate::new(400)
                .set_body_json(json!({"ok": false, "error": "token_in_url"}));
        }

        if w.stalled.contains(&method) {
            return ResponseTemplate::new(200).set_delay(Duration::from_secs(3600));
        }
        if let Some(to) = w.redirects.remove(&method) {
            return ResponseTemplate::new(302).insert_header("Location", to.as_str());
        }
        if let Some(h) = w.http_429.remove(&method) {
            let mut r = ResponseTemplate::new(429).set_body_string("rate limited");
            if let Some(h) = h {
                r = r.insert_header("Retry-After", h.as_str());
            }
            return r;
        }
        if let Some(h) = w.ratelimited_body.remove(&method) {
            let mut r = err("ratelimited");
            if let Some(h) = h {
                r = r.insert_header("Retry-After", h.as_str());
            }
            return r;
        }
        if let Some(code) = w.forced_error.remove(&method) {
            return err(&code);
        }
        if let Some(code) = &w.revoked_error {
            return err(code);
        }
        let wants_app = method == "apps.connections.open";
        let expected = if wants_app {
            &w.app_token
        } else {
            &w.user_token
        };
        if bearer.is_empty() {
            return err("not_authed");
        }
        if &bearer != expected {
            return err("invalid_auth");
        }
        handle(&mut w, &method, &params)
    }
}

fn handle(w: &mut FakeWorkspace, method: &str, p: &HashMap<String, String>) -> ResponseTemplate {
    let me = w.me.clone();
    let conv_id = p.get("channel").cloned().unwrap_or_default();
    match method {
        "auth.test" => ok(json!({
            "url": format!("https://{}.slack.invalid/", w.team_domain),
            "team": w.team_name, "user": "me", "team_id": w.team_id, "user_id": me,
        }))
        .insert_header("X-OAuth-Scopes", w.scopes.join(",").as_str()),
        "auth.revoke" => {
            w.revoked_at_slack = true;
            w.revoked_error = Some("token_revoked".into());
            ok(json!({"revoked": true}))
        }
        "users.conversations" => {
            let types: Option<HashSet<&str>> = p.get("types").map(|t| t.split(',').collect());
            let items: Vec<Value> = w
                .conversations
                .iter()
                .filter(|c| c.members.contains(&me))
                .filter(|c| {
                    types.as_ref().is_none_or(|t| {
                        t.contains(match c.kind {
                            ConvKind::Im => "im",
                            ConvKind::Mpim => "mpim",
                            ConvKind::Public => "public_channel",
                            ConvKind::Private => "private_channel",
                        })
                    })
                })
                .map(|c| w.conv_json(c, false))
                .collect();
            ok(paginate(items, "channels", p))
        }
        "conversations.info" => match w.conversations.iter().find(|c| c.id == conv_id) {
            Some(c) if c.kind != ConvKind::Public && !c.members.contains(&me) => {
                err("channel_not_found")
            }
            Some(c) => ok(json!({"channel": w.conv_json(c, true)})),
            None => err("channel_not_found"),
        },
        "conversations.history" => match w.conversations.iter().find(|c| c.id == conv_id) {
            None => err("channel_not_found"),
            Some(c) if !c.members.contains(&me) => err("not_in_channel"),
            Some(c) => {
                let oldest = p.get("oldest");
                let latest = p.get("latest");
                let mut msgs: Vec<&FakeMessage> = c
                    .messages
                    .iter()
                    .filter(|m| m.thread_ts.as_deref().is_none_or(|t| t == m.ts))
                    .filter(|m| oldest.is_none_or(|o| ts_gt(&m.ts, o)))
                    .filter(|m| latest.is_none_or(|l| ts_gt(l, &m.ts)))
                    .collect();
                msgs.sort_by(|a, b| {
                    b.ts.parse::<f64>()
                        .unwrap_or(0.0)
                        .total_cmp(&a.ts.parse::<f64>().unwrap_or(0.0))
                });
                ok(paginate(
                    msgs.into_iter().map(|m| message_json_in(c, m)).collect(),
                    "messages",
                    p,
                ))
            }
        },
        "conversations.replies" => match w.conversations.iter().find(|c| c.id == conv_id) {
            None => err("channel_not_found"),
            Some(c) if !c.members.contains(&me) => err("not_in_channel"),
            Some(c) => {
                let ts = p.get("ts").cloned().unwrap_or_default();
                let Some(parent) = c.messages.iter().find(|m| m.ts == ts) else {
                    return err("thread_not_found");
                };
                let oldest = p.get("oldest");
                let latest = p.get("latest");
                let mut out = vec![message_json_in(c, parent)];
                out.extend(
                    c.messages
                        .iter()
                        .filter(|m| m.thread_ts.as_deref() == Some(ts.as_str()) && m.ts != ts)
                        .filter(|m| oldest.is_none_or(|o| ts_gt(&m.ts, o)))
                        .filter(|m| latest.is_none_or(|l| ts_gt(l, &m.ts)))
                        .map(message_json),
                );
                ok(paginate(out, "messages", p))
            }
        },
        "conversations.mark" => {
            let ts = p.get("ts").cloned().unwrap_or_default();
            match w.conversations.iter_mut().find(|c| c.id == conv_id) {
                None => err("channel_not_found"),
                Some(c) if !c.members.contains(&me) => err("not_in_channel"),
                Some(c) => {
                    if ts_gt(&ts, &c.last_read) {
                        c.last_read = ts.clone();
                    }
                    w.marks.push((conv_id, ts));
                    ok(json!({}))
                }
            }
        }
        "users.info" => {
            let id = p.get("user").cloned().unwrap_or_default();
            match w.users.iter().find(|(u, _)| *u == id) {
                Some((u, name)) => ok(
                    json!({"user": {"id": u, "name": name.to_lowercase().replace(' ', "."),
                    "real_name": name, "profile": {"display_name": name}}}),
                ),
                None => err("user_not_found"),
            }
        }
        "usergroups.list" => {
            let with_users = p.get("include_users").is_some_and(|v| v == "true");
            let groups: Vec<Value> = w
                .usergroups
                .iter()
                .map(|g| {
                    let mut v = json!({"id": g.id, "handle": g.handle, "name": g.handle});
                    if with_users {
                        v["users"] = json!(g.users);
                    }
                    v
                })
                .collect();
            ok(json!({"usergroups": groups}))
        }
        "team.info" => {
            ok(json!({"team": {"id": w.team_id, "name": w.team_name, "domain": w.team_domain}}))
        }
        "emoji.list" => {
            let map: serde_json::Map<String, Value> =
                w.emoji.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
            ok(json!({"emoji": map}))
        }
        // Socket Mode (S1c) replaces the ticket URL with one that points at its fake websocket.
        "apps.connections.open" => ok(json!({"url": "wss://wss.invalid/link/?ticket=fake"})),
        _ => err("unknown_method"),
    }
}
