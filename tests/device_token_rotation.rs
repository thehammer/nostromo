//! Two-phase token rotation in the device registry, with an injected clock,
//! and `devices.json` compatibility in both directions.
//!
//! THE WIRE §5: a rotation issues a **pending** token; the old one stays
//! valid; the first successful use of the pending one makes it the token and
//! the old one `Unknown` (never `Revoked`, which an older app reads as
//! "unpaired"); a pending token unused for 24 hours is dropped (the old one
//! stays); a second rotation replaces the pending one; a revoke clears both.
//! On disk the record gains `pending_token_hash` (base64url SHA-256, like
//! `token_hash`) and `pending_issued_at`, both absent when there is none, and
//! `last_transport`; an older daemon must still read the file and still find
//! the device's current token under `token_hash`.
//!
//! The listener-level behaviour (TLS only, to that connection, never logged)
//! is `tests/tls_listener.rs`.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{DateTime, Duration, Utc};
use nostromo::ipc::devices::{
    DeviceKind, DeviceRegistry, Egress, LastTransport, RevokedBy, SatelliteAdmin, TokenCheck,
    PENDING_TOKEN_TTL,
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

    /// `(id, token)` of a new device of `kind`.
    fn device(&self, name: &str, kind: DeviceKind) -> (String, String) {
        let admin = kind.is_satellite().then_some(SatelliteAdmin::RevokeOnly);
        let r = self
            .registry
            .redeem_with_egress(name, kind, admin, Some(Egress::Work), None)
            .unwrap();
        (r.device_id, r.token)
    }

    fn phone(&self, name: &str) -> (String, String) {
        self.device(name, DeviceKind::Iphone)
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
}

fn active(id: &str) -> TokenCheck {
    TokenCheck::Active { id: id.to_string() }
}

// ── the two phases ────────────────────────────────────────────────────────────

#[test]
fn the_pending_window_is_a_day() {
    assert_eq!(PENDING_TOKEN_TTL, Duration::hours(24));
}

#[test]
fn the_old_token_works_until_the_new_one_is_first_used_then_it_is_unknown_not_revoked() {
    let w = World::new();
    let (id, old) = w.phone("iPhone");
    let new = w.registry.rotate_token_at(&id, t0()).unwrap();
    assert_ne!(new, old);
    assert!(new.len() >= 32);

    assert_eq!(
        w.registry.validate_at(&old, t0() + Duration::minutes(1)),
        active(&id)
    );
    assert_eq!(
        w.registry.validate_at(&old, t0() + Duration::hours(2)),
        active(&id)
    );
    assert_eq!(
        w.registry.validate_at(&new, t0() + Duration::hours(3)),
        active(&id)
    );
    assert_eq!(
        w.registry.validate_at(&old, t0() + Duration::hours(4)),
        TokenCheck::Unknown
    );
    assert_eq!(
        w.registry.validate_at(&new, t0() + Duration::hours(5)),
        active(&id)
    );
    // Long after: the new token is simply the token (no pending clock on it).
    assert_eq!(
        w.registry.validate_at(&new, t0() + Duration::days(40)),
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
        restarted.validate_at(&old, t0() + Duration::hours(1)),
        active(&id)
    );
    assert_eq!(
        restarted.validate_at(&new, t0() + Duration::hours(2)),
        active(&id)
    );
    let rec = w.record(&id);
    assert_eq!(rec["token_hash"], json!(token_hash(&new)), "{rec}");
    assert!(rec.get("pending_token_hash").is_none(), "{rec}");
    assert!(rec.get("pending_issued_at").is_none(), "{rec}");
    // And the promotion is on disk: a further restart knows only the new token.
    let again = w.reload();
    assert_eq!(
        again.validate_at(&old, t0() + Duration::hours(3)),
        TokenCheck::Unknown
    );
    assert_eq!(
        again.validate_at(&new, t0() + Duration::hours(3)),
        active(&id)
    );
}

#[test]
fn a_pending_token_unused_for_a_day_is_dropped_and_the_old_one_stays() {
    let w = World::new();
    let (id, old) = w.phone("iPhone");
    let new = w.registry.rotate_token_at(&id, t0()).unwrap();
    assert_eq!(
        w.registry
            .validate_at(&new, t0() + Duration::hours(24) + Duration::seconds(1)),
        TokenCheck::Unknown
    );
    assert_eq!(
        w.registry.validate_at(&old, t0() + Duration::hours(25)),
        active(&id)
    );
    // Gone for good, not just at that instant.
    assert_eq!(
        w.registry.validate_at(&new, t0() + Duration::hours(25)),
        TokenCheck::Unknown
    );
}

#[test]
fn a_pending_token_just_inside_the_day_still_works() {
    let w = World::new();
    let (id, old) = w.phone("iPhone");
    let new = w.registry.rotate_token_at(&id, t0()).unwrap();
    assert_eq!(
        w.registry
            .validate_at(&new, t0() + Duration::hours(24) - Duration::minutes(1)),
        active(&id)
    );
    assert_eq!(
        w.registry.validate_at(&old, t0() + Duration::hours(24)),
        TokenCheck::Unknown
    );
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
    assert_eq!(w.registry.validate_at(&first, at), TokenCheck::Unknown);
    assert_eq!(w.registry.validate_at(&old, at), active(&id));
    assert_eq!(w.registry.validate_at(&second, at), active(&id));
    assert_eq!(w.registry.validate_at(&old, at), TokenCheck::Unknown);
    assert_eq!(w.registry.validate_at(&first, at), TokenCheck::Unknown);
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
        w.registry.validate_at(&second, t0() + Duration::hours(30)),
        active(&id)
    );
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
    assert_eq!(w.registry.validate_at(&a_new, t0()), active(&a));
    assert_eq!(w.registry.validate_at(&a_old, t0()), TokenCheck::Unknown);
    assert_eq!(w.registry.validate_at(&b_old, t0()), active(&b));
}

#[test]
fn validate_is_validate_at_now() {
    let w = World::new();
    let (id, old) = w.phone("iPhone");
    // Issued two days ago by the wall clock: `validate` drops it.
    let stale = w
        .registry
        .rotate_token_at(&id, Utc::now() - Duration::days(2))
        .unwrap();
    assert_eq!(w.registry.validate(&stale), TokenCheck::Unknown);
    assert_eq!(w.registry.validate(&old), active(&id));
    let fresh = w.registry.rotate_token_at(&id, Utc::now()).unwrap();
    assert_eq!(w.registry.validate(&fresh), active(&id));
    assert_eq!(w.registry.validate(&old), TokenCheck::Unknown);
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
    // It can rotate like any other.
    let new = registry.rotate_token_at("dev_1", t0()).unwrap();
    assert_eq!(registry.validate_at(&new, t0()), active("dev_1"));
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

#[test]
fn a_file_with_a_pending_token_and_a_transport_loads_into_an_older_daemons_record() {
    // Today's record, as an older daemon declares it: no new fields, and no
    // `deny_unknown_fields` (it never had one).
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
