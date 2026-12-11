//! The daemon's TLS identity, from outside: the files it keeps (and their
//! modes), what a restart loads, what it refuses rather than replace, the
//! reissue with the same key, the live swap, `tls rotate`, and the two CLI
//! texts (`nostromo tls show`, `nostromo tls rotate`).
//!
//! Every directory is a temp dir; the clock is injected. The pin and the
//! fingerprint are checked against the formula computed here (ring for the
//! key's point, sha2 and base64 for the rest), never against the daemon's own
//! helpers alone. The live swap runs a real rustls handshake against the real
//! listener (`tests/support/tls_rig.rs`).

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chrono::{DateTime, Duration, Utc};
use nostromo::config::DevicesConfig;
use nostromo::device_cli::{tls_rotate_text, tls_show_text};
use nostromo::ipc::devices::{DeviceKind, DeviceRegistry, Egress, RevokedBy, SatelliteAdmin};
use nostromo::ipc::tls;
use ring::rand::SystemRandom;
use ring::signature::{
    EcdsaKeyPair, Ed25519KeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING,
    ECDSA_P384_SHA384_ASN1_SIGNING,
};
use tempfile::TempDir;

#[path = "support/ws_rig.rs"]
mod rig;
use rig::*;
#[path = "support/tls_rig.rs"]
mod tls_rig;
#[path = "support/watch_rig.rs"]
mod watch;
use tls_rig::*;

fn t0() -> DateTime<Utc> {
    "2026-12-01T12:00:00Z".parse().unwrap()
}

/// A temp dir and the TLS dir inside it (not made yet).
fn fresh() -> (TempDir, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("tls");
    (tmp, dir)
}

fn mode(p: &Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

fn chmod(p: &Path, m: u32) {
    std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
}

fn key_path(dir: &Path) -> PathBuf {
    dir.join(tls::KEY_FILE)
}

fn cert_path(dir: &Path) -> PathBuf {
    dir.join(tls::CERT_FILE)
}

fn read(p: &Path) -> Vec<u8> {
    std::fs::read(p).unwrap()
}

/// Every name in `dir`, sorted, with its bytes.
fn contents(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut out: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| {
            (
                e.file_name().to_string_lossy().into_owned(),
                read(&e.path()),
            )
        })
        .collect();
    out.sort();
    out
}

fn pem(label: &str, der: &[u8]) -> String {
    let b64 = STANDARD.encode(der);
    let body: Vec<&str> = b64
        .as_bytes()
        .chunks(64)
        .map(|c| std::str::from_utf8(c).unwrap())
        .collect();
    format!(
        "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
        body.join("\n")
    )
}

/// Replace the key file with `text` at mode 0600.
fn put_key(dir: &Path, text: &str) {
    std::fs::write(key_path(dir), text).unwrap();
    chmod(&key_path(dir), 0o600);
}

