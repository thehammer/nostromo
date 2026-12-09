//! The push facts on `approval_pending` (device approvals slice 2b), from the
//! outside: the wire form, who may carry the facts, and where they are stripped.
//!
//! A personal satellite may stamp four optional fields on its uplink copy of
//! `approval_pending`: `devices_may_answer`, `agent_class`, `repo` and
//! `repo_owner`. They are for the primary's push engine alone. So:
//!
//! * without them the frame is byte-identical to what it always was;
//! * `peer::outbound` clears them for **every** trust, so no phone, no Mac app
//!   and no other peer ever receives one;
//! * a work satellite never carries them (its metadata copy is rebuilt field by
//!   field, and the metadata shape rejects a frame that has one);
//! * the primary's ingest drops them from a work host's frame, keeps them on a
//!   personal host's, and refuses a frame from either whose facts contradict
//!   each other or are not the shapes the push text accepts.

use nostromo::ipc::devices::{Egress, SatelliteAdmin};
use nostromo::ipc::peer::{
    is_uplink_metadata_shape, outbound, redact_for_uplink_metadata, PeerTrust, SensitiveTags,
};
use nostromo::ipc::protocol::ServerMsg;
use nostromo::ipc::router::{ingest_from_satellite, IngestDrop, SatelliteRecord};
use nostromo::push::wire::AgentClass;
use serde_json::{json, Value};

const HOST: &str = "kobe";
const FACT_KEYS: [&str; 4] = ["devices_may_answer", "agent_class", "repo", "repo_owner"];

// ── helpers ───────────────────────────────────────────────────────────────────

fn decode(v: Value) -> ServerMsg {
    serde_json::from_value(v).expect("a valid approval_pending")
}

fn wire(m: &ServerMsg) -> Value {
    serde_json::to_value(m).unwrap()
}

fn keys(v: &Value) -> Vec<String> {
    let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
    k.sort();
    k
}

fn sorted(names: &[&str]) -> Vec<String> {
    let mut k: Vec<String> = names.iter().map(|s| (*s).to_string()).collect();
    k.sort();
    k
}

/// An `approval_pending` for `tag` and `count` from `host`, with `extra` merged in.
fn frame(tag: &str, count: u32, host: Option<&str>, extra: Value) -> ServerMsg {
    let mut v = json!({"type": "approval_pending", "tag": tag, "count": count});
    if let Some(h) = host {
        v["host"] = json!(h);
    }
    for (k, val) in extra.as_object().unwrap() {
        v[k] = val.clone();
    }
    decode(v)
}

/// The facts a personal satellite stamps when a request is held and a device
/// could answer.
fn facts() -> Value {
    json!({
        "devices_may_answer": true,
        "agent_class": "perri",
        "repo": "nostromo",
        "repo_owner": "thehammer",
    })
}

fn without_facts(m: &ServerMsg) -> Value {
    let mut v = wire(m);
    for k in FACT_KEYS {
        v.as_object_mut().unwrap().remove(k);
    }
    v
}

fn assert_no_facts(m: &ServerMsg, what: &str) {
    let v = wire(m);
    for k in FACT_KEYS {
        assert!(v.get(k).is_none(), "{what}: `{k}` is on the frame: {v}");
    }
}

/// Every trust a peer can have. The exhaustive `match` fails to compile when a
/// variant is added, so a new kind of peer cannot slip past these tests.
fn every_trust() -> Vec<PeerTrust> {
    let mut all = vec![
        PeerTrust::OperatorApp,
        PeerTrust::LocalOther,
        PeerTrust::Tcp,
        PeerTrust::Paired,
        PeerTrust::Routed,
    ];
    for admin in [
        SatelliteAdmin::Full,
        SatelliteAdmin::RevokeOnly,
        SatelliteAdmin::ReadOnly,
        SatelliteAdmin::Off,
    ] {
        all.push(PeerTrust::Satellite { admin });
    }
    for t in &all {
        match t {
            PeerTrust::OperatorApp
            | PeerTrust::LocalOther
            | PeerTrust::Tcp
            | PeerTrust::Paired
            | PeerTrust::Routed
            | PeerTrust::Satellite { .. } => {}
        }
    }
    all
}

