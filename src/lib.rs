//! Library crate: the daemon, bridge and hook library behind `nostromd`,
//! `nostromo-mcp-bridge`, `nostromo-activity-hook` and `nostromo-guard`.

pub mod a2ui;
pub mod activity;
pub mod agent_bus;
pub mod agents;
pub mod approvals;
pub mod build_info;
pub mod config;
pub mod conversations;
pub mod data;
pub mod device_cli;
pub mod env_access;
pub mod huey;
pub mod ipc;
pub mod lambert_host;
pub mod launch_env;
pub mod markdown_blocks;
pub mod mcp;
pub mod mdns;
pub mod model;
pub mod mother;
pub mod perri_auto;
pub mod perri_cli;
pub mod perri_run;
pub mod push;
pub mod sensitive_text;
pub mod terminal;
#[cfg(test)]
mod test_log;
pub mod tracker;
pub mod uplink_cli;
pub mod visuals;
