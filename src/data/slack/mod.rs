//! Read-only Slack Web API client, its credential store and the limiter that
//! keeps it inside Slack's rate tiers, and Fred's Slack source (`source.rs`:
//! the in-memory model, the unread and mention rules, Mark read and the
//! request-budgeted engine) and its live channel over Socket Mode
//! (`socket.rs`). No wire lives here; the daemon does not start the source
//! yet.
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
pub mod socket;
pub mod source;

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