fn personal() -> SatelliteRecord {
    SatelliteRecord {
        name: HOST.into(),
        egress: Egress::Personal,
    }
}

fn work() -> SatelliteRecord {
    SatelliteRecord {
        name: HOST.into(),
        egress: Egress::Work,
    }
}

/// The tag a work satellite sends for `tag` (pseudonymous), got the way the
/// satellite gets it: through its metadata redaction.
fn pseudonymous(tag: &str) -> String {
    let out = redact_for_uplink_metadata(
        frame(tag, 1, Some(HOST), json!({})),
        &[9u8; 32],
        &SensitiveTags::default(),
    )
    .expect("an approval count is metadata");
    wire(&out)["tag"].as_str().unwrap().to_string()
}

/// A personal host's frame, or a work host's, stamped with `extra`.
fn from_host(egress: Egress, count: u32, extra: Value) -> ServerMsg {
    let tag = match egress {
        Egress::Personal => "cody-b".to_string(),
        Egress::Work => pseudonymous("cody-b"),
    };
    frame(&tag, count, Some(HOST), extra)
}

fn record(egress: Egress) -> SatelliteRecord {
    match egress {
        Egress::Personal => personal(),
        Egress::Work => work(),
    }
}

const BOTH: [Egress; 2] = [Egress::Personal, Egress::Work];

// ── the wire form ─────────────────────────────────────────────────────────────

#[test]
fn a_bare_approval_pending_is_byte_for_byte_what_it_always_was() {
    let m = frame("cody-1", 2, None, json!({}));
    assert_eq!(
        serde_json::to_string(&m).unwrap(),
        r#"{"type":"approval_pending","tag":"cody-1","count":2}"#
    );
    let m = frame("cody-1", 0, None, json!({}));
    assert_eq!(keys(&wire(&m)), sorted(&["type", "tag", "count"]));
    let m = frame("cody-1", 2, Some(HOST), json!({}));
    assert_eq!(
        keys(&wire(&m)),
        sorted(&["type", "tag", "count", "host"]),
        "a host and nothing else"
    );
    assert_eq!(
        serde_json::to_string(&m).unwrap(),
        r#"{"type":"approval_pending","tag":"cody-1","count":2,"host":"kobe"}"#
    );
}

#[test]
fn a_stamped_approval_pending_carries_exactly_these_keys() {
    let m = frame("cody-1", 2, Some(HOST), facts());
    let v = wire(&m);
    assert_eq!(
        keys(&v),
        sorted(&[
            "type",
            "tag",
            "count",
            "host",
            "devices_may_answer",
            "agent_class",
            "repo",
            "repo_owner",
        ])
    );
    assert_eq!(v["devices_may_answer"], true);
    assert_eq!(v["agent_class"], "perri");
    assert_eq!(v["repo"], "nostromo");
    assert_eq!(v["repo_owner"], "thehammer");
    assert_eq!(v["count"], 2);
    assert_eq!(v["tag"], "cody-1");
    assert_eq!(v["host"], HOST);
}

#[test]
fn a_stamp_without_a_repo_has_no_repo_or_owner_key() {
    let m = frame(
        "cody-1",
        1,
        Some(HOST),
        json!({"devices_may_answer": true, "agent_class": "other"}),
    );
    assert_eq!(
        keys(&wire(&m)),
        sorted(&[
            "type",
            "tag",
            "count",
            "host",
            "devices_may_answer",
            "agent_class"
        ])
    );
}

