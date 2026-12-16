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
    // `git` and `gh` load hooks, config and aliases from disk: a file written in
    // the same call can be what they run.
    let writes = parsed.commands.iter().any(writes_files);
    let loads = parsed.commands.iter().any(loads_config);
    if writes && loads {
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
        // `python3 -c 'import base64; …'`, `perl -MMIME::Base64 -e …`, `ruby -rbase64 -e …`
        _ if name.starts_with("python") || matches!(name, "perl" | "ruby" | "php" | "node") => {
            args.iter().any(|a| {
                matches!(*a, "-c" | "-e" | "-E" | "-r" | "-p" | "-n")
                    || (a.starts_with('-') && !a.starts_with("--") && a.contains(['e', 'c']))
                    || a.starts_with("-M")
                    || a.starts_with("-r")
            }) && args.iter().any(|a| {
                [
                    "base64",
                    "Base64",
                    "b64",
                    "unhexlify",
                    "zlib",
                    "codecs",
                    "decompress",
                    "decode",
                    "unpack",
                    "inflate",
                    "gunzip",
                    "atob",
                    "Buffer.from",
                ]
                .iter()
                .any(|d| a.contains(d))
            })
        }
        _ => false,
    }
}

/// A decoder that is a program for turning an encoded file or stream into text
/// that may be saved (`tr`, `rev` and `printf` also decode, but writing their
/// output to a file is everyday work).
fn is_file_decoder(words: &[Word]) -> bool {
    let Some(at) = shell::command_word_index(words) else {
        return false;
    };
    !matches!(shell::basename(&words[at].text), "tr" | "rev" | "printf") && is_decoder(words)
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
    if decoded_text_held(parsed) || decoded_file_run(raw, parsed) {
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

/// A decoder inside a `$( )` or backtick that is an assigned value
/// (`X=$(base64 -d <<< …); eval "$X"`, `…; $X`): the decoded text is held in a
/// variable the guard does not follow.
fn decoded_text_held(parsed: &ShellParse) -> bool {
    let decoders: Vec<&SimpleCommand> = parsed
        .commands
        .iter()
        .filter(|c| is_decoder(&c.words))
        .collect();
    parsed.commands.iter().any(|c| {
        c.words.iter().any(|w| {
            w.dynamic
                && shell::is_assignment(&w.text)
                && decoders.iter().any(|d| {
                    d.nest > c.nest && d.span.start >= w.span.start && d.span.end <= w.span.end
                })
        })
    })
}

/// A decoder whose output reaches a file (a redirect on it or on a later stage of
/// its pipeline, `tee`, or its own output operand), followed later in the same
/// text by any command that is not a data program: the decoded file is run in the
/// same call (`base64 -d <<< … > x; sh x`, `… | base64 -d > x; . ./x`,
/// `gunzip f.gz; sh f`). `tr` and `rev` also rewrite text, and a file they write is
/// everyday work: only a later shell, interpreter or `git` / `gh` counts.
fn decoded_file_run(raw: &str, parsed: &ShellParse) -> bool {
    let cmds = &parsed.commands;
    let any_later = |later: &SimpleCommand| {
        later.depth > 0 || data_program(raw, later).is_none() || loads_config(later)
    };
    let runs_script = |later: &SimpleCommand| {
        later.depth > 0
            || loads_config(later)
            || shell::command_word_index(&later.words).is_some_and(|at| {
                let name = shell::basename(&later.words[at].text);
                is_interpreter(name)
                    || matches!(name, "source" | "." | "eval" | "exec")
                    || SHELL_NAMES.contains(&name)
            })
    };
    file_written_then_run(cmds, is_file_decoder, &any_later)
        || file_written_then_run(cmds, is_filter_decoder, &runs_script)
}

const SHELL_NAMES: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "fish", "csh", "tcsh"];

/// `tr` and `rev`: they decode, but writing their output to a file is everyday work.
fn is_filter_decoder(words: &[Word]) -> bool {
    shell::command_word_index(words)
        .is_some_and(|at| matches!(shell::basename(&words[at].text), "tr" | "rev"))
}

fn file_written_then_run(
    cmds: &[SimpleCommand],
    is_decoder_of_kind: fn(&[Word]) -> bool,
    runs_it: &dyn Fn(&SimpleCommand) -> bool,
) -> bool {
    let Some(first_decoder) = cmds
        .iter()
        .filter(|c| is_decoder_of_kind(&c.words))
        .map(|c| c.span.start)
        .min()
    else {
        return false;
    };
    cmds.iter()
        .filter(|w| {
            w.span.end >= first_decoder
                && (writes_files(w)
                    || is_uudecode(w)
                    || (is_decoder_of_kind(&w.words) && names_output(w)))
        })
        .any(|writer| {
            cmds.iter()
                .any(|later| later.span.start >= writer.span.end && runs_it(later))
        })
}

/// `openssl enc -d -out x`, `xxd -r in out`, `base64 -d -o x`: the decoder writes its
/// own output file.
fn names_output(cmd: &SimpleCommand) -> bool {
    let named = cmd.words.iter().any(|w| {
        matches!(w.text.as_str(), "-o" | "-out" | "--output") || w.text.starts_with("--output=")
    });
    // `xxd -r in out`: a second operand is the output file.
    let xxd_out = shell::command_word_index(&cmd.words).is_some_and(|at| {
        shell::basename(&cmd.words[at].text) == "xxd"
            && cmd.words[at + 1..]
                .iter()
                .filter(|w| w.text == "-" || !w.text.starts_with('-'))
                .count()
                >= 2
    });
    // `gunzip f.gz` writes `f` (unless `-c` / `--stdout`, or it only lists or tests).
    let in_place = shell::command_word_index(&cmd.words).is_some_and(|at| {
        let args = &cmd.words[at + 1..];
        matches!(
            shell::basename(&cmd.words[at].text),
            "gunzip"
                | "bunzip2"
                | "unxz"
                | "uncompress"
                | "unzstd"
                | "gzip"
                | "bzip2"
                | "xz"
                | "zstd"
        ) && args
            .iter()
            .any(|w| w.text == "-" || !w.text.starts_with('-'))
            && !args.iter().any(|w| {
                matches!(
                    w.text.as_str(),
                    "--stdout" | "--to-stdout" | "--test" | "--list"
                ) || (w.text.starts_with('-')
                    && !w.text.starts_with("--")
                    && w.text.contains(['c', 't', 'l']))
            })
    });
    named || xxd_out || in_place
}

fn is_uudecode(cmd: &SimpleCommand) -> bool {
    shell::command_word_index(&cmd.words)
        .is_some_and(|at| shell::basename(&cmd.words[at].text) == "uudecode")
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
        || reads_previous_state(raw, parsed)
    {
        return None;
    }
    let cmds = &parsed.commands;
    let programs: Vec<Option<&[Word]>> = cmds.iter().map(|c| data_program(raw, c)).collect();
    if !command_words_literal(raw, cmds, &programs) {
        return None;
    }
    if has_payload_command(cmds) || runner_in_text(cmds, &programs) {
        return None;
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
        // `cd`'s argument is a directory that `PWD`, `OLDPWD`, `~-` and `dirs` hand
        // back to later words: never data.
        if name == "cd" {
            continue;
        }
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
    if !holders_in_place(cmds, &holders) {
        return None;
    }
    if !data_stays_data(parsed, &programs, &holders) {
        return None;
    }
    spans.sort_by_key(|r| r.start);
    Some(spans)
}

/// Programs that run a command given as their arguments (or on a host, in a
/// pane, in a container): with one of these, every word is in a command position.
const PAYLOAD_PROGRAMS: &[&str] = &[
    "find",
    "ssh",
    "stdbuf",
    "arch",
    "script",
    "unbuffer",
    "flock",
    "watch",
    "parallel",
    "tmux",
    "xargs",
    "nice",
    "nohup",
    "sudo",
    "doas",
    "env",
    "command",
    "builtin",
    "exec",
    "time",
    "timeout",
    "setsid",
    "ionice",
    "su",
    "chroot",
    "nsenter",
    "sshpass",
    "kubectl",
    "docker",
    "eval",
    "caffeinate",
    "screen",
    "expect",
    "busybox",
    "strace",
    "ltrace",
    "gdb",
];

/// The structural rule behind the per-word exemption: is every command word in
/// the text a literal word? A word that is not (an expansion, a glob, a `~user`)
/// can be built from anything an earlier command left behind (a commit message,
/// a tag, a file, `$_`, a nameref), so one such word anywhere gives every marker
/// in the text back its meaning. Anything not known to be literal is not.
///
/// A command word is the first word that is not an assignment, after the prefix
/// words (`env`, `sudo`, `then`, `{`, …). For a program that runs a command from
/// its arguments (see [`PAYLOAD_PROGRAMS`]), and for any command that is not a
/// data program, every word counts; so does a `-n` flag after `declare`, `local`
/// or `typeset` (a nameref: the next word may be whatever it points at).
fn command_words_literal(raw: &str, cmds: &[SimpleCommand], programs: &[Option<&[Word]>]) -> bool {
    cmds.iter().zip(programs).all(|(c, program)| {
        // A value that is `_` hands back the last argument of the previous command.
        if c.words.iter().any(|w| assigns_underscore(&w.text)) {
            return false;
        }
        let Some(at) = shell::command_word_index(&c.words) else {
            return true;
        };
        let name = shell::basename(&c.words[at].text);
        if matches!(name, "declare" | "local" | "typeset")
            && c.words[at + 1..]
                .iter()
                .any(|w| names_nameref_flag(&w.text))
        {
            return false;
        }
        let command_region = c.words[..=at]
            .iter()
            .filter(|w| !shell::is_assignment(&w.text));
        let payload = if program.is_none() && PAYLOAD_PROGRAMS.contains(&name) {
            &c.words[at + 1..]
        } else {
            &[]
        };
        command_region
            .chain(payload.iter())
            .all(|w| literal_word(raw, w))
    })
}

/// `x=_`, `x==_`: the value is the last argument of the previous command.
fn assigns_underscore(text: &str) -> bool {
    shell::is_assignment(text) && text.ends_with("=_")
}

/// `-n`, `-rn`, `+n`: `declare`'s nameref flag.
fn names_nameref_flag(text: &str) -> bool {
    text.starts_with(['-', '+']) && !text.starts_with("--") && text.contains('n')
}

/// A word with nothing the shell would expand: no `$` (parameter, command or
/// arithmetic expansion, `$'…'`), no backtick, no glob character, no `{` (brace
/// expansion), no `!` (history), no `~` except `~` and `~/…`, no leading `=`
/// (zsh's `=cmd`), and nothing the tokenizer marked as an expansion. Quoted or
/// escaped characters are literal, except `$` and the backtick, which count
/// even in single quotes (a false positive is only noise).
fn literal_word(raw: &str, w: &Word) -> bool {
    // The `[` of `[ -f x ]` is the `test` program's name.
    if w.text == "[" && raw.get(w.span.clone()) == Some("[") {
        return true;
    }
    if w.dynamic || w.split || w.text.contains(['$', '`']) {
        return false;
    }
    let Some(written) = raw.get(w.span.clone()) else {
        return false;
    };
    let outside = unquoted(written);
    if outside.contains([
        '*', '?', '[', '{', '}', '!', '#', '$', '`', '(', ')', '<', '>',
    ]) || outside.starts_with('=')
    {
        return false;
    }
    // `~` and `~/…` are the home directory; `~user`, `~+`, `~-` and `~N` are not.
    !outside.starts_with('~') || outside == "~" || outside.starts_with("~/")
}

/// Is a command a word of another text (a `-c` / `eval` payload, a here-doc fed to
/// a shell)? Its words are offsets into that text, not into `raw`.
fn has_payload_command(cmds: &[SimpleCommand]) -> bool {
    cmds.iter().any(|c| c.depth > 0)
}

/// Does a command that is not a data program move data or run text: a compound
/// keyword, a wrapper such as `xargs`, a shell or an interpreter?
fn runner_in_text(cmds: &[SimpleCommand], programs: &[Option<&[Word]>]) -> bool {
    cmds.iter().zip(programs).any(|(c, program)| {
        if program.is_some() {
            return false;
        }
        let first = c.words.iter().find(|w| !shell::is_assignment(&w.text));
        let word = shell::command_word_index(&c.words).map(|i| &c.words[i]);
        first.into_iter().chain(word).any(|w| {
            let name = shell::basename(&w.text);
            COMPOUND.contains(&name) || RUNNERS.contains(&name) || is_interpreter(name)
        })
    })
}

/// A marker word that is not data is not ours to judge: a holder inside `$( )`,
/// a subshell or a payload may be in a here-doc of a program that is not a data
/// program, which the scan sees.
fn holders_in_place(cmds: &[SimpleCommand], holders: &[usize]) -> bool {
    !holders
        .iter()
        .any(|&i| cmds[i].nest > 0 || cmds[i].depth > 0)
}

/// Substrings that read what an earlier command left behind: `$_` (the last
/// argument of the previous command, so a blanked marker comes back as a command
/// word), the other "previous state" variables, history expansion and the
/// directory stack. Looked for anywhere in the text, single quotes included (a
/// false positive is only noise).
const CARRIERS: &[&str] = &[
    "$_",
    "${_",
    "OLDPWD",
    "BASH_",
    "FUNCNAME",
    "REPLY",
    "READLINE",
    "~-",
    "~+",
    "${(",
    "$history",
    "${history",
    "$dirstack",
    "${dirstack",
    "$argv",
    "${argv",
];

/// Commands that hand back a previous command's text or arguments.
const CARRIER_COMMANDS: &[&str] = &[
    "fc",
    "history",
    "dirs",
    "pushd",
    "popd",
    "read",
    "mapfile",
    "readarray",
];

/// Does `raw` read state that an earlier command left behind? Then a word blanked
/// as data could come back through it, and no word is data.
fn reads_previous_state(raw: &str, parsed: &ShellParse) -> bool {
    if CARRIERS.iter().any(|c| raw.contains(c)) || raw.starts_with('^') || raw.contains("\n^") {
        return true;
    }
    // History expansion: `!$`, `!!`, `!:1`, `!-1`, `!ecs`, `!?x`, `${!x}`. Not `! cmd`, `!=`.
    let bytes = raw.as_bytes();
    if bytes.iter().enumerate().any(|(i, &b)| {
        b == b'!'
            && bytes.get(i + 1).is_some_and(|n| {
                n.is_ascii_alphanumeric()
                    || matches!(
                        n,
                        b'$' | b'!' | b':' | b'^' | b'*' | b'-' | b'?' | b'#' | b'{'
                    )
            })
    }) {
        return true;
    }
    parsed.commands.iter().any(|c| {
        let first = c.words.iter().find(|w| !shell::is_assignment(&w.text));
        let word = shell::command_word_index(&c.words).map(|i| &c.words[i]);
        first
            .into_iter()
            .chain(word)
            .any(|w| CARRIER_COMMANDS.contains(&shell::basename(&w.text)))
    })
}

/// Where the output of the commands holding data goes: not into a command that
/// runs it, and not into a file that a later command could run.
fn data_stays_data(parsed: &ShellParse, programs: &[Option<&[Word]>], holders: &[usize]) -> bool {
    let cmds = &parsed.commands;
    let mut tops: Vec<usize> = (0..cmds.len()).filter(|&i| cmds[i].nest == 0).collect();
    tops.sort_by_key(|&i| cmds[i].span.start);
    // Text a holder stored in git comes back through `git log` and kin.
    let git_holder = holders.iter().any(|&i| loads_config(&cmds[i]));
    if git_holder
        && cmds
            .iter()
            .enumerate()
            .any(|(i, c)| !holders.contains(&i) && reads_git_history(c))
    {
        return false;
    }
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

/// A command that prints back what git stores: a commit message, a tag, a note, a
/// ref or a file name written earlier in the same call (`git commit -m ecs_connect;
/// find . -exec "$(git log -1 --format=%s)" ap \;`).
fn reads_git_history(cmd: &SimpleCommand) -> bool {
    let Some(at) = shell::command_word_index(&cmd.words) else {
        return false;
    };
    if shell::basename(&cmd.words[at].text) != "git" {
        return false;
    }
    cmd.words[at + 1..].iter().any(|w| {
        matches!(
            w.text.as_str(),
            "log"
                | "show"
                | "tag"
                | "notes"
                | "for-each-ref"
                | "rev-list"
                | "cat-file"
                | "reflog"
                | "describe"
                | "shortlog"
                | "ls-files"
                | "ls-tree"
                | "status"
                | "diff"
                | "grep"
                | "branch"
                | "config"
                | "var"
                | "whatchanged"
                | "blame"
                | "stash"
                | "show-ref"
                | "name-rev"
                | "rev-parse"
                | "show-branch"
                | "cherry"
                | "format-patch"
                | "range-diff"
                | "annotate"
                | "archive"
                | "bundle"
                | "mailinfo"
        )
    })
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The marker the per-word rule looks for in these tests.
    const MARKERS: &[&str] = &["ecs_connect"];

    fn spans(raw: &str) -> Option<Vec<Range<usize>>> {
        data_word_spans(raw, &shell::parse(raw), MARKERS)
    }

    fn has_runner(raw: &str) -> bool {
        let parsed = shell::parse(raw);
        let programs: Vec<Option<&[Word]>> = parsed
            .commands
            .iter()
            .map(|c| data_program(raw, c))
            .collect();
        runner_in_text(&parsed.commands, &programs)
    }

    fn reads_state(raw: &str) -> bool {
        reads_previous_state(raw, &shell::parse(raw))
    }

    /// The words of the first command at the top level of `raw`.
    fn words_of(raw: &str) -> Vec<Word> {
        shell::parse(raw)
            .commands
            .into_iter()
            .filter(|c| c.depth == 0 && c.nest == 0)
            .min_by_key(|c| c.span.start)
            .expect("a top-level command")
            .words
    }

    // Each of these fails when only its own layer of `data_word_spans` is removed.

    #[test]
    fn text_the_tokenizer_could_not_read_has_no_data_words() {
        let raw = "echo ecs_connect; echo 'abc";
        assert!(shell::parse(raw).unparsed, "the quote is never closed");
        assert_eq!(spans(raw), None);
        // The same text, closed, is judged word by word.
        assert!(spans("echo ecs_connect; echo 'abc'").is_some());
    }

    #[test]
    fn a_runner_or_interpreter_anywhere_in_the_text_gives_up() {
        assert!(has_runner("echo ecs_connect; python3 x.py"));
        assert!(has_runner("echo ecs_connect; xargs ls"));
        assert!(has_runner("echo ecs_connect; if true; then ls; fi"));
        assert!(!has_runner("echo ecs_connect; ls"));
        assert_eq!(spans("echo ecs_connect; python3 x.py"), None);
        // The control: with only data programs and an ordinary command, the word is data.
        assert!(spans("echo ecs_connect; ls").is_some());
    }

    #[test]
    fn a_holder_inside_a_substitution_is_not_in_place() {
        let parsed = shell::parse(r#"echo "$(echo ecs_connect)""#);
        let nested = parsed
            .commands
            .iter()
            .position(|c| c.nest > 0)
            .expect("the command inside $( )");
        assert!(!holders_in_place(&parsed.commands, &[nested]));
        // A holder at the top level is.
        let top = shell::parse("echo ecs_connect");
        assert!(holders_in_place(&top.commands, &[0]));
    }

    #[test]
    fn a_holder_in_a_payload_is_not_in_place() {
        let parsed = shell::parse("bash -c 'echo ecs_connect'");
        assert!(has_payload_command(&parsed.commands));
        let payload = parsed
            .commands
            .iter()
            .position(|c| c.depth > 0)
            .expect("the command inside the -c payload");
        assert!(!holders_in_place(&parsed.commands, &[payload]));
        assert!(!has_payload_command(
            &shell::parse("echo ecs_connect").commands
        ));
    }

    #[test]
    fn an_unquoted_here_doc_body_with_a_dollar_is_not_data() {
        // The shell expands `$HOME` in an unquoted body, and the expansion could be anything.
        assert_eq!(spans("cat <<EOF\n$HOME ecs_connect\nEOF"), None);
        // A quoted delimiter makes the body literal.
        assert!(spans("cat <<'EOF'\n$HOME ecs_connect\nEOF").is_some());
        // An unquoted body with nothing to expand is literal too.
        assert!(spans("cat <<EOF\nHOME ecs_connect\nEOF").is_some());
    }

    #[test]
    fn variables_and_the_directory_stack_are_carriers() {
        for raw in [
            r#"echo x; "$_" ap"#,
            "echo x; ${_} ap",
            r#"echo x; "$OLDPWD" ap"#,
            r#"echo x; "$BASH_COMMAND" ap"#,
            r#"echo x; "$FUNCNAME" ap"#,
            "echo x; $REPLY ap",
            "echo ~-",
            "echo ~+",
            "echo x; ${(P)_} ap",
        ] {
            assert!(reads_state(raw), "{raw:?}");
        }
    }

    #[test]
    fn history_expansion_is_a_carrier() {
        for raw in [
            "echo x; !$ ap",
            "echo x; !! ap",
            "echo x; !:1 ap",
            "echo x; !-1",
            "echo x; !ecs ap",
            "echo x; !?ecs",
            "^a^b",
            "echo x\n^a^b",
        ] {
            assert!(reads_state(raw), "{raw:?}");
        }
    }

    #[test]
    fn commands_that_hand_back_earlier_text_are_carriers() {
        for raw in [
            "read x",
            "echo x; read -r; echo done",
            "fc -l",
            "history",
            "dirs",
            "pushd /tmp",
            "popd",
            "mapfile a",
            "readarray a",
            "X=1 fc -l",
        ] {
            assert!(reads_state(raw), "{raw:?}");
        }
    }

    #[test]
    fn ordinary_text_is_not_a_carrier() {
        for raw in [
            "echo hi",
            "[ ! -f x ]",
            "ls a!=b",
            "echo hi!",
            "echo \"wow! really\"",
            "ls -la; pwd",
            // the names only as arguments, and a lower-case look-alike
            "ls dirs",
            "echo read fc history",
            "echo reply",
        ] {
            assert!(!reads_state(raw), "{raw:?}");
        }
    }

    #[test]
    fn a_carrier_in_the_text_leaves_no_word_as_data() {
        assert_eq!(spans(r#"echo ecs_connect; "$_" ap"#), None);
        // The control: without it the echo's word is data.
        assert!(spans("echo ecs_connect; date").is_some());
    }

    #[test]
    fn the_argument_of_cd_is_not_data() {
        assert_eq!(spans("cd /tmp/ecs_connect"), None);
        // A data word of another command still is.
        assert!(spans("echo ecs_connect; cd /tmp").is_some());
    }

    #[test]
    fn a_decoder_that_may_be_saved_to_a_file_is_a_file_decoder() {
        assert!(is_file_decoder(&words_of("base64 -d f")));
        assert!(is_file_decoder(&words_of("gunzip -c f.gz")));
        assert!(is_file_decoder(&words_of("xxd -r -p f")));
        // `tr`, `rev` and `printf` decode, but writing their output to a file is everyday work.
        assert!(!is_file_decoder(&words_of("tr a-z A-Z")));
        assert!(!is_file_decoder(&words_of("rev")));
        assert!(!is_file_decoder(&words_of(r"printf '\x41'")));
        assert!(!is_file_decoder(&words_of("cat f")));
    }

    #[test]
    fn python_with_inline_decoding_code_is_a_decoder() {
        assert!(is_decoder(&words_of(
            "python3 -c 'import base64; print(base64.b64decode(\"eA==\"))'"
        )));
        assert!(!is_decoder(&words_of("python3 -c 'print(1)'")));
        assert!(!is_decoder(&words_of("python3 script.py")));
    }

    fn runs_decoded(raw: &str) -> bool {
        runs_decoded_text(raw, &shell::parse(raw))
    }

    #[test]
    fn decoded_text_held_in_a_variable_is_run() {
        assert!(runs_decoded("X=$(base64 -d <<< eA==); $X"));
        assert!(runs_decoded(r#"X=$(base64 -d <<< eA==); eval "$X""#));
        assert!(runs_decoded("X=`base64 -d f`; $X"));
        // The control: a substitution that decodes nothing.
        assert!(!runs_decoded("X=$(date); echo done"));
    }

    #[test]
    fn decoded_text_saved_to_a_file_and_followed_by_a_command_is_run() {
        assert!(runs_decoded("base64 -d <<< eA== > x; sh x"));
        assert!(runs_decoded("echo eA== | base64 -d > x; . ./x"));
        assert!(runs_decoded("zcat f.gz | tee x; sh x"));
        assert!(runs_decoded("uudecode f; sh x"));
        // `git` and `gh` load what was written (hooks, config, aliases).
        assert!(runs_decoded("base64 -d f > x; git status"));
        // Only data programs follow, or nothing is saved.
        assert!(!runs_decoded("base64 -d f > x; ls"));
        assert!(!runs_decoded("base64 -d f > x; echo done"));
        assert!(!runs_decoded("base64 -d f | cat"));
        assert!(!runs_decoded("echo x | tr a-z A-Z > out.txt; ls"));
    }

    // The literal-word predicate, one clause per test: a text whose command word fails only
    // that clause has no data words, and the clean control beside it has.

    fn literal(raw: &str) -> bool {
        let parsed = shell::parse(raw);
        let programs: Vec<Option<&[Word]>> = parsed
            .commands
            .iter()
            .map(|c| data_program(raw, c))
            .collect();
        command_words_literal(raw, &parsed.commands, &programs)
    }

    #[test]
    fn literal_word_rejects_parameter_expansion() {
        assert_eq!(spans(r#"echo ecs_connect; "$X" ap"#), None);
        assert_eq!(spans("echo ecs_connect; ${X} ap"), None);
        assert_eq!(spans("echo ecs_connect; $X ap"), None);
        assert!(spans("echo ecs_connect; ls ap").is_some());
        // An expansion in an argument of a data program is not a command word.
        assert!(spans(r#"echo ecs_connect; ls "$X""#).is_some());
    }

    #[test]
    fn literal_word_rejects_command_substitution() {
        assert_eq!(spans(r#"echo ecs_connect; "$(echo ls)" ap"#), None);
        assert_eq!(spans("echo ecs_connect; `echo ls` ap"), None);
        assert!(spans("echo ecs_connect; ls ap").is_some());
    }

    #[test]
    fn literal_word_rejects_glob() {
        assert_eq!(spans("echo ecs_connect; l? ap"), None);
        assert_eq!(spans("echo ecs_connect; l* ap"), None);
        assert_eq!(spans("echo ecs_connect; l[s] ap"), None);
        assert!(spans("echo ecs_connect; ls ap").is_some());
        // Quoted, the same characters are literal.
        assert!(spans(r#"echo ecs_connect; ls "a*b""#).is_some());
    }

    #[test]
    fn literal_word_rejects_tilde_user() {
        assert_eq!(spans("echo ecs_connect; ~root/x ap"), None);
        assert_eq!(spans("echo ecs_connect; ~+/x ap"), None);
        assert_eq!(spans("echo ecs_connect; ~-/x ap"), None);
        // `~` and `~/x` are the home directory: literal.
        assert!(spans("echo ecs_connect; ~/x ap").is_some());
        assert!(spans("echo ecs_connect; ~ ap").is_some());
    }

    #[test]
    fn literal_word_rejects_brace() {
        assert_eq!(spans("echo ecs_connect; l{s,} ap"), None);
        assert_eq!(spans("echo ecs_connect; {l,}s ap"), None);
        assert!(spans("echo ecs_connect; ls ap").is_some());
    }

    #[test]
    fn literal_word_rejects_history_bang() {
        assert_eq!(spans("echo ecs_connect; ls!x ap"), None);
        assert_eq!(spans("echo ecs_connect; !x ap"), None);
        assert!(spans("echo ecs_connect; ls ap").is_some());
        // The predicate on its own (history expansion is also a previous-state carrier).
        assert!(!literal("echo x; ls!x ap"));
        assert!(literal("echo x; ls ap"));
    }

    #[test]
    fn literal_word_rejects_a_leading_equals() {
        // zsh's `=cmd` expands to a path.
        assert_eq!(spans("echo ecs_connect; =ls ap"), None);
        assert!(spans("echo ecs_connect; ls ap").is_some());
    }

    #[test]
    fn command_word_after_declare_n_is_not_literal() {
        assert_eq!(spans("echo ecs_connect; declare -n r=x; ls"), None);
        assert_eq!(spans("echo ecs_connect; local -n r=x; ls"), None);
        assert_eq!(spans("echo ecs_connect; typeset -rn r=x; ls"), None);
        assert!(!literal("declare -n r=x"));
        // The controls: `declare` without a nameref flag.
        assert!(literal("declare -x r"));
        assert!(literal("declare r=x"));
        assert!(spans("echo ecs_connect; declare -x r; ls").is_some());
    }

    #[test]
    fn an_assignment_value_that_is_underscore_is_not_literal() {
        assert!(!literal("X=_ ls"));
        assert!(!literal("X==_ ls"));
        assert!(literal("X=a ls"));
        assert!(literal("X=_a ls"));
        assert_eq!(spans("echo ecs_connect; X=_ ls"), None);
        assert!(spans("echo ecs_connect; X=a ls").is_some());
    }

    #[test]
    fn payload_of_a_prefix_runner_must_be_literal() {
        // `find -exec`, `ssh`, `tmux send-keys`, `xargs` and `env` run a command from their
        // arguments: every word of theirs counts, not only the first.
        for bad in [
            r#"find . -exec "$(cat f)" ap \;"#,
            r#"ssh host "$X""#,
            r#"tmux send-keys "$X""#,
            r#"xargs "$X""#,
            r#"env "$X" ap"#,
        ] {
            assert!(!literal(bad), "{bad}");
        }
        for ok in [
            r"find . -exec ls {} \;",
            "ssh host ls",
            "tmux send-keys ls",
            "xargs ls",
            "env FOO=1 ls",
        ] {
            // `{}` is a brace for the predicate: leave that one out of the literal controls.
            if ok.contains("{}") {
                continue;
            }
            assert!(literal(ok), "{ok}");
        }
        // An argument that is not a payload may expand: `ls "$X"` is a data program's word.
        assert!(literal(r#"ls "$X""#));
    }
}
