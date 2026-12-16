//! The narrow exemption: text that mentions a production-shell marker word and
//! is, in its entirety, ONE pipeline of read-only programs (or one note written
//! with a quoted here-doc). Nothing else.
//!
//! This is the second of two ways a marker word may appear without blocking the
//! text (the first is [`super::inert`]: every simple command is a data program).
//! It exists for the harmless commands people actually run: `command -v
//! session-manager-plugin mysql`, `grep -rn ssm src | head -20`, a note written
//! with `cat > notes.md <<'EOF'`.
//!
//! It is deliberately **not** a data-flow analysis. A word that is data in one
//! command can be read back by another (a file, git's stored messages, `$_`, a
//! variable, a runner's argument): the list of ways to read it back is open, and
//! earlier designs that tried to enumerate it were attacked successfully every
//! round. Here no second command can exist, so nothing can be read back:
//!
//! - the text is one pipeline (stages joined only by `|`, which run in separate
//!   subshells: `$_`, variables and `cd` do not carry between them) or one simple
//!   command; no `;`, `&&`, `||`, `&`, newline-separated command, subshell,
//!   group, function, `$(…)`, backtick, `<(…)`, `>(…)`, assignment or redirect
//!   (but `2>&1` and a redirect of the null device);
//! - every stage is a program from [`stage_ok`]'s allowlist, called by bare name,
//!   with only literal words: no expansion of any kind, no glob, no brace, no
//!   history expansion, no `~` but a plain leading `~/`;
//! - each program is refused when it is given a flag that makes it run, write or
//!   send what it is given (see the comment on each).
//!
//! The text is read by the small lexer in this file, not by the guard's shell
//! tokenizer: a text the tokenizer reads differently from the shell cannot make
//! this rule disagree with the shell, because the rule accepts only characters
//! whose meaning is the same in every shell.
//!
//! Anything else keeps the verdict it had before this rule existed: a marker
//! anywhere blocks.

use std::sync::OnceLock;

use regex::Regex;

use super::inert::{self, flags_allowed, Flags};

/// Longest text this rule reads; longer text is not exempt (it is blocked, as
/// on base, whenever it holds a marker).
const MAX_LEN: usize = 256 * 1024;

/// Is `raw` one allowlisted pipeline of literal words, or one note written with a
/// quoted here-doc?
pub(crate) fn is_allowed_mention(raw: &str) -> bool {
    if raw.len() > MAX_LEN
        || inert::has_disguising_char(raw)
        || raw
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\t' | '\n'))
    {
        return false;
    }
    let text = raw.trim_matches([' ', '\t', '\n']);
    if text.is_empty() {
        return false;
    }
    match lex(text) {
        Some(stages) => stages.iter().all(|s| stage_ok(s)),
        None => text.contains("<<") && note_write(text),
    }
}

// ── the lexer ────────────────────────────────────────────────────────────────

/// A word after quote removal.
struct Word {
    value: String,
    /// Any part of it was quoted.
    quoted: bool,
}

/// The only redirects a stage may have.
const REDIRECTS: &[&str] = &[
    "2>&1",
    "2>/dev/null",
    ">/dev/null",
    "1>/dev/null",
    "&>/dev/null",
    "</dev/null",
];

/// Characters that mean the same, literally, in every shell outside quotes.
fn plain_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "_-./:,=+@%".contains(c)
}

/// The stages of a pipeline as lists of words (redirects dropped), or `None`
/// when the text is anything but literal words joined by `|`.
fn lex(text: &str) -> Option<Vec<Vec<Word>>> {
    // History expansion applies inside quotes too (`!!`, `!$`).
    if text.contains('!') {
        return None;
    }
    let chars: Vec<char> = text.chars().collect();
    let mut stages: Vec<Vec<Word>> = Vec::new();
    let mut stage: Vec<Word> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            ' ' | '\t' => i += 1,
            '|' => {
                if matches!(chars.get(i + 1), Some('|' | '&')) || stage.is_empty() {
                    return None;
                }
                stages.push(std::mem::take(&mut stage));
                i += 1;
            }
            '\n' => return None,
            _ => {
                let (word, next) = lex_word(&chars, i)?;
                i = next;
                if let Some(word) = word {
                    stage.push(word);
                }
            }
        }
    }
    if stage.is_empty() {
        return None;
    }
    stages.push(stage);
    Some(stages)
}

