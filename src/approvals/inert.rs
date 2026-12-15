//! The "inert mention" exemption: a command that only *mentions* a production
//! shell marker, as data.
//!
//! `git commit -m "fix ecs_connect"`, `grep -rn ecs_connect docs`, `echo
//! "tmux send-keys is how the guard works"` and a here-doc written to `notes.md`
//! are not remote shells, and the text scans would block them. This is the one
//! place that says when a command's text is only data.
//!
//! The exemption has been a source of holes, so it is **strict**: a false
//! positive costs a rewrite of the command; a hole costs a production shell.
//! A command is inert only when
//!
//! 1. **every** simple command the tokenizer found (in every pipeline, list,
//!    group and subshell) is a known program, called by bare name, whose
//!    arguments are data, with only the flags on that program's allow-list
//!    (any other flag, and every abbreviation of one, is rejected: see
//!    `Flags`); and
//! 2. every argument is a plain literal: no `$` anywhere in the text (not
//!    `$VAR`, `$(`, `${`, `$((`, `$'…'`, `$"…"`), no backtick, no `<(` / `>(`,
//!    no backslash-newline, no unquoted brace or (for the programs with flags)
//!    glob character, no comment, nothing the tokenizer could not parse, and
//!    no unquoted here-doc body with any of those. The one place `$` may
//!    appear is the body of a here-doc whose delimiter is quoted (`<<'EOF'`):
//!    there it is data.
//!
//! A command word that is a marker, a shell, `eval`, `source`, `xargs`, `env`,
//! `sudo`, `command`, `exec`, a path, an expansion or anything unlisted is
//! never inert.
//!
//! Anything the exemption doesn't cover keeps being blocked. The workaround is
//! to write the text with an editor tool instead of Bash, or to split the
//! mention.
//!
//! **Per word.** The rule above is all-or-nothing: one command that is not a
//! data program makes every marker in the text count. [`data_word_spans`] is
//! the finer rule the guard tries when a marker was found: a marker word that is
//! a plain argument of a data program (`grep`, `echo`, `command -v`, `cut`, …),
//! or a here-doc / here-string feeding one, is blanked out, and the guard judges
//! what is left, which is what runs. It gives up (the text is judged whole)
//! when the data could reach a command: a pipe into a stage that is not a data
//! program, a file written and a later command that is not a data program, a
//! `$( )` or subshell, a shell, an interpreter or a wrapper such as `xargs`
//! anywhere in the text, or look-alike characters. This module also holds the
//! two checks that run before any exemption: decoded text that is run
//! ([`runs_decoded_text`]) and a marker in an assigned value
//! ([`assigned_marker`]).

use std::ops::Range;

use super::shell::{self, ShellParse, SimpleCommand, Word};

/// Is every part of `raw` (parsed as `parsed`) a program whose arguments are
/// literal data? Then no text scan applies: nothing in it runs a marker.
///
/// `parsed` is the parse of `raw` with line continuations removed; a `raw` that
/// has one is never inert (so the two have the same offsets whenever this
/// returns true).
pub fn is_inert_mention(raw: &str, parsed: &ShellParse) -> bool {
    if parsed.unparsed || parsed.expanding_heredoc || parsed.commands.is_empty() {
        return false;
    }
    if raw.contains("\\\n") || !literal_text(raw, parsed) {
        return false;
    }
    parsed.commands.iter().all(|c| inert_command(raw, c))
}

/// Does the text, other than the bodies of quoted-delimiter here-docs (data),
/// hold anything but literal characters?
fn literal_text(raw: &str, parsed: &ShellParse) -> bool {
    // `${…}`, `$(( ))` and `$[ ]` run commands the tokenizer skips, and a bare
    // `$` can start `$'…'`, `$"…"` or `$\<newline>(`: no `$` at all. `/dev/tcp`
    // and friends are a redirect to something that is not a file.
    const NOT_LITERAL: &[&str] = &[
        "$", "`", "<(", ">(", "/dev/tcp", "/dev/udp", "/dev/fd", "/proc/",
    ];
    let mut rest = raw;
    let mut offset = 0;
    let mut bodies: Vec<_> = parsed
        .heredocs
        .iter()
        .filter(|h| h.quoted)
        .map(|h| h.body_span.clone())
        .collect();
    bodies.sort_by_key(|r| r.start);
    let mut checked = String::new();
    for body in bodies {
        let (Some(before), Some(after)) = (raw.get(offset..body.start), raw.get(body.end..)) else {
            return false;
        };
        checked.push_str(before);
        checked.push('\n');
        offset = body.end;
        rest = after;
    }
    checked.push_str(rest);
    !NOT_LITERAL.iter().any(|m| checked.contains(m))
}

