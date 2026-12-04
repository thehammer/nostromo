//! Golden wire frames for a kept `json_snapshot` (A2UI adoption, slice 1).
//!
//! `tests/fixtures/a2ui/json_snapshot_*.json` are whole `ServerMsg::PaneContent`
//! frames exactly as the daemon serialises them: the agent's `value` and the
//! described interface the real builder made from it. The NostromoKit renderer
//! test and the Mac and iOS decode tests read the same files, so they are never
//! edited by hand: after an intended change to the builder or the wire shape,
//! regenerate them by running this test file in the RWX sandbox with
//! `UPDATE_GOLDEN=1` and review the diff (see `tests/fixtures/a2ui/README.md`).
//!
//! Everything is fixed (tag, pane, author, version), so the output is
//! reproducible.

use std::path::PathBuf;

use nostromo::a2ui::{build_json_snapshot_interface, MAX_DATA_MODEL_BYTES};
use nostromo::ipc::protocol::{PaneAuthor, PaneContentWire, ServerMsg, MAX_FRAME_LEN};
use serde_json::{json, Value};

const TAG: &str = "notes-1";
const PANE: &str = "notes";

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/a2ui")
        .join(name)
}

/// Pretty JSON with a trailing newline: the committed form.
fn rendered(msg: &ServerMsg) -> String {
    let mut text = serde_json::to_string_pretty(msg).expect("serialise");
    text.push('\n');
    text
}

/// Compares `msg`'s rendering with the committed file, or writes the file when
/// `UPDATE_GOLDEN=1`. The file's text.
fn check_golden(name: &str, msg: &ServerMsg) -> String {
    let want = rendered(msg);
    let path = fixture_path(name);
    if std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, &want).unwrap_or_else(|e| panic!("write {path:?}: {e}"));
        return want;
    }
    let have = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!("{path:?} is missing ({e}); generate it with UPDATE_GOLDEN=1 on this test file")
    });
    assert!(
        have == want,
        "{name} drifted from what the daemon produces; if the change is intended, regenerate it \
         with UPDATE_GOLDEN=1 and review the diff\n--- file\n{have}\n--- daemon\n{want}"
    );
    have
}

/// The frame the daemon sends for `value` pushed by an ordinary agent into
/// pane `notes` of focus `notes-1`, as interface `version`.
fn frame(value: Value, version: u64) -> ServerMsg {
    let interface = build_json_snapshot_interface(TAG, PANE, &value, version)
        .expect("the fixture is within the limits");
    ServerMsg::PaneContent {
        tag: TAG.into(),
        pane_id: PANE.into(),
        content: PaneContentWire::JsonSnapshot {
            value,
            interface: Some(interface),
        },
        freshness: None,
        address: None,
        author: Some(PaneAuthor {
            tag: TAG.into(),
            local_only: false,
        }),
    }
}

fn parse(text: &str) -> Value {
    serde_json::from_str(text).expect("fixture JSON")
}

fn forty_rows(changed: Option<(&str, &str)>) -> Value {
    let mut map = serde_json::Map::new();
    for i in 0..40 {
        let key = format!("k{i:02}");
        let value = match changed {
            Some((k, v)) if k == key => v.to_string(),
            _ => format!("value {i:02}"),
        };
        map.insert(key, Value::String(value));
    }
    Value::Object(map)
}