/// One word starting at `start`; the word is `None` when it is an allowed
/// redirect. `None` for anything that is not a literal word.
fn lex_word(chars: &[char], start: usize) -> Option<(Option<Word>, usize)> {
    let mut value = String::new();
    let mut quoted = false;
    let mut redirect_chars = false;
    let mut i = start;
    while i < chars.len() {
        let c = chars[i];
        match c {
            ' ' | '\t' | '|' | '\n' => break,
            '\'' => {
                quoted = true;
                i += 1;
                loop {
                    match chars.get(i)? {
                        '\'' => break,
                        c => value.push(*c),
                    }
                    i += 1;
                }
                i += 1;
            }
            '"' => {
                quoted = true;
                i += 1;
                loop {
                    match chars.get(i)? {
                        '"' => break,
                        '$' | '`' | '\\' => return None,
                        c => value.push(*c),
                    }
                    i += 1;
                }
                i += 1;
            }
            '~' => {
                // Only a plain leading `~` before `/` or the end of the word.
                let ends = matches!(chars.get(i + 1), None | Some(' ' | '\t' | '|' | '\n' | '/'));
                if i != start || !ends {
                    return None;
                }
                value.push(c);
                i += 1;
            }
            '=' if i == start => return None,
            '>' | '<' | '&' => {
                redirect_chars = true;
                value.push(c);
                i += 1;
            }
            c if plain_char(c) => {
                value.push(c);
                i += 1;
            }
            _ => return None,
        }
    }
    if redirect_chars {
        return (!quoted && REDIRECTS.contains(&value.as_str())).then_some((None, i));
    }
    Some((Some(Word { value, quoted }), i))
}

// ── the allowlist ────────────────────────────────────────────────────────────

/// Is this stage one of the programs below, with only the flags and words listed?
///
/// Every program here only reads its arguments and prints. For each, the flags
/// that make it run another program, write a file or follow a stream are not
/// accepted (so the text falls back to the guard's ordinary verdict).
fn stage_ok(words: &[Word]) -> bool {
    let Some((first, args)) = words.split_first() else {
        return false;
    };
    if first.quoted {
        return false;
    }
    let args: Vec<&str> = args.iter().map(|w| w.value.as_str()).collect();
    if args.iter().any(|a| not_a_file(a)) {
        return false;
    }
    match first.value.as_str() {
        // Lookups: they describe where a name is and run nothing. `command` is
        // only a lookup with `-v` / `-V` (otherwise it runs its argument).
        "command" => matches!(args.first(), Some(&("-v" | "-V"))),
        "type" => flags_allowed(&args, &TYPE),
        "which" => flags_allowed(&args, &WHICH),
        "whereis" => flags_allowed(&args, &WHEREIS),
        // Print their arguments. `printf -v` assigns a variable (and evaluates a
        // subscript in it): no option at all.
        "echo" => true,
        "printf" => args
            .first()
            .is_none_or(|a| !a.starts_with('-') || *a == "--"),
        // Searches. The flag lists leave out every option that runs a program or
        // reads a config (`rg --pre`, `--pre-glob`, `-z`, `--hostname-bin`,
        // `--config`, `ag --pager`, `--exec`).
        "grep" | "egrep" | "fgrep" => flags_allowed(&args, &inert::GREP),
        "rg" => flags_allowed(&args, &inert::RG),
        "ag" | "ack" => flags_allowed(&args, &inert::AG),
        // Print a part of a file or of stdin. `tail` has no `-f` / `-F`, which would
        // follow forever.
        "head" => flags_allowed(&args, &HEAD),
        "tail" => flags_allowed(&args, &TAIL),
        "wc" => flags_allowed(&args, &WC),
        "cut" => flags_allowed(&args, &CUT),
        "tr" => flags_allowed(&args, &TR),
        "nl" => flags_allowed(&args, &NL),
        // `sort -o FILE` writes it and `--compress-program` / `-T` / `--files0-from`
        // are not on the list.
        "sort" => flags_allowed(&args, &inert::SORT),
        // `uniq IN OUT` writes OUT: at most one operand.
        "uniq" => flags_allowed(&args, &inert::UNIQ) && operands(&args) <= 1,
        "ls" => flags_allowed(&args, &inert::LS),
        "cat" => flags_allowed(&args, &CAT),
        "stat" => flags_allowed(&args, &STAT),
        // `file -z` / `-Z` look inside compressed files and `-C` writes a magic
        // database: not on the list.
        "file" => flags_allowed(&args, &FILE),
        "readlink" => flags_allowed(&args, &READLINK),
        "realpath" => flags_allowed(&args, &REALPATH),
        "basename" => flags_allowed(&args, &BASENAME),
        "dirname" => flags_allowed(&args, &DIRNAME),
        "pwd" => flags_allowed(&args, &PWD) && args.iter().all(|a| a.starts_with('-')),
        // `date MMDDhhmm` sets the clock and `-s` / `-S` do: only `+FORMAT` operands.
        "date" => {
            flags_allowed(&args, &DATE)
                && args
                    .iter()
                    .all(|a| a.starts_with(['-', '+']) || is_flag_value(&args, a))
        }
        // No `-l` (it runs `pr`), no `--paginate`, no long flags.
        "diff" => flags_allowed(&args, &DIFF),
        "sed" => sed_print_only(&args),
        "find" => find_listing(&args),
        // Everything else, including `awk`, `xargs`, `env`, `git`, `gh`, `tee`,
        // shells and interpreters, is not a read-only program.
        _ => false,
    }
}

