//! Proves the rules the macOS code-identity tests follow on a host that does,
//! and on a host that does not, enforce the hardened runtime
//! (`tests/support/runtime_enforcement.rs`).
//!
//! The host kind is a parameter of that helper, so these tests run on every
//! platform: they show what `tests/peer_code_identity_macos.rs` will accept on
//! each kind of host (never an acceptance where the runtime is not enforced;
//! exactly the expected identity where it is), that a demand for an enforcing
//! host fails loudly on one that is not, and that a mistyped demand is not
//! taken for no demand. They do not read the real environment variable.

use std::any::Any;
use std::ffi::OsStr;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Mutex};

use nostromo::ipc::peer_verify::{CodeIdentity, UnverifiedReason};

#[path = "support/runtime_enforcement.rs"]
mod runtime_enforcement;

use runtime_enforcement::{
    demand_failure, demanded_by, expected_on, not_exercised_line, CodeCheck, Exercised, Host,
    DEMAND_VAR,
};

fn pinned() -> CodeIdentity {
    CodeIdentity::Pinned {
        identifier: "com.example.app".to_string(),
    }
}

fn unverified(reason: UnverifiedReason) -> CodeIdentity {
    CodeIdentity::Unverified { reason }
}

/// The reasons the verifier decides before it checks the runtime.
const DECIDED_BEFORE_THE_RUNTIME_CHECK: [UnverifiedReason; 4] = [
    UnverifiedReason::RequirementFailed,
    UnverifiedReason::NoRuntime,
    UnverifiedReason::GetTaskAllow,
    UnverifiedReason::NoSuchCode,
];

fn enforcing(test: &'static str) -> CodeCheck {
    CodeCheck::begin(test, Host::EnforcesRuntime, false).reporting_to(Box::new(|_| {}))
}

fn not_enforcing(test: &'static str) -> CodeCheck {
    CodeCheck::begin(test, Host::DoesNotEnforceRuntime, false).reporting_to(Box::new(|_| {}))
}

fn panics<R>(f: impl FnOnce() -> R) -> bool {
    catch_unwind(AssertUnwindSafe(f)).is_err()
}

fn panic_message(payload: Box<dyn Any + Send>) -> String {
    match payload.downcast::<String>() {
        Ok(s) => *s,
        Err(payload) => match payload.downcast::<&'static str>() {
            Ok(s) => (*s).to_string(),
            Err(_) => "<non-string panic payload>".to_string(),
        },
    }
}

// ---- A host that enforces the runtime: exactly the expectation ----

#[test]
fn enforcing_host_accepts_pinned_when_pinned_is_expected_and_exercises_it() {
    let check = enforcing("t");
    assert_eq!(check.code(&pinned(), pinned(), "pinned"), Exercised::Yes);
}

#[test]
fn enforcing_host_rejects_runtime_not_enforced_when_pinned_is_expected() {
    let check = enforcing("t");
    let actual = unverified(UnverifiedReason::RuntimeNotEnforced);
    assert!(panics(|| check.code(&actual, pinned(), "pinned")));
}

#[test]
fn enforcing_host_rejects_a_different_pinned_identifier() {
    let check = enforcing("t");
    let actual = CodeIdentity::Pinned {
        identifier: "com.example.other".to_string(),
    };
    assert!(panics(|| check.code(&actual, pinned(), "pinned")));
}

#[test]
fn enforcing_host_accepts_wrong_path_when_wrong_path_is_expected_and_exercises_it() {
    let check = enforcing("t");
    let wrong_path = unverified(UnverifiedReason::WrongPath);
    assert_eq!(
        check.code(&wrong_path, wrong_path.clone(), "wrong path"),
        Exercised::Yes
    );
}

#[test]
fn enforcing_host_rejects_pinned_when_wrong_path_is_expected() {
    let check = enforcing("t");
    assert!(panics(|| check.code(
        &pinned(),
        unverified(UnverifiedReason::WrongPath),
        "wrong path"
    )));
}

#[test]
fn enforcing_host_expects_exactly_the_given_identity() {
    let check = enforcing("t");
    assert_eq!(check.expected_here(pinned()), pinned());
    for reason in [
        UnverifiedReason::WrongPath,
        UnverifiedReason::RuntimeNotEnforced,
    ]
    .into_iter()
    .chain(DECIDED_BEFORE_THE_RUNTIME_CHECK)
    {
        assert_eq!(
            check.expected_here(unverified(reason)),
            unverified(reason),
            "{reason:?}"
        );
    }
}

#[test]
fn enforcing_host_reports_its_kind() {
    assert_eq!(enforcing("t").host(), Host::EnforcesRuntime);
}

// ---- A host that does not enforce the runtime, no demand ----