fn fixtures() -> Vec<(&'static str, ServerMsg)> {
    vec![
        (
            "json_snapshot_object.json",
            frame(
                json!({
                    "title": "Release notes",
                    "count": 3,
                    "done": false,
                    "owner": null,
                    "tags": ["alpha", "beta"],
                    "meta": { "version": "1.2.0", "approved": true },
                }),
                1,
            ),
        ),
        (
            "json_snapshot_array.json",
            frame(json!(["first", 2, true, null, { "k": "v" }, ["x", "y"]]), 1),
        ),
        (
            "json_snapshot_scalar.json",
            frame(json!("just one string"), 1),
        ),
        ("json_snapshot_null.json", frame(Value::Null, 1)),
        ("json_snapshot_empty.json", frame(json!({}), 1)),
        (
            "json_snapshot_nested.json",
            frame(
                json!({
                    "deep": { "b": [{ "y": 1, "x": [true, null] }, "s"], "a": { "k": { "j": 0 } } },
                    "list_of_lists": [[1, 2], [3, [4, 5]], []],
                    "empty_object": {},
                    "empty_array": [],
                }),
                1,
            ),
        ),
        (
            "json_snapshot_markdown.json",
            frame(
                json!({
                    "bold": "**bold**",
                    "link": "[a link](https://example.com)",
                    "image": "![img](https://example.com/p.png)",
                    "html": "<b>html</b>",
                }),
                1,
            ),
        ),
        (
            "json_snapshot_unicode.json",
            frame(
                json!({
                    "名前": "ハンマー",
                    "café": "crème brûlée",
                    "emoji": "🚀 launch 👩🏽‍💻 team",
                    "rtl": "مرحبا بالعالم",
                    "hebrew": "שלום עולם",
                    "mixed": "order #42 \u{202B}مرحبا\u{202C} shipped",
                    "combining": "e\u{0301}",
                }),
                1,
            ),
        ),
        (
            "json_snapshot_numbers.json",
            // Parsed from text so `1.0` and `1e21` stay floats.
            frame(
                parse(
                    r#"{"zero": 0, "one": 1, "minus_seven": -7, "one_and_a_half": 1.5,
                        "one_point_zero": 1.0, "huge_exponent": 1e21,
                        "big_integer": 123456789012345678, "yes": true, "no": false}"#,
                ),
                1,
            ),
        ),
        ("json_snapshot_forty_rows.json", frame(forty_rows(None), 1)),
        (
            "json_snapshot_forty_rows_one_changed.json",
            frame(forty_rows(Some(("k17", "value 17, changed"))), 2),
        ),
    ]
}

#[test]
fn the_snapshot_frames_match_their_golden_files() {
    for (name, msg) in fixtures() {
        let text = check_golden(name, &msg);
        let value = parse(&text);
        assert_eq!(value["type"], "pane_content", "{name}");
        assert_eq!(value["tag"], TAG, "{name}");
        assert_eq!(value["pane_id"], PANE, "{name}");
        assert_eq!(
            value["author"],
            json!({ "tag": TAG, "local_only": false }),
            "{name}"
        );
        assert_eq!(value["content"]["kind"], "json_snapshot", "{name}");
        assert!(value.get("freshness").is_none(), "{name}");
        assert!(value.get("address").is_none(), "{name}");
    }
}

#[test]
fn each_snapshot_frame_decodes_back_into_the_same_frame() {
    for (name, msg) in fixtures() {
        let text = check_golden(name, &msg);
        let back: ServerMsg = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("{name} does not decode as a ServerMsg: {e}"));
        match (&msg, &back) {
            (
                ServerMsg::PaneContent {
                    tag,
                    pane_id,
                    content,
                    author,
                    ..
                },
                ServerMsg::PaneContent {
                    tag: back_tag,
                    pane_id: back_pane,
                    content: back_content,
                    author: back_author,
                    ..
                },
            ) => {
                assert_eq!(tag, back_tag, "{name}");
                assert_eq!(pane_id, back_pane, "{name}");
                assert_eq!(content, back_content, "{name}: content round-trips");
                assert_eq!(author, back_author, "{name}");
            }
            other => panic!("{name}: not a pane_content frame: {other:?}"),
        }
        assert_eq!(rendered(&back), text, "{name} round-trips exactly");
    }
}

