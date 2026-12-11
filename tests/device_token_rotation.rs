//! Two-phase token rotation in the device registry, with an injected clock,
//! and `devices.json` compatibility in both directions.
//!
//! THE WIRE §5: a rotation issues a **pending** token; the old one stays
//! valid; the first use of the pending one **over TLS** makes it the token
//! and the old one `Unknown` (never `Revoked`, which an older app reads as
//! "unpaired"); a pending token presented over plaintext is discarded, never
//! promoted; a pending token unused for 24 hours is dropped (the old one
//! stays, and the dropped one is not remembered as replaced); a second
//! rotation replaces the pending one; a revoke clears all of it.
//!
//! A token a device replaced is remembered (the most recent four): presented
//! again it is answered exactly like a token nobody was issued, and the record
//! is flagged (`old_token_seen_at`), never revoked. `token_secured` says the
//! current token was minted over TLS and never seen in the clear.
//!
//! `validate` is a pure lookup of the current token; `validate_at(token, now,
//! secure)` is what the listener does.
//!
//! On disk the record gains `pending_token_hash` (base64url SHA-256, like
//! `token_hash`) and `pending_issued_at`, `last_transport`, `token_secured`,
//! `superseded_token_hashes` and `old_token_seen_at`, each absent when empty;
//! an older daemon must still read the file and still find the device's
//! current token under `token_hash`.
//!
//! What the hub checks before it rotates (code, proof, issuer, rate) and the
//! listener-level behaviour (TLS only, to that connection, never logged) are
//! `tests/tls_listener.rs`.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{DateTime, Duration, Utc};
use nostromo::ipc::devices::{
    DeviceKind, DeviceRegistry, DeviceStanding, DeviceSummary, Egress, LastTransport, RevokedBy,
    SatelliteAdmin, TokenCheck, OLD_TOKEN_FLAG_EVERY, PENDING_TOKEN_TTL,
};
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

fn token_hash(token: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(token.as_bytes()))
}

fn t0() -> DateTime<Utc> {
    "2026-12-01T12:00:00Z".parse().unwrap()
}

struct World {
    tmp: TempDir,
    registry: DeviceRegistry,
}

impl World {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let registry = DeviceRegistry::load(tmp.path().join("devices.json")).unwrap();
        World { tmp, registry }
    }

    fn path(&self) -> std::path::PathBuf {
        self.tmp.path().join("devices.json")
    }

    /// `(id, token)` of a new device of `kind`, made over plaintext (what
    /// every device was until TLS).
    fn device(&self, name: &str, kind: DeviceKind) -> (String, String) {
        self.device_over(name, kind, false)
    }

    /// `(id, token)` of a new device of `kind`; `secure` says it was made
    /// over TLS.
    fn device_over(&self, name: &str, kind: DeviceKind, secure: bool) -> (String, String) {
        let admin = kind.is_satellite().then_some(SatelliteAdmin::RevokeOnly);
        let r = self
            .registry
            .redeem_with_transport(name, kind, admin, Some(Egress::Work), None, secure)
            .unwrap();
        (r.device_id, r.token)
    }

    fn phone(&self, name: &str) -> (String, String) {
        self.device(name, DeviceKind::Iphone)
    }

    fn secure_phone(&self, name: &str) -> (String, String) {
        self.device_over(name, DeviceKind::Iphone, true)
    }

    /// `id`'s record as `devices.json` holds it.
    fn record(&self, id: &str) -> Value {
        let file: Value =
            serde_json::from_str(&std::fs::read_to_string(self.path()).unwrap()).unwrap();
        file["devices"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["id"] == id)
            .cloned()
            .unwrap_or_else(|| panic!("no record {id}"))
    }

    /// A second daemon reading the same file (a restart).
    fn reload(&self) -> DeviceRegistry {
        DeviceRegistry::load(self.path()).unwrap()
    }

    /// `id`'s row as the `devices` frame lists it.
    fn summary(&self, id: &str) -> DeviceSummary {
        summary_in(&self.registry, id)
    }

    /// Rotate `id` at `at` and present the new token over TLS a minute later:
    /// the new token, now the token.
    fn rotate_and_promote(&self, id: &str, at: DateTime<Utc>) -> String {
        let new = self.registry.rotate_token_at(id, at).unwrap();
        assert_eq!(
            self.registry
                .validate_at(&new, at + Duration::minutes(1), true),
            active(id)
        );
        new
    }
}

fn summary_in(registry: &DeviceRegistry, id: &str) -> DeviceSummary {
    let (devices, hosts) = registry.summaries(|_| false);
    devices
        .into_iter()
        .chain(hosts)
        .find(|d| d.id == id)
        .unwrap_or_else(|| panic!("no summary for {id}"))
}

fn active(id: &str) -> TokenCheck {
    TokenCheck::Active { id: id.to_string() }
}

/// The record's `superseded_token_hashes`, sorted (their order is the daemon's).
fn superseded_of(rec: &Value) -> Vec<String> {
    let mut hashes: Vec<String> = rec["superseded_token_hashes"]
        .as_array()
        .map(|a| a.iter().map(|h| h.as_str().unwrap().to_string()).collect())
        .unwrap_or_default();
    hashes.sort();
    hashes
}

// ── the two phases ────────────────────────────────────────────────────────────

