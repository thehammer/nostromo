//! The described interface the daemon builds from an agent's `json_snapshot`:
//! a `List` of `KeyValueRow`s, one row per key (an object's keys in byte order,
//! an array's items by index, anything else one row keyed `value`).
//!
//! The structure is fixed and the daemon's; every string in the data model is
//! the agent's and is only ever data, never a component, a function call or a
//! link (PRD T1, T2, T3).

use serde_json::{json, Map, Value};

use super::{
    surface_id, Refusal, A2UI_PROTOCOL, BASIC_CATALOG_ID, INSTRUMENTS_CATALOG_ID, MAX_COMPONENTS,
    MAX_DATA_MODEL_BYTES,
};
use crate::ipc::protocol::DescribedInterfaceWire;

/// Build the three A2UI v1.0 messages (`createSurface`, `updateComponents`,
/// `updateDataModel`) that draw `value`, for pane `pane_id` of focus `tag`, as
/// `version` of its interface. The surface id is unique per (tag, pane id)
/// ([`surface_id`]). `Err` when the drawn data would be over the limits.
pub fn build_json_snapshot_interface(
    tag: &str,
    pane_id: &str,
    value: &Value,
    version: u64,
) -> Result<DescribedInterfaceWire, Refusal> {
    refuse_hopeless(value)?;
    let surface_id = surface_id(tag, pane_id);
    let components = components();
    let data_model = json!({ "rows": rows(value) });
    check_limits(components.len(), &data_model)?;
    Ok(DescribedInterfaceWire {
        version,
        messages: vec![
            json!({
                "version": A2UI_PROTOCOL,
                "createSurface": { "surfaceId": surface_id, "catalogId": BASIC_CATALOG_ID },
            }),
            json!({
                "version": A2UI_PROTOCOL,
                "updateComponents": { "surfaceId": surface_id, "components": components },
            }),
            json!({
                "version": A2UI_PROTOCOL,
                "updateDataModel": { "surfaceId": surface_id, "value": data_model },
            }),
        ],
    })
}

/// Refuse `value` before building any row when its compact JSON alone is more
/// than twice the data-model limit.
///
/// Sound because the drawn data model is never less than half of `value`'s
/// compact JSON: a row's text drops the quotes around a string (2 bytes) but
/// every string also gains at least a byte of separator (`,` becomes `, `;
/// `"k":"v",` becomes `k: v, `), so the text is at least 2/3 of the raw JSON
/// (give or take the 2 bytes of one lone string's quotes), escaping only grows
/// it, and the rows add wrapper bytes on top. Anything over 2 x the limit
/// therefore draws over the limit, with half the raw size to spare. A value between 1x and 2x is
/// built and caught by the exact check in [`check_limits`].
///
/// The size reported is that guaranteed lower bound (half the raw size seen when
/// counting stopped, and at least one byte over the limit), so the refusal keeps
/// its shape: "the drawn data is N bytes; the limit is ...".
fn refuse_hopeless(value: &Value) -> Result<(), Refusal> {
    let ceiling = MAX_DATA_MODEL_BYTES * 2;
    let mut counter = ByteCounter { bytes: 0, ceiling };
    // The counter fails the write once past the ceiling, so a huge value is not
    // serialized in full; any other failure cannot happen for a `Value`.
    if serde_json::to_writer(&mut counter, value).is_err() {
        return Err(Refusal::DataModelTooLarge {
            bytes: (counter.bytes / 2).max(MAX_DATA_MODEL_BYTES + 1),
        });
    }
    Ok(())
}

/// An `io::Write` that counts bytes and fails once more than `ceiling` were written.
struct ByteCounter {
    bytes: usize,
    ceiling: usize,
}

