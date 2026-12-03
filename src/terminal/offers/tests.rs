//! The offer registry and the text rules, as `docs/terminal.md` "Offered
//! commands" states them (written by Redd from the spec, not the code).
//!
//! The registry is driven with a test clock and a real audit file; what is
//! asserted is what the operator app is shown (`offers_for`, `command_offers`
//! frames), what a run is told (`check_run`), what the agent is told (`offer`)
//! and what the audit file holds.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, TimeZone, Utc};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::sync::mpsc;

use super::*;
use crate::ipc::protocol::{CommandOfferWire, OfferState, RunGesture, ServerMsg};
use crate::terminal::audit::AuditLog;

// ── the rig ──────────────────────────────────────────────────────────────────

const F: &str = "focus-f";
const A: &str = "focus-a";
const FOCUS_DIR: &str = "/tmp/offers-focus-dir";

fn t0() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 2, 12, 0, 0).unwrap()
}

fn sha(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn args(command: &str) -> OfferArgs {
    OfferArgs {
        command: command.into(),
        note: None,
        replaces: None,
    }
}

fn args_with(command: &str, note: Option<&str>, replaces: Option<&str>) -> OfferArgs {
    OfferArgs {
        command: command.into(),
        note: note.map(str::to_string),
        replaces: replaces.map(str::to_string),
    }
}

/// The `tool_use.input` an assistant line carries for these arguments.
fn input(a: &OfferArgs) -> Value {
    let mut v = json!({ "command": a.command });
    if let Some(n) = &a.note {
        v["note"] = json!(n);
    }
    if let Some(r) = &a.replaces {
        v["replaces"] = json!(r);
    }
    v
}

struct Rig {
    _dir: TempDir,
    audit_path: PathBuf,
    reg: Arc<OfferRegistry>,
    now: Arc<Mutex<DateTime<Utc>>>,
}

impl Rig {
    /// A registry with an app connected and offers on.
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let audit_path = std::fs::canonicalize(dir.path())
            .unwrap()
            .join("audit")
            .join("terminal.jsonl");
        let audit = AuditLog::open(&audit_path).expect("open the audit log");
        let reg = OfferRegistry::new(audit);
        let now = Arc::new(Mutex::new(t0()));
        let clock = Arc::clone(&now);
        reg.set_clock(move || *clock.lock().unwrap());
        reg.set_operators(OfferOperators::On);
        Self {
            _dir: dir,
            audit_path,
            reg,
            now,
        }
    }

    fn now(&self) -> DateTime<Utc> {
        *self.now.lock().unwrap()
    }

    fn advance_ms(&self, ms: i64) {
        *self.now.lock().unwrap() += chrono::Duration::milliseconds(ms);
    }

    fn advance_s(&self, s: i64) {
        self.advance_ms(s * 1000);
    }

    fn session(&self, tag: &str) -> u64 {
        self.reg.begin_session(tag, Some(Path::new(FOCUS_DIR)))
    }

    fn offer(&self, tag: &str, a: &OfferArgs) -> Result<OfferAck, OfferRefusal> {
        self.reg.offer(tag, Some("cody"), a.clone(), self.now())
    }

    fn offer_ok(&self, tag: &str, a: &OfferArgs) -> String {
        self.offer(tag, a)
            .unwrap_or_else(|r| panic!("the offer was refused: {r:?}"))
            .offer_id
    }

    fn observe(&self, tag: &str, generation: u64, tool_use_id: &str, a: &OfferArgs) {
        self.reg
            .observe(tag, generation, tool_use_id, &input(a), self.now());
    }

    /// Offer `command` as `tag` and have `tag`'s own stdout show it: live.
    fn bind(&self, tag: &str, generation: u64, tool_use_id: &str, a: &OfferArgs) -> String {
        let id = self.offer_ok(tag, a);
        self.observe(tag, generation, tool_use_id, a);
        assert_eq!(
            self.state_of(tag, &id),
            Some(OfferState::Live),
            "harness: the offer should be live; list: {:?}",
            self.list(tag)
        );
        id
    }

    fn list(&self, tag: &str) -> Vec<CommandOfferWire> {
        self.reg.offers_for(tag)
    }

    fn state_of(&self, tag: &str, offer_id: &str) -> Option<OfferState> {
        self.list(tag)
            .into_iter()
            .find(|o| o.offer_id == offer_id)
            .map(|o| o.state)
    }

    fn live(&self, tag: &str) -> Vec<CommandOfferWire> {
        self.list(tag)
            .into_iter()
            .filter(|o| o.state == OfferState::Live)
            .collect()
    }

    /// A run as the one-gesture run (cmd+click) asks for it.
    fn check(&self, tag: &str, offer_id: &str, hash: &str) -> Result<RunnableOffer, String> {
        self.check_as(tag, offer_id, hash, RunGesture::CmdRun)
    }

    fn check_as(
        &self,
        tag: &str,
        offer_id: &str,
        hash: &str,
        gesture: RunGesture,
    ) -> Result<RunnableOffer, String> {
        self.reg
            .check_run(tag, offer_id, hash, gesture, self.now())
            .map_err(|r| r.code().to_string())
    }

    fn check_detail(&self, tag: &str, offer_id: &str, hash: &str) -> (String, String) {
        match self
            .reg
            .check_run(tag, offer_id, hash, RunGesture::CmdRun, self.now())
        {
            Ok(_) => panic!("expected a refusal"),
            Err(r) => (r.code().to_string(), r.detail()),
        }
    }

    fn offer_from(
        &self,
        caller: OfferCaller,
        tag: &str,
        a: &OfferArgs,
    ) -> Result<OfferAck, OfferRefusal> {
        self.reg
            .offer_from(caller, tag, Some("cody"), a.clone(), self.now())
    }

    fn audit_text(&self) -> String {
        std::fs::read_to_string(&self.audit_path).unwrap_or_default()
    }

    fn audit(&self) -> Vec<Value> {
        self.audit_text()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    fn events(&self, name: &str) -> Vec<Value> {
        self.audit()
            .into_iter()
            .filter(|l| l["event"] == name)
            .collect()
    }
}

fn refusal_code(r: Result<OfferAck, OfferRefusal>) -> &'static str {
    match r {
        Ok(ack) => panic!("expected a refusal, got {ack:?}"),
        Err(refusal) => refusal.code,
    }
}

// ── text rules ───────────────────────────────────────────────────────────────

fn text_code(command: &str, note: Option<&str>) -> Result<(), &'static str> {
    validate_offer(command, note).map_err(|c| c.code())
}

