//! The checks behind [`super::device::deny_only_for`]: what a request acts on
//! (for the size limits and for "was all of it shown"), which targets a phone
//! may never write, and the best-effort remote-command rule
//! (which also holds what it cannot check).
//!
//! The governing rule: a phone may Allow only what it was shown in full, and
//! nothing that changes what future prompts are needed. Everything here is a
//! pure function of the held request (never of what a device sent).
//!
//! **Best effort.** The remote-command and settings-mention rules read the
//! command text with a tokenizer and a few patterns; a determined author can
//! still hide a remote or settings write from them (see the table in
//! `docs/device-approvals.md`). The control is the operator reading the exact
//! text on the card; these rules only close the cheap dodges.

use std::sync::OnceLock;

use regex::Regex;
use serde_json::Value;

use super::display::{ApprovalDisplay, COMMAND_TOO_LARGE_LINE};
use super::request::ToolKind;
use super::shell;
use super::wire::ApprovalRequestWire;

/// Programs whose use from a device is always Deny-only (any word of the
/// command, nested ones included, by basename). A reviewed constant:
/// `rules::NEVER_COMMANDS` also holds wrappers (`sudo`, `env`...), which is a
/// different meaning, so it is not reused.
pub const REMOTE_PROGRAMS: &[&str] = &[
    "ssh",
    "scp",
    "sftp",
    "mosh",
    "kubectl",
    "aws",
    "session-manager-plugin",
    "tmux",
    "gcloud",
    "terraform",
    "terragrunt",
    "tofu",
    "opentofu",
    "helm",
    "az",
];

/// Interpreters that run inline code, and the flags that do it.
const INLINE_INTERPRETERS: &[(&str, &[char], &[&str])] = &[
    ("python", &['c'], &[]),
    ("perl", &['e', 'E'], &[]),
    ("ruby", &['e'], &[]),
    ("node", &['e', 'p'], &["--eval", "--print"]),
    ("nodejs", &['e', 'p'], &["--eval", "--print"]),
    ("php", &['r'], &[]),
    ("osascript", &['e'], &[]),
];

/// The strings a request acts on (a command, a path, text written): every
/// string in the input. Their scalars (newlines not counted) and lines are what
/// the size limits are measured on, so a request's size never depends on how
/// its display happened to be built.
fn acted_on_strings<'a>(input: &'a Value, out: &mut Vec<&'a str>) {
    match input {
        Value::String(s) => out.push(s),
        Value::Array(items) => items.iter().for_each(|v| acted_on_strings(v, out)),
        Value::Object(map) => map.values().for_each(|v| acted_on_strings(v, out)),
        _ => {}
    }
}

/// The scalars (`\n` not counted) and lines of everything `req` acts on. For
/// Bash only the command counts: its other fields are sent as extras.
pub(super) fn request_size(req: &ApprovalRequestWire) -> (usize, usize) {
    let mut strings = Vec::new();
    match req.input.get("command").and_then(Value::as_str) {
        Some(cmd) if ToolKind::of(&req.tool_name) == ToolKind::Bash => strings.push(cmd),
        _ => acted_on_strings(&req.input, &mut strings),
    }
    let scalars = strings
        .iter()
        .map(|s| s.chars().filter(|&c| c != '\n').count())
        .sum();
    let lines = strings.iter().map(|s| s.split('\n').count()).sum();
    (scalars, lines)
}

/// Is the display anything other than the exact rebuild of the input, or the
/// placeholder for a command too big to show? Then Allow is not possible: the
/// digest would not cover what the tool acts on.
pub(super) fn display_is_not_the_request(req: &ApprovalRequestWire) -> bool {
    let is_placeholder = req
        .display
        .lines
        .iter()
        .any(|l| l.segments.len() == 1 && l.segments[0].text == COMMAND_TOO_LARGE_LINE);
    // A command the tokenizer could not read whole is not shown as the
    // command it is.
    let unreadable_bash = ToolKind::of(&req.tool_name) == ToolKind::Bash && req.display.unparsed;
    is_placeholder
        || unreadable_bash
        || ApprovalDisplay::build(ToolKind::of(&req.tool_name), &req.input) != req.display
}

