//! Sanctioned environment access: database port-forwards that only the daemon
//! opens, for a launcher pinned in a root-owned policy, after a person's click
//! where the policy says so. See `docs/environment-access.md`.
//!
//! - [`policy`]: the root-owned policy file, its loader and validator.
//! - [`launcher`]: is a pinned launcher in the asker's process ancestry, and
//!   does its file still hash to the pin?
//! - [`aws_profile`]: the daemon's own AWS config, written from the policy.
//! - [`broker`]: the request flow (limits, prompt, spawn, TTL, close, audit).
//! - [`cli`]: `nostromo tunnel …` and `nostromo policy …`.
//! - [`watcher`]: kills SSM/ECS sessions an agent started outside the broker.
//!
//! The environment class always comes from the policy, never from a profile
//! name, `AWS_PROFILE`, `~/.aws/config` or anything else an agent can write.

use std::fmt;

use serde::{Deserialize, Serialize};

pub mod aws_profile;
pub mod broker;
pub mod cli;
pub mod launcher;
pub mod policy;
pub mod watcher;

pub use broker::{BrokerConfig, EnvAccessBroker, OpenRequest, Opened, TunnelRefusal};
pub use policy::{InstanceFacts, Policy, PolicyLocation, PolicyState, RejectReason};
pub use watcher::{TunnelWatcher, WatcherConfig, WatcherHandle};

/// The capability an operator connection declares when it can show the
/// tunnel confirm sheet: the only connections a prompt goes to.
pub const ENV_TUNNEL_CONFIRM: &str = "env_tunnel_confirm";

/// Which environment a tunnel reaches. Fixed by the policy entry alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvClass {
    Staging,
    Production,
}

impl EnvClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Staging => "staging",
            Self::Production => "production",
        }
    }
}

/// What a tunnel is for. `Write` is never allowed for production.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    Read,
    Write,
}

impl Access {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

/// A tunnel id: `[a-z0-9-]{3,40}`. The only way to build one is [`TunnelId::parse`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct TunnelId(String);

impl TunnelId {
    /// `Some` when `s` is 3 to 40 of `a-z`, `0-9` and `-`.
    pub fn parse(s: &str) -> Option<Self> {
        let ok = (3..=40).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        ok.then(|| Self(s.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TunnelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for TunnelId {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Self::parse(&s).ok_or_else(|| serde::de::Error::custom("a tunnel id is 3-40 of [a-z0-9-]"))
    }
}

#[cfg(test)]
mod tests {
    use super::TunnelId;

    #[test]
    fn a_tunnel_id_is_three_to_forty_of_lowercase_digits_and_dashes() {
        assert!(TunnelId::parse("abc").is_some());
        assert!(TunnelId::parse(&"a".repeat(40)).is_some());
        for bad in [
            "ab",
            "",
            "ABC",
            "a_b",
            "a b",
            "a/b",
            "a\nb",
            &"a".repeat(41),
        ] {
            assert!(TunnelId::parse(bad).is_none(), "{bad:?}");
        }
    }
}