/// The flags a program may be given. Anything else that starts with `-` makes
/// the command not inert, and long flags match exactly (no abbreviations: `ag`
/// and git take any unambiguous prefix of a long flag, GNU `getopt_long`
/// programs too, so `--pag` is `--pager`).
///
/// A flag is listed under `value` only if it always takes a value: the next
/// word is then data and is not checked, so a wrong entry would hide a flag.
struct Flags {
    /// Short flags without a value, as a string of letters (`"nil"`).
    short: &'static str,
    /// Short flags with a value (attached or the next word).
    short_value: &'static str,
    /// Long flags without a required value (`--stat`, `--color[=when]`).
    long: &'static [&'static str],
    /// Long flags with a value (`--grep=x`, `--grep x`).
    long_value: &'static [&'static str],
    /// `-5` style numeric flags.
    digits: bool,
}

const GIT_HISTORY: Flags = Flags {
    short: "pswbiau",
    short_value: "nSGU",
    long: &[
        "stat",
        "shortstat",
        "numstat",
        "name-only",
        "name-status",
        "oneline",
        "no-color",
        "color",
        "cached",
        "staged",
        "patch",
        "no-patch",
        "graph",
        "decorate",
        "abbrev-commit",
        "no-merges",
        "merges",
        "all",
        "first-parent",
        "reverse",
        "follow",
        "summary",
        "raw",
        "no-ext-diff",
        "no-textconv",
        "ignore-all-space",
        "ignore-space-change",
        "word-diff",
        "check",
        "full-index",
        "binary",
        "topo-order",
        "date-order",
        "pretty",
        "format",
        "date",
        "abbrev",
        "diff-filter",
        "regexp-ignore-case",
        "fixed-strings",
        "extended-regexp",
        "all-match",
        "invert-grep",
        "left-right",
        "boundary",
        "source",
        "no-abbrev-commit",
        "stat-width",
    ],
    long_value: &[
        "grep",
        "author",
        "committer",
        "since",
        "until",
        "after",
        "before",
        "max-count",
        "skip",
    ],
    digits: true,
};

const GIT_GREP: Flags = Flags {
    short: "nivwlLchHIaEFPqoWpr",
    short_value: "eABC",
    long: &[
        "cached",
        "untracked",
        "no-index",
        "full-name",
        "heading",
        "break",
        "count",
        "line-number",
        "ignore-case",
        "word-regexp",
        "invert-match",
        "files-with-matches",
        "files-without-match",
        "name-only",
        "text",
        "fixed-strings",
        "extended-regexp",
        "perl-regexp",
        "basic-regexp",
        "and",
        "or",
        "not",
        "show-function",
        "function-context",
        "no-color",
        "color",
        "only-matching",
        "quiet",
        "recursive",
        "no-recurse-submodules",
        "recurse-submodules",
    ],
    long_value: &[],
    digits: true,
};

const GIT_COMMIT: Flags = Flags {
    short: "asqnv",
    short_value: "mF",
    long: &[
        "all",
        "amend",
        "no-edit",
        "allow-empty",
        "allow-empty-message",
        "no-verify",
        "signoff",
        "quiet",
        "verbose",
        "dry-run",
    ],
    long_value: &["message", "author", "date", "file"],
    digits: false,
};

const GIT_ADD: Flags = Flags {
    short: "AunvfN",
    short_value: "",
    long: &[
        "all",
        "update",
        "dry-run",
        "verbose",
        "force",
        "intent-to-add",
        "ignore-errors",
    ],
    long_value: &[],
    digits: false,
};

const GIT_STATUS: Flags = Flags {
    short: "sbv",
    short_value: "",
    long: &[
        "short",
        "branch",
        "porcelain",
        "long",
        "verbose",
        "untracked-files",
        "ignored",
    ],
    long_value: &[],
    digits: false,
};

const GIT_TAG: Flags = Flags {
    short: "alfd",
    short_value: "mF",
    long: &["annotate", "list", "force", "delete"],
    long_value: &["message", "file"],
    digits: false,
};

const GIT_NOTES: Flags = Flags {
    short: "f",
    short_value: "mF",
    long: &["force"],
    long_value: &["message", "file"],
    digits: false,
};

const GREP: Flags = Flags {
    short: "nivwxlLcrRhHoqsEFPGaIUTbV",
    short_value: "eABCmdD",
    long: &[
        "recursive",
        "dereference-recursive",
        "ignore-case",
        "no-ignore-case",
        "invert-match",
        "word-regexp",
        "line-regexp",
        "count",
        "files-with-matches",
        "files-without-match",
        "line-number",
        "no-filename",
        "with-filename",
        "only-matching",
        "quiet",
        "silent",
        "no-messages",
        "extended-regexp",
        "fixed-strings",
        "perl-regexp",
        "basic-regexp",
        "text",
        "color",
        "colour",
        "null",
        "initial-tab",
        "byte-offset",
    ],
    long_value: &[
        "include",
        "exclude",
        "exclude-dir",
        "binary-files",
        "max-count",
        "context",
        "after-context",
        "before-context",
        "regexp",
    ],
    digits: true,
};