fn create(dir: &Path) -> tls::Identity {
    tls::load_or_create(dir, t0())
        .expect("a new identity")
        .identity
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn count(haystack: &[u8], needle: &[u8]) -> usize {
    haystack
        .windows(needle.len())
        .filter(|w| *w == needle)
        .count()
}

/// Where the marker of the key published in `<tmp>/tls` lives.
fn marker_path(tmp: &TempDir) -> PathBuf {
    tmp.path().join(tls::PIN_MARKER_FILE)
}

/// The OCTET STRING inside the extension with OID `oid` (the encoded value).
fn extension_value(der: &[u8], oid: &[u8]) -> Option<Vec<u8>> {
    let mut needle = vec![0x06, oid.len() as u8];
    needle.extend_from_slice(oid);
    let at = der
        .windows(needle.len())
        .position(|w| w == needle.as_slice())?;
    let mut i = at + needle.len();
    if der.get(i) == Some(&0x01) {
        i += 3; // BOOLEAN critical
    }
    if der.get(i) != Some(&0x04) {
        return None;
    }
    let (len, skip) = match der[i + 1] {
        n if n < 0x80 => (n as usize, 2),
        0x81 => (der[i + 2] as usize, 3),
        0x82 => (((der[i + 2] as usize) << 8) | der[i + 3] as usize, 4),
        _ => return None,
    };
    der.get(i + skip..i + skip + len).map(<[u8]>::to_vec)
}

/// The certificate's subject is exactly `CN=nostromo` and its one subject
/// alternative name is the DNS name `nostromo`: no address, no host name. A
/// self-signed certificate's issuer is the same name, so the subject encoding
/// appears twice.
fn assert_names_say_nothing_about_this_machine(der: &[u8]) {
    let name_with = |string_tag: u8| {
        let mut name = vec![
            0x30, 0x13, 0x31, 0x11, 0x30, 0x0f, 0x06, 0x03, 0x55, 0x04, 0x03,
        ];
        name.extend_from_slice(&[string_tag, 0x08]);
        name.extend_from_slice(b"nostromo");
        name
    };
    let (utf8, printable) = (name_with(0x0c), name_with(0x13));
    assert_eq!(
        count(der, &utf8) + count(der, &printable),
        2,
        "the subject (and the issuer) must be exactly CN=nostromo"
    );
    // subjectAltName (2.5.29.17): one DNS name, `nostromo`.
    let san = extension_value(der, &[0x55, 0x1d, 0x11]).expect("a subjectAltName extension");
    let want = [vec![0x30, 0x0a, 0x82, 0x08], b"nostromo".to_vec()].concat();
    assert_eq!(san, want, "the only SAN is DNS:nostromo");
}

// ── creation ──────────────────────────────────────────────────────────────────

#[test]
fn the_contract_constants_are_397_days_and_30_days() {
    assert_eq!(tls::VALIDITY_DAYS, 397);
    assert_eq!(tls::REISSUE_BEFORE_DAYS, 30);
    assert_eq!(tls::KEY_FILE, "server-key.pem");
    assert_eq!(tls::CERT_FILE, "server-cert.pem");
    assert_eq!(tls::TLS_DIR_ENV, "NOSTROMO_TLS_DIR");
    assert_eq!(hex(&tls::SPKI_P256_PREFIX), SPKI_PREFIX_HEX);
}

#[test]
fn a_first_start_creates_a_p256_key_0600_and_a_certificate_0644_in_a_0700_directory() {
    install_log_capture();
    let (tmp, dir) = fresh();
    let loaded = tls::load_or_create(&dir, t0()).expect("created");
    assert!(loaded.created);
    let id = loaded.identity;

    assert_eq!(mode(&dir), 0o700, "the directory");
    assert_eq!(mode(&key_path(&dir)), 0o600, "the key");
    assert_eq!(mode(&cert_path(&dir)), 0o644, "the certificate");
    // The pin marker: in the parent of the TLS directory, one line, 0644.
    assert_eq!(
        read(&marker_path(&tmp)),
        format!("{}\n", id.pin()).into_bytes(),
        "the marker is the pin and a newline"
    );
    assert_eq!(mode(&marker_path(&tmp)), 0o644, "the marker");

    // The key is a PKCS#8 P-256 key, and the pin is the formula over its point.
    let key_pem = String::from_utf8(read(&key_path(&dir))).unwrap();
    assert!(
        key_pem.starts_with("-----BEGIN PRIVATE KEY-----"),
        "PKCS#8 PEM"
    );
    let pair = EcdsaKeyPair::from_pkcs8(
        &ECDSA_P256_SHA256_ASN1_SIGNING,
        &pem_body_der(&key_pem),
        &SystemRandom::new(),
    )
    .expect("a P-256 PKCS#8 key");
    let mut spki = unhex(SPKI_PREFIX_HEX);
    spki.extend_from_slice(pair.public_key().as_ref());
    assert_eq!(id.spki_der(), spki.as_slice());
    assert_eq!(id.pin(), pin_of(&spki));
    assert_eq!(id.fingerprint(), fingerprint_of(&spki));
    assert_eq!(tls::pin_of_spki(&spki), pin_of(&spki));

    // The certificate file is the identity's certificate, for that key.
    let cert_pem = String::from_utf8(read(&cert_path(&dir))).unwrap();
    assert!(cert_pem.starts_with("-----BEGIN CERTIFICATE-----"));
    assert_eq!(pem_body_der(&cert_pem), id.cert_der());
    assert_eq!(spki_in_cert(id.cert_der()), Some(spki));

    // 397 days, from about now.
    assert!(id.not_before() <= t0() && id.not_before() > t0() - Duration::days(1));
    assert_eq!((id.not_after() - id.not_before()).num_days(), 397);
    assert!(id.not_after() >= t0() + Duration::days(396));

    // The server-auth purpose, and the one name there is: clients pin the key
    // and ignore names, so the certificate says nothing about this machine.
    let der = id.cert_der();
    assert!(
        contains(
            der,
            &[0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01]
        ),
        "EKU serverAuth"
    );
    assert_names_say_nothing_about_this_machine(der);

    assert!(
        captured_logs().contains(&format!(
            "TLS identity created; fingerprint {}",
            id.fingerprint()
        )),
        "the creation is logged with its fingerprint"
    );
}

#[test]
fn a_restart_loads_the_same_key_and_certificate_and_writes_nothing() {
    let (_tmp, dir) = fresh();
    let first = create(&dir);
    let before = contents(&dir);
    let again = tls::load_or_create(&dir, t0() + Duration::days(1)).unwrap();
    assert!(!again.created);
    assert!(!again.reissued);
    assert_eq!(again.identity.pin(), first.pin());
    assert_eq!(again.identity.cert_der(), first.cert_der());
    assert_eq!(contents(&dir), before, "a restart rewrote a file");

    let read_only = tls::load(&dir).unwrap().expect("an identity");
    assert_eq!(read_only.pin(), first.pin());
    assert_eq!(read_only.cert_der(), first.cert_der());
}

#[test]
fn reading_with_no_key_finds_none_and_creates_nothing() {
    let (_tmp, dir) = fresh();
    assert!(tls::load(&dir).unwrap().is_none());
    assert!(!key_path(&dir).exists());
    assert!(!cert_path(&dir).exists());
}

// ── never regenerate silently ─────────────────────────────────────────────────

#[test]
fn a_key_open_to_other_users_is_refused_untouched_and_never_replaced() {
    for loose in [0o644, 0o640, 0o604, 0o660] {
        let (_tmp, dir) = fresh();
        create(&dir);
        chmod(&key_path(&dir), loose);
        let before = contents(&dir);
        let err = tls::load_or_create(&dir, t0())
            .err()
            .unwrap_or_else(|| panic!("a {loose:o} key was used"));
        assert!(err.to_string().contains("chmod 600"), "{loose:o}: {err}");
        assert!(
            tls::load(&dir).is_err(),
            "{loose:o}: read-only load used it"
        );
        assert_eq!(contents(&dir), before, "{loose:o}: a file changed");
        assert_eq!(
            mode(&key_path(&dir)),
            loose,
            "the mode was changed behind the operator"
        );
    }
}

#[test]
fn a_corrupt_key_is_refused_untouched_and_never_replaced() {
    let (_tmp, dir) = fresh();
    create(&dir);
    let real = String::from_utf8(read(&key_path(&dir))).unwrap();
    let truncated: String = real.lines().take(2).collect::<Vec<_>>().join("\n");
    for (what, text) in [
        ("not PEM at all", "not a key\n".to_string()),
        ("half a PEM", truncated),
        (
            "PEM armour around junk",
            "-----BEGIN PRIVATE KEY-----\nSECRETMARKERzzzzzzzzzzzzzzzz\n-----END PRIVATE KEY-----\n"
                .to_string(),
        ),
    ] {
        put_key(&dir, &text);
        let before = contents(&dir);
        let err = tls::load_or_create(&dir, t0())
            .err()
            .unwrap_or_else(|| panic!("{what}: a corrupt key was used or replaced"));
        assert!(
            err.to_string().contains("nostromo tls rotate --yes"),
            "{what}: {err}"
        );
        assert!(!err.to_string().contains("SECRETMARKER"), "{what}: echoes the file");
        assert!(!format!("{err:?}").contains("SECRETMARKER"), "{what}: echoes the file");
        assert_eq!(contents(&dir), before, "{what}: a file changed");
    }
}

#[test]
fn a_key_that_is_not_p256_is_refused_untouched_and_never_replaced() {
    let rng = SystemRandom::new();
    let ed25519 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
    let p384 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P384_SHA384_ASN1_SIGNING, &rng).unwrap();
    for (what, der) in [("Ed25519", ed25519.as_ref()), ("P-384", p384.as_ref())] {
        let (_tmp, dir) = fresh();
        create(&dir);
        put_key(&dir, &pem("PRIVATE KEY", der));
        let before = contents(&dir);
        let err = tls::load_or_create(&dir, t0())
            .err()
            .unwrap_or_else(|| panic!("an {what} key was used or replaced"));
        assert!(
            err.to_string().contains("nostromo tls rotate --yes"),
            "{what}: {err}"
        );
        assert!(tls::load(&dir).is_err(), "{what}");
        assert_eq!(contents(&dir), before, "{what}: a file changed");
    }
}

