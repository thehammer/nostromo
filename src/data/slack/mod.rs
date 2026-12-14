//! Read-only Slack Web API client, its credential store and the limiter that
//! keeps it inside Slack's rate tiers. No source loop and no wire live here.
//!
//! The only methods this module can call are the variants of
//! [`client::SlackMethod`]; a source-scan test keeps it that way.

pub mod client;
pub mod credentials;
pub mod error;
pub mod limiter;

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
