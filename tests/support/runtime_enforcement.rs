//! The two modes of the code-identity tests (`tests/peer_code_identity_macos.rs`;
//! `#[path]` include, like the other `tests/support` files).
//!
//! The verifier refuses every peer whose hardened runtime the kernel does not
//! enforce (`RuntimeNotEnforced`: System Integrity Protection disabled, as on
//! GitHub's hosted macOS runners). That refusal comes after the requirement and
//! the other status checks but BEFORE the result is `Pinned` and before the
//! installed-path binding (`WrongPath`). So on such a host a test that expects
//! `Pinned` or `WrongPath` cannot reach the property it is about. There is no
//! seam that lets it: nothing in the product weakens the runtime check, not
//! even for tests.
//!
//! What a test asserts instead, through [`CodeCheck`] (the one place this rule
//! lives):
//!
//! * On a host that enforces the runtime: exactly the expected identity.
//! * On a host that does not: for an expectation decided after the runtime
//!   check (`Pinned`, `WrongPath`), exactly the early refusal
//!   `Unverified { reason: RuntimeNotEnforced }` (an early refusal is still a
//!   refusal: never an acceptance), and one line on stderr saying the real
//!   property was NOT EXERCISED (written past the harness's output capture,
//!   so it shows for a passing test too). An expectation decided before the runtime
//!   check is asserted unchanged: it is true on both kinds of host.
//! * With `NOSTROMO_REQUIRE_RUNTIME_ENFORCED=1` (`make test-code-identity`, the
//!   real verification on the operator's Mac), a host that does not enforce
//!   the runtime fails every test at [`CodeCheck::begin`], with one message.
//!
//! Which kind of host this is comes from the product's own condition
//! (`peer_verify::runtime_enforced`), probed once per test binary by the test
//! file; this module takes it as a parameter, so its rules are unit-tested on
//! any platform (`tests/code_identity_host_modes.rs`).

#![allow(dead_code)]

use std::ffi::OsStr;
use std::sync::atomic::{AtomicBool, Ordering};

use nostromo::ipc::peer_verify::{CodeIdentity, UnverifiedReason};

/// Set to `1` to demand a host that enforces the hardened runtime.
pub const DEMAND_VAR: &str = "NOSTROMO_REQUIRE_RUNTIME_ENFORCED";

/// Does the kernel enforce the hardened runtime on this host?
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Host {
    EnforcesRuntime,
    DoesNotEnforceRuntime,
}

/// Whether an assertion exercised the property it is about on this host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exercised {
    Yes,
    /// Only the early refusal was asserted.
    No,
}

/// Is an enforcing host demanded, given the value of [`DEMAND_VAR`]? Unset,
/// empty or `0`: no. `1`: yes. Anything else fails: a mistyped demand must not
/// quietly become no demand.
pub fn demanded_by(value: Option<&OsStr>) -> bool {
    match value.map(|v| v.to_str()) {
        None => false,
        Some(Some("" | "0")) => false,
        Some(Some("1")) => true,
        Some(other) => {
            panic!("{DEMAND_VAR} must be 1 (demand an enforcing host) or unset; it is {other:?}")
        }
    }
}

/// [`demanded_by`] this process's environment.
pub fn demanded() -> bool {
    demanded_by(std::env::var_os(DEMAND_VAR).as_deref())
}

/// The line a test prints when it asserted the early refusal only.
pub fn not_exercised_line(test: &str) -> String {
    format!("NOT EXERCISED on this host (hardened runtime not enforced): {test}")
}

/// Writes `line` to the process's stderr, past the test harness's output
/// capture (which takes only the `print!` family), so a passing test's report
/// still shows in a CI log. One write, so parallel tests' lines don't mix.
pub fn say(line: &str) {
    use std::io::Write;
    let _ = std::io::stderr().write_all(format!("{line}\n").as_bytes());
}

/// The message every test fails with in demand mode on a host that does not
/// enforce the runtime.
pub fn demand_failure(test: &str) -> String {
    format!(
        "this host does not enforce the hardened runtime (System Integrity Protection disabled?), \
         and {DEMAND_VAR}=1 demands one that does: {test} cannot exercise the code-identity check here. \
         Run `make test-code-identity` on a Mac with SIP enabled."
    )
}