/// Not `-z` / `--search-zip` (they run decompressors), `--pre`, `--pre-glob`,
/// `--hostname-bin`, `--type-add` and the rest.
const RG: Flags = Flags {
    short: "nNilLwFSscvHIuUoqaPx",
    short_value: "egtTABCmrd",
    long: &[
        "files",
        "no-heading",
        "heading",
        "hidden",
        "no-ignore",
        "ignore-case",
        "smart-case",
        "case-sensitive",
        "line-number",
        "no-line-number",
        "word-regexp",
        "fixed-strings",
        "count",
        "count-matches",
        "files-with-matches",
        "files-without-match",
        "invert-match",
        "only-matching",
        "multiline",
        "pcre2",
        "text",
        "follow",
        "stats",
        "no-messages",
        "color",
        "line-regexp",
        "with-filename",
        "no-filename",
        "quiet",
        "unrestricted",
        "column",
        "vimgrep",
        "json",
        "trim",
        "no-config",
    ],
    long_value: &[
        "engine",
        "glob",
        "type",
        "type-not",
        "max-count",
        "max-depth",
        "context",
        "after-context",
        "before-context",
        "regexp",
        "replace",
    ],
    digits: false,
};

/// `ag` is only exempt as `ag -n/-i/-l/-w/-Q <literal> <paths>`: no long flags
/// (`--pager` runs a command, and abbreviations of it work).
const AG: Flags = Flags {
    short: "nilwQ",
    short_value: "",
    long: &[],
    long_value: &[],
    digits: false,
};

const SORT: Flags = Flags {
    short: "nrufbhVdiMcCsz",
    short_value: "kt",
    long: &[
        "numeric-sort",
        "reverse",
        "unique",
        "ignore-case",
        "version-sort",
        "human-numeric-sort",
        "stable",
    ],
    long_value: &[],
    digits: false,
};

const UNIQ: Flags = Flags {
    short: "cduiD",
    short_value: "fsw",
    long: &["count", "repeated", "unique", "ignore-case"],
    long_value: &[],
    digits: false,
};

/// `ls` takes short flags and no flag runs anything, but it is held to the
/// same rule as the others: short letters only.
const LS: Flags = Flags {
    short: "1aAbBcCdFgGhHiIklLmnNopqQrRsStuUvxXZ",
    short_value: "",
    long: &[],
    long_value: &[],
    digits: false,
};

