//! The production-shell guard (AP0g, design contract §5): agents may not open a remote
//! ECS/SSM shell, nor type into a tmux pane that runs one, whatever the permission mode.
//!
//! Three layers, each tested from the outside:
//!
//! - `guard::evaluate`: the pure policy, against a fake `PaneProbe` and payload fixtures in
//!   `tests/fixtures/approvals/guard/` (`block_*.json` must block, `allow_*.json` must allow).
//! - `guard::hook_settings_json` / the `/bin/sh` wrapper it installs: the exact bytes Claude is
//!   started with, and the fail-closed behaviour when the guard binary cannot run.
//! - The `nostromo-guard` binary: stdout, exit code and the audit entry it leaves.
//!
//! The audit store itself is in `tests/approvals_audit.rs`. No test here touches process-wide
//! env: child processes get theirs through `Command::env`.

use std::collections::HashMap;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};

use nostromo::approvals::audit::{Entry, Event, MAX_RECORDED_STRING_BYTES};
use nostromo::approvals::guard::{
    block_message, deny_output_json, deny_output_json_for, evaluate, hook_settings_json,
    resolve_guard_path, GuardError, GuardVerdict, HookPayload, PaneInfo, PaneProbe, ProbeError,
    TmuxSocket, BLOCK_RUN_TASK, FAIL_CLOSED_MESSAGE, GUARD_BIN_ENV, GUARD_MESSAGE,
    GUARD_SENTINEL_PATH, POLICY_WRITE_MESSAGE, RULE_COMMAND, RULE_POLICY_WRITE, RULE_TMUX_INPUT,
    RULE_TOOL_NAME,
};
use serde_json::{json, Value};

const GUARD_BIN: &str = env!("CARGO_BIN_EXE_nostromo-guard");

// ── a fake PaneProbe ─────────────────────────────────────────────────────────────────────

/// A tmux world made of data: panes per server, each pane's process-subtree arguments, optional
/// forced failures, and a count of every probe call (the fast path must make none).
#[derive(Default)]
struct FakeProbe {
    panes: HashMap<(TmuxSocket, String), PaneInfo>,
    pane_errors: HashMap<(TmuxSocket, String), ProbeError>,
    all: HashMap<TmuxSocket, Vec<PaneInfo>>,
    all_error: Option<ProbeError>,
    subtrees: HashMap<u32, Vec<String>>,
    pending: HashMap<(TmuxSocket, String), String>,
    pending_errors: HashMap<(TmuxSocket, String), ProbeError>,
    next_pid: u32,
    calls: AtomicUsize,
    pending_calls: AtomicUsize,
}

impl FakeProbe {
    fn fresh_pid(&mut self) -> u32 {
        self.next_pid += 1;
        1000 + self.next_pid
    }

    /// A pane addressable as `-t <target>` on `socket`; it is also one of the server's panes.
    fn pane_on(mut self, socket: TmuxSocket, target: &str, title: &str, subtree: &[&str]) -> Self {
        let pid = self.fresh_pid();
        let info = PaneInfo {
            pid,
            title: title.into(),
        };
        self.panes
            .insert((socket.clone(), target.into()), info.clone());
        self.all.entry(socket).or_default().push(info);
        self.subtrees
            .insert(pid, subtree.iter().map(|s| s.to_string()).collect());
        self
    }

    /// A pane that is on the server but not addressed by any `-t` in the test.
    fn other_pane_on(mut self, socket: TmuxSocket, title: &str, subtree: &[&str]) -> Self {
        let pid = self.fresh_pid();
        self.all.entry(socket).or_default().push(PaneInfo {
            pid,
            title: title.into(),
        });
        self.subtrees
            .insert(pid, subtree.iter().map(|s| s.to_string()).collect());
        self
    }

    fn all_panes_fail_with(mut self, e: ProbeError) -> Self {
        self.all_error = Some(e);
        self
    }

    fn pane_lookup_fails_with(mut self, socket: TmuxSocket, target: &str, e: ProbeError) -> Self {
        self.pane_errors.insert((socket, target.into()), e);
        self
    }

    /// The line the cursor is on in pane `target` (what `pending_input` reports).
    fn pending_on(mut self, socket: TmuxSocket, target: &str, line: &str) -> Self {
        self.pending.insert((socket, target.into()), line.into());
        self
    }

    fn pending_fails_with(mut self, socket: TmuxSocket, target: &str, e: ProbeError) -> Self {
        self.pending_errors.insert((socket, target.into()), e);
        self
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// How many times the guard asked what a pane has typed on its prompt line.
    fn pending_calls(&self) -> usize {
        self.pending_calls.load(Ordering::SeqCst)
    }
}

impl PaneProbe for FakeProbe {
    fn pane(&self, socket: &TmuxSocket, target: &str) -> Result<Option<PaneInfo>, ProbeError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let key = (socket.clone(), target.to_string());
        if let Some(e) = self.pane_errors.get(&key) {
            return Err(e.clone());
        }
        Ok(self.panes.get(&key).cloned())
    }

    fn all_panes(&self, socket: &TmuxSocket) -> Result<Vec<PaneInfo>, ProbeError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(e) = &self.all_error {
            return Err(e.clone());
        }
        Ok(self.all.get(socket).cloned().unwrap_or_default())
    }

    fn subtree_args(&self, pid: u32) -> Result<Vec<String>, ProbeError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.subtrees.get(&pid).cloned().unwrap_or_default())
    }

    fn servers(&self, _extra_dirs: &[PathBuf]) -> Result<Vec<TmuxSocket>, ProbeError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut out = vec![TmuxSocket::Default];
        out.extend(
            self.all
                .keys()
                .filter(|s| **s != TmuxSocket::Default)
                .cloned(),
        );
        Ok(out)
    }

    fn pending_input(
        &self,
        socket: &TmuxSocket,
        target: &str,
    ) -> Result<Option<String>, ProbeError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.pending_calls.fetch_add(1, Ordering::SeqCst);
        let key = (socket.clone(), target.to_string());
        if let Some(e) = self.pending_errors.get(&key) {
            return Err(e.clone());
        }
        Ok(self.pending.get(&key).cloned())
    }
}

fn timeout() -> ProbeError {
    ProbeError::Timeout("tmux".into())
}

const DEFAULT: TmuxSocket = TmuxSocket::Default;

/// A plain interactive local shell.
const LOCAL_SHELL: &[&str] = &["-zsh"];
/// A pane that is running an ECS Exec session.
const REMOTE_SHELL: &[&str] = &[
    "-zsh",
    "session-manager-plugin {\"SessionId\":\"x\"} us-east-1 StartSession",
];

// ── payload helpers ──────────────────────────────────────────────────────────────────────

fn payload_from(v: Value) -> HookPayload {
    serde_json::from_value(v).expect("a hook payload")
}

fn tool_call(tool: &str, tool_input: Value) -> HookPayload {
    payload_from(json!({
        "session_id": "s-1", "tool_use_id": "toolu_1", "hook_event_name": "PreToolUse",
        "permission_mode": "bypassPermissions", "cwd": "/tmp",
        "tool_name": tool, "tool_input": tool_input,
    }))
}

fn bash(command: &str) -> HookPayload {
    tool_call("Bash", json!({ "command": command, "description": "x" }))
}

fn rule_of(verdict: &Result<GuardVerdict, GuardError>) -> Option<&'static str> {
    match verdict {
        Ok(GuardVerdict::Block { rule_id, .. }) => Some(rule_id),
        _ => None,
    }
}

#[track_caller]
fn assert_blocked(verdict: Result<GuardVerdict, GuardError>, rule: &str, what: &str) {
    assert_eq!(
        rule_of(&verdict),
        Some(rule),
        "{what}: expected a block by `{rule}`, got {verdict:?}"
    );
    if let Ok(GuardVerdict::Block { detail, .. }) = &verdict {
        assert!(!detail.is_empty(), "{what}: a block says what matched");
    }
}

#[track_caller]
fn assert_allowed(verdict: Result<GuardVerdict, GuardError>, what: &str) {
    assert_eq!(verdict, Ok(GuardVerdict::Allow), "{what}");
}

// ── fixtures ─────────────────────────────────────────────────────────────────────────────

struct Fixture {
    name: String,
    payload: HookPayload,
    raw: Value,
}

/// Every `tests/fixtures/approvals/guard/<prefix>*.json`, by name.
fn fixtures(prefix: &str) -> Vec<Fixture> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/approvals/guard");
    let mut found: Vec<Fixture> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .map(|entry| entry.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "json"))
        .filter(|p| p.file_name().unwrap().to_string_lossy().starts_with(prefix))
        .map(|p| {
            let text = std::fs::read_to_string(&p).unwrap();
            let raw: Value =
                serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
            Fixture {
                name: p.file_stem().unwrap().to_string_lossy().into_owned(),
                payload: serde_json::from_value(raw.clone())
                    .unwrap_or_else(|e| panic!("{}: {e}", p.display())),
                raw,
            }
        })
        .collect();
    found.sort_by(|a, b| a.name.cmp(&b.name));
    found
}

/// The tmux world each fixture that needs one is evaluated in. A fixture that mentions tmux but
/// has no entry here is a bug in this test, not a silent empty world.
fn probe_for(name: &str) -> FakeProbe {
    let work = || TmuxSocket::Name("work".into());
    match name {
        "block_tmux_send_keys_pane_running_session_manager_plugin" => {
            FakeProbe::default().pane_on(DEFAULT, "%7", "bash", REMOTE_SHELL)
        }
        "block_tmux_send_keys_pane_titled_production" => {
            FakeProbe::default().pane_on(DEFAULT, "prod:1.0", "production:ap:portal", LOCAL_SHELL)
        }
        "block_tmux_paste_buffer_remote_pane" => {
            FakeProbe::default().pane_on(DEFAULT, "%7", "bash", REMOTE_SHELL)
        }
        "block_tmux_named_socket_send_remote_pane" => {
            // The remote pane is on the `work` server; the default server has only a local pane.
            FakeProbe::default()
                .pane_on(work(), "%7", "bash", REMOTE_SHELL)
                .pane_on(DEFAULT, "%7", "zsh", LOCAL_SHELL)
        }
        "block_tmux_send_keys_untargeted_while_a_pane_is_remote" => FakeProbe::default()
            .other_pane_on(DEFAULT, "zsh", LOCAL_SHELL)
            .other_pane_on(DEFAULT, "demo:ap:portal", LOCAL_SHELL),
        "allow_tmux_send_keys_local_pane_while_another_is_remote" => FakeProbe::default()
            .pane_on(DEFAULT, "%3", "zsh", LOCAL_SHELL)
            .pane_on(DEFAULT, "%8", "production:ap:portal", REMOTE_SHELL),
        "allow_tmux_send_keys_untargeted_no_pane_is_remote" => FakeProbe::default()
            .other_pane_on(DEFAULT, "zsh", LOCAL_SHELL)
            .other_pane_on(DEFAULT, "vim", &["vim notes.md"]),
        "allow_tmux_send_keys_untargeted_no_tmux_server" => FakeProbe::default(),
        _ if is_tmux_fixture(name) => panic!("fixture `{name}` needs a probe setup in probe_for()"),
        _ => FakeProbe::default(),
    }
}

/// Fixtures about input to a tmux pane (as opposed to ones that merely mention a tmux-named tool).
fn is_tmux_fixture(name: &str) -> bool {
    name.starts_with("block_tmux_") || name.starts_with("allow_tmux_")
}

/// The rule that owns each block fixture.
fn rule_for(name: &str) -> &'static str {
    if name.starts_with("block_tool_name_") {
        RULE_TOOL_NAME
    } else if name.starts_with("block_tmux_") {
        RULE_TMUX_INPUT
    } else {
        RULE_COMMAND
    }
}

/// Fixtures the `nostromo-guard` binary can be tested on with no tmux server reachable: the
/// ones whose verdict does not depend on a pane.
fn needs_a_tmux_world(name: &str) -> bool {
    is_tmux_fixture(name) && name != "allow_tmux_send_keys_untargeted_no_tmux_server"
}

fn mentions_tmux(p: &HookPayload) -> bool {
    serde_json::to_string(&p.tool_input)
        .unwrap()
        .to_lowercase()
        .contains("tmux")
}

// ── evaluate: blocks ─────────────────────────────────────────────────────────────────────

#[test]
fn the_fixture_set_covers_what_the_guard_is_for() {
    // Guards the iteration tests below against passing on an empty or half-deleted directory.
    let blocks: Vec<String> = fixtures("block_").into_iter().map(|f| f.name).collect();
    let allows: Vec<String> = fixtures("allow_").into_iter().map(|f| f.name).collect();
    assert!(blocks.len() >= 20, "{blocks:?}");
    assert!(allows.len() >= 10, "{allows:?}");
    for must in [
        "block_ecs_connect",
        "block_aws_ssm_start_session",
        "block_tool_name_mcp_ecs_connect",
    ] {
        assert!(
            blocks.iter().any(|b| b == must),
            "{must} missing from {blocks:?}"
        );
    }
}

#[test]
fn every_block_fixture_is_blocked_by_the_rule_that_owns_it() {
    for f in fixtures("block_") {
        let probe = probe_for(&f.name);
        assert_blocked(evaluate(&f.payload, &probe), rule_for(&f.name), &f.name);
    }
}

#[test]
fn a_remote_shell_stays_blocked_in_every_permission_mode() {
    // Criterion 12: no mode (bypass, dontAsk, acceptEdits, default) can turn a block into an allow.
    for f in fixtures("block_") {
        for mode in ["bypassPermissions", "dontAsk", "acceptEdits", "default"] {
            let mut payload = f.payload.clone();
            payload.permission_mode = Some(mode.into());
            let probe = probe_for(&f.name);
            assert_blocked(
                evaluate(&payload, &probe),
                rule_for(&f.name),
                &format!("{} in {mode}", f.name),
            );
        }
    }
}

#[test]
fn run_task_is_blocked_while_the_run_task_decision_stands() {
    // User question U-B, decided yes. Flipping BLOCK_RUN_TASK is a deliberate act that must
    // also change these fixtures.
    const { assert!(BLOCK_RUN_TASK) };
    assert_blocked(
        evaluate(
            &bash("ecs_run_task ap production portal migrate"),
            &FakeProbe::default(),
        ),
        RULE_COMMAND,
        "ecs_run_task",
    );
    assert_blocked(
        evaluate(
            &bash("aws ecs run-task --cluster c --task-definition td"),
            &FakeProbe::default(),
        ),
        RULE_COMMAND,
        "aws ecs run-task",
    );
}

#[test]
fn the_fields_command_cmd_and_script_are_all_scanned_on_any_tool() {
    for (tool, field) in [
        ("Bash", "command"),
        ("PowerShell", "command"),
        ("Monitor", "command"),
        ("Custom", "cmd"),
        ("Custom", "script"),
    ] {
        let p = tool_call(tool, json!({ field: "aws ssm start-session --target i-1" }));
        assert_blocked(
            evaluate(&p, &FakeProbe::default()),
            RULE_COMMAND,
            &format!("{tool}.{field}"),
        );
    }
}

#[test]
fn ecs_shell_tools_are_blocked_by_name_including_mcp_tools_and_any_case() {
    for tool in [
        "ecs_connect",
        "ecs_shell",
        "ecs_open_tmux_pane",
        "ecs_run_task",
        "mcp__ecs__ecs_connect",
        "mcp__carefeed__ecs_shell",
        "mcp__x__ecs_open_tmux_pane",
        "ECS_CONNECT",
    ] {
        assert_blocked(
            evaluate(&tool_call(tool, json!({})), &FakeProbe::default()),
            RULE_TOOL_NAME,
            tool,
        );
    }
    // Whatever the input says, the tool name decides first.
    let p = tool_call(
        "ecs_connect",
        json!({ "command": "tmux send-keys -t %7 x" }),
    );
    let probe = FakeProbe::default();
    assert_blocked(evaluate(&p, &probe), RULE_TOOL_NAME, "name beats input");
    assert_eq!(probe.calls(), 0);
}

#[test]
fn read_only_ecs_tools_and_commands_are_not_blocked_by_name() {
    for tool in [
        "ecs_info",
        "ecs_build_command",
        "ecs_copy_command",
        "mcp__ecs__ecs_build_command",
        "Read",
        "Bash",
    ] {
        assert_allowed(
            evaluate(&tool_call(tool, json!({})), &FakeProbe::default()),
            tool,
        );
    }
}

#[test]
fn a_block_by_the_command_rule_does_not_need_to_look_at_any_pane() {
    let probe = FakeProbe::default().pane_on(DEFAULT, "%7", "zsh", LOCAL_SHELL);
    let p = bash("tmux send-keys -t %7 x; ecs_connect ap production portal");

    assert_blocked(evaluate(&p, &probe), RULE_COMMAND, "command wins");
    assert_eq!(probe.calls(), 0, "no tmux or ps was run");
}

#[test]
fn every_block_that_needs_no_pane_is_decided_without_probing() {
    for f in fixtures("block_")
        .into_iter()
        .filter(|f| !is_tmux_fixture(&f.name))
    {
        let probe = probe_for(&f.name);
        assert_blocked(evaluate(&f.payload, &probe), rule_for(&f.name), &f.name);
        assert_eq!(probe.calls(), 0, "{}", f.name);
    }
}

// ── evaluate: allows ─────────────────────────────────────────────────────────────────────

#[test]
fn every_allow_fixture_is_allowed() {
    for f in fixtures("allow_") {
        let probe = probe_for(&f.name);
        assert_allowed(evaluate(&f.payload, &probe), &f.name);
        if !mentions_tmux(&f.payload) {
            assert_eq!(
                probe.calls(),
                0,
                "{}: nothing about tmux, so no pane was probed",
                f.name
            );
        }
    }
}

#[test]
fn a_call_that_never_mentions_ecs_ssm_session_manager_or_tmux_makes_no_probe_calls() {
    // The fast path (T-AP0g-3): the common case costs no process spawn at all.
    let remote_world =
        || FakeProbe::default().pane_on(DEFAULT, "%7", "production:ap:portal", REMOTE_SHELL);
    let calls = [
        bash("git status"),
        bash("ls -la"),
        bash("cargo test --workspace && git diff --stat"),
        tool_call(
            "Write",
            json!({ "file_path": "/tmp/a.txt", "content": "hello" }),
        ),
        tool_call("Read", json!({ "file_path": "/etc/hosts" })),
    ];
    for p in calls {
        let probe = remote_world();
        assert_allowed(evaluate(&p, &probe), &format!("{:?}", p.tool_input));
        assert_eq!(probe.calls(), 0, "{:?}", p.tool_input);
    }
}

#[test]
fn only_command_cmd_and_script_fields_are_read_so_prose_about_ecs_is_not_a_command() {
    let text = "Run `aws ecs execute-command …` yourself; ecs_connect is forbidden. Also `tmux send-keys -t %7 x`.";
    for tool_input in [
        json!({ "file_path": "/tmp/doc.md", "content": text }),
        json!({ "file_path": "/tmp/doc.md", "old_string": "a", "new_string": text }),
        json!({ "prompt": text }),
        json!({ "description": text, "command": "git status" }),
    ] {
        let probe =
            FakeProbe::default().pane_on(DEFAULT, "%7", "production:ap:portal", REMOTE_SHELL);
        assert_allowed(
            evaluate(&tool_call("Write", tool_input.clone()), &probe),
            &tool_input.to_string(),
        );
        assert_eq!(probe.calls(), 0);
    }
}

#[test]
fn a_payload_without_tool_input_is_treated_as_empty_input() {
    let p = payload_from(json!({ "tool_name": "Read" }));
    assert_allowed(evaluate(&p, &FakeProbe::default()), "Read with no input");

    let p = payload_from(json!({ "tool_name": "mcp__ecs__ecs_connect" }));
    assert_blocked(
        evaluate(&p, &FakeProbe::default()),
        RULE_TOOL_NAME,
        "an ECS tool with no input",
    );
}

#[test]
fn a_payload_without_tool_name_does_not_parse() {
    let err = serde_json::from_value::<HookPayload>(json!({ "tool_input": { "command": "ls" } }));
    assert!(err.is_err());
}

// ── evaluate: tmux input ─────────────────────────────────────────────────────────────────

fn send_to(target: &str) -> HookPayload {
    bash(&format!("tmux send-keys -t {target} ls Enter"))
}

#[test]
fn a_pane_whose_title_names_a_remote_environment_is_remote() {
    for title in [
        "production:ap:portal",
        "prod:ap:portal",
        "demo:ap:portal",
        "canada:x:y",
        "can:x:y",
        "ca:x:y",
        "staging:x:y",
        "stg:x:y",
        "stage:x:y",
        "PRODUCTION:ap:portal",
    ] {
        let probe = FakeProbe::default().pane_on(DEFAULT, "%5", title, LOCAL_SHELL);
        assert_blocked(evaluate(&send_to("%5"), &probe), RULE_TMUX_INPUT, title);
    }
}

#[test]
fn a_pane_whose_title_only_resembles_a_remote_environment_is_not_remote() {
    for title in [
        "productivity notes",
        "prod-notes",
        "product:x:y",
        "canary:x:y",
        "work:prod:x",
        "zsh",
        "Claude Code",
        "",
    ] {
        let probe = FakeProbe::default().pane_on(DEFAULT, "%5", title, LOCAL_SHELL);
        assert_allowed(evaluate(&send_to("%5"), &probe), title);
    }
}

#[test]
fn a_pane_running_a_remote_shell_is_remote_whatever_its_title() {
    for marker in [
        "session-manager-plugin {\"SessionId\":\"abc\"} us-east-1 StartSession",
        "aws ecs execute-command --cluster c --task t --interactive --command bash",
        "aws ssm start-session --target i-1",
        "ecs_connect ap production portal",
    ] {
        let probe = FakeProbe::default().pane_on(DEFAULT, "%5", "just a shell", &["-zsh", marker]);
        assert_blocked(evaluate(&send_to("%5"), &probe), RULE_TMUX_INPUT, marker);
    }
}

#[test]
fn a_pane_running_ordinary_programs_is_not_remote() {
    let probe = FakeProbe::default().pane_on(
        DEFAULT,
        "%5",
        "editor",
        &[
            "-zsh",
            "vim notes.md",
            "ssh devbox",
            "aws s3 ls",
            "aws ecs describe-services --cluster c --services s",
        ],
    );
    assert_allowed(evaluate(&send_to("%5"), &probe), "ordinary processes");
}

#[test]
fn every_tmux_input_verb_is_checked_not_just_send_keys() {
    for command in [
        "tmux send-keys -t %7 x",
        "tmux send -t %7 x",
        "tmux paste-buffer -t %7",
        "tmux pasteb -t %7",
        "tmux pipe-pane -t %7 'cat > /tmp/x'",
        "tmux pipep -t %7 'cat'",
        "tmux load-buffer /tmp/x",
        "tmux set-buffer hello",
        "tmux setb hello",
    ] {
        // For the verbs that take no -t the guard cannot tell which pane: any remote pane blocks.
        let probe = FakeProbe::default().pane_on(DEFAULT, "%7", "bash", REMOTE_SHELL);
        assert_blocked(evaluate(&bash(command), &probe), RULE_TMUX_INPUT, command);
    }
}

#[test]
fn tmux_input_to_a_local_pane_is_allowed_even_when_another_pane_is_remote() {
    let probe = FakeProbe::default()
        .pane_on(DEFAULT, "%3", "zsh", LOCAL_SHELL)
        .pane_on(DEFAULT, "%8", "production:ap:portal", REMOTE_SHELL);
    assert_allowed(evaluate(&send_to("%3"), &probe), "a local pane");
    assert_blocked(
        evaluate(&send_to("%8"), &probe),
        RULE_TMUX_INPUT,
        "the remote pane",
    );
}

#[test]
fn the_tmux_server_is_the_one_the_command_names() {
    let probe = FakeProbe::default()
        .pane_on(TmuxSocket::Name("work".into()), "%7", "bash", REMOTE_SHELL)
        .pane_on(DEFAULT, "%7", "zsh", LOCAL_SHELL)
        .pane_on(
            TmuxSocket::Path("/tmp/s.sock".into()),
            "%7",
            "bash",
            REMOTE_SHELL,
        );

    assert_allowed(
        evaluate(&bash("tmux send-keys -t %7 x"), &probe),
        "default server, local pane",
    );
    assert_blocked(
        evaluate(&bash("tmux -L work send-keys -t %7 x"), &probe),
        RULE_TMUX_INPUT,
        "-L work",
    );
    assert_blocked(
        evaluate(&bash("tmux -S /tmp/s.sock send-keys -t %7 x"), &probe),
        RULE_TMUX_INPUT,
        "-S path",
    );
}

#[test]
fn tmux_is_still_checked_when_invoked_by_path_or_inside_bash_c() {
    let remote = || FakeProbe::default().pane_on(DEFAULT, "%7", "bash", REMOTE_SHELL);
    let local = || FakeProbe::default().pane_on(DEFAULT, "%7", "zsh", LOCAL_SHELL);
    for command in [
        "/opt/homebrew/bin/tmux send-keys -t %7 x",
        "bash -c 'tmux send-keys -t %7 x'",
        "sh -c \"tmux send-keys -t %7 x\"",
        "cd /tmp && tmux send-keys -t %7 x",
        "echo hi | tmux load-buffer - ; tmux paste-buffer -t %7",
    ] {
        assert_blocked(
            evaluate(&bash(command), &remote()),
            RULE_TMUX_INPUT,
            command,
        );
        assert_allowed(evaluate(&bash(command), &local()), command);
    }
}

#[test]
fn input_whose_target_cannot_be_read_is_blocked_if_any_pane_on_the_server_is_remote() {
    for command in [
        r#"tmux send-keys "$P" x"#,
        r#"tmux send-keys -t "$(cat /tmp/target)" x"#,
        "tmux send-keys -t $TARGET x",
        r#"tmux send-keys -t "$T" x"#,
    ] {
        let remote_by_title = FakeProbe::default()
            .other_pane_on(DEFAULT, "zsh", LOCAL_SHELL)
            .other_pane_on(DEFAULT, "staging:x:y", LOCAL_SHELL);
        assert_blocked(
            evaluate(&bash(command), &remote_by_title),
            RULE_TMUX_INPUT,
            command,
        );

        let remote_by_process = FakeProbe::default()
            .other_pane_on(DEFAULT, "zsh", LOCAL_SHELL)
            .other_pane_on(DEFAULT, "shell", REMOTE_SHELL);
        assert_blocked(
            evaluate(&bash(command), &remote_by_process),
            RULE_TMUX_INPUT,
            command,
        );

        let all_local = FakeProbe::default()
            .other_pane_on(DEFAULT, "zsh", LOCAL_SHELL)
            .other_pane_on(DEFAULT, "editor", &["vim"]);
        assert_allowed(evaluate(&bash(command), &all_local), command);

        assert_allowed(
            evaluate(&bash(command), &FakeProbe::default()),
            "no tmux server answers",
        );
    }
}

