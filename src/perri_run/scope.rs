//! Where a Perri run may read and write: the paths of the run policy
//! ([`super::policy`]).
//!
//! The run reads three places: its scratch directory, its own transcript
//! directory (`~/.claude/projects/<the scratch directory, spelled>`) and the
//! review rules (`~/.claude/layers/<layer>/knowledge/review/`). It writes (git
//! checkouts) in the scratch directory only.
//!
//! Every path is judged twice: as written (no `..`, under one of the places),
//! then as the file system resolves it, so a symlink inside a place that leads
//! out of it is refused. A place may itself be reached through a link (the
//! operator's own `~/.claude/layers/<layer>`). A path that does not exist yet is
//! judged by its nearest existing ancestor; a dangling link, a loop or anything
//! else that cannot be resolved is refused.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

use crate::data::work::picks::transcript_dir_for;

/// The most directory entries the globs of one word may walk before it is refused.
const MAX_GLOB_ENTRIES: usize = 50_000;

/// One word of a Bash command, as a path.
#[derive(Debug, Clone, Copy)]
pub(super) struct Operand<'a> {
    /// The text the program gets (before any `~` or glob expansion).
    pub text: &'a str,
    /// It has an unquoted glob character: the shell may turn it into any number
    /// of words.
    pub globbed: bool,
    /// The shell expands its leading `~`.
    pub home: bool,
}

/// The places of one run.
#[derive(Debug, Clone, Copy)]
pub(super) struct Scope<'a> {
    pub scratch: &'a Path,
    pub home: Option<&'a Path>,
}

impl Scope<'_> {
    /// May a read tool read `path` (a file, a directory to search, a pattern)?
    /// A relative path is read from the scratch directory.
    pub fn tool_may_read(&self, path: &str) -> bool {
        if path.is_empty() || !untrimmed_free(path) {
            return false;
        }
        self.expand_home(path)
            .is_some_and(|p| plain_path(&p) && self.may_read(&self.scratch.join(p)))
    }

    /// May a Bash command read the word `operand`, from any of the directories
    /// `bases` it could be running in? Every file its globs could expand to counts.
    pub fn operand_may_be_read(&self, operand: &Operand, bases: &[PathBuf]) -> bool {
        // Standard input, and the empty file.
        if matches!(operand.text, "-" | "/dev/null") {
            return true;
        }
        self.operand_paths(operand, bases).is_some_and(|paths| {
            paths.iter().all(|path| {
                self.may_read(path) && (!operand.globbed || self.matches_may_be_read(path))
            })
        })
    }

    /// Where `operand` is a directory, may each of its entries be read too?
    pub fn entries_may_be_read(&self, operand: &Operand, bases: &[PathBuf]) -> bool {
        self.operand_paths(operand, bases)
            .into_iter()
            .flatten()
            .filter(|path| path.is_dir())
            .all(|dir| self.matches_may_be_read(&dir.join("*")))
    }

    /// Is `path` (a directory to work in, a checkout to write) inside the scratch
    /// directory from every one of `bases`? A `~` path never is.
    pub fn inside_scratch(&self, path: &str, bases: &[PathBuf]) -> bool {
        // `~` is a home directory, `-` a flag, `+N` / `-N` a zsh directory-stack
        // entry and `=cmd` a zsh path expansion. A glob character could expand to
        // `..` (`./.[.]`), so none is allowed anywhere (quoted or not).
        if path.is_empty()
            || path.starts_with(['~', '-', '+', '='])
            || path.contains(['*', '?', '[', ']'])
            || climbs(Path::new(path))
        {
            return false;
        }
        bases.iter().all(|base| {
            let path = base.join(path);
            self.in_scratch(&path) && leads_inside(&path, self.scratch)
        })
    }

    /// The absolute paths a Bash word names, or `None` when it cannot be told
    /// or climbs.
    fn operand_paths(&self, operand: &Operand, bases: &[PathBuf]) -> Option<Vec<PathBuf>> {
        let text = operand.text;
        // `~user`, `~+` and a quoted `~`; `=cmd` is a program's path to zsh.
        if text.starts_with('=') || (text.starts_with('~') && !operand.home) {
            return None;
        }
        let path = self.expand_home(text)?;
        // A literal word is exactly the path the program opens. What a glob
        // could become is judged more strictly (`**` recurses in zsh).
        let ok = if operand.globbed {
            plain_path(&path) && !path.components().any(|c| c.as_os_str() == "**")
        } else {
            !climbs(&path)
        };
        ok.then(|| bases.iter().map(|base| base.join(&path)).collect())
    }

    /// `path` with a leading `~/` replaced by the home directory; `None` for any
    /// other `~` form (another user's home, the shell's directories).
    fn expand_home(&self, path: &str) -> Option<PathBuf> {
        match path.strip_prefix('~') {
            None => Some(PathBuf::from(path)),
            Some(rest) if rest.is_empty() || rest.starts_with('/') => {
                Some(self.home?.join(rest.trim_start_matches('/')))
            }
            Some(_) => None,
        }
    }

    /// Is the absolute, climb-free `path` in a readable place, as written and as
    /// resolved?
    fn may_read(&self, path: &Path) -> bool {
        self.place_of(path)
            .is_some_and(|place| leads_inside(path, &place))
    }

    /// The readable place `path` is in, as written.
    fn place_of(&self, path: &Path) -> Option<PathBuf> {
        if self.in_scratch(path) {
            return Some(self.scratch.to_path_buf());
        }
        let home = self.home?;
        if self.scratch.is_absolute() {
            let transcripts =
                transcript_dir_for(&home.join(".claude").join("projects"), self.scratch);
            if path.starts_with(&transcripts) {
                return Some(transcripts);
            }
        }
        review_rules_of(path, home)
    }

    fn in_scratch(&self, path: &Path) -> bool {
        self.scratch.is_absolute() && path.starts_with(self.scratch)
    }

    /// May every existing file the glob `pattern` could expand to be read?
    fn matches_may_be_read(&self, pattern: &Path) -> bool {
        glob_candidates(pattern).is_some_and(|found| found.iter().all(|p| self.may_read(p)))
    }
}

