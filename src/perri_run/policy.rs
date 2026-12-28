//! The run policy: no GitHub write from a Perri run.
//!
//! Every permission request of the [`super::PERRI_RUN_TAG`] session reaches the
//! approval broker (Bash is never pre-approved), and the broker hands it to
//! [`decide`] before anything else sees it: no card, no pending count, no
//! presenter, no device. [`decide`] is a reviewed, read-only allowlist, deny by
//! default. It keeps no state and changes nothing; it looks at the file system
//! only to resolve symlinks.
//!
//! `Read`, `Grep`, `Glob` and every Bash reader read the run's scratch
//! directory, its transcript directory and the review rules
//! (`~/.claude/layers/<layer>/knowledge/review/`) only (see [`super::scope`]);
//! every other tool is refused.
//!
//! A Bash command is allowed only when
//!
//! 1. it parses whole ([`crate::approvals::shell::parse`], which joins line
//!    continuations as the shell does), with no here-doc and no unquoted `#`;
//! 2. it holds no `$`, backtick, `<(` or `>(` anywhere (not even quoted);
//! 3. no output redirection writes anything but `/dev/null`, and every input
//!    redirection reads a readable file;
//! 4. **every** simple command (in every pipeline, list, group and subshell) is
//!    on the table below, called by bare name, with only the flags its entry
//!    lists (long flags match exactly, no abbreviations), every file or
//!    directory it reads is a readable one, and every path a writing `git`
//!    command, `git -C` or a `cd` names is inside the run's scratch directory.
//!
//! A relative path is judged from the scratch directory, where every Bash
//! command starts (`CLAUDE_BASH_MAINTAIN_PROJECT_WORKING_DIR`), and from every
//! directory a `cd` earlier in the same command could have moved to.
//!
//! The table follows the strictness of [`crate::approvals::inert`] and reuses
//! its flag lists. It is best effort like every tokenizer rule; the operator's
//! answer is still the gate for posting (the run itself cannot post: no write
//! tools, the MCP fence, and this policy).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

use crate::approvals::inert::{self, Flags};
use crate::approvals::shell::{self, SimpleCommand};

use super::scope::{self, Operand, Scope};

/// The `by_window` the audit records for every verdict of this policy.
pub const POLICY_WINDOW: &str = "perri-run-policy";

/// Why the policy refused a request (a closed code, safe to log).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DenyWhy {
    /// A tool other than Bash, `Read`, `Grep` or `Glob` reached the broker.
    ToolNotAllowed,
    /// The command did not parse whole (or had a here-doc).
    Unparsed,
    /// A `$`, backtick, `<(` or `>(`.
    Expansion,
    /// An output redirection to anything but `/dev/null`.
    Redirect,
    /// A command, subcommand, flag or path not on the table.
    CommandNotAllowed,
    /// A read tool (`Read`, `Grep`, `Glob`) or a Bash reader aimed outside what
    /// the run may read.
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

/// Decide one Bash command line (this process's home directory).
pub fn decide_bash(command: &str, scratch: &Path) -> RunVerdict {
    decide("Bash", &serde_json::json!({ "command": command }), scratch)
}

