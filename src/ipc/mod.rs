//! Unix socket IPC between the `nostromd` daemon and its clients.
//!
//! Protocol: length-prefixed JSON frames (4-byte big-endian u32 length prefix).
//!
//! Modules:
//! - [`codec`]           — frame read/write primitives
//! - [`protocol`]        — message type definitions + socket path resolution
//! - [`scrollback`]      — PTY scrollback ring buffer
//! - [`stream_json`]     — stream-json turn model + parser
//! - [`tasks`]           — background-task registry (activity panel)
//! - [`task_output`]     — task output sanitiser, file validator, tail read
//! - [`session_manager`] — daemon-side persistent stream-json session lifecycle
//! - [`server`]          — daemon-side accept loop and fan-out broadcaster
//! - [`client`]          — client-side connection and subscription
//! - [`decisions`]       — daemon-side decision-modal request registry (W6)
//! - [`orphans`]         — child-process ledger, graceful stop and the startup orphan sweep
//! - [`peer`]            — peer trust and what each peer may see or do
//! - [`peer_verify`]     — who is on the other end of a Unix connection (the Mac app?)
//! - [`auth_failure`]    — spotting a turn that failed because Claude could not sign in
//! - [`claude_login`]    — the credential watch and the "sessions waiting for a sign-in" frame
//! - [`chat_safe`]       — what a routed transcript frame may carry to a phone
//! - [`focus_activity`]  — per-session counters of finished turns, agent messages and problems (sidebar marks)

pub mod act;
pub mod auth_failure;
pub mod authored_pr_verbs;
pub mod changes_device;
pub mod chat_safe;
pub mod claude_login;
pub mod client;
pub mod client_build;
pub mod client_diag;
pub mod codec;
mod control_scan;
pub mod decisions;
pub mod device_approvals;
pub mod device_decisions;
pub mod device_hub;
pub mod device_perri;
pub mod device_read;
pub mod device_sessions;
pub mod device_sharing;
pub mod devices;
pub mod drawn_reports;
pub mod focus_activity;
pub mod fred_archive_verbs;
pub mod glance;
pub mod hidden_sync;
pub mod memory_pressure;
pub mod orphans;
pub mod pairing;
pub mod pane_content_store;
pub mod pane_registry;
pub mod peer;
pub mod peer_verify;
pub(crate) mod perri_auto_verbs;
pub mod perri_state;
pub mod protocol;
pub mod router;
pub mod scrollback;
pub mod seq;
pub mod server;
pub mod session_autostart;
pub mod session_autostart_runner;
pub mod session_manager;
pub mod sharing_hub;
pub mod slack_verbs;
pub mod stream_json;
pub mod task_output;
pub mod tasks;
pub mod tls;
pub mod tv_http;
pub mod tv_wall;
pub mod uplink;
#[cfg(test)]
mod uplink_gate_tests;
pub mod uplink_jobs_cap;
pub mod uplink_redact;
#[cfg(test)]
mod uplink_sharing_tests;
pub mod uplink_wire;
pub mod visual_relay;
pub mod visual_wire;
pub mod voice_summary;
pub mod watch_http;
mod watch_trim;
pub mod work_cards;
pub mod ws;

pub use client::{ConnectionState, DaemonClient};
pub use protocol::{default_socket_path, ClientMsg, ServerMsg, Topic};
pub use server::Server;
pub use session_manager::SessionManager;
