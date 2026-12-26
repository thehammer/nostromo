//! The run policy: no GitHub write from a Perri run.
//!
//! Every permission request of the [`super::PERRI_RUN_TAG`] session reaches the
//! approval broker (Bash is never pre-approved), and the broker hands it to
//! [`decide`] before anything else sees it: no card, no pending count, no
//! presenter, no device. [`decide`] is a pure function: a reviewed, read-only
//! allowlist, deny by default.
//!
//! `Read`, `Grep` and `Glob` are allowed on the run's scratch directory and the
//! review rules (`~/.claude/layers/<layer>/knowledge/review/`) only; every
//! other tool is refused.
//!
//! A Bash command is allowed only when
//!
//! 1. it parses whole ([`crate::approvals::shell::parse`], which joins line
//!    continuations as the shell does), with no here-doc and no unquoted `#`;
//! 2. it holds no `$`, backtick, `<(` or `>(` anywhere (not even quoted);
//! 3. no output redirection writes anything but `/dev/null`;
//! 4. **every** simple command (in every pipeline, list, group and subshell) is
//!    on the table below, called by bare name, with only the flags its entry
//!    lists (long flags match exactly, no abbreviations), and every path a
//!    writing `git` command or a `cd` names is inside the run's scratch
//!    directory.
//!
//! The table follows the strictness of [`crate::approvals::inert`] and reuses
//! its flag lists. It is best effort like every tokenizer rule; the operator's
//! answer is still the gate for posting (the run itself cannot post: no write
//! tools, the MCP fence, and this policy).

use std::path::{Component, Path};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

use crate::approvals::inert::{self, Flags};
use crate::approvals::shell::{self, SimpleCommand};

/// The `by_window` the audit records for every verdict of this policy.
pub const POLICY_WINDOW: &str = "perri-run-policy";

/// Why the policy refused a request (a closed code, safe to log).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DenyWhy {
    /// A tool other than Bash reached the broker.
    ToolNotAllowed,
    /// The command did not parse whole (or had a here-doc).
    Unparsed,
    /// A `$`, backtick, `<(` or `>(`.
    Expansion,
    /// An output redirection to anything but `/dev/null`.
    Redirect,
    /// A command, subcommand, flag or path not on the table.
    CommandNotAllowed,
    /// A read tool (`Read`, `Grep`, `Glob`) aimed outside what the run may read.
    PathNotAllowed,
}

impl DenyWhy {
    /// Every value.
    pub const ALL: &'static [DenyWhy] = &[
        DenyWhy::ToolNotAllowed,
        DenyWhy::Unparsed,
        DenyWhy::Expansion,
        DenyWhy::Redirect,
        DenyWhy::CommandNotAllowed,
        DenyWhy::PathNotAllowed,
    ];

    /// The closed code.
    pub fn as_str(self) -> &'static str {
        match self {
            DenyWhy::ToolNotAllowed => "tool_not_allowed",
            DenyWhy::Unparsed => "unparsed",
            DenyWhy::Expansion => "expansion",
            DenyWhy::Redirect => "redirect",
            DenyWhy::CommandNotAllowed => "command_not_allowed",
            DenyWhy::PathNotAllowed => "path_not_allowed",
        }
    }
}

/// The policy's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunVerdict {
    Allow,
    Deny(DenyWhy),
}

/// What the model reads when the policy refuses a request.
pub fn deny_message(why: DenyWhy) -> String {
    format!(
        "Not allowed in an unattended Perri review run ({}). Use read-only commands; never post to GitHub.",
        why.as_str()
    )
}

/// Counts the policy's verdicts (the broker notes each one). The runner reads
/// the denial total to give each decision the denials since the previous one
/// (`denied_commands`), and the call total to tell a session that started
/// working (a Bash command) from one that never did.
#[derive(Debug, Default)]
pub struct DenyCounter {
    denials: AtomicU64,
    calls: AtomicU64,
}

impl DenyCounter {
    /// One more denial.
    pub fn note(&self) {
        self.denials.fetch_add(1, Ordering::SeqCst);
    }

    /// Every denial since the daemon started.
    pub fn total(&self) -> u64 {
        self.denials.load(Ordering::SeqCst)
    }

    /// One more request judged by the policy (allowed or denied).
    pub fn note_call(&self) {
        self.calls.fetch_add(1, Ordering::SeqCst);
    }

    /// Every request the policy judged since the daemon started.
    pub fn calls(&self) -> u64 {
        self.calls.load(Ordering::SeqCst)
    }
}

/// Decide one permission request of the run session: `tool_name` and its
/// `input` as the CLI sent them; `scratch` is the run's working directory.
/// The operator's home directory is this process's.
pub fn decide(tool_name: &str, input: &Value, scratch: &Path) -> RunVerdict {
    decide_for_home(tool_name, input, scratch, dirs_next::home_dir().as_deref())
}