#[test]
fn the_pending_window_is_a_day() {
    assert_eq!(PENDING_TOKEN_TTL, Duration::hours(24));
}

#[test]
fn the_old_token_works_until_the_new_one_is_first_used_over_tls_then_it_is_unknown_not_revoked() {
    let w = World::new();
    let (id, old) = w.phone("iPhone");
    let new = w.registry.rotate_token_at(&id, t0()).unwrap();
    assert_ne!(new, old);
    assert!(new.len() >= 32);

    assert_eq!(
        w.registry
            .validate_at(&old, t0() + Duration::minutes(1), true),
        active(&id)
    );
    assert_eq!(
        w.registry
            .validate_at(&old, t0() + Duration::hours(2), false),
        active(&id)
    );
    assert_eq!(
        w.registry
            .validate_at(&new, t0() + Duration::hours(3), true),
        active(&id)
    );
    assert_eq!(
        w.registry
            .validate_at(&old, t0() + Duration::hours(4), true),
        TokenCheck::Unknown
    );
    assert_eq!(
        w.registry
            .validate_at(&new, t0() + Duration::hours(5), true),
        active(&id)
    );
    // Long after: the new token is simply the token (no pending clock on it).
    assert_eq!(
        w.registry
            .validate_at(&new, t0() + Duration::days(40), true),
        active(&id)
    );
}

#[test]
fn a_rotation_is_on_disk_as_a_hash_and_a_time_and_the_promotion_replaces_the_token_hash() {
    let w = World::new();
    let (id, old) = w.phone("iPhone");
    let before = w.record(&id);
    assert!(before.get("pending_token_hash").is_none(), "{before}");
    assert!(before.get("pending_issued_at").is_none(), "{before}");

    let new = w.registry.rotate_token_at(&id, t0()).unwrap();
    let rec = w.record(&id);
    assert_eq!(rec["token_hash"], json!(token_hash(&old)), "{rec}");
    assert_eq!(rec["pending_token_hash"], json!(token_hash(&new)), "{rec}");
    let issued: DateTime<Utc> = rec["pending_issued_at"]
        .as_str()
        .expect("RFC 3339")
        .parse()
        .unwrap();
    assert_eq!(issued, t0());
    let file = std::fs::read_to_string(w.path()).unwrap();
    assert!(
        !file.contains(&new) && !file.contains(&old),
        "a plaintext token on disk"
    );

    // A restart keeps the pending token.
    let restarted = w.reload();
    assert_eq!(
        restarted.validate_at(&old, t0() + Duration::hours(1), true),
        active(&id)
    );
    assert_eq!(
        restarted.validate_at(&new, t0() + Duration::hours(2), true),
        active(&id)
    );
    let rec = w.record(&id);
    assert_eq!(rec["token_hash"], json!(token_hash(&new)), "{rec}");
    assert!(rec.get("pending_token_hash").is_none(), "{rec}");
    assert!(rec.get("pending_issued_at").is_none(), "{rec}");
    assert_eq!(
        superseded_of(&rec),
        vec![token_hash(&old)],
        "the replaced token is remembered, as a hash"
    );
    assert_eq!(rec["token_secured"], json!(true), "{rec}");
    // And the promotion is on disk: a further restart knows only the new token.
    let again = w.reload();
    assert_eq!(
        again.validate_at(&old, t0() + Duration::hours(3), true),
        TokenCheck::Unknown
    );
    assert_eq!(
        again.validate_at(&new, t0() + Duration::hours(3), true),
        active(&id)
    );
}

#[test]
fn a_promotion_is_a_change_the_registry_announces_like_a_revoke() {
    // The listener closes the connections of the replaced token when the
    // registry's epoch moves; a promotion must move it, a plain lookup must not.
    let w = World::new();
    let (id, old) = w.phone("iPhone");
    let mut epoch = w.registry.subscribe_epoch();
    let new = w.registry.rotate_token_at(&id, t0()).unwrap();
    let _ = epoch.borrow_and_update();
    assert_eq!(
        w.registry
            .validate_at(&old, t0() + Duration::minutes(1), true),
        active(&id)
    );
    assert!(
        !epoch.has_changed().unwrap(),
        "using the old token is no change"
    );
    assert_eq!(
        w.registry
            .validate_at(&new, t0() + Duration::minutes(2), true),
        active(&id)
    );
    assert!(epoch.has_changed().unwrap(), "a promotion is a change");
}

#[test]
fn a_pending_token_unused_for_a_day_is_dropped_and_the_old_one_stays() {
    let w = World::new();
    let (id, old) = w.phone("iPhone");
    let new = w.registry.rotate_token_at(&id, t0()).unwrap();
    assert_eq!(
        w.registry.validate_at(
            &new,
            t0() + Duration::hours(24) + Duration::seconds(1),
            true
        ),
        TokenCheck::Unknown
    );
    assert_eq!(
        w.registry
            .validate_at(&old, t0() + Duration::hours(25), true),
        active(&id)
    );
    // Gone for good, not just at that instant.
    assert_eq!(
        w.registry
            .validate_at(&new, t0() + Duration::hours(25), true),
        TokenCheck::Unknown
    );
}

