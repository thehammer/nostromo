//! Who is on the other end of a Unix-socket connection, and is it the
//! Nostromo Mac app?
//!
//! The daemon socket is mode 0600, so every peer runs as the user. That still
//! includes an agent's own Bash, which must not be able to answer the agent's
//! own decision. So a Unix connection is the operator app
//! ([`PeerTrust::OperatorApp`]) only when **both** hold:
//!
//! - its `Hello` claimed `client_kind = "mac_app"`, and
//! - the **running code** behind the socket is the pinned, installed app. The
//!   kernel's audit token for the peer (`LOCAL_PEERTOKEN`) names the process
//!   image; the Security framework looks the code up **by that token** (never
//!   by pid or path), checks it against the requirement
//!   `identifier "<id>" and (cdhash H"<a>" or …)` built from the pin file
//!   `make mac-install` writes ([`OperatorPin`]), and reads the kernel's status
//!   flags for it: it must be valid and run under the hardened runtime, the
//!   kernel must be **enforcing** that runtime (`CS_HARD`, `CS_KILL` and
//!   `CS_ENFORCEMENT`; absent when SIP is disabled), and it must be neither
//!   debuggable (`get-task-allow`) nor being debugged, **and**
//! - that code **is the installed app**: the peer's running image is the file at
//!   [`INSTALLED_APP_EXE`] (or the daemon's own `NOSTROMO_OPERATOR_APP_PATH`).
//!   The pin file is user-writable, so a cdhash in it proves nothing about
//!   *which* binary is meant: without this, a same-uid process could compile
//!   any client, sign it with the app's identifier, write its cdhash into the
//!   pin and be "the app". With it, that process must also *be* the installed
//!   binary ([`UnverifiedReason::WrongPath`] otherwise). It is decided on
//!   kernel-reported facts only, read once per inspection, never by resolving a
//!   name the peer controls: the raw `proc_pidpath` of the image must equal the
//!   kernel's spelling of the installed app's path (`F_GETPATH` of the open
//!   installed file), **and** the device and inode of the file the kernel
//!   mapped as the image (its region table) must equal those of the installed
//!   file. (Canonicalising the peer's path is exactly what a directory swap
//!   with a symlink beats; see [`is_installed_app`].)
//!
//! What an `Info.plist` next to the executable says doesn't matter: a fake
//! bundle claiming the Nostromo bundle id has another cdhash.
//! `path_bundle_id` is still read, for a diagnostic only.
//!
//! The socket's peer is the **last process to use it**, not the one that
//! connected, and a process can `exec` another image under the same pid. So an
//! answer is accepted only when it carries the per-connection nonce the daemon
//! issued after verification, and a fresh inspection at answer time still sees
//! the same process (see [`still_same_operator`]).
//!
//! Residual risks (closable only with a Developer ID Team ID and a root-owned
//! install): a same-uid attacker that is an admin can replace
//! `/Applications/Nostromo.app` with a re-signed binary **and** rewrite the pin
//! to match (both are needed: the pin alone is not enough, and neither is the
//! binary alone), replace the daemon or its launchd plist (which also sets the
//! path override), or post OS-level events into the app if its host holds
//! Accessibility or Input Monitoring permission. Neither the pin nor the path
//! is a root of trust: together they raise the bar from "run a process" to
//! "replace the user's installed app and rewrite the pin". With SIP disabled
//! the kernel enforces no runtime, so the operator app cannot answer at all
//! ([`UnverifiedReason::RuntimeNotEnforced`]). See
//! `docs/operator-app-trust.md`.
//!
//! [`classify_peer`] is the **only** place that assigns `OperatorApp`.

use std::fmt;
use std::io::Read;
use std::os::fd::BorrowedFd;
use std::path::{Path, PathBuf};

use tracing::warn;

use super::peer::PeerTrust;

/// The Nostromo app's bundle identifier.
pub const APP_BUNDLE_ID: &str = "dev.nostromo.mac";
/// The isolated QA instance's bundle identifier. Accepted only when the daemon
/// runs in QA mode (`NOSTROMO_QA_DAEMON=1`).
pub const QA_BUNDLE_ID: &str = "dev.nostromo.mac.qa";
/// The `Hello.client_kind` the Mac app sends.
pub const MAC_APP_CLIENT_KIND: &str = "mac_app";
/// The pin file's name, next to the daemon's socket.
pub const PIN_FILE_NAME: &str = "operator-app.pin";
/// Where the operator app's executable must run from: the installed app
/// (`make mac-install`). A compile-time constant; see [`APP_PATH_ENV`] for the
/// only way to change it.
pub const INSTALLED_APP_EXE: &str = "/Applications/Nostromo.app/Contents/MacOS/Nostromo";
/// A dev-install override of [`INSTALLED_APP_EXE`]. Read by `nostromd` from
/// **its own environment** at startup, never from the peer and never from a
/// file the agent could write (the daemon's launchd plist can be, which is a
/// residual risk already: whoever controls it owns the daemon).
pub const APP_PATH_ENV: &str = "NOSTROMO_OPERATOR_APP_PATH";

/// What the daemon could learn about the process behind a Unix connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerInfo {
    /// The peer's pid, from its audit token.
    pub pid: i32,
    /// The kernel's per-image generation of `pid`: it changes when the process
    /// `exec`s. 0 when no audit token was available.
    pub pidversion: u32,
    /// The executable's path (`proc_pidpath`, raw). Diagnostic only.
    pub exe: PathBuf,
    /// `CFBundleIdentifier` of the app bundle enclosing `exe`, if any.
    /// Diagnostic only (the "old app" warning); never a reason to trust.
    pub path_bundle_id: Option<String>,
    /// Whether the running code is the pinned operator app.
    pub code: CodeIdentity,
}

/// What the Security framework says about the code running behind a peer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeIdentity {
    /// The running code satisfies the pin's requirement, under the hardened
    /// runtime, not debuggable and not being debugged.
    Pinned {
        identifier: String,
    },
    Unverified {
        reason: UnverifiedReason,
    },
}

/// Why a peer's code is not [`CodeIdentity::Pinned`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnverifiedReason {
    /// Not checked: the `Hello` did not claim to be the Mac app.
    NotChecked,
    /// The pin file is missing.
    NoPin,
    /// The pin file is malformed, not owned by the daemon's user, or group- or
    /// world-writable.
    BadPin,
    /// The socket gave no audit token.
    NoToken,
    /// No running code matches the token: the process exited or `exec`'d since.
    NoSuchCode,
    /// The code does not satisfy the pin's requirement (another identifier or
    /// cdhash).
    RequirementFailed,
    /// The code satisfies the pin but is not the installed app (see
    /// [`INSTALLED_APP_EXE`]): not at its path, or not that file. A rewritten
    /// pin alone must not make an arbitrary binary the app.
    WrongPath,
    /// Not signed with the hardened runtime.
    NoRuntime,
    /// Signed with the hardened runtime, but the kernel does not enforce it
    /// (`CS_HARD`, `CS_KILL` or `CS_ENFORCEMENT` missing): System Integrity
    /// Protection is disabled, so the runtime blocks no injected library.
    RuntimeNotEnforced,
    /// Signed with `get-task-allow`: a debugger may attach.
    GetTaskAllow,
    /// A debugger is attached.
    Debugged,
    /// The kernel does not consider the code validly signed, or the dynamic
    /// signing information could not be read.
    NotValid,
    /// This platform has no code-signing check; nothing is ever pinned.
    Unsupported,
    /// A distributed build whose daemon has no team identifier of its own (it
    /// is signed ad hoc, or unsigned): there is nothing to anchor the
    /// requirement to, so no app can answer.
    NoTeamId,
    /// A distributed build whose own team identifier is not 10 upper-case
    /// letters or digits: refused before it can enter a requirement.
    BadTeamId,
}

impl fmt::Display for UnverifiedReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self, f)
    }
}

/// Resolves the process behind a Unix connection. Injected into
/// [`crate::ipc::Server::bind`] so tests can stand in for the Mac app.
pub trait PeerVerifier: Send + Sync {
    /// What is behind `fd` now. `verify_code` runs the code-signing check
    /// (only worth it when the `Hello` claimed to be the Mac app); without it
    /// `code` is `Unverified { NotChecked }`.
    fn inspect(&self, fd: BorrowedFd<'_>, verify_code: bool) -> Option<PeerInfo>;

    /// A fresh, fully verified inspection at answer time, for comparison with
    /// `accepted` by [`still_same_operator`]. A real verifier ignores
    /// `accepted` (the default); it exists so a test double can answer "the
    /// same peer as before" without knowing which connection `fd` is.
    fn reinspect(&self, fd: BorrowedFd<'_>, accepted: &PeerInfo) -> Option<PeerInfo> {
        let _ = accepted;
        self.inspect(fd, true)
    }
}

/// Where the requirement the operator app must satisfy comes from. Chosen by
/// the **build flavor** alone ([`TrustAnchor::select`]), never by config, an
/// environment variable, a file or anything a peer supplies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustAnchor {
    /// A source build: the pin file `make mac-install` writes, read on every
    /// check ([`OperatorPin`]).
    PinFile(PathBuf),
    /// A distributed build: the app must be signed by the same team as this
    /// daemon, `anchor apple generic and identifier "<identifier>" and
    /// certificate leaf[subject.OU] = "<team_id>"` plus the Developer ID
    /// markers (see [`DEVELOPER_ID_MARKERS`]). That requirement is the
    /// same for every release of the app, so an update needs no re-pinning.
    /// `team_id` is the daemon's **own** (`None`: it has none, so nothing
    /// can be trusted).
    OwnTeam {
        identifier: String,
        team_id: Option<String>,
    },
}

/// The installed-path override the daemon may honour: only a source build
/// honours `NOSTROMO_OPERATOR_APP_PATH`; a distributed build always requires
/// the app at [`INSTALLED_APP_EXE`]. `value` is the variable's value (empty
/// counts as unset).
pub fn app_exe_override(flavor: &str, value: Option<std::ffi::OsString>) -> Option<PathBuf> {
    if flavor == "distributed" {
        return None;
    }
    value.filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// What a [`TrustAnchor`] resolved to for one check.
struct Resolved {
    identifier: String,
    requirement: String,
}

impl TrustAnchor {
    /// The anchor for this build: the compile-time flavor decides.
    pub fn for_build(pin_path: impl Into<PathBuf>) -> Self {
        Self::select(crate::build_info::FLAVOR, pin_path.into(), own_team_id)
    }

    /// The one place the flavor picks the anchor. Anything but exactly
    /// `distributed` is a source build (the fail-safe direction: the pin file,
    /// plus the installed-path check, is the stricter-to-spoof option only
    /// when an operator wrote it, and a distributed build never reads it).
    fn select(
        flavor: &str,
        pin_path: PathBuf,
        own_team_id: impl FnOnce() -> Option<String>,
    ) -> Self {
        if flavor == "distributed" {
            Self::OwnTeam {
                identifier: APP_BUNDLE_ID.to_string(),
                team_id: own_team_id(),
            }
        } else {
            Self::PinFile(pin_path)
        }
    }

    /// The requirement text for one check. A source build reads the pin file
    /// now; a distributed build builds it from its own team id, which must
    /// be 10 upper-case letters or digits before it enters the text.
    pub fn requirement(&self) -> Result<String, UnverifiedReason> {
        self.resolve().map(|r| r.requirement)
    }

    fn resolve(&self) -> Result<Resolved, UnverifiedReason> {
        match self {
            Self::PinFile(path) => {
                let pin = OperatorPin::load(path)?;
                Ok(Resolved {
                    requirement: pin.requirement(),
                    identifier: pin.identifier().to_string(),
                })
            }
            Self::OwnTeam {
                identifier,
                team_id,
            } => {
                let team_id = team_id.as_deref().ok_or(UnverifiedReason::NoTeamId)?;
                Ok(Resolved {
                    requirement: own_team_requirement(identifier, team_id)?,
                    identifier: identifier.clone(),
                })
            }
        }
    }
}

/// Apple's Developer ID markers: the Developer ID CA intermediate
/// (`certificate 1`) and the Developer ID Application leaf. Without them the
/// requirement would admit any Apple-issued certificate of the team, including
/// an Apple Development one (what the from-source recipe signs with).
const DEVELOPER_ID_MARKERS: &str = " and certificate 1[field.1.2.840.113635.100.6.2.6] and certificate leaf[field.1.2.840.113635.100.6.1.13]";

/// `anchor apple generic and identifier "<identifier>" and certificate
/// leaf[subject.OU] = "<team_id>"` plus [`DEVELOPER_ID_MARKERS`]. `identifier` is a compile-time constant;
/// `team_id` must be exactly 10 upper-case ASCII letters or digits.
fn own_team_requirement(identifier: &str, team_id: &str) -> Result<String, UnverifiedReason> {
    let valid = team_id.len() == 10
        && team_id
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
    if !valid {
        return Err(UnverifiedReason::BadTeamId);
    }
    Ok(format!(
        "anchor apple generic and identifier \"{identifier}\" and certificate leaf[subject.OU] = \"{team_id}\"{DEVELOPER_ID_MARKERS}"
    ))
}

/// This process's own team identifier, from its own signature
/// (`SecCodeCopySelf` + `kSecCodeInfoTeamIdentifier`); `None` when it is
/// signed ad hoc or not at all.
#[cfg(target_os = "macos")]
fn own_team_id() -> Option<String> {
    use core_foundation::base::{CFType, TCFType};
    use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
    use core_foundation::string::{CFString, CFStringRef};
    use std::ffi::c_void;

    /// `kSecCSSigningInformation`.
    const SIGNING_INFORMATION: u32 = 1 << 1;

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        fn SecCodeCopySelf(flags: u32, out: *mut *const c_void) -> i32;
        fn SecCodeCopySigningInformation(
            code: *const c_void,
            flags: u32,
            information: *mut CFDictionaryRef,
        ) -> i32;
        static kSecCodeInfoTeamIdentifier: CFStringRef;
    }

    let mut code: *const c_void = std::ptr::null();
    // SAFETY: `code` is valid for one write.
    if unsafe { SecCodeCopySelf(0, &mut code) } != 0 || code.is_null() {
        return None;
    }
    // SAFETY: on success `code` is a +1 CF object we now own.
    let code = unsafe { CFType::wrap_under_create_rule(code) };
    let mut info: CFDictionaryRef = std::ptr::null();
    // SAFETY: a `SecCodeRef` is a valid `SecStaticCodeRef` argument, and
    // `info` is valid for one write.
    let rc = unsafe {
        SecCodeCopySigningInformation(code.as_CFTypeRef(), SIGNING_INFORMATION, &mut info)
    };
    if rc != 0 || info.is_null() {
        return None;
    }
    // SAFETY: on success `info` is a +1 CFDictionary we now own.
    let info: CFDictionary<CFString, CFType> =
        unsafe { CFDictionary::wrap_under_create_rule(info) };
    // SAFETY: a constant CFString exported by the Security framework.
    let key = unsafe { CFString::wrap_under_get_rule(kSecCodeInfoTeamIdentifier) };
    Some(info.find(&key)?.downcast::<CFString>()?.to_string())
}