/// The review rules directory (`<home>/.claude/layers/<layer>/knowledge/review`)
/// `path` is, or is below.
pub(super) fn review_rules_of(path: &Path, home: &Path) -> Option<PathBuf> {
    let layers = home.join(".claude").join("layers");
    let mut parts = path.strip_prefix(&layers).ok()?.components();
    match (parts.next()?, parts.next()?, parts.next()?) {
        (Component::Normal(layer), Component::Normal(k), Component::Normal(r))
            if k == "knowledge" && r == "review" =>
        {
            Some(layers.join(layer).join(k).join(r))
        }
        _ => None,
    }
}

/// Does `path` still lead inside `place` once symlinks are resolved?
fn leads_inside(path: &Path, place: &Path) -> bool {
    match (resolve(path), resolve(place)) {
        (Some(path), Some(place)) => path.starts_with(place),
        _ => false,
    }
}

/// The real path of the climb-free `path`: its nearest existing ancestor with
/// every symlink resolved, then the components that do not exist yet. `None`
/// when a component exists and cannot be resolved (a dangling link, a loop, a
/// file used as a directory, a directory that cannot be searched).
fn resolve(path: &Path) -> Option<PathBuf> {
    // Without a trailing slash, which would make `symlink_metadata` follow a link.
    let path: PathBuf = path.components().collect();
    let mut missing: Vec<&OsStr> = Vec::new();
    for ancestor in path.ancestors() {
        match std::fs::canonicalize(ancestor) {
            Ok(real) => {
                return Some(missing.iter().rev().fold(real, |p, name| p.join(name)));
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    && std::fs::symlink_metadata(ancestor).is_err() =>
            {
                missing.push(ancestor.file_name()?);
            }
            Err(_) => return None,
        }
    }
    None
}

/// Every existing path the glob `pattern` (`*` and `?` only) could expand to,
/// and perhaps more: a component matches each entry that starts with the text
/// before its first wildcard, hidden ones too. `None` when there are too many
/// entries to tell.
fn glob_candidates(pattern: &Path) -> Option<Vec<PathBuf>> {
    let mut found = vec![PathBuf::new()];
    let mut walked = 0;
    for component in pattern.components() {
        let name = component.as_os_str();
        let text = name.to_str()?;
        let Some(wildcard) = text.find(['*', '?']) else {
            found.iter_mut().for_each(|p| p.push(name));
            continue;
        };
        let mut next = Vec::new();
        for entry in found
            .iter()
            .filter_map(|d| std::fs::read_dir(d).ok())
            .flatten()
        {
            walked += 1;
            if walked > MAX_GLOB_ENTRIES {
                return None;
            }
            let entry = entry.ok()?;
            let starts = entry
                .file_name()
                .as_encoded_bytes()
                .starts_with(&text.as_bytes()[..wildcard]);
            if starts {
                next.push(entry.path());
            }
        }
        found = next;
    }
    found.retain(|p| std::fs::symlink_metadata(p).is_ok());
    Some(found)
}

/// Has a `..` component.
fn climbs(path: &Path) -> bool {
    path.components().any(|c| matches!(c, Component::ParentDir))
}

/// A pattern or path that names nothing above where it is read: not
/// absolute, not `~`, no `..`, nothing a glob could turn into `..`.
pub(super) fn relative_pattern(pattern: &str) -> bool {
    untrimmed_free(pattern) && !pattern.starts_with(['/', '~']) && plain_path(Path::new(pattern))
}

/// No surrounding whitespace and no control or invisible format character:
/// what is checked is what the CLI opens, whether or not it trims
/// (` /etc/passwd` is relative here, absolute once trimmed; JavaScript's
/// `trim` also strips U+FEFF, which Rust's does not).
pub(super) fn untrimmed_free(path: &str) -> bool {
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
pub(super) fn plain_path(path: &Path) -> bool {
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
