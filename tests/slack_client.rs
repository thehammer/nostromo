//! The read-only Slack client against the fake Slack: the allow-list, rate
//! limits, error classes, scope check and what never reaches a log.

use std::collections::BTreeSet;
use std::time::Duration;

use nostromo::data::slack::client::{check_s1_scopes, SlackClient, SlackMethod, SlackOptions};
use nostromo::data::slack::credentials::{SlackCredentials, SlackSecret};
use nostromo::data::slack::error::{AuthFailure, SlackError};
use nostromo::data::slack::limiter::Clock;
use serde_json::Value;

#[path = "support/fake_slack.rs"]
mod fake_slack;
use fake_slack::{conversation, ConvKind, FakeMessage, FakeSlack, APP_TOKEN, USER_TOKEN};

fn creds(user: &str) -> SlackCredentials {
    SlackCredentials {
        user_token: SlackSecret::new(user.into()),
        app_token: Some(SlackSecret::new(APP_TOKEN.into())),
        team_id: "T0FAKE".into(),
        user_id: "U0ME".into(),
    }
}

fn opts(fake: &FakeSlack, clock: Clock) -> SlackOptions {
    SlackOptions::for_tests(&fake.base_url())
        .expect("the fake is on loopback")
        .with_clock(clock)
}

fn client_for(fake: &FakeSlack, clock: Clock) -> SlackClient {
    SlackClient::new(opts(fake, clock), creds(USER_TOKEN))
}

fn s(v: &str) -> String {
    v.to_string()
}

async fn info(c: &SlackClient, id: &str) -> Result<Value, SlackError> {
    c.call(SlackMethod::ConversationsInfo, &[("channel", s(id))])
        .await
}

async fn seeded() -> FakeSlack {
    let fake = FakeSlack::start().await;
    let mut im = conversation("D1", ConvKind::Im, "");
    im.messages
        .push(FakeMessage::new("100.0", "U0PEER", "hello"));
    let mut ch = conversation("C1", ConvKind::Public, "general");
    for i in 1..=5 {
        ch.messages
            .push(FakeMessage::new(&format!("{i}00.0"), "U0PEER", "m"));
    }
    ch.messages
        .push(FakeMessage::new("150.5", "U0ME", "r").reply_to("100.0"));
    fake.add_conversation(im);
    fake.add_conversation(ch);
    fake.add_conversation(conversation("G1", ConvKind::Private, "secret-group"));
    fake.with(|w| {
        w.usergroups.push(fake_slack::FakeUserGroup {
            id: "S1".into(),
            handle: "oncall".into(),
            users: vec!["U0ME".into()],
        })
    });
    fake
}

// ── 1. every allowed method round-trips; pagination ─────────────────────────