#[cfg(not(target_os = "macos"))]
fn own_team_id() -> Option<String> {
    None
}

/// The real verifier: the peer's audit token, then the code that token names,
/// checked against the requirement its [`TrustAnchor`] gives.
#[derive(Debug, Clone)]
pub struct MacPeerVerifier {
    /// Where a source build's pin lives. Never read in a distributed build.
    pin_path: PathBuf,
    anchor: TrustAnchor,
    app_exe: PathBuf,
}

impl MacPeerVerifier {
    /// A verifier that reads the pin from `pin_path` on every check, so a
    /// reinstall (which rewrites the pin) needs no daemon restart, and accepts
    /// pinned code only at [`INSTALLED_APP_EXE`].
    pub fn new(pin_path: impl Into<PathBuf>) -> Self {
        Self::with_app_exe(pin_path, INSTALLED_APP_EXE)
    }

    /// Like [`MacPeerVerifier::new`], but pinned code must run from `app_exe`
    /// instead. For the daemon's own `NOSTROMO_OPERATOR_APP_PATH` (a dev
    /// install) and for tests. Never feed this anything the peer or an
    /// agent-writable file chose.
    pub fn with_app_exe(pin_path: impl Into<PathBuf>, app_exe: impl Into<PathBuf>) -> Self {
        let pin_path = pin_path.into();
        Self::with_anchor(pin_path.clone(), TrustAnchor::for_build(pin_path), app_exe)
    }

    /// A verifier with an explicit anchor. The daemon never calls this: the
    /// anchor is the build's ([`TrustAnchor::for_build`]).
    pub fn with_anchor(
        pin_path: impl Into<PathBuf>,
        anchor: TrustAnchor,
        app_exe: impl Into<PathBuf>,
    ) -> Self {
        Self {
            pin_path: pin_path.into(),
            anchor,
            app_exe: app_exe.into(),
        }
    }

    /// Where a source build's pin is read from (unused by a distributed build).
    pub fn pin_path(&self) -> &Path {
        &self.pin_path
    }

    pub fn anchor(&self) -> &TrustAnchor {
        &self.anchor
    }

    /// The path pinned code must run from.
    pub fn app_exe(&self) -> &Path {
        &self.app_exe
    }
}

impl PeerVerifier for MacPeerVerifier {
    fn inspect(&self, fd: BorrowedFd<'_>, verify: bool) -> Option<PeerInfo> {
        let token = audit_token(fd);
        let (pid, pidversion) = match &token {
            Some(token) => (token.pid(), token.pidversion()),
            None => (peer_pid(fd)?, 0),
        };
        // The peer's image is read ONCE, here, straight from the kernel, and
        // BEFORE the audit-token code check: if the peer `exec`s in between,
        // the token no longer names running code and the check refuses
        // (`NoSuchCode`). Nothing below looks at the filesystem again for a
        // name the peer controls.
        let image = peer_image(pid)?;
        let path_bundle_id = bundle_id_for_exe(&image.path);
        let code = if !verify {
            CodeIdentity::Unverified {
                reason: UnverifiedReason::NotChecked,
            }
        } else {
            match (&token, self.anchor.resolve()) {
                (_, Err(reason)) => CodeIdentity::Unverified { reason },
                (None, Ok(_)) => CodeIdentity::Unverified {
                    reason: no_token_reason(),
                },
                (Some(token), Ok(trust)) => self.bind_to_installed_app(
                    verify_code_against(token, &trust.identifier, &trust.requirement),
                    &image,
                ),
            }
        };
        Some(PeerInfo {
            pid,
            pidversion,
            exe: image.path,
            path_bundle_id,
            code,
        })
    }
}

impl MacPeerVerifier {
    /// Pinned code stays pinned only when its running image IS the installed
    /// app (see [`is_installed_app`]). The installed app is looked at now, on
    /// every check, so the answer-time re-check sees a replacement too.
    /// Anything else was already refused.
    fn bind_to_installed_app(&self, code: CodeIdentity, image: &PeerImage) -> CodeIdentity {
        if !matches!(code, CodeIdentity::Pinned { .. }) {
            return code;
        }
        let installed = installed_app(&self.app_exe);
        if installed
            .as_ref()
            .is_some_and(|installed| is_installed_app(image, installed))
        {
            return code;
        }
        warn!(
            peer_exe = %image.path.display(),
            expected = %self.app_exe.display(),
            "pinned code is not the installed app (not at its path, or not that file): refused (WrongPath)"
        );
        CodeIdentity::Unverified {
            reason: UnverifiedReason::WrongPath,
        }
    }
}

/// A file's identity: the device and inode, which no rename or symlink can
/// change for a file that exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileId {
    dev: u64,
    ino: u64,
}

/// The peer's running image as the kernel reports it, read once.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PeerImage {
    /// `proc_pidpath`, **raw**. The kernel rebuilds it from the vnode, so it
    /// names no symlink. It is only ever compared as bytes, never resolved
    /// through the filesystem: a path the peer controls can be re-pointed
    /// (`renamex_np(RENAME_SWAP)` of a directory with a symlink) between two
    /// looks at it.
    path: PathBuf,
    /// The identity of the file the kernel mapped as the image, when it could
    /// be read.
    id: Option<FileId>,
}

/// The installed app, in the kernel's own spelling.
#[derive(Debug, Clone, PartialEq, Eq)]
struct InstalledApp {
    /// What the kernel reports for the file at [`INSTALLED_APP_EXE`] (or the
    /// daemon's override): the same spelling `proc_pidpath` uses.
    path: PathBuf,
    id: FileId,
}

/// Is the peer's image the installed app? Both must hold: the raw path the
/// kernel reports for the image is the installed app's path, **and** the image
/// is the very file (device and inode) the installed path names now. Neither
/// alone decides, and no peer-controlled name is resolved to decide it.
fn is_installed_app(image: &PeerImage, installed: &InstalledApp) -> bool {
    image.path == installed.path && image.id == Some(installed.id)
}

/// Opens the daemon's own `app_exe` (a constant or the daemon's environment,
/// never the peer's) and reads its identity and the kernel's spelling of its
/// path from that one open file. `None` when nothing is installed there.
fn installed_app(app_exe: &Path) -> Option<InstalledApp> {
    use std::os::unix::fs::MetadataExt;

    let file = std::fs::File::open(app_exe).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() {
        return None;
    }
    Some(InstalledApp {
        path: path_of_open_file(&file)?,
        id: FileId {
            dev: device_of(&meta),
            ino: meta.ino(),
        },
    })
}

/// `st_dev` as the kernel's region table spells it: on macOS a `u32` (`stat`
/// has it as an `i32`, which would sign-extend for a device with a high major).
#[cfg(target_os = "macos")]
fn device_of(meta: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    u64::from(meta.dev() as u32)
}

#[cfg(not(target_os = "macos"))]
fn device_of(meta: &std::fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.dev()
}

/// The kernel's path for an open file (`F_GETPATH`, the same vnode-to-path
/// routine `proc_pidpath` uses).
#[cfg(target_os = "macos")]
fn path_of_open_file(file: &std::fs::File) -> Option<PathBuf> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStringExt;

    let mut buf = vec![0u8; libc::PATH_MAX as usize];
    // SAFETY: F_GETPATH writes a NUL-terminated path of at most PATH_MAX bytes
    // into `buf`, which is that long.
    let rc = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) };
    if rc != 0 {
        return None;
    }
    let len = buf.iter().position(|&b| b == 0)?;
    buf.truncate(len);
    Some(PathBuf::from(std::ffi::OsString::from_vec(buf)))
}

#[cfg(not(target_os = "macos"))]
fn path_of_open_file(file: &std::fs::File) -> Option<PathBuf> {
    use std::os::fd::AsRawFd;
    std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())).ok()
}

#[cfg(target_os = "macos")]
fn no_token_reason() -> UnverifiedReason {
    UnverifiedReason::NoToken
}

#[cfg(not(target_os = "macos"))]
fn no_token_reason() -> UnverifiedReason {
    UnverifiedReason::Unsupported
}

/// `CFBundleIdentifier` of the app bundle enclosing `exe`, when `exe` has the
/// shape `<X>.app/Contents/MacOS/<exe>` and the bundle's `Info.plist` reads.
/// Diagnostic only: anyone can write an `Info.plist`.
pub fn bundle_id_for_exe(exe: &Path) -> Option<String> {
    let info = app_bundle_of(exe)?.join("Contents").join("Info.plist");
    let plist = plist::Value::from_file(info).ok()?;
    plist
        .as_dictionary()?
        .get("CFBundleIdentifier")?
        .as_string()
        .map(str::to_owned)
}

/// The trust of a Unix connection after its `Hello`. Pure: `info` is what the
/// verifier resolved (if anything), `client_kind` is the Hello's claim, and
/// `qa_mode` is whether the daemon accepts the QA instance's identifier.
///
/// `OperatorApp` iff the Hello claimed [`MAC_APP_CLIENT_KIND`] **and** the
/// peer's code is [`CodeIdentity::Pinned`] with identifier [`APP_BUNDLE_ID`]
/// (or [`QA_BUNDLE_ID`] in QA mode). Everything else is `LocalOther`.
pub fn classify_peer(
    info: Option<&PeerInfo>,
    client_kind: Option<&str>,
    qa_mode: bool,
) -> PeerTrust {
    let claims_app = client_kind == Some(MAC_APP_CLIENT_KIND);
    let is_app = info.is_some_and(|info| match &info.code {
        CodeIdentity::Pinned { identifier } => accepted_identifier(identifier, qa_mode),
        CodeIdentity::Unverified { .. } => false,
    });
    if claims_app && is_app {
        PeerTrust::OperatorApp
    } else {
        PeerTrust::LocalOther
    }
}

/// Whether a pinned identifier is one this daemon lets answer.
pub fn accepted_identifier(identifier: &str, qa_mode: bool) -> bool {
    identifier == APP_BUNDLE_ID || (qa_mode && identifier == QA_BUNDLE_ID)
}

/// Is the peer an answer-time inspection found (`now`) still the operator app
/// that was verified at `Hello` (`accepted`)?
///
/// True only when `now` exists, has the same pid **and** pidversion, and its
/// code is pinned with the same identifier.
///
/// Why both halves of the answer check are needed (spikes on macOS 26):
///
/// - A process can buffer `Hello` + `DecisionAnswer` and then `exec` the
///   genuine app under the same pid. The bytes written before the exec are
///   still readable after it, and `LOCAL_PEERTOKEN` then names the **new**
///   image, so the verification at `Hello` passes. Those buffered bytes cannot
///   hold the `operator_nonce`, which is issued only after verification, so the
///   nonce check refuses them.
/// - The kernel attributes the socket to the **last process to use it**:
///   `LOCAL_PEERPID`/`LOCAL_PEERTOKEN` followed a forked grandchild sharing the
///   fd once it wrote. So an answer written by a sibling sharing the genuine
///   app's socket shows up here as another pid, and one that then `exec`s the
///   genuine binary is still another pid than the one verified at `Hello`.
///   An `exec` by the verified process itself changes its pidversion.
///
/// Returns `bool`, never a trust: [`classify_peer`] stays the only mint.
pub fn still_same_operator(accepted: &PeerInfo, now: Option<&PeerInfo>) -> bool {
    let Some(now) = now else { return false };
    let (CodeIdentity::Pinned { identifier: was }, CodeIdentity::Pinned { identifier: is }) =
        (&accepted.code, &now.code)
    else {
        return false;
    };
    now.pid == accepted.pid && now.pidversion == accepted.pidversion && was == is
}

/// The warning a non-operator connection's `Welcome` is logged with, if it
/// deserves one. Pure, so the wording is testable:
///
/// - the genuine bundle (by its `Info.plist`) without any `client_kind`: an
///   app older than the daemon;
/// - a `mac_app` claim that was refused: why, and how to fix it.
///
/// `None` for an operator (logged at info) and for ordinary peers.
pub fn claim_diagnostic(
    info: Option<&PeerInfo>,
    client_kind: Option<&str>,
    trust: PeerTrust,
) -> Option<String> {
    if trust == PeerTrust::OperatorApp {
        return None;
    }
    const FIX: &str = "run make mac-install (installs, signs and pins the app)";
    const NOT_ENFORCED: &str = "SIP disabled or runtime not enforced: operator app cannot answer";
    match client_kind {
        None if info.is_some_and(|i| i.path_bundle_id.as_deref() == Some(APP_BUNDLE_ID)) => Some(
            "genuine bundle, no mac_app claim: old app? reinstall app and daemon together"
                .to_string(),
        ),
        Some(MAC_APP_CLIENT_KIND) => Some(match info.map(|i| &i.code) {
            None => format!("mac_app claim refused: the peer could not be identified; {FIX}"),
            // Reinstalling cannot help here: the host itself does not enforce
            // the runtime.
            Some(CodeIdentity::Unverified {
                reason: reason @ UnverifiedReason::RuntimeNotEnforced,
            }) => {
                format!("mac_app claim refused: {reason}; {NOT_ENFORCED}")
            }
            Some(CodeIdentity::Unverified {
                reason: reason @ UnverifiedReason::WrongPath,
            }) => {
                format!(
                    "mac_app claim refused: {reason}; pinned code must run from {INSTALLED_APP_EXE} \
                     (a source build also honours the daemon's {APP_PATH_ENV}; a distributed build does not); \
                     it ran from {}",
                    info.map_or_else(String::new, |i| i.exe.display().to_string())
                )
            }
            // A distributed daemon ignores the pin, so `make mac-install` cannot help: its own
            // signature has no usable Team ID.
            Some(CodeIdentity::Unverified {
                reason: reason @ (UnverifiedReason::NoTeamId | UnverifiedReason::BadTeamId),
            }) => {
                format!(
                    "mac_app claim refused: {reason}; this daemon has no usable Team ID of its own \
                     (it is not Developer ID signed), so no app can answer; install a release build"
                )
            }
            Some(CodeIdentity::Unverified { reason }) => {
                format!("mac_app claim refused: {reason}; {FIX}")
            }
            Some(CodeIdentity::Pinned { identifier }) => {
                format!("mac_app claim refused: identifier {identifier} is not accepted by this daemon; {FIX}")
            }
        }),
        _ => None,
    }
}

// ── the pin ──────────────────────────────────────────────────────────────────

/// The installed operator app's code identity, as `make mac-install` wrote it
/// (`scripts/write-operator-pin.sh`):
///
/// ```text
/// # comment
/// identifier dev.nostromo.mac
/// cdhash <40 hex>      (one line per architecture slice)
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperatorPin {
    identifier: String,
    cdhashes: Vec<String>,
}