/// Is every flag in `args` on the list? Flag-like words end at a bare `--`.
fn flags_allowed(args: &[&str], spec: &Flags) -> bool {
    let mut i = 0;
    while i < args.len() {
        let arg = args[i];
        i += 1;
        if arg == "--" {
            return true;
        }
        if let Some(long) = arg.strip_prefix("--") {
            let (name, has_value) = match long.split_once('=') {
                Some((name, _)) => (name, true),
                None => (long, false),
            };
            if spec.long_value.contains(&name) {
                if !has_value {
                    i += 1;
                }
            } else if !spec.long.contains(&name) {
                return false;
            }
        } else if let Some(cluster) = arg.strip_prefix('-').filter(|c| !c.is_empty()) {
            if spec.digits && cluster.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            for (at, c) in cluster.char_indices() {
                if spec.short.contains(c) {
                    continue;
                }
                if spec.short_value.contains(c) {
                    // The rest of the cluster is the value, or the next word is.
                    if at + c.len_utf8() == cluster.len() {
                        i += 1;
                    }
                    break;
                }
                return false;
            }
        }
    }
    true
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

/// A word that is not a plain literal: a brace expansion (it can build a flag),
/// a glob in a word that takes flags (a file called `--pre=…` is a flag), a
/// comment, or something the tokenizer marked dynamic.
fn not_plain(raw: &str, word: &Word, takes_flags: bool, group_word: bool) -> bool {
    if word.dynamic {
        return true;
    }
    if group_word {
        return false;
    }
    let Some(written) = raw.get(word.span.clone()) else {
        return true;
    };
    let outside = unquoted(written);
    outside.contains(['{', '}', '#']) || (takes_flags && outside.contains(['*', '?', '[']))
}

fn inert_command(raw: &str, cmd: &SimpleCommand) -> bool {
    // A command from a `-c` / `eval` payload or a here-doc fed to a shell has
    // words that are offsets into another text.
    if cmd.depth > 0 {
        return false;
    }
    let mut words = cmd.words.as_slice();
    // `{ cmd; }`: the group's keyword words are not commands, and `}` alone is the close.
    let opens_group = words.first().is_some_and(|w| w.text == "{");
    if opens_group {
        words = &words[1..];
    }
    let Some(first) = words.first() else {
        return false;
    };
    if first.text == "}" && words.len() == 1 {
        return true;
    }
    // An assignment first (`PATH=/tmp/x git …`), an expansion or a path (`./git`) is no known program.
    if first.dynamic || first.text.contains('/') || shell::is_assignment(&first.text) {
        return false;
    }
    let args = &words[1..];
    let texts: Vec<&str> = args.iter().map(|w| w.text.as_str()).collect();
    let name = first.text.as_str();
    let takes_flags = matches!(
        name,
        "git" | "grep" | "egrep" | "fgrep" | "rg" | "ag" | "sort" | "uniq"
    );
    if not_plain(raw, first, false, false)
        || args
            .iter()
            .any(|w| not_plain(raw, w, takes_flags, w.text == "}"))
    {
        return false;
    }
    inert_program(name, &texts)
}

/// Is `name` called with `texts` one of the programs whose arguments are data?
fn inert_program(name: &str, texts: &[&str]) -> bool {
    match name {
        "echo" | "cat" | "tee" | "wc" | "head" | "tail" | "cd" | "pwd" | "true" | "false"
        | "test" | "[" => true,
        // `printf -v 'a[…]'` assigns a variable (and evaluates its subscript): no options.
        "printf" => texts
            .first()
            .is_none_or(|t| !t.starts_with('-') || *t == "--"),
        "grep" | "egrep" | "fgrep" => flags_allowed(texts, &GREP),
        "rg" => flags_allowed(texts, &RG),
        "ag" => flags_allowed(texts, &AG),
        "sort" => flags_allowed(texts, &SORT),
        "uniq" => flags_allowed(texts, &UNIQ),
        "ls" => flags_allowed(texts, &LS),
        "git" => git_inert(texts),
        "gh" => matches!(texts, ["pr", "create" | "comment", ..]),
        _ => false,
    }
}

/// `git <subcommand> …` for the subcommands whose arguments are data (messages,
/// patterns, paths, refs), with only the flags on that subcommand's list.
/// No global option is allowed but `--no-pager`, `-P` and `--no-optional-locks`:
/// `-c`, `-C <dir>`, `--exec-path` and friends make the repository's config (a
/// pager, an alias, an fsmonitor) the program that runs.
fn git_inert(args: &[&str]) -> bool {
    let mut i = 0;
    while matches!(
        args.get(i),
        Some(&("--no-pager" | "-P" | "--no-optional-locks"))
    ) {
        i += 1;
    }
    let Some(sub) = args.get(i) else { return false };
    let rest = &args[i + 1..];
    match *sub {
        "commit" => flags_allowed(rest, &GIT_COMMIT),
        "add" => flags_allowed(rest, &GIT_ADD),
        "status" => flags_allowed(rest, &GIT_STATUS),
        "tag" => flags_allowed(rest, &GIT_TAG),
        "log" | "show" | "diff" => flags_allowed(rest, &GIT_HISTORY),
        "grep" => flags_allowed(rest, &GIT_GREP),
        // `edit` opens an editor and `merge` runs the merge strategy.
        "notes" => {
            matches!(
                rest.first(),
                Some(&("add" | "append" | "show" | "list" | "remove"))
            ) && flags_allowed(&rest[1..], &GIT_NOTES)
        }
        _ => false,
    }
}

// ── the per-word exemption ────────────────────────────────────────────────────

/// Programs that run what they are given, or change what a later word means.
/// With one anywhere in the text, no word is data.
const RUNNERS: &[&str] = &[
    "eval",
    "exec",
    "xargs",
    "env",
    "sudo",
    "doas",
    "nohup",
    "timeout",
    "nice",
    "time",
    "watch",
    "builtin",
    "caffeinate",
    "source",
    ".",
    "alias",
    "trap",
    "coproc",
    "function",
];

/// Shells and interpreters that read a script, and the text tools that can run
/// one (`awk`, `sed`).
const INTERPRETERS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "fish",
    "csh",
    "tcsh",
    "perl",
    "ruby",
    "node",
    "osascript",
    "php",
    "lua",
    "tclsh",
    "expect",
    "deno",
    "bun",
    "swift",
    "Rscript",
    "awk",
    "gawk",
    "mawk",
    "nawk",
    "sed",
];

/// Compound-command keywords: a text with one of these as a command word is not
/// analysed word by word (a function body, a loop or a group moves data around).
const COMPOUND: &[&str] = &[
    "{", "}", "if", "then", "else", "elif", "fi", "while", "until", "do", "done", "for", "select",
    "case", "esac", "[[", "]]",
];

fn is_interpreter(name: &str) -> bool {
    INTERPRETERS.contains(&name) || name.starts_with("python")
}

/// Does the command's program read the script it runs from stdin when it is
/// given no script (`bash`, `python3`, `perl -`, `source /dev/stdin`)?
fn reads_stdin_script(words: &[Word]) -> bool {
    let Some(at) = shell::command_word_index(words) else {
        return false;
    };
    let name = shell::basename(&words[at].text);
    let args: Vec<&str> = words[at + 1..].iter().map(|w| w.text.as_str()).collect();
    if matches!(name, "source" | ".") {
        return args
            .iter()
            .any(|a| matches!(*a, "/dev/stdin" | "/dev/fd/0" | "/proc/self/fd/0"));
    }
    if shell::reads_script_from_stdin(words) {
        return true;
    }
    // An interpreter that is not a shell, or a shell given `-s`.
    if !is_interpreter(name) || matches!(name, "awk" | "gawk" | "mawk" | "nawk" | "sed") {
        return false;
    }
    for a in args {
        if a == "-" || a == "-s" {
            return true;
        }
        match a.strip_prefix('-') {
            Some(flags) if !flags.starts_with('-') => {
                // `-c` / `-e` / `-E`: the script is the next word.
                if flags.contains(['c', 'e', 'E']) {
                    return false;
                }
            }
            Some(_) => {}
            None => return false,
        }
    }
    true
}