#[tokio::test]
async fn every_allowed_method_round_trips() {
    let fake = seeded().await;
    let c = client_for(&fake, Clock::manual());

    let a = c.auth_test().await.unwrap();
    assert_eq!((a.team_id.as_str(), a.user_id.as_str()), ("T0FAKE", "U0ME"));
    assert!(a.scopes.contains("im:history"));

    let v: Value = c.call(SlackMethod::TeamInfo, &[]).await.unwrap();
    assert_eq!(v["team"]["domain"], "fake-team");
    let v: Value = c
        .call(SlackMethod::UsersInfo, &[("user", s("U0PEER"))])
        .await
        .unwrap();
    assert_eq!(v["user"]["id"], "U0PEER");
    let v: Value = c
        .call(SlackMethod::UsergroupsList, &[("include_users", s("true"))])
        .await
        .unwrap();
    assert_eq!(v["usergroups"][0]["users"][0], "U0ME");
    let v: Value = c.call(SlackMethod::EmojiList, &[]).await.unwrap();
    assert!(v["emoji"]["party"].is_string());

    // im carries unread_count_display; a channel carries last_read when exposed.
    let im = info(&c, "D1").await.unwrap();
    assert_eq!(im["channel"]["unread_count_display"], 1);
    assert_eq!(info(&c, "C1").await.unwrap()["channel"]["last_read"], "0");
    fake.with(|w| w.channels_expose_last_read = false);
    assert!(info(&c, "C1").await.unwrap()["channel"]
        .get("last_read")
        .is_none());

    let _: Value = c
        .call(
            SlackMethod::ConversationsMark,
            &[("channel", s("D1")), ("ts", s("100.0"))],
        )
        .await
        .unwrap();
    assert_eq!(fake.marks(), vec![(s("D1"), s("100.0"))]);
    assert_eq!(
        info(&c, "D1").await.unwrap()["channel"]["unread_count_display"],
        0
    );

    let v: Value = c
        .call(
            SlackMethod::ConversationsReplies,
            &[("channel", s("C1")), ("ts", s("100.0"))],
        )
        .await
        .unwrap();
    assert_eq!(v["messages"].as_array().unwrap().len(), 2);

    // Socket Mode's open call uses the app token.
    let v: Value = c.call(SlackMethod::AppsConnectionsOpen, &[]).await.unwrap();
    // The fake's URL points at its in-process Socket Mode server (plain ws on loopback).
    assert!(v["url"].as_str().unwrap().starts_with("ws://127.0.0.1:"));

    let v: Value = c.call(SlackMethod::AuthRevoke, &[]).await.unwrap();
    assert_eq!(v["revoked"], true);
    assert!(fake.revoked_at_slack());
    assert_eq!(
        c.call::<Value>(SlackMethod::TeamInfo, &[]).await,
        Err(SlackError::Auth(AuthFailure::TokenRevoked))
    );
}

#[tokio::test]
async fn app_method_without_an_app_token_is_not_authed_and_sends_nothing() {
    let fake = seeded().await;
    let mut cr = creds(USER_TOKEN);
    cr.app_token = None;
    let c = SlackClient::new(opts(&fake, Clock::manual()), cr);
    assert_eq!(
        c.call::<Value>(SlackMethod::AppsConnectionsOpen, &[]).await,
        Err(SlackError::Auth(AuthFailure::NotAuthed))
    );
    assert_eq!(fake.requests("apps.connections.open"), 0);
}

async fn pages(
    c: &SlackClient,
    m: SlackMethod,
    key: &str,
    base: Vec<(&str, String)>,
) -> (usize, Vec<Value>) {
    let mut cursor = String::new();
    let (mut n, mut all) = (0, vec![]);
    loop {
        let mut p = base.clone();
        p.push(("limit", s("2")));
        if !cursor.is_empty() {
            p.push(("cursor", cursor.clone()));
        }
        let v: Value = c.call(m, &p).await.unwrap();
        n += 1;
        all.extend(v[key].as_array().unwrap().iter().cloned());
        cursor = v["response_metadata"]["next_cursor"]
            .as_str()
            .unwrap()
            .to_string();
        if cursor.is_empty() {
            return (n, all);
        }
    }
}

#[tokio::test]
async fn lists_history_and_replies_page_by_cursor() {
    let fake = seeded().await;
    let c = client_for(&fake, Clock::manual());

    let types = s("im,public_channel,private_channel");
    let (n, convs) = pages(
        &c,
        SlackMethod::UsersConversations,
        "channels",
        vec![("types", types)],
    )
    .await;
    assert_eq!((n, convs.len()), (2, 3));
    let (n, hist) = pages(
        &c,
        SlackMethod::ConversationsHistory,
        "messages",
        vec![("channel", s("C1"))],
    )
    .await;
    assert_eq!((n, hist.len()), (3, 5)); // the reply is not a top-level message
    assert_eq!(hist[0]["ts"], "500.0", "newest first");
    let (n, replies) = pages(
        &c,
        SlackMethod::ConversationsReplies,
        "messages",
        vec![("channel", s("C1")), ("ts", s("100.0"))],
    )
    .await;
    assert_eq!((n, replies.len()), (1, 2));
}

