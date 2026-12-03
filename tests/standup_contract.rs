//! The stand-up report contract against the shared fixtures
//! (`tests/fixtures/standup/`, `docs/standup-reports.md`).

use std::collections::BTreeSet;
use std::path::PathBuf;

use serde_json::Value;

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/standup")
}

fn manifest() -> Vec<Value> {
    let text = std::fs::read_to_string(fixtures().join("expected.json")).expect("expected.json");
    let v: Value = serde_json::from_str(&text).expect("expected.json is JSON");
    v["files"].as_array().expect("files array").clone()
}

#[test]
fn manifest_is_well_formed_and_names_every_fixture() {
    let entries = manifest();
    let mut named = BTreeSet::new();
    for e in &entries {
        let file = e["file"].as_str().expect("file");
        assert!(named.insert(file.to_string()), "{file} listed twice");
        assert!(
            fixtures().join("reports").join(file).is_file(),
            "{file} is named but missing"
        );
        let install = e["install_as"].as_str().expect("install_as");
        assert_eq!(install.len(), "YYYY-MM-DD.json".len(), "{file}");
        assert!(install.ends_with(".json"), "{file}");
        let outcome = e["outcome"].as_str().expect("outcome");
        assert!(
            [
                "ok",
                "skipped",
                "failed",
                "malformed",
                "too_large",
                "newer_version"
            ]
            .contains(&outcome),
            "{file}: {outcome}"
        );
        assert_eq!(
            e.get("malformed_code").is_some(),
            outcome == "malformed",
            "{file}: malformed_code iff malformed"
        );
        assert!(e["notes"].as_str().is_some_and(|n| !n.is_empty()), "{file}");
    }
    let on_disk: BTreeSet<String> = std::fs::read_dir(fixtures().join("reports"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(named, on_disk, "expected.json must name every committed fixture");
}
