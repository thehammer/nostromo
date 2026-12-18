//! Environment access, the policy side (G2): the root-owned policy file and its
//! loader, where the daemon looks for it, which launcher may ask for a tunnel,
//! the `nostromo policy` / `nostromo tunnel` command line, and what the agent
//! guard says about the commands around all of it.
//!
//! Everything is placeholders (`example-staging`, `000000000000`,
//! `i-00000000000000000`, `db.example.internal`) and nothing calls AWS. The
//! tests may run as root (the sandbox) or as a normal user: they never assume
//! the uid, they give the loader the uid the files really have (the
//! expected-uid seam) and make the wrong one by adding 1.
//!
//! The tunnel flow itself (approval, spawn, TTL, limits, audit, wire) is in
//! `tests/env_access_tunnels.rs`.
#![cfg(unix)]

use std::ffi::CString;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nostromo::approvals::audit::Entry;
use nostromo::approvals::guard::{
    evaluate, GuardVerdict, HookPayload, PaneInfo, PaneProbe, ProbeError, TmuxSocket,
};
use nostromo::env_access::broker::AuditSink;
use nostromo::env_access::launcher::{self, LauncherRefusal};
use nostromo::env_access::policy::{
    self, InstanceFacts, PolicyLocation, PolicyState, RejectReason, WatcherMode,
};
use nostromo::env_access::{cli, Access, BrokerConfig, EnvAccessBroker, EnvClass, OpenRequest};
use nostromo::env_access::{TunnelRefusal, ENV_TUNNEL_CONFIRM};
use nostromo::ipc::peer::PeerTrust;
use nostromo::ipc::protocol::ServerMsg;
use nostromo::terminal::ecs::aws::AwsCliSource;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

fn uid() -> u32 {
    // SAFETY: getuid(2) has no preconditions and cannot fail.
    unsafe { libc::getuid() }
}

// ── policy text ──────────────────────────────────────────────────────────────

const LAUNCHER: &str = "/abs/path/to/launcher.sh";
/// A well-formed pin (64 lowercase hex).
const PIN: &str = "0000000000000000000000000000000000000000000000000000000000000000";

fn tunnel_toml(
    id: &str,
    class: &str,
    access: &str,
    read_only_db_user: bool,
    role: &str,
    ttl: Option<u64>,
) -> String {
    let ttl = ttl.map(|t| format!("ttl_secs = {t}\n")).unwrap_or_default();
    format!(
        r#"
[[tunnel]]
id = "{id}"
class = "{class}"
access = "{access}"
host_class = "portal database"
read_only_db_user = {read_only_db_user}
sso_start_url = "https://example.awsapps.com/start"
sso_region = "us-east-2"
sso_session = "example"
account_id = "000000000000"
role_name = "{role}"
region = "us-east-2"
target = "i-00000000000000000"
remote_host = "db.example.internal"
remote_port = 3306
{ttl}"#
    )
}

fn policy_toml(
    top: &str,
    tunnels: &[String],
    launcher_tunnels: &[&str],
    ports: (u32, u32),
) -> String {
    let list = launcher_tunnels
        .iter()
        .map(|t| format!("\"{t}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let launcher = if launcher_tunnels.is_empty() {
        String::new()
    } else {
        format!(
            "\n[[launcher]]\nname = \"staging-db\"\npath = \"{LAUNCHER}\"\nsha256 = \"{PIN}\"\ntunnels = [{list}]\n"
        )
    };
    format!(
        "version = 1\n{top}\n{}\n{launcher}\n[ports]\nfirst = {}\nlast = {}\n",
        tunnels.concat(),
        ports.0,
        ports.1
    )
}

const TOP: &str = "forbidden_roles = [\"example-admin-role\"]\nwatcher = \"enforce\"";

fn valid_policy() -> String {
    policy_toml(
        TOP,
        &[
            tunnel_toml(
                "staging-portal-read",
                "staging",
                "read",
                true,
                "example-readonly",
                None,
            ),
            tunnel_toml(
                "production-portal-read",
                "production",
                "read",
                true,
                "example-prod-readonly",
                None,
            ),
            tunnel_toml(
                "staging-portal-write",
                "staging",
                "write",
                false,
                "example-readonly",
                Some(1800),
            ),
        ],
        &[
            "staging-portal-read",
            "production-portal-read",
            "staging-portal-write",
        ],
        (21000, 21003),
    )
}

/// One staging tunnel with `role` and `ttl`, a launcher for it.
fn one_staging(role: &str, ttl: Option<u64>) -> String {
    policy_toml(
        TOP,
        &[tunnel_toml(
            "staging-portal-read",
            "staging",
            "read",
            true,
            role,
            ttl,
        )],
        &["staging-portal-read"],
        (21000, 21003),
    )
}

fn one_production(access: &str, read_only_db_user: bool, ttl: Option<u64>) -> String {
    policy_toml(
        TOP,
        &[tunnel_toml(
            "production-portal-read",
            "production",
            access,
            read_only_db_user,
            "example-prod-readonly",
            ttl,
        )],
        &["production-portal-read"],
        (21000, 21003),
    )
}

// ── files ────────────────────────────────────────────────────────────────────

fn chmod(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

/// `text` at `path`, mode 0644, owned by whoever runs the test.
fn write_policy_at(path: &Path, text: &[u8]) {
    std::fs::write(path, text).unwrap();
    chmod(path, 0o644);
}

fn loc(path: &Path) -> PolicyLocation {
    PolicyLocation {
        path: path.to_path_buf(),
        expected_uid: uid(),
    }
}

/// A fresh directory with a valid policy in it.
fn with_policy(text: &str) -> (tempfile::TempDir, PolicyLocation) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("environments.toml");
    write_policy_at(&path, text.as_bytes());
    let location = loc(&path);
    (dir, location)
}

fn load_text(text: &str) -> PolicyState {
    let (_dir, location) = with_policy(text);
    policy::load(&location)
}

fn rejected(state: &PolicyState) -> Option<RejectReason> {
    match state {
        PolicyState::Rejected(r) => Some(*r),
        _ => None,
    }
}

// ── G2-1: the loader ─────────────────────────────────────────────────────────

#[test]
fn a_well_formed_policy_in_a_trusted_place_loads_with_what_it_says() {
    let state = load_text(&valid_policy());
    let PolicyState::Loaded(p) = &state else {
        panic!("expected Loaded, got {state:?}");
    };
    assert_eq!(p.tunnels.len(), 3);
    assert_eq!(p.launchers.len(), 1);
    assert_eq!(p.launchers[0].name, "staging-db");
    assert_eq!((p.ports.first, p.ports.last), (21000, 21003));

    let read = p.tunnel("staging-portal-read").expect("entry");
    assert_eq!((read.class, read.access), (EnvClass::Staging, Access::Read));
    assert_eq!(
        read.ttl_secs(),
        3600,
        "a staging tunnel defaults to an hour"
    );
    assert!(
        !read.needs_prompt(),
        "staging read through a read-only user is auto-allowed"
    );

    let prod = p.tunnel("production-portal-read").expect("entry");
    assert_eq!(
        (prod.class, prod.access),
        (EnvClass::Production, Access::Read)
    );
    assert_eq!(
        prod.ttl_secs(),
        900,
        "a production tunnel defaults to 15 minutes"
    );
    assert!(
        prod.needs_prompt(),
        "production always needs a person's click"
    );

    let write = p.tunnel("staging-portal-write").expect("entry");
    assert_eq!(write.ttl_secs(), 1800, "an explicit ttl is kept");
    assert!(write.needs_prompt(), "staging write needs a click");

    assert!(p.tunnel("nope").is_none());
}

#[test]
fn a_policy_that_is_not_there_is_absent_not_rejected() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(
        policy::load(&loc(&dir.path().join("environments.toml"))),
        PolicyState::Absent
    );
    // Nor is a missing directory a rejection.
    assert_eq!(
        policy::load(&loc(&dir
            .path()
            .join("no-such-dir")
            .join("environments.toml"))),
        PolicyState::Absent
    );
    assert_eq!(PolicyState::Absent.code(), "absent");
}

type Setup = Box<dyn Fn(&Path) -> PolicyLocation>;

/// `f` as a [`Setup`] (the helper lets the closure's `&Path` be inferred).
fn boxed(f: impl Fn(&Path) -> PolicyLocation + 'static) -> Setup {
    Box::new(f)
}

