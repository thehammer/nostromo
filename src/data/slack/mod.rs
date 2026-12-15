//! Read-only Slack Web API client, its credential store and the limiter that
//! keeps it inside Slack's rate tiers, and Fred's Slack source (`source.rs`:
//! the in-memory model, the unread and mention rules, Mark read and the
//! request-budgeted engine) and its live channel over Socket Mode
//! (`socket.rs`). `wire.rs` and `service.rs` put it on the local wire:
//! state, conversations, Mark read, sign-in and sign-out, for the operator
//! app on this Mac alone; the daemon starts and stops the live channel with
//! the source.
//!
//! The only methods this module can call are the variants of
//! [`client::SlackMethod`]; a source-scan test keeps it that way.

pub mod client;
pub mod credentials;
pub mod emoji;
pub mod error;
pub mod facts;
pub mod limiter;
pub mod local_state;
pub mod model;
pub mod render;
pub mod rules;
pub mod service;
pub mod socket;
pub mod source;
pub mod wire;

#[cfg(target_os = "macos")]
pub mod keychain;

/// The credential store for this platform: the login Keychain on macOS, a
/// store that always says `Unsupported` elsewhere (Slack is not offered on the
/// Linux primary).
pub fn default_store() -> Box<dyn credentials::SlackCredentialStore> {
    #[cfg(target_os = "macos")]
    {
        Box::new(keychain::KeychainStore::new())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Box::new(credentials::UnsupportedStore)
    }
}

pub use socket::{start_live, LiveChannel};
