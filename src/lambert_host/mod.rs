//! The host side of Lambert, the plan tree.
//!
//! Lambert's logic lives in its own repo (`github.com/thehammer/lambert`) as
//! the crate `lambert-core`, pinned in `Cargo.toml` by git `rev`, the way Hudson
//! and Jonesy are. Everything under this module is **host-side** (B13):
//! Nostromo translates its own facts (Mother's jobs, the cached pull-request
//! states, the plan files on disk) into the crate's host-neutral types, guards
//! the calls and wires them to the daemon. **No Lambert rule lives here**: how
//! a node's status is derived, how a job links to a node, what a gate is, all
//! belong to `lambert-core`. If the crate lacks something or a rule looks
//! wrong, the fix is a change in the lambert repo and a new pin, not code here.
//!
//! To bump the pin, change the `rev` on the `lambert-core` line in
//! `Cargo.toml` to the full SHA of a commit on lambert `main`, then refresh
//! `Cargo.lock` (`rwx sandbox exec -- cargo update -p lambert-core`).
//!
//! * [`sources`]: [`sources::NostromoSources`], the adapter that implements
//!   the crate's `LinkSources` trait over Nostromo's Mother and GitHub facts.

pub mod sources;
