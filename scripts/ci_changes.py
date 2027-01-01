#!/usr/bin/env python3
"""Decide which PR-check job groups a set of changed paths can affect.

    git diff -z --name-only --no-renames HEAD^1 HEAD | python3 scripts/ci_changes.py
    # prints exactly eight lines, in this order:
    #   mac=  kit=  ios=  code=  pymac=  rsmac=  bundle=  archive=   (each true|false)

Used by the `changes` job in `.github/workflows/ci.yml`, for a pull request's own changes and for a
push to `main` over everything since the last green run on `main` (scripts/ci_push_base.py). A
dispatch, including the scheduled full run (ci-scheduled-full.yml, every 4 hours when `main` moved,
and nightly), never asks: it runs everything, and is the net for a wrong skip. Eight independent gates:

  * `mac` gates the Mac app shards (and their aggregate `Swift tests (Mac app)`).
  * `kit` gates `Swift tests (NostromoKit)`.
  * `ios` gates `iOS simulator build`.
  * `code` gates the Rust jobs (fmt, clippy, tests) and `Python tooling tests (Linux)`.
  * `pymac` gates `Python tooling tests (macOS-only set)`, the only Python job that needs a macOS
    runner (see "The `pymac` gate" below).
  * `rsmac` gates `Rust macOS (platform code)`, the only Rust job on a macOS runner (see "The
    `rsmac` gate" below).
  * `bundle` gates `Distributed app bundle` (see "The `bundle` and `archive` gates" below).
  * `archive` gates one step of `iOS simulator build`, the unsigned TestFlight archive check. The step
    needs `ios` too, so `archive` alone never starts anything.

A gated job is skipped only when its output is `false`.

Default-run by construction: a path is skippable only if it matches the short
allow-lists below, and a gate runs its jobs when ANY changed path is not
skippable for it. An unknown path, a malformed path or an empty list all mean
"run". Any internal error prints all eight as `true`. Adding a new top-level
directory therefore never silently skips the Mac compile gate or the Rust tests.

Paths that no Swift group reads (all of mac, kit and ios are `false` when ALL
changed paths are in this set):
  * `docs/**` and `.claude/**`
  * `src/**`, `build.rs`, `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`
  * `tests/**/*.rs` outside `tests/fixtures/`
  * Python test suites: every path with at least three segments under `tests/`
    whose second segment is not `fixtures` (`tests/ios_policy/test_x.py`,
    `tests/ci_remote/fixtures/run.json`), and `tests/<name>.py` directly in `tests/`.
    No Swift file and no script a Swift job runs reads a `tests/<suite>/` path. Other
    files directly in `tests/` (`tests/cases.json`, `tests/README.md`) and the bare
    `tests` stay non-skippable.
  * `.gitignore` (the exact root path; `macOS/.gitignore` is NOT carved out). `README.md` is
    deliberately NOT here: a Swift test names it as string data in a file that uses `#filePath`, and
    the drift scanner (which is not weakened) counts that as a read.
  * The scripts on `_SCRIPTS_NOT_READ_BY_SWIFT`, an EXPLICIT list of exact `scripts/` files and
    `scripts/<dir>/` prefixes (see "Scripts" below). A script on no list runs every Swift group.

Scripts. `_SWIFT_JOB_SCRIPTS` names the scripts the Swift jobs run or read (this gate, `mac_shards.py`,
`ci_mac_aggregate.py`, `build-identity.sh`, `ci_watchos_sdk.sh`, `ios_archive_check.py`, `ios_without_watch.py`, the runner-pool
step's `ci_mac_runner.py` and `selfhosted/trust.py`, and `ci_push_base.py` with its `ci_main_runs.py`); they are never
skippable. The classifier does not decide from that set: it skips a script only when it is on
`_SCRIPTS_NOT_READ_BY_SWIFT`. The rule is NOT "`scripts/**` minus a keep-list": a new script, a new
directory, `scripts/__pycache__/...`, a lookalike (`Scripts/x`, `scripts/ci_remote.py.bak`) and a bare
`scripts/qa` (no slash) are unknown and run every Swift group until someone lists them.
tests/ci_policy/test_ci_changes.py derives the scripts the Swift jobs run (ci.yml, Makefile recipes, both
Xcode projects, both Package.swift, transitive references) and fails if one is on the skippable list.
`code`, `pymac` and `rsmac` do not change: a script still runs the Python jobs and, where it did, the Rust one.

Fixtures (`tests/fixtures/**`) are keyed by their first segment under
`tests/fixtures/` (`tests/fixtures/standup/copy/x.txt` -> `standup`; a file directly in
`tests/fixtures/` is its own key, `work_query_cases.json`). Only Swift files read
fixtures (Rust and Python readers are covered by `code`, which any `tests/` path keeps on):
  * `_FIXTURE_READERS = {key: groups}`: the key is skippable for every group NOT in its set.
    The groups are those of the Swift files that read the key: `macOS/` -> mac, `iOS/` -> ios,
    `Shared/NostromoKit/Tests/` -> kit, any other `Shared/` file -> all three.
  * `_FIXTURES_NOT_READ_BY_SWIFT`: keys no Swift file reads; skippable for all three.
  * Any key in neither constant, the bare `tests/fixtures` and malformed paths keep all
    three groups on. A NEW fixture directory therefore needs no change anywhere (it runs
    every Swift job). To get the saving, add one line to `_FIXTURE_READERS`, e.g.
        "keep_awake": frozenset(("mac",)),
    or add the key to `_FIXTURES_NOT_READ_BY_SWIFT`.

Per-group app-area rules, on top of that list (prefix matching is case-sensitive
and needs the slash: `ios/x`, `iOSX/y`, `macOSfoo` and a bare `iOS` are unknown):
  * `mac` skips `iOS/**`, except the files a Mac test reads by path
    (`_MAC_READS_FROM_IOS`), and `macOS/icon/**` (`_MAC_SKIPPABLE_PREFIXES`: the icon sources, read only by
    the `make mac-icon` developer command and a Python test; the generated catalogs live elsewhere).
  * `kit` skips `macOS/**` and `iOS/**`, except the files a Kit test reads by path
    (`_KIT_READS_FROM_APPS`).
  * `ios` skips `macOS/**` (`_IOS_READS_FROM_MAC` is empty).
`Shared/**` is never skippable: it is compiled into every target. Neither Xcode
project references anything outside its own directory except
`../Shared/NostromoKit`, and the iOS hosted tests read no repo files.

The one cross-area read that cannot be a carve-out is the quota-gate scan over
`iOS/**/*.swift`; it was ported to `tests/ios_policy/test_ios_no_quota_gate_wire_verb.py`
(Python, runs for every change), so an iOS-only change does not need the Mac shards.

Truth table (changed paths -> mac kit ios code):
  macOS/Nostromo/UI/X.swift + docs/a.md          T F F T
  iOS/Nostromo/Views/ActGrantSheet.swift         F F T T
  macOS/Nostromo/A.swift + iOS/Nostromo/B.swift  T F T T
  Shared/NostromoKit/Sources/.../Wire.swift      T T T T
  src/lib.rs (Rust only)                         F F F T
  docs/ci.md (docs only)                         F F F F
  iOS/Nostromo/Views/PerriView.swift             T F T T   (Mac test reads it)
  macOS/Nostromo/UI/MotherJobGrouping.swift      T T F T   (Kit test reads it)
  empty list, malformed paths                    T T T T
  tests/ios_policy/test_x.py (Python suite)      F F F T
  tests/fixtures/standup/wire/x.json             T F F T   (only Mac tests read standup)
  tests/fixtures/a2ui/x.json                     T T F T
  tests/fixtures/keep_awake/x.json (unclassified) T T T T
  tests/fixtures/huey/x.json (no Swift reader)   F F F T
  scripts/ci_remote.py, scripts/qa/lib/x.sh      F F F T   (no Swift job runs them)
  scripts/mac_shards.py, scripts/new_one.py      T T T T   (a Swift job runs it / unlisted)
  macOS/icon/nostromo-icon.svg                   F F F T
  .gitignore                                     F F F T
  README.md                                      T T T T

Paths that cannot be read by a Rust or Python test (`code=false` when ALL
changed paths are in this set):
  * `docs/**` and `.claude/**`, EXCEPT the docs the Rust tests read
    (`docs/terminal.md`, `docs/mcp/tools.md`: tests/terminal_agent_guide_docs.rs
    and tests/terminal_staging_tools.rs; `docs/mcp/panes.md`: tests/pane_own_focus.rs), and the doc the Python
    tests read (`docs/release-mac.md`: tests/mac_release), which stay non-skippable.
Nothing else: not `README.md`, not `scripts/`, not tests, not workflows (the script, icon and `.gitignore`
carve-outs above are for the three Swift groups only).

`tests/ci_policy/test_ci_changes.py` scans the Swift sources and the Rust and
Python tests and fails if one starts reading a path an allow-list skips for the
reading file's own group, so the lists cannot drift out from under the tests. For
fixtures it derives `{key: reading groups}` from the Swift sources and fails when a
file reads a key that is classified WITHOUT that file's group (its message says which
line to change). A Swift read of an unclassified key is not a failure: unclassified
keys keep every group on. Swift reads of a `tests/<suite>/` path are violations too.

The `pymac` gate. `Python tooling tests (macOS-only set)` runs only the tests registered in
`tests/python_platforms.py` (`MACOS_ONLY`), which need macOS. `pymac` is `false` only when EVERY
changed path is in this short skippable set:
  * everything the Swift gates skip for all groups (`docs/**`, `.claude/**`, `src/**`, Cargo and
    toolchain files, `tests/**/*.rs` outside fixtures);
  * `macOS/Nostromo/**`, `macOS/NostromoTests/**`, `macOS/Nostromo.xcodeproj/**`, `iOS/**`, `Shared/**`;
  * `tests/fixtures/**`;
  * `tests/<suite>/**` and `scripts/<x>/tests/**` of every Python suite with NO `MACOS_ONLY` key
    (`_PYMAC_SUITES` lists the suites WITH keys; tests/ci_policy/test_python_platforms.py asserts
    it equals the registry's suites).
Everything else keeps it on: `scripts/**` (the Swift gates' script carve-out does not touch it), `bin/**`, `Makefile`, `.github/**`, `macOS/scripts/**`
(the awk and shell script under test), `macOS/ci/**`, `macOS/signing/**`, `macOS/icon/**`,
`tests/<registered suite>/**`, `tests/python_platforms.py`, other root files, `dist/`, `infra/`.
`pymac` implies `code`: a path that keeps `pymac` on is never `docs/**` or `.claude/**` content that `code`
skips (the truth-table tests check it on every row), so the macOS job never runs without the Linux one.
The classifier stays standalone and never imports `tests/`. A policy test fails if a registered
test starts reading a path this gate skips.

The `rsmac` gate. `Rust macOS (platform code)` compiles every target for macOS (clippy) and runs the
tests of the files that hold platform-specific Rust (`target_os` / `target_vendor` cfgs;
`cfg(unix)` is true on Linux and macOS alike and does not count). `rsmac` is `true` when ANY
changed path is relevant:
  1. it is in `_RUST_PLATFORM_FILES` or `_RUST_MACOS_RUN_EXTRA`;
  2. it is a `.rs` file under `src/` or `tests/` that exists in the checkout and whose text matches
     `has_platform_cfg` (a new, unlisted platform file runs the job before anyone lists it); a read
     error other than "does not exist" counts as relevant;
  3. it is `Cargo.toml`, `Cargo.lock`, `build.rs`, `rust-toolchain.toml` or under `.cargo/`;
  4. it is the job's own wiring or unknown: `.github/**`, `scripts/ci_changes.py`,
     `scripts/ci_rust_macos.py`, `.config/**`, other root files, any unnamed top-level directory.
Skippable: `docs/**`, `.claude/**`, `macOS/**`, `iOS/**`, `Shared/**`, `tests/fixtures/**`,
`bin/**`, `dist/**`, other `scripts/**`, Python suite paths, and any other `.rs` (or other) file
under `src/` or `tests/`. `tests/ci_policy/test_ci_changes.py` derives the platform files from the
tree and fails when one is missing from `_RUST_PLATFORM_FILES`.
It does NOT catch: a change to an unlisted file that breaks a listed macOS branch (the scheduled full
run on `main`, where every output is `true`, is the net), nor behaviour that differs on macOS in
code with no platform cfg (POSIX code), beyond `tests/run_orphan_sweep.rs`.

The `bundle` and `archive` gates. Both jobs re-check, in a Release build, what a change to packaging
can break; ordinary source is compiled and tested by the other jobs. A gate is `false` only when EVERY
changed path is on its explicit skippable list and is not one of its triggers.
  * `bundle` triggers: `build.rs`, `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, `.cargo/**`,
    `src/bin/**`, `Makefile`, `scripts/build-identity.sh`, the two bundle scripts, the Mac project,
    launch agent, `Info.plist` and signing files. `src/**` outside `src/bin/` is deliberately not one:
    it would put a 52-minute macOS job on every Rust change. What that can miss (release-only code, a
    link-time-optimisation failure) the next scheduled full run finds. To change that, add
    "src/" to `_BUNDLE_TRIGGER_PREFIXES`.
  * `archive` triggers: the iOS project, `Version.xcconfig`, every `Info.plist`, `*.entitlements` and
    `PrivacyInfo.xcprivacy` under `iOS/`, `Package.swift` and `PrivacyInfo.xcprivacy` under `Shared/`,
    and the archive and TestFlight scripts.
  * Both: `.github/**` and the scripts that decide what runs (`_GATE_WIRING_SCRIPTS`).
Truth table (changed paths -> bundle archive):
  macOS/Nostromo/UI/X.swift                      F F
  iOS/Nostromo/Views/Y.swift                     F F
  iOS/Nostromo/Info.plist                        F T
  src/lib.rs                                     F F
  src/bin/nostromd.rs                            T F
  Cargo.lock                                     T F
  macOS/Nostromo.xcodeproj/project.pbxproj       T F
  macOS/scripts/verify-bundle.sh                 T F
  Makefile                                       T F   (the archive step runs no make target)
  .github/workflows/ci.yml                       T T
  docs/ci.md                                     F F
  scripts/testflight.sh                          F T
  README.md, an unknown path, an empty list      T T

Pass `--no-renames` to git: a rename is then two paths (old and new), so moving a
file out of `macOS/` into `docs/` still counts the deleted `macOS/` path.

Standard library only; Python 3.9+.
"""