/// [`decide`] with the home directory given (`~` in a path, and the review
/// rules and transcripts under it).
pub fn decide_for_home(
    tool_name: &str,
    input: &Value,
    scratch: &Path,
    home: Option<&Path>,
) -> RunVerdict {
    let scope = Scope { scratch, home };
    match tool_name {
        "Bash" => match input.get("command").and_then(Value::as_str) {
            Some(command) => match bash_allowed(command, scope) {
                Ok(()) => RunVerdict::Allow,
                Err(why) => RunVerdict::Deny(why),
            },
            None => RunVerdict::Deny(DenyWhy::Unparsed),
        },
        "Read" | "Grep" | "Glob" => {
            if read_tool_allowed(tool_name, input, scope) {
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
/// (`pattern` under `path`) read only what the run may read ([`Scope`]).
/// Nothing else under the home directory (credentials, keys, settings) and
/// nothing outside it.
fn read_tool_allowed(tool: &str, input: &Value, scope: Scope) -> bool {
    let field = |key: &str| input.get(key).and_then(Value::as_str);
    match tool {
        "Read" => field("file_path").is_some_and(|p| scope.tool_may_read(p)),
        "Grep" => {
            field("path").is_none_or(|p| scope.tool_may_read(p))
                && field("glob").is_none_or(scope::relative_pattern)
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
                    scope::untrimmed_free(dir)
                        && scope::relative_pattern(pattern)
                        && scope.tool_may_read(&format!("{}/{pattern}", dir.trim_end_matches('/')))
                }
                None => scope.tool_may_read(pattern),
            }
        }
        _ => false,
    }
}

// ── Bash ──────────────────────────────────────────────────────────────────────

/// Why a command is refused, or nothing.
type Checked = Result<(), DenyWhy>;

fn on_table(allowed: bool) -> Checked {
    allowed.then_some(()).ok_or(DenyWhy::CommandNotAllowed)
}

fn in_scope(readable: bool) -> Checked {
    readable.then_some(()).ok_or(DenyWhy::PathNotAllowed)
}

/// The most directories one command line's `cd`s may leave it in.
const MAX_BASES: usize = 16;

fn bash_allowed(command: &str, scope: Scope) -> Checked {
    // `$`, backticks and process substitution anywhere, quoted or not: the
    // tokenizer keeps them verbatim, and `$'…'` or `${…}` can build anything.
    if command.contains(['$', '`']) || command.contains("<(") || command.contains(">(") {
        return Err(DenyWhy::Expansion);
    }
    // The original text is parsed: the tokenizer joins line continuations the
    // way the shell does (outside single quotes only). Rewriting the text first
    // would not: `a \\<newline>b` is two commands to the shell.
    let parsed = shell::parse(command);
    let bare = unquoted(command);
    // An unquoted `#` is a comment to the tokenizer in places the shell may not
    // agree (`2>&1#`): refused, so nothing it skips can run.
    if parsed.unparsed
        || bare.contains('#')
        || parsed.expanding_heredoc
        || !parsed.heredocs.is_empty()
        || parsed.commands.is_empty()
    {
        return Err(DenyWhy::Unparsed);
    }
    // A redirection with no command still truncates its file.
    if parsed.bare_redirect
        || parsed
            .commands
            .iter()
            .any(|c| c.file_writes.iter().any(|w| w.text != "/dev/null"))
    {
        return Err(DenyWhy::Redirect);
    }
    // Unquoted parentheses: a subshell to bash, a glob qualifier (which can
    // run a command) or `=( )` to zsh. A review needs none of them.
    on_table(!bare.contains(['(', ')']) && !has_numeric_glob(&bare))?;
    // Every directory the shell could be in: a `cd` may fail, be skipped or run
    // in a pipeline's subshell, so the ones before it stay possible.
    let mut bases = vec![scope.scratch.to_path_buf()];
    for cmd in &parsed.commands {
        command_allowed(command, cmd, scope, &mut bases)?;
    }
    for file in &parsed.file_reads {
        let file = operand(command, file)?;
        in_scope(scope.operand_may_be_read(&file, &bases))?;
    }
    Ok(())
}

/// `<1-9>`, `<->`: a glob to zsh, two redirections to the tokenizer (`< 1-9 >`).
fn has_numeric_glob(bare: &str) -> bool {
    bare.split('<').skip(1).any(|rest| {
        rest.split_once('>').is_some_and(|(range, _)| {
            range.contains('-') && range.chars().all(|c| c.is_ascii_digit() || c == '-')
        })
    })
}

/// One command of the table, as its entry judges it.
#[derive(Clone, Copy)]
struct Call<'a> {
    args: &'a [&'a str],
    /// The same words, as paths.
    operands: &'a [Operand<'a>],
    scope: Scope<'a>,
    /// Every directory it could be running in.
    bases: &'a [PathBuf],
}

impl Call<'_> {
    /// May the command read the file or directory argument `at` names?
    fn may_read(&self, at: usize) -> bool {
        self.scope
            .operand_may_be_read(&self.operands[at], self.bases)
    }

    /// Without its first `n` arguments.
    fn skip(self, n: usize) -> Self {
        Call {
            args: &self.args[n..],
            operands: &self.operands[n..],
            ..self
        }
    }
}