// ── reissue with the same key ─────────────────────────────────────────────────

#[test]
fn under_thirty_days_left_the_certificate_is_reissued_with_the_same_key() {
    let (_tmp, dir) = fresh();
    let first = create(&dir);
    let key_before = read(&key_path(&dir));
    let at = first.not_after() - Duration::days(29);

    let again = tls::load_or_create(&dir, at).unwrap();
    assert!(again.reissued, "29 days left: reissued");
    assert!(!again.created);
    let id = again.identity;
    assert_eq!(id.pin(), first.pin(), "the pin never changes on a reissue");
    assert_eq!(id.spki_der(), first.spki_der());
    assert_ne!(id.cert_der(), first.cert_der());
    assert_ne!(id.serial_hex(), first.serial_hex(), "a fresh serial");
    assert!(id.not_before() > first.not_before());
    assert!(id.not_after() > first.not_after());
    assert_eq!((id.not_after() - id.not_before()).num_days(), 397);
    assert_eq!(
        read(&key_path(&dir)),
        key_before,
        "the key file was rewritten"
    );
    assert_eq!(mode(&key_path(&dir)), 0o600);
    assert_eq!(
        pem_body_der(&String::from_utf8(read(&cert_path(&dir))).unwrap()),
        id.cert_der()
    );
    assert_eq!(mode(&cert_path(&dir)), 0o644);
    // A restart after it loads the new certificate.
    assert_eq!(tls::load(&dir).unwrap().unwrap().cert_der(), id.cert_der());

    let shown = tls_show_text(&dir, false.into(), None, at);
    assert!(
        shown.lines().any(|l| l.starts_with("Last reissue:")),
        "{shown}"
    );
}

#[test]
fn with_more_than_thirty_days_left_nothing_is_reissued() {
    let (_tmp, dir) = fresh();
    let first = create(&dir);
    let before = contents(&dir);
    let again = tls::load_or_create(&dir, first.not_after() - Duration::days(31)).unwrap();
    assert!(!again.reissued);
    assert_eq!(again.identity.cert_der(), first.cert_der());
    assert_eq!(contents(&dir), before);
}

#[test]
fn reissue_if_due_reissues_only_under_thirty_days_and_keeps_the_pin() {
    let (_tmp, dir) = fresh();
    let first = create(&dir);
    let key_before = read(&key_path(&dir));
    let not_yet =
        tls::reissue_if_due(&dir, &first, first.not_after() - Duration::days(31)).unwrap();
    assert!(not_yet.is_none());
    let due = tls::reissue_if_due(&dir, &first, first.not_after() - Duration::days(29))
        .unwrap()
        .expect("due");
    assert_eq!(due.pin(), first.pin());
    assert_ne!(due.serial_hex(), first.serial_hex());
    assert!(due.not_after() > first.not_after());
    assert_eq!(read(&key_path(&dir)), key_before);
}