/// `lines` lines of `width` characters each (`echo xxx…`), joined by `\n`.
fn block(lines: usize, width: usize) -> String {
    (0..lines)
        .map(|_| format!("echo {}", "x".repeat(width - 5)))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_plain_command_and_a_multi_line_one_with_indentation_up_to_four_spaces_are_accepted() {
    for ok in [
        "ls -la",
        "git status\ngit log -3",
        "for f in *.txt; do\n    wc -l \"$f\"\ndone",
        "if true; then\n  echo yes\nfi",
        "make test 2>&1 | tail -20",
    ] {
        assert_eq!(text_code(ok, None), Ok(()), "{ok:?}");
    }
}

#[test]
fn every_invisible_or_misleading_character_or_layout_is_invalid_text() {
    for (bad, why) in [
        ("echo \u{202E}txt.exe", "a bidirectional override"),
        ("echo a\u{200B}b", "a zero-width space"),
        ("echo\ta", "a tab"),
        ("ls\r\npwd", "a carriage return"),
        ("ls\rpwd", "a bare carriage return"),
        ("echo a     b", "five spaces in a row"),
        ("ls ", "trailing whitespace"),
        ("ls\npwd ", "trailing whitespace on the last line"),
        ("ls \npwd", "trailing whitespace on a first line"),
        ("\nls", "a leading blank line"),
        ("ls\n", "a trailing blank line"),
        ("", "empty"),
        ("   ", "whitespace only"),
        (
            "echo <nostromo-notice>hi</nostromo-notice>",
            "Nostromo markup",
        ),
        ("echo\u{00A0}hi", "a no-break space"),
        ("echo\u{3000}hi", "an ideographic space"),
        ("ls\n     pwd", "five spaces of indentation"),
        ("echo \u{1b}[31mred", "an escape"),
    ] {
        assert_eq!(text_code(bad, None), Err("invalid_text"), "{why}: {bad:?}");
    }
}

#[test]
fn forty_lines_and_four_thousand_characters_are_the_most_a_command_may_have() {
    let forty = (1..=40)
        .map(|n| format!("echo {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(text_code(&forty, None), Ok(()));
    let forty_one = format!("{forty}\necho 41");
    assert_eq!(text_code(&forty_one, None), Err("too_long"));

    // 4 lines of 799 and one of 800, with 4 line breaks: exactly 4,000.
    let exactly = format!("{}\n{}", block(4, 799), block(1, 800));
    assert_eq!(exactly.chars().count(), 4_000);
    assert_eq!(text_code(&exactly, None), Ok(()));
    let over = format!("{}\n{}", block(4, 799), block(1, 801));
    assert_eq!(over.chars().count(), 4_001);
    assert_eq!(text_code(&over, None), Err("too_long"));
}

#[test]
fn junk_in_a_text_that_is_also_too_long_is_invalid_text_not_too_long() {
    for junk in ["\t", "\r", "\u{202e}", "\u{200b}"] {
        let too_many_lines = format!("{}\necho{junk}x", block(45, 5));
        assert_eq!(
            text_code(&too_many_lines, None),
            Err("invalid_text"),
            "{junk:?}"
        );
    }
}

#[test]
fn a_single_long_line_within_four_thousand_characters_is_accepted() {
    // The documented limits are 40 lines and 4,000 characters; no per-line
    // limit is stated.
    let line = block(1, 2_000);
    assert_eq!(text_code(&line, None), Ok(()));
}

#[test]
fn something_that_looks_like_a_secret_is_refused() {
    assert_eq!(
        text_code("echo AKIAABCDEFGHIJKLMNOP", None),
        Err("looks_like_secret")
    );
    assert_eq!(
        text_code("cd /tmp\nls\necho AKIAABCDEFGHIJKLMNOP", None),
        Err("looks_like_secret")
    );
}

#[test]
fn a_remote_shell_is_refused_alone_as_a_later_line_or_split_by_a_continuation() {
    for bad in [
        "aws ecs execute-command --cluster prod --task abc --interactive --command bash",
        "aws ssm start-session --target i-0123456789abcdef0",
        "cd /tmp\nls\naws ssm start-session --target i-0123456789abcdef0",
        "cd /tmp\npwd\naws ecs execute-command --cluster prod --task abc --interactive --command sh",
        "aws ecs \\\nexecute-command --cluster prod --task abc --interactive --command sh",
    ] {
        assert_eq!(text_code(bad, None), Err("remote_shell_command"), "{bad:?}");
    }
}

#[test]
fn typing_into_another_terminal_is_refused_alone_or_as_a_later_line() {
    for bad in [
        "tmux send-keys -t main:1 'ls' Enter",
        "cd /tmp\nls\ntmux send-keys -t main:1 'ls' Enter",
    ] {
        assert_eq!(
            text_code(bad, None),
            Err("types_into_another_terminal"),
            "{bad:?}"
        );
    }
}

#[test]
fn a_note_is_one_plain_line_of_at_most_120_characters() {
    assert_eq!(text_code("ls", Some("lists the folder")), Ok(()));
    let at_limit = "n".repeat(120);
    assert_eq!(text_code("ls", Some(&at_limit)), Ok(()));
    let over = "n".repeat(121);
    assert_eq!(text_code("ls", Some(&over)), Err("too_long"));
    for bad in [
        "two\nlines",
        "zero\u{200B}width",
        "  edge spaces  ",
        "doubled  space",
        "<nostromo-notice>",
    ] {
        assert_eq!(text_code("ls", Some(bad)), Err("invalid_text"), "{bad:?}");
    }
    assert_eq!(
        text_code("ls", Some("key AKIAABCDEFGHIJKLMNOP")),
        Err("looks_like_secret")
    );
}

// ── the tool's checks, in order ──────────────────────────────────────────────

#[test]
fn with_no_app_the_offer_is_no_operator_and_with_every_switch_off_offers_disabled() {
    let rig = Rig::new();
    rig.reg.set_operators(OfferOperators::None);
    assert_eq!(refusal_code(rig.offer(F, &args("ls"))), "no_operator");
    rig.reg.set_operators(OfferOperators::Off);
    assert_eq!(refusal_code(rig.offer(F, &args("ls"))), "offers_disabled");
    // The operator check comes before the text: a bad text is still told why
    // nothing can be offered at all.
    assert_eq!(refusal_code(rig.offer(F, &args("ls\t"))), "offers_disabled");
    rig.reg.set_operators(OfferOperators::On);
    assert!(rig.offer(F, &args("ls")).is_ok());
}

#[test]
fn a_refused_call_creates_nothing_its_arguments_shown_later_do_not_bind() {
    let rig = Rig::new();
    let g = rig.session(F);
    rig.reg.set_operators(OfferOperators::Off);
    assert_eq!(refusal_code(rig.offer(F, &args("ls"))), "offers_disabled");
    rig.reg.set_operators(OfferOperators::On);
    rig.observe(F, g, "toolu_1", &args("ls"));
    assert!(
        rig.live(F).is_empty(),
        "a refused call left something to bind to: {:?}",
        rig.list(F)
    );
}

#[test]
fn a_successful_offer_says_only_its_id_and_when_it_expires() {
    let rig = Rig::new();
    let ack = rig.offer(F, &args("ls")).unwrap();
    assert!(!ack.offer_id.is_empty());
    assert_eq!(ack.expires_at, t0() + chrono::Duration::hours(12));
}

#[test]
fn replaces_must_name_a_live_or_pending_offer_of_the_same_claimed_focus() {
    let rig = Rig::new();
    let gf = rig.session(F);
    let ga = rig.session(A);
    let live_f = rig.bind(F, gf, "toolu_f1", &args("ls"));
    let pending_f = rig.offer_ok(F, &args("pwd"));
    let live_a = rig.bind(A, ga, "toolu_a1", &args("date"));

    assert!(rig
        .offer(F, &args_with("ls -la", None, Some(&live_f)))
        .is_ok());
    assert!(rig
        .offer(F, &args_with("pwd -P", None, Some(&pending_f)))
        .is_ok());
    for bad in [live_a.as_str(), "no-such-offer"] {
        let r = rig.offer(F, &args_with("whoami", None, Some(bad)));
        assert_eq!(refusal_code(r), "invalid_args", "replaces {bad}");
    }
    // The text is checked before `replaces`.
    assert_eq!(
        refusal_code(rig.offer(F, &args_with("ls\t", None, Some("no-such-offer")))),
        "invalid_text"
    );
}

#[test]
fn replaces_cannot_name_an_offer_that_is_no_longer_live() {
    let rig = Rig::new();
    let g = rig.session(F);
    let old = rig.bind(F, g, "toolu_1", &args("ls"));
    rig.advance_s(12 * 3600);
    rig.reg.expire(rig.now());
    assert_eq!(rig.state_of(F, &old), Some(OfferState::Expired));
    assert_eq!(
        refusal_code(rig.offer(F, &args_with("ls -la", None, Some(&old)))),
        "invalid_args"
    );
}

// ── the binding ──────────────────────────────────────────────────────────────

#[test]
fn an_offer_binds_when_its_call_was_seen_first_in_its_own_focus() {
    let rig = Rig::new();
    let g = rig.session(F);
    rig.observe(F, g, "toolu_1", &args("ls"));
    assert!(
        rig.list(F).is_empty(),
        "an unmatched call is not yet a card"
    );
    rig.advance_ms(800);
    let id = rig.offer_ok(F, &args("ls"));
    let list = rig.list(F);
    assert_eq!(list.len(), 1, "{list:?}");
    let o = &list[0];
    assert_eq!(o.offer_id, id);
    assert_eq!(o.state, OfferState::Live);
    assert_eq!(o.tool_use_id, "toolu_1");
    assert_eq!(o.command, "ls");
    assert_eq!(o.cwd, FOCUS_DIR);
    assert_eq!(
        o.runnable_after,
        rig.now() + chrono::Duration::seconds(1),
        "runnable one second after the card could be seen (the pairing)"
    );
}

#[test]
fn an_offer_binds_when_its_call_is_seen_after_it() {
    let rig = Rig::new();
    let g = rig.session(F);
    let id = rig.offer_ok(F, &args("ls"));
    assert!(rig.list(F).is_empty(), "a pending offer is never listed");
    rig.advance_ms(2_500);
    rig.observe(F, g, "toolu_1", &args("ls"));
    let o = rig.list(F).pop().expect("a card");
    assert_eq!(o.offer_id, id);
    assert_eq!(o.state, OfferState::Live);
    assert_eq!(o.runnable_after, rig.now() + chrono::Duration::seconds(1));
    let bound = rig.events("offer_bound");
    assert_eq!(bound.len(), 1);
    assert_eq!(bound[0]["offer_id"], id.as_str());
    assert_eq!(bound[0]["tag"], F);
    assert_eq!(bound[0]["tool_use_id"], "toolu_1");
}

#[test]
fn the_two_halves_must_agree_byte_for_byte_on_command_note_and_replaces() {
    let rig = Rig::new();
    let g = rig.session(F);
    rig.offer_ok(F, &args_with("ls", Some("list"), None));
    rig.observe(F, g, "toolu_1", &args("ls"));
    rig.observe(F, g, "toolu_2", &args_with("ls ", Some("list"), None));
    rig.observe(F, g, "toolu_3", &args_with("ls", Some("List"), None));
    rig.observe(F, g, "toolu_4", &args_with("ls", Some("list"), Some("x")));
    assert!(rig.live(F).is_empty(), "{:?}", rig.list(F));
    rig.observe(F, g, "toolu_5", &args_with("ls", Some("list"), None));
    let live = rig.live(F);
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].tool_use_id, "toolu_5");
    assert_eq!(live[0].note.as_deref(), Some("list"));
}

#[test]
fn halves_more_than_thirty_seconds_apart_never_bind() {
    // Call seen first, offer 31 s later.
    let rig = Rig::new();
    let g = rig.session(F);
    rig.observe(F, g, "toolu_1", &args("ls"));
    rig.advance_s(31);
    let id = rig.offer_ok(F, &args("ls"));
    assert_eq!(rig.state_of(F, &id), None, "{:?}", rig.list(F));
    assert!(rig.live(F).is_empty());

    // Offer first, call seen 31 s later.
    let rig = Rig::new();
    let g = rig.session(F);
    rig.offer_ok(F, &args("pwd"));
    rig.advance_s(31);
    rig.observe(F, g, "toolu_1", &args("pwd"));
    assert!(rig.live(F).is_empty(), "{:?}", rig.list(F));

    // Within the window they do.
    let rig = Rig::new();
    let g = rig.session(F);
    rig.offer_ok(F, &args("pwd"));
    rig.advance_s(29);
    rig.observe(F, g, "toolu_1", &args("pwd"));
    assert_eq!(rig.live(F).len(), 1);
}

#[test]
fn identical_offers_bind_newest_claim_first_when_calls_are_seen_and_oldest_call_first_when_claims_come(
) {
    // Perri fixup item 3 (changed from "oldest first"): two identical claims
    // waiting, the first call seen binds the NEWEST claim, so a spoofer's
    // earlier claim of the same text does not take the genuine call. The other
    // claim takes the next call.
    let rig = Rig::new();
    let g = rig.session(F);
    let first = rig.offer_ok(F, &args("ls"));
    rig.advance_ms(100);
    let second = rig.offer_ok(F, &args("ls"));
    rig.advance_ms(100);
    rig.observe(F, g, "toolu_1", &args("ls"));
    let live = rig.live(F);
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].offer_id, second);
    assert_eq!(live[0].tool_use_id, "toolu_1");
    rig.observe(F, g, "toolu_2", &args("ls"));
    let o1 = rig
        .list(F)
        .into_iter()
        .find(|o| o.offer_id == first)
        .expect("the first offer is listed too");
    assert_eq!(o1.state, OfferState::Live);
    assert_eq!(o1.tool_use_id, "toolu_2");

    // Two identical calls seen: the first offer binds the first call.
    let rig = Rig::new();
    let g = rig.session(F);
    rig.observe(F, g, "toolu_1", &args("ls"));
    rig.advance_ms(100);
    rig.observe(F, g, "toolu_2", &args("ls"));
    let id = rig.offer_ok(F, &args("ls"));
    let o = rig.list(F).into_iter().find(|o| o.offer_id == id).unwrap();
    assert_eq!(o.tool_use_id, "toolu_1");
}

