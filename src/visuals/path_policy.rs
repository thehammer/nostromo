//! Which file may be shown. The file is opened once, and everything is judged
//! on the open descriptor: its `fstat`, and the real path the kernel reports
//! for it. The path string is never trusted after the `open`, and the caller
//! never opens it again (so replacing the file afterwards changes nothing).
//!
//! No refusal here names the file or its path.

use std::fs::File;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

use super::{
    Refusal, MAX_SOURCE_BYTES, NOT_A_FILE, NOT_A_PATH, NOT_FOUND, PATH_NOT_ALLOWED, PROTECTED_FILE,
    SOURCE_TOO_LARGE, UNREADABLE, UNSUPPORTED_TYPE,
};

/// What the path is judged against. Roots are canonicalised at check time.
#[derive(Debug, Clone, Default)]
pub struct PathContext {
    /// The session's working directory (the worktree, or a pathless focus's folder).
    pub cwd: Option<PathBuf>,
    /// The focus's `project_path`.
    pub project_path: Option<PathBuf>,
    /// Temporary folders a picture may come from.
    pub temp_roots: Vec<PathBuf>,
    /// The user's home: nothing under a dot-directory in it, whichever root matched.
    pub home: Option<PathBuf>,
    /// The resolved PHI repository list.
    pub phi_repos: Vec<String>,
    /// The folder that holds every no-codebase focus's private folder. A root that is a
    /// direct child of it is a focus's own private folder, exempt from the home dot-folder rule.
    pub spaces_root: Option<PathBuf>,
}

impl PathContext {
    /// The production context: the daemon user's temp dir, `/tmp` and `/private/tmp`.
    pub fn new(
        cwd: Option<PathBuf>,
        project_path: Option<PathBuf>,
        phi_repos: Vec<String>,
    ) -> Self {
        Self {
            cwd,
            project_path,
            temp_roots: vec![
                std::env::temp_dir(),
                PathBuf::from("/tmp"),
                PathBuf::from("/private/tmp"),
            ],
            home: dirs_next::home_dir(),
            phi_repos,
            spaces_root: crate::conversations::spaces_root(),
        }
    }
}

/// The opened source and its size. Hand `file` to the encoder as its stdin.
#[derive(Debug)]
pub struct OpenedSource {
    pub file: File,
    pub size: u64,
}

/// A string with a URL scheme (`https:`, `file:`, `data:`, ...).
pub fn has_url_scheme(s: &str) -> bool {
    let mut chars = s.chars();
    if !chars.next().is_some_and(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    for c in chars {
        match c {
            ':' => return true,
            c if c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-') => {}
            _ => return false,
        }
    }
    false
}

/// Open `raw` for showing, or refuse. The only I/O on the path string is the one `open`.
pub fn open_for_show(raw: &str, ctx: &PathContext) -> Result<OpenedSource, Refusal> {
    let raw = raw.trim();
    if raw.is_empty() || raw.contains('\0') || has_url_scheme(raw) {
        return Err(NOT_A_PATH);
    }
    let path = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        ctx.cwd.as_ref().ok_or(PATH_NOT_ALLOWED)?.join(raw)
    };

    let file = std::fs::OpenOptions::new()
        .read(true)
        // O_NONBLOCK: opening a FIFO must not wait for a writer.
        .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
        .open(&path)
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => NOT_FOUND,
            _ => UNREADABLE,
        })?;
    let meta = file.metadata().map_err(|_| UNREADABLE)?;
    if !meta.is_file() {
        return Err(NOT_A_FILE);
    }
    let size = meta.size();
    if size > MAX_SOURCE_BYTES {
        return Err(SOURCE_TOO_LARGE);
    }
    if size == 0 {
        return Err(UNSUPPORTED_TYPE);
    }

    let real = real_path_of(&file).ok_or(UNREADABLE)?;
    judge_real_path(&real, ctx)?;
    Ok(OpenedSource { file, size })
}