/// Is the command a decoder: a program that turns text into other text
/// (`base64 -d`, `xxd -r`, `tr`, `rev`, a `printf` that writes escapes)?
fn is_decoder(words: &[Word]) -> bool {
    let Some(at) = shell::command_word_index(words) else {
        return false;
    };
    let name = shell::basename(&words[at].text);
    let args: Vec<&str> = words[at + 1..].iter().map(|w| w.text.as_str()).collect();
    let short = |letters: &str| {
        args.iter().any(|a| {
            a.strip_prefix('-')
                .is_some_and(|c| !c.starts_with('-') && c.chars().any(|ch| letters.contains(ch)))
        })
    };
    let long = |flag: &str| args.contains(&flag);
    match name {
        "base64" => short("dD") || long("--decode"),
        "xxd" => short("r") || long("-revert"),
        "openssl" => {
            (args.contains(&"enc") || args.contains(&"base64"))
                && (args.contains(&"-d") || args.contains(&"-decode"))
        }
        "uudecode" | "gunzip" | "zcat" | "gzcat" | "bunzip2" | "bzcat" | "unxz" | "xzcat"
        | "uncompress" | "unzstd" | "zstdcat" | "rev" | "tr" => true,
        "gzip" | "bzip2" | "xz" | "zstd" => {
            short("d") || long("--decompress") || long("--uncompress")
        }
        "printf" => args.iter().any(|a| a.contains("%b") || a.contains('\\')),
        _ => false,
    }
}

/// Does `raw` decode text and run the result? Whether or not a marker shows.
///
/// - a pipeline stage that is a decoder, followed later in the pipeline by a
///   shell or interpreter reading stdin (or `source /dev/stdin`); and
/// - a `$( )`, backtick or `<( )` that holds a decoder, used as an argument of
///   `eval`, `source`, `.`, a shell or interpreter, or as a command word.
///
/// `raw` has no line continuations and `parsed` is its parse.
pub(crate) fn runs_decoded_text(raw: &str, parsed: &ShellParse) -> bool {
    decoded_text_run(raw, parsed, 0)
}

fn decoded_text_run(raw: &str, parsed: &ShellParse, level: u32) -> bool {
    if level > shell::MAX_DEPTH {
        return false;
    }
    let mut top: Vec<(usize, &SimpleCommand)> = parsed
        .commands
        .iter()
        .enumerate()
        .filter(|(_, c)| c.depth == 0)
        .collect();
    top.sort_by_key(|(_, c)| c.span.start);
    let decoders: Vec<&SimpleCommand> = top
        .iter()
        .map(|(_, c)| *c)
        .filter(|c| is_decoder(&c.words))
        .collect();
    if !decoders.is_empty()
        && (decoder_piped_into_interpreter(raw, &top)
            || decoder_run_by_substitution(&top, &decoders))
    {
        return true;
    }
    // The text a command runs as a script: decoders inside it count too.
    for (index, c) in &top {
        let mut scripts = shell::script_texts(&c.words, &c.herestrings);
        if shell::reads_script_from_stdin(&c.words) {
            scripts.extend(
                parsed
                    .heredocs
                    .iter()
                    .filter(|h| h.command == Some(*index))
                    .filter_map(|h| raw.get(h.body_span.clone()))
                    .map(str::to_owned),
            );
        }
        for text in scripts {
            let inner = shell::parse(&text);
            if decoded_text_run(&text, &inner, level + 1) {
                return true;
            }
        }
    }
    false
}

/// A decoder with a shell or interpreter later in the same pipeline.
fn decoder_piped_into_interpreter(raw: &str, top: &[(usize, &SimpleCommand)]) -> bool {
    for (at, (_, decoder)) in top.iter().enumerate() {
        if !is_decoder(&decoder.words) {
            continue;
        }
        let mut last = &decoder.span;
        for (_, stage) in &top[at + 1..] {
            // Commands inside the previous stage (`$( )`) start before it ends.
            if stage.span.start < last.end {
                continue;
            }
            let between = raw.get(last.end..stage.span.start).unwrap_or("|");
            let between = between.trim_matches(|c: char| c.is_whitespace() || "({!".contains(c));
            if between != "|" && between != "|&" {
                break;
            }
            if reads_stdin_script(&stage.words) {
                return true;
            }
            last = &stage.span;
        }
    }
    false
}