import re
import sys

# Not read by any Swift build or test.
_SWIFT_SKIPPABLE_PREFIXES = ("docs/", ".claude/", "src/")
_SWIFT_SKIPPABLE_FILES = frozenset(
    ("build.rs", "Cargo.toml", "Cargo.lock", "rust-toolchain.toml")
)
_FIXTURES_PREFIX = "tests/fixtures/"

# Root files that no build or test step of a Swift job reads. Exact paths only: `macOS/.gitignore` is
# NOT carved out, `.gitignore.bak` is unknown. `README.md` is deliberately NOT here: its name appears as
# string data in TranscriptLinkPolicyTests, a file with `#filePath` (an XCTest `file:` default), which the
# drift scanner in tests/ci_policy/test_ci_changes.py counts as a repo read, and that scanner is not
# weakened to say otherwise. A README change keeps every Swift job on.
_SWIFT_SKIPPABLE_ROOT_FILES = frozenset((".gitignore",))

# The scripts a Swift job runs or reads. Documentation plus the anchor of the drift guard in
# tests/ci_policy/test_ci_changes.py, which derives the same set from ci.yml, the make recipes, both
# project run-script phases and both Package.swift, and fails if one of these is skippable. The classifier
# does not decide from this set: it never skips a script that is not on the list below.
_SWIFT_JOB_SCRIPTS = frozenset(
    (
        "scripts/ci_changes.py",  # the gate itself: a change to it must run everything
        "scripts/mac_shards.py",  # `make mac-test SHARD=n` (shard args) and the shard report step
        "scripts/ci_mac_aggregate.py",  # `Swift tests (Mac app)`, which runs even when mac is false
        "scripts/build-identity.sh",  # run-script phase of both Xcode projects
        "scripts/ci_watchos_sdk.sh",  # Kit and iOS jobs: SDK check, `--kit-decision`
        "scripts/ios_archive_check.py",  # iOS job: archive and entitlements checks
        "scripts/ios_without_watch.py",  # iOS job: the copy of the project without the watch app
        "scripts/ci_mac_runner.py",  # the `changes` job's pool step picks every macOS job's runner
        "scripts/selfhosted/trust.py",  # the pool step's rules (imported by ci_mac_runner.py)
        "scripts/ci_push_base.py",  # the `changes` job: what a push to main is compared with
        "scripts/ci_main_runs.py",  # imported by ci_push_base.py
    )
)