/// `word` as the path the program would open. Refused when a brace, comment or
/// glob character outside quotes can build a flag or a path the table never saw
/// (`--pre=…` from a file name).
fn operand<'a>(raw: &str, word: &'a shell::Word) -> Result<Operand<'a>, DenyWhy> {
    on_table(!word.dynamic && !not_plain(raw, word))?;
    let written = raw.get(word.span.clone()).unwrap_or_default();
    Ok(Operand {
        text: &word.text,
        globbed: has_glob(raw, word),
        home: written == "~" || written.starts_with("~/"),
    })
}

fn command_allowed(
    raw: &str,
    cmd: &SimpleCommand,
    scope: Scope,
    bases: &mut Vec<PathBuf>,
) -> Checked {
    // A `-c` / `eval` payload or a here-doc fed to a shell: never.
    on_table(cmd.depth == 0 && cmd.herestrings.is_empty())?;
    let mut words = cmd.words.as_slice();
    // `{ a; b; }`: the group's braces are not commands.
    if words.first().is_some_and(|w| w.text == "{") {
        words = &words[1..];
    }
    if words.len() == 1 && words[0].text == "}" {
        return Ok(());
    }
    let Some((first, rest)) = words.split_first() else {
        return Err(DenyWhy::CommandNotAllowed);
    };
    let name = first.text.as_str();
    on_table(!name.contains('/') && !shell::is_assignment(name))?;
    on_table(!operand(raw, first)?.globbed)?;
    // A `}` here is an argument (the shell closes a group only in a command's
    // position, the one-word case above), so it is kept.
    let operands = rest
        .iter()
        .map(|w| operand(raw, w))
        .collect::<Result<Vec<_>, _>>()?;
    let args: Vec<&str> = operands.iter().map(|o| o.text).collect();
    on_table(globs_allowed(name, &operands))?;
    if name == "cd" {
        on_table(cd_allowed(&args, scope, bases))?;
        let moved = moved_to(bases, args[0]);
        bases.extend(moved);
        bases.sort();
        bases.dedup();
        return on_table(bases.len() <= MAX_BASES);
    }
    program_allowed(
        name,
        Call {
            args: &args,
            operands: &operands,
            scope,
            bases: bases.as_slice(),
        },
    )
}