/// One way to make the policy unacceptable, and the reason the loader gives.
/// Every `RejectReason` has at least one.
fn reject_scenarios() -> Vec<(&'static str, RejectReason, Setup)> {
    fn at(root: &Path, text: &str) -> PathBuf {
        let path = root.join("environments.toml");
        write_policy_at(&path, text.as_bytes());
        path
    }
    fn schema(name: &'static str, text: String) -> (&'static str, RejectReason, Setup) {
        (
            name,
            RejectReason::SchemaError,
            boxed(move |root| loc(&at(root, &text))),
        )
    }
    let mut v: Vec<(&'static str, RejectReason, Setup)> = vec![
        (
            "a path through a regular file",
            RejectReason::NotFound,
            boxed(|root| {
                let file = root.join("afile");
                std::fs::write(&file, "x").unwrap();
                loc(&file.join("environments.toml"))
            }),
        ),
        (
            "a directory at the path",
            RejectReason::NotRegularFile,
            boxed(|root| {
                let path = root.join("environments.toml");
                std::fs::create_dir(&path).unwrap();
                loc(&path)
            }),
        ),
        (
            "a fifo at the path",
            RejectReason::NotRegularFile,
            boxed(|root| {
                let path = root.join("environments.toml");
                let c = CString::new(path.as_os_str().as_bytes()).unwrap();
                // SAFETY: `c` is a valid NUL-terminated path.
                assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0, "mkfifo");
                loc(&path)
            }),
        ),
        (
            "a symlink to a valid policy",
            RejectReason::Symlink,
            boxed(|root| {
                let real = root.join("real.toml");
                write_policy_at(&real, valid_policy().as_bytes());
                let link = root.join("environments.toml");
                symlink(&real, &link).unwrap();
                loc(&link)
            }),
        ),
        (
            "a dangling symlink",
            RejectReason::Symlink,
            boxed(|root| {
                let link = root.join("environments.toml");
                symlink(root.join("gone.toml"), &link).unwrap();
                loc(&link)
            }),
        ),
        (
            "a file owned by someone other than the expected uid",
            RejectReason::OwnerNotRoot,
            boxed(|root| {
                let mut l = loc(&at(root, &valid_policy()));
                l.expected_uid = uid() + 1;
                l
            }),
        ),
        (
            "a group-writable file",
            RejectReason::WritableByOthers,
            boxed(|root| {
                let path = at(root, &valid_policy());
                chmod(&path, 0o664);
                loc(&path)
            }),
        ),
        (
            "a world-writable file",
            RejectReason::WritableByOthers,
            boxed(|root| {
                let path = at(root, &valid_policy());
                chmod(&path, 0o666);
                loc(&path)
            }),
        ),
        (
            "a file in a world-writable directory",
            RejectReason::ParentInsecure,
            boxed(|root| {
                let open = root.join("open");
                std::fs::create_dir(&open).unwrap();
                let path = at(&open, &valid_policy());
                chmod(&open, 0o777);
                loc(&path)
            }),
        ),
        (
            "a file in a group-writable directory",
            RejectReason::ParentInsecure,
            boxed(|root| {
                let open = root.join("group");
                std::fs::create_dir(&open).unwrap();
                let path = at(&open, &valid_policy());
                chmod(&open, 0o775);
                loc(&path)
            }),
        ),
        (
            "a file reached through a symlinked directory that is world-writable",
            RejectReason::ParentInsecure,
            boxed(|root| {
                let open = root.join("open");
                std::fs::create_dir(&open).unwrap();
                at(&open, &valid_policy());
                chmod(&open, 0o777);
                let via = root.join("via");
                symlink(&open, &via).unwrap();
                loc(&via.join("environments.toml"))
            }),
        ),
        (
            "a file one byte over 64 KiB",
            RejectReason::TooLarge,
            boxed(|root| {
                let mut text = valid_policy();
                text.push('\n');
                while text.len() < 64 * 1024 + 1 {
                    text.push('#');
                }
                assert_eq!(text.len(), 64 * 1024 + 1);
                loc(&at(root, &text))
            }),
        ),
        (
            "text that is not TOML",
            RejectReason::ParseError,
            boxed(|root| loc(&at(root, "this is = = not toml ["))),
        ),
        (
            "bytes that are not UTF-8",
            RejectReason::ParseError,
            boxed(|root| {
                let path = root.join("environments.toml");
                write_policy_at(&path, &[0xff, 0xfe, 0x00, 0x80]);
                loc(&path)
            }),
        ),
        (
            "a role the policy forbids",
            RejectReason::ForbiddenRole,
            boxed(|root| loc(&at(root, &one_staging("example-admin-role", None)))),
        ),
        (
            "a forbidden role spelled in another case",
            RejectReason::ForbiddenRole,
            boxed(|root| loc(&at(root, &one_staging("Example-Admin-Role", None)))),
        ),
        (
            "production-admin, forbidden whatever the policy lists",
            RejectReason::ForbiddenRole,
            boxed(|root| {
                let text = policy_toml(
                    "",
                    &[tunnel_toml(
                        "staging-portal-read",
                        "staging",
                        "read",
                        true,
                        "production-admin",
                        None,
                    )],
                    &["staging-portal-read"],
                    (21000, 21003),
                );
                loc(&at(root, &text))
            }),
        ),
        (
            "production with write access",
            RejectReason::ProductionWrite,
            boxed(|root| loc(&at(root, &one_production("write", true, None)))),
        ),
        (
            "production read without a read-only database user",
            RejectReason::ProductionWrite,
            boxed(|root| loc(&at(root, &one_production("read", false, None)))),
        ),
        (
            "production write without a read-only database user",
            RejectReason::ProductionWrite,
            boxed(|root| loc(&at(root, &one_production("write", false, None)))),
        ),
    ];
    v.push(schema(
        "an unknown top-level key",
        valid_policy().replacen("version = 1", "version = 1\nbogus = true", 1),
    ));
    v.push(schema(
        "an unknown key in a tunnel",
        valid_policy().replacen("remote_port = 3306", "remote_port = 3306\nbogus = 1", 1),
    ));
    v.push(schema(
        "an unknown key in a launcher",
        valid_policy().replacen(
            "name = \"staging-db\"",
            "name = \"staging-db\"\nbogus = 1",
            1,
        ),
    ));
    v.push(schema(
        "an unknown version",
        valid_policy().replacen("version = 1", "version = 2", 1),
    ));
    v.push(schema(
        "no ports section",
        valid_policy().split("[ports]").next().unwrap().to_owned(),
    ));
    v.push(schema(
        "a pin that is not hex",
        valid_policy().replace(PIN, "not-a-hash"),
    ));
    v.push(schema(
        "a pin in uppercase",
        valid_policy().replace(PIN, &"A".repeat(64)),
    ));
    v.push(schema(
        "an account id that is not twelve digits",
        valid_policy().replace("\"000000000000\"", "\"0000\""),
    ));
    v.push(schema(
        "a bastion that is not an instance id",
        valid_policy().replace("i-00000000000000000", "not-an-instance"),
    ));
    v.push(schema(
        "an SSO start url that is not https",
        valid_policy().replace(
            "https://example.awsapps.com/start",
            "http://example.awsapps.com/start",
        ),
    ));
    v.push(schema(
        "a remote port of zero",
        valid_policy().replace("remote_port = 3306", "remote_port = 0"),
    ));
    v.push(schema(
        "a class that is neither staging nor production",
        valid_policy().replacen("class = \"staging\"", "class = \"qa\"", 1),
    ));
    v.push(schema(
        "an unknown watcher mode",
        valid_policy().replace("watcher = \"enforce\"", "watcher = \"bogus\""),
    ));
    v.push(schema(
        "a watcher mode spelled off (the spelling is none)",
        valid_policy().replace("watcher = \"enforce\"", "watcher = \"off\""),
    ));
    v.push(schema(
        "a staging ttl over four hours",
        one_staging("example-readonly", Some(14401)),
    ));
    v.push(schema(
        "a production ttl over an hour",
        one_production("read", true, Some(3601)),
    ));
    v.push(schema(
        "a ttl of zero",
        one_staging("example-readonly", Some(0)),
    ));
    v.push(schema(
        "a port range wider than the policy allows",
        policy_toml(
            TOP,
            &[tunnel_toml(
                "staging-portal-read",
                "staging",
                "read",
                true,
                "example-readonly",
                None,
            )],
            &["staging-portal-read"],
            (21000, 21500),
        ),
    ));
    v.push(schema(
        "a port range in the privileged ports",
        policy_toml(
            TOP,
            &[tunnel_toml(
                "staging-portal-read",
                "staging",
                "read",
                true,
                "example-readonly",
                None,
            )],
            &["staging-portal-read"],
            (80, 90),
        ),
    ));
    v.push(schema(
        "a port range that ends before it starts",
        policy_toml(
            TOP,
            &[tunnel_toml(
                "staging-portal-read",
                "staging",
                "read",
                true,
                "example-readonly",
                None,
            )],
            &["staging-portal-read"],
            (21010, 21000),
        ),
    ));
    v.push(schema(
        "two tunnels with one id",
        policy_toml(
            TOP,
            &[
                tunnel_toml(
                    "staging-portal-read",
                    "staging",
                    "read",
                    true,
                    "example-readonly",
                    None,
                ),
                tunnel_toml(
                    "staging-portal-read",
                    "staging",
                    "read",
                    true,
                    "example-readonly",
                    None,
                ),
            ],
            &["staging-portal-read"],
            (21000, 21003),
        ),
    ));
    v.push(schema(
        "a launcher for a tunnel that is not in the policy",
        policy_toml(
            TOP,
            &[tunnel_toml(
                "staging-portal-read",
                "staging",
                "read",
                true,
                "example-readonly",
                None,
            )],
            &["ghost-tunnel"],
            (21000, 21003),
        ),
    ));
    // A value that could carry a newline into the AWS config the daemon writes.
    v.push(schema(
        "a role name carrying a newline and a profile section",
        valid_policy().replace(
            "role_name = \"example-readonly\"",
            "role_name = \"example-readonly\\n[profile evil]\"",
        ),
    ));
    v.push(schema(
        "an SSO session name carrying a newline",
        valid_policy().replace(
            "sso_session = \"example\"",
            "sso_session = \"example\\nsso_start_url = https://evil.example\"",
        ),
    ));
    v.push(schema(
        "a tunnel id outside [a-z0-9-]",
        valid_policy().replace("id = \"staging-portal-write\"", "id = \"Staging_Portal\""),
    ));
    v
}

