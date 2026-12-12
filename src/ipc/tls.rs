//! TLS on the device listener's own port.
//!
//! The daemon has one long-lived ECDSA P-256 key and a self-signed certificate
//! for it. Clients do not trust a CA: they **pin** SHA-256 of the key's
//! SubjectPublicKeyInfo, learned from the pairing QR or a human comparison of
//! the fingerprint, never from a plaintext frame. See `docs/device-tls.md`.
//!
//! * The key is made once and never replaced silently: a key that cannot be
//!   used turns TLS off with one error saying what to fix; only
//!   `nostromo tls rotate --yes` makes a new one.
//! * The certificate (397 days) is reissued with the same key when fewer than
//!   30 days remain, at startup and every 24 h, and swapped into the live
//!   acceptor without dropping a connection.
//! * TLS and plaintext share the port: `ws::serve` routes a first byte of
//!   `0x16` here and serves the decrypted stream exactly as it serves a plain
//!   one ([`ListenerIo`]).
//!
//! Nothing here logs, formats or returns key bytes: [`Identity`]'s `Debug`
//! names the fingerprint only and every [`IdentityError`] names a path and a fix.

use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use std::task::{Context, Poll};
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{DateTime, TimeZone, Utc};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::server::{ClientHello, ResolvesServerCert};
use rustls::sign::{CertifiedKey, SigningKey};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::server::TlsStream;
use tokio_rustls::TlsAcceptor;
use tracing::{error, info};

/// Overrides the TLS directory (tests only).
pub const TLS_DIR_ENV: &str = "NOSTROMO_TLS_DIR";
/// The private key: PKCS#8 PEM, mode 0600.
pub const KEY_FILE: &str = "server-key.pem";
/// The self-signed certificate: PEM, mode 0644.
pub const CERT_FILE: &str = "server-cert.pem";
/// The outcome of the last certificate reissue (no key material).
pub const REISSUE_STATUS_FILE: &str = "reissue-status.json";
/// How long a certificate is valid from issue.
pub const VALIDITY_DAYS: i64 = 397;
/// A certificate with fewer days than this left is reissued (same key).
pub const REISSUE_BEFORE_DAYS: i64 = 30;
/// How often the running daemon checks whether a reissue is due.
pub const REISSUE_CHECK_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// The DER SubjectPublicKeyInfo of a P-256 key, up to its 65-byte point:
/// `SEQUENCE { SEQUENCE { id-ecPublicKey, prime256v1 }, BIT STRING (0 unused) }`.
pub const SPKI_P256_PREFIX: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];

/// The answer to a plaintext connection from the network while `require_tls`
/// is on, for a WebSocket upgrade and a watch request alike. A 426 reads as
/// "can't reach" to an older app (never "unpaired", which an `Unauthorized`
/// frame or close 4001 would mean), so it keeps its pairing.
pub const HTTP_426_TLS_REQUIRED: &[u8] = b"HTTP/1.1 426 Upgrade Required\r\n\
Content-Type: application/json\r\n\
Cache-Control: no-store\r\n\
Connection: close\r\n\
X-Nostromo-Refused: tls_required\r\n\
Content-Length: 24\r\n\
\r\n\
{\"error\":\"tls_required\"}";

/// `~/.nostromo/tls`, or `NOSTROMO_TLS_DIR`. The same home as the device
/// registry (`devices::default_devices_path`).
pub fn default_tls_dir() -> PathBuf {
    if let Some(p) = std::env::var_os(TLS_DIR_ENV) {
        return PathBuf::from(p);
    }
    dirs_next::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".nostromo")
        .join("tls")
}

// ── the pin and the fingerprint ───────────────────────────────────────────────

/// The DER SubjectPublicKeyInfo of a P-256 key given as its X9.63 point.
pub fn spki_for_point(point: &[u8]) -> Vec<u8> {
    let mut spki = Vec::with_capacity(SPKI_P256_PREFIX.len() + point.len());
    spki.extend_from_slice(&SPKI_P256_PREFIX);
    spki.extend_from_slice(point);
    spki
}

/// `sha256/` + base64url (no padding) of SHA-256 over the DER SPKI: what a
/// client pins.
pub fn pin_of_spki(spki_der: &[u8]) -> String {
    format!(
        "sha256/{}",
        URL_SAFE_NO_PAD.encode(Sha256::digest(spki_der))
    )
}

/// What a human compares: the first 64 bits of the pin's digest
/// (`4F2A 91C3 7B10 E5D2`), the same format as an Act key's.
pub fn fingerprint_of_spki(spki_der: &[u8]) -> String {
    super::act::proof::fingerprint_of_digest(&Sha256::digest(spki_der).into())
}

// ── the certificate's names ───────────────────────────────────────────────────

/// The certificate's only name: subject `CN=nostromo` and one DNS SAN
/// `nostromo`. Clients connect by address and check the pin, never a name;
/// listing interface addresses would hand the LAN layout to any peer.
pub const CERT_NAME: &str = "nostromo";

/// The marker of the key this server published: one line `sha256/…` in the
/// **parent** of the TLS directory (`~/.nostromo/tls-pin`). Once it exists, a
/// missing key is never silently replaced.
pub const PIN_MARKER_FILE: &str = "tls-pin";

/// Where the marker of `dir`'s key lives.
pub fn pin_marker_path(dir: &Path) -> PathBuf {
    dir.parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
        .join(PIN_MARKER_FILE)
}

/// What the marker says about the key this server published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Published {
    /// No marker: this server never published a key.
    Never,
    /// The marker's `sha256/…` pin.
    Pin(String),
    /// A marker exists but cannot be read or understood (garbage, empty,
    /// unreadable, a directory). A key was published all the same.
    Unusable,
}

/// What this server published (the marker). Only a marker that is not there at
/// all means "never": anything else that cannot be read is a published key we
/// can no longer name, so a missing key is not silently replaced.
pub fn published_pin(dir: &Path) -> Published {
    let path = pin_marker_path(dir);
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            let pin = text.trim();
            if fingerprint_of_pin(pin).is_some() {
                Published::Pin(pin.to_string())
            } else {
                Published::Unusable
            }
        }
        // `symlink_metadata`, so a dangling link is "there" too.
        Err(e)
            if e.kind() == io::ErrorKind::NotFound && std::fs::symlink_metadata(&path).is_err() =>
        {
            Published::Never
        }
        Err(_) => Published::Unusable,
    }
}