/// [`decide`] with the home directory given (`~` in a read tool's path, and
/// the review rules under it).
pub fn decide_for_home(
    tool_name: &str,
    input: &Value,
    scratch: &Path,
    home: Option<&Path>,
) -> RunVerdict {
    match tool_name {
        "Bash" => match input.get("command").and_then(Value::as_str) {
            Some(command) => decide_bash(command, scratch),
            None => RunVerdict::Deny(DenyWhy::Unparsed),
        },
        "Read" | "Grep" | "Glob" => {
            if read_tool_allowed(tool_name, input, scratch, home) {
                RunVerdict::Allow
            } else {
                RunVerdict::Deny(DenyWhy::PathNotAllowed)
            }
        }
        _ => RunVerdict::Deny(DenyWhy::ToolNotAllowed),
    }
}

// ── the read tools ────────────────────────────────────────────────────────────

/// `Read` (`file_path`), `Grep` (`path`, its `glob` filter) and `Glob`
/// (`pattern` under `path`) read only the run's scratch directory (relative
/// paths are inside it: the session starts there) and the repositories'
/// review rules, `~/.claude/layers/<layer>/knowledge/review/`. Nothing else
/// under the home directory (credentials, keys, settings) and nothing
/// outside it.
fn read_tool_allowed(tool: &str, input: &Value, scratch: &Path, home: Option<&Path>) -> bool {
    let field = |key: &str| input.get(key).and_then(Value::as_str);
    match tool {
        "Read" => field("file_path").is_some_and(|p| readable(p, scratch, home)),
        "Grep" => {
            field("path").is_none_or(|p| readable(p, scratch, home))
                && field("glob").is_none_or(|g| relative_pattern(g))
        }
        "Glob" => {
            let Some(pattern) = field("pattern") else {
                return false;
            };
            match field("path") {
                // The pattern is read under the directory: the two together
                // must name only what the run may read (the directory itself
                // may be above it: `*/knowledge/review/<repo>.md` under
                // `~/.claude/layers` lists review rules and nothing else).
                Some(dir) => {
                    untrimmed_free(dir)
                        && relative_pattern(pattern)
                        && readable(
                            &format!("{}/{pattern}", dir.trim_end_matches('/')),
                            scratch,
                            home,
                        )
                }
                None => readable(pattern, scratch, home),
            }
        }
        _ => false,
    }
}

/// A pattern or path that names nothing above where it is read: not
/// absolute, not `~`, no `..`, nothing a glob could turn into `..`.
fn relative_pattern(pattern: &str) -> bool {
    untrimmed_free(pattern) && !pattern.starts_with(['/', '~']) && plain_path(Path::new(pattern))
}

/// No surrounding whitespace and no control or invisible format character:
/// what is checked is what the CLI opens, whether or not it trims
/// (` /etc/passwd` is relative here, absolute once trimmed; JavaScript's
/// `trim` also strips U+FEFF, which Rust's does not).
fn untrimmed_free(path: &str) -> bool {
    path == path.trim() && !path.chars().any(hidden)
}

/// A control character or an invisible format character (byte order mark,
/// zero-width space and joiners, direction marks, word joiner).
fn hidden(c: char) -> bool {
    c.is_control() || matches!(c, '\u{feff}' | '\u{200b}'..='\u{200f}' | '\u{2060}')
}

/// No `..`, no brace or bracket (`{a,..}` and `[.][.]` can become `..`), and
/// no component made only of `.`, `?` and `*` (`.?` or `.*` can match `..`)
/// other than `*` and `**`.
fn plain_path(path: &Path) -> bool {
    path.components().all(|c| match c {
        Component::RootDir | Component::CurDir => true,
        Component::Normal(name) => name.to_str().is_some_and(|n| {
            // `.. ` is `..` to anything that trims.
            n == n.trim()
                && !n.chars().any(hidden)
                && !n.contains(['{', '}', '[', ']'])
                && (matches!(n, "*" | "**") || !n.chars().all(|ch| matches!(ch, '.' | '?' | '*')))
        }),
        Component::ParentDir | Component::Prefix(_) => false,
    })
}

/// May a read tool read `path` (a file, a directory to search, a pattern)?
fn readable(path: &str, scratch: &Path, home: Option<&Path>) -> bool {
    if !untrimmed_free(path) {
        return false;
    }
    let expanded = if path == "~" || path.starts_with("~/") {
        match home {
            Some(home) => home.join(path[1..].trim_start_matches('/')),
            None => return false,
        }
    } else if path.is_empty() || path.starts_with('~') {
        // `~user`, `~+`, `~-`: someone else's home or the shell's directories.
        return false;
    } else {
        Path::new(path).to_path_buf()
    };
    if !plain_path(&expanded) {
        return false;
    }
    if expanded.is_relative() {
        return true;
    }
    (scratch.is_absolute() && expanded.starts_with(scratch))
        || home.is_some_and(|home| in_review_rules(&expanded, home))
}

