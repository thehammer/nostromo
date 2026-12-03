//! What an offered command and its note may say.
//!
//! The command is shown whole on a card and runs on a person's one click, so it
//! is held to what a person can read and judge: printable text, no secrets, no
//! production shell. The rules are staging's ([`crate::terminal::staging::text`]),
//! applied line by line and to the text as a shell reads it (line continuations
//! joined), with two differences: indentation (at most four leading
//! spaces per line) is allowed and a command may have several lines.

use crate::data::work::is_invisible;
use crate::terminal::staging::text::{clean_note, hazard_code, validate_line_in, StagingTextCode};

/// The most lines an offered command may have.
pub const MAX_LINES: usize = 40;
/// The most characters an offered command may have, line breaks included.
pub const MAX_CHARS: usize = 4_000;
/// The most leading spaces a line may have (and the longest run of spaces).
pub const MAX_INDENT: usize = 4;

/// Why an offer was refused. Nothing was stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfferTextCode {
    /// Empty, a control or invisible character, a line break but `\n`, a leading
    /// or trailing blank line, whitespace that hides text, markup that imitates
    /// Nostromo's own.
    InvalidText,
    /// More than 40 lines or 4,000 characters (a note: 120).
    TooLong,
    LooksLikeSecret,
    RemoteShellCommand,
    TypesIntoAnotherTerminal,
}

impl OfferTextCode {
    /// The code the agent is told.
    pub fn code(self) -> &'static str {
        match self {
            Self::InvalidText => "invalid_text",
            Self::TooLong => "too_long",
            Self::LooksLikeSecret => "looks_like_secret",
            Self::RemoteShellCommand => "remote_shell_command",
            Self::TypesIntoAnotherTerminal => "types_into_another_terminal",
        }
    }

    /// What the agent should do about it.
    pub fn detail(self) -> &'static str {
        match self {
            Self::InvalidText => {
                "a command is non-empty printable text of lines joined by \\n: no tab, \\r, other control or invisible character, no blank first or last line, no trailing space, no space but U+0020, at most 4 leading spaces on a line and no run of more than 4 spaces; a note is one line"
            }
            Self::TooLong => "a command is at most 40 lines and 4000 characters; a note at most 120",
            Self::LooksLikeSecret => {
                "it contains something that looks like a secret or personal data; never offer it"
            }
            Self::RemoteShellCommand => {
                "never offer a remote or production shell; ask with nostromo.request_remote_shell instead"
            }
            Self::TypesIntoAnotherTerminal => "an offer never types into another pane",
        }
    }
}

impl From<StagingTextCode> for OfferTextCode {
    fn from(code: StagingTextCode) -> Self {
        match code {
            StagingTextCode::EntryTooLong | StagingTextCode::NoteTooLong => Self::TooLong,
            StagingTextCode::LooksLikeSecret => Self::LooksLikeSecret,
            StagingTextCode::RemoteShellCommand => Self::RemoteShellCommand,
            StagingTextCode::TypesIntoAnotherTerminal => Self::TypesIntoAnotherTerminal,
            // History expansion is never asked for here (a run is a fresh shell).
            StagingTextCode::InvalidText | StagingTextCode::HistoryExpansion => Self::InvalidText,
        }
    }
}

/// May `command` (and `note`) be offered? The first failing rule wins.
pub fn validate_offer(command: &str, note: Option<&str>) -> Result<(), OfferTextCode> {
    validate_command(command)?;
    if let Some(note) = note {
        validate_note(note)?;
    }
    Ok(())
}

fn validate_command(text: &str) -> Result<(), OfferTextCode> {
    use OfferTextCode as Code;
    if text.trim().is_empty() {
        return Err(Code::InvalidText);
    }
    // Nothing a person cannot see, and no line break but `\n`, whatever the
    // size: junk is `invalid_text`, never `too_long`.
    if text
        .chars()
        .any(|c| c != '\n' && (c.is_control() || is_invisible(c)))
    {
        return Err(Code::InvalidText);
    }
    if text.lines().count() > MAX_LINES || text.chars().count() > MAX_CHARS {
        return Err(Code::TooLong);
    }
    let lines: Vec<&str> = text.split('\n').collect();
    if lines.first().is_some_and(|l| l.is_empty()) || lines.last().is_some_and(|l| l.is_empty()) {
        return Err(Code::InvalidText);
    }
    // Per line: staging's rules on the line without its indentation. A blank
    // line must be empty (trailing whitespace hides nothing it can hide here).
    for line in &lines {
        if line.is_empty() {
            continue;
        }
        let body = line.trim_start_matches(' ');
        if line.len() - body.len() > MAX_INDENT {
            return Err(Code::InvalidText);
        }
        // The whole text is bounded above; a line is bounded by that.
        validate_line_in(body, false, MAX_CHARS).map_err(Code::from)?;
    }
    // What the text does, on the whole text and on each line, as written and as
    // a shell reads it: a backslash-newline is no break at all to a shell, so
    // `tmux \<newline>send-keys` is one command. A rule that only saw the lines
    // could be split around.
    for view in shell_views(text) {
        let whole = std::iter::once(view.as_str());
        for part in whole.chain(view.split('\n')) {
            if let Some(code) = hazard_code(part) {
                return Err(code.into());
            }
        }
    }
    Ok(())
}

/// The text as written and with every backslash-newline joined, once to a single
/// space (runs of spaces collapsed, so extra indentation cannot hide a word
/// boundary) and once to nothing (`send-\<newline>keys`).
fn shell_views(text: &str) -> Vec<String> {
    const CONTINUATION: &str = "\\\n";
    if !text.contains(CONTINUATION) {
        return vec![text.to_owned()];
    }
    let spaced = text.replace(CONTINUATION, " ");
    let mut collapsed = String::with_capacity(spaced.len());
    for c in spaced.chars() {
        if !(c == ' ' && collapsed.ends_with(' ')) {
            collapsed.push(c);
        }
    }
    vec![text.to_owned(), collapsed, text.replace(CONTINUATION, "")]
}

/// A note is shown as written, so it must be what staging would keep: one line
/// (no `\n`), nothing invisible, no doubled or edge whitespace.
fn validate_note(note: &str) -> Result<(), OfferTextCode> {
    match clean_note(note) {
        Err(code) => Err(code.into()),
        Ok(None) if note.is_empty() => Ok(()),
        Ok(None) => Err(OfferTextCode::InvalidText),
        Ok(Some(cleaned)) if cleaned == note => Ok(()),
        Ok(Some(_)) => Err(OfferTextCode::InvalidText),
    }
}