#[test]
fn a_pending_token_dropped_after_a_day_is_not_remembered_as_replaced_and_flags_nothing() {
    let w = World::new();
    let (id, old) = w.phone("iPhone");
    let new = w.registry.rotate_token_at(&id, t0()).unwrap();
    let late = t0() + Duration::hours(25);
    assert_eq!(
        w.registry.validate_at(&new, late, true),
        TokenCheck::Unknown
    );
    assert_eq!(
        w.registry
            .validate_at(&new, late + Duration::hours(1), true),
        TokenCheck::Unknown
    );
    let rec = w.record(&id);
    assert!(rec.get("pending_token_hash").is_none(), "dropped: {rec}");
    assert!(
        rec.get("superseded_token_hashes").is_none(),
        "an unused pending token is not a replaced one: {rec}"
    );
    assert!(
        rec.get("old_token_seen_at").is_none(),
        "presenting it flags nothing: {rec}"
    );
    assert_eq!(rec["token_hash"], json!(token_hash(&old)), "{rec}");
    assert_eq!(w.summary(&id).old_token_seen_at, None);
}

#[test]
fn a_pending_token_just_inside_the_day_still_works() {
    let w = World::new();
    let (id, old) = w.phone("iPhone");
    let new = w.registry.rotate_token_at(&id, t0()).unwrap();
    assert_eq!(
        w.registry.validate_at(
            &new,
            t0() + Duration::hours(24) - Duration::minutes(1),
            true
        ),
        active(&id)
    );
    assert_eq!(
        w.registry
            .validate_at(&old, t0() + Duration::hours(24), true),
        TokenCheck::Unknown
    );
}

#[test]
fn a_pending_token_presented_over_plaintext_is_unknown_is_dropped_and_is_never_promoted() {
    let w = World::new();
    let (id, old) = w.phone("iPhone");
    let new = w.registry.rotate_token_at(&id, t0()).unwrap();

    // It crossed the network in the clear: answered like any unknown token.
    assert_eq!(
        w.registry
            .validate_at(&new, t0() + Duration::hours(1), false),
        TokenCheck::Unknown
    );
    // The old token is still the token, and the record says so on disk.
    let rec = w.record(&id);
    assert_eq!(rec["token_hash"], json!(token_hash(&old)), "{rec}");
    assert!(rec.get("pending_token_hash").is_none(), "dropped: {rec}");
    assert!(rec.get("token_secured").is_none(), "never promoted: {rec}");
    assert_eq!(
        w.registry
            .validate_at(&old, t0() + Duration::hours(2), true),
        active(&id)
    );
    // Dropped for good: over TLS later it is still nobody's token.
    assert_eq!(
        w.registry
            .validate_at(&new, t0() + Duration::hours(3), true),
        TokenCheck::Unknown
    );
    assert_eq!(
        w.registry
            .validate_at(&old, t0() + Duration::hours(4), true),
        active(&id)
    );
    assert!(!w.summary(&id).token_secured);
}

#[test]
fn a_second_rotation_replaces_the_pending_token() {
    let w = World::new();
    let (id, old) = w.phone("iPhone");
    let first = w.registry.rotate_token_at(&id, t0()).unwrap();
    let second = w
        .registry
        .rotate_token_at(&id, t0() + Duration::minutes(5))
        .unwrap();
    assert_ne!(first, second);
    let at = t0() + Duration::minutes(10);
    assert_eq!(
        w.registry.validate_at(&first, at, true),
        TokenCheck::Unknown
    );
    assert_eq!(w.registry.validate_at(&old, at, true), active(&id));
    assert_eq!(w.registry.validate_at(&second, at, true), active(&id));
    assert_eq!(w.registry.validate_at(&old, at, true), TokenCheck::Unknown);
    assert_eq!(
        w.registry.validate_at(&first, at, true),
        TokenCheck::Unknown
    );
}

#[test]
fn a_replaced_pending_token_is_remembered_as_superseded() {
    let w = World::new();
    let (id, old) = w.phone("iPhone");
    let first = w.registry.rotate_token_at(&id, t0()).unwrap();
    let second = w
        .registry
        .rotate_token_at(&id, t0() + Duration::minutes(5))
        .unwrap();
    let rec = w.record(&id);
    assert_eq!(
        superseded_of(&rec),
        vec![token_hash(&first)],
        "the replaced pending hash goes to superseded: {rec}"
    );
    assert_eq!(
        rec["pending_token_hash"],
        json!(token_hash(&second)),
        "{rec}"
    );
    assert_eq!(rec["token_hash"], json!(token_hash(&old)), "{rec}");

    // Presented, it is refused like any unknown token, and the record is flagged.
    let at = t0() + Duration::minutes(30);
    assert_eq!(
        w.registry.validate_at(&first, at, true),
        TokenCheck::Unknown
    );
    assert_eq!(w.summary(&id).old_token_seen_at, Some(at));
    assert_eq!(w.registry.standing(&id), Some(DeviceStanding::Active));
    // The device's own tokens are untouched by it.
    assert_eq!(w.registry.validate_at(&old, at, true), active(&id));
}

#[test]
fn the_second_rotation_restarts_the_day() {
    let w = World::new();
    let (id, _old) = w.phone("iPhone");
    w.registry.rotate_token_at(&id, t0()).unwrap();
    let second = w
        .registry
        .rotate_token_at(&id, t0() + Duration::hours(20))
        .unwrap();
    assert_eq!(
        w.registry
            .validate_at(&second, t0() + Duration::hours(30), true),
        active(&id)
    );
}