/// `<home>/.claude/layers/<layer>/knowledge/review` or below it.
fn in_review_rules(path: &Path, home: &Path) -> bool {
    let Ok(rest) = path.strip_prefix(home.join(".claude").join("layers")) else {
        return false;
    };
    let mut parts = rest.components();
    matches!(
        (parts.next(), parts.next(), parts.next()),
        (Some(Component::Normal(_)), Some(Component::Normal(k)), Some(Component::Normal(r)))
            if k == "knowledge" && r == "review"
    )
}

/// Decide one Bash command line.
pub fn decide_bash(command: &str, scratch: &Path) -> RunVerdict {
    // `$`, backticks and process substitution anywhere, quoted or not: the
    // tokenizer keeps them verbatim, and `$'…'` or `${…}` can build anything.
    if command.contains(['$', '`']) || command.contains("<(") || command.contains(">(") {
        return RunVerdict::Deny(DenyWhy::Expansion);
    }
    // The original text is parsed: the tokenizer joins line continuations the
    // way the shell does (outside single quotes only). Rewriting the text first
    // would not: `a \\<newline>b` is two commands to the shell.
    let parsed = shell::parse(command);
    // An unquoted `#` is a comment to the tokenizer in places the shell may not
    // agree (`2>&1#`): refused, so nothing it skips can run.
    if parsed.unparsed
        || unquoted(command).contains('#')
        || parsed.expanding_heredoc
        || !parsed.heredocs.is_empty()
        || parsed.commands.is_empty()
    {
        return RunVerdict::Deny(DenyWhy::Unparsed);
    }
    if parsed
        .commands
        .iter()
        .any(|c| c.file_writes.iter().any(|w| w.text != "/dev/null"))
    {
        return RunVerdict::Deny(DenyWhy::Redirect);
    }
    // Unquoted parentheses: a subshell to bash, a glob qualifier (which can
    // run a command) or `=( )` to zsh. A review needs none of them.
    if !unquoted(command).contains(['(', ')'])
        && parsed
            .commands
            .iter()
            .all(|c| command_allowed(command, c, scratch))
    {
        RunVerdict::Allow
    } else {
        RunVerdict::Deny(DenyWhy::CommandNotAllowed)
    }
}

fn command_allowed(raw: &str, cmd: &SimpleCommand, scratch: &Path) -> bool {
    // A `-c` / `eval` payload or a here-doc fed to a shell: never.
    if cmd.depth > 0 || !cmd.herestrings.is_empty() {
        return false;
    }
    let mut words = cmd.words.as_slice();
    // `{ a; b; }`: the group's braces are not commands.
    if words.first().is_some_and(|w| w.text == "{") {
        words = &words[1..];
    }
    if words.len() == 1 && words[0].text == "}" {
        return true;
    }
    let Some(first) = words.first() else {
        return false;
    };
    if first.dynamic || first.text.contains('/') || shell::is_assignment(&first.text) {
        return false;
    }
    // A brace, comment or glob character outside quotes can build a flag or a
    // path the table never saw (`--pre=…` from a file name).
    let mut args: Vec<&str> = Vec::with_capacity(words.len());
    let mut globbed: Vec<&str> = Vec::new();
    for w in &words[1..] {
        if w.dynamic || not_plain(raw, w) {
            return false;
        }
        // A `}` here is an argument (the shell closes a group only in a
        // command's position, the one-word case above), so it is kept.
        if has_glob(raw, w) {
            globbed.push(w.text.as_str());
        }
        args.push(w.text.as_str());
    }
    if not_plain(raw, first) || has_glob(raw, first) {
        return false;
    }
    let name = first.text.as_str();
    globs_allowed(name, &args, &globbed) && program_allowed(name, &args, scratch)
}

/// A word with an unquoted `*`, `?` or `[`: the shell may turn it into any
/// number of words, so a check on the text the table sees (a count of
/// operands, a host, a path) would not hold for what the program gets.
fn has_glob(raw: &str, word: &shell::Word) -> bool {
    raw.get(word.span.clone())
        .is_none_or(|written| unquoted(written).contains(['*', '?', '[']))
}

/// Globs only where every operand is an input that is read: `ls`, `cat`,
/// `rg`, `grep`, `wc`, `head`, `tail` (a name `not_plain` lets through cannot
/// start with `-`). Elsewhere only a `?` in a `gh api` endpoint
/// (`contents/a.php?ref=<sha>`), which can only expand to names under that
/// same path.
fn globs_allowed(name: &str, args: &[&str], globbed: &[&str]) -> bool {
    if globbed.is_empty() || matches!(name, "ls" | "cat" | "rg" | "grep" | "wc" | "head" | "tail") {
        return true;
    }
    name == "gh"
        && args.first() == Some(&"api")
        && globbed
            .iter()
            .all(|w| !w.starts_with('-') && !w.contains(['*', '[']))
}