# Scripts no Swift job runs or reads: skippable for all three Swift groups. An EXPLICIT allow-list, never
# "everything under scripts/ except a keep-list": a new script, a lookalike and `scripts/__pycache__/...`
# are on no list and run every Swift job until someone adds them here. An entry ending in `/` is a
# directory prefix (the slash is required: bare `scripts/qa` is unknown). The guard in
# tests/ci_policy/test_ci_changes.py fails when a script a Swift job runs is listed here (remove it
# from this list) and when an entry no longer exists in the tree.
_SCRIPTS_NOT_READ_BY_SWIFT = frozenset(
    (
        "scripts/ExportOptions.plist",
        "scripts/ci_main_alert.py",
        "scripts/ci_main_unverified.py",
        "scripts/ci_pool_watchdog.py",
        "scripts/ci_python_skips.py",
        "scripts/ci_remote.py",
        "scripts/ci_rerun_lost_runners.py",
        "scripts/ci_rust_macos.py",
        "scripts/ci_rust_shards.py",
        "scripts/ci_rust_test_filter.py",
        "scripts/ci_scheduled_full.py",
        "scripts/doctor-preflight.sh",
        "scripts/install-operator-app.sh",
        "scripts/mother-contract.py",
        "scripts/probe-ask-user-question.py",
        "scripts/probe-midturn-stdin.py",
        "scripts/python-test-parallel.sh",
        "scripts/python_test_select.py",
        "scripts/rust_test_hang_loop.sh",
        "scripts/sign-operator-app.sh",
        "scripts/testflight.sh",
        "scripts/vendor-a2ui.sh",
        "scripts/write-operator-pin.sh",
        "scripts/debug/",
        "scripts/gates/",
        "scripts/lib/",
        "scripts/qa/",
        "scripts/tracker/",
    )
)