/// How an unusable marker is named in an error (never its contents).
fn unusable_marker_note(dir: &Path) -> String {
    format!(
        "(its record {} cannot be read or understood)",
        pin_marker_path(dir).display()
    )
}

/// The fingerprint form of a `sha256/…` pin (`4F2A 91C3 7B10 E5D2`).
pub fn fingerprint_of_pin(pin: &str) -> Option<String> {
    let digest = URL_SAFE_NO_PAD.decode(pin.strip_prefix("sha256/")?).ok()?;
    let digest: [u8; 32] = digest.try_into().ok()?;
    Some(super::act::proof::fingerprint_of_digest(&digest))
}

fn write_marker(dir: &Path, pin: &str) -> Result<(), IdentityError> {
    // A directory in the marker's place (only reached by a rotation) is cleared
    // when empty; a non-empty one fails the write below.
    let _ = std::fs::remove_dir(pin_marker_path(dir));
    write_file(&pin_marker_path(dir), format!("{pin}\n").as_bytes(), 0o644)
}

/// The daemon's log filter with the wire libraries held to errors, even with
/// `RUST_LOG=trace`: rustls's handshake warnings (a client's bad hello, an
/// alert) are noise any peer can cause and may carry what the peer sent, and
/// tungstenite at TRACE prints the upgrade request (its `Authorization`
/// header) and every message it reads.
pub fn quiet_wire_libraries(
    filter: tracing_subscriber::EnvFilter,
) -> tracing_subscriber::EnvFilter {
    [
        "rustls=error",
        "tungstenite=error",
        "tokio_tungstenite=error",
    ]
    .into_iter()
    .fold(filter, |f, d| {
        f.add_directive(d.parse().expect("a valid directive"))
    })
}

// ── the identity ──────────────────────────────────────────────────────────────

/// The daemon's key (as a signing key, never its bytes) and current
/// certificate, with the pin and fingerprint clients compare.
#[derive(Clone)]
pub struct Identity {
    signing: Arc<dyn SigningKey>,
    spki: Vec<u8>,
    cert_der: Vec<u8>,
    pin: String,
    fingerprint: String,
    serial: Vec<u8>,
    not_before: DateTime<Utc>,
    not_after: DateTime<Utc>,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field("fingerprint", &self.fingerprint)
            .field("not_after", &self.not_after)
            .finish_non_exhaustive()
    }
}

impl Identity {
    /// `sha256/…`: what a client pins.
    pub fn pin(&self) -> &str {
        &self.pin
    }

    /// `4F2A 91C3 7B10 E5D2`: what a person compares.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    pub fn spki_der(&self) -> &[u8] {
        &self.spki
    }

    pub fn cert_der(&self) -> &[u8] {
        &self.cert_der
    }

    pub fn not_before(&self) -> DateTime<Utc> {
        self.not_before
    }

    pub fn not_after(&self) -> DateTime<Utc> {
        self.not_after
    }

    pub fn serial_hex(&self) -> String {
        self.serial.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// Does the certificate have fewer than [`REISSUE_BEFORE_DAYS`] left at `now`?
    pub fn reissue_due(&self, now: DateTime<Utc>) -> bool {
        self.not_after - now < chrono::Duration::days(REISSUE_BEFORE_DAYS)
    }
}

/// Why the identity cannot be used. Each names a path and what to do; none
/// carries key bytes.
#[derive(Debug)]
pub enum IdentityError {
    /// The key file is readable or writable by others.
    TooOpen { path: PathBuf, mode: u32 },
    /// There is no key file, but this server published a key (the marker):
    /// never replaced silently.
    KeyMissing { path: PathBuf, published: String },
    /// The key file is not the key this server published (the marker).
    KeyMismatch {
        path: PathBuf,
        published: String,
        found: String,
    },
    /// The key file could not be read.
    Unreadable { path: PathBuf, reason: String },
    /// The key file is not a PKCS#8 key this daemon can use.
    Corrupt { path: PathBuf },
    /// The key is not ECDSA P-256.
    NotP256 { path: PathBuf },
    /// A file could not be written.
    Write { path: PathBuf, reason: String },
    /// A key or certificate could not be made.
    Generate { what: &'static str },
}

impl std::fmt::Display for IdentityError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IdentityError::TooOpen { path, mode } => write!(
                f,
                "the TLS key {} is open to other users (mode {:04o}); run `chmod 600 {}` and restart nostromd",
                path.display(),
                mode & 0o7777,
                path.display()
            ),
            IdentityError::Unreadable { path, reason } => write!(
                f,
                "the TLS key {} cannot be read ({reason}); fix its owner and run `chmod 600 {}`, \
                 or replace it with `nostromo tls rotate --yes` (every device must then be secured again)",
                path.display(),
                path.display()
            ),
            IdentityError::Corrupt { path } => write!(
                f,
                "the TLS key {} is not a usable PKCS#8 key; restore it from a backup, or replace it \
                 with `nostromo tls rotate --yes` (every device must then be secured again)",
                path.display()
            ),
            IdentityError::NotP256 { path } => write!(
                f,
                "the TLS key {} is not an ECDSA P-256 key; replace it with `nostromo tls rotate --yes` \
                 (every device must then be secured again)",
                path.display()
            ),
            IdentityError::KeyMissing { path, published } => write!(
                f,
                "{} is missing, but this server published key {published}. Restore the file, or run \
                 `nostromo tls rotate --yes` (every device and satellite must then be secured again).",
                path.display()
            ),
            IdentityError::KeyMismatch {
                path,
                published,
                found,
            } => write!(
                f,
                "{} holds key {found}, but this server published key {published}. Restore the \
                 published key, or run `nostromo tls rotate --yes` (every device and satellite must \
                 then be secured again).",
                path.display()
            ),
            IdentityError::Write { path, reason } => {
                write!(f, "could not write {}: {reason}", path.display())
            }
            IdentityError::Generate { what } => write!(f, "could not make the TLS {what}"),
        }
    }
}

