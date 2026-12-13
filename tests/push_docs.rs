//! P1b: the repo is public, so no doc this change touches may carry a real APNs
//! identifier, and the privacy note must say what direct sending does.
//!
//! The operator's own Key ID and Team ID are not in this repository (that is the
//! point), so the scan is by shape: an id written where a placeholder
//! (`<KEY_ID>`, `<TEAM_ID>`, `<BUNDLE_ID>`) belongs fails. The test fixtures'
//! stand-in ids are assembled from pieces so this file does not hold them.

use regex::Regex;

const DOCS: [&str; 6] = [
    "README.md",
    "docs/push.md",
    "docs/prds/push-relay.md",
    "docs/device-approvals.md",
    "docs/push-enrichment.md",
    "docs/mother-focus.md",
];

fn read(rel: &str) -> String {
    std::fs::read_to_string(format!("{}/{rel}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

#[test]
fn no_doc_carries_an_apns_key_id_team_id_or_bundle_id() {
    let stand_ins = [
        ["ABC123", "DEFG"].concat(),
        ["TEAM12", "3456"].concat(),
        ["com.example", ".nostromo"].concat(),
    ];
    let key_file = Regex::new(r"AuthKey_[A-Z0-9]{10}\b").unwrap();
    let id_next_to_label =
        Regex::new(r"(?i)\b(key[_ ]?id|team[_ ]?id)\b[^\n<A-Za-z0-9]{0,8}[A-Z0-9]{10}\b").unwrap();
    let assigned_topic = Regex::new(r#"(?m)^\s*topic\s*=\s*"[^<"]"#).unwrap();
    let assigned_id = Regex::new(r#"(?m)^\s*(key_id|team_id)\s*=\s*"[^<"]"#).unwrap();
    for rel in DOCS {
        let text = read(rel);
        for re in [&key_file, &id_next_to_label, &assigned_topic, &assigned_id] {
            if let Some(m) = re.find(&text) {
                panic!("{rel} holds a real-looking identifier: {:?}", m.as_str());
            }
        }
        for id in &stand_ins {
            assert!(!text.contains(id.as_str()), "{rel} holds a test identifier");
        }
    }
}

#[test]
fn the_scan_bites_on_an_id_and_lets_a_placeholder_through() {
    let key_file = Regex::new(r"AuthKey_[A-Z0-9]{10}\b").unwrap();
    assert!(key_file.is_match("AuthKey_A1B2C3D4E5.p8"));
    assert!(!key_file.is_match("AuthKey_<KEY_ID>.p8"));
    let assigned = Regex::new(r#"(?m)^\s*(key_id|team_id)\s*=\s*"[^<"]"#).unwrap();
    assert!(assigned.is_match("key_id  = \"A1B2C3D4E5\""));
    assert!(!assigned.is_match("key_id  = \"<KEY_ID>\""));
}

#[test]
fn the_privacy_note_is_the_same_in_the_guide_and_the_prd_and_says_there_is_no_relay() {
    let note = [
        "Notifications go from the operator's own primary machine straight to",
        "Apple's push service; there is no relay and no cloud account. Apple holds a",
        "notification it could not deliver until it expires: four hours, or the",
        "decision's deadline, or the approval's timeout. A notification carries only",
        "the kind of item, the host's name, a short reference (a random job",
        "reference or a PR number), counts and ages and fixed",
        "phrases and, for a host marked personal, a non-work repository's name;",
        "never a question, a title, a name, a command or a work repository's name.",
        "The record of what was sent is kept on the primary for seven days.",
    ];
    for rel in ["docs/push.md", "docs/prds/push-relay.md"] {
        let text = read(rel);
        let quoted: Vec<&str> = text
            .lines()
            .filter_map(|l| l.strip_prefix("> "))
            .filter(|l| note.contains(l))
            .collect();
        assert_eq!(quoted, note, "{rel} carries the note verbatim");
    }
    let prd = read("docs/prds/push-relay.md");
    assert!(
        prd.lines().next().is_some() && prd.contains("Superseded 2026-12-12"),
        "the PRD says the relay was superseded"
    );
    assert!(
        !prd.contains("small relay that runs in a"),
        "the old note is gone"
    );
    let readme = read("README.md");
    assert!(!readme.contains("a relay you deploy"));
    assert!(readme.contains("docs/push.md"));
}