// ── validate is a lookup ──────────────────────────────────────────────────────

#[test]
fn validate_is_a_pure_lookup_of_the_current_token_and_changes_nothing() {
    let w = World::new();
    let (id, old) = w.phone("iPhone");
    // A pending token issued by the wall clock, and one that is long stale.
    let fresh = w.registry.rotate_token_at(&id, Utc::now()).unwrap();
    let on_disk = std::fs::read(w.path()).unwrap();

    assert_eq!(w.registry.validate(&old), active(&id));
    // A pending token is not the token: a lookup does not promote it.
    assert_eq!(w.registry.validate(&fresh), TokenCheck::Unknown);
    assert_eq!(w.registry.validate("never issued"), TokenCheck::Unknown);
    assert_eq!(w.registry.validate(&old), active(&id));
    assert_eq!(
        std::fs::read(w.path()).unwrap(),
        on_disk,
        "a lookup wrote the file"
    );

    // Even the real promotion has to come through `validate_at`.
    assert_eq!(
        w.registry.validate_at(&fresh, Utc::now(), true),
        active(&id)
    );
    assert_eq!(w.registry.validate(&fresh), active(&id));
    assert_eq!(w.registry.validate(&old), TokenCheck::Unknown);
    // And a lookup of a superseded token flags nothing: only a connection does.
    assert!(
        w.record(&id).get("old_token_seen_at").is_none(),
        "{}",
        w.record(&id)
    );
}

#[test]
fn a_lookup_does_not_drop_a_stale_pending_token_or_flag_a_superseded_one() {
    let w = World::new();
    let (id, old) = w.phone("iPhone");
    let stale = w
        .registry
        .rotate_token_at(&id, Utc::now() - Duration::days(2))
        .unwrap();
    assert_eq!(w.registry.validate(&stale), TokenCheck::Unknown);
    assert!(
        w.record(&id).get("pending_token_hash").is_some(),
        "validate dropped the pending token: only validate_at does"
    );
    assert_eq!(w.registry.validate(&old), active(&id));
}

// ── a superseded token ────────────────────────────────────────────────────────

#[test]
fn a_superseded_token_is_unknown_like_one_never_issued_and_the_record_is_flagged_not_revoked() {
    for secure in [true, false] {
        let w = World::new();
        let (id, old) = w.phone("iPhone");
        let new = w.rotate_and_promote(&id, t0());
        let at = t0() + Duration::hours(2);

        // A token nobody was issued flags nothing.
        assert_eq!(
            w.registry.validate_at("never issued", at, secure),
            TokenCheck::Unknown
        );
        assert_eq!(w.summary(&id).old_token_seen_at, None);

        // The replaced one answers the same and leaves a mark.
        assert_eq!(
            w.registry.validate_at(&old, at, secure),
            TokenCheck::Unknown
        );
        let rec = w.record(&id);
        let seen: DateTime<Utc> = rec["old_token_seen_at"]
            .as_str()
            .unwrap_or_else(|| panic!("no old_token_seen_at ({secure}): {rec}"))
            .parse()
            .unwrap();
        assert_eq!(seen, at);
        assert_eq!(w.summary(&id).old_token_seen_at, Some(at));
        assert_eq!(
            w.registry.standing(&id),
            Some(DeviceStanding::Active),
            "never auto-revoked"
        );
        assert_eq!(
            w.registry.validate_at(&new, at, true),
            active(&id),
            "the real device is unaffected"
        );
        // The mark survives a restart.
        assert_eq!(
            summary_in(&w.reload(), &id).old_token_seen_at,
            Some(at),
            "{secure}"
        );
    }
}

/// Overwrite `devices.json` with a marker the daemon cannot have written, so
/// a later look at the file says whether the daemon wrote it again.
const UNTOUCHED: &str = "not written by the daemon";

fn plant_marker(w: &World) {
    std::fs::write(w.path(), UNTOUCHED).unwrap();
}

fn file_untouched(w: &World) -> bool {
    std::fs::read_to_string(w.path()).unwrap() == UNTOUCHED
}

#[test]
fn the_contract_flags_a_replaced_token_at_most_once_a_minute() {
    assert_eq!(OLD_TOKEN_FLAG_EVERY, Duration::minutes(1));
}

#[test]
fn a_hundred_sightings_of_a_replaced_token_in_a_minute_flag_and_write_once() {
    for secure in [true, false] {
        let w = World::new();
        let (id, old) = w.phone("iPhone");
        let _new = w.rotate_and_promote(&id, t0());
        let first = t0() + Duration::hours(2);

        let seen = w.registry.present(&old, first, secure, None);
        assert_eq!(seen.check, TokenCheck::Unknown);
        assert!(seen.changed, "the first sighting is announced ({secure})");
        assert_eq!(w.summary(&id).old_token_seen_at, Some(first));
        // From here on, any write of devices.json shows.
        plant_marker(&w);

        for n in 1..100 {
            let at = first + Duration::milliseconds(n * 500); // up to 49.5 s
            let again = w.registry.present(&old, at, secure, None);
            assert_eq!(
                again.check,
                TokenCheck::Unknown,
                "still answered like an unknown token (sighting {n})"
            );
            assert!(
                !again.changed,
                "sighting {n} was announced again ({secure})"
            );
        }
        assert!(
            file_untouched(&w),
            "devices.json was written for a sighting within the minute ({secure})"
        );
        assert_eq!(
            w.summary(&id).old_token_seen_at,
            Some(first),
            "the time of the first sighting stays ({secure})"
        );
        assert_eq!(w.registry.standing(&id), Some(DeviceStanding::Active));
    }
}

