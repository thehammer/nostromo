//! Conflict-safe writes to node files.
//!
//! Every write names the SHA-256 of the bytes the caller last read. If the
//! file on disk no longer hashes to that, nothing is touched and the caller
//! gets [`WriteError::Conflict`]. Writes go to a temp file in the same
//! directory and are renamed into place, so a crash leaves the old bytes.
//!
//! Most PRD files have no git history; a byte-level mistake here is
//! unrecoverable, so the body (everything after the closing `---`) is never
//! rewritten, only copied.

use super::editor::{FrontMatterText, YamlOut};
use super::validate::{split, Split};
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Lower-case hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// What a single-file write did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteOutcome {
    /// The edit changed nothing; the file was not touched.
    Unchanged,
    Written {
        before_sha256: String,
        after_sha256: String,
    },
}

/// Why a write did not happen.
#[derive(Debug)]
pub enum WriteError {
    /// The file changed since it was read.
    Conflict {
        path: PathBuf,
    },
    /// A file to create already exists.
    Exists {
        path: PathBuf,
    },
    NoFrontMatter {
        path: PathBuf,
    },
    Unclosed {
        path: PathBuf,
    },
    Io {
        path: PathBuf,
        source: io::Error,
    },
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WriteError::Conflict { path } => {
                write!(f, "{} changed since it was read", path.display())
            }
            WriteError::Exists { path } => write!(f, "{} already exists", path.display()),
            WriteError::NoFrontMatter { path } => {
                write!(f, "{} has no front matter", path.display())
            }
            WriteError::Unclosed { path } => {
                write!(f, "{} has an unclosed front matter block", path.display())
            }
            WriteError::Io { path, source } => write!(f, "{}: {source}", path.display()),
        }
    }
}

impl std::error::Error for WriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            WriteError::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

fn io_err(path: &Path) -> impl FnOnce(io::Error) -> WriteError + '_ {
    move |source| WriteError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Edit one file's front matter. Everything outside the edited entries, and
/// the whole body, stays byte for byte.
pub fn rewrite_front_matter(
    path: &Path,
    read_sha256: &str,
    edit: impl FnOnce(&mut FrontMatterText),
) -> Result<WriteOutcome, WriteError> {
    let original = fs::read(path).map_err(io_err(path))?;
    check_hash(path, &original, read_sha256)?;
    let updated = edited_bytes(path, &original, |t| {
        edit(t);
    })?;
    commit(path, &original, updated)
}

/// Create a new node file: `---`, the front matter, `---`, the body. Parent
/// directories are created. An existing file is [`WriteError::Exists`].
pub fn create_node_file(path: &Path, front_matter: &str, body: &str) -> Result<(), WriteError> {
    let bytes = format!("---\n{front_matter}---\n{body}");
    create_file(path, bytes.as_bytes())
}

/// Put a new front matter block in front of a file that has none, leaving
/// the original bytes untouched after it.
pub fn prepend_front_matter(
    path: &Path,
    read_sha256: &str,
    block: &str,
) -> Result<WriteOutcome, WriteError> {
    let original = fs::read(path).map_err(io_err(path))?;
    check_hash(path, &original, read_sha256)?;
    let updated = prepended_bytes(&original, block);
    commit(path, &original, updated)
}

/// One key change inside an [`FileOp::Edit`].
#[derive(Debug, Clone, PartialEq)]
pub enum KeyEdit {
    Set(String, YamlOut),
    Remove(String),
}

/// One file's part of a [`Changeset`].
#[derive(Debug, Clone, PartialEq)]
pub enum FileOp {
    Create {
        path: PathBuf,
        bytes: Vec<u8>,
    },
    Edit {
        path: PathBuf,
        read_sha256: String,
        edits: Vec<KeyEdit>,
    },
    Prepend {
        path: PathBuf,
        read_sha256: String,
        block: String,
    },
}

impl FileOp {
    fn path(&self) -> &Path {
        match self {
            FileOp::Create { path, .. }
            | FileOp::Edit { path, .. }
            | FileOp::Prepend { path, .. } => path,
        }
    }
}

/// Several file writes that succeed or fail together.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Changeset {
    pub ops: Vec<FileOp>,
}