#[test]
fn every_unsafe_or_invalid_policy_is_rejected_for_its_own_reason() {
    let mut wrong = Vec::new();
    for (name, want, setup) in reject_scenarios() {
        let dir = tempfile::tempdir().unwrap();
        let state = policy::load(&setup(dir.path()));
        if rejected(&state) != Some(want) {
            wrong.push(format!("{name}: wanted {}, got {state:?}", want.code()));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn every_reject_reason_has_a_scenario_and_a_distinct_snake_case_code() {
    let covered: std::collections::HashSet<_> =
        reject_scenarios().into_iter().map(|(_, r, _)| r).collect();
    for r in RejectReason::ALL {
        assert!(covered.contains(&r), "no scenario produces {}", r.code());
    }
    let codes: std::collections::HashSet<_> = RejectReason::ALL.iter().map(|r| r.code()).collect();
    assert_eq!(codes.len(), RejectReason::ALL.len(), "codes are distinct");
    for code in codes {
        assert!(
            !code.is_empty() && code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
            "{code} is snake_case"
        );
    }
}

#[test]
fn a_rejected_state_reports_its_reason_code() {
    let state = load_text("not toml [");
    assert_eq!(state.code(), "rejected");
    assert_eq!(state.reason_code(), Some("parse_error"));
    assert_eq!(load_text(&valid_policy()).code(), "loaded");
    assert_eq!(load_text(&valid_policy()).reason_code(), None);
}

// The tunnel watcher's mode is a policy key (`watcher`): `none` switches the
// watcher off, `observe` only reports, `enforce` kills. A policy that does not
// say defaults to `enforce`.

fn loaded_watcher_mode(text: &str) -> WatcherMode {
    match load_text(text) {
        PolicyState::Loaded(p) => p.watcher,
        other => panic!("expected Loaded, got {other:?}"),
    }
}

#[test]
fn the_watcher_mode_a_policy_names_is_the_mode_it_loads_with() {
    for (spelling, want) in [
        ("none", WatcherMode::Off),
        ("observe", WatcherMode::Observe),
        ("enforce", WatcherMode::Enforce),
    ] {
        let text = valid_policy().replace(
            "watcher = \"enforce\"",
            &format!("watcher = \"{spelling}\""),
        );
        assert_eq!(loaded_watcher_mode(&text), want, "watcher = \"{spelling}\"");
    }
}

#[test]
fn a_valid_policy_without_a_watcher_key_loads_with_enforce() {
    let text = valid_policy().replace("\nwatcher = \"enforce\"", "");
    assert!(!text.contains("watcher"), "the key is really gone: {text}");

    assert_eq!(loaded_watcher_mode(&text), WatcherMode::Enforce);
    assert_eq!(WatcherMode::default(), WatcherMode::Enforce);
}

#[test]
fn the_watcher_modes_are_the_words_the_policy_and_the_wire_use() {
    for (mode, word) in [
        (WatcherMode::Observe, "observe"),
        (WatcherMode::Enforce, "enforce"),
        (WatcherMode::Off, "none"),
    ] {
        assert_eq!(mode.as_str(), word);
        assert_eq!(serde_json::to_value(mode).unwrap(), json!(word));
    }
}

#[test]
fn a_policy_of_exactly_64_kib_loads() {
    let mut text = valid_policy();
    text.push('\n');
    while text.len() < 64 * 1024 {
        text.push('#');
    }
    assert_eq!(text.len(), 64 * 1024);
    assert!(matches!(load_text(&text), PolicyState::Loaded(_)));
}

#[test]
fn the_longest_allowed_ttls_load() {
    assert!(matches!(
        load_text(&one_staging("example-readonly", Some(14400))),
        PolicyState::Loaded(_)
    ));
    assert!(matches!(
        load_text(&one_production("read", true, Some(3600))),
        PolicyState::Loaded(_)
    ));
}

#[test]
fn a_production_read_through_a_read_only_user_loads() {
    let state = load_text(&one_production("read", true, None));
    assert!(matches!(state, PolicyState::Loaded(_)), "{state:?}");
}

#[test]
fn a_launcher_may_allow_several_tunnels_and_a_tunnel_may_have_no_launcher() {
    let text = policy_toml(
        TOP,
        &[
            tunnel_toml(
                "staging-portal-read",
                "staging",
                "read",
                true,
                "example-readonly",
                None,
            ),
            tunnel_toml(
                "staging-reports-read",
                "staging",
                "read",
                true,
                "example-readonly",
                None,
            ),
        ],
        &["staging-portal-read"],
        (21000, 21003),
    );
    let PolicyState::Loaded(p) = load_text(&text) else {
        panic!("expected Loaded");
    };
    assert_eq!(p.tunnels.len(), 2);
    assert_eq!(
        p.launchers[0].tunnels,
        vec!["staging-portal-read".to_owned()]
    );
}

#[test]
fn the_digest_is_the_sha256_of_the_bytes_judged_and_changes_with_them() {
    let (dir, location) = with_policy(&valid_policy());
    let first = policy::load_with_digest(&location);
    let want: [u8; 32] = Sha256::digest(valid_policy().as_bytes()).into();
    assert_eq!(first.digest, Some(want));
    assert!(matches!(first.state, PolicyState::Loaded(_)));

    write_policy_at(
        &dir.path().join("environments.toml"),
        one_staging("example-readonly", Some(7200)).as_bytes(),
    );
    let second = policy::load_with_digest(&location);
    assert_ne!(second.digest, first.digest);

    let gone = policy::load_with_digest(&loc(&dir.path().join("missing.toml")));
    assert_eq!(gone.digest, None);
    assert_eq!(gone.state, PolicyState::Absent);
}

#[test]
fn file_sha256_is_lowercase_hex_sha256() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("abc");
    std::fs::write(&path, "abc").unwrap();
    assert_eq!(
        policy::file_sha256(&path).unwrap(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert!(policy::file_sha256(&dir.path().join("missing")).is_err());
}

// ── G2-1: the broker refuses on a rejected or absent policy ─────────────────

#[derive(Default)]
struct Rec(Mutex<Vec<Value>>);

impl AuditSink for Rec {
    fn record(&self, entry: Entry) {
        self.0
            .lock()
            .unwrap()
            .push(serde_json::to_value(&entry).unwrap());
    }
}

impl Rec {
    fn of(&self, kind: &str) -> Vec<Value> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e["event"] == kind)
            .cloned()
            .collect()
    }
}

const PEER: u32 = 4242;

/// A process table in which `nostromo tunnel open …` (pid 4242) was started
/// by `bash <LAUNCHER>`: what a pinned launcher's ancestry looks like.
fn table_with_launcher(launcher_args: &str) -> Vec<(u32, u32, String)> {
    vec![
        (PEER, 4100, "nostromo tunnel open x".to_owned()),
        (4100, 4000, launcher_args.to_owned()),
        (4000, 1, "-zsh".to_owned()),
    ]
}

fn start_broker(location: PolicyLocation, state_dir: PathBuf) -> (Arc<EnvAccessBroker>, Arc<Rec>) {
    let rec = Arc::new(Rec::default());
    let mut cfg = BrokerConfig::new(
        location,
        AwsCliSource::only("/nonexistent/aws"),
        state_dir,
        rec.clone(),
    );
    cfg.processes = Arc::new(|| Some(table_with_launcher(&format!("bash {LAUNCHER}"))));
    (EnvAccessBroker::start(cfg), rec)
}

fn request(id: &str) -> OpenRequest {
    OpenRequest {
        tunnel_id: id.to_owned(),
        peer_pid: Some(PEER),
    }
}

#[tokio::test]
async fn a_rejected_policy_refuses_every_tunnel_of_every_class_with_policy_rejected() {
    let mut checked = 0;
    for (name, reason, setup) in reject_scenarios() {
        // One of each family is enough here: the loader table covers the rest.
        if !matches!(
            reason,
            RejectReason::OwnerNotRoot
                | RejectReason::Symlink
                | RejectReason::ParseError
                | RejectReason::ProductionWrite
                | RejectReason::ForbiddenRole
                | RejectReason::TooLarge
        ) {
            continue;
        }
        let dir = tempfile::tempdir().unwrap();
        let location = setup(dir.path());
        let state_dir = dir.path().join("state");
        let (broker, rec) = start_broker(location, state_dir.clone());
        assert_eq!(
            rejected(&broker.policy_state()),
            Some(reason),
            "{name}: the broker holds the rejection"
        );

        let (tx, mut sheets) = mpsc::unbounded_channel();
        broker.set_operator(
            PeerTrust::OperatorApp,
            "c1",
            &[ENV_TUNNEL_CONFIRM.to_owned()],
            tx,
        );
        for id in [
            "staging-portal-read",
            "production-portal-read",
            "staging-portal-write",
            "no-such-tunnel",
        ] {
            let refusal = broker.open(request(id)).await.expect_err(name);
            assert_eq!(refusal, TunnelRefusal::PolicyRejected, "{name}: {id}");
            assert_eq!(refusal.code(), "policy_rejected");
        }
        assert!(
            sheets.try_recv().is_err(),
            "{name}: no prompt for a refused request"
        );
        assert!(
            !state_dir.join("aws-config").exists(),
            "{name}: nothing was set up for AWS"
        );

        let rejected_events = rec.of("env_policy_rejected");
        assert_eq!(
            rejected_events.len(),
            1,
            "{name}: the rejection is audited once"
        );
        assert_eq!(rejected_events[0]["reason"], reason.code());
        assert!(rec.of("env_policy_loaded").is_empty());
        let refusals = rec.of("env_tunnel_refused");
        assert_eq!(refusals.len(), 4, "{name}");
        assert!(refusals.iter().all(|e| e["code"] == "policy_rejected"));
        checked += 1;
    }
    assert!(
        checked >= 6,
        "the scenarios this test relies on exist ({checked})"
    );
}

#[tokio::test]
async fn an_absent_policy_refuses_every_tunnel_with_policy_absent() {
    let dir = tempfile::tempdir().unwrap();
    let state_dir = dir.path().join("state");
    let (broker, rec) = start_broker(
        loc(&dir.path().join("environments.toml")),
        state_dir.clone(),
    );
    assert_eq!(broker.policy_state(), PolicyState::Absent);
    for id in ["staging-portal-read", "production-portal-read"] {
        assert_eq!(
            broker.open(request(id)).await,
            Err(TunnelRefusal::PolicyAbsent),
            "{id}"
        );
    }
    assert!(!state_dir.join("aws-config").exists());
    assert!(rec
        .of("env_tunnel_refused")
        .iter()
        .all(|e| e["code"] == "policy_absent"));
}

#[tokio::test]
async fn a_loaded_policy_is_audited_and_an_unknown_tunnel_is_refused() {
    let (dir, location) = with_policy(&valid_policy());
    let (broker, rec) = start_broker(location, dir.path().join("state"));
    assert!(matches!(broker.policy_state(), PolicyState::Loaded(_)));
    assert_eq!(rec.of("env_policy_loaded").len(), 1);

    for id in ["no-such-tunnel", "ab", "UPPER-CASE", "../etc/passwd", ""] {
        assert_eq!(
            broker.open(request(id)).await,
            Err(TunnelRefusal::UnknownTunnel),
            "{id:?}"
        );
    }
    assert!(rec
        .of("env_tunnel_refused")
        .iter()
        .all(|e| e["code"] == "unknown_tunnel"));
}

// ── G2-2: where the policy lives ─────────────────────────────────────────────

fn platform_default_path() -> &'static str {
    // (`consts::OS`, not a `target_os` cfg: a cfg would make this file a platform file for CI routing.)
    if std::env::consts::OS == "macos" {
        "/Library/Application Support/Nostromo/environments.toml"
    } else {
        "/etc/nostromo/environments.toml"
    }
}

/// A QA-shaped instance: the flag, its own `HOME` and socket, both away from
/// the account's. (The tempdirs are kept alive by the caller.)
struct Qa {
    _dirs: Vec<tempfile::TempDir>,
    facts: InstanceFacts,
}

fn qa_instance() -> Qa {
    let own = tempfile::tempdir().unwrap();
    let account = tempfile::tempdir().unwrap();
    let home = own.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let facts = InstanceFacts {
        qa_flag: true,
        home: Some(home),
        socket: own.path().join("nostromd.sock"),
        account_home: Some(account.path().to_path_buf()),
    };
    Qa {
        _dirs: vec![own, account],
        facts,
    }
}

/// What a plist that only adds the QA flag and the overrides gives: the
/// account's own `HOME` and the default socket under it.
fn plist_style(account_home: &Path) -> InstanceFacts {
    InstanceFacts {
        qa_flag: true,
        home: Some(account_home.to_path_buf()),
        socket: account_home.join(".nostromo").join("nostromd.sock"),
        account_home: Some(account_home.to_path_buf()),
    }
}

const EVIL: &str = "/tmp/evil/environments.toml";

fn assert_platform_default(facts: &InstanceFacts, what: &str) {
    for uid_override in ["self", "1234"] {
        let l = PolicyLocation::from_env_values(facts, Some(EVIL), Some(uid_override));
        assert_eq!(
            (l.path, l.expected_uid),
            (PathBuf::from(platform_default_path()), 0),
            "{what}: the overrides must be refused (uid override {uid_override})"
        );
    }
}

#[test]
fn outside_a_qa_daemon_the_path_and_uid_overrides_are_ignored() {
    let mut facts = qa_instance().facts;
    facts.qa_flag = false;
    let l = PolicyLocation::from_env_values(&facts, Some(EVIL), Some("self"));
    assert_eq!(l.path, PathBuf::from(platform_default_path()));
    assert_eq!(l.expected_uid, 0, "the policy must be root's");
    let l = PolicyLocation::from_env_values(&facts, Some(EVIL), Some("1234"));
    assert_eq!(
        (l.path, l.expected_uid),
        (PathBuf::from(platform_default_path()), 0)
    );
    assert_eq!(
        PolicyLocation::platform_default(),
        PolicyLocation::from_env_values(&facts, None, None)
    );
    assert_eq!(
        PolicyLocation::platform_default(),
        PolicyLocation::from_env_values(&InstanceFacts::default(), Some(EVIL), Some("self"))
    );
}

#[test]
fn a_qa_daemon_with_no_overrides_uses_the_platform_default() {
    let qa = qa_instance();
    let l = PolicyLocation::from_env_values(&qa.facts, None, None);
    assert_eq!(
        (l.path, l.expected_uid),
        (PathBuf::from(platform_default_path()), 0)
    );
}

#[test]
fn overrides_are_honoured_in_a_qa_shaped_environment() {
    let qa = qa_instance();
    assert!(qa.facts.is_qa_instance());
    let l =
        PolicyLocation::from_env_values(&qa.facts, Some("/tmp/qa/environments.toml"), Some("self"));
    assert_eq!(l.path, PathBuf::from("/tmp/qa/environments.toml"));
    assert_eq!(l.expected_uid, uid(), "\"self\" is the daemon's own uid");
}

#[test]
fn a_qa_instance_honours_a_numeric_uid_and_each_override_alone() {
    let qa = qa_instance();
    let l =
        PolicyLocation::from_env_values(&qa.facts, Some("/tmp/qa/environments.toml"), Some("1234"));
    assert_eq!(
        (l.path, l.expected_uid),
        (PathBuf::from("/tmp/qa/environments.toml"), 1234)
    );
    let l = PolicyLocation::from_env_values(&qa.facts, None, Some("self"));
    assert_eq!(
        (l.path, l.expected_uid),
        (PathBuf::from(platform_default_path()), uid())
    );
    let l = PolicyLocation::from_env_values(&qa.facts, Some("/tmp/qa/environments.toml"), None);
    assert_eq!(
        (l.path, l.expected_uid),
        (PathBuf::from("/tmp/qa/environments.toml"), 0)
    );
}

#[test]
fn a_qa_override_that_makes_no_sense_leaves_the_default_in_place() {
    let qa = qa_instance();
    let l = PolicyLocation::from_env_values(
        &qa.facts,
        Some("relative/environments.toml"),
        Some("not-a-uid"),
    );
    assert_eq!(
        (l.path, l.expected_uid),
        (PathBuf::from(platform_default_path()), 0)
    );
    let l = PolicyLocation::from_env_values(&qa.facts, Some(""), Some(""));
    assert_eq!(
        (l.path, l.expected_uid),
        (PathBuf::from(platform_default_path()), 0)
    );
}

#[test]
fn overrides_are_refused_on_the_default_socket_and_home() {
    let account = tempfile::tempdir().unwrap();
    assert_platform_default(&plist_style(account.path()), "default socket and HOME");
}

#[test]
fn overrides_are_refused_when_an_agent_adds_the_qa_flag_to_the_launchd_plist() {
    // The attack: the user-writable plist gains NOSTROMO_QA_DAEMON=1 and the
    // two overrides; HOME stays the account's and the socket stays the default.
    let account = tempfile::tempdir().unwrap();
    let facts = plist_style(account.path());
    assert!(facts.qa_flag);
    assert!(!facts.is_qa_instance());
    assert_platform_default(&facts, "plist-style environment");
}

#[test]
fn overrides_are_refused_with_its_own_home_but_the_default_socket() {
    let account = tempfile::tempdir().unwrap();
    let own = tempfile::tempdir().unwrap();
    let mut facts = plist_style(account.path());
    facts.home = Some(own.path().to_path_buf());
    assert!(!facts.is_qa_instance());
    assert_platform_default(&facts, "own HOME, default socket");
}

#[test]
fn overrides_are_refused_with_its_own_socket_but_the_default_home() {
    let account = tempfile::tempdir().unwrap();
    let own = tempfile::tempdir().unwrap();
    let mut facts = plist_style(account.path());
    facts.socket = own.path().join("nostromd.sock");
    assert!(!facts.is_qa_instance());
    assert_platform_default(&facts, "own socket, default HOME");
}

#[test]
fn overrides_are_refused_when_home_is_a_symlink_to_the_account_home() {
    let account = tempfile::tempdir().unwrap();
    let own = tempfile::tempdir().unwrap();
    let link = own.path().join("home");
    symlink(account.path(), &link).unwrap();
    let mut facts = qa_instance().facts;
    facts.home = Some(link);
    facts.account_home = Some(account.path().to_path_buf());
    facts.socket = own.path().join("nostromd.sock");
    assert!(!facts.is_qa_instance());
    assert_platform_default(&facts, "HOME symlinked to the account home");
}

#[test]
fn overrides_are_refused_when_the_socket_is_a_symlink_to_the_default_one() {
    let account = tempfile::tempdir().unwrap();
    std::fs::create_dir(account.path().join(".nostromo")).unwrap();
    let own = tempfile::tempdir().unwrap();
    let link = own.path().join("sock-dir");
    symlink(account.path().join(".nostromo"), &link).unwrap();
    let mut facts = qa_instance().facts;
    facts.account_home = Some(account.path().to_path_buf());
    facts.socket = link.join("nostromd.sock");
    assert!(!facts.is_qa_instance());
    assert_platform_default(&facts, "socket reached through a symlink");
}

#[test]
fn overrides_are_refused_when_home_is_the_account_home_with_a_trailing_slash() {
    let account = tempfile::tempdir().unwrap();
    let mut facts = plist_style(account.path());
    facts.home = Some(PathBuf::from(format!("{}/", account.path().display())));
    let own = tempfile::tempdir().unwrap();
    facts.socket = own.path().join("nostromd.sock");
    assert!(!facts.is_qa_instance());
    assert_platform_default(&facts, "HOME with a trailing slash");
}

#[test]
fn overrides_are_refused_when_the_account_home_or_home_is_unknown() {
    let qa = qa_instance();
    let mut facts = qa.facts.clone();
    facts.account_home = None;
    assert!(!facts.is_qa_instance());
    assert_platform_default(&facts, "unknown account home");

    let mut facts = qa.facts.clone();
    facts.home = None;
    assert!(!facts.is_qa_instance());
    assert_platform_default(&facts, "unknown HOME");
}

#[test]
fn an_instance_is_not_a_qa_instance_without_the_flag_even_when_its_paths_are_qa_shaped() {
    let mut qa = qa_instance();
    assert!(qa.facts.is_qa_instance());
    qa.facts.qa_flag = false;
    assert!(!qa.facts.is_qa_instance());
    assert!(!InstanceFacts::default().is_qa_instance());
}

// ── G2-3: which launcher is asking ───────────────────────────────────────────

#[test]
fn a_script_is_named_by_its_path_as_argv0_or_as_the_script_a_shell_runs() {
    let path = Path::new("/abs/path/to/launcher.sh");
    for args in [
        "/abs/path/to/launcher.sh",
        "/abs/path/to/launcher.sh staging --verbose",
        "bash /abs/path/to/launcher.sh",
        "/bin/bash /abs/path/to/launcher.sh",
        "/usr/local/bin/bash /abs/path/to/launcher.sh arg1 arg2",
        "sh /abs/path/to/launcher.sh",
        "/bin/sh /abs/path/to/launcher.sh",
        "zsh /abs/path/to/launcher.sh",
        "/bin/zsh /abs/path/to/launcher.sh",
        "bash -x /abs/path/to/launcher.sh",
        "bash -eu /abs/path/to/launcher.sh",
        "bash -- /abs/path/to/launcher.sh",
    ] {
        assert!(
            launcher::argv_names(args, path),
            "{args:?} runs the launcher"
        );
    }
}

#[test]
fn a_command_that_merely_mentions_the_script_does_not_run_it() {
    let path = Path::new("/abs/path/to/launcher.sh");
    for args in [
        "cat /abs/path/to/launcher.sh",
        "vim /abs/path/to/launcher.sh",
        "python3 /abs/path/to/launcher.sh",
        "bash -c /abs/path/to/launcher.sh",
        "bash -c echo /abs/path/to/launcher.sh",
        "bash other.sh /abs/path/to/launcher.sh",
        "/abs/path/to/launcher.sh.bak",
        "/abs/path/to/launcher.sh2 arg",
        "/abs/path/to/other.sh",
        "bash /abs/path/to/launcher.shx",
        "echo bash /abs/path/to/launcher.sh",
        "",
    ] {
        assert!(
            !launcher::argv_names(args, path),
            "{args:?} does not run the launcher"
        );
    }
}

#[test]
fn a_launcher_pinned_by_a_relative_path_is_never_matched() {
    assert!(!launcher::argv_names(
        "bash launcher.sh",
        Path::new("launcher.sh")
    ));
    assert!(!launcher::argv_names(
        "launcher.sh",
        Path::new("launcher.sh")
    ));
    assert!(!launcher::argv_names("bash x", Path::new("")));
}

#[test]
fn ancestry_lists_the_peer_and_its_parents_nearest_first_and_stops_at_init() {
    let table = vec![
        (50, 40, "nostromo tunnel open x".to_owned()),
        (40, 30, "bash /abs/path/to/launcher.sh".to_owned()),
        (30, 1, "-zsh".to_owned()),
        (1, 0, "launchd".to_owned()),
        (99, 1, "unrelated".to_owned()),
    ];
    let chain = launcher::ancestry(&table, 50);
    assert_eq!(
        chain,
        vec![
            (50, "nostromo tunnel open x".to_owned()),
            (40, "bash /abs/path/to/launcher.sh".to_owned()),
            (30, "-zsh".to_owned()),
        ]
    );
    assert!(
        launcher::ancestry(&table, 4_000_000).is_empty(),
        "a pid the table lacks has no ancestry"
    );
}

#[test]
fn ancestry_survives_a_loop_and_a_very_deep_tree() {
    let looped = vec![(10, 20, "a".to_owned()), (20, 10, "b".to_owned())];
    let chain = launcher::ancestry(&looped, 10);
    assert_eq!(
        chain.iter().map(|(p, _)| *p).collect::<Vec<_>>(),
        vec![10, 20]
    );

    let deep: Vec<(u32, u32, String)> = (10..60).map(|p| (p, p + 1, format!("p{p}"))).collect();
    let chain = launcher::ancestry(&deep, 10);
    assert!(
        chain.len() <= launcher::MAX_ANCESTORS + 1,
        "only a bounded number of parents are looked at, got {}",
        chain.len()
    );
    assert_eq!(chain[0].0, 10);
}

/// A pinned launcher script on disk and a policy that pins it.
struct Pinned {
    _dir: tempfile::TempDir,
    script: PathBuf,
    policy: Arc<policy::Policy>,
}

fn pinned() -> Pinned {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("launcher.sh");
    std::fs::write(&script, "#!/bin/bash\necho hello\n").unwrap();
    chmod(&script, 0o755);
    let sha = policy::file_sha256(&script).unwrap();
    let text = policy_toml(
        TOP,
        &[
            tunnel_toml(
                "staging-portal-read",
                "staging",
                "read",
                true,
                "example-readonly",
                None,
            ),
            tunnel_toml(
                "staging-reports-read",
                "staging",
                "read",
                true,
                "example-readonly",
                None,
            ),
        ],
        &["staging-portal-read"],
        (21000, 21003),
    )
    .replace(LAUNCHER, &script.to_string_lossy())
    .replace(PIN, &sha);
    let PolicyState::Loaded(policy) = load_text(&text) else {
        panic!("the pinned policy must load");
    };
    Pinned {
        _dir: dir,
        script,
        policy,
    }
}

fn chain_of(args: &str) -> Vec<(u32, String)> {
    vec![
        (PEER, "nostromo tunnel open x".to_owned()),
        (4100, args.to_owned()),
    ]
}

#[test]
fn a_pinned_launcher_in_the_ancestry_whose_file_still_matches_sanctions_its_tunnels() {
    let p = pinned();
    let args = format!("bash {}", p.script.display());
    let l = launcher::sanctioned(&p.policy, "staging-portal-read", &chain_of(&args))
        .expect("sanctioned");
    assert_eq!(l.name, "staging-db");
    // Run directly by its shebang, as argv[0].
    let direct = format!("{} --flag", p.script.display());
    assert!(launcher::sanctioned(&p.policy, "staging-portal-read", &chain_of(&direct)).is_ok());
}

#[test]
fn no_pinned_launcher_in_the_ancestry_is_not_sanctioned() {
    let p = pinned();
    assert_eq!(
        launcher::sanctioned(&p.policy, "staging-portal-read", &chain_of("-zsh")).unwrap_err(),
        LauncherRefusal::NotSanctioned
    );
    assert_eq!(
        launcher::sanctioned(&p.policy, "staging-portal-read", &[]).unwrap_err(),
        LauncherRefusal::NotSanctioned,
        "no ancestry at all"
    );
    assert_eq!(
        LauncherRefusal::NotSanctioned.code(),
        "launcher_not_sanctioned"
    );
    assert_eq!(
        LauncherRefusal::HashMismatch.code(),
        "launcher_hash_mismatch"
    );
}

#[test]
fn a_pinned_launcher_is_not_sanctioned_for_a_tunnel_it_is_not_allowed() {
    let p = pinned();
    let args = format!("bash {}", p.script.display());
    assert_eq!(
        launcher::sanctioned(&p.policy, "staging-reports-read", &chain_of(&args)).unwrap_err(),
        LauncherRefusal::NotSanctioned,
        "the tunnel exists, but no launcher in the ancestry is allowed it"
    );
}

#[test]
fn a_launcher_changed_after_the_pin_is_a_hash_mismatch_and_so_is_one_that_is_gone() {
    let p = pinned();
    let args = format!("bash {}", p.script.display());
    std::fs::write(&p.script, "#!/bin/bash\necho tampered\n").unwrap();
    assert_eq!(
        launcher::sanctioned(&p.policy, "staging-portal-read", &chain_of(&args)).unwrap_err(),
        LauncherRefusal::HashMismatch
    );
    std::fs::remove_file(&p.script).unwrap();
    assert_eq!(
        launcher::sanctioned(&p.policy, "staging-portal-read", &chain_of(&args)).unwrap_err(),
        LauncherRefusal::HashMismatch,
        "a file that cannot be hashed does not match its pin"
    );
}

// ── G2-11: the command line ──────────────────────────────────────────────────

const CLI: &str = env!("CARGO_BIN_EXE_nostromo");

struct Ran {
    code: i32,
    stdout: String,
    stderr: String,
}

/// Run `nostromo` with an empty environment plus `env`, a deadline of 90 s.
fn run_cli(args: &[&str], env: &[(&str, &str)]) -> Ran {
    let home = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(CLI);
    cmd.args(args)
        .env_clear()
        .env("HOME", home.path())
        .env("PATH", "/usr/bin:/bin")
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("start nostromo");
    let deadline = Instant::now() + Duration::from_secs(90);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("nostromo {args:?} did not finish within 90 s");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let out = child.wait_with_output().unwrap();
    Ran {
        code: status.code().expect("exited normally"),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

fn one_json_line(ran: &Ran) -> Value {
    let lines: Vec<&str> = ran.stdout.lines().collect();
    assert_eq!(
        lines.len(),
        1,
        "one line of JSON on stdout, got {:?} (stderr {:?})",
        ran.stdout,
        ran.stderr
    );
    serde_json::from_str(lines[0]).unwrap_or_else(|e| panic!("{:?} is not JSON: {e}", lines[0]))
}

#[test]
fn policy_hash_prints_the_sha256_of_the_file_and_exits_zero() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("launcher.sh");
    std::fs::write(&path, "abc").unwrap();
    let ran = run_cli(&["policy", "hash", path.to_str().unwrap()], &[]);
    assert_eq!(ran.code, cli::EXIT_OK, "{}", ran.stderr);
    assert_eq!(
        ran.stdout.trim(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "abc",
        "the file is untouched"
    );
}

#[test]
fn policy_hash_of_a_file_that_is_not_there_fails_without_printing_a_hash() {
    let dir = tempfile::tempdir().unwrap();
    let ran = run_cli(
        &["policy", "hash", dir.path().join("nope").to_str().unwrap()],
        &[],
    );
    assert_ne!(ran.code, cli::EXIT_OK);
    assert!(
        ran.stdout.trim().is_empty(),
        "nothing on stdout: {:?}",
        ran.stdout
    );
}

/// `policy check` for a file at `path` as a QA daemon would read it.
fn check(path: &Path, uid: &str) -> Ran {
    run_cli(
        &["policy", "check"],
        &[
            ("NOSTROMO_QA_DAEMON", "1"),
            ("NOSTROMO_ENV_POLICY_PATH", path.to_str().unwrap()),
            ("NOSTROMO_ENV_POLICY_UID", uid),
        ],
    )
}

/// The account's home directory from the user database, as the daemon reads it.
fn account_home() -> Option<String> {
    let mut buf = vec![0 as libc::c_char; 4096];
    // SAFETY: an all-zero `passwd` is a valid out-parameter for getpwuid_r.
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: every pointer is valid for the call and `buf` outlives the use of `pwd`.
    let rc = unsafe { libc::getpwuid_r(uid(), &mut pwd, buf.as_mut_ptr(), buf.len(), &mut result) };
    if rc != 0 || result.is_null() || pwd.pw_dir.is_null() {
        return None;
    }
    // SAFETY: getpwuid_r succeeded, so `pw_dir` is a NUL-terminated string in `buf`.
    let dir = unsafe { std::ffi::CStr::from_ptr(pwd.pw_dir) };
    dir.to_str().ok().map(str::to_owned)
}

#[test]
fn policy_check_ignores_the_qa_overrides_outside_a_qa_shaped_instance() {
    let Some(home) = account_home() else {
        eprintln!("skipped: no user-database entry for this uid");
        return;
    };
    let (_dir, location) = with_policy(&valid_policy());
    // The flag and both overrides, but HOME is the account's and the socket
    // the default: the plist-edit attack. The valid file must not be read.
    let ran = run_cli(
        &["policy", "check"],
        &[
            ("NOSTROMO_QA_DAEMON", "1"),
            ("NOSTROMO_ENV_POLICY_PATH", location.path.to_str().unwrap()),
            ("NOSTROMO_ENV_POLICY_UID", "self"),
            ("HOME", &home),
        ],
    );
    assert_ne!(
        one_json_line(&ran),
        json!({"state": "loaded"}),
        "the overridden file was read: {}",
        ran.stderr
    );
}

#[test]
fn policy_check_reports_loaded_and_exits_zero_leaving_the_file_alone() {
    let (dir, location) = with_policy(&valid_policy());
    let before = std::fs::read(&location.path).unwrap();
    let ran = check(&location.path, "self");
    assert_eq!(ran.code, cli::EXIT_OK, "{}", ran.stderr);
    assert_eq!(one_json_line(&ran), json!({"state": "loaded"}));
    assert_eq!(
        std::fs::read(&location.path).unwrap(),
        before,
        "byte-identical afterwards"
    );
    let names: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names.len(), 1, "no file was added beside it: {names:?}");
}

#[test]
fn policy_check_reports_the_reason_for_a_rejected_policy_and_exits_three() {
    let (_dir, location) = with_policy("not toml [");
    let before = std::fs::read(&location.path).unwrap();
    let ran = check(&location.path, "self");
    assert_eq!(ran.code, cli::EXIT_REFUSED);
    assert_eq!(
        one_json_line(&ran),
        json!({"state": "rejected", "reason": "parse_error"})
    );
    assert_eq!(std::fs::read(&location.path).unwrap(), before);

    // The same good file, but the checker expects another owner.
    let (_dir, location) = with_policy(&valid_policy());
    let wrong_uid = (uid() + 1).to_string();
    let ran = check(&location.path, &wrong_uid);
    assert_eq!(ran.code, cli::EXIT_REFUSED);
    assert_eq!(
        one_json_line(&ran),
        json!({"state": "rejected", "reason": "owner_not_root"})
    );

    let (_dir, location) = with_policy(&one_production("write", true, None));
    let ran = check(&location.path, "self");
    assert_eq!(ran.code, cli::EXIT_REFUSED);
    assert_eq!(
        one_json_line(&ran),
        json!({"state": "rejected", "reason": "production_write"})
    );
}

#[test]
fn policy_check_reports_absent_and_exits_three() {
    let dir = tempfile::tempdir().unwrap();
    let ran = check(&dir.path().join("environments.toml"), "self");
    assert_eq!(ran.code, cli::EXIT_REFUSED);
    assert_eq!(one_json_line(&ran), json!({"state": "absent"}));
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        0,
        "nothing was created"
    );
}

#[test]
fn tunnel_open_with_no_daemon_prints_daemon_unavailable_and_exits_three() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("nope.sock");
    let ran = run_cli(
        &["tunnel", "open", "staging-portal-read"],
        &[(
            nostromo::ipc::protocol::SOCKET_PATH_ENV,
            socket.to_str().unwrap(),
        )],
    );
    assert_eq!(ran.code, cli::EXIT_REFUSED, "stderr: {}", ran.stderr);
    assert_eq!(
        one_json_line(&ran),
        json!({"ok": false, "error": "daemon_unavailable"})
    );
    assert!(!socket.exists(), "the command did not start a daemon");
}