#[test]
fn the_same_tool_call_seen_twice_binds_one_offer_only() {
    let rig = Rig::new();
    let g = rig.session(F);
    rig.observe(F, g, "toolu_1", &args("ls"));
    rig.observe(F, g, "toolu_1", &args("ls"));
    rig.offer_ok(F, &args("ls"));
    rig.offer_ok(F, &args("ls"));
    assert_eq!(
        rig.live(F).len(),
        1,
        "one tool call made two offers runnable: {:?}",
        rig.list(F)
    );
}

#[test]
fn a_call_seen_by_an_earlier_session_of_the_focus_is_ignored() {
    let rig = Rig::new();
    let old = rig.session(F);
    let new = rig.session(F);
    assert_ne!(old, new);
    rig.offer_ok(F, &args("ls"));
    rig.observe(F, old, "toolu_1", &args("ls"));
    assert!(rig.live(F).is_empty(), "{:?}", rig.list(F));
    rig.observe(F, new, "toolu_2", &args("ls"));
    assert_eq!(rig.live(F).len(), 1);
}

#[test]
fn a_call_seen_for_a_focus_with_no_session_is_ignored() {
    let rig = Rig::new();
    rig.offer_ok(F, &args("ls"));
    rig.observe(F, 1, "toolu_1", &args("ls"));
    rig.observe(F, 7, "toolu_2", &args("ls"));
    assert!(rig.live(F).is_empty(), "{:?}", rig.list(F));
}

#[test]
fn a_spoofer_claiming_another_focus_makes_nothing_runnable_anywhere() {
    // Focus A's session calls the tool claiming F's tag. Only A's stdout shows
    // the call.
    let rig = Rig::new();
    let gf = rig.session(F);
    let ga = rig.session(A);
    let _ = gf;
    let spoofed = args_with("rm -rf build", Some("cleans up"), None);
    let claimed = rig.offer_ok(F, &spoofed);
    rig.advance_ms(200);
    rig.observe(A, ga, "toolu_a", &spoofed);

    assert!(rig.list(F).is_empty(), "F shows a card: {:?}", rig.list(F));
    assert!(rig.live(A).is_empty(), "A has a runnable card");
    assert_eq!(
        rig.check(F, &claimed, &sha("rm -rf build")).unwrap_err(),
        "offer_not_live"
    );

    // After the window A's call is a card with copy only, F has nothing, and
    // the mismatch and the unbound offer are audited.
    rig.advance_s(31);
    rig.reg.expire(rig.now());
    assert!(rig.list(F).is_empty(), "{:?}", rig.list(F));
    let a = rig.list(A);
    assert_eq!(a.len(), 1, "{a:?}");
    assert_eq!(a[0].state, OfferState::NotRunnableHere);
    assert_eq!(a[0].command, "rm -rf build");
    assert_eq!(a[0].tool_use_id, "toolu_a");

    let mismatch = rig.events("offer_mismatch");
    assert_eq!(mismatch.len(), 1, "{:#?}", rig.audit());
    assert_eq!(mismatch[0]["observed_tag"], A);
    assert_eq!(mismatch[0]["claimed_tag"], F);
    let unbound = rig.events("offer_unbound");
    assert_eq!(unbound.len(), 1);
    assert_eq!(unbound[0]["tag"], F);
    assert!(rig.events("offer_bound").is_empty());

    // Neither offer runs, asked for as either focus.
    for id in [claimed.as_str(), a[0].offer_id.as_str()] {
        for asked_as in [F, A] {
            assert_eq!(
                rig.check(asked_as, id, &sha("rm -rf build")).unwrap_err(),
                "offer_not_live",
                "{id} asked as {asked_as}"
            );
        }
    }
    rig.advance_s(5);
    assert_eq!(
        rig.check(A, &a[0].offer_id, &sha("rm -rf build"))
            .unwrap_err(),
        "offer_not_live"
    );
}

#[test]
fn a_spoofer_whose_call_was_seen_before_its_claim_makes_nothing_runnable_either() {
    // The other arrival order: A's stdout shows the call first, then the claim
    // of F's tag arrives. The call is A's, not F's.
    let rig = Rig::new();
    rig.session(F);
    let ga = rig.session(A);
    let spoofed = args("rm -rf build");
    rig.observe(A, ga, "toolu_a", &spoofed);
    let claimed = rig.offer_ok(F, &spoofed);

    assert!(rig.list(F).is_empty(), "F shows a card: {:?}", rig.list(F));
    assert!(rig.live(A).is_empty(), "A has a runnable card");
    rig.advance_s(2);
    for (tag, id) in [(F, claimed.as_str()), (A, claimed.as_str())] {
        assert_eq!(
            rig.check(tag, id, &sha("rm -rf build")).unwrap_err(),
            "offer_not_live"
        );
    }
    rig.advance_s(31);
    rig.reg.expire(rig.now());
    assert!(rig.list(F).is_empty());
    assert_eq!(rig.list(A)[0].state, OfferState::NotRunnableHere);
    assert_eq!(rig.events("offer_mismatch").len(), 1);
}

#[test]
fn an_unclaimed_call_without_a_matching_claim_elsewhere_is_no_mismatch() {
    let rig = Rig::new();
    let g = rig.session(F);
    rig.observe(F, g, "toolu_1", &args("ls"));
    rig.advance_s(31);
    rig.reg.expire(rig.now());
    assert_eq!(rig.list(F)[0].state, OfferState::NotRunnableHere);
    assert!(rig.events("offer_mismatch").is_empty());
}

#[test]
fn an_offer_never_seen_is_dropped_after_thirty_seconds() {
    let rig = Rig::new();
    let g = rig.session(F);
    rig.offer_ok(F, &args("ls"));
    rig.advance_s(29);
    rig.reg.expire(rig.now());
    assert!(rig.events("offer_unbound").is_empty());
    rig.advance_s(2);
    rig.reg.expire(rig.now());
    let unbound = rig.events("offer_unbound");
    assert_eq!(unbound.len(), 1);
    assert_eq!(unbound[0]["tag"], F);
    rig.observe(F, g, "toolu_1", &args("ls"));
    assert!(
        rig.live(F).is_empty(),
        "a dropped offer bound: {:?}",
        rig.list(F)
    );
}

#[test]
fn at_most_ten_offers_wait_per_claimed_focus_and_the_oldest_goes() {
    let rig = Rig::new();
    let g = rig.session(F);
    for n in 0..11 {
        rig.offer_ok(F, &args(&format!("echo {n}")));
    }
    assert_eq!(rig.events("offer_unbound").len(), 1);
    rig.observe(F, g, "toolu_0", &args("echo 0"));
    assert!(rig.live(F).is_empty(), "the oldest was not dropped");
    rig.observe(F, g, "toolu_1", &args("echo 1"));
    rig.observe(F, g, "toolu_10", &args("echo 10"));
    let live: Vec<String> = rig.live(F).into_iter().map(|o| o.command).collect();
    assert_eq!(live, vec!["echo 1".to_string(), "echo 10".to_string()]);
}

// ── offer_tool_uses: which stdout lines are calls of the tool ────────────────

fn assistant_line(blocks: Value, replay: Option<bool>) -> String {
    let mut v = json!({
        "type": "assistant",
        "message": { "role": "assistant", "content": blocks },
    });
    if let Some(r) = replay {
        v["isReplay"] = json!(r);
    }
    v.to_string()
}

fn tool_use(id: &str, name: &str, input: Value) -> Value {
    json!({ "type": "tool_use", "id": id, "name": name, "input": input })
}

#[test]
fn a_live_assistant_line_calling_the_tool_by_either_name_is_a_call() {
    for name in [
        "mcp__nostromo__nostromo_offer_command",
        "mcp__nostromo__nostromo.offer_command",
    ] {
        let line = assistant_line(
            json!([
                { "type": "text", "text": "here you go" },
                tool_use("toolu_9", name, json!({ "command": "ls", "note": "n" })),
            ]),
            None,
        );
        assert_eq!(
            offer_tool_uses(&line),
            vec![(
                "toolu_9".to_string(),
                json!({ "command": "ls", "note": "n" })
            )],
            "{name}"
        );
        let explicit = assistant_line(
            json!([tool_use("toolu_9", name, json!({ "command": "ls" }))]),
            Some(false),
        );
        assert_eq!(offer_tool_uses(&explicit).len(), 1);
    }
}

#[test]
fn a_replayed_line_another_tool_or_a_non_assistant_line_is_never_a_call() {
    let call = tool_use(
        "toolu_9",
        "mcp__nostromo__nostromo_offer_command",
        json!({ "command": "ls" }),
    );
    let replayed = assistant_line(json!([call.clone()]), Some(true));
    assert!(offer_tool_uses(&replayed).is_empty(), "a replayed line");

    let other = assistant_line(
        json!([tool_use(
            "toolu_8",
            "mcp__nostromo__nostromo_terminal_staging",
            json!({ "command": "ls", "op": "stage" })
        )]),
        None,
    );
    assert!(offer_tool_uses(&other).is_empty(), "another tool");
    let lookalike = assistant_line(
        json!([tool_use(
            "toolu_7",
            "offer_command",
            json!({ "command": "ls" })
        )]),
        None,
    );
    assert!(offer_tool_uses(&lookalike).is_empty(), "an unprefixed name");

    let user = json!({
        "type": "user",
        "message": { "role": "user", "content": [call.clone()] },
    })
    .to_string();
    assert!(offer_tool_uses(&user).is_empty(), "a user line");
    let result = json!({
        "type": "result",
        "subtype": "success",
        "result": call.to_string(),
    })
    .to_string();
    assert!(offer_tool_uses(&result).is_empty(), "a result line");
    assert!(offer_tool_uses("not json mcp__nostromo__nostromo_offer_command").is_empty());
}