#[test]
fn a_frame_built_in_code_serialises_the_same_as_one_decoded() {
    let built = ServerMsg::ApprovalPending {
        tag: "cody-1".into(),
        count: 2,
        host: Some(HOST.into()),
        devices_may_answer: true,
        agent_class: Some(AgentClass::Perri),
        repo: Some("nostromo".into()),
        repo_owner: Some("thehammer".into()),
    };
    assert_eq!(wire(&built), wire(&frame("cody-1", 2, Some(HOST), facts())));
    let bare = ServerMsg::ApprovalPending {
        tag: "cody-1".into(),
        count: 2,
        host: None,
        devices_may_answer: false,
        agent_class: None,
        repo: None,
        repo_owner: None,
    };
    assert_eq!(
        serde_json::to_string(&bare).unwrap(),
        r#"{"type":"approval_pending","tag":"cody-1","count":2}"#
    );
}

#[test]
fn every_agent_class_is_its_snake_case_word_on_the_wire() {
    for (class, word) in [
        (AgentClass::Mother, "mother"),
        (AgentClass::Perri, "perri"),
        (AgentClass::Fred, "fred"),
        (AgentClass::Teri, "teri"),
        (AgentClass::Claudia, "claudia"),
        (AgentClass::Other, "other"),
    ] {
        let m = ServerMsg::ApprovalPending {
            tag: "cody-1".into(),
            count: 1,
            host: None,
            devices_may_answer: true,
            agent_class: Some(class),
            repo: None,
            repo_owner: None,
        };
        assert_eq!(wire(&m)["agent_class"], word);
        let back = frame(
            "cody-1",
            1,
            None,
            json!({"devices_may_answer": true, "agent_class": word}),
        );
        assert_eq!(wire(&back), wire(&m));
    }
}

#[test]
fn a_frame_from_before_the_fields_decodes_with_the_fields_off() {
    let m: ServerMsg = serde_json::from_str(
        r#"{"type":"approval_pending","tag":"cody-1","count":2,"host":"kobe"}"#,
    )
    .unwrap();
    match m {
        ServerMsg::ApprovalPending {
            tag,
            count,
            host,
            devices_may_answer,
            agent_class,
            repo,
            repo_owner,
        } => {
            assert_eq!((tag.as_str(), count), ("cody-1", 2));
            assert_eq!(host.as_deref(), Some(HOST));
            assert!(!devices_may_answer);
            assert_eq!(agent_class, None);
            assert_eq!(repo, None);
            assert_eq!(repo_owner, None);
        }
        other => panic!("not an approval_pending: {other:?}"),
    }
}

#[test]
fn an_agent_class_this_build_does_not_know_decodes_as_other() {
    let m = frame(
        "cody-1",
        1,
        Some(HOST),
        json!({"devices_may_answer": true, "agent_class": "some-new-agent"}),
    );
    assert_eq!(wire(&m)["agent_class"], "other");
}

// ── the primary strips them on every path to every peer ──────────────────────

#[test]
fn no_peer_of_any_trust_is_ever_sent_a_stamped_field() {
    let tags = SensitiveTags::default();
    let stamped_forms = [
        frame("cody-1", 2, Some(HOST), facts()),
        frame("cody-1", 2, None, facts()),
        // Each field alone, though a consistent frame never has just one.
        frame("cody-1", 2, Some(HOST), json!({"devices_may_answer": true})),
        frame("cody-1", 2, Some(HOST), json!({"agent_class": "fred"})),
        frame("cody-1", 2, Some(HOST), json!({"repo": "nostromo"})),
        frame("cody-1", 2, Some(HOST), json!({"repo_owner": "thehammer"})),
    ];
    let mut delivered_to = 0;
    for trust in every_trust() {
        for stamped in &stamped_forms {
            let Some(out) = outbound(trust, stamped.clone(), &tags) else {
                continue;
            };
            delivered_to += 1;
            assert_no_facts(&out, &format!("{trust:?}"));
            assert_eq!(
                wire(&out),
                without_facts(stamped),
                "{trust:?}: the rest of the frame is untouched"
            );
        }
    }
    assert!(
        delivered_to >= 5 * stamped_forms.len(),
        "the app, a local peer, TCP, a paired phone and a routed read each get the count"
    );
}