// ── what a phone may never write ─────────────────────────────────────────────

/// Does `req` write (or, for Bash, mention) Claude's own settings, hooks,
/// agents, commands, skills, memory files, MCP config, or Nostromo's own
/// config and state? Classified by target, never by the reason the CLI gave.
pub(super) fn touches_protected_target(req: &ApprovalRequestWire) -> bool {
    let cwd = req.cwd.as_deref();
    let name = req.tool_name.as_str();
    let path_of = |key: &str| req.input.get(key).and_then(Value::as_str);
    match name {
        "Write" | "Edit" | "MultiEdit" => {
            path_of("file_path").is_none_or(|p| protected_path(p, cwd))
        }
        "NotebookEdit" => path_of("notebook_path").is_none_or(|p| protected_path(p, cwd)),
        "Bash" => req
            .input
            .get("command")
            .and_then(Value::as_str)
            .is_none_or(|c| command_mentions_protected(c, cwd)),
        _ => {
            // Any other tool: a protected path in any string it carries.
            let mut strings = Vec::new();
            acted_on_strings(&req.input, &mut strings);
            strings.iter().any(|s| protected_path(s, cwd))
        }
    }
}

/// The protected item a request names, for the card's sentence. A closed set:
/// never text from the request. Declaration order is priority order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtectedName {
    ClaudeJson,
    ClaudeFolder,
    NostromoFolder,
    ClaudeLocalMd,
    ClaudeMd,
    AgentsMd,
    McpJson,
    NostromoConfig,
    #[serde(other)]
    Unknown,
}

/// The name of the protected item `req` carries, when one can be read off.
/// Words only: [`touches_protected_target`] has already decided, and nothing
/// here feeds that decision. `None` for a match that comes only from a glob or
/// an unresolvable path.
pub(super) fn protected_name(req: &ApprovalRequestWire) -> Option<ProtectedName> {
    let cwd = req.cwd.as_deref();
    if ToolKind::of(&req.tool_name) == ToolKind::Bash {
        let in_folder = cwd
            .and_then(|c| normalise(c, None))
            .and_then(|parts| name_in_components(&parts));
        return in_folder.or_else(|| {
            let command = req.input.get("command").and_then(Value::as_str)?;
            name_in_command(command)
        });
    }
    let mut strings = Vec::new();
    acted_on_strings(&req.input, &mut strings);
    strings
        .iter()
        .filter(|s| protected_path(s, cwd))
        .filter_map(|s| normalise(s, cwd))
        .filter_map(|parts| name_in_components(&parts))
        .min_by_key(|&name| name as u8)
}

fn name_in_components(parts: &[String]) -> Option<ProtectedName> {
    let has = |name: &str| parts.iter().any(|c| c.eq_ignore_ascii_case(name));
    let last = parts.last()?.to_lowercase();
    if last.starts_with(".claude.json") {
        Some(ProtectedName::ClaudeJson)
    } else if has(".claude") {
        Some(ProtectedName::ClaudeFolder)
    } else if has(".nostromo") {
        Some(ProtectedName::NostromoFolder)
    } else {
        match last.as_str() {
            "claude.local.md" => Some(ProtectedName::ClaudeLocalMd),
            "claude.md" => Some(ProtectedName::ClaudeMd),
            "agents.md" => Some(ProtectedName::AgentsMd),
            ".mcp.json" => Some(ProtectedName::McpJson),
            // Protected components, and nothing above: Nostromo's config.
            "config.toml" if protected_components(parts) => Some(ProtectedName::NostromoConfig),
            _ => None,
        }
    }
}

