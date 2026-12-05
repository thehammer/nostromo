//! The stand-up report contract against the shared fixtures
//! (`tests/fixtures/standup/`, `docs/standup-reports.md`).
//!
//! These are pure-parser checks: bytes in, the day the Mac would render out.
//! The fixtures were authored independently of the parser, so a disagreement
//! with `expected.json` is a finding about the parser, never a reason to edit
//! the manifest. Nothing here reads the clock or the real `~/.claude`.

use std::collections::BTreeSet;
use std::path::PathBuf;

use chrono::NaiveDate;
use nostromo::data::standup::contract::{item_count, parse, ParseCtx, MAX_FILE_BYTES};
use nostromo::data::standup::wire::{
    Item, MalformedCode, Node, Report, Section, StandupDay, StandupOutcome,
};
use serde_json::{json, Value};

const JIRA: &str = "example.atlassian.net";

fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/standup")
}

fn manifest() -> Vec<Value> {
    let text = std::fs::read_to_string(fixtures().join("expected.json")).expect("expected.json");
    let v: Value = serde_json::from_str(&text).expect("expected.json is JSON");
    v["files"].as_array().expect("files array").clone()
}

fn entry(file: &str) -> Value {
    manifest()
        .into_iter()
        .find(|e| e["file"] == file)
        .unwrap_or_else(|| panic!("{file} is not in expected.json"))
}

fn bytes_of(file: &str) -> Vec<u8> {
    std::fs::read(fixtures().join("reports").join(file)).unwrap_or_else(|e| panic!("{file}: {e}"))
}

fn json_of(file: &str) -> Value {
    serde_json::from_slice(&bytes_of(file)).unwrap_or_else(|e| panic!("{file}: {e}"))
}

fn name_date(file: &str) -> NaiveDate {
    let install = entry(file)["install_as"].as_str().unwrap().to_string();
    NaiveDate::parse_from_str(install.trim_end_matches(".json"), "%Y-%m-%d").unwrap()
}

fn ctx(jira: Option<&str>) -> ParseCtx {
    ParseCtx {
        jira_host: jira.map(str::to_string),
        has_md: false,
        md_path: None,
    }
}

/// A fixture parsed under the name the manifest installs it as, with Jira configured.
fn day(file: &str) -> StandupDay {
    parse(name_date(file), &bytes_of(file), &ctx(Some(JIRA)))
}

fn day_without_jira(file: &str) -> StandupDay {
    parse(name_date(file), &bytes_of(file), &ctx(None))
}

fn parse_value(date: &str, v: &Value) -> StandupDay {
    parse(
        NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap(),
        &serde_json::to_vec(v).unwrap(),
        &ctx(Some(JIRA)),
    )
}

fn report(d: &StandupDay) -> &Report {
    d.report
        .as_ref()
        .unwrap_or_else(|| panic!("no report on a {:?} day", d.outcome))
}

fn outcome_name(d: &StandupDay) -> String {
    serde_json::to_value(d.outcome)
        .unwrap()
        .as_str()
        .unwrap()
        .to_string()
}

fn code_name(d: &StandupDay) -> Option<String> {
    d.malformed_code.map(|c| {
        serde_json::to_value(c)
            .unwrap()
            .as_str()
            .unwrap()
            .to_string()
    })
}

// ── tree helpers ──────────────────────────────────────────────────────────────

fn each_section<'a>(sections: &'a [Section], out: &mut Vec<&'a Section>) {
    for s in sections {
        out.push(s);
        each_section(&s.sections, out);
    }
}

fn all_sections(d: &StandupDay) -> Vec<&Section> {
    let mut out = Vec::new();
    each_section(&report(d).sections, &mut out);
    out
}

fn all_items(d: &StandupDay) -> Vec<&Item> {
    all_sections(d)
        .into_iter()
        .flat_map(|s| s.items.iter())
        .collect()
}

fn section<'a>(d: &'a StandupDay, title: &str) -> &'a Section {
    all_sections(d)
        .into_iter()
        .find(|s| s.title == title)
        .unwrap_or_else(|| panic!("no section titled {title:?}"))
}

fn item<'a>(d: &'a StandupDay, id: &str) -> &'a Item {
    all_items(d)
        .into_iter()
        .find(|i| i.id == id)
        .unwrap_or_else(|| panic!("no item {id:?}"))
}

fn depth(sections: &[Section]) -> usize {
    sections
        .iter()
        .map(|s| 1 + depth(&s.sections))
        .max()
        .unwrap_or(0)
}

/// Every string anywhere in a serialised value (keys excluded).
fn strings(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
        Value::Object(o) => o.values().for_each(|x| strings(x, out)),
        _ => {}
    }
}

fn all_strings(d: &StandupDay) -> Vec<String> {
    let mut out = Vec::new();
    strings(&serde_json::to_value(d).unwrap(), &mut out);
    out
}

/// Every value stored under a key called `key`, anywhere in the value.
fn values_under(v: &Value, key: &str, out: &mut Vec<Value>) {
    match v {
        Value::Object(o) => {
            for (k, x) in o {
                if k == key {
                    out.push(x.clone());
                }
                values_under(x, key, out);
            }
        }
        Value::Array(a) => a.iter().for_each(|x| values_under(x, key, out)),
        _ => {}
    }
}

fn flatten_nodes<'a>(nodes: &'a [Node], out: &mut Vec<&'a Node>) {
    for n in nodes {
        out.push(n);
        flatten_nodes(&n.children, out);
    }
}

fn node_depth(nodes: &[Node]) -> usize {
    nodes
        .iter()
        .map(|n| 1 + node_depth(&n.children))
        .max()
        .unwrap_or(0)
}

/// A valid minimal `ok` report to mutate.
fn base() -> Value {
    json_of("f19-replace-a.json")
}

// ── SD-1: the manifest ────────────────────────────────────────────────────────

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
    assert_eq!(
        named, on_disk,
        "expected.json must name every committed fixture"
    );
}