#[test]
fn non_enforcing_host_expects_runtime_not_enforced_in_place_of_pinned() {
    let check = not_enforcing("t");
    assert_eq!(
        check.expected_here(pinned()),
        unverified(UnverifiedReason::RuntimeNotEnforced)
    );
}

#[test]
fn non_enforcing_host_expects_runtime_not_enforced_in_place_of_wrong_path() {
    let check = not_enforcing("t");
    assert_eq!(
        check.expected_here(unverified(UnverifiedReason::WrongPath)),
        unverified(UnverifiedReason::RuntimeNotEnforced)
    );
}

#[test]
fn non_enforcing_host_accepts_the_early_refusal_where_pinned_is_expected_and_says_it_did_not_exercise_it(
) {
    let check = not_enforcing("t");
    let actual = unverified(UnverifiedReason::RuntimeNotEnforced);
    assert_eq!(check.code(&actual, pinned(), "pinned"), Exercised::No);
}

#[test]
fn non_enforcing_host_accepts_the_early_refusal_where_wrong_path_is_expected_and_says_it_did_not_exercise_it(
) {
    let check = not_enforcing("t");
    let actual = unverified(UnverifiedReason::RuntimeNotEnforced);
    assert_eq!(
        check.code(
            &actual,
            unverified(UnverifiedReason::WrongPath),
            "wrong path"
        ),
        Exercised::No
    );
}

#[test]
fn non_enforcing_host_never_accepts_pinned_even_where_pinned_is_expected() {
    let check = not_enforcing("t");
    assert!(panics(|| check.code(&pinned(), pinned(), "pinned")));
}

#[test]
fn non_enforcing_host_never_accepts_pinned_where_wrong_path_is_expected() {
    let check = not_enforcing("t");
    assert!(panics(|| check.code(
        &pinned(),
        unverified(UnverifiedReason::WrongPath),
        "wrong path"
    )));
}

#[test]
fn non_enforcing_host_does_not_accept_wrong_path_where_the_early_refusal_is_required() {
    let check = not_enforcing("t");
    let wrong_path = unverified(UnverifiedReason::WrongPath);
    assert!(panics(|| check.code(&wrong_path, pinned(), "pinned")));
    assert!(panics(|| check.code(
        &wrong_path,
        wrong_path.clone(),
        "wrong path"
    )));
}

#[test]
fn non_enforcing_host_asserts_a_reason_decided_before_the_runtime_check_unchanged() {
    let check = not_enforcing("t");
    for reason in DECIDED_BEFORE_THE_RUNTIME_CHECK {
        let expected = unverified(reason);
        assert_eq!(
            check.expected_here(expected.clone()),
            expected,
            "{reason:?}"
        );
        assert_eq!(
            check.code(&expected, expected.clone(), "early reason"),
            Exercised::Yes,
            "{reason:?}"
        );
    }
}

#[test]
fn non_enforcing_host_rejects_the_early_refusal_where_an_earlier_reason_is_expected() {
    let check = not_enforcing("t");
    let refusal = unverified(UnverifiedReason::RuntimeNotEnforced);
    for reason in DECIDED_BEFORE_THE_RUNTIME_CHECK {
        assert!(
            panics(|| check.code(&refusal, unverified(reason), "early reason")),
            "{reason:?}"
        );
    }
}

#[test]
fn non_enforcing_host_rejects_a_different_reason_where_an_earlier_reason_is_expected() {
    let check = not_enforcing("t");
    let actual = unverified(UnverifiedReason::NoRuntime);
    assert!(panics(|| check.code(
        &actual,
        unverified(UnverifiedReason::GetTaskAllow),
        "early reason"
    )));
}

#[test]
fn non_enforcing_host_reports_its_kind() {
    assert_eq!(not_enforcing("t").host(), Host::DoesNotEnforceRuntime);
}

// ---- The rule itself, across both hosts ----

#[test]
fn expectation_is_the_early_refusal_for_pinned_and_wrong_path_only_on_a_host_that_does_not_enforce()
{
    let refusal = unverified(UnverifiedReason::RuntimeNotEnforced);
    let wrong_path = unverified(UnverifiedReason::WrongPath);

    // Decided after the runtime check: unreachable where it is not enforced.
    assert_eq!(expected_on(Host::DoesNotEnforceRuntime, pinned()), refusal);
    assert_eq!(
        expected_on(Host::DoesNotEnforceRuntime, wrong_path.clone()),
        refusal
    );
    assert_eq!(expected_on(Host::EnforcesRuntime, pinned()), pinned());
    assert_eq!(
        expected_on(Host::EnforcesRuntime, wrong_path.clone()),
        wrong_path
    );

    // Decided before it (or the refusal itself): the same on both.
    for reason in DECIDED_BEFORE_THE_RUNTIME_CHECK
        .into_iter()
        .chain([UnverifiedReason::RuntimeNotEnforced])
    {
        for host in [Host::EnforcesRuntime, Host::DoesNotEnforceRuntime] {
            assert_eq!(
                expected_on(host, unverified(reason)),
                unverified(reason),
                "{reason:?} on {host:?}"
            );
        }
    }
}