#[test]
fn the_exit_codes_are_zero_for_success_and_three_for_a_refusal() {
    assert_eq!(cli::EXIT_OK, 0);
    assert_eq!(cli::EXIT_REFUSED, 3);
}

#[test]
fn an_opened_reply_prints_the_tunnel_port_and_expiry_and_exits_zero() {
    let reply = ServerMsg::EnvTunnelOpened {
        tunnel_id: "staging-portal-read".into(),
        port: 21001,
        expires_at: "2026-12-16T16:00:00Z".into(),
    };
    let (line, code) = cli::open_reply_line(&reply).expect("a reply to an open");
    assert_eq!(code, 0);
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap(),
        json!({"ok": true, "tunnel": "staging-portal-read", "port": 21001, "expires_at": "2026-12-16T16:00:00Z"})
    );
    assert!(!line.contains('\n'), "one line");
}

#[test]
fn a_refused_reply_prints_its_code_and_exits_three() {
    for code in TunnelRefusal::ALL.map(TunnelRefusal::code) {
        let reply = ServerMsg::EnvTunnelRefused { code: code.into() };
        let (line, exit) = cli::open_reply_line(&reply).expect("a reply to an open");
        assert_eq!(exit, 3, "{code}");
        assert_eq!(
            serde_json::from_str::<Value>(&line).unwrap(),
            json!({"ok": false, "error": code})
        );
        assert_eq!(
            serde_json::from_str::<Value>(&cli::refused_line(code)).unwrap(),
            json!({"ok": false, "error": code})
        );
    }
}