#[tokio::test]
async fn slack_errors_map_to_classes() {
    let fake = seeded().await;
    let c = client_for(&fake, Clock::manual());
    assert_eq!(info(&c, "NOPE").await, Err(SlackError::ChannelNotFound));
    let r: Result<Value, _> = c
        .call(
            SlackMethod::ConversationsReplies,
            &[("channel", s("C1")), ("ts", s("1.0"))],
        )
        .await;
    assert_eq!(r, Err(SlackError::ThreadNotFound));
    fake.with(|w| {
        w.conversations
            .iter_mut()
            .find(|c| c.id == "C1")
            .unwrap()
            .members
            .clear()
    });
    let r: Result<Value, _> = c
        .call(SlackMethod::ConversationsHistory, &[("channel", s("C1"))])
        .await;
    assert_eq!(r, Err(SlackError::NotInChannel));
    fake.fail_with("team.info", "missing_scope");
    assert_eq!(
        c.call::<Value>(SlackMethod::TeamInfo, &[]).await,
        Err(SlackError::MissingScope)
    );
    fake.fail_with("team.info", "something_new");
    assert_eq!(
        c.call::<Value>(SlackMethod::TeamInfo, &[]).await,
        Err(SlackError::Other)
    );
    fake.with(|w| w.team_name = "x".into());
    let r: Result<Vec<u8>, _> = c.call(SlackMethod::TeamInfo, &[]).await;
    assert_eq!(r, Err(SlackError::Decode));
}

// ── 2. the source scan ──────────────────────────────────────────────────────

/// The twelve methods S1 may call, pinned HERE and independent of the enum: adding a method
/// to `SlackMethod` (even a harmless-looking one such as `conversations.unarchive`) fails this
/// file until a reviewer edits this list too.
const ALLOWED_METHODS: [&str; 12] = [
    "auth.test",
    "auth.revoke",
    "users.conversations",
    "conversations.info",
    "conversations.history",
    "conversations.replies",
    "conversations.mark",
    "users.info",
    "usergroups.list",
    "team.info",
    "emoji.list",
    "apps.connections.open",
];

/// Non-method literals that look like `a.b`.
const NOT_METHODS: &[&str] = &["dev.nostromo.fred.slack"];
const FILE_EXTS: &[&str] = &["rs", "md", "json", "toml", "txt"];
/// `conversations.open` is a different method from the allowed `apps.connections.open`,
/// so the bare `.open` of the plan is checked with its `conversations.` prefix.
const FORBIDDEN: &[&str] = &[
    "chat.",
    "reactions.",
    "files.",
    "search.",
    "conversations.join",
    "conversations.leave",
    "conversations.archive",
    "conversations.rename",
    "conversations.kick",
    "conversations.invite",
    "conversations.setTopic",
    "conversations.setPurpose",
    "conversations.create",
    "conversations.open",
    "conversations.close",
    "users.profile.set",
    "users.setPresence",
    "dnd.",
];

/// Problems in one source text: method-looking literals not in the table,
/// and forbidden fragments anywhere (comments included).
fn scan_source(text: &str) -> Vec<String> {
    let allowed: BTreeSet<&str> = ALLOWED_METHODS.into_iter().collect();
    let looks_like_method = regex::Regex::new(r"^[a-z]+\.[a-zA-Z.]+$").unwrap();
    let literal = regex::Regex::new(r#""([^"\\\n]*)""#).unwrap();
    let mut bad = vec![];
    for cap in literal.captures_iter(text) {
        let lit = &cap[1];
        let is_file = lit
            .rsplit('.')
            .next()
            .is_some_and(|e| FILE_EXTS.contains(&e));
        if looks_like_method.is_match(lit)
            && !is_file
            && !NOT_METHODS.contains(&lit)
            && !allowed.contains(lit)
        {
            bad.push(format!("unlisted method literal {lit:?}"));
        }
    }
    for f in FORBIDDEN {
        if text.contains(f) {
            bad.push(format!("forbidden fragment {f:?}"));
        }
    }
    bad
}

#[test]
fn slack_sources_name_only_allowed_methods() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/data/slack");
    let mut scanned = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "rs") {
            let problems = scan_source(&std::fs::read_to_string(&path).unwrap());
            assert!(problems.is_empty(), "{}: {problems:?}", path.display());
            scanned += 1;
        }
    }
    assert!(scanned >= 5, "scanned only {scanned} files");
}