fn name_in_command(command: &str) -> Option<ProtectedName> {
    let text = command
        .chars()
        .filter(|c| !matches!(c, '\'' | '"' | '\\'))
        .collect::<String>()
        .to_lowercase();
    // `.claude.json` is its own name: it is not a mention of the folder.
    let without_json = text.replace(".claude.json", " ");
    [
        (text.contains(".claude.json"), ProtectedName::ClaudeJson),
        (
            without_json.contains(".claude"),
            ProtectedName::ClaudeFolder,
        ),
        (text.contains(".nostromo"), ProtectedName::NostromoFolder),
        (
            text.contains("claude.local.md"),
            ProtectedName::ClaudeLocalMd,
        ),
        (text.contains("claude.md"), ProtectedName::ClaudeMd),
        (text.contains("agents.md"), ProtectedName::AgentsMd),
        (text.contains(".mcp.json"), ProtectedName::McpJson),
        (
            text.contains("nostromo/config.toml"),
            ProtectedName::NostromoConfig,
        ),
    ]
    .into_iter()
    .find_map(|(hit, name)| hit.then_some(name))
}

const PROTECTED_FILES: &[&str] = &["claude.md", "claude.local.md", "agents.md", ".mcp.json"];

/// Lexical components of `path` after `~` / `$HOME` expansion, relative to
/// `cwd`, with `.` and `..` resolved. `None` when a relative path escapes what
/// is known (`..` past the start with no working folder).
fn normalise(path: &str, cwd: Option<&str>) -> Option<Vec<String>> {
    let (home, rest) = if path == "~" || path == "$HOME" || path == "${HOME}" {
        (true, "")
    } else if let Some(r) = path
        .strip_prefix("~/")
        .or_else(|| path.strip_prefix("$HOME/"))
        .or_else(|| path.strip_prefix("${HOME}/"))
    {
        (true, r)
    } else {
        (false, path)
    };
    let mut parts: Vec<String> = Vec::new();
    let absolute = home || rest.starts_with('/');
    if home {
        parts.push("~".into());
    } else if !absolute {
        if let Some(c) = cwd {
            parts = normalise(c, None)?;
        }
    }
    let mut unknown_start = !absolute && cwd.is_none();
    for comp in rest.split('/') {
        match comp {
            "" | "." => {}
            ".." => {
                if parts.pop().is_none() && unknown_start {
                    return None;
                }
                if parts.is_empty() && !absolute && cwd.is_none() {
                    unknown_start = true;
                }
            }
            c => parts.push(c.to_owned()),
        }
    }
    Some(parts)
}

/// Is `path` (as the tool will see it from `cwd`) a protected target?
pub(super) fn protected_path(path: &str, cwd: Option<&str>) -> bool {
    let Some(parts) = normalise(path, cwd) else {
        return true;
    };
    protected_components(&parts) || {
        // The real config file of this machine.
        crate::config::default_config_path()
            .ok()
            .and_then(|p| normalise(&p.to_string_lossy(), None))
            .is_some_and(|cfg| {
                cfg.len() == parts.len()
                    && cfg
                        .iter()
                        .zip(&parts)
                        .all(|(a, b)| a.eq_ignore_ascii_case(b))
            })
    }
}

fn protected_components(parts: &[String]) -> bool {
    let is = |c: &String, name: &str| c.eq_ignore_ascii_case(name);
    if parts.iter().any(|c| is(c, ".claude") || is(c, ".nostromo")) {
        return true;
    }
    let Some(last) = parts.last() else {
        return false;
    };
    let last_lc = last.to_lowercase();
    if last_lc.starts_with(".claude.json") || PROTECTED_FILES.contains(&last_lc.as_str()) {
        return true;
    }
    // `config.toml` of Nostromo, wherever the platform keeps its config dir.
    last_lc == "config.toml"
        && parts[..parts.len() - 1]
            .iter()
            .any(|c| c.to_lowercase().contains("nostromo"))
}