#[test]
fn a_replaced_token_seen_again_after_a_minute_is_flagged_again_with_the_new_time() {
    let w = World::new();
    let (id, old) = w.phone("iPhone");
    let _new = w.rotate_and_promote(&id, t0());
    let first = t0() + Duration::hours(2);
    assert!(w.registry.present(&old, first, true, None).changed);

    plant_marker(&w);
    let just_inside = first + Duration::seconds(59);
    assert!(!w.registry.present(&old, just_inside, true, None).changed);
    assert!(file_untouched(&w));

    let later = first + Duration::seconds(61);
    let seen = w.registry.present(&old, later, true, None);
    assert_eq!(seen.check, TokenCheck::Unknown);
    assert!(seen.changed, "a sighting after the minute is announced");
    assert!(!file_untouched(&w), "and written");
    assert_eq!(w.summary(&id).old_token_seen_at, Some(later));
    let rec = w.record(&id);
    assert_eq!(
        rec["old_token_seen_at"]
            .as_str()
            .unwrap()
            .parse::<DateTime<Utc>>()
            .unwrap(),
        later,
        "{rec}"
    );
    // The minute starts over from the new time.
    plant_marker(&w);
    assert!(
        !w.registry
            .present(&old, later + Duration::seconds(30), true, None)
            .changed
    );
    assert!(file_untouched(&w));
    assert_eq!(w.summary(&id).old_token_seen_at, Some(later));
}

#[test]
fn the_minute_is_kept_per_device() {
    let w = World::new();
    let (a, a_old) = w.phone("Ada's iPhone");
    let (b, b_old) = w.phone("Bo's iPhone");
    w.rotate_and_promote(&a, t0());
    w.rotate_and_promote(&b, t0());
    let at = t0() + Duration::hours(2);

    assert!(w.registry.present(&a_old, at, true, None).changed);
    // Another device's old token, a second later, is its own first sighting.
    let other = w
        .registry
        .present(&b_old, at + Duration::seconds(1), true, None);
    assert!(other.changed, "Bo's device was held to Ada's minute");
    assert_eq!(
        w.summary(&b).old_token_seen_at,
        Some(at + Duration::seconds(1))
    );
    assert_eq!(w.summary(&a).old_token_seen_at, Some(at));
}

#[test]
fn a_rotation_clears_the_flag_and_the_next_sighting_is_announced_at_once() {
    let w = World::new();
    let (id, old) = w.phone("iPhone");
    let _new = w.rotate_and_promote(&id, t0());
    let at = t0() + Duration::hours(2);
    assert!(w.registry.present(&old, at, true, None).changed);
    assert!(
        !w.registry
            .present(&old, at + Duration::seconds(5), true, None)
            .changed
    );

    // A new rotation clears the flag; the old token, seen seconds later,
    // is flagged again without waiting out the minute.
    let rotated_at = at + Duration::seconds(10);
    let _newer = w.registry.rotate_token_at(&id, rotated_at).unwrap();
    assert_eq!(w.summary(&id).old_token_seen_at, None);
    let seen_at = at + Duration::seconds(20);
    assert!(w.registry.present(&old, seen_at, true, None).changed);
    assert_eq!(w.summary(&id).old_token_seen_at, Some(seen_at));
}

#[test]
fn only_the_four_most_recent_replaced_tokens_are_remembered() {
    let w = World::new();
    let (id, first) = w.phone("iPhone");
    let mut tokens = vec![first];
    for n in 1..=6 {
        let at = t0() + Duration::hours(2 * n);
        let new = w.rotate_and_promote(&id, at);
        tokens.push(new);
    }
    // tokens[0..=5] were each replaced; the four most recent are [2..=5].
    let rec = w.record(&id);
    let mut want: Vec<String> = tokens[2..=5].iter().map(|t| token_hash(t)).collect();
    want.sort();
    assert_eq!(superseded_of(&rec), want, "{rec}");

    let later = t0() + Duration::days(2);
    for old in &tokens[..2] {
        assert_eq!(
            w.registry.validate_at(old, later, true),
            TokenCheck::Unknown
        );
    }
    assert!(
        w.record(&id).get("old_token_seen_at").is_none(),
        "a token forgotten more than four rotations ago is just unknown"
    );
    assert_eq!(
        w.registry.validate_at(&tokens[2], later, true),
        TokenCheck::Unknown
    );
    assert_eq!(w.summary(&id).old_token_seen_at, Some(later));
    assert_eq!(w.registry.validate_at(&tokens[6], later, true), active(&id));
}

