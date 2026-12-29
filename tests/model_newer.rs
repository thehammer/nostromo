//! Pinned versions newer than their family's default.
//!
//! The CLI can list Sonnet 5.6 while the `sonnet` alias still resolves to 5.5.
//! `ModelCatalog::newer_wire` picks those rows out, and
//! `ServerMsg::ModelCatalog` carries them to clients as `newer`.

use std::path::Path;

use chrono::Utc;
use nostromo::ipc::protocol::{ModelFamilyWire, ServerMsg};
use nostromo::model::catalog::{ModelCatalog, ModelEntry};
use nostromo::model::hub::ModelHub;
use nostromo::model::{display_model, ModelPaths};
use serde_json::{json, Value};

const LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

fn entry(value: &str, resolved: Option<&str>, display: &str, efforts: &[&str]) -> ModelEntry {
    ModelEntry {
        value: value.to_owned(),
        resolved_model: resolved.map(str::to_owned),
        display_name: Some(display.to_owned()),
        supported_effort_levels: efforts.iter().map(|e| (*e).to_owned()).collect(),
        supports_effort: !efforts.is_empty(),
    }
}

fn family(alias: &str, resolved: &str) -> ModelEntry {
    entry(alias, Some(resolved), alias, &LEVELS)
}

fn pinned(name: &str) -> ModelEntry {
    entry(name, Some(name), name, &LEVELS)
}

/// The names `newer_wire` offers for these families and pinned versions.
fn newer_names(families: &[(&str, &str)], versions: &[&str]) -> Vec<String> {
    let rows = families
        .iter()
        .map(|(alias, resolved)| family(alias, resolved))
        .chain(versions.iter().map(|name| pinned(name)))
        .collect();
    ModelCatalog::from_rows(rows, Utc::now())
        .newer_wire()
        .into_iter()
        .map(|row| row.alias)
        .collect()
}

/// What the case is about, the family rows, the pinned names, the names offered.
type Case<'a> = (
    &'a str,
    &'a [(&'a str, &'a str)],
    &'a [&'a str],
    &'a [&'a str],
);

#[track_caller]
fn check(cases: &[Case]) {
    for (what, families, versions, expected) in cases {
        assert_eq!(newer_names(families, versions), *expected, "{what}");
    }
}

fn fixture(name: &str) -> ModelCatalog {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name);
    let json: Value =
        serde_json::from_slice(&std::fs::read(path).expect("fixture")).expect("fixture is JSON");
    ModelCatalog::from_initialize_response(&json, Utc::now()).expect("fixture has models")
}

fn row(name: &str, display: &str, efforts: &[&str], rank: u32) -> ModelFamilyWire {
    ModelFamilyWire {
        alias: name.to_owned(),
        display_name: display.to_owned(),
        resolved: Some(name.to_owned()),
        efforts: efforts.iter().map(|e| (*e).to_owned()).collect(),
        rank,
    }
}

fn expected_from_fixture() -> Vec<ModelFamilyWire> {
    vec![
        row("claude-sonnet-5-6", "Sonnet 5.6", &LEVELS, 2),
        row("claude-opus-5-6", "Opus 5.6", &LEVELS, 3),
    ]
}

// ── which rows are newer ──────────────────────────────────────────────────────

#[test]
fn a_current_catalogue_offers_exactly_sonnet_5_6_and_opus_5_6() {
    assert_eq!(
        fixture("model_catalog_newer.json").newer_wire(),
        expected_from_fixture()
    );
}