// ---- Demand mode ----

#[test]
fn demanding_an_enforcing_host_fails_at_the_start_on_a_host_that_does_not_enforce() {
    let payload = catch_unwind(|| {
        CodeCheck::begin("some_test", Host::DoesNotEnforceRuntime, true);
    })
    .expect_err("begin must panic");
    let message = panic_message(payload);
    assert_eq!(message, demand_failure("some_test"));
    assert!(
        message.contains("NOSTROMO_REQUIRE_RUNTIME_ENFORCED"),
        "{message}"
    );
    assert!(message.contains("some_test"), "{message}");
}

#[test]
fn demand_variable_is_named_in_the_demand_failure() {
    assert_eq!(DEMAND_VAR, "NOSTROMO_REQUIRE_RUNTIME_ENFORCED");
    assert!(demand_failure("t").contains(DEMAND_VAR));
}

#[test]
fn demanding_an_enforcing_host_starts_on_one_that_enforces_and_asserts_as_usual() {
    let check = CodeCheck::begin("t", Host::EnforcesRuntime, true);
    assert_eq!(check.code(&pinned(), pinned(), "pinned"), Exercised::Yes);
    let refusal = unverified(UnverifiedReason::RuntimeNotEnforced);
    assert!(panics(|| check.code(&refusal, pinned(), "pinned")));
}

#[test]
fn no_demand_starts_on_either_kind_of_host() {
    CodeCheck::begin("t", Host::EnforcesRuntime, false);
    CodeCheck::begin("t", Host::DoesNotEnforceRuntime, false);
}

// ---- Reading the demand ----

#[test]
fn demand_is_off_when_the_variable_is_unset() {
    assert!(!demanded_by(None));
}

#[test]
fn demand_is_off_when_the_variable_is_empty() {
    assert!(!demanded_by(Some(OsStr::new(""))));
}

#[test]
fn demand_is_off_when_the_variable_is_zero() {
    assert!(!demanded_by(Some(OsStr::new("0"))));
}

#[test]
fn demand_is_on_when_the_variable_is_one() {
    assert!(demanded_by(Some(OsStr::new("1"))));
}

#[test]
fn a_mistyped_demand_fails_instead_of_becoming_no_demand() {
    for value in ["yes", "true", "2", "on", " 1"] {
        assert!(
            panics(|| demanded_by(Some(OsStr::new(value)))),
            "{value:?} must not be read as a demand setting"
        );
    }
}

#[test]
fn a_mistyped_demand_names_the_variable_in_the_failure() {
    let payload = catch_unwind(|| demanded_by(Some(OsStr::new("yes")))).expect_err("must panic");
    assert!(panic_message(payload).contains(DEMAND_VAR));
}

// ---- The report ----

#[test]
fn not_exercised_line_says_the_real_property_was_not_exercised() {
    assert_eq!(
        not_exercised_line("t"),
        "NOT EXERCISED on this host (hardened runtime not enforced): t"
    );
}

// ---- The report is printed (to the sink, never to stderr, in these tests) ----

fn capturing(host: Host) -> (CodeCheck, Arc<Mutex<Vec<String>>>) {
    let lines = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&lines);
    let check = CodeCheck::begin("t", host, false).reporting_to(Box::new(move |line| {
        sink.lock().unwrap().push(line.to_string())
    }));
    (check, lines)
}

#[test]
fn asserting_the_early_refusal_on_a_non_enforcing_host_emits_exactly_one_line() {
    let (check, lines) = capturing(Host::DoesNotEnforceRuntime);
    let refusal = unverified(UnverifiedReason::RuntimeNotEnforced);
    check.code(&refusal, pinned(), "pinned");
    check.code(&refusal, pinned(), "pinned again");
    assert_eq!(
        *lines.lock().unwrap(),
        ["NOT EXERCISED on this host (hardened runtime not enforced): t"]
    );
}

#[test]
fn nothing_is_emitted_where_the_real_property_is_exercised() {
    let (check, lines) = capturing(Host::EnforcesRuntime);
    check.code(&pinned(), pinned(), "pinned");
    assert!(lines.lock().unwrap().is_empty());

    let (check, lines) = capturing(Host::DoesNotEnforceRuntime);
    let early = unverified(UnverifiedReason::NoRuntime);
    check.code(&early, early.clone(), "early reason");
    assert!(lines.lock().unwrap().is_empty());
}