#[tokio::test]
async fn a_live_tls_connection_survives_a_swap_and_the_next_handshake_gets_the_new_certificate() {
    let rig = Rig::new().await;
    let first = secure(&rig);
    let phone = rig.mint_device("iPhone");
    let mut live = tls_device(&rig, first.pin(), &phone.token, vec![]).await;
    let before = tls_stream(rig.ws_port, first.pin()).await.unwrap();
    assert_eq!(peer_cert(&before), first.cert_der());

    let new = tls::reissue_if_due(
        &tls_dir(&rig),
        &first,
        first.not_after() - Duration::days(29),
    )
    .unwrap()
    .expect("due");
    rig.hub
        .tls()
        .expect("the listener's TLS state")
        .swap(new.clone());

    // The open connection is not dropped...
    live.sync().await;
    assert_eq!(live.closed, None);
    // ...and a new handshake is given the new certificate, under the same pin.
    let after = tls_stream(rig.ws_port, first.pin())
        .await
        .expect("an old client's pin still holds");
    assert_eq!(peer_cert(&after), new.cert_der());
    assert_ne!(peer_cert(&after), first.cert_der());
    assert_eq!(
        rig.hub.tls().unwrap().identity().serial_hex(),
        new.serial_hex()
    );
}

// ── rotate ────────────────────────────────────────────────────────────────────

#[test]
fn rotate_makes_a_new_key_and_keeps_the_old_one_retired_at_0600() {
    let (_tmp, dir) = fresh();
    let first = create(&dir);
    let old_key = read(&key_path(&dir));
    let r = tls::rotate(&dir, t0() + Duration::days(3)).unwrap();
    assert_ne!(r.identity.pin(), first.pin());
    assert_eq!(r.old_fingerprint.as_deref(), Some(first.fingerprint()));
    let retired = r.retired.expect("the old key is kept");
    assert_eq!(retired.parent(), Some(dir.as_path()));
    assert!(
        retired
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("server-key.pem.retired-"),
        "{}",
        retired.display()
    );
    assert_eq!(read(&retired), old_key);
    assert_eq!(mode(&retired), 0o600);
    assert_ne!(read(&key_path(&dir)), old_key);
    assert_eq!(mode(&key_path(&dir)), 0o600);
    assert_eq!(tls::load(&dir).unwrap().unwrap().pin(), r.identity.pin());
}

// ── the CLI texts ─────────────────────────────────────────────────────────────

#[test]
fn tls_show_prints_the_pin_fingerprint_expiry_switch_and_key_mode_and_never_the_key() {
    let (_tmp, dir) = fresh();
    let none = tls_show_text(&dir, false.into(), None, t0());
    assert!(none.contains("No TLS identity yet"), "{none}");
    assert!(!key_path(&dir).exists(), "show made a key");

    let id = create(&dir);
    let before = contents(&dir);
    let key_pem = String::from_utf8(read(&key_path(&dir))).unwrap();
    let off = tls_show_text(&dir, false.into(), None, t0());
    for line in [
        format!("Pin: {}", id.pin()),
        format!("Fingerprint: {}", id.fingerprint()),
        format!(
            "Certificate: valid until {} (reissued automatically with the same key)",
            id.not_after().format("%Y-%m-%d")
        ),
        "require_tls: off".to_string(),
        "Key file: 0600".to_string(),
    ] {
        assert!(off.contains(&line), "missing {line:?} in:\n{off}");
    }
    assert!(tls_show_text(&dir, true.into(), None, t0()).contains("require_tls: on"));
    assert_no_key_material(&off, &key_pem, "tls show");
    assert_eq!(contents(&dir), before, "show changed a file");
}

#[test]
fn tls_rotate_without_yes_changes_nothing_and_with_yes_prints_both_fingerprints() {
    let (_tmp, dir) = fresh();
    let first = create(&dir);
    let old_pem = String::from_utf8(read(&key_path(&dir))).unwrap();
    let before = contents(&dir);

    let dry = tls_rotate_text(&dir, false, t0()).unwrap();
    assert!(dry.contains("--yes"), "{dry}");
    assert_eq!(
        contents(&dir),
        before,
        "rotate without --yes changed a file"
    );
    assert_eq!(tls::load(&dir).unwrap().unwrap().pin(), first.pin());

    let done = tls_rotate_text(&dir, true, t0()).unwrap();
    let now = tls::load(&dir).unwrap().unwrap();
    assert_ne!(now.pin(), first.pin());
    assert!(done.contains(first.fingerprint()), "{done}");
    assert!(done.contains(now.fingerprint()), "{done}");
    assert!(
        done.contains("Every device and satellite must be secured again"),
        "{done}"
    );
    assert!(done.contains("Restart nostromd."), "{done}");
    let new_pem = String::from_utf8(read(&key_path(&dir))).unwrap();
    assert_no_key_material(&done, &old_pem, "tls rotate (old key)");
    assert_no_key_material(&done, &new_pem, "tls rotate (new key)");
}

// ── key bytes never print ─────────────────────────────────────────────────────

#[test]
fn neither_the_identity_nor_an_identity_error_prints_key_bytes() {
    let (_tmp, dir) = fresh();
    let id = create(&dir);
    let key_pem = String::from_utf8(read(&key_path(&dir))).unwrap();
    assert_no_key_material(&format!("{id:?}"), &key_pem, "Identity's Debug");

    chmod(&key_path(&dir), 0o644);
    let err: tls::IdentityError = tls::load_or_create(&dir, t0()).expect_err("refused");
    assert_no_key_material(&err.to_string(), &key_pem, "IdentityError's Display");
    assert_no_key_material(&format!("{err:?}"), &key_pem, "IdentityError's Debug");
}

// ── the certificate says nothing about this machine ───────────────────────────