#[test]
fn every_peer_that_gets_the_count_gets_it_stripped_even_a_local_one() {
    let tags = SensitiveTags::default();
    for trust in [
        PeerTrust::OperatorApp,
        PeerTrust::LocalOther,
        PeerTrust::Tcp,
        PeerTrust::Paired,
        PeerTrust::Routed,
    ] {
        let out = outbound(trust, frame("cody-1", 2, Some(HOST), facts()), &tags)
            .unwrap_or_else(|| panic!("{trust:?} is sent the count"));
        assert_eq!(
            serde_json::to_string(&out).unwrap(),
            r#"{"type":"approval_pending","tag":"cody-1","count":2,"host":"kobe"}"#,
            "{trust:?}"
        );
    }
}

#[test]
fn a_frame_without_the_fields_reaches_every_peer_byte_for_byte_unchanged() {
    let tags = SensitiveTags::default();
    for m in [
        frame("cody-1", 2, None, json!({})),
        frame("cody-1", 0, Some(HOST), json!({})),
    ] {
        let before = serde_json::to_string(&m).unwrap();
        for trust in every_trust() {
            if let Some(out) = outbound(trust, m.clone(), &tags) {
                assert_eq!(serde_json::to_string(&out).unwrap(), before, "{trust:?}");
            }
        }
    }
}

#[test]
fn a_session_that_is_sensitive_is_still_withheld_from_a_network_peer_stamped_or_not() {
    let tags = SensitiveTags::default();
    tags.mark_tag("cody-secret");
    let stamped = frame("cody-secret", 1, Some(HOST), facts());
    for trust in [PeerTrust::Tcp, PeerTrust::Paired, PeerTrust::Routed] {
        assert!(
            outbound(trust, stamped.clone(), &tags).is_none(),
            "{trust:?}"
        );
    }
}

// ── a work satellite never carries them ──────────────────────────────────────

#[test]
fn a_work_satellites_metadata_copy_never_carries_the_facts() {
    let tags = SensitiveTags::default();
    for stamped in [
        frame("cody-1", 2, Some(HOST), facts()),
        frame("cody-1", 2, Some(HOST), json!({"devices_may_answer": true})),
        frame("cody-1", 2, Some(HOST), json!({"agent_class": "fred"})),
        frame("cody-1", 2, Some(HOST), json!({"repo": "nostromo"})),
        frame("cody-1", 2, Some(HOST), json!({"repo_owner": "thehammer"})),
    ] {
        let out =
            redact_for_uplink_metadata(stamped, &[9u8; 32], &tags).expect("the count is metadata");
        assert_no_facts(&out, "work metadata copy");
        let v = wire(&out);
        assert_eq!(v["count"], 2, "the count itself is kept");
        assert_eq!(v["host"], HOST);
        assert_eq!(
            keys(&v),
            sorted(&["type", "tag", "count", "host"]),
            "exactly the bare frame"
        );
        assert!(is_uplink_metadata_shape(&out));
    }
}

#[test]
fn the_metadata_shape_rejects_a_frame_carrying_any_of_the_facts() {
    let tag = pseudonymous("cody-1");
    let bare = frame(&tag, 2, Some(HOST), json!({}));
    assert!(
        is_uplink_metadata_shape(&bare),
        "the bare frame is metadata"
    );
    for extra in [
        json!({"devices_may_answer": true}),
        json!({"agent_class": "perri"}),
        json!({"repo": "nostromo"}),
        json!({"repo_owner": "thehammer"}),
        facts(),
    ] {
        let m = frame(&tag, 2, Some(HOST), extra.clone());
        assert!(
            !is_uplink_metadata_shape(&m),
            "{extra} must not be metadata"
        );
    }
}

// ── the primary's ingest ─────────────────────────────────────────────────────

#[test]
fn a_work_hosts_stamped_frame_is_admitted_with_the_facts_dropped() {
    let tags = SensitiveTags::default();
    let stamped = from_host(Egress::Work, 2, facts());
    let bare = from_host(Egress::Work, 2, json!({}));
    let admitted = ingest_from_satellite(&work(), stamped, &tags).expect("admitted");
    assert_no_facts(&admitted, "work host, as broadcast");
    assert_eq!(wire(&admitted), wire(&bare), "exactly the bare frame");
}

