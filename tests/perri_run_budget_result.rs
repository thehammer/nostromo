//! A session that hit its spend cap says so in its `result` line
//! (`subtype: error_max_budget_usd`). The stream parser reports it as such, so
//! the Perri run can tell "ran out of budget" from any other error turn.

use nostromo::ipc::stream_json::{parse_line, ParsedLine, ResultSummary};

#[track_caller]
fn summary_of(line: &str) -> ResultSummary {
    match parse_line(line) {
        Some(ParsedLine::Result(summary)) => summary,
        other => panic!("not a result summary: {other:?}"),
    }
}

#[test]
fn a_result_that_ended_at_the_spend_cap_is_marked_budget_exhausted() {
    let summary = summary_of(
        r#"{"type":"result","subtype":"error_max_budget_usd","is_error":true,"duration_ms":1,"total_cost_usd":4.2}"#,
    );
    assert!(summary.budget_exhausted);
    assert!(summary.is_error, "it is still an error turn");
    assert_eq!(summary.cost_usd, 4.2);
}

#[test]
fn a_successful_result_is_not_budget_exhausted() {
    let summary = summary_of(
        r#"{"type":"result","subtype":"success","is_error":false,"duration_ms":1,"total_cost_usd":0.5}"#,
    );
    assert!(!summary.budget_exhausted);
}

#[test]
fn any_other_error_result_is_not_budget_exhausted() {
    for subtype in ["error_during_execution", "error_max_turns"] {
        let summary = summary_of(&format!(
            r#"{{"type":"result","subtype":"{subtype}","is_error":true,"duration_ms":1,"total_cost_usd":4.2}}"#
        ));
        assert!(!summary.budget_exhausted, "{subtype}");
    }
}
