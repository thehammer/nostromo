//! The copy format of a Stand-up report item (`item_plain_text`): how flags
//! are named and how a multi-line detail nests under its bullet.
//!
//! Pure: no service, no disk beyond the parser.

use chrono::NaiveDate;
use nostromo::data::standup::contract::{
    flag_display_name, parse, ParseCtx, FLAG_DISPLAY_NAMES,
};
use nostromo::data::standup::item_plain_text;
use nostromo::data::standup::wire::{Item, Node, StandupOutcome};
use serde_json::{json, Value};

/// The six codes `docs/standup-reports.md` lists, in the document's order.
const DOCUMENTED_FLAGS: [&str; 6] = [
    "needs_ticket",
    "changes_requested",
    "multi_pr_series",
    "security_sensitive",
    "phi_sensitive_change",
    "touches_my_ticket",
];

fn item(headline: &str, details: Vec<Node>) -> Item {
    Item {
        id: "x-1".into(),
        headline: headline.into(),
        flags: vec![],
        ticket: None,
        ticket_url: None,
        status: None,
        ticket_line: None,
        related: vec![],
        prs: vec![],
        details,
    }
}

fn node(label: Option<&str>, text: &str, children: Vec<Node>) -> Node {
    Node {
        label: label.map(str::to_owned),
        text: text.into(),
        children,
    }
}

/// An `ok` report holding one item with `flags`, parsed by the real parser.
fn parsed_item(flags: Value) -> Item {
    let report = json!({
        "schema_version": 1,
        "report_date": "2026-12-02",
        "status": "ok",
        "reason": null,
        "generated_at": "2026-12-02T09:45:00-06:00",
        "window": {
            "start": "2026-12-01T10:00:00-06:00",
            "end": "2026-12-02T10:00:00-06:00"
        },
        "sections": [{
            "key": "s",
            "title": "S",
            "items": [{ "id": "f-1", "headline": "Synthetic: flagged.", "flags": flags }]
        }]
    });
    let day = parse(
        NaiveDate::from_ymd_opt(2026, 12, 2).unwrap(),
        &serde_json::to_vec(&report).unwrap(),
        &ParseCtx::default(),
    );
    assert_eq!(day.outcome, StandupOutcome::Ok, "{day:?}");
    day.report.unwrap().sections[0].items[0].clone()
}

// ── flags ─────────────────────────────────────────────────────────────────────

#[test]
fn every_documented_flag_code_has_a_display_name_and_nothing_else_does() {
    let codes: Vec<&str> = FLAG_DISPLAY_NAMES.iter().map(|(c, _)| *c).collect();
    assert_eq!(codes, DOCUMENTED_FLAGS);
    for code in DOCUMENTED_FLAGS {
        let name = flag_display_name(code).unwrap_or_else(|| panic!("no name for {code}"));
        assert!(!name.trim().is_empty(), "{code}");
        assert!(
            !name.contains('_'),
            "{code}: a display name is for people, not the raw code: {name}"
        );
    }
    assert_eq!(flag_display_name("not_a_flag"), None);
    assert_eq!(flag_display_name(""), None);
}

#[test]
fn the_parser_accepts_every_documented_flag_and_the_copy_shows_each_by_its_display_name() {
    let item = parsed_item(json!(DOCUMENTED_FLAGS));
    assert_eq!(item.flags, DOCUMENTED_FLAGS, "the parser kept every code");
    assert_eq!(
        item_plain_text(&item),
        "Synthetic: flagged. [Needs a ticket] [Changes requested] [Series] [Security] \
         [PHI-sensitive change] [Your ticket]"
    );
}

#[test]
fn an_unknown_flag_never_reaches_the_copy_text() {
    let item = parsed_item(json!(["bogus_flag", "security_sensitive", "also_bogus"]));
    let text = item_plain_text(&item);
    assert_eq!(text, "Synthetic: flagged. [Security]");
    assert!(!text.contains("bogus"), "{text}");

    // Even a code that reached an `Item` by some other route is omitted.
    let mut direct = item;
    direct.flags = vec!["bogus_flag".into(), "needs_ticket".into()];
    assert_eq!(
        item_plain_text(&direct),
        "Synthetic: flagged. [Needs a ticket]"
    );
}