#[test]
fn the_scanner_catches_posting_and_other_writes() {
    for planted in [
        r#"let m = "chat.postMessage";"#,
        r#"x("reactions.add")"#,
        r#"x("files.upload")"#,
        r#"x("search.messages")"#,
        r#"x("conversations.archive")"#,
        r#"x("users.setPresence")"#,
        r#"x("dnd.setSnooze")"#,
        r#"x("emoji.remove")"#,
        "// calls chat.update",
    ] {
        assert!(!scan_source(planted).is_empty(), "{planted}");
    }
    // A write method nobody forbade by name is still caught, because it is not pinned.
    assert!(!scan_source(r#"x("conversations.unarchive")"#).is_empty());
    // Every pinned entry is fine, and so are file names.
    let table: String = ALLOWED_METHODS
        .iter()
        .map(|m| format!("\"{m}\"\n"))
        .collect();
    assert_eq!(scan_source(&table), Vec::<String>::new());
    assert!(scan_source(r#"x("client.rs")"#).is_empty());
}

#[test]
fn the_enum_is_exactly_the_pinned_twelve() {
    let names: BTreeSet<&str> = SlackMethod::ALL.iter().map(|m| m.name()).collect();
    assert_eq!(SlackMethod::ALL.len(), ALLOWED_METHODS.len());
    assert_eq!(names, ALLOWED_METHODS.into_iter().collect::<BTreeSet<_>>());
}

/// The Keychain module only compiles on macOS, so its one rule that no Linux test can
/// exercise is held by reading the source: the item is deleted in `delete()` and nowhere else
/// (a denied read must never remove it).
#[test]
fn the_keychain_item_is_deleted_only_by_an_explicit_delete() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/data/slack/keychain.rs");
    let text = std::fs::read_to_string(path).unwrap();
    let calls: Vec<usize> = text
        .match_indices("delete_generic_password(")
        .map(|(i, _)| i)
        .collect();
    assert_eq!(calls.len(), 1, "exactly one delete call site");
    let delete_fn = text.find("fn delete(").expect("fn delete");
    assert!(calls[0] > delete_fn, "the call is inside fn delete");
}

// ── 3. Retry-After ──────────────────────────────────────────────────────────

#[tokio::test]
async fn a_429_blocks_only_that_method_for_retry_after() {
    let fake = seeded().await;
    let clock = Clock::manual();
    let c = client_for(&fake, clock.clone());
    fake.rate_limit("conversations.info", 7);

    assert!(matches!(
        info(&c, "D1").await,
        Err(SlackError::RateLimited { .. })
    ));
    assert_eq!(fake.requests("conversations.info"), 1);
    assert!(c
        .limiter()
        .blocked_until(SlackMethod::ConversationsInfo)
        .is_some());

    // Blocked: no request reaches the fake. Other methods still work.
    assert!(matches!(
        info(&c, "D1").await,
        Err(SlackError::RateLimited { .. })
    ));
    assert_eq!(fake.requests("conversations.info"), 1);
    c.call::<Value>(SlackMethod::TeamInfo, &[]).await.unwrap();

    clock.advance(Duration::from_secs(6));
    assert!(matches!(
        info(&c, "D1").await,
        Err(SlackError::RateLimited { .. })
    ));
    clock.advance(Duration::from_secs(1));
    info(&c, "D1").await.unwrap();
    assert_eq!(fake.requests("conversations.info"), 2);
}

#[tokio::test]
async fn ratelimited_in_a_200_body_behaves_the_same() {
    let fake = seeded().await;
    let clock = Clock::manual();
    let c = client_for(&fake, clock.clone());
    fake.ratelimited_body_header("conversations.info", Some("7"));
    assert!(matches!(
        info(&c, "D1").await,
        Err(SlackError::RateLimited { .. })
    ));
    assert!(matches!(
        info(&c, "D1").await,
        Err(SlackError::RateLimited { .. })
    ));
    assert_eq!(fake.requests("conversations.info"), 1);
    clock.advance(Duration::from_secs(7));
    info(&c, "D1").await.unwrap();
}

#[tokio::test]
async fn a_garbage_or_missing_retry_after_blocks_thirty_seconds() {
    for header in [Some("soon"), None] {
        let fake = seeded().await;
        let clock = Clock::manual();
        let c = client_for(&fake, clock.clone());
        fake.rate_limit_header("conversations.info", header);
        let before = clock.to_utc(clock.now_ms());
        let Err(SlackError::RateLimited { until, .. }) = info(&c, "D1").await else {
            panic!("expected RateLimited")
        };
        assert_eq!((until - before).num_seconds(), 30);
        clock.advance(Duration::from_secs(29));
        assert!(info(&c, "D1").await.is_err());
        clock.advance(Duration::from_secs(1));
        info(&c, "D1").await.unwrap();
    }
}

#[tokio::test]
async fn a_huge_retry_after_is_capped_at_fifteen_minutes() {
    let fake = seeded().await;
    let clock = Clock::manual();
    let c = client_for(&fake, clock.clone());
    fake.rate_limit("conversations.info", 86_400);
    let Err(SlackError::RateLimited { until, .. }) = info(&c, "D1").await else {
        panic!("expected RateLimited")
    };
    assert_eq!((until - clock.to_utc(0)).num_seconds(), 900);
}

// ── 4. budget ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn fifty_calls_in_a_minute_send_at_most_forty_five() {
    let fake = seeded().await;
    let clock = Clock::manual();
    let c = SlackClient::new(
        opts(&fake, clock.clone()).with_max_budget_wait(Duration::from_secs(5)),
        creds(USER_TOKEN),
    );
    let mut budget_errors = 0;
    for _ in 0..50 {
        match info(&c, "D1").await {
            Ok(_) => {}
            Err(SlackError::Budget { .. }) => budget_errors += 1,
            Err(e) => panic!("{e}"),
        }
    }
    assert_eq!(fake.requests("conversations.info"), 45);
    assert_eq!(budget_errors, 5);
    assert_eq!(
        c.limiter().requests_by_method()[&SlackMethod::ConversationsInfo],
        45
    );
}

#[tokio::test]
async fn with_the_default_wait_the_extra_calls_wait_for_the_window() {
    let fake = seeded().await;
    let clock = Clock::manual();
    let c = client_for(&fake, clock.clone());
    for _ in 0..50 {
        info(&c, "D1").await.unwrap();
    }
    assert!(clock.now_ms() >= 60_000, "the 46th call waited a minute");
    assert_eq!(fake.requests("conversations.info"), 50);
}

// ── 5. stall ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_stalled_method_times_out_and_the_next_call_works() {
    let fake = seeded().await;
    let c = SlackClient::new(
        opts(&fake, Clock::manual()).with_request_timeout(Duration::from_millis(300)),
        creds(USER_TOKEN),
    );
    fake.stall("conversations.info");
    assert_eq!(info(&c, "D1").await, Err(SlackError::Timeout));
    fake.unstall("conversations.info");
    info(&c, "D1").await.unwrap();
}

// ── 6. revoked ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_revoked_token_is_an_auth_failure() {
    let fake = seeded().await;
    let c = client_for(&fake, Clock::manual());
    fake.revoke();
    assert_eq!(
        info(&c, "D1").await,
        Err(SlackError::Auth(AuthFailure::TokenRevoked))
    );
    fake.revoke_with("invalid_auth");
    assert_eq!(
        info(&c, "D1").await,
        Err(SlackError::Auth(AuthFailure::InvalidAuth))
    );
    // A token the fake does not know.
    let fake = seeded().await;
    let bad = SlackClient::new(opts(&fake, Clock::manual()), creds("xoxp-wrong"));
    assert_eq!(
        info(&bad, "D1").await,
        Err(SlackError::Auth(AuthFailure::InvalidAuth))
    );
}