/// A decoder inside a `$( )`, backtick or `<( )` word of a command that runs
/// text (`eval`, `source`, a shell or interpreter), or of the command word itself.
fn decoder_run_by_substitution(
    top: &[(usize, &SimpleCommand)],
    decoders: &[&SimpleCommand],
) -> bool {
    let holds_decoder = |w: &Word, nest: u32| {
        w.dynamic
            && decoders
                .iter()
                .any(|d| d.nest > nest && d.span.start >= w.span.start && d.span.end <= w.span.end)
    };
    top.iter().any(|(_, c)| {
        let Some(at) = shell::command_word_index(&c.words) else {
            return false;
        };
        let name = shell::basename(&c.words[at].text);
        if holds_decoder(&c.words[at], c.nest) {
            return true;
        }
        let runs_text = matches!(name, "eval" | "source" | ".") || is_interpreter(name);
        runs_text
            && c.words[at + 1..]
                .iter()
                .chain(&c.herestrings)
                .any(|w| holds_decoder(w, c.nest))
    })
}

/// A marker word in the literal value of an assignment (`X=ecs_connect; $X`,
/// `export S=start-session`, `A=execute-command aws ecs $A`).
pub(crate) fn assigned_marker(parsed: &ShellParse, markers: &[&str]) -> Option<String> {
    let value_marker = |w: &Word| -> Option<String> {
        let (_, value) = w.text.split_once('=')?;
        let lower = value.to_ascii_lowercase();
        markers
            .iter()
            .find(|m| lower.contains(**m))
            .map(|m| (*m).to_owned())
    };
    for c in &parsed.commands {
        let mut i = 0;
        while c
            .words
            .get(i)
            .is_some_and(|w| shell::is_assignment(&w.text))
        {
            if let Some(m) = value_marker(&c.words[i]) {
                return Some(m);
            }
            i += 1;
        }
        let Some(at) = shell::command_word_index(&c.words) else {
            continue;
        };
        let first = c.words.get(i).map_or("", |w| shell::basename(&w.text));
        let name = shell::basename(&c.words[at].text);
        let declares = |n: &str| {
            matches!(
                n,
                "export" | "declare" | "local" | "readonly" | "typeset" | "env"
            )
        };
        if declares(first) || declares(name) {
            let from = if declares(first) { i + 1 } else { at + 1 };
            for w in c
                .words
                .iter()
                .skip(from)
                .filter(|w| shell::is_assignment(&w.text))
            {
                if let Some(m) = value_marker(w) {
                    return Some(m);
                }
            }
        }
    }
    None
}

/// Characters that make text look like one thing and parse as another: format
/// characters (zero-width, bidi), line and paragraph separators and spaces
/// other than U+0020, and the fullwidth look-alikes of shell metacharacters.
pub(crate) fn has_disguising_char(raw: &str) -> bool {
    raw.chars().any(|c| {
        let format = matches!(c,
            '\u{ad}' | '\u{600}'..='\u{605}' | '\u{61c}' | '\u{6dd}' | '\u{70f}' | '\u{8e2}'
            | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206f}' | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}' | '\u{110bd}' | '\u{110cd}' | '\u{13430}'..='\u{1343f}'
            | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}' | '\u{e0001}'
            | '\u{e0020}'..='\u{e007f}');
        let odd_space = c.is_whitespace() && !matches!(c, ' ' | '\t' | '\n' | '\r');
        let fullwidth = matches!(
            c,
            '\u{ff1b}'
                | '\u{ff5c}'
                | '\u{ff06}'
                | '\u{ff1c}'
                | '\u{ff1e}'
                | '\u{ff08}'
                | '\u{ff09}'
                | '\u{ff04}'
                | '\u{ff40}'
                | '\u{ff07}'
                | '\u{ff02}'
                | '\u{ff3c}'
        );
        format || odd_space || fullwidth
    })
}

/// Paths that are not files: a redirect to one is a network connection or a
/// descriptor, not data written for later.
const NOT_FILES: &[&str] = &["/dev/tcp", "/dev/udp", "/dev/fd", "/proc/"];

/// `cmd`'s arguments when it is a data program: a known program, called by bare
/// name, with only the flags on its list. Its plain argument words are data
/// ([`data_word_spans`]). Unlike [`is_inert_mention`], an argument that is not
/// plain does not disqualify the command, except where it could be a flag.
fn data_program<'a>(raw: &str, cmd: &'a SimpleCommand) -> Option<&'a [Word]> {
    if cmd.depth > 0 {
        return None;
    }
    let first = cmd.words.first()?;
    if first.dynamic
        || first.text.contains('/')
        || shell::is_assignment(&first.text)
        || not_plain(raw, first, false, false)
    {
        return None;
    }
    let args = &cmd.words[1..];
    let name = first.text.as_str();
    let takes_flags = matches!(
        name,
        "git"
            | "grep"
            | "egrep"
            | "fgrep"
            | "rg"
            | "ag"
            | "sort"
            | "uniq"
            | "command"
            | "type"
            | "which"
            | "cut"
            | "tr"
            | "nl"
    );
    if takes_flags && args.iter().any(|w| not_plain(raw, w, true, false)) {
        return None;
    }
    let texts: Vec<&str> = args.iter().map(|w| w.text.as_str()).collect();
    let ok = match name {
        // `printf $f …` may be `printf -v …`.
        "printf" => args.first().is_none_or(|w| !w.dynamic) && inert_program(name, &texts),
        "command" => command_describes(&texts),
        "type" => flags_allowed(&texts, &TYPE),
        "which" => flags_allowed(&texts, &WHICH),
        "cut" => flags_allowed(&texts, &CUT),
        "tr" => flags_allowed(&texts, &TR),
        "nl" => flags_allowed(&texts, &NL),
        _ => inert_program(name, &texts),
    };
    ok.then_some(args)
}