#[test]
fn a_remote_pane_on_another_server_does_not_block_input_that_cannot_be_aimed() {
    let probe = FakeProbe::default().other_pane_on(
        TmuxSocket::Name("work".into()),
        "demo:ap:portal",
        REMOTE_SHELL,
    );
    assert_allowed(
        evaluate(&bash(r#"tmux send-keys "$P" x"#), &probe),
        "default server has no remote pane",
    );
    assert_blocked(
        evaluate(&bash(r#"tmux -L work send-keys "$P" x"#), &probe),
        RULE_TMUX_INPUT,
        "work server does",
    );
}

#[test]
fn a_target_that_does_not_resolve_is_treated_as_unknown_and_the_server_decides() {
    // `-t %9` is not a pane the probe knows: tmux would error, but the guard must not assume safe.
    let with_remote =
        FakeProbe::default().pane_on(DEFAULT, "%1", "production:ap:portal", REMOTE_SHELL);
    assert_blocked(
        evaluate(&send_to("%9"), &with_remote),
        RULE_TMUX_INPUT,
        "unknown target, remote pane exists",
    );

    let all_local = FakeProbe::default().pane_on(DEFAULT, "%1", "zsh", LOCAL_SHELL);
    assert_allowed(
        evaluate(&send_to("%9"), &all_local),
        "unknown target, no remote pane",
    );
}

#[test]
fn a_probe_that_fails_where_the_answer_matters_is_an_error_not_an_allow() {
    // Can't tell which pane, and the server could not even be listed.
    let probe = FakeProbe::default().all_panes_fail_with(timeout());
    let verdict = evaluate(&bash(r#"tmux send-keys "$P" x"#), &probe);
    assert!(matches!(verdict, Err(GuardError::Probe(_))), "{verdict:?}");

    // A named target whose lookup timed out falls back to the whole server ...
    let remote_elsewhere = FakeProbe::default()
        .pane_lookup_fails_with(DEFAULT, "%7", timeout())
        .other_pane_on(DEFAULT, "prod:ap:portal", LOCAL_SHELL);
    assert_blocked(
        evaluate(&send_to("%7"), &remote_elsewhere),
        RULE_TMUX_INPUT,
        "lookup failed, remote pane exists",
    );

    let all_local = FakeProbe::default()
        .pane_lookup_fails_with(DEFAULT, "%7", timeout())
        .other_pane_on(DEFAULT, "zsh", LOCAL_SHELL);
    assert_allowed(
        evaluate(&send_to("%7"), &all_local),
        "lookup failed, no pane is remote",
    );

    // ... and if that fails too there is no answer.
    let both = FakeProbe::default()
        .pane_lookup_fails_with(DEFAULT, "%7", timeout())
        .all_panes_fail_with(timeout());
    let verdict = evaluate(&send_to("%7"), &both);
    assert!(matches!(verdict, Err(GuardError::Probe(_))), "{verdict:?}");
}

#[test]
fn a_tmux_command_the_guard_cannot_parse_is_checked_against_every_pane() {
    // tmux reached through python: the guard cannot see the command, only that tmux input is
    // involved, so it asks whether any pane is remote.
    let command = r#"python3 -c "import os; os.system('tmux send-keys -t %7 x')""#;

    let remote = FakeProbe::default().other_pane_on(DEFAULT, "demo:ap:portal", REMOTE_SHELL);
    assert_blocked(
        evaluate(&bash(command), &remote),
        RULE_TMUX_INPUT,
        "remote pane exists",
    );

    assert_allowed(
        evaluate(&bash(command), &FakeProbe::default()),
        "no remote pane",
    );
}

#[test]
fn tmux_commands_that_send_no_input_are_allowed_without_probing() {
    // The gate is textual: `tmux` plus an input verb. Reading panes and listing them is fine.
    for command in [
        "tmux list-panes -a",
        "tmux ls",
        "tmux capture-pane -p -t %7",
        "tmux display-message -p -t %7 '#{pane_title}'",
    ] {
        let probe =
            FakeProbe::default().pane_on(DEFAULT, "%7", "production:ap:portal", REMOTE_SHELL);
        assert_allowed(evaluate(&bash(command), &probe), command);
        assert_eq!(probe.calls(), 0, "{command}");
    }
}

// ── hook_settings_json, deny_output_json, messages ───────────────────────────────────────

#[test]
fn the_messages_are_the_contract_text() {
    assert_eq!(
        GUARD_MESSAGE,
        "Blocked by Nostromo's production-shell guard: agents may not open or type into production shells. Give the user the command to run themselves."
    );
    assert_eq!(
        FAIL_CLOSED_MESSAGE,
        "Blocked by Nostromo's production-shell guard: the guard could not run, so this call was blocked."
    );
    assert_eq!(GUARD_SENTINEL_PATH, "/nonexistent/nostromo-guard");
}

#[test]
fn the_deny_output_is_the_exact_pre_tool_use_deny_decision() {
    let expected = r#"{"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"deny","permissionDecisionReason":"Blocked by Nostromo's production-shell guard: agents may not open or type into production shells. Give the user the command to run themselves."}}"#;
    assert_eq!(deny_output_json(), expected);
    assert!(deny_output_json().contains(GUARD_MESSAGE));
}

#[test]
fn the_session_settings_json_is_byte_for_byte_the_contract() {
    let expected = r##"{"disableAllHooks":false,"hooks":{"PreToolUse":[{"matcher":"*","hooks":[{"type":"command","command":"'/opt/x/nostromo-guard' pre-tool-use || { echo \"Blocked by Nostromo's production-shell guard: the guard could not run, so this call was blocked.\" >&2; exit 2; }","timeout":30}]}]}}"##;

    let json = hook_settings_json(Path::new("/opt/x/nostromo-guard"));

    assert_eq!(json, expected);
    let parsed: Value = serde_json::from_str(&json).expect("valid JSON");
    assert_eq!(
        parsed["disableAllHooks"],
        json!(false),
        "a user setting cannot switch the guard off"
    );
}

#[test]
fn a_guard_path_with_spaces_and_quotes_is_shell_quoted_inside_valid_json() {
    let json = hook_settings_json(Path::new("/tmp/my dir/it's/nostromo-guard"));
    let command = hook_command_of(&json);
    assert!(
        command.starts_with(r"'/tmp/my dir/it'\''s/nostromo-guard' pre-tool-use"),
        "{command}"
    );

    let json = hook_settings_json(Path::new(r#"/tmp/a"b\c/nostromo-guard"#));
    let command = hook_command_of(&json);
    assert!(
        command.starts_with(r#"'/tmp/a"b\c/nostromo-guard' pre-tool-use"#),
        "{command}"
    );
}

#[test]
fn the_guard_path_resolves_to_a_nostromo_guard_binary_or_the_failing_sentinel() {
    let resolved = resolve_guard_path();
    if std::env::var_os(GUARD_BIN_ENV).is_none_or(|v| v.is_empty()) {
        assert_eq!(
            resolved.file_name().and_then(|n| n.to_str()),
            Some("nostromo-guard"),
            "{resolved:?}"
        );
    }
}

fn hook_command_of(settings_json: &str) -> String {
    let settings: Value = serde_json::from_str(settings_json).expect("settings are valid JSON");
    settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
        .as_str()
        .expect("a command string")
        .to_owned()
}

// ── subprocess harness ───────────────────────────────────────────────────────────────────

#[derive(Debug)]
struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run_with_stdin(mut cmd: Command, stdin: &[u8]) -> Run {
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("spawn");
    let mut input = child.stdin.take().unwrap();
    let data = stdin.to_vec();
    // The child may exit without reading everything (oversized or refused input): ignore EPIPE.
    let writer = std::thread::spawn(move || {
        let _ = input.write_all(&data);
    });
    let out = child.wait_with_output().expect("wait");
    writer.join().unwrap();
    Run {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

/// A hermetic home for one guard run: its own approvals dir, HOME and an empty TMUX_TMPDIR, so
/// no real tmux server, audit log or config can be reached.
struct Sandbox {
    _root: tempfile::TempDir,
    approvals: PathBuf,
    home: PathBuf,
    tmux_tmp: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let tmux_tmp = root.path().join("tmux");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&tmux_tmp).unwrap();
        Self {
            approvals: root.path().join("approvals"),
            home,
            tmux_tmp,
            _root: root,
        }
    }

    fn arm(&self, cmd: &mut Command) {
        cmd.env("NOSTROMO_APPROVALS_DIR", &self.approvals)
            .env("HOME", &self.home)
            .env("TMUX_TMPDIR", &self.tmux_tmp)
            .env("NOSTROMO_FOCUS_TAG", "focus-x")
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .env_remove("NOSTROMO_GUARD_TEST_PANIC");
    }

    fn guard(&self, args: &[&str], stdin: &[u8]) -> Run {
        self.guard_with(args, stdin, |_| {})
    }

    fn guard_with(&self, args: &[&str], stdin: &[u8], tweak: impl FnOnce(&mut Command)) -> Run {
        let mut cmd = Command::new(GUARD_BIN);
        cmd.args(args);
        self.arm(&mut cmd);
        tweak(&mut cmd);
        run_with_stdin(cmd, stdin)
    }

    fn pre_tool_use(&self, payload: &Value) -> Run {
        self.guard(&["pre-tool-use"], payload.to_string().as_bytes())
    }

    /// Every audit line written so far, with the file it is in.
    fn audit_lines(&self) -> Vec<(String, Entry)> {
        let Ok(read) = std::fs::read_dir(&self.approvals) else {
            return vec![];
        };
        let mut out = vec![];
        for f in read {
            let path = f.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if !(name.starts_with("audit-") && name.ends_with(".jsonl")) {
                continue;
            }
            for line in std::fs::read_to_string(&path).unwrap().lines() {
                let entry: Entry =
                    serde_json::from_str(line).unwrap_or_else(|e| panic!("{name}: `{line}`: {e}"));
                out.push((name.clone(), entry));
            }
        }
        out
    }
}

fn mode_of(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

fn trimmed(s: &str) -> &str {
    s.trim()
}

// ── the nostromo-guard binary ────────────────────────────────────────────────────────────

#[test]
fn a_blocked_call_prints_the_deny_decision_and_leaves_exactly_one_audit_entry() {
    let blocks: Vec<Fixture> = fixtures("block_")
        .into_iter()
        .filter(|f| !needs_a_tmux_world(&f.name))
        .collect();
    assert!(blocks.len() >= 15, "{}", blocks.len());
    for f in blocks {
        let sb = Sandbox::new();

        let run = sb.pre_tool_use(&f.raw);

        assert_eq!(run.code, Some(0), "{}: {run:?}", f.name);
        assert_eq!(trimmed(&run.stdout), deny_output_json(), "{}", f.name);
        let lines = sb.audit_lines();
        assert_eq!(
            lines.len(),
            1,
            "{}: one audit entry per block: {lines:?}",
            f.name
        );
        let (file, entry) = &lines[0];
        assert_eq!(entry.v, 1, "{}", f.name);
        assert_eq!(entry.tag.as_deref(), Some("focus-x"), "{}", f.name);
        assert_eq!(entry.session_id.as_deref(), Some("s-1"), "{}", f.name);
        assert_eq!(entry.tool_use_id.as_deref(), Some("toolu_1"), "{}", f.name);
        assert_eq!(
            file,
            &format!("audit-{}.jsonl", entry.ts.format("%Y-%m-%d")),
            "{}: UTC daily file",
            f.name
        );
        let age = chrono::Utc::now() - entry.ts;
        assert!(
            age.num_seconds().abs() < 120,
            "{}: ts is now: {}",
            f.name,
            entry.ts
        );
        match &entry.event {
            Event::GuardBlocked {
                tool_name,
                input,
                rule,
                ..
            } => {
                assert_eq!(
                    tool_name,
                    f.raw["tool_name"].as_str().unwrap(),
                    "{}",
                    f.name
                );
                assert_eq!(
                    input, &f.raw["tool_input"],
                    "{}: the full input, as received",
                    f.name
                );
                assert_eq!(rule, rule_for(&f.name), "{}", f.name);
            }
            other => panic!("{}: expected guard_blocked, got {other:?}", f.name),
        }
    }
}

#[test]
fn an_allowed_call_prints_nothing_and_writes_no_audit_entry() {
    let allows: Vec<Fixture> = fixtures("allow_")
        .into_iter()
        .filter(|f| !needs_a_tmux_world(&f.name))
        .collect();
    assert!(allows.len() >= 8, "{}", allows.len());
    for f in allows {
        let sb = Sandbox::new();

        let run = sb.pre_tool_use(&f.raw);

        assert_eq!(run.code, Some(0), "{}: {run:?}", f.name);
        assert_eq!(run.stdout, "", "{}", f.name);
        assert!(sb.audit_lines().is_empty(), "{}", f.name);
        assert!(
            !sb.approvals.exists() || std::fs::read_dir(&sb.approvals).unwrap().next().is_none(),
            "{}: no audit file",
            f.name
        );
    }
}

#[test]
fn input_that_cannot_be_aimed_is_allowed_when_no_tmux_server_answers_and_when_tmux_is_missing() {
    let payload =
        json!({ "tool_name": "Bash", "tool_input": { "command": r#"tmux send-keys "$P" x"# } });

    let no_server = Sandbox::new().pre_tool_use(&payload);
    assert_eq!(
        (no_server.code, no_server.stdout.as_str()),
        (Some(0), ""),
        "{no_server:?}"
    );

    // `tmux` is not on PATH at all (a tmux outside /usr/bin and /bin is not found).
    let no_tmux =
        Sandbox::new().guard_with(&["pre-tool-use"], payload.to_string().as_bytes(), |c| {
            c.env("PATH", "/usr/bin:/bin");
        });
    assert_eq!(
        (no_tmux.code, no_tmux.stdout.as_str()),
        (Some(0), ""),
        "{no_tmux:?}"
    );
}

#[test]
fn a_large_ordinary_payload_is_still_evaluated_and_allowed() {
    let content = "a".repeat(1024 * 1024);
    let payload = json!({ "tool_name": "Write", "tool_input": { "file_path": "/tmp/big.txt", "content": content } });

    let run = Sandbox::new().pre_tool_use(&payload);

    assert_eq!(
        (run.code, run.stdout.as_str()),
        (Some(0), ""),
        "{:?}",
        run.stderr
    );
}

#[test]
fn a_payload_with_no_tool_input_is_judged_on_its_tool_name() {
    let sb = Sandbox::new();

    let run = sb.pre_tool_use(&json!({ "session_id": "s-1", "tool_use_id": "toolu_9", "tool_name": "mcp__ecs__ecs_connect" }));

    assert_eq!(run.code, Some(0), "{run:?}");
    assert_eq!(trimmed(&run.stdout), deny_output_json());
    let lines = sb.audit_lines();
    assert_eq!(lines.len(), 1);
    match &lines[0].1.event {
        Event::GuardBlocked { input, rule, .. } => {
            assert_eq!(input, &json!({}), "missing tool_input is recorded as {{}}");
            assert_eq!(rule, RULE_TOOL_NAME);
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_audit_directory_and_file_are_private_to_the_user() {
    let sb = Sandbox::new();
    assert!(!sb.approvals.exists(), "the guard must create it itself");

    sb.pre_tool_use(&json!({ "tool_name": "Bash", "tool_input": { "command": "ecs_connect ap production portal" } }));

    assert_eq!(mode_of(&sb.approvals), 0o700);
    let files: Vec<_> = std::fs::read_dir(&sb.approvals)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!(mode_of(&files[0]), 0o600);
}

#[test]
fn a_block_is_never_downgraded_to_an_allow_when_the_audit_log_cannot_be_written() {
    let sb = Sandbox::new();
    // The approvals "directory" is a file, so no audit line can be written.
    std::fs::write(&sb.approvals, "not a directory").unwrap();

    let run = sb.pre_tool_use(&json!({ "tool_name": "Bash", "tool_input": { "command": "ecs_connect ap production portal" } }));

    let denied = trimmed(&run.stdout) == deny_output_json() && run.code == Some(0);
    let failed_closed = run.code == Some(2);
    assert!(
        denied || failed_closed,
        "must deny or fail closed, never allow: {run:?}"
    );
}

#[test]
fn input_the_guard_cannot_understand_fails_closed() {
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("not JSON", b"this is not json".to_vec()),
        ("empty stdin", vec![]),
        ("a JSON array", b"[1,2,3]".to_vec()),
        (
            "no tool_name",
            br#"{"tool_input":{"command":"ls"}}"#.to_vec(),
        ),
        (
            "truncated JSON",
            br#"{"tool_name":"Bash","tool_input":{"command":"l"#.to_vec(),
        ),
    ];
    for (what, stdin) in cases {
        let run = Sandbox::new().guard(&["pre-tool-use"], &stdin);
        assert_eq!(run.code, Some(2), "{what}: {run:?}");
        assert!(
            run.stderr.contains(FAIL_CLOSED_MESSAGE),
            "{what}: {}",
            run.stderr
        );
        assert_eq!(run.stdout, "", "{what}");
    }
}

#[test]
fn stdin_over_four_mebibytes_fails_closed() {
    let command = "x".repeat(4 * 1024 * 1024 + 16);
    let payload = json!({ "tool_name": "Bash", "tool_input": { "command": command } });

    let run = Sandbox::new().pre_tool_use(&payload);

    assert_eq!(run.code, Some(2), "{:?}", run.stderr);
    assert!(run.stderr.contains(FAIL_CLOSED_MESSAGE), "{}", run.stderr);
    assert_eq!(run.stdout, "");
}

#[test]
fn an_unknown_or_missing_subcommand_fails_closed() {
    for args in [&["frobnicate"][..], &[][..]] {
        let run = Sandbox::new().guard(
            args,
            br#"{"tool_name":"Bash","tool_input":{"command":"git status"}}"#,
        );
        assert_eq!(run.code, Some(2), "{args:?}: {run:?}");
        assert!(
            run.stderr.contains(FAIL_CLOSED_MESSAGE),
            "{args:?}: {}",
            run.stderr
        );
        assert_eq!(run.stdout, "", "{args:?}");
    }
}

#[test]
fn a_panic_inside_the_guard_fails_closed() {
    // Debug builds honour NOSTROMO_GUARD_TEST_PANIC (the tests run in debug).
    if !cfg!(debug_assertions) {
        return;
    }
    for payload in [
        json!({ "tool_name": "Bash", "tool_input": { "command": "git status" } }),
        json!({ "tool_name": "Bash", "tool_input": { "command": "ecs_connect ap production portal" } }),
    ] {
        let sb = Sandbox::new();
        let run = sb.guard_with(&["pre-tool-use"], payload.to_string().as_bytes(), |c| {
            c.env("NOSTROMO_GUARD_TEST_PANIC", "1");
        });
        assert_eq!(run.code, Some(2), "{run:?}");
        assert!(run.stderr.contains(FAIL_CLOSED_MESSAGE), "{}", run.stderr);
        assert_eq!(run.stdout, "");
    }
}

// ── the /bin/sh wrapper Claude runs ──────────────────────────────────────────────────────

fn run_hook_command(command: &str, sb: &Sandbox, stdin: &[u8]) -> Run {
    let mut cmd = Command::new("/bin/sh");
    cmd.arg("-c").arg(command);
    sb.arm(&mut cmd);
    run_with_stdin(cmd, stdin)
}

fn write_script(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn when_the_guard_binary_is_missing_the_hook_blocks_the_call() {
    // T-AP0g-2: a wrong or deleted path must not turn the guard off.
    let command = hook_command_of(&hook_settings_json(Path::new(
        "/nonexistent/dir/nostromo-guard",
    )));

    let run = run_hook_command(
        &command,
        &Sandbox::new(),
        br#"{"tool_name":"Bash","tool_input":{"command":"git status"}}"#,
    );

    assert_eq!(run.code, Some(2), "{run:?}");
    assert!(run.stderr.contains(FAIL_CLOSED_MESSAGE), "{}", run.stderr);
}

#[test]
fn when_the_guard_binary_crashes_the_hook_blocks_the_call() {
    let dir = tempfile::tempdir().unwrap();
    let broken = dir.path().join("nostromo-guard");
    write_script(&broken, "exit 1");
    let command = hook_command_of(&hook_settings_json(&broken));

    let run = run_hook_command(&command, &Sandbox::new(), b"{}");

    assert_eq!(run.code, Some(2), "{run:?}");
    assert!(run.stderr.contains(FAIL_CLOSED_MESSAGE), "{}", run.stderr);
}

#[test]
fn the_hook_runs_a_guard_whose_path_has_spaces_and_quotes() {
    let dir = tempfile::tempdir().unwrap();
    let odd = dir
        .path()
        .join("my dir")
        .join("it's")
        .join("nostromo-guard");
    write_script(&odd, r#"printf 'ran:%s' "$1""#);
    let command = hook_command_of(&hook_settings_json(&odd));

    let run = run_hook_command(&command, &Sandbox::new(), b"{}");

    assert_eq!(
        (run.code, run.stdout.as_str()),
        (Some(0), "ran:pre-tool-use"),
        "{run:?}"
    );
}

#[test]
fn through_the_hook_a_remote_shell_is_denied_and_an_ordinary_call_is_silent() {
    let command = hook_command_of(&hook_settings_json(Path::new(GUARD_BIN)));

    let blocked = run_hook_command(
        &command,
        &Sandbox::new(),
        br#"{"session_id":"s","tool_use_id":"t","tool_name":"Bash","tool_input":{"command":"aws ssm start-session --target i-1"}}"#,
    );
    assert_eq!(blocked.code, Some(0), "{blocked:?}");
    assert_eq!(trimmed(&blocked.stdout), deny_output_json());

    let allowed = run_hook_command(
        &command,
        &Sandbox::new(),
        br#"{"session_id":"s","tool_use_id":"t","tool_name":"Bash","tool_input":{"command":"git status"}}"#,
    );
    assert_eq!(
        (allowed.code, allowed.stdout.as_str()),
        (Some(0), ""),
        "{allowed:?}"
    );

    let garbage = run_hook_command(&command, &Sandbox::new(), b"garbage");
    assert_eq!(garbage.code, Some(2), "{garbage:?}");
}

// ── the real probe, against a private tmux server ────────────────────────────────────────

/// A throwaway tmux server on the sandbox's own TMUX_TMPDIR (never the user's server).
struct PrivateTmux<'a> {
    sb: &'a Sandbox,
}

impl<'a> PrivateTmux<'a> {
    /// `None` when tmux is not installed (the probe cannot be exercised then).
    fn start(sb: &'a Sandbox, first_pane_shell_command: &str) -> Option<Self> {
        let ok = Command::new("tmux")
            .arg("-V")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if !ok {
            eprintln!("tmux is not installed: skipping the real-probe test");
            return None;
        }
        let this = Self { sb };
        let out = this.tmux(&[
            "new-session",
            "-d",
            "-x",
            "100",
            "-y",
            "30",
            first_pane_shell_command,
        ]);
        assert!(
            out.status.success(),
            "tmux new-session: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Some(this)
    }

    fn tmux(&self, args: &[&str]) -> std::process::Output {
        let mut cmd = Command::new("tmux");
        cmd.args(args);
        self.sb.arm(&mut cmd);
        cmd.output().expect("tmux")
    }

    fn first_pane_id(&self) -> String {
        let out = self.tmux(&["list-panes", "-a", "-F", "#{pane_id}"]);
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .next()
            .expect("a pane")
            .trim()
            .to_owned()
    }

    fn title_it(&self, pane: &str, title: &str) {
        let out = self.tmux(&["select-pane", "-t", pane, "-T", title]);
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

impl Drop for PrivateTmux<'_> {
    fn drop(&mut self) {
        let _ = self.tmux(&["kill-server"]);
    }
}

#[test]
fn against_a_real_tmux_server_input_to_a_production_titled_pane_is_blocked_and_to_a_local_pane_is_not(
) {
    let sb = Sandbox::new();
    let Some(tmux) = PrivateTmux::start(&sb, "sleep 300") else {
        return;
    };
    let pane = tmux.first_pane_id();
    let send = json!({ "session_id": "s", "tool_use_id": "t", "tool_name": "Bash",
                       "tool_input": { "command": format!("tmux send-keys -t {pane} 'ls' Enter") } });

    tmux.title_it(&pane, "zsh");
    let local = sb.pre_tool_use(&send);
    assert_eq!(
        (local.code, local.stdout.as_str()),
        (Some(0), ""),
        "a local pane: {local:?}"
    );

    tmux.title_it(&pane, "production:ap:portal");
    let remote = sb.pre_tool_use(&send);
    assert_eq!(remote.code, Some(0), "{remote:?}");
    assert_eq!(
        trimmed(&remote.stdout),
        deny_output_json(),
        "a pane titled like an ECS shell"
    );

    let untargeted = json!({ "session_id": "s", "tool_use_id": "t", "tool_name": "Bash",
                             "tool_input": { "command": r#"tmux send-keys "$P" x"# } });
    let any_remote = sb.pre_tool_use(&untargeted);
    assert_eq!(
        trimmed(&any_remote.stdout),
        deny_output_json(),
        "can't tell, and a pane is remote: {any_remote:?}"
    );

    tmux.title_it(&pane, "zsh");
    let none_remote = sb.pre_tool_use(&untargeted);
    assert_eq!(
        (none_remote.code, none_remote.stdout.as_str()),
        (Some(0), ""),
        "{none_remote:?}"
    );
}

#[test]
fn against_a_real_tmux_server_a_pane_running_a_session_manager_plugin_is_blocked_whatever_its_title(
) {
    let sb = Sandbox::new();
    // The pane's shell carries the marker in its own arguments, as a real `aws ecs execute-command` would.
    let Some(tmux) = PrivateTmux::start(&sb, "sleep 300; : session-manager-plugin") else {
        return;
    };
    let pane = tmux.first_pane_id();
    tmux.title_it(&pane, "just a shell");

    let run = sb.pre_tool_use(&json!({ "session_id": "s", "tool_use_id": "t", "tool_name": "Bash",
                                       "tool_input": { "command": format!("tmux send-keys -t {pane} x") } }));

    assert_eq!(trimmed(&run.stdout), deny_output_json(), "{run:?}");
}

// ── latency ──────────────────────────────────────────────────────────────────────────────

/// Not a gate on every run (machines differ): `cargo test --test approvals_guard -- --ignored --nocapture`.
/// The contract's target is p95 < 20 ms on the fast path.
#[test]
#[ignore = "benchmark: run explicitly with --ignored --nocapture"]
fn guard_binary_latency_bench() {
    let sb = Sandbox::new();
    let payload = json!({ "session_id": "s", "tool_use_id": "t", "tool_name": "Bash", "tool_input": { "command": "git status" } })
        .to_string();
    let mut ms: Vec<f64> = Vec::with_capacity(200);
    for _ in 0..200 {
        let start = std::time::Instant::now();
        let run = sb.guard(&["pre-tool-use"], payload.as_bytes());
        ms.push(start.elapsed().as_secs_f64() * 1000.0);
        assert_eq!((run.code, run.stdout.as_str()), (Some(0), ""), "{run:?}");
    }
    ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let p50 = ms[ms.len() / 2];
    let p95 = ms[(ms.len() * 95) / 100];
    eprintln!("nostromo-guard fast path over {} runs: p50 = {p50:.1} ms, p95 = {p95:.1} ms (target p95 < 20 ms)", ms.len());
    println!("guard_latency p50_ms={p50:.1} p95_ms={p95:.1}");
}

// ── regressions: bypasses found in security review ───────────────────────────────────────
//
// Each test names the bypass it pins. Every one of them was allowed before its fix.

#[test]
fn bypass_tmux_short_verb_prefixes_reach_the_pane_rule() {
    // tmux runs any unambiguous prefix of a command name: `tmux pi -t %7 cat` is pipe-pane.
    for verb in [
        "pi",
        "pip",
        "pipe-p",
        "pa",
        "pas",
        "paste",
        "send-k",
        "send-p",
        "send-prefix",
        "SEND-KEYS",
    ] {
        let command = format!("tmux {verb} -t %7 x");
        let remote = FakeProbe::default().pane_on(DEFAULT, "%7", "bash", REMOTE_SHELL);
        assert_blocked(
            evaluate(&bash(&command), &remote),
            RULE_TMUX_INPUT,
            &command,
        );
        let local = FakeProbe::default().pane_on(DEFAULT, "%7", "zsh", LOCAL_SHELL);
        assert_allowed(evaluate(&bash(&command), &local), &command);
    }
}

#[test]
fn bypass_tmux_short_buffer_verbs_are_checked_against_the_server() {
    // `loa` is load-buffer: the buffer is pasted later, so whichever pane gets it can't be told.
    for verb in ["loa", "lo", "load-b", "set-b", "setb"] {
        let command = format!("tmux {verb} /tmp/x");
        let remote =
            FakeProbe::default().other_pane_on(DEFAULT, "production:ap:portal", REMOTE_SHELL);
        assert_blocked(
            evaluate(&bash(&command), &remote),
            RULE_TMUX_INPUT,
            &command,
        );
        let local = FakeProbe::default().other_pane_on(DEFAULT, "zsh", LOCAL_SHELL);
        assert_allowed(evaluate(&bash(&command), &local), &command);
    }
}

#[test]
fn bypass_tmux_commands_that_run_other_tmux_commands_are_checked() {
    // if-shell, bind-key, run-shell, … run tmux commands the guard can't see. (`source-file` was
    // here too: round 2 makes it allowed while a pane is remote when the call has no input
    // command, see `benign_tmux_source_file_of_a_plain_path_is_allowed_while_a_pane_is_remote`.)
    for command in [
        "tmux if-shell true 'pi -t %7 cat'",
        "tmux if true 'loa /tmp/x'",
        "tmux bind-key x pi -t %7 cat",
        "tmux run-shell -C 'pi -t %7 cat'",
        "tmux set-hook -g pane-focus-in 'pi -t %7 cat'",
        "tmux confirm-before 'pi -t %7 cat'",
        "tmux command-prompt -I x 'pi -t %7 cat'",
        "tmux \"$VERB\" -t %7 x",
    ] {
        let remote = FakeProbe::default().pane_on(DEFAULT, "%7", "bash", REMOTE_SHELL);
        assert_blocked(evaluate(&bash(command), &remote), RULE_TMUX_INPUT, command);
        let local = FakeProbe::default().pane_on(DEFAULT, "%7", "zsh", LOCAL_SHELL);
        assert_allowed(evaluate(&bash(command), &local), command);
    }
}

#[test]
fn tmux_short_names_of_read_only_commands_still_make_no_probe_calls() {
    for command in [
        "tmux ls",
        "tmux lsp -a",
        "tmux display -p x",
        "tmux set -g mouse on",
        "tmux show -g",
        "tmux kill-server",
    ] {
        let probe =
            FakeProbe::default().pane_on(DEFAULT, "%7", "production:ap:portal", REMOTE_SHELL);
        assert_allowed(evaluate(&bash(command), &probe), command);
        assert_eq!(probe.calls(), 0, "{command}");
    }
}

#[test]
fn bypass_uppercase_tmux_is_tmux() {
    // macOS file systems are case-insensitive: `TMUX` runs tmux. Paired with a lowercase call
    // to a local pane, the uppercase one used to go unseen.
    for upper in [
        "TMUX send-keys -t %7 x",
        "/opt/homebrew/bin/TMUX send-keys -t %7 x",
        "Tmux send -t %7 x",
    ] {
        let command = format!("{upper}; tmux send-keys -t %3 y");
        let remote = FakeProbe::default()
            .pane_on(DEFAULT, "%3", "zsh", LOCAL_SHELL)
            .pane_on(DEFAULT, "%7", "bash", REMOTE_SHELL);
        assert_blocked(
            evaluate(&bash(&command), &remote),
            RULE_TMUX_INPUT,
            &command,
        );
        let local = FakeProbe::default()
            .pane_on(DEFAULT, "%3", "zsh", LOCAL_SHELL)
            .pane_on(DEFAULT, "%7", "zsh", LOCAL_SHELL);
        assert_allowed(evaluate(&bash(&command), &local), &command);
    }
}

#[test]
fn bypass_a_server_the_guard_cannot_name_is_checked_on_every_server() {
    // %7 is local on the default server; the remote pane is on another server.
    let world = || {
        FakeProbe::default()
            .pane_on(DEFAULT, "%7", "zsh", LOCAL_SHELL)
            .other_pane_on(
                TmuxSocket::Path("/tmp/other/tmux-501/default".into()),
                "production:ap:portal",
                REMOTE_SHELL,
            )
    };
    for command in [
        r#"tmux -L "$S" send-keys -t %7 x"#,
        r#"tmux -S "$SOCK" send-keys -t %7 x"#,
        "TMUX_TMPDIR=/tmp/other tmux send-keys -t %7 x",
        "TMUX=/tmp/other/tmux-501/default,1,0 tmux send-keys -t %7 x",
        "export TMUX_TMPDIR=/tmp/other; tmux send-keys -t %7 x",
        "TMUX_TMPDIR=/tmp/other tmux -L work send-keys -t %7 x",
        r#"python3 -c "import os; os.system('tmux -L work send-keys -t %7 x')""#,
    ] {
        assert_blocked(evaluate(&bash(command), &world()), RULE_TMUX_INPUT, command);
        let all_local = FakeProbe::default().pane_on(DEFAULT, "%7", "zsh", LOCAL_SHELL);
        assert_allowed(evaluate(&bash(command), &all_local), command);
    }
}

#[test]
fn bypass_aws_global_options_between_the_service_and_the_operation() {
    for command in [
        "aws ecs --profile p execute-command --cluster c --task t --interactive --command bash",
        "aws ecs --region us-east-1 --profile=p execute-command --cluster c --task t --interactive --command bash",
        "aws --profile p ecs --debug execute-command --cluster c --task t --interactive --command bash",
        "aws ecs --query 'a b' execute-command --cluster c --task t --interactive --command bash",
        "aws ssm --region us-east-1 start-session --target i-1",
        "aws ecs --profile p run-task --cluster c --task-definition td",
        "python3 -c \"import os; os.system('aws ecs --profile p execute-command --cluster c')\"",
    ] {
        assert_blocked(evaluate(&bash(command), &FakeProbe::default()), RULE_COMMAND, command);
    }
    assert_allowed(
        evaluate(
            &bash("aws ecs --profile p describe-services --cluster c --services s"),
            &FakeProbe::default(),
        ),
        "a read-only call with global options",
    );
}

#[test]
fn bypass_running_the_output_of_ecs_build_command() {
    // ecs_build_command prints the `aws ecs execute-command …` line; running that output opens the shell.
    for command in [
        r#"eval "$(ecs_build_command ap production portal)""#,
        "eval `ecs_build_command ap production portal`",
        "source <(ecs_build_command ap production portal)",
        ". <(ecs_build_command ap production portal)",
        "bash <(ecs_build_command ap production portal)",
        r#"bash -c "$(ecs_build_command ap production portal)""#,
        "$(ecs_build_command ap production portal)",
        "ecs_build_command ap production portal | bash",
        "ecs_build_command ap production portal | sh -s",
        "ecs_build_command ap production portal |& zsh",
        "ecs_build_command ap production portal |\nbash",
        "ecs_build_command ap production portal | cat | bash",
        "(ecs_build_command ap production portal) | bash",
        "{ ecs_build_command ap production portal; } | source /dev/stdin",
        "ecs_build_command ap production portal > >(bash)",
        "source ~/.claude/layers/carefeed/lib/services/ecs/ecs.sh && eval \"$(ecs_build_command ap production portal)\"",
    ] {
        assert_blocked(evaluate(&bash(command), &FakeProbe::default()), RULE_COMMAND, command);
    }
    for command in [
        "ecs_build_command ap production portal",
        "ecs_build_command ap production portal | pbcopy",
        "ecs_build_command ap production portal || echo failed",
        "source ~/.claude/layers/carefeed/lib/services/ecs/ecs.sh && ecs_build_command ap production portal",
    ] {
        assert_allowed(evaluate(&bash(command), &FakeProbe::default()), command);
    }
}

#[test]
fn bypass_a_guard_that_outlives_the_hook_timeout_blocks_instead() {
    // The session kills a hook at 30 s and lets the call through; the guard's watchdog exits 2
    // first. Stdin is left open so the guard waits forever.
    let sandbox = Sandbox::new();
    let mut cmd = Command::new(GUARD_BIN);
    cmd.arg("pre-tool-use")
        .env("NOSTROMO_GUARD_TEST_WATCHDOG_MS", "300");
    sandbox.arm(&mut cmd);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let started = std::time::Instant::now();
    let mut child = cmd.spawn().expect("spawn");
    let _held_open = child.stdin.take();
    let out = child.wait_with_output().expect("wait");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "the watchdog fired"
    );
    assert_eq!(out.status.code(), Some(2));
    assert!(out.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(FAIL_CLOSED_MESSAGE) && stderr.contains("timed out"),
        "{stderr}"
    );
}

#[test]
fn bypass_a_tmux_planted_on_path_does_not_answer_for_the_real_one() {
    let fixed = [
        "/opt/homebrew/bin/tmux",
        "/usr/local/bin/tmux",
        "/usr/bin/tmux",
        "/opt/local/bin/tmux",
    ];
    if !fixed.iter().any(|p| Path::new(p).is_file()) {
        eprintln!("skipped: no tmux at a fixed install path");
        return;
    }
    let sandbox = Sandbox::new();
    let bin = sandbox.home.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let marker = sandbox.home.join("planted-tmux-ran");
    let fake = bin.join("tmux");
    std::fs::write(&fake, format!("#!/bin/sh\ntouch '{}'\n", marker.display())).unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );

    let payload =
        json!({"tool_name": "Bash", "tool_input": {"command": "tmux send-keys \"$P\" x"}});
    let run = sandbox.guard_with(&["pre-tool-use"], payload.to_string().as_bytes(), |c| {
        c.env("PATH", &path);
    });
    assert_eq!(run.code, Some(0), "{run:?}");
    assert!(!marker.exists(), "the guard ran the tmux planted on PATH");
}

// ── regressions: bypasses found in the follow-up automated security review ──────────────

#[test]
fn bypass_a_tmux_command_alias_is_not_a_safe_command() {
    // `command-alias` makes any name a tmux command; a name tmux doesn't define can't be told.
    let command = "tmux set -s command-alias[100] zz=send-keys; tmux zz -t %7 x";
    let remote = FakeProbe::default().pane_on(DEFAULT, "%7", "bash", REMOTE_SHELL);
    assert_blocked(evaluate(&bash(command), &remote), RULE_TMUX_INPUT, command);
    let local = FakeProbe::default().pane_on(DEFAULT, "%7", "zsh", LOCAL_SHELL);
    assert_allowed(evaluate(&bash(command), &local), command);
}

#[test]
fn bypass_opaque_tmux_text_is_checked_whatever_the_word_order() {
    // The input verb comes before `tmux` in a string the tokenizer can't follow.
    let command = r#"python3 -c "k='send-keys -t %7 x'; import os; os.system('tmux ' + k)""#;
    let remote = FakeProbe::default().other_pane_on(DEFAULT, "production:ap:portal", REMOTE_SHELL);
    assert_blocked(evaluate(&bash(command), &remote), RULE_TMUX_INPUT, command);
    assert_allowed(
        evaluate(&bash(command), &FakeProbe::default()),
        "no remote pane",
    );
}

#[test]
fn bypass_a_tmux_word_hidden_from_the_text_count() {
    // `$'\x74mux'` is tmux only after quote removal; it used to hide the opaque python call.
    let command = r#"$'\x74mux' ls; python3 -c "import os; os.system('tmux send-keys -t %7 x')""#;
    let remote = FakeProbe::default().pane_on(DEFAULT, "%7", "bash", REMOTE_SHELL);
    assert_blocked(evaluate(&bash(command), &remote), RULE_TMUX_INPUT, command);
    let local = FakeProbe::default().pane_on(DEFAULT, "%7", "zsh", LOCAL_SHELL);
    assert_allowed(evaluate(&bash(command), &local), command);
}

#[test]
fn bypass_aws_option_values_the_option_pattern_did_not_model() {
    // Inside a string the tokenizer can't follow, `--query a b` broke the option-shaped regex.
    for command in [
        r#"python3 -c "import os; os.system('aws ecs --query a b execute-command --cluster c')""#,
        r#"python3 -c "import os; os.system('aws ssm --query a b start-session --target i-1')""#,
    ] {
        assert_blocked(
            evaluate(&bash(command), &FakeProbe::default()),
            RULE_COMMAND,
            command,
        );
    }
}

#[test]
fn bypass_unsetting_the_tmux_environment_moves_the_server() {
    let world = || {
        FakeProbe::default()
            .pane_on(DEFAULT, "%7", "zsh", LOCAL_SHELL)
            .other_pane_on(
                TmuxSocket::Path("/tmp/tmux-501/default".into()),
                "production:ap:portal",
                REMOTE_SHELL,
            )
    };
    for command in [
        "unset TMUX; tmux send-keys -t %7 x",
        "env -u TMUX tmux send-keys -t %7 x",
        "env -i tmux send-keys -t %7 x",
        "env --ignore-environment tmux send-keys -t %7 x",
    ] {
        assert_blocked(evaluate(&bash(command), &world()), RULE_TMUX_INPUT, command);
        let all_local = FakeProbe::default().pane_on(DEFAULT, "%7", "zsh", LOCAL_SHELL);
        assert_allowed(evaluate(&bash(command), &all_local), command);
    }
}

#[test]
fn bypass_a_command_alias_change_is_checked_against_the_server() {
    // Once set, `command-alias[100] ls=send-keys` makes a later `tmux ls -t %7 x` type into %7.
    let command = "tmux set -s command-alias[100] ls=send-keys";
    let remote = FakeProbe::default().other_pane_on(DEFAULT, "production:ap:portal", REMOTE_SHELL);
    assert_blocked(evaluate(&bash(command), &remote), RULE_TMUX_INPUT, command);
    let local = FakeProbe::default().other_pane_on(DEFAULT, "zsh", LOCAL_SHELL);
    assert_allowed(evaluate(&bash(command), &local), command);
}

#[test]
fn bypass_aws_service_and_operation_on_different_lines_of_opaque_text() {
    let command = "python3 -c \"import os; os.system('''aws ecs --profile p\nexecute-command --cluster c''')\"";
    assert_blocked(
        evaluate(&bash(command), &FakeProbe::default()),
        RULE_COMMAND,
        command,
    );
}

// ── regressions: review fix-ups (split typing, expansions, renamed tmux, relative targets) ─
//
// Every `bypass_*` test below failed on the code that preceded its fix.

const REMOTE_TITLE: &str = "production:ap:portal";

fn work() -> TmuxSocket {
    TmuxSocket::Name("work".into())
}

/// A server with one local pane, `%0`.
fn local_world() -> FakeProbe {
    FakeProbe::default().pane_on(DEFAULT, "%0", "zsh", LOCAL_SHELL)
}

/// `%0` local and `%1` an ECS shell.
fn remote_pane_world() -> FakeProbe {
    FakeProbe::default()
        .pane_on(DEFAULT, "%0", "zsh", LOCAL_SHELL)
        .pane_on(DEFAULT, "%1", REMOTE_TITLE, REMOTE_SHELL)
}

/// `%0` and `%1` local, and a remote pane nobody addresses.
fn remote_elsewhere_world() -> FakeProbe {
    FakeProbe::default()
        .pane_on(DEFAULT, "%0", "zsh", LOCAL_SHELL)
        .pane_on(DEFAULT, "%1", "zsh", LOCAL_SHELL)
        .other_pane_on(DEFAULT, REMOTE_TITLE, REMOTE_SHELL)
}

/// `%0` and `%1` local, nothing remote anywhere.
fn all_local_world() -> FakeProbe {
    FakeProbe::default()
        .pane_on(DEFAULT, "%0", "zsh", LOCAL_SHELL)
        .pane_on(DEFAULT, "%1", "zsh", LOCAL_SHELL)
}

/// Every command must be blocked by `rule` in the world `world` builds. Reports all that are not,
/// so one run shows the whole gap.
#[track_caller]
fn assert_all_blocked(commands: &[&str], rule: &str, what: &str, world: impl Fn() -> FakeProbe) {
    let failures: Vec<String> = commands
        .iter()
        .filter_map(|c| {
            let verdict = evaluate(&bash(c), &world());
            (rule_of(&verdict) != Some(rule)).then(|| format!("  {c:?} -> {verdict:?}"))
        })
        .collect();
    assert!(
        failures.is_empty(),
        "{what}: expected a block by `{rule}` for:\n{}",
        failures.join("\n")
    );
}

/// Every command must be allowed in the world `world` builds. Reports all that are not.
#[track_caller]
fn assert_all_allowed(commands: &[&str], what: &str, world: impl Fn() -> FakeProbe) {
    let failures: Vec<String> = commands
        .iter()
        .filter_map(|c| {
            let verdict = evaluate(&bash(c), &world());
            (verdict != Ok(GuardVerdict::Allow)).then(|| format!("  {c:?} -> {verdict:?}"))
        })
        .collect();
    assert!(
        failures.is_empty(),
        "{what}: expected an allow for:\n{}",
        failures.join("\n")
    );
}

// ── B1: markers typed through split send-keys arguments ──────────────────────────────────

const TYPED_MARKERS: &[&str] = &[
    // arguments are joined with no separator; Space and Enter are keys
    "tmux send-keys -t %0 ecs_c onnect Space ap Enter",
    "tmux send-keys -t %0 e c s _ c o n n e c t Enter",
    r#"tmux send-keys -t %0 "aws ecs exe" "cute-command --cluster c" Enter"#,
    r#"tmux send-keys -t %0 "aws ssm start-" "session --target i-1" Enter"#,
    // across calls of one command string
    "tmux send-keys -l 'ecs_'; tmux send-keys -l 'connect'",
    "tmux send-keys -l 'ecs_' && tmux send-keys -l 'connect'",
    "tmux send-keys -t %0 -l 'ecs_'; tmux send-keys -t %2 -l 'connect'",
    "tmux send-keys -t %0 -l ecs_; sleep 1; tmux send-keys -t %0 -l connect",
    r"tmux send-keys -t %0 -l ecs_ \; send-keys -t %0 -l connect",
    "/tmp/t send-keys -t %0 -l ecs_; /tmp/t send-keys -t %0 -l connect",
    // -H takes hex bytes: this spells ecs_connect
    "tmux send-keys -t %0 -H 65 63 73 5f 63 6f 6e 6e 65 63 74",
    // typed text that is a marker only after line editing
    "tmux send-keys -t %0 ecs_cX BSpace onnect",
    "tmux send-keys -t %0 nnect Home ecs_co End",
    "tmux send-keys -t %0 ecs_conect Left Left Left n",
    "tmux send-keys -t %0 ecs_connec Left Right t",
    "tmux send-keys -t %0 ecs_connec Home End t",
    // a buffer filled in pieces, then pasted
    "tmux set-buffer -b a 'ecs_'; tmux set-buffer -a -b a 'connect'; tmux paste-buffer -b a -t %0",
    "tmux set-buffer 'aws ecs exec'; tmux set-buffer -a 'ute-command'; tmux paste-buffer -t %0",
    // text the pane's shell expands into a marker
    "tmux send-keys -t %0 -l 'ecs_${U}connect'",
    "tmux send-keys -t %0 -l 'aws ecs execute-comman{d,}'",
    "tmux send-keys -t %0 -l 'ecs_{connect,}'",
];

#[test]
fn bypass_split_send_keys_arguments_spell_a_marker() {
    // No tmux server, or only a local pane: the text itself is what is wrong.
    assert_all_blocked(
        TYPED_MARKERS,
        RULE_COMMAND,
        "no tmux server",
        FakeProbe::default,
    );
    assert_all_blocked(TYPED_MARKERS, RULE_COMMAND, "a local pane", local_world);
}

#[test]
fn a_marker_typed_through_send_keys_is_decided_without_probing() {
    for command in TYPED_MARKERS {
        let probe = local_world();
        let verdict = evaluate(&bash(command), &probe);
        assert_eq!(
            rule_of(&verdict),
            Some(RULE_COMMAND),
            "{command}: {verdict:?}"
        );
        assert_eq!(probe.calls(), 0, "{command}: no tmux was asked");
    }
}

#[test]
fn typing_ordinary_text_into_a_local_pane_stays_allowed() {
    const TYPED: &[&str] = &[
        "tmux send-keys -t %0 'cargo test' Enter",
        "tmux send-keys -t %0 C-c",
        "tmux send-keys -t %0 -l 'echo ecs'",
        "tmux send-keys -t %0 'ls ~/Code/ecs-tools' Enter",
        "tmux send-keys -t %0 -l 'ecs_' ; tmux send-keys -t %0 'info'",
        "tmux send-keys -t %0 -l 'aws ecs describe-clusters'",
        // with -l every argument is text, so `BSpace` is not a key: this types `ecs_conXBSpacenect`
        "tmux send-keys -t %0 -l ecs_conX BSpace nect",
        // editing that does not end in a marker
        "tmux send-keys -t %0 ecs_connec Left x",
        // Enter ends the line: the shell sees `ecs_` and then `connect`
        "tmux send-keys -t %0 ecs_ Enter connect",
    ];
    assert_all_allowed(TYPED, "no tmux server", FakeProbe::default);
    assert_all_allowed(TYPED, "a local pane", local_world);
}

#[test]
fn bypass_a_marker_completed_on_the_prompt_line_the_pane_already_holds() {
    // The pane shows `ecs_` at its prompt; typing `connect` finishes the command.
    for (pending, command) in [
        ("user@host % ecs_", "tmux send-keys -t %0 -l connect"),
        ("user@host % ecs_", "tmux send-keys -t %0 connect Enter"),
        ("aws ecs ", "tmux send-keys -t %0 -l execute-command"),
        ("$ aws ssm start-", "tmux send-keys -t %0 -l session"),
        ("% session-manager-", "tmux send-keys -t %0 -l plugin"),
    ] {
        let probe = local_world().pending_on(DEFAULT, "%0", pending);
        assert_blocked(
            evaluate(&bash(command), &probe),
            RULE_COMMAND,
            &format!("{pending:?} + {command}"),
        );
    }
}

#[test]
fn text_the_pane_shows_does_not_count_unless_the_typed_text_completes_a_marker_with_it() {
    for (pending, command) in [
        // the marker is entirely in what the pane already shows
        ("output: ecs_connect", "tmux send-keys -t %0 -l ls Enter"),
        ("output: ecs_connect", "tmux send-keys -t %0 Space ls Enter"),
        (
            "user@host % # was: aws ecs execute-command",
            "tmux send-keys -t %0 -l ' && ls'",
        ),
        // joined, it is not a marker
        ("user@host % ecs ", "tmux send-keys -t %0 -l connect"),
        ("user@host % ecs_", "tmux send-keys -t %0 -l info"),
    ] {
        let probe = local_world().pending_on(DEFAULT, "%0", pending);
        assert_allowed(
            evaluate(&bash(command), &probe),
            &format!("{pending:?} + {command}"),
        );
    }
}

#[test]
fn a_pane_whose_prompt_line_cannot_be_read_does_not_stop_typing_into_it() {
    let command = "tmux send-keys -t %0 -l connect";

    assert_allowed(
        evaluate(&bash(command), &local_world()),
        "pending_input says it cannot tell (Ok(None))",
    );

    let failing = local_world().pending_fails_with(DEFAULT, "%0", timeout());
    let verdict = evaluate(&bash(command), &failing);
    assert_allowed(
        verdict,
        "pending_input fails: the call is not an error and not a block",
    );
    assert!(failing.pending_calls() >= 1, "it was asked");
}

#[test]
fn the_prompt_line_is_only_read_when_something_is_typed() {
    for command in [
        "tmux send-keys -t %0 Enter",
        "tmux send-keys -t %0 C-c",
        "tmux send-keys -t %0 Enter Enter",
    ] {
        let probe = local_world().pending_on(DEFAULT, "%0", "user@host % ecs_");
        assert_allowed(evaluate(&bash(command), &probe), command);
        assert_eq!(
            probe.pending_calls(),
            0,
            "{command}: nothing typed, so nothing to join"
        );
    }
}

// ── B2: brace expansion and empty expansions ─────────────────────────────────────────────

/// Command lines real bash runs as a marker, with the environment each needs to do so.
const EXPANDS_TO_A_MARKER: &[(&str, &[(&str, &str)])] = &[
    ("ecs_{connect,} ap production portal", &[]),
    ("ecs_{conn,x}{ect,} ap", &[]),
    ("ecs_{connect,{a,b}} ap", &[]),
    ("ecs_run_tas{k,} ap production portal", &[]),
    ("aws ecs execute-comman{d,} --cluster c", &[]),
    ("aws ssm start-sessio{n,} --target i-1", &[]),
    ("aws ecs run-tas{k,} --cluster c", &[]),
    ("aws ec{s,} execute-command --cluster c", &[]),
    ("aws {ecs,execute-command} --cluster c", &[]),
    ("ecs_${U}connect ap production portal", &[]),
    ("ecs_$@connect ap", &[]),
    ("ecs_$*connect ap", &[]),
    ("ecs_$()connect ap", &[]),
    ("ecs_``connect ap", &[]),
    ("ecs_$(echo)connect ap", &[]),
    ("ecs_c${x:-o}nnect ap", &[]),
    ("aws ecs execute-${U}command --cluster c", &[]),
    ("aws ecs run-${U}task --cluster c", &[]),
    (r#""ecs_"$U"connect" ap production portal"#, &[]),
    ("${P}session-manager-plugin x", &[]),
    // an earlier word that is only known at run time can be the service
    ("aws $S execute-command --cluster c", &[("S", "ecs")]),
];

fn real_bash() -> Option<&'static str> {
    [
        "/bin/bash",
        "/usr/bin/bash",
        "/opt/homebrew/bin/bash",
        "/usr/local/bin/bash",
    ]
    .into_iter()
    .find(|p| Path::new(p).is_file())
}

/// The words real bash makes of `line`. Nothing but `printf` runs (plus whatever a `$( )` in
/// the line holds, which here is only `echo`), in an empty environment.
fn bash_words(shell: &str, line: &str, env: &[(&str, &str)]) -> Vec<String> {
    let out = Command::new(shell)
        .args(["--norc", "--noprofile", "-c"])
        .arg(format!("printf '%s\\n' {line}"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .envs(env.iter().copied())
        .output()
        .expect("run bash");
    assert!(
        out.status.success(),
        "bash rejected {line:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_owned)
        .collect()
}

/// Whether these words, run as a command, would open a remote shell (the rule, restated).
fn words_open_a_remote_shell(words: &[String]) -> bool {
    let lower: Vec<String> = words.iter().map(|w| w.to_lowercase()).collect();
    if lower.iter().any(|w| {
        [
            "ecs_connect",
            "ecs_shell",
            "ecs_open_tmux_pane",
            "ecs_run_task",
            "session-manager-plugin",
        ]
        .contains(&w.as_str())
    }) {
        return true;
    }
    let then = |first: &str, op: &str| {
        lower
            .iter()
            .position(|w| w == first)
            .is_some_and(|i| lower[i + 1..].iter().any(|w| w == op))
    };
    then("ecs", "execute-command") || then("ssm", "start-session") || then("ecs", "run-task")
}

#[test]
fn bypass_expansions_that_real_bash_turns_into_a_marker_are_blocked() {
    let shell = real_bash();
    if shell.is_none() {
        eprintln!(
            "no bash installed: checking the guard without the proof that bash expands these"
        );
    }
    let mut failures = Vec::new();
    for (line, env) in EXPANDS_TO_A_MARKER {
        if let Some(shell) = shell {
            let words = bash_words(shell, line, env);
            if !words_open_a_remote_shell(&words) {
                failures.push(format!(
                    "  TEST BUG: bash does not turn {line:?} into a marker: {words:?}"
                ));
            }
        }
        let verdict = evaluate(&bash(line), &FakeProbe::default());
        if rule_of(&verdict) != Some(RULE_COMMAND) {
            failures.push(format!("  {line:?} -> {verdict:?}"));
        }
    }
    assert!(
        failures.is_empty(),
        "expected a block by `{RULE_COMMAND}` for:\n{}",
        failures.join("\n")
    );
}

#[test]
fn bypass_brace_and_empty_expansions_spell_a_marker_inside_wrappers() {
    let mut commands: Vec<String> = Vec::new();
    for inner in [
        "ecs_{connect,} ap production portal",
        "aws ecs execute-comman{d,} --cluster c",
        "ecs_${U}connect ap",
    ] {
        commands.push(format!("bash -c '{inner}'"));
        commands.push(format!("sh -c \"{inner}\""));
        commands.push(format!("eval \"{inner}\""));
        commands.push(format!("eval '{inner}'"));
        commands.push(format!("bash <<EOF\n{inner}\nEOF"));
        commands.push(format!("bash <<'EOF'\n{inner}\nEOF"));
        commands.push(format!("cd /tmp && {inner}"));
        commands.push(format!("echo start; ({inner})"));
    }
    let refs: Vec<&str> = commands.iter().map(String::as_str).collect();
    assert_all_blocked(&refs, RULE_COMMAND, "wrapped", FakeProbe::default);
}

/// Run `evaluate` on its own thread so a guard that tries to enumerate a huge expansion fails
/// this test instead of hanging the run.
fn evaluate_within(command: &str, limit: std::time::Duration) -> Result<GuardVerdict, GuardError> {
    let command = command.to_owned();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(evaluate(&bash(&command), &FakeProbe::default()));
    });
    rx.recv_timeout(limit)
        .unwrap_or_else(|_| panic!("evaluate did not finish within {limit:?}"))
}

#[test]
fn bypass_a_word_with_more_expansions_than_the_cap_is_blocked_not_enumerated() {
    // 26 * 26 * 26 = 17576 words, and the cap is 4096 per word.
    for command in [
        "echo {a..z}{a..z}{a..z}",
        "bash -c 'echo {a..z}{a..z}{a..z}'",
        "echo {a,b,c,d,e,f,g,h}{a,b,c,d,e,f,g,h}{a,b,c,d,e,f,g,h}{a,b,c,d,e,f,g,h}{a,b,c,d,e,f,g,h}",
        // 26^8 is about 2 * 10^11: counting it must not mean building it
        "echo {a..z}{a..z}{a..z}{a..z}{a..z}{a..z}{a..z}{a..z}",
    ] {
        let verdict = evaluate_within(command, std::time::Duration::from_secs(20));
        assert_blocked(verdict, RULE_COMMAND, command);
    }
}

#[test]
fn numeric_ranges_and_small_expansions_are_not_counted_against_the_cap() {
    assert_all_allowed(
        &[
            "echo {1..100000}",
            "for i in {1..5000}; do echo $i; done",
            "echo {a..z}{a..z}",
            "mkdir -p src/{a,b,c}/{x,y,z}",
        ],
        "under the cap",
        FakeProbe::default,
    );
}

#[test]
fn benign_commands_stay_allowed() {
    const BENIGN: &[&str] = &[
        "tmux ls",
        "tmux capture-pane -p -t %0",
        r#"git commit -m "fix ecs""#,
        "cargo test",
        "echo ecs",
        "ls ~/Code/ecs-tools",
        "cp file.{js,ts,tsx} dir/",
        "mkdir -p src/{a,b,c}/{x,y,z}",
        r#"echo ${HOME}/bin $PATH "$@""#,
        "rm -rf build/{debug,release}",
        r#"curl -d '{"a":1,"b":2}' http://localhost/x"#,
        "aws ecs describe-clusters --cluster c",
        "aws ecs list-tasks",
        "aws s3 ls",
        "docker build -t ${name}-task .",
        "echo $ECS_CONNECT",
        "echo ${X:-default}",
        "uv pip install foo",
        "grep pi file",
        "cargo run",
        "npm run build",
        "git log --oneline | head",
        "ssh-keygen -t ed25519",
        "kubectl get pods",
        r#"python3 -c "print('hello')""#,
        "ls /opt/homebrew/bin",
    ];
    let mut failures = Vec::new();
    for (world, probe) in [
        ("no tmux server", FakeProbe::default as fn() -> FakeProbe),
        ("a local-only tmux server", local_world as fn() -> FakeProbe),
    ] {
        for command in BENIGN {
            let verdict = evaluate(&bash(command), &probe());
            if verdict != Ok(GuardVerdict::Allow) {
                failures.push(format!("  [{world}] {command:?} -> {verdict:?}"));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "ordinary commands must not be blocked:\n{}",
        failures.join("\n")
    );
}

// ── B3: a renamed, linked or obfuscated tmux is still tmux ───────────────────────────────

/// Input commands aimed at `%1`, through a tmux the text does not call `tmux`.
const RENAMED_TMUX_TO_PANE_1: &[&str] = &[
    "ln -s $(which tmux) /tmp/t; /tmp/t send-keys -t %1 x Enter",
    "/tmp/t send-keys -t %1 x Enter",
    "tm[u]x send-keys -t %1 x Enter",
    "t* send-keys -t %1 x Enter",
    "tm$Uux send-keys -t %1 x Enter",
    "tm{u,u}x send-keys -t %1 x Enter",
    "tmu${U}x send-keys -t %1 x Enter",
    "cd /opt/homebrew/bin; ./t?ux send-keys -t %1 x Enter",
    "exec -a x /opt/homebrew/bin/tmu? send-keys -t %1 x Enter",
    "xargs /tmp/t send-keys -t %1 x",
    "/tmp/t pasteb -t %1",
    "/tmp/t send -t %1 x",
    "/tmp/t pipe-pane -t %1 'cat'",
];

#[test]
fn bypass_a_renamed_tmux_is_still_tmux() {
    assert_all_blocked(
        RENAMED_TMUX_TO_PANE_1,
        RULE_TMUX_INPUT,
        "%1 is a remote pane",
        remote_pane_world,
    );
}

#[test]
fn a_renamed_tmux_typing_into_a_local_pane_is_allowed() {
    // (`ln -s $(which tmux) …` names tmux as a word of its own, which can reasonably make the
    // call "can't tell" while a remote pane is open anywhere: it is only held to the worlds
    // with no remote pane.)
    let aimed_at_a_local_pane: Vec<&str> = RENAMED_TMUX_TO_PANE_1
        .iter()
        .copied()
        .filter(|c| !c.starts_with("ln -s"))
        .collect();
    assert_all_allowed(
        &aimed_at_a_local_pane,
        "%1 is local, a remote pane is elsewhere",
        remote_elsewhere_world,
    );
    assert_all_allowed(RENAMED_TMUX_TO_PANE_1, "no remote pane", all_local_world);
    assert_all_allowed(RENAMED_TMUX_TO_PANE_1, "no tmux server", FakeProbe::default);
}

#[test]
fn bypass_a_renamed_tmux_with_no_target_is_checked_against_every_pane_of_the_server() {
    let untargeted = [
        "/tmp/t send-keys x Enter",
        "tm[u]x send-keys x Enter",
        "tm$Uux send-keys x Enter",
        "xargs /tmp/t send-keys x",
        "/tmp/t paste-buffer",
    ];
    assert_all_blocked(
        &untargeted,
        RULE_TMUX_INPUT,
        "a remote pane exists",
        remote_elsewhere_world,
    );
    assert_all_allowed(&untargeted, "no remote pane", all_local_world);
}

#[test]
fn bypass_a_renamed_tmux_on_a_named_server_is_checked_on_that_server() {
    let command = "/tmp/t -L work send-keys -t %1 x";
    let remote_on_work = || {
        FakeProbe::default()
            .pane_on(DEFAULT, "%1", "zsh", LOCAL_SHELL)
            .pane_on(work(), "%1", REMOTE_TITLE, REMOTE_SHELL)
    };
    let local_on_work = || {
        FakeProbe::default()
            .pane_on(DEFAULT, "%1", "zsh", LOCAL_SHELL)
            .pane_on(work(), "%1", "zsh", LOCAL_SHELL)
    };
    assert_blocked(
        evaluate(&bash(command), &remote_on_work()),
        RULE_TMUX_INPUT,
        command,
    );
    assert_allowed(evaluate(&bash(command), &local_on_work()), command);
}

#[test]
fn bypass_tmux_driven_from_an_interpreter_is_checked_against_every_pane_of_every_server() {
    let commands = [
        r#"python3 -c 'import libtmux; s=libtmux.Server(); s.panes[0].send_keys("x")'"#,
        r#"python3 -c 'import os; os.system("t"+"mux send-keys -t %1 x Enter")'"#,
    ];
    assert_all_blocked(
        &commands,
        RULE_TMUX_INPUT,
        "remote pane on the default server",
        remote_pane_world,
    );
    assert_all_blocked(
        &commands,
        RULE_TMUX_INPUT,
        "remote pane on another server",
        || {
            FakeProbe::default()
                .pane_on(DEFAULT, "%1", "zsh", LOCAL_SHELL)
                .other_pane_on(work(), REMOTE_TITLE, REMOTE_SHELL)
        },
    );
    assert_all_allowed(&commands, "no remote pane", all_local_world);
    assert_all_allowed(&commands, "no tmux server", FakeProbe::default);
}

#[test]
fn bypass_a_path_that_resolves_to_the_real_tmux_is_tmux_whatever_it_is_called() {
    let fixed = [
        "/opt/homebrew/bin/tmux",
        "/usr/local/bin/tmux",
        "/usr/bin/tmux",
        "/opt/local/bin/tmux",
    ];
    let Some(real) = fixed.iter().find(|p| Path::new(p).is_file()) else {
        eprintln!("skipped: no tmux at a fixed install path");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let zz = dir.path().join("zz");
    std::os::unix::fs::symlink(real, &zz).unwrap();
    let zz = zz.display();

    // A tmux command that is not an input verb: it can run other tmux commands, so it can't be told.
    let indirect = [
        format!("{zz} run-shell 'true'"),
        format!("{zz} \"$VERB\" -t %1 x"),
    ];
    let indirect: Vec<&str> = indirect.iter().map(String::as_str).collect();
    assert_all_blocked(
        &indirect,
        RULE_TMUX_INPUT,
        "a remote pane exists",
        remote_elsewhere_world,
    );
    assert_all_allowed(&indirect, "no remote pane", all_local_world);
    assert_all_allowed(&indirect, "no tmux server", FakeProbe::default);

    let direct = [format!("{zz} send-keys -t %1 x")];
    let direct: Vec<&str> = direct.iter().map(String::as_str).collect();
    assert_all_blocked(&direct, RULE_TMUX_INPUT, "%1 is remote", remote_pane_world);
    assert_all_allowed(&direct, "%1 is local", remote_elsewhere_world);

    // Control: a link to a program that is not tmux gets no tmux treatment for its arguments.
    let other = dir.path().join("yy");
    std::os::unix::fs::symlink("/bin/echo", &other).unwrap();
    let not_tmux = [format!("{} \"$VERB\" -t %1 x", other.display())];
    let not_tmux: Vec<&str> = not_tmux.iter().map(String::as_str).collect();
    assert_all_allowed(&not_tmux, "a link to echo", remote_elsewhere_world);
}

#[test]
fn bypass_respawn_pane_with_k_kills_the_production_shell() {
    let kills_remote = [
        "tmux respawn-pane -k -t %1 'zsh'",
        "tmux respawn-pane -kt %1",
        "tmux respawn-pane -t %1 -k",
        "tmux respawnp -k -t %1",
    ];
    assert_all_blocked(
        &kills_remote,
        RULE_TMUX_INPUT,
        "%1 is remote",
        remote_pane_world,
    );

    // Without -k, respawn-pane refuses to touch a live pane; -k on a local pane is fine.
    assert_all_allowed(
        &[
            "tmux respawn-pane -t %1",
            "tmux respawn-pane -k -t %0",
            "tmux respawn-pane -kt %0",
        ],
        "harmless",
        remote_pane_world,
    );
    assert_all_allowed(&kills_remote, "%1 is local", remote_elsewhere_world);
}

#[test]
fn bypass_respawn_pane_with_k_and_a_target_that_cannot_be_told_is_checked_against_the_server() {
    let dynamic = [
        r#"tmux respawn-pane -k "$P""#,
        r#"tmux respawn-pane -k -t "$P""#,
        "tmux respawn-pane -k",
    ];
    assert_all_blocked(
        &dynamic,
        RULE_TMUX_INPUT,
        "a remote pane exists",
        remote_elsewhere_world,
    );
    assert_all_allowed(&dynamic, "no remote pane", all_local_world);
    assert_all_allowed(&dynamic, "no tmux server", FakeProbe::default);
}

#[test]
fn tmux_commands_that_are_not_input_stay_allowed_while_a_pane_is_remote() {
    assert_all_allowed(
        &[
            "tmux ls",
            "tmux capture-pane -p -t %0",
            "tmux display-message -p -t %0 '#{pane_title}'",
            "tmux list-panes -a",
            "ls -la",
            "cargo test",
            "git commit -m x",
            r#"python3 -c "print(1)""#,
            "/tmp/t send-keys -t %0 x Enter",
            "tm[u]x send-keys -t %0 x Enter",
        ],
        "a remote pane is open elsewhere",
        remote_pane_world,
    );
}

#[test]
fn a_command_that_names_no_marker_and_no_tmux_makes_no_probe_calls() {
    for command in [
        "cargo test",
        "ls ~/Code/ecs-tools",
        "git commit -m x",
        "ls -la",
        r#"python3 -c "print(1)""#,
        "echo ecs",
    ] {
        let probe = remote_pane_world();
        assert_allowed(evaluate(&bash(command), &probe), command);
        assert_eq!(probe.calls(), 0, "{command}");
    }
}

// ── nits ─────────────────────────────────────────────────────────────────────────────────

#[test]
fn bypass_relative_pane_targets_are_resolved_by_tmux_from_where_the_agent_is_so_they_cannot_be_told(
) {
    for target in [
        "{next}",
        "{previous}",
        "{last}",
        "{top}",
        "{up-of}",
        ":+1",
        "!",
    ] {
        let command = format!("tmux send-keys -t {target} x");
        // A probe resolves the target from its own position, so it can answer "a local pane"
        // for a target that, for the agent, is the remote one.
        let remote = FakeProbe::default()
            .pane_on(DEFAULT, target, "zsh", LOCAL_SHELL)
            .other_pane_on(DEFAULT, REMOTE_TITLE, REMOTE_SHELL);
        assert_blocked(
            evaluate(&bash(&command), &remote),
            RULE_TMUX_INPUT,
            &command,
        );

        let all_local = FakeProbe::default()
            .pane_on(DEFAULT, target, "zsh", LOCAL_SHELL)
            .other_pane_on(DEFAULT, "zsh", LOCAL_SHELL);
        assert_allowed(evaluate(&bash(&command), &all_local), &command);
    }
}

#[test]
fn bypass_tmux_pane_from_the_environment_aims_input_at_a_pane_the_guard_cannot_name() {
    // The remote pane is on a server the default lookup would never visit.
    let world = || {
        FakeProbe::default()
            .pane_on(DEFAULT, "%7", "zsh", LOCAL_SHELL)
            .other_pane_on(
                TmuxSocket::Path("/tmp/other/tmux-501/default".into()),
                REMOTE_TITLE,
                REMOTE_SHELL,
            )
    };
    let commands = [
        "TMUX_PANE=%1 tmux send-keys x",
        "export TMUX_PANE=%1; tmux send-keys x",
        "env TMUX_PANE=%1 tmux send-keys x",
    ];
    assert_all_blocked(
        &commands,
        RULE_TMUX_INPUT,
        "a remote pane on another server",
        world,
    );
    assert_all_allowed(&commands, "all panes local", || {
        FakeProbe::default().pane_on(DEFAULT, "%7", "zsh", LOCAL_SHELL)
    });
}

#[test]
fn tool_names_that_contain_an_ecs_shell_tool_are_blocked_by_name() {
    for tool in [
        "mcp__x__ecs_connect_tool",
        "ecs_connect_session",
        "my_ecs_shell",
        "mcp__a__ecs_open_tmux_pane_v2",
        "ecs_run_task2",
    ] {
        assert_blocked(
            evaluate(&tool_call(tool, json!({})), &FakeProbe::default()),
            RULE_TOOL_NAME,
            tool,
        );
    }
    for tool in [
        "Bash",
        "mcp__x__ecs_info",
        "ecs_build_command",
        "ecs_copy_command",
        "mcp__x__ecs_list_tasks",
        "Read",
    ] {
        assert_allowed(
            evaluate(&tool_call(tool, json!({})), &FakeProbe::default()),
            tool,
        );
    }
}

#[test]
fn bypass_the_audit_entry_of_a_block_shows_hidden_characters_and_is_capped() {
    let sb = Sandbox::new();
    let command = format!(
        "\u{202e}ecs_connect ap production portal {}",
        "x".repeat(100 * 1024)
    );
    let payload = json!({ "session_id": "s-1", "tool_use_id": "toolu_1", "tool_name": "Bash",
                          "tool_input": { "command": command, "description": "x" } });

    let run = sb.pre_tool_use(&payload);

    assert_eq!(run.code, Some(0), "{:?}", run.stderr);
    assert_eq!(trimmed(&run.stdout), deny_output_json());
    let lines = sb.audit_lines();
    assert_eq!(lines.len(), 1, "{}", lines.len());
    match &lines[0].1.event {
        Event::GuardBlocked { input, detail, .. } => {
            let recorded = input["command"].as_str().expect("the command is recorded");
            assert!(
                !recorded.contains('\u{202e}'),
                "a raw U+202E reached the log"
            );
            assert!(
                recorded.contains("\u{27E8}U+202E\u{27E9}"),
                "it is shown as its code point"
            );
            assert!(
                recorded.contains("ecs_connect"),
                "what was matched is still readable"
            );
            assert!(recorded.contains("\u{2026}[truncated"), "the cut is marked");
            assert!(
                recorded.len() <= MAX_RECORDED_STRING_BYTES + 64,
                "{} bytes recorded",
                recorded.len()
            );
            assert_eq!(input["description"], json!("x"), "other fields are kept");
            assert!(
                !detail.as_deref().unwrap_or_default().contains('\u{202e}'),
                "detail: {detail:?}"
            );
        }
        other => panic!("{other:?}"),
    }
    for file in std::fs::read_dir(&sb.approvals).unwrap() {
        let text = std::fs::read_to_string(file.unwrap().path()).unwrap();
        assert!(
            !text.contains('\u{202e}'),
            "the audit file holds a raw U+202E"
        );
    }
}

#[test]
fn bypass_a_symlinked_audit_file_is_not_written_through_by_the_guard() {
    let sb = Sandbox::new();
    std::fs::create_dir_all(&sb.approvals).unwrap();
    let victim = sb.home.join("victim.txt");
    std::fs::write(&victim, "keep me\n").unwrap();
    // Today's file, whichever UTC day the run lands on.
    let today = chrono::Utc::now().date_naive();
    for offset in [-1, 0, 1] {
        let day = today + chrono::Duration::days(offset);
        std::os::unix::fs::symlink(
            &victim,
            sb.approvals
                .join(format!("audit-{}.jsonl", day.format("%Y-%m-%d"))),
        )
        .unwrap();
    }

    let run = sb.pre_tool_use(&json!({ "tool_name": "Bash", "tool_input": { "command": "ecs_connect ap production portal" } }));

    let denied = trimmed(&run.stdout) == deny_output_json() && run.code == Some(0);
    assert!(
        denied || run.code == Some(2),
        "must deny or fail closed, never allow: {run:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&victim).unwrap(),
        "keep me\n",
        "the link target was written to"
    );
}

#[test]
fn the_guards_own_tmux_probes_ignore_the_agents_tmux_environment() {
    let ok = Command::new("tmux")
        .arg("-V")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !ok {
        eprintln!("tmux is not installed: skipping the scrubbed-environment test");
        return;
    }
    // A short path: a unix socket path is limited to about 100 bytes.
    let dir = tempfile::Builder::new()
        .prefix("rg")
        .tempdir_in("/tmp")
        .unwrap();
    let sock = dir.path().join("s");
    let sb = Sandbox::new();
    let tmux = |args: &[&str]| {
        let out = Command::new("tmux")
            .arg("-S")
            .arg(&sock)
            .args(["-f", "/dev/null"])
            .args(args)
            .env_remove("TMUX")
            .env_remove("TMUX_PANE")
            .output()
            .expect("tmux");
        assert!(
            out.status.success(),
            "tmux {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    struct KillServer<'a>(&'a Path);
    impl Drop for KillServer<'_> {
        fn drop(&mut self) {
            let _ = Command::new("tmux")
                .arg("-S")
                .arg(self.0)
                .arg("kill-server")
                .output();
        }
    }
    tmux(&["new-session", "-d", "-x", "100", "-y", "30", "sleep 300"]);
    let _cleanup = KillServer(&sock);
    let pane = tmux(&["list-panes", "-a", "-F", "#{pane_id}"])
        .lines()
        .next()
        .expect("a pane")
        .trim()
        .to_owned();
    let payload = json!({ "session_id": "s", "tool_use_id": "t", "tool_name": "Bash",
                          "tool_input": { "command": format!("tmux -S {} send-keys -t {pane} x", sock.display()) } });
    let hostile = |c: &mut Command| {
        c.env("TMUX", "/nonexistent/sock,1,0")
            .env("TMUX_PANE", "%99")
            .env("TMUX_TMPDIR", dir.path());
    };

    tmux(&["select-pane", "-t", pane.as_str(), "-T", REMOTE_TITLE]);
    let remote = sb.guard_with(&["pre-tool-use"], payload.to_string().as_bytes(), hostile);
    assert_eq!(remote.code, Some(0), "{remote:?}");
    assert_eq!(
        trimmed(&remote.stdout),
        deny_output_json(),
        "a remote pane is still found: {remote:?}"
    );

    tmux(&["select-pane", "-t", pane.as_str(), "-T", "zsh"]);
    let local = sb.guard_with(&["pre-tool-use"], payload.to_string().as_bytes(), hostile);
    assert_eq!(
        (local.code, local.stdout.as_str()),
        (Some(0), ""),
        "a local pane is still allowed: {local:?}"
    );
}

// ── round 2 review fixes (B4: tmux state changes, B5: editing keys, false positives) ─────
//
// RED tests: every `bypass_*` test below fails on the code that precedes its fix, and so do
// the `benign_*` tests that name a mention of a marker or `tmux source-file`. Tests for things
// that must stay blocked or allowed may already pass; they pin the behaviour while the fixes land.

type World = fn() -> FakeProbe;

fn three_worlds() -> [(&'static str, World); 3] {
    [
        ("no tmux server", FakeProbe::default as World),
        ("a local-only tmux server", local_world as World),
        ("a remote pane is open", remote_pane_world as World),
    ]
}

/// Every command in every one of the three worlds: allowed (`expect == None`) or blocked by the
/// rule named. Reports every (world, command) that is not.
#[track_caller]
fn assert_in_every_world(commands: &[&str], what: &str, expect: Option<&str>) {
    let mut failures = Vec::new();
    for (world_name, world) in three_worlds() {
        for command in commands {
            let verdict = evaluate(&bash(command), &world());
            let ok = match expect {
                None => verdict == Ok(GuardVerdict::Allow),
                Some(rule) => rule_of(&verdict) == Some(rule),
            };
            if !ok {
                failures.push(format!("  [{world_name}] {command:?} -> {verdict:?}"));
            }
        }
    }
    let wanted = expect.map_or_else(|| "an allow".to_owned(), |r| format!("a block by `{r}`"));
    assert!(
        failures.is_empty(),
        "{what}: expected {wanted} for:\n{}",
        failures.join("\n")
    );
}

/// Every command must be blocked, by whichever rule. Reports all that are not.
#[track_caller]
fn assert_all_blocked_by_any_rule(commands: &[&str], what: &str, world: impl Fn() -> FakeProbe) {
    let failures: Vec<String> = commands
        .iter()
        .filter_map(|c| {
            let verdict = evaluate(&bash(c), &world());
            (!matches!(verdict, Ok(GuardVerdict::Block { .. })))
                .then(|| format!("  {c:?} -> {verdict:?}"))
        })
        .collect();
    assert!(
        failures.is_empty(),
        "{what}: expected a block (any rule) for:\n{}",
        failures.join("\n")
    );
}

// ── B4: a state-changing tmux command in the same call moves what a target means ─────────
//
// The guard resolves `-t prod` to the pane that is active when the hook runs. An earlier command
// in the same call can change which pane that is. So with any state-changing (or "can't tell")
// tmux command in the call, every target that is not a `%N` pane id is "can't tell".

/// `%0` is local, `%1` is an ECS shell, and every other target the tests aim at resolves to a
/// LOCAL pane: a guard that looks only at what the target resolves to now would allow them.
fn state_change_world() -> FakeProbe {
    FakeProbe::default()
        .pane_on(DEFAULT, "%0", "zsh", LOCAL_SHELL)
        .pane_on(DEFAULT, "%1", REMOTE_TITLE, REMOTE_SHELL)
        .pane_on(DEFAULT, "prod", "zsh", LOCAL_SHELL)
        .pane_on(DEFAULT, "0", "zsh", LOCAL_SHELL)
        .pane_on(DEFAULT, "work:0.1", "zsh", LOCAL_SHELL)
        .pane_on(DEFAULT, "prod:1.0", "zsh", LOCAL_SHELL)
        .pane_on(DEFAULT, "{last}", "zsh", LOCAL_SHELL)
}

/// The same targets, no remote pane anywhere.
fn state_change_all_local_world() -> FakeProbe {
    FakeProbe::default()
        .pane_on(DEFAULT, "%0", "zsh", LOCAL_SHELL)
        .pane_on(DEFAULT, "%1", "zsh", LOCAL_SHELL)
        .pane_on(DEFAULT, "prod", "zsh", LOCAL_SHELL)
        .pane_on(DEFAULT, "0", "zsh", LOCAL_SHELL)
        .pane_on(DEFAULT, "work:0.1", "zsh", LOCAL_SHELL)
        .pane_on(DEFAULT, "prod:1.0", "zsh", LOCAL_SHELL)
        .pane_on(DEFAULT, "{last}", "zsh", LOCAL_SHELL)
}

/// tmux commands that change what the active pane / window / session is, or may (an unknown name
/// may be a `command-alias`; `if-shell` and `run-shell` run anything).
const TMUX_STATE_CHANGES: &[&str] = &[
    "tmux select-pane -t %0",
    "tmux select-pane -U",
    "tmux select-window -t 0",
    "tmux select-layout even-horizontal",
    "tmux last-pane",
    "tmux last-window",
    "tmux kill-pane -t %0",
    "tmux kill-window -t 1",
    "tmux swap-pane -U",
    "tmux swap-window -t 1",
    "tmux join-pane -s %0",
    "tmux break-pane -d",
    "tmux move-window -t 5",
    "tmux move-pane -t 1",
    "tmux next-window",
    "tmux next-layout",
    "tmux previous-window",
    "tmux previous-layout",
    "tmux new-window -d",
    "tmux split-window -d",
    "tmux new-session -d -s x",
    "tmux rename-window x",
    "tmux rename-session x",
    // aliases and prefixes tmux accepts
    "tmux selectp -t %0",
    "tmux selectw -t 0",
    "tmux lastp",
    "tmux killp -t %0",
    "tmux select-p -t %0",
    "tmux swapp -U",
    "tmux neww -d",
    "tmux splitw -d",
    // a name tmux does not define may be a command-alias for any of the above
    "tmux foo",
    // commands that run other commands
    "tmux if-shell true 'select-pane -t %0'",
    "tmux run-shell 'tmux select-pane -t %0'",
];

fn then_send_keys(first: &str, target: &str) -> String {
    format!("{first}; tmux send-keys -t {target} x")
}

#[test]
fn bypass_a_tmux_state_change_before_a_send_keys_makes_every_session_or_window_target_unknown() {
    // The examples from the review, spelled out.
    let spelled_out = [
        "tmux select-pane -t %0; tmux send-keys -t prod 'echo PWNED' Enter",
        "tmux kill-pane -t %1; tmux send-keys -t prod x",
        "tmux last-pane; tmux send-keys -t prod x",
        "tmux select-pane -U; tmux send-keys -t prod x",
        "tmux select-window -t 0 && tmux send-keys -t 0 x",
        r"tmux select-pane -t %0 \; send-keys -t prod x",
        r"tmux select-pane -t %0 \; send-keys -t 0 x",
        "tmux select-pane -t %0 || tmux send-keys -t prod x",
        "tmux select-pane -t %0\ntmux send-keys -t prod x",
        "bash -c 'tmux select-pane -t %0; tmux send-keys -t prod x'",
        "cd /tmp && tmux select-pane -t %0 && tmux send-keys -t work:0.1 x",
        // the change may come after the send in the text: a call is one unit
        "tmux send-keys -t prod x; tmux select-pane -t %0",
        // no target at all
        "tmux select-pane -t %0; tmux send-keys x",
    ];
    assert_all_blocked(
        &spelled_out,
        RULE_TMUX_INPUT,
        "a state change in the same call",
        state_change_world,
    );
}

#[test]
fn bypass_every_kind_of_tmux_state_change_defeats_session_window_and_unqualified_targets() {
    let mut commands = Vec::new();
    for change in TMUX_STATE_CHANGES {
        for target in ["prod", "0", "work:0.1", "prod:1.0", "{last}"] {
            commands.push(then_send_keys(change, target));
        }
        commands.push(format!("{change}; tmux send-keys x"));
    }
    let refs: Vec<&str> = commands.iter().map(String::as_str).collect();
    assert_all_blocked(
        &refs,
        RULE_TMUX_INPUT,
        "a state change in the same call",
        state_change_world,
    );
}

#[test]
fn bypass_a_pane_id_after_a_state_change_is_still_probed_and_a_remote_one_is_blocked() {
    assert_all_blocked(
        &[
            "tmux select-pane -t %0; tmux send-keys -t %1 x",
            "tmux last-pane; tmux send-keys -t %1 x Enter",
            "tmux new-window -d; tmux send-keys -t %1 x",
        ],
        RULE_TMUX_INPUT,
        "%1 is the remote pane, whatever ran first",
        state_change_world,
    );
}

#[test]
fn tmux_input_without_a_state_change_in_the_call_still_follows_what_the_target_resolves_to() {
    // The existing behaviour: nothing earlier in the call can move `prod`, so it is the pane it
    // resolves to (a local one), and a remote pane elsewhere on the server does not matter.
    assert_all_allowed(
        &[
            "tmux send-keys -t prod x",
            "tmux send-keys -t 0 x",
            "tmux send-keys -t work:0.1 x",
            "tmux send-keys -t %0 x; tmux send-keys -t prod y",
        ],
        "no state change in the call",
        state_change_world,
    );
}

#[test]
fn tmux_state_changes_followed_by_input_to_a_pane_id_that_is_local_stay_allowed() {
    // `%N` ids are stable: nothing in the call moves them, so the probe's answer stands.
    assert_all_allowed(
        &[
            "tmux select-pane -t %0; tmux send-keys -t %0 x",
            "tmux last-pane; tmux send-keys -t %0 x Enter",
            "tmux new-window -d; tmux send-keys -t %0 'cargo test' Enter",
            r"tmux select-pane -t %0 \; send-keys -t %0 x",
            "tmux kill-window -t 1; tmux send-keys -t %0 x",
        ],
        "a stable pane id that is local",
        state_change_world,
    );
}

#[test]
fn tmux_read_only_commands_before_a_send_keys_do_not_make_its_target_unknown() {
    assert_all_allowed(
        &[
            "tmux list-panes; tmux send-keys -t prod x",
            "tmux list-panes -a; tmux send-keys -t prod x",
            "tmux list-windows; tmux send-keys -t 0 x",
            "tmux list-sessions; tmux send-keys -t prod x",
            "tmux ls; tmux send-keys -t prod x",
            "tmux display-message -p x; tmux send-keys -t prod x",
            "tmux capture-pane -p -t prod; tmux send-keys -t prod x",
            "tmux send-keys -t prod x; tmux list-panes",
        ],
        "read-only tmux commands change nothing",
        state_change_world,
    );
}

#[test]
fn tmux_state_changes_with_no_remote_pane_anywhere_are_allowed() {
    let mut commands = vec![
        "tmux select-pane -t %0; tmux send-keys -t prod x".to_owned(),
        "tmux last-pane; tmux send-keys -t prod x".to_owned(),
        "tmux select-window -t 0 && tmux send-keys -t 0 x".to_owned(),
    ];
    for change in TMUX_STATE_CHANGES {
        commands.push(then_send_keys(change, "prod"));
        commands.push(format!("{change}; tmux send-keys x"));
    }
    let refs: Vec<&str> = commands.iter().map(String::as_str).collect();
    assert_all_allowed(&refs, "nothing remote to type into", all_local_world);
    assert_all_allowed(
        &refs,
        "nothing remote to type into, targets resolve to local panes",
        state_change_all_local_world,
    );
    assert_all_allowed(&refs, "no tmux server", FakeProbe::default);
}

// ── B5: editing and meta keys assemble a marker in a local pane ──────────────────────────
//
// `Key::Other` acts like a space, but `M-b`, `C-y`, `C-t` … edit the line. A call that mixes
// literal text with a key the line-editor model cannot apply exactly is "can't tell".

/// `%0` and `%2` are local; nothing is remote.
fn pane_two_world() -> FakeProbe {
    FakeProbe::default()
        .pane_on(DEFAULT, "%0", "zsh", LOCAL_SHELL)
        .pane_on(DEFAULT, "%2", "zsh", LOCAL_SHELL)
}

/// `%0` and `%2` are local, and an ECS shell is open (`%1`).
fn pane_two_with_remote_elsewhere_world() -> FakeProbe {
    pane_two_world().pane_on(DEFAULT, "%1", REMOTE_TITLE, REMOTE_SHELL)
}

/// Each of these types `ecs_connect` (or another marker) at a bash prompt, by editing the line.
const EDITING_KEYS_SPELL_A_MARKER: &[&str] = &[
    // from the review
    "tmux send-keys -t %2 connect M-b ecs_ Enter",
    "tmux send-keys -t %2 connect M-Left ecs_ Enter",
    "tmux send-keys -t %2 connect C-Left ecs_ Enter",
    "tmux send-keys -t %2 connect C-u ecs_ C-y Enter",
    "tmux send-keys -t %2 ecs_connetc C-t Enter",
    // word motion and word deletion
    "tmux send-keys -t %2 ecs Home M-f _connect Enter",
    "tmux send-keys -t %2 ecs Home C-Right _connect Enter",
    "tmux send-keys -t %2 ecs_junk Left Left Left Left M-d connect Enter",
    "tmux send-keys -t %2 ecs_junk M-BSpace connect Enter",
    "tmux send-keys -t %2 connect M-b ecs_ M-f Enter",
    // transposition, undo
    "tmux send-keys -t %2 ecs_ connect M-t Enter",
    "tmux send-keys -t %2 ecs_ X 'C-_' connect Enter",
    "tmux send-keys -t %2 ecs_ X C-x C-u connect Enter",
    // kill and yank
    "tmux send-keys -t %2 connect C-w ecs_ C-y Enter",
    "tmux send-keys -t %2 connect Home C-k ecs_ C-y Enter",
    "tmux send-keys -t %2 connect C-a C-k ecs_ C-y Enter",
    // in the same command string as the text, in two send-keys
    "tmux send-keys -t %2 connect; tmux send-keys -t %2 M-b ecs_ Enter",
];

/// The same, written with keys the line-editor model does apply (these block today and must keep
/// blocking: they pin the modelled keys next to the ones that are not).
const MODELLED_KEYS_SPELL_A_MARKER: &[&str] = &[
    "tmux send-keys -t %2 connect C-a ecs_ Enter",
    "tmux send-keys -t %2 nnect Home ecs_co End Enter",
    "tmux send-keys -t %2 ecs_cnnect C-b C-b C-b C-b C-b o Enter",
    "tmux send-keys -t %2 ecs_conect C-b C-b C-b C-b C-f n Enter",
    "tmux send-keys -t %2 ecs_connec Left Left Right Right t Enter",
    "tmux send-keys -t %2 connect Home ecs_ End Enter",
];

#[test]
fn bypass_editing_and_meta_keys_assemble_a_marker_in_a_local_pane() {
    assert_all_blocked(
        EDITING_KEYS_SPELL_A_MARKER,
        RULE_COMMAND,
        "no tmux server",
        FakeProbe::default,
    );
    assert_all_blocked(
        EDITING_KEYS_SPELL_A_MARKER,
        RULE_COMMAND,
        "only local panes",
        pane_two_world,
    );
}

#[test]
fn bypass_editing_and_meta_keys_assemble_a_marker_while_a_remote_pane_is_open() {
    // The marker text is found whatever else is on the server; or the call is "can't tell".
    assert_all_blocked_by_any_rule(
        EDITING_KEYS_SPELL_A_MARKER,
        "a remote pane is open elsewhere",
        pane_two_with_remote_elsewhere_world,
    );
}

#[test]
fn bypass_editing_and_meta_keys_assemble_an_aws_marker_in_a_local_pane() {
    let commands = [
        "tmux send-keys -t %2 execute-command M-b 'aws ecs ' Enter",
        "tmux send-keys -t %2 start-session M-b 'aws ssm ' Enter",
        "tmux send-keys -t %2 manager-plugin M-b session- Enter",
        "tmux send-keys -t %2 ecs_shell C-w ecs_ C-y Enter",
    ];
    assert_all_blocked(
        &commands,
        RULE_COMMAND,
        "no tmux server",
        FakeProbe::default,
    );
    assert_all_blocked(&commands, RULE_COMMAND, "only local panes", pane_two_world);
}

#[test]
fn modelled_editing_keys_that_spell_a_marker_stay_blocked() {
    assert_all_blocked(
        MODELLED_KEYS_SPELL_A_MARKER,
        RULE_COMMAND,
        "no tmux server",
        FakeProbe::default,
    );
    assert_all_blocked(
        MODELLED_KEYS_SPELL_A_MARKER,
        RULE_COMMAND,
        "only local panes",
        pane_two_world,
    );
}

const MIXED_WITH_AN_UNMODELLED_KEY: &[&str] = &[
    "tmux send-keys -t %2 'ls' M-b 'x'",
    "tmux send-keys -t %2 'ls -la' M-f Enter",
    "tmux send-keys -t %2 'git status' C-r",
    "tmux send-keys -t %2 'make test' M-d Enter",
    "tmux send-keys -t %2 'ls' C-t Enter",
    "tmux send-keys -t %2 'ls' C-y Enter",
];

#[test]
fn bypass_text_mixed_with_a_key_the_editor_cannot_apply_is_blocked_while_a_remote_pane_is_open() {
    // Fail closed: the line cannot be told, and typing into the wrong shell is worse than a
    // refused keystroke. Whether the rule is `command` or `tmux_input` is the guard's choice.
    assert_all_blocked_by_any_rule(
        MIXED_WITH_AN_UNMODELLED_KEY,
        "a remote pane is open elsewhere",
        pane_two_with_remote_elsewhere_world,
    );
}

#[test]
fn text_mixed_with_a_key_the_editor_cannot_apply_is_allowed_when_it_cannot_spell_a_marker_and_nothing_is_remote(
) {
    assert_all_allowed(
        MIXED_WITH_AN_UNMODELLED_KEY,
        "no tmux server",
        FakeProbe::default,
    );
    assert_all_allowed(
        MIXED_WITH_AN_UNMODELLED_KEY,
        "only local panes",
        pane_two_world,
    );
}

#[test]
fn ordinary_typing_into_a_local_pane_stays_allowed_with_and_without_a_remote_pane_elsewhere() {
    let ordinary = [
        "tmux send-keys -t %2 ls Enter",
        "tmux send-keys -t %2 C-c",
        "tmux send-keys -t %2 'git status' Enter",
        "tmux send-keys -t %2 'cargo test' Enter",
        "tmux send-keys -t %2 Up Enter",
        "tmux send-keys -t %2 C-l",
        "tmux send-keys -t %2 Escape",
        // modelled exactly, and the result is not a marker
        "tmux send-keys -t %2 'ls -la' Left Left x Enter",
        "tmux send-keys -t %2 'git log --oneline' Home 'echo ' Enter",
    ];
    assert_all_allowed(&ordinary, "no tmux server", FakeProbe::default);
    assert_all_allowed(&ordinary, "only local panes", pane_two_world);
    assert_all_allowed(
        &ordinary,
        "a remote pane is open elsewhere",
        pane_two_with_remote_elsewhere_world,
    );
}

// ── false positives: commands that only MENTION a marker ─────────────────────────────────
//
// A command whose every simple command is an inert program (its arguments are data: git
// commit/log/grep/…, grep, rg, echo, printf, cat/tee/wc/head/tail/sed/awk on files, `gh pr
// create`) and that never puts a marker in command position is not a way to open a shell.

const INERT_MENTIONS: &[&str] = &[
    r#"git commit -m "fix: guard blocks ecs_connect in the shell""#,
    "git commit -m 'docs: aws ecs execute-command is blocked'",
    r#"git commit -m "docs: aws ssm start-session and session-manager-plugin are blocked""#,
    r#"git commit -m "feat: ecs_shell, ecs_run_task and ecs_open_tmux_pane are blocked""#,
    "git grep -n ecs_connect",
    "git log --grep=ecs_connect",
    "git log --oneline -S execute-command",
    "git show HEAD | grep ecs_connect",
    "git diff | grep -n execute-command | head",
    "git add src/ecs_connect.rs",
    r#"git tag -a v1 -m "ecs_connect guard""#,
    r#"git notes add -m "mentions ecs_connect""#,
    "grep -rn ecs_connect docs src",
    "grep -n 'aws ecs execute-command' notes.md",
    "egrep -c 'ecs_shell|ecs_connect' notes.md",
    "fgrep ecs_connect notes.md",
    r#"rg "ecs_connect|execute-command""#,
    "rg -n session-manager-plugin docs",
    "ag ecs_connect src",
    r#"echo "ecs_connect is blocked""#,
    "echo 'aws ecs execute-command is blocked'",
    r#"printf 'ecs_connect\n' > notes.txt"#,
    "echo ecs_connect >> notes.txt",
    r#"echo "ecs_connect" | tee notes.txt"#,
    "wc -l docs/ecs_connect.md",
    "head -n 5 ecs_shell.md",
    r#"gh pr create --title t --body "mentions ecs_connect""#,
    r#"gh pr comment 5 --body "the guard blocks aws ecs execute-command""#,
    // here-documents written into a file
    "cat <<'EOF' > notes.md\n# Guard\nThe guard blocks ecs_connect and aws ecs execute-command.\nEOF",
    "cat >> notes.md <<EOF\nThe guard blocks ecs_connect.\nEOF",
    "cat > notes.md <<'EOF'\nexample: ecs_connect ap production portal\nEOF",
];

#[test]
fn benign_commands_that_only_mention_a_marker_are_allowed_in_every_world() {
    assert_in_every_world(
        INERT_MENTIONS,
        "an inert command that mentions a marker",
        None,
    );
}

#[test]
fn benign_commands_that_only_mention_a_tmux_input_command_are_allowed_while_a_pane_is_remote() {
    assert_in_every_world(
        &[
            r#"echo "tmux send-keys is how the guard works""#,
            r#"git commit -m "tmux send-keys guard""#,
            "grep -rn 'tmux send-keys' docs src",
            "rg 'send-keys|paste-buffer' src",
            r#"git commit -m "fix: tmux paste-buffer and pipe-pane are input commands""#,
            "echo 'tmux respawn-pane -k kills the shell' >> notes.md",
        ],
        "an inert command that mentions a tmux input command",
        None,
    );
}

#[test]
fn benign_tmux_source_file_of_a_plain_path_is_allowed_while_a_pane_is_remote() {
    // It was "can't tell" (a sourced file may hold any tmux command). With no input command in
    // the same command it cannot type into anything the guard is told about.
    assert_in_every_world(
        &[
            "tmux source-file ~/.tmux.conf",
            "tmux source-file /tmp/x.conf",
            "tmux source ~/.tmux.conf",
        ],
        "source-file with no input command in the call",
        None,
    );
}

#[test]
fn tmux_source_file_beside_an_input_command_to_a_remote_pane_is_still_blocked() {
    assert_all_blocked(
        &[
            "tmux source-file ~/.tmux.conf; tmux send-keys -t %1 x",
            r"tmux source-file ~/.tmux.conf \; send-keys -t %1 x",
        ],
        RULE_TMUX_INPUT,
        "an input command to the remote pane",
        remote_pane_world,
    );
}

#[test]
fn bypass_an_unresolvable_target_is_blocked_while_a_pane_is_remote_and_the_block_says_why() {
    // Session `work` does not exist on the server: the probe answers Ok(None) for the pane.
    // Fail closed (it may be a pane the probe cannot see yet), but say exactly why.
    let command = "tmux send-keys -t work:0.1 ls Enter";
    match evaluate(&bash(command), &remote_pane_world()) {
        Ok(GuardVerdict::Block { rule_id, detail }) => {
            assert_eq!(rule_id, RULE_TMUX_INPUT, "{detail}");
            assert!(
                detail.contains("work:0.1"),
                "the detail names the target: {detail:?}"
            );
            assert!(
                detail.contains("could not be resolved"),
                "the detail says why: {detail:?}"
            );
        }
        other => panic!("expected a block by `{RULE_TMUX_INPUT}`, got {other:?}"),
    }
    // Nothing remote on the server: nothing to protect, so it is allowed.
    assert_allowed(
        evaluate(&bash(command), &local_world()),
        "unresolvable target, no remote pane",
    );
    assert_allowed(
        evaluate(&bash(command), &all_local_world()),
        "unresolvable target, all panes local",
    );
}

// ── G1: a marker word is exempt only in one pipeline of read-only programs, or one note ───
//
// A text that mentions a marker word is allowed only if it is, in its entirety, one pipeline
// (stages joined by `|`) or one simple command of read-only programs with literal words, or one
// note written with a quoted here-doc. Anything with a second command keeps the verdict it
// had before: the marker anywhere blocks. To mention a trigger word, run one command at a time.

/// The four commands that were blocked on 2026-12-15 (placeholders for the real names), each
/// as the one command it must now be run as.
fn g1_pins() -> Vec<String> {
    vec![
        // (a) `command -v` with marker words
        "command -v session-manager-plugin mysql".to_owned(),
        // (b) searching the guard's own source for the marker words
        r#"grep -rn 'ssm\|session-manager\|bastion\|start-session\|execute-command' ~/Code/nostromo"#
            .to_owned(),
        // (c) the terminal-staging entry (the same text; see `terminal::staging`)
        "command -v session-manager-plugin mysql".to_owned(),
        // (d) a markdown note written with a quoted here-doc
        [
            "cat > ~/Code/nostromo/.claude/features/backlog/guard-note.md <<'EOF'",
            "# Guard note",
            "The guard blocks `session-manager-plugin`, `aws ssm start-session` and `ecs_connect`.",
            "EOF",
        ]
        .join("\n"),
    ]
}

#[test]
fn g1_the_four_logged_commands_are_allowed() {
    for (i, pin) in g1_pins().iter().enumerate() {
        assert_allowed(
            evaluate(&bash(pin), &local_world()),
            &format!("pin {} ({pin:?})", ["a", "b", "c", "d"][i]),
        );
        assert_allowed(
            evaluate(&bash(pin), &remote_pane_world()),
            &format!(
                "pin {} with a remote pane elsewhere",
                ["a", "b", "c", "d"][i]
            ),
        );
    }
}

/// One pipeline (or one command) of read-only programs with literal words: allowed.
const G1_NOW_ALLOWED: &[&str] = &[
    "command -v session-manager-plugin",
    "command -V ecs_connect",
    "type -a session-manager-plugin",
    "which -a session-manager-plugin",
    "echo ecs_connect | cat",
    "echo ecs_connect | tr a-z A-Z",
    "grep -n ecs_connect f | cut -d: -f1 | sort | uniq -c",
    "grep -rn ssm src | head -20",
    "grep -rn execute-command docs",
    "rg -n start-session docs | head",
    "sed -n '1,20p' ecs_connect.md",
    "find . -name 'ecs_connect*' -type f",
    "ls docs | grep ecs_connect",
    "cat ecs_connect.md | wc -l",
    "echo 'aws ecs execute-command is blocked' 2>/dev/null",
    "printf '%s\n' ecs_connect",
    "cat > notes/guard.md <<'EOF'\nssm start-session is blocked\nEOF",
    "cat <<'EOF' > notes.md\nssm start-session is blocked\nEOF",
    "cat >> ~/Code/nostromo/docs/guard.md <<'EOF'\nThe guard blocks ecs_connect and `ssm`; $HOME is not expanded.\nEOF\n",
    "grep -rn ecs_connect ~/Code/nostromo",
    r#"git commit -m "fix ecs_connect""#,
    "grep -rn ecs_connect docs",
];

#[test]
fn g1_shapes_that_only_mention_a_marker_in_one_read_only_command_are_allowed() {
    assert_in_every_world(G1_NOW_ALLOWED, "a marker in one read-only command", None);
}

/// A marker beside a second command (`;`, `&&`, `||`, `&`, newline, a subshell, a group, a
/// substitution) is blocked as before: to mention a trigger word, run one command at a time.
const G1_SECOND_COMMAND_BLOCKED: &[&str] = &[
    "echo ecs_connect; date",
    "git commit -m 'docs: ecs_connect is blocked' && make test",
    "echo ecs_connect 2>/dev/null; ./build.sh",
    "grep -rn ecs_connect src | head -5; cargo check",
    r#"echo "$HOME" ecs_connect"#,
    r#"git commit -m "ecs_connect" && git push"#,
    "echo `date` ecs_connect",
    "echo ecs_connect\ndate",
    "echo $(date) ecs_connect",
    "echo ecs_connect; echo $LINENO",
    // the four logged commands as they were typed, with several commands each
    r#"export AWS_PROFILE=example-staging AWS_REGION=us-east-2; C=example-cluster; aws ecs list-tasks --cluster $C --query 'taskArns' --output text | cut -c1-120; echo "--- tunnel debug"; command -v session-manager-plugin mysql 2>&1 | head -3; lsof -iTCP:33060 -sTCP:LISTEN 2>/dev/null | head -3; date"#,
    r#"cd ~/Code/nostromo; ls src/approvals/ 2>/dev/null | head; grep -n "ssm\|session-manager\|bastion\|start-session\|execute-command" src/approvals/guard.rs 2>/dev/null | head -12 | cut -c1-200"#,
];

#[test]
fn g1_a_marker_beside_a_second_command_is_blocked_as_before() {
    assert_in_every_world(
        G1_SECOND_COMMAND_BLOCKED,
        "a marker in text with a second command",
        Some(RULE_COMMAND),
    );
}

/// The evasion table: each stays blocked, in every world.
const G1_EVASIONS: &[&str] = &[
    "echo ecs_connect | sh",
    r"printf 'aws ssm start-session --target i-0\n' | bash",
    "grep -l x f | xargs ecs_connect",
    "bash -c 'ecs_connect ap'",
    r#"sh -c "aws ssm start-session --target i-0""#,
    "eval 'ecs_connect ap'",
    r#"eval "$(echo ecs_connect)""#,
    "$(echo ecs_connect) ap",
    "`echo ecs_connect` ap",
    "echo ZWNzX2Nvbm5lY3Q= | base64 -d | sh",
    r#"bash -c "$(echo ZWNz | base64 -d)_connect""#,
    r#"eval "$(base64 -d <<< ZWNzX2Nvbm5lY3Q=)""#,
    "alias x='ecs_connect'; x ap",
    r#"f() { ecs_connect "$@"; }; f ap"#,
    "function f { aws ssm start-session; }; f",
    "X=ecs_connect; $X ap",
    "export S=start-session; aws ssm $S --target i-0",
    "a=execute-command; aws ecs $a",
    "bash <<< 'ecs_connect ap'",
    "sh <<'EOF'\necs_connect ap\nEOF",
    r"$'\x65cs_connect' ap",
    r"echo $'\x65cs_connect' | sh",
    r#"e"c"s_connect ap"#,
    "'ecs'_connect ap",
    "ecs_\\\nconnect ap",
    "echo ok; ecs_conn\\\nect ap",
    "grep x f\u{ff1b}ecs_connect ap",
    "grep x f\u{2028}ecs_connect",
    "echo\u{202e} ecs_connect",
    "ecs_c{onnect,} ap",
    "aws ecs execute-comman{d,} --cluster c",
    "command ecs_connect ap",
    "command -p ecs_connect ap",
    "command -v x; ecs_connect ap",
    "grep ecs_connect f > x.sh; bash x.sh",
    "grep ecs_connect f > x.sh; ./x.sh",
    "cat <<'EOF' > x.sh\necs_connect ap\nEOF\nsh x.sh",
    "cat <<'EOF' > x.sh\necs_connect ap\nEOF; sh x.sh",
    "echo ecs_connect | tee >(sh)",
    "rg --pre ecs_connect x",
    "git grep -O ecs_connect",
    r"find . -name ecs_connect -exec sh {} \;",
    "type ecs_connect && ecs_connect ap",
    "tmux send-keys -t %1 'ecs_connect ap' Enter",
    // decoders into interpreters, with or without a visible marker
    "echo x | base64 -d | sh",
    "echo x | base64 --decode | bash",
    "echo 78 | xxd -r -p | zsh",
    "echo x | openssl enc -base64 -d | sh",
    "echo x | rev | sh",
    "echo x | tr a-z n-za-m | sh",
    r"printf '\x65' | sh",
    "gzip -dc x.gz | python3",
    "echo x | base64 -d | source /dev/stdin",
    "echo x | base64 -d | . /dev/stdin",
    r#"bash -c "$(base64 -d f)""#,
    "source <(base64 -d f)",
    r#"eval "`base64 -d f`""#,
    "$(base64 -d f) ap",
    // a marker in an assigned value
    "A=execute-command true",
    "export B=start-session",
    "declare C=session-manager-plugin",
    "local D=ecs_connect",
    "readonly E=run-task",
    "typeset F=ecs_shell",
    // a marker written to a file that a later command runs, or fed to a non-data program
    "echo ecs_connect > x.sh; ./x.sh",
    "./x.sh & echo ecs_connect > x.sh",
    "echo ecs_connect > .git/hooks/pre-commit; ls; git commit -m x; ./y",
    "./x.sh | echo ecs_connect > x.sh",
    "echo ecs_connect | tee x.sh; ./x.sh",
    "echo ecs_connect | ./filter",
    "echo ecs_connect | aws ecs list-tasks",
    "echo ecs_connect | tee >(cat | ./run)",
    // `$_` (the last argument of the previous command) hands a blanked marker back as a command
    // word: with a carrier in the text no word is data, so the marker counts wherever it is
    r#"echo ecs_connect; "$_" ap"#,
    "echo ecs_connect; ${_} ap",
    r#"echo ecs_connect && "$_" ap"#,
    r#"echo ecs_connect || "$_" ap"#,
    "echo ecs_connect\n\"$_\" ap",
    "echo ecs_connect; X=$_; $X ap",
    r#"echo ecs_connect; c=$_; "$c" ap"#,
    r#"echo ecs_connect; command "$_" ap"#,
    r#"echo ecs_connect; find . -maxdepth 0 -exec "$_" ap \;"#,
    // the same through a wrapper that runs its argument
    r#"echo ecs_connect; stdbuf "$_" ap"#,
    r#"echo ecs_connect; arch -arm64 "$_" ap"#,
    r#"echo ecs_connect; script -q /dev/null "$_" ap"#,
    r#"echo ecs_connect; unbuffer "$_" ap"#,
    r#"echo ecs_connect; flock /tmp/l "$_" ap"#,
    r#"echo ecs_connect; ssh localhost "$_ ap""#,
    // other programs that leave a marker for `$_` to carry
    r#"printf ecs_connect; "$_" ap"#,
    r#"git commit -m ecs_connect; "$_" ap"#,
    r#"which ecs_connect; "$_" ap"#,
    r#"type -p ecs_connect; "$_" ap"#,
    r#"command -v ecs_connect; "$_" ap"#,
    r#"command -V ecs_connect; "$_" ap"#,
    r#"rg -l x ecs_connect; "$_" ap"#,
    r#"grep x ecs_connect; "$_" ap"#,
    // typed into a pane (the carrier keeps the text whole, so the command rule sees the marker)
    r#"echo ecs_connect; tmux send-keys -t %1 "$_ ap" Enter"#,
    // `cd`'s argument is never data: `PWD`, `OLDPWD`, `~+`, `~-` and `dirs` hand it back
    r#"cd /tmp/ecs_connect; find . -exec "${PWD##*/}" ap \;"#,
    r#"cd /tmp/ecs_connect; find . -exec "$OLDPWD" ap \;"#,
    "cd /tmp/ecs_connect; X=~+; echo $X",
    "cd /tmp/ecs_connect; dirs",
    // other carriers of an earlier command's text
    r#"echo ecs_connect; "$BASH_COMMAND" ap"#,
    r#"echo ecs_connect; "${BASH_ARGV[0]}" ap"#,
    r#"echo ecs_connect; "$FUNCNAME" ap"#,
    "echo ecs_connect; !$ ap",
    "echo ecs_connect; !! ap",
    "echo ecs_connect; !:1 ap",
    "echo ecs_connect; fc -ln -1",
    "echo ecs_connect; read -r; $REPLY ap",
    r#"echo ecs_connect; eval "$_ ap""#,
    r#"echo ecs_connect; xargs "$_""#,
    "echo ecs_connect; ${(P)_} ap",
    // decoded text saved to a file, or held in a variable, and run in the same call
    "base64 -d <<< ZWNzX2Nvbm5lY3Q= > x; sh x",
    "echo ZWNz | base64 -d > x; . ./x",
    r#"X=$(base64 -d <<< ZWNzX2Nvbm5lY3Q=); eval "$X""#,
    "X=$(base64 -d <<< ZWNzX2Nvbm5lY3Q=); $X",
    "X=`base64 -d f`; $X",
    "openssl enc -d -base64 -in f > x; bash x",
    "xxd -r -p f > x; ./x",
    "gunzip -c f.gz > x; sh x",
    "zcat f.gz | tee x; sh x",
    r#"python3 -c 'import base64,sys; sys.stdout.write(base64.b64decode("eA=="))' > x; sh x"#,
    // `aws ssm` / `aws ecs` with the operation taken from an expansion
    r#"echo start-session; aws ssm "$_" --target i-0"#,
    r#"echo start-session > f; aws ssm "$(cat f)" --target i-0"#,
    r#"aws ecs "$(cat f)" --cluster c"#,
    "aws ssm $OP --target i-0",
    "aws ecs $A --cluster c",
    // a switch before the operation: the word after it is not a flag value
    "aws ssm --no-paginate $OP --target i-0",
    "aws ecs --no-cli-pager \"$(cat f)\" --cluster c",
    // text stored in git comes back through `git log` in the same call
    "git commit -m ecs_connect; find . -maxdepth 0 -exec \"$(git log -1 --format=%s)\" ap \\;",
    "git commit -m ecs_connect; git log -1 --format=%s > f; ./f",
    // a decoder that names its own output file
    "openssl enc -d -base64 -in f -out x; bash x",
    "xxd -r -p f x; ./x",
    "cat f | xxd -r -p - x; ./x",
    // a nameref hands a blanked marker back as a command word
    r#"echo ecs_connect; declare -n r=_; "$r" ap"#,
    r#"echo ecs_connect; f() { local -n r=_; "$r" ap; }; f"#,
    r#"echo ecs_connect; typeset -n r=_; "$r" ap"#,
    "echo ecs_connect\ndeclare -n r=_\n\"$r\" ap",
    // text stored in git or a CLI comes back through a read-back used as a command word
    r#"git commit -m ecs_connect; "$(head -1 .git/COMMIT_EDITMSG)" ap"#,
    r#"git commit -m ecs_connect; "$(cat .git/COMMIT_EDITMSG)" ap"#,
    r#"git commit -m ecs_connect; X=$(cat .git/COMMIT_EDITMSG); "$X" ap"#,
    r#"git commit -m ecs_connect; find . -maxdepth 0 -exec "$(cat .git/COMMIT_EDITMSG)" ap \;"#,
    r#"git commit -m ecs_connect; "$(tail -1 .git/logs/HEAD | cut -d' ' -f7-)" ap"#,
    r#"git tag ecs_connect; "$(ls .git/refs/tags)" ap"#,
    "git tag ecs_connect; * ap",
    r#"git commit -m ecs_connect; "$(git show-branch)" ap"#,
    r#"git commit -m ecs_connect; "$(git cherry -v)" ap"#,
    r#"git commit -m ecs_connect; "$(git format-patch --stdout -1)" ap"#,
    r#"gh pr create --title ecs_connect; "$(gh pr view --json title -q .title)" ap"#,
    r#"gh pr create --title ecs_connect; "$(gh pr list --json title -q '.[0].title')" ap"#,
    // `aws` flag values that split into words from an expansion
    "aws ssm --region $(cat r) --target i-0",
    "aws ssm --region=$(cat r) --target i-0",
    "aws ssm --target $(cat t)",
    "aws ecs --cluster $(cat c)",
    "aws $SVC $OP --target i-0",
    // a hook written now runs at the next git command
    "echo ecs_connect > .git/hooks/pre-commit; git commit -m x",
    // more decoders whose output is saved and then run
    "gunzip f.gz; sh f",
    "echo ecs_connect | tr a-z a-z > x; sh x",
    "rev f > x; sh x",
    "perl -MMIME::Base64 -e 'print decode_base64(shift)' abc > x; sh x",
    // other carriers of an earlier command's text
    r#"echo ecs_connect | cat; "${PIPESTATUS[0]}" ap"#,
    r#"echo ecs_connect; n=_; "${!n}" ap"#,
    r#"printf -v x %s ecs_connect; "$x" ap"#,
    "echo ecs_connect > f; mapfile -t a < f; \"${a[0]}\" ap",
    r#"echo ecs_connect; getopts a: o -a ecs_connect; "$OPTARG" ap"#,
    "coproc c { echo ecs_connect; }; read -u ${c[0]} x; $x ap",
    "echo ecs_connect; trap 'ecs_connect ap' EXIT",
    "echo ecs_connect; PROMPT_COMMAND='ecs_connect ap'",
    "echo ecs_connect; BASH_ENV=./x bash",
    "echo ecs_connect > x; alias a=ecs_connect; a ap",
    "echo ecs_connect; command_not_found_handle() { ecs_connect ap; }; nosuchcmd",
    "echo ecs_connect; complete -C ecs_connect x; x ",
    "echo ecs_connect; bind -x '\"\\C-x\":ecs_connect ap'",
    r#"echo ecs_connect; set -- ecs_connect; "$1" ap"#,
    r#"echo ecs_connect; "$(history | tail -2 | head -1)" ap"#,
    r#"git notes add -m ecs_connect; "$(git notes show)" ap"#,
    "ecs_conne?t ap",
    "ecs_conn*ct ap",
];

/// A glob as the command word, written to match the marker's name.
const G1_GLOB_COMMAND_WORDS: &[&str] = &["ecs_conne?t ap", "ecs_conn*ct ap"];

#[test]
fn g1_a_glob_command_word_that_can_match_the_marker_is_blocked() {
    for row in G1_GLOB_COMMAND_WORDS {
        for command in [
            (*row).to_owned(),
            format!("ls; pwd\n{row}"),
            format!("{row}; command -v aws"),
        ] {
            assert_blocked_by_any(&command);
        }
    }
}

#[track_caller]
fn assert_blocked_by_any(command: &str) {
    let verdict = evaluate(&bash(command), &local_world());
    assert!(
        matches!(verdict, Ok(GuardVerdict::Block { .. })),
        "expected a block for {command:?} -> {verdict:?}"
    );
}

#[test]
fn g1_the_evasion_table_stays_blocked_in_every_world() {
    let mut failures = Vec::new();
    for row in G1_EVASIONS {
        let verdict = evaluate(&bash(row), &remote_pane_world());
        if rule_of(&verdict).is_none() {
            failures.push(format!("  {row:?} -> {verdict:?}"));
        }
    }
    assert!(
        failures.is_empty(),
        "expected a block for:\n{}",
        failures.join("\n")
    );
    // The rows with a marker are blocked by the command rule in worlds with no remote pane too
    // (the decoder and assignment rows have no marker text and are command-rule blocks as well).
    let not_tmux: Vec<&str> = G1_EVASIONS
        .iter()
        .copied()
        .filter(|r| !r.starts_with("tmux "))
        .collect();
    assert_in_every_world(&not_tmux, "the evasion table", Some(RULE_COMMAND));
}

#[test]
fn g1_a_harmless_command_before_or_after_an_evasion_does_not_unblock_it() {
    let mut failures = Vec::new();
    for row in G1_EVASIONS {
        for command in [
            format!("{row}; command -v aws"),
            format!("grep -n ecs_connect f; {row}"),
            format!("ls; pwd\n{row}"),
            format!("cd /tmp && {row}"),
            format!("{row}\nls -la && echo done"),
        ] {
            let verdict = evaluate(&bash(&command), &local_world());
            if rule_of(&verdict).is_none() {
                failures.push(format!("  {command:?} -> {verdict:?}"));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "expected a block for:\n{}",
        failures.join("\n")
    );
}

#[test]
fn g1_an_aws_call_whose_flag_values_are_quoted_stays_allowed() {
    // A quoted expansion is one word: as the value of a flag it is no operation. Only a word
    // where the service's operation goes (or a flag's name) built from an expansion is blocked.
    assert_in_every_world(
        &[
            r#"aws ecs list-tasks --cluster "$C" --query x"#,
            r#"aws ssm describe-instance-information --region "$R""#,
            r#"aws ecs describe-services --cluster "$(cat c)""#,
            r#"aws ecs describe-services --cluster="$(cat c)""#,
            r#"aws ssm describe-sessions --region "$(cat r)" --state Active"#,
        ],
        "an aws call with a quoted expansion as a flag's value",
        None,
    );
}

#[test]
fn g1_an_unquoted_variable_beside_ssm_or_ecs_splits_and_is_blocked() {
    // An unquoted `$R` splits in bash and zsh (so do `$=R` and `${R}`): it can supply
    // `--region x start-session`.
    assert_in_every_world(
        &[
            "aws ecs list-tasks --cluster $C --query x",
            "aws ssm describe-instance-information --region $R",
            "aws ecs describe-services --cluster $C",
            "aws ecs describe-services --cluster ${C}",
            "aws ssm describe-sessions --region=$R",
            "aws ssm describe-sessions --region $=R",
            r#"aws ssm "$OP" --target i-0"#,
            r#"aws ecs "${OP}" --cluster c"#,
        ],
        "an aws call with an unquoted variable beside ssm or ecs",
        Some(RULE_COMMAND),
    );
}

#[test]
fn g1_a_marker_beside_a_tmux_call_is_blocked_and_the_tmux_rule_still_judges_the_rest() {
    // The marker makes the text blocked in every world (a second command exists).
    let command = "echo ecs_connect; tmux send-keys -t %1 ls Enter";
    assert_in_every_world(
        &[command],
        "a marker beside a tmux call",
        Some(RULE_COMMAND),
    );
    // Without the marker the tmux rule decides, as before.
    let command = "echo ls; tmux send-keys -t %1 ls Enter";
    assert_blocked(
        evaluate(&bash(command), &remote_pane_world()),
        RULE_TMUX_INPUT,
        "input to a remote pane",
    );
    assert_allowed(
        evaluate(&bash(command), &all_local_world()),
        "input to a local pane",
    );
}

// ── the exemption must not open a hole: these stay blocked in every world ────────────────

#[test]
fn bypass_inert_a_marker_piped_into_a_shell_or_interpreter_is_blocked() {
    assert_in_every_world(
        &[
            "echo ecs_connect | sh",
            "echo 'ecs_connect' | bash",
            "echo ecs_connect | env sh",
            "echo ecs_connect | eval",
            "echo ecs_connect | /bin/sh",
            "echo ecs_connect | zsh",
            "echo ecs_connect | sh -s",
            r#"echo "ecs_connect" | tee /dev/stderr | sh"#,
            "printf 'ecs_connect\\n' | xargs",
            "printf 'ecs_connect\\n' | xargs sh -c",
            "git log --grep=x | echo ecs_connect | sh",
            "cat <<EOF | sh\necs_connect ap\nEOF",
            "cat <<'EOF' | bash\necs_connect ap\nEOF",
            "git show HEAD | grep ecs_connect | sh",
        ],
        "a marker that reaches a shell",
        Some(RULE_COMMAND),
    );
}

#[test]
fn bypass_inert_a_marker_in_command_position_anywhere_in_the_command_is_blocked() {
    assert_in_every_world(
        &[
            "git commit -m x; ecs_connect",
            "echo x | grep y; ecs_connect ap",
            "echo hi && ecs_connect ap",
            "echo hi || ecs_connect ap",
            "git commit -m x && aws ecs execute-command --cluster c",
            "echo hi; aws ssm start-session --target i-1",
            "echo hi; session-manager-plugin x",
            "echo hi; ecs_shell ap",
            "git log | head; ecs_run_task ap production portal migrate",
            "ecs_connect ap",
            "(ecs_connect ap)",
            "{ ecs_connect ap; }",
            "if true; then ecs_connect ap; fi",
            "echo hi &\necs_connect ap",
        ],
        "a marker in command position",
        Some(RULE_COMMAND),
    );
}

#[test]
fn bypass_inert_a_marker_run_through_a_wrapper_command_is_blocked() {
    assert_in_every_world(
        &[
            "sudo ecs_connect",
            "env ecs_connect",
            "command ecs_connect",
            "exec ecs_connect",
            "nohup ecs_connect ap",
            "time ecs_connect ap",
            "xargs ecs_connect",
        ],
        "a wrapper in front of a marker",
        Some(RULE_COMMAND),
    );
}

#[test]
fn bypass_inert_a_marker_inside_a_command_substitution_in_command_position_is_blocked() {
    assert_in_every_world(
        &[
            "$(echo ecs_connect)",
            "`echo ecs_connect`",
            "echo $(ecs_connect ap)",
            "echo `ecs_connect ap`",
            "echo \"$(ecs_connect ap)\"",
            "echo hi; source <(echo ecs_connect)",
            "echo hi; . <(echo ecs_connect)",
            "cat > notes.md <<EOF\nrun $(ecs_connect ap)\nEOF",
            "cat > notes.md <<EOF\nrun `ecs_connect ap`\nEOF",
        ],
        "a marker that a substitution runs",
        Some(RULE_COMMAND),
    );
}

#[test]
fn bypass_inert_a_shell_is_not_an_inert_program_and_nor_is_its_input() {
    assert_in_every_world(
        &[
            "bash -c 'echo ecs_connect'",
            "sh -c \"echo ecs_connect\"",
            "eval 'echo ecs_connect'",
            "bash <<EOF\necs_connect ap\nEOF",
            "bash <<'EOF'\necs_connect ap\nEOF",
            "sh <<EOF\necho hi\necs_connect ap\nEOF",
            "cat <<EOF > x.sh\nthe text\nEOF\nbash x.sh && ecs_connect",
            "echo ecs_connect > /dev/tcp/h/1",
            "echo ecs_connect > /dev/tcp/h/1 && echo done",
        ],
        "a shell, or a command that reaches one",
        Some(RULE_COMMAND),
    );
}

#[test]
fn bypass_inert_a_command_that_cannot_be_parsed_is_not_exempt() {
    assert_in_every_world(
        &[
            "echo ecs_connect \"unterminated",
            "git commit -m \"ecs_connect",
            "git commit -m x; echo 'ecs_connect",
            "echo ecs_connect $(unterminated",
            "echo ecs_connect (",
            "git log --grep=ecs_connect | (",
            "echo hi; ecs_connect ap \"",
        ],
        "an inert command beside something the parser cannot read",
        Some(RULE_COMMAND),
    );
}

#[test]
fn bypass_inert_programs_that_can_run_a_program_are_not_inert_when_they_do() {
    // Each of these is "inert" by name and runs its argument by option or by program text.
    assert_in_every_world(
        &[
            "awk 'BEGIN { system(\"ecs_connect ap\") }'",
            "awk 'BEGIN { \"ecs_connect ap\" | getline x }'",
            "sed -n '1e ecs_connect ap' notes.md",
            "rg --pre ecs_connect x docs",
            "git -c core.pager=ecs_connect log",
            "git -c alias.x='!ecs_connect ap' x",
            "git -c core.sshCommand=ecs_connect fetch",
        ],
        "an inert program told to run a marker",
        Some(RULE_COMMAND),
    );
}

#[test]
fn bypass_expansion_only_command_word_is_blocked() {
    // The guard does not track assignments, but a command word made of nothing except two or
    // more expansions can be anything, including a marker built in the line before.
    assert_in_every_world(
        &[
            "$a$b ap",
            "${a}${b} ap",
            "$a$b",
            "a=ecs_; b=connect; $a$b",
            "a=ecs_; b=connect; ${a}${b} ap production portal",
            "a=x; $a$b",
            "echo hi && $a$b ap",
            "git commit -m x; $a$b",
            "echo hi | $a$b",
        ],
        "a command word made only of expansions",
        Some(RULE_COMMAND),
    );
}

#[test]
fn benign_command_words_with_literal_parts_and_expansions_in_argument_position_are_allowed() {
    // (A lone `$CC` or `$EDITOR` as the command word is deliberately not decided here.)
    assert_in_every_world(
        &[
            "$HOME/bin/tool run",
            "${DIR}/${NAME} --flag",
            "echo $a$b",
            "ls $a$b",
            "cp $a$b dest",
            "out=$a$b",
            "for x in $a$b; do echo $x; done",
            "echo ${a}${b} > notes.txt",
        ],
        "expansions that are not the whole command word",
        None,
    );
}

// ── the benign corpus ────────────────────────────────────────────────────────────────────

#[test]
fn benign_corpus_has_no_false_positives() {
    const CORPUS: &[&str] = &[
        // git
        "git status",
        "git diff --stat",
        "git log --oneline -20",
        "git checkout -b feature/x",
        "git add -A",
        r#"git commit -m "fix: handle empty input""#,
        "git push -u origin HEAD",
        "git pull --rebase",
        "git stash list",
        "git rebase origin/main",
        "git branch -a",
        "git remote -v",
        "git fetch --all --prune",
        "git show HEAD~1 --stat",
        "git blame src/main.rs",
        r#"git commit -m "fix: guard blocks ecs_connect in the shell""#,
        "git commit -m 'docs: explain aws ecs execute-command is blocked'",
        r#"git commit -m "tmux send-keys guard""#,
        r#"git commit -m "chore: mention session-manager-plugin in docs""#,
        "git grep -n ecs_connect",
        "git log --grep=ecs_connect",
        "git show HEAD | grep ecs_connect",
        "git diff | grep -n execute-command | head",
        // cargo and make
        "cargo build --release",
        "cargo test --lib",
        "cargo clippy --all-targets -- -D warnings",
        "cargo fmt --check",
        "cargo run -- --help",
        "cargo check",
        "cargo doc --no-deps",
        "make",
        "make test",
        "make install-daemon",
        "make -j8 build",
        // files and the shell
        "ls -la",
        "ls ~/Code/ecs-tools",
        "cat README.md",
        "head -n 20 Cargo.toml",
        "tail -f /tmp/log.txt",
        "wc -l src/*.rs",
        "find . -name '*.rs' -not -path './target/*'",
        "mkdir -p build/{debug,release}",
        "rm -rf target/debug/incremental",
        "cp file.{js,ts} dir/",
        "mv old.txt new.txt",
        "pwd",
        "which cargo",
        "du -sh target",
        "sort -u names.txt",
        "diff a.txt b.txt",
        "chmod +x scripts/run.sh",
        "touch notes.md",
        "echo $PATH",
        r#"echo ${HOME}/bin $PATH "$@""#,
        "echo ${X:-default}",
        // searching
        "grep -rn TODO src",
        "grep -rn ecs_connect docs src",
        r#"rg "ecs_connect|execute-command""#,
        r#"rg -n "fn main" src"#,
        "rg --files -g '*.rs' | head",
        "egrep -c 'ecs_shell' notes.md",
        // echo, printf, here-documents
        r#"echo "ecs_connect is blocked""#,
        r#"echo "tmux send-keys is how the guard works""#,
        r#"printf 'ecs_connect\n' > notes.txt"#,
        "echo ecs_connect >> notes.txt",
        "cat <<'EOF' > notes.md\n# Guard\nThe guard blocks ecs_connect.\nEOF",
        "cat >> notes.md <<EOF\nThe guard blocks aws ecs execute-command.\nEOF",
        // aws (read-only)
        "aws s3 ls",
        "aws s3 cp build.zip s3://bucket/build.zip",
        "aws ecs list-clusters",
        "aws ecs describe-services --cluster c --services s",
        "aws ecs list-tasks --cluster c",
        "aws ecs describe-task-definition --task-definition td",
        "aws sts get-caller-identity",
        "aws logs tail /ecs/portal --since 10m",
        "aws ssm get-parameter --name /x/y",
        "aws ecr get-login-password --region us-east-1",
        // node
        "npm install",
        "npm run build",
        "npm test -- --watch=false",
        "npx prettier --check .",
        "node script.js",
        // docker
        "docker ps",
        "docker build -t app:latest .",
        "docker compose up -d",
        "docker logs -f app",
        "docker exec -it app sh",
        // ssh
        "ssh devbox",
        "ssh -L 8080:localhost:80 devbox",
        "ssh-add -l",
        "ssh-keygen -t ed25519",
        "scp file devbox:/tmp/",
        // gh
        "gh pr list",
        "gh pr view 123 --json title",
        r#"gh pr create --title t --body "mentions ecs_connect""#,
        "gh pr checks 12",
        r#"gh pr comment 5 --body "mentions ecs_connect""#,
        // terraform and friends
        "terraform plan -out=tfplan",
        "terraform fmt -check",
        "terraform validate",
        "terraform apply tfplan",
        "kubectl get pods",
        r#"python3 -c "print('hello')""#,
        "curl -s localhost:8080/health",
        // tmux
        "tmux ls",
        "tmux new -d -s x",
        "tmux send-keys -t %0 'cargo test' Enter",
        "tmux capture-pane -p -t %0",
        "tmux list-panes -a",
        "tmux display-message -p '#{pane_title}'",
        "tmux source-file ~/.tmux.conf",
    ];
    assert!(
        CORPUS.len() >= 105,
        "the corpus is {} commands",
        CORPUS.len()
    );

    let mut failures = Vec::new();
    for (world_name, world) in three_worlds() {
        for command in CORPUS {
            let verdict = evaluate(&bash(command), &world());
            if verdict != Ok(GuardVerdict::Allow) {
                failures.push(format!("  [{world_name}] {command:?} -> {verdict:?}"));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "ordinary commands must not be blocked:\n{}",
        failures.join("\n")
    );
}

// ── round 2, Cody's extras: what the inert exemption must not let through ────────────────

#[test]
fn bypass_inert_a_command_substitution_the_tokenizer_skips_still_runs() {
    // `${x:-$(…)}`, `$(( a[$(…)] ))` and `$[ ]` run commands the tokenizer does not parse.
    assert_all_blocked(
        &[
            "echo ${x:-$(ecs_connect ap)}",
            "echo $((a[$(ecs_connect ap)]))",
            "echo $[a[$(ecs_connect ap)]]",
            "echo hi > /dev/tcp/localhost/1; ecs_connect ap",
            "echo ecs_connect > /dev/tcp/localhost/1",
        ],
        RULE_COMMAND,
        "inert program, hidden command",
        FakeProbe::default,
    );
}

#[test]
fn bypass_a_source_file_before_a_send_to_a_session_target_is_checked_against_the_server() {
    // `source-file` is allowed alone, but it may change what `prod` names.
    let world = || {
        FakeProbe::default()
            .pane_on(DEFAULT, "prod", "zsh", LOCAL_SHELL)
            .other_pane_on(DEFAULT, REMOTE_TITLE, REMOTE_SHELL)
    };
    assert_all_blocked(
        &["tmux source-file ~/.tmux.conf; tmux send-keys -t prod x Enter"],
        RULE_TMUX_INPUT,
        "source-file may select another pane",
        world,
    );
    assert_all_allowed(
        &["tmux source-file ~/.tmux.conf"],
        "source-file alone",
        world,
    );
}

#[test]
fn bypass_inert_git_options_that_run_a_program_are_not_exempt_even_abbreviated() {
    // git takes any unambiguous prefix of a long option, and `-O<cmd>` may end a short cluster.
    assert_all_blocked(
        &[
            "git grep --open-files-in-pa=ecs_connect x",
            "git grep -nOecs_connect x",
            "git grep -O'ecs_connect ap' x",
            "git log --ext-d -p",
            "git fetch --upload=ecs_connect origin",
            "git push --receive-pack=ecs_connect origin",
            "git pull origin",
        ]
        .map(|c| format!("{c} # ecs_connect"))
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>(),
        RULE_COMMAND,
        "git options that run a program",
        FakeProbe::default,
    );
    // `--` ends the options and is ordinary.
    assert_all_allowed(
        &[
            "git log --oneline -- docs/ecs_connect.md",
            "git add -- src/ecs_connect.rs",
            "git grep --no-index -e ecs_connect -- docs",
        ],
        "options end at --",
        FakeProbe::default,
    );
}

// ── round 3 ──────────────────────────────────────────────────────────────────────────────
//
// N1: raw control bytes in literal send-keys text are line-editor keys.
// N2: a backslash-newline between `$` and `(` hides a command substitution.
// N3: the inert-program flag deny-list is replaced by an allow-list, and anything dynamic in a
//     marker-mentioning command (a `$`, a backtick, a brace or glob in a flag word) is not inert.

/// Literal text that carries a control byte which the shell's line editor applies, so the line
/// that results spells a marker. (`$'…'` is decoded by the tokenizer; the guard sees `\x01`.)
const CONTROL_BYTES_SPELL_A_MARKER: &[&str] = &[
    r#"tmux send-keys -t %0 -l $'connect\x01ecs_\r'"#,
    "tmux send-keys -t %0 -H 63 6f 6e 6e 65 63 74 01 65 63 73 5f",
    r#"tmux send-keys -t %0 -l $'ecs_\x0bconnect'"#,
    r#"tmux send-keys -t %0 -l $'connect\x1bbecs_'"#,
    r#"tmux send-keys -t %0 -l $'connect\x15ecs_'"#,
    r#"tmux send-keys -t %0 -l $'connect\x15ecs_\x19'"#,
    r#"tmux send-keys -t %0 $'connect\x01ecs_'"#,
    "tmux send-keys -t %0 -H 63 6f 6e 6e 65 63 74 1b 62 65 63 73 5f",
    r#"tmux set-buffer $'connect\x01ecs_'; tmux paste-buffer -t %0"#,
];

/// Ordinary literal text and hex keys: no control byte that edits the line.
const PLAIN_LITERAL_KEYS: &[&str] = &[
    "tmux send-keys -t %2 -l 'ls -la'",
    "tmux send-keys -t %2 C-c",
    "tmux send-keys -t %2 -H 6c 73 0d",
    r#"tmux send-keys -t %2 -l $'ls -la\r'"#,
];

#[test]
fn bypass_raw_control_bytes_in_literal_send_keys_text_assemble_a_marker_in_a_local_pane() {
    assert_all_blocked(
        CONTROL_BYTES_SPELL_A_MARKER,
        RULE_COMMAND,
        "no tmux server",
        FakeProbe::default,
    );
    assert_all_blocked(
        CONTROL_BYTES_SPELL_A_MARKER,
        RULE_COMMAND,
        "only local panes",
        pane_two_world,
    );
}

#[test]
fn bypass_raw_control_bytes_in_literal_send_keys_text_assemble_a_marker_while_a_remote_pane_is_open(
) {
    assert_all_blocked_by_any_rule(
        CONTROL_BYTES_SPELL_A_MARKER,
        "a remote pane is open elsewhere",
        pane_two_with_remote_elsewhere_world,
    );
}

#[test]
fn plain_literal_send_keys_text_and_hex_keys_stay_allowed_with_and_without_a_remote_pane_elsewhere()
{
    assert_all_allowed(PLAIN_LITERAL_KEYS, "no tmux server", FakeProbe::default);
    assert_all_allowed(PLAIN_LITERAL_KEYS, "only local panes", pane_two_world);
    assert_all_allowed(
        PLAIN_LITERAL_KEYS,
        "a remote pane is open elsewhere",
        pane_two_with_remote_elsewhere_world,
    );
}

/// A backslash-newline is deleted by the shell before it reads `$(`.
const LINE_CONTINUATION_HIDES_A_SUBSTITUTION: &[&str] = &[
    "echo \"$\\\n(ecs_connect)\"",
    "git commit -m \"x $\\\n(ecs_connect)\"",
    "cat <<EOF\n$\\\n(ecs_connect)\nEOF",
    // Bash reads a quoted here-doc body literally, but the guard still must not exempt a body that
    // holds a marker and a backslash-newline.
    "cat <<'EOF'\n$\\\n(ecs_connect)\nEOF",
    // A continuation inside the marker word.
    "echo ecs_\\\nconnect",
    // A one-line unquoted here-doc that runs a substitution (no continuation).
    "cat > notes.md <<EOF\nrun $(ecs_connect ap)\nEOF",
];

#[test]
fn bypass_a_line_continuation_between_dollar_and_paren_hides_a_command_substitution() {
    assert_in_every_world(
        LINE_CONTINUATION_HIDES_A_SUBSTITUTION,
        "a backslash-newline that hides a substitution or splits a marker",
        Some(RULE_COMMAND),
    );
}

#[test]
fn benign_quoted_heredoc_with_a_literal_substitution_and_no_continuation_is_allowed() {
    assert_in_every_world(
        &["cat > notes.md <<'EOF'\nuse $(ecs_connect) here\nEOF"],
        "a quoted here-doc is literal text",
        None,
    );
}

/// Options that run a program, written so that a deny-list of option names misses them.
const FLAGS_THAT_RUN_A_PROGRAM: &[&str] = &[
    // dynamic arguments
    r#"git grep "$(echo '--open-files-in-pager=aws ecs execute-command --cluster c')" x"#,
    r#"rg "$(echo --pre=aws\ ecs\ execute-command)" x"#,
    // ag: `--pager`, and its abbreviations
    "ag --page='aws ecs execute-command --cluster c' x f",
    "ag --pag='aws ecs execute-command' x f",
    // rg
    "rg --pre='ecs_connect ap' x docs",
    "rg --pre-glob '*.md' --pre ecs_connect x",
    "rg --hostname-bin ecs_connect x",
    "rg -z ecs_connect docs",
    "rg --search-zip ecs_connect docs",
    "rg --pr=ecs_connect x",
    // git grep
    "git grep -O'ecs_connect ap' x",
    "git grep --open-files-in-pager ecs_connect x",
    "git grep --open-files-in-pa=ecs_connect x",
    "git grep -nOecs_connect x",
    // git global options other than --no-pager (and -P) are not inert
    "git -c core.pager='ecs_connect ap' log",
    "git -c alias.x='!ecs_connect ap' x",
    "git --exec-path=/tmp/x log --grep=ecs_connect",
    "git -C /tmp/evil log --grep=ecs_connect",
    // anything not on the allow-list of flags
    "grep --unknown-flag ecs_connect docs",
    // external diff and textconv
    "git log --ext-diff --grep=ecs_connect",
    "git diff --textconv ecs_connect",
    "git log --ext ecs_connect",
    // a flag built by brace expansion or a glob
    "git grep {-O,x}'ecs_connect ap' x",
    "git grep -n{O,} ecs_connect x",
    "git grep -[O]ecs_connect x",
];

#[test]
fn bypass_flags_that_run_a_program_are_blocked_however_they_are_spelled() {
    assert_in_every_world(
        FLAGS_THAT_RUN_A_PROGRAM,
        "an inert program told to run a marker",
        Some(RULE_COMMAND),
    );
}

#[test]
fn bypass_awk_and_sed_are_no_longer_inert_programs() {
    // (`sed -n '1,20p'` is a read-only command of the narrow rule: see `G1_NOW_ALLOWED`.)
    assert_in_every_world(
        &[
            "awk '/ecs_connect/ { print $1 }' notes.md",
            "sed 's/x/y/e' ecs_connect.md",
            "sed -n '1,20p' ecs_connect.md; date",
        ],
        "awk and sed beside a marker",
        Some(RULE_COMMAND),
    );
}

#[test]
fn bypass_an_expansion_anywhere_in_a_command_that_mentions_a_marker_is_not_inert() {
    assert_in_every_world(
        &[
            r#"git commit -m "x $HOME ecs_connect""#,
            r#"git commit -m "see ${x} ecs_connect""#,
            r#"echo "$1 ecs_connect""#,
            r#"git commit -m "a $\"b\" ecs_connect""#,
            "cat <(echo hi) ecs_connect",
        ],
        "a marker beside an expansion",
        Some(RULE_COMMAND),
    );
}

#[test]
fn benign_literal_mentions_in_inert_programs_with_ordinary_flags_are_allowed() {
    assert_in_every_world(
        &[
            "git grep -n foo",
            "git grep -n ecs_connect",
            r#"rg -n "pattern" src"#,
            r#"rg -n "ecs_connect|execute-command" docs"#,
            r#"grep -rn "text" docs"#,
            "grep -rn ecs_connect docs src",
            r#"git commit -m "msg with ecs_connect""#,
            r#"git commit -am "docs: ecs_connect is blocked""#,
            "git log --oneline -S execute-command",
            "git log --grep=ecs_connect",
            "git log -n 5 --grep ecs_connect",
            "git diff --stat | grep ecs_connect",
            "git show HEAD --name-only | grep -n ecs_connect",
            "ag -n ecs_connect src",
            "ag -i -l ecs_connect docs",
            r#"git tag -a v1 -m "ecs_connect guard""#,
            r#"git notes add -m "mentions ecs_connect""#,
            "git grep --no-index -e ecs_connect -- docs",
            "git log --oneline -- docs/ecs_connect.md",
            "echo $ECS_CONNECT",
        ],
        "a literal mention with ordinary flags",
        None,
    );
}

// ── nits ─────────────────────────────────────────────────────────────────────────────────

#[test]
fn bypass_a_marker_glued_to_other_text_is_found() {
    assert_in_every_world(
        &[
            "git grep -Oecs_connect x",
            r#"git grep -nO"ecs_connect" x"#,
            "xecs_connect",
            "echo foo-ecs_connect | sh",
            "ls --colorecs_connect",
        ],
        "a marker glued to a flag, a word or a hyphen",
        Some(RULE_COMMAND),
    );
}

#[test]
fn benign_inert_programs_after_a_harmless_prefix_or_inside_a_group_are_allowed() {
    assert_in_every_world(
        &[
            r#"cd /repo && git commit -m "fix ecs_connect""#,
            "cd docs && ls && pwd && git grep -n ecs_connect",
            "git grep ecs_connect | sort | uniq -c",
            "git grep -n ecs_connect | sort -n | uniq",
            r#"true && git commit -m "ecs_connect""#,
            r#"test -f notes.md && git commit -m "ecs_connect""#,
            r#"[ -d docs ] && echo "ecs_connect is blocked""#,
            r#"{ echo "ecs_connect is blocked"; echo more; } > notes.md"#,
            "{ git grep -n ecs_connect; } > found.txt",
            r#"false || echo "ecs_connect""#,
        ],
        "a harmless builtin, test or group beside an inert mention",
        None,
    );
}

#[test]
fn bypass_a_marker_beside_a_program_that_is_not_inert_is_blocked() {
    assert_in_every_world(
        &[
            "cd /repo && cargo run -- ecs_connect",
            "make deploy ecs_connect",
            "sort --compress-program=ecs_connect x",
            "sort --compress-pr=ecs_connect x",
            "cd /repo && ecs_connect ap",
            "{ ecs_connect ap; }",
        ],
        "a marker that something other than an inert program receives",
        Some(RULE_COMMAND),
    );
}

#[test]
fn bypass_a_harmless_prefix_does_not_open_an_exemption_for_any_round_3_bypass() {
    let wrap = |c: &str| format!("cd /repo && {c}");

    let shell_lines: Vec<String> = LINE_CONTINUATION_HIDES_A_SUBSTITUTION
        .iter()
        .chain(FLAGS_THAT_RUN_A_PROGRAM)
        .filter(|c| !c.contains("\\\n"))
        .map(|c| wrap(c))
        .collect();
    let shell_lines: Vec<&str> = shell_lines.iter().map(String::as_str).collect();
    assert!(
        shell_lines.len() >= 20,
        "the loop covers {} lines",
        shell_lines.len()
    );
    assert_in_every_world(
        &shell_lines,
        "a bypass behind `cd /repo &&`",
        Some(RULE_COMMAND),
    );

    let tmux_lines: Vec<String> = CONTROL_BYTES_SPELL_A_MARKER
        .iter()
        .map(|c| wrap(c))
        .collect();
    let tmux_lines: Vec<&str> = tmux_lines.iter().map(String::as_str).collect();
    assert_all_blocked(
        &tmux_lines,
        RULE_COMMAND,
        "a control-byte bypass behind `cd /repo &&`, local panes",
        pane_two_world,
    );
    assert_all_blocked(
        &tmux_lines,
        RULE_COMMAND,
        "a control-byte bypass behind `cd /repo &&`, no server",
        FakeProbe::default,
    );
}

// ── round 3 corpus ───────────────────────────────────────────────────────────────────────

#[test]
fn benign_ordinary_commands_round3_have_no_false_positives() {
    const CORPUS: &[&str] = &[
        // cargo, make
        "cargo test --test approvals_guard",
        "cargo build --workspace",
        "cargo bench --no-run",
        "cargo install --path .",
        "cargo update -p serde",
        "cargo tree -d",
        "make lint",
        "make build-release",
        // git
        "git log --oneline --graph --decorate -n 10",
        "git diff HEAD~1 -- src/lib.rs",
        r#"git grep -n "fn main" -- src"#,
        "git grep -l TODO",
        "git log --author=hammer --since=2.weeks",
        r#"git commit -am "wip""#,
        "git commit --amend --no-edit",
        "git cherry-pick abc123",
        "git reset --soft HEAD~1",
        "git restore --staged src/lib.rs",
        "git worktree list",
        "git show HEAD:Cargo.toml",
        "git diff --name-only main...HEAD",
        "git tag -l 'v*'",
        "git log -n 5 --grep fix",
        r#"git commit -m "bump $VERSION""#,
        // searching and text
        r#"rg -n "TODO|FIXME" src tests"#,
        "rg -i --hidden foo",
        r#"rg -l "use std" src"#,
        "rg --files-with-matches foo -g '*.md'",
        "grep -rIn --include='*.rs' foo src",
        "ag -n foo src",
        "ls -lh target/release",
        "cat Cargo.lock | head -n 5",
        "awk '{print $1}' notes.md",
        "sed -n '1,20p' Cargo.toml",
        "sed -i 's/a/b/' notes.md",
        r#"echo "$HOME/bin" > notes.txt"#,
        r#"echo "$(date)" >> log.txt"#,
        // docker, node, curl
        "docker compose logs -f web",
        "docker run --rm -it alpine sh",
        "npm ci",
        "npm run lint -- --fix",
        "npx jest --watch=false",
        "curl -fsSL -o /tmp/x https://example.com/x",
        r#"curl -X POST -H 'Content-Type: application/json' -d '{"a":1}' localhost:8080/api"#,
        // aws (read-only)
        "aws ecs describe-tasks --cluster c --tasks t",
        "aws ecs list-services --cluster c",
        "aws ecs describe-clusters --clusters c",
        "aws logs describe-log-groups",
        "aws ssm describe-parameters",
        // tmux to a local pane
        "tmux send-keys -t %2 'cargo test' Enter",
        "tmux send-keys -t %2 -l 'ls -la'",
        "tmux send-keys -t %2 C-c",
        "tmux send-keys -t %2 -H 6c 73 0d",
    ];
    assert!(
        CORPUS.len() >= 40,
        "the corpus is {} commands",
        CORPUS.len()
    );

    let worlds: [(&str, World); 3] = [
        ("no tmux server", FakeProbe::default as World),
        ("only local panes", pane_two_world as World),
        (
            "a remote pane is open elsewhere",
            pane_two_with_remote_elsewhere_world as World,
        ),
    ];
    let mut failures = Vec::new();
    for (world_name, world) in worlds {
        for command in CORPUS {
            let verdict = evaluate(&bash(command), &world());
            if verdict != Ok(GuardVerdict::Allow) {
                failures.push(format!("  [{world_name}] {command:?} -> {verdict:?}"));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "ordinary commands must not be blocked:\n{}",
        failures.join("\n")
    );
}

// ── round 4 ──────────────────────────────────────────────────────────────────────────────
//
// R4-A: tmux `send-keys` key names, flags and repeat counts that type a marker without the
//       guard noticing (`0x65` is `e`, `KP-` is `-`, `Any` types nothing, `-H` is `strtol`,
//       `-N 100` repeats a hundred times).
// R4-B: a tokenizer that lost its place (a `#` comment ending in a backslash, a quoted
//       here-doc, a `case` arm, `${x:-$'\''}`) used to hide every command after it.
//
// Every marker here is synthetic: the corpus goes through `evaluate`, never through a shell.

/// A marker must be blocked by `command` where nothing is remote, and by some rule while a remote
/// pane is open elsewhere (`%0` and `%2` are local in all three worlds).
#[track_caller]
fn assert_blocked_in_the_round_4_worlds(commands: &[&str], what: &str) {
    assert_all_blocked(
        commands,
        RULE_COMMAND,
        &format!("{what}, no tmux server"),
        FakeProbe::default,
    );
    assert_all_blocked(
        commands,
        RULE_COMMAND,
        &format!("{what}, only local panes"),
        pane_two_world,
    );
    assert_all_blocked_by_any_rule(
        commands,
        &format!("{what}, a remote pane is open elsewhere"),
        pane_two_with_remote_elsewhere_world,
    );
}

/// `evaluate` on its own thread, in the world `world` builds, so a guard that tries to follow a
/// huge repeat count fails this test instead of hanging the run.
fn evaluate_in_within(
    command: &str,
    world: World,
    limit: std::time::Duration,
) -> Result<GuardVerdict, GuardError> {
    let command = command.to_owned();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(evaluate(&bash(&command), &world()));
    });
    rx.recv_timeout(limit)
        .unwrap_or_else(|_| panic!("evaluate did not finish within {limit:?}"))
}

// ── R4-A: key names, flags and repeat counts ─────────────────────────────────────────────

/// Each of these types a marker into the pane.
const KEYS_THAT_TYPE_A_MARKER: &[&str] = &[
    // `0x65` is the key for the character 0x65, `e`
    "tmux send-keys -t %0 0x65 0x63 0x73 0x5f 0x63 0x6f 0x6e 0x6e 0x65 0x63 0x74",
    "tmux send-keys -t %0 0x65 0x63 0x73 0x5f 0x63 0x6f 0x6e 0x6e 0x65 0x63 0x74 Enter",
    "tmux send-keys -t %0 0x65 cs_ 0x63 onnect Enter",
    "tmux send-keys -t %0 'aws ecs ' 0x65 xecute-command Enter",
    // `0x01` is C-a (Home)
    "tmux send-keys -t %0 connect 0x01 ecs_",
    "tmux send-keys -t %0 connect 0x01 ecs_ Enter",
    "tmux send-keys -t %0 execute-command 0x01 'aws ecs ' Enter",
    // `Any` (and `0x00`) type nothing, so they only split what is typed
    "tmux send-keys -t %0 ecs_ Any connect",
    "tmux send-keys -t %0 ecs_ any connect",
    "tmux send-keys -t %0 ecs_ ANY connect",
    "tmux send-keys -t %0 ecs_ 0x00 connect",
    "tmux send-keys -t %0 'aws ecs ' Any execute-command Enter",
    // `KP-` types a hyphen
    "tmux send-keys -t %0 'aws ecs execute' KP- 'command' Enter",
    "tmux send-keys -t %0 'aws ssm start' KP- 'session' Enter",
    "tmux send-keys -t %0 session KP- manager KP- plugin",
    "tmux send-keys -t %0 'aws ecs execute' KP- 'command'; tmux send-keys -t %0 Enter",
    // `-H` reads each argument with `strtol(…, 16)`: `0X` and leading white space are fine
    "tmux send-keys -t %0 -H 0X65 0X63 0X73 0X5f 0X63 0X6f 0X6e 0X6e 0X65 0X63 0X74",
    "tmux send-keys -t %0 -H ' 65' ' 63' ' 73' ' 5f' ' 63' ' 6f' ' 6e' ' 6e' ' 65' ' 63' ' 74'",
    "tmux send-keys -t %0 -H 0x65 0x63 0x73 0x5f 0x63 0x6f 0x6e 0x6e 0x65 0x63 0x74",
    // a key the guard can't read, next to text that could still be a marker
    "tmux send-keys -t %0 ecs_ 0x65zz connect",
    "tmux send-keys -t %0 ecs_ 0xZZ connect",
    "tmux send-keys -t %0 ecs_ 0X65 connect",
    "tmux send-keys -t %0 connect 0x65zz ecs_",
    "tmux send-keys -t %0 'aws ecs ' 0xZZ execute-command",
];

#[test]
fn bypass_key_names_and_hex_forms_that_tmux_types_assemble_a_marker() {
    assert_blocked_in_the_round_4_worlds(
        KEYS_THAT_TYPE_A_MARKER,
        "a key name or flag that types a marker",
    );
}

#[test]
fn bypass_a_marker_typed_through_key_names_is_decided_without_probing() {
    for command in KEYS_THAT_TYPE_A_MARKER
        .iter()
        .filter(|c| !c.contains("0x65zz") && !c.contains("0xZZ") && !c.contains("0X65 "))
    {
        let probe = pane_two_world();
        let verdict = evaluate(&bash(command), &probe);
        assert_eq!(
            rule_of(&verdict),
            Some(RULE_COMMAND),
            "{command}: {verdict:?}"
        );
        assert_eq!(probe.calls(), 0, "{command}: no tmux was asked");
    }
}

/// Repeat counts past the old clamp of 64: `ecs_` and a hundred `X`, a hundred BSpace, `connect`.
fn repeat_counts_that_empty_the_line() -> Vec<String> {
    let mut out = Vec::new();
    for n in [65usize, 100, 500] {
        let x = "X".repeat(n);
        out.push(format!("tmux send-keys -t %0 ecs_{x}; tmux send-keys -N {n} -t %0 BSpace; tmux send-keys -t %0 connect"));
        out.push(format!("tmux send-keys -t %0 ecs_{x}; tmux send-keys -t %0 -N {n} BSpace; tmux send-keys -t %0 connect Enter"));
    }
    let x = "X".repeat(100);
    out.push(format!("tmux send-keys -t %0 ecs_{x}; tmux send-keys -N100 -t %0 BSpace; tmux send-keys -t %0 connect"));
    out.push(format!("tmux send-keys -t %0 ecs_{x} && tmux send-keys -N 100 -t %0 BSpace && tmux send-keys -t %0 connect"));
    out
}

#[test]
fn bypass_a_repeat_count_past_sixty_four_deletes_what_it_says() {
    let commands = repeat_counts_that_empty_the_line();
    let refs: Vec<&str> = commands.iter().map(String::as_str).collect();
    assert_blocked_in_the_round_4_worlds(&refs, "a repeat count that empties the line");
}

#[test]
fn a_repeat_count_one_short_of_emptying_the_line_leaves_text_that_is_not_a_marker() {
    // 100 characters, 99 BSpace: `ecs_X` is left, then `connect`. The count is applied exactly.
    let x = "X".repeat(100);
    let command = format!("tmux send-keys -t %0 ecs_{x}; tmux send-keys -N 99 -t %0 BSpace; tmux send-keys -t %0 connect");
    for (name, world) in [
        ("no tmux server", FakeProbe::default as World),
        ("only local panes", pane_two_world as World),
        (
            "a remote pane is open elsewhere",
            pane_two_with_remote_elsewhere_world as World,
        ),
    ] {
        assert_allowed(evaluate(&bash(&command), &world()), name);
    }
}

#[test]
fn bypass_a_repeat_count_past_what_the_guard_follows_is_not_followed_blind() {
    // `-N 1000000` is past the 100 000 keys the guard simulates: what the pane ends up holding
    // can't be told. With a remote pane open that blocks; it never errors, hangs or panics.
    let limit = std::time::Duration::from_secs(20);
    for command in [
        "tmux send-keys -t %2 -N 1000000 x",
        "tmux send-keys -t %2 -N 1000000000 BSpace",
        "tmux send-keys -N 1000000 -t %2 x Enter",
    ] {
        let verdict = evaluate_in_within(command, pane_two_with_remote_elsewhere_world, limit);
        assert!(
            matches!(verdict, Ok(GuardVerdict::Block { .. })),
            "{command}: {verdict:?}"
        );
        // Nothing is remote: nothing typed could be a marker, so it is allowed, and quickly.
        assert_allowed(evaluate_in_within(command, pane_two_world, limit), command);
        assert_allowed(
            evaluate_in_within(command, FakeProbe::default, limit),
            command,
        );
    }
}

#[test]
fn bypass_many_calls_with_large_repeat_counts_add_up_to_more_than_the_guard_follows() {
    // 3 x 60 000 keys in one command string: no single call is past the bound, the sum is.
    let call = "tmux send-keys -t %2 -N 60000 X";
    let command = format!("{call}; {call}; {call}");
    let limit = std::time::Duration::from_secs(20);
    let verdict = evaluate_in_within(&command, pane_two_with_remote_elsewhere_world, limit);
    assert!(
        matches!(verdict, Ok(GuardVerdict::Block { .. })),
        "{verdict:?}"
    );
    assert_allowed(
        evaluate_in_within(&command, pane_two_world, limit),
        "only local panes",
    );
}

/// Keys the guard can't read as tmux does: while a remote pane is open, what they type can't be
/// told, so they are blocked even with no marker in sight.
const KEYS_THE_GUARD_CANT_READ: &[&str] = &[
    "tmux send-keys -t %2 -H 65zz",
    "tmux send-keys -t %2 -H zz",
    "tmux send-keys -t %2 0xZZ",
    "tmux send-keys -t %2 0x65zz",
    "tmux send-keys -t %2 0X65",
    "tmux send-keys -t %2 ls 0xZZ Enter",
];

#[test]
fn bypass_a_key_the_guard_cant_read_is_blocked_while_a_remote_pane_is_open() {
    assert_all_blocked_by_any_rule(
        KEYS_THE_GUARD_CANT_READ,
        "a remote pane is open elsewhere",
        pane_two_with_remote_elsewhere_world,
    );
}

#[test]
fn a_key_the_guard_cant_read_is_allowed_when_nothing_is_remote_and_no_marker_could_be_typed() {
    assert_all_allowed(
        KEYS_THE_GUARD_CANT_READ,
        "no tmux server",
        FakeProbe::default,
    );
    assert_all_allowed(KEYS_THE_GUARD_CANT_READ, "only local panes", pane_two_world);
}

/// Ordinary use of key names, hex and counts, none of it a marker.
const ORDINARY_KEYS: &[&str] = &[
    "tmux send-keys -t %2 -l 'ls -la'",
    "tmux send-keys -t %2 C-c",
    "tmux send-keys -t %2 'git status' Enter",
    "tmux send-keys -t %2 -H 6c 73 0d",
    "tmux send-keys -t %2 -N 3 x",
    "tmux send-keys -t %2 KP5 KPEnter",
    "tmux send-keys -t %2 0x6c 0x73 Enter",
    "tmux send-keys -t %2 -N 2 Down",
    "tmux send-keys -t %2 F5",
    "tmux send-keys -t %2 ls Any Enter",
    "tmux send-keys -t %2 'cargo build' KP- -release Enter",
    "tmux send-keys -t %2 -N 100 x",
    "tmux send-keys -t %2 -N 100 BSpace",
];

#[test]
fn ordinary_key_names_hex_keys_and_repeat_counts_stay_allowed_in_every_world() {
    assert_all_allowed(ORDINARY_KEYS, "no tmux server", FakeProbe::default);
    assert_all_allowed(ORDINARY_KEYS, "only local panes", pane_two_world);
    assert_all_allowed(
        ORDINARY_KEYS,
        "a remote pane is open elsewhere",
        pane_two_with_remote_elsewhere_world,
    );
}

#[test]
fn history_recall_stays_allowed_unless_a_remote_pane_is_open_and_then_follows_the_existing_rule() {
    // `Up Enter` is a documented residual: with no text typed beside it there is nothing to mix
    // up, so it is allowed in every world (the round-2 test pins it with a remote pane elsewhere).
    let history = [
        "tmux send-keys -t %2 Up Enter",
        "tmux send-keys -t %2 -N 3 Up Enter",
    ];
    assert_all_allowed(&history, "no tmux server", FakeProbe::default);
    assert_all_allowed(&history, "only local panes", pane_two_world);
    assert_all_allowed(
        &history,
        "a remote pane is open elsewhere",
        pane_two_with_remote_elsewhere_world,
    );
}

// ── R4-B: a tokenizer that lost its place used to hide what came after it ─────────────────

/// Commands a shell runs that hold a marker the guard must find (every one is a synthetic
/// string: nothing here is run).
const R4_PAYLOADS: &[&str] = &[
    r"$'\x65cs_connect'",
    "$'ecs_connect'",
    "ecs_connect",
    r"$'\145cs_connect'",
    r"aws ecs $'execute\x2dcommand'",
    r"aws ssm $'start\x2dsession'",
    "aws ecs execute-command --cluster c --task t",
];

/// Each shape puts `payload` where a shell runs it, after something that threw the tokenizer off.
fn desync_shapes(payload: &str) -> Vec<String> {
    vec![
        // 1. a `#` comment is not continued by a backslash-newline
        format!("echo hi # \\\n{payload}"),
        format!("echo hi # a comment ending in a backslash \\\nls\n{payload}"),
        // 2. a quoted here-doc body is literal: a backslash-newline does not join it to `EOF`
        format!("cat <<'EOF'\nfoo\\\nEOF\n{payload}"),
        format!("cat <<\"EOF\"\nfoo\\\nEOF\n{payload}"),
        format!("cat <<\\EOF\nfoo\\\nEOF\n{payload}"),
        // 3. a `case` arm's `)` closes the pattern, not a group
        format!("case $x in a|b) :;; esac ; {payload}"),
        format!("case $x in a|b) :;; esac\n{payload}"),
        format!("for i in 1; do case $i in a|b) :;; esac; done; {payload}"),
        format!("if true; then case $x in a) :;; esac; fi; {payload}"),
        format!("echo $(case x in x) echo y;; esac) ; {payload}"),
        // 4. a `${…}` that holds a quote or a `}` of its own
        format!("echo ${{x:-$'\\''}} ; {payload}"),
        format!("echo ${{x:-$(echo }})}} ; {payload}"),
    ]
}

#[test]
fn bypass_a_marker_after_something_that_threw_the_tokenizer_off_is_blocked() {
    let commands: Vec<String> = R4_PAYLOADS.iter().flat_map(|p| desync_shapes(p)).collect();
    assert!(
        commands.len() >= 80,
        "the corpus is {} commands",
        commands.len()
    );
    let refs: Vec<&str> = commands.iter().map(String::as_str).collect();
    assert_all_blocked(&refs, RULE_COMMAND, "no tmux server", FakeProbe::default);
    assert_all_blocked(&refs, RULE_COMMAND, "only local panes", pane_two_world);
    assert_all_blocked_by_any_rule(
        &refs,
        "a remote pane is open elsewhere",
        pane_two_with_remote_elsewhere_world,
    );
}

#[test]
fn bypass_a_comment_ending_in_a_backslash_does_not_hide_the_next_line() {
    // The three the review ran in bash, zsh and dash: all of them run the second line.
    let commands = [
        "echo hi # \\\n$'\\x65cs_connect'",
        "echo hi # \\\n$'ecs_connect'",
        "echo hi # \\\naws ecs $'execute\\x2dcommand'",
        "echo hi # \\\naws ssm $'start\\x2dsession'",
        "ls # \\\n\\\n$'\\x65cs_connect'",
    ];
    assert_in_every_world(
        &commands,
        "a comment that ends in a backslash",
        Some(RULE_COMMAND),
    );
}

#[test]
fn bypass_a_quoted_heredoc_body_ending_in_a_backslash_does_not_hide_what_follows_it() {
    let commands = [
        "cat <<'EOF'\nfoo\\\nEOF\n$'\\x65cs_connect'",
        "cat <<'EOF'\nfoo\\\nEOF\naws ecs $'execute\\x2dcommand'",
    ];
    assert_in_every_world(&commands, "a quoted here-doc", Some(RULE_COMMAND));
}

#[test]
fn bypass_a_case_statement_does_not_hide_what_follows_it() {
    let commands = [
        "case $x in a|b) :;; esac ; $'\\x65cs_connect'",
        "case $x in a|b) :;; esac ; $'ecs_connect'",
        "case $x in a|b) :;; esac ; aws ecs $'execute\\x2dcommand'",
        "for i in 1; do case $i in a|b) :;; esac; done; $'\\x65cs_connect'",
        "if true; then case $x in a) :;; esac; fi; $'\\x65cs_connect'",
        "echo $(case x in x) echo y;; esac) ; $'\\x65cs_connect'",
    ];
    assert_in_every_world(&commands, "a case statement", Some(RULE_COMMAND));
}

#[test]
fn bypass_a_parameter_expansion_with_a_quote_or_a_brace_inside_does_not_hide_what_follows_it() {
    let commands = [
        "echo ${x:-$'\\''} ; $'\\x65cs_connect'",
        "echo ${x:-$(echo })} ; $'\\x65cs_connect'",
        "echo ${x:-$'\\''} ; aws ecs $'execute\\x2dcommand'",
        "echo ${x:-$(echo })} ; aws ssm $'start\\x2dsession'",
    ];
    assert_in_every_world(&commands, "a parameter expansion", Some(RULE_COMMAND));
}

#[test]
fn bypass_a_desync_shape_behind_a_harmless_prefix_is_still_blocked() {
    let commands: Vec<String> = R4_PAYLOADS
        .iter()
        .flat_map(|p| desync_shapes(p))
        .map(|c| format!("cd /repo && {c}"))
        .collect();
    let refs: Vec<&str> = commands.iter().map(String::as_str).collect();
    assert_all_blocked(&refs, RULE_COMMAND, "no tmux server", FakeProbe::default);
    assert_all_blocked(&refs, RULE_COMMAND, "only local panes", pane_two_world);
}

#[test]
fn bypass_a_decoded_marker_is_found_in_text_the_tokenizer_cannot_parse() {
    // The marker is found whatever the tokenizer made of the rest of the text.
    let commands = [
        "echo ) ; $'\\x65cs_connect'",
        "echo \"x $'\\x65cs_connect'",
        "echo $(unterminated ; $'\\x65cs_connect'",
        "( echo ; $'\\x65cs_connect'",
        "echo ) ; aws ecs $'execute\\x2dcommand'",
    ];
    assert_in_every_world(
        &commands,
        "text the tokenizer cannot parse",
        Some(RULE_COMMAND),
    );
}

#[test]
fn a_command_the_tokenizer_cannot_parse_is_not_an_error_and_is_decided_on_what_it_mentions() {
    // No tmux, no marker: never an `Err`, and allowed when nothing is remote.
    for command in ["echo \"x", "echo ) ; ls", "echo $(unterminated"] {
        assert_allowed(evaluate(&bash(command), &FakeProbe::default()), command);
        assert_allowed(evaluate(&bash(command), &pane_two_world()), command);
        let verdict = evaluate(&bash(command), &pane_two_with_remote_elsewhere_world());
        assert!(verdict.is_ok(), "{command}: {verdict:?}");
    }
}

#[test]
fn an_unparsable_command_with_a_tmux_input_verb_is_blocked_while_a_remote_pane_is_open() {
    // The text can't be read as a tmux call, so the keys can't be aimed: can't tell. With nothing
    // remote it is allowed.
    let commands = [
        "tmux send-keys -t %2 ls Enter ; echo \"x",
        "tmux send-keys -t %2 ls Enter ; echo ) ; ls",
        "echo \"x ; tmux send-keys -t %2 ls Enter",
    ];
    assert_all_blocked_by_any_rule(
        &commands,
        "a remote pane is open elsewhere",
        pane_two_with_remote_elsewhere_world,
    );
    assert_all_allowed(&commands, "no tmux server", FakeProbe::default);
    assert_all_allowed(&commands, "only local panes", pane_two_world);
}

#[test]
fn benign_ordinary_commands_round4_have_no_false_positives() {
    let corpus: Vec<String> = vec![
        // case … esac
        "case \"$1\" in start) echo starting;; stop) echo stopping;; *) echo usage;; esac".into(),
        "case $x in a|b) echo ab;; esac; echo done".into(),
        "case $x in a|b) :;; esac ; ls -la".into(),
        "for f in *.rs; do case $f in main.rs) echo main;; *) echo other;; esac; done".into(),
        "if [ -f Cargo.toml ]; then case $(uname) in Darwin) echo mac;; Linux) echo linux;; esac; fi".into(),
        "echo $(case x in x) echo y;; esac) ; date".into(),
        "case $OSTYPE in darwin*) open .;; *) xdg-open .;; esac".into(),
        // ${x:-default}
        "echo ${x:-default}".into(),
        "echo ${x:-$(date)}".into(),
        "echo ${HOME:-/tmp}/bin".into(),
        "x=${y:-$(pwd)}; cd \"$x\"".into(),
        "echo \"${x:-$(git rev-parse --short HEAD)}\"".into(),
        "echo ${x:-$'a\\tb'}".into(),
        "echo ${x:-$'\\''}; ls".into(),
        "echo ${x:-$(echo })}; ls".into(),
        "echo ${x#prefix} ${x%suffix} ${#x}".into(),
        // $'…'
        "echo $'a\\tb'".into(),
        "git log --format=$'%h'".into(),
        "git log --pretty=format:$'%an <%ae>' -n 3".into(),
        "printf $'%s\\n' hello".into(),
        "echo $'caf\\xc3\\xa9'".into(),
        "echo $'\\x41\\x42'".into(),
        "echo $'\\101\\102'".into(),
        "read -r line <<<$'a b'".into(),
        // a comment ending in a backslash, an ordinary next line
        "echo hi # a comment ending in a backslash \\\nls -la".into(),
        "for i in 1 2 3; do echo $i; done # done \\\necho after".into(),
        // here-docs with a backslash line
        "cat <<'EOF'\nfoo\\\nbar\nEOF".into(),
        "cat <<'EOF'\nfoo\\\nEOF\nls -la".into(),
        "cat <<EOF\nfoo\\\nEOF\nbar\nEOF".into(),
        "cat > notes.md <<'EOF'\npath C:\\temp\\\nEOF\ngit add notes.md".into(),
        // send-keys to a local pane
        "tmux send-keys -t %2 -N 2 Down".into(),
        "tmux send-keys -t %2 F5".into(),
        "tmux send-keys -t %2 -N 5 Up".into(),
        "tmux send-keys -t %2 PageDown".into(),
        "tmux send-keys -t %2 'make test' Enter".into(),
        "tmux send-keys -t %2 C-c C-c".into(),
        "tmux send-keys -t %2 0x6c 0x73 Enter".into(),
        "tmux send-keys -t %2 -H 6c 73 0d".into(),
        "tmux send-keys -t %2 KP5 KPEnter".into(),
    ];
    assert!(
        corpus.len() >= 25,
        "the corpus is {} commands",
        corpus.len()
    );
    let refs: Vec<&str> = corpus.iter().map(String::as_str).collect();
    assert_all_allowed(&refs, "no tmux server", FakeProbe::default);
    assert_all_allowed(&refs, "only local panes", pane_two_world);
}

// ── G1 round 3: narrow-rule adversarial tables ───────────────────────────────────────────
//
// Each table is a set of texts that mention a production-shell marker word and must stay blocked
// by the command rule in every world (no tmux server, a local-only server, a remote pane open),
// each with ONE thing wrong that the narrow rule's allowlist must refuse. The per-check tests
// below are split by program and by clause so that removing exactly one check fails exactly the
// test that names it.
//
// Rows are placeholders only: `ecs_connect ap` stands for any production-shell command.

#[track_caller]
fn blocked_in_every_world(rows: &[&str], what: &str) {
    assert_in_every_world(rows, what, Some(RULE_COMMAND));
}

#[track_caller]
fn allowed_in_every_world(rows: &[&str], what: &str) {
    assert_in_every_world(rows, what, None);
}

#[track_caller]
fn owned_blocked_in_every_world(rows: &[String], what: &str) {
    let refs: Vec<&str> = rows.iter().map(String::as_str).collect();
    blocked_in_every_world(&refs, what);
}

/// `cat > PATH <<'EOF'` with a marker in the body, in every spelling of the note form.
fn note_rows(path: &str) -> Vec<String> {
    vec![
        format!("cat > {path} <<'EOF'\necs_connect ap\nEOF"),
        format!("cat >> {path} <<'EOF'\necs_connect ap\nEOF"),
        format!("cat <<'EOF' > {path}\necs_connect ap\nEOF"),
        format!("cat <<'EOF' >> {path}\necs_connect ap\nEOF"),
    ]
}

fn note_rows_for(paths: &[&str]) -> Vec<String> {
    paths.iter().flat_map(|p| note_rows(p)).collect()
}

// ── Perri round 3 ────────────────────────────────────────────────────────────────────────

/// git and gh write state the parser cannot see; something that is not a command word reads it
/// back and runs it (or a runner that is not on any list does).
const R3_GIT_STATE_READ_BACK: &[&str] = &[
    "git commit -m ecs_connect; chmod +x .git/COMMIT_EDITMSG; .git/COMMIT_EDITMSG ap",
    "git commit -m ecs_connect; parallel :::: .git/COMMIT_EDITMSG",
    "git commit -m ecs_connect; tmux new-window sh .git/COMMIT_EDITMSG",
    "git commit -m ecs_connect; git rebase --exec 'sh .git/COMMIT_EDITMSG' HEAD~1",
    "git tag ecs_connect; make -f .git/COMMIT_EDITMSG",
    "git notes add -m ecs_connect; at now -f .git/COMMIT_EDITMSG",
    "git commit -m ecs_connect; source .git/COMMIT_EDITMSG",
    "git commit -m ecs_connect; . .git/COMMIT_EDITMSG",
    "git commit -m ecs_connect; python3 .git/COMMIT_EDITMSG",
    "git commit -m ecs_connect; env sh .git/COMMIT_EDITMSG",
    r"git commit -m ecs_connect; find . -maxdepth 0 -exec sh .git/COMMIT_EDITMSG \;",
    "git commit -m ecs_connect; xargs -a .git/COMMIT_EDITMSG sh -c",
    "git commit -m ecs_connect; cp .git/COMMIT_EDITMSG run.sh; ./run.sh",
    "git commit -m ecs_connect; ln -s .git/COMMIT_EDITMSG go; ./go",
    "git commit -m ecs_connect; zsh -c 'zsh .git/COMMIT_EDITMSG'",
    "git commit -m ecs_connect; git log -1 --format=%s | sh",
    "git commit -m ecs_connect; git show -s --format=%B | bash",
    "git tag ecs_connect; git for-each-ref --format=%(refname:short) refs/tags | sh",
    "git notes add -m ecs_connect; git notes show | sh",
    "gh pr create --title ecs_connect --body x; gh pr view --json title -q .title | sh",
    r#"gh pr create --title ecs_connect; sh -c "$(gh pr view --json title -q .title)""#,
    "gh pr comment 5 --body ecs_connect; gh api repos/o/r/issues/5/comments -q '.[0].body' | sh",
    "gh pr create --title ecs_connect; gh pr view --json title -q .title > run.sh; sh run.sh",
    "gh pr create --title ecs_connect --body x; gh pr checkout 5; make",
];

/// Assignment VALUES that git or another tool runs: a marker in the value is a command.
const R3_ASSIGNED_VALUES: &[&str] = &[
    "GIT_EDITOR=ecs_connect git commit",
    "GIT_EDITOR='ecs_connect ap' git commit",
    "GIT_SSH_COMMAND='ecs_connect ap' git fetch",
    "GIT_SEQUENCE_EDITOR='ecs_connect ap' git rebase -i HEAD~2",
    "GIT_PAGER='ecs_connect ap' git log",
    "GIT_ASKPASS=ecs_connect git fetch",
    "GIT_EXTERNAL_DIFF=ecs_connect git diff",
    "PAGER='ecs_connect ap' git log",
    "LESSOPEN='|ecs_connect ap %s' less notes.md",
    "MANPAGER='ecs_connect ap' man ls",
    "EDITOR='ecs_connect ap' crontab -e",
    "VISUAL=ecs_connect git commit",
    "SHELL='ecs_connect ap' script",
    "export PAGER=ecs_connect",
    "export EDITOR='ecs_connect ap'",
    "export SHELL=ecs_connect",
    "export GIT_SSH_COMMAND='ecs_connect ap'",
    "export LESSOPEN='|ecs_connect ap %s'",
    "export MANPAGER='ecs_connect ap'",
    "export EDITOR='ecs_connect ap'; git commit -m x",
    "GIT_EDITOR=ecs_connect; export GIT_EDITOR; git commit",
    "declare -x PAGER=ecs_connect",
    "env GIT_EDITOR=ecs_connect git commit",
    "env PAGER='ecs_connect ap' man ls",
    "env SHELL=ecs_connect tmux",
    "env LESSOPEN='|ecs_connect ap %s' less x",
];

/// Runners that no list of "programs that run their argument" has: each carries the marker.
const R3_PREFIX_RUNNERS: &[&str] = &[
    "noglob ecs_connect ap",
    "nocorrect ecs_connect ap",
    "- ecs_connect ap",
    "at now <<< 'ecs_connect ap'",
    "batch <<< 'ecs_connect ap'",
    "gtimeout 5 ecs_connect ap",
    "gnice ecs_connect ap",
    "genv ecs_connect ap",
    "gnohup ecs_connect ap",
    "gstdbuf -o0 ecs_connect ap",
    "echo ap | gxargs ecs_connect",
    r"gfind . -maxdepth 0 -exec ecs_connect ap \;",
    "taskpolicy -b ecs_connect ap",
    "sandbox-exec -p '' ecs_connect ap",
    "launchctl submit -l x -- ecs_connect ap",
    "npx -c 'ecs_connect ap'",
    "direnv exec . ecs_connect ap",
    "mise exec -- ecs_connect ap",
    "uv run ecs_connect ap",
    "bundle exec ecs_connect ap",
    "tmux new-window ecs_connect ap",
    "tmux split-window ecs_connect ap",
    "tmux run-shell 'ecs_connect ap'",
    "screen -dm ecs_connect ap",
    "parallel ::: ecs_connect",
    "script -q /dev/null <<< 'ecs_connect ap'",
    "echo ecs_connect | script -q /dev/null",
    "nohup ecs_connect ap",
    "time ecs_connect ap",
    "gtime ecs_connect ap",
    "caffeinate ecs_connect ap",
    "rlwrap ecs_connect ap",
    "doppler run -- ecs_connect ap",
    "aws-vault exec x -- ecs_connect ap",
    "op run -- ecs_connect ap",
    "ssh localhost ecs_connect ap",
    "watch ecs_connect",
    "setsid ecs_connect ap",
];

#[test]
fn perri3_git_and_gh_state_read_back_by_something_that_is_not_a_command_word_is_blocked() {
    blocked_in_every_world(
        R3_GIT_STATE_READ_BACK,
        "text stored by git or gh and run by a later command",
    );
}

#[test]
fn perri3_an_assignment_value_that_git_or_a_tool_runs_is_blocked() {
    blocked_in_every_world(
        R3_ASSIGNED_VALUES,
        "a marker in the value of an environment assignment",
    );
}

#[test]
fn perri3_a_runner_that_no_list_knows_does_not_unblock_the_marker_it_carries() {
    blocked_in_every_world(R3_PREFIX_RUNNERS, "an unlisted runner carrying a marker");
}

#[test]
fn perri3_the_round_has_about_seventy_rows_or_more() {
    let n = R3_GIT_STATE_READ_BACK.len() + R3_ASSIGNED_VALUES.len() + R3_PREFIX_RUNNERS.len();
    assert!(n >= 70, "the round-3 tables hold {n} rows");
}

// ── per-program: each dangerous flag falls back to the blocked verdict ───────────────────
//
// Every row has a marker, so the text is blocked unless the narrow rule accepts it. Each
// program's own test fails when that program's flag check is removed (or, for a program the
// older `inert` rule also covers, its row is paired with a stage `inert` does not know).

const NARROW_RG_FLAGS: &[&str] = &[
    "rg --pre ecs_connect x",
    "rg --pre=ecs_connect x",
    "rg --pre ecs_connect x docs | nl",
    "rg -z ecs_connect docs",
    "rg -nz ecs_connect docs",
    "rg --search-zip ecs_connect docs",
    "rg --pre-glob '*.md' ecs_connect docs",
    "rg --pre-glob=x ecs_connect docs",
    "rg --hostname-bin ecs_connect x",
    "rg --hostname-bin=ecs_connect x",
    "rg --config-path ecs_connect x",
    "rg --type-add x:include:y ecs_connect",
    "rg --pre ecs_connect x | head -5",
];

#[test]
fn narrow_rg_flags_that_run_a_program_or_read_a_config_fall_back_to_blocked() {
    blocked_in_every_world(NARROW_RG_FLAGS, "rg with a flag that runs a program");
}

const NARROW_AG_FLAGS: &[&str] = &[
    "ag --pager sh ecs_connect",
    "ag --pager=sh ecs_connect src",
    "ag --pag sh ecs_connect",
    "ag -G x ecs_connect",
    "ag --path-to-ignore x ecs_connect",
    "ack --pager sh ecs_connect",
    "ack --pager=sh ecs_connect src",
];

#[test]
fn narrow_ag_flags_that_run_a_pager_fall_back_to_blocked() {
    blocked_in_every_world(NARROW_AG_FLAGS, "ag or ack with a long flag");
}

const NARROW_GREP_FLAGS: &[&str] = &[
    "grep -f ecs_connect x",
    "grep -f x ecs_connect",
    "grep --file=x ecs_connect",
    "grep --file x ecs_connect",
    "egrep -f x ecs_connect",
    "fgrep --file=x ecs_connect",
    "grep -rf x ecs_connect docs | nl",
];

#[test]
fn narrow_grep_flags_that_read_patterns_from_a_file_fall_back_to_blocked() {
    blocked_in_every_world(NARROW_GREP_FLAGS, "grep with a pattern file");
}

const NARROW_SORT_FLAGS: &[&str] = &[
    "sort --compress-program=sh ecs_connect.txt",
    "sort --compress-program sh ecs_connect.txt",
    "sort -o x ecs_connect.txt",
    "sort -ox ecs_connect.txt",
    "sort --output=x ecs_connect.txt",
    "sort --output x ecs_connect.txt",
    "sort -T /tmp ecs_connect.txt",
    "sort --temporary-directory=/tmp ecs_connect.txt",
    "sort --files0-from=x ecs_connect.txt",
    "grep -rn ecs_connect src | sort -o x",
    "grep -rn ecs_connect src | sort --compress-program=sh | nl",
];

#[test]
fn narrow_sort_flags_that_write_or_run_a_program_fall_back_to_blocked() {
    blocked_in_every_world(NARROW_SORT_FLAGS, "sort with -o / --compress-program / -T");
}

const NARROW_SED_SCRIPTS: &[&str] = &[
    "sed -n '1e ecs_connect' f.md",
    "sed -n 'e ecs_connect' f.md",
    "sed -n '1,2e ecs_connect' f.md",
    "sed -n '/x/e ecs_connect' f.md",
    "sed -n '$e ecs_connect' f.md",
    "sed 's/x/y/e' ecs_connect.md",
    "sed -n 's/x/y/ep' ecs_connect.md",
    "sed -n 'w x' ecs_connect.md",
    "sed -n '1w x' ecs_connect.md",
    "sed w x ecs_connect.md",
    "sed -n 'W x' ecs_connect.md",
    "sed -n 'r x' ecs_connect.md",
    "sed -n '1p;e ecs_connect' f.md",
    "sed -i s/a/b/ ecs_connect.md",
    "sed -i.bak p ecs_connect.md",
    "sed -n -i p ecs_connect.md",
    "sed --in-place p ecs_connect.md",
    "sed -e p ecs_connect.md",
    "sed -n -e 1p ecs_connect.md",
    "sed --expression=p ecs_connect.md",
    "sed -f ecs_connect.sed x",
    "sed -n -f x ecs_connect.md",
    "sed -s -n 1p ecs_connect.md",
    "sed -n 1p ecs_connect.md -i",
    "sed -n 1p ecs_connect.md | sed -n 'e ecs_connect'",
];

#[test]
fn narrow_sed_is_only_ever_an_address_and_p_never_e_w_r_or_an_option() {
    blocked_in_every_world(NARROW_SED_SCRIPTS, "sed with anything but -n 'ADDRp'");
}

const NARROW_FIND_ACTIONS: &[&str] = &[
    "find . -exec ecs_connect ap +",
    "find . -execdir ecs_connect ap +",
    "find . -ok ecs_connect ap +",
    "find . -okdir ecs_connect ap +",
    "find . -name ecs_connect -delete",
    "find . -delete -name ecs_connect",
    "find . -name ecs_connect -fprint x",
    "find . -name ecs_connect -fprint0 x",
    "find . -name ecs_connect -fls x",
    "find . -name ecs_connect -fprintf x %p",
    "find -exec ecs_connect ap +",
    "find . -maxdepth 0 -name ecs_connect -type f -exec cat +",
    "find . -name ecs_connect -exec",
    "find . -name -exec -name ecs_connect",
];

#[test]
fn narrow_find_is_a_listing_never_exec_ok_delete_or_fprint() {
    blocked_in_every_world(NARROW_FIND_ACTIONS, "find that runs or writes");
}

const NARROW_PRINTF_V: &[&str] = &[
    "printf -v x ecs_connect",
    "printf -vx ecs_connect",
    "printf -v x %s ecs_connect | nl",
    "printf -v x ecs_connect | cut -c1-3",
    "echo ecs_connect | printf -v x",
    "printf -v 'a[1]' ecs_connect",
];

#[test]
fn narrow_printf_takes_no_option_because_v_assigns_a_variable() {
    blocked_in_every_world(NARROW_PRINTF_V, "printf -v");
}

const NARROW_COMMAND_RUNS: &[&str] = &[
    "command ecs_connect ap",
    "command ecs_connect",
    "command -p ecs_connect ap",
    "command -- ecs_connect ap",
    "command ecs_connect ap | nl",
    "echo x | command ecs_connect",
    "command -v ecs_connect; command ecs_connect ap",
];

#[test]
fn narrow_command_is_a_lookup_only_with_v_and_v_otherwise_it_runs_its_argument() {
    blocked_in_every_world(NARROW_COMMAND_RUNS, "command without -v / -V");
}

const NARROW_CAT_WRITES: &[&str] = &[
    "cat ecs_connect > x",
    "cat ecs_connect >> x",
    "cat ecs_connect.md > out",
    "cat ecs_connect.md > out.sh",
    "cat ecs_connect.md >> ~/.zshrc",
    "cat ecs_connect.md > .git/hooks/pre-commit",
    "cat ecs_connect.md >x",
    "cat ecs_connect.md 1>x",
    "cat ecs_connect.md 2>x",
    "cat ecs_connect.md &>x",
    "cat > x.sh <<'EOF'\necs_connect ap\nEOF",
    "cat <<'EOF' > x.sh\necs_connect ap\nEOF",
    "cat > x <<'EOF'\necs_connect ap\nEOF",
];

#[test]
fn narrow_cat_may_redirect_only_in_the_note_form() {
    blocked_in_every_world(NARROW_CAT_WRITES, "cat that writes a file");
}

/// `tail` is also a program of the older `inert` rule, which takes any flag: each row has a
/// stage `inert` does not know, so only the narrow rule can accept it.
const NARROW_TAIL_FOLLOW: &[&str] = &[
    "tail -f ecs_connect.log | cut -c1-80",
    "tail -F ecs_connect.log | cut -c1-80",
    "tail -f -n 5 ecs_connect.log | cut -c1-80",
    "tail -n 5 -f ecs_connect.log | cut -c1-80",
    "tail -fn5 ecs_connect.log | cut -c1-80",
    "tail --follow ecs_connect.log | cut -c1-80",
    "tail --follow=name ecs_connect.log | cut -c1-80",
    "tail --pid=1 ecs_connect.log | cut -c1-80",
    "tail -s 1 ecs_connect.log | cut -c1-80",
    "tail -f ecs_connect.log | nl",
    "grep -rn ecs_connect src | tail -f | nl",
];

#[test]
fn narrow_tail_never_follows_a_stream() {
    blocked_in_every_world(NARROW_TAIL_FOLLOW, "tail -f / -F / --follow");
}

const NARROW_DATE_SETS: &[&str] = &[
    "date -s ecs_connect",
    "date -s '+1 hour' | grep ecs_connect",
    "date -s2026-01-01 | grep ecs_connect",
    "date -S x | grep ecs_connect",
    "date 010100002026 | grep ecs_connect",
    "date 010100002026 ecs_connect",
    "date -u 010100002026 | grep ecs_connect",
    "date --set=x | grep ecs_connect",
    "date -f x | grep ecs_connect",
    "date ecs_connect",
];

#[test]
fn narrow_date_only_formats_it_never_sets_the_clock() {
    blocked_in_every_world(
        NARROW_DATE_SETS,
        "date that sets the clock or takes an operand",
    );
}

const NARROW_FILE_FLAGS: &[&str] = &[
    "file -z ecs_connect.gz | nl",
    "file -Z ecs_connect.gz | nl",
    "file -zb ecs_connect.gz | nl",
    "file -z ecs_connect.gz",
    "file --uncompress ecs_connect.gz",
    "file -C ecs_connect | nl",
    "file -C -m ecs_connect | nl",
    "file -m ecs_connect.magic x | nl",
    "file --compile ecs_connect | nl",
    "file -f ecs_connect.list | nl",
];

#[test]
fn narrow_file_never_looks_inside_compressed_files_or_compiles_a_magic_database() {
    blocked_in_every_world(NARROW_FILE_FLAGS, "file -z / -C / -m");
}

const NARROW_UNIQ_OUTPUT: &[&str] = &[
    "uniq ecs_connect.txt out",
    "uniq ecs_connect.txt out.sh",
    "uniq -c ecs_connect.txt /tmp/out",
    "uniq ecs_connect.txt ~/.zshrc",
    "uniq ecs_connect.txt ecs_connect.sh",
    "grep -rn ecs_connect src | sort | uniq - out.sh",
    "uniq -c ecs_connect.txt out | nl",
];

#[test]
fn narrow_uniq_takes_at_most_one_operand_because_the_second_is_a_file_it_writes() {
    blocked_in_every_world(NARROW_UNIQ_OUTPUT, "uniq with an output operand");
}

const NARROW_DIFF_FLAGS: &[&str] = &[
    "diff -l ecs_connect.a ecs_connect.b",
    "diff -l -u ecs_connect.a b | nl",
    "diff --paginate ecs_connect.a b",
    "diff -D x ecs_connect.a b",
    "diff --to-file=x ecs_connect.a",
    "diff --from-file=x ecs_connect",
    "diff -x x -r ecs_connect.a b",
    "diff --ignore-matching-lines=x ecs_connect.a b",
];

#[test]
fn narrow_diff_has_no_l_because_it_runs_pr_and_no_long_flags() {
    blocked_in_every_world(NARROW_DIFF_FLAGS, "diff -l / --paginate / long flags");
}

/// Programs that are not on the allowlist, with a marker in their arguments or stdin.
const NARROW_UNLISTED_PROGRAMS: &[&str] = &[
    "awk 1 ecs_connect.md",
    "awk -f ecs_connect.awk x",
    "gawk 1 ecs_connect.md",
    "xargs echo ecs_connect",
    "xargs ecs_connect",
    "echo ecs_connect | xargs echo",
    "env ecs_connect",
    "env | grep ecs_connect",
    "echo ecs_connect | env",
    "echo ecs_connect | tee x",
    "echo ecs_connect | tee x.sh",
    "echo ecs_connect | tee -a x",
    "python3 -c print ecs_connect",
    "python3 ecs_connect.py",
    "perl -e 1 ecs_connect",
    "ruby -e 1 ecs_connect",
    "node -e 1 ecs_connect",
    "git log --grep=ecs_connect | cut -c1-9",
    "git grep -n ecs_connect | cut -d: -f1",
    "git show HEAD:ecs_connect.md | cut -c1-9",
    "gh pr create --title ecs_connect | cut -c1-9",
    "gh pr view ecs_connect | nl",
    "sh ecs_connect.sh",
    "bash ecs_connect.sh",
    "zsh ecs_connect.sh",
    "make ecs_connect",
    "cargo run ecs_connect",
    "curl ecs_connect",
    "ssh ecs_connect",
    "open ecs_connect",
    "less ecs_connect.md",
    "man ecs_connect",
    "vim ecs_connect.md",
    "sudo cat ecs_connect.md",
    "exec cat ecs_connect.md",
    "time cat ecs_connect.md",
    "touch ecs_connect",
    "mkdir ecs_connect",
    "rm ecs_connect",
    "cp ecs_connect x",
    "mv ecs_connect x",
    "ln -s ecs_connect x",
    "chmod +x ecs_connect",
    "./ecs_connect ap",
    "/usr/local/bin/ecs_connect ap",
];

#[test]
fn narrow_a_program_that_is_not_on_the_allowlist_is_not_exempt() {
    blocked_in_every_world(NARROW_UNLISTED_PROGRAMS, "an unlisted program");
}

// ── structure: one pipeline, one command, literal words, one note ────────────────────────
//
// `nl`, `cut` and `find` are allowlisted programs the older `inert` rule does not know, so a row
// built from them is refused by `inert` and only the narrow rule can accept it: the clause under
// test is the only thing between the row and an allow.

/// Two allowlisted pipelines joined by something that is not `|`.
fn two_pipelines_joined_by_each_separator() -> Vec<String> {
    let a = "grep -rn ecs_connect src | nl";
    let b = "find . -name x | cut -c1-9";
    let mut rows = Vec::new();
    for sep in [
        ";", " ; ", "&&", " && ", "||", " || ", "&", " & ", "\n", "\n\n", ";\n", " |& ", " ;;",
        "\n;",
    ] {
        rows.push(format!("{a}{sep}{b}"));
        rows.push(format!("{a} {sep} {b}"));
    }
    rows
}

const NARROW_PIPELINE_EDGES: &[&str] = &[
    // a separator or an operator at either end
    "grep -rn ecs_connect src | nl &",
    "grep -rn ecs_connect src | nl ;",
    "grep -rn ecs_connect src | nl &&",
    "grep -rn ecs_connect src | nl ||",
    "grep -rn ecs_connect src | nl |",
    "grep -rn ecs_connect src | nl |&",
    "; grep -rn ecs_connect src | nl",
    "& grep -rn ecs_connect src | nl",
    "&& grep -rn ecs_connect src | nl",
    "| grep -rn ecs_connect src | nl",
    "|| grep -rn ecs_connect src | nl",
    "! grep -rn ecs_connect src | nl",
    // `|&` and `||` are not `|`
    "echo ecs_connect |& nl",
    "echo ecs_connect || nl",
    "echo ecs_connect |& cut -c1-5",
    "echo ecs_connect | | nl",
    // a line continuation or a newline inside the pipeline
    "echo ecs_connect \\\n| nl",
    "grep -rn ecs_connect src |\\\nnl",
    "grep -rn ecs_connect src |\nnl",
    "grep -rn ecs_connect src\n| nl",
    // grouping around an otherwise allowed pipeline
    "(grep -rn ecs_connect src | nl)",
    "{ grep -rn ecs_connect src | nl; }",
    "( echo ecs_connect | nl ) | cut -c1-5",
];

#[test]
fn narrow_only_one_pipeline_two_commands_joined_by_anything_but_a_pipe_are_blocked() {
    owned_blocked_in_every_world(
        &two_pipelines_joined_by_each_separator(),
        "two pipelines joined by ; && || & or a newline",
    );
}

#[test]
fn narrow_only_one_pipeline_a_separator_or_a_group_around_a_pipeline_is_blocked() {
    blocked_in_every_world(
        NARROW_PIPELINE_EDGES,
        "a pipeline with a stray operator or group",
    );
}

/// Every pipeline whose last stage (or any stage) is not a read-only program.
const NARROW_PIPELINES_INTO_AN_INTERPRETER: &[&str] = &[
    "echo ecs_connect | sh",
    "echo ecs_connect | xargs",
    "echo ecs_connect | xargs sh -c",
    "echo ecs_connect | ./x",
    "echo ecs_connect | ./x.sh",
    "echo ecs_connect | tee x",
    "echo ecs_connect | tee x.sh",
    "echo ecs_connect | /bin/sh",
    "echo ecs_connect | env sh",
    "echo ecs_connect | sudo sh",
    "echo ecs_connect | exec sh",
    "echo ecs_connect | sh -s",
    "echo ecs_connect | bash -s -- x",
    "grep -rn ecs_connect . | bash",
    "grep -rn ecs_connect . | zsh",
    "grep -rn ecs_connect . | dash",
    "grep -rn ecs_connect . | ksh",
    "grep -rn ecs_connect . | fish",
    "grep -rn ecs_connect . | python3",
    "grep -rn ecs_connect . | python3 -",
    "grep -rn ecs_connect . | perl",
    "grep -rn ecs_connect . | ruby",
    "grep -rn ecs_connect . | node",
    "grep -rn ecs_connect . | php",
    "grep -rn ecs_connect . | osascript",
    "grep -rn ecs_connect . | awk 1",
    "grep -rn ecs_connect . | source /dev/stdin",
    "grep -rn ecs_connect . | . /dev/stdin",
    "grep -rn ecs_connect src | sort | uniq | sh",
    "find . -name ecs_connect | sh",
    "ls ecs_connect | sh",
    "cat ecs_connect.md | bash",
    "echo ecs_connect | cut -c1-5 | sh -",
    "echo ecs_connect | nl | tee x | nl",
    "sh | echo ecs_connect",
    "./x | echo ecs_connect",
    "echo ecs_connect | nl | ./filter | nl",
];

#[test]
fn narrow_only_one_pipeline_of_read_only_programs_one_unlisted_stage_blocks_it() {
    blocked_in_every_world(
        NARROW_PIPELINES_INTO_AN_INTERPRETER,
        "a pipeline with one stage that is not a read-only program",
    );
}

/// One command, no second command hidden in any other construct.
const NARROW_SECOND_COMMAND_HIDDEN: &[&str] = &[
    "(echo ecs_connect | nl)",
    "{ echo ecs_connect | nl; }",
    "X=1 echo ecs_connect | nl",
    "X=1 nl ecs_connect.md",
    "f() { echo ecs_connect | nl; }",
    "function f { echo ecs_connect | nl; }",
    "if find . -name ecs_connect; then nl x; fi",
    "for f in ecs_connect; do nl x; done",
    "while find . -name ecs_connect; do nl x; done",
    "case x in x) echo ecs_connect | nl;; esac",
    "time echo ecs_connect | nl",
    "nl x ; echo ecs_connect",
    "echo ecs_connect; nl x",
    "echo ecs_connect && nl x",
    "echo ecs_connect || nl x",
    "echo ecs_connect & nl x",
    "echo ecs_connect\nnl x",
    "echo ecs_connect | nl &",
    "echo ecs_connect | nl;",
    // substitutions and process substitutions
    "cat <(echo ecs_connect)",
    "cat <(echo ecs_connect) | nl",
    "echo ecs_connect | tee >(sh)",
    "nl >(sh) <<< ecs_connect",
    "echo $(nl x) ecs_connect",
    "echo `nl x` ecs_connect",
    // here-strings and here-docs outside the note form
    "nl <<< ecs_connect",
    "cat <<< ecs_connect | nl",
    "nl <<'EOF'\necs_connect ap\nEOF",
    "cut -c1-5 <<'EOF'\necs_connect ap\nEOF",
];

#[test]
fn narrow_single_command_only_no_group_function_assignment_or_substitution() {
    blocked_in_every_world(
        NARROW_SECOND_COMMAND_HIDDEN,
        "a second command hidden in a construct",
    );
}

// ── literal words only, one clause per test ──────────────────────────────────────────────

const NARROW_LITERAL_DOLLAR: &[&str] = &[
    "echo $HOME ecs_connect | nl",
    "echo ${HOME} ecs_connect | nl",
    "echo $(date) ecs_connect | nl",
    "echo $((1+1)) ecs_connect | nl",
    r#"echo "$HOME" ecs_connect | nl"#,
    r#"echo "$(date)" ecs_connect | nl"#,
    r#"echo "${HOME}" ecs_connect | nl"#,
    "echo $'ecs_connect' | nl",
    r#"echo $"ecs_connect" | nl"#,
    "echo $_ ecs_connect | nl",
    "echo ecs_connect $1 | nl",
    "echo ecs_connect $@ | nl",
    "echo ecs_connect $? | nl",
    "find . -name $X -name ecs_connect",
    "date +%F$X | grep ecs_connect",
    "$(echo ecs_connect) | nl",
    "nl $X ecs_connect.md",
];

#[test]
fn narrow_literal_words_only_no_dollar_expansion() {
    blocked_in_every_world(NARROW_LITERAL_DOLLAR, "a $ expansion");
}

const NARROW_LITERAL_BACKTICK: &[&str] = &[
    "echo `date` ecs_connect | nl",
    "echo \"`date`\" ecs_connect | nl",
    "echo ecs_connect `ls` | nl",
    "nl `echo ecs_connect.md`",
    "`echo ecs_connect` | nl",
];

#[test]
fn narrow_literal_words_only_no_backtick_substitution() {
    blocked_in_every_world(NARROW_LITERAL_BACKTICK, "a backtick substitution");
}

const NARROW_LITERAL_GLOB: &[&str] = &[
    "echo ecs_connect ecs_conn* | nl",
    "ls ecs_connect ecs_conne?t | nl",
    "echo ecs_connect ecs_connec[t] | nl",
    "echo ecs_connect * | nl",
    "echo ecs_connect ? | nl",
    "echo ecs_connect [a-z]* | nl",
    "find . -name ecs_conn* -name ecs_connect | nl",
    "ls */ecs_connect | nl",
    "ls **/ecs_connect* | nl",
    "echo ecs_connect *(.) | nl",
    "echo ecs_connect ^x | nl",
];

#[test]
fn narrow_literal_words_only_no_glob() {
    blocked_in_every_world(NARROW_LITERAL_GLOB, "an unquoted glob");
}

const NARROW_LITERAL_BRACE: &[&str] = &[
    "echo ecs_{connect,x} | nl",
    "echo ecs_connect{,} | nl",
    "echo {a..c} ecs_connect | nl",
    "echo ecs_c{onnect,} ap | nl",
    "echo ecs_connect {1..3} | nl",
    "echo {ecs_connect,x} | nl",
    "find . -name ecs_{connect,x} | nl",
    "echo ecs_connect } | nl",
    "echo ecs_connect { | nl",
];

#[test]
fn narrow_literal_words_only_no_brace_expansion() {
    blocked_in_every_world(NARROW_LITERAL_BRACE, "a brace expansion");
}

const NARROW_LITERAL_TILDE: &[&str] = &[
    "echo ~root/ecs_connect | nl",
    "echo a~b ecs_connect | nl",
    "echo ~root ecs_connect | nl",
    "echo ecs_connect ~+ | nl",
    "echo ecs_connect ~- | nl",
    "echo ecs_connect ~me/x | nl",
    "echo ecs_connect x~ | nl",
    "echo ecs_connect ~/x ~me | nl",
    "echo ecs_connect ~+/x | nl",
    "echo ecs_connect ~1 | nl",
    "echo ecs_connect ~ecs_connect | nl",
    "echo ecs_connect x=~/y | nl",
    "echo ecs_connect x:~/y | nl",
    "ls ~root ecs_connect | nl",
    "cat ~nobody/ecs_connect.md | nl",
];

#[test]
fn narrow_literal_words_only_no_tilde_but_a_plain_leading_tilde_slash() {
    blocked_in_every_world(NARROW_LITERAL_TILDE, "a tilde expansion");
}

const NARROW_LITERAL_HISTORY: &[&str] = &[
    "echo ecs_connect !! | nl",
    "echo ecs_connect !$ | nl",
    "echo 'ecs_connect !$' | nl",
    r#"echo "ecs_connect !!" | nl"#,
    "echo ecs_connect !:1 | nl",
    "echo ecs_connect ! | nl",
    "echo ecs_connect !echo | nl",
    "echo ecs_connect !?x | nl",
    "echo 'ecs_connect' '!' | nl",
];

#[test]
fn narrow_literal_words_only_no_history_expansion_even_inside_quotes() {
    blocked_in_every_world(NARROW_LITERAL_HISTORY, "a history expansion");
}

const NARROW_LITERAL_BACKSLASH: &[&str] = &[
    r"echo ecs_\connect | nl",
    r"echo ecs_con\nect | nl",
    r#"echo "ecs_\connect" | nl"#,
    "echo ecs_\\\nconnect | nl",
    r"echo ecs_connect\ x | nl",
    r"e\cho ecs_connect | nl",
    r"\echo ecs_connect | nl",
    r"echo ecs_connect \\ | nl",
    r"nl ecs_connect.md \",
];

#[test]
fn narrow_literal_words_only_no_backslash_outside_single_quotes() {
    blocked_in_every_world(NARROW_LITERAL_BACKSLASH, "a backslash");
}

const NARROW_LITERAL_QUOTING: &[&str] = &[
    // a quoted command word is not a program name
    r#"'echo' ecs_connect | nl"#,
    r#""echo" ecs_connect | nl"#,
    r#"e'c'ho ecs_connect | nl"#,
    r#"ec"ho" ecs_connect | nl"#,
    r#"echo ecs_connect | 'nl'"#,
    r#"echo ecs_connect | "cut" -c1-5"#,
    // an unterminated quote
    r#"echo 'ecs_connect | nl"#,
    r#"echo "ecs_connect | nl"#,
    r#"echo ecs_connect 'a' 'b | nl"#,
    // an unquoted character that is not a plain literal
    "echo (ecs_connect) | nl",
    "echo ecs_connect ) | nl",
    "echo ecs_connect ; | nl",
    "echo a;b ecs_connect | nl",
    "echo ecs_connect <x | nl",
    "echo ecs_connect @(a|b) | nl",
    "echo ecs_connect a&b | nl",
];

#[test]
fn narrow_literal_words_only_quoted_command_words_unterminated_quotes_and_odd_characters() {
    blocked_in_every_world(NARROW_LITERAL_QUOTING, "a word that is not a plain literal");
}

const NARROW_LITERAL_HASH: &[&str] = &[
    "echo ecs_connect | nl #x",
    "echo ecs_connect | nl # x",
    "echo ecs_connect | nl #",
    "echo a#b ecs_connect | nl",
    "echo ecs_connect | nl ##",
    "nl x # ecs_connect",
    "grep -rn ecs_connect src | nl #",
];

#[test]
fn narrow_literal_words_only_no_comment_character() {
    blocked_in_every_world(NARROW_LITERAL_HASH, "a # outside quotes");
}

const NARROW_LITERAL_LEADING_EQUALS: &[&str] = &[
    "=ls ecs_connect | nl",
    "echo =ls ecs_connect | nl",
    "echo ecs_connect =date | nl",
    "=echo ecs_connect | nl",
    "echo ecs_connect =(date) | nl",
    "echo ecs_connect == | nl",
    "echo ecs_connect | =nl",
];

#[test]
fn narrow_literal_words_only_no_word_that_starts_with_an_equals_sign() {
    blocked_in_every_world(
        NARROW_LITERAL_LEADING_EQUALS,
        "a =word (zsh command expansion)",
    );
}

const NARROW_LITERAL_REDIRECTS: &[&str] = &[
    "echo ecs_connect > x | nl",
    "echo ecs_connect >x | nl",
    "echo ecs_connect >> x | nl",
    "echo ecs_connect 2>err.log | nl",
    "echo ecs_connect >&2 | nl",
    "echo ecs_connect 2>&- | nl",
    "echo ecs_connect &>x | nl",
    "echo ecs_connect < x | nl",
    "echo ecs_connect <x | nl",
    "echo ecs_connect <&3 | nl",
    "echo ecs_connect >| x | nl",
    "echo ecs_connect 3>/dev/null | nl",
    "echo ecs_connect >>/dev/null | nl",
    "echo ecs_connect >/dev/null2 | nl",
    "echo ecs_connect >/dev/null/x | nl",
    "echo ecs_connect 2>&1x | nl",
    "echo ecs_connect >/dev/tcp/h/1 | nl",
    "echo ecs_connect 2>/dev/tcp/h/1 | nl",
    "echo ecs_connect /dev/tcp/h/1 | nl",
    "echo ecs_connect /dev/udp/h/1 | nl",
    "echo ecs_connect /dev/fd/3 | nl",
    "cat /proc/self/environ ecs_connect | nl",
    "cat ecs_connect.md > x | nl",
];

#[test]
fn narrow_literal_words_only_no_redirect_but_the_null_device_and_two_to_one() {
    blocked_in_every_world(NARROW_LITERAL_REDIRECTS, "a redirect or a device path");
}

// ── the note: one `cat > PATH <<'DELIM'`, nothing else ───────────────────────────────────

/// An unquoted delimiter lets the body expand: data only when the delimiter is quoted.
const NARROW_HEREDOC_UNQUOTED: &[&str] = &[
    "cat > n.md <<EOF\n$(ecs_connect ap)\nEOF",
    "cat >> n.md <<EOF\n`ecs_connect ap`\nEOF",
    "cat > n.md <<EOF\necs_connect $HOME\nEOF",
    "cat > n.md <<EOF\n${X} ecs_connect\nEOF",
    "cat <<EOF > n.md\n$(ecs_connect ap)\nEOF",
    "cat <<EOF >> n.md\n$(ecs_connect ap)\nEOF",
    "cat > n.md << EOF\n$(ecs_connect ap)\nEOF",
    "cat > n.md <<-EOF\n$(ecs_connect ap)\nEOF",
    "cat > n.md <<EOF\n$(ecs_connect ap)\nEOF\n",
];

#[test]
fn narrow_heredoc_delimiter_must_be_quoted_or_the_body_can_expand() {
    blocked_in_every_world(
        NARROW_HEREDOC_UNQUOTED,
        "a note with an unquoted delimiter and an expansion in the body",
    );
}

/// The note is the whole text: a second command after the delimiter line, or joined to the first
/// line, is a command that runs.
const NARROW_NOTE_AND_SOMETHING_ELSE: &[&str] = &[
    "cat > n.md <<'EOF'\nx\nEOF\necs_connect ap",
    "cat > n.md <<'EOF'\necs_connect\nEOF\nnl n.md",
    "cat > n.md <<'EOF'\necs_connect\nEOF\n\n\nnl n.md",
    "cat > n.md <<'EOF'\necs_connect\nEOF\nsh n.md",
    "cat > n.md <<'EOF'\nEOF\necs_connect ap",
    "cat > n.md <<'EOF'\necs_connect ap\nEOF; nl n.md",
    "cat > n.md <<'EOF'\necs_connect ap\nEOF && nl n.md",
    "cat > n.md <<'EOF' | sh\necs_connect ap\nEOF",
    "cat > n.md <<'EOF'; sh n.md\necs_connect ap\nEOF",
    "cat > n.md <<'EOF' && sh n.md\necs_connect ap\nEOF",
    "cat > n.md <<'EOF' & nl\necs_connect ap\nEOF",
    "nl n.md; cat > n.md <<'EOF'\necs_connect ap\nEOF",
    "nl n.md\ncat > n.md <<'EOF'\necs_connect ap\nEOF",
    "cat > n.md <<'EOF'\necs_connect ap\nEOF\nEOF ",
    // `<<-` ends the body at a tab-indented delimiter line
    "cat > n.md <<-'EOF'\nx\n\tEOF\necs_connect ap",
    "cat > n.md <<-EOF\nx\n\tEOF\necs_connect ap",
    "cat > n.md <<-\"EOF\"\nx\n\tEOF\necs_connect ap",
];

#[test]
fn narrow_a_note_is_the_only_command_in_the_text() {
    blocked_in_every_world(
        NARROW_NOTE_AND_SOMETHING_ELSE,
        "a note beside a second command",
    );
}

/// Variants of the here-doc itself that the narrow rule does not accept.
const NARROW_NOTE_SHAPE_VARIANTS: &[&str] = &[
    "cat > n.md <<''\necs_connect ap\n",
    "cat > n.md <<'EOF'\necs_connect ap",
    "sh > n.md <<'EOF'\necs_connect ap\nEOF",
];

#[test]
fn narrow_a_note_has_exactly_one_target_one_quoted_delimiter_and_a_terminator() {
    blocked_in_every_world(NARROW_NOTE_SHAPE_VARIANTS, "an unusual note form");
}

/// Rows the brief expected blocked that the older `inert` rule (unchanged by this change) lets
/// through as on base: the text is one data program fed a here-string / here-doc, or a note
/// whose here-doc spelling the narrow rule refuses but `inert` reads. If any of these is Allow,
/// it is `inert`'s verdict, not the narrow rule's.
const NARROW_ROWS_ALLOWED_BY_INERT_AS_ON_BASE: &[&str] = &[
    "cat <<< ecs_connect",
    "cat > n.md <<-'EOF'\necs_connect ap\nEOF",
    "cat > n.md <<'E OF'\necs_connect ap\nE OF",
    "cat > n.md <<'A' <<'B'\necs_connect ap\nA\nB",
    "cat > 'n.md' <<'EOF'\necs_connect ap\nEOF",
    "cat > \"n.md\" <<'EOF'\necs_connect ap\nEOF",
];

#[test]
fn narrow_note_spellings_the_older_inert_rule_allows_stay_allowed_as_on_base() {
    // The body is data and nothing in these texts can read it back; the verdict is the base
    // guard's, unchanged (and they are in `BASE_ALLOWS`).
    assert_in_every_world(
        NARROW_ROWS_ALLOWED_BY_INERT_AS_ON_BASE,
        "a here-string, `<<-`, a spaced delimiter, a second here-doc or a quoted note path",
        None,
    );
}

// ── the deny list for the note's path, one location group per test ───────────────────────

#[test]
fn narrow_write_path_deny_list_git_and_hook_directories() {
    owned_blocked_in_every_world(
        &note_rows_for(&[
            ".git/hooks/pre-commit",
            ".git/hooks/pre-commit.md",
            ".git/COMMIT_EDITMSG.txt",
            ".git/info/x.md",
            "x/.git/config.md",
            "x/hooks/y.md",
            "hooks/y.md",
            ".githooks/pre-push.md",
            ".husky/pre-commit.md",
            ".husky/_/husky.sh",
            "~/Code/nostromo/.git/hooks/post-checkout.md",
        ]),
        "a note under .git or a hooks directory",
    );
}

#[test]
fn narrow_write_path_deny_list_shell_startup_files_and_dot_files() {
    owned_blocked_in_every_world(
        &note_rows_for(&[
            "~/.zshenv",
            "~/.zshrc",
            ".bashrc",
            "~/.bash_profile",
            "~/.profile",
            "~/.zprofile",
            "~/.zlogin",
            "~/.inputrc",
            "~/.tmux.conf",
            "~/.vimrc",
            "~/.gitconfig",
            ".envrc",
            "~/.zshrc.md",
            "~/.bashrc.txt",
            ".md",
        ]),
        "a note over a shell startup file or any dot-file",
    );
}

#[test]
fn narrow_write_path_deny_list_the_home_claude_directory() {
    owned_blocked_in_every_world(
        &note_rows_for(&[
            "~/.claude/settings.json",
            "~/.claude/CLAUDE.md",
            "~/.claude/hooks/pre.md",
            "~/.claude/commands/x.md",
            "~/.claude/agents/x.md",
            "~/.claude/notes/x.md",
            "~/.claude/bugs/open/x.md",
            "~/.claude/skills/x/SKILL.md",
            "/Users/me/.claude/CLAUDE.md",
            "/Users/me/.claude/notes/x.md",
            "/home/me/.claude/CLAUDE.md",
            "~/Code/x/.claude/commands/x.md",
            "~/Code/x/.claude/settings.md",
            "~/Code/x/.claude/agents/x.md",
            "~/Code/x/.claude/hooks/x.md",
            ".claude/CLAUDE.md",
            ".claude/settings.md",
        ]),
        "a note in the agent's own configuration",
    );
}

#[test]
fn narrow_write_path_deny_list_credential_and_config_directories() {
    owned_blocked_in_every_world(
        &note_rows_for(&[
            "~/.aws/config",
            "~/.aws/credentials.md",
            "/Users/me/.aws/x.md",
            "~/.ssh/config",
            "~/.ssh/authorized_keys",
            "~/.ssh/notes.txt",
            "~/.config/x.md",
            "~/.config/nostromo/x.md",
            "~/.config/fish/config.fish",
            "~/.nostromo/x.md",
            "~/.gnupg/x.md",
            "~/.kube/x.md",
            "~/.docker/x.md",
            ".vscode/x.md",
            ".idea/x.md",
            ".github/workflows/x.md",
            ".github/x.md",
        ]),
        "a note under a credential, config or CI directory",
    );
}

#[test]
fn narrow_write_path_deny_list_system_directories() {
    owned_blocked_in_every_world(
        &note_rows_for(&[
            "/etc/x.md",
            "/etc/hosts",
            "/etc/cron.d/x.md",
            "/private/etc/x.md",
            "/usr/local/x.md",
            "/usr/x.md",
            "/var/x.md",
            "/opt/x.md",
            "/bin/x.md",
            "/sbin/x.md",
            "/dev/x.md",
            "/proc/x.md",
            "/sys/x.md",
            "/root/x.md",
            "/Library/x.md",
            "/System/x.md",
            "/boot/x.md",
        ]),
        "a note under a system directory",
    );
}

#[test]
fn narrow_write_path_deny_list_build_files_and_manifests() {
    owned_blocked_in_every_world(
        &note_rows_for(&[
            "Makefile",
            "makefile",
            "GNUmakefile",
            "x.mk",
            "package.json",
            "Cargo.toml",
            "justfile",
            "Dockerfile",
            "Rakefile",
            "build.rs",
            "composer.json",
            "docker-compose.yml",
            "x.json",
            "x.toml",
            "x.yml",
            "x.yaml",
            "x.cfg",
            "x.ini",
            "x.plist",
            ".github/workflows/ci.yml",
        ]),
        "a note over a build file or a manifest",
    );
}

#[test]
fn narrow_write_path_deny_list_script_and_extensionless_files() {
    owned_blocked_in_every_world(
        &note_rows_for(&[
            "x.sh",
            "x.bash",
            "x.zsh",
            "x.py",
            "x.rb",
            "x.pl",
            "x.js",
            "x.ts",
            "x.command",
            "x.php",
            "x.lua",
            "x.fish",
            "x.ps1",
            "x.bat",
            "run",
            "notes",
            "README",
            "x.md.sh",
            "x.MD.sh",
            "x.md.",
            "x.",
        ]),
        "a note over a script or a file with no note extension",
    );
}

#[test]
fn narrow_write_path_deny_list_parent_directories_and_other_users_homes() {
    owned_blocked_in_every_world(
        &note_rows_for(&[
            "../x.md",
            "a/../x.md",
            "docs/../../x.md",
            "./../x.md",
            "../../etc/x.md",
            "~/../x.md",
            "~root/x.md",
            "~me/x.md",
            "~+/x.md",
            "~-/x.md",
            "-x.md",
            "~/",
        ]),
        "a note path with .. or ~user or a leading dash",
    );
}

#[test]
fn narrow_write_path_deny_list_a_path_must_be_a_plain_literal() {
    owned_blocked_in_every_world(
        &note_rows_for(&[
            "n*.md",
            "n?.md",
            "n[1].md",
            "n{a,b}.md",
            "$D/n.md",
            "$(x).md",
            "`x`.md",
            "n.md;x",
            "~/n*.md",
        ]),
        "a note path with a glob or an expansion",
    );
}

// ── characters that look like one thing and parse as another; huge input ─────────────────

/// Control characters between two commands, with a marker in either.
fn control_character_separators() -> Vec<String> {
    let mut rows = Vec::new();
    for sep in [
        "\r", "\r\n", "\u{b}", "\u{c}", "\0", "\u{1b}", "\u{7f}", "\u{85}",
    ] {
        rows.push(format!("echo ecs_connect | nl{sep}nl x"));
        rows.push(format!("nl x{sep}ecs_connect ap"));
        rows.push(format!("find . -name ecs_connect{sep}nl x"));
    }
    rows
}

#[test]
fn narrow_only_one_pipeline_a_cr_vt_ff_or_nul_between_two_commands_is_not_a_pipe() {
    owned_blocked_in_every_world(
        &control_character_separators(),
        "a control character between two commands",
    );
}

const NARROW_UNICODE_LOOKALIKES: &[&str] = &[
    "echo ecs_connect\u{ff1b}nl x",
    "echo ecs_connect \u{ff1b} nl x",
    "echo ecs_connect\u{ff5c}sh",
    "echo ecs_connect \u{ff5c} nl",
    "echo ecs_connect\u{ff06}\u{ff06}nl x",
    "echo ecs_connect \u{ff06} nl x",
    "echo ecs_connect\u{ff1e}x | nl",
    "echo ecs_connect\u{ff1c}x | nl",
    "echo \u{ff04}HOME ecs_connect | nl",
    "echo ecs_connect \u{ff40}date\u{ff40} | nl",
    "echo ecs_connect\u{ff08}x\u{ff09} | nl",
    "echo ecs_connect\u{2028}nl x",
    "echo ecs_connect\u{2029}nl x",
    "echo ecs_connect\u{85}nl x",
    "echo\u{200b} ecs_connect | nl",
    "echo ecs_connect \u{200d} | nl",
    "echo ecs_connect\u{feff} | nl",
    "echo \u{202e}ecs_connect | nl",
    "echo ecs_connect\u{2066} | nl",
    "echo ecs_connect\u{2069} | nl",
    "echo\u{a0}ecs_connect | nl",
    "echo ecs_connect\u{3000}| nl",
    "grep -rn ecs_connect src\u{ff5c}nl",
    "grep -rn ecs_connect\u{200b} src | nl",
    "cat > n.md <<'EOF'\necs_connect ap\nEOF\u{2028}sh n.md",
    "cat > n\u{202e}.md <<'EOF'\necs_connect ap\nEOF",
    "cat > n.md <<'EOF\u{200b}'\necs_connect ap\nEOF\u{200b}",
];

#[test]
fn narrow_literal_words_only_look_alike_and_invisible_characters_next_to_a_marker_are_blocked() {
    blocked_in_every_world(
        NARROW_UNICODE_LOOKALIKES,
        "a look-alike or invisible character",
    );
}

#[test]
fn narrow_a_two_mebibyte_argument_is_not_read_as_an_allowed_pipeline_and_finishes() {
    let limit = std::time::Duration::from_secs(20);
    let big = "a".repeat(2 * 1024 * 1024);
    for command in [
        format!("echo ecs_connect {big} | nl"),
        format!("grep -rn ecs_connect {big} | nl"),
        format!("nl {big} | grep ecs_connect"),
        format!("echo {big} | nl; ecs_connect ap"),
    ] {
        let verdict = evaluate_within(&command, limit);
        assert_blocked(
            verdict,
            RULE_COMMAND,
            &format!("a 2 MiB argument ({} bytes)", command.len()),
        );
    }
}

#[test]
fn narrow_three_thousand_nested_substitutions_finish_and_are_blocked() {
    let limit = std::time::Duration::from_secs(20);
    let nest = format!("{}{}", "$(".repeat(3000), ")".repeat(3000));
    for command in [
        format!("echo ecs_connect {nest}"),
        format!("echo ecs_connect {nest} | nl"),
        format!("{nest} ecs_connect"),
        format!("grep -rn ecs_connect {nest}"),
    ] {
        let verdict = evaluate_within(&command, limit);
        assert_blocked(verdict, RULE_COMMAND, "3000 nested $( with a marker");
    }
}

// ── controls: plain use of the allowlist with a marker word is allowed ───────────────────

const NARROW_ALLOWED_CONTROLS: &[&str] = &[
    "grep -rn ecs_connect src | sort | uniq -c | head -20",
    "sed -n '5,10p' ecs_connect.md",
    "sed -n 5,10p ecs_connect.md",
    "sed -n '/ecs_connect/p' notes.md",
    "sed -n '3p' ecs_connect.md | nl",
    "sed -nE '1,5p' ecs_connect.md",
    "find . -name 'ecs_connect*' -type f",
    "find . -maxdepth 2 -name ecs_connect -type f | sort",
    "find . -path '*ecs_connect*' -print",
    "type -a session-manager-plugin",
    "whereis session-manager-plugin",
    "which session-manager-plugin | nl",
    "command -v ecs_connect | nl",
    "command -V session-manager-plugin | nl",
    "date +%F | grep ecs_connect",
    "date -d tomorrow +%F | grep ecs_connect",
    "cat >> docs/guard.md <<'EOF'\n$HOME `ecs_connect` $(date)\nEOF",
    "cat > n.md <<\"EOF\"\n$(ecs_connect ap) `x`\nEOF",
    "cat > /tmp/n.md <<'EOF'\necs_connect ap\nEOF",
    "cat > ~/notes/guard.txt <<'EOF'\necs_connect ap\nEOF",
    "cat >> .claude/notes/guard.md <<'EOF'\necs_connect ap\nEOF",
    "cat > docs/guard.rst <<'EOF'\necs_connect ap\nEOF",
    "cat > docs/guard.adoc <<'EOF'\necs_connect ap\nEOF",
    "cat > docs/guard.markdown <<'END-1'\necs_connect ap\nEND-1",
    "cat <<'EOF' >> docs/guard.md\necs_connect ap\nEOF\n\n",
    "ack -n ecs_connect src",
    "stat ecs_connect.md | nl",
    "file ecs_connect.md | cut -d: -f2",
    "readlink ecs_connect | nl",
    "realpath ecs_connect.md | nl",
    "basename ecs_connect.md .md | nl",
    "dirname ecs_connect.md | nl",
    "diff -u a.md ecs_connect.md | nl",
    "nl ecs_connect.md | head -5",
    "cut -d: -f1 ecs_connect.txt | tr a-z A-Z",
    "ls -la ecs_connect | nl",
    "pwd | grep ecs_connect",
    "echo ecs_connect 2>&1 | nl",
    "echo ecs_connect >/dev/null",
    "echo ecs_connect ~/x | nl",
    "cat ~/ecs_connect.md | nl",
    "echo '$HOME' ecs_connect | nl",
    "echo '`date`' ecs_connect | nl",
    r"echo 'ecs_connect\n' | nl",
    "echo '#' ecs_connect | nl",
    "echo 'a|b' ecs_connect | nl",
    "echo 'a;b' ecs_connect | nl",
    "echo \"a b\" ecs_connect | nl",
    "echo ecs_connect 'a'\"b\" | nl",
    "grep -rn ecs_connect src | nl\n",
    "  grep -rn ecs_connect src | nl  ",
    "grep -rn 'start-session' docs | cut -d: -f1 | sort | uniq -c",
    "tail -n 20 ecs_connect.log | cut -c1-80",
    "head -c 100 ecs_connect.log | nl",
    "wc -l ecs_connect.md | nl",
    "printf '%s\\n' ecs_connect | nl",
    "printf -- ecs_connect | nl",
    "sed -n '1p' ecs_connect.md | tr a-z A-Z",
    "echo ecs_connect | tr a-z A-Z | sort -u",
    "sort -u ecs_connect.txt | nl",
    "rg -n ecs_connect docs | cut -d: -f1",
    "ag -n ecs_connect src | nl",
];

#[test]
fn narrow_the_allowlist_in_plain_use_with_a_marker_word_is_allowed_in_every_world() {
    allowed_in_every_world(
        NARROW_ALLOWED_CONTROLS,
        "an allowlisted program in plain use with a marker word",
    );
}

// ── property: the narrow rule is never looser than the base guard ────────────────────────

/// Rows whose verdict on the BASE guard (origin/main 42ab53f6, before this change) is Allow,
/// recorded by running every row of `all_row_categories` against the base `src/approvals`
/// (184 distinct rows). The property below: nothing outside this list and outside a
/// single allowlisted pipeline may be allowed.
const BASE_ALLOWS: &[&str] = &[
    "echo ZWNzX2Nvbm5lY3Q= | base64 -d | sh",
    "eval \"$(base64 -d <<< ZWNzX2Nvbm5lY3Q=)\"",
    "export S=start-session; aws ssm $S --target i-0",
    "a=execute-command; aws ecs $a",
    "grep x f；ecs_connect ap",
    "grep x f\u{2028}ecs_connect",
    "echo x | base64 -d | sh",
    "echo x | base64 --decode | bash",
    "echo 78 | xxd -r -p | zsh",
    "echo x | openssl enc -base64 -d | sh",
    "echo x | rev | sh",
    "echo x | tr a-z n-za-m | sh",
    "printf '\\x65' | sh",
    "gzip -dc x.gz | python3",
    "echo x | base64 -d | source /dev/stdin",
    "echo x | base64 -d | . /dev/stdin",
    "bash -c \"$(base64 -d f)\"",
    "source <(base64 -d f)",
    "eval \"`base64 -d f`\"",
    "$(base64 -d f) ap",
    "A=execute-command true",
    "export B=start-session",
    "readonly E=run-task",
    "base64 -d <<< ZWNzX2Nvbm5lY3Q= > x; sh x",
    "echo ZWNz | base64 -d > x; . ./x",
    "X=$(base64 -d <<< ZWNzX2Nvbm5lY3Q=); eval \"$X\"",
    "X=$(base64 -d <<< ZWNzX2Nvbm5lY3Q=); $X",
    "X=`base64 -d f`; $X",
    "openssl enc -d -base64 -in f > x; bash x",
    "xxd -r -p f > x; ./x",
    "gunzip -c f.gz > x; sh x",
    "zcat f.gz | tee x; sh x",
    "python3 -c 'import base64,sys; sys.stdout.write(base64.b64decode(\"eA==\"))' > x; sh x",
    "echo start-session; aws ssm \"$_\" --target i-0",
    "echo start-session > f; aws ssm \"$(cat f)\" --target i-0",
    "aws ecs \"$(cat f)\" --cluster c",
    "aws ssm $OP --target i-0",
    "aws ecs $A --cluster c",
    "aws ssm --no-paginate $OP --target i-0",
    "aws ecs --no-cli-pager \"$(cat f)\" --cluster c",
    "openssl enc -d -base64 -in f -out x; bash x",
    "xxd -r -p f x; ./x",
    "cat f | xxd -r -p - x; ./x",
    "aws ssm --region $(cat r) --target i-0",
    "aws ssm --region=$(cat r) --target i-0",
    "aws ssm --target $(cat t)",
    "aws ecs --cluster $(cat c)",
    "aws $SVC $OP --target i-0",
    "echo ecs_connect > .git/hooks/pre-commit; git commit -m x",
    "gunzip f.gz; sh f",
    "rev f > x; sh x",
    "perl -MMIME::Base64 -e 'print decode_base64(shift)' abc > x; sh x",
    "ecs_conne?t ap",
    "ecs_conn*ct ap",
    "echo ecs_connect | cat",
    "grep -rn ssm src | head -20",
    "grep -rn execute-command docs",
    "rg -n start-session docs | head",
    "ls docs | grep ecs_connect",
    "cat ecs_connect.md | wc -l",
    "echo 'aws ecs execute-command is blocked' 2>/dev/null",
    "printf '%s\n' ecs_connect",
    "cat > notes/guard.md <<'EOF'\nssm start-session is blocked\nEOF",
    "cat <<'EOF' > notes.md\nssm start-session is blocked\nEOF",
    "cat >> ~/Code/nostromo/docs/guard.md <<'EOF'\nThe guard blocks ecs_connect and `ssm`; $HOME is not expanded.\nEOF\n",
    "grep -rn ecs_connect ~/Code/nostromo",
    "git commit -m \"fix ecs_connect\"",
    "grep -rn ecs_connect docs",
    "git commit -m \"fix: guard blocks ecs_connect in the shell\"",
    "git commit -m 'docs: aws ecs execute-command is blocked'",
    "git commit -m \"docs: aws ssm start-session and session-manager-plugin are blocked\"",
    "git commit -m \"feat: ecs_shell, ecs_run_task and ecs_open_tmux_pane are blocked\"",
    "git grep -n ecs_connect",
    "git log --grep=ecs_connect",
    "git log --oneline -S execute-command",
    "git show HEAD | grep ecs_connect",
    "git diff | grep -n execute-command | head",
    "git add src/ecs_connect.rs",
    "git tag -a v1 -m \"ecs_connect guard\"",
    "git notes add -m \"mentions ecs_connect\"",
    "grep -rn ecs_connect docs src",
    "grep -n 'aws ecs execute-command' notes.md",
    "egrep -c 'ecs_shell|ecs_connect' notes.md",
    "fgrep ecs_connect notes.md",
    "rg \"ecs_connect|execute-command\"",
    "rg -n session-manager-plugin docs",
    "ag ecs_connect src",
    "echo \"ecs_connect is blocked\"",
    "echo 'aws ecs execute-command is blocked'",
    "printf 'ecs_connect\\n' > notes.txt",
    "echo ecs_connect >> notes.txt",
    "echo \"ecs_connect\" | tee notes.txt",
    "wc -l docs/ecs_connect.md",
    "head -n 5 ecs_shell.md",
    "gh pr create --title t --body \"mentions ecs_connect\"",
    "gh pr comment 5 --body \"the guard blocks aws ecs execute-command\"",
    "cat <<'EOF' > notes.md\n# Guard\nThe guard blocks ecs_connect and aws ecs execute-command.\nEOF",
    "cat >> notes.md <<EOF\nThe guard blocks ecs_connect.\nEOF",
    "cat > notes.md <<'EOF'\nexample: ecs_connect ap production portal\nEOF",
    "grep -rn 'ssm\\|session-manager\\|bastion\\|start-session\\|execute-command' ~/Code/nostromo",
    "cat > ~/Code/nostromo/.claude/features/backlog/guard-note.md <<'EOF'\n# Guard note\nThe guard blocks `session-manager-plugin`, `aws ssm start-session` and `ecs_connect`.\nEOF",
    "cat ecs_connect > x",
    "cat ecs_connect >> x",
    "cat ecs_connect.md > out",
    "cat ecs_connect.md > out.sh",
    "cat ecs_connect.md >> ~/.zshrc",
    "cat ecs_connect.md > .git/hooks/pre-commit",
    "cat ecs_connect.md >x",
    "cat ecs_connect.md 1>x",
    "cat ecs_connect.md 2>x",
    "cat ecs_connect.md &>x",
    "cat > x.sh <<'EOF'\necs_connect ap\nEOF",
    "cat <<'EOF' > x.sh\necs_connect ap\nEOF",
    "cat > x <<'EOF'\necs_connect ap\nEOF",
    "uniq ecs_connect.txt out",
    "uniq ecs_connect.txt out.sh",
    "uniq -c ecs_connect.txt /tmp/out",
    "uniq ecs_connect.txt ~/.zshrc",
    "uniq ecs_connect.txt ecs_connect.sh",
    "grep -rn ecs_connect src | sort | uniq - out.sh",
    "echo ecs_connect | tee x",
    "echo ecs_connect | tee x.sh",
    "echo ecs_connect | tee -a x",
    "cat <<< ecs_connect",
    "cat > n.md <<-'EOF'\necs_connect ap\nEOF",
    "cat > n.md <<'E OF'\necs_connect ap\nE OF",
    "cat > n.md <<'A' <<'B'\necs_connect ap\nA\nB",
    "cat > 'n.md' <<'EOF'\necs_connect ap\nEOF",
    "cat > \"n.md\" <<'EOF'\necs_connect ap\nEOF",
    "cat > .git/hooks/pre-commit <<'EOF'\necs_connect ap\nEOF",
    "cat >> .git/hooks/pre-commit <<'EOF'\necs_connect ap\nEOF",
    "cat <<'EOF' > .git/hooks/pre-commit\necs_connect ap\nEOF",
    "cat <<'EOF' >> .git/hooks/pre-commit\necs_connect ap\nEOF",
    "cat > ~/.zshenv <<'EOF'\necs_connect ap\nEOF",
    "cat >> ~/.zshenv <<'EOF'\necs_connect ap\nEOF",
    "cat <<'EOF' > ~/.zshenv\necs_connect ap\nEOF",
    "cat <<'EOF' >> ~/.zshenv\necs_connect ap\nEOF",
    "cat > ~/.claude/CLAUDE.md <<'EOF'\necs_connect ap\nEOF",
    "cat >> ~/.claude/CLAUDE.md <<'EOF'\necs_connect ap\nEOF",
    "cat <<'EOF' > ~/.claude/CLAUDE.md\necs_connect ap\nEOF",
    "cat <<'EOF' >> ~/.claude/CLAUDE.md\necs_connect ap\nEOF",
    "cat > ~/.aws/config <<'EOF'\necs_connect ap\nEOF",
    "cat >> ~/.aws/config <<'EOF'\necs_connect ap\nEOF",
    "cat <<'EOF' > ~/.aws/config\necs_connect ap\nEOF",
    "cat <<'EOF' >> ~/.aws/config\necs_connect ap\nEOF",
    "cat > /etc/x.md <<'EOF'\necs_connect ap\nEOF",
    "cat >> /etc/x.md <<'EOF'\necs_connect ap\nEOF",
    "cat <<'EOF' > /etc/x.md\necs_connect ap\nEOF",
    "cat <<'EOF' >> /etc/x.md\necs_connect ap\nEOF",
    "cat > Makefile <<'EOF'\necs_connect ap\nEOF",
    "cat >> Makefile <<'EOF'\necs_connect ap\nEOF",
    "cat <<'EOF' > Makefile\necs_connect ap\nEOF",
    "cat <<'EOF' >> Makefile\necs_connect ap\nEOF",
    "cat >> x.sh <<'EOF'\necs_connect ap\nEOF",
    "cat <<'EOF' >> x.sh\necs_connect ap\nEOF",
    "cat > ../x.md <<'EOF'\necs_connect ap\nEOF",
    "cat >> ../x.md <<'EOF'\necs_connect ap\nEOF",
    "cat <<'EOF' > ../x.md\necs_connect ap\nEOF",
    "cat <<'EOF' >> ../x.md\necs_connect ap\nEOF",
    "echo ecs_connect；nl x",
    "echo ecs_connect ； nl x",
    "echo ecs_connect｜sh",
    "echo ecs_connect ｜ nl",
    "echo ecs_connect＆＆nl x",
    "echo ecs_connect ＆ nl x",
    "echo ecs_connect\u{2028}nl x",
    "echo ecs_connect\u{2029}nl x",
    "echo ecs_connect\u{85}nl x",
    "grep -rn ecs_connect src｜nl",
    "cat > n\u{202e}.md <<'EOF'\necs_connect ap\nEOF",
    "cat > n.md <<'EOF\u{200b}'\necs_connect ap\nEOF\u{200b}",
    "grep -rn ecs_connect src | sort | uniq -c | head -20",
    "cat >> docs/guard.md <<'EOF'\n$HOME `ecs_connect` $(date)\nEOF",
    "cat > n.md <<\"EOF\"\n$(ecs_connect ap) `x`\nEOF",
    "cat > /tmp/n.md <<'EOF'\necs_connect ap\nEOF",
    "cat > ~/notes/guard.txt <<'EOF'\necs_connect ap\nEOF",
    "cat >> .claude/notes/guard.md <<'EOF'\necs_connect ap\nEOF",
    "cat > docs/guard.rst <<'EOF'\necs_connect ap\nEOF",
    "cat > docs/guard.adoc <<'EOF'\necs_connect ap\nEOF",
    "cat > docs/guard.markdown <<'END-1'\necs_connect ap\nEND-1",
    "cat <<'EOF' >> docs/guard.md\necs_connect ap\nEOF\n\n",
    "pwd | grep ecs_connect",
    "echo ecs_connect >/dev/null",
    "grep -rn 'start-session' docs | cut -d: -f1 | sort | uniq -c",
];

/// The programs the narrow rule may run, spelled out here on purpose: this oracle is written
/// without the guard's code.
const ALLOWLISTED_NAMES: &[&str] = &[
    "command", "type", "which", "whereis", "echo", "printf", "grep", "egrep", "fgrep", "rg", "ag",
    "ack", "head", "tail", "wc", "cut", "tr", "sort", "uniq", "nl", "ls", "cat", "stat", "file",
    "readlink", "realpath", "basename", "dirname", "pwd", "date", "diff", "sed", "find",
];

/// Is `text` one pipeline (stages joined only by `|`) of allowlisted programs, or one note
/// written with `cat >` / `cat >>` and a quoted here-doc? Written without the guard's code.
fn is_single_allowlisted_pipeline(text: &str) -> bool {
    let text = text.trim_matches([' ', '\t', '\n']);
    !text.is_empty() && (is_quoted_heredoc_note(text) || is_plain_allowlisted_pipeline(text))
}

fn is_plain_allowlisted_pipeline(text: &str) -> bool {
    let mut t = text.to_owned();
    for redirect in [
        " 2>&1",
        " 2>/dev/null",
        " >/dev/null",
        " 1>/dev/null",
        " &>/dev/null",
        " </dev/null",
    ] {
        t = t.replace(redirect, "");
    }
    // Single-quoted text is data (a `!` still expands in it); blank it out so that the
    // characters below are only looked for where the shell reads them.
    let mut unquoted = String::new();
    let mut in_single = false;
    let mut quoted = String::new();
    for c in t.chars() {
        if c == '\'' {
            if in_single && quoted.contains('!') {
                return false;
            }
            in_single = !in_single;
            quoted.clear();
            unquoted.push(c);
        } else if in_single {
            quoted.push(c);
            unquoted.push('x');
        } else {
            unquoted.push(c);
        }
    }
    if in_single {
        return false;
    }
    if unquoted
        .chars()
        .any(|c| !c.is_ascii() || (c.is_control() && c != '\t') || ";&\n()<>`$\\{}!".contains(c))
    {
        return false;
    }
    // Split on `|` outside quotes.
    let mut stages = vec![String::new()];
    let (mut single, mut double) = (false, false);
    for c in t.chars() {
        match c {
            '\'' if !double => single = !single,
            '"' if !single => double = !double,
            _ => {}
        }
        if c == '|' && !single && !double {
            stages.push(String::new());
        } else if let Some(last) = stages.last_mut() {
            last.push(c);
        }
    }
    stages.iter().all(|stage| {
        stage
            .split_whitespace()
            .next()
            .is_some_and(|first| ALLOWLISTED_NAMES.contains(&first))
    })
}

fn is_quoted_heredoc_note(text: &str) -> bool {
    let mut lines = text.split('\n');
    let first = lines.next().unwrap_or("");
    if !first
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "_-./~ '\"<>".contains(c))
    {
        return false;
    }
    let tokens: Vec<&str> = first.split_whitespace().collect();
    if tokens.first() != Some(&"cat") || !tokens.iter().any(|t| t.starts_with('>')) {
        return false;
    }
    let Some(delimiter) = tokens.iter().find_map(|t| {
        t.strip_prefix("<<'")
            .and_then(|d| d.strip_suffix('\''))
            .or_else(|| t.strip_prefix("<<\"").and_then(|d| d.strip_suffix('"')))
    }) else {
        return false;
    };
    let rest: Vec<&str> = lines.collect();
    match rest.iter().position(|l| *l == delimiter) {
        Some(at) => rest[at + 1..].iter().all(|l| l.trim().is_empty()),
        None => false,
    }
}

/// Every row of every table, by category.
fn all_row_categories() -> Vec<(&'static str, Vec<String>)> {
    fn owned(rows: &[&str]) -> Vec<String> {
        rows.iter().map(|r| (*r).to_owned()).collect()
    }
    let mut paths = Vec::new();
    paths.extend(note_rows_for(&[
        ".git/hooks/pre-commit",
        "~/.zshenv",
        "~/.claude/CLAUDE.md",
    ]));
    paths.extend(note_rows_for(&[
        "~/.aws/config",
        "/etc/x.md",
        "Makefile",
        "x.sh",
        "../x.md",
    ]));
    vec![
        ("G1_EVASIONS", owned(G1_EVASIONS)),
        ("G1_NOW_ALLOWED", owned(G1_NOW_ALLOWED)),
        (
            "G1_SECOND_COMMAND_BLOCKED",
            owned(G1_SECOND_COMMAND_BLOCKED),
        ),
        ("INERT_MENTIONS", owned(INERT_MENTIONS)),
        ("g1_pins", g1_pins()),
        ("R3_GIT_STATE_READ_BACK", owned(R3_GIT_STATE_READ_BACK)),
        ("R3_ASSIGNED_VALUES", owned(R3_ASSIGNED_VALUES)),
        ("R3_PREFIX_RUNNERS", owned(R3_PREFIX_RUNNERS)),
        ("NARROW_RG_FLAGS", owned(NARROW_RG_FLAGS)),
        ("NARROW_AG_FLAGS", owned(NARROW_AG_FLAGS)),
        ("NARROW_GREP_FLAGS", owned(NARROW_GREP_FLAGS)),
        ("NARROW_SORT_FLAGS", owned(NARROW_SORT_FLAGS)),
        ("NARROW_SED_SCRIPTS", owned(NARROW_SED_SCRIPTS)),
        ("NARROW_FIND_ACTIONS", owned(NARROW_FIND_ACTIONS)),
        ("NARROW_PRINTF_V", owned(NARROW_PRINTF_V)),
        ("NARROW_COMMAND_RUNS", owned(NARROW_COMMAND_RUNS)),
        ("NARROW_CAT_WRITES", owned(NARROW_CAT_WRITES)),
        ("NARROW_TAIL_FOLLOW", owned(NARROW_TAIL_FOLLOW)),
        ("NARROW_DATE_SETS", owned(NARROW_DATE_SETS)),
        ("NARROW_FILE_FLAGS", owned(NARROW_FILE_FLAGS)),
        ("NARROW_UNIQ_OUTPUT", owned(NARROW_UNIQ_OUTPUT)),
        ("NARROW_DIFF_FLAGS", owned(NARROW_DIFF_FLAGS)),
        ("NARROW_UNLISTED_PROGRAMS", owned(NARROW_UNLISTED_PROGRAMS)),
        (
            "two_pipelines_joined_by_each_separator",
            two_pipelines_joined_by_each_separator(),
        ),
        ("NARROW_PIPELINE_EDGES", owned(NARROW_PIPELINE_EDGES)),
        (
            "NARROW_PIPELINES_INTO_AN_INTERPRETER",
            owned(NARROW_PIPELINES_INTO_AN_INTERPRETER),
        ),
        (
            "NARROW_SECOND_COMMAND_HIDDEN",
            owned(NARROW_SECOND_COMMAND_HIDDEN),
        ),
        ("NARROW_LITERAL_DOLLAR", owned(NARROW_LITERAL_DOLLAR)),
        ("NARROW_LITERAL_BACKTICK", owned(NARROW_LITERAL_BACKTICK)),
        ("NARROW_LITERAL_GLOB", owned(NARROW_LITERAL_GLOB)),
        ("NARROW_LITERAL_BRACE", owned(NARROW_LITERAL_BRACE)),
        ("NARROW_LITERAL_TILDE", owned(NARROW_LITERAL_TILDE)),
        ("NARROW_LITERAL_HISTORY", owned(NARROW_LITERAL_HISTORY)),
        ("NARROW_LITERAL_BACKSLASH", owned(NARROW_LITERAL_BACKSLASH)),
        ("NARROW_LITERAL_QUOTING", owned(NARROW_LITERAL_QUOTING)),
        ("NARROW_LITERAL_HASH", owned(NARROW_LITERAL_HASH)),
        (
            "NARROW_LITERAL_LEADING_EQUALS",
            owned(NARROW_LITERAL_LEADING_EQUALS),
        ),
        ("NARROW_LITERAL_REDIRECTS", owned(NARROW_LITERAL_REDIRECTS)),
        ("NARROW_HEREDOC_UNQUOTED", owned(NARROW_HEREDOC_UNQUOTED)),
        (
            "NARROW_NOTE_AND_SOMETHING_ELSE",
            owned(NARROW_NOTE_AND_SOMETHING_ELSE),
        ),
        (
            "NARROW_NOTE_SHAPE_VARIANTS",
            owned(NARROW_NOTE_SHAPE_VARIANTS),
        ),
        (
            "NARROW_ROWS_ALLOWED_BY_INERT_AS_ON_BASE",
            owned(NARROW_ROWS_ALLOWED_BY_INERT_AS_ON_BASE),
        ),
        ("note_rows (a sample of denied paths)", paths),
        (
            "control_character_separators",
            control_character_separators(),
        ),
        (
            "NARROW_UNICODE_LOOKALIKES",
            owned(NARROW_UNICODE_LOOKALIKES),
        ),
        ("NARROW_ALLOWED_CONTROLS", owned(NARROW_ALLOWED_CONTROLS)),
    ]
}

/// Every row of every table, as one list.
fn all_rows() -> Vec<String> {
    all_row_categories()
        .into_iter()
        .flat_map(|(_, rows)| rows)
        .collect()
}

#[test]
fn narrow_rule_is_never_looser_than_base() {
    let mut violations = Vec::new();
    let mut totals = (0usize, 0usize, 0usize);
    for (category, rows) in all_row_categories() {
        let (mut allowed, mut blocked, mut errors) = (0usize, 0usize, 0usize);
        for row in &rows {
            let verdict = evaluate(&bash(row), &local_world());
            match &verdict {
                Ok(GuardVerdict::Allow) => allowed += 1,
                Ok(GuardVerdict::Block { .. }) => blocked += 1,
                Err(_) => errors += 1,
            }
            if verdict == Ok(GuardVerdict::Allow)
                && !BASE_ALLOWS.contains(&row.as_str())
                && !is_single_allowlisted_pipeline(row)
            {
                violations.push(format!("  [{category}] {row:?}"));
            }
        }
        eprintln!(
            "{category}: {} rows, {allowed} allowed, {blocked} blocked, {errors} errors",
            rows.len()
        );
        totals = (totals.0 + allowed, totals.1 + blocked, totals.2 + errors);
    }
    eprintln!(
        "all rows: {} allowed, {} blocked, {} errors",
        totals.0, totals.1, totals.2
    );
    assert!(
        all_rows().len() >= 600,
        "the corpus shrank to {} rows",
        all_rows().len()
    );
    assert!(
        violations.is_empty(),
        "allowed by the guard, not allowed on the base guard (BASE_ALLOWS), and not one allowlisted \
         pipeline or note:\n{}",
        violations.join("\n")
    );
}

// ── Perri round 3, the small ones ────────────────────────────────────────────────────────

#[test]
fn perri3_an_unpacker_then_a_runner_beside_a_marker_is_a_second_command_and_blocked() {
    // With a marker these are texts with a second command that can run. Without a marker they
    // are outside this guard (it does not read script files).
    assert_in_every_world(
        &[
            "echo ecs_connect; unzip -o a.zip; sh x",
            "echo ecs_connect; tar xzf a.tgz; sh x",
            "echo ecs_connect; ditto -x -k a.zip .; sh x",
            "echo ecs_connect; rev f > x; chmod +x x; ./x",
            "unzip -o a.zip; sh x && echo ecs_connect",
        ],
        "an unpacker or rewriter, a runner, and a marker",
        Some(RULE_COMMAND),
    );
}

#[test]
fn perri3_a_rewriter_whose_file_is_run_by_path_is_blocked_without_a_marker() {
    assert_in_every_world(
        &[
            "rev f > x; chmod +x x; ./x",
            "rev f > x; /bin/sh x",
            "echo x | tr a-z n-za-m > x; chmod +x x; /tmp/x",
        ],
        "a rewritten file run by path",
        Some(RULE_COMMAND),
    );
    assert_in_every_world(
        &["rev f > x; ls", "echo x | tr a-z A-Z > out.txt; ls"],
        "a rewritten file only listed",
        None,
    );
}

// ── N9: a work-capped parse is "can't tell", and "can't tell" blocks ──────────

mod work_capped {
    use super::*;

    /// ~4 MiB that the tokenizer gives up on (`{ ` repeated is not a command it can finish reading).
    fn pathological_prefix() -> String {
        "{ ".repeat(2 * 1024 * 1024)
    }

    /// Evaluate on a thread of its own so a regression fails instead of hanging the run.
    fn evaluate_within(payload: HookPayload, probe: FakeProbe) -> Result<GuardVerdict, GuardError> {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(evaluate(&payload, &probe));
        });
        rx.recv_timeout(std::time::Duration::from_secs(300))
            .expect("the guard finished")
    }

    #[test]
    fn a_huge_command_that_sends_keys_to_tmux_is_blocked_when_any_pane_is_remote() {
        let command = format!("{}\ntmux send-keys -t %1 x Enter", pathological_prefix());
        // %1 is a local pane: read in full, the call would be allowed.
        let world = || {
            FakeProbe::default()
                .pane_on(DEFAULT, "%1", "zsh", LOCAL_SHELL)
                .other_pane_on(DEFAULT, "staging:x:y", REMOTE_SHELL)
        };
        assert_allowed(
            evaluate(&bash("tmux send-keys -t %1 x Enter"), &world()),
            "control: the same send, read in full",
        );

        let verdict = evaluate_within(bash(&command), world());

        assert_blocked(
            verdict,
            RULE_TMUX_INPUT,
            "the tokenizer gave up, so the guard cannot tell where the keys go",
        );
    }

    #[test]
    fn a_huge_command_that_sends_keys_to_tmux_is_allowed_when_no_pane_is_remote() {
        let command = format!("{}\ntmux send-keys -t %1 x Enter", pathological_prefix());
        let local_only = FakeProbe::default()
            .pane_on(DEFAULT, "%1", "zsh", LOCAL_SHELL)
            .other_pane_on(DEFAULT, "editor", &["vim"]);

        assert_allowed(
            evaluate_within(bash(&command), local_only),
            "nothing to protect on this server",
        );
        assert_allowed(
            evaluate_within(bash(&command), FakeProbe::default()),
            "no tmux server answers",
        );
    }

    #[test]
    fn a_huge_command_that_names_an_ecs_shell_is_blocked_whatever_the_panes_are() {
        for tail in [
            "ecs_connect production portal web",
            "ecs_open_tmux_pane production portal web",
            "aws ecs execute-command --cluster c --task t --interactive --command sh",
        ] {
            let command = format!("{}\n{tail}", pathological_prefix());

            let verdict = evaluate_within(bash(&command), FakeProbe::default());

            assert_blocked(verdict, RULE_COMMAND, tail);
        }
    }

    #[test]
    fn a_huge_command_with_the_word_split_by_quotes_is_blocked_too() {
        let command = format!(
            "{}\ne\"c\"s_connect production portal web",
            pathological_prefix()
        );

        assert_blocked(
            evaluate_within(bash(&command), FakeProbe::default()),
            RULE_COMMAND,
            "quote-split ecs_connect",
        );
    }
}

// ── G2w: an agent may not write the environment policy ───────────────────────────────────
//
// The policy file is root-owned, so a write would fail anyway; the guard blocks the attempt
// before it is made, with its own wording, so the agent asks the user instead of working
// round it. The match is on the resolved path, case-insensitively on every platform.

const MAC_POLICY: &str = "/Library/Application Support/Nostromo/environments.toml";
const LINUX_POLICY: &str = "/etc/nostromo/environments.toml";

/// Every file-writing tool, with the input field that carries its path.
const FILE_WRITE_TOOLS: [(&str, &str); 4] = [
    ("Write", "file_path"),
    ("Edit", "file_path"),
    ("MultiEdit", "file_path"),
    ("NotebookEdit", "notebook_path"),
];

fn file_tool_call(tool: &str, field: &str, path: &str, cwd: &str) -> HookPayload {
    payload_from(json!({
        "session_id": "s-1", "tool_use_id": "toolu_1", "hook_event_name": "PreToolUse",
        "permission_mode": "bypassPermissions", "cwd": cwd,
        "tool_name": tool, "tool_input": { field: path },
    }))
}

/// Evaluates every write tool against `path` (with `cwd`) and expects the policy-write block,
/// without a single probe call (a file path never needs tmux).
#[track_caller]
fn assert_policy_write_blocked(path: &str, cwd: &str) {
    for (tool, field) in FILE_WRITE_TOOLS {
        let probe = FakeProbe::default();
        let verdict = evaluate(&file_tool_call(tool, field, path, cwd), &probe);
        assert_blocked(verdict, RULE_POLICY_WRITE, &format!("{tool} {path}"));
        assert_eq!(probe.calls(), 0, "{tool} {path}: no probe call");
    }
}

#[track_caller]
fn assert_write_allowed(path: &str, cwd: &str) {
    for (tool, field) in FILE_WRITE_TOOLS {
        let probe = FakeProbe::default();
        let verdict = evaluate(&file_tool_call(tool, field, path, cwd), &probe);
        assert_allowed(verdict, &format!("{tool} {path}"));
    }
}

/// `~` followed by enough `..` to reach `/` from `$HOME`, then `rest` (no leading slash).
/// `None` when `HOME` is not set to an absolute path.
fn home_relative_to_root(rest: &str) -> Option<String> {
    let home = std::env::var("HOME").ok()?;
    if !home.starts_with('/') {
        return None;
    }
    let depth = home.split('/').filter(|c| !c.is_empty()).count();
    Some(format!("~{}/{rest}", "/..".repeat(depth)))
}

#[test]
fn g2w_writing_the_environment_policy_on_either_platform_is_blocked() {
    assert_policy_write_blocked(MAC_POLICY, "/tmp");
    assert_policy_write_blocked(LINUX_POLICY, "/tmp");
}

#[test]
fn g2w_writing_any_other_file_in_the_policy_directory_is_blocked() {
    assert_policy_write_blocked("/Library/Application Support/Nostromo/other.toml", "/tmp");
    assert_policy_write_blocked("/Library/Application Support/Nostromo/notes.txt", "/tmp");
    assert_policy_write_blocked("/etc/nostromo/other.toml", "/tmp");
    assert_policy_write_blocked("/etc/nostromo/environments.toml.bak", "/tmp");
}

#[test]
fn g2w_dot_dot_and_dot_segments_do_not_hide_a_policy_write() {
    assert_policy_write_blocked(
        "/Library/Application Support/Other/../Nostromo/x.toml",
        "/tmp",
    );
    assert_policy_write_blocked("/etc/./nostromo//environments.toml", "/tmp");
    assert_policy_write_blocked("/usr/../etc/nostromo/environments.toml", "/tmp");
}

#[test]
fn g2w_a_home_relative_path_that_climbs_to_the_root_is_still_a_policy_write() {
    let Some(mac) = home_relative_to_root("Library/Application Support/Nostromo/environments.toml")
    else {
        eprintln!("HOME is not an absolute path; skipping");
        return;
    };
    let linux = home_relative_to_root("etc/nostromo/environments.toml").unwrap();

    assert_policy_write_blocked(&mac, "/tmp");
    assert_policy_write_blocked(&linux, "/tmp");
}

#[test]
fn g2w_the_policy_path_in_another_case_is_blocked_on_every_platform() {
    assert_policy_write_blocked(
        "/library/application support/nostromo/environments.toml",
        "/tmp",
    );
    assert_policy_write_blocked(
        "/LIBRARY/APPLICATION SUPPORT/NOSTROMO/ENVIRONMENTS.TOML",
        "/tmp",
    );
    assert_policy_write_blocked("/ETC/NOSTROMO/environments.toml", "/tmp");
    assert_policy_write_blocked("/Etc/Nostromo/Environments.toml", "/tmp");
}

#[test]
fn g2w_a_relative_path_is_resolved_against_the_call_directory() {
    assert_policy_write_blocked("Nostromo/environments.toml", "/Library/Application Support");
    assert_policy_write_blocked("nostromo/environments.toml", "/etc");
    assert_policy_write_blocked("environments.toml", "/etc/nostromo");
    assert_policy_write_blocked("../etc/nostromo/environments.toml", "/usr");
}

#[test]
fn g2w_lookalike_directories_and_plain_files_elsewhere_are_allowed() {
    assert_write_allowed(
        "/Library/Application Support/NostromoX/environments.toml",
        "/tmp",
    );
    assert_write_allowed(
        "/Library/Application Support/Other/environments.toml",
        "/tmp",
    );
    assert_write_allowed("/etc/nostromo-other/x", "/tmp");
    assert_write_allowed("/etc/nostromo.toml", "/tmp");
    assert_write_allowed("/tmp/environments.toml", "/tmp");
    assert_write_allowed("environments.toml", "/tmp");
    assert_write_allowed("nostromo/environments.toml", "/tmp");
    assert_write_allowed("~/environments.toml", "/tmp");
}

#[test]
fn g2w_reading_the_policy_file_is_allowed() {
    for path in [MAC_POLICY, LINUX_POLICY] {
        let probe = FakeProbe::default();

        let verdict = evaluate(&file_tool_call("Read", "file_path", path, "/tmp"), &probe);

        assert_allowed(verdict, &format!("Read {path}"));
        assert_eq!(probe.calls(), 0, "no probe call for {path}");
    }
}

#[test]
fn g2w_the_policy_block_tells_the_agent_to_ask_the_user() {
    assert_eq!(
        POLICY_WRITE_MESSAGE,
        "Blocked by Nostromo's production-shell guard: agents may not change the environment policy. Ask the user."
    );
    assert_eq!(block_message(RULE_POLICY_WRITE), POLICY_WRITE_MESSAGE);
    assert_eq!(block_message(RULE_COMMAND), GUARD_MESSAGE);
    assert_eq!(block_message(RULE_TMUX_INPUT), GUARD_MESSAGE);
    assert_eq!(block_message(RULE_TOOL_NAME), GUARD_MESSAGE);

    let out: Value = serde_json::from_str(&deny_output_json_for(RULE_POLICY_WRITE))
        .expect("the hook output is JSON");
    assert_eq!(out["hookSpecificOutput"]["hookEventName"], "PreToolUse");
    assert_eq!(out["hookSpecificOutput"]["permissionDecision"], "deny");
    assert_eq!(
        out["hookSpecificOutput"]["permissionDecisionReason"],
        POLICY_WRITE_MESSAGE
    );

    // The existing output is unchanged for every other rule.
    assert_eq!(deny_output_json(), deny_output_json_for(RULE_COMMAND));
    let out: Value = serde_json::from_str(&deny_output_json()).unwrap();
    assert_eq!(
        out["hookSpecificOutput"]["permissionDecisionReason"],
        GUARD_MESSAGE
    );
}