#[test]
fn every_fixture_gets_the_verdict_the_manifest_gives_it() {
    // Every disagreement is collected, so one run shows them all.
    let mut disagreements = Vec::new();
    for e in manifest() {
        let file = e["file"].as_str().unwrap();
        let d = day(file);
        if Value::String(outcome_name(&d)) != e["outcome"] {
            disagreements.push(format!(
                "{file}: outcome {} (code {:?}), manifest says {}",
                outcome_name(&d),
                code_name(&d),
                e["outcome"]
            ));
            continue;
        }
        if code_name(&d).map(Value::String) != e.get("malformed_code").cloned() {
            disagreements.push(format!(
                "{file}: malformed code {:?}, manifest says {:?}",
                code_name(&d),
                e.get("malformed_code")
            ));
        }
        if let Some(n) = e.get("item_count") {
            if item_count(&d).map(|c| c as u64) != n.as_u64() {
                disagreements.push(format!(
                    "{file}: item count {:?}, manifest says {n}",
                    item_count(&d)
                ));
            }
        }
        if d.date != name_date(file).to_string() {
            disagreements.push(format!("{file}: filed under {}", d.date));
        }
    }
    assert!(
        disagreements.is_empty(),
        "the parser disagrees with expected.json:\n{}",
        disagreements.join("\n")
    );
}

// ── SD-2 / SD-3: structure ────────────────────────────────────────────────────

#[test]
fn f01_has_fourteen_items_in_all() {
    let d = day("f01-teri-structure.json");
    assert_eq!(item_count(&d), Some(14));
    assert_eq!(all_items(&d).len(), 14);
}

#[test]
fn every_sections_count_is_its_items_plus_everything_below_it() {
    for file in [
        "f01-teri-structure.json",
        "f01b-themes.json",
        "f02-carefeed-only.json",
        "f04-empty-and-summary-only.json",
        "f10-at-limits.json",
    ] {
        let d = day(file);
        for s in all_sections(&d) {
            let below: usize = s.sections.iter().map(|c| c.count).sum();
            assert_eq!(s.count, s.items.len() + below, "{file}: {:?}", s.title);
        }
        let total: usize = report(&d).sections.iter().map(|s| s.count).sum();
        assert_eq!(
            Some(total),
            item_count(&d),
            "{file}: top-level counts add up"
        );
    }
    // Carefeed holds no items of its own: its count is its subsections' sum.
    let d = day("f01-teri-structure.json");
    let carefeed = section(&d, "Carefeed");
    assert!(carefeed.items.is_empty());
    assert_eq!(
        carefeed.count,
        carefeed.sections.iter().map(|s| s.count).sum::<usize>()
    );
    assert_eq!(carefeed.count, 11);
    assert_eq!(section(&d, "Personal").count, 3);
}

#[test]
fn f01_keeps_all_three_section_levels_the_reviews_summary_and_needs_ticket() {
    let d = day("f01-teri-structure.json");
    let r = report(&d);
    assert_eq!(depth(&r.sections), 3);
    let carefeed = section(&d, "Carefeed");
    let referrals = section(&d, "Referrals (RM)");
    let done = carefeed
        .sections
        .iter()
        .find(|s| s.title == "Referrals (RM)")
        .and_then(|s| s.sections.iter().find(|c| c.title == "Done"))
        .expect("Carefeed > Referrals (RM) > Done");
    assert_eq!(referrals.level, carefeed.level + 1);
    assert_eq!(done.level, referrals.level + 1);
    assert_eq!(
        section(&d, "Reviews").summary.as_deref(),
        Some("Reviewed 14 PRs from 6 people")
    );
    assert!(item(&d, "nt-1").flags.contains(&"needs_ticket".to_string()));
    for (id, flag) in [
        ("rm-1221", "multi_pr_series"),
        ("rm-1244", "changes_requested"),
        ("rm-1250", "touches_my_ticket"),
        ("core-91", "security_sensitive"),
        ("rv-2", "phi_sensitive_change"),
    ] {
        assert!(
            item(&d, id).flags.contains(&flag.to_string()),
            "{id}: {flag}"
        );
    }
}

#[test]
fn f01b_carries_the_section_level_needs_ticket_flag_on_the_tooling_theme() {
    let d = day("f01b-themes.json");
    let tooling = section(&d, "Tooling");
    assert!(tooling.flags.contains(&"needs_ticket".to_string()));
    assert!(!section(&d, "Cleanup")
        .flags
        .contains(&"needs_ticket".to_string()));
    assert_eq!(depth(&report(&d).sections), 3);
    assert_eq!(item_count(&d), Some(15));
}

#[test]
fn f02_has_no_ops_and_no_personal_section() {
    let d = day("f02-carefeed-only.json");
    let titles: Vec<&str> = all_sections(&d).iter().map(|s| s.title.as_str()).collect();
    assert!(titles.contains(&"Carefeed"));
    assert!(!titles.contains(&"Ops and incidents"), "{titles:?}");
    assert!(!titles.contains(&"Personal"), "{titles:?}");
}

#[test]
fn an_empty_section_is_absent_and_a_summary_only_section_is_present() {
    let d = day("f04-empty-and-summary-only.json");
    let titles: Vec<&str> = all_sections(&d).iter().map(|s| s.title.as_str()).collect();
    assert!(!titles.contains(&"Empty"), "{titles:?}");
    let reviews = section(&d, "Reviews");
    assert_eq!(
        reviews.summary.as_deref(),
        Some("Reviewed 3 PRs from 2 people")
    );
    assert!(reviews.items.is_empty() && reviews.sections.is_empty());
    assert_eq!(reviews.count, 0);
    assert!(titles.contains(&"Real work"));
    assert_eq!(item_count(&d), Some(1));
}

#[test]
fn an_ok_report_with_no_sections_is_valid_and_empty() {
    let d = day("f16-empty-sections.json");
    assert_eq!(d.outcome, StandupOutcome::Ok);
    assert_eq!(item_count(&d), Some(0));
    assert!(report(&d).sections.is_empty());
}