const TYPE: Flags = Flags {
    short: "atpPf",
    short_value: "",
    long: &[],
    long_value: &[],
    digits: false,
};

const WHICH: Flags = Flags {
    short: "as",
    short_value: "",
    long: &[],
    long_value: &[],
    digits: false,
};

const CUT: Flags = Flags {
    short: "sn",
    short_value: "bcfd",
    long: &["complement"],
    long_value: &[],
    digits: false,
};

/// `tr` takes no file argument: it reads stdin.
const TR: Flags = Flags {
    short: "dscC",
    short_value: "",
    long: &[],
    long_value: &[],
    digits: false,
};

const NL: Flags = Flags {
    short: "p",
    short_value: "bdfhilnsvw",
    long: &[],
    long_value: &[],
    digits: false,
};

/// `command -v NAME` and `command -V NAME` describe NAME. Any other form runs
/// it, and so does `command -p NAME`: `-p` only counts beside `-v` / `-V`.
fn command_describes(args: &[&str]) -> bool {
    let mut describes = false;
    for arg in args {
        if *arg == "--" {
            break;
        }
        let Some(flags) = arg.strip_prefix('-').filter(|f| !f.is_empty()) else {
            break;
        };
        if !flags.chars().all(|c| matches!(c, 'v' | 'V' | 'p')) {
            return false;
        }
        describes |= flags.contains(['v', 'V']);
    }
    describes
}

/// The assigned-to name and the programs that write a file given as an
/// argument (`tee`, and `uniq`'s second operand).
fn writes_files(cmd: &SimpleCommand) -> bool {
    let name = cmd.words.first().map_or("", |w| w.text.as_str());
    let positional = || cmd.words[1..].iter().any(|w| !w.text.starts_with('-'));
    cmd.file_writes
        .iter()
        .any(|w| w.dynamic || w.text != "/dev/null")
        || (matches!(name, "tee" | "uniq") && positional())
}

/// A word that is plain data for a program that `takes_flags`.
fn plain_data(raw: &str, w: &Word, takes_flags: bool, program: &str) -> bool {
    if not_plain(raw, w, takes_flags, false) {
        return false;
    }
    let Some(written) = raw.get(w.span.clone()) else {
        return false;
    };
    // `test -v 'a[$(…)]'` and `[ 'a[$(…)]' -eq 1 ]` run what is in the subscript.
    !written.contains(['$', '`']) && !(matches!(program, "test" | "[") && written.contains('['))
}

/// Which parts of `raw` are data: marker-holding words that a data program only
/// prints, searches for or writes, and here-doc bodies that feed one. `None`
/// when that cannot be told, or a marker could still run: the caller then
/// judges `raw` whole.
///
/// `markers` are the words a scan for a production shell looks for; only words
/// that hold one are returned (the rest cannot matter to it).
pub(crate) fn data_word_spans(
    raw: &str,
    parsed: &ShellParse,
    markers: &[&str],
) -> Option<Vec<Range<usize>>> {
    if parsed.unparsed
        || parsed.expanding_heredoc
        || parsed.subshell
        || parsed.commands.is_empty()
        || raw.contains("\\\n")
        || has_disguising_char(raw)
        || NOT_FILES.iter().any(|f| raw.contains(f))
    {
        return None;
    }
    let cmds = &parsed.commands;
    let programs: Vec<Option<&[Word]>> = cmds.iter().map(|c| data_program(raw, c)).collect();
    for (c, program) in cmds.iter().zip(&programs) {
        // Words of another text, or a command that moves data or runs text.
        if c.depth > 0 {
            return None;
        }
        if program.is_some() {
            continue;
        }
        let first = c.words.iter().find(|w| !shell::is_assignment(&w.text));
        let word = shell::command_word_index(&c.words).map(|i| &c.words[i]);
        for w in first.into_iter().chain(word) {
            let name = shell::basename(&w.text);
            if COMPOUND.contains(&name) || RUNNERS.contains(&name) || is_interpreter(name) {
                return None;
            }
        }
    }

    let holds = |text: &str| {
        let lower = text.to_ascii_lowercase();
        markers.iter().any(|m| lower.contains(m))
    };
    // The data words, and the command each belongs to.
    let mut spans: Vec<Range<usize>> = Vec::new();
    let mut holders: Vec<usize> = Vec::new();
    for (i, (c, program)) in cmds.iter().zip(&programs).enumerate() {
        let Some(args) = program else { continue };
        let name = c.words[0].text.as_str();
        let takes_flags = matches!(
            name,
            "git"
                | "grep"
                | "egrep"
                | "fgrep"
                | "rg"
                | "ag"
                | "sort"
                | "uniq"
                | "command"
                | "type"
                | "which"
                | "cut"
                | "tr"
                | "nl"
        );
        let found_before = spans.len();
        for w in args.iter().chain(&c.herestrings) {
            if holds(&w.text) && plain_data(raw, w, takes_flags, name) {
                spans.push(w.span.clone());
            }
        }
        for h in parsed.heredocs.iter().filter(|h| h.command == Some(i)) {
            let body = raw.get(h.body_span.clone())?;
            let literal = h.quoted || !body.contains(['$', '`', '\\']);
            if holds(body) && literal {
                spans.push(h.body_span.clone());
            }
        }
        if spans.len() > found_before {
            holders.push(i);
        }
    }
    if holders.is_empty() {
        return None;
    }
    // A marker word that is not data is not ours to judge: it may be in a
    // here-doc of a program that is not a data program, which the scan sees.
    if holders
        .iter()
        .any(|&i| cmds[i].nest > 0 || cmds[i].depth > 0)
    {
        return None;
    }
    if !data_stays_data(parsed, &programs, &holders) {
        return None;
    }
    spans.sort_by_key(|r| r.start);
    Some(spans)
}