/// `/dev/tcp` and friends are redirect targets in a shell, not files.
fn not_a_file(arg: &str) -> bool {
    ["/dev/tcp", "/dev/udp", "/dev/fd", "/proc/"]
        .iter()
        .any(|p| arg.contains(p))
}

/// The words that are not flags (a flag's value counts: an over-count only makes
/// the rule refuse more).
fn operands(args: &[&str]) -> usize {
    args.iter()
        .filter(|a| !a.starts_with('-') || **a == "-")
        .count()
}

/// Is `arg` the value of a short flag before it (`date -d tomorrow`)? Only
/// `-d` / `-r` / `-v` take one.
fn is_flag_value(args: &[&str], arg: &str) -> bool {
    args.windows(2)
        .any(|w| w[1] == arg && matches!(w[0], "-d" | "-r" | "-v"))
}

const TYPE: Flags = flags("atpPf");
const WHICH: Flags = flags("as");
const WHEREIS: Flags = flags("bmsu");
const HEAD: Flags = Flags {
    short: "qv",
    short_value: "nc",
    long: &[],
    long_value: &[],
    digits: true,
};
const TAIL: Flags = HEAD;
const WC: Flags = flags("lwcmL");
const CUT: Flags = Flags {
    short: "sn",
    short_value: "bcfd",
    long: &["complement"],
    long_value: &[],
    digits: false,
};
/// `tr` takes no file argument: it reads stdin.
const TR: Flags = flags("dscC");
const NL: Flags = Flags {
    short: "p",
    short_value: "bdfhilnsvw",
    long: &[],
    long_value: &[],
    digits: false,
};
const CAT: Flags = flags("nbsAEvT");
const STAT: Flags = Flags {
    short: "Lt",
    short_value: "cf",
    long: &[],
    long_value: &[],
    digits: false,
};
const FILE: Flags = flags("bihLN");
const READLINK: Flags = flags("femnqsvz");
const REALPATH: Flags = flags("emsqLP");
const BASENAME: Flags = Flags {
    short: "az",
    short_value: "s",
    long: &[],
    long_value: &[],
    digits: false,
};
const DIRNAME: Flags = flags("z");
const PWD: Flags = flags("LP");
const DATE: Flags = Flags {
    short: "uRIj",
    short_value: "dvr",
    long: &[],
    long_value: &[],
    digits: false,
};
const DIFF: Flags = Flags {
    short: "uqrNiwbBasycE",
    short_value: "U",
    long: &[],
    long_value: &[],
    digits: false,
};

/// Short flags without a value, no long flags.
const fn flags(short: &'static str) -> Flags {
    Flags {
        short,
        short_value: "",
        long: &[],
        long_value: &[],
        digits: false,
    }
}

