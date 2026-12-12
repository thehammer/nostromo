//! The operator's APNs auth key (`.p8`, ES256): found, checked and parsed.
//!
//! [`load_key`] is read-only: it never creates, chmods, renames or writes
//! anything. Every way it can refuse is a [`KeyProblem`] with ONE fixed line
//! ([`KeyProblem::line`]) that carries no path, no bytes and nothing derived
//! from the key.

use std::fmt;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use serde::Serialize;
use sha2::{Digest, Sha256};

const MAX_KEY_BYTES: u64 = 4096;
const PEM_BEGIN: &str = "-----BEGIN PRIVATE KEY-----";
const PEM_END: &str = "-----END PRIVATE KEY-----";

/// Why the key cannot be used. Closed: it is what status and logs show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyProblem {
    Missing,
    /// Not a regular file (a symlink, a directory, a socket).
    NotRegular,
    Owner,
    Permissions,
    DirPermissions,
    TooLarge,
    NotP256Pkcs8,
    ConfigIncomplete,
    Unreadable,
}

impl KeyProblem {
    /// One fixed English line per class.
    pub fn line(self) -> &'static str {
        match self {
            Self::Missing => "push: the APNs key file is missing; push is off",
            Self::NotRegular => {
                "push: the APNs key path is not a regular file (a symlink is refused); push is off"
            }
            Self::Owner => {
                "push: the APNs key file or its folder is not owned by the daemon's user; push is off"
            }
            Self::Permissions => {
                "push: the APNs key file is readable by others (want mode 0600); push is off"
            }
            Self::DirPermissions => {
                "push: the APNs key's folder is open to others (want mode 0700); push is off"
            }
            Self::TooLarge => "push: the APNs key file is larger than 4 KiB; push is off",
            Self::NotP256Pkcs8 => {
                "push: the APNs key file is not a P-256 PKCS#8 .p8 key; push is off"
            }
            Self::ConfigIncomplete => {
                "push: [push.apns] is missing or has an invalid key_id, team_id, topic or key_path; push is off"
            }
            Self::Unreadable => "push: the APNs key file could not be read; push is off",
        }
    }
}

/// First 8 hex characters of SHA-256 over a key id: how a key id is named in
/// status and `Debug` output.
pub fn key_id_fingerprint(key_id: &str) -> String {
    let digest = Sha256::digest(key_id.as_bytes());
    let hex: String = digest.iter().take(4).map(|b| format!("{b:02x}")).collect();
    format!("sha256:{hex}")
}

/// The parsed key. No `Clone`, `Serialize` or `Display`.
pub struct ApnsSigningKey {
    pair: EcdsaKeyPair,
    pub(crate) key_id: String,
    pub(crate) team_id: String,
}

impl ApnsSigningKey {
    /// Name the key and the team it signs for (from `[push.apns]`).
    pub fn with_ids(mut self, key_id: &str, team_id: &str) -> Self {
        self.key_id = key_id.to_string();
        self.team_id = team_id.to_string();
        self
    }

    pub(crate) fn sign(&self, message: &[u8]) -> Option<Vec<u8>> {
        self.pair
            .sign(&SystemRandom::new(), message)
            .ok()
            .map(|s| s.as_ref().to_vec())
    }

    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    pub fn team_id(&self) -> &str {
        &self.team_id
    }
}

impl fmt::Debug for ApnsSigningKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "ApnsSigningKey {{ key_id_fp: {:?} }}",
            key_id_fingerprint(&self.key_id)
        )
    }
}

/// The daemon's effective user id.
pub fn current_euid() -> u32 {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// Overwrite a buffer before it is freed.
fn wipe(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        // SAFETY: `b` is a valid, aligned, exclusive reference.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Check and parse the key at `path` (ids are added with [`ApnsSigningKey::with_ids`]); `expected_dir` is the folder that holds
/// it, which must be private to `euid` too.
pub fn load_key(path: &Path, expected_dir: &Path, euid: u32) -> Result<ApnsSigningKey, KeyProblem> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| match e.raw_os_error() {
            Some(libc::ELOOP) => KeyProblem::NotRegular,
            _ if e.kind() == std::io::ErrorKind::NotFound => KeyProblem::Missing,
            _ => KeyProblem::Unreadable,
        })?;
    let meta = file.metadata().map_err(|_| KeyProblem::Unreadable)?;
    if !meta.file_type().is_file() {
        return Err(KeyProblem::NotRegular);
    }
    if meta.uid() != euid {
        return Err(KeyProblem::Owner);
    }
    if meta.mode() & 0o077 != 0 {
        return Err(KeyProblem::Permissions);
    }
    if meta.len() > MAX_KEY_BYTES {
        return Err(KeyProblem::TooLarge);
    }
    let dir = std::fs::metadata(expected_dir).map_err(|_| KeyProblem::Unreadable)?;
    if dir.uid() != euid {
        return Err(KeyProblem::Owner);
    }
    if dir.mode() & 0o077 != 0 {
        return Err(KeyProblem::DirPermissions);
    }

    let mut raw = Vec::with_capacity(meta.len() as usize);
    let read = (&mut file).take(MAX_KEY_BYTES + 1).read_to_end(&mut raw);
    let result = match read {
        Err(_) => Err(KeyProblem::Unreadable),
        Ok(n) if n as u64 > MAX_KEY_BYTES => Err(KeyProblem::TooLarge),
        Ok(_) => parse_pem(&raw).and_then(|mut der| {
            let pair = EcdsaKeyPair::from_pkcs8(
                &ECDSA_P256_SHA256_FIXED_SIGNING,
                &der,
                &SystemRandom::new(),
            )
            .map_err(|_| KeyProblem::NotP256Pkcs8);
            wipe(&mut der);
            pair
        }),
    };
    wipe(&mut raw);
    result.map(|pair| ApnsSigningKey {
        pair,
        key_id: String::new(),
        team_id: String::new(),
    })
}

/// The DER inside a single `PRIVATE KEY` PEM block.
fn parse_pem(raw: &[u8]) -> Result<Vec<u8>, KeyProblem> {
    let text = std::str::from_utf8(raw).map_err(|_| KeyProblem::NotP256Pkcs8)?;
    let text = text.trim();
    let body = text
        .strip_prefix(PEM_BEGIN)
        .and_then(|rest| rest.strip_suffix(PEM_END))
        .ok_or(KeyProblem::NotP256Pkcs8)?;
    if body.contains("-----") {
        return Err(KeyProblem::NotP256Pkcs8);
    }
    let mut b64: Vec<u8> = body.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let der = STANDARD.decode(&b64).map_err(|_| KeyProblem::NotP256Pkcs8);
    wipe(&mut b64);
    der
}