/// What one op of an applied changeset did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    pub path: PathBuf,
    /// `None` for a created file.
    pub before_sha256: Option<String>,
    pub after_sha256: String,
}

/// Apply every op or none: verify all hashes and absences first, build all
/// bytes in memory, write all temp files, then rename them in order. If a
/// rename fails, files already replaced are put back and created files are
/// removed.
pub fn apply_changeset(cs: &Changeset) -> Result<Vec<Applied>, WriteError> {
    apply_changeset_with_rename(cs, &mut |from, to| fs::rename(from, to))
}

/// [`apply_changeset`] with the rename step injectable, so tests can make one
/// fail. `rename(tmp, dest)` is called once per file that changes, in order.
pub fn apply_changeset_with_rename(
    cs: &Changeset,
    rename: &mut dyn FnMut(&Path, &Path) -> io::Result<()>,
) -> Result<Vec<Applied>, WriteError> {
    let plan = plan_changeset(cs)?;

    // Write every temp file before touching any destination.
    let mut temps: Vec<Option<PathBuf>> = Vec::new();
    for step in &plan {
        if step.original.as_deref() == Some(step.new_bytes.as_slice()) {
            temps.push(None);
            continue;
        }
        match write_temp(&step.path, &step.new_bytes) {
            Ok(t) => temps.push(Some(t)),
            Err(e) => {
                remove_temps(&temps);
                return Err(e);
            }
        }
    }

    for (i, step) in plan.iter().enumerate() {
        let Some(tmp) = &temps[i] else { continue };
        if let Err(source) = rename(tmp, &step.path) {
            let err = WriteError::Io {
                path: step.path.clone(),
                source,
            };
            roll_back(&plan[..i]);
            remove_temps(&temps[i..]);
            return Err(err);
        }
    }

    Ok(plan
        .iter()
        .map(|s| Applied {
            path: s.path.clone(),
            before_sha256: s.original.as_deref().map(sha256_hex),
            after_sha256: sha256_hex(&s.new_bytes),
        })
        .collect())
}

struct Step {
    path: PathBuf,
    /// `None` for a created file.
    original: Option<Vec<u8>>,
    new_bytes: Vec<u8>,
}

/// Verify everything and compute every new byte string, writing nothing.
fn plan_changeset(cs: &Changeset) -> Result<Vec<Step>, WriteError> {
    for (i, op) in cs.ops.iter().enumerate() {
        if cs.ops[..i].iter().any(|o| o.path() == op.path()) {
            return Err(WriteError::Conflict {
                path: op.path().to_path_buf(),
            });
        }
    }
    let mut plan = Vec::new();
    for op in &cs.ops {
        match op {
            FileOp::Create { path, bytes } => {
                if path.exists() {
                    return Err(WriteError::Exists { path: path.clone() });
                }
                plan.push(Step {
                    path: path.clone(),
                    original: None,
                    new_bytes: bytes.clone(),
                });
            }
            FileOp::Edit {
                path,
                read_sha256,
                edits,
            } => {
                let original = fs::read(path).map_err(io_err(path))?;
                check_hash(path, &original, read_sha256)?;
                let new_bytes = edited_bytes(path, &original, |t| {
                    for e in edits {
                        match e {
                            KeyEdit::Set(k, v) => t.set(k, v),
                            KeyEdit::Remove(k) => t.remove(k),
                        }
                    }
                })?;
                plan.push(Step {
                    path: path.clone(),
                    original: Some(original),
                    new_bytes,
                });
            }
            FileOp::Prepend {
                path,
                read_sha256,
                block,
            } => {
                let original = fs::read(path).map_err(io_err(path))?;
                check_hash(path, &original, read_sha256)?;
                let new_bytes = prepended_bytes(&original, block);
                plan.push(Step {
                    path: path.clone(),
                    original: Some(original),
                    new_bytes,
                });
            }
        }
    }
    Ok(plan)
}