/// A pin file is a few hundred bytes; anything much larger is not one.
const MAX_PIN_LEN: u64 = 64 * 1024;

impl OperatorPin {
    /// Parse a pin. Blank lines and `#` comments are ignored. Exactly one
    /// `identifier` (letters, digits, `.`, `-`) and at least one `cdhash` (40
    /// hex digits) are required; any other line is an error.
    pub fn parse(text: &str) -> Result<Self, UnverifiedReason> {
        let bad = UnverifiedReason::BadPin;
        let mut identifier = None;
        let mut cdhashes = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut words = line.split_whitespace();
            let (Some(key), Some(value), None) = (words.next(), words.next(), words.next()) else {
                return Err(bad);
            };
            match key {
                "identifier" => {
                    let valid = value
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
                    if identifier.is_some() || !valid {
                        return Err(bad);
                    }
                    identifier = Some(value.to_string());
                }
                "cdhash" => {
                    if value.len() != 40 || !value.chars().all(|c| c.is_ascii_hexdigit()) {
                        return Err(bad);
                    }
                    cdhashes.push(value.to_ascii_lowercase());
                }
                _ => return Err(bad),
            }
        }
        match identifier {
            Some(identifier) if !cdhashes.is_empty() => Ok(Self {
                identifier,
                cdhashes,
            }),
            _ => Err(bad),
        }
    }

    /// Read and parse the pin at `path`. Missing → `NoPin`. Unreadable,
    /// malformed, not a regular file, not owned by this process's user, or
    /// group- or world-writable → `BadPin`.
    ///
    /// The ownership and mode checks are hygiene, not a defence against code
    /// running as the same user: that code can rewrite the pin (and the app)
    /// anyway. They catch a pin left writable by mistake.
    pub fn load(path: &Path) -> Result<Self, UnverifiedReason> {
        use std::os::unix::fs::MetadataExt;

        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(UnverifiedReason::NoPin)
            }
            Err(_) => return Err(UnverifiedReason::BadPin),
        };
        let meta = file.metadata().map_err(|_| UnverifiedReason::BadPin)?;
        // SAFETY: geteuid has no preconditions.
        let uid = unsafe { libc::geteuid() };
        if !meta.is_file() || meta.uid() != uid || meta.mode() & 0o022 != 0 {
            return Err(UnverifiedReason::BadPin);
        }
        let mut text = String::new();
        file.take(MAX_PIN_LEN)
            .read_to_string(&mut text)
            .map_err(|_| UnverifiedReason::BadPin)?;
        Self::parse(&text)
    }

    pub fn identifier(&self) -> &str {
        &self.identifier
    }

    pub fn cdhashes(&self) -> &[String] {
        &self.cdhashes
    }

    /// The code requirement the running app must satisfy:
    /// `identifier "<id>" and (cdhash H"<a>" or cdhash H"<b>")`. The
    /// identifier and hashes were validated by [`OperatorPin::parse`], so
    /// nothing in them can break out of the quotes.
    pub fn requirement(&self) -> String {
        let hashes: Vec<String> = self
            .cdhashes
            .iter()
            .map(|h| format!("cdhash H\"{h}\""))
            .collect();
        format!(
            "identifier \"{}\" and ({})",
            self.identifier,
            hashes.join(" or ")
        )
    }
}

// ── the audit token ──────────────────────────────────────────────────────────

/// A peer's `audit_token_t`: eight `u32`s, as `LOCAL_PEERTOKEN` returns them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditToken(pub [u32; 8]);

impl AuditToken {
    /// `audit_token_to_pid` (`<bsm/libbsm.h>`): `val[5]`.
    pub fn pid(&self) -> i32 {
        self.0[5] as i32
    }

    /// `audit_token_to_pidversion`: `val[7]`.
    pub fn pidversion(&self) -> u32 {
        self.0[7]
    }
}

/// `getsockopt(SOL_LOCAL, LOCAL_PEERTOKEN)`: the audit token of the process
/// that last used the socket's other end.
#[cfg(target_os = "macos")]
pub fn audit_token(fd: BorrowedFd<'_>) -> Option<AuditToken> {
    use std::os::fd::AsRawFd;

    let mut val = [0u32; 8];
    let mut len = std::mem::size_of_val(&val) as libc::socklen_t;
    // SAFETY: `val` and `len` are valid for writes of the sizes passed, and
    // `fd` is borrowed for the duration of the call.
    let rc = unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERTOKEN,
            val.as_mut_ptr().cast(),
            &mut len,
        )
    };
    (rc == 0 && len as usize == std::mem::size_of_val(&val)).then_some(AuditToken(val))
}

#[cfg(not(target_os = "macos"))]
pub fn audit_token(_fd: BorrowedFd<'_>) -> Option<AuditToken> {
    None
}

// ── the code check ───────────────────────────────────────────────────────────

/// Kernel code-signing status bits (`<kern/cs_blobs.h>`).
mod cs {
    pub const VALID: u32 = 0x0000_0001;
    pub const GET_TASK_ALLOW: u32 = 0x0000_0004;
    /// The kernel kills the process rather than let it map invalid pages.
    pub const HARD: u32 = 0x0000_0100;
    /// The kernel kills the process if its signature becomes invalid.
    pub const KILL: u32 = 0x0000_0200;
    /// The kernel enforces code signing on the process.
    pub const ENFORCEMENT: u32 = 0x0000_1000;
    pub const RUNTIME: u32 = 0x0001_0000;
    pub const DEBUGGED: u32 = 0x1000_0000;
}

/// Judges the kernel's status flags for a peer whose code already satisfied
/// the pin. Pure, so every combination is unit-tested on any platform.
///
/// `CS_RUNTIME` says only that the signature asks for the hardened runtime;
/// the kernel still sets it when System Integrity Protection is disabled and
/// nothing is enforced (a spike on a SIP-disabled host: `0x22010001`, and a
/// `DYLD_INSERT_LIBRARIES` library ran). So the enforcement bits are required
/// too. `CS_FORCED_LV` (`0x10`) is deliberately not required: whether the
/// kernel sets it may vary by OS version. A SIP-enabled host gives
/// `0x22011311` for the installed recipe.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn check_status_flags(status: u32) -> Result<(), UnverifiedReason> {
    if status & cs::VALID == 0 {
        Err(UnverifiedReason::NotValid)
    } else if status & cs::RUNTIME == 0 {
        Err(UnverifiedReason::NoRuntime)
    } else if status & cs::GET_TASK_ALLOW != 0 {
        Err(UnverifiedReason::GetTaskAllow)
    } else if status & cs::DEBUGGED != 0 {
        Err(UnverifiedReason::Debugged)
    } else if !runtime_is_enforced(status) {
        Err(UnverifiedReason::RuntimeNotEnforced)
    } else {
        Ok(())
    }
}

/// Does the kernel enforce the hardened runtime on code with these status
/// flags? The one condition behind [`UnverifiedReason::RuntimeNotEnforced`].
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn runtime_is_enforced(status: u32) -> bool {
    const ENFORCED: u32 = cs::HARD | cs::KILL | cs::ENFORCEMENT;
    status & ENFORCED == ENFORCED
}

/// Whether the kernel enforces the hardened runtime on the running code
/// `token` names, by the same condition [`verify_code`] refuses as
/// [`UnverifiedReason::RuntimeNotEnforced`]; `None` when that code or its
/// status cannot be read. Read-only and pin-free: it judges nothing and is not
/// part of any decision. For tests that must know whether a host can reach the
/// checks after the runtime check (`tests/peer_code_identity_macos.rs`).
#[cfg(all(target_os = "macos", any(test, feature = "test-support")))]
pub fn runtime_enforced(token: &AuditToken) -> Option<bool> {
    let code = guest_code(token).ok()?;
    dynamic_status(&code).map(runtime_is_enforced)
}

/// The code `token` names, checked against `pin`: looked up by audit token,
/// validated against [`OperatorPin::requirement`] (resources included), then
/// judged by the kernel's own status flags ([`check_status_flags`]): valid,
/// under an enforced hardened runtime, not debuggable, not being debugged.
#[cfg(target_os = "macos")]
pub fn verify_code(token: &AuditToken, pin: &OperatorPin) -> CodeIdentity {
    verify_code_against(token, pin.identifier(), &pin.requirement())
}

#[cfg(not(target_os = "macos"))]
pub fn verify_code(_token: &AuditToken, _pin: &OperatorPin) -> CodeIdentity {
    CodeIdentity::Unverified {
        reason: UnverifiedReason::Unsupported,
    }
}

/// [`verify_code`] for any requirement text (the anchor's): `identifier` is
/// what a success is reported as.
#[cfg(target_os = "macos")]
fn verify_code_against(token: &AuditToken, identifier: &str, requirement: &str) -> CodeIdentity {
    match check_code(token, requirement) {
        Ok(()) => CodeIdentity::Pinned {
            identifier: identifier.to_string(),
        },
        Err(reason) => CodeIdentity::Unverified { reason },
    }
}

#[cfg(not(target_os = "macos"))]
fn verify_code_against(_token: &AuditToken, _identifier: &str, _requirement: &str) -> CodeIdentity {
    CodeIdentity::Unverified {
        reason: UnverifiedReason::Unsupported,
    }
}

#[cfg(target_os = "macos")]
fn check_code(token: &AuditToken, requirement: &str) -> Result<(), UnverifiedReason> {
    use security_framework::os::macos::code_signing::{Flags, SecRequirement};

    /// `errSecCSReqFailed`: the code does not satisfy the requirement.
    const ERR_REQ_FAILED: i32 = -67050;

    let requirement: SecRequirement = requirement.parse().map_err(|_| UnverifiedReason::BadPin)?;
    let code = guest_code(token)?;
    code.check_validity(Flags::NONE, &requirement)
        .map_err(|e| {
            if e.code() == ERR_REQ_FAILED {
                UnverifiedReason::RequirementFailed
            } else {
                UnverifiedReason::NotValid
            }
        })?;
    let status = dynamic_status(&code).ok_or(UnverifiedReason::NotValid)?;
    check_status_flags(status)
}

/// The running code `token` names (`SecCodeCopyGuestWithAttributes`).
#[cfg(target_os = "macos")]
fn guest_code(
    token: &AuditToken,
) -> Result<security_framework::os::macos::code_signing::SecCode, UnverifiedReason> {
    use core_foundation::base::TCFType;
    use core_foundation::data::CFData;
    use security_framework::os::macos::code_signing::{Flags, GuestAttributes, SecCode};

    let bytes: Vec<u8> = token.0.iter().flat_map(|v| v.to_ne_bytes()).collect();
    let token_data = CFData::from_buffer(&bytes);
    let mut attrs = GuestAttributes::new();
    attrs.set_audit_token(token_data.as_concrete_TypeRef());
    SecCode::copy_guest_with_attribues(None, &attrs, Flags::NONE)
        .map_err(|_| UnverifiedReason::NoSuchCode)
}

/// The kernel's status flags for running `code`
/// (`SecCodeCopySigningInformation(kSecCSDynamicInformation)`'s
/// `kSecCodeInfoStatus`, which `security-framework` does not wrap).
#[cfg(target_os = "macos")]
fn dynamic_status(code: &security_framework::os::macos::code_signing::SecCode) -> Option<u32> {
    use core_foundation::base::{CFType, TCFType};
    use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
    use core_foundation::number::CFNumber;
    use core_foundation::string::{CFString, CFStringRef};
    use std::ffi::c_void;

    /// `kSecCSDynamicInformation`.
    const DYNAMIC_INFORMATION: u32 = 1 << 3;

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        fn SecCodeCopySigningInformation(
            code: *const c_void,
            flags: u32,
            information: *mut CFDictionaryRef,
        ) -> i32;
        static kSecCodeInfoStatus: CFStringRef;
    }

    let mut info: CFDictionaryRef = std::ptr::null();
    // SAFETY: a `SecCodeRef` is a valid `SecStaticCodeRef` argument (the
    // Security framework documents this), and `info` is valid for one write.
    let rc = unsafe {
        SecCodeCopySigningInformation(code.as_CFTypeRef(), DYNAMIC_INFORMATION, &mut info)
    };
    if rc != 0 || info.is_null() {
        return None;
    }
    // SAFETY: on success `info` is a +1 CFDictionary we now own.
    let info: CFDictionary<CFString, CFType> =
        unsafe { CFDictionary::wrap_under_create_rule(info) };
    // SAFETY: a constant CFString exported by the Security framework.
    let key = unsafe { CFString::wrap_under_get_rule(kSecCodeInfoStatus) };
    let status = info.find(&key)?.downcast::<CFNumber>()?.to_i64()?;
    u32::try_from(status).ok()
}

// ── pid and path ─────────────────────────────────────────────────────────────

/// `getsockopt(SOL_LOCAL, LOCAL_PEERPID)`: the pid of the process that last
/// used the socket's other end (not necessarily the one that connected).
#[cfg(target_os = "macos")]
fn peer_pid(fd: BorrowedFd<'_>) -> Option<i32> {
    use std::os::fd::AsRawFd;

    let mut pid: libc::pid_t = 0;
    let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
    // SAFETY: `pid` and `len` are valid for writes of the sizes passed, and
    // `fd` is borrowed for the duration of the call.
    let rc = unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&mut pid as *mut libc::pid_t).cast(),
            &mut len,
        )
    };
    (rc == 0 && pid > 0).then_some(pid)
}

/// `SO_PEERCRED`: the pid of the process that connected.
#[cfg(target_os = "linux")]
fn peer_pid(fd: BorrowedFd<'_>) -> Option<i32> {
    use std::os::fd::AsRawFd;

    let mut cred = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: `cred` and `len` are valid for writes of the sizes passed, and
    // `fd` is borrowed for the duration of the call.
    let rc = unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    (rc == 0 && cred.pid > 0).then_some(cred.pid)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn peer_pid(_fd: BorrowedFd<'_>) -> Option<i32> {
    None
}

/// The `<X>.app` directory of an executable at `<X>.app/Contents/MacOS/<exe>`.
fn app_bundle_of(exe: &Path) -> Option<&Path> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let app = contents.parent()?;
    let is_app = macos.file_name()? == "MacOS"
        && contents.file_name()? == "Contents"
        && app.extension()? == "app";
    is_app.then_some(app)
}