/// Where `cd <dir>` (or `git -C <dir>`) leads from each of `bases`.
fn moved_to(bases: &[PathBuf], dir: &str) -> Vec<PathBuf> {
    bases.iter().map(|base| base.join(dir)).collect()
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
fn globs_allowed(name: &str, operands: &[Operand]) -> bool {
    if matches!(name, "ls" | "cat" | "rg" | "grep" | "wc" | "head" | "tail") {
        return true;
    }
    let api = name == "gh" && operands.first().is_some_and(|o| o.text == "api");
    operands
        .iter()
        .filter(|o| o.globbed)
        .all(|o| api && !o.text.starts_with('-') && !o.text.contains(['*', '[']))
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
        && scope::plain_path(Path::new(&bare))
        && scope::review_rules_of(Path::new(&bare), Path::new("~")).is_some())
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

fn program_allowed(name: &str, call: Call) -> Checked {
    let args = call.args;
    match name {
        "gh" => on_table(gh_allowed(args)),
        "git" => git_allowed(call),
        "jq" => {
            on_table(!args.iter().any(|a| jq_reaches_outside(a)))?;
            reads(call, &JQ, &[], Some(&[]))
        }
        // Never following symlinks (`-L`).
        "rg" => {
            on_table(!uses(args, &inert::RG, &["L", "follow"]))?;
            reads(call, &inert::RG, RG_TEXT, Some(&["e", "regexp", "files"]))
        }
        // The same (`-R`), and `--context` only with its value attached: BSD
        // grep reads a separate word as the pattern, GNU grep as the value.
        "grep" => {
            on_table(!uses(args, &inert::GREP, &["R", "dereference-recursive"]))?;
            on_table(!args.contains(&"--context"))?;
            reads(call, &inert::GREP, GREP_TEXT, Some(&["e", "regexp"]))
        }
        "cat" => reads(call, &CAT, &[], None),
        "head" | "tail" => reads(call, &HEAD_TAIL, &[], None),
        "wc" => reads(call, &WC, &[], None),
        "sort" => reads(call, &inert::SORT, &["t", "k"], None),
        // `uniq in out` writes `out`.
        "uniq" => {
            on_table(!flag_after_operand(args, &inert::UNIQ))?;
            on_table(positionals(args, &inert::UNIQ).len() <= 1)?;
            reads(call, &inert::UNIQ, &[], None)
        }
        "cut" => reads(call, &CUT, &["d", "delimiter", "output-delimiter"], None),
        "tr" => on_table(inert::flags_allowed(args, &TR)),
        "ls" => {
            on_table(!uses(args, &inert::LS, &["L"]))?;
            reads(call, &inert::LS, &[], None)
        }
        // Two directories are compared entry by entry, through symlinks.
        "diff" => {
            reads(call, &DIFF, &[], None)?;
            in_scope(
                call.operands
                    .iter()
                    .all(|o| call.scope.entries_may_be_read(o, call.bases)),
            )
        }
        // `date -s` sets the clock.
        "date" => on_table(inert::flags_allowed(args, &DATE)),
        "echo" | "true" | "basename" | "dirname" => Ok(()),
        // It tells whether a file exists.
        "test" => in_scope((0..args.len()).all(|at| {
            args[at].starts_with('-') || matches!(args[at], "=" | "==") || call.may_read(at)
        })),
        // `printf -v` assigns a variable: no options.
        "printf" => on_table(args.first().is_none_or(|t| !t.starts_with('-'))),
        "sed" => sed_allowed(call),
        "find" => find_allowed(call),
        _ => Err(DenyWhy::CommandNotAllowed),
    }
}

// ── what a reader reads ───────────────────────────────────────────────────────

/// Flags of `rg` whose separate value is text, not a file.
const RG_TEXT: &[&str] = &["e", "regexp", "g", "glob", "r", "replace"];
/// The same for `grep`.
const GREP_TEXT: &[&str] = &["e", "regexp", "include", "exclude", "exclude-dir"];

/// One piece of a command line, as [`inert::flags_allowed`] reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Piece<'a> {
    /// A flag, without its dashes and value.
    Flag(&'a str),
    /// The separate word that is the value of a flag: the flag, and which argument.
    Value(&'a str, usize),
    /// Any other word: which argument.
    Word(usize),
}

fn pieces<'a>(args: &[&'a str], spec: &Flags) -> Vec<Piece<'a>> {
    let mut out = Vec::with_capacity(args.len());
    let mut i = 0;
    while i < args.len() {
        let (at, arg) = (i, args[i]);
        i += 1;
        if arg == "--" {
            out.extend((i..args.len()).map(Piece::Word));
            break;
        }
        // The flag the next word is the value of.
        let mut takes_next = None;
        if let Some(long) = arg.strip_prefix("--") {
            let name = long.split_once('=').map_or(long, |(name, _)| name);
            out.push(Piece::Flag(name));
            if name == long && spec.long_value.contains(&name) {
                takes_next = Some(name);
            }
        } else if let Some(cluster) = arg.strip_prefix('-').filter(|c| !c.is_empty()) {
            for (start, c) in cluster.char_indices() {
                let end = start + c.len_utf8();
                out.push(Piece::Flag(&cluster[start..end]));
                if spec.short_value.contains(c) {
                    if end == cluster.len() {
                        takes_next = Some(&cluster[start..]);
                    }
                    break;
                }
            }
        } else {
            out.push(Piece::Word(at));
        }
        if let Some(flag) = takes_next {
            // `jq --arg <name> <value>`.
            let words = if matches!(flag, "arg" | "argjson") {
                2
            } else {
                1
            };
            let end = (i + words).min(args.len());
            out.extend((i..end).map(|at| Piece::Value(flag, at)));
            i = end;
        }
    }
    out
}

/// Is any of `flags` given?
fn uses(args: &[&str], spec: &Flags, flags: &[&str]) -> bool {
    pieces(args, spec)
        .iter()
        .any(|p| matches!(p, Piece::Flag(f) if flags.contains(f)))
}