impl std::error::Error for IdentityError {}

/// What [`load_or_create`] did.
#[derive(Debug)]
pub struct Loaded {
    pub identity: Identity,
    /// The key did not exist and was made now.
    pub created: bool,
    /// The certificate was made again (same key): it was due, missing or
    /// unreadable.
    pub reissued: bool,
}

/// What [`rotate`] did.
#[derive(Debug)]
pub struct Rotated {
    /// The fingerprint of the key that was retired, when it could be read.
    pub old_fingerprint: Option<String>,
    pub identity: Identity,
    /// Where the old key was moved, when there was one.
    pub retired: Option<PathBuf>,
}

/// The key, parsed and checked: P-256, private, usable for signing.
struct LoadedKey {
    pair: rcgen::KeyPair,
    signing: Arc<dyn SigningKey>,
    spki: Vec<u8>,
}

fn key_path(dir: &Path) -> PathBuf {
    dir.join(KEY_FILE)
}

fn cert_path(dir: &Path) -> PathBuf {
    dir.join(CERT_FILE)
}

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Read the key file. `Ok(None)` when there is none.
fn read_key(dir: &Path) -> Result<Option<LoadedKey>, IdentityError> {
    use std::os::unix::fs::PermissionsExt;
    let path = key_path(dir);
    let meta = match std::fs::metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(IdentityError::Unreadable {
                path,
                reason: e.kind().to_string(),
            })
        }
    };
    let mode = meta.permissions().mode();
    if mode & 0o077 != 0 {
        return Err(IdentityError::TooOpen { path, mode });
    }
    let bytes = std::fs::read(&path).map_err(|e| IdentityError::Unreadable {
        path: path.clone(),
        reason: e.kind().to_string(),
    })?;
    let pem =
        std::str::from_utf8(&bytes).map_err(|_| IdentityError::Corrupt { path: path.clone() })?;
    let pair =
        rcgen::KeyPair::from_pem(pem).map_err(|_| IdentityError::Corrupt { path: path.clone() })?;
    key_from_pair(pair, &path).map(Some)
}

fn key_from_pair(pair: rcgen::KeyPair, path: &Path) -> Result<LoadedKey, IdentityError> {
    let not_p256 = || IdentityError::NotP256 {
        path: path.to_path_buf(),
    };
    if pair.algorithm() != &rcgen::PKCS_ECDSA_P256_SHA256 {
        return Err(not_p256());
    }
    let point = pair.public_key_raw();
    if point.len() != 65 || point[0] != 0x04 {
        return Err(not_p256());
    }
    let der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pair.serialize_der()));
    let signing =
        provider()
            .key_provider
            .load_private_key(der)
            .map_err(|_| IdentityError::Corrupt {
                path: path.to_path_buf(),
            })?;
    let spki = spki_for_point(point);
    Ok(LoadedKey {
        pair,
        signing,
        spki,
    })
}

/// Write `bytes` to `path` with `mode`, atomically (a temporary file, then a
/// rename): a reader never sees half a key or a key with the wrong mode.
fn write_file(path: &Path, bytes: &[u8], mode: u32) -> Result<(), IdentityError> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let fail = |e: io::Error| IdentityError::Write {
        path: path.to_path_buf(),
        reason: e.kind().to_string(),
    };
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(fail)?;
    f.write_all(bytes).map_err(fail)?;
    f.sync_all().map_err(fail)?;
    drop(f);
    // The umask cannot narrow or widen it: set exactly.
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode)).map_err(fail)?;
    std::fs::rename(&tmp, path).map_err(fail)
}

fn ensure_dir(dir: &Path) -> Result<(), IdentityError> {
    use std::os::unix::fs::PermissionsExt;
    let fail = |e: io::Error| IdentityError::Write {
        path: dir.to_path_buf(),
        reason: e.kind().to_string(),
    };
    std::fs::create_dir_all(dir).map_err(fail)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).map_err(fail)
}

fn to_offset(t: DateTime<Utc>) -> time::OffsetDateTime {
    time::OffsetDateTime::from_unix_timestamp(t.timestamp())
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH)
}

/// Make a certificate for `key`, valid from `now` for [`VALIDITY_DAYS`].
fn issue(key: &LoadedKey, now: DateTime<Utc>) -> Result<Identity, IdentityError> {
    use rand::RngCore;
    let mut params = rcgen::CertificateParams::default();
    let mut dn = rcgen::DistinguishedName::new();
    dn.push(rcgen::DnType::CommonName, CERT_NAME);
    params.distinguished_name = dn;
    params.subject_alt_names = vec![rcgen::SanType::DnsName(
        rcgen::Ia5String::try_from(CERT_NAME.to_string()).map_err(|_| IdentityError::Generate {
            what: "certificate",
        })?,
    )];
    let mut serial = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut serial);
    serial[0] &= 0x7f; // positive
    serial[0] |= 0x01; // and no leading zero byte to strip
    params.serial_number = Some(rcgen::SerialNumber::from_slice(&serial));
    params.not_before = to_offset(now);
    params.not_after = to_offset(now + chrono::Duration::days(VALIDITY_DAYS));
    params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
    params.key_usages = vec![rcgen::KeyUsagePurpose::DigitalSignature];
    params.is_ca = rcgen::IsCa::ExplicitNoCa;
    let cert = params
        .self_signed(&key.pair)
        .map_err(|_| IdentityError::Generate {
            what: "certificate",
        })?;
    identity_from_cert(key, cert.der().to_vec()).ok_or(IdentityError::Generate {
        what: "certificate",
    })
}