# Not read by the Mac shards: the icon sources (`make mac-icon`, a developer command, and the Python test
# tests/ios_policy/test_app_icon_assets.py, which `code` runs). The generated catalogs live under
# macOS/Nostromo/ and iOS/, which stay non-skippable. Kit and iOS already skip all of macOS/.
_MAC_SKIPPABLE_PREFIXES = ("macOS/icon/",)

# Fixture key (first segment under tests/fixtures/) -> the Swift job groups whose tests read it.
# tests/ci_policy/test_ci_changes.py derives this from the Swift sources and fails if a file reads
# a key listed here without its group. Keys in neither this map nor the set below run every group.
_FIXTURE_READERS = {
    "a2ui": frozenset(("mac", "kit")),
    "act": frozenset(("mac", "kit")),
    "approvals": frozenset(("kit",)),
    "authored_prs": frozenset(("kit",)),
    "background-activity": frozenset(("kit",)),
    "command_offers": frozenset(("mac",)),
    "device-admin": frozenset(("mac", "kit")),
    "env_access": frozenset(("mac",)),
    "fred": frozenset(("mac", "kit")),
    "focus_activity": frozenset(("kit",)),
    "hosts": frozenset(("mac", "kit")),
    "mother-contract": frozenset(("mac", "kit")),
    "mother-v2": frozenset(("mac", "kit")),
    "perri_decisions": frozenset(("mac",)),
    "perri_queue": frozenset(("mac", "kit")),
    "push-detail": frozenset(("kit",)),
    "push-vocab": frozenset(("kit",)),
    "run_command": frozenset(("mac",)),
    "session_autostart": frozenset(("mac", "kit")),
    "session_queue": frozenset(("mac",)),
    "standup": frozenset(("mac",)),
    "terminal_staging": frozenset(("mac", "kit")),
    "tracker": frozenset(("mac", "kit")),
    "voice": frozenset(("kit",)),
    "watch": frozenset(("kit",)),
    "work_query_cases.json": frozenset(("mac",)),
}