impl std::io::Write for ByteCounter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.bytes += buf.len();
        if self.bytes > self.ceiling {
            return Err(std::io::Error::other("over the ceiling"));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Refuse a described interface over the component or data-model limits.
/// A snapshot never has more than two components; the check is here so the
/// limit holds for whatever the builder grows into.
fn check_limits(component_count: usize, data_model: &Value) -> Result<(), Refusal> {
    if component_count > MAX_COMPONENTS {
        return Err(Refusal::TooManyComponents {
            count: component_count,
        });
    }
    // Serializing a `Value` cannot fail.
    let bytes = serde_json::to_vec(data_model).map_or(0, |b| b.len());
    if bytes > MAX_DATA_MODEL_BYTES {
        return Err(Refusal::DataModelTooLarge { bytes });
    }
    Ok(())
}

/// The fixed component tree: a `List` whose children are one `KeyValueRow`
/// template instantiated per entry of `/rows`.
fn components() -> Vec<Value> {
    vec![
        json!({
            "id": "root",
            "component": "List",
            "children": { "componentId": "row", "path": "/rows" },
        }),
        json!({
            "id": "row",
            "component": "KeyValueRow",
            "@catalogId": INSTRUMENTS_CATALOG_ID,
            "key": { "@path": "key" },
            "value": { "@path": "value" },
        }),
    ]
}

/// The rows both apps draw today, in the order they sort them.
fn rows(value: &Value) -> Vec<Value> {
    match value {
        Value::Object(map) => sorted_entries(map)
            .into_iter()
            .map(|(k, v)| row(k, v))
            .collect(),
        Value::Array(items) => items
            .iter()
            .enumerate()
            .map(|(i, v)| row(&i.to_string(), v))
            .collect(),
        other => vec![row("value", other)],
    }
}

fn row(key: &str, value: &Value) -> Value {
    json!({ "key": key, "value": display(value) })
}

/// An object's entries in byte order of the key. serde_json's map is a
/// `BTreeMap` here (no `preserve_order`), but the order is part of the contract
/// so it is not left to a feature flag.
fn sorted_entries(map: &Map<String, Value>) -> Vec<(&String, &Value)> {
    let mut entries: Vec<_> = map.iter().collect();
    entries.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    entries
}

/// A value as the text of a row: a string as is; `true`/`false`; `null`; a
/// number as serde_json prints it; an array `[a, b]`; an object `{k: v}`.
fn display(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "null".to_string(),
        Value::Number(n) => n.to_string(),
        Value::Array(items) => {
            let inner: Vec<String> = items.iter().map(display).collect();
            format!("[{}]", inner.join(", "))
        }
        Value::Object(map) => {
            let inner: Vec<String> = sorted_entries(map)
                .into_iter()
                .map(|(k, v)| format!("{k}: {}", display(v)))
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::a2ui::{BASIC_CATALOG_ID, INSTRUMENTS_CATALOG_ID};

    fn built(value: &Value) -> DescribedInterfaceWire {
        build_json_snapshot_interface("focus-1", "notes", value, 1).expect("within the limits")
    }

    /// The `(key, value)` rows of the data model, in order.
    fn rows_of(value: &Value) -> Vec<(String, String)> {
        let interface = built(value);
        interface.messages[2]["updateDataModel"]["value"]["rows"]
            .as_array()
            .expect("the data model has rows")
            .iter()
            .map(|r| {
                (
                    r["key"].as_str().expect("row key is text").to_string(),
                    r["value"].as_str().expect("row value is text").to_string(),
                )
            })
            .collect()
    }

    fn row(k: &str, v: &str) -> (String, String) {
        (k.to_string(), v.to_string())
    }

    // ── rows ─────────────────────────────────────────────────────────────────

    #[test]
    fn an_objects_keys_become_rows_in_byte_order() {
        // Byte order: uppercase before lowercase, ASCII before non-ASCII.
        let value = json!({ "b": "2", "a": "1", "B": "0", "é": "9", "Z": "5" });
        let keys: Vec<String> = rows_of(&value).into_iter().map(|(k, _)| k).collect();
        assert_eq!(keys, ["B", "Z", "a", "b", "é"]);
    }

    #[test]
    fn each_value_is_written_as_text_by_its_type() {
        let rows = rows_of(&json!({
            "a_string": "plain text",
            "b_true": true,
            "c_false": false,
            "d_null": null,
            "e_int": 42,
            "f_negative": -7,
            "g_float": 1.5,
            "h_empty_string": "",
        }));
        assert_eq!(
            rows,
            [
                row("a_string", "plain text"),
                row("b_true", "true"),
                row("c_false", "false"),
                row("d_null", "null"),
                row("e_int", "42"),
                row("f_negative", "-7"),
                row("g_float", "1.5"),
                row("h_empty_string", ""),
            ]
        );
    }

    #[test]
    fn an_array_value_is_written_in_brackets_and_an_object_value_in_braces_in_byte_order() {
        let rows = rows_of(&json!({
            "list": ["a", 2, true, null],
            "map": { "z": 1, "a": "x", "m": [1, 2] },
            "none": [],
            "nothing": {},
        }));
        assert_eq!(
            rows,
            [
                row("list", "[a, 2, true, null]"),
                row("map", "{a: x, m: [1, 2], z: 1}"),
                row("none", "[]"),
                row("nothing", "{}"),
            ]
        );
    }

    #[test]
    fn nested_arrays_and_objects_are_written_the_same_way_every_time() {
        let value = json!({
            "deep": { "b": [{ "y": 1, "x": [true, null] }, "s"], "a": { "k": { "j": 0 } } },
        });
        let expected = [row(
            "deep",
            "{a: {k: {j: 0}}, b: [{x: [true, null], y: 1}, s]}",
        )];
        for _ in 0..3 {
            assert_eq!(rows_of(&value), expected);
        }
        // The same data written with its keys in another order draws the same.
        let reordered: Value = serde_json::from_str(
            r#"{"deep":{"a":{"k":{"j":0}},"b":[{"x":[true,null],"y":1},"s"]}}"#,
        )
        .unwrap();
        assert_eq!(rows_of(&reordered), expected);
    }

    #[test]
    fn an_array_becomes_rows_keyed_by_index() {
        let rows = rows_of(&json!(["first", { "k": "v" }, 3]));
        assert_eq!(rows, [row("0", "first"), row("1", "{k: v}"), row("2", "3")]);
    }

    #[test]
    fn an_array_of_eleven_keeps_its_rows_in_index_order_not_text_order() {
        let items: Vec<Value> = (0..11).map(|i| json!(format!("item-{i}"))).collect();
        let keys: Vec<String> = rows_of(&Value::Array(items))
            .into_iter()
            .map(|(k, _)| k)
            .collect();
        assert_eq!(
            keys,
            ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "10"]
        );
    }

    #[test]
    fn a_scalar_becomes_one_row_keyed_value() {
        assert_eq!(rows_of(&json!("hello")), [row("value", "hello")]);
        assert_eq!(rows_of(&json!(12)), [row("value", "12")]);
        assert_eq!(rows_of(&json!(true)), [row("value", "true")]);
    }

    #[test]
    fn null_becomes_one_row_keyed_value() {
        assert_eq!(rows_of(&Value::Null), [row("value", "null")]);
    }

    #[test]
    fn an_empty_object_and_an_empty_array_become_no_rows() {
        assert!(rows_of(&json!({})).is_empty());
        assert!(rows_of(&json!([])).is_empty());
    }

    // ── the structure is the daemon's ────────────────────────────────────────

    #[test]
    fn the_components_are_exactly_a_list_of_key_value_rows() {
        let interface = built(&json!({ "a": 1 }));
        let components = &interface.messages[1]["updateComponents"]["components"];
        assert_eq!(
            *components,
            json!([
                {
                    "id": "root",
                    "component": "List",
                    "children": { "componentId": "row", "path": "/rows" },
                },
                {
                    "id": "row",
                    "component": "KeyValueRow",
                    "@catalogId": INSTRUMENTS_CATALOG_ID,
                    "key": { "@path": "key" },
                    "value": { "@path": "value" },
                },
            ])
        );
    }

    #[test]
    fn the_structure_does_not_depend_on_the_data() {
        let first = built(&json!({ "a": 1 }));
        for other in [
            json!([1, 2, 3]),
            json!("x"),
            json!(null),
            json!({}),
            json!({ "a": { "b": [1] } }),
        ] {
            let other = built(&other);
            assert_eq!(other.messages[0], first.messages[0], "createSurface");
            assert_eq!(other.messages[1], first.messages[1], "updateComponents");
        }
    }

    #[test]
    fn no_message_carries_a_function_call_or_any_other_component() {
        // Even data that looks like one stays data.
        let hostile = json!({
            "@call": "openUrl",
            "component": "Button",
            "children": { "componentId": "evil", "path": "/x" },
            "id": "root",
            "@path": "/rows",
            "nested": { "call": "formatString", "@call": "x" },
        });
        let interface = built(&hostile);
        let components = interface.messages[1]["updateComponents"]["components"]
            .as_array()
            .unwrap();
        let kinds: Vec<&str> = components
            .iter()
            .map(|c| c["component"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["List", "KeyValueRow"]);
        for message in [&interface.messages[0], &interface.messages[1]] {
            let text = message.to_string();
            assert!(!text.contains("@call"), "{text}");
            assert!(!text.contains("openUrl"), "{text}");
            assert!(!text.contains("Button"), "{text}");
        }
        // The data model holds the agent's strings as rows, nothing structural.
        let model = &interface.messages[2]["updateDataModel"]["value"];
        assert_eq!(model.as_object().unwrap().len(), 1, "only `rows`: {model}");
    }

    #[test]
    fn markdown_links_and_images_appear_only_in_the_data_model_byte_for_byte() {
        let strings = [
            ("bold", "**bold**"),
            ("link", "[a link](https://example.com)"),
            ("image", "![img](https://example.com/p.png)"),
            ("html", "<b>html</b>"),
        ];
        let value: Value = Value::Object(
            strings
                .iter()
                .map(|(k, v)| (k.to_string(), json!(v)))
                .collect(),
        );
        let interface = built(&value);
        for structural in [&interface.messages[0], &interface.messages[1]] {
            let text = structural.to_string();
            for (_, s) in strings {
                assert!(!text.contains(s), "{s:?} leaked into structure: {text}");
            }
            assert!(!text.contains("example.com"), "{text}");
        }
        let rows = rows_of(&value);
        for (key, s) in strings {
            assert!(rows.contains(&row(key, s)), "{key}: {rows:?}");
        }
    }

    #[test]
    fn it_builds_exactly_three_messages_in_order_each_for_the_pane() {
        let interface =
            build_json_snapshot_interface("focus-1", "my-pane", &json!({ "a": 1 }), 7).unwrap();
        assert_eq!(interface.version, 7);
        assert_eq!(interface.messages.len(), 3);
        for (message, name) in
            interface
                .messages
                .iter()
                .zip(["createSurface", "updateComponents", "updateDataModel"])
        {
            assert_eq!(message["version"], "1.0", "{name}");
            let body = message.as_object().unwrap();
            assert_eq!(
                body.len(),
                2,
                "{name} has only version and its body: {message}"
            );
            assert_eq!(
                message[name]["surfaceId"],
                surface_id("focus-1", "my-pane"),
                "{name}"
            );
        }
        assert_eq!(
            interface.messages[0]["createSurface"]["catalogId"],
            BASIC_CATALOG_ID
        );
    }

    // ── limits ───────────────────────────────────────────────────────────────

    /// The serialized size of `updateDataModel.value`.
    fn data_model_bytes(interface: &DescribedInterfaceWire) -> usize {
        serde_json::to_vec(&interface.messages[2]["updateDataModel"]["value"])
            .unwrap()
            .len()
    }

    /// A single-string value whose drawn data model serializes to exactly
    /// `target` bytes.
    fn string_value_drawn_at(target: usize) -> Value {
        let overhead = data_model_bytes(&built(&json!("")));
        assert!(target >= overhead);
        json!("a".repeat(target - overhead))
    }

    #[test]
    fn a_data_model_of_exactly_the_limit_is_accepted() {
        let value = string_value_drawn_at(MAX_DATA_MODEL_BYTES);
        let interface = build_json_snapshot_interface("focus-1", "notes", &value, 1)
            .expect("exactly at the limit is within it");
        assert_eq!(data_model_bytes(&interface), MAX_DATA_MODEL_BYTES);
    }

    #[test]
    fn a_data_model_one_byte_over_the_limit_is_refused_as_too_large_naming_size_and_limit() {
        let value = string_value_drawn_at(MAX_DATA_MODEL_BYTES + 1);
        let refusal = build_json_snapshot_interface("focus-1", "notes", &value, 1)
            .expect_err("one byte over the limit");
        assert_eq!(refusal.code(), "too_large");
        let detail = refusal.detail();
        assert!(
            detail.contains(&(MAX_DATA_MODEL_BYTES + 1).to_string()),
            "the detail names the size: {detail}"
        );
        assert!(
            detail.contains(&MAX_DATA_MODEL_BYTES.to_string()),
            "the detail names the limit: {detail}"
        );
    }

    #[test]
    fn a_value_far_over_the_limit_is_refused_before_any_row_is_built() {
        // 2 MB + 1 of compact JSON: refused by the early check, with the same
        // refusal shape, naming a size over the limit.
        let value = json!("a".repeat(MAX_DATA_MODEL_BYTES * 2));
        let refusal = refuse_hopeless(&value).expect_err("over twice the limit");
        assert_eq!(refusal.code(), "too_large");
        let Refusal::DataModelTooLarge { bytes } = refusal else {
            panic!("a data-model refusal");
        };
        assert!(bytes > MAX_DATA_MODEL_BYTES, "{bytes}");
        let through_the_builder = build_json_snapshot_interface("focus-1", "notes", &value, 1)
            .expect_err("refused through the builder too");
        assert_eq!(through_the_builder.code(), "too_large");
        assert!(through_the_builder
            .detail()
            .contains(&MAX_DATA_MODEL_BYTES.to_string()));
    }

    #[test]
    fn the_early_check_does_not_refuse_the_densest_value_that_still_fits() {
        // The shape whose drawn text is smallest next to its raw JSON: an array
        // of one-byte strings. Raw `["x",...]` is 4 bytes an item, drawn
        // `[x, x, ...]` 3, so about 349,000 items draw just under the limit.
        let n = MAX_DATA_MODEL_BYTES / 3 - 64;
        let value = json!({ "k": vec!["x"; n] });
        let raw = serde_json::to_vec(&value).unwrap().len();
        assert!(raw > MAX_DATA_MODEL_BYTES, "set-up: raw is over the limit");
        assert!(refuse_hopeless(&value).is_ok(), "raw {raw} bytes");
        assert!(
            build_json_snapshot_interface("focus-1", "notes", &value, 1).is_ok(),
            "it draws within the limit"
        );
    }

    // ── the surface id ───────────────────────────────────────────────────────

    /// A2UI `agent_to_renderer.json`, `createSurface.surfaceId`: a string that
    /// "must be globally unique for the renderer's lifetime" (the schema sets no
    /// character pattern). The daemon's form is `pane-` and 64 lowercase hex
    /// digits, which is a plain string under any such pattern.
    fn is_allowed_surface_id(id: &str) -> bool {
        id.strip_prefix("pane-").is_some_and(|hex| {
            hex.len() == 64 && hex.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
        })
    }

    fn surface_ids_of(interface: &DescribedInterfaceWire) -> Vec<String> {
        ["createSurface", "updateComponents", "updateDataModel"]
            .iter()
            .zip(&interface.messages)
            .map(|(name, message)| message[name]["surfaceId"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn two_focuses_with_the_same_pane_id_get_different_surface_ids() {
        let value = json!({ "a": 1 });
        let one = build_json_snapshot_interface("notes-1", "notes", &value, 1).unwrap();
        let two = build_json_snapshot_interface("notes-2", "notes", &value, 1).unwrap();
        let (one, two) = (surface_ids_of(&one), surface_ids_of(&two));
        assert_ne!(one[0], two[0]);
        // All three messages of one interface name the same surface.
        assert!(one.iter().all(|id| *id == one[0]), "{one:?}");
        assert!(two.iter().all(|id| *id == two[0]), "{two:?}");
    }

    #[test]
    fn different_panes_of_one_focus_get_different_surface_ids() {
        assert_ne!(surface_id("notes-1", "a"), surface_id("notes-1", "b"));
    }

    #[test]
    fn the_tag_and_pane_boundary_is_not_ambiguous() {
        // "a\nb" + "c" and "a" + "b\nc" must not collapse: the separator is part
        // of the input, and a tag or pane id cannot be confused by moving it.
        assert_ne!(surface_id("a", "bc"), surface_id("ab", "c"));
    }

    #[test]
    fn the_surface_id_is_the_same_every_time_and_whatever_the_value() {
        let a = build_json_snapshot_interface("notes-1", "notes", &json!({ "a": 1 }), 1).unwrap();
        let b = build_json_snapshot_interface("notes-1", "notes", &json!([2, 3]), 9).unwrap();
        assert_eq!(surface_ids_of(&a)[0], surface_ids_of(&b)[0]);
        assert_eq!(surface_ids_of(&a)[0], surface_id("notes-1", "notes"));
    }

    #[test]
    fn the_surface_id_matches_the_allowed_form_and_carries_no_text_of_the_tag_or_pane() {
        for (tag, pane) in [
            ("notes-1", "notes"),
            ("tag with spaces/and \"quotes\"", "pane\nid"),
            ("é", "🙂"),
            ("", ""),
        ] {
            let id = surface_id(tag, pane);
            assert!(is_allowed_surface_id(&id), "{id}");
            if !tag.is_empty() {
                assert!(!id.contains(tag), "{id}");
            }
        }
    }

    #[test]
    fn more_than_five_hundred_components_are_refused_and_five_hundred_are_not() {
        let model = json!({ "rows": [] });
        let refusal = check_limits(501, &model).expect_err("501 components");
        assert_eq!(refusal.code(), "too_large");
        let detail = refusal.detail();
        assert!(detail.contains("501") && detail.contains("500"), "{detail}");
        assert!(check_limits(500, &model).is_ok());
    }
}