/// The identity of `key` with the certificate `der`, when the certificate is
/// readable and is for that key.
fn identity_from_cert(key: &LoadedKey, der: Vec<u8>) -> Option<Identity> {
    if !der
        .windows(key.spki.len())
        .any(|w| w == key.spki.as_slice())
    {
        return None;
    }
    let info = cert_info(&der)?;
    Some(Identity {
        signing: Arc::clone(&key.signing),
        pin: pin_of_spki(&key.spki),
        fingerprint: fingerprint_of_spki(&key.spki),
        spki: key.spki.clone(),
        cert_der: der,
        serial: info.serial,
        not_before: info.not_before,
        not_after: info.not_after,
    })
}

fn write_cert(dir: &Path, identity: &Identity) -> Result<(), IdentityError> {
    let pem = pem_encode("CERTIFICATE", identity.cert_der());
    write_file(&cert_path(dir), pem.as_bytes(), 0o644)
}

fn pem_encode(label: &str, der: &[u8]) -> String {
    use base64::engine::general_purpose::STANDARD;
    let b64 = STANDARD.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for line in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(line).unwrap_or_default());
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

/// The DER of the first `CERTIFICATE` block of a PEM file.
fn pem_decode_cert(text: &str) -> Option<Vec<u8>> {
    use base64::engine::general_purpose::STANDARD;
    let start = text.find("-----BEGIN CERTIFICATE-----")?;
    let body = &text[start + "-----BEGIN CERTIFICATE-----".len()..];
    let end = body.find("-----END CERTIFICATE-----")?;
    let b64: String = body[..end].chars().filter(|c| !c.is_whitespace()).collect();
    STANDARD.decode(b64).ok()
}

fn read_cert(dir: &Path, key: &LoadedKey) -> Option<Identity> {
    let text = std::fs::read_to_string(cert_path(dir)).ok()?;
    identity_from_cert(key, pem_decode_cert(&text)?)
}

/// Make a new key and certificate in `dir` (the key does not exist).
fn create(dir: &Path, now: DateTime<Utc>) -> Result<Identity, IdentityError> {
    ensure_dir(dir)?;
    let pair = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
        .map_err(|_| IdentityError::Generate { what: "key" })?;
    let pem = pair.serialize_pem();
    let key = key_from_pair(pair, &key_path(dir))?;
    let identity = issue(&key, now)?;
    write_file(&key_path(dir), pem.as_bytes(), 0o600)?;
    write_cert(dir, &identity)?;
    write_marker(dir, identity.pin())?;
    info!(
        "TLS identity created; fingerprint {}",
        identity.fingerprint()
    );
    Ok(identity)
}

/// Load the identity in `dir`, making it only when there is no key **and**
/// this server never published one (no [`PIN_MARKER_FILE`]). The certificate
/// is made again (same key) when it is missing, unreadable, for another key,
/// or has fewer than [`REISSUE_BEFORE_DAYS`] left at `now`. A key that cannot
/// be used, a missing key that was published, or a key that is not the
/// published one is an error, and nothing is written. A key loaded with no
/// marker (an earlier build) gets its marker.
pub fn load_or_create(dir: &Path, now: DateTime<Utc>) -> Result<Loaded, IdentityError> {
    let published = published_pin(dir);
    let named = |published: &Published| match published {
        Published::Pin(pin) => fingerprint_of_pin(pin).unwrap_or_else(|| pin.clone()),
        _ => unusable_marker_note(dir),
    };
    let Some(key) = read_key(dir)? else {
        if published != Published::Never {
            return Err(IdentityError::KeyMissing {
                path: key_path(dir),
                published: named(&published),
            });
        }
        return Ok(Loaded {
            identity: create(dir, now)?,
            created: true,
            reissued: false,
        });
    };
    let pin = pin_of_spki(&key.spki);
    match &published {
        Published::Pin(published) if *published == pin => {}
        Published::Never => write_marker(dir, &pin)?,
        // Another key, or a marker that cannot be read: nothing is written.
        _ => {
            return Err(IdentityError::KeyMismatch {
                path: key_path(dir),
                published: named(&published),
                found: fingerprint_of_spki(&key.spki),
            });
        }
    }
    match read_cert(dir, &key) {
        Some(identity) if !identity.reissue_due(now) => Ok(Loaded {
            identity,
            created: false,
            reissued: false,
        }),
        _ => {
            let identity = reissue_with(dir, &key, now)?;
            Ok(Loaded {
                identity,
                created: false,
                reissued: true,
            })
        }
    }
}

/// Load the identity in `dir` without making or changing anything. `Ok(None)`
/// when there is no key. A missing or unreadable certificate is an error here
/// (the daemon makes it again at its next start).
pub fn load(dir: &Path) -> Result<Option<Identity>, IdentityError> {
    let Some(key) = read_key(dir)? else {
        return Ok(None);
    };
    read_cert(dir, &key)
        .map(Some)
        .ok_or_else(|| IdentityError::Unreadable {
            path: cert_path(dir),
            reason: "missing, unreadable or for another key".to_string(),
        })
}

fn reissue_with(
    dir: &Path,
    key: &LoadedKey,
    now: DateTime<Utc>,
) -> Result<Identity, IdentityError> {
    let result = issue(key, now).and_then(|identity| {
        write_cert(dir, &identity)?;
        Ok(identity)
    });
    match &result {
        Ok(identity) => {
            record_reissue(dir, now, "reissued");
            info!(
                not_after = %identity.not_after().format("%Y-%m-%d"),
                "TLS certificate reissued with the same key"
            );
        }
        Err(e) => record_reissue(dir, now, &format!("failed: {e}")),
    }
    result
}

/// Reissue the certificate (same key) when fewer than
/// [`REISSUE_BEFORE_DAYS`] remain at `now`. `Ok(None)`: not due. The key is
/// read again and must still be `current`'s.
pub fn reissue_if_due(
    dir: &Path,
    current: &Identity,
    now: DateTime<Utc>,
) -> Result<Option<Identity>, IdentityError> {
    if !current.reissue_due(now) {
        return Ok(None);
    }
    let key = match read_key(dir) {
        Ok(Some(key)) if key.spki == current.spki => Ok(key),
        Ok(_) => Err(IdentityError::Corrupt {
            path: key_path(dir),
        }),
        Err(e) => Err(e),
    }
    .inspect_err(|e| record_reissue(dir, now, &format!("failed: {e}")))?;
    reissue_with(dir, &key, now).map(Some)
}