# Fixture keys no Swift file reads (comments and wire tags are not reads): skippable for all three
# groups. Enforced by tests/ci_policy/test_ci_changes.py: no Swift file may start reading one.
_FIXTURES_NOT_READ_BY_SWIFT = frozenset(
    (
        "auth_failure",
        "ecs",
        "fake-aws",
        "focus_layout_clamped.json",
        "focus_layout_split.json",
        "huey",
        "instructions_base.txt",
        "mcp_fred_mailbox.json",
        "mcp_perri_queue.json",
        "merged_turns",
        "model_catalog_initialize.json",
        "mother_headless_jobs.json",
        "mother_list.json",
        "perri_curation",
        "perri_review_rules",
        "presence",
        "push-items",
        "sensitive_text",
        "slack",
        "terminal_text",
        "transcript",
    )
)

# A Swift test in one area that reads a file of another area by path keeps that exact file
# non-skippable for the reading group. tests/ci_policy/test_ci_changes.py (drift guard) fails if a
# new cross-area read appears.
_MAC_READS_FROM_IOS = frozenset(("iOS/Nostromo/Views/PerriView.swift",))  # PaneContentViewForEachIdentityTests
_KIT_READS_FROM_APPS = frozenset(
    (
        "macOS/Nostromo/UI/MotherJobGrouping.swift",  # QueueStateGroupsTests
        "iOS/Nostromo/Views/ApprovalCardView.swift",  # ApprovalBidiTests: no request text drawn unforced
        "iOS/Nostromo/Views/ApprovalReaderView.swift",  # ApprovalBidiTests
        "iOS/NostromoTV",  # TvOSSurfaceTests scans this whole directory (the TV target) for senders; TvThemeContrastTests reads Wall/
        "iOS/Nostromo/Views/HostedChatView.swift",  # ComposerDraftIsolationTests: source-scan guard
        "iOS/Nostromo/Views/HostedChatComposer.swift",  # ComposerDraftIsolationTests
    )
)
# Rust files a Kit test reads by path, to pin the phone's rules against the daemon's
# (ApprovalTabAndSignedToolTests): a change to either must run the Kit tests.
_KIT_READS_FROM_SRC = frozenset(("src/approvals/device.rs", "src/approvals/display.rs"))
_IOS_READS_FROM_MAC = frozenset()

# Not read by any Rust or Python test.
_CODE_SKIPPABLE_PREFIXES = ("docs/", ".claude/")
# Docs that Rust tests read (include/read_to_string of these paths): never skippable.
_CODE_READ_DOCS = frozenset(("docs/terminal.md", "docs/mcp/tools.md", "docs/mcp/panes.md", "docs/release-mac.md"))


# Python suites that hold a MACOS_ONLY key in tests/python_platforms.py. Kept here (the classifier
# never imports tests/); tests/ci_policy/test_python_platforms.py asserts it equals the registry's suites.
_PYMAC_SUITES = ("tests/operator_pin", "tests/restart_guard", "tests/transcript_load")
# Prefixes of the Swift sources and project the macOS-only Python tests never read.
_PYMAC_SKIPPABLE_PREFIXES = (
    "macOS/Nostromo/",
    "macOS/NostromoTests/",
    "macOS/Nostromo.xcodeproj/",
    "iOS/",
    "Shared/",
    "tests/fixtures/",
)