#[test]
fn the_next_rotation_clears_the_old_token_flag() {
    let w = World::new();
    let (id, old) = w.phone("iPhone");
    let new = w.rotate_and_promote(&id, t0());
    assert_eq!(
        w.registry
            .validate_at(&old, t0() + Duration::hours(1), true),
        TokenCheck::Unknown
    );
    assert!(w.summary(&id).old_token_seen_at.is_some());

    let newer = w
        .registry
        .rotate_token_at(&id, t0() + Duration::hours(2))
        .unwrap();
    assert_eq!(w.summary(&id).old_token_seen_at, None);
    assert!(w.record(&id).get("old_token_seen_at").is_none());
    // The pending token has not replaced anything yet.
    assert_eq!(
        w.registry
            .validate_at(&new, t0() + Duration::hours(3), true),
        active(&id)
    );
    assert_eq!(
        w.registry
            .validate_at(&newer, t0() + Duration::hours(4), true),
        active(&id)
    );
}

#[test]
fn a_revoke_clears_the_pending_the_replaced_and_the_flag() {
    let w = World::new();
    let (id, old) = w.phone("iPhone");
    let new = w.rotate_and_promote(&id, t0());
    assert_eq!(
        w.registry
            .validate_at(&old, t0() + Duration::hours(1), true),
        TokenCheck::Unknown
    );
    let pending = w
        .registry
        .rotate_token_at(&id, t0() + Duration::hours(2))
        .unwrap();
    // Flag it again so the revoke has a flag to clear.
    let _ = w
        .registry
        .validate_at(&old, t0() + Duration::hours(3), true);
    assert!(w.record(&id).get("superseded_token_hashes").is_some());

    w.registry.revoke(&id, RevokedBy::Operator).unwrap();
    let rec = w.record(&id);
    for key in [
        "pending_token_hash",
        "pending_issued_at",
        "superseded_token_hashes",
        "old_token_seen_at",
    ] {
        assert!(rec.get(key).is_none(), "{key} outlived the revoke: {rec}");
    }
    assert_eq!(w.summary(&id).old_token_seen_at, None);
    assert_eq!(w.registry.validate(&new), TokenCheck::Revoked);
    // None of the ended tokens works, and a replaced one is not remembered.
    for token in [&old, &pending] {
        assert_ne!(
            w.registry
                .validate_at(token, t0() + Duration::hours(4), true),
            active(&id)
        );
    }
    assert_eq!(w.summary(&id).old_token_seen_at, None);
}

#[test]
fn a_revoke_clears_the_old_and_the_pending_token() {
    let w = World::new();
    let (id, old) = w.phone("iPhone");
    let new = w.registry.rotate_token_at(&id, t0()).unwrap();
    w.registry.revoke(&id, RevokedBy::Operator).unwrap();
    assert_eq!(w.registry.validate(&old), TokenCheck::Revoked);
    assert_ne!(w.registry.validate(&new), active(&id));
    let rec = w.record(&id);
    assert!(rec.get("pending_token_hash").is_none(), "{rec}");
    assert!(rec.get("pending_issued_at").is_none(), "{rec}");
    // A revoked device cannot rotate.
    assert!(w.registry.rotate_token_at(&id, t0()).is_err());
}

#[test]
fn only_an_active_phone_ipad_or_satellite_can_rotate() {
    let w = World::new();
    for kind in [DeviceKind::Iphone, DeviceKind::Ipad, DeviceKind::Satellite] {
        let (id, _) = w.device(&format!("{kind:?}"), kind);
        assert!(w.registry.rotate_token_at(&id, t0()).is_ok(), "{kind:?}");
    }
    let (watch, _) = w.device("Watch", DeviceKind::Watch);
    assert!(w.registry.rotate_token_at(&watch, t0()).is_err(), "a watch");
    assert!(w.record(&watch).get("pending_token_hash").is_none());
    assert!(w.registry.rotate_token_at("dev_nobody", t0()).is_err());
}

#[test]
fn rotating_one_device_leaves_every_other_device_alone() {
    let w = World::new();
    let (a, a_old) = w.phone("Ada's iPhone");
    let (b, b_old) = w.phone("Bo's iPhone");
    let a_new = w.registry.rotate_token_at(&a, t0()).unwrap();
    assert!(w.record(&b).get("pending_token_hash").is_none());
    assert_eq!(w.registry.validate_at(&a_new, t0(), true), active(&a));
    assert_eq!(
        w.registry.validate_at(&a_old, t0(), true),
        TokenCheck::Unknown
    );
    assert_eq!(w.registry.validate_at(&b_old, t0(), true), active(&b));
    assert!(
        w.record(&b).get("old_token_seen_at").is_none(),
        "another device's token is no one's replaced token"
    );
}

// ── is the token current ──────────────────────────────────────────────────────

#[test]
fn only_the_current_token_of_the_device_is_current() {
    let w = World::new();
    let (id, old) = w.phone("iPhone");
    let (other, other_token) = w.phone("Other");
    assert!(w.registry.is_current_token(&id, &token_hash(&old)));
    assert!(!w.registry.is_current_token(&id, &token_hash(&other_token)));
    assert!(!w.registry.is_current_token(&other, &token_hash(&old)));
    assert!(!w.registry.is_current_token("dev_nobody", &token_hash(&old)));

    let new = w.registry.rotate_token_at(&id, t0()).unwrap();
    assert!(
        !w.registry.is_current_token(&id, &token_hash(&new)),
        "a pending token is not the current one"
    );
    assert!(w.registry.is_current_token(&id, &token_hash(&old)));
    let _ = w.registry.validate_at(&new, t0(), true);
    assert!(w.registry.is_current_token(&id, &token_hash(&new)));
    assert!(
        !w.registry.is_current_token(&id, &token_hash(&old)),
        "after a promotion the old token is not current"
    );

    w.registry.revoke(&id, RevokedBy::Operator).unwrap();
    assert!(!w.registry.is_current_token(&id, &token_hash(&new)));
}