/// A word with an unquoted brace (brace expansion can build a flag), or one
/// that starts with an unquoted glob character (a file named `--pre=…` would
/// become a flag). A glob after a literal first character (`a.php?ref=x`) can
/// only expand to words that start with that character.
fn not_plain(raw: &str, word: &shell::Word) -> bool {
    let Some(written) = raw.get(word.span.clone()) else {
        return true;
    };
    if word.text == "}" {
        return false;
    }
    let bare = unquoted(written);
    // A glob can only expand to names that start with the word's first
    // written character, so that character must be a plain literal: not a
    // quote (`""*`), a backslash, a dash (`-*`) or a glob itself. `~/` (the
    // home directory, not `~user`, `~+` or `~-`) only for the review rules
    // (`ls ~/.claude/layers/*/knowledge/review/<repo>.md`): a glob elsewhere
    // under home would list what the read tools may not read. No quote or
    // backslash in it, so the text checked is the text the program gets
    // (`review/".."/*` is `review/../*` to it).
    let safe_start = (written.starts_with("~/")
        && !written.contains(['\'', '"', '\\'])
        && plain_path(Path::new(&bare))
        && in_review_rules(Path::new(&bare), Path::new("~")))
        || written
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '/' | '_'));
    bare.contains(['{', '}']) || (bare.contains(['*', '?', '[']) && !safe_start)
}

/// The characters of `word` as written that are outside quotes and not escaped.
fn unquoted(word: &str) -> String {
    let mut out = String::new();
    let mut chars = word.chars();
    let (mut single, mut double) = (false, false);
    while let Some(c) = chars.next() {
        match c {
            '\\' if !single => {
                chars.next();
            }
            '\'' if !double => single = !single,
            '"' if !single => double = !double,
            _ if single || double => {}
            _ => out.push(c),
        }
    }
    out
}

fn program_allowed(name: &str, args: &[&str], scratch: &Path) -> bool {
    match name {
        "gh" => gh_allowed(args),
        "git" => git_allowed(args, scratch),
        "jq" => inert::flags_allowed(args, &JQ),
        "rg" => inert::flags_allowed(args, &inert::RG),
        "grep" => inert::flags_allowed(args, &inert::GREP),
        "cat" => inert::flags_allowed(args, &CAT),
        "head" | "tail" => inert::flags_allowed(args, &HEAD_TAIL),
        "wc" => inert::flags_allowed(args, &WC),
        "sort" => inert::flags_allowed(args, &inert::SORT),
        // `uniq in out` writes `out`.
        "uniq" => inert::flags_allowed(args, &inert::UNIQ) && positionals(args, &inert::UNIQ) <= 1,
        "cut" => inert::flags_allowed(args, &CUT),
        "tr" => inert::flags_allowed(args, &TR),
        "ls" => inert::flags_allowed(args, &inert::LS),
        "diff" => inert::flags_allowed(args, &DIFF),
        // `date -s` sets the clock.
        "date" => inert::flags_allowed(args, &DATE),
        "echo" | "true" | "test" | "basename" | "dirname" => true,
        // `printf -v` assigns a variable: no options.
        "printf" => args.first().is_none_or(|t| !t.starts_with('-')),
        "cd" => cd_allowed(args, scratch),
        "sed" => sed_allowed(args),
        "find" => find_allowed(args),
        _ => false,
    }
}

/// Words that are not flags (or flag values) under `spec`.
fn positionals(args: &[&str], spec: &Flags) -> usize {
    values_removed(args, spec).len()
}

// ── gh ────────────────────────────────────────────────────────────────────────

const GH_REPO_JSON: &[&str] = &["repo", "json", "jq", "template"];

const GH_PR_VIEW: Flags = Flags {
    short: "c",
    short_value: "Rqt",
    long: &["comments"],
    long_value: GH_REPO_JSON,
    digits: false,
};

const GH_PR_DIFF: Flags = Flags {
    short: "",
    short_value: "R",
    long: &["name-only", "patch"],
    long_value: &["repo", "color"],
    digits: false,
};

const GH_PR_CHECKS: Flags = Flags {
    short: "",
    short_value: "Rqt",
    long: &["required"],
    long_value: GH_REPO_JSON,
    digits: false,
};

const GH_PR_LIST: Flags = Flags {
    short: "d",
    short_value: "RqtsLABHlS",
    long: &["draft"],
    long_value: &[
        "repo", "json", "jq", "template", "state", "limit", "author", "base", "head", "label",
        "search", "assignee",
    ],
    digits: false,
};

const GH_RUN_VIEW: Flags = Flags {
    short: "v",
    short_value: "Rqtja",
    long: &["log", "log-failed", "verbose", "exit-status"],
    long_value: &["repo", "json", "jq", "template", "job", "attempt"],
    digits: false,
};