// ── SD-4: headlines ───────────────────────────────────────────────────────────

#[test]
fn a_280_character_headline_is_carried_in_full() {
    let d = day("f01-teri-structure.json");
    let want = json_of("f01-teri-structure.json")["sections"][0]["sections"][0]["sections"][0]
        ["items"][0]["headline"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(want.chars().count(), 280);
    assert_eq!(item(&d, "rm-1221").headline, want);
}

#[test]
fn a_281_character_headline_makes_the_file_malformed_and_nothing_is_rendered() {
    let d = day("f08-headline-281.json");
    assert_eq!(d.outcome, StandupOutcome::Malformed);
    assert_eq!(code_name(&d).as_deref(), Some("field_too_long"));
    assert!(d.report.is_none());
}

#[test]
fn limits_count_the_cleaned_text_not_the_raw_text() {
    let mut v = base();
    // 280 visible characters plus an invisible one: cleaned, it is exactly at the limit.
    v["sections"][0]["sections"][0]["items"][0]["headline"] =
        json!(format!("{}\u{200B}", "h".repeat(280)));
    let d = parse_value("2026-12-02", &v);
    assert_eq!(d.outcome, StandupOutcome::Ok, "{:?}", d.malformed_code);
    assert_eq!(item(&d, "k-1").headline, "h".repeat(280));
}

#[test]
fn section_titles_are_limited_to_120_characters_and_never_truncated() {
    let mut v = base();
    v["sections"][0]["title"] = json!("t".repeat(120));
    let d = parse_value("2026-12-02", &v);
    assert_eq!(d.outcome, StandupOutcome::Ok);
    assert_eq!(section(&d, &"t".repeat(120)).title.chars().count(), 120);

    v["sections"][0]["title"] = json!("t".repeat(121));
    let d = parse_value("2026-12-02", &v);
    assert_eq!(d.outcome, StandupOutcome::Malformed);
    assert_eq!(code_name(&d).as_deref(), Some("field_too_long"));
}

// ── SD-5: ticket lines, bare items, details ───────────────────────────────────

#[test]
fn ticket_line_is_ticket_dot_status_or_the_pr_labels_when_there_is_no_ticket() {
    for file in [
        "f01-teri-structure.json",
        "f01b-themes.json",
        "f02-carefeed-only.json",
        "f03-minimum-items.json",
        "f19-replace-a.json",
        "f10-at-limits.json",
    ] {
        let d = day(file);
        for i in all_items(&d) {
            let want = match (&i.ticket, &i.status) {
                (Some(t), Some(s)) => Some(format!("{t} · {s}")),
                (Some(t), None) => Some(t.clone()),
                (None, _) if !i.prs.is_empty() => Some(
                    i.prs
                        .iter()
                        .map(|p| p.label.clone())
                        .collect::<Vec<_>>()
                        .join(", "),
                ),
                (None, None) => None,
                // No ticket and no PR but a status: the contract is silent.
                (None, Some(_)) => continue,
            };
            assert_eq!(i.ticket_line, want, "{file}: {}", i.id);
        }
    }
    let d = day("f01-teri-structure.json");
    assert_eq!(
        item(&d, "rm-1221").ticket_line.as_deref(),
        Some("RM-1221 · Done")
    );
    assert_eq!(
        item(&d, "rm-1244").ticket_line.as_deref(),
        Some("RM-1244 · In Review")
    );
    assert_eq!(
        item(&d, "nt-1").ticket_line.as_deref(),
        Some("referral-monitor#923")
    );
    assert_eq!(item(&d, "p-1").ticket_line.as_deref(), Some("nostromo#620"));
    assert_eq!(item(&d, "p-1").prs[0].label, "nostromo#620");
}

#[test]
fn pr_labels_are_joined_with_comma_space_when_there_is_no_ticket() {
    let mut v = base();
    v["sections"][0]["sections"][0]["items"][0] = json!({
        "id": "two-prs", "headline": "Two PRs, no ticket",
        "prs": [{"repo": "Carefeed/portal", "number": 4410},
                {"repo": "Carefeed/referral-monitor", "number": 911}]
    });
    let d = parse_value("2026-12-02", &v);
    assert_eq!(
        item(&d, "two-prs").ticket_line.as_deref(),
        Some("portal#4410, referral-monitor#911")
    );
}

#[test]
fn a_ticket_without_a_status_shows_just_the_ticket() {
    let mut v = base();
    v["sections"][0]["sections"][0]["items"][0] = json!({
        "id": "bare-ticket", "headline": "Ticket only", "ticket": "RM-5"
    });
    let d = parse_value("2026-12-02", &v);
    assert_eq!(item(&d, "bare-ticket").ticket_line.as_deref(), Some("RM-5"));
}

#[test]
fn items_with_only_an_id_and_a_headline_have_no_ticket_line_no_links_and_no_error() {
    let d = day("f03-minimum-items.json");
    assert_eq!(d.outcome, StandupOutcome::Ok);
    let items = all_items(&d);
    assert_eq!(items.len(), 2);
    for i in items {
        assert_eq!(i.ticket_line, None, "{}", i.id);
        assert_eq!(i.ticket, None);
        assert_eq!(i.ticket_url, None);
        assert!(i.related.is_empty() && i.prs.is_empty() && i.details.is_empty());
        assert!(i.flags.is_empty());
    }
    assert!(d.malformed_code.is_none());
    let mut urls = Vec::new();
    values_under(&serde_json::to_value(&d).unwrap(), "url", &mut urls);
    values_under(&serde_json::to_value(&d).unwrap(), "ticket_url", &mut urls);
    assert!(urls.is_empty(), "{urls:?}");
}

#[test]
fn details_keep_four_levels_of_nesting_and_every_label() {
    let d = day("f01-teri-structure.json");
    let i = item(&d, "rm-1244");
    assert_eq!(node_depth(&i.details), 4);
    let mut flat = Vec::new();
    flatten_nodes(&i.details, &mut flat);
    let labels: BTreeSet<&str> = flat.iter().filter_map(|n| n.label.as_deref()).collect();
    assert_eq!(
        labels,
        BTreeSet::from(["cause", "fix", "evidence", "next", "decision", "question", "note"])
    );
    // The chain is cause > evidence > fix > next, in that order.
    let cause = &i.details[0];
    assert_eq!(cause.label.as_deref(), Some("cause"));
    let evidence = &cause.children[0];
    assert_eq!(evidence.label.as_deref(), Some("evidence"));
    let fix = &evidence.children[0];
    assert_eq!(fix.label.as_deref(), Some("fix"));
    let next = &fix.children[0];
    assert_eq!(next.label.as_deref(), Some("next"));
    assert!(next.children.is_empty());
    // A plain string detail is a node with no label.
    let plain = i.details.last().unwrap();
    assert_eq!(plain.label, None);
    assert_eq!(plain.text, "A plain string detail with no label.");
    // Detail text keeps its own line break.
    assert!(evidence.text.contains('\n'));
}

#[test]
fn a_fifth_level_of_details_is_refused_rather_than_clipped() {
    let mut v = base();
    let mut node = json!({"text": "deepest"});
    for _ in 0..4 {
        node = json!({"text": "level", "children": [node]});
    }
    // Five levels below the item.
    v["sections"][0]["sections"][0]["items"][0]["details"] = json!([node]);
    let d = parse_value("2026-12-02", &v);
    assert_eq!(d.outcome, StandupOutcome::Malformed);
    assert!(d.report.is_none());
}

#[test]
fn an_item_with_more_than_sixty_detail_nodes_is_refused_and_sixty_is_fine() {
    let nodes = |n: usize| -> Value {
        // Spread over nesting: 20 top-level nodes with two children each is 60.
        let mut all = Vec::new();
        let mut left = n;
        while left > 0 {
            let kids = (left - 1).min(2);
            let children: Vec<Value> = (0..kids).map(|_| json!({"text": "child"})).collect();
            all.push(json!({"text": "parent", "children": children}));
            left -= 1 + kids;
        }
        json!(all)
    };
    let mut v = base();
    v["sections"][0]["sections"][0]["items"][0]["details"] = nodes(60);
    assert_eq!(parse_value("2026-12-02", &v).outcome, StandupOutcome::Ok);
    v["sections"][0]["sections"][0]["items"][0]["details"] = nodes(61);
    let d = parse_value("2026-12-02", &v);
    assert_eq!(d.outcome, StandupOutcome::Malformed);
    assert!(d.report.is_none());
}

#[test]
fn two_different_sections_never_share_a_path() {
    let mut v = base();
    v["sections"] = json!([
        {"key": "a/b", "title": "Slash key", "items": [{"id": "x1", "headline": "one"}]},
        {"key": "a", "title": "Parent", "sections": [
            {"key": "b", "title": "Child", "items": [{"id": "x2", "headline": "two"}]}]},
        {"title": "Keyless 100% / sure", "items": [{"id": "x3", "headline": "three"}]},
    ]);
    let d = parse_value("2026-12-02", &v);
    assert_eq!(d.outcome, StandupOutcome::Ok);
    let mut paths: Vec<String> = all_sections(&d).iter().map(|s| s.path.clone()).collect();
    paths.sort();
    assert_eq!(
        paths,
        vec!["a", "a%2Fb", "a/b", "t:Keyless 100%25 %2F sure",]
    );
}

// ── SD-6: Central time lines ──────────────────────────────────────────────────

fn assert_lines(file: &str, window: &str, generated: &str, date_line: &str) {
    let d = day(file);
    let r = report(&d);
    assert_eq!(
        r.window_line.as_deref(),
        Some(window),
        "{file}: window_line"
    );
    assert_eq!(r.generated_line, generated, "{file}: generated_line");
    assert_eq!(r.date_line, date_line, "{file}: date_line");
}

fn assert_every_central_line() {
    assert_lines(
        "f01-teri-structure.json",
        "Tue 12-1 10:00 am CT → Wed 12-2 10:00 am CT",
        "generated 9:45 am CT",
        "Wed 12-2",
    );
    let spring = day("f11-spring-dst.json");
    assert_eq!(
        report(&spring).window_line.as_deref(),
        Some("Fri 3-12 10:00 am CT → Mon 3-15 10:00 am CT"),
        "spring: 10:00 CST then 10:00 CDT"
    );
    let fall = day("f11-fall-dst.json");
    assert_eq!(
        report(&fall).window_line.as_deref(),
        Some("Fri 11-5 10:00 am CT → Mon 11-8 10:00 am CT"),
        "fall: 10:00 CDT then 10:00 CST"
    );
    assert_eq!(
        report(&day("f17-weekend-window.json"))
            .window_line
            .as_deref(),
        Some("Fri 12-4 10:00 am CT → Mon 12-7 10:00 am CT")
    );
    assert_eq!(
        report(&day("f18-skipped-days-window.json"))
            .window_line
            .as_deref(),
        Some("Mon 11-30 10:00 am CT → Tue 12-8 10:00 am CT")
    );
}

#[test]
fn window_generated_and_date_lines_are_central_time_without_leading_zeros() {
    assert_every_central_line();
}

#[test]
fn the_lines_do_not_depend_on_the_process_time_zone() {
    // Each test of a nextest run has its own process; under plain `cargo test`
    // this is the only test of the file that touches `TZ`.
    let before = std::env::var_os("TZ");
    for zone in ["Asia/Tokyo", "UTC", "America/Los_Angeles"] {
        std::env::set_var("TZ", zone);
        assert_every_central_line();
    }
    match before {
        Some(v) => std::env::set_var("TZ", v),
        None => std::env::remove_var("TZ"),
    }
}

#[test]
fn times_given_in_another_offset_are_shown_in_central() {
    let mut v = base();
    v["generated_at"] = json!("2026-12-02T15:45:00Z");
    v["window"] = json!({"start": "2026-12-01T16:00:00Z", "end": "2026-12-02T16:00:00Z"});
    let d = parse_value("2026-12-02", &v);
    let r = report(&d);
    assert_eq!(
        r.window_line.as_deref(),
        Some("Tue 12-1 10:00 am CT → Wed 12-2 10:00 am CT")
    );
    assert_eq!(r.generated_line, "generated 9:45 am CT");
    assert!(!r.late);
}

#[test]
fn a_window_spanning_a_year_boundary_shows_the_year_on_both_ends() {
    let mut v = base();
    v["report_date"] = json!("2027-01-04");
    v["generated_at"] = json!("2027-01-04T09:45:00-06:00");
    v["window"] = json!({"start": "2026-12-29T10:00:00-06:00", "end": "2027-01-04T10:00:00-06:00"});
    let d = parse_value("2027-01-04", &v);
    assert_eq!(
        report(&d).window_line.as_deref(),
        Some("Tue 12-29-2026 10:00 am CT → Mon 1-4-2027 10:00 am CT")
    );
    assert_eq!(report(&d).date_line, "Mon 1-4");
}

#[test]
fn a_report_generated_the_evening_before_is_filed_under_the_name_it_was_given() {
    // 21:45 Central on 12-02 is 03:45 UTC on 12-03; the file is the 12-03 report.
    let mut v = json_of("f01-teri-structure.json");
    v["report_date"] = json!("2026-12-03");
    v["generated_at"] = json!("2026-12-03T03:45:00Z");
    v["window"] = json!({"start": "2026-12-02T10:00:00-06:00", "end": "2026-12-03T10:00:00-06:00"});
    let d = parse_value("2026-12-03", &v);
    assert_eq!(d.date, "2026-12-03");
    assert_eq!(d.outcome, StandupOutcome::Ok, "{:?}", d.malformed_code);
    let r = report(&d);
    assert_eq!(r.generated_line, "generated 9:45 pm CT");
    assert_eq!(r.date_line, "Thu 12-3");
    assert!(!r.late);
}

// ── SD-7: lateness ────────────────────────────────────────────────────────────

#[test]
fn reports_generated_before_the_meeting_are_not_late_and_carry_no_warning() {
    for file in [
        "f01-teri-structure.json",
        "f17-weekend-window.json",
        "f18-skipped-days-window.json",
    ] {
        let d = day(file);
        let r = report(&d);
        assert!(!r.late, "{file}");
        assert!(r.warnings.is_empty(), "{file}: {:?}", r.warnings);
        assert!(
            !r.generated_line.contains("after the meeting started"),
            "{file}: {}",
            r.generated_line
        );
    }
}

#[test]
fn a_report_generated_after_the_meeting_started_is_late_and_says_so() {
    let late = day("f15-late.json");
    assert!(report(&late).late);
    assert_eq!(
        report(&late).generated_line,
        "generated 10:31 am CT, after the meeting started"
    );
    // Exactly at the window's end already counts.
    let at_end = day("f15-exactly-at-end.json");
    assert!(report(&at_end).late);
    assert!(report(&at_end)
        .generated_line
        .ends_with(", after the meeting started"));
    assert_eq!(
        report(&at_end).generated_line,
        "generated 10:00 am CT, after the meeting started"
    );
}

#[test]
fn a_long_window_is_neither_late_nor_a_warning() {
    // 8 days: lateness compares generated_at with window.end only.
    let d = day("f18-skipped-days-window.json");
    assert!(!report(&d).late);
    assert!(report(&d).warnings.is_empty());
}

#[test]
fn source_warnings_are_listed_with_a_fixed_sentence_and_unknown_sources_are_shown_generically() {
    let d = day("f07-warnings.json");
    let w = &report(&d).warnings;
    assert_eq!(w.len(), 3);
    let pair = |s: &str, c: &str| w.iter().find(|x| x.source == s && x.code == c);
    assert!(pair("github", "unavailable").is_some_and(|x| !x.text.is_empty()));
    assert!(pair("jira", "partial").is_some_and(|x| !x.text.is_empty()));
    // The unknown source still produces a warning, shown generically: its name
    // is not echoed.
    let unknown = w
        .iter()
        .find(|x| x.source == "unknown" && x.code == "partial");
    assert!(unknown.is_some_and(|x| !x.text.is_empty()), "{w:?}");
    assert!(!serde_json::to_string(&d)
        .unwrap()
        .contains("carrier_pigeon"));
}

// ── SD-8: skipped and failed days ─────────────────────────────────────────────

#[test]
fn a_skipped_day_with_reason_manual_keeps_the_reason() {
    let d = day("f05-skipped-manual.json");
    assert_eq!(d.outcome, StandupOutcome::Skipped);
    let r = report(&d);
    assert_eq!(r.status, "skipped");
    assert_eq!(r.reason.as_deref(), Some("manual"));
    assert!(d.malformed_code.is_none());
}

#[test]
fn a_skipped_day_with_no_reason_or_an_unknown_one_is_plain_skipped() {
    for file in [
        "f05-skipped-no-reason.json",
        "f05-skipped-unknown-reason.json",
    ] {
        let d = day(file);
        assert_eq!(d.outcome, StandupOutcome::Skipped, "{file}");
        assert_eq!(report(&d).status, "skipped", "{file}");
        assert_eq!(report(&d).reason, None, "{file}");
        assert!(d.malformed_code.is_none(), "{file}");
    }
}

#[test]
fn a_skipped_days_sections_are_ignored_and_absent_from_the_wire() {
    let d = day("f05-skipped-with-sections.json");
    assert_eq!(d.outcome, StandupOutcome::Skipped);
    assert!(report(&d).sections.is_empty());
    let wire = serde_json::to_value(&d).unwrap();
    assert!(wire["report"].get("sections").is_none(), "{wire}");
    assert_eq!(item_count(&d), None);
}

#[test]
fn a_failed_day_keeps_a_known_reason_and_its_text() {
    let d = day("f06-failed-calendar.json");
    assert_eq!(d.outcome, StandupOutcome::Failed);
    let r = report(&d);
    assert_eq!(r.status, "failed");
    assert_eq!(r.reason.as_deref(), Some("calendar_unavailable"));
    assert_eq!(
        r.reason_text.as_deref(),
        Some("The calendar could not be read at 9:45.")
    );
    assert_eq!(r.generated_line, "generated 9:45 am CT");
}

#[test]
fn a_failed_day_with_an_unknown_reason_is_plain_failed() {
    let d = day("f06-failed-unknown-reason.json");
    assert_eq!(d.outcome, StandupOutcome::Failed);
    assert_eq!(report(&d).reason, None);
    assert!(d.malformed_code.is_none());
}

// ── SD-9: malformed, too large, newer version, unknowns ───────────────────────

#[test]
fn every_malformed_fixture_carries_its_code_and_renders_nothing() {
    let mut seen = 0;
    for e in manifest() {
        let file = e["file"].as_str().unwrap();
        if !file.starts_with("f08-") {
            continue;
        }
        seen += 1;
        let d = day(file);
        assert_eq!(d.outcome, StandupOutcome::Malformed, "{file}");
        assert_eq!(
            code_name(&d).map(Value::String),
            e.get("malformed_code").cloned(),
            "{file}"
        );
        assert!(
            d.report.is_none(),
            "{file}: a malformed day is never partially rendered"
        );
        assert_eq!(item_count(&d), None, "{file}");
    }
    assert!(seen >= 12, "expected one fixture per code, saw {seen}");
}

/// Exhaustive on purpose: a new `MalformedCode` fails to compile here until it
/// is given a fixture. `unreadable` is a read failure, never a file's content.
fn code_needs_fixture(code: MalformedCode) -> bool {
    match code {
        MalformedCode::InvalidJson
        | MalformedCode::MissingField
        | MalformedCode::WrongType
        | MalformedCode::DateMismatch
        | MalformedCode::DuplicateId
        | MalformedCode::UnknownStatus
        | MalformedCode::MixedSection
        | MalformedCode::TooDeep
        | MalformedCode::BadWindow
        | MalformedCode::FieldTooLong => true,
        MalformedCode::Unreadable => false,
    }
}

#[test]
fn every_malformed_code_has_at_least_one_fixture() {
    let all = [
        MalformedCode::InvalidJson,
        MalformedCode::MissingField,
        MalformedCode::WrongType,
        MalformedCode::DateMismatch,
        MalformedCode::DuplicateId,
        MalformedCode::UnknownStatus,
        MalformedCode::MixedSection,
        MalformedCode::TooDeep,
        MalformedCode::BadWindow,
        MalformedCode::FieldTooLong,
        MalformedCode::Unreadable,
    ];
    let covered: BTreeSet<String> = manifest()
        .iter()
        .filter(|e| e["outcome"] == "malformed")
        .filter_map(|e| e["malformed_code"].as_str().map(str::to_string))
        .collect();
    for code in all {
        if !code_needs_fixture(code) {
            continue;
        }
        let name = serde_json::to_value(code).unwrap();
        let name = name.as_str().unwrap();
        assert!(
            covered.contains(name),
            "no fixture for malformed code {name}"
        );
    }
}

#[test]
fn a_wrong_typed_field_is_wrong_type() {
    let d = day("f08-wrong-type.json");
    assert_eq!(d.outcome, StandupOutcome::Malformed);
    assert_eq!(code_name(&d).as_deref(), Some("wrong_type"));
}

#[test]
fn a_newer_schema_version_is_not_rendered() {
    let d = day("f09-version-2.json");
    assert_eq!(d.outcome, StandupOutcome::NewerVersion);
    assert!(d.report.is_none());
    assert!(d.malformed_code.is_none());
}

#[test]
fn the_version_is_checked_before_anything_else() {
    // `f09-version-2` is invalid under version 1 in three ways; it is still
    // `newer_version`, never `malformed`.
    let v = json_of("f09-version-2.json");
    assert!(v.get("report_date").is_none());
    assert!(v["sections"].is_object());
    let d = day("f09-version-2.json");
    assert_eq!(d.outcome, StandupOutcome::NewerVersion);
    assert!(d.malformed_code.is_none());
    let d = day("f09-version-2-valid.json");
    assert_eq!(d.outcome, StandupOutcome::NewerVersion);
}

#[test]
fn a_pr_number_above_the_bound_or_zero_is_dropped_and_the_item_stays() {
    let d = day("f12b-pr-number-bound.json");
    assert_eq!(d.outcome, StandupOutcome::Ok, "{:?}", d.malformed_code);
    let numbers: Vec<u64> = item(&d, "pr-1").prs.iter().map(|p| p.number).collect();
    assert_eq!(numbers, vec![99_999_999, 1]);

    let mut v = json_of("f12b-pr-number-bound.json");
    v["sections"][0]["sections"][0]["items"][0]["prs"] = json!([
        {"repo": "a/b", "number": 0},
        {"repo": "a/b", "number": 100_000_000u64},
        {"repo": "a/b", "number": 99_999_999u64},
    ]);
    let d = parse_value("2026-12-02", &v);
    let numbers: Vec<u64> = item(&d, "pr-1").prs.iter().map(|p| p.number).collect();
    assert_eq!(numbers, vec![99_999_999]);
}

#[test]
fn unknown_labels_flags_and_fields_at_version_one_are_ignored() {
    let d = day("f09-v1-unknowns.json");
    assert_eq!(d.outcome, StandupOutcome::Ok);
    let i = item(&d, "u-1");
    assert_eq!(
        i.flags,
        vec!["needs_ticket".to_string()],
        "the unknown flag is dropped"
    );
    assert_eq!(i.details.len(), 1);
    assert_eq!(i.details[0].label, None, "the unknown label is dropped");
    assert_eq!(i.details[0].text, "An unknown label renders as plain text.");
    let wire = serde_json::to_string(&d).unwrap();
    assert!(
        !wire.contains("mystery_field") && !wire.contains("sparkly") && !wire.contains("vibes")
    );
}

/// Valid report JSON padded (with an ignored unknown field) to exactly `len` bytes.
fn padded_to(len: usize) -> Vec<u8> {
    let mut v = base();
    v["pad"] = json!("");
    let empty = serde_json::to_vec(&v).unwrap().len();
    assert!(len > empty);
    v["pad"] = json!("p".repeat(len - empty));
    let bytes = serde_json::to_vec(&v).unwrap();
    assert_eq!(bytes.len(), len);
    bytes
}

#[test]
fn a_file_just_over_512_kib_is_too_large_and_one_at_the_limit_is_read() {
    let over = parse(
        NaiveDate::from_ymd_opt(2026, 12, 2).unwrap(),
        &padded_to(MAX_FILE_BYTES + 1),
        &ctx(Some(JIRA)),
    );
    assert_eq!(over.outcome, StandupOutcome::TooLarge);
    assert!(over.report.is_none());

    let at = parse(
        NaiveDate::from_ymd_opt(2026, 12, 2).unwrap(),
        &padded_to(MAX_FILE_BYTES),
        &ctx(Some(JIRA)),
    );
    assert_eq!(at.outcome, StandupOutcome::Ok, "{:?}", at.malformed_code);
}

#[test]
fn more_than_200_items_or_80_sections_is_too_large_and_exactly_200_is_fine() {
    for file in ["f10-201-items.json", "f10-81-sections.json"] {
        let d = day(file);
        assert_eq!(d.outcome, StandupOutcome::TooLarge, "{file}");
        assert!(d.report.is_none(), "{file}");
    }
    let d = day("f10-at-limits.json");
    assert_eq!(d.outcome, StandupOutcome::Ok);
    assert_eq!(item_count(&d), Some(200));
}

// ── SD-10: links ──────────────────────────────────────────────────────────────

#[test]
fn tickets_link_to_the_configured_jira_host_and_prs_to_github() {
    let d = day("f01-teri-structure.json");
    let i = item(&d, "rm-1221");
    assert_eq!(i.ticket.as_deref(), Some("RM-1221"));
    assert_eq!(
        i.ticket_url.as_deref(),
        Some("https://example.atlassian.net/browse/RM-1221")
    );
    let related: Vec<(&str, Option<&str>)> = i
        .related
        .iter()
        .map(|r| (r.key.as_str(), r.url.as_deref()))
        .collect();
    assert_eq!(
        related,
        vec![
            (
                "RM-1190",
                Some("https://example.atlassian.net/browse/RM-1190")
            ),
            (
                "CORE-88",
                Some("https://example.atlassian.net/browse/CORE-88")
            ),
        ]
    );
    assert_eq!(
        item(&d, "core-88").ticket_url.as_deref(),
        Some("https://example.atlassian.net/browse/CORE-88")
    );
    assert_eq!(i.prs[0].repo, "Carefeed/referral-monitor");
    assert_eq!(i.prs[0].number, 911);
    assert_eq!(
        i.prs[0].url,
        "https://github.com/Carefeed/referral-monitor/pull/911"
    );
    assert_eq!(
        item(&d, "p-1").prs[0].url,
        "https://github.com/thehammer/nostromo/pull/620"
    );
}

#[test]
fn without_a_jira_host_tickets_have_no_link_but_pull_requests_still_do() {
    let d = day_without_jira("f01-teri-structure.json");
    let i = item(&d, "rm-1221");
    assert_eq!(i.ticket.as_deref(), Some("RM-1221"));
    assert_eq!(i.ticket_url, None);
    assert!(i.related.iter().all(|r| r.url.is_none()) && !i.related.is_empty());
    assert_eq!(i.ticket_line.as_deref(), Some("RM-1221 · Done"));
    assert_eq!(
        i.prs[0].url,
        "https://github.com/Carefeed/referral-monitor/pull/911"
    );
    for i in all_items(&d) {
        assert_eq!(i.ticket_url, None, "{}", i.id);
    }
}

#[test]
fn invalid_ticket_keys_repos_and_numbers_are_dropped_and_the_items_stay() {
    let d = day("f12-invalid-structured.json");
    assert_eq!(d.outcome, StandupOutcome::Ok, "{:?}", d.malformed_code);
    assert_eq!(item_count(&d), Some(3));

    let v1 = item(&d, "v-1");
    assert_eq!(v1.ticket, None);
    assert_eq!(v1.ticket_url, None);
    assert_eq!(v1.headline, "Synthetic: bad ticket key.");

    let v2 = item(&d, "v-2");
    assert_eq!(v2.ticket.as_deref(), Some("RM-1221"));
    assert_eq!(
        v2.related
            .iter()
            .map(|r| r.key.as_str())
            .collect::<Vec<_>>(),
        vec!["RM-1190"]
    );

    let v3 = item(&d, "v-3");
    assert_eq!(v3.prs.len(), 1, "{:?}", v3.prs);
    assert_eq!(v3.prs[0].repo, "Carefeed/referral-monitor");
    assert_eq!(v3.prs[0].number, 7);
    assert_eq!(
        v3.prs[0].url,
        "https://github.com/Carefeed/referral-monitor/pull/7"
    );

    // Only RM-1221, RM-1190 and Carefeed/referral-monitor#7 survive.
    let mut keys: Vec<String> = Vec::new();
    for i in all_items(&d) {
        keys.extend(i.ticket.clone());
        keys.extend(i.related.iter().map(|r| r.key.clone()));
    }
    keys.sort();
    assert_eq!(keys, vec!["RM-1190", "RM-1221"]);
    let prs: usize = all_items(&d).iter().map(|i| i.prs.len()).sum();
    assert_eq!(prs, 1);
}

#[test]
fn no_url_in_a_text_field_becomes_a_link() {
    // f13 carries URLs in its titles, summaries, headlines and details, and has
    // no ticket or PR: the serialised day must hold no link of any kind.
    let d = day("f13-plain-text.json");
    let wire = serde_json::to_value(&d).unwrap();
    for key in ["url", "ticket_url"] {
        let mut found = Vec::new();
        values_under(&wire, key, &mut found);
        assert!(found.is_empty(), "{key}: {found:?}");
    }
}

#[test]
fn every_link_in_a_day_is_one_the_daemon_built() {
    let mut v = base();
    v["sections"][0]["sections"][0]["items"][0] = json!({
        "id": "mix", "headline": "see https://evil.example/phish and http://evil.example/x",
        "ticket": "RM-1", "status": "https://evil.example/status",
        "prs": [{"repo": "Carefeed/portal", "number": 5}],
        "details": ["https://evil.example/detail", {"text": "https://evil.example/d2"}]
    });
    v["sections"][0]["summary"] = json!("https://evil.example/summary");
    let d = parse_value("2026-12-02", &v);
    assert_eq!(d.outcome, StandupOutcome::Ok, "{:?}", d.malformed_code);
    let wire = serde_json::to_value(&d).unwrap();
    let mut links = Vec::new();
    values_under(&wire, "url", &mut links);
    values_under(&wire, "ticket_url", &mut links);
    assert!(links.len() >= 2, "{links:?}");
    for l in &links {
        let l = l.as_str().unwrap();
        assert!(
            l.starts_with("https://example.atlassian.net/browse/")
                || l.starts_with("https://github.com/"),
            "a link the daemon did not build: {l}"
        );
    }
    let mix = item(&d, "mix");
    assert_eq!(
        mix.ticket_url.as_deref(),
        Some("https://example.atlassian.net/browse/RM-1")
    );
    assert_eq!(mix.prs[0].url, "https://github.com/Carefeed/portal/pull/5");
    assert!(!serde_json::to_string(&wire)
        .unwrap()
        .contains("\"url\":\"https://evil"));
}

// ── SD-11: text is plain ──────────────────────────────────────────────────────

/// Whitespace runs collapsed, so the test is about "became spaces", not how many.
fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[test]
fn markup_and_urls_are_carried_byte_for_byte_as_typed() {
    let d = day("f13-plain-text.json");
    let i = item(&d, "t-1");
    assert_eq!(
        i.headline,
        "Headline **bold** <b>tag</b> [x](https://example.com) https://example.com/raw second"
    );
    let plain = &i.details[1];
    assert_eq!(plain.text, "Plain string with <i>tags</i>");
    let s = section(&d, "Plain **bold** title second line");
    assert_eq!(
        squash(s.summary.as_deref().unwrap()),
        "Summary with <b>tags</b> and [x](https://example.com) and a line break"
    );
}

#[test]
fn control_and_bidirectional_characters_are_removed_everywhere() {
    let d = day("f13-plain-text.json");
    let strings = all_strings(&d);
    assert!(!strings.is_empty());
    for s in &strings {
        for bad in ['\u{202E}', '\u{200B}', '\u{2066}', '\u{0007}', '\r'] {
            assert!(!s.contains(bad), "U+{:04X} survived in {s:?}", bad as u32);
        }
    }
    // The wire form (what the Mac decodes) holds none either.
    let wire = serde_json::to_string(&d).unwrap();
    for bad in ["\\u0007", "\u{202E}", "\u{200B}", "\u{2066}"] {
        assert!(!wire.contains(bad), "{bad:?} in {wire}");
    }
}

#[test]
fn line_breaks_in_titles_headlines_and_summaries_become_spaces_but_details_keep_them() {
    let d = day("f13-plain-text.json");
    let s = section(&d, "Plain **bold** title second line");
    assert!(!s.title.contains('\n') && !s.title.contains('\r'));
    assert!(s.title.contains("title second"), "{:?}", s.title);
    let summary = s.summary.as_deref().unwrap();
    assert!(
        !summary.contains('\n') && !summary.contains('\r'),
        "{summary:?}"
    );
    let i = item(&d, "t-1");
    assert!(!i.headline.contains('\n'));
    assert!(i.headline.ends_with(" second"), "{:?}", i.headline);
    assert_eq!(
        i.details[0].text,
        "Detail **bold**\nline two with a bare URL https://example.com/x"
    );
    assert_eq!(i.details[0].label.as_deref(), Some("note"));
}

#[test]
fn line_breaks_in_reason_text_become_spaces() {
    let mut v = json_of("f06-failed-calendar.json");
    v["reason_text"] = json!("first\nsecond");
    let d = parse_value("2026-12-02", &v);
    assert_eq!(report(&d).reason_text.as_deref(), Some("first second"));
}

// ── what the daemon is told about the md file ─────────────────────────────────

#[test]
fn the_md_companion_is_noted_with_its_path_and_never_parsed() {
    let with_md = ParseCtx {
        jira_host: None,
        has_md: true,
        md_path: Some("/home/example/.claude/standup-reports/2026-12-02.md".into()),
    };
    let d = parse(
        NaiveDate::from_ymd_opt(2026, 12, 2).unwrap(),
        &bytes_of("f01-teri-structure.json"),
        &with_md,
    );
    assert!(d.has_md);
    assert_eq!(
        d.md_path.as_deref(),
        Some("/home/example/.claude/standup-reports/2026-12-02.md")
    );
    let plain = day("f01-teri-structure.json");
    assert!(!plain.has_md);
    assert_eq!(plain.md_path, None);
}

#[test]
fn a_rewrite_changes_the_digest_and_identical_bytes_keep_it() {
    let a = day("f19-replace-a.json");
    let b = day("f19-replace-b.json");
    assert_ne!(a.digest, b.digest);
    assert_eq!(a.digest, day("f19-replace-a.json").digest);
    assert!(!a.digest.is_empty());
}