#[test]
fn the_numbers_fixture_keeps_floats_as_floats_and_integers_as_integers() {
    let text = check_golden(
        "json_snapshot_numbers.json",
        &fixtures()
            .into_iter()
            .find(|(n, _)| *n == "json_snapshot_numbers.json")
            .unwrap()
            .1,
    );
    // The agent's value on the wire, as written.
    assert!(text.contains("\"one_point_zero\": 1.0"), "{text}");
    assert!(text.contains("\"one\": 1,"), "{text}");
    assert!(
        text.contains("\"big_integer\": 123456789012345678"),
        "{text}"
    );
    // And how each is drawn.
    let value = parse(&text);
    let rows = value["content"]["interface"]["messages"][2]["updateDataModel"]["value"]["rows"]
        .as_array()
        .unwrap()
        .clone();
    let drawn = |key: &str| -> String {
        rows.iter()
            .find(|r| r["key"] == key)
            .unwrap_or_else(|| panic!("no row {key}"))["value"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert_eq!(drawn("zero"), "0");
    assert_eq!(drawn("minus_seven"), "-7");
    assert_eq!(drawn("one_and_a_half"), "1.5");
    assert_eq!(drawn("one_point_zero"), "1.0");
    assert_eq!(drawn("big_integer"), "123456789012345678");
    assert_eq!(drawn("yes"), "true");
    assert_eq!(drawn("no"), "false");
}

#[test]
fn changing_one_of_forty_values_changes_one_row_and_the_version() {
    let all: Vec<(&str, ServerMsg)> = fixtures();
    let get = |name: &str| -> Value {
        let msg = &all.iter().find(|(n, _)| *n == name).unwrap().1;
        serde_json::to_value(msg).unwrap()
    };
    let before = get("json_snapshot_forty_rows.json");
    let after = get("json_snapshot_forty_rows_one_changed.json");
    let interface = |v: &Value| v["content"]["interface"].clone();
    assert_eq!(interface(&before)["version"], 1);
    assert_eq!(interface(&after)["version"], 2);
    // The structure is the same; only the data model differs, in one row.
    assert_eq!(
        interface(&before)["messages"][0],
        interface(&after)["messages"][0]
    );
    assert_eq!(
        interface(&before)["messages"][1],
        interface(&after)["messages"][1]
    );
    let rows = |v: &Value| -> Vec<Value> {
        interface(v)["messages"][2]["updateDataModel"]["value"]["rows"]
            .as_array()
            .unwrap()
            .clone()
    };
    let (b, a) = (rows(&before), rows(&after));
    assert_eq!(b.len(), 40);
    assert_eq!(a.len(), 40);
    let differing: Vec<&Value> = b
        .iter()
        .zip(&a)
        .filter(|(x, y)| x != y)
        .map(|(_, y)| y)
        .collect();
    assert_eq!(differing.len(), 1, "{differing:?}");
    assert_eq!(differing[0]["key"], "k17");
}

// ── the surface id ───────────────────────────────────────────────────────────

#[test]
fn every_fixture_draws_on_the_surface_of_its_focus_and_pane() {
    let want = nostromo::a2ui::surface_id(TAG, PANE);
    assert!(want.starts_with("pane-") && want.len() == "pane-".len() + 64);
    assert!(!want.contains(TAG) && !want.contains(PANE));
    for (name, msg) in fixtures() {
        let frame = parse(&rendered(&msg));
        let messages = frame["content"]["interface"]["messages"]
            .as_array()
            .unwrap_or_else(|| panic!("{name}: an interface"));
        for (message, kind) in
            messages
                .iter()
                .zip(["createSurface", "updateComponents", "updateDataModel"])
        {
            assert_eq!(message[kind]["surfaceId"], want, "{name} {kind}");
        }
    }
}

// ── the limit, as a frame ────────────────────────────────────────────────────

#[test]
fn the_frame_for_a_data_model_at_the_limit_is_under_the_wire_frame_limit() {
    let measure = |value: &Value| -> usize {
        let interface = build_json_snapshot_interface(TAG, PANE, value, 1).unwrap();
        serde_json::to_vec(&interface.messages[2]["updateDataModel"]["value"])
            .unwrap()
            .len()
    };
    let overhead = measure(&json!(""));
    let value = json!("a".repeat(MAX_DATA_MODEL_BYTES - overhead));
    assert_eq!(
        measure(&value),
        MAX_DATA_MODEL_BYTES,
        "set-up: the drawn data model is exactly at the limit"
    );

    let msg = frame(value, 1);
    let bytes = serde_json::to_vec(&msg).expect("serialise");
    assert!(
        bytes.len() < MAX_FRAME_LEN,
        "a frame at the data-model limit is {} bytes; the wire allows {MAX_FRAME_LEN}",
        bytes.len()
    );
    // Pretty-printed (what a client may be sent or what a fixture holds) too.
    assert!(rendered(&msg).len() < MAX_FRAME_LEN);
}
