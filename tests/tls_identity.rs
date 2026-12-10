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
use nostromo::device_cli::{tls_rotate_text, tls_show_text};
use nostromo::ipc::tls::{self, CertNames};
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

fn names() -> CertNames {
    CertNames::for_listener("127.0.0.1", "127.0.0.1:47101".parse().unwrap())
}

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
    tls::load_or_create(dir, &names(), t0())
        .expect("a new identity")
        .identity
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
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
    let (_tmp, dir) = fresh();
    let loaded = tls::load_or_create(&dir, &names(), t0()).expect("created");
    assert!(loaded.created);
    let id = loaded.identity;

    assert_eq!(mode(&dir), 0o700, "the directory");
    assert_eq!(mode(&key_path(&dir)), 0o600, "the key");
    assert_eq!(mode(&cert_path(&dir)), 0o644, "the certificate");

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

    // Names a client may check, and the server-auth purpose.
    let der = id.cert_der();
    assert!(
        contains(der, &[0x87, 0x04, 127, 0, 0, 1]),
        "IP SAN 127.0.0.1"
    );
    assert!(contains(der, b"\x82\x08nostromo"), "DNS SAN nostromo");
    assert!(
        contains(
            der,
            &[0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01]
        ),
        "EKU serverAuth"
    );
    assert!(contains(der, b"nostromo 127.0.0.1"), "CN nostromo <host>");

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
    let again = tls::load_or_create(&dir, &names(), t0() + Duration::days(1)).unwrap();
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
        let err = tls::load_or_create(&dir, &names(), t0())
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
        let err = tls::load_or_create(&dir, &names(), t0())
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
        let err = tls::load_or_create(&dir, &names(), t0())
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

    let again = tls::load_or_create(&dir, &names(), at).unwrap();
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

    let shown = tls_show_text(&dir, false, at);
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
    let again =
        tls::load_or_create(&dir, &names(), first.not_after() - Duration::days(31)).unwrap();
    assert!(!again.reissued);
    assert_eq!(again.identity.cert_der(), first.cert_der());
    assert_eq!(contents(&dir), before);
}

#[test]
fn reissue_if_due_reissues_only_under_thirty_days_and_keeps_the_pin() {
    let (_tmp, dir) = fresh();
    let first = create(&dir);
    let key_before = read(&key_path(&dir));
    let not_yet = tls::reissue_if_due(
        &dir,
        &first,
        &names(),
        first.not_after() - Duration::days(31),
    )
    .unwrap();
    assert!(not_yet.is_none());
    let due = tls::reissue_if_due(
        &dir,
        &first,
        &names(),
        first.not_after() - Duration::days(29),
    )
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
        &names_for(&rig),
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
    let r = tls::rotate(&dir, &names(), t0() + Duration::days(3)).unwrap();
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
    let none = tls_show_text(&dir, false, t0());
    assert!(none.contains("No TLS identity yet"), "{none}");
    assert!(!key_path(&dir).exists(), "show made a key");

    let id = create(&dir);
    let before = contents(&dir);
    let key_pem = String::from_utf8(read(&key_path(&dir))).unwrap();
    let off = tls_show_text(&dir, false, t0());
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
    assert!(tls_show_text(&dir, true, t0()).contains("require_tls: on"));
    assert_no_key_material(&off, &key_pem, "tls show");
    assert_eq!(contents(&dir), before, "show changed a file");
}

#[test]
fn tls_rotate_without_yes_changes_nothing_and_with_yes_prints_both_fingerprints() {
    let (_tmp, dir) = fresh();
    let first = create(&dir);
    let old_pem = String::from_utf8(read(&key_path(&dir))).unwrap();
    let before = contents(&dir);

    let dry = tls_rotate_text(&dir, &names(), false, t0()).unwrap();
    assert!(dry.contains("--yes"), "{dry}");
    assert_eq!(
        contents(&dir),
        before,
        "rotate without --yes changed a file"
    );
    assert_eq!(tls::load(&dir).unwrap().unwrap().pin(), first.pin());

    let done = tls_rotate_text(&dir, &names(), true, t0()).unwrap();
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
    let err: tls::IdentityError = tls::load_or_create(&dir, &names(), t0()).expect_err("refused");
    assert_no_key_material(&err.to_string(), &key_pem, "IdentityError's Display");
    assert_no_key_material(&format!("{err:?}"), &key_pem, "IdentityError's Debug");
}
