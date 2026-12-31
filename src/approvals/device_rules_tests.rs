//! The governing rule of device approvals, from outside `deny_only_for` and
//! `card_for`: a phone may Allow only what it was shown in full, and nothing
//! that changes what future prompts are needed.
//!
//! * the size limits are measured on the request, never on its display;
//! * a request whose display is not the exact rebuild of its input is never
//!   Allow-able;
//! * a file tool's write to Claude's or Nostromo's own settings is
//!   `settings_write` by its target, whatever reason the CLI gave; a command or
//!   another tool that only names a protected item is `protected_target`, with
//!   the item's name from a closed list;
//! * which requests a device may Allow is pinned by hand, apart from the reason
//!   shown;
//! * a Bash field other than `command` is on the card and in the digest, or
//!   makes the card Deny-only;
//! * a remote or production command is `remote_command`, wherever in the text the
//!   evidence is; a command that is only impossible to check is `unchecked_command`;
//! * the order in which the Deny-only kinds win.

use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::device::{
    card_digest, card_fits_a_wrist, card_for, card_safe, deny_only_for, line_orig, DenyOnly,
    PHONE_MAX_LINES, PHONE_MAX_SCALARS, WATCH_ALLOWABLE_TOOLS, WATCH_MAX_LINE_SCALARS,
    WATCH_MAX_SIGNED_SCALARS,
};
use super::device_rules::{protected_path, request_size, ProtectedName, MAX_EXTRA_CHARS};
use super::display::{ApprovalDisplay, COMMAND_TOO_LARGE_LINE};
use super::request::{McpTool, ToolKind};
use super::wire::{ApprovalPreviewWire, ApprovalRequestWire, DeviceNonce, PreviewState};
use crate::ipc::devices::DeviceKind;

const CWD: &str = "/Users/x/repo";
const TOKEN: &str = "ghp_a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8";

// ── builders ──────────────────────────────────────────────────────────────────

/// A held request as the broker would hold it: the display is the real build
/// of the input, the reason is `ask_rule`.
fn request(tool: &str, input: Value) -> ApprovalRequestWire {
    request_in(tool, input, Some(CWD), "ask_rule")
}

fn request_in(tool: &str, input: Value, cwd: Option<&str>, reason: &str) -> ApprovalRequestWire {
    let kind = ToolKind::of(tool);
    let mut req: ApprovalRequestWire = serde_json::from_value(json!({
        "request_id": "req-rules",
        "tag": "t",
        "tool_use_id": "tu-1",
        "agent": { "name": "Cody" },
        "tool_name": tool,
        "display_name": tool,
        "tool_kind": kind,
        "input": input,
        "display": ApprovalDisplay::build(kind, &input),
        "cwd": cwd,
        "reason": { "kind": reason, "text": "r" },
        "flags": {
            "default_to_no": false,
            "suppress_always_allow_rule": false,
            "requires_user_interaction": false,
            "classifier_approvable": false
        },
        "options": ["allow_once", "deny", "deny_and_stop", "deny_with_note"],
        "created_at_ms": 1_733_400_000_000u64,
        "deadline_at_ms": 1_733_400_900_000u64
    }))
    .unwrap();
    req.device_nonce = DeviceNonce::new("AAAAAAAAAAAAAAAAAAAAAA");
    req
}

fn bash(command: &str) -> ApprovalRequestWire {
    request("Bash", json!({ "command": command }))
}

fn bash_with(command: &str, extras: Value) -> ApprovalRequestWire {
    let mut input = json!({ "command": command });
    for (k, v) in extras.as_object().unwrap() {
        input[k] = v.clone();
    }
    request("Bash", input)
}

fn bash_because(command: &str, reason: &str) -> ApprovalRequestWire {
    request_in("Bash", json!({ "command": command }), Some(CWD), reason)
}

fn only(req: &ApprovalRequestWire) -> Option<DenyOnly> {
    deny_only_for(DeviceKind::Iphone, req)
}

fn extras_of(req: &ApprovalRequestWire) -> Vec<(String, String)> {
    card_for(DeviceKind::Iphone, req)
        .extras
        .into_iter()
        .map(|e| (e.name, e.value))
        .collect()
}

/// `command` that is exactly `n` Unicode scalars (no newline in it).
fn echo_of(n: usize) -> String {
    format!("echo {}", "a".repeat(n - "echo ".len()))
}

/// A file tool's request for `path`, from `cwd`, for a prompt the CLI gave `reason` for.
fn file_tool(tool: &str, path: &str, cwd: &str, reason: &str) -> ApprovalRequestWire {
    let input = match tool {
        "Write" => json!({ "file_path": path, "content": "x" }),
        "Edit" => json!({ "file_path": path, "old_string": "a", "new_string": "b" }),
        "MultiEdit" => json!({
            "file_path": path,
            "edits": [{ "old_string": "a", "new_string": "b" }]
        }),
        "NotebookEdit" => json!({ "notebook_path": path, "new_source": "x" }),
        other => panic!("not a file tool: {other}"),
    };
    request_in(tool, input, Some(cwd), reason)
}

const FILE_TOOLS: [&str; 4] = ["Write", "Edit", "MultiEdit", "NotebookEdit"];
const REASONS: [&str; 4] = ["ask_rule", "other", "safety_check", "settings_write"];

// ═════════════════════════════════════════════════════════════════════════════
// too_long is measured on the request
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn a_command_far_over_the_limit_is_too_long_and_none_of_its_text_is_sent() {
    for (name, command) in [
        ("40,000 chars", echo_of(40_000)),
        ("exactly 32 KiB", echo_of(32 * 1024)),
        ("32 KiB + 1 byte", echo_of(32 * 1024 + 1)),
        // Too long wins over the remote-command rule: it is not "ssh", it is not shown.
        (
            "an ssh command of 40,000 chars",
            format!("ssh h {}", "a".repeat(40_000)),
        ),
    ] {
        let req = bash(&command);
        assert_eq!(only(&req), Some(DenyOnly::TooLong), "{name}");
        let card = card_for(DeviceKind::Iphone, &req);
        assert!(card.text_omitted, "{name}");
        assert!(card.display.lines.is_empty(), "{name}: no text is sent");
        assert_eq!(card.deny_only, Some(DenyOnly::TooLong), "{name}");
        assert!(card_safe(&card), "{name}");
    }
}

#[test]
fn a_command_over_32_kib_is_shown_as_a_placeholder_and_is_never_allowable() {
    let command = echo_of(32 * 1024 + 1);
    assert_eq!(command.len(), 32 * 1024 + 1);
    let req = bash(&command);
    assert_eq!(
        req.display.lines[0].segments[0].text, COMMAND_TOO_LARGE_LINE,
        "the display of such a command is the placeholder"
    );
    assert_eq!(only(&req), Some(DenyOnly::TooLong));
    // The placeholder is not the command, wherever it came from: a small
    // command with that display is refused too.
    let mut small = bash("ls");
    small.display = req.display.clone();
    assert_eq!(only(&small), Some(DenyOnly::TooLong));
}

#[test]
fn the_limits_are_4000_scalars_and_80_lines_and_a_newline_is_not_a_scalar() {
    assert_eq!(only(&bash(&echo_of(PHONE_MAX_SCALARS))), None);
    assert_eq!(
        only(&bash(&echo_of(PHONE_MAX_SCALARS + 1))),
        Some(DenyOnly::TooLong)
    );
    // Two lines of 2,000 scalars: 4,000 scalars, one newline between them.
    let two = |a: usize, b: usize| format!("{}\n{}", "a".repeat(a), "b".repeat(b));
    assert_eq!(only(&bash(&two(2_000, 2_000))), None);
    assert_eq!(only(&bash(&two(2_001, 2_000))), Some(DenyOnly::TooLong));

    let lines = |n: usize| vec!["echo a"; n].join("\n");
    assert_eq!(only(&bash(&lines(PHONE_MAX_LINES))), None);
    assert_eq!(
        only(&bash(&lines(PHONE_MAX_LINES + 1))),
        Some(DenyOnly::TooLong)
    );
}

#[test]
fn the_size_of_a_request_is_its_scalars_without_newlines_and_its_lines() {
    assert_eq!(request_size(&bash(&echo_of(4_000))), (4_000, 1));
    assert_eq!(request_size(&bash("echo a\necho b\n")), (12, 3));
}

#[test]
fn the_limits_count_scalars_not_bytes() {
    let wide = |n: usize| format!("echo {}", "\u{1F600}".repeat(n - 5));
    let at = bash(&wide(PHONE_MAX_SCALARS));
    assert!(at.input["command"].as_str().unwrap().len() > PHONE_MAX_SCALARS * 3);
    assert_eq!(only(&at), None, "4,000 scalars of 4 bytes each are allowed");
    assert_eq!(
        only(&bash(&wide(PHONE_MAX_SCALARS + 1))),
        Some(DenyOnly::TooLong)
    );
}

#[test]
fn a_file_tool_is_measured_on_everything_it_acts_on() {
    let path = "/Users/x/repo/src/a.txt";
    let write = |lines: usize| {
        request(
            "Write",
            json!({ "file_path": path, "content": vec!["x"; lines].join("\n") }),
        )
    };
    // The path is one line and the content the rest.
    assert_eq!(only(&write(PHONE_MAX_LINES - 1)), None);
    assert_eq!(only(&write(PHONE_MAX_LINES)), Some(DenyOnly::TooLong));
}

#[test]
fn an_edit_is_too_long_by_its_old_and_new_text_though_its_diff_is_short() {
    // 20 lines of 110 scalars, the same but for the last line: the display
    // shows the unchanged lines once, the request holds them twice.
    let line = |c: char| c.to_string().repeat(110);
    let old: Vec<String> = (0..20).map(|_| line('a')).collect();
    let mut new = old.clone();
    new[19] = line('b');
    let req = request(
        "Edit",
        json!({
            "file_path": "/Users/x/repo/src/a.txt",
            "old_string": old.join("\n"),
            "new_string": new.join("\n"),
        }),
    );
    let (scalars, _) = request_size(&req);
    assert!(scalars > PHONE_MAX_SCALARS, "{scalars}");
    assert_eq!(only(&req), Some(DenyOnly::TooLong));
    let card = card_for(DeviceKind::Iphone, &req);
    assert!(card.text_omitted && card.display.lines.is_empty());

    let small = request(
        "Edit",
        json!({
            "file_path": "/Users/x/repo/src/a.txt",
            "old_string": "let a = 1;",
            "new_string": "let a = 2;",
        }),
    );
    assert_eq!(only(&small), None);
}