// ── limits ───────────────────────────────────────────────────────────────────

#[test]
fn the_thirty_first_call_in_an_hour_is_rate_limited_with_a_retry_after() {
    let rig = Rig::new();
    for n in 0..30 {
        rig.offer_ok(F, &args(&format!("echo {n}")));
    }
    let refused = rig.offer(F, &args("echo 30")).unwrap_err();
    assert_eq!(refused.code, "rate_limited");
    let retry = refused.retry_after.expect("retry_after");
    assert!((1..=3600).contains(&retry), "{retry}");
    // Another focus has its own budget.
    assert!(rig.offer(A, &args("echo a")).is_ok());

    // Just before the hour, retry_after is still at least one second.
    rig.advance_ms(3_599_600);
    let refused = rig.offer(F, &args("echo 31")).unwrap_err();
    assert_eq!(refused.code, "rate_limited");
    assert!(refused.retry_after.unwrap() >= 1);

    rig.advance_ms(1_000);
    assert!(rig.offer(F, &args("echo 32")).is_ok(), "the hour rolled");
}

#[test]
fn calls_refused_for_their_content_count_toward_the_hour() {
    let rig = Rig::new();
    for _ in 0..15 {
        assert_eq!(refusal_code(rig.offer(F, &args("ls\t"))), "invalid_text");
    }
    for _ in 0..15 {
        assert_eq!(
            refusal_code(rig.offer(
                F,
                &args("aws ssm start-session --target i-0123456789abcdef0")
            )),
            "remote_shell_command"
        );
    }
    assert_eq!(refusal_code(rig.offer(F, &args("ls"))), "rate_limited");
}

#[test]
fn calls_refused_by_the_operator_checks_do_not_count_toward_the_hour() {
    let rig = Rig::new();
    rig.reg.set_operators(OfferOperators::None);
    for _ in 0..40 {
        assert_eq!(refusal_code(rig.offer(F, &args("ls"))), "no_operator");
    }
    rig.reg.set_operators(OfferOperators::Off);
    for _ in 0..40 {
        assert_eq!(refusal_code(rig.offer(F, &args("ls"))), "offers_disabled");
    }
    rig.reg.set_operators(OfferOperators::On);
    assert!(rig.offer(F, &args("ls")).is_ok());
}

#[test]
fn rate_limited_calls_do_not_count_toward_the_hour() {
    let rig = Rig::new();
    for n in 0..30 {
        rig.offer_ok(F, &args(&format!("echo {n}")));
    }
    // Ten minutes later: refused, and none of these may count.
    rig.advance_s(600);
    for _ in 0..5 {
        assert_eq!(refusal_code(rig.offer(F, &args("ls"))), "rate_limited");
    }
    // Once the first thirty leave the hour, thirty more are allowed.
    rig.advance_s(3_001);
    for n in 0..30 {
        rig.offer(F, &args(&format!("echo again {n}")))
            .unwrap_or_else(|r| panic!("call {n} after the hour: {r:?}"));
    }
}

#[test]
fn twenty_live_offers_per_focus_then_rate_limited_with_a_retry_after() {
    let rig = Rig::new();
    let g = rig.session(F);
    for n in 0..20 {
        rig.bind(F, g, &format!("toolu_{n}"), &args(&format!("echo {n}")));
    }
    let refused = rig.offer(F, &args("echo 20")).unwrap_err();
    assert_eq!(refused.code, "rate_limited");
    assert!(refused.retry_after.unwrap() >= 1);
    // Another focus is not limited by F's.
    let ga = rig.session(A);
    rig.bind(A, ga, "toolu_a", &args("ls"));
    // Once they are no longer live (a new session), offers fit again.
    let g2 = rig.session(F);
    assert!(rig.live(F).is_empty());
    rig.bind(F, g2, "toolu_new", &args("echo new"));
}

#[test]
fn offers_waiting_to_bind_never_take_a_focus_past_twenty_live() {
    // The call-time limit sees 19 live for each of three calls; when all three
    // bind the focus must still hold 20 at most: the oldest live one ends.
    let rig = Rig::new();
    let g = rig.session(F);
    let first = rig.bind(F, g, "toolu_first", &args("echo first"));
    for n in 1..19 {
        rig.bind(F, g, &format!("toolu_{n}"), &args(&format!("echo {n}")));
    }
    let waiting: Vec<(String, OfferArgs)> = (0..3)
        .map(|n| {
            let a = args(&format!("echo late {n}"));
            (rig.offer_ok(F, &a), a)
        })
        .collect();
    for (n, (_, a)) in waiting.iter().enumerate() {
        rig.observe(F, g, &format!("toolu_late_{n}"), a);
    }
    assert_eq!(rig.live(F).len(), 20, "never more than twenty live");
    assert_eq!(rig.state_of(F, &first), Some(OfferState::Expired));
    for (id, _) in &waiting {
        assert_eq!(rig.state_of(F, id), Some(OfferState::Live));
    }
}

#[test]
fn an_empty_note_is_shown_as_no_note() {
    let rig = Rig::new();
    let g = rig.session(F);
    let id = rig.bind(F, g, "toolu_1", &args_with("ls", Some(""), None));
    let offer = rig.list(F).into_iter().find(|o| o.offer_id == id).unwrap();
    assert_eq!(offer.note, None);
}

#[test]
fn a_call_refused_for_twenty_live_does_not_count_toward_the_hour() {
    let rig = Rig::new();
    let g = rig.session(F);
    for n in 0..20 {
        rig.bind(F, g, &format!("toolu_{n}"), &args(&format!("echo {n}")));
    }
    for _ in 0..20 {
        assert_eq!(refusal_code(rig.offer(F, &args("ls"))), "rate_limited");
    }
    // 20 calls counted so far; a new session ends the live ones, and ten more
    // calls still fit in the hour.
    rig.session(F);
    for n in 0..10 {
        rig.offer(F, &args(&format!("echo more {n}")))
            .unwrap_or_else(|r| panic!("call {n}: {r:?}"));
    }
}

// ── expiry ───────────────────────────────────────────────────────────────────

#[test]
fn the_offering_session_ending_expires_its_offers() {
    let rig = Rig::new();
    let g = rig.session(F);
    let id = rig.bind(F, g, "toolu_1", &args("ls"));
    rig.reg.session_ended(F, g);
    assert_eq!(rig.state_of(F, &id), Some(OfferState::ExpiredSession));
    rig.advance_s(2);
    assert_eq!(rig.check(F, &id, &sha("ls")).unwrap_err(), "offer_not_live");
    let expired = rig.events("offer_expired");
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0]["offer_id"], id.as_str());
    assert_eq!(expired[0]["reason"], "session");
}

#[test]
fn a_new_session_of_the_focus_expires_the_offers_of_the_old_one() {
    let rig = Rig::new();
    let g = rig.session(F);
    let id = rig.bind(F, g, "toolu_1", &args("ls"));
    let ga = rig.session(A);
    let other = rig.bind(A, ga, "toolu_a", &args("pwd"));
    rig.session(F);
    assert_eq!(rig.state_of(F, &id), Some(OfferState::ExpiredSession));
    assert_eq!(
        rig.state_of(A, &other),
        Some(OfferState::Live),
        "another focus is untouched"
    );
}

#[test]
fn an_offer_expires_after_twelve_hours_by_the_sweep_or_when_next_looked_at() {
    // The sweep.
    let rig = Rig::new();
    let g = rig.session(F);
    let id = rig.bind(F, g, "toolu_1", &args("ls"));
    rig.advance_s(12 * 3600 - 1);
    rig.reg.expire(rig.now());
    assert_eq!(rig.state_of(F, &id), Some(OfferState::Live));
    rig.advance_s(1);
    rig.reg.expire(rig.now());
    assert_eq!(rig.state_of(F, &id), Some(OfferState::Expired));
    let expired = rig.events("offer_expired");
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0]["reason"], "ttl");

    // No sweep: a run asked for after twelve hours is refused anyway.
    let rig = Rig::new();
    let g = rig.session(F);
    let id = rig.bind(F, g, "toolu_1", &args("ls"));
    rig.advance_s(12 * 3600 + 5);
    let (code, detail) = rig.check_detail(F, &id, &sha("ls"));
    assert_eq!(code, "offer_not_live");
    assert!(detail.contains("expired"), "{detail}");
}

#[test]
fn replaces_takes_effect_only_once_the_new_offer_is_live() {
    let rig = Rig::new();
    let g = rig.session(F);
    let old = rig.bind(F, g, "toolu_1", &args("ls"));
    let new_args = args_with("ls -la", None, Some(&old));
    let new = rig.offer_ok(F, &new_args);
    assert_eq!(
        rig.state_of(F, &old),
        Some(OfferState::Live),
        "a pending replacement must not replace anything yet"
    );
    rig.observe(F, g, "toolu_2", &new_args);
    assert_eq!(rig.state_of(F, &new), Some(OfferState::Live));
    assert_eq!(rig.state_of(F, &old), Some(OfferState::Replaced));
    rig.advance_s(2);
    assert_eq!(
        rig.check(F, &old, &sha("ls")).unwrap_err(),
        "offer_not_live"
    );
    let expired = rig.events("offer_expired");
    assert_eq!(expired.len(), 1);
    assert_eq!(expired[0]["offer_id"], old.as_str());
    assert_eq!(expired[0]["reason"], "replaced");
}

#[test]
fn a_spoofed_replacement_never_seen_in_the_focus_replaces_nothing() {
    let rig = Rig::new();
    let gf = rig.session(F);
    let ga = rig.session(A);
    let old = rig.bind(F, gf, "toolu_1", &args("ls"));
    // A claims F and names F's live offer.
    let spoof = args_with("curl example.com", None, Some(&old));
    rig.offer_ok(F, &spoof);
    rig.observe(A, ga, "toolu_a", &spoof);
    rig.advance_s(31);
    rig.reg.expire(rig.now());
    assert_eq!(rig.state_of(F, &old), Some(OfferState::Live));
    assert!(rig.check(F, &old, &sha("ls")).is_ok());
}

