# Working in Nostromo

Rules that agents have often got wrong here. Each links to the doc that explains it.

## Tests and builds

- **Never run `cargo` on the Mac**, not even `cargo fmt`. Use the RWX sandbox: `rwx sandbox exec -- cargo test --lib <path>` or
  `rwx sandbox exec -- cargo test --test <name>`. If RWX is down, say so and stop. See [docs/rwx-sandbox.md](docs/rwx-sandbox.md).
- **Keep `CARGO_PROFILE_DEV_DEBUG=0`.** The sandbox sets it; without it a build can fill the disk. On a branch whose `.rwx/sandbox.yml` does not
  set it, use `rwx sandbox exec -- env CARGO_PROFILE_DEV_DEBUG=0 cargo ...`. See [section 4](docs/rwx-sandbox.md#4-timings-and-cost).
- **Run one sandbox command at a time, and edit no files while it runs.** Never commit a `.rej` file.
  See [section 8](docs/rwx-sandbox.md#8-sync-rules).
- **Run only the tests for what you changed**, and format or lint the files you changed. The full suite runs in the PR checks, and Mother runs
  the gates after you push. Say which tests you ran. See [docs/mother-crew.md](docs/mother-crew.md).
- **A green Swift check on a PR does not mean Swift was compiled.** PRs skip the macOS work unless they have the `run-macos` label. In the PR, name
  every Swift test you added or changed and say that it did not run. Do not dispatch a Mac run yourself unless your plan says to: whoever
  merges does that. See [docs/ci.md](docs/ci.md#macos-checks-run-after-merge).
- **Tests call no real service and do not depend on the time of day.** Use fakes and a fixed clock.
  See [section 9](docs/rwx-sandbox.md#9-egress-policy).

## This repo is public

- **Never commit anything under `.claude/`.** It holds private plans and notes.
- **Put no private details in code, tests, docs or PRs**: no real host, session, customer or account names, ids, or quotes from the owner. Invent
  examples.

## Do not touch what is running

- **Do not restart, install or stop `nostromd` or Mother.** A daemon restart ends live sessions. Say in the PR what the owner must install.
  See [docs/daemon-restart-orphans.md](docs/daemon-restart-orphans.md).

## Words

- **Say "PR checks", not "CI"**, in PRs, commits and docs. Names of existing files, commands and workflows stay as they are.
  See [docs/ci.md](docs/ci.md#pr-checks).