#[tokio::test]
async fn an_unreachable_slack_is_a_network_error() {
    let c = SlackClient::new(
        SlackOptions::for_tests("http://127.0.0.1:1/")
            .unwrap()
            .with_clock(Clock::manual()),
        creds(USER_TOKEN),
    );
    assert!(matches!(info(&c, "D1").await, Err(SlackError::Network(_))));
}

// ── 7. scope check ──────────────────────────────────────────────────────────

#[tokio::test]
async fn the_scope_check_reads_the_granted_header() {
    let fake = seeded().await;
    let c = client_for(&fake, Clock::manual());
    let ok = check_s1_scopes(&c.auth_test().await.unwrap().scopes);
    assert!(ok.missing.is_empty() && ok.unexpected.is_empty());
    assert!(ok.mark_read_available);

    // The real app is read-only: accepted, with Mark read unavailable.
    fake.with(|w| w.scopes.retain(|s| !s.ends_with(":write")));
    let ro = check_s1_scopes(&c.auth_test().await.unwrap().scopes);
    assert!(ro.missing.is_empty() && ro.unexpected.is_empty());
    assert!(!ro.mark_read_available);

    fake.with(|w| {
        w.scopes.retain(|s| s != "mpim:history");
        w.scopes.push("chat:write".into());
        w.scopes.push("admin".into());
    });
    let bad = check_s1_scopes(&c.auth_test().await.unwrap().scopes);
    assert_eq!(bad.missing, vec!["mpim:history"]);
    assert_eq!(bad.unexpected, vec![s("admin"), s("chat:write")]);
}