/// `sed -n '<address>p'` and nothing else: no `e`, `w`, `W`, `r`, `s///e`, `s///w`,
/// no `-i`, `-e`, `-f`, `-s` and no `--` option.
fn sed_print_only(args: &[&str]) -> bool {
    static SCRIPT: OnceLock<Regex> = OnceLock::new();
    let script = SCRIPT.get_or_init(|| {
        let addr = r"(?:[0-9]+|\$|/[^/\\\n]*/)";
        Regex::new(&format!(r"^(?:{addr}(?:,{addr})?)?[pP]$")).unwrap()
    });
    let mut quiet = false;
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        let Some(letters) = arg.strip_prefix('-').filter(|l| !l.is_empty()) else {
            break;
        };
        if !letters.chars().all(|c| matches!(c, 'n' | 'E' | 'r')) {
            return false;
        }
        quiet |= letters.contains('n');
        i += 1;
    }
    let Some(program) = args.get(i) else {
        return false;
    };
    quiet
        && script.is_match(program)
        && args[i + 1..]
            .iter()
            .all(|a| !a.starts_with('-') || *a == "-")
}

/// `find` as a listing: starting points, then only the tests on the list. Never
/// `-exec`, `-execdir`, `-ok`, `-okdir`, `-delete`, `-fprint`, `-fls`, `-fprintf`
/// (anywhere in the arguments, even where a value would be).
fn find_listing(args: &[&str]) -> bool {
    const WITH_VALUE: &[&str] = &[
        "-name",
        "-iname",
        "-path",
        "-ipath",
        "-type",
        "-maxdepth",
        "-mindepth",
        "-size",
        "-mtime",
        "-mmin",
        "-newer",
    ];
    const ALONE: &[&str] = &["-print", "-empty"];
    if args.iter().any(|a| {
        ["-exec", "-ok", "-delete", "-fprint", "-fls", "-fprintf"]
            .iter()
            .any(|bad| a.starts_with(bad))
    }) {
        return false;
    }
    let mut i = 0;
    while args.get(i).is_some_and(|a| !a.starts_with('-')) {
        i += 1;
    }
    while let Some(arg) = args.get(i) {
        if WITH_VALUE.contains(arg) {
            if args.get(i + 1).is_none() {
                return false;
            }
            i += 2;
        } else if ALONE.contains(arg) {
            i += 1;
        } else {
            return false;
        }
    }
    true
}

// ── the note ─────────────────────────────────────────────────────────────────

/// `cat > PATH <<'DELIM'` (or `>>`, in either order) and a body up to a line that
/// is DELIM, with nothing after it. The delimiter is quoted, so the body is data
/// and cannot expand; with no other command in the text nothing can run it.
fn note_write(text: &str) -> bool {
    let Some((first, rest)) = text.split_once('\n') else {
        return false;
    };
    if !first
        .chars()
        .all(|c| plain_char(c) || " \t~'\"<>".contains(c))
    {
        return false;
    }
    let mut tokens = first.split([' ', '\t']).filter(|t| !t.is_empty());
    if tokens.next() != Some("cat") {
        return false;
    }
    let (mut path, mut delim) = (None, None);
    while let Some(token) = tokens.next() {
        if let Some(d) = token.strip_prefix("<<") {
            let d = d
                .strip_prefix('\'')
                .and_then(|d| d.strip_suffix('\''))
                .or_else(|| d.strip_prefix('"').and_then(|d| d.strip_suffix('"')));
            match d {
                Some(d) if delim.is_none() && !d.is_empty() && d.chars().all(delimiter_char) => {
                    delim = Some(d);
                }
                _ => return false,
            }
        } else if let Some(target) = token.strip_prefix(">>").or_else(|| token.strip_prefix('>')) {
            let target = if target.is_empty() {
                tokens.next().unwrap_or("")
            } else {
                target
            };
            if path.is_some() || !note_path_ok(target) {
                return false;
            }
            path = Some(target);
        } else {
            return false;
        }
    }
    let (Some(_), Some(delim)) = (path, delim) else {
        return false;
    };
    // The shell ends the body at the FIRST line that is the delimiter; anything
    // after it is another command.
    let mut lines = rest.split('\n');
    if !lines.any(|l| l == delim) {
        return false;
    }
    lines.all(|l| l.trim_matches([' ', '\t']).is_empty())
}