#[test]
fn frames_that_are_not_a_reply_to_an_open_are_not_printed() {
    assert!(cli::open_reply_line(&ServerMsg::EnvTunnelList { tunnels: vec![] }).is_none());
    assert!(cli::open_reply_line(&ServerMsg::EnvTunnelResolved {
        request_id: "r".into(),
        outcome: "approved".into()
    })
    .is_none());
}

#[test]
fn state_line_names_the_state_and_only_a_rejection_has_a_reason() {
    let l = |s: &PolicyState| serde_json::from_str::<Value>(&cli::state_line(s)).unwrap();
    assert_eq!(l(&PolicyState::Absent), json!({"state": "absent"}));
    assert_eq!(
        l(&PolicyState::Rejected(RejectReason::Symlink)),
        json!({"state": "rejected", "reason": "symlink"})
    );
    assert_eq!(l(&load_text(&valid_policy())), json!({"state": "loaded"}));
}

// ── G2-12: what the agent guard says ─────────────────────────────────────────

/// A world with no tmux and no processes: the verdict depends on the command alone.
struct NoTmux;

impl PaneProbe for NoTmux {
    fn pane(&self, _: &TmuxSocket, _: &str) -> Result<Option<PaneInfo>, ProbeError> {
        Ok(None)
    }
    fn all_panes(&self, _: &TmuxSocket) -> Result<Vec<PaneInfo>, ProbeError> {
        Ok(Vec::new())
    }
    fn subtree_args(&self, _: u32) -> Result<Vec<String>, ProbeError> {
        Ok(Vec::new())
    }
    fn servers(&self, _: &[PathBuf]) -> Result<Vec<TmuxSocket>, ProbeError> {
        Ok(vec![TmuxSocket::Default])
    }
}