/// Put back files already replaced, and remove files already created.
fn roll_back(done: &[Step]) {
    for step in done.iter().rev() {
        if step.original.as_deref() == Some(step.new_bytes.as_slice()) {
            continue;
        }
        match &step.original {
            Some(original) => {
                if let Ok(tmp) = write_temp(&step.path, original) {
                    if fs::rename(&tmp, &step.path).is_err() {
                        let _ = fs::remove_file(&tmp);
                    }
                }
            }
            None => {
                let _ = fs::remove_file(&step.path);
            }
        }
    }
}

fn remove_temps(temps: &[Option<PathBuf>]) {
    for t in temps.iter().flatten() {
        let _ = fs::remove_file(t);
    }
}

fn check_hash(path: &Path, bytes: &[u8], expected: &str) -> Result<(), WriteError> {
    if sha256_hex(bytes) == expected {
        Ok(())
    } else {
        Err(WriteError::Conflict {
            path: path.to_path_buf(),
        })
    }
}

fn edited_bytes(
    path: &Path,
    original: &[u8],
    edit: impl FnOnce(&mut FrontMatterText),
) -> Result<Vec<u8>, WriteError> {
    let (fm_start, fm_end) = match split(original) {
        Split::Block {
            fm_start, fm_end, ..
        } => (fm_start, fm_end),
        Split::NoFrontMatter => {
            return Err(WriteError::NoFrontMatter {
                path: path.to_path_buf(),
            })
        }
        Split::Unclosed => {
            return Err(WriteError::Unclosed {
                path: path.to_path_buf(),
            })
        }
    };
    let yaml = std::str::from_utf8(&original[fm_start..fm_end]).map_err(|e| WriteError::Io {
        path: path.to_path_buf(),
        source: io::Error::new(io::ErrorKind::InvalidData, e),
    })?;
    let mut text = FrontMatterText::new(yaml);
    edit(&mut text);
    let rendered = text.render();
    let mut out = Vec::with_capacity(original.len() + rendered.len());
    out.extend_from_slice(&original[..fm_start]);
    out.extend_from_slice(rendered.as_bytes());
    out.extend_from_slice(&original[fm_end..]);
    Ok(out)
}

fn prepended_bytes(original: &[u8], block: &str) -> Vec<u8> {
    let mut out = format!("---\n{block}---\n").into_bytes();
    out.extend_from_slice(original);
    out
}

fn commit(path: &Path, original: &[u8], updated: Vec<u8>) -> Result<WriteOutcome, WriteError> {
    if updated == original {
        return Ok(WriteOutcome::Unchanged);
    }
    let tmp = write_temp(path, &updated)?;
    if let Err(source) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(WriteError::Io {
            path: path.to_path_buf(),
            source,
        });
    }
    Ok(WriteOutcome::Written {
        before_sha256: sha256_hex(original),
        after_sha256: sha256_hex(&updated),
    })
}

fn create_file(path: &Path, bytes: &[u8]) -> Result<(), WriteError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(io_err(path))?;
    }
    let mut file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            return Err(WriteError::Exists {
                path: path.to_path_buf(),
            })
        }
        Err(e) => return Err(io_err(path)(e)),
    };
    let result = file.write_all(bytes).and_then(|()| file.sync_all());
    if let Err(e) = result {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(io_err(path)(e));
    }
    Ok(())
}

/// Write `bytes` to `.<name>.lambert-tmp-<uuid>` beside `dest`, copying the
/// permissions of `dest` when it exists, and sync it. Returns the temp path.
fn write_temp(dest: &Path, bytes: &[u8]) -> Result<PathBuf, WriteError> {
    let dir = dest.parent().filter(|p| !p.as_os_str().is_empty());
    if let Some(dir) = dir {
        fs::create_dir_all(dir).map_err(io_err(dest))?;
    }
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp_name = format!(".{name}.lambert-tmp-{}", uuid::Uuid::new_v4());
    let tmp = match dir {
        Some(d) => d.join(tmp_name),
        None => PathBuf::from(tmp_name),
    };
    let result = (|| {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(bytes)?;
        if let Ok(meta) = fs::metadata(dest) {
            fs::set_permissions(&tmp, meta.permissions())?;
        }
        f.sync_all()
    })();
    match result {
        Ok(()) => Ok(tmp),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(io_err(dest)(e))
        }
    }
}