# A target_os / target_vendor test in any cfg form: #[cfg(...)], #![cfg(...)], #[cfg_attr(...)], cfg!(...),
# [target.'cfg(...)'.dependencies]. `unix` / `target_family` are deliberately NOT matched: true on Linux and macOS alike.
_PLATFORM_CFG_RE = re.compile(r'\btarget_(?:os|vendor)\s*=\s*"')

# Rust files with a platform cfg (or gated by a parent's cfg'd `mod`). The guard in
# tests/ci_policy/test_ci_changes.py derives the set from the tree and fails if one is missing here.
_RUST_PLATFORM_FILES = frozenset(
    (
        "src/bin/nostromd.rs",
        "src/data/google_client.rs",
        "src/data/keep_awake/macos.rs",
        "src/data/keep_awake/mod.rs",
        "src/data/slack/keychain.rs",
        "src/data/slack/mod.rs",
        "src/env_access/watcher.rs",
        "src/ipc/memory_pressure.rs",
        "src/ipc/orphans.rs",
        "src/ipc/peer_verify.rs",
        "src/ipc/task_output.rs",
        "src/terminal/session.rs",
        "src/visuals/encode.rs",
        "src/visuals/path_policy.rs",
        "tests/act_perri.rs",
        "tests/agent_visuals_encode.rs",
        "tests/graph_browser_sign_in.rs",
        "tests/graph_connect_timeout.rs",
        "tests/linux_startup.rs",
        "tests/peer_code_identity_macos.rs",
        "tests/perri_auto.rs",
        "tests/ws_heartbeat.rs",
    )
)

# Tests with no platform cfg that are run on macOS for their behaviour.
_RUST_MACOS_RUN_EXTRA = {
    "tests/env_access_watcher.rs": "the tunnel watcher against real processes: the libproc snapshot, KERN_PROCARGS2 and kills of its own children",
    "tests/run_orphan_sweep.rs": "calls orphans::boot_id() on the host and kills process groups: the macOS boot-id path",
    "tests/support/run_rig.rs": "helper module of run_orphan_sweep.rs",
}

_RSMAC_ROOT_FILES = frozenset(("Cargo.toml", "Cargo.lock", "build.rs", "rust-toolchain.toml"))
_RSMAC_OWN_SCRIPTS = frozenset(("scripts/ci_changes.py", "scripts/ci_rust_macos.py"))
_RSMAC_SKIPPABLE_PREFIXES = ("docs/", ".claude/", "macOS/", "iOS/", "Shared/", "tests/fixtures/", "bin/", "dist/")

# The `bundle` and `archive` gates. Every list is an explicit allow-list or trigger list: a path on none
# of them keeps the gate on. A trigger wins over a skippable prefix.
_GATE_WIRING_SCRIPTS = (
    "scripts/ci_changes.py",
    "scripts/ci_mac_runner.py",
    "scripts/selfhosted/trust.py",
    "scripts/ci_push_base.py",
    "scripts/ci_main_runs.py",
)
_BUNDLE_TRIGGER_FILES = frozenset(
    (
        "build.rs",
        "Cargo.toml",
        "Cargo.lock",
        "rust-toolchain.toml",
        "Makefile",
        "macOS/Nostromo/Info.plist",
        "macOS/scripts/bundle-daemon.sh",
        "macOS/scripts/verify-bundle.sh",
        "scripts/build-identity.sh",
    )
    + _GATE_WIRING_SCRIPTS
)
_BUNDLE_TRIGGER_PREFIXES = (
    ".cargo/",
    ".github/",
    "src/bin/",
    "macOS/LaunchAgents/",
    "macOS/Nostromo.xcodeproj/",
    "macOS/signing/",
)
_BUNDLE_SKIPPABLE_PREFIXES = (
    "docs/",
    ".claude/",
    "src/",
    "tests/",
    "iOS/",
    "Shared/",
    "macOS/Nostromo/",
    "macOS/NostromoTests/",
    "macOS/ci/",
    "macOS/icon/",
    "macOS/scripts/testdata/",
)
_BUNDLE_SKIPPABLE_FILES = frozenset(
    (
        ".gitignore",
        "macOS/scripts/launch-smoke-validate.sh",
        "macOS/scripts/ps-time-seconds.awk",
        "macOS/scripts/transcript-load-report.py",
        "macOS/scripts/transcript-load-test.sh",
        "scripts/ci_mac_aggregate.py",
        "scripts/ci_watchos_sdk.sh",
        "scripts/ios_archive_check.py",
        "scripts/ios_without_watch.py",
        "scripts/mac_shards.py",
    )
)
_ARCHIVE_TRIGGER_FILES = frozenset(
    (
        "iOS/Version.xcconfig",
        "scripts/ExportOptions.plist",
        "scripts/build-identity.sh",
        "scripts/ios_archive_check.py",
        "scripts/ios_without_watch.py",
        "scripts/testflight.sh",
    )
    + _GATE_WIRING_SCRIPTS
)
_ARCHIVE_TRIGGER_PREFIXES = (".github/", "iOS/Nostromo.xcodeproj/")
# Not read by the archive step, which calls xcodebuild itself. The iOS gate keeps it on for `make ios-test`.
_ARCHIVE_SKIPPABLE_FILES = frozenset(("Makefile",))