/// Only the flags of `spec`, and every word that could be a file is readable.
///
/// Every word that is not a flag counts, the separate value of a flag too
/// (implementations differ on which flags take one), except the value of a
/// `text` flag and, when the program takes a pattern first (`pattern`: the
/// flags that give it another way), that pattern. A word the shell expands is
/// always a file, and so is every word after it: the shell may have made it
/// several words, or none. BSD `cut` and `uniq` read no flag after the first
/// operand, so from there on the value of a flag is a file as well.
fn reads(call: Call, spec: &Flags, text: &[&str], pattern: Option<&[&str]>) -> Checked {
    on_table(inert::flags_allowed(call.args, spec))?;
    let text = |flag: &str| text.contains(&flag) || matches!(flag, "arg" | "argjson");
    // `flags_allowed` gives `jq --arg` one value, so it may take the second for a
    // `--` and stop there: the walk the paths are judged by is held to `spec` too.
    let known = |flag: &str| {
        spec.long.contains(&flag)
            || spec.long_value.contains(&flag)
            || (flag.chars().count() == 1
                && (spec.short.contains(flag)
                    || spec.short_value.contains(flag)
                    || (spec.digits && flag.chars().all(|c| c.is_ascii_digit()))))
    };
    on_table(
        pieces(call.args, spec)
            .iter()
            .all(|p| !matches!(p, Piece::Flag(f) if !known(f))),
    )?;
    let mut pattern_due = pattern.is_some_and(|flags| !uses(call.args, spec, flags));
    let (mut expanded, mut operand_seen) = (false, false);
    in_scope(pieces(call.args, spec).into_iter().all(|piece| {
        let (at, is_text) = match piece {
            Piece::Flag(_) => return true,
            Piece::Value(flag, at) => (at, text(flag) && !operand_seen),
            Piece::Word(at) => {
                operand_seen = true;
                (at, std::mem::take(&mut pattern_due))
            }
        };
        expanded |= call.operands[at].globbed;
        (is_text && !expanded) || call.may_read(at)
    }))
}

/// Is a flag given after the first word that is not one? BSD `uniq` and `sed`
/// read it as a file.
fn flag_after_operand(args: &[&str], spec: &Flags) -> bool {
    pieces(args, spec)
        .iter()
        .skip_while(|p| !matches!(p, Piece::Word(_)))
        .any(|p| !matches!(p, Piece::Word(_)))
}

/// A jq program that reads more than its input: an `include` or `import`
/// directive reads a module from any directory (`include "m" {search: "/dir"}`),
/// and the `env` builtin is the whole environment (`$ENV` is refused with every
/// other `$`). `.include` and `"env"` are a key. `input`, `inputs` and
/// `input_filename` concern only the files on the command line, judged as paths.
fn jq_reaches_outside(program: &str) -> bool {
    ["include", "import", "env"].iter().any(|word| {
        program.match_indices(word).any(|(at, _)| {
            let name = |c: char| c.is_ascii_alphanumeric() || c == '_';
            !program[..at].ends_with(|c| name(c) || matches!(c, '.' | '"'))
                && !program[at + word.len()..].starts_with(name)
        })
    })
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
    // gh runs `--jq` itself, with its own environment as jq's `env`.
    let read = |spec: &Flags| {
        inert::flags_allowed(rest, spec)
            && gh_targets_github(rest, spec)
            && !gh_values(rest, spec)
                .iter()
                .any(|(flag, value)| matches!(*flag, "jq" | "q") && jq_reaches_outside(value))
    };
    match (*group, *verb) {
        ("pr", "view") => read(&GH_PR_VIEW),
        ("pr", "diff") => read(&GH_PR_DIFF),
        ("pr", "checks") => read(&GH_PR_CHECKS),
        ("pr", "list") => read(&GH_PR_LIST),
        ("run", "view") => read(&GH_RUN_VIEW),
        ("run", "list") => read(&GH_RUN_LIST),
        ("repo", "view") => {
            read(&GH_REPO_VIEW)
                && positionals(rest, &GH_REPO_VIEW)
                    .iter()
                    .all(|r| gh_repo_ok(r))
        }
        ("auth", "status") => inert::flags_allowed(rest, &GH_AUTH_STATUS),
        ("api", _) => gh_api_allowed(&args[1..]),
        _ => false,
    }
}