const GH_RUN_LIST: Flags = Flags {
    short: "",
    short_value: "RqtLbwcseu",
    long: &[],
    long_value: &[
        "repo", "json", "jq", "template", "limit", "branch", "workflow", "commit", "status",
        "event", "user",
    ],
    digits: false,
};

const GH_REPO_VIEW: Flags = Flags {
    short: "",
    short_value: "qtb",
    long: &[],
    long_value: &["json", "jq", "template", "branch"],
    digits: false,
};

/// Not `--show-token`.
const GH_AUTH_STATUS: Flags = Flags {
    short: "",
    short_value: "",
    long: &[],
    long_value: &["hostname"],
    digits: false,
};

fn gh_allowed(args: &[&str]) -> bool {
    let (Some(group), Some(verb)) = (args.first(), args.get(1)) else {
        return false;
    };
    let rest = &args[2..];
    let read = |spec: &Flags| inert::flags_allowed(rest, spec) && gh_targets_github(rest, spec);
    match (*group, *verb) {
        ("pr", "view") => read(&GH_PR_VIEW),
        ("pr", "diff") => read(&GH_PR_DIFF),
        ("pr", "checks") => read(&GH_PR_CHECKS),
        ("pr", "list") => read(&GH_PR_LIST),
        ("run", "view") => read(&GH_RUN_VIEW),
        ("run", "list") => read(&GH_RUN_LIST),
        ("repo", "view") => {
            read(&GH_REPO_VIEW)
                && values_removed(rest, &GH_REPO_VIEW)
                    .iter()
                    .all(|r| gh_repo_ok(r))
        }
        ("auth", "status") => inert::flags_allowed(rest, &GH_AUTH_STATUS),
        ("api", _) => gh_api_allowed(&args[1..]),
        _ => false,
    }
}

/// Every repository a gh read names (`-R`/`--repo`, any form) is
/// `OWNER/NAME` or a `https://github.com/` URL, and no positional is a URL on
/// another host: `--repo evil.example/o/r` would send the request (and
/// whatever the model put in it) to another host.
fn gh_targets_github(rest: &[&str], spec: &Flags) -> bool {
    // The same walk as `values_removed`: a value is consumed with its flag,
    // so a `--` that is a value (`--search --`) does not end the flags.
    let mut i = 0;
    while i < rest.len() {
        let a = rest[i];
        i += 1;
        if a == "--" {
            break;
        }
        let repo = if let Some(long) = a.strip_prefix("--") {
            match long.split_once('=') {
                Some((name, value)) => (name == "repo").then_some(value),
                None if spec.long_value.contains(&long) => {
                    let value = rest.get(i).copied().unwrap_or("");
                    i += 1;
                    (long == "repo").then_some(value)
                }
                None => None,
            }
        } else if let Some(cluster) = a.strip_prefix('-').filter(|c| !c.is_empty()) {
            // The first value-taking short flag ends the cluster.
            match cluster
                .char_indices()
                .find(|(_, c)| spec.short_value.contains(*c))
            {
                Some((at, c)) if at + c.len_utf8() == cluster.len() => {
                    let value = rest.get(i).copied().unwrap_or("");
                    i += 1;
                    (c == 'R').then_some(value)
                }
                Some((at, 'R')) => Some(&cluster[at + 1..]),
                _ => None,
            }
        } else {
            None
        };
        if repo.is_some_and(|r| !gh_repo_ok(r)) {
            return false;
        }
    }
    values_removed(rest, spec)
        .iter()
        .all(|p| !p.contains("://") || p.starts_with("https://github.com/"))
}

/// `OWNER/NAME` on github.com, or a `https://github.com/` URL.
fn gh_repo_ok(repo: &str) -> bool {
    if repo.starts_with("https://github.com/") {
        return true;
    }
    let parts: Vec<&str> = repo.split('/').collect();
    parts.len() == 2 && parts.iter().all(|p| !p.is_empty()) && !repo.contains([':', '@'])
}

/// `gh api <path>`: GET only, no fields or input (they make it a POST), never
/// GraphQL or a full URL.
fn gh_api_allowed(args: &[&str]) -> bool {
    let mut path: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        i += 1;
        let (name, value): (&str, Option<&str>) = if let Some(long) = a.strip_prefix("--") {
            match long.split_once('=') {
                Some((n, v)) => (n, Some(v)),
                None => (long, None),
            }
        } else if let Some(short) = a.strip_prefix('-').filter(|s| !s.is_empty()) {
            // `-XPOST`, `-qJQ`, `-HAccept:…`: the letter, then an attached value.
            let mut chars = short.chars();
            let letter = chars.next().unwrap_or_default();
            let attached = chars.as_str();
            let name = match letter {
                'X' => "method",
                'q' => "jq",
                'H' => "header",
                _ => return false,
            };
            (name, (!attached.is_empty()).then_some(attached))
        } else {
            if path.replace(a).is_some() {
                return false; // one endpoint only
            }
            continue;
        };
        let mut take_value = || -> Option<&str> {
            match value {
                Some(v) => Some(v),
                None => {
                    let v = args.get(i).copied();
                    i += 1;
                    v
                }
            }
        };
        match name {
            "paginate" if value.is_none() => {}
            "method" => {
                if !take_value().is_some_and(|m| m.eq_ignore_ascii_case("GET")) {
                    return false;
                }
            }
            "jq" | "cache" => {
                if take_value().is_none() {
                    return false;
                }
            }
            "header" => {
                let accept = take_value().is_some_and(|h| {
                    h.split_once(':')
                        .is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case("accept"))
                });
                if !accept {
                    return false;
                }
            }
            _ => return false,
        }
    }
    let Some(path) = path else { return false };
    let bare = path.trim_start_matches('/');
    !(path.contains("://")
        || bare.eq_ignore_ascii_case("graphql")
        || bare.to_ascii_lowercase().starts_with("graphql"))
}