def has_platform_cfg(text):
    return _PLATFORM_CFG_RE.search(text) is not None


def parse_nul_separated(data):
    """Split `git diff -z --name-only` output into paths."""
    text = data.decode("utf-8", errors="surrogateescape")
    return [p for p in text.split("\0") if p != ""]


def mac_jobs_needed(paths):
    """True unless every path is provably irrelevant to the Mac shards."""
    return _needed(paths, _mac_skippable)


def kit_jobs_needed(paths):
    """True unless every path is provably irrelevant to the NostromoKit tests."""
    return _needed(paths, _kit_skippable)


def ios_jobs_needed(paths):
    """True unless every path is provably irrelevant to the iOS simulator build."""
    return _needed(paths, _ios_skippable)


def swift_jobs_needed(paths):
    """True unless every path is provably irrelevant to every Swift job."""
    return mac_jobs_needed(paths) or kit_jobs_needed(paths) or ios_jobs_needed(paths)


def code_jobs_needed(paths):
    """True unless every path is provably irrelevant to the Rust and Python jobs."""
    if not paths:
        return True
    return not all(_code_skippable(p) for p in paths)


def pymac_jobs_needed(paths):
    """True unless every path is provably irrelevant to the macOS-only Python tests."""
    return _needed(paths, _pymac_skippable)


def rsmac_jobs_needed(paths, read=None):
    """True unless every path is provably irrelevant to the Rust macOS job.

    `read(path)` returns the file's text (default: open it relative to the cwd) and raises
    FileNotFoundError for a missing (deleted) file.
    """
    if not paths:
        return True
    reader = read or _read_text
    return not all(_rsmac_skippable(p, reader) for p in paths)


def bundle_jobs_needed(paths):
    """True unless every path is provably irrelevant to `Distributed app bundle`."""
    return _needed(paths, _bundle_skippable)


def archive_jobs_needed(paths):
    """True unless every path is provably irrelevant to the unsigned TestFlight archive check."""
    return _needed(paths, _archive_skippable)


def _read_text(path):
    with open(path, encoding="utf-8", errors="replace") as f:
        return f.read()


def _needed(paths, skippable):
    if not paths:
        return True
    return not all(skippable(p) for p in paths)


def _is_plain_repo_path(path):
    if not path or path.startswith("/") or "\\" in path:
        return False
    segments = path.split("/")
    # `.` and `..` segments, and empty ones (`docs//x`, leading `./`), mean the
    # path is not a plain repo-relative name: do not reason about it.
    return not any(s in ("", ".", "..") for s in segments)


def _fixture_key(path):
    """The first segment under `tests/fixtures/`, or None if `path` is not under it."""
    if not _is_plain_repo_path(path) or not path.startswith(_FIXTURES_PREFIX):
        return None
    return path[len(_FIXTURES_PREFIX) :].split("/", 1)[0]


def _python_suite_path(path):
    """A path in a `tests/<suite>/` directory (suite is not `fixtures`) or a `tests/<name>.py`."""
    segments = path.split("/")
    if segments[0] != "tests":
        return False
    if len(segments) >= 3:
        return segments[1] != "fixtures"
    return len(segments) == 2 and segments[1].endswith(".py")


def _script_not_read_by_swift(path):
    """An exact file or a `scripts/<dir>/` member of the explicit allow-list (never a guess)."""
    if path in _SCRIPTS_NOT_READ_BY_SWIFT:
        return True
    return any(e.endswith("/") and path.startswith(e) for e in _SCRIPTS_NOT_READ_BY_SWIFT)


def _common_skippable(group, path):
    """Paths no Swift job of `group` reads, before the app-area rules."""
    if path in _KIT_READS_FROM_SRC:
        return group != "kit"
    if path in _SWIFT_SKIPPABLE_FILES or path.startswith(_SWIFT_SKIPPABLE_PREFIXES):
        return True
    if path in _SWIFT_SKIPPABLE_ROOT_FILES or _script_not_read_by_swift(path):
        return True
    if not path.startswith("tests/"):
        return False
    key = _fixture_key(path)
    if key is not None:
        if key in _FIXTURES_NOT_READ_BY_SWIFT:
            return True
        return key in _FIXTURE_READERS and group not in _FIXTURE_READERS[key]
    return _python_suite_path(path) or path.endswith(".rs")