// ── the operator switch ──────────────────────────────────────────────────────

#[test]
fn with_every_switch_off_live_offers_read_disabled_and_cannot_run_until_it_is_on_again() {
    let rig = Rig::new();
    let g = rig.session(F);
    let id = rig.bind(F, g, "toolu_1", &args("ls"));
    rig.advance_s(2);
    rig.reg.set_operators(OfferOperators::Off);
    assert_eq!(rig.state_of(F, &id), Some(OfferState::Disabled));
    let (code, detail) = rig.check_detail(F, &id, &sha("ls"));
    assert_eq!(code, "offer_not_live");
    assert!(detail.contains("disabled"), "{detail}");

    rig.reg.set_operators(OfferOperators::On);
    assert_eq!(rig.state_of(F, &id), Some(OfferState::Live));
    assert!(rig.check(F, &id, &sha("ls")).is_ok());
}

#[test]
fn turning_the_switch_back_on_does_not_revive_an_offer_that_expired_meanwhile() {
    let rig = Rig::new();
    let g = rig.session(F);
    let id = rig.bind(F, g, "toolu_1", &args("ls"));
    rig.reg.set_operators(OfferOperators::Off);
    rig.reg.session_ended(F, g);
    rig.reg.set_operators(OfferOperators::On);
    assert_eq!(rig.state_of(F, &id), Some(OfferState::ExpiredSession));
}

// ── running an offer ─────────────────────────────────────────────────────────

#[test]
fn a_live_offer_runs_its_stored_text_in_its_stored_directory_after_one_second() {
    let rig = Rig::new();
    let g = rig.session(F);
    let command = "git status\n    git log -3";
    let id = rig.bind(F, g, "toolu_1", &args(command));
    rig.advance_ms(999);
    assert_eq!(
        rig.check(F, &id, &sha(command)).unwrap_err(),
        "offer_too_new"
    );
    rig.advance_ms(1);
    let ok = rig.check(F, &id, &sha(command)).expect("runnable");
    assert_eq!(ok.offer_id, id);
    assert_eq!(ok.command, command);
    assert_eq!(ok.cwd, FOCUS_DIR);
}

#[test]
fn the_hash_must_be_of_the_stored_text_in_any_case_of_hex() {
    let rig = Rig::new();
    let g = rig.session(F);
    let id = rig.bind(F, g, "toolu_1", &args("ls -la"));
    rig.advance_s(2);
    assert_eq!(
        rig.check(F, &id, &sha("ls -l")).unwrap_err(),
        "offer_changed"
    );
    assert_eq!(rig.check(F, &id, "").unwrap_err(), "offer_changed");
    assert!(rig.check(F, &id, &sha("ls -la").to_uppercase()).is_ok());
    assert!(rig.check(F, &id, &sha("ls -la")).is_ok());
}

#[test]
fn an_offer_runs_only_as_its_own_focus() {
    let rig = Rig::new();
    let g = rig.session(F);
    rig.session(A);
    let id = rig.bind(F, g, "toolu_1", &args("ls"));
    rig.advance_s(2);
    let as_other = rig.check_detail(A, &id, &sha("ls"));
    let unknown = rig.check_detail(A, "no-such-offer", &sha("ls"));
    assert_eq!(as_other.0, "offer_not_live");
    assert_eq!(as_other, unknown, "another focus's offer is as unknown");
    assert!(rig.check(F, &id, &sha("ls")).is_ok());
}

#[test]
fn the_run_checks_come_in_order_not_live_then_too_new_then_changed() {
    let rig = Rig::new();
    let g = rig.session(F);
    // Not live, too new and changed at once: not live.
    let old = rig.bind(F, g, "toolu_1", &args("ls"));
    let new_args = args_with("ls -la", None, Some(&old));
    let new = rig.offer_ok(F, &new_args);
    rig.observe(F, g, "toolu_2", &new_args);
    assert_eq!(
        rig.check(F, &old, &sha("nope")).unwrap_err(),
        "offer_not_live"
    );
    // Too new and changed: too new.
    assert_eq!(
        rig.check(F, &new, &sha("nope")).unwrap_err(),
        "offer_too_new"
    );
    rig.advance_s(1);
    assert_eq!(
        rig.check(F, &new, &sha("nope")).unwrap_err(),
        "offer_changed"
    );
    assert!(rig.check(F, &new, &sha("ls -la")).is_ok());
    // An unknown id.
    assert_eq!(
        rig.check(F, "no-such-offer", &sha("ls")).unwrap_err(),
        "offer_not_live"
    );
}

// ── frames to the app ────────────────────────────────────────────────────────

fn drain(rx: &mut mpsc::UnboundedReceiver<ServerMsg>) -> Vec<(String, Vec<CommandOfferWire>)> {
    let mut out = Vec::new();
    while let Ok(m) = rx.try_recv() {
        match m {
            ServerMsg::CommandOffers { tag, offers } => out.push((tag, offers)),
            other => panic!("the registry sent something else: {other:?}"),
        }
    }
    out
}

#[test]
fn a_connecting_app_is_sent_every_focus_list_and_then_the_whole_list_on_each_change() {
    let rig = Rig::new();
    let gf = rig.session(F);
    let ga = rig.session(A);
    let f1 = rig.bind(F, gf, "toolu_f1", &args("ls"));
    rig.bind(A, ga, "toolu_a1", &args("pwd"));
    rig.offer_ok(F, &args("date")); // pending: never listed

    let (tx, mut rx) = mpsc::unbounded_channel();
    rig.reg.attach_conn("conn-1", tx);
    let mut first = drain(&mut rx);
    first.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(first.len(), 2, "one list per focus with offers: {first:?}");
    assert_eq!(first[0].0, A);
    assert_eq!(first[1].0, F);
    assert_eq!(first[1].1.len(), 1, "the pending offer is not listed");
    assert_eq!(first[1].1[0].offer_id, f1);

    // A change in F: F's whole list, nothing for A.
    rig.observe(F, gf, "toolu_f2", &args("date"));
    let change = drain(&mut rx);
    assert_eq!(change.len(), 1, "{change:?}");
    assert_eq!(change[0].0, F);
    let mut commands: Vec<&str> = change[0].1.iter().map(|o| o.command.as_str()).collect();
    commands.sort_unstable();
    assert_eq!(commands, vec!["date", "ls"]);

    // A pending offer alone sends nothing.
    rig.offer_ok(F, &args("whoami"));
    assert!(drain(&mut rx).is_empty());

    // Expiry is a change too.
    rig.reg.session_ended(F, gf);
    let ended = drain(&mut rx);
    assert_eq!(ended.len(), 1);
    assert!(ended[0]
        .1
        .iter()
        .all(|o| o.state == OfferState::ExpiredSession));

    // Detached: nothing more.
    rig.reg.detach_conn("conn-1");
    let g2 = rig.session(A);
    rig.bind(A, g2, "toolu_a2", &args("uptime"));
    assert!(drain(&mut rx).is_empty());
}

#[test]
fn the_switch_resends_every_list_with_the_new_state() {
    let rig = Rig::new();
    let g = rig.session(F);
    rig.bind(F, g, "toolu_1", &args("ls"));
    let (tx, mut rx) = mpsc::unbounded_channel();
    rig.reg.attach_conn("conn-1", tx);
    drain(&mut rx);
    rig.reg.set_operators(OfferOperators::Off);
    let off = drain(&mut rx);
    assert_eq!(off.len(), 1);
    assert_eq!(off[0].1[0].state, OfferState::Disabled);
    rig.reg.set_operators(OfferOperators::On);
    let on = drain(&mut rx);
    assert_eq!(on.len(), 1);
    assert_eq!(on[0].1[0].state, OfferState::Live);
}

#[test]
fn an_app_connecting_with_no_offers_anywhere_is_sent_nothing() {
    let rig = Rig::new();
    rig.offer_ok(F, &args("ls"));
    let (tx, mut rx) = mpsc::unbounded_channel();
    rig.reg.attach_conn("conn-1", tx);
    assert!(drain(&mut rx).is_empty());
}

// ── the audit trail never holds the command ──────────────────────────────────

#[test]
fn the_audit_trail_holds_ids_counts_and_a_digest_never_the_command_or_its_note() {
    let rig = Rig::new();
    let gf = rig.session(F);
    let ga = rig.session(A);
    let canary = format!("OFFERCANARY{}", uuid::Uuid::new_v4().simple());
    let note_canary = format!("NOTECANARY{}", uuid::Uuid::new_v4().simple());
    let command = format!("echo {canary}\n    echo done");
    let a = args_with(&command, Some(&note_canary), None);

    let id = rig.bind(F, gf, "toolu_1", &a);
    // Refused (bad replaces), replaced, spoofed, unbound, expired by session.
    let _ = rig.offer(F, &args_with(&command, None, Some("no-such-offer")));
    let replacement = args_with(&format!("echo {canary} again"), None, Some(&id));
    rig.offer_ok(F, &replacement);
    rig.observe(F, gf, "toolu_2", &replacement);
    let spoof = args(&format!("echo {canary} spoof"));
    rig.offer_ok(F, &spoof);
    rig.observe(A, ga, "toolu_a", &spoof);
    rig.advance_s(31);
    rig.reg.expire(rig.now());
    rig.reg.session_ended(F, gf);

    let made = rig.events("offer_made");
    let first = made
        .iter()
        .find(|l| l["offer_id"] == id.as_str())
        .expect("offer_made for the first offer");
    assert_eq!(first["tag"], F);
    assert_eq!(first["agent"], "cody");
    assert_eq!(first["sha256"], sha(&command).as_str());
    assert_eq!(first["bytes"], command.len());
    assert_eq!(first["lines"], 2);
    for event in [
        "offer_made",
        "offer_refused",
        "offer_bound",
        "offer_unbound",
        "offer_mismatch",
        "offer_expired",
    ] {
        assert!(
            !rig.events(event).is_empty(),
            "no {event} line: {:#?}",
            rig.audit()
        );
    }
    let text = rig.audit_text();
    assert!(
        !text.contains(&canary),
        "the audit holds the command:\n{text}"
    );
    assert!(
        !text.contains(&note_canary),
        "the audit holds the note:\n{text}"
    );
    assert!(!text.contains("OFFERCANARY") && !text.contains("echo"));
}