#[test]
fn only_a_strictly_higher_version_than_the_family_default_is_newer() {
    let sonnet: &[(&str, &str)] = &[("sonnet", "claude-sonnet-5-5")];
    check(&[
        (
            "a higher minor",
            sonnet,
            &["claude-sonnet-5-6"],
            &["claude-sonnet-5-6"],
        ),
        (
            "a higher major with a lower minor",
            sonnet,
            &["claude-sonnet-6-0"],
            &["claude-sonnet-6-0"],
        ),
        (
            "a lower major with a higher minor",
            sonnet,
            &["claude-sonnet-4-9"],
            &[],
        ),
        ("the default itself", sonnet, &["claude-sonnet-5-5"], &[]),
        ("a lower minor", sonnet, &["claude-sonnet-5-4"], &[]),
        (
            "minors compare as numbers, not text",
            &[("sonnet", "claude-sonnet-5-9")],
            &["claude-sonnet-5-10"],
            &["claude-sonnet-5-10"],
        ),
        (
            "and the other way round",
            &[("sonnet", "claude-sonnet-5-10")],
            &["claude-sonnet-5-9"],
            &[],
        ),
    ]);
}

#[test]
fn a_trailing_date_does_not_make_a_version_newer() {
    let haiku: &[(&str, &str)] = &[("haiku", "claude-haiku-5-5")];
    check(&[
        (
            "a dated older version",
            haiku,
            &["claude-haiku-4-5-20251001"],
            &[],
        ),
        (
            "a dated build of the default's own version",
            haiku,
            &["claude-haiku-5-5-20261001"],
            &[],
        ),
        (
            "a dated higher version",
            haiku,
            &["claude-haiku-5-6-20261101"],
            &["claude-haiku-5-6-20261101"],
        ),
        (
            "a default that resolves to a dated name",
            &[("haiku", "claude-haiku-5-5-20251001")],
            &["claude-haiku-5-6"],
            &["claude-haiku-5-6"],
        ),
    ]);
}

#[test]
fn a_name_with_no_minor_version_is_never_offered() {
    let sonnet: &[(&str, &str)] = &[("sonnet", "claude-sonnet-5-5")];
    check(&[
        ("an older one", sonnet, &["claude-sonnet-5"], &[]),
        ("a higher major", sonnet, &["claude-sonnet-6"], &[]),
        (
            "a date is not a minor version",
            sonnet,
            &["claude-sonnet-5-20261001"],
            &[],
        ),
    ]);
}

#[test]
fn a_default_with_no_minor_version_counts_as_point_zero() {
    let sonnet: &[(&str, &str)] = &[("sonnet", "claude-sonnet-6")];
    check(&[
        (
            "a later point release",
            sonnet,
            &["claude-sonnet-6-1"],
            &["claude-sonnet-6-1"],
        ),
        ("point zero itself", sonnet, &["claude-sonnet-6-0"], &[]),
    ]);
}

#[test]
fn an_undated_name_is_preferred_to_a_dated_build_of_the_same_version() {
    for versions in [
        ["claude-sonnet-5-6-20261101", "claude-sonnet-5-6"],
        ["claude-sonnet-5-6", "claude-sonnet-5-6-20261101"],
    ] {
        assert_eq!(
            newer_names(&[("sonnet", "claude-sonnet-5-5")], &versions),
            ["claude-sonnet-5-6"]
        );
    }
}

#[test]
fn each_version_is_compared_with_its_own_family_only() {
    let families: &[(&str, &str)] = &[("sonnet", "claude-sonnet-5-5"), ("opus", "claude-opus-6-0")];
    check(&[(
        "sonnet 5.6 is newer although opus is further on; opus 5.6 is not",
        families,
        &["claude-opus-5-6", "claude-sonnet-5-6"],
        &["claude-sonnet-5-6"],
    )]);
}

#[test]
fn a_family_with_no_usable_default_offers_nothing() {
    check(&[
        (
            "no alias row for the family",
            &[("sonnet", "claude-sonnet-5-5")],
            &["claude-opus-9-9"],
            &[],
        ),
        ("no alias rows at all", &[], &["claude-sonnet-5-6"], &[]),
        (
            "an alias resolving to an unparseable name",
            &[("sonnet", "something-else")],
            &["claude-sonnet-5-6"],
            &[],
        ),
        (
            "an alias resolving to an empty name",
            &[("sonnet", "")],
            &["claude-sonnet-5-6"],
            &[],
        ),
    ]);

    let unresolved = ModelCatalog::from_rows(
        vec![
            entry("sonnet", None, "Sonnet", &LEVELS),
            pinned("claude-sonnet-5-6"),
        ],
        Utc::now(),
    );
    assert_eq!(
        unresolved.newer_wire(),
        vec![],
        "an alias resolving to nothing"
    );
    assert_eq!(ModelCatalog::default().newer_wire(), vec![]);
}