#[test]
fn a_work_hosts_bare_frame_is_admitted_as_it_was() {
    let tags = SensitiveTags::default();
    let bare = from_host(Egress::Work, 3, json!({}));
    let admitted = ingest_from_satellite(&work(), bare.clone(), &tags).expect("admitted");
    assert_eq!(wire(&admitted), wire(&bare));
}

#[test]
fn a_personal_hosts_consistent_stamped_frame_is_admitted_with_the_facts_kept() {
    let tags = SensitiveTags::default();
    let stamped = from_host(Egress::Personal, 2, facts());
    let admitted = ingest_from_satellite(&personal(), stamped.clone(), &tags).expect("admitted");
    assert_eq!(wire(&admitted), wire(&stamped), "kept, byte for byte");
    assert_eq!(wire(&admitted)["devices_may_answer"], true);
    assert_eq!(wire(&admitted)["agent_class"], "perri");
    assert_eq!(wire(&admitted)["repo"], "nostromo");
    assert_eq!(wire(&admitted)["repo_owner"], "thehammer");
}

#[test]
fn a_personal_hosts_stamp_without_a_repo_is_admitted() {
    let tags = SensitiveTags::default();
    let stamped = from_host(
        Egress::Personal,
        1,
        json!({"devices_may_answer": true, "agent_class": "other"}),
    );
    let admitted = ingest_from_satellite(&personal(), stamped.clone(), &tags).expect("admitted");
    assert_eq!(wire(&admitted), wire(&stamped));
}

#[test]
fn a_personal_hosts_bare_frame_is_admitted_as_it_was() {
    let tags = SensitiveTags::default();
    for count in [0, 1, 7] {
        let bare = from_host(Egress::Personal, count, json!({}));
        let admitted = ingest_from_satellite(&personal(), bare.clone(), &tags).expect("admitted");
        assert_eq!(wire(&admitted), wire(&bare));
    }
}

#[test]
fn the_facts_do_not_open_the_network_filter_for_a_sensitive_session() {
    let tags = SensitiveTags::default();
    tags.mark_tag("cody-b");
    let stamped = from_host(Egress::Personal, 2, facts());
    assert_eq!(
        ingest_from_satellite(&personal(), stamped, &tags).unwrap_err(),
        IngestDrop::Egress,
        "refused as before: stamping a frame is not a way around the filter"
    );
}

#[test]
fn the_facts_do_not_excuse_a_frame_from_the_wrong_host() {
    let tags = SensitiveTags::default();
    for egress in BOTH {
        let tag = match egress {
            Egress::Personal => "cody-b".to_string(),
            Egress::Work => pseudonymous("cody-b"),
        };
        let forged = frame(&tag, 1, Some("another-host"), facts());
        assert_eq!(
            ingest_from_satellite(&record(egress), forged, &tags).unwrap_err(),
            IngestDrop::WrongHost,
            "{egress:?}"
        );
    }
}

/// A frame from `egress` that the primary must refuse for its facts.
fn assert_refused(egress: Egress, count: u32, extra: Value) {
    let tags = SensitiveTags::default();
    let m = from_host(egress, count, extra.clone());
    let r = ingest_from_satellite(&record(egress), m, &tags);
    assert!(
        matches!(r, Err(IngestDrop::ApprovalFacts)),
        "{egress:?} {extra} (count {count}) should be refused for its facts, got {r:?}"
    );
}

/// A frame from `egress` that the primary must admit.
fn assert_admitted(egress: Egress, count: u32, extra: Value) -> ServerMsg {
    let tags = SensitiveTags::default();
    let m = from_host(egress, count, extra.clone());
    ingest_from_satellite(&record(egress), m, &tags)
        .unwrap_or_else(|e| panic!("{egress:?} {extra} (count {count}) refused: {e:?}"))
}