/// A command that names a protected path at all is Deny-only (cheap and safe):
/// redirections, `tee`, `cp`, `mv`, `sed -i`, `install`, `ln` and every other
/// writer are covered by the mention. A command run from inside such a folder
/// is covered too.
fn command_mentions_protected(command: &str, cwd: Option<&str>) -> bool {
    if cwd.is_some_and(|c| protected_path(c, None)) {
        return true;
    }
    let parsed = shell::parse(command);
    // Raw text and the words after quote removal (`.cla''ude` is `.claude`).
    let mut texts: Vec<String> = vec![command.to_lowercase()];
    // The raw text with quotes and escapes dropped: covers a redirection
    // target (`> .cla''ude/settings.json`), which the words do not hold.
    texts.push(
        command
            .chars()
            .filter(|c| !matches!(c, '\'' | '"' | '\\'))
            .collect::<String>()
            .to_lowercase(),
    );
    texts.push(
        parsed
            .commands
            .iter()
            .flat_map(|c| c.words.iter())
            .map(|w| w.text.to_lowercase())
            .collect::<Vec<_>>()
            .join(" "),
    );
    if parsed
        .commands
        .iter()
        .flat_map(|c| c.words.iter())
        .any(|w| glob_hits_protected_name(&w.pattern))
    {
        return true;
    }
    texts.iter().any(|t| {
        t.contains(".claude")
            || t.contains(".nostromo")
            || t.contains("claude.md")
            || t.contains("claude.local.md")
            || t.contains("agents.md")
            || t.contains(".mcp.json")
            || t.contains("nostromo/config.toml")
    }) || crate::config::default_config_path()
        .ok()
        .is_some_and(|p| command.contains(p.to_string_lossy().as_ref()))
}

/// Does a word that holds a glob or an expansion (`.cl*`, `.c?aude`, `CLA*.md`,
/// `.cl$x`; an expansion arrives as [`shell::WILDCARD`]) match, in any path
/// component, a name a phone may not write? A component that is only wildcards
/// is left alone (the shell's `*` skips dotfiles, and `ls *` is not a write).
fn glob_hits_protected_name(pattern: &str) -> bool {
    const NAMES: &[&str] = &[
        ".claude",
        ".claude.json",
        ".nostromo",
        "claude.md",
        "claude.local.md",
        "agents.md",
        ".mcp.json",
    ];
    pattern.split('/').any(|comp| {
        let is_wild =
            |c: char| matches!(c, '*' | '?' | '[' | ']' | '{' | '}') || c == shell::WILDCARD;
        if !comp.chars().any(is_wild) || comp.chars().all(is_wild) {
            return false;
        }
        let comp = comp.to_lowercase();
        NAMES.iter().any(|name| {
            // Globs skip a leading dot unless written.
            // (not for an expansion: it may be anything, a dot included)
            (comp.starts_with('.') || !name.starts_with('.') || comp.contains(shell::WILDCARD))
                && glob_match(&comp, name)
        })
    })
}

/// One pattern token.
#[derive(Clone, Copy, PartialEq)]
enum Tok {
    Lit(char),
    One,
    Run,
}