fn delimiter_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// Extensions of the files a note may be written to.
const NOTE_EXTENSIONS: &[&str] = &["md", "markdown", "txt", "rst", "adoc"];

/// Directories a note is never written under: where something runs what it finds
/// (git hooks, CI, credentials, config). `.claude` is handled by [`note_path_ok`].
const NOT_NOTE_DIRS: &[&str] = &[
    ".git",
    "hooks",
    ".github",
    ".aws",
    ".ssh",
    ".gnupg",
    ".config",
    ".nostromo",
    ".kube",
    ".docker",
    ".husky",
    ".githooks",
    ".vscode",
    ".idea",
];

/// Absolute locations nothing is written under.
const NOT_NOTE_ROOTS: &[&str] = &[
    "etc", "private", "dev", "proc", "sys", "usr", "bin", "sbin", "system", "library", "var",
    "boot", "root", "opt",
];

/// May a note be written to `path`? A plain literal (letters, digits and
/// `_ - . /`, or `~/` first), no `..`, no `~user`, a name with a note extension
/// and no dot-file, not under a directory that runs what it finds, not a
/// startup file, build file or manifest. A symlink cannot be told from here:
/// `..` and anything unusual are refused instead.
pub(crate) fn note_path_ok(path: &str) -> bool {
    let rest = path.strip_prefix("~/").unwrap_or(path);
    if rest.is_empty()
        || path.starts_with('-')
        || !rest
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-./".contains(c))
    {
        return false;
    }
    let lower = rest.to_ascii_lowercase();
    let components: Vec<&str> = lower.split('/').filter(|c| !c.is_empty()).collect();
    let Some((name, dirs)) = components.split_last() else {
        return false;
    };
    if components.contains(&"..") {
        return false;
    }
    if path.starts_with('/')
        && components
            .first()
            .is_some_and(|c| NOT_NOTE_ROOTS.contains(c))
    {
        return false;
    }
    if dirs.iter().any(|d| NOT_NOTE_DIRS.contains(d)) {
        return false;
    }
    // `.claude`: the home directory's holds the agent's own settings, hooks and
    // commands. A repository's holds notes (`.claude/features/…`) beside the agent's
    // settings: only the note directories are open.
    if let Some(at) = dirs.iter().position(|d| *d == ".claude") {
        let home = (path.starts_with("~/") && at == 0)
            || (path.starts_with('/')
                && matches!(dirs.first(), Some(&("users" | "home")))
                && at == 2);
        let notes = [
            "bugs", "features", "ideas", "notes", "todos", "wip", "plans",
        ];
        if home || !dirs.get(at + 1).is_some_and(|d| notes.contains(d)) {
            return false;
        }
    }
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && !name.starts_with('.')
        && NOTE_EXTENSIONS.contains(&ext)
        && !matches!(*name, "package.json" | "makefile")
}

#[cfg(test)]
mod tests {
    use super::is_allowed_mention;

    #[test]
    fn a_control_character_inside_quotes_is_refused_here_not_only_by_the_lexer() {
        // Unquoted, the lexer refuses them; quoted, only the up-front check does.
        for c in ['\r', '\u{0b}', '\u{0c}', '\0', '\u{1b}', '\u{7f}'] {
            let text = format!("echo 'ecs_connect {c} x' | nl");
            assert!(!is_allowed_mention(&text), "{text:?}");
        }
        assert!(is_allowed_mention("echo 'ecs_connect \t x' | nl"));
    }

    #[test]
    fn a_look_alike_character_is_refused_here_not_only_by_the_caller() {
        for c in ['\u{ff1b}', '\u{ff5c}', '\u{200b}', '\u{202e}', '\u{2028}'] {
            let text = format!("echo 'ecs_connect {c} x' | nl");
            assert!(!is_allowed_mention(&text), "{text:?}");
        }
    }

    #[test]
    fn the_pipe_checks_are_belt_and_braces() {
        // `||` and `|&` are refused by the empty-stage and redirect-word checks as well as
        // by the explicit one; all three must agree.
        for text in [
            "echo a || nl",
            "echo a |& nl",
            "echo a | | nl",
            "| nl",
            "echo a |",
        ] {
            assert!(!is_allowed_mention(text), "{text:?}");
        }
    }
}