#[test]
fn the_raw_flag_code_is_never_shown_in_the_copy() {
    let item = parsed_item(json!(DOCUMENTED_FLAGS));
    let text = item_plain_text(&item);
    for code in DOCUMENTED_FLAGS {
        assert!(!text.contains(code), "{code} in {text}");
    }
}

// ── nesting of multi-line details ─────────────────────────────────────────────

#[test]
fn a_one_line_detail_is_a_plain_bullet() {
    let i = item("H", vec![node(None, "one line", vec![])]);
    assert_eq!(item_plain_text(&i), "H\n- one line");
}

#[test]
fn a_multi_line_detail_at_the_top_level_continues_under_its_bullet_text() {
    let i = item("H", vec![node(None, "first\nsecond\nthird", vec![])]);
    assert_eq!(item_plain_text(&i), "H\n- first\n  second\n  third");
}

#[test]
fn a_multi_line_detail_with_a_label_indents_continuation_to_the_text_not_the_label() {
    let i = item("H", vec![node(Some("cause"), "first\nsecond", vec![])]);
    assert_eq!(item_plain_text(&i), "H\n- Cause: first\n  second");
}

#[test]
fn a_blank_line_inside_a_detail_stays_inside_the_bullet_and_is_indented_too() {
    let i = item("H", vec![node(None, "first\n\nthird", vec![])]);
    assert_eq!(item_plain_text(&i), "H\n- first\n  \n  third");

    let nested = item(
        "H",
        vec![node(None, "p", vec![node(Some("note"), "a\n\nb", vec![])])],
    );
    assert_eq!(item_plain_text(&nested), "H\n- p\n  - Note: a\n    \n    b");
}

#[test]
fn a_multi_line_detail_at_depth_one_continues_two_columns_past_its_bullet() {
    let i = item(
        "H",
        vec![node(
            None,
            "parent",
            vec![node(None, "child one\nchild two", vec![])],
        )],
    );
    assert_eq!(
        item_plain_text(&i),
        "H\n- parent\n  - child one\n    child two"
    );

    let labelled = item(
        "H",
        vec![node(
            Some("decision"),
            "parent",
            vec![node(Some("fix"), "child one\nchild two", vec![])],
        )],
    );
    assert_eq!(
        item_plain_text(&labelled),
        "H\n- Decision: parent\n  - Fix: child one\n    child two"
    );
}

#[test]
fn a_multi_line_detail_at_depth_three_is_indented_to_its_text_column() {
    let deep = node(None, "d3 first\nd3 second", vec![]);
    let i = item(
        "H",
        vec![node(
            None,
            "d0",
            vec![node(None, "d1", vec![node(None, "d2", vec![deep])])],
        )],
    );
    assert_eq!(
        item_plain_text(&i),
        "H\n- d0\n  - d1\n    - d2\n      - d3 first\n        d3 second"
    );

    let labelled = node(Some("next"), "d3 first\n\nd3 third", vec![]);
    let j = item(
        "H",
        vec![node(
            None,
            "d0",
            vec![node(None, "d1", vec![node(None, "d2", vec![labelled])])],
        )],
    );
    assert_eq!(
        item_plain_text(&j),
        "H\n- d0\n  - d1\n    - d2\n      - Next: d3 first\n        \n        d3 third"
    );
}

#[test]
fn a_multi_line_parent_keeps_its_children_after_its_own_continuation_lines() {
    let i = item(
        "H",
        vec![node(
            None,
            "p1\np2",
            vec![node(None, "c", vec![]), node(None, "c2\nc3", vec![])],
        )],
    );
    assert_eq!(item_plain_text(&i), "H\n- p1\n  p2\n  - c\n  - c2\n    c3");
}