#[test]
fn the_certificate_is_cn_nostromo_with_one_dns_name_whatever_the_machine_and_a_reissue_and_a_rotate_keep_it_so(
) {
    let (_tmp, dir) = fresh();
    let first = create(&dir);
    assert_names_say_nothing_about_this_machine(first.cert_der());
    // No address of any kind, and no host name.
    assert!(!contains(first.cert_der(), &[0x87, 0x04]), "an IPv4 SAN");
    assert!(!contains(first.cert_der(), &[0x87, 0x10]), "an IPv6 SAN");
    let hostname = std::process::Command::new("hostname")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|h| h.trim().to_string())
        .filter(|h| h.len() > 3 && h != "nostromo");
    if let Some(hostname) = hostname {
        assert!(
            !contains(first.cert_der(), hostname.as_bytes()),
            "the certificate names this machine"
        );
    }

    let again = tls::reissue_if_due(&dir, &first, first.not_after() - Duration::days(29))
        .unwrap()
        .expect("due");
    assert_names_say_nothing_about_this_machine(again.cert_der());
    let rotated = tls::rotate(&dir, t0() + Duration::days(3)).unwrap();
    assert_names_say_nothing_about_this_machine(rotated.identity.cert_der());
}

// ── a key this server published is never silently replaced ────────────────────

/// A pin that is no key of ours (`tests/fixtures/tls/pin-vector.json`), and its
/// fingerprint.
const OTHER_PIN: &str = "sha256/rhiRHf52-8ly7bTSm8h2Ybx-R5K3wjN8fy8IVWSSWAM";
const OTHER_FINGERPRINT: &str = "AE18 911D FE76 FBC9";

#[test]
fn creating_a_key_publishes_its_pin_next_to_the_tls_directory_and_nothing_else_appears() {
    let (tmp, dir) = fresh();
    assert!(!marker_path(&tmp).exists(), "nothing published yet");
    let id = create(&dir);
    assert_eq!(
        read(&marker_path(&tmp)),
        format!("{}\n", id.pin()).into_bytes()
    );
    let mut names: Vec<String> = std::fs::read_dir(tmp.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        ["tls", "tls-pin"],
        "a temporary file was left beside the marker"
    );
    // A restart rewrites nothing.
    let before = read(&marker_path(&tmp));
    let _ = tls::load_or_create(&dir, t0() + Duration::days(1)).unwrap();
    assert_eq!(read(&marker_path(&tmp)), before);
}

#[test]
fn a_missing_key_with_a_published_marker_is_refused_naming_the_published_key_and_nothing_is_written(
) {
    let (tmp, dir) = fresh();
    let first = create(&dir);
    let marker_before = read(&marker_path(&tmp));
    std::fs::remove_file(key_path(&dir)).unwrap();
    let before = contents(&dir);

    let err = tls::load_or_create(&dir, t0() + Duration::days(1))
        .expect_err("a new key was made although this server published one");
    assert!(
        matches!(err, tls::IdentityError::KeyMissing { .. }),
        "{err:?}"
    );
    let text = err.to_string();
    assert!(
        text.contains(&format!(
            "server-key.pem is missing, but this server published key {}",
            first.fingerprint()
        )),
        "{text}"
    );
    assert!(text.contains("nostromo tls rotate --yes"), "{text}");
    assert!(!key_path(&dir).exists(), "a key was generated");
    assert_eq!(contents(&dir), before, "a file changed");
    assert_eq!(
        read(&marker_path(&tmp)),
        marker_before,
        "the marker changed"
    );
}

#[test]
fn a_tls_directory_that_is_gone_but_for_the_marker_is_not_a_reason_to_make_a_new_key() {
    let (tmp, dir) = fresh();
    let first = create(&dir);
    std::fs::remove_dir_all(&dir).unwrap();
    let err = tls::load_or_create(&dir, t0() + Duration::days(1))
        .expect_err("a new key was made although this server published one");
    assert!(
        matches!(err, tls::IdentityError::KeyMissing { .. }),
        "{err:?}"
    );
    assert!(err.to_string().contains(first.fingerprint()), "{err}");
    assert!(!key_path(&dir).exists());
    assert_eq!(
        read(&marker_path(&tmp)),
        format!("{}\n", first.pin()).into_bytes()
    );
}

#[test]
fn a_key_with_no_marker_is_loaded_unchanged_and_the_marker_is_written() {
    // What an earlier build of this daemon left: a key and a certificate.
    let (tmp, dir) = fresh();
    let first = create(&dir);
    std::fs::remove_file(marker_path(&tmp)).unwrap();
    let before = contents(&dir);

    let loaded = tls::load_or_create(&dir, t0() + Duration::days(1)).expect("the key loads");
    assert!(!loaded.created, "a key was made over the existing one");
    assert_eq!(loaded.identity.pin(), first.pin());
    assert_eq!(contents(&dir), before, "the key or certificate changed");
    assert_eq!(
        read(&marker_path(&tmp)),
        format!("{}\n", first.pin()).into_bytes()
    );
    assert_eq!(mode(&marker_path(&tmp)), 0o644);
}

