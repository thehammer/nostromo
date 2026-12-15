//! Guard: nothing a Slack call touches (token, ids, names, message text, Slack's own
//! error strings, the response body) may reach a log line.
//!
//! This is its OWN test binary with ONE test and a process-wide subscriber (like
//! `fred_log_guard.rs`): a thread-local subscriber in a binary with parallel tests lets another
//! test's first visit to a call site cache "never log", and the guard then passes without seeing
//! the line. `try_init` also installs the `log` -> `tracing` bridge, so reqwest's and hyper's own
//! lines are captured too.

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use nostromo::data::slack::client::{SlackClient, SlackMethod, SlackOptions};
use nostromo::data::slack::credentials::{SlackCredentials, SlackSecret};
use nostromo::data::slack::error::SlackError;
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

fn s(v: &str) -> String {
    v.to_string()
}

async fn info(c: &SlackClient, id: &str) -> Result<Value, SlackError> {
    c.call(SlackMethod::ConversationsInfo, &[("channel", s(id))])
        .await
}

#[derive(Clone, Default)]
struct LogBuf(Arc<Mutex<Vec<u8>>>);

impl Write for LogBuf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuf {
    type Writer = LogBuf;
    fn make_writer(&'a self) -> LogBuf {
        self.clone()
    }
}

#[tokio::test]
async fn a_trace_log_of_the_whole_flow_holds_no_secret() {
    const TOKEN: &str = "xoxp-SECRET-TOKEN-1";
    let buf = LogBuf::default();
    tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(buf.clone())
        .with_ansi(false)
        .try_init()
        .expect("this binary installs the only global subscriber (and the log bridge)");

    let fake = FakeSlack::start().await;
    fake.with(|w| {
        w.user_token = TOKEN.into();
        w.team_name = "SECRET-TEAM-NAME".into();
    });
    let mut ch = conversation("C1", ConvKind::Public, "SECRET-CHANNEL-NAME");
    ch.messages
        .push(FakeMessage::new("100.0", "U0PEER", "SECRET message text"));
    fake.add_conversation(ch);

    let c = SlackClient::new(
        SlackOptions::for_tests(&fake.base_url())
            .unwrap()
            .with_clock(Clock::manual())
            .with_request_timeout(Duration::from_millis(300)),
        creds(TOKEN),
    );
    c.auth_test().await.unwrap();
    let _: Value = c.call(SlackMethod::TeamInfo, &[]).await.unwrap();
    let _: Value = c
        .call(SlackMethod::ConversationsHistory, &[("channel", s("C1"))])
        .await
        .unwrap();
    let _ = info(&c, "SECRET-PARAM-VALUE").await;
    fake.fail_with("emoji.list", "SECRET-MARKER-x");
    let e = c
        .call::<Value>(SlackMethod::EmojiList, &[])
        .await
        .unwrap_err();
    assert_eq!(e, SlackError::Other);
    let shown = format!("{e} {e:?} {c:?}");
    fake.rate_limit("usergroups.list", 3);
    let _ = c.call::<Value>(SlackMethod::UsergroupsList, &[]).await;
    fake.stall("users.info");
    let _ = c
        .call::<Value>(SlackMethod::UsersInfo, &[("user", s("SECRET-USER"))])
        .await;
    let decode: Result<Vec<u8>, _> = c.call(SlackMethod::TeamInfo, &[]).await;
    assert_eq!(decode, Err(SlackError::Decode));
    fake.revoke();
    let _ = info(&c, "C1").await;

    let log = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
    assert!(
        !log.is_empty(),
        "the capture saw nothing; the test proves nothing"
    );
    for needle in ["xoxp-", "SECRET", USER_TOKEN] {
        assert!(!log.contains(needle), "log leaked {needle:?}:\n{log}");
        assert!(!shown.contains(needle));
    }
}