// ── token_secured ─────────────────────────────────────────────────────────────

#[test]
fn a_device_made_over_tls_is_token_secured_and_one_made_over_plaintext_is_not() {
    let w = World::new();
    let (tls, _) = w.device_over("Over TLS", DeviceKind::Iphone, true);
    let (plain, _) = w.device_over("Over plaintext", DeviceKind::Ipad, false);
    let (old_way, _) = w
        .registry
        .redeem("Old way", DeviceKind::Iphone, None, None)
        .map(|r| (r.device_id, r.token))
        .unwrap();
    let (watch_tls, _) = w.device_over("Watch", DeviceKind::Watch, true);
    let (sat_tls, _) = w.device_over("kobe", DeviceKind::Satellite, true);

    assert!(w.summary(&tls).token_secured);
    assert!(!w.summary(&plain).token_secured);
    assert!(
        !w.summary(&old_way).token_secured,
        "`redeem` is the plaintext path"
    );
    assert!(w.summary(&watch_tls).token_secured);
    assert!(
        w.summary(&sat_tls).token_secured,
        "a satellite is listed in `hosts`"
    );
    assert_eq!(w.record(&tls)["token_secured"], json!(true));
    assert!(w.record(&plain).get("token_secured").is_none());
    assert!(w.record(&old_way).get("token_secured").is_none());
    assert!(w
        .reload()
        .summaries(|_| false)
        .0
        .iter()
        .any(|d| d.id == tls && d.token_secured));
}

#[test]
fn a_promotion_over_tls_makes_the_token_secured() {
    let w = World::new();
    let (id, _) = w.phone("iPhone");
    assert!(!w.summary(&id).token_secured);
    w.rotate_and_promote(&id, t0());
    assert!(w.summary(&id).token_secured);
    assert_eq!(w.record(&id)["token_secured"], json!(true));
}

#[test]
fn the_current_secured_token_presented_over_plaintext_is_no_longer_secured_and_stays_so() {
    let w = World::new();
    let (id, token) = w.secure_phone("iPhone");
    assert!(w.summary(&id).token_secured);

    // Over TLS it stays secure.
    assert_eq!(w.registry.validate_at(&token, t0(), true), active(&id));
    assert!(w.summary(&id).token_secured);

    // In the clear it is still served, and no longer secure.
    assert_eq!(
        w.registry
            .validate_at(&token, t0() + Duration::minutes(1), false),
        active(&id)
    );
    assert!(!w.summary(&id).token_secured);
    assert!(w.record(&id).get("token_secured").is_none());

    // A later TLS connection does not make it secure again: it crossed the
    // network in the clear. Only a rotation does.
    assert_eq!(
        w.registry
            .validate_at(&token, t0() + Duration::minutes(2), true),
        active(&id)
    );
    assert!(!w.summary(&id).token_secured);
    w.rotate_and_promote(&id, t0() + Duration::hours(1));
    assert!(w.summary(&id).token_secured);
}

// ── devices.json, both ways ───────────────────────────────────────────────────

/// A record exactly as a daemon from before this change writes it.
fn old_style_file(id: &str, token: &str) -> Value {
    json!({
        "server_id": "srv_0123456789",
        "devices": [{
            "id": id,
            "name": "Ada's iPhone",
            "kind": "iphone",
            "token_hash": token_hash(token),
            "paired_at": "2026-11-20T10:00:00Z",
            "last_seen_at": "2026-11-25T09:30:00Z",
            "revoked_at": null,
            "revoked_by": null
        }]
    })
}

#[test]
fn a_file_from_an_older_daemon_loads_and_its_token_works() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("devices.json");
    std::fs::write(&path, old_style_file("dev_1", "the-old-token").to_string()).unwrap();
    let registry = DeviceRegistry::load(&path).unwrap();
    assert_eq!(registry.validate("the-old-token"), active("dev_1"));
    let (devices, _) = registry.summaries(|_| false);
    assert_eq!(devices[0].last_transport, None);
    assert!(
        !devices[0].token_secured,
        "every token minted before TLS was minted in the clear"
    );
    assert_eq!(devices[0].old_token_seen_at, None);
    // It can rotate like any other.
    let new = registry.rotate_token_at("dev_1", t0()).unwrap();
    assert_eq!(registry.validate_at(&new, t0(), true), active("dev_1"));
}

#[test]
fn a_last_transport_this_daemon_does_not_know_loads_as_unknown() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("devices.json");
    let mut file = old_style_file("dev_1", "tok");
    file["devices"][0]["last_transport"] = json!("quic");
    std::fs::write(&path, file.to_string()).unwrap();
    let registry = DeviceRegistry::load(&path).expect("a newer value does not break the load");
    let (devices, _) = registry.summaries(|_| false);
    assert_eq!(devices[0].last_transport, Some(LastTransport::Unknown));
    assert_eq!(registry.validate("tok"), active("dev_1"));
}