/// The early refusal every peer gets on a host that does not enforce the runtime.
pub fn runtime_not_enforced() -> CodeIdentity {
    CodeIdentity::Unverified {
        reason: UnverifiedReason::RuntimeNotEnforced,
    }
}

/// Is `identity` decided after the runtime check, so that a host that does not
/// enforce the runtime never reaches it? Every reason is listed: a new one must
/// be placed on one side or the other.
fn decided_after_the_runtime_check(identity: &CodeIdentity) -> bool {
    match identity {
        CodeIdentity::Pinned { .. } => true,
        CodeIdentity::Unverified { reason } => match reason {
            // The installed-path binding runs on pinned code only.
            UnverifiedReason::WrongPath => true,
            UnverifiedReason::NotChecked
            | UnverifiedReason::NoPin
            | UnverifiedReason::BadPin
            | UnverifiedReason::NoToken
            | UnverifiedReason::NoSuchCode
            | UnverifiedReason::RequirementFailed
            | UnverifiedReason::NoRuntime
            | UnverifiedReason::GetTaskAllow
            | UnverifiedReason::Debugged
            | UnverifiedReason::NotValid
            | UnverifiedReason::Unsupported
            // Decided from the anchor, before any code is looked at.
            | UnverifiedReason::NoTeamId
            | UnverifiedReason::BadTeamId
            | UnverifiedReason::RuntimeNotEnforced => false,
        },
    }
}

/// What the verifier must say on `host` for a case whose answer on a host that
/// enforces the runtime is `on_an_enforcing_host`: the rule, without reporting.
pub fn expected_on(host: Host, on_an_enforcing_host: CodeIdentity) -> CodeIdentity {
    if host == Host::DoesNotEnforceRuntime && decided_after_the_runtime_check(&on_an_enforcing_host)
    {
        runtime_not_enforced()
    } else {
        on_an_enforcing_host
    }
}

/// Where a NOT EXERCISED line goes: [`say`] for the real tests; a capture in
/// the helper's own unit tests, which must print nothing.
pub type Sink = Box<dyn Fn(&str) + Send + Sync>;

/// One test's view of the host: what to expect from the verifier here, and
/// the NOT EXERCISED report (once per test).
pub struct CodeCheck {
    test: &'static str,
    host: Host,
    reported: AtomicBool,
    sink: Sink,
}

impl CodeCheck {
    /// Starts `test` on `host`. With `demand`, a host that does not enforce
    /// the runtime fails here, before anything else.
    pub fn begin(test: &'static str, host: Host, demand: bool) -> Self {
        if demand && host == Host::DoesNotEnforceRuntime {
            panic!("{}", demand_failure(test));
        }
        CodeCheck {
            test,
            host,
            reported: AtomicBool::new(false),
            sink: Box::new(say),
        }
    }

    /// Sends the NOT EXERCISED line to `sink` instead of stderr.
    pub fn reporting_to(mut self, sink: Sink) -> Self {
        self.sink = sink;
        self
    }

    pub fn host(&self) -> Host {
        self.host
    }

    /// What the verifier must say on this host, for a case whose answer on a
    /// host that enforces the runtime is `on_an_enforcing_host`. When that
    /// answer is out of reach here, says so on stderr (once per test).
    pub fn expected_here(&self, on_an_enforcing_host: CodeIdentity) -> CodeIdentity {
        let expected = expected_on(self.host, on_an_enforcing_host.clone());
        if expected != on_an_enforcing_host && !self.reported.swap(true, Ordering::SeqCst) {
            (self.sink)(&not_exercised_line(self.test));
        }
        expected
    }

    /// Asserts that `actual` is what the verifier must say on this host (see
    /// [`CodeCheck::expected_here`]); `what` names the assertion. `No` when
    /// only the early refusal could be asserted.
    pub fn code(
        &self,
        actual: &CodeIdentity,
        on_an_enforcing_host: CodeIdentity,
        what: &str,
    ) -> Exercised {
        let expected = self.expected_here(on_an_enforcing_host.clone());
        assert_eq!(
            *actual, expected,
            "{}: {what} (host: {:?})",
            self.test, self.host
        );
        if expected == on_an_enforcing_host {
            Exercised::Yes
        } else {
            Exercised::No
        }
    }
}