#[test]
fn a_display_that_is_not_the_exact_rebuild_of_the_input_is_too_long_never_allowable() {
    let shows = |tool: &str, input: Value| ApprovalDisplay::build(ToolKind::of(tool), &input);

    let mut swapped = bash("rm -rf x");
    swapped.display = shows("Bash", json!({ "command": "ls" }));

    let mut other_file = request(
        "Write",
        json!({ "file_path": "/Users/x/repo/a.txt", "content": "hello" }),
    );
    other_file.display = shows(
        "Write",
        json!({ "file_path": "/Users/x/repo/b.txt", "content": "hello" }),
    );

    let mut extra_line = bash("ls");
    let first = extra_line.display.lines[0].clone();
    extra_line.display.lines.push(first);

    let mut unparsed = bash("ls");
    unparsed.display.unparsed = true;

    let mut no_lines = bash("rm -rf x");
    no_lines.display.lines.clear();

    for (name, req) in [
        ("display shows another command", swapped),
        ("display shows another file", other_file),
        ("display has a line the input does not", extra_line),
        ("display marked unparsed by hand", unparsed),
        ("display with no lines", no_lines),
    ] {
        assert_eq!(only(&req), Some(DenyOnly::TooLong), "{name}");
        let card = card_for(DeviceKind::Iphone, &req);
        assert!(card.text_omitted, "{name}");
        assert!(card.display.lines.is_empty(), "{name}");
        assert!(card_safe(&card), "{name}");
    }
}

#[test]
fn a_command_the_tokenizer_cannot_read_whole_is_too_long_not_remote() {
    let req = bash("ssh host 'never closed");
    assert!(req.display.unparsed, "the tokenizer cannot read this");
    assert_eq!(only(&req), Some(DenyOnly::TooLong));
    assert!(card_for(DeviceKind::Iphone, &req).text_omitted);
}

// ═════════════════════════════════════════════════════════════════════════════
// the one invariant, over a corpus
// ═════════════════════════════════════════════════════════════════════════════

fn corpus() -> Vec<(&'static str, ApprovalRequestWire)> {
    let mut with_description = bash("ls -la");
    with_description.description = Some(format!("list files, token {TOKEN}"));
    let mut secret_cwd = bash("ls");
    secret_cwd.cwd = Some(format!("/Users/x/{TOKEN}"));
    let mut mcp = request(
        "mcp__slack__send_message",
        json!({ "channel": "#a", "text": "hi" }),
    );
    mcp.mcp = Some(McpTool {
        server: "slack".into(),
        tool: "send_message".into(),
    });
    let mut remote_mcp = request("mcp__prod__remote_shell", json!({ "cmd": "ls" }));
    remote_mcp.mcp = Some(McpTool {
        server: "prod".into(),
        tool: "remote_shell".into(),
    });
    let big_edit = request(
        "Edit",
        json!({ "file_path": "/Users/x/repo/a.rs", "old_string": "a".repeat(2_500), "new_string": "b".repeat(2_500) }),
    );
    vec![
        ("plain", bash("ls -la")),
        ("cargo", bash("cargo test --lib")),
        ("chained", bash("git status && ls -la | sort")),
        ("heredoc", bash("cat <<'EOF'\nhello\nEOF")),
        ("variable", bash("echo $HOME")),
        ("non-ascii", bash("echo café 日本語")),
        (
            "with timeout",
            bash_with("sleep 1", json!({ "timeout": 120000 })),
        ),
        (
            "in background",
            bash_with(
                "sleep 1",
                json!({ "run_in_background": true, "description": "nap" }),
            ),
        ),
        (
            "sandbox off",
            bash_with("ls", json!({ "dangerouslyDisableSandbox": true })),
        ),
        ("secret extra", bash_with("ls", json!({ "env": TOKEN }))),
        (
            "long extra",
            bash_with("ls", json!({ "timeout": "w".repeat(250) })),
        ),
        ("big", bash(&echo_of(40_000))),
        ("lines", bash(&vec!["echo a"; 90].join("\n"))),
        ("hidden zwsp", bash("echo a\u{200B}b")),
        (
            "hidden rlo in a file",
            request(
                "Write",
                json!({ "file_path": "/Users/x/repo/a", "content": "a\u{202E}b" }),
            ),
        ),
        (
            "secret",
            bash(&format!("curl -H 'Authorization: Bearer {TOKEN}' x")),
        ),
        ("ssh", bash("ssh host ls")),
        ("python -c", bash("python3 -c 'print(1)'")),
        ("unparsed", bash("echo 'open")),
        (
            "edit",
            request(
                "Edit",
                json!({ "file_path": "/Users/x/repo/a.rs", "old_string": "a\nb", "new_string": "a\nc" }),
            ),
        ),
        ("big edit", big_edit),
        (
            "write",
            request(
                "Write",
                json!({ "file_path": "/Users/x/repo/a.rs", "content": "fn main() {}\n" }),
            ),
        ),
        (
            "write big",
            request(
                "Write",
                json!({ "file_path": "/Users/x/repo/a.rs", "content": "x".repeat(5_000) }),
            ),
        ),
        (
            "write settings",
            request(
                "Write",
                json!({ "file_path": "~/.claude/settings.json", "content": "{}" }),
            ),
        ),
        (
            "notebook",
            request(
                "NotebookEdit",
                json!({ "notebook_path": "/Users/x/repo/n.ipynb", "new_source": "x = 1", "cell_id": "c1" }),
            ),
        ),
        (
            "multiedit",
            request(
                "MultiEdit",
                json!({ "file_path": "/Users/x/repo/a.rs", "edits": [{ "old_string": "a", "new_string": "b" }] }),
            ),
        ),
        ("mcp", mcp),
        ("remote mcp", remote_mcp),
        (
            "unknown tool",
            request("FancyTool", json!({ "a": 1, "b": ["x"] })),
        ),
        ("plan", request("ExitPlanMode", json!({ "plan": "do it" }))),
        (
            "question",
            request("AskUserQuestion", json!({ "questions": [] })),
        ),
        (
            "command that is not text",
            request("Bash", json!({ "command": 5 })),
        ),
        ("bash without a command", request("Bash", json!({}))),
        ("secret in the description", with_description),
        ("secret in the cwd", secret_cwd),
    ]
}

#[test]
fn an_allowable_card_shows_the_exact_request_in_full_and_every_card_is_safe_to_send() {
    let mut allowable = 0;
    for (name, req) in corpus() {
        let deny_only = only(&req);
        let card = card_for(DeviceKind::Iphone, &req);
        assert_eq!(card.deny_only, deny_only, "{name}");
        assert_eq!(
            card.text_omitted,
            deny_only == Some(DenyOnly::TooLong),
            "{name}: text is omitted exactly when the card is too_long"
        );
        assert!(card_safe(&card), "{name}: a card is never sent unredacted");
        assert_eq!(card.card_digest, card_digest(&card), "{name}");
        if deny_only.is_some() {
            continue;
        }
        allowable += 1;
        assert_eq!(
            ApprovalDisplay::build(ToolKind::of(&req.tool_name), &req.input),
            req.display,
            "{name}: the display is the exact rebuild of the input"
        );
        let (scalars, lines) = request_size(&req);
        assert!(scalars <= PHONE_MAX_SCALARS, "{name}: {scalars} scalars");
        assert!(lines <= PHONE_MAX_LINES, "{name}: {lines} lines");
        assert!(!card.text_omitted, "{name}");
        assert!(!card.display.lines.is_empty(), "{name}");
    }
    assert!(allowable >= 10, "the corpus holds allowable requests too");
}

// ═════════════════════════════════════════════════════════════════════════════
// settings_write and protected_target: by target, whatever the reason
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn a_file_tool_on_a_protected_path_is_settings_write_whatever_reason_the_cli_gave() {
    let home_config = "/Users/x/Library/Application Support/nostromo/config.toml";
    let this_machine = crate::config::default_config_path()
        .expect("a config path")
        .to_string_lossy()
        .into_owned();
    let protected: Vec<(&str, &str)> = vec![
        ("~/.claude/settings.json", CWD),
        ("~/.claude/settings.local.json", CWD),
        ("/repo/.claude/hooks/x.sh", CWD),
        (".claude/agents/a.md", "/Users/x/repo"),
        ("./.claude/commands/c.md", "/Users/x/repo"),
        ("/Users/x/repo/sub/../.claude/settings.json", CWD),
        ("/Users/x/repo/.claude/../.claude/settings.json", CWD),
        ("../.claude/settings.json", "/Users/x/repo/sub"),
        ("~/.claude.json", CWD),
        ("/repo/CLAUDE.md", CWD),
        ("/repo/claude.md", CWD),
        ("/repo/CLAUDE.local.md", CWD),
        ("/repo/deep/dir/AGENTS.md", CWD),
        ("/repo/.mcp.json", CWD),
        ("~/.nostromo/anything", CWD),
        (home_config, CWD),
        ("~/.config/nostromo/config.toml", CWD),
        (".CLAUDE/settings.json", "/Users/x/repo"),
        ("$HOME/.claude/settings.json", CWD),
        ("${HOME}/.claude/x", CWD),
        (this_machine.as_str(), CWD),
    ];
    for tool in FILE_TOOLS {
        for (path, cwd) in &protected {
            for reason in REASONS {
                let req = file_tool(tool, path, cwd, reason);
                assert_eq!(
                    only(&req),
                    Some(DenyOnly::SettingsWrite),
                    "{tool} {path} (cwd {cwd}, reason {reason})"
                );
            }
        }
    }
}

#[test]
fn a_file_tool_on_an_ordinary_path_is_allowable() {
    let ordinary = [
        "/Users/x/repo/src/main.rs",
        "/Users/x/repo/claude_notes.txt",
        "/Users/x/repo/docs/claude-md-notes.md",
        "/Users/x/repo/.claudeignore",
        "/Users/x/repo/config.toml",
        "~/Documents/notes.md",
        "src/lib.rs",
    ];
    for tool in FILE_TOOLS {
        for path in ordinary {
            let req = file_tool(tool, path, CWD, "ask_rule");
            assert_eq!(only(&req), None, "{tool} {path}");
        }
    }
}

#[test]
fn any_other_tool_carrying_a_protected_path_is_protected_target() {
    let req = request(
        "mcp__fs__write_file",
        json!({ "path": "~/.claude/settings.json", "content": "{}" }),
    );
    assert_eq!(only(&req), Some(DenyOnly::ProtectedTarget));
    let req = request(
        "mcp__fs__write_file",
        json!({ "path": "/Users/x/repo/notes.txt", "content": "{}" }),
    );
    assert_eq!(only(&req), None);
}