// ── git ───────────────────────────────────────────────────────────────────────

const GIT_REV_PARSE: Flags = Flags {
    short: "q",
    short_value: "",
    long: &[
        "short",
        "abbrev-ref",
        "verify",
        "show-toplevel",
        "git-dir",
        "is-inside-work-tree",
        "quiet",
        "symbolic-full-name",
    ],
    long_value: &[],
    digits: false,
};

const GIT_LS_FILES: Flags = Flags {
    short: "comdsz",
    short_value: "",
    long: &[
        "cached",
        "others",
        "modified",
        "deleted",
        "stage",
        "exclude-standard",
        "full-name",
    ],
    long_value: &[],
    digits: false,
};

const GIT_BLAME: Flags = Flags {
    short: "wsetlfnc",
    short_value: "LMC",
    long: &[
        "porcelain",
        "line-porcelain",
        "show-email",
        "show-name",
        "show-number",
        "root",
        "incremental",
    ],
    long_value: &[],
    digits: false,
};

const GIT_CAT_FILE: Flags = Flags {
    short: "ptse",
    short_value: "",
    long: &[],
    long_value: &[],
    digits: false,
};

const GIT_BRANCH_LIST: Flags = Flags {
    short: "arvl",
    short_value: "",
    long: &["list", "all", "remotes", "verbose", "no-color"],
    long_value: &[
        "contains",
        "merged",
        "no-merged",
        "points-at",
        "sort",
        "format",
    ],
    digits: false,
};

const GIT_MERGE_BASE: Flags = Flags {
    short: "a",
    short_value: "",
    long: &["all", "is-ancestor", "fork-point", "octopus"],
    long_value: &[],
    digits: false,
};

const GIT_STATUS: Flags = Flags {
    short: "sb",
    short_value: "",
    long: &["short", "branch", "porcelain", "long"],
    long_value: &[],
    digits: false,
};

const GIT_FETCH: Flags = Flags {
    short: "q",
    short_value: "",
    long: &["quiet", "no-tags", "tags", "prune", "force", "unshallow"],
    long_value: &["depth", "deepen", "shallow-since", "filter"],
    digits: false,
};

const GIT_CLONE: Flags = Flags {
    short: "qn",
    short_value: "b",
    long: &[
        "quiet",
        "no-checkout",
        "single-branch",
        "no-tags",
        "bare",
        "mirror",
        "shallow-submodules",
    ],
    long_value: &["depth", "branch", "filter", "shallow-since", "origin"],
    digits: false,
};

const GIT_WORKTREE_ADD: Flags = Flags {
    short: "fq",
    short_value: "",
    long: &["detach", "force", "quiet", "no-checkout", "checkout"],
    long_value: &[],
    digits: false,
};

const GIT_WORKTREE_REMOVE: Flags = Flags {
    short: "f",
    short_value: "",
    long: &["force"],
    long_value: &[],
    digits: false,
};

const GIT_WORKTREE_LIST: Flags = Flags {
    short: "v",
    short_value: "",
    long: &["porcelain", "verbose"],
    long_value: &[],
    digits: false,
};