#[test]
fn an_agent_class_without_devices_may_answer_is_refused() {
    for egress in BOTH {
        assert_refused(egress, 1, json!({"agent_class": "perri"}));
        assert_refused(
            egress,
            1,
            json!({"agent_class": "perri", "devices_may_answer": false}),
        );
    }
}

#[test]
fn a_repo_without_devices_may_answer_is_refused() {
    for egress in BOTH {
        assert_refused(egress, 1, json!({"repo": "nostromo"}));
        assert_refused(
            egress,
            1,
            json!({"repo": "nostromo", "repo_owner": "thehammer"}),
        );
    }
}

#[test]
fn a_repo_owner_without_devices_may_answer_is_refused() {
    for egress in BOTH {
        assert_refused(egress, 1, json!({"repo_owner": "thehammer"}));
    }
}

#[test]
fn devices_may_answer_with_no_request_held_is_refused() {
    for egress in BOTH {
        assert_refused(egress, 0, json!({"devices_may_answer": true}));
        assert_refused(egress, 0, facts());
    }
}

#[test]
fn a_repo_that_is_not_a_repository_name_is_refused() {
    let too_long = "r".repeat(41);
    for egress in BOTH {
        for bad in [
            "a/b",
            too_long.as_str(),
            "with space",
            "",
            "tab\tbed",
            "new\nline",
            "semi;colon",
            "quo\"te",
            "dollar$",
            "emoji\u{1F600}",
        ] {
            assert_refused(
                egress,
                1,
                json!({"devices_may_answer": true, "agent_class": "perri", "repo": bad}),
            );
        }
    }
}

#[test]
fn a_repo_owner_that_is_not_an_account_name_is_refused() {
    let too_long = "o".repeat(40);
    for egress in BOTH {
        for bad in [
            "a/b",
            too_long.as_str(),
            "with space",
            "",
            "under_score",
            "dot.ted",
            "tab\tbed",
            "new\nline",
            "emoji\u{1F600}",
        ] {
            assert_refused(
                egress,
                1,
                json!({
                    "devices_may_answer": true, "agent_class": "perri",
                    "repo": "nostromo", "repo_owner": bad,
                }),
            );
        }
    }
}

#[test]
fn a_repo_and_owner_at_the_longest_allowed_are_admitted() {
    // 40 characters of [A-Za-z0-9._-]; an owner of 39 of [A-Za-z0-9-].
    let repo = format!("{}._-", "R".repeat(37));
    assert_eq!(repo.chars().count(), 40);
    let owner = format!("{}-", "o".repeat(38));
    assert_eq!(owner.chars().count(), 39);
    let extra = json!({
        "devices_may_answer": true, "agent_class": "mother",
        "repo": repo, "repo_owner": owner,
    });
    let kept = assert_admitted(Egress::Personal, 1, extra.clone());
    assert_eq!(wire(&kept)["repo"], repo.as_str());
    assert_eq!(wire(&kept)["repo_owner"], owner.as_str());
    // A work host's is admitted too, without them.
    assert_no_facts(&assert_admitted(Egress::Work, 1, extra), "work host");
}

#[test]
fn names_with_the_characters_a_repository_may_have_are_admitted() {
    for (repo, owner) in [
        ("nostromo", "thehammer"),
        ("my_repo.v2-x", "the-hammer-9"),
        ("a", "b"),
        (".github", "Org-Name"),
    ] {
        let extra = json!({
            "devices_may_answer": true, "agent_class": "perri",
            "repo": repo, "repo_owner": owner,
        });
        assert_admitted(Egress::Personal, 2, extra.clone());
        assert_admitted(Egress::Work, 2, extra);
    }
}

#[test]
fn a_refused_frame_is_not_admitted_in_any_shape() {
    // The refusal is not "drop the bad field and carry on": the frame as a whole
    // goes, so the engine is never told a count the satellite contradicted.
    let tags = SensitiveTags::default();
    let m = from_host(
        Egress::Personal,
        1,
        json!({"devices_may_answer": true, "repo": "a/b"}),
    );
    assert!(ingest_from_satellite(&personal(), m, &tags).is_err());
}