/// Today's record, as an older daemon declares it: none of the new fields, and
/// no `deny_unknown_fields` (it never had one).
#[derive(Deserialize)]
#[allow(dead_code)]
struct OldRecord {
    id: String,
    name: String,
    kind: String,
    token_hash: String,
    #[serde(default)]
    admin: Option<String>,
    #[serde(default)]
    egress: Option<String>,
    paired_at: DateTime<Utc>,
    #[serde(default)]
    last_seen_at: Option<DateTime<Utc>>,
    #[serde(default)]
    revoked_at: Option<DateTime<Utc>>,
    #[serde(default)]
    revoked_by: Option<String>,
    #[serde(default)]
    act: Option<Value>,
}

#[derive(Deserialize)]
#[allow(dead_code)]
struct OldFile {
    #[serde(default)]
    server_id: String,
    #[serde(default)]
    devices: Vec<OldRecord>,
}

#[test]
fn a_file_with_a_pending_token_and_a_transport_loads_into_an_older_daemons_record() {
    let tmp = TempDir::new().unwrap();
    let path = tmp.path().join("devices.json");
    let mut file = old_style_file("dev_1", "the-old-token");
    file["devices"][0]["last_transport"] = json!("tls");
    std::fs::write(&path, file.to_string()).unwrap();
    let registry = DeviceRegistry::load(&path).unwrap();
    let new = registry.rotate_token_at("dev_1", t0()).unwrap();

    let written = std::fs::read_to_string(&path).unwrap();
    let raw: Value = serde_json::from_str(&written).unwrap();
    assert_eq!(
        raw["devices"][0]["pending_token_hash"],
        json!(token_hash(&new))
    );
    assert_eq!(
        raw["devices"][0]["last_transport"],
        json!("tls"),
        "kept on rewrite"
    );
    let old: OldFile = serde_json::from_str(&written).expect("an older daemon reads the file");
    // An older daemon still finds the device's current token where it looks.
    assert_eq!(old.devices[0].token_hash, token_hash("the-old-token"));
    assert_eq!(old.devices[0].kind, "iphone");
}

#[test]
fn a_file_with_a_secured_token_replaced_tokens_and_a_flag_loads_into_an_older_daemons_record() {
    let w = World::new();
    let (id, first) = w.secure_phone("iPhone");
    let second = w.rotate_and_promote(&id, t0());
    let third = w.rotate_and_promote(&id, t0() + Duration::hours(2));
    // The first token is replaced and shows up: flagged.
    let seen = t0() + Duration::hours(5);
    assert_eq!(
        w.registry.validate_at(&first, seen, true),
        TokenCheck::Unknown
    );

    let written = std::fs::read_to_string(w.path()).unwrap();
    let raw: Value = serde_json::from_str(&written).unwrap();
    let rec = &raw["devices"][0];
    assert_eq!(rec["token_secured"], json!(true), "{rec}");
    assert_eq!(
        superseded_of(rec),
        {
            let mut v = vec![token_hash(&first), token_hash(&second)];
            v.sort();
            v
        },
        "{rec}"
    );
    assert_eq!(
        rec["old_token_seen_at"]
            .as_str()
            .unwrap()
            .parse::<DateTime<Utc>>()
            .unwrap(),
        seen
    );
    assert!(
        !written.contains(&first) && !written.contains(&second) && !written.contains(&third),
        "a plaintext token on disk"
    );

    // A daemon that knows none of those fields reads it, and finds the token.
    let old: OldFile = serde_json::from_str(&written).expect("an older daemon reads the file");
    assert_eq!(old.devices[0].token_hash, token_hash(&third));
}

#[test]
fn what_this_daemon_wrote_loads_again_with_every_new_field_intact() {
    let w = World::new();
    let (id, first) = w.secure_phone("iPhone");
    let second = w.rotate_and_promote(&id, t0());
    let seen = t0() + Duration::hours(3);
    assert_eq!(
        w.registry.validate_at(&first, seen, true),
        TokenCheck::Unknown
    );

    let again = w.reload();
    let row = summary_in(&again, &id);
    assert!(row.token_secured);
    assert_eq!(row.old_token_seen_at, Some(seen));
    assert_eq!(again.validate_at(&second, seen, true), active(&id));
    // The replaced token is still remembered: it is refused and flagged again.
    let later = seen + Duration::hours(1);
    assert_eq!(again.validate_at(&first, later, false), TokenCheck::Unknown);
    assert_eq!(summary_in(&again, &id).old_token_seen_at, Some(later));
}

#[test]
fn a_record_that_never_used_the_new_fields_does_not_write_them() {
    let w = World::new();
    let (id, _) = w.phone("iPhone");
    let rec = w.record(&id);
    for key in [
        "token_secured",
        "superseded_token_hashes",
        "old_token_seen_at",
    ] {
        assert!(rec.get(key).is_none(), "{key} written for nothing: {rec}");
    }
    let (devices, _) = w.registry.summaries(|_| false);
    let wire = serde_json::to_value(&devices[0]).unwrap();
    assert!(wire.get("token_secured").is_none(), "{wire}");
    assert!(wire.get("old_token_seen_at").is_none(), "{wire}");
}