/// The allowed-root, hidden-folder and protected-repository rules, on the real path.
pub fn judge_real_path(real: &Path, ctx: &PathContext) -> Result<(), Refusal> {
    let home = ctx
        .home
        .as_ref()
        .and_then(|h| std::fs::canonicalize(h).ok());
    let spaces = ctx
        .spaces_root
        .as_ref()
        .and_then(|r| std::fs::canonicalize(r).ok());
    // A root that is the home, or holds it (`/` included), would allow every plain folder in
    // the home (Mail, Messages, Downloads...): it is not a root at all.
    let roots: Vec<PathBuf> = ctx
        .cwd
        .iter()
        .chain(ctx.project_path.iter())
        .chain(ctx.temp_roots.iter())
        .filter_map(|r| std::fs::canonicalize(r).ok())
        .filter(|r| match &home {
            Some(h) => !h.starts_with(r),
            // No home to compare with: a filesystem root could still hold it.
            None => r.parent().is_some(),
        })
        .collect();

    // Strictly under one root, component-wise, with nothing hidden below it.
    let Some(root) = roots.iter().find(|root| {
        real.strip_prefix(root)
            .is_ok_and(|rest| rest.components().count() > 0 && !any_component_is_hidden(rest))
    }) else {
        return Err(PATH_NOT_ALLOWED);
    };
    // The home's dot-directories are out whichever root matched, except below a focus's own
    // private folder (a direct child of the spaces root), which lives in one.
    let own_private_folder = spaces.as_ref().is_some_and(|s| root.parent() == Some(s));
    if !own_private_folder {
        if let Some(home) = &home {
            if let Ok(rest) = real.strip_prefix(home) {
                if first_component_is_hidden(rest) {
                    return Err(PATH_NOT_ALLOWED);
                }
            }
        }
    }
    if in_protected_repo(real, ctx.phi_repos.clone()) {
        return Err(PROTECTED_FILE);
    }
    Ok(())
}

fn is_hidden(c: Component<'_>) -> bool {
    matches!(c, Component::Normal(n) if n.to_string_lossy().starts_with('.'))
}

fn first_component_is_hidden(p: &Path) -> bool {
    p.components().next().is_some_and(is_hidden)
}

fn any_component_is_hidden(p: &Path) -> bool {
    p.components().any(is_hidden)
}

/// Is the file inside a git repository (or worktree) named by the PHI list?
fn in_protected_repo(real: &Path, phi_repos: Vec<String>) -> bool {
    if phi_repos.is_empty() {
        return false;
    }
    let scope = crate::ipc::uplink::PhiScope::new(phi_repos);
    // A folder named for a PHI repository is protected with or without a `.git`.
    if scope.path_is_phi(&real.to_string_lossy()) {
        return true;
    }
    let Some(repo_root) = real
        .ancestors()
        .skip(1)
        .find(|dir| dir.join(".git").exists())
    else {
        return false;
    };
    if scope.path_is_phi(&repo_root.to_string_lossy()) {
        return true;
    }
    // A worktree's `.git` file points into its main repository.
    std::fs::read_to_string(repo_root.join(".git"))
        .ok()
        .and_then(|s| s.strip_prefix("gitdir:").map(|g| g.trim().to_string()))
        .is_some_and(|gitdir| scope.path_is_phi(&gitdir))
}