/// Where the output of the commands holding data goes: not into a command that
/// runs it, and not into a file that a later command could run.
fn data_stays_data(parsed: &ShellParse, programs: &[Option<&[Word]>], holders: &[usize]) -> bool {
    let cmds = &parsed.commands;
    let mut tops: Vec<usize> = (0..cmds.len()).filter(|&i| cmds[i].nest == 0).collect();
    tops.sort_by_key(|&i| cmds[i].span.start);
    for &holder in holders {
        let Some(mut pos) = tops.iter().position(|&i| i == holder) else {
            return false;
        };
        let start = pos;
        let mut chain = vec![holder];
        loop {
            let cur = &cmds[tops[pos]];
            if cur
                .words
                .iter()
                .any(|w| w.text.starts_with("<(") || w.text.starts_with(">("))
            {
                return false;
            }
            let Some(sep) = parsed
                .separators
                .iter()
                .find(|s| s.span.start >= cur.span.end)
            else {
                break;
            };
            if sep.kind != shell::SepKind::Pipe {
                break;
            }
            // The next stage is the next top-level command, directly after the pipe.
            let Some(&next) = tops.get(pos + 1) else {
                return false;
            };
            let next_cmd = &cmds[next];
            let direct = next_cmd.span.start >= sep.span.end
                && !parsed
                    .separators
                    .iter()
                    .any(|s| s.span.start >= sep.span.end && s.span.start < next_cmd.span.start)
                && !cmds.iter().any(|c| {
                    c.nest > 0 && c.span.start >= sep.span.end && c.span.start < next_cmd.span.start
                });
            if !direct || programs[next].is_none() {
                return false;
            }
            chain.push(next);
            pos += 1;
        }
        if chain.iter().any(|&i| writes_files(&cmds[i])) {
            if chain.iter().any(|&i| loads_config(&cmds[i])) {
                return false;
            }
            // A job in the background, or an earlier stage of the same pipeline, runs
            // while the file is written: it could read it as well as a later command.
            if parsed
                .separators
                .iter()
                .any(|s| s.kind == shell::SepKind::Background)
            {
                return false;
            }
            let mut at = start;
            while at > 0 {
                let (prev, cur) = (&cmds[tops[at - 1]], &cmds[tops[at]]);
                let piped = parsed
                    .separators
                    .iter()
                    .find(|s| s.span.start >= prev.span.end)
                    .is_some_and(|s| {
                        s.kind == shell::SepKind::Pipe && s.span.end <= cur.span.start
                    });
                if !piped {
                    break;
                }
                if programs[tops[at - 1]].is_none() || loads_config(prev) {
                    return false;
                }
                at -= 1;
            }
            let end = chain.iter().map(|&i| cmds[i].span.end).max().unwrap_or(0);
            let later_runs = cmds.iter().enumerate().any(|(i, c)| {
                // `git` and `gh` load hooks, config and aliases from disk: a file
                // written just before them can be what they run.
                !chain.contains(&i)
                    && c.span.start >= end
                    && (programs[i].is_none() || loads_config(c))
            });
            if later_runs {
                return false;
            }
        }
    }
    true
}

/// `git` and `gh` load hooks, config and aliases from disk: a file written in
/// the same call can be what they run.
fn loads_config(cmd: &SimpleCommand) -> bool {
    cmd.words
        .first()
        .is_some_and(|w| matches!(w.text.as_str(), "git" | "gh"))
}

/// `raw` with each span replaced by a neutral literal of the same quoting shape.
pub(crate) fn blank_spans(raw: &str, spans: &[Range<usize>]) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut at = 0;
    for span in spans {
        out.push_str(&raw[at..span.start]);
        let written = &raw[span.clone()];
        out.push_str(if written.ends_with('\n') {
            "x\n"
        } else if written.starts_with(['\'', '"']) {
            "'x'"
        } else {
            "x"
        });
        at = span.end;
    }
    out.push_str(&raw[at..]);
    out
}