/// The running image of `pid`, read from the kernel once: its raw
/// `proc_pidpath` and, where the kernel's region table offers it, the identity
/// of the file mapped at that path.
#[cfg(target_os = "macos")]
fn peer_image(pid: i32) -> Option<PeerImage> {
    use std::os::unix::ffi::OsStringExt;

    let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    // SAFETY: `buf` is valid for writes of `buf.len()` bytes.
    let len = unsafe { libc::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
    if len <= 0 {
        return None;
    }
    buf.truncate(len as usize);
    let id = mapped_file_id(pid, &buf);
    Some(PeerImage {
        path: PathBuf::from(std::ffi::OsString::from_vec(buf)),
        id,
    })
}

/// `struct proc_regionwithpathinfo` (`<sys/proc_info.h>`): a `proc_regioninfo`
/// (96 bytes, ending in the region's address and size) followed by the
/// `vnode_info_path` of the file mapped there.
#[cfg(target_os = "macos")]
#[repr(C)]
struct RegionWithPath {
    region: [u8; 80],
    address: u64,
    size: u64,
    vnode: libc::vnode_info_path,
}

/// The device and inode of the file the kernel has mapped from `path`
/// (`proc_pidpath`'s answer) into `pid`. The kernel's own vnode, found through
/// the process's region table (`PROC_PIDREGIONPATHINFO`), not through the
/// filesystem. `None` if no region maps a file at exactly that path.
#[cfg(target_os = "macos")]
fn mapped_file_id(pid: i32, path: &[u8]) -> Option<FileId> {
    /// `PROC_PIDREGIONPATHINFO`.
    const FLAVOR: libc::c_int = 8;
    /// The main image's `__TEXT` sits near the bottom of the address space; a
    /// process with this many regions below it is not asked any further.
    const MAX_REGIONS: usize = 4096;

    let mut address = 0u64;
    for _ in 0..MAX_REGIONS {
        // SAFETY: an all-zero RegionWithPath is a valid value (plain integers).
        let mut info: RegionWithPath = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<RegionWithPath>() as libc::c_int;
        // SAFETY: `info` is valid for writes of `size` bytes.
        let got = unsafe {
            libc::proc_pidinfo(
                pid,
                FLAVOR,
                address,
                (&mut info as *mut RegionWithPath).cast(),
                size,
            )
        };
        if got != size || info.size == 0 {
            return None;
        }
        // SAFETY: vip_path is MAXPATHLEN bytes; reading them as `u8` is fine.
        let raw: &[u8] = unsafe {
            std::slice::from_raw_parts(
                info.vnode.vip_path.as_ptr().cast::<u8>(),
                std::mem::size_of_val(&info.vnode.vip_path),
            )
        };
        let region_path = raw.split(|&b| b == 0).next().unwrap_or_default();
        if region_path == path {
            let stat = &info.vnode.vip_vi.vi_stat;
            return Some(FileId {
                dev: u64::from(stat.vst_dev),
                ino: stat.vst_ino,
            });
        }
        address = info.address.checked_add(info.size)?;
    }
    None
}

/// The running image of `pid`: `/proc/<pid>/exe`, and the file that magic link
/// opens (an identity, not a name).
#[cfg(not(target_os = "macos"))]
fn peer_image(pid: i32) -> Option<PeerImage> {
    use std::os::unix::fs::MetadataExt;

    let link = format!("/proc/{pid}/exe");
    let path = std::fs::read_link(&link).ok()?;
    let id = std::fs::metadata(&link).ok().map(|m| FileId {
        dev: device_of(&m),
        ino: m.ino(),
    });
    Some(PeerImage { path, id })
}

/// Stand-ins for the Mac app and for other local processes, for tests that
/// run the daemon in-process (every connection there comes from the test
/// binary itself, which is never the pinned app).
#[cfg(any(test, feature = "test-support"))]
pub mod testing {
    use std::collections::VecDeque;
    use std::os::fd::BorrowedFd;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    use std::time::Duration;

    use super::{CodeIdentity, PeerInfo, PeerVerifier, UnverifiedReason, APP_BUNDLE_ID};

    /// What the genuine, pinned Mac app looks like to the verifier.
    pub fn app_info() -> PeerInfo {
        PeerInfo {
            pid: 4242,
            pidversion: 1,
            exe: PathBuf::from("/Applications/Nostromo.app/Contents/MacOS/Nostromo"),
            path_bundle_id: Some(APP_BUNDLE_ID.to_string()),
            code: CodeIdentity::Pinned {
                identifier: APP_BUNDLE_ID.to_string(),
            },
        }
    }

    /// What an agent's script looks like to the verifier (when checked).
    pub fn script_info() -> PeerInfo {
        PeerInfo {
            pid: 4343,
            pidversion: 1,
            exe: PathBuf::from("/usr/bin/python3"),
            path_bundle_id: None,
            code: CodeIdentity::Unverified {
                reason: UnverifiedReason::RequirementFailed,
            },
        }
    }

    /// Answers each `inspect` from a script, in call order, then with
    /// `fallback` once the script runs out. An `inspect` without
    /// `verify_code` reports `code: Unverified { NotChecked }`, as the real
    /// verifier does. Optionally sleeps first, to stand in for a slow lookup.
    ///
    /// Answer-time `reinspect`s are scripted separately
    /// ([`FakePeerVerifier::with_reinspect`]); once that script runs out (or
    /// when there is none) a re-inspection reports the accepted peer again.
    pub struct FakePeerVerifier {
        script: Mutex<VecDeque<Option<PeerInfo>>>,
        fallback: Option<PeerInfo>,
        reinspect_script: Mutex<VecDeque<Option<PeerInfo>>>,
        reinspects: AtomicUsize,
        delay: Option<Duration>,
        /// Sleep only on the very first `inspect`, to stand in for one slow
        /// lookup among otherwise quick ones.
        first_delay: Mutex<Option<Duration>>,
    }

    impl FakePeerVerifier {
        /// Every connection is the genuine app (it still needs the Hello claim).
        pub fn always_app() -> Self {
            Self::scripted(Vec::new(), Some(app_info()))
        }

        /// Every connection is an ordinary local process.
        pub fn always_script() -> Self {
            Self::scripted(Vec::new(), Some(script_info()))
        }

        /// The n-th `inspect` gets `script[n]`; later ones get `fallback`.
        pub fn scripted(script: Vec<Option<PeerInfo>>, fallback: Option<PeerInfo>) -> Self {
            Self {
                script: Mutex::new(script.into()),
                fallback,
                reinspect_script: Mutex::new(VecDeque::new()),
                reinspects: AtomicUsize::new(0),
                delay: None,
                first_delay: Mutex::new(None),
            }
        }

        /// The n-th answer-time `reinspect` gets `script[n]`; later ones report
        /// the accepted peer unchanged.
        pub fn with_reinspect(self, script: Vec<Option<PeerInfo>>) -> Self {
            *self.reinspect_script.lock().unwrap() = script.into();
            self
        }

        /// How many answer-time re-inspections ran.
        pub fn reinspect_count(&self) -> usize {
            self.reinspects.load(Ordering::SeqCst)
        }

        /// Sleep `delay` (on the calling thread) before every answer.
        pub fn with_delay(mut self, delay: Duration) -> Self {
            self.delay = Some(delay);
            self
        }

        /// Sleep `delay` (on the calling thread) before the FIRST answer only;
        /// every later `inspect` is immediate.
        pub fn with_delay_on_first_inspect(self, delay: Duration) -> Self {
            *self.first_delay.lock().unwrap() = Some(delay);
            self
        }
    }

    impl PeerVerifier for FakePeerVerifier {
        fn inspect(&self, _fd: BorrowedFd<'_>, verify_code: bool) -> Option<PeerInfo> {
            let first = self.first_delay.lock().unwrap().take();
            if let Some(delay) = first {
                std::thread::sleep(delay);
            }
            if let Some(delay) = self.delay {
                std::thread::sleep(delay);
            }
            let next = self.script.lock().unwrap().pop_front();
            let mut info = next.unwrap_or_else(|| self.fallback.clone())?;
            if !verify_code {
                info.code = CodeIdentity::Unverified {
                    reason: UnverifiedReason::NotChecked,
                };
            }
            Some(info)
        }

        fn reinspect(&self, _fd: BorrowedFd<'_>, accepted: &PeerInfo) -> Option<PeerInfo> {
            self.reinspects.fetch_add(1, Ordering::SeqCst);
            let next = self.reinspect_script.lock().unwrap().pop_front();
            next.unwrap_or_else(|| Some(accepted.clone()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::{Path, PathBuf};

    // ── bundle_id_for_exe ─────────────────────────────────────────────────────

    /// `<root>/Fake.app/Contents/MacOS/Fake` with `plist_bytes` as Info.plist
    /// (or none). Returns the exe path.
    fn make_app(root: &Path, plist_bytes: Option<&[u8]>) -> PathBuf {
        let contents = root.join("Fake.app/Contents");
        fs::create_dir_all(contents.join("MacOS")).unwrap();
        let exe = contents.join("MacOS/Fake");
        fs::write(&exe, b"#!/bin/sh\n").unwrap();
        if let Some(bytes) = plist_bytes {
            fs::write(contents.join("Info.plist"), bytes).unwrap();
        }
        exe
    }

    fn xml_plist(body: &str) -> Vec<u8> {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
             <plist version=\"1.0\"><dict>{body}</dict></plist>\n"
        )
        .into_bytes()
    }

    #[test]
    fn the_bundle_identifier_is_read_from_an_xml_info_plist() {
        let dir = tempfile::tempdir().unwrap();
        let exe = make_app(
            dir.path(),
            Some(&xml_plist(
                "<key>CFBundleIdentifier</key><string>com.example.fake</string>",
            )),
        );
        assert_eq!(bundle_id_for_exe(&exe).as_deref(), Some("com.example.fake"));
    }

    #[test]
    fn the_bundle_identifier_is_read_from_a_binary_info_plist() {
        let dir = tempfile::tempdir().unwrap();
        let exe = make_app(dir.path(), None);
        let mut d = plist::Dictionary::new();
        d.insert(
            "CFBundleIdentifier".into(),
            plist::Value::String("com.example.binary".into()),
        );
        plist::Value::Dictionary(d)
            .to_file_binary(dir.path().join("Fake.app/Contents/Info.plist"))
            .unwrap();
        assert_eq!(
            bundle_id_for_exe(&exe).as_deref(),
            Some("com.example.binary")
        );
    }

    #[test]
    fn an_executable_outside_any_app_bundle_has_no_bundle_identifier() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("tool");
        fs::write(&exe, b"x").unwrap();
        // A sibling Info.plist must not be mistaken for a bundle's.
        fs::write(
            dir.path().join("Info.plist"),
            xml_plist("<key>CFBundleIdentifier</key><string>dev.nostromo.mac</string>"),
        )
        .unwrap();
        assert_eq!(bundle_id_for_exe(&exe), None);
        assert_eq!(bundle_id_for_exe(Path::new("/usr/bin/python3")), None);
        assert_eq!(bundle_id_for_exe(&std::env::current_exe().unwrap()), None);
    }

    #[test]
    fn an_app_with_no_info_plist_has_no_bundle_identifier() {
        let dir = tempfile::tempdir().unwrap();
        let exe = make_app(dir.path(), None);
        assert_eq!(bundle_id_for_exe(&exe), None);
    }

    #[test]
    fn an_app_with_an_unreadable_info_plist_has_no_bundle_identifier() {
        let dir = tempfile::tempdir().unwrap();
        let exe = make_app(dir.path(), Some(b"this is not a property list \x00\xff"));
        assert_eq!(bundle_id_for_exe(&exe), None);
    }

    #[test]
    fn an_info_plist_without_a_bundle_identifier_yields_none() {
        let dir = tempfile::tempdir().unwrap();
        let exe = make_app(
            dir.path(),
            Some(&xml_plist("<key>CFBundleName</key><string>Fake</string>")),
        );
        assert_eq!(bundle_id_for_exe(&exe), None);
    }

    #[test]
    fn an_info_plist_whose_bundle_identifier_is_not_a_string_yields_none() {
        let dir = tempfile::tempdir().unwrap();
        let exe = make_app(
            dir.path(),
            Some(&xml_plist(
                "<key>CFBundleIdentifier</key><integer>7</integer>",
            )),
        );
        assert_eq!(bundle_id_for_exe(&exe), None);
    }

    #[test]
    fn an_executable_inside_the_bundle_but_not_under_contents_macos_has_no_bundle_identifier() {
        let dir = tempfile::tempdir().unwrap();
        make_app(
            dir.path(),
            Some(&xml_plist(
                "<key>CFBundleIdentifier</key><string>dev.nostromo.mac</string>",
            )),
        );
        let helper = dir.path().join("Fake.app/Contents/Resources/tool");
        fs::create_dir_all(helper.parent().unwrap()).unwrap();
        fs::write(&helper, b"x").unwrap();
        assert_eq!(bundle_id_for_exe(&helper), None);
    }

    // ── classify_peer ─────────────────────────────────────────────────────────

    const ALL_REASONS: [UnverifiedReason; 13] = [
        UnverifiedReason::NotChecked,
        UnverifiedReason::NoPin,
        UnverifiedReason::BadPin,
        UnverifiedReason::NoToken,
        UnverifiedReason::NoSuchCode,
        UnverifiedReason::RequirementFailed,
        UnverifiedReason::WrongPath,
        UnverifiedReason::NoRuntime,
        UnverifiedReason::RuntimeNotEnforced,
        UnverifiedReason::GetTaskAllow,
        UnverifiedReason::Debugged,
        UnverifiedReason::NotValid,
        UnverifiedReason::Unsupported,
    ];

    fn peer(code: CodeIdentity) -> PeerInfo {
        PeerInfo {
            pid: 100,
            pidversion: 7,
            exe: PathBuf::from("/Applications/Nostromo.app/Contents/MacOS/Nostromo"),
            path_bundle_id: Some(APP_BUNDLE_ID.to_string()),
            code,
        }
    }

    fn pinned(identifier: &str) -> CodeIdentity {
        CodeIdentity::Pinned {
            identifier: identifier.to_string(),
        }
    }

    fn unverified(reason: UnverifiedReason) -> CodeIdentity {
        CodeIdentity::Unverified { reason }
    }

    #[test]
    fn only_a_mac_app_claim_from_code_pinned_as_the_app_is_the_operator() {
        let mut codes: Vec<(String, Option<CodeIdentity>)> = vec![
            ("no peer info".into(), None),
            ("pinned app".into(), Some(pinned(APP_BUNDLE_ID))),
            ("pinned qa".into(), Some(pinned(QA_BUNDLE_ID))),
            ("pinned other".into(), Some(pinned("com.example.other"))),
            (
                "pinned app-prefixed".into(),
                Some(pinned("dev.nostromo.mac.evil")),
            ),
            (
                "pinned app-suffix".into(),
                Some(pinned("xdev.nostromo.mac")),
            ),
            (
                "pinned upper-cased app".into(),
                Some(pinned("COM.HAMMER.NOSTROMO")),
            ),
            ("pinned empty".into(), Some(pinned(""))),
        ];
        for reason in ALL_REASONS {
            codes.push((format!("unverified {reason}"), Some(unverified(reason))));
        }
        let claims = [
            None,
            Some("mac_app"),
            Some("MAC_APP"),
            Some("mac_app "),
            Some(""),
            Some("ios_app"),
            Some("cli"),
        ];

        let mut operators = Vec::new();
        for (name, code) in &codes {
            let info = code.clone().map(peer);
            for claim in claims {
                for qa_mode in [false, true] {
                    if classify_peer(info.as_ref(), claim, qa_mode) == PeerTrust::OperatorApp {
                        operators.push((name.as_str(), claim, qa_mode));
                    } else {
                        assert_eq!(
                            classify_peer(info.as_ref(), claim, qa_mode),
                            PeerTrust::LocalOther
                        );
                    }
                }
            }
        }
        assert_eq!(
            operators,
            vec![
                ("pinned app", Some("mac_app"), false),
                ("pinned app", Some("mac_app"), true),
                ("pinned qa", Some("mac_app"), true),
            ],
            "exactly these (code, claim, qa_mode) combinations are the operator app"
        );
    }

    #[test]
    fn the_executables_path_and_its_info_plist_no_longer_decide_who_the_operator_is() {
        // A fake bundle: the right place, the right Info.plist, the wrong code.
        let fake = PeerInfo {
            pid: 1,
            pidversion: 1,
            exe: PathBuf::from("/Applications/Nostromo.app/Contents/MacOS/Nostromo"),
            path_bundle_id: Some(APP_BUNDLE_ID.to_string()),
            code: unverified(UnverifiedReason::RequirementFailed),
        };
        assert_eq!(
            classify_peer(Some(&fake), Some(MAC_APP_CLIENT_KIND), false),
            PeerTrust::LocalOther
        );
        assert_eq!(
            classify_peer(Some(&fake), Some(MAC_APP_CLIENT_KIND), true),
            PeerTrust::LocalOther
        );

        // The pinned code, run from anywhere and with no bundle around it. (`classify_peer`
        // trusts the code identity it is given; binding pinned code to the installed path
        // happens earlier, in `MacPeerVerifier::inspect`, which turns it into `WrongPath`.)
        let moved = PeerInfo {
            pid: 1,
            pidversion: 1,
            exe: PathBuf::from("/tmp/somewhere/else/a.out"),
            path_bundle_id: None,
            code: pinned(APP_BUNDLE_ID),
        };
        assert!(matches!(
            classify_peer(Some(&moved), Some(MAC_APP_CLIENT_KIND), false),
            PeerTrust::OperatorApp
        ));
        let odd = PeerInfo {
            path_bundle_id: Some("com.example.other".into()),
            ..moved
        };
        assert!(matches!(
            classify_peer(Some(&odd), Some(MAC_APP_CLIENT_KIND), false),
            PeerTrust::OperatorApp
        ));
    }

    #[test]
    fn an_unverified_reason_displays_as_its_name() {
        let names: Vec<String> = ALL_REASONS.iter().map(|r| r.to_string()).collect();
        assert_eq!(
            names,
            [
                "NotChecked",
                "NoPin",
                "BadPin",
                "NoToken",
                "NoSuchCode",
                "RequirementFailed",
                "WrongPath",
                "NoRuntime",
                "RuntimeNotEnforced",
                "GetTaskAllow",
                "Debugged",
                "NotValid",
                "Unsupported",
            ]
        );
    }

    // ── still_same_operator ───────────────────────────────────────────────────

    #[test]
    fn the_same_pinned_process_is_still_the_operator() {
        let accepted = peer(pinned(APP_BUNDLE_ID));
        assert!(still_same_operator(&accepted, Some(&accepted.clone())));
        // The path and the plist are diagnostics; they do not take part.
        let now = PeerInfo {
            exe: PathBuf::from("/elsewhere"),
            path_bundle_id: None,
            ..accepted.clone()
        };
        assert!(still_same_operator(&accepted, Some(&now)));
        // A QA-mode operator stays itself too.
        let qa = peer(pinned(QA_BUNDLE_ID));
        assert!(still_same_operator(&qa, Some(&qa.clone())));
    }

    #[test]
    fn anything_but_the_same_pinned_process_is_not_still_the_operator() {
        let accepted = peer(pinned(APP_BUNDLE_ID));
        let mut cases: Vec<(String, Option<PeerInfo>)> = vec![
            ("nobody found".into(), None),
            (
                "another pid (an fd sharer)".into(),
                Some(PeerInfo {
                    pid: accepted.pid + 1,
                    ..accepted.clone()
                }),
            ),
            (
                "a new pidversion (exec)".into(),
                Some(PeerInfo {
                    pidversion: accepted.pidversion + 1,
                    ..accepted.clone()
                }),
            ),
            (
                "pidversion 0 (no token)".into(),
                Some(PeerInfo {
                    pidversion: 0,
                    ..accepted.clone()
                }),
            ),
            (
                "another identifier".into(),
                Some(PeerInfo {
                    code: pinned(QA_BUNDLE_ID),
                    ..accepted.clone()
                }),
            ),
            (
                "another pid and pidversion".into(),
                Some(PeerInfo {
                    pid: accepted.pid + 1,
                    pidversion: accepted.pidversion + 1,
                    ..accepted.clone()
                }),
            ),
        ];
        for reason in ALL_REASONS {
            cases.push((
                format!("now {reason}"),
                Some(PeerInfo {
                    code: unverified(reason),
                    ..accepted.clone()
                }),
            ));
        }
        for (what, now) in &cases {
            assert!(
                !still_same_operator(&accepted, now.as_ref()),
                "{what} must not still be the operator"
            );
        }

        // An accepted peer that was never pinned can never be "still" it.
        for reason in ALL_REASONS {
            let was = PeerInfo {
                code: unverified(reason),
                ..accepted.clone()
            };
            assert!(
                !still_same_operator(&was, Some(&accepted)),
                "accepted as {reason}"
            );
            assert!(
                !still_same_operator(&was, Some(&was.clone())),
                "accepted and now {reason}"
            );
        }
    }

    // ── claim_diagnostic ──────────────────────────────────────────────────────

    const FIX: &str = "run make mac-install (installs, signs and pins the app)";

    #[test]
    fn a_genuine_bundle_without_a_claim_is_diagnosed_as_an_old_app() {
        let info = PeerInfo {
            path_bundle_id: Some(APP_BUNDLE_ID.into()),
            ..peer(unverified(UnverifiedReason::NotChecked))
        };
        let trust = classify_peer(Some(&info), None, false);
        assert_eq!(
            claim_diagnostic(Some(&info), None, trust).as_deref(),
            Some("genuine bundle, no mac_app claim: old app? reinstall app and daemon together")
        );
    }

    #[test]
    fn a_refused_mac_app_claim_is_diagnosed_with_its_reason_and_the_fix() {
        let special = [
            UnverifiedReason::RuntimeNotEnforced,
            UnverifiedReason::WrongPath,
        ];
        for reason in ALL_REASONS.into_iter().filter(|r| !special.contains(r)) {
            let info = peer(unverified(reason));
            let trust = classify_peer(Some(&info), Some(MAC_APP_CLIENT_KIND), false);
            assert_eq!(
                claim_diagnostic(Some(&info), Some(MAC_APP_CLIENT_KIND), trust),
                Some(format!("mac_app claim refused: {reason}; {FIX}"))
            );
        }

        // Nobody identifiable, or pinned under an identifier this daemon does
        // not accept: still refused, still told how to fix it.
        let none =
            claim_diagnostic(None, Some(MAC_APP_CLIENT_KIND), PeerTrust::LocalOther).unwrap();
        assert!(
            none.starts_with("mac_app claim refused: ") && none.ends_with(FIX),
            "{none}"
        );
        let qa = peer(pinned(QA_BUNDLE_ID));
        let trust = classify_peer(Some(&qa), Some(MAC_APP_CLIENT_KIND), false);
        let text = claim_diagnostic(Some(&qa), Some(MAC_APP_CLIENT_KIND), trust).unwrap();
        assert!(
            text.starts_with("mac_app claim refused: ")
                && text.contains(QA_BUNDLE_ID)
                && text.ends_with(FIX),
            "{text}"
        );
    }

    #[test]
    fn a_host_that_does_not_enforce_the_runtime_is_diagnosed_without_a_reinstall_fix() {
        let info = peer(unverified(UnverifiedReason::RuntimeNotEnforced));
        let trust = classify_peer(Some(&info), Some(MAC_APP_CLIENT_KIND), false);
        let text = claim_diagnostic(Some(&info), Some(MAC_APP_CLIENT_KIND), trust).unwrap();
        assert_eq!(
            text,
            "mac_app claim refused: RuntimeNotEnforced; SIP disabled or runtime not enforced: operator app cannot answer"
        );
        // Never advice to turn a protection off.
        assert!(!text.to_lowercase().contains("disable "), "{text}");
    }

    #[test]
    fn pinned_code_at_the_wrong_path_is_diagnosed_with_the_expected_path_the_override_and_where_it_ran(
    ) {
        let info = PeerInfo {
            exe: PathBuf::from("/tmp/evil/Nostromo"),
            path_bundle_id: None,
            ..peer(unverified(UnverifiedReason::WrongPath))
        };
        let trust = classify_peer(Some(&info), Some(MAC_APP_CLIENT_KIND), false);
        assert_eq!(trust, PeerTrust::LocalOther);
        let text = claim_diagnostic(Some(&info), Some(MAC_APP_CLIENT_KIND), trust).unwrap();
        assert!(
            text.starts_with("mac_app claim refused: WrongPath"),
            "{text}"
        );
        assert!(
            text.contains(INSTALLED_APP_EXE),
            "names the installed path: {text}"
        );
        assert!(
            text.contains(APP_PATH_ENV),
            "names the override variable: {text}"
        );
        assert!(
            text.contains("/tmp/evil/Nostromo"),
            "names where the peer actually ran: {text}"
        );
    }

    // ── check_status_flags ────────────────────────────────────────────────────

    /// The installed recipe on a SIP-enabled host (spike, macOS 26.5.1).
    const ENFORCED_RUNTIME: u32 = 0x2201_1311;
    /// The same recipe on a SIP-disabled host (GitHub macos-26 runner).
    const UNENFORCED_RUNTIME: u32 = 0x2201_0001;

    #[test]
    fn an_enforced_hardened_runtime_passes() {
        assert_eq!(check_status_flags(ENFORCED_RUNTIME), Ok(()));
        // CS_FORCED_LV (0x10) is not required.
        assert_eq!(check_status_flags(ENFORCED_RUNTIME & !0x10), Ok(()));
    }

    #[test]
    fn a_runtime_the_host_does_not_enforce_is_refused() {
        assert_eq!(
            check_status_flags(UNENFORCED_RUNTIME),
            Err(UnverifiedReason::RuntimeNotEnforced)
        );
        for missing in [cs::HARD, cs::KILL, cs::ENFORCEMENT] {
            assert_eq!(
                check_status_flags(ENFORCED_RUNTIME & !missing),
                Err(UnverifiedReason::RuntimeNotEnforced),
                "missing {missing:#x}"
            );
        }
    }

    #[test]
    fn the_other_status_refusals_still_hold() {
        assert_eq!(
            check_status_flags(ENFORCED_RUNTIME & !cs::VALID),
            Err(UnverifiedReason::NotValid)
        );
        // Ad-hoc without the runtime (spike: 0x22000201).
        assert_eq!(
            check_status_flags(0x2200_0201),
            Err(UnverifiedReason::NoRuntime)
        );
        // The runtime with get-task-allow (spike: 0x22011315).
        assert_eq!(
            check_status_flags(0x2201_1315),
            Err(UnverifiedReason::GetTaskAllow)
        );
        assert_eq!(
            check_status_flags(ENFORCED_RUNTIME | cs::DEBUGGED),
            Err(UnverifiedReason::Debugged)
        );
    }

    #[test]
    fn the_operator_and_ordinary_peers_get_no_diagnostic() {
        let app = peer(pinned(APP_BUNDLE_ID));
        let trust = classify_peer(Some(&app), Some(MAC_APP_CLIENT_KIND), false);
        assert!(matches!(trust, PeerTrust::OperatorApp));
        assert_eq!(
            claim_diagnostic(Some(&app), Some(MAC_APP_CLIENT_KIND), trust),
            None
        );

        let script = PeerInfo {
            exe: PathBuf::from("/usr/bin/python3"),
            path_bundle_id: None,
            ..peer(unverified(UnverifiedReason::NotChecked))
        };
        assert_eq!(
            claim_diagnostic(Some(&script), None, PeerTrust::LocalOther),
            None
        );
        assert_eq!(claim_diagnostic(None, None, PeerTrust::LocalOther), None);
        assert_eq!(
            claim_diagnostic(Some(&script), Some("cli"), PeerTrust::LocalOther),
            None
        );
    }

    // ── the installed-path binding ────────────────────────────────────────────

    /// A regular file `<dir>/<name>` with `contents`.
    fn file(dir: &Path, name: &str, contents: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, contents).unwrap();
        path
    }

    /// The peer image the kernel would report for a process running `installed`.
    fn image_of(installed: &InstalledApp) -> PeerImage {
        PeerImage {
            path: installed.path.clone(),
            id: Some(installed.id),
        }
    }

    #[test]
    fn the_installed_app_is_known_by_the_kernels_path_and_the_files_identity() {
        use std::os::unix::fs::MetadataExt;
        let dir = tempfile::tempdir().unwrap();
        let exe = file(dir.path(), "app", "x");
        let meta = fs::metadata(&exe).unwrap();
        let known = installed_app(&exe).unwrap();
        assert_eq!(
            known.id,
            FileId {
                dev: device_of(&meta),
                ino: meta.ino()
            }
        );
        assert_eq!(
            known.path,
            fs::canonicalize(&exe).unwrap(),
            "the kernel's spelling names no symlink"
        );

        // Named through a symlink or a `..` spelling: the same installed app.
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&exe, &link).unwrap();
        assert_eq!(installed_app(&link), Some(known.clone()));
        let dotted = dir
            .path()
            .join("../")
            .join(dir.path().file_name().unwrap())
            .join("app");
        assert_eq!(installed_app(&dotted), Some(known));
    }

    #[test]
    fn two_different_files_are_not_the_same_installed_app_even_with_identical_contents() {
        let dir = tempfile::tempdir().unwrap();
        let a = installed_app(&file(dir.path(), "a", "same bytes")).unwrap();
        let b = installed_app(&file(dir.path(), "b", "same bytes")).unwrap();
        assert_ne!(a.id, b.id);
        assert!(!is_installed_app(&image_of(&a), &b));
        assert!(!is_installed_app(&image_of(&b), &a));
    }

    #[test]
    fn nothing_is_installed_at_a_missing_dangling_or_non_file_path() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        assert_eq!(installed_app(&missing), None);
        let dangling = dir.path().join("dangling");
        std::os::unix::fs::symlink(&missing, &dangling).unwrap();
        assert_eq!(installed_app(&dangling), None);
        assert_eq!(
            installed_app(dir.path()),
            None,
            "a directory is not an executable"
        );
    }

    #[test]
    fn an_image_is_the_installed_app_only_when_both_its_raw_path_and_its_identity_match() {
        let dir = tempfile::tempdir().unwrap();
        let installed = installed_app(&file(dir.path(), "installed", "app")).unwrap();
        let other = installed_app(&file(dir.path(), "other", "app")).unwrap();

        assert!(is_installed_app(&image_of(&installed), &installed));
        // The right path, another file (the installed file was replaced, or the path lies).
        assert!(!is_installed_app(
            &PeerImage {
                path: installed.path.clone(),
                id: Some(other.id)
            },
            &installed
        ));
        // The right path, identity unknown: a path alone never decides.
        assert!(!is_installed_app(
            &PeerImage {
                path: installed.path.clone(),
                id: None
            },
            &installed
        ));
        // The installed file's identity, another path (a hard link, a symlink spelling).
        assert!(!is_installed_app(
            &PeerImage {
                path: other.path.clone(),
                id: Some(installed.id)
            },
            &installed
        ));
    }

    #[test]
    fn a_path_the_peer_names_is_compared_as_bytes_and_never_resolved_through_the_filesystem() {
        // The swap-race defence in miniature: a peer-reported path that merely RESOLVES to the
        // installed app (a symlink to it, or a `..` spelling) is not the installed path. If
        // the verifier canonicalised the peer's path, each of these would pass.
        let dir = tempfile::tempdir().unwrap();
        let installed = installed_app(&file(dir.path(), "installed", "app")).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&installed.path, &link).unwrap();
        let dotted = dir
            .path()
            .join("../")
            .join(dir.path().file_name().unwrap())
            .join("installed");
        for peer_path in [link, dotted] {
            let image = PeerImage {
                path: peer_path.clone(),
                id: Some(installed.id),
            };
            assert!(
                !is_installed_app(&image, &installed),
                "{}",
                peer_path.display()
            );
        }
    }

    #[test]
    fn pinned_code_is_accepted_only_as_the_installed_app() {
        let dir = tempfile::tempdir().unwrap();
        let exe = file(dir.path(), "installed", "app");
        let installed = installed_app(&exe).unwrap();
        let elsewhere = installed_app(&file(dir.path(), "elsewhere", "app")).unwrap();
        let verifier = MacPeerVerifier::with_app_exe(dir.path().join(PIN_FILE_NAME), &exe);
        assert_eq!(verifier.app_exe(), exe.as_path());

        assert_eq!(
            verifier.bind_to_installed_app(pinned(APP_BUNDLE_ID), &image_of(&installed)),
            pinned(APP_BUNDLE_ID)
        );
        assert_eq!(
            verifier.bind_to_installed_app(pinned(APP_BUNDLE_ID), &image_of(&elsewhere)),
            unverified(UnverifiedReason::WrongPath)
        );
        let right_path_wrong_file = PeerImage {
            path: installed.path.clone(),
            id: Some(elsewhere.id),
        };
        assert_eq!(
            verifier.bind_to_installed_app(pinned(APP_BUNDLE_ID), &right_path_wrong_file),
            unverified(UnverifiedReason::WrongPath)
        );
        // Whatever the identifier: the binding does not care which pinned identifier it is.
        assert_eq!(
            verifier.bind_to_installed_app(pinned(QA_BUNDLE_ID), &image_of(&elsewhere)),
            unverified(UnverifiedReason::WrongPath)
        );
    }

    #[test]
    fn the_installed_app_is_looked_at_on_every_check() {
        let dir = tempfile::tempdir().unwrap();
        let exe = file(dir.path(), "installed", "app");
        let before = installed_app(&exe).unwrap();
        let verifier = MacPeerVerifier::with_app_exe(dir.path().join(PIN_FILE_NAME), &exe);
        assert_eq!(
            verifier.bind_to_installed_app(pinned(APP_BUNDLE_ID), &image_of(&before)),
            pinned(APP_BUNDLE_ID)
        );

        // The installed file is replaced by another one at the same path: the image that
        // was the app a moment ago is not any more. The replacement is created FIRST and
        // renamed over the original, so the two files coexist and their inodes differ.
        // (Removing the original and writing a new file at the same path lets a filesystem
        // such as the ext4 CI runner hand the new file the freed inode: the identity would
        // then be unchanged and the binding rightly could not tell them apart.)
        let replacement = file(dir.path(), "replacement", "replacement");
        fs::rename(&replacement, &exe).unwrap();
        assert_ne!(
            installed_app(&exe).unwrap().id,
            before.id,
            "the replacement must be a different file"
        );
        assert_eq!(
            verifier.bind_to_installed_app(pinned(APP_BUNDLE_ID), &image_of(&before)),
            unverified(UnverifiedReason::WrongPath)
        );
    }

    /// The ORIGINAL (vulnerable) comparison, kept only so the test below can show the
    /// scenario really defeats it: it canonicalised the path string recorded from the
    /// peer, at compare time, against the live filesystem (`git show 0697a10~1`).
    fn legacy_same_file(a: &Path, b: &Path) -> bool {
        match (fs::canonicalize(a), fs::canonicalize(b)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
    }

    /// Deterministic form of the directory-swap race (the thread-loop form is
    /// `tests/peer_code_identity_macos.rs`). The race window is "between the kernel
    /// path read and the comparison"; here the swap happens exactly there, so there is
    /// nothing left to chance and it runs on every platform.
    #[test]
    fn a_directory_swap_between_reading_the_peers_path_and_the_comparison_never_makes_it_the_app() {
        let root = tempfile::tempdir().unwrap();
        let installed_dir = root.path().join("installed");
        let attacker_dir = root.path().join("x");
        fs::create_dir(&installed_dir).unwrap();
        fs::create_dir(&attacker_dir).unwrap();
        let installed_exe = file(&installed_dir, "Nostromo", "same bytes");
        let attacker_exe = file(&attacker_dir, "Nostromo", "same bytes");
        let verifier =
            MacPeerVerifier::with_app_exe(root.path().join(PIN_FILE_NAME), &installed_exe);
        let installed = installed_app(&installed_exe).unwrap();

        // Step 1, "inspect": the kernel's one report of the attacker's running image (read
        // BEFORE the swap, as the verifier does), recorded as plain values.
        let attacker = installed_app(&attacker_exe).unwrap();
        let image = image_of(&attacker);
        assert_eq!(
            verifier.bind_to_installed_app(pinned(APP_BUNDLE_ID), &image),
            unverified(UnverifiedReason::WrongPath),
            "standing still, the attacker is not the app"
        );

        // The swap, in the window: the attacker's directory is exchanged for a symlink to
        // the installed app's directory (what `renamex_np(RENAME_SWAP)` does atomically).
        fs::rename(&attacker_dir, root.path().join("x-moved")).unwrap();
        std::os::unix::fs::symlink(&installed_dir, &attacker_dir).unwrap();

        // The scenario is real: the path string recorded for the attacker now RESOLVES to
        // the installed binary, so a comparison that resolves it is fooled (the old check).
        assert!(
            legacy_same_file(&image.path, &installed_exe),
            "the swap must make the recorded path resolve to the installed app, or this test proves nothing"
        );

        // Step 2, the comparison: refused. The raw path differs from the installed
        // app's, and the identity recorded at step 1 is the attacker's, not the app's.
        assert!(!is_installed_app(&image, &installed));
        assert_eq!(
            verifier.bind_to_installed_app(pinned(APP_BUNDLE_ID), &image),
            unverified(UnverifiedReason::WrongPath)
        );
        // And as every re-check does, with the installed app looked at afresh.
        assert_eq!(
            verifier.bind_to_installed_app(pinned(QA_BUNDLE_ID), &image),
            unverified(UnverifiedReason::WrongPath)
        );
    }

    #[test]
    fn pinned_code_whose_installed_app_is_missing_is_refused_as_wrong_path() {
        let dir = tempfile::tempdir().unwrap();
        let somewhere = installed_app(&file(dir.path(), "peer", "x")).unwrap();
        let verifier = MacPeerVerifier::with_app_exe(
            dir.path().join(PIN_FILE_NAME),
            dir.path().join("not-installed"),
        );
        assert_eq!(
            verifier.bind_to_installed_app(pinned(APP_BUNDLE_ID), &image_of(&somewhere)),
            unverified(UnverifiedReason::WrongPath)
        );
    }

    #[test]
    fn code_that_is_not_pinned_passes_through_the_binding_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let exe = file(dir.path(), "installed", "app");
        let installed = installed_app(&exe).unwrap();
        let elsewhere = installed_app(&file(dir.path(), "elsewhere", "app")).unwrap();
        let verifier = MacPeerVerifier::with_app_exe(dir.path().join(PIN_FILE_NAME), &exe);
        for reason in ALL_REASONS {
            // At the right place and at the wrong one: the original refusal is kept, never
            // replaced (a WrongPath would hide why the code was really refused).
            for installed in [&installed, &elsewhere] {
                assert_eq!(
                    verifier.bind_to_installed_app(unverified(reason), &image_of(installed)),
                    unverified(reason),
                    "{reason}"
                );
            }
        }
    }

    #[test]
    fn by_default_the_app_must_run_from_the_installed_applications_path() {
        let verifier = MacPeerVerifier::new("/nonexistent/operator-app.pin");
        assert_eq!(verifier.app_exe(), Path::new(INSTALLED_APP_EXE));
        assert_eq!(
            INSTALLED_APP_EXE,
            "/Applications/Nostromo.app/Contents/MacOS/Nostromo"
        );
        assert_eq!(
            verifier.pin_path(),
            Path::new("/nonexistent/operator-app.pin")
        );
        assert_eq!(APP_PATH_ENV, "NOSTROMO_OPERATOR_APP_PATH");
    }

    #[test]
    fn the_installed_path_can_be_overridden_for_a_dev_install() {
        let verifier = MacPeerVerifier::with_app_exe("/p/pin", "/dev/install/Nostromo");
        assert_eq!(verifier.app_exe(), Path::new("/dev/install/Nostromo"));
        assert_eq!(verifier.pin_path(), Path::new("/p/pin"));
    }

    // ── the pin ───────────────────────────────────────────────────────────────

    const H1: &str = "0123456789abcdef0123456789abcdef01234567";
    const H2: &str = "fedcba9876543210fedcba9876543210fedcba98";

    #[test]
    fn a_pin_with_comments_blank_lines_and_one_cdhash_parses() {
        let text = format!(
            "# written by make mac-install\n\n   \nidentifier dev.nostromo.mac\n  # arm64\n  cdhash {H1}  \n\n"
        );
        let pin = OperatorPin::parse(&text).unwrap();
        assert_eq!(pin.identifier(), "dev.nostromo.mac");
        assert_eq!(pin.cdhashes(), [H1.to_string()]);
    }

    #[test]
    fn a_pin_with_two_cdhashes_keeps_both_in_order_and_lower_cases_them() {
        let text = format!(
            "cdhash {}\nidentifier dev.nostromo.mac.qa\ncdhash {H2}\n",
            H1.to_ascii_uppercase()
        );
        let pin = OperatorPin::parse(&text).unwrap();
        assert_eq!(pin.identifier(), "dev.nostromo.mac.qa");
        assert_eq!(pin.cdhashes(), [H1.to_string(), H2.to_string()]);
    }

    #[test]
    fn a_malformed_pin_is_a_bad_pin() {
        let id = "identifier dev.nostromo.mac";
        let ok = format!("cdhash {H1}");
        let cases: Vec<(&str, String)> = vec![
            ("empty", String::new()),
            ("only blank lines", "\n\n  \n".into()),
            ("only comments", "# a\n# b\n".into()),
            ("no cdhash", format!("{id}\n")),
            ("no identifier", format!("{ok}\n")),
            ("duplicate identifier", format!("{id}\n{id}\n{ok}\n")),
            (
                "two different identifiers",
                format!("{id}\nidentifier com.example.other\n{ok}\n"),
            ),
            ("bad hex", format!("{id}\ncdhash {}g\n", &H1[..39])),
            ("cdhash too short", format!("{id}\ncdhash {}\n", &H1[..39])),
            ("cdhash too long", format!("{id}\ncdhash {H1}0\n")),
            ("a full sha256", format!("{id}\ncdhash {H1}{}\n", &H2[..24])),
            (
                "a good and a bad cdhash",
                format!("{id}\n{ok}\ncdhash xyz\n"),
            ),
            ("unknown key", format!("{id}\n{ok}\nteam ABCDE12345\n")),
            ("key without value", format!("{id}\n{ok}\ncdhash\n")),
            ("identifier without value", format!("identifier\n{ok}\n")),
            (
                "extra token after identifier",
                format!("{id} extra\n{ok}\n"),
            ),
            ("extra token after cdhash", format!("{id}\n{ok} extra\n")),
            (
                "trailing comment on a line",
                format!("{id}\n{ok} # arm64\n"),
            ),
            (
                "identifier with a quote",
                format!("identifier dev.nostromo\"mac\n{ok}\n"),
            ),
            (
                "identifier closing the quote",
                format!("identifier dev.nostromo.mac\")or(anchor\n{ok}\n"),
            ),
            (
                "quoted identifier with a space",
                format!("identifier \"dev.nostromo mac\"\n{ok}\n"),
            ),
            (
                "identifier with a backslash",
                format!("identifier dev\\nostromo\n{ok}\n"),
            ),
            (
                "identifier with parentheses",
                format!("identifier dev.nostromo.(mac)\n{ok}\n"),
            ),
            (
                "key upper-cased",
                format!("IDENTIFIER dev.nostromo.mac\n{ok}\n"),
            ),
        ];
        for (what, text) in cases {
            assert_eq!(
                OperatorPin::parse(&text),
                Err(UnverifiedReason::BadPin),
                "{what}: {text:?}"
            );
        }
    }

    #[test]
    fn a_pins_requirement_names_the_identifier_and_every_cdhash() {
        let one =
            OperatorPin::parse(&format!("identifier dev.nostromo.mac\ncdhash {H1}\n")).unwrap();
        assert_eq!(
            one.requirement(),
            format!("identifier \"dev.nostromo.mac\" and (cdhash H\"{H1}\")")
        );

        let two = OperatorPin::parse(&format!(
            "identifier dev.nostromo.mac\ncdhash {}\ncdhash {H2}\n",
            H1.to_ascii_uppercase()
        ))
        .unwrap();
        assert_eq!(
            two.requirement(),
            format!("identifier \"dev.nostromo.mac\" and (cdhash H\"{H1}\" or cdhash H\"{H2}\")")
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_pins_requirement_compiles_as_a_code_requirement() {
        use security_framework::os::macos::code_signing::SecRequirement;
        for text in [
            format!("identifier dev.nostromo.mac\ncdhash {H1}\n"),
            format!("identifier dev.nostromo.mac.qa\ncdhash {H1}\ncdhash {H2}\n"),
        ] {
            let req = OperatorPin::parse(&text).unwrap().requirement();
            assert!(
                req.parse::<SecRequirement>().is_ok(),
                "the Security framework must accept {req:?}"
            );
        }
    }

    fn write_pin(dir: &Path, mode: u32, text: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(PIN_FILE_NAME);
        fs::write(&path, text).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    fn good_pin_text() -> String {
        format!("identifier dev.nostromo.mac\ncdhash {H1}\n")
    }

    #[test]
    fn loading_a_missing_pin_is_no_pin() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            OperatorPin::load(&dir.path().join(PIN_FILE_NAME)),
            Err(UnverifiedReason::NoPin)
        );
    }

    #[test]
    fn loading_a_private_well_formed_pin_succeeds() {
        for mode in [0o600, 0o644, 0o400] {
            let dir = tempfile::tempdir().unwrap();
            let pin = OperatorPin::load(&write_pin(dir.path(), mode, &good_pin_text()))
                .unwrap_or_else(|e| panic!("mode {mode:o}: {e}"));
            assert_eq!(pin.identifier(), APP_BUNDLE_ID);
            assert_eq!(pin.cdhashes(), [H1.to_string()]);
        }
    }

    #[test]
    fn loading_a_group_or_world_writable_pin_is_a_bad_pin() {
        for mode in [0o620, 0o602, 0o622, 0o666, 0o777] {
            let dir = tempfile::tempdir().unwrap();
            let path = write_pin(dir.path(), mode, &good_pin_text());
            assert_eq!(
                OperatorPin::load(&path),
                Err(UnverifiedReason::BadPin),
                "mode {mode:o}"
            );
        }
    }

    #[test]
    fn loading_a_malformed_unreadable_or_non_file_pin_is_a_bad_pin() {
        let dir = tempfile::tempdir().unwrap();
        let malformed = write_pin(dir.path(), 0o600, "identifier dev.nostromo.mac\n");
        assert_eq!(OperatorPin::load(&malformed), Err(UnverifiedReason::BadPin));

        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join(PIN_FILE_NAME)).unwrap();
        assert_eq!(
            OperatorPin::load(&dir.path().join(PIN_FILE_NAME)),
            Err(UnverifiedReason::BadPin),
            "a directory"
        );

        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } != 0 {
            let dir = tempfile::tempdir().unwrap();
            let unreadable = write_pin(dir.path(), 0o000, &good_pin_text());
            assert_eq!(
                OperatorPin::load(&unreadable),
                Err(UnverifiedReason::BadPin),
                "mode 000"
            );
        }
    }

    #[test]
    fn loading_a_pin_owned_by_another_user_is_a_bad_pin() {
        // A root-owned, world-readable, not-writable system file. (Its content
        // is not a pin either, so run as root this still holds, by the parse;
        // a same-content foreign-owned file cannot be made without root.)
        assert_eq!(
            OperatorPin::load(Path::new("/etc/hosts")),
            Err(UnverifiedReason::BadPin)
        );
    }

    // ── the audit token and the real verifier, on a self-connection ───────────

    /// A connected pair over a real listening socket: (accepted end, client end).
    #[cfg(target_os = "macos")]
    fn self_connection(
        dir: &Path,
    ) -> (
        std::os::unix::net::UnixStream,
        std::os::unix::net::UnixStream,
    ) {
        let path = dir.join("s.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let client = std::os::unix::net::UnixStream::connect(&path).unwrap();
        let (accepted, _) = listener.accept().unwrap();
        (accepted, client)
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_self_connections_audit_token_names_this_process() {
        use std::os::fd::AsFd;
        let dir = tempfile::tempdir().unwrap();
        let (accepted, _client) = self_connection(dir.path());
        let token =
            audit_token(accepted.as_fd()).expect("LOCAL_PEERTOKEN must answer for a live peer");
        assert_eq!(token.pid(), std::process::id() as i32);
        assert_ne!(
            token.pidversion(),
            0,
            "a live process has a nonzero pidversion"
        );
        assert_eq!(token.pid(), token.0[5] as i32);
        assert_eq!(token.pidversion(), token.0[7]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_kernel_reports_this_processs_image_as_a_raw_path_and_the_identity_of_that_file() {
        use std::os::unix::fs::MetadataExt;
        let exe = fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
        let meta = fs::metadata(&exe).unwrap();

        let image = peer_image(std::process::id() as i32).expect("this process has an image");
        assert_eq!(image.path, exe, "proc_pidpath names no symlink");
        assert_eq!(
            image.id,
            Some(FileId {
                dev: device_of(&meta),
                ino: meta.ino()
            })
        );
        // ...and the installed-app side speaks the same spelling for the same file.
        let known = installed_app(&exe).unwrap();
        assert!(is_installed_app(&image, &known));
        // A process that does not exist has no image.
        assert_eq!(peer_image(i32::MAX), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_real_verifier_checks_code_only_when_asked_and_reports_a_missing_pin() {
        use std::os::fd::AsFd;
        let dir = tempfile::tempdir().unwrap();
        let (accepted, _client) = self_connection(dir.path());
        let verifier = MacPeerVerifier::new(dir.path().join(PIN_FILE_NAME));
        let token = audit_token(accepted.as_fd()).unwrap();

        let unchecked = verifier
            .inspect(accepted.as_fd(), false)
            .expect("the peer is this process");
        assert_eq!(unchecked.pid, std::process::id() as i32);
        assert_eq!(unchecked.pidversion, token.pidversion());
        assert_eq!(
            unchecked.code,
            CodeIdentity::Unverified {
                reason: UnverifiedReason::NotChecked
            }
        );
        assert_eq!(
            unchecked.path_bundle_id, None,
            "the test binary is in no app bundle"
        );
        assert_eq!(
            fs::canonicalize(&unchecked.exe).unwrap(),
            fs::canonicalize(std::env::current_exe().unwrap()).unwrap()
        );

        let checked = verifier.inspect(accepted.as_fd(), true).unwrap();
        assert_eq!(
            checked.code,
            CodeIdentity::Unverified {
                reason: UnverifiedReason::NoPin
            }
        );
        assert_eq!(
            (checked.pid, checked.pidversion),
            (unchecked.pid, unchecked.pidversion)
        );

        // The default re-inspection is a full check.
        let again = verifier.reinspect(accepted.as_fd(), &checked).unwrap();
        assert_eq!(
            again.code,
            CodeIdentity::Unverified {
                reason: UnverifiedReason::NoPin
            }
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_real_verifier_reads_the_pin_on_every_check() {
        use std::os::fd::AsFd;
        let dir = tempfile::tempdir().unwrap();
        let (accepted, _client) = self_connection(dir.path());
        let verifier = MacPeerVerifier::new(dir.path().join(PIN_FILE_NAME));
        let code = |v: &MacPeerVerifier| v.inspect(accepted.as_fd(), true).unwrap().code;

        assert_eq!(code(&verifier), unverified(UnverifiedReason::NoPin));
        // A badly permissioned pin appears: BadPin, without a new verifier.
        let path = write_pin(dir.path(), 0o622, &good_pin_text());
        assert_eq!(code(&verifier), unverified(UnverifiedReason::BadPin));
        // Fixed: now the check runs, and this test binary is not the pinned app.
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            code(&verifier),
            unverified(UnverifiedReason::RequirementFailed)
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn verifying_this_test_binary_against_a_foreign_pin_fails_the_requirement() {
        use std::os::fd::AsFd;
        let dir = tempfile::tempdir().unwrap();
        let (accepted, _client) = self_connection(dir.path());
        let token = audit_token(accepted.as_fd()).unwrap();
        let pin = OperatorPin::parse(&good_pin_text()).unwrap();
        assert_eq!(
            verify_code(&token, &pin),
            unverified(UnverifiedReason::RequirementFailed)
        );
    }

    // ── T-AP1-1: only classify_peer may mint the operator ────────────────────

    /// Every `.rs` file under `dir`, recursively.
    fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                rust_files(&path, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }

    /// Is this occurrence of the token a pattern or a comparison rather than a
    /// construction?
    fn is_pattern_use(line: &str, token: &str) -> bool {
        let trimmed = line.trim();
        let Some(at) = line.find(token) else {
            return true;
        };
        if line.contains("matches!") {
            return true;
        }
        let before = line[..at].trim_end();
        if before.ends_with("==") || before.ends_with("!=") {
            return true;
        }
        let after = line[at + token.len()..].trim_start();
        if after.starts_with("==") || after.starts_with("!=") {
            return true;
        }
        // `PeerTrust::OperatorApp | PeerTrust::LocalOther => ...`: the token is
        // on the pattern side of the arrow. `x => PeerTrust::OperatorApp` is a
        // construction.
        if let Some(arrow) = line.find("=>") {
            return at < arrow;
        }
        // A pattern alternation split across lines.
        trimmed.starts_with('|') || trimmed.ends_with('|') || after.starts_with('|')
    }

    #[test]
    fn nothing_but_peer_verify_constructs_the_operator_trust() {
        const TOKEN: &str = "PeerTrust::OperatorApp";
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let own = src.join("ipc/peer_verify.rs");
        let mut files = Vec::new();
        rust_files(&src, &mut files);
        assert!(
            files.len() > 20,
            "sanity: the walk must find the crate's sources"
        );

        let mut offenders = Vec::new();
        for file in files.into_iter().filter(|f| *f != own) {
            let text = fs::read_to_string(&file).unwrap();
            let production = text.split("#[cfg(test)]").next().unwrap();
            for (n, line) in production.lines().enumerate() {
                if line.trim_start().starts_with("//") || !line.contains(TOKEN) {
                    continue;
                }
                if !is_pattern_use(line, TOKEN) {
                    offenders.push(format!("{}:{}: {}", file.display(), n + 1, line.trim()));
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "only classify_peer may produce PeerTrust::OperatorApp:\n{}",
            offenders.join("\n")
        );
    }

    #[test]
    fn the_operator_construction_scan_tells_patterns_from_constructions() {
        const T: &str = "PeerTrust::OperatorApp";
        for pattern in [
            "            PeerTrust::OperatorApp | PeerTrust::LocalOther => false,",
            "        PeerTrust::OperatorApp => true,",
            "        if trust == PeerTrust::OperatorApp {",
            "        if trust != PeerTrust::OperatorApp {",
            "        assert!(matches!(trust, PeerTrust::OperatorApp));",
            "            | PeerTrust::OperatorApp",
        ] {
            assert!(
                is_pattern_use(pattern, T),
                "should be a pattern use: {pattern}"
            );
        }
        for construction in [
            "        PeerTrust::OperatorApp",
            "        let t = PeerTrust::OperatorApp;",
            "        trust: PeerTrust::OperatorApp,",
            "            Some(_) => PeerTrust::OperatorApp,",
            "        return PeerTrust::OperatorApp;",
        ] {
            assert!(
                !is_pattern_use(construction, T),
                "should be a construction: {construction}"
            );
        }
    }

    // ── DM3: the trust anchor (a distributed build trusts its own team) ───────

    const GOOD_TEAM: &str = "ABCDE12345";

    fn own_team(team_id: Option<&str>) -> TrustAnchor {
        TrustAnchor::OwnTeam {
            identifier: APP_BUNDLE_ID.to_string(),
            team_id: team_id.map(str::to_string),
        }
    }

    /// Team ids that must never enter a requirement, each with why.
    fn malformed_team_ids() -> Vec<(&'static str, String)> {
        vec![
            ("empty", String::new()),
            ("9 characters", "ABCDE1234".into()),
            ("11 characters", "ABCDE123456".into()),
            ("lower case", "abcde12345".into()),
            ("one lower-case letter", "ABCDe12345".into()),
            ("a quote", "ABCDE1234\"".into()),
            ("a quote closing the string", "A\" or true".into()),
            ("a space", "ABCD 12345".into()),
            ("a leading space", " ABCDE1234".into()),
            ("a trailing space", "ABCDE12345 ".into()),
            ("a newline", "ABCDE1234\n".into()),
            ("a NUL", "ABCDE1234\0".into()),
            ("a hyphen", "ABCD-12345".into()),
            ("a backslash", "ABCDE1234\\".into()),
            ("a parenthesis", "ABCDE1234)".into()),
            (
                "an Arabic-Indic digit (10 chars)",
                "ABCDE1234\u{0663}".into(),
            ),
            ("a full-width digit (10 chars)", "ABCDE1234\u{FF11}".into()),
            // 9 characters but 10 bytes: a length check by bytes alone passes it.
            (
                "a non-ASCII upper-case letter (10 bytes)",
                "ABCD\u{00C9}1234".into(),
            ),
            (
                "a non-ASCII upper-case letter (10 chars)",
                "ABCD\u{00C9}12345".into(),
            ),
            (
                "a Kelvin sign (upper-case K look-alike)",
                "ABCDE1234\u{212A}".into(),
            ),
            (
                "an injected clause",
                "ABCDE12345\" or anchor apple generic and \"".into(),
            ),
        ]
    }

    #[test]
    fn a_distributed_anchors_requirement_is_exactly_the_apple_anchored_identifier_and_own_team() {
        assert_eq!(
            own_team(Some(GOOD_TEAM)).requirement(),
            Ok(
                "anchor apple generic and identifier \"dev.nostromo.mac\" and certificate leaf[subject.OU] = \"ABCDE12345\" and certificate 1[field.1.2.840.113635.100.6.2.6] and certificate leaf[field.1.2.840.113635.100.6.1.13]"
                    .to_string()
            )
        );
        // All-digit and all-letter team ids are well formed too.
        for team in ["0123456789", "ZZZZZZZZZZ"] {
            assert_eq!(
                own_team(Some(team)).requirement(),
                Ok(format!(
                    "anchor apple generic and identifier \"dev.nostromo.mac\" and certificate leaf[subject.OU] = \"{team}\" and certificate 1[field.1.2.840.113635.100.6.2.6] and certificate leaf[field.1.2.840.113635.100.6.1.13]"
                )),
                "{team}"
            );
        }
    }

    #[test]
    fn a_distributed_requirement_demands_both_developer_id_markers() {
        let req = own_team(Some(GOOD_TEAM)).requirement().unwrap();
        for marker in [
            "certificate 1[field.1.2.840.113635.100.6.2.6]",
            "certificate leaf[field.1.2.840.113635.100.6.1.13]",
        ] {
            assert!(req.contains(marker), "{marker} missing from {req}");
        }
        // The pre-fix text (any Apple-issued certificate of the team, so an
        // Apple Development build too) is the requirement with both markers
        // removed. Derived from the real requirement, so the check below is
        // about what the builder emits, not about a literal.
        let without = req
            .strip_suffix(DEVELOPER_ID_MARKERS)
            .unwrap_or_else(|| panic!("the markers are the requirement's tail: {req}"));
        assert!(
            !without.contains("1.2.840.113635.100.6"),
            "a requirement without the markers names no Apple Developer ID OID: {without}"
        );
        assert_ne!(req, without);
        // Neither marker alone is the requirement either: removing either one
        // from the real text yields a different (weaker) requirement.
        for marker in [
            " and certificate 1[field.1.2.840.113635.100.6.2.6]",
            " and certificate leaf[field.1.2.840.113635.100.6.1.13]",
        ] {
            let weaker = req.replace(marker, "");
            assert_ne!(req, weaker, "{marker} is part of the requirement");
            assert!(
                !weaker.contains(marker.trim_start_matches(" and ")),
                "{weaker}"
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_distributed_anchors_requirement_compiles_as_a_code_requirement() {
        use security_framework::os::macos::code_signing::SecRequirement;
        let req = own_team(Some(GOOD_TEAM)).requirement().unwrap();
        assert!(
            req.parse::<SecRequirement>().is_ok(),
            "the Security framework must accept {req:?}"
        );
    }

    #[test]
    fn only_a_source_build_honours_the_app_path_override() {
        use std::ffi::OsString;
        let v = || Some(OsString::from("/tmp/Dev.app/Contents/MacOS/Nostromo"));
        assert_eq!(
            app_exe_override("source", v()),
            Some(PathBuf::from("/tmp/Dev.app/Contents/MacOS/Nostromo"))
        );
        assert_eq!(app_exe_override("distributed", v()), None);
        assert_eq!(app_exe_override("source", Some(OsString::new())), None);
        assert_eq!(app_exe_override("source", None), None);
        assert_eq!(app_exe_override("distributed", None), None);
    }

    #[test]
    fn a_distributed_daemon_without_a_team_id_of_its_own_trusts_nothing() {
        assert_eq!(
            own_team(None).requirement(),
            Err(UnverifiedReason::NoTeamId)
        );
    }

    #[test]
    fn a_malformed_own_team_id_is_refused_before_it_can_enter_a_requirement() {
        for (what, team) in malformed_team_ids() {
            assert_eq!(
                own_team(Some(&team)).requirement(),
                Err(UnverifiedReason::BadTeamId),
                "{what}: {team:?}"
            );
        }
    }

    #[test]
    fn a_source_anchor_reads_the_pin_file_for_its_requirement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PIN_FILE_NAME);
        let anchor = TrustAnchor::PinFile(path.clone());
        assert_eq!(anchor.requirement(), Err(UnverifiedReason::NoPin));
        write_pin(dir.path(), 0o600, &good_pin_text());
        assert_eq!(
            anchor.requirement(),
            Ok(OperatorPin::parse(&good_pin_text()).unwrap().requirement())
        );
    }

    #[test]
    fn only_the_exact_distributed_flavor_anchors_to_the_daemons_own_team() {
        let pin = PathBuf::from("/p/operator-app.pin");
        let calls = std::cell::Cell::new(0);
        let anchor = TrustAnchor::select("distributed", pin.clone(), || {
            calls.set(calls.get() + 1);
            Some(GOOD_TEAM.to_string())
        });
        assert_eq!(anchor, own_team(Some(GOOD_TEAM)));
        assert_eq!(calls.get(), 1, "the daemon's own team id is asked for once");

        // Its own team id, whatever it is: None stays None (and so trusts nothing).
        assert_eq!(
            TrustAnchor::select("distributed", pin, || None),
            own_team(None)
        );
    }

    #[test]
    fn any_other_flavor_is_a_source_build_that_never_asks_for_a_team_id() {
        let pin = PathBuf::from("/p/operator-app.pin");
        for flavor in [
            "source",
            "",
            "Distributed",
            "DISTRIBUTED",
            "distributed ",
            " distributed",
            "distributed\n",
            "distributed\0",
            "distribute",
            "distributedx",
            "release",
        ] {
            let called = std::cell::Cell::new(false);
            let anchor = TrustAnchor::select(flavor, pin.clone(), || {
                called.set(true);
                Some(GOOD_TEAM.to_string())
            });
            assert_eq!(anchor, TrustAnchor::PinFile(pin.clone()), "{flavor:?}");
            assert!(
                !called.get(),
                "{flavor:?}: a source build must not ask for its team id"
            );
        }
    }

    #[test]
    fn this_source_test_build_anchors_to_the_pin_file() {
        assert_eq!(
            crate::build_info::FLAVOR,
            "source",
            "tests are built as a source build"
        );
        assert_eq!(
            TrustAnchor::for_build("/p/operator-app.pin"),
            TrustAnchor::PinFile(PathBuf::from("/p/operator-app.pin"))
        );
        let verifier =
            MacPeerVerifier::with_app_exe("/p/operator-app.pin", "/dev/install/Nostromo");
        assert_eq!(
            verifier.anchor(),
            &TrustAnchor::PinFile(PathBuf::from("/p/operator-app.pin"))
        );
    }

    #[test]
    fn an_explicit_anchor_is_the_verifiers_anchor() {
        let verifier = MacPeerVerifier::with_anchor(
            "/p/operator-app.pin",
            own_team(Some(GOOD_TEAM)),
            "/dev/install/Nostromo",
        );
        assert_eq!(verifier.anchor(), &own_team(Some(GOOD_TEAM)));
        assert_eq!(verifier.app_exe(), Path::new("/dev/install/Nostromo"));
    }

    /// The text of `fn <name>` (signature and body) in `src`, `//` comment lines
    /// dropped. Panics if `src` has no such function.
    fn fn_text(src: &str, name: &str) -> String {
        let start = src
            .find(&format!("fn {name}("))
            .unwrap_or_else(|| panic!("no fn {name} in the source"));
        let open = start + src[start..].find('{').expect("a body");
        let mut depth = 0usize;
        let mut end = None;
        for (i, c) in src[open..].char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(open + i + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        src[start..end.expect("a closed body")]
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// What the flavor selector must never touch: the environment at run time,
    /// the filesystem, or anything read.
    const SELECTOR_FORBIDDEN: [&str; 11] = [
        "env::var",
        "std::env",
        "var_os",
        "getenv",
        "fs::",
        "File::",
        "read",
        "open(",
        "load(",
        "OperatorPin",
        "Command",
    ];

    fn selector_offenses(text: &str) -> Vec<&'static str> {
        SELECTOR_FORBIDDEN
            .into_iter()
            .filter(|t| text.contains(*t))
            .collect()
    }

    #[test]
    fn the_anchor_is_chosen_by_the_compile_time_flavor_alone() {
        let text = fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("src/ipc/peer_verify.rs"),
        )
        .unwrap();
        let production = text.split("#[cfg(test)]").next().unwrap();
        let for_build = fn_text(production, "for_build");
        let select = fn_text(production, "select");

        assert!(
            for_build.contains("build_info::FLAVOR"),
            "for_build must pass the compile-time flavor:\n{for_build}"
        );
        assert!(
            select.contains("\"distributed\""),
            "select must compare against the distributed flavor:\n{select}"
        );
        for (name, body) in [("for_build", &for_build), ("select", &select)] {
            assert_eq!(
                selector_offenses(body),
                Vec::<&str>::new(),
                "{name} must read only the compile-time flavor:\n{body}"
            );
        }
    }

    #[test]
    fn the_flavor_selector_scan_finds_a_run_time_read_and_ignores_comments() {
        let planted = "\
            fn ok(flavor: &str) -> bool {\n\
                // std::env::var is mentioned in a comment only\n\
                flavor == \"distributed\"\n\
            }\n\
            fn bad() -> bool {\n\
                if true { std::env::var(\"NOSTROMO_BUILD_FLAVOR\").is_ok() } else { false }\n\
            }\n";
        assert_eq!(
            selector_offenses(&fn_text(planted, "ok")),
            Vec::<&str>::new()
        );
        let bad = fn_text(planted, "bad");
        assert!(
            bad.contains("std::env::var"),
            "the whole nested body: {bad}"
        );
        assert!(!selector_offenses(&bad).is_empty());
        assert!(!selector_offenses("fs::read_to_string(path)").is_empty());
    }

    #[test]
    fn a_distributed_anchor_still_binds_pinned_code_to_the_installed_app() {
        let dir = tempfile::tempdir().unwrap();
        let exe = file(dir.path(), "installed", "app");
        let installed = installed_app(&exe).unwrap();
        let elsewhere = installed_app(&file(dir.path(), "elsewhere", "app")).unwrap();
        for anchor in [own_team(Some(GOOD_TEAM)), own_team(None)] {
            let verifier =
                MacPeerVerifier::with_anchor(dir.path().join(PIN_FILE_NAME), anchor, &exe);
            assert_eq!(
                verifier.bind_to_installed_app(pinned(APP_BUNDLE_ID), &image_of(&installed)),
                pinned(APP_BUNDLE_ID)
            );
            assert_eq!(
                verifier.bind_to_installed_app(pinned(APP_BUNDLE_ID), &image_of(&elsewhere)),
                unverified(UnverifiedReason::WrongPath)
            );
            let right_path_wrong_file = PeerImage {
                path: installed.path.clone(),
                id: Some(elsewhere.id),
            };
            assert_eq!(
                verifier.bind_to_installed_app(pinned(APP_BUNDLE_ID), &right_path_wrong_file),
                unverified(UnverifiedReason::WrongPath)
            );
        }
        // And when nothing is installed at the expected path at all.
        let verifier = MacPeerVerifier::with_anchor(
            dir.path().join(PIN_FILE_NAME),
            own_team(Some(GOOD_TEAM)),
            dir.path().join("not-installed"),
        );
        assert_eq!(
            verifier.bind_to_installed_app(pinned(APP_BUNDLE_ID), &image_of(&installed)),
            unverified(UnverifiedReason::WrongPath)
        );
    }

    #[test]
    fn a_refused_claim_for_want_of_a_good_team_id_is_diagnosed_with_its_reason() {
        assert_eq!(UnverifiedReason::NoTeamId.to_string(), "NoTeamId");
        assert_eq!(UnverifiedReason::BadTeamId.to_string(), "BadTeamId");
        for reason in [UnverifiedReason::NoTeamId, UnverifiedReason::BadTeamId] {
            let info = peer(unverified(reason));
            let trust = classify_peer(Some(&info), Some(MAC_APP_CLIENT_KIND), false);
            assert_eq!(trust, PeerTrust::LocalOther, "{reason}");
            let text = claim_diagnostic(Some(&info), Some(MAC_APP_CLIENT_KIND), trust)
                .unwrap_or_else(|| panic!("{reason}: a refused mac_app claim is diagnosed"));
            assert!(
                text.starts_with(&format!("mac_app claim refused: {reason}")),
                "{text}"
            );
        }
        // The operator a distributed anchor pinned is still the operator, undiagnosed.
        let app = peer(pinned(APP_BUNDLE_ID));
        let trust = classify_peer(Some(&app), Some(MAC_APP_CLIENT_KIND), false);
        assert_eq!(trust, PeerTrust::OperatorApp);
        assert_eq!(
            claim_diagnostic(Some(&app), Some(MAC_APP_CLIENT_KIND), trust),
            None
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_real_verifier_with_a_distributed_anchor_trusts_nothing_without_a_good_own_team_id() {
        use std::os::fd::AsFd;
        let dir = tempfile::tempdir().unwrap();
        let (accepted, _client) = self_connection(dir.path());
        let pin_path = dir.path().join(PIN_FILE_NAME);
        let code = |anchor: TrustAnchor| {
            MacPeerVerifier::with_anchor(&pin_path, anchor, std::env::current_exe().unwrap())
                .inspect(accepted.as_fd(), true)
                .expect("the peer is this process")
                .code
        };

        assert_eq!(code(own_team(None)), unverified(UnverifiedReason::NoTeamId));
        for (what, team) in malformed_team_ids() {
            assert_eq!(
                code(own_team(Some(&team))),
                unverified(UnverifiedReason::BadTeamId),
                "{what}: {team:?}"
            );
        }
        // Well formed, but this ad-hoc-signed test binary is not that team's app.
        assert_eq!(
            code(own_team(Some(GOOD_TEAM))),
            unverified(UnverifiedReason::RequirementFailed)
        );
        // Unchecked, nothing is asked of the anchor at all.
        let unchecked = MacPeerVerifier::with_anchor(
            &pin_path,
            own_team(None),
            std::env::current_exe().unwrap(),
        )
        .inspect(accepted.as_fd(), false)
        .unwrap();
        assert_eq!(unchecked.code, unverified(UnverifiedReason::NotChecked));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_distributed_verifier_ignores_any_pin_file_on_disk() {
        use std::os::fd::AsFd;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (accepted, _client) = self_connection(dir.path());
        let pin_path = write_pin(dir.path(), 0o600, &good_pin_text());
        assert!(
            OperatorPin::load(&pin_path).is_ok(),
            "a valid pin is on disk"
        );
        let code = |anchor: TrustAnchor| {
            MacPeerVerifier::with_anchor(&pin_path, anchor, std::env::current_exe().unwrap())
                .inspect(accepted.as_fd(), true)
                .unwrap()
                .code
        };

        // A valid pin cannot stand in for a missing or malformed team id.
        assert_eq!(code(own_team(None)), unverified(UnverifiedReason::NoTeamId));
        assert_eq!(
            code(own_team(Some("abcde12345"))),
            unverified(UnverifiedReason::BadTeamId)
        );
        // A badly permissioned pin (BadPin to a source build) is not even looked at.
        fs::set_permissions(&pin_path, fs::Permissions::from_mode(0o622)).unwrap();
        assert_eq!(
            code(TrustAnchor::PinFile(pin_path.clone())),
            unverified(UnverifiedReason::BadPin),
            "sanity: a source build would refuse this pin"
        );
        assert_eq!(code(own_team(None)), unverified(UnverifiedReason::NoTeamId));
        assert_eq!(
            code(own_team(Some(GOOD_TEAM))),
            unverified(UnverifiedReason::RequirementFailed)
        );
        // Nor is a missing one.
        fs::remove_file(&pin_path).unwrap();
        assert_eq!(
            code(own_team(Some(GOOD_TEAM))),
            unverified(UnverifiedReason::RequirementFailed)
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_real_verifier_with_a_pin_file_anchor_behaves_as_a_source_build() {
        use std::os::fd::AsFd;
        let dir = tempfile::tempdir().unwrap();
        let (accepted, _client) = self_connection(dir.path());
        let pin_path = dir.path().join(PIN_FILE_NAME);
        let verifier = MacPeerVerifier::with_anchor(
            &pin_path,
            TrustAnchor::PinFile(pin_path.clone()),
            std::env::current_exe().unwrap(),
        );
        let code = || verifier.inspect(accepted.as_fd(), true).unwrap().code;

        assert_eq!(code(), unverified(UnverifiedReason::NoPin));
        write_pin(dir.path(), 0o600, &good_pin_text());
        assert_eq!(code(), unverified(UnverifiedReason::RequirementFailed));
    }
}