/// `git [-C <dir>] [--no-pager] <read subcommand> …`, or a fetch, clone or
/// worktree whose paths and `-C` directory are all inside `scratch`. Never
/// `-c`, `--git-dir`, `--work-tree`, `--exec-path` or any other global option:
/// they make a config, a pager or an alias the program that runs.
fn git_allowed(args: &[&str], scratch: &Path) -> bool {
    let mut dirs: Vec<&str> = Vec::new();
    let mut i = 0;
    loop {
        match args.get(i) {
            Some(&"--no-pager") | Some(&"-P") | Some(&"--no-optional-locks") => i += 1,
            Some(&"-C") => {
                let Some(dir) = args.get(i + 1) else {
                    return false;
                };
                dirs.push(dir);
                i += 2;
            }
            _ => break,
        }
    }
    let Some(sub) = args.get(i) else { return false };
    let rest = &args[i + 1..];
    let writes = matches!(*sub, "fetch" | "clone" | "worktree");
    if writes && !dirs.iter().all(|d| inside(d, scratch)) {
        return false;
    }
    match *sub {
        "log" | "show" | "diff" => inert::flags_allowed(rest, &inert::GIT_HISTORY),
        "grep" => inert::flags_allowed(rest, &inert::GIT_GREP),
        "status" => inert::flags_allowed(rest, &GIT_STATUS),
        "rev-parse" => inert::flags_allowed(rest, &GIT_REV_PARSE),
        "ls-files" => inert::flags_allowed(rest, &GIT_LS_FILES),
        "blame" => inert::flags_allowed(rest, &GIT_BLAME),
        "cat-file" => inert::flags_allowed(rest, &GIT_CAT_FILE),
        "merge-base" => inert::flags_allowed(rest, &GIT_MERGE_BASE),
        // Only the listing form: `-d`, `-m`, `-c` and a bare name change branches.
        "branch" => {
            rest.iter().any(|a| *a == "--list" || *a == "-l")
                && inert::flags_allowed(rest, &GIT_BRANCH_LIST)
        }
        "fetch" => inert::flags_allowed(rest, &GIT_FETCH) && fetch_remote_allowed(rest),
        "clone" => inert::flags_allowed(rest, &GIT_CLONE) && clone_allowed(rest, scratch),
        "worktree" => worktree_allowed(rest, scratch),
        _ => false,
    }
}

/// A repository named by URL is GitHub over HTTPS: no other host (a URL can
/// carry data out), no transport helper (`ext::`), no `ssh://` or scp-style
/// `host:path`. A local path (no `:`) is a repository on this Mac.
fn source_allowed(source: &str) -> bool {
    source.starts_with("https://github.com/") || !(source.contains(':') || source.contains('@'))
}

/// `git fetch [flags] [<remote> [<refspec>…]]`: the remote is a plain remote
/// name (`origin`), a GitHub HTTPS URL or a local path; refspecs
/// (`pull/1/head:pr1`) follow it.
fn fetch_remote_allowed(rest: &[&str]) -> bool {
    match values_removed(rest, &GIT_FETCH).first() {
        None => true,
        Some(remote) => source_allowed(remote),
    }
}

/// `git clone [flags] <source> [<dir>]`: the source passes [`source_allowed`]
/// and the directory (when given) is inside scratch.
fn clone_allowed(rest: &[&str], scratch: &Path) -> bool {
    match values_removed(rest, &GIT_CLONE).as_slice() {
        [source] => source_allowed(source),
        [source, dir] => source_allowed(source) && inside(dir, scratch),
        _ => false,
    }
}

fn worktree_allowed(rest: &[&str], scratch: &Path) -> bool {
    let Some((verb, args)) = rest.split_first() else {
        return false;
    };
    match *verb {
        "list" => {
            inert::flags_allowed(args, &GIT_WORKTREE_LIST)
                && positionals(args, &GIT_WORKTREE_LIST) == 0
        }
        "add" => {
            if !inert::flags_allowed(args, &GIT_WORKTREE_ADD) {
                return false;
            }
            let words = values_removed(args, &GIT_WORKTREE_ADD);
            match words.as_slice() {
                [path] | [path, _] => inside(path, scratch),
                _ => false,
            }
        }
        "remove" => {
            if !inert::flags_allowed(args, &GIT_WORKTREE_REMOVE) {
                return false;
            }
            let words = values_removed(args, &GIT_WORKTREE_REMOVE);
            matches!(words.as_slice(), [path] if inside(path, scratch))
        }
        _ => false,
    }
}

/// The non-flag words of `args` under `spec` (flag values dropped), as
/// [`inert::flags_allowed`] reads them.
fn values_removed<'a>(args: &[&'a str], spec: &Flags) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        i += 1;
        if a == "--" {
            out.extend_from_slice(&args[i..]);
            break;
        }
        if let Some(long) = a.strip_prefix("--") {
            if !long.contains('=') && spec.long_value.contains(&long) {
                i += 1;
            }
        } else if let Some(cluster) = a.strip_prefix('-').filter(|c| !c.is_empty()) {
            for (at, c) in cluster.char_indices() {
                if spec.short_value.contains(c) {
                    if at + c.len_utf8() == cluster.len() {
                        i += 1;
                    }
                    break;
                }
            }
        } else {
            out.push(a);
        }
    }
    out
}

/// Is `path` inside `scratch`? Relative paths count when they never climb
/// (`..`): the session's working directory is the scratch directory, and `cd`
/// never leaves it. A `~` path never counts.
fn inside(path: &str, scratch: &Path) -> bool {
    // `~` is a home directory, `-` a flag, `+N` / `-N` a zsh directory-stack
    // entry and `=cmd` a zsh path expansion. A glob character could expand to
    // `..` (`./.[.]`), so none is allowed anywhere (quoted or not).
    if path.is_empty()
        || path.starts_with(['~', '-', '+', '='])
        || path.contains(['*', '?', '[', ']'])
    {
        return false;
    }
    let p = Path::new(path);
    if p.components().any(|c| matches!(c, Component::ParentDir)) {
        return false;
    }
    if p.is_absolute() {
        return scratch.is_absolute() && p.starts_with(scratch);
    }
    true
}