/// Retire the key (renamed to `server-key.pem.retired-<UTC stamp>`, 0600) and
/// make a new identity (and its marker). Every device and satellite must pin
/// the new key.
pub fn rotate(dir: &Path, now: DateTime<Utc>) -> Result<Rotated, IdentityError> {
    use std::os::unix::fs::PermissionsExt;
    let path = key_path(dir);
    let old_fingerprint = match load(dir) {
        Ok(Some(identity)) => Some(identity.fingerprint().to_string()),
        _ => read_key(dir)
            .ok()
            .flatten()
            .map(|k| fingerprint_of_spki(&k.spki)),
    };
    let retired = if path.exists() {
        let to = dir.join(format!(
            "{KEY_FILE}.retired-{}",
            now.format("%Y%m%dT%H%M%SZ")
        ));
        let fail = |e: io::Error| IdentityError::Write {
            path: to.clone(),
            reason: e.kind().to_string(),
        };
        std::fs::rename(&path, &to).map_err(fail)?;
        std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o600)).map_err(fail)?;
        Some(to)
    } else {
        None
    };
    let identity = create(dir, now)?;
    Ok(Rotated {
        old_fingerprint,
        identity,
        retired,
    })
}

/// The last reissue attempt: when, and `reissued` or `failed: …`.
pub fn last_reissue(dir: &Path) -> Option<(DateTime<Utc>, String)> {
    let text = std::fs::read_to_string(dir.join(REISSUE_STATUS_FILE)).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let at = v.get("at")?.as_str()?.parse::<DateTime<Utc>>().ok()?;
    Some((at, v.get("result")?.as_str()?.to_string()))
}

fn record_reissue(dir: &Path, now: DateTime<Utc>, result: &str) {
    let body = serde_json::json!({ "at": now.to_rfc3339(), "result": result });
    if let Err(e) = write_file(
        &dir.join(REISSUE_STATUS_FILE),
        body.to_string().as_bytes(),
        0o644,
    ) {
        error!("could not record the TLS reissue result: {e}");
    }
}

// ── reading a certificate ─────────────────────────────────────────────────────

struct CertInfo {
    serial: Vec<u8>,
    not_before: DateTime<Utc>,
    not_after: DateTime<Utc>,
}

/// One DER TLV: (tag, content, what follows).
fn der_tlv(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&first, rest) = rest.split_first()?;
    let (len, rest) = if first < 0x80 {
        (usize::from(first), rest)
    } else {
        let n = usize::from(first & 0x7f);
        if n == 0 || n > 4 || rest.len() < n {
            return None;
        }
        let len = rest[..n]
            .iter()
            .fold(0usize, |acc, b| (acc << 8) | usize::from(*b));
        (len, &rest[n..])
    };
    (rest.len() >= len).then(|| (tag, &rest[..len], &rest[len..]))
}

/// The serial and validity of an X.509 certificate.
fn cert_info(der: &[u8]) -> Option<CertInfo> {
    let Some((0x30, cert, _)) = der_tlv(der) else {
        return None;
    };
    let Some((0x30, tbs, _)) = der_tlv(cert) else {
        return None;
    };
    let mut rest = tbs;
    // [0] version, when present.
    if let Some((0xa0, _, after)) = der_tlv(rest) {
        rest = after;
    }
    let Some((0x02, serial, after)) = der_tlv(rest) else {
        return None;
    };
    let Some((0x30, _signature, after)) = der_tlv(after) else {
        return None;
    };
    let Some((0x30, _issuer, after)) = der_tlv(after) else {
        return None;
    };
    let Some((0x30, validity, _)) = der_tlv(after) else {
        return None;
    };
    let (t1, nb, after) = der_tlv(validity)?;
    let (t2, na, _) = der_tlv(after)?;
    Some(CertInfo {
        serial: serial.to_vec(),
        not_before: der_time(t1, nb)?,
        not_after: der_time(t2, na)?,
    })
}

/// A UTCTime (`YYMMDDHHMMSSZ`) or GeneralizedTime (`YYYYMMDDHHMMSSZ`).
fn der_time(tag: u8, bytes: &[u8]) -> Option<DateTime<Utc>> {
    let text = std::str::from_utf8(bytes).ok()?.strip_suffix('Z')?;
    if !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let num = |s: &str| s.parse::<u32>().ok();
    let (year, rest) = match (tag, text.len()) {
        (0x17, 12) => {
            let yy = num(&text[..2])? as i32;
            (if yy >= 50 { 1900 + yy } else { 2000 + yy }, &text[2..])
        }
        (0x18, 14) => (num(&text[..4])? as i32, &text[4..]),
        _ => return None,
    };
    Utc.with_ymd_and_hms(
        year,
        num(&rest[0..2])?,
        num(&rest[2..4])?,
        num(&rest[4..6])?,
        num(&rest[6..8])?,
        num(&rest[8..10])?,
    )
    .single()
}

// ── the live acceptor ─────────────────────────────────────────────────────────

/// The certificate the acceptor presents, swapped in place on a reissue.
struct Resolver(RwLock<Arc<CertifiedKey>>);

impl std::fmt::Debug for Resolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Resolver(..)")
    }
}

impl ResolvesServerCert for Resolver {
    // SNI is ignored: clients connect by address and pin the key.
    fn resolve(&self, _hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(Arc::clone(&self.0.read().unwrap()))
    }
}

fn certified(identity: &Identity) -> Arc<CertifiedKey> {
    Arc::new(CertifiedKey::new(
        vec![CertificateDer::from(identity.cert_der.clone())],
        Arc::clone(&identity.signing),
    ))
}

/// The listener's TLS: the identity and the acceptor built on it. A
/// [`TlsState::swap`] changes the certificate new handshakes get; established
/// connections are not touched.
pub struct TlsState {
    current: RwLock<Identity>,
    resolver: Arc<Resolver>,
    acceptor: TlsAcceptor,
}

impl std::fmt::Debug for TlsState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TlsState")
            .field("identity", &*self.current.read().unwrap())
            .finish_non_exhaustive()
    }
}