/// `*`, `{..}` and an expansion match any run; `?` and `[..]` match one
/// character (a bracket expression is one token, whatever is inside). A
/// generous reading: this only ever errs toward Deny-only. Linear in
/// `pattern × name` (a table, no backtracking).
fn glob_match(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let mut toks: Vec<Tok> = Vec::new();
    let mut i = 0;
    while i < p.len() {
        let c = p[i];
        i += 1;
        let tok = match c {
            '*' | shell::WILDCARD => Tok::Run,
            '?' => Tok::One,
            '[' => {
                // POSIX: an optional `!` / `^`, then a leading `]` is literal.
                let mut j = i;
                if matches!(p.get(j), Some('!' | '^')) {
                    j += 1;
                }
                if p.get(j) == Some(&']') {
                    j += 1;
                }
                match p[j.min(p.len())..].iter().position(|&x| x == ']') {
                    // A class inside the bracket (`[[:alpha:]]`): take through the last
                    // `]` as anything, so a mis-parse can never add a required character.
                    Some(_) if p[j..].contains(&'[') => {
                        i = p.iter().rposition(|&x| x == ']').map_or(p.len(), |k| k + 1);
                        Tok::Run
                    }
                    Some(end) => {
                        i = j + end + 1;
                        Tok::One
                    }
                    // No closing bracket: fail closed, it may match anything.
                    None => Tok::Run,
                }
            }
            '{' => {
                // Nested braces: up to the matching `}`; unclosed takes the rest.
                let mut depth = 1;
                while i < p.len() && depth > 0 {
                    match p[i] {
                        '{' => depth += 1,
                        '}' => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                }
                Tok::Run
            }
            // A stray closer: fail closed.
            '}' => Tok::Run,
            ']' => Tok::Run,
            other => Tok::Lit(other),
        };
        if tok == Tok::Run && toks.last() == Some(&Tok::Run) {
            continue;
        }
        toks.push(tok);
    }
    let n: Vec<char> = name.chars().collect();
    // ok[j]: the tokens so far match the first j characters of `name`.
    let mut ok = vec![false; n.len() + 1];
    ok[0] = true;
    for tok in toks {
        let mut next = vec![false; n.len() + 1];
        match tok {
            Tok::Run => {
                let mut any = false;
                for j in 0..=n.len() {
                    any |= ok[j];
                    next[j] = any;
                }
            }
            Tok::One => (1..=n.len()).for_each(|j| next[j] = ok[j - 1]),
            Tok::Lit(c) => (1..=n.len()).for_each(|j| next[j] = ok[j - 1] && n[j - 1] == c),
        }
        ok = next;
    }
    ok[n.len()]
}

// ── Bash fields other than `command` ─────────────────────────────────────────

/// `dangerouslyDisableSandbox` set to anything but `false`.
pub(super) fn sandbox_disabled(req: &ApprovalRequestWire) -> bool {
    ToolKind::of(&req.tool_name) == ToolKind::Bash
        && req
            .input
            .get("dangerouslyDisableSandbox")
            .is_some_and(|v| !matches!(v, Value::Bool(false) | Value::Null))
}

/// A Bash input field other than `command`, as the card carries it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CardExtra {
    pub name: String,
    pub value: String,
}

/// The longest extra value a card carries.
pub const MAX_EXTRA_CHARS: usize = 200;

/// Bash's fields other than `command` and the model's own `description` label
/// (which changes nothing), sorted by name, values as text. Empty for every
/// other tool: their whole input is in the display.
pub(super) fn bash_extras(req: &ApprovalRequestWire) -> Vec<CardExtra> {
    let (true, Some(map)) = (
        ToolKind::of(&req.tool_name) == ToolKind::Bash,
        req.input.as_object(),
    ) else {
        return Vec::new();
    };
    let mut extras: Vec<CardExtra> = map
        .iter()
        .filter(|(k, _)| !matches!(k.as_str(), "command" | "description"))
        .map(|(k, v)| CardExtra {
            name: k.clone(),
            value: match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            },
        })
        .collect();
    extras.sort_by(|a, b| a.name.cmp(&b.name));
    extras
}

// ── the remote-command rule (best effort) ────────────────────────────────────

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("a fixed pattern"))
}

/// `| sh`, `| sudo bash`, `|& zsh -s`...: output piped into a shell.
fn pipes_into_shell(text: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r"\|&?\s*(?:(?:sudo|env|nohup|exec)\s+(?:-\S+\s+)*)*(?:\S*/)?(?:sh|bash|zsh|dash|ksh|fish|ash)\b",
    )
    .is_match(text)
}

/// `base64 -d ... |` (or `--decode`): decoded into whatever comes next.
fn decodes_into_pipe(text: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"base64\s+(?:-\w*[dD]\w*|--decode)\b[^|;&\n]*\|").is_match(text)
}