def _skippable_for(group, path):
    if not _is_plain_repo_path(path):
        return False
    if _common_skippable(group, path):
        return True
    if group == "mac":
        if path.startswith(_MAC_SKIPPABLE_PREFIXES):
            return True
        return path.startswith("iOS/") and path not in _MAC_READS_FROM_IOS
    if group == "kit":
        return (
            path.startswith(("macOS/", "iOS/"))
            and not any(path == read or path.startswith(read + "/") for read in _KIT_READS_FROM_APPS)
        )
    return path.startswith("macOS/") and path not in _IOS_READS_FROM_MAC


def _mac_skippable(path):
    return _skippable_for("mac", path)


def _kit_skippable(path):
    return _skippable_for("kit", path)


def _ios_skippable(path):
    return _skippable_for("ios", path)


def _code_skippable(path):
    if not _is_plain_repo_path(path):
        return False
    if path in _CODE_READ_DOCS:
        return False
    return path.startswith(_CODE_SKIPPABLE_PREFIXES)


def _pymac_skippable(path):
    if not _is_plain_repo_path(path):
        return False
    if path in _SWIFT_SKIPPABLE_FILES or path.startswith(_SWIFT_SKIPPABLE_PREFIXES):
        return True
    if path.startswith(_PYMAC_SKIPPABLE_PREFIXES):
        return True
    if path.startswith("tests/") and path.endswith(".rs") and not path.startswith(_FIXTURES_PREFIX):
        return True
    if any(path.startswith(suite + "/") for suite in _PYMAC_SUITES):
        return False
    segments = path.split("/")
    if segments[0] == "tests":
        return len(segments) >= 3  # another suite's directory (fixtures were handled above)
    return len(segments) >= 4 and segments[0] == "scripts" and segments[2] == "tests" and (
        "/".join(segments[:3]) not in _PYMAC_SUITES
    )


def _rsmac_skippable(path, read):
    if not _is_plain_repo_path(path):
        return False
    if path in _RUST_PLATFORM_FILES or path in _RUST_MACOS_RUN_EXTRA:
        return False
    if path in _RSMAC_ROOT_FILES or path.startswith(".cargo/") or path in _RSMAC_OWN_SCRIPTS:
        return False
    if path.startswith(_RSMAC_SKIPPABLE_PREFIXES) or path.startswith("scripts/"):
        return True
    if path.split("/")[0] not in ("src", "tests"):
        return False  # .github, .config, root files, unknown directories
    if path.endswith(".rs"):
        try:
            return not has_platform_cfg(read(path))
        except FileNotFoundError:
            return True
        except Exception:
            return False
    return True


def _bundle_skippable(path):
    if not _is_plain_repo_path(path):
        return False
    if path in _BUNDLE_TRIGGER_FILES or path.startswith(_BUNDLE_TRIGGER_PREFIXES):
        return False
    return (
        path in _BUNDLE_SKIPPABLE_FILES
        or path.startswith(_BUNDLE_SKIPPABLE_PREFIXES)
        or _script_not_read_by_swift(path)
    )


def _is_archive_trigger(path):
    if path in _ARCHIVE_TRIGGER_FILES or path.startswith(_ARCHIVE_TRIGGER_PREFIXES):
        return True
    name = path.rsplit("/", 1)[-1]
    if path.startswith("iOS/"):
        return name in ("Info.plist", "PrivacyInfo.xcprivacy") or name.endswith(".entitlements")
    return path.startswith("Shared/") and name in ("Package.swift", "PrivacyInfo.xcprivacy")


def _archive_skippable(path):
    if not _is_plain_repo_path(path) or _is_archive_trigger(path):
        return False
    return path in _ARCHIVE_SKIPPABLE_FILES or path.startswith(("iOS/", "Shared/")) or _ios_skippable(path)


def main():
    try:
        paths = parse_nul_separated(sys.stdin.buffer.read())
        mac = mac_jobs_needed(paths)
        kit = kit_jobs_needed(paths)
        ios = ios_jobs_needed(paths)
        code = code_jobs_needed(paths)
        pymac = pymac_jobs_needed(paths)
        rsmac = rsmac_jobs_needed(paths)
        bundle = bundle_jobs_needed(paths)
        archive = archive_jobs_needed(paths)
    except Exception:  # fail safe: run everything
        mac = kit = ios = code = pymac = rsmac = bundle = archive = True
    for name, value in (
        ("mac", mac),
        ("kit", kit),
        ("ios", ios),
        ("code", code),
        ("pymac", pymac),
        ("rsmac", rsmac),
        ("bundle", bundle),
        ("archive", archive),
    ):
        print("%s=%s" % (name, "true" if value else "false"))
    return 0


if __name__ == "__main__":
    sys.exit(main())