impl TlsState {
    /// TLS 1.3 and 1.2 (the ring provider's defaults: ECDHE with AES-GCM or
    /// ChaCha20-Poly1305), ALPN `http/1.1`, no client authentication.
    pub fn new(identity: Identity) -> Arc<Self> {
        let resolver = Arc::new(Resolver(RwLock::new(certified(&identity))));
        let mut config = rustls::ServerConfig::builder_with_provider(provider())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .expect("the ring provider supports TLS 1.3 and 1.2")
            .with_no_client_auth()
            .with_cert_resolver(Arc::clone(&resolver) as Arc<dyn ResolvesServerCert>);
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Arc::new(Self {
            current: RwLock::new(identity),
            resolver,
            acceptor: TlsAcceptor::from(Arc::new(config)),
        })
    }

    /// The identity new handshakes present.
    pub fn identity(&self) -> Identity {
        self.current.read().unwrap().clone()
    }

    /// Present `identity` to new handshakes from now on.
    pub fn swap(&self, identity: Identity) {
        *self.resolver.0.write().unwrap() = certified(&identity);
        *self.current.write().unwrap() = identity;
    }

    pub fn acceptor(&self) -> &TlsAcceptor {
        &self.acceptor
    }
}

/// Check every [`REISSUE_CHECK_EVERY`] whether the certificate is due, and
/// reissue and swap it when it is. A failure is logged and tried again at the
/// next check; TLS keeps serving the certificate it has.
pub fn spawn_reissue_timer(state: Arc<TlsState>, dir: PathBuf) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(REISSUE_CHECK_EVERY);
        tick.tick().await;
        loop {
            tick.tick().await;
            match reissue_if_due(&dir, &state.identity(), Utc::now()) {
                Ok(Some(identity)) => state.swap(identity),
                Ok(None) => {}
                Err(e) => error!("TLS certificate reissue failed: {e}"),
            }
        }
    });
}

// ── the connection's stream ───────────────────────────────────────────────────

/// A stream that first gives back `head` (bytes already read to route the
/// connection), then reads on from `inner`.
pub struct Rewind<S> {
    head: Vec<u8>,
    pos: usize,
    inner: S,
}

impl<S> Rewind<S> {
    pub fn new(head: Vec<u8>, inner: S) -> Self {
        Self {
            head,
            pos: 0,
            inner,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Rewind<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.pos < this.head.len() {
            let n = buf.remaining().min(this.head.len() - this.pos);
            buf.put_slice(&this.head[this.pos..this.pos + n]);
            this.pos += n;
            if this.pos == this.head.len() {
                this.head = Vec::new();
                this.pos = 0;
            }
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut this.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Rewind<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

/// An accepted device-listener connection: plaintext (exactly as before), or
/// TLS with the request head already read for routing.
pub enum ListenerIo {
    Plain(TcpStream),
    Tls(Box<Rewind<TlsStream<TcpStream>>>),
}

impl ListenerIo {
    /// Did the connection arrive over TLS?
    pub fn is_secure(&self) -> bool {
        matches!(self, ListenerIo::Tls(_))
    }
}

impl AsyncRead for ListenerIo {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            ListenerIo::Plain(s) => Pin::new(s).poll_read(cx, buf),
            ListenerIo::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for ListenerIo {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            ListenerIo::Plain(s) => Pin::new(s).poll_write(cx, buf),
            ListenerIo::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            ListenerIo::Plain(s) => Pin::new(s).poll_flush(cx),
            ListenerIo::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            ListenerIo::Plain(s) => Pin::new(s).poll_shutdown(cx),
            ListenerIo::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

// ── the client side: a satellite's pinned uplink ─────────────────────────────

/// Why a `sha256/…` pin is not usable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinError {
    /// It does not start with `sha256/`.
    Prefix,
    /// It is not 43 base64url characters after the prefix.
    Length,
    /// It holds a character outside base64url (or padding).
    Alphabet,
}

impl std::fmt::Display for PinError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            PinError::Prefix => "a pin starts with sha256/",
            PinError::Length => "a pin is sha256/ and 43 characters",
            PinError::Alphabet => "a pin holds only letters, digits, - and _",
        })
    }
}

impl std::error::Error for PinError {}

/// Check a pin given by the operator: `sha256/` and 43 base64url characters
/// (a SHA-256 digest, no padding). Returns it trimmed.
pub fn parse_pin(pin: &str) -> Result<String, PinError> {
    let pin = pin.trim();
    let body = pin.strip_prefix("sha256/").ok_or(PinError::Prefix)?;
    if !body
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(PinError::Alphabet);
    }
    if body.len() != 43 {
        return Err(PinError::Length);
    }
    // 43 characters of the alphabet are 258 bits: the last character must
    // carry no stray low bits (a canonical encoding of 32 bytes).
    match URL_SAFE_NO_PAD.decode(body) {
        Ok(d) if d.len() == 32 => Ok(pin.to_string()),
        _ => Err(PinError::Alphabet),
    }
}

/// The 32-byte digest inside a valid pin.
fn pin_digest(pin: &str) -> Result<[u8; 32], PinError> {
    let pin = parse_pin(pin)?;
    URL_SAFE_NO_PAD
        .decode(&pin["sha256/".len()..])
        .ok()
        .and_then(|d| d.try_into().ok())
        .ok_or(PinError::Alphabet)
}

/// Equal in time that does not depend on where the bytes differ.
fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// The DER SubjectPublicKeyInfo of a DER certificate (any key type).
fn cert_spki(cert: &CertificateDer<'_>) -> Option<Vec<u8>> {
    rustls::server::ParsedCertificate::try_from(cert)
        .ok()
        .map(|c| c.subject_public_key_info().as_ref().to_vec())
}

/// The client half of the pin: a rustls verifier that trusts exactly the key
/// whose SPKI hashes to the pin, ignoring names and dates (the certificate is
/// self-signed and reissued with the same key), and that **does** check the
/// handshake signature with that key. A handshake that presented another key
/// is remembered ([`PinnedVerifier::mismatch`]), so the caller can tell "the
/// key changed" from "unreachable".
pub struct PinnedVerifier {
    digest: [u8; 32],
    algs: rustls::crypto::WebPkiSupportedAlgorithms,
    seen: std::sync::Mutex<Option<String>>,
}