/// Every flag of a gh read that has a value, without its dashes, with that
/// value, in any form (`--repo x`, `--repo=x`, `-R x`, `-Rx`). A missing value
/// is empty.
fn gh_values<'a>(rest: &[&'a str], spec: &Flags) -> Vec<(&'a str, &'a str)> {
    // The same walk as `positionals`: a value is consumed with its flag,
    // so a `--` that is a value (`--search --`) does not end the flags.
    let mut out = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        let a = rest[i];
        i += 1;
        if a == "--" {
            break;
        }
        let (flag, attached) = if let Some(long) = a.strip_prefix("--") {
            match long.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None if spec.long_value.contains(&long) => (long, None),
                None => continue,
            }
        } else if let Some(cluster) = a.strip_prefix('-') {
            // The first value-taking short flag ends the cluster.
            let Some((at, c)) = cluster
                .char_indices()
                .find(|(_, c)| spec.short_value.contains(*c))
            else {
                continue;
            };
            let (flag, value) = cluster[at..].split_at(c.len_utf8());
            (flag, (!value.is_empty()).then_some(value))
        } else {
            continue;
        };
        let value = attached.unwrap_or_else(|| {
            let next = rest.get(i).copied().unwrap_or("");
            i += 1;
            next
        });
        out.push((flag, value));
    }
    out
}