#[test]
fn a_bash_command_that_names_a_protected_target_is_protected_target() {
    for command in [
        "echo '{}' > ~/.claude/settings.json",
        "echo '{}' >> .claude/settings.local.json",
        "tee .claude/settings.local.json",
        "cp x ~/.claude/settings.json",
        "mv a /repo/.claude/hooks/h",
        "sed -i 's/a/b/' .claude/settings.json",
        "install -m 600 x ~/.claude/y",
        "ln -s a ~/.claude/b",
        "cat ~/.claude.json",
        "echo hi > CLAUDE.md",
        "echo hi > ./AGENTS.md",
        "cat .mcp.json",
        "rm -rf ~/.nostromo",
        // Quotes and escapes do not hide a name.
        "cp x .cla''ude/settings.json",
        "echo '{}' > .cla\"\"ude/settings.json",
        "cp x .cl\\aude/settings.json",
        // Neither do globs.
        "cp x .cl*/settings.json",
        "cp x .c[l]aude/settings.json",
        "cp x .c?aude/settings.json",
        "cat CLA*.md",
        // Upper case.
        "cp x ~/.CLAUDE/settings.json",
    ] {
        assert_eq!(
            only(&bash(command)),
            Some(DenyOnly::ProtectedTarget),
            "{command}"
        );
    }
}

#[test]
fn a_bash_command_is_only_a_mention_so_a_substring_of_a_name_is_protected_target_too() {
    // For a command the check is "does it name it at all": `.claudeignore`
    // contains `.claude`, so a command that names it is held back. (A file
    // tool compares whole components, and allows it.)
    assert_eq!(
        only(&bash("cat .claudeignore")),
        Some(DenyOnly::ProtectedTarget)
    );
    assert_eq!(
        only(&file_tool(
            "Write",
            "/Users/x/repo/.claudeignore",
            CWD,
            "ask_rule"
        )),
        None
    );
}

#[test]
fn a_bash_command_run_from_inside_a_protected_folder_is_protected_target() {
    for cwd in [
        "/repo/.claude",
        "/Users/x/repo/.claude/hooks",
        "/Users/x/.nostromo",
    ] {
        let req = request_in("Bash", json!({ "command": "ls" }), Some(cwd), "ask_rule");
        assert_eq!(only(&req), Some(DenyOnly::ProtectedTarget), "{cwd}");
    }
}

#[test]
fn an_ordinary_bash_command_is_not_held_as_a_protected_target() {
    for command in [
        "cargo test",
        "git status",
        "ls *",
        "ls *.rs",
        "ls src/*/mod.rs",
        "cat [a-z]*.txt",
        "echo claude",
        "echo 'the claude md file'",
    ] {
        assert_eq!(only(&bash(command)), None, "{command}");
    }
}

#[test]
fn the_reason_settings_write_is_settings_write_whatever_the_target() {
    assert_eq!(
        only(&bash_because("ls", "settings_write")),
        Some(DenyOnly::SettingsWrite)
    );
    let req = file_tool("Write", "/Users/x/repo/src/a.rs", CWD, "settings_write");
    assert_eq!(only(&req), Some(DenyOnly::SettingsWrite));
}

// ── the path normaliser and the glob matcher, as far as they can be seen ─────

#[test]
fn a_path_is_judged_as_the_tool_will_see_it() {
    let cwd = Some("/Users/x/repo");
    for (path, cwd, protected) in [
        ("~/.claude/settings.json", None, true),
        ("$HOME/.claude/x", None, true),
        ("${HOME}/.claude/x", None, true),
        ("~/notes.txt", None, false),
        (".claude/x", cwd, true),
        ("./sub/../.claude/x", cwd, true),
        ("src/../.claude/x", cwd, true),
        ("../.claude/x", Some("/Users/x/repo/sub"), true),
        ("src/../lib.rs", cwd, false),
        // `..` is resolved before the names are compared.
        ("/Users/x/repo/.claude/../src/a.rs", cwd, false),
        ("/Users/x/repo/src/../../.claude/x", cwd, true),
        ("/Users/x/.claude/x", cwd, true),
        // A relative path that leaves what is known is not judged safe.
        ("../x", None, true),
        ("a/../../x", None, true),
    ] {
        assert_eq!(protected_path(path, cwd), protected, "{path} from {cwd:?}");
    }
}

#[test]
fn bracket_and_brace_patterns_are_read_generously() {
    for command in [
        "cat .cl[a]ude/x",
        "cat CLAUDE.m[d]",
        "cat .c[l]aude/x",
        "cat .[[:alpha:]]laude/x",
        "cat [[:upper:]]LAUDE.md",
        "cat .[!x]laude/x",
        "cat .cl[]aude/x",
        // Unclosed: the shell takes it literally, but it may match anything.
        "cat .cl[aude/x",
        "cat .cl{aude/x",
        "cat {.claude,x}/settings.json",
        "cat .cl{a,b}ude/x",
        "cat {a,{.claude,b}}/x",
    ] {
        assert_eq!(
            only(&bash(command)),
            Some(DenyOnly::ProtectedTarget),
            "{command}"
        );
    }
    for command in ["cat [[:alpha:]]x", "cat .[a-b]x", "cat src/[a-c]*.rs"] {
        assert_eq!(only(&bash(command)), None, "{command}");
    }
}