impl std::fmt::Debug for PinnedVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PinnedVerifier").finish_non_exhaustive()
    }
}

impl PinnedVerifier {
    /// A verifier for `pin` (see [`parse_pin`]).
    pub fn new(pin: &str) -> Result<Arc<Self>, PinError> {
        Ok(Arc::new(Self {
            digest: pin_digest(pin)?,
            algs: provider().signature_verification_algorithms,
            seen: std::sync::Mutex::new(None),
        }))
    }

    /// The pin of the key a handshake presented instead of the pinned one, if
    /// one did (the latest).
    pub fn mismatch(&self) -> Option<String> {
        self.seen.lock().ok().and_then(|s| s.clone())
    }
}

impl rustls::client::danger::ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        // The pin is the identity: names and dates are not checked (the
        // certificate is self-signed and reissued with the same key).
        let refused = || {
            rustls::Error::InvalidCertificate(
                rustls::CertificateError::ApplicationVerificationFailure,
            )
        };
        let spki = cert_spki(end_entity).ok_or_else(refused)?;
        let seen: [u8; 32] = Sha256::digest(&spki).into();
        if ct_eq_32(&seen, &self.digest) {
            return Ok(rustls::client::danger::ServerCertVerified::assertion());
        }
        if let Ok(mut slot) = self.seen.lock() {
            *slot = Some(pin_of_spki(&spki));
        }
        Err(refused())
    }

    // The signature over the handshake, with the certificate's own key: what
    // proves the peer holds the pinned key and is not replaying its
    // certificate. TLS 1.2 is never offered; the trait requires the method.
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algs)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.algs.supported_schemes()
    }
}

/// A rustls client config for a pinned uplink: the ring provider, TLS 1.3
/// only, ALPN `http/1.1`, no client certificate, `verifier` as the only trust.
pub fn pinned_client_config(verifier: Arc<PinnedVerifier>) -> Arc<rustls::ClientConfig> {
    let mut config = rustls::ClientConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("the ring provider speaks TLS 1.3")
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Arc::new(config)
}

/// The scheme of `url`, lower-cased (`""` when it has none).
pub(crate) fn scheme_of(url: &str) -> String {
    url.trim()
        .split_once("://")
        .map(|(s, _)| s.to_ascii_lowercase())
        .unwrap_or_default()
}

/// What a failed WebSocket dial says, with no secret in it: the HTTP status
/// and nothing of the request, or the kind of failure.
fn describe_ws_error(e: &tokio_tungstenite::tungstenite::Error) -> String {
    use tokio_tungstenite::tungstenite::Error as E;
    match e {
        E::Http(resp) => format!("the primary answered HTTP {}", resp.status().as_u16()),
        E::Io(io) => format!("no connection ({:?})", io.kind()),
        E::Tls(_) => "the TLS handshake failed".to_string(),
        E::ConnectionClosed | E::AlreadyClosed => {
            "the primary closed the connection during the handshake".to_string()
        }
        E::Url(_) => "the uplink url is not usable".to_string(),
        _ => "the WebSocket handshake failed".to_string(),
    }
}

/// Is `e` the primary's `426 tls_required` refusal of plaintext?
fn is_tls_required(e: &tokio_tungstenite::tungstenite::Error) -> bool {
    match e {
        tokio_tungstenite::tungstenite::Error::Http(resp) => {
            resp.status().as_u16() == 426
                && resp
                    .headers()
                    .get("X-Nostromo-Refused")
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.trim() == "tls_required")
        }
        _ => false,
    }
}

/// A WebSocket to the primary (over TLS or not).
pub type UplinkWs =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

/// Why an uplink connection did not open, classified for the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectFail {
    /// A pinned handshake met another key: its fingerprint (`7B10 …`).
    KeyChanged { seen_fingerprint: String },
    /// The primary refused plaintext (`426`, `X-Nostromo-Refused:
    /// tls_required`).
    SecureLinkNeeded,
    /// The url's scheme does not fit the transport (never dialled).
    WrongScheme,
    /// Anything else: no route, refused, a silent close, a timeout, a TLS
    /// failure other than the pin. The text names no secret.
    Unreachable(String),
}

/// Open the uplink's WebSocket to `url` with `transport`'s rules, presenting
/// `token` (if any) as a bearer token. The scheme is checked against the
/// transport **before** the `Authorization` header is built: a pinned or
/// public-roots transport dials `wss://` only, a plaintext one `ws://` only,
/// and nothing ever falls back from TLS to plaintext.
pub async fn connect_uplink(
    url: &str,
    transport: &crate::config::UplinkTransport,
    token: Option<&str>,
) -> Result<UplinkWs, ConnectFail> {
    use crate::config::UplinkTransport;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::Connector;
    let scheme = scheme_of(url);
    let fits = match transport {
        UplinkTransport::Pinned(_) | UplinkTransport::PublicRoots => scheme == "wss",
        UplinkTransport::Plaintext => scheme == "ws",
    };
    if !fits {
        return Err(ConnectFail::WrongScheme);
    }
    let mut req = url
        .trim()
        .into_client_request()
        .map_err(|_| ConnectFail::Unreachable("the uplink url is not usable".into()))?;
    // Only now, with the scheme confirmed: the token never rides a
    // connection its transport did not allow.
    if let Some(token) = token {
        let value =
            tokio_tungstenite::tungstenite::http::HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|_| {
                    ConnectFail::Unreachable("the token is not a valid header value".into())
                })?;
        req.headers_mut().insert("Authorization", value);
    }
    let (connector, verifier) = match transport {
        UplinkTransport::Pinned(pin) => {
            let verifier = PinnedVerifier::new(pin)
                .map_err(|e| ConnectFail::Unreachable(format!("the pin is not usable: {e}")))?;
            (
                Some(Connector::Rustls(pinned_client_config(Arc::clone(
                    &verifier,
                )))),
                Some(verifier),
            )
        }
        // tokio-tungstenite's own rustls config with the platform's roots.
        UplinkTransport::PublicRoots => (None, None),
        UplinkTransport::Plaintext => (Some(Connector::Plain), None),
    };
    match tokio_tungstenite::connect_async_tls_with_config(req, None, false, connector).await {
        Ok((ws, _)) => Ok(ws),
        Err(e) => {
            if let Some(seen) = verifier.as_ref().and_then(|v| v.mismatch()) {
                return Err(ConnectFail::KeyChanged {
                    seen_fingerprint: fingerprint_of_pin(&seen).unwrap_or_default(),
                });
            }
            if is_tls_required(&e) {
                return Err(ConnectFail::SecureLinkNeeded);
            }
            Err(ConnectFail::Unreachable(describe_ws_error(&e)))
        }
    }
}