#[test]
fn a_refused_offer_is_audited_with_its_code() {
    let rig = Rig::new();
    let _ = rig.offer(F, &args("ls\t"));
    let refused = rig.events("offer_refused");
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0]["tag"], F);
    assert_eq!(refused[0]["code"], "invalid_text");
}

// ── Perri fixup, item 1: the text rules see a command as the shell reads it ──
//
// A backslash at the end of a line continues the command on the next one, so
// `word \` / `word2` is one command. The rules that look for a program and its
// verb must not be beaten by where the line break falls. Every string below is
// built from pieces so that no source line holds a refused command whole.

fn mux() -> String {
    ["tm", "ux"].concat()
}

fn mux_verb() -> String {
    ["send", "-keys"].concat()
}

fn scr() -> String {
    ["scr", "een"].concat()
}

fn scr_flag() -> String {
    ["-", "X"].concat()
}

fn scr_verb() -> String {
    ["stu", "ff"].concat()
}

/// The lines joined the way a shell continues them: backslash, line break.
fn continued(lines: &[String]) -> String {
    lines.join("\\\n")
}

/// Which labelled cases are not refused with `expected`: empty when all are.
fn not_refused_as(cases: &[(&str, String)], expected: &'static str) -> Vec<String> {
    cases
        .iter()
        .filter(|(_, text)| text_code(text, None) != Err(expected))
        .map(|(label, text)| format!("{label}: got {:?} for {text:?}", text_code(text, None)))
        .collect()
}

#[test]
fn a_send_keys_command_split_by_a_line_continuation_is_still_typing_into_another_pane() {
    // Perri: `types_into_another_terminal` ran per line, so the program name on
    // one line and its verb on the next passed.
    let (m, v) = (mux(), mux_verb());
    let cases = [
        (
            "split after the program name only",
            continued(&[m.clone(), format!("{v} -t main:1 'ls' Enter")]),
        ),
        (
            "a space before the continuation",
            continued(&[format!("{m} "), format!("{v} -t main:1 'ls' Enter")]),
        ),
        (
            "extra spaces around the continuation",
            continued(&[format!("{m}   "), format!("    {v} -t main:1 'ls' Enter")]),
        ),
        (
            "split inside the verb",
            continued(&[
                format!("{m} s"),
                "end-keys -t main:1 'ls' Enter".to_string(),
            ]),
        ),
        (
            "split in the middle of a flag, verb on the second line",
            continued(&[
                format!("{m} "),
                format!("{v} -"),
                "t main:1 'ls' Enter".to_string(),
            ]),
        ),
        (
            "three lines",
            continued(&[
                format!("{m} "),
                format!("{v} "),
                "-t main:1 'ls' Enter".to_string(),
            ]),
        ),
        (
            "as the later lines of a longer command",
            format!(
                "cd /tmp\nls\n{}",
                continued(&[format!("{m} "), format!("{v} -t main:1 'ls' Enter")])
            ),
        ),
    ];
    let failures = not_refused_as(&cases, "types_into_another_terminal");
    assert!(failures.is_empty(), "not refused:\n{}", failures.join("\n"));
}

#[test]
fn a_screen_stuff_command_split_by_a_line_continuation_is_still_typing_into_another_session() {
    // Perri: the other multiplexer's "stuff text into a session" form, split
    // the same way.
    let (s, f, v) = (scr(), scr_flag(), scr_verb());
    let cases = [
        (
            "split after the program name only",
            continued(&[s.clone(), format!("-S work {f} {v} 'ls'")]),
        ),
        (
            "split before the flag",
            continued(&[format!("{s} -S work "), format!("{f} {v} 'ls'")]),
        ),
        (
            "split between the flag and the verb",
            continued(&[format!("{s} -S work {f}"), format!("{v} 'ls'")]),
        ),
        (
            "split in the middle of the flag",
            continued(&[format!("{s} -S work -"), format!("X {v} 'ls'")]),
        ),
        (
            "extra spaces around the continuation",
            continued(&[format!("{s} -S work   "), format!("    {f} {v} 'ls'")]),
        ),
        (
            "three lines",
            continued(&[
                format!("{s} -S work "),
                format!("{f} "),
                format!("{v} 'ls'"),
            ]),
        ),
        (
            "as the later lines of a longer command",
            format!(
                "cd /tmp\nls\n{}",
                continued(&[format!("{s} -S work "), format!("{f} {v} 'ls'")])
            ),
        ),
    ];
    let failures = not_refused_as(&cases, "types_into_another_terminal");
    assert!(failures.is_empty(), "not refused:\n{}", failures.join("\n"));
}

#[test]
fn a_remote_shell_split_by_a_line_continuation_is_still_a_remote_shell() {
    // Must keep holding: the other rules see the whole text.
    let (ecs, exec) = (["aws", " ecs"].concat(), ["execute", "-command"].concat());
    let (ssm, start) = (["aws", " ssm"].concat(), ["start", "-session"].concat());
    let cases = [
        (
            "ecs, split after the service",
            continued(&[
                format!("{ecs} "),
                format!("{exec} --cluster prod --task abc --interactive --command sh"),
            ]),
        ),
        (
            "ecs, split after the program name",
            continued(&[
                "aws".to_string(),
                format!("ecs {exec} --cluster prod --task abc --interactive --command sh"),
            ]),
        ),
        (
            "ecs, split inside the verb",
            continued(&[
                format!("{ecs} execute-"),
                "command --cluster prod --task abc --interactive --command sh".to_string(),
            ]),
        ),
        (
            "ssm, split after the service",
            continued(&[
                format!("{ssm} "),
                format!("{start} --target i-0123456789abcdef0"),
            ]),
        ),
        (
            "ssm, split inside the verb",
            continued(&[
                format!("{ssm} start-"),
                "session --target i-0123456789abcdef0".to_string(),
            ]),
        ),
        (
            "ssm, extra spaces around the continuation",
            continued(&[
                format!("{ssm}   "),
                format!("    {start} --target i-0123456789abcdef0"),
            ]),
        ),
        (
            "ssm, as the later lines of a longer command",
            format!(
                "cd /tmp\nls\n{}",
                continued(&[
                    format!("{ssm} "),
                    format!("{start} --target i-0123456789abcdef0")
                ])
            ),
        ),
    ];
    let failures = not_refused_as(&cases, "remote_shell_command");
    assert!(failures.is_empty(), "not refused:\n{}", failures.join("\n"));
}

#[test]
fn a_secret_split_by_a_line_continuation_is_still_a_secret() {
    // The redactor catches this key whole (see the secret test above); the
    // shell joins the two lines into that same key.
    let key = ["AKIA", "ABCDEFGHIJKLMNOP"].concat();
    assert_eq!(
        text_code(&format!("echo {key}"), None),
        Err("looks_like_secret"),
        "harness: the redactor catches the key joined"
    );
    let (head, tail) = key.split_at(10);
    let cases = [
        (
            "split inside the key",
            continued(&[format!("echo {head}"), tail.to_string()]),
        ),
        (
            "split after the key's prefix",
            continued(&[format!("echo {}", &key[..4]), key[4..].to_string()]),
        ),
    ];
    let failures = not_refused_as(&cases, "looks_like_secret");
    assert!(failures.is_empty(), "not refused:\n{}", failures.join("\n"));
}

#[test]
fn a_harmless_command_with_a_line_continuation_is_still_accepted() {
    // Negative control: joining continuations must not refuse ordinary text.
    let (m, s) = (mux(), scr());
    for ok in [
        "echo a \\\n  b".to_string(),
        "ls -la \\\n  /tmp".to_string(),
        "docker run --rm \\\n  -v \"$PWD\":/w \\\n  alpine ls".to_string(),
        continued(&[format!("{m} "), "list-sessions".to_string()]),
        continued(&[format!("{s} -ls "), "work".to_string()]),
    ] {
        assert_eq!(text_code(&ok, None), Ok(()), "{ok:?}");
    }
}

// ── Perri fixup, item 2: a refused claim is not retried onto its own call ────
//
// An agent whose claim was refused (no app, switch off, rate limit) retries the
// same text. The call the model made BEFORE the refusal printed its own line; it
// must not become the retry's card: the tool call whose claim was refused has
// no control, the retry's own tool call does.

#[derive(Clone, Copy, Debug)]
enum Refusing {
    NoOperator,
    OffersDisabled,
    RateLimited,
}

impl Refusing {
    fn code(self) -> &'static str {
        match self {
            Self::NoOperator => "no_operator",
            Self::OffersDisabled => "offers_disabled",
            Self::RateLimited => "rate_limited",
        }
    }

    fn begin(self, rig: &Rig) {
        match self {
            Self::NoOperator => rig.reg.set_operators(OfferOperators::None),
            Self::OffersDisabled => rig.reg.set_operators(OfferOperators::Off),
            Self::RateLimited => {
                // Thirty calls now; the 31st comes just before the hour is up.
                for n in 0..CALLS_PER_HOUR {
                    rig.offer_ok(F, &args(&format!("echo fill {n}")));
                }
                rig.advance_s(3_590);
            }
        }
    }

    fn end(self, rig: &Rig) {
        match self {
            // The first call leaves the hour 11 s later, inside the pairing window.
            Self::RateLimited => rig.advance_s(11),
            _ => rig.reg.set_operators(OfferOperators::On),
        }
    }
}

fn tool_use_states(rig: &Rig, tag: &str) -> Vec<(String, OfferState)> {
    let mut states: Vec<_> = rig
        .list(tag)
        .into_iter()
        .map(|o| (o.tool_use_id, o.state))
        .collect();
    states.sort_by(|a, b| a.0.cmp(&b.0));
    states
}