#[test]
fn a_name_that_does_not_parse_is_skipped_and_the_rest_are_still_offered() {
    let odd = [
        "claude-",
        "claude-sonnet",
        "claude-sonnet-",
        "claude-sonnet-x-y",
        "claude-sonnet-5-x",
        "claude-sonnet-5-",
        "claude-sonnet--6",
        "claude-sonnet-99999999999999999999-1",
        "claude-sonnet-6-99999999999999999999",
        "claude-sonnet-5-6-preview",
        "claude-sonnet-5-6-2026",
        "claude-3-5-sonnet-20241022",
        "claude-\u{e9}-5-6",
        "claude-sonnet-\u{665}-\u{666}",
        "claude-sonnet-5-7",
    ];

    assert_eq!(
        newer_names(&[("sonnet", "claude-sonnet-5-5")], &odd),
        ["claude-sonnet-5-7"]
    );
}

#[test]
fn a_version_listed_twice_is_offered_once() {
    assert_eq!(
        newer_names(
            &[("sonnet", "claude-sonnet-5-5")],
            &["claude-sonnet-5-6", "claude-sonnet-5-6"],
        ),
        ["claude-sonnet-5-6"]
    );
}

#[test]
fn rows_are_ordered_by_family_cost_then_oldest_version_first() {
    let families: &[(&str, &str)] = &[
        ("fable", "claude-fable-5-1"),
        ("opus", "claude-opus-5-5"),
        ("haiku", "claude-haiku-5-5"),
        ("sonnet", "claude-sonnet-5-5"),
    ];

    assert_eq!(
        newer_names(
            families,
            &[
                "claude-fable-5-2",
                "claude-opus-6-0",
                "claude-opus-5-10",
                "claude-sonnet-5-6",
                "claude-opus-5-9",
                "claude-haiku-5-6",
            ],
        ),
        [
            "claude-haiku-5-6",
            "claude-sonnet-5-6",
            "claude-opus-5-9",
            "claude-opus-5-10",
            "claude-opus-6-0",
            "claude-fable-5-2",
        ]
    );
}

#[test]
fn a_family_nostromo_has_no_price_for_follows_the_same_rule_and_ranks_last() {
    let catalog = ModelCatalog::from_rows(
        vec![
            family("zeta", "claude-zeta-1-2"),
            family("opus", "claude-opus-5-5"),
            pinned("claude-zeta-1-3"),
            pinned("claude-zeta-1-1"),
            pinned("claude-opus-5-6"),
        ],
        Utc::now(),
    );

    let rows: Vec<(String, u32)> = catalog
        .newer_wire()
        .into_iter()
        .map(|r| (r.alias, r.rank))
        .collect();

    assert_eq!(
        rows,
        [
            ("claude-opus-5-6".to_owned(), 3),
            ("claude-zeta-1-3".to_owned(), 100),
        ]
    );
}

#[test]
fn a_row_carries_its_own_effort_levels_not_the_family_defaults() {
    let catalog = ModelCatalog::from_rows(
        vec![
            family("sonnet", "claude-sonnet-5-5"),
            entry(
                "claude-sonnet-5-6",
                Some("claude-sonnet-5-6"),
                "Sonnet 5.6",
                &["low", "high"],
            ),
        ],
        Utc::now(),
    );

    assert_eq!(
        catalog.newer_wire(),
        [row("claude-sonnet-5-6", "Sonnet 5.6", &["low", "high"], 2)]
    );
}

#[test]
fn a_row_without_effort_support_lists_no_efforts() {
    let mut no_effort = entry(
        "claude-sonnet-5-6",
        Some("claude-sonnet-5-6"),
        "Sonnet 5.6",
        &LEVELS,
    );
    no_effort.supports_effort = false;
    let catalog = ModelCatalog::from_rows(
        vec![family("sonnet", "claude-sonnet-5-5"), no_effort],
        Utc::now(),
    );

    assert_eq!(
        catalog.newer_wire(),
        [row("claude-sonnet-5-6", "Sonnet 5.6", &[], 2)]
    );
}