// ── 8. the base URL, redirects, the token's only road ───────────────────────

#[test]
fn a_base_url_that_is_not_loopback_cannot_be_built() {
    // `SlackOptions` has no public base-URL field and `for_tests` takes loopback only; the
    // production base is the pinned constant. (The base is also private, so a struct literal
    // does not compile outside the crate.)
    assert_eq!(SlackOptions::default().base_url(), "https://slack.com/api/");
    for refused in [
        "https://slack.com/api/chat.postMessage?x=",
        "https://slack.com/api/",
        "http://slack.com/api/",
        "http://127.0.0.1:1234/?channel=C1&text=x&y=",
        "http://127.0.0.1:1234/team.info/",
        "http://example.com/",
    ] {
        assert!(SlackOptions::for_tests(refused).is_err(), "{refused}");
    }
}

#[tokio::test]
async fn an_https_only_client_never_sends_plain_http() {
    let fake = seeded().await;
    let c = SlackClient::new(
        opts(&fake, Clock::manual()).with_https_enforced(),
        creds(USER_TOKEN),
    );
    assert!(matches!(info(&c, "D1").await, Err(SlackError::Network(_))));
    assert_eq!(fake.requests("conversations.info"), 0);
}

#[tokio::test]
async fn a_redirect_is_not_followed_so_the_token_goes_nowhere_else() {
    let fake = seeded().await;
    let elsewhere = seeded().await;
    fake.redirect(
        "conversations.info",
        &format!("{}conversations.info", elsewhere.base_url()),
    );
    let c = client_for(&fake, Clock::manual());
    assert_eq!(info(&c, "D1").await, Err(SlackError::Http(302)));
    assert_eq!(fake.requests("conversations.info"), 1);
    assert_eq!(
        elsewhere.requests("conversations.info"),
        0,
        "the redirect target was never called"
    );
}

#[tokio::test]
async fn the_token_travels_only_in_the_bearer_header() {
    let fake = seeded().await;
    let c = client_for(&fake, Clock::manual());
    // A GET and a POST (form body) method of each token kind.
    c.auth_test().await.unwrap();
    info(&c, "D1").await.unwrap();
    let _: Value = c
        .call(
            SlackMethod::ConversationsMark,
            &[("channel", s("D1")), ("ts", s("100.0"))],
        )
        .await
        .unwrap();
    let _: Value = c.call(SlackMethod::AppsConnectionsOpen, &[]).await.unwrap();
    assert_eq!(fake.violations(), Vec::<String>::new());
    assert_eq!(fake.requests("conversations.mark"), 1);
}