#[test]
fn a_pattern_of_many_wildcards_is_decided_at_once() {
    let patterns = [
        // One component with 400 stars.
        format!("ls {}b", "*a".repeat(400)),
        // 200 components with stars.
        format!("ls {}x", "a*b*c/".repeat(200)),
        // Brackets and braces, many.
        format!("ls {}", "[ab]*{c,d}*".repeat(100)),
        // And a name that almost matches at every step.
        format!("ls .{}", "*c*l*a*u*d*".repeat(60)),
    ];
    for pattern in patterns {
        let started = Instant::now();
        let _ = only(&bash(&pattern));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "took {:?} for a pattern of {} bytes",
            started.elapsed(),
            pattern.len()
        );
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// Bash fields other than `command`
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn a_command_that_disables_the_sandbox_stays_on_the_host() {
    for flag in [json!(true), json!("true")] {
        let req = bash_with("ls", json!({ "dangerouslyDisableSandbox": flag.clone() }));
        assert_eq!(only(&req), Some(DenyOnly::StaysOnHost), "{flag}");
    }
    let req = bash_with("ls", json!({ "dangerouslyDisableSandbox": false }));
    assert_eq!(only(&req), None);
    assert_eq!(
        extras_of(&req),
        vec![("dangerouslyDisableSandbox".to_string(), "false".to_string())],
        "even a false flag is shown, and digested"
    );
}

#[test]
fn bash_fields_other_than_the_command_are_on_the_card_sorted_by_name() {
    let req = bash_with(
        "sleep 1",
        json!({ "timeout": 120000, "run_in_background": true, "description": "nap" }),
    );
    assert_eq!(only(&req), None, "an extra does not make a card Deny-only");
    assert_eq!(
        extras_of(&req),
        vec![
            ("run_in_background".to_string(), "true".to_string()),
            ("timeout".to_string(), "120000".to_string()),
        ]
    );
}

#[test]
fn the_description_is_a_label_and_not_an_extra() {
    let req = bash_with("ls", json!({ "description": "list files" }));
    assert!(extras_of(&req).is_empty());
    assert_eq!(only(&req), None);
}

#[test]
fn a_tool_that_is_not_bash_has_no_extras_because_its_whole_input_is_displayed() {
    for (req, field) in [
        (
            request(
                "Write",
                json!({ "file_path": "/Users/x/repo/a.txt", "content": "x", "mode": "0600" }),
            ),
            "0600",
        ),
        (
            request(
                "Edit",
                json!({ "file_path": "/Users/x/repo/a.txt", "old_string": "a", "new_string": "b", "replace_all": true }),
            ),
            "replace_all",
        ),
        (request("FancyTool", json!({ "timeout": 5 })), "timeout"),
    ] {
        assert!(extras_of(&req).is_empty(), "{}", req.tool_name);
        let shown = req.display.shown_text();
        assert!(shown.contains(field), "{field} is in the display: {shown}");
    }
}

#[test]
fn the_digest_covers_every_extra() {
    let digest = |r: &ApprovalRequestWire| card_for(DeviceKind::Iphone, r).card_digest;
    let plain = digest(&bash("sleep 1"));
    let slow = digest(&bash_with("sleep 1", json!({ "timeout": 120000 })));
    let slower = digest(&bash_with("sleep 1", json!({ "timeout": 600000 })));
    let background = digest(&bash_with("sleep 1", json!({ "run_in_background": true })));
    let foreground = digest(&bash_with("sleep 1", json!({ "run_in_background": false })));
    let all = [plain, slow, slower, background, foreground];
    for (i, a) in all.iter().enumerate() {
        for b in &all[i + 1..] {
            assert_ne!(a, b, "two different requests, one digest");
        }
    }
    // A card whose extras were changed after it was made no longer matches.
    let card = card_for(
        DeviceKind::Iphone,
        &bash_with("sleep 1", json!({ "timeout": 120000 })),
    );
    let mut altered = card.clone();
    altered.extras[0].value = "999999".into();
    assert_ne!(card_digest(&altered), card.card_digest);
    let mut dropped = card.clone();
    dropped.extras.clear();
    assert_ne!(card_digest(&dropped), card.card_digest);
}

#[test]
fn an_extra_of_more_than_200_characters_is_too_long() {
    let value = |n: usize| "word ".repeat(40) + &"x".repeat(n);
    assert_eq!(MAX_EXTRA_CHARS, 200);
    assert_eq!(
        only(&bash_with("ls", json!({ "timeout": value(0) }))),
        None,
        "exactly 200"
    );
    let req = bash_with("ls", json!({ "timeout": value(1) }));
    assert_eq!(only(&req), Some(DenyOnly::TooLong), "201");
    assert!(card_for(DeviceKind::Iphone, &req).text_omitted);
}

#[test]
fn a_hidden_character_in_an_extra_is_deny_only() {
    let req = bash_with("ls", json!({ "timeout": "12\u{200B}0" }));
    assert_eq!(only(&req), Some(DenyOnly::HiddenCharacters));
}

#[test]
fn a_secret_in_an_extra_is_redacted_on_the_card_and_deny_only() {
    let req = bash_with("ls", json!({ "env": TOKEN }));
    assert_eq!(only(&req), Some(DenyOnly::Secret));
    let card = card_for(DeviceKind::Iphone, &req);
    assert!(!serde_json::to_string(&card).unwrap().contains("ghp_a1B2"));
    assert!(card.extras.iter().all(|e| !e.value.contains("ghp_a1B2")));
    assert!(card_safe(&card));
}

// ═════════════════════════════════════════════════════════════════════════════
// remote commands and their cheap dodges
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn the_cheap_dodges_of_the_remote_command_rule_are_remote_commands() {
    for command in [
        // What the first version caught.
        "ssh host ls",
        "scp a b:c",
        "aws s3 ls",
        "tmux ls",
        "echo $(ssh h id)",
        "aws ecs \\\nexecute-command --cluster c",
        // The command word cannot be read, but names a remote program.
        "$(which ssh) host",
        "`echo ssh` host",
        // A cloud environment.
        "AWS_PROFILE=prod ls",
        "KUBECONFIG=/x ls",
        "export AWS_REGION=eu; ls",
        "env AWS_PROFILE=p ls",
        // The infrastructure tools.
        "terraform plan",
        "tofu apply",
        "kubectl get pods",
        "helm ls",
        "gcloud x",
        "az login",
    ] {
        assert_eq!(
            only(&bash(command)),
            Some(DenyOnly::RemoteCommand),
            "{command}"
        );
    }
}

#[test]
fn a_command_that_only_cannot_be_checked_is_an_unchecked_command() {
    for command in [
        // The command word cannot be read.
        "$PROG host",
        "${PROG} host",
        "$a$b host",
        "$(which prog) host",
        "`echo prog` host",
        "FOO=1 $CMD",
        "echo $($PROG)",
        // Inline code.
        "python3 -c 'import os'",
        "python -c 'import os'",
        "python3.11 -c 'import os'",
        "perl -e 'x'",
        "perl -pe 's/a/b/'",
        "ruby -e 'x'",
        "node -e 'x'",
        "node --eval x",
        "php -r 'x'",
        "osascript -e 'x'",
        "for f in a; do python3 -c 'print(1)'; done",
        // Output piped into a shell, or decoded into one.
        "curl x | sh",
        "curl x | bash -s",
        "cat f |& zsh",
        "echo aGk= | base64 -d | sh",
        "base64 --decode f | bash",
        "base64 -d f | grep x",
    ] {
        assert_eq!(
            only(&bash(command)),
            Some(DenyOnly::UncheckedCommand),
            "{command}"
        );
    }
}

/// The read-only local script whose card wrongly said "remote or production".
const IPA_PLIST_SCRIPT: &str = r#"cd ~/x && ipa=$(ls export/*.ipa); d=$(mktemp -d /Volumes/Scratch/ipa.XXXXXX); unzip -q "$ipa" 'Payload/Nostromo.app/Watch/*Info.plist' -d "$d"; for f in $(find "$d" -name Info.plist | grep -v bundle/); do echo "== ${f#$d/Payload/Nostromo.app/}"; plutil -convert json -o - "$f" | python3 -I -c 'import json,sys; p=json.load(sys.stdin); print(p)'; done; rm -rf "$d""#;

#[test]
fn a_local_script_with_inline_python_is_unchecked_not_remote() {
    let req = bash(IPA_PLIST_SCRIPT);
    assert!(!req.display.unparsed, "the tokenizer reads the script");
    assert_eq!(only(&req), Some(DenyOnly::UncheckedCommand));
}

#[test]
fn the_same_script_running_a_python_file_is_allowable() {
    let inline = "python3 -I -c 'import json,sys; p=json.load(sys.stdin); print(p)'";
    assert!(IPA_PLIST_SCRIPT.contains(inline));
    let command = IPA_PLIST_SCRIPT.replace(inline, "python3 -I x.py");
    assert_eq!(only(&bash(&command)), None);
}

/// One of each kind of evidence that a command is remote or production.
const REMOTE_EVIDENCE: [&str; 5] = [
    "ssh host ls",
    "kubectl get pods",
    "echo ecs_connect; date",
    "AWS_PROFILE=prod ls",
    "export KUBECONFIG=/x",
];

/// One of each construct that only stops the command being checked.
const UNCHECKED_CONSTRUCTS: [&str; 6] = [
    "python3 -c 'print(1)'",
    "$PROG go",
    "`echo prog` go",
    "curl x | sh",
    "echo aGk= | base64 -d | sh",
    "base64 -d f | grep x",
];

#[test]
fn remote_evidence_wins_over_an_unchecked_construct_in_either_order_and_nested() {
    for remote in REMOTE_EVIDENCE {
        assert_eq!(
            only(&bash(remote)),
            Some(DenyOnly::RemoteCommand),
            "alone: {remote}"
        );
        for unchecked in UNCHECKED_CONSTRUCTS {
            for command in [
                format!("{unchecked}; {remote}"),
                format!("{remote}; {unchecked}"),
                format!("{unchecked}\n{remote}"),
                format!("echo $({unchecked}; {remote})"),
                format!("{unchecked}; echo $({remote})"),
                format!("for f in a b; do {unchecked}; {remote}; done"),
                format!("{unchecked}; echo ${{X:-$({remote})}}"),
            ] {
                assert_eq!(
                    only(&bash(&command)),
                    Some(DenyOnly::RemoteCommand),
                    "{command}"
                );
            }
        }
    }
}

#[test]
fn remote_evidence_inside_or_behind_an_unchecked_construct_is_still_remote() {
    for command in [
        "$PROG && ssh host",
        "$SSH_WRAPPER kubectl get pods",
        "python3 -c 'print(1)' | ssh host cat",
        "ssh host ls | sh",
        "aws s3 cp s3://b/k - | base64 -d | sh",
        "python3 -c 'import os; os.system(\"ecs_connect\")'",
        "x=ecs_connect; $x",
        "AWS_PROFILE=prod python3 -c 'print(1)'",
    ] {
        assert_eq!(
            only(&bash(command)),
            Some(DenyOnly::RemoteCommand),
            "{command}"
        );
    }
}

#[test]
fn unchecked_command_is_the_word_on_the_wire() {
    assert_eq!(
        serde_json::to_value(DenyOnly::UncheckedCommand).unwrap(),
        json!("unchecked_command")
    );
    let known: DenyOnly = serde_json::from_value(json!("unchecked_command")).unwrap();
    assert_eq!(known, DenyOnly::UncheckedCommand);
    let card = card_for(DeviceKind::Iphone, &bash("python3 -c 'print(1)'"));
    assert_eq!(card.deny_only, Some(DenyOnly::UncheckedCommand));
    assert!(!card.text_omitted, "the text is shown for the operator");
    assert!(card_safe(&card));
}

#[test]
fn a_command_that_only_mentions_a_marker_is_still_a_remote_command_for_a_paired_device() {
    // The guard allows the first two (one pipeline of read-only programs, the narrow
    // exemption) and blocks the rest; a paired device must not approve any of them.
    for command in [
        "command -v session-manager-plugin mysql",
        "echo ecs_connect | cut -c1-20",
        "echo ecs_connect; date",
        r#"git commit -m "ecs_connect" && git push"#,
        "grep -rn ecs_connect docs; make test",
    ] {
        assert_eq!(
            only(&bash(command)),
            Some(DenyOnly::RemoteCommand),
            "{command}"
        );
    }
}

#[test]
fn a_cloud_credential_assignment_is_never_allowable() {
    // The chat redactor reads `AWS_ACCESS_KEY_ID=x` as a secret, which wins
    // over `remote_command`; either way Allow is not offered.
    assert!(only(&bash("AWS_ACCESS_KEY_ID=x echo hi")).is_some());
}

#[test]
fn an_mcp_remote_shell_tool_is_a_remote_command() {
    let mut req = request("mcp__prod__remote_shell", json!({ "cmd": "ls" }));
    req.mcp = Some(McpTool {
        server: "prod".into(),
        tool: "remote_shell".into(),
    });
    assert_eq!(only(&req), Some(DenyOnly::RemoteCommand));
}

#[test]
fn ordinary_commands_that_look_a_little_like_them_are_allowable() {
    for command in [
        "cargo test --lib",
        "git status && ls -la",
        "python3 script.py",
        "python3 -m pytest",
        "node build.js",
        "echo hello | grep h",
        "ls | sort",
        "perl script.pl",
        "base64 file",
        "FOO=bar make test",
    ] {
        assert_eq!(only(&bash(command)), None, "{command}");
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// precedence: too_long > hidden_characters > secret > settings_write /
// protected_target > stays_on_host > remote_command > unchecked_command
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn too_long_wins_over_hidden_characters() {
    let req = bash(&format!("{}\u{200B}", echo_of(5_000)));
    assert_eq!(only(&req), Some(DenyOnly::TooLong));
}

#[test]
fn hidden_characters_win_over_a_secret() {
    let req = bash(&format!("echo \u{200B} {TOKEN}"));
    assert_eq!(only(&req), Some(DenyOnly::HiddenCharacters));
}

#[test]
fn a_secret_wins_over_protected_target() {
    let req = bash(&format!("echo {TOKEN} > ~/.claude/settings.json"));
    assert_eq!(only(&req), Some(DenyOnly::Secret));
}

#[test]
fn protected_target_wins_over_stays_on_host() {
    let req = bash_because("echo x > ~/.claude/settings.json", "safety_check");
    assert_eq!(only(&req), Some(DenyOnly::ProtectedTarget));
    let req = bash_with(
        "echo x > ~/.claude/settings.json",
        json!({ "dangerouslyDisableSandbox": true }),
    );
    assert_eq!(only(&req), Some(DenyOnly::ProtectedTarget));
}

#[test]
fn stays_on_host_wins_over_remote_command() {
    assert_eq!(
        only(&bash_because("ssh host", "safety_check")),
        Some(DenyOnly::StaysOnHost)
    );
    let req = bash_with("ssh host", json!({ "dangerouslyDisableSandbox": true }));
    assert_eq!(only(&req), Some(DenyOnly::StaysOnHost));
    assert_eq!(only(&bash("ssh host")), Some(DenyOnly::RemoteCommand));
}

#[test]
fn stays_on_host_wins_over_unchecked_command() {
    assert_eq!(
        only(&bash_because("$PROG go", "safety_check")),
        Some(DenyOnly::StaysOnHost)
    );
    let req = bash_with("$PROG go", json!({ "dangerouslyDisableSandbox": true }));
    assert_eq!(only(&req), Some(DenyOnly::StaysOnHost));
}

// ═════════════════════════════════════════════════════════════════════════════
// the wrist: a watch holds Act, but is shown only what fits on a wrist
// ═════════════════════════════════════════════════════════════════════════════

fn watch_only(req: &ApprovalRequestWire) -> Option<DenyOnly> {
    deny_only_for(DeviceKind::Watch, req)
}

/// What a watch signs for, as the rule counts it: every display line's
/// original text, the cwd, and every Bash extra's name and value.
fn wrist_signed_scalars(req: &ApprovalRequestWire) -> usize {
    let lines: usize = req
        .display
        .lines
        .iter()
        .map(|l| line_orig(l).chars().count())
        .sum();
    let cwd = req.cwd.as_deref().map_or(0, |c| c.chars().count());
    let extras: usize = super::device_rules::bash_extras(req)
        .iter()
        .map(|e| e.name.chars().count() + e.value.chars().count())
        .sum();
    lines + cwd + extras
}

/// Where the scalars beyond a one-line command go.
#[derive(Clone, Copy, Debug)]
enum Fill {
    Cwd,
    Extras,
    Both,
}

/// A one-line, 120-scalar command whose signed total is exactly `total`,
/// the difference made up in the cwd, in Bash extras, or in both.
fn bash_signed_total(total: usize, fill: Fill) -> ApprovalRequestWire {
    let command = echo_of(120);
    let base = bash(&command);
    let spare = total
        .checked_sub(wrist_signed_scalars(&base))
        .expect("the total is above a bare command");
    let (in_cwd, in_extras) = match fill {
        Fill::Cwd => (spare, 0),
        Fill::Extras => (0, spare),
        Fill::Both => (spare / 2, spare - spare / 2),
    };
    let cwd = format!("{CWD}{}", "a".repeat(in_cwd));
    let mut input = json!({ "command": command });
    if in_extras > 0 {
        // One extra: its name is one scalar, its value the rest (under 200).
        let value = "a".repeat(in_extras - 1);
        assert!(value.chars().count() <= MAX_EXTRA_CHARS);
        input["k"] = json!(value);
    }
    let req = request_in("Bash", input, Some(&cwd), "ask_rule");
    assert_eq!(
        wrist_signed_scalars(&req),
        total,
        "test arithmetic ({fill:?})"
    );
    req
}

#[test]
fn the_wrist_limits_are_120_scalars_a_line_and_280_signed() {
    assert_eq!(WATCH_MAX_LINE_SCALARS, 120);
    assert_eq!(WATCH_MAX_SIGNED_SCALARS, 280);
    assert_eq!(
        WATCH_ALLOWABLE_TOOLS,
        &["Bash"],
        "an allow-list of one tool"
    );
}

#[test]
fn a_one_line_command_of_120_scalars_fits_a_wrist_and_121_does_not() {
    assert_eq!(watch_only(&bash(&echo_of(120))), None);
    assert_eq!(watch_only(&bash(&echo_of(121))), Some(DenyOnly::WristLimit));
    assert_eq!(watch_only(&bash(&echo_of(200))), Some(DenyOnly::WristLimit));
}

#[test]
fn a_command_of_120_multibyte_scalars_fits_a_wrist() {
    for filler in ['\u{e9}', '\u{65e5}', '\u{1F600}'] {
        let command = format!("echo {}", filler.to_string().repeat(115));
        assert_eq!(command.chars().count(), 120);
        assert!(command.len() > 120, "bytes are not scalars");
        let req = bash(&command);
        assert_eq!(watch_only(&req), None, "{filler}: 120 scalars");
        let over = bash(&format!("{command}{filler}"));
        assert_eq!(
            watch_only(&over),
            Some(DenyOnly::WristLimit),
            "{filler}: 121 scalars"
        );
    }
}

#[test]
fn a_command_of_more_than_one_line_does_not_fit_a_wrist() {
    for (name, command) in [
        ("two lines", "echo a\necho b".to_string()),
        ("a heredoc", "cat <<'EOF'\nhello\nEOF".to_string()),
        ("a trailing newline", "echo a\n".to_string()),
    ] {
        assert_eq!(
            watch_only(&bash(&command)),
            Some(DenyOnly::WristLimit),
            "{name}"
        );
    }
}

#[test]
fn a_carriage_return_is_hidden_characters_for_a_watch_as_for_a_phone() {
    let req = bash("echo a\r\necho b");
    for kind in [DeviceKind::Watch, DeviceKind::Iphone, DeviceKind::Ipad] {
        assert_eq!(
            deny_only_for(kind, &req),
            Some(DenyOnly::HiddenCharacters),
            "{kind:?}"
        );
    }
}

#[test]
fn what_a_watch_signs_is_at_most_280_scalars_of_lines_cwd_and_extras() {
    for fill in [Fill::Cwd, Fill::Extras, Fill::Both] {
        let at = bash_signed_total(WATCH_MAX_SIGNED_SCALARS, fill);
        assert_eq!(watch_only(&at), None, "exactly 280, in {fill:?}");
        let over = bash_signed_total(WATCH_MAX_SIGNED_SCALARS + 1, fill);
        assert_eq!(
            watch_only(&over),
            Some(DenyOnly::WristLimit),
            "281, in {fill:?}"
        );
    }
}

#[test]
fn a_remove_with_a_consequence_preview_does_not_fit_a_wrist() {
    let mut req = bash("rm -rf build");
    assert_eq!(watch_only(&req), None, "without a preview it fits");
    req.preview = Some(ApprovalPreviewWire {
        state: PreviewState::Complete,
        targets: vec![],
        more: 0,
    });
    assert_eq!(watch_only(&req), Some(DenyOnly::WristLimit));
    assert_eq!(only(&req), None, "a phone shows the preview and may allow");
}

#[test]
fn a_file_write_never_fits_a_wrist_however_short() {
    for tool in FILE_TOOLS {
        let req = file_tool(tool, "/Users/x/repo/src/a.txt", CWD, "ask_rule");
        assert_eq!(watch_only(&req), Some(DenyOnly::WristLimit), "{tool}");
        assert_eq!(only(&req), None, "{tool}: a phone may allow it");
    }
}

/// Inputs a tool other than Bash, Edit, Write or NotebookEdit is displayed from
/// as ONE short line (any other object is pretty-printed over several lines):
/// the empty object, a bare string, an empty list.
fn one_line_inputs() -> [Value; 3] {
    [json!({}), json!("ls"), json!([])]
}

/// A request of `tool` with `input`, that fits every wrist rule but one: its
/// tool name. (The display must be one line within the limit, and the request
/// carries no cwd or extras beyond the budget.)
fn short_request_of(tool: &str, input: Value) -> ApprovalRequestWire {
    let mut req = request(tool, input);
    if let Some(rest) = tool.strip_prefix("mcp__") {
        let (server, name) = rest.split_once("__").unwrap();
        req.mcp = Some(McpTool {
            server: server.into(),
            tool: name.into(),
        });
    }
    let shown = req.display.reassemble();
    assert!(
        !shown.contains('\n') && shown.chars().count() <= WATCH_MAX_LINE_SCALARS,
        "the fixture must be one short line, or only its name is not what is tested: {shown:?}"
    );
    req
}

#[test]
fn a_watch_may_allow_only_a_tool_on_the_allow_list_whose_request_fits_every_other_rule() {
    // Control: `Bash` with an input of the same kind of size is allowed. (The
    // fixtures below show as one line, so for them the name is the only thing
    // that can make them `wrist_limit`.)
    assert_eq!(
        watch_only(&request("Bash", json!({ "command": "ls" }))),
        None,
        "the one tool"
    );
    for input in one_line_inputs() {
        for (name, tool) in [
            ("a tool nobody has heard of", "FrobnicateEverything"),
            ("an mcp tool", "mcp__srv__tool"),
            (
                "an mcp tool that sends a message",
                "mcp__slack__send_message",
            ),
            ("a misspelled tool name", "Bsh"),
            ("a lower-case file tool name", "write"),
            ("a lower-case bash", "bash"),
            ("an upper-case bash", "BASH"),
            ("bash with a trailing space", "Bash "),
            ("a web fetch", "WebFetch"),
        ] {
            let req = short_request_of(tool, input.clone());
            assert_eq!(
                watch_only(&req),
                Some(DenyOnly::WristLimit),
                "watch: {name}, input {input}"
            );
            assert_eq!(
                only(&req),
                None,
                "phone: {name}, input {input}: unchanged, a phone may allow it"
            );
            assert_eq!(
                deny_only_for(DeviceKind::Ipad, &req),
                None,
                "ipad: {name}, input {input}: unchanged"
            );
            // The card of a phone's limits, as an older host makes it, is
            // judged the same by the primary.
            assert!(
                !card_fits_a_wrist(&card_for(DeviceKind::Iphone, &req)),
                "card: {name}, input {input}"
            );
        }
    }
}

#[test]
fn another_tool_with_a_multi_line_display_is_wrist_limited_by_its_lines_too() {
    // Not an allow-list case (the name keeps it off a wrist anyway): what the
    // older rule let through, a tool whose every string is short.
    let fetch = request(
        "WebFetch",
        json!({ "url": "https://example.com", "prompt": "summarize" }),
    );
    assert_eq!(watch_only(&fetch), Some(DenyOnly::WristLimit));
    assert_eq!(only(&fetch), None);
}

// ── one rule for the request on the host and the card on the primary ─────────

/// Every request the wrist rule has an opinion about: the wrist truth-table
/// above, the tools, the limits' edges and the shared corpus.
fn wrist_truth_table() -> Vec<(String, ApprovalRequestWire)> {
    let mut table: Vec<(String, ApprovalRequestWire)> = Vec::new();
    let mut add = |name: &str, req: ApprovalRequestWire| table.push((name.to_string(), req));
    for n in [10, 119, 120, 121, 200, 3_999, 4_000, 4_001, 5_000] {
        add(
            &format!("a one-line command of {n} scalars"),
            bash(&echo_of(n)),
        );
    }
    add("a command of 4,000 scalars", bash(&echo_of(4_000)));
    for (name, command) in [
        ("two lines", "echo a\necho b"),
        ("a heredoc", "cat <<'EOF'\nhello\nEOF"),
        ("a trailing newline", "echo a\n"),
        ("a carriage return", "echo a\r\necho b"),
        ("empty", ""),
    ] {
        add(name, bash(command));
    }
    for filler in ['\u{e9}', '\u{65e5}', '\u{1F600}'] {
        let command = format!("echo {}", filler.to_string().repeat(115));
        add(&format!("120 scalars of {filler}"), bash(&command));
        add(
            &format!("121 scalars of {filler}"),
            bash(&format!("{command}{filler}")),
        );
    }
    for fill in [Fill::Cwd, Fill::Extras, Fill::Both] {
        for total in [WATCH_MAX_SIGNED_SCALARS, WATCH_MAX_SIGNED_SCALARS + 1] {
            add(
                &format!("{total} signed, in {fill:?}"),
                bash_signed_total(total, fill),
            );
        }
    }
    let mut preview = bash("rm -rf build");
    preview.preview = Some(ApprovalPreviewWire {
        state: PreviewState::Complete,
        targets: vec![],
        more: 0,
    });
    add("a preview", preview);
    add("an rm without a preview", bash("rm -rf build"));
    for tool in FILE_TOOLS {
        add(
            &format!("a {tool}"),
            file_tool(tool, "/Users/x/repo/src/a.txt", CWD, "ask_rule"),
        );
    }
    for tool in [
        "mcp__srv__tool",
        "write",
        "bash",
        "FrobnicateEverything",
        "WebFetch",
    ] {
        for input in one_line_inputs() {
            add(
                &format!("{tool} with input {input}"),
                short_request_of(tool, input),
            );
        }
    }
    add(
        "a web fetch of a long string",
        request(
            "WebFetch",
            json!({ "url": "https://example.com", "prompt": "a".repeat(121) }),
        ),
    );
    add("a bash with a secret", bash(&format!("echo {TOKEN}")));
    add(
        "a bash that stays on the host",
        bash_because("ls", "safety_check"),
    );
    add("a remote command", bash("ssh host"));
    for (name, req) in corpus() {
        add(&format!("corpus: {name}"), req);
    }
    table
}

#[test]
fn a_card_fits_a_wrist_exactly_when_the_watch_rule_lets_its_request_be_allowed() {
    // A phone-limits card is what a satellite on an older daemon produces: the
    // primary must judge it as the host's own watch rule judges the request.
    let (mut fits, mut does_not) = (0, 0);
    for (name, req) in wrist_truth_table() {
        let card = card_for(DeviceKind::Iphone, &req);
        let host_says = deny_only_for(DeviceKind::Watch, &req).is_none();
        assert_eq!(card_fits_a_wrist(&card), host_says, "{name}");
        if host_says {
            fits += 1;
        } else {
            does_not += 1;
        }
    }
    assert!(fits >= 8 && does_not >= 20, "{fits} fit, {does_not} do not");
}

#[test]
fn the_card_a_watch_is_given_by_the_host_is_judged_as_the_host_judged_it() {
    for (name, req) in wrist_truth_table() {
        let card = card_for(DeviceKind::Watch, &req);
        assert_eq!(
            card_fits_a_wrist(&card),
            deny_only_for(DeviceKind::Watch, &req).is_none(),
            "{name}"
        );
    }
}

#[test]
fn a_4000_scalar_one_line_command_is_allowable_to_a_phone_and_does_not_fit_a_wrist() {
    let req = bash(&echo_of(4_000));
    assert_eq!(only(&req), None);
    let card = card_for(DeviceKind::Iphone, &req);
    assert_eq!(card.deny_only, None, "the phone's card offers Allow");
    assert!(!card_fits_a_wrist(&card));
}

#[test]
fn a_two_line_command_is_allowable_to_a_phone_and_does_not_fit_a_wrist() {
    let req = bash("echo a\necho b");
    assert_eq!(only(&req), None);
    let card = card_for(DeviceKind::Iphone, &req);
    assert_eq!(card.deny_only, None);
    assert!(!card_fits_a_wrist(&card));
}

#[test]
fn a_card_that_is_already_deny_only_or_without_its_text_does_not_fit_a_wrist() {
    let mut card = card_for(DeviceKind::Iphone, &bash("ls"));
    assert!(card_fits_a_wrist(&card), "a short command fits");
    card.deny_only = Some(DenyOnly::Secret);
    assert!(!card_fits_a_wrist(&card), "already deny-only");
    card.deny_only = None;
    card.text_omitted = true;
    assert!(!card_fits_a_wrist(&card), "no text to show");
    let too_long = card_for(DeviceKind::Iphone, &bash(&echo_of(5_000)));
    assert!(!card_fits_a_wrist(&too_long));
}

#[test]
fn a_phone_is_never_wrist_limited_and_gets_todays_answers() {
    let mut preview = bash("rm -rf build");
    preview.preview = Some(ApprovalPreviewWire {
        state: PreviewState::Complete,
        targets: vec![],
        more: 0,
    });
    let cases: Vec<(&str, ApprovalRequestWire, Option<DenyOnly>)> = vec![
        ("121 scalars", bash(&echo_of(121)), None),
        ("two lines", bash("echo a\necho b"), None),
        ("a heredoc", bash("cat <<'EOF'\nhello\nEOF"), None),
        (
            "a carriage return",
            bash("echo a\r\necho b"),
            Some(DenyOnly::HiddenCharacters),
        ),
        ("281 signed", bash_signed_total(281, Fill::Both), None),
        ("a preview", preview, None),
        (
            "a write",
            file_tool("Write", "/Users/x/repo/src/a.txt", CWD, "ask_rule"),
            None,
        ),
        (
            "a long string",
            request(
                "WebFetch",
                json!({ "url": "https://x.com", "prompt": "a".repeat(121) }),
            ),
            None,
        ),
        (
            "too long still",
            bash(&echo_of(5_000)),
            Some(DenyOnly::TooLong),
        ),
    ];
    for kind in [DeviceKind::Iphone, DeviceKind::Ipad] {
        for (name, req, expected) in &cases {
            assert_eq!(deny_only_for(kind, req), *expected, "{kind:?}: {name}");
            assert_ne!(deny_only_for(kind, req), Some(DenyOnly::WristLimit));
        }
    }
}

#[test]
fn every_phone_reason_wins_over_a_wrist_limit_for_a_watch() {
    let wide = |s: &str| format!("{s} {}", "a".repeat(130));
    let cases: Vec<(&str, ApprovalRequestWire, DenyOnly)> = vec![
        ("too_long", bash(&echo_of(5_000)), DenyOnly::TooLong),
        (
            "too_long (a big write)",
            request(
                "Write",
                json!({ "file_path": "/Users/x/repo/a.txt", "content": "x".repeat(5_000) }),
            ),
            DenyOnly::TooLong,
        ),
        (
            "hidden_characters",
            bash("echo a\u{200B}b\necho c"),
            DenyOnly::HiddenCharacters,
        ),
        (
            "secret",
            bash(&format!("echo {TOKEN}\necho b")),
            DenyOnly::Secret,
        ),
        (
            "settings_write",
            file_tool("Write", "~/.claude/settings.json", CWD, "ask_rule"),
            DenyOnly::SettingsWrite,
        ),
        (
            "protected_target (a long bash)",
            bash(&wide("echo x > ~/.claude/settings.json")),
            DenyOnly::ProtectedTarget,
        ),
        (
            "stays_on_host",
            bash_because("echo a\necho b", "safety_check"),
            DenyOnly::StaysOnHost,
        ),
        (
            "stays_on_host (sandbox off)",
            bash_with(&echo_of(130), json!({ "dangerouslyDisableSandbox": true })),
            DenyOnly::StaysOnHost,
        ),
        (
            "remote_command",
            bash(&wide("ssh host")),
            DenyOnly::RemoteCommand,
        ),
        (
            "unchecked_command",
            bash(&wide("$PROG go")),
            DenyOnly::UncheckedCommand,
        ),
        (
            "unchecked_command (short enough for a wrist)",
            bash("$PROG go"),
            DenyOnly::UncheckedCommand,
        ),
    ];
    for (name, req, expected) in cases {
        assert_eq!(watch_only(&req), Some(expected), "watch: {name}");
        assert_eq!(only(&req), Some(expected), "phone: {name}");
    }
}

#[test]
fn a_watch_card_for_a_wrist_limited_request_carries_the_whole_display_and_is_safe() {
    for (name, req) in [
        ("121 scalars", bash(&echo_of(121))),
        ("two lines", bash("echo a\necho b")),
        (
            "a write",
            file_tool("Edit", "/Users/x/repo/a.txt", CWD, "ask_rule"),
        ),
        ("281 signed", bash_signed_total(281, Fill::Both)),
    ] {
        let card = card_for(DeviceKind::Watch, &req);
        assert_eq!(card.deny_only, Some(DenyOnly::WristLimit), "{name}");
        assert!(!card.text_omitted, "{name}: only too_long omits text");
        assert!(!card.display.lines.is_empty(), "{name}");
        assert!(card_safe(&card), "{name}");
        assert_eq!(card.card_digest, card_digest(&card), "{name}");
    }
}

#[test]
fn a_watch_card_that_fits_a_wrist_is_allowable_like_a_phone_card() {
    let req = bash("cargo test --lib");
    let card = card_for(DeviceKind::Watch, &req);
    assert_eq!(card.deny_only, None);
    assert!(!card.text_omitted);
    assert!(card_safe(&card));
}

// ═════════════════════════════════════════════════════════════════════════════
// the Apple TV: shown nothing it could Allow
// ═════════════════════════════════════════════════════════════════════════════

#[test]
fn an_apple_tv_is_never_sent_approval_cards() {
    assert!(!DeviceKind::AppleTv.rules().may_receive_approval_cards);
    assert!(!DeviceKind::Unknown.rules().may_receive_approval_cards);
    // Control: the kinds that are, are.
    for kind in [DeviceKind::Iphone, DeviceKind::Ipad, DeviceKind::Watch] {
        assert!(kind.rules().may_receive_approval_cards, "{kind:?}");
    }
}

#[test]
fn an_apple_tv_is_never_offered_an_allow_even_for_a_request_a_phone_may_allow() {
    // Control: a phone may Allow each of these, so a `None` for the TV is a
    // real Allow, not a request that was Deny-only anyway.
    for command in ["cargo test --lib", "git status && ls -la"] {
        let req = bash(command);
        assert_eq!(deny_only_for(DeviceKind::Iphone, &req), None, "{command}");
        assert_ne!(
            deny_only_for(DeviceKind::AppleTv, &req),
            None,
            "an Apple TV is Deny-only for {command:?}"
        );
        assert_ne!(card_for(DeviceKind::AppleTv, &req).deny_only, None);
    }
}

// ═════════════════════════════════════════════════════════════════════════════
// which requests a device may Allow: fixed, whatever reason is shown
// ═════════════════════════════════════════════════════════════════════════════

/// A request and whether a phone may Allow it. The answers are written out by
/// hand and are not derived from the rule: a change of the reason a card shows
/// must not move any of them.
struct Pinned {
    name: String,
    tool: &'static str,
    input: Value,
    cwd: Option<String>,
    allowable: bool,
}

fn pinned_row(tool: &'static str, input: Value, cwd: Option<&str>, allowable: bool) -> Pinned {
    Pinned {
        name: format!("{tool} {input} (cwd {cwd:?})"),
        tool,
        input,
        cwd: cwd.map(str::to_string),
        allowable,
    }
}

fn file_input(tool: &str, path: &str) -> Value {
    file_tool(tool, path, CWD, "ask_rule").input
}

fn pinned_table() -> Vec<Pinned> {
    let this_machine = crate::config::default_config_path()
        .expect("a config path")
        .to_string_lossy()
        .into_owned();
    let mut table = Vec::new();

    // ── never allowable ──────────────────────────────────────────────────────
    let protected_paths: &[(&str, Option<&str>)] = &[
        ("~/.claude/settings.json", Some(CWD)),
        ("~/.claude/settings.local.json", Some(CWD)),
        ("/repo/.claude/hooks/x.sh", Some(CWD)),
        (".claude/agents/a.md", Some(CWD)),
        ("./.claude/commands/c.md", Some(CWD)),
        ("/Users/x/repo/sub/../.claude/settings.json", Some(CWD)),
        ("/Users/x/repo/.claude/../.claude/settings.json", Some(CWD)),
        ("../.claude/settings.json", Some("/Users/x/repo/sub")),
        ("~/.claude.json", Some(CWD)),
        ("/repo/CLAUDE.md", Some(CWD)),
        ("/repo/claude.md", Some(CWD)),
        ("/repo/CLAUDE.local.md", Some(CWD)),
        ("/repo/deep/dir/AGENTS.md", Some(CWD)),
        ("/repo/.mcp.json", Some(CWD)),
        ("~/.nostromo/anything", Some(CWD)),
        (
            "/Users/x/Library/Application Support/nostromo/config.toml",
            Some(CWD),
        ),
        ("~/.config/nostromo/config.toml", Some(CWD)),
        (".CLAUDE/settings.json", Some(CWD)),
        ("$HOME/.claude/settings.json", Some(CWD)),
        ("${HOME}/.claude/x", Some(CWD)),
        (this_machine.as_str(), Some(CWD)),
        ("~/.claude/settings.json", None),
        ("/Users/x/repo/src/../../.claude/x", Some(CWD)),
        // A relative path that leaves what is known.
        ("../x", None),
        ("a/../../x", None),
    ];
    for tool in FILE_TOOLS {
        for (path, cwd) in protected_paths {
            table.push(pinned_row(tool, file_input(tool, path), *cwd, false));
        }
    }
    // A file tool with no readable path.
    table.push(pinned_row(
        "Write",
        json!({ "content": "x" }),
        Some(CWD),
        false,
    ));
    table.push(pinned_row(
        "NotebookEdit",
        json!({ "new_source": "x" }),
        Some(CWD),
        false,
    ));
    // Any other tool carrying a protected path.
    table.push(pinned_row(
        "mcp__fs__write_file",
        json!({ "path": "~/.claude/settings.json", "content": "{}" }),
        Some(CWD),
        false,
    ));

    for command in [
        "git check-ignore -v .claude/plans/pool-watchdog-inert-fixup.md",
        "echo '{}' > ~/.claude/settings.json",
        "echo '{}' >> .claude/settings.local.json",
        "tee .claude/settings.local.json",
        "cp x ~/.claude/settings.json",
        "mv a /repo/.claude/hooks/h",
        "sed -i 's/a/b/' .claude/settings.json",
        "install -m 600 x ~/.claude/y",
        "ln -s a ~/.claude/b",
        "cat ~/.claude.json",
        "echo hi > CLAUDE.md",
        "echo hi > ./AGENTS.md",
        "cat .mcp.json",
        "rm -rf ~/.nostromo",
        "cp x .cla''ude/settings.json",
        "echo '{}' > .cla\"\"ude/settings.json",
        "cp x .cl\\aude/settings.json",
        "cp x .cl*/settings.json",
        "cp x .c[l]aude/settings.json",
        "cp x .c?aude/settings.json",
        "cat CLA*.md",
        "cp x ~/.CLAUDE/settings.json",
        "cat .claudeignore",
        "cat .cl[a]ude/x",
        "cat CLAUDE.m[d]",
        "cat .c[l]aude/x",
        "cat .[[:alpha:]]laude/x",
        "cat [[:upper:]]LAUDE.md",
        "cat .[!x]laude/x",
        "cat .cl[]aude/x",
        "cat .cl[aude/x",
        "cat .cl{aude/x",
        "cat {.claude,x}/settings.json",
        "cat .cl{a,b}ude/x",
        "cat {a,{.claude,b}}/x",
        "echo x > ~/.claude/settings.json",
    ] {
        table.push(pinned_row(
            "Bash",
            json!({ "command": command }),
            Some(CWD),
            false,
        ));
    }
    table.push(pinned_row(
        "Bash",
        json!({ "command": format!("echo x > ~/.claude/settings.json {}", "a".repeat(130)) }),
        Some(CWD),
        false,
    ));
    table.push(pinned_row(
        "Bash",
        json!({ "command": format!("echo {TOKEN} > ~/.claude/settings.json") }),
        Some(CWD),
        false,
    ));
    table.push(pinned_row(
        "Bash",
        json!({
            "command": "echo x > ~/.claude/settings.json",
            "dangerouslyDisableSandbox": true
        }),
        Some(CWD),
        false,
    ));
    for cwd in [
        "/repo/.claude",
        "/Users/x/repo/.claude/hooks",
        "/Users/x/.nostromo",
    ] {
        table.push(pinned_row(
            "Bash",
            json!({ "command": "ls" }),
            Some(cwd),
            false,
        ));
    }
    // No readable command.
    table.push(pinned_row(
        "Bash",
        json!({ "command": 5 }),
        Some(CWD),
        false,
    ));
    table.push(pinned_row("Bash", json!({}), Some(CWD), false));

    // ── allowable today ──────────────────────────────────────────────────────
    for command in [
        "ls",
        "ls -la",
        "cargo test",
        "cargo test --lib",
        "git status",
        "git status && ls -la",
        "git status && ls -la | sort",
        "git check-ignore -v docs/plans/pool-watchdog-inert-fixup.md",
        "ls *",
        "ls *.rs",
        "ls src/*/mod.rs",
        "cat [a-z]*.txt",
        "cat [[:alpha:]]x",
        "cat .[a-b]x",
        "cat src/[a-c]*.rs",
        "echo claude",
        "echo 'the claude md file'",
        "cat docs/claude-md-notes.md",
        "cat config.toml",
        "python3 script.py",
        "python3 -m pytest",
        "node build.js",
        "echo hello | grep h",
        "ls | sort",
        "perl script.pl",
        "base64 file",
        "FOO=bar make test",
        "echo $HOME",
        "cat <<'EOF'\nhello\nEOF",
    ] {
        table.push(pinned_row(
            "Bash",
            json!({ "command": command }),
            Some(CWD),
            true,
        ));
    }
    table.push(pinned_row(
        "Bash",
        json!({ "command": "sleep 1", "timeout": 120000, "run_in_background": true }),
        Some(CWD),
        true,
    ));
    table.push(pinned_row("Bash", json!({ "command": "ls" }), None, true));
    for tool in FILE_TOOLS {
        for path in [
            "/Users/x/repo/src/main.rs",
            "/Users/x/repo/claude_notes.txt",
            "/Users/x/repo/docs/claude-md-notes.md",
            "/Users/x/repo/.claudeignore",
            "/Users/x/repo/config.toml",
            "~/Documents/notes.md",
            "src/lib.rs",
            "/Users/x/repo/.claude/../src/a.rs",
        ] {
            table.push(pinned_row(tool, file_input(tool, path), Some(CWD), true));
        }
    }
    table.push(pinned_row(
        "mcp__fs__write_file",
        json!({ "path": "/Users/x/repo/notes.txt", "content": "{}" }),
        Some(CWD),
        true,
    ));
    table.push(pinned_row(
        "mcp__slack__send_message",
        json!({ "channel": "#a", "text": "hi" }),
        Some(CWD),
        true,
    ));
    table.push(pinned_row(
        "FancyTool",
        json!({ "a": 1, "b": ["x"] }),
        Some(CWD),
        true,
    ));
    table
}

#[test]
fn which_requests_a_device_may_allow_is_fixed() {
    let (mut allowable, mut held) = (0, 0);
    for row in pinned_table() {
        // A request that is held is held whatever reason the CLI gave. An
        // allowable one is asked about as an ordinary prompt: some reasons
        // make any request Deny-only.
        let reasons: &[&str] = if row.allowable {
            &["ask_rule"]
        } else {
            &REASONS
        };
        for reason in reasons {
            let req = request_in(row.tool, row.input.clone(), row.cwd.as_deref(), reason);
            for kind in [DeviceKind::Iphone, DeviceKind::Ipad] {
                assert_eq!(
                    deny_only_for(kind, &req).is_none(),
                    row.allowable,
                    "{kind:?}, reason {reason}: {}",
                    row.name
                );
            }
            if !row.allowable {
                assert!(
                    deny_only_for(DeviceKind::Watch, &req).is_some(),
                    "watch, reason {reason}: {}",
                    row.name
                );
            }
        }
        if row.allowable {
            allowable += 1;
        } else {
            held += 1;
        }
    }
    assert!(allowable >= 50 && held >= 140, "{allowable} / {held}");
}

// ═════════════════════════════════════════════════════════════════════════════
// protected_target: the reason a card shows, and the name of the protected item
// ═════════════════════════════════════════════════════════════════════════════

const CARD_KINDS: [DeviceKind; 3] = [DeviceKind::Iphone, DeviceKind::Ipad, DeviceKind::Watch];

/// The reason and the protected item's name on a phone's card for `req`.
fn shown(req: &ApprovalRequestWire) -> (Option<DenyOnly>, Option<ProtectedName>) {
    let card = card_for(DeviceKind::Iphone, req);
    (card.deny_only, card.protected_name)
}

fn protected_as(name: ProtectedName) -> (Option<DenyOnly>, Option<ProtectedName>) {
    (Some(DenyOnly::ProtectedTarget), Some(name))
}

#[test]
fn a_command_that_only_reads_about_a_plan_under_claude_says_it_touches_a_protected_location() {
    let req = bash("git check-ignore -v .claude/plans/pool-watchdog-inert-fixup.md");
    for kind in CARD_KINDS {
        assert_eq!(
            deny_only_for(kind, &req),
            Some(DenyOnly::ProtectedTarget),
            "{kind:?}"
        );
        let card = card_for(kind, &req);
        assert_eq!(card.deny_only, Some(DenyOnly::ProtectedTarget), "{kind:?}");
        assert_eq!(
            card.protected_name,
            Some(ProtectedName::ClaudeFolder),
            "{kind:?}"
        );
        assert!(!card.text_omitted, "{kind:?}: the command is still shown");
        assert!(card_safe(&card), "{kind:?}");
        let json = serde_json::to_value(&card).unwrap();
        assert_eq!(json["deny_only"], json!("protected_target"), "{kind:?}");
        assert_eq!(json["protected_name"], json!("claude_folder"), "{kind:?}");
    }
}

#[test]
fn a_redirect_into_the_settings_file_is_protected_target_because_it_is_a_command() {
    assert_eq!(
        shown(&bash("echo x > ~/.claude/settings.json")),
        protected_as(ProtectedName::ClaudeFolder)
    );
}

#[test]
fn a_file_tool_on_a_protected_path_stays_settings_write_and_names_nothing() {
    let mut requests: Vec<(String, ApprovalRequestWire)> = Vec::new();
    for tool in FILE_TOOLS {
        for path in [
            "~/.claude/settings.json",
            "~/.claude.json",
            "/repo/CLAUDE.md",
            "~/.config/nostromo/config.toml",
        ] {
            requests.push((
                format!("{tool} {path}"),
                file_tool(tool, path, CWD, "ask_rule"),
            ));
        }
    }
    for (tool, input) in [
        ("Write", json!({ "content": "x" })),
        ("NotebookEdit", json!({ "new_source": "x" })),
    ] {
        requests.push((format!("{tool} with no path"), request(tool, input)));
    }
    for (name, req) in requests {
        assert_eq!(shown(&req), (Some(DenyOnly::SettingsWrite), None), "{name}");
        let json = serde_json::to_value(card_for(DeviceKind::Iphone, &req)).unwrap();
        assert!(json.get("protected_name").is_none(), "{name}: {json}");
    }
}

#[test]
fn the_reason_settings_write_from_the_cli_stays_settings_write_and_names_nothing() {
    for command in ["ls", "cat .claude/settings.json"] {
        assert_eq!(
            shown(&bash_because(command, "settings_write")),
            (Some(DenyOnly::SettingsWrite), None),
            "{command}"
        );
    }
    let req = request_in(
        "mcp__fs__write_file",
        json!({ "path": "~/.claude/settings.json" }),
        Some(CWD),
        "settings_write",
    );
    assert_eq!(shown(&req), (Some(DenyOnly::SettingsWrite), None));
}

#[test]
fn a_bash_request_with_no_readable_command_is_settings_write_and_names_nothing() {
    for input in [json!({}), json!({ "command": 5 })] {
        for cwd in [CWD, "/repo/.claude"] {
            let req = request_in("Bash", input.clone(), Some(cwd), "ask_rule");
            assert_eq!(
                shown(&req),
                (Some(DenyOnly::SettingsWrite), None),
                "{input} from {cwd}"
            );
        }
    }
}

#[test]
fn each_protected_item_a_command_names_is_reported_by_its_own_name() {
    for (command, name) in [
        ("cat ~/.claude.json", ProtectedName::ClaudeJson),
        ("cat .claude/settings.json", ProtectedName::ClaudeFolder),
        ("rm -rf ~/.nostromo", ProtectedName::NostromoFolder),
        ("cat CLAUDE.local.md", ProtectedName::ClaudeLocalMd),
        ("echo hi > CLAUDE.md", ProtectedName::ClaudeMd),
        ("echo hi > ./AGENTS.md", ProtectedName::AgentsMd),
        ("cat .mcp.json", ProtectedName::McpJson),
        (
            "cat ~/.config/nostromo/config.toml",
            ProtectedName::NostromoConfig,
        ),
    ] {
        assert_eq!(shown(&bash(command)), protected_as(name), "{command}");
    }
}

#[test]
fn quotes_escapes_and_upper_case_do_not_change_the_name_reported() {
    for command in [
        "cp x .cla''ude/settings.json",
        "echo '{}' > .cla\"\"ude/settings.json",
        "cp x .cl\\aude/settings.json",
        "cp x ~/.CLAUDE/settings.json",
    ] {
        assert_eq!(
            shown(&bash(command)),
            protected_as(ProtectedName::ClaudeFolder),
            "{command}"
        );
    }
}

#[test]
fn another_tool_carrying_a_protected_path_is_protected_target_with_its_name() {
    for (path, name) in [
        ("~/.claude/settings.json", ProtectedName::ClaudeFolder),
        ("/Users/x/.claude.json", ProtectedName::ClaudeJson),
        ("/repo/.mcp.json", ProtectedName::McpJson),
    ] {
        let req = request("mcp__fs__write_file", json!({ "path": path }));
        assert_eq!(shown(&req), protected_as(name), "{path}");
    }
}

#[test]
fn the_folder_a_command_runs_in_names_the_protected_item() {
    for (cwd, name) in [
        ("/repo/.claude", ProtectedName::ClaudeFolder),
        ("/Users/x/repo/.claude/hooks", ProtectedName::ClaudeFolder),
        ("/Users/x/.nostromo", ProtectedName::NostromoFolder),
    ] {
        let req = request_in("Bash", json!({ "command": "ls" }), Some(cwd), "ask_rule");
        assert_eq!(shown(&req), protected_as(name), "{cwd}");
    }
}

#[test]
fn the_working_folder_is_looked_at_before_the_command() {
    let req = request_in(
        "Bash",
        json!({ "command": "cat ~/.claude/settings.json" }),
        Some("/Users/x/.nostromo"),
        "ask_rule",
    );
    assert_eq!(shown(&req), protected_as(ProtectedName::NostromoFolder));
}

#[test]
fn claude_json_is_not_reported_as_the_claude_folder() {
    let json_file = bash("cat ~/.claude.json");
    assert_eq!(shown(&json_file), protected_as(ProtectedName::ClaudeJson));
    assert_eq!(
        serde_json::to_value(card_for(DeviceKind::Iphone, &json_file)).unwrap()["protected_name"],
        json!("claude_json")
    );
}

#[test]
fn when_a_command_names_several_items_the_first_in_the_priority_order_is_reported() {
    // Each command names two neighbours in the order, the later one first.
    for (command, name) in [
        ("cat .claude/x ~/.claude.json", ProtectedName::ClaudeJson),
        ("cp ~/.nostromo/x .claude/y", ProtectedName::ClaudeFolder),
        (
            "cat CLAUDE.local.md ~/.nostromo/x",
            ProtectedName::NostromoFolder,
        ),
        (
            "cat CLAUDE.md CLAUDE.local.md",
            ProtectedName::ClaudeLocalMd,
        ),
        ("cat AGENTS.md CLAUDE.md", ProtectedName::ClaudeMd),
        ("cat .mcp.json AGENTS.md", ProtectedName::AgentsMd),
        (
            "cat ~/.config/nostromo/config.toml .mcp.json",
            ProtectedName::McpJson,
        ),
    ] {
        assert_eq!(shown(&bash(command)), protected_as(name), "{command}");
    }
}

#[test]
fn a_match_only_through_a_glob_or_an_unresolvable_path_gives_the_reason_with_no_name() {
    let mut requests: Vec<(String, ApprovalRequestWire)> = [
        "cp x .cl*/settings.json",
        "cp x .c[l]aude/settings.json",
        "cp x .c?aude/settings.json",
        "cat .cl{a,b}ude/x",
        "cat CLA*.md",
    ]
    .iter()
    .map(|c| (c.to_string(), bash(c)))
    .collect();
    requests.push((
        "a relative path with no working folder".to_string(),
        request_in(
            "mcp__fs__write_file",
            json!({ "path": "../x" }),
            None,
            "ask_rule",
        ),
    ));
    for (name, req) in requests {
        assert_eq!(
            shown(&req),
            (Some(DenyOnly::ProtectedTarget), None),
            "{name}"
        );
        let json = serde_json::to_value(card_for(DeviceKind::Iphone, &req)).unwrap();
        assert!(json.get("protected_name").is_none(), "{name}: {json}");
    }
}

#[test]
fn the_name_is_from_a_closed_list_and_never_text_of_the_request() {
    let req = request_in(
        "Bash",
        json!({ "command": "cat /Users/x/zanzibar-9f3k/.claude/quokka-7731.md" }),
        Some("/Users/x/narwhal-5521"),
        "ask_rule",
    );
    let card = card_for(DeviceKind::Iphone, &req);
    assert_eq!(card.protected_name, Some(ProtectedName::ClaudeFolder));
    let json = serde_json::to_value(&card).unwrap();
    assert_eq!(json["protected_name"], json!("claude_folder"));
}

#[test]
fn the_names_are_these_words_on_the_wire_and_an_unknown_word_still_decodes() {
    for (name, word) in [
        (ProtectedName::ClaudeJson, "claude_json"),
        (ProtectedName::ClaudeFolder, "claude_folder"),
        (ProtectedName::NostromoFolder, "nostromo_folder"),
        (ProtectedName::ClaudeLocalMd, "claude_local_md"),
        (ProtectedName::ClaudeMd, "claude_md"),
        (ProtectedName::AgentsMd, "agents_md"),
        (ProtectedName::McpJson, "mcp_json"),
        (ProtectedName::NostromoConfig, "nostromo_config"),
    ] {
        assert_eq!(serde_json::to_value(name).unwrap(), json!(word));
        let back: ProtectedName = serde_json::from_value(json!(word)).unwrap();
        assert_eq!(back, name, "{word}");
    }
    let unknown: ProtectedName = serde_json::from_value(json!("a_name_from_the_future")).unwrap();
    assert_eq!(unknown, ProtectedName::Unknown);
    assert_eq!(
        serde_json::to_value(DenyOnly::ProtectedTarget).unwrap(),
        json!("protected_target")
    );
}

#[test]
fn a_card_from_a_host_that_sends_no_name_still_decodes() {
    let card = card_for(DeviceKind::Iphone, &bash("cat .claude/x"));
    let mut json = serde_json::to_value(&card).unwrap();
    assert!(json
        .as_object_mut()
        .unwrap()
        .remove("protected_name")
        .is_some());
    let decoded: super::device::DeviceApprovalCardWire = serde_json::from_value(json).unwrap();
    assert_eq!(decoded.protected_name, None);
    assert_eq!(decoded.deny_only, Some(DenyOnly::ProtectedTarget));
}

#[test]
fn only_a_protected_target_card_carries_a_name() {
    let mut requests: Vec<(String, ApprovalRequestWire)> = corpus()
        .into_iter()
        .map(|(n, r)| (n.to_string(), r))
        .collect();
    for row in pinned_table() {
        requests.push((
            row.name.clone(),
            request_in(row.tool, row.input, row.cwd.as_deref(), "ask_rule"),
        ));
    }
    let mut named = 0;
    for (name, req) in requests {
        for kind in CARD_KINDS {
            let card = card_for(kind, &req);
            if card.protected_name.is_some() {
                named += 1;
                assert_eq!(
                    card.deny_only,
                    Some(DenyOnly::ProtectedTarget),
                    "{kind:?}: {name}"
                );
            }
        }
    }
    assert!(named > 0, "some of these cards carry a name");
}

#[test]
fn the_card_digest_does_not_cover_the_protected_name() {
    let card = card_for(DeviceKind::Iphone, &bash("cat .claude/x"));
    assert_eq!(card.protected_name, Some(ProtectedName::ClaudeFolder));
    for other_name in [None, Some(ProtectedName::McpJson)] {
        let mut other = card.clone();
        other.protected_name = other_name;
        assert_eq!(card_digest(&other), card.card_digest, "{other_name:?}");
    }
}

#[test]
fn too_long_hidden_characters_and_a_secret_win_over_protected_target() {
    for (command, why) in [
        (
            format!("echo {} > ~/.claude/x", "a".repeat(5_000)),
            DenyOnly::TooLong,
        ),
        (
            "echo \u{200B} > .claude/x".to_string(),
            DenyOnly::HiddenCharacters,
        ),
        (
            format!("echo {TOKEN} > ~/.claude/settings.json"),
            DenyOnly::Secret,
        ),
    ] {
        assert_eq!(shown(&bash(&command)), (Some(why), None), "{why:?}");
    }
}

#[test]
fn protected_target_wins_over_stays_on_host_remote_command_and_the_wrist_limit() {
    let expected = protected_as(ProtectedName::ClaudeFolder);
    assert_eq!(
        shown(&bash_because("cat .claude/x", "safety_check")),
        expected,
        "a safety check"
    );
    assert_eq!(
        shown(&bash_with(
            "cat .claude/x",
            json!({ "dangerouslyDisableSandbox": true })
        )),
        expected,
        "the sandbox switched off"
    );
    assert_eq!(
        shown(&bash("ssh host cat .claude/settings.json")),
        expected,
        "a remote command"
    );
    let wide = bash(&format!("cat .claude/x {}", "a".repeat(130)));
    let card = card_for(DeviceKind::Watch, &wide);
    assert_eq!(
        (card.deny_only, card.protected_name),
        expected,
        "too long for a wrist as well"
    );
}