/// A cloud / cluster / SSH environment assignment anywhere: `AWS_PROFILE=prod
/// anything`, `export KUBECONFIG=...`, `env AWS_...=x cmd`.
fn sets_remote_environment(text: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r"(?:^|[\s;&|(])(?:export\s+)?(?:AWS_\w*|AZURE_\w*|ARM_\w*|GOOGLE_\w*|GCLOUD_\w*|CLOUDSDK_\w*|KUBECONFIG|KUBE_\w*|TF_\w*|SSH_\w*|DOCKER_HOST)=",
    )
    .is_match(text)
}

fn basename_lc(word: &str) -> String {
    word.rsplit('/').next().unwrap_or_default().to_lowercase()
}

/// An interpreter given inline code.
fn runs_inline_code(words: &[shell::Word], at: usize) -> bool {
    let program = basename_lc(&words[at].text);
    let program = program.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    let Some((_, short, long)) = INLINE_INTERPRETERS.iter().find(|(n, _, _)| *n == program) else {
        return false;
    };
    words[at + 1..].iter().any(|w| {
        let t = w.text.as_str();
        long.contains(&t)
            || (t.starts_with('-')
                && !t.starts_with("--")
                && t.len() > 1
                && t[1..].chars().any(|c| short.contains(&c)))
    })
}

/// What the remote-command rule holds a request for. Either way it is Deny-only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RemoteRule {
    /// The request shows a remote or production command.
    Remote,
    /// Nothing shows one, but part of what it runs cannot be checked.
    Unchecked,
}

/// Is `req` a remote or production command, or one that hides what it runs
/// from the checks below? Covers the dodges that cost nothing (a variable or
/// substitution as the command word, inline interpreter code, a pipe into a
/// shell, a base64 decode into a pipe, a cloud environment assignment, the
/// infrastructure tools). Evidence of a remote command wins wherever it sits,
/// so the whole command is searched before it is called unchecked.
pub(super) fn remote_rule(req: &ApprovalRequestWire) -> Option<RemoteRule> {
    let remote_mcp = req.tool_name.to_lowercase().contains("remote_shell")
        || req
            .mcp
            .as_ref()
            .is_some_and(|m| m.tool.to_lowercase().contains("remote_shell"));
    if remote_mcp {
        return Some(RemoteRule::Remote);
    }
    if req.tool_name != "Bash" {
        return None;
    }
    let command = req.input.get("command").and_then(Value::as_str)?;
    // A continuation is no break to the shell: `aws ecs \` + newline +
    // `execute-command` is one command.
    let joined = command.replace("\\\n", "");
    let mut unchecked = false;
    for text in [joined.as_str(), command]
        .into_iter()
        .chain(command.lines())
        .chain(joined.lines())
    {
        if crate::approvals::guard::remote_shell_marker_strict(text).is_some() {
            if crate::approvals::guard::names_remote_shell(text) {
                return Some(RemoteRule::Remote);
            }
            unchecked = true;
        }
    }
    for text in [joined.as_str(), command] {
        if sets_remote_environment(text) {
            return Some(RemoteRule::Remote);
        }
        unchecked |= pipes_into_shell(text) || decodes_into_pipe(text);
        let parsed = shell::parse(text);
        // A command the tokenizer cannot read whole may hide anything.
        unchecked |= parsed.unparsed;
        for c in &parsed.commands {
            if c.words
                .iter()
                .any(|w| REMOTE_PROGRAMS.contains(&basename_lc(&w.text).as_str()))
            {
                return Some(RemoteRule::Remote);
            }
            if let Some(at) = shell::command_word_index(&c.words) {
                let w = &c.words[at];
                // `$prog args`, `$(which prog) host`, `` `x` ``: not a name that can be read.
                unchecked |= w.text.starts_with('$')
                    || w.text.starts_with('`')
                    || runs_inline_code(&c.words, at);
            }
        }
    }
    unchecked.then_some(RemoteRule::Unchecked)
}