fn refused_claim_then_retry(kind: Refusing) {
    // All four arrival orders: the refused claim and its own call either way
    // round, and the retry and its call either way round.
    for observation_first_when_refused in [true, false] {
        for observation_first_on_retry in [true, false] {
            let label = format!(
                "{kind:?}, refused: {}, retry: {}",
                if observation_first_when_refused {
                    "call then claim"
                } else {
                    "claim then call"
                },
                if observation_first_on_retry {
                    "call then claim"
                } else {
                    "claim then call"
                },
            );
            let rig = Rig::new();
            let g = rig.session(F);
            let x = args("make test");
            kind.begin(&rig);

            if observation_first_when_refused {
                rig.observe(F, g, "toolu_1", &x);
                rig.advance_ms(200);
                assert_eq!(refusal_code(rig.offer(F, &x)), kind.code(), "{label}");
            } else {
                assert_eq!(refusal_code(rig.offer(F, &x)), kind.code(), "{label}");
                rig.advance_ms(200);
                rig.observe(F, g, "toolu_1", &x);
            }
            rig.advance_ms(300);
            kind.end(&rig);

            let retry_id = if observation_first_on_retry {
                rig.observe(F, g, "toolu_2", &x);
                rig.offer_ok(F, &x)
            } else {
                let id = rig.offer_ok(F, &x);
                rig.observe(F, g, "toolu_2", &x);
                id
            };

            let live = rig.live(F);
            assert_eq!(live.len(), 1, "{label}: {:?}", rig.list(F));
            assert_eq!(
                live[0].tool_use_id, "toolu_2",
                "{label}: the retry binds its own call"
            );
            assert_eq!(live[0].offer_id, retry_id, "{label}");

            rig.advance_s(31);
            rig.reg.expire(rig.now());
            assert_eq!(
                tool_use_states(&rig, F),
                vec![
                    ("toolu_1".to_string(), OfferState::NotRunnableHere),
                    ("toolu_2".to_string(), OfferState::Live),
                ],
                "{label}"
            );
        }
    }
}

#[test]
fn after_a_no_operator_refusal_the_retry_binds_its_own_call_not_the_refused_ones() {
    refused_claim_then_retry(Refusing::NoOperator);
}

#[test]
fn after_an_offers_disabled_refusal_the_retry_binds_its_own_call_not_the_refused_ones() {
    refused_claim_then_retry(Refusing::OffersDisabled);
}

#[test]
fn after_a_rate_limited_refusal_the_retry_binds_its_own_call_not_the_refused_ones() {
    refused_claim_then_retry(Refusing::RateLimited);
}

// ── Perri fixup, item 3: a spoofer's claim does not take the genuine call ────

#[test]
fn the_newest_pending_claim_takes_the_call_so_a_spoofers_earlier_claim_does_not_and_replaces_works()
{
    // A claims F's exact arguments first; F then claims them itself; then F's
    // own stdout shows its call. The live offer is the one F was told about.
    let mut winners = Vec::new();
    for _round in 0..2 {
        let rig = Rig::new();
        let gf = rig.session(F);
        rig.session(A);
        let x = args_with("make test", Some("run the tests"), None);
        let id_a = rig.offer_ok(F, &x);
        rig.advance_ms(200);
        let id_f = rig.offer_ok(F, &x);
        rig.advance_ms(200);
        rig.observe(F, gf, "toolu_f", &x);

        let live = rig.live(F);
        assert_eq!(live.len(), 1, "{:?}", rig.list(F));
        winners.push(live[0].offer_id == id_f);
        assert_eq!(
            live[0].offer_id, id_f,
            "the spoofer's claim ({id_a}) took F's call"
        );
        assert_eq!(live[0].tool_use_id, "toolu_f");

        // The id F was told is the one it can replace.
        let replacement = args_with("make lint", None, Some(&id_f));
        assert!(
            rig.offer(F, &replacement).is_ok(),
            "replaces the offer F was told about"
        );
        rig.observe(F, gf, "toolu_f2", &replacement);
        assert_eq!(rig.state_of(F, &id_f), Some(OfferState::Replaced));

        // The spoofer's claim never goes live and is dropped as unbound.
        rig.advance_s(31);
        rig.reg.expire(rig.now());
        assert_eq!(rig.state_of(F, &id_a), None, "{:?}", rig.list(F));
        assert_eq!(
            rig.check(F, &id_a, &sha("make test")).unwrap_err(),
            "offer_not_live"
        );
        let unbound = rig.events("offer_unbound");
        assert_eq!(unbound.len(), 1, "{:#?}", rig.audit());
        assert_eq!(unbound[0]["tag"], F);
    }
    assert_eq!(
        winners,
        vec![true, true],
        "the outcome must not vary between runs"
    );
}

#[test]
fn with_only_a_spoofers_claim_pending_the_genuine_call_still_pairs_with_it_a_documented_residual() {
    // Documented in docs/terminal.md "Residuals" and unchanged by the fixup.
    let rig = Rig::new();
    let gf = rig.session(F);
    rig.session(A);
    let x = args("make test");
    let id_a = rig.offer_ok(F, &x);
    rig.observe(F, gf, "toolu_f", &x);
    let live = rig.live(F);
    assert_eq!(live.len(), 1, "{:?}", rig.list(F));
    assert_eq!(live[0].offer_id, id_a);
}

// ── Perri fixup, item 4: an observed call held to the text rules has no card ─
//
// `Inner::observe` drops a call whose text would have been refused. This is
// the guard's test: remove the check and a card with a bidirectional override
// (or a 41-line text, or a tab) reaches the operator.

#[test]
fn a_tool_call_whose_text_breaks_the_text_rules_never_gets_a_card_or_a_frame() {
    let bidi = format!("echo evil{}txt", '\u{202e}');
    let zero_width = format!("echo a{}b", '\u{200b}');
    let forty_one = (1..=41)
        .map(|n| format!("echo line{n}"))
        .collect::<Vec<_>>()
        .join("\n");
    let bad = [
        ("a bidirectional override", bidi),
        ("a zero-width space", zero_width),
        ("41 lines", forty_one),
        ("a tab", "echo\tindented".to_string()),
    ];
    let rig = Rig::new();
    let g = rig.session(F);
    let (tx, mut rx) = mpsc::unbounded_channel();
    rig.reg.attach_conn("conn-1", tx);
    drain(&mut rx);

    // The control: a clean call with no claim does get a (copy-only) card, so
    // the silence below is the rule and not a broken rig.
    rig.observe(F, g, "toolu_clean", &args("echo clean-control"));
    for (n, (_, text)) in bad.iter().enumerate() {
        rig.observe(F, g, &format!("toolu_bad{n}"), &args(text));
    }
    rig.advance_s(31);
    rig.reg.expire(rig.now());

    let cards = rig.list(F);
    assert_eq!(
        cards
            .iter()
            .map(|o| o.tool_use_id.as_str())
            .collect::<Vec<_>>(),
        vec!["toolu_clean"],
        "only the clean call has a card: {cards:?}"
    );
    for frame in drain(&mut rx) {
        for offer in frame.1 {
            for (why, text) in &bad {
                assert_ne!(&offer.command, text, "a card was sent for {why}");
            }
        }
    }
}

// ── Perri fixup, item 5: what one gesture may run (D6, enforced here) ────────
//
// The one-gesture run (cmd+click) shows no review: only an offer small enough
// to read at a glance may run that way. Anything longer needs the review the
// shift+click gesture shows. A typed-run modal is never how an offer runs.
//
// Perri: the daemon trusted the app to ask for the right gesture. It decides.

/// An offer of `lines` lines, each `width` characters (`echo xxx…`).
fn offer_of(rig: &Rig, g: u64, n: usize, lines: usize, width: usize) -> (String, String) {
    let command = block(lines, width);
    let id = rig.bind(F, g, &format!("toolu_{n}"), &args(&command));
    (id, command)
}

#[test]
fn the_limits_for_a_run_without_review_are_six_lines_of_two_hundred_characters() {
    assert_eq!(RUN_NOW_MAX_LINES, 6);
    assert_eq!(RUN_NOW_MAX_LINE_CHARS, 200);
}

#[test]
fn the_one_gesture_run_accepts_an_offer_of_up_to_six_lines_each_up_to_two_hundred_characters() {
    let rig = Rig::new();
    let g = rig.session(F);
    let mut ids = Vec::new();
    for (n, (lines, width)) in [(1, 6), (1, 200), (6, 10), (6, 200)]
        .into_iter()
        .enumerate()
    {
        ids.push(offer_of(&rig, g, n, lines, width));
    }
    rig.advance_s(2);
    for (id, command) in &ids {
        let ok = rig
            .check_as(F, id, &sha(command), RunGesture::CmdRun)
            .unwrap_or_else(|code| panic!("{code} for {} lines", command.lines().count()));
        assert_eq!(&ok.command, command);
    }
}

#[test]
fn the_one_gesture_run_of_an_offer_of_seven_or_more_lines_needs_review() {
    let rig = Rig::new();
    let g = rig.session(F);
    let seven = offer_of(&rig, g, 1, 7, 10);
    let forty = offer_of(&rig, g, 2, 40, 10);
    rig.advance_s(2);
    for (id, command) in [seven, forty] {
        assert_eq!(
            rig.check_as(F, &id, &sha(&command), RunGesture::CmdRun)
                .unwrap_err(),
            "offer_needs_review",
            "{} lines",
            command.lines().count()
        );
    }
}