/// Every repository a gh read names (`-R`/`--repo`, any form) is
/// `OWNER/NAME` or a `https://github.com/` URL, and no positional is a URL on
/// another host: `--repo evil.example/o/r` would send the request (and
/// whatever the model put in it) to another host.
fn gh_targets_github(rest: &[&str], spec: &Flags) -> bool {
    gh_values(rest, spec)
        .iter()
        .all(|(flag, value)| !matches!(*flag, "repo" | "R") || gh_repo_ok(value))
        && positionals(rest, spec)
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
            "jq" => {
                if take_value().is_none_or(jq_reaches_outside) {
                    return false;
                }
            }
            "cache" => {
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
    // `-M` and `-C` take a value only attached.
    short: "wsetlfncMC",
    short_value: "L",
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
/// worktree whose paths are all inside the scratch directory. So is every `-C`
/// directory, for a read too: git opens the whole repository around it, and the
/// review rules are in one that holds more. Never `-c`, `--git-dir`,
/// `--work-tree`, `--exec-path` or any other global option: they make a config, a
/// pager or an alias the program that runs.
fn git_allowed(call: Call) -> Checked {
    let args = call.args;
    let mut bases = call.bases.to_vec();
    let mut dirs_inside = true;
    let mut i = 0;
    loop {
        match args.get(i) {
            Some(&"--no-pager") | Some(&"-P") | Some(&"--no-optional-locks") => i += 1,
            Some(&"-C") => {
                let Some(dir) = args.get(i + 1) else {
                    return Err(DenyWhy::CommandNotAllowed);
                };
                dirs_inside &= call.scope.inside_scratch(dir, &bases);
                bases = moved_to(&bases, dir);
                i += 2;
            }
            _ => break,
        }
    }
    let Some(sub) = args.get(i) else {
        return Err(DenyWhy::CommandNotAllowed);
    };
    let call = Call {
        bases: &bases,
        ..call.skip(i + 1)
    };
    let rest = call.args;
    // git decides for itself which flags take a separate word (`-U` does not, and
    // `--diff-filter` takes even a `--`), so a value or an operand that looks like
    // a flag could be one (`git log -U --output=<file>`): none may.
    let flags = |spec: &Flags| {
        on_table(
            inert::flags_allowed(rest, spec)
                && pieces(rest, spec).iter().all(|p| match p {
                    Piece::Flag(_) => true,
                    Piece::Value(_, at) | Piece::Word(at) => !rest[*at].starts_with('-'),
                }),
        )
    };
    if matches!(*sub, "fetch" | "clone" | "worktree") {
        on_table(dirs_inside)?;
    } else {
        in_scope(dirs_inside)?;
    }
    match *sub {
        // These two read plain files when there is no repository, or when a path
        // is outside it. The others read the repository only.
        "diff" => {
            flags(&inert::GIT_HISTORY)?;
            reads(call, &inert::GIT_HISTORY, &["S", "G"], None)
        }
        "grep" => {
            flags(&inert::GIT_GREP)?;
            reads(call, &inert::GIT_GREP, &["e"], Some(&["e"]))
        }
        "log" | "show" => flags(&inert::GIT_HISTORY),
        "status" => flags(&GIT_STATUS),
        "rev-parse" => flags(&GIT_REV_PARSE),
        "ls-files" => flags(&GIT_LS_FILES),
        "blame" => flags(&GIT_BLAME),
        "cat-file" => flags(&GIT_CAT_FILE),
        "merge-base" => flags(&GIT_MERGE_BASE),
        // Only the listing form: `-d`, `-m`, `-c` and a bare name change branches.
        "branch" => {
            on_table(rest.iter().any(|a| *a == "--list" || *a == "-l"))?;
            flags(&GIT_BRANCH_LIST)
        }
        "fetch" => {
            flags(&GIT_FETCH)?;
            on_table(fetch_remote_allowed(call))
        }
        "clone" => {
            flags(&GIT_CLONE)?;
            on_table(clone_allowed(call))
        }
        "worktree" => on_table(worktree_allowed(call)),
        _ => Err(DenyWhy::CommandNotAllowed),
    }
}

/// A repository on GitHub over HTTPS: no other host (a URL can carry data out),
/// no transport helper (`ext::`), no `ssh://` or scp-style `host:path`, and no
/// local path (`file://` or not): it would copy a repository the run may not
/// read into the directory it may.
fn on_github(source: &str) -> bool {
    source.starts_with("https://github.com/")
}

/// `git fetch [flags] [<remote> [<refspec>…]]`: the remote is a plain remote
/// name (`origin`) or a GitHub HTTPS URL; refspecs (`pull/1/head:pr1`) follow it.
fn fetch_remote_allowed(call: Call) -> bool {
    match positionals(call.args, &GIT_FETCH).first() {
        None => true,
        // git takes a name that is no remote for a path, so it is judged as one too.
        Some(remote) => {
            on_github(remote)
                || (remote.starts_with(|c: char| c.is_ascii_alphanumeric())
                    && remote
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                    && call.scope.inside_scratch(remote, call.bases))
        }
    }
}

/// `git clone [flags] <GitHub URL> [<dir>]`: the directory (when none is given,
/// the one git names after the repository) is inside the scratch directory.
fn clone_allowed(call: Call) -> bool {
    let (source, dir) = match positionals(call.args, &GIT_CLONE).as_slice() {
        [source] => {
            let name = source.trim_end_matches('/').rsplit('/').next();
            let name = name.unwrap_or_default();
            (*source, name.strip_suffix(".git").unwrap_or(name))
        }
        [source, dir] => (*source, *dir),
        _ => return false,
    };
    on_github(source) && call.scope.inside_scratch(dir, call.bases)
}

fn worktree_allowed(call: Call) -> bool {
    let Some((verb, args)) = call.args.split_first() else {
        return false;
    };
    let inside = |path: &str| call.scope.inside_scratch(path, call.bases);
    match *verb {
        "list" => {
            inert::flags_allowed(args, &GIT_WORKTREE_LIST)
                && positionals(args, &GIT_WORKTREE_LIST).is_empty()
        }
        "add" => {
            inert::flags_allowed(args, &GIT_WORKTREE_ADD)
                && matches!(
                    positionals(args, &GIT_WORKTREE_ADD).as_slice(),
                    [path] | [path, _] if inside(path)
                )
        }
        "remove" => {
            inert::flags_allowed(args, &GIT_WORKTREE_REMOVE)
                && matches!(
                    positionals(args, &GIT_WORKTREE_REMOVE).as_slice(),
                    [path] if inside(path)
                )
        }
        _ => false,
    }
}

/// The words of `args` that are neither flags nor flag values under `spec`, as
/// [`inert::flags_allowed`] reads them.
fn positionals<'a>(args: &[&'a str], spec: &Flags) -> Vec<&'a str> {
    pieces(args, spec)
        .into_iter()
        .filter_map(|p| match p {
            Piece::Word(at) => Some(args[at]),
            _ => None,
        })
        .collect()
}

/// `cd <dir>` only into the scratch directory: an absolute path inside it or a
/// `./` path. A bare relative name may be resolved through `CDPATH`, a zsh
/// named directory or `cdable_vars` to somewhere else entirely; options
/// (`-P`, `--`), `-`, `~` and a bare `cd` are refused.
fn cd_allowed(args: &[&str], scope: Scope, bases: &[PathBuf]) -> bool {
    matches!(args, [dir] if scope.inside_scratch(dir, bases)
        && (Path::new(dir).is_absolute() || *dir == "." || dir.starts_with("./")))
}