#[test]
fn a_note_names_a_newer_version_so_it_reads_apart_from_the_family_default() {
    let catalog = fixture("model_catalog_newer.json");

    assert_eq!(display_model("claude-sonnet-5-6", &catalog), "Sonnet 5.6");
    assert_eq!(display_model("claude-sonnet-5-5", &catalog), "Sonnet");
    assert_eq!(display_model("claude-sonnet-4-6", &catalog), "Sonnet");
}

// ── the wire ──────────────────────────────────────────────────────────────────

fn newer_of(msg: ServerMsg) -> Vec<ModelFamilyWire> {
    match msg {
        ServerMsg::ModelCatalog { newer, .. } => newer,
        other => panic!("expected a model catalogue, got {other:?}"),
    }
}

fn catalog_frame(newer: Vec<ModelFamilyWire>) -> ServerMsg {
    ServerMsg::ModelCatalog {
        families: vec![],
        stale: false,
        fetched_at: None,
        newer,
    }
}

#[test]
fn a_catalogue_with_nothing_newer_is_sent_without_the_key() {
    let sent = serde_json::to_value(catalog_frame(vec![])).unwrap();

    assert_eq!(sent["type"], "model_catalog");
    assert!(sent.get("newer").is_none(), "{sent}");
}

#[test]
fn a_frame_from_a_daemon_that_predates_the_field_decodes_with_nothing_newer() {
    let old = json!({"type": "model_catalog", "families": [], "stale": false});

    let decoded: ServerMsg = serde_json::from_value(old).expect("the old shape still decodes");

    assert_eq!(newer_of(decoded), vec![]);
}

#[test]
fn newer_rows_survive_a_round_trip() {
    let rows = expected_from_fixture();

    let sent = serde_json::to_value(catalog_frame(rows.clone())).unwrap();

    assert_eq!(sent["newer"][0]["alias"], "claude-sonnet-5-6", "{sent}");
    assert_eq!(sent["newer"][0]["display_name"], "Sonnet 5.6", "{sent}");
    assert_eq!(newer_of(serde_json::from_value(sent).unwrap()), rows);
}

// ── what the daemon sends ─────────────────────────────────────────────────────

fn hub_in(dir: &Path) -> ModelHub {
    ModelHub::new(ModelPaths::beside(&dir.join("sessions.json")))
}

#[test]
fn the_daemon_sends_the_newer_versions_beside_the_families() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub_in(dir.path());

    hub.set_catalog(fixture("model_catalog_newer.json"));

    match hub.catalog_msg() {
        ServerMsg::ModelCatalog {
            families, newer, ..
        } => {
            let aliases: Vec<&str> = families.iter().map(|f| f.alias.as_str()).collect();
            assert_eq!(aliases, ["haiku", "sonnet", "opus", "fable"]);
            assert_eq!(newer, expected_from_fixture());
        }
        other => panic!("expected a model catalogue, got {other:?}"),
    }
}

#[test]
fn a_catalogue_with_only_older_pinned_versions_sends_nothing_newer() {
    let dir = tempfile::tempdir().unwrap();
    let hub = hub_in(dir.path());

    hub.set_catalog(fixture("model_catalog_initialize.json"));

    assert_eq!(newer_of(hub.catalog_msg()), vec![]);
}

#[test]
fn a_catalogue_read_back_from_the_cache_still_offers_the_newer_versions_flagged_stale() {
    let dir = tempfile::tempdir().unwrap();
    hub_in(dir.path()).set_catalog(fixture("model_catalog_newer.json"));

    let restarted = hub_in(dir.path());

    match restarted.catalog_msg() {
        ServerMsg::ModelCatalog { stale, newer, .. } => {
            assert!(stale);
            assert_eq!(newer, expected_from_fixture());
        }
        other => panic!("expected a model catalogue, got {other:?}"),
    }
}