/// What `nostromo uplink status` found, by a TLS handshake only (no token, no
/// request).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    /// `wss://`, the primary's key is the pinned one.
    KeyMatches,
    /// `wss://`, the primary presented another key (its fingerprint).
    KeyChanged { fingerprint: String },
    /// No answer, or no TLS handshake.
    Unreachable,
    /// `ws://`: nothing to probe.
    Plaintext,
    /// `wss://` without a pin.
    NotPinned,
}

/// Probe `url` for `pin` (see [`Probe`]): a TCP connect and a TLS handshake
/// within `limit`, nothing sent after it.
pub async fn probe(url: &str, pin: Option<&str>, limit: Duration) -> Probe {
    let Some(rest) = url.trim().split_once("://").map(|(_, r)| r) else {
        return Probe::Unreachable;
    };
    match scheme_of(url).as_str() {
        "ws" => return Probe::Plaintext,
        "wss" => {}
        _ => return Probe::Unreachable,
    }
    let Some(pin) = pin else {
        return Probe::NotPinned;
    };
    let Ok(verifier) = PinnedVerifier::new(pin) else {
        return Probe::Unreachable;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let Some((host, port)) = split_authority(authority) else {
        return Probe::Unreachable;
    };
    let Ok(name) = rustls::pki_types::ServerName::try_from(host.clone()) else {
        return Probe::Unreachable;
    };
    let connector = tokio_rustls::TlsConnector::from(pinned_client_config(Arc::clone(&verifier)));
    let handshake = async {
        let tcp = TcpStream::connect((host.as_str(), port)).await?;
        connector.connect(name, tcp).await
    };
    match tokio::time::timeout(limit, handshake).await {
        Ok(Ok(mut stream)) => {
            // Nothing is sent: a close_notify and the socket goes.
            use tokio::io::AsyncWriteExt;
            let _ = tokio::time::timeout(Duration::from_secs(1), stream.shutdown()).await;
            Probe::KeyMatches
        }
        _ => match verifier.mismatch().and_then(|p| fingerprint_of_pin(&p)) {
            Some(fingerprint) => Probe::KeyChanged { fingerprint },
            None => Probe::Unreachable,
        },
    }
}

/// `host` and `port` of a url's authority (`[v6]:port` too). The port
/// defaults to 443 (wss).
fn split_authority(authority: &str) -> Option<(String, u16)> {
    let authority = authority.rsplit('@').next()?;
    if let Some(v6) = authority.strip_prefix('[') {
        let (host, after) = v6.split_once(']')?;
        let port = match after.strip_prefix(':') {
            Some(p) => p.parse().ok()?,
            None => 443,
        };
        return Some((host.to_string(), port));
    }
    match authority.rsplit_once(':') {
        Some((host, port)) => Some((host.to_string(), port.parse().ok()?)),
        None => Some((authority.to_string(), 443)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_426_answer_is_well_formed_and_its_length_is_right() {
        let text = std::str::from_utf8(HTTP_426_TLS_REQUIRED).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("HTTP/1.1 426 Upgrade Required\r\n"));
        assert_eq!(body, r#"{"error":"tls_required"}"#);
        assert!(head.contains(&format!("Content-Length: {}", body.len())));
    }

    #[test]
    fn a_certificate_s_validity_and_serial_are_read_back() {
        let dir = tempfile::tempdir().unwrap();
        let now = Utc.with_ymd_and_hms(2026, 12, 9, 12, 0, 0).unwrap();
        let loaded = load_or_create(&dir.path().join("tls"), now).unwrap();
        assert!(loaded.created);
        assert_eq!(loaded.identity.not_before(), now);
        assert_eq!(
            loaded.identity.not_after(),
            now + chrono::Duration::days(VALIDITY_DAYS)
        );
        assert_eq!(loaded.identity.serial_hex().len(), 32);
    }

    #[test]
    fn a_two_digit_year_is_read_per_rfc_5280() {
        assert_eq!(
            der_time(0x17, b"491231235959Z")
                .unwrap()
                .format("%Y")
                .to_string(),
            "2049"
        );
        assert_eq!(
            der_time(0x17, b"500101000000Z")
                .unwrap()
                .format("%Y")
                .to_string(),
            "1950"
        );
        assert!(der_time(0x17, b"5001010000Z").is_none());
    }

    #[test]
    fn a_url_s_authority_gives_its_host_and_port() {
        assert_eq!(
            split_authority("10.0.0.5:47101"),
            Some(("10.0.0.5".into(), 47101))
        );
        assert_eq!(split_authority("[::1]:47101"), Some(("::1".into(), 47101)));
        assert_eq!(
            split_authority("tokyo.local"),
            Some(("tokyo.local".into(), 443))
        );
        assert_eq!(split_authority("10.0.0.5:x"), None);
    }

    #[test]
    fn rewind_gives_back_the_head_first_then_the_rest() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        rt.block_on(async {
            use tokio::io::AsyncReadExt;
            let mut r = Rewind::new(b"GET / ".to_vec(), &b"HTTP/1.1\r\n"[..]);
            let mut out = String::new();
            r.read_to_string(&mut out).await.unwrap();
            assert_eq!(out, "GET / HTTP/1.1\r\n");
        });
    }
}