/// `sed -n '<addr>p' [files]` (or `-e`): it prints lines of readable files and
/// nothing else (no `w`, no `e`, no `-i`).
fn sed_allowed(call: Call) -> Checked {
    let args = call.args;
    let mut quiet = false;
    let mut script: Option<&str> = None;
    let mut words: Vec<usize> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let (at, a) = (i, args[i]);
        i += 1;
        match a {
            // BSD sed reads a flag after the first word as a file.
            _ if a.starts_with('-') && !words.is_empty() => return Err(DenyWhy::CommandNotAllowed),
            "-n" | "--quiet" | "--silent" => quiet = true,
            "-E" | "-r" => {}
            "-e" => {
                let Some(s) = args.get(i) else {
                    return Err(DenyWhy::CommandNotAllowed);
                };
                i += 1;
                on_table(script.replace(s).is_none())?;
            }
            "-nE" | "-En" | "-nr" | "-rn" => quiet = true,
            _ if a.starts_with('-') => return Err(DenyWhy::CommandNotAllowed),
            _ => words.push(at),
        }
    }
    // Without `-e` the first word is the script, wherever an `-e` would be.
    let files = match script {
        Some(_) => words.as_slice(),
        None => {
            let Some((first, files)) = words.split_first() else {
                return Err(DenyWhy::CommandNotAllowed);
            };
            script = Some(args[*first]);
            files
        }
    };
    on_table(quiet && script.is_some_and(print_only_script))?;
    in_scope(files.iter().all(|at| call.may_read(*at)))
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

/// `find` with the tests and actions below only: none that runs, deletes or
/// writes, none that follows symlinks (`-L`, `-follow`) or reads a list of files.
/// Every other word is a directory to search or a file to compare with.
fn find_allowed(call: Call) -> Checked {
    /// Take no value.
    const BARE: &[&str] = &[
        "-H",
        "-P",
        "-E",
        "-x",
        "-s",
        "-d",
        "-X",
        "-a",
        "-and",
        "-o",
        "-or",
        "-not",
        "-true",
        "-false",
        "-print",
        "-print0",
        "-prune",
        "-quit",
        "-ls",
        "-empty",
        "-depth",
        "-xdev",
        "-mount",
        "-daystart",
        "-readable",
        "-writable",
        "-executable",
    ];
    /// The next word is a value, never a file.
    const VALUE: &[&str] = &[
        "-name",
        "-iname",
        "-path",
        "-ipath",
        "-wholename",
        "-iwholename",
        "-regex",
        "-iregex",
        "-regextype",
        "-type",
        "-maxdepth",
        "-mindepth",
        "-size",
        "-perm",
        "-user",
        "-group",
        "-links",
        "-inum",
        "-mtime",
        "-mmin",
        "-ctime",
        "-cmin",
        "-atime",
        "-amin",
        "-newermt",
        "-printf",
    ];
    /// The next word is a file, judged like any other word.
    const FILE: &[&str] = &["-newer", "-anewer", "-cnewer", "-samefile"];
    let mut at = 0;
    while let Some(arg) = call.args.get(at) {
        if VALUE.contains(arg) {
            at += 1;
        } else if arg.starts_with('-') {
            on_table(BARE.contains(arg) || FILE.contains(arg))?;
        } else {
            in_scope(call.may_read(at))?;
        }
        at += 1;
    }
    Ok(())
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

/// Not `-r` / `--recursive`: it follows the symlinks it meets.
const DIFF: Flags = Flags {
    short: "uqwbBiNaty",
    short_value: "UC",
    long: &[
        "unified",
        "brief",
        "context",
        "ignore-all-space",
        "ignore-space-change",
        "ignore-blank-lines",
        "new-file",
        "text",
        "side-by-side",
        "color",
    ],
    // `--context[=N]`: a separate word is a file to compare.
    long_value: &["label", "exclude"],
    digits: false,
};

/// Not `-s` / `--set`, nor `-r` / `--reference` (a file's times).
const DATE: Flags = Flags {
    short: "uRI",
    short_value: "",
    long: &["utc", "rfc-2822", "iso-8601"],
    long_value: &["date", "rfc-3339"],
    digits: false,
};