/// The real path of what `file` is, from the descriptor.
fn real_path_of(file: &File) -> Option<PathBuf> {
    use std::os::fd::AsRawFd;
    let fd = file.as_raw_fd();
    #[cfg(target_os = "macos")]
    {
        use std::ffi::CStr;
        use std::os::unix::ffi::OsStrExt;
        let mut buf = [0 as libc::c_char; libc::PATH_MAX as usize];
        // SAFETY: F_GETPATH writes a NUL-terminated path of at most PATH_MAX bytes into `buf`.
        let rc = unsafe { libc::fcntl(fd, libc::F_GETPATH, buf.as_mut_ptr()) };
        if rc == -1 {
            return None;
        }
        // SAFETY: the kernel NUL-terminated the buffer.
        let c = unsafe { CStr::from_ptr(buf.as_ptr()) };
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(c.to_bytes())))
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::fs::read_link(format!("/proc/self/fd/{fd}")).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    struct Rig {
        _root: tempfile::TempDir,
        tree: PathBuf,
        elsewhere: PathBuf,
    }

    fn rig() -> Rig {
        let root = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(root.path()).unwrap();
        let tree = base.join("tree");
        let elsewhere = base.join("elsewhere");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        Rig {
            _root: root,
            tree,
            elsewhere,
        }
    }

    fn ctx(rig: &Rig) -> PathContext {
        PathContext {
            cwd: Some(rig.tree.clone()),
            project_path: None,
            temp_roots: vec![],
            home: None,
            phi_repos: vec!["admin-portal".into()],
            spaces_root: None,
        }
    }

    fn open(raw: &str, ctx: &PathContext) -> Result<OpenedSource, Refusal> {
        open_for_show(raw, ctx)
    }

    fn put(p: &Path, body: &[u8]) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }

    #[test]
    fn a_file_in_the_tree_opens_by_absolute_or_relative_path() {
        let r = rig();
        put(&r.tree.join("a/x.png"), b"abc");
        assert_eq!(
            open(r.tree.join("a/x.png").to_str().unwrap(), &ctx(&r))
                .unwrap()
                .size,
            3
        );
        assert!(open("a/x.png", &ctx(&r)).is_ok());
    }

    #[test]
    fn escapes_and_hidden_folders_are_refused() {
        let r = rig();
        put(&r.elsewhere.join("x.png"), b"abc");
        put(&r.tree.join(".git/x.png"), b"abc");
        put(&r.tree.join(".hidden/x.png"), b"abc");
        std::os::unix::fs::symlink(r.elsewhere.join("x.png"), r.tree.join("link.png")).unwrap();
        for raw in [
            r.elsewhere.join("x.png").to_str().unwrap().to_string(),
            "../elsewhere/x.png".to_string(),
            "link.png".to_string(),
            ".git/x.png".to_string(),
            ".hidden/x.png".to_string(),
        ] {
            assert_eq!(open(&raw, &ctx(&r)).unwrap_err(), PATH_NOT_ALLOWED, "{raw}");
        }
    }

    #[test]
    fn a_symlink_inside_the_tree_to_a_file_inside_is_fine() {
        let r = rig();
        put(&r.tree.join("real.png"), b"abc");
        std::os::unix::fs::symlink(r.tree.join("real.png"), r.tree.join("link.png")).unwrap();
        assert!(open("link.png", &ctx(&r)).is_ok());
    }

    #[test]
    fn home_dot_directories_are_out_even_inside_a_root() {
        let r = rig();
        put(&r.tree.join("x.png"), b"abc");
        let mut c = ctx(&r);
        // the "home" is the tree's parent, and the tree itself is a dot-directory of it
        let dot = r.tree.parent().unwrap().join(".cfg");
        put(&dot.join("x.png"), b"abc");
        c.cwd = Some(dot.clone());
        c.home = Some(r.tree.parent().unwrap().to_path_buf());
        assert_eq!(
            open(dot.join("x.png").to_str().unwrap(), &c).unwrap_err(),
            PATH_NOT_ALLOWED
        );
    }

    #[test]
    fn non_files_and_urls() {
        let r = rig();
        std::fs::create_dir_all(r.tree.join("d")).unwrap();
        assert_eq!(open("d", &ctx(&r)).unwrap_err(), NOT_A_FILE);
        let fifo = r.tree.join("f");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert_eq!(open("f", &ctx(&r)).unwrap_err(), NOT_A_FILE);
        assert_eq!(open("missing.png", &ctx(&r)).unwrap_err(), NOT_FOUND);
        for url in [
            "https://x/y.png",
            "file:///tmp/a.png",
            "data:image/png;base64,AAAA",
        ] {
            assert_eq!(open(url, &ctx(&r)).unwrap_err(), NOT_A_PATH, "{url}");
        }
        put(&r.tree.join("empty.png"), b"");
        assert_eq!(open("empty.png", &ctx(&r)).unwrap_err(), UNSUPPORTED_TYPE);
    }

    #[test]
    fn replacing_the_file_after_open_does_not_change_what_is_read() {
        let r = rig();
        put(&r.tree.join("x.png"), b"original");
        put(&r.tree.join("other.png"), b"swapped!");
        let mut opened = open("x.png", &ctx(&r)).unwrap();
        std::fs::rename(r.tree.join("other.png"), r.tree.join("x.png")).unwrap();
        let mut got = String::new();
        opened.file.read_to_string(&mut got).unwrap();
        assert_eq!(got, "original");
    }

    #[test]
    fn a_phi_named_repository_is_protected() {
        let r = rig();
        put(&r.tree.join("admin-portal/.git/HEAD"), b"ref");
        put(&r.tree.join("admin-portal/out/x.png"), b"abc");
        put(&r.tree.join("ok-repo/.git/HEAD"), b"ref");
        put(&r.tree.join("ok-repo/x.png"), b"abc");
        assert_eq!(
            open("admin-portal/out/x.png", &ctx(&r)).unwrap_err(),
            PROTECTED_FILE
        );
        assert!(open("ok-repo/x.png", &ctx(&r)).is_ok());
    }

    #[test]
    fn a_phi_named_folder_without_a_git_is_protected() {
        let r = rig();
        put(&r.tree.join("admin-portal/out/x.png"), b"abc");
        assert_eq!(
            open("admin-portal/out/x.png", &ctx(&r)).unwrap_err(),
            PROTECTED_FILE
        );
    }

    #[test]
    fn a_root_that_is_or_holds_the_home_is_no_root() {
        let r = rig();
        let home = r.tree.clone();
        put(&home.join("Library/Messages/x.png"), b"abc");
        put(&home.join("projects/x.png"), b"abc");
        let mut c = ctx(&r);
        c.home = Some(home.clone());
        for root in [
            home.clone(),
            PathBuf::from("/"),
            r.tree.parent().unwrap().into(),
        ] {
            c.cwd = Some(root);
            assert_eq!(
                open(home.join("Library/Messages/x.png").to_str().unwrap(), &c).unwrap_err(),
                PATH_NOT_ALLOWED
            );
            assert_eq!(
                open(home.join("projects/x.png").to_str().unwrap(), &c).unwrap_err(),
                PATH_NOT_ALLOWED
            );
        }
        // A root below the home still works.
        c.cwd = Some(home.join("projects"));
        assert!(open(home.join("projects/x.png").to_str().unwrap(), &c).is_ok());
    }

    #[test]
    fn an_unresolvable_home_still_drops_the_filesystem_root() {
        let r = rig();
        put(&r.tree.join("x.png"), b"abc");
        let mut c = ctx(&r);
        assert!(c.home.is_none());
        c.cwd = Some(PathBuf::from("/"));
        assert_eq!(
            open(r.tree.join("x.png").to_str().unwrap(), &c).unwrap_err(),
            PATH_NOT_ALLOWED
        );
        // A real root still works without a home.
        c.cwd = Some(r.tree.clone());
        assert!(open(r.tree.join("x.png").to_str().unwrap(), &c).is_ok());
    }

    #[test]
    fn a_focus_shows_files_from_its_own_private_folder_only() {
        let r = rig();
        let home = r.tree.clone();
        let spaces = home.join(".nostromo-spaces");
        put(&spaces.join("mine/x.png"), b"abc");
        put(&spaces.join("mine/.hidden/x.png"), b"abc");
        put(&spaces.join("other/x.png"), b"abc");
        let mut c = ctx(&r);
        c.home = Some(home);
        c.spaces_root = Some(spaces.clone());
        c.cwd = Some(spaces.join("mine"));
        assert!(open(spaces.join("mine/x.png").to_str().unwrap(), &c).is_ok());
        for p in ["mine/.hidden/x.png", "other/x.png"] {
            assert_eq!(
                open(spaces.join(p).to_str().unwrap(), &c).unwrap_err(),
                PATH_NOT_ALLOWED,
                "{p}"
            );
        }
        // Without the spaces root named, the home dot-folder rule still refuses it.
        c.spaces_root = None;
        assert_eq!(
            open(spaces.join("mine/x.png").to_str().unwrap(), &c).unwrap_err(),
            PATH_NOT_ALLOWED
        );
    }

    #[test]
    fn scheme_detection() {
        assert!(has_url_scheme("http://a"));
        assert!(has_url_scheme("data:x"));
        assert!(!has_url_scheme("/tmp/a:b.png"));
        assert!(!has_url_scheme("a/b:c.png"));
        assert!(!has_url_scheme("plain.png"));
    }
}