#[test]
fn a_key_that_is_not_the_one_the_marker_names_is_refused_naming_both_and_nothing_is_written() {
    let (tmp, dir) = fresh();
    let first = create(&dir);
    std::fs::write(marker_path(&tmp), format!("{OTHER_PIN}\n")).unwrap();
    let before = contents(&dir);
    let marker_before = read(&marker_path(&tmp));

    let err = tls::load_or_create(&dir, t0() + Duration::days(1))
        .expect_err("a key other than the published one was used");
    assert!(
        matches!(err, tls::IdentityError::KeyMismatch { .. }),
        "{err:?}"
    );
    let text = err.to_string();
    assert!(text.contains(first.fingerprint()), "the key found: {text}");
    assert!(
        text.contains(OTHER_FINGERPRINT),
        "the key published: {text}"
    );
    assert!(text.contains("nostromo tls rotate --yes"), "{text}");
    assert_eq!(contents(&dir), before, "a file changed");
    assert_eq!(
        read(&marker_path(&tmp)),
        marker_before,
        "the marker changed"
    );
}

// A marker that exists but cannot be understood is still a published key: the
// key is never replaced (or the marker rewritten) behind the operator, and
// nothing about the marker's contents is printed.

/// What a damaged marker holds in the tests below; it must never be printed.
const GARBAGE: &str = "GARBAGE-MARKER-CONTENTS-31415";

/// The ways a marker can exist and still be of no use. Each puts its state in
/// the marker's place and says whether it can be set up here (mode 000 cannot
/// be unreadable to a process running as root).
#[derive(Clone, Copy, Debug)]
enum Damaged {
    Garbage,
    Empty,
    Unreadable,
    Directory,
}

const EVERY_DAMAGE: [Damaged; 4] = [
    Damaged::Garbage,
    Damaged::Empty,
    Damaged::Unreadable,
    Damaged::Directory,
];

/// Replace whatever is at the marker with `how`; `false` when that cannot be
/// done in this environment (the caller skips).
fn damage_marker(tmp: &TempDir, how: Damaged) -> bool {
    let path = marker_path(tmp);
    let _ = std::fs::remove_file(&path);
    match how {
        Damaged::Garbage => std::fs::write(&path, format!("{GARBAGE}\n")).unwrap(),
        Damaged::Empty => std::fs::write(&path, "").unwrap(),
        Damaged::Directory => std::fs::create_dir(&path).unwrap(),
        Damaged::Unreadable => {
            std::fs::write(&path, format!("{GARBAGE}\n")).unwrap();
            chmod(&path, 0o000);
            if std::fs::read(&path).is_ok() {
                // Running as root: mode 000 does not stop a read.
                chmod(&path, 0o644);
                return false;
            }
        }
    }
    true
}

/// The marker as it is now: a file's bytes, or "a directory" with its entries.
fn marker_state(tmp: &TempDir) -> String {
    let path = marker_path(tmp);
    let meta = std::fs::symlink_metadata(&path).unwrap();
    if meta.is_dir() {
        let mut names: Vec<String> = std::fs::read_dir(&path)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        return format!("directory {names:?}");
    }
    // Mode 000 cannot be read: then its mode and size are what there is to compare.
    format!(
        "file mode {:o} size {} bytes {:?}",
        mode(&path),
        meta.len(),
        std::fs::read(&path).ok()
    )
}

fn assert_says_nothing_of_the_marker(err: &tls::IdentityError, how: Damaged) {
    for text in [err.to_string(), format!("{err:?}")] {
        assert!(
            !text.contains(GARBAGE),
            "{how:?}: the error prints the marker's contents: {text}"
        );
    }
}

#[test]
fn an_unusable_marker_with_no_key_refuses_to_make_one_and_changes_nothing() {
    for how in EVERY_DAMAGE {
        let (tmp, dir) = fresh();
        create(&dir);
        std::fs::remove_file(key_path(&dir)).unwrap();
        if !damage_marker(&tmp, how) {
            continue;
        }
        let dir_before = contents(&dir);
        let marker_before = marker_state(&tmp);

        let err = tls::load_or_create(&dir, t0() + Duration::days(1))
            .err()
            .unwrap_or_else(|| panic!("{how:?}: a key was made although a marker exists"));
        assert!(
            matches!(err, tls::IdentityError::KeyMissing { .. }),
            "{how:?}: {err:?}"
        );
        assert!(
            err.to_string().contains("nostromo tls rotate --yes"),
            "{how:?}: the way out is named: {err}"
        );
        assert_says_nothing_of_the_marker(&err, how);
        assert!(!key_path(&dir).exists(), "{how:?}: a key was generated");
        assert_eq!(contents(&dir), dir_before, "{how:?}: a file changed");
        assert_eq!(marker_state(&tmp), marker_before, "{how:?}: marker touched");
        // Read-only paths agree and make nothing either.
        assert!(tls::load(&dir).unwrap().is_none(), "{how:?}");
        assert!(!key_path(&dir).exists(), "{how:?}");
    }
}

#[test]
fn an_unusable_marker_with_a_key_present_refuses_it_and_changes_nothing() {
    for how in EVERY_DAMAGE {
        let (tmp, dir) = fresh();
        create(&dir);
        if !damage_marker(&tmp, how) {
            continue;
        }
        let dir_before = contents(&dir);
        let marker_before = marker_state(&tmp);

        let err = tls::load_or_create(&dir, t0() + Duration::days(1))
            .err()
            .unwrap_or_else(|| {
                panic!("{how:?}: the key was used under a marker that says nothing")
            });
        assert!(
            matches!(err, tls::IdentityError::KeyMismatch { .. }),
            "{how:?}: {err:?}"
        );
        assert!(
            err.to_string().contains("nostromo tls rotate --yes"),
            "{how:?}: the way out is named: {err}"
        );
        assert_says_nothing_of_the_marker(&err, how);
        assert_eq!(contents(&dir), dir_before, "{how:?}: a file changed");
        assert_eq!(
            marker_state(&tmp),
            marker_before,
            "{how:?}: marker rewritten"
        );
    }
}