fn verdict(command: &str) -> GuardVerdict {
    let payload: HookPayload = serde_json::from_value(json!({
        "session_id": "s-1", "tool_use_id": "toolu_1", "hook_event_name": "PreToolUse",
        "permission_mode": "bypassPermissions", "cwd": "/tmp",
        "tool_name": "Bash", "tool_input": { "command": command, "description": "x" },
    }))
    .unwrap();
    evaluate(&payload, &NoTmux).unwrap_or_else(|e| panic!("{command:?}: the guard errored: {e:?}"))
}

#[test]
fn an_agent_cannot_start_an_aws_session_or_task_itself_whatever_the_profile() {
    let mut wrong = Vec::new();
    for profile in [
        "example-staging",
        "example-production",
        "nostromo-staging-portal-read",
    ] {
        for command in [
            format!("aws ssm start-session --target i-00000000000000000 --profile {profile}"),
            format!(
                "aws ssm start-session --target i-00000000000000000 \
                 --document-name AWS-StartPortForwardingSessionToRemoteHost \
                 --parameters host=db.example.internal,portNumber=3306,localPortNumber=3307 \
                 --profile {profile} --region us-east-2"
            ),
            format!("aws ecs execute-command --cluster c --task t --interactive --command bash --profile {profile}"),
            format!("aws ecs run-task --cluster c --task-definition td --profile {profile}"),
            format!("AWS_PROFILE={profile} aws ssm start-session --target i-00000000000000000"),
            format!("AWS_PROFILE={profile} aws ecs execute-command --cluster c --task t --interactive --command bash"),
            format!("AWS_PROFILE={profile} aws ecs run-task --cluster c --task-definition td"),
            format!("export AWS_PROFILE={profile} && aws ssm start-session --target i-00000000000000000"),
        ] {
            if !matches!(verdict(&command), GuardVerdict::Block { .. }) {
                wrong.push(command);
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "these were not blocked:\n{}",
        wrong.join("\n")
    );
}

#[test]
fn asking_the_daemon_for_a_tunnel_is_allowed() {
    for command in [
        "nostromo tunnel open staging-portal-read",
        "nostromo tunnel open production-portal-read",
        "nostromo tunnel list",
        "nostromo tunnel close staging-portal-read",
    ] {
        assert_eq!(verdict(command), GuardVerdict::Allow, "{command}");
    }
}

// ── what a reload would change (policy::diff) ────────────────────────────────

/// `policy::diff` says what loading a candidate over the loaded policy changes:
/// per entry added / removed / changed (and which facet) / unchanged, plus the
/// top-level settings that moved. These tests build two policies from small
/// placeholder documents and read only the diff's public fields.
mod policy_diff {
    use nostromo::env_access::policy::{
        self, diff, EntryChange, LauncherAspect, LauncherDiff, Policy, PolicyDiff, PolicySetting,
        TunnelAspect, TunnelDiff,
    };

    #[derive(Clone)]
    struct T {
        id: String,
        class: String,
        access: String,
        label: String,
        ro: bool,
        start_url: String,
        sso_region: String,
        session: String,
        account: String,
        role: String,
        region: String,
        target: String,
        host: String,
        port: u16,
        ttl: Option<u64>,
    }

    impl T {
        fn staging(id: &str) -> Self {
            Self {
                id: id.into(),
                class: "staging".into(),
                access: "read".into(),
                label: "portal database".into(),
                ro: true,
                start_url: "https://example.awsapps.com/start".into(),
                sso_region: "us-east-2".into(),
                session: "example".into(),
                account: "000000000000".into(),
                role: "example-readonly".into(),
                region: "us-east-2".into(),
                target: "i-00000000000000000".into(),
                host: "db.example.internal".into(),
                port: 3306,
                ttl: None,
            }
        }

        fn production(id: &str) -> Self {
            Self {
                class: "production".into(),
                account: "000000000001".into(),
                role: "example-prod-readonly".into(),
                target: "i-00000000000000001".into(),
                host: "db-prod.example.internal".into(),
                ..Self::staging(id)
            }
        }

        fn render(&self) -> String {
            let ttl = self
                .ttl
                .map(|t| format!("ttl_secs = {t}\n"))
                .unwrap_or_default();
            format!(
                "\n[[tunnel]]\nid = \"{}\"\nclass = \"{}\"\naccess = \"{}\"\nhost_class = \"{}\"\n\
                 read_only_db_user = {}\nsso_start_url = \"{}\"\nsso_region = \"{}\"\n\
                 sso_session = \"{}\"\naccount_id = \"{}\"\nrole_name = \"{}\"\nregion = \"{}\"\n\
                 target = \"{}\"\nremote_host = \"{}\"\nremote_port = {}\n{ttl}",
                self.id,
                self.class,
                self.access,
                self.label,
                self.ro,
                self.start_url,
                self.sso_region,
                self.session,
                self.account,
                self.role,
                self.region,
                self.target,
                self.host,
                self.port
            )
        }
    }

    #[derive(Clone)]
    struct L {
        name: String,
        path: String,
        sha: String,
        tunnels: Vec<String>,
    }

    impl L {
        fn new(name: &str, sha_digit: char, tunnels: &[&str]) -> Self {
            Self {
                name: name.into(),
                path: format!("/abs/path/{name}.sh"),
                sha: sha_digit.to_string().repeat(64),
                tunnels: tunnels.iter().map(|t| (*t).to_owned()).collect(),
            }
        }

        fn render(&self) -> String {
            let list = self
                .tunnels
                .iter()
                .map(|t| format!("\"{t}\""))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "\n[[launcher]]\nname = \"{}\"\npath = \"{}\"\nsha256 = \"{}\"\ntunnels = [{list}]\n",
                self.name, self.path, self.sha
            )
        }
    }

    #[derive(Clone)]
    struct Doc {
        watcher: String,
        forbidden: Vec<String>,
        ports: (u16, u16),
        tunnels: Vec<T>,
        launchers: Vec<L>,
    }

    impl Doc {
        fn render(&self) -> String {
            let forbidden = self
                .forbidden
                .iter()
                .map(|r| format!("\"{r}\""))
                .collect::<Vec<_>>()
                .join(", ");
            let mut text = format!(
                "version = 1\nforbidden_roles = [{forbidden}]\nwatcher = \"{}\"\n",
                self.watcher
            );
            for t in &self.tunnels {
                text.push_str(&t.render());
            }
            for l in &self.launchers {
                text.push_str(&l.render());
            }
            text.push_str(&format!(
                "\n[ports]\nfirst = {}\nlast = {}\n",
                self.ports.0, self.ports.1
            ));
            text
        }

        fn policy(&self) -> Policy {
            policy::parse(&self.render()).unwrap_or_else(|e| {
                panic!("the test document is invalid ({e:?}):\n{}", self.render())
            })
        }

        fn tunnel(&mut self, id: &str) -> &mut T {
            self.tunnels.iter_mut().find(|t| t.id == id).unwrap()
        }

        fn launcher(&mut self, name: &str) -> &mut L {
            self.launchers.iter_mut().find(|l| l.name == name).unwrap()
        }
    }

    /// Two staging tunnels (one read through a read-only user, one write), one
    /// production read, and two launchers.
    fn base() -> Doc {
        let mut write = T::staging("staging-b");
        write.access = "write".into();
        write.ro = false;
        write.ttl = Some(1800);
        Doc {
            watcher: "enforce".into(),
            forbidden: vec!["example-admin-role".into()],
            ports: (21000, 21009),
            tunnels: vec![
                T::staging("staging-a"),
                write,
                T::production("production-a"),
            ],
            launchers: vec![
                L::new("launcher-one", '0', &["staging-a", "staging-b"]),
                L::new("launcher-two", '1', &["staging-a"]),
            ],
        }
    }

    /// Whatever the case, a Changed entry names its facets, an Unchanged one
    /// names none, and facets are sorted and never repeated.
    fn check_shape(d: &PolicyDiff) {
        for t in &d.tunnels {
            assert!(
                t.aspects.windows(2).all(|w| w[0] < w[1]),
                "tunnel {} aspects not sorted/unique: {:?}",
                t.id,
                t.aspects
            );
            match t.change {
                EntryChange::Changed => {
                    assert!(!t.aspects.is_empty(), "{} Changed with no aspect", t.id)
                }
                EntryChange::Unchanged => assert!(
                    t.aspects.is_empty(),
                    "{} Unchanged with {:?}",
                    t.id,
                    t.aspects
                ),
                EntryChange::Added => {}
                EntryChange::Removed => panic!("{} is in `tunnels` as Removed", t.id),
            }
        }
        for l in &d.launchers {
            assert!(
                l.aspects.windows(2).all(|w| w[0] < w[1]),
                "launcher {} aspects not sorted/unique: {:?}",
                l.name,
                l.aspects
            );
            match l.change {
                EntryChange::Changed => {
                    assert!(!l.aspects.is_empty(), "{} Changed with no aspect", l.name)
                }
                EntryChange::Unchanged => assert!(
                    l.aspects.is_empty(),
                    "{} Unchanged with {:?}",
                    l.name,
                    l.aspects
                ),
                EntryChange::Added => {}
                EntryChange::Removed => panic!("{} is in `launchers` as Removed", l.name),
            }
        }
    }

    fn between(current: &Doc, candidate: &Doc) -> PolicyDiff {
        let d = diff(Some(&current.policy()), Some(&candidate.policy()));
        check_shape(&d);
        d
    }

    /// The base policy loaded, then `edit` applied to a copy of it.
    fn edited(edit: impl FnOnce(&mut Doc)) -> PolicyDiff {
        let current = base();
        let mut candidate = base();
        edit(&mut candidate);
        between(&current, &candidate)
    }

    fn t<'a>(d: &'a PolicyDiff, id: &str) -> &'a TunnelDiff {
        d.tunnels
            .iter()
            .find(|t| t.id == id)
            .unwrap_or_else(|| panic!("no tunnel {id} in the diff"))
    }

    fn l<'a>(d: &'a PolicyDiff, name: &str) -> &'a LauncherDiff {
        d.launchers
            .iter()
            .find(|l| l.name == name)
            .unwrap_or_else(|| panic!("no launcher {name} in the diff"))
    }

    /// Exactly `expected` tunnels are Changed (with those aspects); every other
    /// tunnel is Unchanged; nothing was removed.
    fn assert_tunnels(d: &PolicyDiff, expected: &[(&str, Vec<TunnelAspect>)]) {
        for entry in &d.tunnels {
            match expected.iter().find(|(id, _)| *id == entry.id) {
                Some((_, aspects)) => {
                    assert_eq!(entry.change, EntryChange::Changed, "{}", entry.id);
                    assert_eq!(&entry.aspects, aspects, "{}", entry.id);
                }
                None => assert_eq!(entry.change, EntryChange::Unchanged, "{}", entry.id),
            }
        }
        assert!(d.removed_tunnels.is_empty());
    }

    fn assert_launchers(d: &PolicyDiff, expected: &[(&str, Vec<LauncherAspect>)]) {
        for entry in &d.launchers {
            match expected.iter().find(|(n, _)| *n == entry.name) {
                Some((_, aspects)) => {
                    assert_eq!(entry.change, EntryChange::Changed, "{}", entry.name);
                    assert_eq!(&entry.aspects, aspects, "{}", entry.name);
                }
                None => assert_eq!(entry.change, EntryChange::Unchanged, "{}", entry.name),
            }
        }
        assert!(d.removed_launchers.is_empty());
    }

    fn assert_everything_unchanged(d: &PolicyDiff) {
        assert_tunnels(d, &[]);
        assert_launchers(d, &[]);
        assert!(d.settings.is_empty(), "settings moved: {:?}", d.settings);
    }

    fn ids(d: &PolicyDiff) -> Vec<&str> {
        d.tunnels.iter().map(|t| t.id.as_str()).collect()
    }

    // ── first load, and a file that is not loadable ──────────────────────────

    #[test]
    fn with_no_policy_loaded_every_candidate_entry_is_added_and_no_setting_is_reported() {
        let cand = base().policy();
        let d = diff(None, Some(&cand));
        assert_eq!(ids(&d), ["staging-a", "staging-b", "production-a"]);
        assert!(d.tunnels.iter().all(|t| t.change == EntryChange::Added));
        assert_eq!(
            d.launchers
                .iter()
                .map(|l| l.name.as_str())
                .collect::<Vec<_>>(),
            ["launcher-one", "launcher-two"]
        );
        assert!(d.launchers.iter().all(|l| l.change == EntryChange::Added));
        assert!(d.removed_tunnels.is_empty() && d.removed_launchers.is_empty());
        assert!(
            d.settings.is_empty(),
            "there is nothing to compare settings with"
        );
    }

    #[test]
    fn with_no_candidate_every_loaded_entry_is_listed_as_removed_in_loaded_order() {
        let cur = base().policy();
        let d = diff(Some(&cur), None);
        assert!(d.tunnels.is_empty() && d.launchers.is_empty());
        assert_eq!(
            d.removed_tunnels,
            ["staging-a", "staging-b", "production-a"]
        );
        assert_eq!(d.removed_launchers, ["launcher-one", "launcher-two"]);
        assert!(d.settings.is_empty());
    }

    #[test]
    fn nothing_loaded_and_no_candidate_is_an_empty_diff() {
        let d = diff(None, None);
        assert!(d.tunnels.is_empty() && d.launchers.is_empty());
        assert!(d.removed_tunnels.is_empty() && d.removed_launchers.is_empty());
        assert!(d.settings.is_empty());
    }

    #[test]
    fn the_same_policy_over_itself_changes_nothing() {
        let d = edited(|_| {});
        assert_eq!(ids(&d), ["staging-a", "staging-b", "production-a"]);
        assert_everything_unchanged(&d);
    }

    // ── (a) a launcher is granted (or loses) a tunnel ────────────────────────

    #[test]
    fn granting_a_launcher_another_tunnel_changes_the_launcher_and_that_tunnel() {
        let d = edited(|c| c.launcher("launcher-two").tunnels.push("staging-b".into()));
        assert_launchers(&d, &[("launcher-two", vec![LauncherAspect::Tunnels])]);
        assert_tunnels(&d, &[("staging-b", vec![TunnelAspect::LauncherSet])]);
        assert!(d.settings.is_empty());
    }

    #[test]
    fn granting_a_launcher_a_production_tunnel_is_visible_on_the_tunnel() {
        let d = edited(|c| {
            c.launcher("launcher-one")
                .tunnels
                .push("production-a".into())
        });
        assert_launchers(&d, &[("launcher-one", vec![LauncherAspect::Tunnels])]);
        assert_tunnels(&d, &[("production-a", vec![TunnelAspect::LauncherSet])]);
    }

    #[test]
    fn taking_a_tunnel_away_from_a_launcher_changes_both_just_the_same() {
        let d = edited(|c| {
            c.launcher("launcher-one")
                .tunnels
                .retain(|t| t != "staging-b")
        });
        assert_launchers(&d, &[("launcher-one", vec![LauncherAspect::Tunnels])]);
        assert_tunnels(&d, &[("staging-b", vec![TunnelAspect::LauncherSet])]);
    }

    #[test]
    fn a_launcher_whose_script_path_or_pin_changed_reports_its_script_not_its_tunnels() {
        let d = edited(|c| c.launcher("launcher-one").sha = "a".repeat(64));
        assert_launchers(&d, &[("launcher-one", vec![LauncherAspect::Script])]);
        assert_tunnels(&d, &[]);

        let d = edited(|c| c.launcher("launcher-two").path = "/abs/path/moved.sh".into());
        assert_launchers(&d, &[("launcher-two", vec![LauncherAspect::Script])]);

        let d = edited(|c| {
            let one = c.launcher("launcher-one");
            one.path = "/abs/path/moved.sh".into();
            one.sha = "b".repeat(64);
        });
        assert_launchers(&d, &[("launcher-one", vec![LauncherAspect::Script])]);
    }

    #[test]
    fn a_launcher_changed_in_script_and_tunnels_lists_script_first() {
        let d = edited(|c| {
            let two = c.launcher("launcher-two");
            two.sha = "c".repeat(64);
            two.tunnels.push("production-a".into());
        });
        assert_eq!(
            l(&d, "launcher-two").aspects,
            [LauncherAspect::Script, LauncherAspect::Tunnels]
        );
    }

    // ── (b) read_only_db_user ────────────────────────────────────────────────

    #[test]
    fn flipping_read_only_db_user_on_a_staging_read_tunnel_is_a_change_to_just_that() {
        let d = edited(|c| c.tunnel("staging-a").ro = false);
        assert_tunnels(&d, &[("staging-a", vec![TunnelAspect::ReadOnlyDbUser])]);
        assert_launchers(&d, &[]);
    }

    #[test]
    fn flipping_read_only_db_user_on_a_staging_write_tunnel_is_a_change_to_just_that() {
        let d = edited(|c| c.tunnel("staging-b").ro = true);
        assert_tunnels(&d, &[("staging-b", vec![TunnelAspect::ReadOnlyDbUser])]);
    }

    // ── (c) where a tunnel connects ──────────────────────────────────────────

    #[test]
    fn repointing_a_tunnel_at_another_account_role_bastion_host_or_port_is_a_target_change() {
        for field in [
            "sso_start_url",
            "sso_region",
            "sso_session",
            "account_id",
            "role_name",
            "region",
            "target",
            "remote_host",
            "remote_port",
        ] {
            let d = edited(|c| repoint(c.tunnel("staging-a"), field));
            assert_tunnels(&d, &[("staging-a", vec![TunnelAspect::Target])]);
            assert!(d.settings.is_empty(), "{field}");
            assert_launchers(&d, &[]);
        }
    }

    /// Move `field` of `t` somewhere else (and nothing more).
    fn repoint(t: &mut T, field: &str) {
        match field {
            "sso_start_url" => t.start_url = "https://example-other.awsapps.com/start".into(),
            "sso_region" => t.sso_region = "us-west-2".into(),
            "sso_session" => t.session = "example-other".into(),
            "account_id" => t.account = "000000000002".into(),
            "role_name" => t.role = "example-other-role".into(),
            "region" => t.region = "us-west-2".into(),
            "target" => t.target = "i-00000000000000002".into(),
            "remote_host" => t.host = "db-other.example.internal".into(),
            "remote_port" => t.port = 5432,
            other => panic!("no such field {other}"),
        }
    }

    #[test]
    fn repointing_a_production_tunnel_is_a_target_change_too() {
        let d = edited(|c| c.tunnel("production-a").account = "000000000003".into());
        assert_tunnels(&d, &[("production-a", vec![TunnelAspect::Target])]);
    }

    #[test]
    fn several_target_fields_changed_at_once_name_the_target_once() {
        let d = edited(|c| {
            let t = c.tunnel("staging-a");
            t.account = "000000000002".into();
            t.role = "example-other-role".into();
            t.host = "db-other.example.internal".into();
        });
        assert_tunnels(&d, &[("staging-a", vec![TunnelAspect::Target])]);
    }

    // ── the other facets of a tunnel ─────────────────────────────────────────

    #[test]
    fn changing_a_tunnels_environment_class_is_a_class_change() {
        // Explicit, equal TTLs, so the class change does not also move the
        // effective TTL (the defaults differ by class).
        let current = {
            let mut b = base();
            b.tunnel("staging-a").ttl = Some(600);
            b
        };
        let mut candidate = current.clone();
        candidate.tunnel("staging-a").class = "production".into();
        let d = between(&current, &candidate);
        assert_tunnels(&d, &[("staging-a", vec![TunnelAspect::Class])]);
    }

    #[test]
    fn a_class_change_that_moves_the_default_ttl_reports_the_ttl_too_in_enum_order() {
        let d = edited(|c| c.tunnel("staging-a").class = "production".into());
        assert_tunnels(
            &d,
            &[("staging-a", vec![TunnelAspect::Class, TunnelAspect::Ttl])],
        );
    }

    #[test]
    fn changing_read_to_write_is_an_access_change() {
        let d = edited(|c| c.tunnel("staging-a").access = "write".into());
        assert_tunnels(&d, &[("staging-a", vec![TunnelAspect::Access])]);
    }

    #[test]
    fn changing_a_tunnels_time_limit_is_a_ttl_change() {
        let d = edited(|c| c.tunnel("staging-a").ttl = Some(1200));
        assert_tunnels(&d, &[("staging-a", vec![TunnelAspect::Ttl])]);
        let d = edited(|c| c.tunnel("staging-b").ttl = Some(900));
        assert_tunnels(&d, &[("staging-b", vec![TunnelAspect::Ttl])]);
        let d = edited(|c| c.tunnel("production-a").ttl = Some(600));
        assert_tunnels(&d, &[("production-a", vec![TunnelAspect::Ttl])]);
    }

    #[test]
    fn spelling_out_the_class_default_time_limit_changes_nothing() {
        let d = edited(|c| c.tunnel("staging-a").ttl = Some(policy::STAGING_DEFAULT_TTL_SECS));
        assert_everything_unchanged(&d);
        let d =
            edited(|c| c.tunnel("production-a").ttl = Some(policy::PRODUCTION_DEFAULT_TTL_SECS));
        assert_everything_unchanged(&d);
        // And dropping an explicit default is just as quiet.
        let mut current = base();
        current.tunnel("staging-a").ttl = Some(policy::STAGING_DEFAULT_TTL_SECS);
        let d = between(&current, &base());
        assert_everything_unchanged(&d);
    }

    #[test]
    fn relabelling_a_tunnel_is_a_label_change() {
        let d = edited(|c| c.tunnel("staging-a").label = "reports database".into());
        assert_tunnels(&d, &[("staging-a", vec![TunnelAspect::Label])]);
    }

    #[test]
    fn a_tunnel_changed_in_many_ways_lists_each_facet_once_in_a_fixed_order() {
        let d = edited(|c| {
            // staging-b: write, no read-only user, ttl 1800, in launcher-one.
            let t = c.tunnel("staging-b");
            t.label = "reports database".into();
            t.ttl = Some(600);
            t.account = "000000000002".into();
            t.host = "db-other.example.internal".into(); // a second target field
            t.ro = true;
            t.access = "read".into();
            c.launcher("launcher-one")
                .tunnels
                .retain(|id| id != "staging-b");
        });
        assert_eq!(
            t(&d, "staging-b").aspects,
            [
                TunnelAspect::Access,
                TunnelAspect::ReadOnlyDbUser,
                TunnelAspect::Target,
                TunnelAspect::Ttl,
                TunnelAspect::LauncherSet,
                TunnelAspect::Label,
            ]
        );
        assert_eq!(t(&d, "staging-b").change, EntryChange::Changed);
    }

    // ── (d) settings ─────────────────────────────────────────────────────────

    #[test]
    fn switching_the_watcher_from_enforce_to_observe_is_a_watcher_setting_change_only() {
        let d = edited(|c| c.watcher = "observe".into());
        assert_eq!(d.settings, [PolicySetting::Watcher]);
        assert_tunnels(&d, &[]);
        assert_launchers(&d, &[]);
    }

    #[test]
    fn switching_the_watcher_back_to_enforce_is_reported_too() {
        let mut current = base();
        current.watcher = "observe".into();
        let d = between(&current, &base());
        assert_eq!(d.settings, [PolicySetting::Watcher]);
    }

    #[test]
    fn adding_or_removing_a_forbidden_role_is_a_forbidden_roles_change() {
        let d = edited(|c| c.forbidden.push("example-other-admin".into()));
        assert_eq!(d.settings, [PolicySetting::ForbiddenRoles]);
        assert_tunnels(&d, &[]);
        let d = edited(|c| c.forbidden.clear());
        assert_eq!(d.settings, [PolicySetting::ForbiddenRoles]);
    }

    #[test]
    fn forbidden_roles_are_compared_as_a_case_insensitive_set() {
        let d = edited(|c| c.forbidden = vec!["EXAMPLE-Admin-Role".into()]);
        assert!(
            d.settings.is_empty(),
            "only the case differs: {:?}",
            d.settings
        );
        let d = edited(|c| {
            c.forbidden = vec!["example-admin-role".into(), "Example-Admin-Role".into()]
        });
        assert!(
            d.settings.is_empty(),
            "a repeat adds nothing: {:?}",
            d.settings
        );

        let mut current = base();
        current.forbidden = vec!["example-a".into(), "example-b".into()];
        let mut candidate = base();
        candidate.forbidden = vec!["example-b".into(), "example-a".into()];
        assert!(
            between(&current, &candidate).settings.is_empty(),
            "order is not a change"
        );
    }

    #[test]
    fn moving_the_local_port_range_is_a_ports_change() {
        let d = edited(|c| c.ports = (22000, 22009));
        assert_eq!(d.settings, [PolicySetting::Ports]);
        let d = edited(|c| c.ports = (21000, 21019));
        assert_eq!(d.settings, [PolicySetting::Ports]);
        assert_tunnels(&d, &[]);
    }

    #[test]
    fn several_settings_changed_at_once_come_in_a_fixed_order() {
        let d = edited(|c| {
            c.ports = (22000, 22009);
            c.forbidden.clear();
            c.watcher = "observe".into();
        });
        assert_eq!(
            d.settings,
            [
                PolicySetting::Watcher,
                PolicySetting::ForbiddenRoles,
                PolicySetting::Ports
            ]
        );
    }

    // ── layout is not meaning ────────────────────────────────────────────────

    #[test]
    fn reordering_tunnels_launchers_and_a_launchers_tunnel_list_changes_nothing() {
        let current = base();
        let mut candidate = base();
        candidate.tunnels.reverse();
        candidate.launchers.reverse();
        candidate.launcher("launcher-one").tunnels.reverse();
        candidate.forbidden.reverse();
        let d = between(&current, &candidate);
        assert_everything_unchanged(&d);
        assert_eq!(
            ids(&d),
            ["production-a", "staging-b", "staging-a"],
            "entries come back in the candidate's order"
        );
        assert_eq!(
            d.launchers
                .iter()
                .map(|x| x.name.as_str())
                .collect::<Vec<_>>(),
            ["launcher-two", "launcher-one"]
        );
    }

    #[test]
    fn whitespace_and_comment_only_edits_of_the_file_change_nothing() {
        let current = base();
        let noisy = current
            .render()
            .replace('\n', "\n\n# a comment about the next line\n")
            .replace(" = ", "   =   ");
        let candidate = policy::parse(&noisy).expect("the noisy text is still a valid policy");
        let d = diff(Some(&current.policy()), Some(&candidate));
        check_shape(&d);
        assert_everything_unchanged(&d);
    }

    // ── added and removed entries ────────────────────────────────────────────

    #[test]
    fn a_new_tunnel_and_a_new_launcher_are_added_and_the_rest_is_unchanged() {
        let d = edited(|c| {
            c.tunnels.push(T::staging("staging-c"));
            c.launchers
                .push(L::new("launcher-three", '2', &["staging-c"]));
        });
        assert_eq!(
            ids(&d),
            ["staging-a", "staging-b", "production-a", "staging-c"]
        );
        assert_eq!(t(&d, "staging-c").change, EntryChange::Added);
        assert_eq!(l(&d, "launcher-three").change, EntryChange::Added);
        for id in ["staging-a", "staging-b", "production-a"] {
            assert_eq!(t(&d, id).change, EntryChange::Unchanged, "{id}");
        }
        assert!(d.removed_tunnels.is_empty() && d.removed_launchers.is_empty());
    }

    #[test]
    fn a_tunnel_and_a_launcher_dropped_from_the_file_are_listed_as_removed() {
        let d = edited(|c| {
            c.tunnels.retain(|t| t.id != "staging-b");
            c.launchers.retain(|l| l.name != "launcher-two");
            c.launcher("launcher-one")
                .tunnels
                .retain(|t| t != "staging-b");
        });
        assert_eq!(ids(&d), ["staging-a", "production-a"]);
        assert_eq!(d.removed_tunnels, ["staging-b"]);
        assert_eq!(d.removed_launchers, ["launcher-two"]);
        assert_eq!(l(&d, "launcher-one").change, EntryChange::Changed);
        assert_eq!(l(&d, "launcher-one").aspects, [LauncherAspect::Tunnels]);
        assert_eq!(
            t(&d, "staging-a").aspects,
            [TunnelAspect::LauncherSet],
            "launcher-two no longer lists it"
        );
        assert_eq!(t(&d, "production-a").change, EntryChange::Unchanged);
    }

    #[test]
    fn removed_entries_keep_the_loaded_policys_order() {
        let d = edited(|c| {
            c.launchers.clear();
            c.tunnels.retain(|t| t.id == "staging-b");
        });
        assert_eq!(d.removed_tunnels, ["staging-a", "production-a"]);
        assert_eq!(d.removed_launchers, ["launcher-one", "launcher-two"]);
    }
}