/// `cd <dir>` only into the scratch directory: an absolute path inside it or a
/// `./` path. A bare relative name may be resolved through `CDPATH`, a zsh
/// named directory or `cdable_vars` to somewhere else entirely; options
/// (`-P`, `--`), `-`, `~` and a bare `cd` are refused.
fn cd_allowed(args: &[&str], scratch: &Path) -> bool {
    matches!(args, [dir] if inside(dir, scratch)
        && (Path::new(dir).is_absolute() || *dir == "." || dir.starts_with("./")))
}

/// `sed -n '<addr>p' [files]` (or `-e`): it prints lines and nothing else (no
/// `w`, no `e`, no `-i`).
fn sed_allowed(args: &[&str]) -> bool {
    let mut quiet = false;
    let mut script: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        i += 1;
        match a {
            "-n" | "--quiet" | "--silent" => quiet = true,
            "-E" | "-r" => {}
            "-e" => {
                let Some(s) = args.get(i) else { return false };
                i += 1;
                if script.replace(s).is_some() {
                    return false;
                }
            }
            "-nE" | "-En" | "-nr" | "-rn" => quiet = true,
            _ if a.starts_with('-') => return false,
            _ if script.is_none() => script = Some(a),
            _ => {} // a file
        }
    }
    quiet && script.is_some_and(print_only_script)
}

/// `10p`, `10,20p`, `/re/p`, `/a/,/b/p`.
fn print_only_script(s: &str) -> bool {
    let Some(addr) = s.strip_suffix('p') else {
        return false;
    };
    let addr_ok = |a: &str| {
        (!a.is_empty() && a.bytes().all(|b| b.is_ascii_digit()))
            || (a.len() >= 2
                && a.starts_with('/')
                && a.ends_with('/')
                && !a[1..a.len() - 1].contains(['/', '\\']))
    };
    match addr.split_once(',') {
        Some((a, b)) => addr_ok(a) && addr_ok(b),
        None => addr_ok(addr),
    }
}

/// `find` without the actions that run, delete or write.
fn find_allowed(args: &[&str]) -> bool {
    const NEVER: &[&str] = &[
        "-exec", "-execdir", "-ok", "-okdir", "-delete", "-fprint", "-fprint0", "-fprintf", "-fls",
    ];
    !args
        .iter()
        .any(|a| NEVER.contains(a) || a.starts_with("-fprint"))
}

// ── the text tools ────────────────────────────────────────────────────────────

/// Not `--rawfile` / `--slurpfile` (they read files into the program; harmless,
/// but nothing here needs them), not `--from-file` (a program from a file).
const JQ: Flags = Flags {
    short: "rcsSjne",
    short_value: "",
    long: &[
        "raw-output",
        "compact-output",
        "slurp",
        "sort-keys",
        "join-output",
        "null-input",
        "exit-status",
        "tab",
        "raw-input",
    ],
    long_value: &["arg", "argjson", "indent"],
    digits: false,
};

const CAT: Flags = Flags {
    short: "nbsAvetu",
    short_value: "",
    long: &[],
    long_value: &[],
    digits: false,
};

const HEAD_TAIL: Flags = Flags {
    short: "qvr",
    short_value: "nc",
    long: &["quiet", "silent", "verbose"],
    long_value: &["lines", "bytes"],
    digits: true,
};

const WC: Flags = Flags {
    short: "lwcmL",
    short_value: "",
    long: &["lines", "words", "bytes", "chars"],
    long_value: &[],
    digits: false,
};

const CUT: Flags = Flags {
    short: "sz",
    short_value: "dfbc",
    long: &["only-delimited"],
    long_value: &[
        "delimiter",
        "fields",
        "bytes",
        "characters",
        "output-delimiter",
    ],
    digits: false,
};

const TR: Flags = Flags {
    short: "dsc",
    short_value: "",
    long: &[],
    long_value: &[],
    digits: false,
};

const DIFF: Flags = Flags {
    short: "uqwbBirNaty",
    short_value: "UC",
    long: &[
        "unified",
        "brief",
        "recursive",
        "ignore-all-space",
        "ignore-space-change",
        "ignore-blank-lines",
        "new-file",
        "text",
        "side-by-side",
        "color",
    ],
    long_value: &["context", "label", "exclude"],
    digits: false,
};

/// Not `-s` / `--set`.
const DATE: Flags = Flags {
    short: "uRI",
    short_value: "r",
    long: &["utc", "rfc-2822", "iso-8601"],
    long_value: &["date", "reference", "rfc-3339"],
    digits: false,
};