#[test]
fn an_unusable_marker_is_not_repaired_by_a_second_start_either() {
    for how in EVERY_DAMAGE {
        let (tmp, dir) = fresh();
        create(&dir);
        if !damage_marker(&tmp, how) {
            continue;
        }
        for day in 1..=2 {
            assert!(
                tls::load_or_create(&dir, t0() + Duration::days(day)).is_err(),
                "{how:?}: start {day} was served"
            );
        }
    }
}

#[test]
fn rotate_replaces_an_unusable_marker_and_the_next_start_is_served() {
    for how in EVERY_DAMAGE {
        for key_present in [true, false] {
            let (tmp, dir) = fresh();
            create(&dir);
            if !key_present {
                std::fs::remove_file(key_path(&dir)).unwrap();
            }
            if !damage_marker(&tmp, how) {
                continue;
            }
            let at = t0() + Duration::days(3);
            let rotated = tls::rotate(&dir, at)
                .unwrap_or_else(|e| panic!("{how:?} (key present {key_present}): {e}"));
            assert_eq!(
                std::fs::read(marker_path(&tmp)).unwrap(),
                format!("{}\n", rotated.identity.pin()).into_bytes(),
                "{how:?} (key present {key_present}): the marker names the new key"
            );
            assert_eq!(mode(&marker_path(&tmp)), 0o644);
            let loaded = tls::load_or_create(&dir, at + Duration::days(1))
                .unwrap_or_else(|e| panic!("{how:?} after rotate: {e}"));
            assert_eq!(loaded.identity.pin(), rotated.identity.pin());
            assert!(!loaded.created);
        }
    }
}

#[test]
fn tls_rotate_yes_recovers_from_an_unusable_marker_for_the_operator() {
    for how in EVERY_DAMAGE {
        let (tmp, dir) = fresh();
        create(&dir);
        if !damage_marker(&tmp, how) {
            continue;
        }
        let text = tls_rotate_text(&dir, true, t0() + Duration::days(3))
            .unwrap_or_else(|e| panic!("{how:?}: {e}"));
        assert!(text.contains("New pin: sha256/"), "{how:?}: {text}");
        assert!(tls::load_or_create(&dir, t0() + Duration::days(4)).is_ok());
    }
}

#[test]
fn tls_show_with_an_unusable_marker_says_so_makes_no_key_and_prints_no_marker_contents() {
    for how in EVERY_DAMAGE {
        let (tmp, dir) = fresh();
        create(&dir);
        std::fs::remove_file(key_path(&dir)).unwrap();
        if !damage_marker(&tmp, how) {
            continue;
        }
        let shown = tls_show_text(&dir, false.into(), None, t0());
        assert!(!shown.contains(GARBAGE), "{how:?}: {shown}");
        assert!(
            shown.contains("Published key:"),
            "{how:?}: a published key is still said to exist: {shown}"
        );
        assert!(!key_path(&dir).exists(), "{how:?}: show made a key");
    }
}

#[test]
fn rotating_publishes_the_new_pin() {
    let (tmp, dir) = fresh();
    let first = create(&dir);
    let rotated = tls::rotate(&dir, t0() + Duration::days(3)).unwrap();
    assert_ne!(rotated.identity.pin(), first.pin());
    assert_eq!(
        read(&marker_path(&tmp)),
        format!("{}\n", rotated.identity.pin()).into_bytes()
    );
    assert_eq!(mode(&marker_path(&tmp)), 0o644);
    // And the next start agrees with it.
    assert!(tls::load_or_create(&dir, t0() + Duration::days(4)).is_ok());
}

// ── nostromo tls show ─────────────────────────────────────────────────────────

#[test]
fn tls_show_prints_the_published_fingerprint_in_every_state_of_the_key() {
    let (tmp, dir) = fresh();
    let first = create(&dir);
    let show = |dir: &Path| tls_show_text(dir, false.into(), None, t0());
    assert!(show(&dir).contains(first.fingerprint()));

    // The marker names another key: both are shown.
    std::fs::write(marker_path(&tmp), format!("{OTHER_PIN}\n")).unwrap();
    let mismatch = show(&dir);
    assert!(mismatch.contains(first.fingerprint()), "{mismatch}");
    assert!(mismatch.contains(OTHER_FINGERPRINT), "{mismatch}");

    // The key is gone: what was published is still said.
    std::fs::write(marker_path(&tmp), format!("{}\n", first.pin())).unwrap();
    std::fs::remove_file(key_path(&dir)).unwrap();
    let missing = show(&dir);
    assert!(missing.contains(first.fingerprint()), "{missing}");
    assert!(!key_path(&dir).exists(), "show made a key");
}

#[test]
fn tls_show_says_so_when_require_tls_is_set_to_something_that_is_not_true_or_false() {
    let (_tmp, dir) = fresh();
    create(&dir);
    for bad in ["\"yes\"", "1", "[true]", "{ a = 1 }"] {
        let cfg: DevicesConfig = toml::from_str(&format!("require_tls = {bad}")).unwrap();
        let shown = tls_show_text(&dir, cfg.require_tls, None, t0());
        assert!(
            shown.contains("require_tls: on (the config value is not true or false; fix it)"),
            "{bad}: {shown}"
        );
    }
    let cfg: DevicesConfig = toml::from_str("require_tls = true").unwrap();
    let shown = tls_show_text(&dir, cfg.require_tls, None, t0());
    assert!(shown.contains("require_tls: on"), "{shown}");
    assert!(!shown.contains("fix it"), "{shown}");
}