#[tokio::test]
async fn the_fake_refuses_a_token_in_the_url_or_form_and_the_wrong_verb() {
    // Proves the fake would catch the client's breach (so the test above means something).
    let fake = seeded().await;
    let http = reqwest::Client::new();
    let base = fake.base_url();
    let bearer = format!("Bearer {USER_TOKEN}");

    let r = http
        .get(format!(
            "{base}conversations.info?channel=D1&token={USER_TOKEN}"
        ))
        .header("Authorization", &bearer)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
    let r = http
        .get(format!(
            "{base}conversations.info?channel=D1&x={USER_TOKEN}"
        ))
        .header("Authorization", &bearer)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
    let r = http
        .post(format!("{base}conversations.mark"))
        .header("Authorization", &bearer)
        .form(&[("channel", "D1"), ("ts", "1.0"), ("token", USER_TOKEN)])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
    // POST to a read method, GET to a write method.
    let r = http
        .post(format!("{base}conversations.info"))
        .header("Authorization", &bearer)
        .form(&[("channel", "D1")])
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 405);
    let r = http
        .get(format!("{base}conversations.mark?channel=D1&ts=1.0"))
        .header("Authorization", &bearer)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 405);
    assert_eq!(fake.violations().len(), 5);
    assert_eq!(fake.marks(), vec![]);
}

// ── 9. response size ────────────────────────────────────────────────────────

#[tokio::test]
async fn an_oversize_body_is_a_closed_error_and_a_normal_one_still_reads() {
    let fake = seeded().await;
    fake.with(|w| {
        w.emoji = (0..200)
            .map(|i| (format!("e{i}"), format!("https://emoji.invalid/{i}.png")))
            .collect()
    });
    let small = SlackClient::new(
        opts(&fake, Clock::manual()).with_max_response_bytes(1024),
        creds(USER_TOKEN),
    );
    assert_eq!(
        small.call::<Value>(SlackMethod::EmojiList, &[]).await,
        Err(SlackError::TooLarge)
    );
    small
        .call::<Value>(SlackMethod::TeamInfo, &[])
        .await
        .unwrap();
    client_for(&fake, Clock::manual())
        .call::<Value>(SlackMethod::EmojiList, &[])
        .await
        .unwrap();
}

/// A server that never ends its chunked answer (no `Content-Length`): the read must stop at the cap.
#[tokio::test]
async fn an_endless_chunked_body_stops_at_the_cap() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 2048];
        let _ = sock.read(&mut buf).await;
        let head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n";
        if sock.write_all(head.as_bytes()).await.is_err() {
            return;
        }
        let chunk = format!("400\r\n{}\r\n", "x".repeat(0x400));
        while sock.write_all(chunk.as_bytes()).await.is_ok() {}
    });
    let c = SlackClient::new(
        SlackOptions::for_tests(&format!("http://{addr}/"))
            .unwrap()
            .with_clock(Clock::manual())
            .with_max_response_bytes(8 * 1024)
            .with_request_timeout(Duration::from_secs(5)),
        creds(USER_TOKEN),
    );
    assert_eq!(
        c.call::<Value>(SlackMethod::TeamInfo, &[]).await,
        Err(SlackError::TooLarge)
    );
    server.abort();
}

// ── 10. the Keychain item's name ────────────────────────────────────────────

fn rust_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// `keychain.rs` only compiles on macOS, so the name of the item is held by reading the source.
#[test]
fn the_keychain_item_has_the_production_name_and_the_probe_name_is_nowhere_in_src() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let keychain = std::fs::read_to_string(root.join("src/data/slack/keychain.rs")).unwrap();
    assert!(
        keychain.contains("pub const SERVICE: &str = \"dev.nostromo.fred.slack\";"),
        "SERVICE must be the production item name"
    );
    assert!(keychain.contains("pub const ACCOUNT: &str = \"default\";"));
    let mut files = vec![];
    rust_files(&root.join("src"), &mut files);
    assert!(files.len() > 50, "scanned only {} files", files.len());
    for f in files {
        let text = std::fs::read_to_string(&f).unwrap();
        assert!(!text.contains("nostromo-slack-probe"), "{}", f.display());
    }
}