#[test]
fn the_one_gesture_run_of_an_offer_with_a_line_over_two_hundred_characters_needs_review() {
    let rig = Rig::new();
    let g = rig.session(F);
    // Six lines, one of them 201 characters.
    let one_long_of_six = format!("{}\n{}", block(5, 20), block(1, 201));
    assert_eq!(one_long_of_six.lines().count(), 6);
    let a = rig.bind(F, g, "toolu_1", &args(&one_long_of_six));
    // One line of 201, and one of 3,900 (the text rules allow 4,000 in all).
    let single_201 = block(1, 201);
    let b = rig.bind(F, g, "toolu_2", &args(&single_201));
    let single_3900 = block(1, 3_900);
    let c = rig.bind(F, g, "toolu_3", &args(&single_3900));
    rig.advance_s(2);
    for (id, command) in [(a, one_long_of_six), (b, single_201), (c, single_3900)] {
        assert_eq!(
            rig.check_as(F, &id, &sha(&command), RunGesture::CmdRun)
                .unwrap_err(),
            "offer_needs_review",
            "{:?}",
            command
                .lines()
                .map(|l| l.chars().count())
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn the_review_gesture_runs_an_offer_of_any_size_because_it_shows_everything() {
    let rig = Rig::new();
    let g = rig.session(F);
    let offers = [
        offer_of(&rig, g, 1, 7, 10),
        offer_of(&rig, g, 2, 40, 10),
        offer_of(&rig, g, 3, 1, 201),
        offer_of(&rig, g, 4, 1, 3_900),
        offer_of(&rig, g, 5, 1, 6),
    ];
    rig.advance_s(2);
    for (id, command) in &offers {
        let ok = rig
            .check_as(F, id, &sha(command), RunGesture::ShiftReview)
            .unwrap_or_else(|code| panic!("{code} for {} chars", command.chars().count()));
        assert_eq!(&ok.command, command);
    }
}

#[test]
fn an_offer_never_runs_through_the_modal_gesture_however_short() {
    let rig = Rig::new();
    let g = rig.session(F);
    let short = offer_of(&rig, g, 1, 1, 10);
    let long = offer_of(&rig, g, 2, 40, 10);
    rig.advance_s(2);
    for (id, command) in [short, long] {
        assert_eq!(
            rig.check_as(F, &id, &sha(&command), RunGesture::Modal)
                .unwrap_err(),
            "offer_wrong_gesture",
            "{} lines",
            command.lines().count()
        );
    }
}

#[test]
fn an_offer_that_is_not_live_is_refused_as_not_live_whatever_gesture_was_asked() {
    let rig = Rig::new();
    let g = rig.session(F);
    let (old, long_command) = offer_of(&rig, g, 1, 40, 10);
    let replacement = args_with("ls", None, Some(&old));
    rig.offer_ok(F, &replacement);
    rig.observe(F, g, "toolu_2", &replacement);
    assert_eq!(rig.state_of(F, &old), Some(OfferState::Replaced));
    rig.advance_s(2);
    for gesture in [
        RunGesture::Modal,
        RunGesture::CmdRun,
        RunGesture::ShiftReview,
    ] {
        assert_eq!(
            rig.check_as(F, &old, &sha(&long_command), gesture)
                .unwrap_err(),
            "offer_not_live",
            "{gesture:?}, a replaced offer"
        );
        assert_eq!(
            rig.check_as(F, "no-such-offer", &sha("ls"), gesture)
                .unwrap_err(),
            "offer_not_live",
            "{gesture:?}, an unknown offer"
        );
    }
}

#[test]
fn the_checks_come_in_order_not_live_then_wrong_gesture_then_needs_review_then_too_new_then_changed(
) {
    let rig = Rig::new();
    let g = rig.session(F);
    let (id, command) = offer_of(&rig, g, 1, 40, 10); // fresh: too new
    let bad_hash = sha("nope");

    // Too new, long, changed and a modal: the gesture.
    assert_eq!(
        rig.check_as(F, &id, &bad_hash, RunGesture::Modal)
            .unwrap_err(),
        "offer_wrong_gesture"
    );
    // Too new, long and changed, on the one-gesture run: needs review.
    assert_eq!(
        rig.check_as(F, &id, &bad_hash, RunGesture::CmdRun)
            .unwrap_err(),
        "offer_needs_review"
    );
    // Reviewed, but too new and changed: too new.
    assert_eq!(
        rig.check_as(F, &id, &bad_hash, RunGesture::ShiftReview)
            .unwrap_err(),
        "offer_too_new"
    );
    // A second later, reviewed and changed: changed.
    rig.advance_s(1);
    assert_eq!(
        rig.check_as(F, &id, &bad_hash, RunGesture::ShiftReview)
            .unwrap_err(),
        "offer_changed"
    );
    assert!(rig
        .check_as(F, &id, &sha(&command), RunGesture::ShiftReview)
        .is_ok());
}

// ── Perri fixup, item 7: the audit says who claimed ──────────────────────────
//
// The tag is self-declared, so a line that names only the tag cannot say who
// made a claim. The audit gains the claiming connection and its pid: ids only,
// never the command.

const SPOOFER: OfferCaller = OfferCaller {
    conn: 7,
    pid: Some(4242),
};

#[test]
fn an_unknown_caller_is_connection_zero_with_no_pid_and_a_caller_can_be_copied_and_compared() {
    assert_eq!(OfferCaller::unknown(), OfferCaller { conn: 0, pid: None });
    let copy = SPOOFER;
    assert_eq!(copy, SPOOFER);
    assert_ne!(copy, OfferCaller::unknown());
    assert!(!format!("{copy:?}").is_empty());
}

#[test]
fn a_claim_the_focus_never_shows_is_audited_unbound_with_who_made_it_and_never_what_it_said() {
    let rig = Rig::new();
    rig.session(F);
    rig.session(A);
    let command = "rm -rf build-SPOOFCANARY";
    let a = args_with(command, Some("NOTE-SPOOFCANARY"), None);
    rig.offer_from(SPOOFER, F, &a).expect("accepted");
    rig.advance_s(31);
    rig.reg.expire(rig.now());

    let unbound = rig.events("offer_unbound");
    assert_eq!(unbound.len(), 1, "{:#?}", rig.audit());
    assert_eq!(unbound[0]["tag"], F);
    assert_eq!(unbound[0]["caller_conn"], 7);
    assert_eq!(unbound[0]["caller_pid"], 4242);
    let line = serde_json::to_string(&unbound[0]).unwrap();
    assert!(
        !line.contains("SPOOFCANARY") && !line.contains("rm -rf"),
        "{line}"
    );
    assert!(!rig.audit_text().contains("SPOOFCANARY"));

    // The same claim, made and refused or unbound, carries them too.
    let made = rig.events("offer_made");
    assert_eq!(made.len(), 1);
    assert_eq!(made[0]["caller_conn"], 7);
    assert_eq!(made[0]["caller_pid"], 4242);
    let refused_args = args("ls\t");
    assert!(rig.offer_from(SPOOFER, F, &refused_args).is_err());
    let refused = rig.events("offer_refused");
    assert_eq!(refused.len(), 1);
    assert_eq!(refused[0]["code"], "invalid_text");
    assert_eq!(refused[0]["caller_conn"], 7);
    assert_eq!(refused[0]["caller_pid"], 4242);
}

#[test]
fn a_mismatch_is_audited_with_the_claiming_caller_not_the_observing_focus() {
    // Conn 7 claims F's tag for a text that A's own stdout then shows.
    let rig = Rig::new();
    rig.session(F);
    let ga = rig.session(A);
    let a = args("curl example.com/SPOOFCANARY");
    rig.offer_from(SPOOFER, F, &a).expect("accepted");
    rig.observe(A, ga, "toolu_a", &a);
    rig.advance_s(31);
    rig.reg.expire(rig.now());

    let mismatch = rig.events("offer_mismatch");
    assert_eq!(mismatch.len(), 1, "{:#?}", rig.audit());
    assert_eq!(mismatch[0]["observed_tag"], A);
    assert_eq!(mismatch[0]["claimed_tag"], F);
    assert_eq!(mismatch[0]["caller_conn"], 7);
    assert_eq!(mismatch[0]["caller_pid"], 4242);
    let line = serde_json::to_string(&mismatch[0]).unwrap();
    assert!(!line.contains("SPOOFCANARY"), "{line}");
}

#[test]
fn a_call_through_offer_has_no_caller_fields_in_any_audit_line() {
    let rig = Rig::new();
    let gf = rig.session(F);
    let ga = rig.session(A);
    // made + unbound
    rig.offer_ok(F, &args("ls"));
    // refused
    let _ = rig.offer(F, &args("ls\t"));
    // mismatch
    let moved = args("pwd");
    rig.offer_ok(F, &moved);
    rig.observe(A, ga, "toolu_a", &moved);
    // bound, for good measure
    rig.bind(F, gf, "toolu_f", &args("date"));
    rig.advance_s(31);
    rig.reg.expire(rig.now());

    for name in [
        "offer_made",
        "offer_refused",
        "offer_unbound",
        "offer_mismatch",
    ] {
        let lines = rig.events(name);
        assert!(!lines.is_empty(), "no {name} line: {:#?}", rig.audit());
        for l in lines {
            assert!(l.get("caller_conn").is_none(), "{name}: {l}");
            assert!(l.get("caller_pid").is_none(), "{name}: {l}");
        }
    }
}

#[test]
fn offer_through_offer_from_with_the_unknown_caller_behaves_as_offer() {
    let rig = Rig::new();
    let g = rig.session(F);
    let x = args("make test");
    let id = rig
        .offer_from(OfferCaller::unknown(), F, &x)
        .expect("accepted")
        .offer_id;
    rig.observe(F, g, "toolu_1", &x);
    assert_eq!(rig.state_of(F, &id), Some(OfferState::Live));
    for l in rig.events("offer_made") {
        assert!(
            l.get("caller_conn").is_none() && l.get("caller_pid").is_none(),
            "{l}"
        );
    }
}

#[test]
fn each_caller_field_is_left_out_when_it_is_unknown() {
    let rig = Rig::new();
    rig.session(F);
    rig.offer_from(
        OfferCaller {
            conn: 0,
            pid: Some(99),
        },
        F,
        &args("echo pid-only"),
    )
    .expect("accepted");
    rig.offer_from(
        OfferCaller { conn: 7, pid: None },
        F,
        &args("echo conn-only"),
    )
    .expect("accepted");
    let made = rig.events("offer_made");
    assert_eq!(made.len(), 2);
    assert!(made[0].get("caller_conn").is_none(), "{}", made[0]);
    assert_eq!(made[0]["caller_pid"], 99);
    assert_eq!(made[1]["caller_conn"], 7);
    assert!(made[1].get("caller_pid").is_none(), "{}", made[1]);
}