fn registry_in(tmp: &TempDir) -> (DeviceRegistry, PathBuf) {
    let path = tmp.path().join("devices.json");
    (DeviceRegistry::load(&path).unwrap(), path)
}

#[test]
fn tls_show_lists_the_devices_and_satellites_that_are_not_secure_yet_in_file_order() {
    let (tmp, dir) = fresh();
    create(&dir);
    let (registry, path) = registry_in(&tmp);
    let phone = |name: &str, kind: DeviceKind, secure: bool| {
        registry
            .redeem_with_transport(name, kind, None, None, None, secure)
            .unwrap()
    };
    phone("Ada's iPhone", DeviceKind::Iphone, true);
    phone("iPad", DeviceKind::Ipad, false);
    let gone = phone("Old iPhone", DeviceKind::Iphone, false);
    registry
        .redeem_with_transport(
            "kobe",
            DeviceKind::Satellite,
            Some(SatelliteAdmin::RevokeOnly),
            Some(Egress::Work),
            None,
            false,
        )
        .unwrap();
    registry
        .revoke(&gone.device_id, RevokedBy::Operator)
        .unwrap();

    let shown = tls_show_text(&dir, false.into(), Some(&path), t0());
    assert!(
        shown.lines().any(|l| l == "Not secure yet: iPad, kobe"),
        "{shown}"
    );
    assert!(
        !shown.contains("Every device and satellite is secure."),
        "{shown}"
    );
    // Read-only: the file is as it was.
    assert!(
        !shown.contains("Old iPhone"),
        "a revoked device is not asked about: {shown}"
    );
}

#[test]
fn tls_show_says_every_device_and_satellite_is_secure_when_they_are_and_nothing_without_the_file() {
    let (tmp, dir) = fresh();
    create(&dir);
    let (registry, path) = registry_in(&tmp);
    registry
        .redeem_with_transport("Ada's iPhone", DeviceKind::Iphone, None, None, None, true)
        .unwrap();
    registry
        .redeem_with_transport(
            "kobe",
            DeviceKind::Satellite,
            Some(SatelliteAdmin::RevokeOnly),
            Some(Egress::Work),
            None,
            true,
        )
        .unwrap();
    let before = std::fs::read(&path).unwrap();
    let shown = tls_show_text(&dir, false.into(), Some(&path), t0());
    assert!(
        shown
            .lines()
            .any(|l| l == "Every device and satellite is secure."),
        "{shown}"
    );
    assert!(!shown.contains("Not secure yet"), "{shown}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "show wrote devices.json"
    );

    let without = tls_show_text(&dir, false.into(), None, t0());
    assert!(!without.contains("Not secure yet"), "{without}");
    assert!(!without.contains("Every device and satellite"), "{without}");
}

// ── nostromd's log filter ─────────────────────────────────────────────────────

/// Records `(target, level)` of every event that reaches it.
#[derive(Clone, Default)]
struct Seen(std::sync::Arc<std::sync::Mutex<Vec<(String, tracing::Level)>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Seen {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let meta = event.metadata();
        self.0
            .lock()
            .unwrap()
            .push((meta.target().to_string(), *meta.level()));
    }
}

#[test]
fn rustls_is_quiet_below_error_even_with_the_log_level_at_trace_and_nothing_else_is() {
    use tracing_subscriber::layer::SubscriberExt;
    let seen = Seen::default();
    let subscriber = tracing_subscriber::registry()
        .with(tls::quiet_wire_libraries(
            tracing_subscriber::EnvFilter::new("trace"),
        ))
        .with(seen.clone());
    tracing::subscriber::with_default(subscriber, || {
        tracing::trace!(target: "rustls::server::hs", "a hello");
        tracing::debug!(target: "rustls::common_state", "a state");
        tracing::info!(target: "rustls::client", "an info");
        tracing::warn!(target: "rustls::server", "a client's bad hello");
        tracing::warn!(target: "rustls", "a warning");
        tracing::error!(target: "rustls", "an error");
        tracing::error!(target: "rustls::server::hs", "a deeper error");
        tracing::trace!(target: "tungstenite::handshake::server", "a request head");
        tracing::debug!(target: "tokio_tungstenite", "a message");
        tracing::trace!(target: "nostromo::ipc::ws", "ours, at trace");
        tracing::warn!(target: "some_other_crate", "another crate's warning");
    });
    let seen = seen.0.lock().unwrap().clone();
    let rustls: Vec<_> = seen
        .iter()
        .filter(|(t, _)| t.starts_with("rustls"))
        .collect();
    assert!(
        rustls
            .iter()
            .all(|(_, level)| *level == tracing::Level::ERROR),
        "rustls events below error got through: {rustls:?}"
    );
    assert_eq!(rustls.len(), 2, "both rustls errors are kept: {rustls:?}");
    assert!(
        !seen.iter().any(|(t, _)| t.contains("tungstenite")),
        "the WebSocket library is held to errors (it prints request heads and messages): {seen:?}"
    );
    assert!(
        seen.iter()
            .any(|(t, l)| t == "nostromo::ipc::ws" && *l == tracing::Level::TRACE),
        "other targets are not quieted: {seen:?}"
    );
    assert!(
        seen.iter()
            .any(|(t, l)| t == "some_other_crate" && *l == tracing::Level::WARN),
        "{seen:?}"
    );
}
