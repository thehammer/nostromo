//! Configuration loader.
//!
//! Reads `~/.config/nostromo/config.toml` (or a path override).  All fields
//! are optional — sane defaults are used when absent.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::data::graph_client::SignInMethod;

pub mod edit;

/// Environment variable that overrides the TCP listen address.
pub const TCP_ADDR_ENV: &str = "NOSTROMD_TCP_ADDR";

/// Environment variable that overrides the WebSocket listen address (`off` disables).
pub const WS_ADDR_ENV: &str = "NOSTROMD_WS_ADDR";

/// Where the WebSocket listener binds unless configured: loopback, like the TCP
/// listener. The primary opts in to a reachable address with
/// `ws_addr = "0.0.0.0:47101"` (or its WireGuard/LAN address).
pub const DEFAULT_WS_ADDR: &str = "127.0.0.1:47101";

/// Connect timeout for every GitHub HTTP request (raw `reqwest` and
/// `octocrab` alike), in seconds.
///
/// Short and unforgiving on purpose: a stalled TCP handshake is never
/// legitimate the way a slow body transfer sometimes is, so this doesn't
/// need the headroom [`GITHUB_HTTP_TIMEOUT_SECS`] gives the overall request.
pub const GITHUB_CONNECT_TIMEOUT_SECS: u64 = 5;

/// Overall per-request timeout for every GitHub HTTP request (connect + send
/// + full body read), in seconds.
///
/// Sized to comfortably clear a legitimate large-diff fetch (`MAX_DIFF_BYTES`
/// = 500 KB in `data::perri_pr_native`) even on a slow link, while staying
/// well under `pr_diff_poll_secs` (30s default) so a request that genuinely
/// hangs fails and frees the poll loop before the next cycle would otherwise
/// queue up behind it — see `github_timeout_is_shorter_than_the_poll_interval`
/// in `data::github_client`, which pins that relationship. Without a bound
/// here at all, a stalled connection or a half-delivered body hangs
/// indefinitely (reqwest's default), wedging every consumer of the single
/// watch-channel PR source behind it.
pub const GITHUB_HTTP_TIMEOUT_SECS: u64 = 20;

/// Default TCP listen address when no override is present.
///
/// **Loopback-only by default.**  Phase 0 carries no authentication; binding
/// to `0.0.0.0` would expose PTY-spawn and session-control to any host on the
/// LAN.  To accept connections from iOS / other LAN clients set
/// `tcp_addr = "0.0.0.0:47100"` in `config.toml` or export
/// `NOSTROMD_TCP_ADDR=0.0.0.0:47100`.  The daemon will log a prominent
/// warning whenever the resolved address is non-loopback.
pub const DEFAULT_TCP_ADDR: &str = "127.0.0.1:47100";

/// Environment variable that overrides `mode`.
pub const MODE_ENV: &str = "NOSTROMD_MODE";
/// Environment variable that overrides `uplink.url`.
pub const UPLINK_URL_ENV: &str = "NOSTROMD_UPLINK_URL";

/// Repos whose work is never sent upstream in anything but metadata form. The
/// config may add to this list through `phi_repos`; the only way to take a name
/// off it is the explicit, logged `phi_repos_exempt` key (see
/// [`resolve_phi_repos`], the one function every layer builds its list with).
pub const DEFAULT_PHI_REPOS: [&str; 2] = ["admin-portal", "referral-monitor"];

/// A repository name in comparable form: lower-case, `-` for spaces and
/// underscores, no `.git` suffix. How the PHI scope matches names.
pub fn normalize_repo_name(name: &str) -> String {
    let n: String = name
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c == ' ' || c == '_' { '-' } else { c })
        .collect();
    n.strip_suffix(".git").unwrap_or(&n).to_string()
}

/// The PHI repository list a layer enforces, and how it came to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhiRepoResolution {
    /// The effective list: [`DEFAULT_PHI_REPOS`] minus the exemptions that
    /// took effect, plus the operator's additions.
    pub repos: Vec<String>,
    /// The built-in names actually removed by `phi_repos_exempt`.
    pub exempted: Vec<String>,
    /// Things the operator should know, names only: an exemption that was
    /// overridden by `phi_repos`, or that names nothing on the built-in list.
    pub warnings: Vec<String>,
}

/// THE resolution of a PHI repository list. Every layer (the satellite's
/// filter, the primary's push detail) builds its list here, so an exemption
/// cannot apply in one layer and not another.
///
/// `added` is `phi_repos`; `exempt` is `phi_repos_exempt`. Without an exemption
/// the result is the built-in list plus `added`, as it always was. An exemption
/// removes exactly the built-in names it lists (case ignored, no globs); an
/// operator-added name always wins over it. An empty entry, or one holding a
/// glob character (`*`, `?`, `[`, `]`, `{`, `}`), is an error.
pub fn resolve_phi_repos(added: &[String], exempt: &[String]) -> Result<PhiRepoResolution> {
    let mut exempt_names: Vec<String> = Vec::new();
    for entry in exempt {
        let name = entry.trim();
        anyhow::ensure!(
            !name.is_empty(),
            "phi_repos_exempt: an empty name is not allowed"
        );
        anyhow::ensure!(
            !name.contains(['*', '?', '[', ']', '{', '}']),
            "phi_repos_exempt: {name:?} is not allowed; list repository names exactly, no wildcards or globs"
        );
        exempt_names.push(name.to_ascii_lowercase());
    }

    let mut additions: Vec<String> = Vec::new();
    for repo in added {
        let repo = repo.trim();
        if !repo.is_empty() && !additions.iter().any(|r| r.eq_ignore_ascii_case(repo)) {
            additions.push(repo.to_string());
        }
    }

    let mut repos: Vec<String> = Vec::new();
    let mut exempted: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    for default in DEFAULT_PHI_REPOS {
        let requested = exempt_names.iter().any(|e| e == default);
        let operator_added = additions
            .iter()
            .any(|a| normalize_repo_name(a) == normalize_repo_name(default));
        match (requested, operator_added) {
            (true, false) => exempted.push(default.to_string()),
            (true, true) => {
                warnings.push(format!(
                    "phi_repos_exempt names {default}, but phi_repos lists it too: it stays protected"
                ));
                repos.push(default.to_string());
            }
            (false, _) => repos.push(default.to_string()),
        }
    }
    for name in &exempt_names {
        if !DEFAULT_PHI_REPOS.contains(&name.as_str()) {
            warnings.push(format!(
                "phi_repos_exempt names {name}, which is not on the built-in list: nothing to exempt"
            ));
        }
    }
    for repo in additions {
        if !repos.iter().any(|r| r.eq_ignore_ascii_case(&repo)) {
            repos.push(repo);
        }
    }
    Ok(PhiRepoResolution {
        repos,
        exempted,
        warnings,
    })
}

/// One `[uplink]` or `[push]` table's exemption, for the startup audit line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhiExemption {
    /// `"uplink"` or `"push"`.
    pub table: &'static str,
    /// Built-in names the table exempts, in effect.
    pub exempted: Vec<String>,
    pub warnings: Vec<String>,
}

/// A daemon's role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DaemonMode {
    #[default]
    Primary,
    Satellite,
}

/// The `[uplink]` table of a satellite.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UplinkConfig {
    /// The primary's WebSocket URL, `ws://<host>:47101`.
    pub url: String,
    /// Where the satellite's bearer token lives (mode 0600).
    pub token_path: PathBuf,
    /// What this host publishes: `work` (metadata only, default) or `personal`.
    pub egress: crate::ipc::devices::Egress,
    /// Extra PHI repo names, added to [`DEFAULT_PHI_REPOS`].
    pub phi_repos: Vec<String>,
    /// Built-in PHI repo names this satellite stops withholding, for an
    /// operator whose repositories hold no PHI. Explicit, exact names only
    /// (no globs); a name in `phi_repos` stays protected. Logged at startup.
    pub phi_repos_exempt: Vec<String>,
    /// Narrow what is published to these topics (default: all the profile allows).
    pub publish_topics: Option<Vec<crate::ipc::protocol::Topic>>,
    /// A local narrowing of the device-admin level the primary grants.
    pub device_admin: crate::ipc::devices::SatelliteAdmin,
    /// Answer routed transcript reads (`session_attach`) from the primary.
    /// Default true. False refuses every attach with `stays_on_host`.
    #[serde(default = "default_true")]
    pub share_transcripts: bool,
    /// Answer `visual_show` and accept `nostromo.show_picture` on this Mac.
    /// Default true on a personal Mac (operator decision V4, working default).
    /// Charts are not affected.
    #[serde(default = "default_true")]
    pub share_pictures: bool,
    /// The primary's key pin (`sha256/<43 base64url>`), from `nostromo tls
    /// show` on the primary via `nostromo uplink secure` or `uplink pair
    /// --pin`. With a pin the uplink is `wss://` only (see
    /// [`UplinkConfig::transport`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<String>,
}

/// How the uplink reaches the primary, by the rules of
/// [`UplinkConfig::transport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UplinkTransport {
    /// `wss://`, the primary's key checked against this pin (`sha256/…`).
    Pinned(String),
    /// `wss://` without a pin: checked against public certificate authorities.
    PublicRoots,
    /// `ws://`: not encrypted.
    Plaintext,
}

impl UplinkConfig {
    /// The transport `url` and `pin` call for:
    ///
    /// * `wss://` + pin: pinned TLS;
    /// * `wss://` without a pin: TLS checked against public roots;
    /// * `ws://` + pin: refused (a pinned uplink must use `wss://`);
    /// * `ws://` without a pin: plaintext.
    ///
    /// A pin that is not `sha256/` + 43 base64url characters is refused, as is
    /// any other scheme: the uplink then never connects (never unpinned).
    pub fn transport(&self) -> Result<UplinkTransport> {
        let url = self.url.trim();
        let scheme = crate::ipc::tls::scheme_of(url);
        let pin = match &self.pin {
            Some(p) => Some(crate::ipc::tls::parse_pin(p).map_err(|e| {
                anyhow::anyhow!("[uplink] pin is not usable ({e}); copy it from `nostromo tls show` on the primary")
            })?),
            None => None,
        };
        match (scheme.as_str(), pin) {
            ("wss", Some(pin)) => Ok(UplinkTransport::Pinned(pin)),
            ("wss", None) => Ok(UplinkTransport::PublicRoots),
            ("ws", Some(_)) => anyhow::bail!(
                "a pinned uplink must use wss://: change [uplink] url to wss://… (the uplink will not connect over ws://)"
            ),
            ("ws", None) => Ok(UplinkTransport::Plaintext),
            _ => anyhow::bail!("[uplink] url must start with ws:// or wss://"),
        }
    }

    /// The startup warning `transport` deserves, if any.
    pub fn transport_warning(transport: &UplinkTransport) -> Option<&'static str> {
        match transport {
            UplinkTransport::Pinned(_) => None,
            UplinkTransport::PublicRoots => Some(
                "uplink: no pin: the primary is checked against public certificate authorities",
            ),
            UplinkTransport::Plaintext => Some(
                "uplink: the link to the primary is not encrypted (ws://); secure it with `nostromo uplink secure` (see `nostromo device pair --satellite <host>` on the primary)",
            ),
        }
    }
}

fn default_true() -> bool {
    true
}

impl Default for UplinkConfig {
    fn default() -> Self {
        Self {
            url: String::new(),
            token_path: default_uplink_token_path(),
            egress: crate::ipc::devices::Egress::Work,
            phi_repos: Vec::new(),
            phi_repos_exempt: Vec::new(),
            publish_topics: None,
            // A local narrowing: `full` narrows nothing.
            device_admin: crate::ipc::devices::SatelliteAdmin::Full,
            share_transcripts: true,
            share_pictures: true,
            pin: None,
        }
    }
}

/// `~/.nostromo/uplink-token`.
pub fn default_uplink_token_path() -> PathBuf {
    nostromo_dir().join("uplink-token")
}

/// `~/.nostromo/uplink-tag-key`: the satellite's random key for pseudonymous
/// focus tags.
pub fn default_uplink_tag_key_path() -> PathBuf {
    nostromo_dir().join("uplink-tag-key")
}

fn nostromo_dir() -> PathBuf {
    home_dir().join(".nostromo")
}

/// The `[push]` table (W13). `push.relay_url` is not the top-level
/// `relay_url`, which is the GitHub relay.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PushConfig {
    /// Deprecated and ignored: relay mode was removed (push goes straight to
    /// Apple, see `[push.apns]`). Still parsed so an old `config.toml` loads;
    /// alone it turns push off with one fixed log line.
    pub relay_url: Option<String>,
    /// Deprecated and ignored with `relay_url`; nothing reads this path.
    pub relay_token_path: Option<PathBuf>,
    /// Kill switch (default `true`).
    pub enabled: bool,
    /// How the operator classified each host. An absent host is `work`.
    pub hosts: std::collections::BTreeMap<String, crate::push::wire::HostClass>,
    /// Owners whose repositories never show a name. `Carefeed` is always in
    /// it: the list can only grow.
    pub work_owners: Vec<String>,
    /// Extra PHI repository names, added to [`DEFAULT_PHI_REPOS`]: an item in one
    /// never carries extra detail on the phone (W16). Can only grow.
    pub phi_repos: Vec<String>,
    /// Built-in PHI repo names whose items may carry detail on the phone, for
    /// an operator whose repositories hold no PHI. Explicit, exact names only
    /// (no globs); a name in `phi_repos` stays protected. Logged.
    pub phi_repos_exempt: Vec<String>,
    /// Seconds a decision waits before it is pushed when the Mac is in use (default 30).
    pub decision_grace_secs: Option<u64>,
    /// Seconds a session's held approval requests wait before they are pushed
    /// (default 30): one answered at the Mac in that time never buzzes.
    pub approval_grace_secs: Option<u64>,
    /// Seconds a Mother job or review waits before it is pushed (default 120; tests only).
    pub grace_secs: Option<u64>,
    /// Where the device records and the sent log live (default `~/.nostromo/push`).
    pub state_dir: Option<PathBuf>,
    /// The direct APNs sender's credentials (`[push.apns]`). Absent: no direct sender.
    pub apns: Option<ApnsConfig>,
}

/// `[push.apns]`: the operator's APNs auth key (`.p8`) and the app it signs for.
/// Fields are validated by [`ApnsConfig::resolve`], never at load, so a typo
/// here turns push off and nothing else.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ApnsConfig {
    /// The key's 10-character id (the `AuthKey_<id>.p8` in Apple's portal).
    pub key_id: String,
    /// The Apple developer team id: 10 characters.
    pub team_id: String,
    /// The app's bundle id, sent as `apns-topic`.
    pub topic: String,
    /// Where the key lives (absolute after `~`); default `<state_dir>/AuthKey_<key_id>.p8`.
    pub key_path: Option<PathBuf>,
}

/// An [`ApnsConfig`] that passed validation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedApns {
    pub key_id: String,
    pub team_id: String,
    pub topic: String,
    pub key_path: PathBuf,
}

fn apple_id10(s: &str) -> bool {
    s.len() == 10
        && s.bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

fn bundle_id(s: &str) -> bool {
    let mut parts = 0;
    for part in s.split('.') {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return false;
        }
        parts += 1;
    }
    parts >= 2 && s.len() <= 155
}

impl ApnsConfig {
    /// Validate against `home` (for `~`) and the push state dir (the key's default
    /// home). Anything invalid is [`KeyProblem::ConfigIncomplete`].
    pub fn resolve_in(
        &self,
        state_dir: Option<&Path>,
        home: &Path,
    ) -> Result<ResolvedApns, crate::push::apns_key::KeyProblem> {
        use crate::push::apns_key::KeyProblem;
        if !apple_id10(&self.key_id) || !apple_id10(&self.team_id) || !bundle_id(&self.topic) {
            return Err(KeyProblem::ConfigIncomplete);
        }
        let key_path = match &self.key_path {
            Some(p) => expand_tilde(&p.to_string_lossy(), home),
            None => state_dir
                .map(Path::to_path_buf)
                .unwrap_or_else(|| home.join(".nostromo").join("push"))
                .join(format!("AuthKey_{}.p8", self.key_id)),
        };
        if !key_path.is_absolute() {
            return Err(KeyProblem::ConfigIncomplete);
        }
        Ok(ResolvedApns {
            key_id: self.key_id.clone(),
            team_id: self.team_id.clone(),
            topic: self.topic.clone(),
            key_path,
        })
    }
}

impl Default for PushConfig {
    fn default() -> Self {
        Self {
            relay_url: None,
            relay_token_path: None,
            enabled: true,
            hosts: Default::default(),
            work_owners: Vec::new(),
            phi_repos: Vec::new(),
            phi_repos_exempt: Vec::new(),
            decision_grace_secs: None,
            approval_grace_secs: None,
            grace_secs: None,
            state_dir: None,
            apns: None,
        }
    }
}

impl PushConfig {
    /// The `[push.apns]` table, validated against the real home directory.
    /// `None` when the table is absent.
    pub fn resolved_apns(&self) -> Option<Result<ResolvedApns, crate::push::apns_key::KeyProblem>> {
        let apns = self.apns.as_ref()?;
        Some(apns.resolve_in(self.state_dir.as_deref(), &home_dir()))
    }
}

/// The work owner that is always in `push.work_owners`.
pub const DEFAULT_WORK_OWNER: &str = "Carefeed";

impl PushConfig {
    /// `Carefeed` plus the configured owners, de-duplicated ignoring case. The
    /// default cannot be removed by configuration.
    pub fn resolved_work_owners(&self) -> Vec<String> {
        let mut owners = vec![DEFAULT_WORK_OWNER.to_string()];
        for owner in &self.work_owners {
            let owner = owner.trim();
            if !owner.is_empty() && !owners.iter().any(|o| o.eq_ignore_ascii_case(owner)) {
                owners.push(owner.to_string());
            }
        }
        owners
    }

    /// The PHI repository list this table yields, through [`resolve_phi_repos`].
    /// A table that does not validate (a wildcard in `phi_repos_exempt`)
    /// exempts nothing: it fails closed.
    pub fn resolved_phi_repos(&self) -> Vec<String> {
        self.phi_resolution().repos
    }

    /// The built-in names `phi_repos_exempt` takes off the list, in effect.
    pub fn exempted_phi_repos(&self) -> Vec<String> {
        self.phi_resolution().exempted
    }

    fn phi_resolution(&self) -> PhiRepoResolution {
        resolve_phi_repos(&self.phi_repos, &self.phi_repos_exempt).unwrap_or_else(|_| {
            resolve_phi_repos(&self.phi_repos, &[]).expect("no exemptions always resolves")
        })
    }
}

/// What a satellite daemon runs with, once validated.
#[derive(Debug, Clone)]
pub struct SatelliteSetup {
    pub host: String,
    pub uplink: UplinkConfig,
    /// The effective PHI list: [`resolve_phi_repos`] over the `[uplink]` table.
    pub phi_repos: Vec<String>,
}

/// A satellite binds loopback only: an address that is not loopback keeps its
/// port and moves to `127.0.0.1`.
pub fn loopback_only(addr: SocketAddr) -> SocketAddr {
    if addr.ip().is_loopback() {
        addr
    } else {
        SocketAddr::from(([127, 0, 0, 1], addr.port()))
    }
}

/// A host name the router and the registry accept.
pub fn valid_host_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 16
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// `[devices]` in `config.toml`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DevicesConfig {
    /// `approvals_from_devices`: an accepted Act device may Allow once / Deny a
    /// held tool-permission prompt on this Mac. Off unless it is exactly
    /// `true`; any other value warns and stays off. The Mac app's Settings
    /// switch is the person-only way to change it while the daemon runs.
    #[serde(deserialize_with = "lenient_false")]
    pub approvals_from_devices: bool,
    /// `decisions_from_devices`: an accepted Act device may answer a decision a
    /// session asked (`nostromo.ask_decision`) with one of its choices or
    /// Dismiss. Off unless it is exactly `true`; any other value warns and stays
    /// off. The Mac app's switch is the person-only way to change it while the
    /// daemon runs.
    #[serde(deserialize_with = "lenient_false")]
    pub decisions_from_devices: bool,
    /// `perri_from_devices`: an accepted Act iPhone or iPad may start Perri's
    /// review on this Mac and answer her decisions (her reviews post to GitHub
    /// as you). Off unless it is exactly `true`; any other value warns and
    /// stays off. The Mac app's switch, by a person's click on this Mac, is the
    /// only live way to change it (`docs/perri-from-devices.md`).
    #[serde(deserialize_with = "lenient_false")]
    pub perri_from_devices: bool,
    /// `sessions_from_devices`: an accepted Act iPhone or iPad may start a
    /// session on this Mac. Off unless it is exactly `true`; any other value
    /// warns and stays off. The Mac app's switch, by a person at this Mac, is
    /// the only live way to change it (`docs/new-session-from-devices.md`).
    #[serde(deserialize_with = "lenient_false")]
    pub sessions_from_devices: bool,
    /// `require_tls`: refuse plaintext connections from the network with HTTP
    /// 426 (loopback is exempt). `false` or absent is off; `true` is on; any
    /// other value is **on** with a startup error (a security switch fails
    /// safe). Read once at startup. See `docs/device-tls.md`.
    pub require_tls: RequireTls,
    /// `[devices.tv]`: how the Apple TV wall treats hosts.
    pub tv: DevicesTvConfig,
}

/// `[devices.tv]` in `config.toml` (`docs/device-tv.md` T6).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DevicesTvConfig {
    /// Satellites whose focus names an Apple TV shows by default (the
    /// primary's own always are). Every other host, including one first seen
    /// after a TV paired, shows counts only until a TV's profile says more.
    /// Default empty.
    pub names_hosts: Vec<String>,
}

/// `[devices] require_tls`, failing closed: anything but `true` or `false`
/// reads as on, and remembers what it was so startup and `nostromo tls show`
/// can say so.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RequireTls {
    on: bool,
    /// The TOML type of a value that is not a boolean.
    invalid_type: Option<&'static str>,
}

impl RequireTls {
    pub fn is_on(self) -> bool {
        self.on
    }

    /// The TOML type of the configured value, when it is not a boolean.
    pub fn invalid_type(self) -> Option<&'static str> {
        self.invalid_type
    }
}

impl From<bool> for RequireTls {
    fn from(on: bool) -> Self {
        Self {
            on,
            invalid_type: None,
        }
    }
}

impl Serialize for RequireTls {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bool(self.on)
    }
}

impl<'de> Deserialize<'de> for RequireTls {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match toml::Value::deserialize(d)? {
            toml::Value::Boolean(on) => on.into(),
            other => Self {
                on: true,
                invalid_type: Some(other.type_str()),
            },
        })
    }
}

/// How loud a startup line is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupLevel {
    Info,
    Warn,
    Error,
}

/// `[device_sharing]`. Each key is `false` unless it is the boolean `true`; any
/// other value is warned about and read as `false` (a hand-edit never opens
/// sessions by accident).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceSharingConfig {
    /// "Share sessions with my devices".
    #[serde(deserialize_with = "lenient_false")]
    pub share_sessions_with_devices: bool,
    /// "Also share sessions that have shown remote-shell output".
    #[serde(deserialize_with = "lenient_false")]
    pub also_share_remote_shell_sessions: bool,
    /// Old marks with no audit evidence stay held until this is `true`
    /// (config only: no verb sets it).
    #[serde(deserialize_with = "lenient_false")]
    pub also_share_unreasoned_marks: bool,
}

/// A bool that is `false` for anything else (with a warning; used by every
/// `[devices]` / `[device_sharing]` switch).
fn lenient_false<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    let value = toml::Value::deserialize(d)?;
    Ok(match value {
        toml::Value::Boolean(b) => b,
        _ => {
            tracing::warn!(
                "[devices] / [device_sharing]: expected true or false; treating it as false"
            );
            false
        }
    })
}

impl From<DeviceSharingConfig> for crate::ipc::device_sharing::SharingSetting {
    fn from(c: DeviceSharingConfig) -> Self {
        Self {
            share_sessions_with_devices: c.share_sessions_with_devices,
            also_share_remote_shell_sessions: c.also_share_remote_shell_sessions,
            also_share_unreasoned_marks: c.also_share_unreasoned_marks,
        }
    }
}

/// Top-level config struct.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// TCP address to bind the iOS/LAN listener on (default: `0.0.0.0:47100`).
    ///
    /// Overridden by the `NOSTROMD_TCP_ADDR` environment variable.  Set to
    /// `null` in `config.toml` to use the default.  Plaintext only (Phase 0);
    /// TLS is added in Phase 5.
    pub tcp_addr: Option<SocketAddr>,

    /// WebSocket listen address, or `"off"` (default: `127.0.0.1:47101`).
    /// Overridden by `NOSTROMD_WS_ADDR`. The device-token transport that phones
    /// and satellite Macs connect to; see `docs/prds/daemon-pairing-flow.md`.
    pub ws_addr: Option<String>,

    /// The address devices are told to use when pairing (the host in the QR
    /// code). Default: the bound WebSocket address if it is specific, otherwise
    /// the host's first non-loopback, non-link-local IPv4 address.
    pub pair_host: Option<String>,

    /// What this daemon is: the `primary` (default) that devices pair with, or
    /// a `satellite` that dials out to a primary and binds nothing off-loopback.
    /// Overridden by `NOSTROMD_MODE`.
    pub mode: DaemonMode,

    /// The name this host publishes under when it is a satellite. Defaults to
    /// the OS host name's first label, lower-cased; a `work` satellite must set
    /// it explicitly (an MDM may name the machine after a person).
    pub host_name: Option<String>,

    /// The `[uplink]` table: where a satellite dials and what it may publish.
    pub uplink: Option<UplinkConfig>,

    /// The `[device_sharing]` table, read in every mode: whether this Mac's
    /// sessions are shared with its owner's paired devices (see
    /// `docs/device-sharing.md`). Every key ships `false`.
    pub device_sharing: DeviceSharingConfig,

    /// The `[push]` table (W13), read on the primary only: the push relay, and
    /// how each host is classified. Absent: no push engine.
    pub push: Option<PushConfig>,

    /// Folder whose children are your code repos (default: `~/Code`).
    ///
    /// Overridden by the `NOSTROMO_CODE_ROOT` environment variable. A leading
    /// `~` is expanded. See [`crate::data::work::repo_docs::code_root`] for the
    /// full resolution order; the macOS app resolves it the same way.
    pub code_root: Option<PathBuf>,

    /// Path to the fred state directory (default: `$HOME/.claude/state/fred`).
    pub fred_state: Option<PathBuf>,
    /// Path to the perri state directory (default: `$HOME/.claude/state/perri`).
    pub perri_state: Option<PathBuf>,
    /// Path to the claude bin directory (default: `$HOME/.claude/bin`).
    pub claude_bin: Option<PathBuf>,
    /// Mailbox poll interval in seconds (default: 60).
    pub mailbox_poll_secs: u64,
    /// Calendar poll interval in seconds (default: 120).
    pub calendar_poll_secs: u64,
    /// PR queue poll interval in seconds (default: 60).
    pub pr_queue_poll_secs: u64,
    /// PR diff poll interval in seconds (default: 30).
    pub pr_diff_poll_secs: u64,
    // NOTE: GITHUB_CONNECT_TIMEOUT_SECS / GITHUB_HTTP_TIMEOUT_SECS live just
    // below as plain `const`s, not `Config` fields — they bound one GitHub
    // HTTP attempt and must stay visibly smaller than `pr_diff_poll_secs`
    // above (see `github_timeout_is_shorter_than_the_poll_interval` in
    // `data::github_client`), which a user-configurable field would obscure.
    /// How long (in seconds) to suppress a just-approved PR from the queue.
    ///
    /// Covers the GitHub search-index lag window (typically seconds to low minutes).
    /// After this many seconds the suppression entry expires and the PR reappears
    /// even if the search index never caught up.  Default: 900 (15 min).
    pub pr_approval_suppress_secs: u64,

    // ── Phase 4: Microsoft Graph (native mailbox/calendar) ──────────────────
    /// Azure AD application (client) ID for Microsoft Graph OAuth2 device flow.
    pub graph_client_id: Option<String>,
    /// Azure AD tenant ID (default: `"common"` for multi-tenant / personal accounts).
    pub graph_tenant: Option<String>,
    /// Path where the Graph OAuth2 token is cached.
    /// Default: `$HOME/.cache/nostromo/graph-token.json`.
    pub graph_token_cache: Option<PathBuf>,
    /// Sign in to Microsoft with a device code instead of the browser, for both
    /// the read sign-in and the archive grant. For headless hosts, where no
    /// browser can reach the daemon's loopback address. Default: `false`.
    pub graph_device_code: bool,

    // ── Phase 4: GitHub (native PR queue/diff) ──────────────────────────────
    /// Path to the gh CLI `hosts.yml` used to resolve a GitHub token when
    /// `GITHUB_TOKEN` is not set.  Default: `$HOME/.config/gh/hosts.yml`.
    pub github_token_path: Option<PathBuf>,

    // ── github-relay subscriber ─────────────────────────────────────────────
    /// WebSocket URL of the github-relay service.
    /// Example: `"wss://github-relay.carefeed.com/subscribe"`
    /// When set (along with `relay_token`), nostromd connects as a subscriber
    /// and triggers an immediate queue refresh on every relevant GitHub event,
    /// reducing the visible PR-queue lag from the poll interval to ~3 seconds.
    pub relay_url: Option<String>,
    /// Bearer token for the github-relay WebSocket endpoint.
    /// Obtain via `https://github-relay.carefeed.com/auth/token` (VPN required).
    pub relay_token: Option<String>,
    /// Kill switch for the targeted relay-update engine (default: `true`).
    ///
    /// Set `perri_targeted_relay = false` in `~/.config/nostromo/config.toml` to
    /// make every relay event trigger a full queue refresh again — the exact
    /// pre-engine behaviour, at the cost of three org-wide search calls per
    /// event.  Present so the engine can be disabled in the field without a
    /// rebuild if its per-PR verdicts turn out to disagree with the poll's.
    pub perri_targeted_relay: bool,
    /// The author's-side PR list (default: `true`). `authored_prs = false`
    /// in `config.toml` switches it off entirely: no feature advertised, no
    /// task, no relay interest. See `docs/authored-prs.md`.
    #[serde(rename = "authored_prs")]
    pub authored_prs_enabled: bool,
    /// Tell a PR's owner without a click when the PR needs attention
    /// (default: `false`). For a PR a Mother job opened, the focus that
    /// queued the job is told as one more change to the job; for a PR a focus
    /// opened itself (linked to it, or the one focus on its branch), that
    /// focus is told in a PR notice. A PR with several possible owners, or
    /// none, stays with "Tell <focus>". The same flag tells the owner, once
    /// per head commit, when a PR is ready to merge; it merges nothing. See
    /// `docs/authored-prs.md`.
    pub authored_prs_auto_tell: bool,
    /// Wake the built-in Perri focus when a review is requested of the user
    /// (default: `false`). `perri_review_wake = true` in `config.toml` tells
    /// Perri, in a lane of its own, about each pull request the relay reports
    /// as awaiting the user's review. Off: nothing is told and nothing is
    /// stored for it.
    pub perri_review_wake: bool,
    /// Let a focus subscribe to events with a standing instruction (default:
    /// `false`). `focus_subscriptions = true` in `config.toml` turns on the
    /// subscription lane: each `[[subscriptions]]` table names a focus, a
    /// subject (`calendar = { … }` or `subject = "calendar://…"`) and an
    /// action, and the focus is told each matching event with that action.
    /// Read at daemon start; the subscriptions themselves are re-read while
    /// the daemon runs. See `docs/mother-focus.md`, "Subscriptions".
    pub focus_subscriptions: bool,
    /// Observe the messages Claude sessions on this host send each other
    /// (default `false`). `observe_peer_messages = true` in `config.toml` makes
    /// the daemon hear each peer message a session it hosts receives: facts
    /// only (never the text), audited, and a suspected loop between focuses is
    /// audited and logged. Nothing is told to any session. Read at daemon
    /// start. See `docs/mother-focus.md`, "Peer messages (observed)".
    pub observe_peer_messages: bool,
    /// The `[[subscriptions]]` tables, raw so a malformed entry never fails
    /// the whole file; see [`Config::resolve_subscriptions`].
    pub subscriptions: Option<toml::Value>,
    /// GitHub owner logins whose PRs the author's PR list leaves out
    /// (`authored_prs_exclude_orgs = ["some-org"]`). Kept raw so a value of
    /// the wrong type never fails the load; see
    /// [`Config::resolve_authored_prs_exclude_orgs`].
    pub authored_prs_exclude_orgs: Option<toml::Value>,

    /// VIP sender addresses (lowercase); emails from these addresses are
    /// highlighted in the mailbox panel.
    pub vip_senders: Vec<String>,

    // ── W4 curated-agent-views: Jira ticket provider ────────────────────────
    /// Overrides the resolved Atlassian site (e.g. `carefeed.atlassian.net`)
    /// ahead of the environment or the credentials file. See
    /// `crate::data::tickets::jira` for the full resolution order.
    pub jira_site: Option<String>,
    /// Overrides the resolved Atlassian account email ahead of the
    /// environment or the credentials file.
    pub jira_email: Option<String>,
    /// Path to a `.env`-style file carrying `ATLASSIAN_SITE_NAME` /
    /// `ATLASSIAN_USER_EMAIL` / `ATLASSIAN_API_TOKEN`. Default:
    /// `~/.claude/credentials/.env`. The token itself is never read into
    /// this struct — only this path is — so `Config`'s unredacted `Debug`
    /// derive never carries a secret.
    pub jira_credentials_path: Option<PathBuf>,

    // ── Per-agent enable switches ───────────────────────────────────────────
    /// One table per built-in agent, e.g. `[agents.fred] enabled = false`.
    /// A missing table (or missing `enabled` key) means the agent is on;
    /// `mother` cannot be switched off. Unknown keys inside a table are
    /// ignored. Kept as a raw value so a malformed `[agents]` can never fail
    /// the load; [`crate::agents::resolve`] warns and ignores what it cannot
    /// read. See [`crate::agents`].
    pub agents: Option<toml::Value>,

    // ── Fred: multiple mail/calendar accounts ───────────────────────────────
    /// `[[fred_accounts]]` entries (label, provider, optional email and
    /// token_cache). Absent = legacy single Microsoft account. Kept raw, like
    /// `agents`, so a malformed entry can never fail the load; see
    /// [`Config::resolve_fred_accounts`].
    pub fred_accounts: Option<toml::Value>,
    /// Path to the Google OAuth client JSON (Desktop app). The secret lives in
    /// that file, never in `Config` (which derives `Debug`).
    /// Default: `<config dir>/google-oauth-client.json`.
    pub google_oauth_client: Option<PathBuf>,

    // ── Terminal panes ──────────────────────────────────────────────────────
    /// `[terminal]`: where the remote-shell vocabulary is read from.
    pub terminal: TerminalConfig,

    /// `[qa]`: switches for QA runs. Every one is off by default and is read
    /// from this file only (no environment variable, MCP tool or network peer
    /// can set one).
    pub qa: QaConfig,

    /// `[devices]`: what a paired device may do on this Mac beyond reading.
    pub devices: DevicesConfig,

    /// `[keep_awake]`: keep this Mac awake for paired devices while its
    /// displays sleep. macOS only; the Mac app's Settings writes this key.
    /// See `docs/keep-awake.md`.
    pub keep_awake: KeepAwakeConfig,

    /// `[session_autostart]`: how many sessions the daemon starts on its own and
    /// how fast. Read only; the daemon never writes this file. See
    /// `docs/session-autostart.md`.
    pub session_autostart: SessionAutostartConfig,

    /// `[lambert]`: where the plan tree lives and how its framer runs. Every key
    /// is optional; see [`Config::lambert_root`] and [`Config::lambert_settings`].
    pub lambert: LambertConfig,

    /// `[perri_run]`: Perri's headless queue review (`max_budget_usd`,
    /// `max_minutes`, `model`). Kept raw, like `agents`, so a bad value can
    /// never fail the load; see [`Config::perri_run_settings`].
    pub perri_run: Option<toml::Value>,

    /// `[perri_auto]` is not a setting: auto mode is turned on by a person, never
    /// by this file. Kept only to say so; see [`Config::perri_auto_warning`].
    pub perri_auto: Option<toml::Value>,
}

/// The `suggested_config` a job plan carries unless `[lambert]` sets one.
const DEFAULT_JOB_PLAN_CONFIG: &str = r#"suggested_config:
  cody:
    model: sonnet
    effort: medium
    rationale: "Implements one gated task; sonnet at medium effort is the default for an unattended job."
  redd:
    model: sonnet
    effort: medium
    rationale: "Writes the tests for that one task; sonnet at medium effort is enough."
  marty:
    model: sonnet
    effort: medium
    rationale: "Light refactor pass over the same change; sonnet at medium effort is enough."
  perri:
    model: sonnet
    effort: medium
    rationale: "Reviews the diff against the task; sonnet at medium effort is enough."
"#;

/// `[lambert]` in `config.toml`. Every key is optional; an unset framer key
/// keeps `lambert-core`'s default.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LambertConfig {
    /// The repo whose `.claude/lambert/` holds the plan tree (default:
    /// `<code root>/nostromo`). A leading `~` is expanded.
    pub root: Option<PathBuf>,
    /// The model the framer runs on (default: the crate's, `opus`).
    pub framer_model: Option<String>,
    /// Budget in US dollars for one framer step.
    pub framer_step_budget_usd: Option<f64>,
    /// Budget in US dollars for one whole framer run.
    pub framer_run_budget_usd: Option<f64>,
    /// How many framer steps may run in parallel.
    pub framer_parallel_steps: Option<usize>,
    /// Context size, in tokens, past which the framer starts a fresh session.
    pub framer_context_threshold_tokens: Option<u64>,
    /// `lambert.job_plan`: the repo named in a plan (default: the folder name
    /// of the lambert root).
    pub job_plan_repo: Option<String>,
    /// The base branch a plan names (default `main`).
    pub job_plan_base_branch: Option<String>,
    /// Put before a plan's suggested branch name (default: the crate's).
    pub job_plan_branch_prefix: Option<String>,
    /// Where plans are written, relative to the root (default: the crate's).
    pub job_plan_plans_dir: Option<String>,
    /// Standing rules copied into every plan, one bullet each (default none).
    pub job_plan_rules: Option<Vec<String>>,
    /// The `suggested_config:` YAML copied into every plan.
    pub job_plan_suggested_config: Option<String>,
}

/// `[session_autostart]` in `config.toml`: `max` (1-100, default 30) and
/// `stagger_secs` (1-30, default 3). Out of range is clamped, with one log line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionAutostartConfig {
    pub max: Option<i64>,
    pub stagger_secs: Option<i64>,
}

impl SessionAutostartConfig {
    /// The values in force, clamped into range.
    pub fn resolve(&self) -> crate::ipc::session_autostart::AutostartConfig {
        let (cfg, changed) =
            crate::ipc::session_autostart::AutostartConfig::clamped(self.max, self.stagger_secs);
        if changed {
            tracing::warn!(
                max = cfg.max,
                stagger_secs = cfg.stagger_secs,
                "[session_autostart] value out of range; clamped"
            );
        }
        cfg
    }
}

/// `[keep_awake]` in `config.toml`. `enabled` defaults to true. A value that
/// is not a boolean is warned about and replaced by the default, so a bad
/// value can never fail the load.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct KeepAwakeConfig {
    pub enabled: bool,
}

impl Default for KeepAwakeConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

impl<'de> Deserialize<'de> for KeepAwakeConfig {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = toml::Value::deserialize(d)?;
        let default = Self::default();
        let Some(table) = raw.as_table() else {
            tracing::warn!("[keep_awake] is not a table; using the default (enabled)");
            return Ok(default);
        };
        match table.get("enabled") {
            None => Ok(default),
            Some(toml::Value::Boolean(enabled)) => Ok(Self { enabled: *enabled }),
            Some(_) => {
                tracing::warn!(
                    "[keep_awake] enabled is not true or false; using the default (enabled)"
                );
                Ok(default)
            }
        }
    }
}

/// `[qa]` in `config.toml`: capabilities that exist for QA only (an agent
/// driving Nostromo to test something), never for daily use. All off by
/// default; the daemon logs a warning at startup for each one that is on.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct QaConfig {
    /// Let an agent's pane tools (`set_pane_content`, `set_pane_layout`,
    /// `create_pane`, `reset_panes`, `apply_layout`, `refresh_pane_content`,
    /// `show`) target a focus other than the agent's own. Off (the default):
    /// a session may change panes in its own focus only, and a write aimed at
    /// another focus is refused with `not_your_focus`. Turning it on does not
    /// loosen who sees the result: the audience is still the stricter of the
    /// target focus and the author's focus.
    pub allow_cross_focus_pane_writes: bool,
}

/// `[terminal]` in `config.toml`. Every path is optional; a leading `~` is
/// expanded. The remote-shell vocabulary is the carefeed layer's ECS data
/// (see `crate::terminal::ecs`), read as data and never sourced.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct TerminalConfig {
    /// The layer's ECS `config.json` (default:
    /// `~/.claude/layers/carefeed/lib/services/ecs/config.json`, then
    /// `~/.claude/lib/services/ecs/config.json`).
    pub ecs_config: Option<PathBuf>,
    /// Personal overrides (`sso_session`, `profiles`; default:
    /// `~/.claude/ecs-local.json`).
    pub ecs_local: Option<PathBuf>,
    /// The layer's `ecs.sh`, read as text for its three alias tables and never
    /// run (default: next to the layer's `config.json`).
    pub ecs_aliases_script: Option<PathBuf>,
    /// The AWS CLI a remote shell is opened with. Tried first, then
    /// `$NOSTROMO_AWS_CLI`, then `/opt/homebrew/bin/aws`, `/usr/local/bin/aws`
    /// and `/usr/bin/aws`.
    pub aws_cli: Option<PathBuf>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            tcp_addr: None,
            ws_addr: None,
            pair_host: None,
            mode: DaemonMode::Primary,
            host_name: None,
            uplink: None,
            device_sharing: DeviceSharingConfig::default(),
            push: None,
            code_root: None,
            agents: None,
            fred_accounts: None,
            google_oauth_client: None,
            fred_state: None,
            perri_state: None,
            claude_bin: None,
            mailbox_poll_secs: 60,
            calendar_poll_secs: 120,
            pr_queue_poll_secs: 60,
            pr_diff_poll_secs: 30,
            pr_approval_suppress_secs: 900,
            graph_client_id: None,
            graph_tenant: None,
            graph_token_cache: None,
            graph_device_code: false,
            github_token_path: None,
            relay_url: None,
            relay_token: None,
            perri_targeted_relay: true,
            authored_prs_enabled: true,
            authored_prs_auto_tell: false,
            perri_review_wake: false,
            focus_subscriptions: false,
            observe_peer_messages: false,
            subscriptions: None,
            authored_prs_exclude_orgs: None,
            vip_senders: Vec::new(),
            jira_site: None,
            jira_email: None,
            jira_credentials_path: None,
            terminal: TerminalConfig::default(),
            qa: QaConfig::default(),
            devices: DevicesConfig::default(),
            keep_awake: KeepAwakeConfig::default(),
            session_autostart: SessionAutostartConfig::default(),
            lambert: LambertConfig::default(),
            perri_run: None,
            perri_auto: None,
        }
    }
}

impl Config {
    /// Load config from `path` (if given) or from the default location.
    /// Missing file is fine — returns defaults.
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let resolved = match path {
            Some(p) => p.to_path_buf(),
            None => default_config_path()?,
        };

        if !resolved.exists() {
            return Ok(Self::default());
        }

        let raw = std::fs::read_to_string(&resolved)
            .with_context(|| format!("reading config {}", resolved.display()))?;
        let cfg: Config = toml::from_str(&raw)
            .with_context(|| format!("parsing config {}", resolved.display()))?;
        cfg.phi_exemptions()
            .with_context(|| format!("invalid PHI exemption in {}", resolved.display()))?;
        Ok(cfg)
    }

    /// The PHI exemptions the `[uplink]` and `[push]` tables declare, in effect,
    /// with warnings. An invalid entry is an error, so a config that would
    /// widen the list by wildcard does not load. Tables with nothing to
    /// report are left out.
    pub fn phi_exemptions(&self) -> Result<Vec<PhiExemption>> {
        let mut out = Vec::new();
        let tables = [
            (
                "uplink",
                self.uplink
                    .as_ref()
                    .map(|u| (&u.phi_repos, &u.phi_repos_exempt)),
            ),
            (
                "push",
                self.push
                    .as_ref()
                    .map(|p| (&p.phi_repos, &p.phi_repos_exempt)),
            ),
        ];
        for (table, lists) in tables {
            let Some((added, exempt)) = lists else {
                continue;
            };
            let r = resolve_phi_repos(added, exempt).with_context(|| format!("[{table}] table"))?;
            if !r.exempted.is_empty() || !r.warnings.is_empty() {
                out.push(PhiExemption {
                    table,
                    exempted: r.exempted,
                    warnings: r.warnings,
                });
            }
        }
        Ok(out)
    }

    /// The enabled built-in agents from the `[agents.<name>]` tables, plus
    /// warnings (unknown names, `mother` disabled) for the caller to log.
    pub fn resolve_agents(&self) -> (crate::agents::EnabledAgents, Vec<String>) {
        crate::agents::resolve(self.agents.as_ref())
    }

    /// `[agents.fred] slack_host`: the host that holds Slack. `None` when the
    /// key is absent (any Mac may hold it) or not a valid host name (a
    /// warning names the key only, never the value).
    pub fn resolve_slack_host(&self) -> (Option<String>, Vec<String>) {
        let Some(raw) = self
            .agents
            .as_ref()
            .and_then(|a| a.get("fred"))
            .and_then(|f| f.get("slack_host"))
        else {
            return (None, Vec::new());
        };
        match raw.as_str().map(str::trim) {
            Some(h) if valid_host_name(h) => (Some(h.to_owned()), Vec::new()),
            _ => (
                None,
                vec!["agents.fred.slack_host must be a host name; ignoring it".to_owned()],
            ),
        }
    }

    /// Huey's optional `[agents.huey]` keys (report time, models, caps), plus
    /// warnings naming keys only.
    pub fn resolve_huey(&self) -> (crate::huey::HueyConfig, Vec<String>) {
        crate::huey::config::resolve(self.agents.as_ref())
    }

    /// Fred's calendar monitor switch and lead (`[agents.fred] starting_soon`,
    /// `starting_soon_lead_minutes`), plus warnings naming keys only.
    pub fn resolve_fred_monitor(
        &self,
    ) -> (crate::data::calendar_monitor::MonitorConfig, Vec<String>) {
        crate::data::calendar_monitor::config::resolve(self.agents.as_ref())
    }

    /// The `[[subscriptions]]` that are valid (see
    /// [`crate::mother::notices::subscription::resolve`]) and one warning per
    /// rejected entry, naming `subscriptions[<i>].<key>` and the rule, never a
    /// value.
    pub fn resolve_subscriptions(
        &self,
    ) -> (
        crate::mother::notices::subscription::SubscriptionSet,
        Vec<String>,
    ) {
        crate::mother::notices::subscription::resolve(self.subscriptions.as_ref())
    }

    /// The owners `authored_prs_exclude_orgs` names, lowercased and de-duplicated,
    /// plus warnings for the caller to log. An entry is trimmed; an empty one is
    /// dropped; one that is not a GitHub login (`[A-Za-z0-9-]`, 1 to 39) is
    /// ignored. A warning names the key only, never an entry's value.
    pub fn resolve_authored_prs_exclude_orgs(&self) -> (Vec<String>, Vec<String>) {
        const KEY: &str = "authored_prs_exclude_orgs";
        let Some(raw) = self.authored_prs_exclude_orgs.as_ref() else {
            return (Vec::new(), Vec::new());
        };
        let Some(entries) = raw.as_array() else {
            return (
                Vec::new(),
                vec![format!("{KEY} must be an array of strings; ignoring it")],
            );
        };
        let mut orgs: Vec<String> = Vec::new();
        let mut ignored = 0usize;
        let mut beyond = 0usize;
        for entry in entries {
            let Some(s) = entry.as_str() else {
                ignored += 1;
                continue;
            };
            let s = s.trim();
            if s.is_empty() {
                continue;
            }
            if s.len() > 39 || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                ignored += 1;
                continue;
            }
            let lc = s.to_ascii_lowercase();
            if orgs.contains(&lc) {
                continue;
            }
            if orgs.len() >= crate::data::authored_prs::exclude::MAX_EXCLUDED_ORGS {
                beyond += 1;
                continue;
            }
            orgs.push(lc);
        }
        let mut warnings = Vec::new();
        if ignored > 0 {
            warnings.push(format!(
                "{KEY}: {ignored} entr{} ignored (each must be a GitHub owner login such as \"my-org\"); PRs from those orgs will still appear",
                if ignored == 1 { "y" } else { "ies" }
            ));
        }
        if beyond > 0 {
            warnings.push(format!(
                "{KEY}: {beyond} entr{} beyond the limit of {} ignored; those orgs' PRs will still appear",
                if beyond == 1 { "y" } else { "ies" },
                crate::data::authored_prs::exclude::MAX_EXCLUDED_ORGS
            ));
        }
        (orgs, warnings)
    }

    /// The Fred accounts from `[[fred_accounts]]`, plus warnings (naming the
    /// entry index and the problem, never its values) for the caller to log.
    pub fn resolve_fred_accounts(&self) -> (FredAccounts, Vec<String>) {
        let Some(raw) = self.fred_accounts.as_ref() else {
            return (FredAccounts::Legacy, Vec::new());
        };
        let mut warnings = Vec::new();
        let Some(entries) = raw.as_array() else {
            warnings.push(
                "fred_accounts must be an array of tables ([[fred_accounts]]); ignoring it"
                    .to_owned(),
            );
            return (FredAccounts::Configured(Vec::new()), warnings);
        };
        let home = home_dir();
        let mut accounts: Vec<FredAccount> = Vec::new();
        for (i, entry) in entries.iter().enumerate() {
            let Some(table) = entry.as_table() else {
                warnings.push(format!("fred_accounts[{i}] is not a table; skipped"));
                continue;
            };
            let label = match table.get("label").and_then(|v| v.as_str()) {
                Some(l) if valid_account_label(l) => l.to_owned(),
                Some(_) => {
                    warnings.push(format!(
                        "fred_accounts[{i}]: label must match [a-z0-9][a-z0-9_-]{{0,31}}; skipped"
                    ));
                    continue;
                }
                None => {
                    warnings.push(format!("fred_accounts[{i}]: missing label; skipped"));
                    continue;
                }
            };
            if accounts
                .iter()
                .any(|a| a.label.eq_ignore_ascii_case(&label))
            {
                warnings.push(format!("fred_accounts[{i}]: duplicate label; skipped"));
                continue;
            }
            let provider = match table.get("provider").and_then(|v| v.as_str()) {
                Some("google") => FredProvider::Google,
                Some("microsoft") => FredProvider::Microsoft,
                _ => {
                    warnings.push(format!(
                        "fred_accounts[{i}]: provider must be \"google\" or \"microsoft\"; skipped"
                    ));
                    continue;
                }
            };
            let mut email = table
                .get("email")
                .and_then(|v| v.as_str())
                .map(|e| e.trim().to_lowercase())
                .filter(|e| !e.is_empty());
            let configured_cache = table.get("token_cache").and_then(|v| v.as_str());
            let token_cache = match provider {
                FredProvider::Google => match configured_cache.filter(|c| !c.trim().is_empty()) {
                    Some(c) => expand_tilde(c, &home),
                    None => home
                        .join(".cache")
                        .join("nostromo")
                        .join(format!("google-{label}-token.json")),
                },
                FredProvider::Microsoft => {
                    if accounts
                        .iter()
                        .any(|a| a.provider == FredProvider::Microsoft)
                    {
                        warnings.push(format!(
                            "fred_accounts[{i}]: only one microsoft account is supported; skipped"
                        ));
                        continue;
                    }
                    if email.is_some() || configured_cache.is_some() {
                        warnings.push(format!(
                            "fred_accounts[{i}]: email and token_cache are ignored for microsoft (use graph_token_cache)"
                        ));
                        email = None;
                    }
                    self.graph_token_cache_path()
                }
            };
            accounts.push(FredAccount {
                label,
                provider,
                email,
                token_cache,
            });
        }
        (FredAccounts::Configured(accounts), warnings)
    }

    /// Where the Google OAuth client JSON lives (`~` expanded).
    pub fn google_oauth_client_path(&self) -> PathBuf {
        match self
            .google_oauth_client
            .as_ref()
            .filter(|p| !p.as_os_str().is_empty())
        {
            Some(p) => expand_tilde(&p.to_string_lossy(), &home_dir()),
            None => default_config_path()
                .ok()
                .and_then(|p| p.parent().map(Path::to_path_buf))
                .unwrap_or_else(|| home_dir().join(".config").join("nostromo"))
                .join("google-oauth-client.json"),
        }
    }

    /// Folder whose children are the code repos. Resolution order:
    /// `$NOSTROMO_CODE_ROOT` → `code_root` in `config.toml` → `~/Code`.
    /// A leading `~` is expanded in either source.
    pub fn code_root_dir(&self) -> PathBuf {
        resolve_code_root(
            std::env::var_os("NOSTROMO_CODE_ROOT").as_deref(),
            self.code_root.as_deref(),
            &home_dir(),
        )
    }

    /// The repo whose `.claude/lambert/` holds the plan tree: `[lambert] root`
    /// (a leading `~` expanded), else `<code root>/nostromo`.
    pub fn lambert_root(&self) -> PathBuf {
        match self
            .lambert
            .root
            .as_ref()
            .filter(|p| !p.as_os_str().is_empty())
        {
            Some(p) => expand_tilde(&p.to_string_lossy(), &home_dir()),
            None => self.code_root_dir().join("nostromo"),
        }
    }

    /// The Lambert settings: each `[lambert]` value that is set, over
    /// `lambert-core`'s defaults (and, for job plans, Nostromo's).
    pub fn lambert_settings(&self) -> lambert_core::config::LambertSettings {
        let l = &self.lambert;
        let d = lambert_core::config::LambertSettings::default();
        lambert_core::config::LambertSettings {
            framer_model: l.framer_model.clone().unwrap_or(d.framer_model),
            framer_step_budget_usd: l.framer_step_budget_usd.unwrap_or(d.framer_step_budget_usd),
            framer_run_budget_usd: l.framer_run_budget_usd.unwrap_or(d.framer_run_budget_usd),
            framer_parallel_steps: l.framer_parallel_steps.unwrap_or(d.framer_parallel_steps),
            framer_context_threshold_tokens: l
                .framer_context_threshold_tokens
                .unwrap_or(d.framer_context_threshold_tokens),
            job_plan: self.lambert_job_plan_settings(d.job_plan),
        }
    }

    /// What `lambert.job_plan` writes that the tree does not say.
    fn lambert_job_plan_settings(
        &self,
        d: lambert_core::config::JobPlanSettings,
    ) -> lambert_core::config::JobPlanSettings {
        let l = &self.lambert;
        let root_name = || {
            self.lambert_root()
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        lambert_core::config::JobPlanSettings {
            repo: l.job_plan_repo.clone().unwrap_or_else(root_name),
            base_branch: l
                .job_plan_base_branch
                .clone()
                .unwrap_or_else(|| "main".to_owned()),
            branch_prefix: l.job_plan_branch_prefix.clone().unwrap_or(d.branch_prefix),
            plans_dir: l.job_plan_plans_dir.clone().unwrap_or(d.plans_dir),
            rules: l.job_plan_rules.clone().unwrap_or(d.rules),
            suggested_config: l
                .job_plan_suggested_config
                .clone()
                .unwrap_or_else(|| DEFAULT_JOB_PLAN_CONFIG.to_owned()),
        }
    }

    /// Resolved fred state directory.
    pub fn fred_state_dir(&self) -> PathBuf {
        self.fred_state
            .clone()
            .unwrap_or_else(|| home_dir().join(".claude").join("state").join("fred"))
    }

    /// `[perri_run]`, with a warning (naming the key, never the value) for each
    /// value out of range, which keeps its default.
    pub fn perri_run_settings(&self) -> (crate::perri_run::PerriRunConfig, Vec<String>) {
        crate::perri_run::PerriRunConfig::from_toml(self.perri_run.as_ref())
    }

    /// One warning when the file has a `[perri_auto]` section, naming its keys and
    /// never their values. Nothing in it has any effect.
    pub fn perri_auto_warning(&self) -> Option<String> {
        let section = self.perri_auto.as_ref()?;
        let keys: Vec<&str> = section
            .as_table()
            .map(|t| t.keys().map(String::as_str).collect())
            .unwrap_or_default();
        Some(format!(
            "[perri_auto] is ignored (keys: {}): Perri's auto mode has no settings here and is turned on only at the Mac app",
            if keys.is_empty() { "none".to_string() } else { keys.join(", ") }
        ))
    }

    /// Resolved perri state directory.
    pub fn perri_state_dir(&self) -> PathBuf {
        self.perri_state
            .clone()
            .unwrap_or_else(|| home_dir().join(".claude").join("state").join("perri"))
    }

    /// Resolved claude bin directory.
    pub fn claude_bin_dir(&self) -> PathBuf {
        self.claude_bin
            .clone()
            .unwrap_or_else(|| home_dir().join(".claude").join("bin"))
    }

    /// Resolved Graph OAuth2 token cache path.
    /// How Microsoft sign-ins are done; see [`Config::graph_device_code`].
    pub fn graph_sign_in_method(&self) -> SignInMethod {
        if self.graph_device_code {
            SignInMethod::DeviceCode
        } else {
            SignInMethod::Browser
        }
    }

    pub fn graph_token_cache_path(&self) -> PathBuf {
        self.graph_token_cache.clone().unwrap_or_else(|| {
            home_dir()
                .join(".cache")
                .join("nostromo")
                .join("graph-token.json")
        })
    }

    /// The mode this daemon runs in: `NOSTROMD_MODE` (`primary` or `satellite`),
    /// else `mode`. An unrecognised env value is ignored.
    pub fn resolved_mode(&self) -> DaemonMode {
        match std::env::var(MODE_ENV)
            .ok()
            .map(|v| v.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("satellite") => DaemonMode::Satellite,
            Some("primary") => DaemonMode::Primary,
            _ => self.mode,
        }
    }

    /// The satellite's host name, validated, plus its `[uplink]` table (with
    /// `NOSTROMD_UPLINK_URL` applied). Errors say what to fix; a `work`
    /// satellite must name itself.
    pub fn satellite_setup(&self) -> Result<SatelliteSetup> {
        let setup = self.satellite_setup_unchecked()?;
        // The same rules for the url NOSTROMD_UPLINK_URL gave.
        setup.uplink.transport()?;
        Ok(setup)
    }

    /// [`Self::satellite_setup`] without the url/pin check: the daemon starts
    /// with it so a refused `[uplink]` url or pin stops only the uplink (which
    /// checks again and tells the Mac), not the daemon serving its Mac.
    pub fn satellite_setup_unchecked(&self) -> Result<SatelliteSetup> {
        let mut uplink = self
            .uplink
            .clone()
            .context("mode = \"satellite\" needs an [uplink] table with a url")?;
        if let Ok(url) = std::env::var(UPLINK_URL_ENV) {
            if !url.trim().is_empty() {
                uplink.url = url.trim().to_string();
            }
        }
        anyhow::ensure!(!uplink.url.is_empty(), "[uplink] url is not set");
        let host = match (&self.host_name, uplink.egress) {
            (Some(h), _) => h.clone(),
            (None, crate::ipc::devices::Egress::Work) => anyhow::bail!(
                "a work satellite needs an explicit host_name (a managed laptop's OS name may be a person's name)"
            ),
            (None, _) => hostname::get()
                .ok()
                .and_then(|h| h.into_string().ok())
                .and_then(|h| h.split('.').next().map(str::to_ascii_lowercase))
                .unwrap_or_default(),
        };
        anyhow::ensure!(
            valid_host_name(&host),
            "host_name must match ^[a-z][a-z0-9-]{{0,15}}$"
        );
        let phi_repos = resolve_phi_repos(&uplink.phi_repos, &uplink.phi_repos_exempt)?.repos;
        Ok(SatelliteSetup {
            host,
            uplink,
            phi_repos,
        })
    }

    /// Resolved TCP listen address.
    ///
    /// Resolution order: `NOSTROMD_TCP_ADDR` env var → `config.toml tcp_addr`
    /// → `DEFAULT_TCP_ADDR` (`127.0.0.1:47100`, loopback only; the TCP listener has no
    /// authentication, so only set `NOSTROMD_TCP_ADDR` to a LAN address on a network you trust).
    pub fn tcp_listen_addr(&self) -> SocketAddr {
        if let Ok(v) = std::env::var(TCP_ADDR_ENV) {
            if let Ok(addr) = v.parse() {
                return addr;
            }
        }
        self.tcp_addr
            .unwrap_or_else(|| DEFAULT_TCP_ADDR.parse().expect("valid default TCP addr"))
    }

    /// Resolved WebSocket listen address, or `None` when it is switched off.
    ///
    /// Resolution order: `NOSTROMD_WS_ADDR` → `config.toml ws_addr` →
    /// `DEFAULT_WS_ADDR`. The value `off` disables the listener.
    pub fn ws_listen_addr(&self) -> Option<SocketAddr> {
        parse_ws_addr(self.raw_ws_addr().as_deref()).0
    }

    /// Why the configured WebSocket address is not being used, when it is
    /// unparseable (the listener then falls back to loopback). For the daemon
    /// to log at startup.
    pub fn ws_addr_warning(&self) -> Option<String> {
        parse_ws_addr(self.raw_ws_addr().as_deref()).1
    }

    fn raw_ws_addr(&self) -> Option<String> {
        std::env::var(WS_ADDR_ENV)
            .ok()
            .or_else(|| self.ws_addr.clone())
    }

    /// The startup line about the device listener's transport, given the TLS
    /// identity's fingerprint when it loaded. `None`: nothing to say (a
    /// loopback listener with neither TLS nor `require_tls`).
    pub fn transport_startup_line(
        &self,
        bound: SocketAddr,
        fingerprint: Option<&str>,
    ) -> Option<(StartupLevel, String)> {
        match (self.devices.require_tls.is_on(), fingerprint) {
            (true, Some(_)) => Some((
                StartupLevel::Info,
                "require_tls on: plaintext from the network is refused (426)".to_string(),
            )),
            (true, None) => Some((
                StartupLevel::Error,
                "require_tls on but the TLS identity did not load: every connection from the \
                 network is refused (426) until it does"
                    .to_string(),
            )),
            (false, Some(fp)) => Some((
                StartupLevel::Info,
                format!(
                    "TLS available on {bound} (fingerprint {fp}); plaintext still accepted (require_tls off)"
                ),
            )),
            (false, None) if !bound.ip().is_loopback() => Some((
                StartupLevel::Warn,
                format!(
                    "WebSocket listener {bound} is reachable beyond this machine and TLS is off: \
                     device tokens cross the network as plaintext. Fix the TLS identity \
                     (`nostromo tls show`) or bind the listener to a WireGuard address only."
                ),
            )),
            (false, None) => None,
        }
    }

    /// The host devices are told to connect to: `pair_host`, else the bound
    /// address when it is specific, else the first non-loopback, non-link-local
    /// IPv4 address of this host.
    pub fn resolve_pair_host(&self, bound: SocketAddr) -> String {
        if let Some(host) = self.pair_host.as_deref().map(str::trim) {
            if !host.is_empty() {
                return host.to_string();
            }
        }
        if !bound.ip().is_unspecified() {
            return bound.ip().to_string();
        }
        outbound_ipv4()
            .map(|ip| ip.to_string())
            .unwrap_or_else(|| bound.ip().to_string())
    }

    pub fn mailbox_poll_interval(&self) -> Duration {
        Duration::from_secs(self.mailbox_poll_secs)
    }

    pub fn calendar_poll_interval(&self) -> Duration {
        Duration::from_secs(self.calendar_poll_secs)
    }

    pub fn pr_queue_poll_interval(&self) -> Duration {
        Duration::from_secs(self.pr_queue_poll_secs)
    }

    pub fn pr_diff_poll_interval(&self) -> Duration {
        Duration::from_secs(self.pr_diff_poll_secs)
    }
}

/// The WebSocket address a raw setting means, and a warning when it is unusable.
fn parse_ws_addr(raw: Option<&str>) -> (Option<SocketAddr>, Option<String>) {
    let default = || DEFAULT_WS_ADDR.parse().expect("valid default WS addr");
    match raw.map(str::trim) {
        Some(v) if v.eq_ignore_ascii_case("off") => (None, None),
        Some(v) => match v.parse() {
            Ok(addr) => (Some(addr), None),
            Err(_) => (
                Some(default()),
                Some(format!(
                    "ws_addr {v:?} is not a socket address (host:port); listening on {DEFAULT_WS_ADDR} instead"
                )),
            ),
        },
        None => (Some(default()), None),
    }
}

/// Which backend serves a Fred account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FredProvider {
    Google,
    Microsoft,
}

/// One resolved `[[fred_accounts]]` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FredAccount {
    pub label: String,
    pub provider: FredProvider,
    /// Lower-cased; the login hint and the expected identity (Google).
    pub email: Option<String>,
    pub token_cache: PathBuf,
}

/// Result of [`Config::resolve_fred_accounts`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FredAccounts {
    /// No `fred_accounts` key: the original single Microsoft code path.
    Legacy,
    Configured(Vec<FredAccount>),
}

/// `^[a-z0-9][a-z0-9_-]{0,31}$`. No `:` so a label can prefix item ids.
fn valid_account_label(label: &str) -> bool {
    let mut chars = label.chars();
    let first_ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    first_ok
        && label.len() <= 32
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

fn expand_tilde(path: &str, home: &Path) -> PathBuf {
    match path.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None if path == "~" => home.to_path_buf(),
        None => PathBuf::from(path),
    }
}

/// Where `config.toml` lives by default.
pub fn default_config_path() -> Result<PathBuf> {
    if let Some(proj) = directories::ProjectDirs::from("", "", "nostromo") {
        Ok(proj.config_dir().join("config.toml"))
    } else {
        Ok(home_dir()
            .join(".config")
            .join("nostromo")
            .join("config.toml"))
    }
}

/// Pure core of [`Config::code_root_dir`]: `env` wins over `configured`, which
/// wins over `<home>/Code`. Empty values are ignored; a leading `~` expands to `home`.
pub fn resolve_code_root(
    env: Option<&std::ffi::OsStr>,
    configured: Option<&Path>,
    home: &Path,
) -> PathBuf {
    let chosen = env
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            configured
                .filter(|p| !p.as_os_str().is_empty())
                .map(Path::to_path_buf)
        });
    match chosen {
        Some(p) => match p.strip_prefix("~") {
            Ok(rest) => home.join(rest),
            Err(_) => p,
        },
        None => home.join("Code"),
    }
}

fn home_dir() -> PathBuf {
    std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("."))
}

#[cfg(test)]
mod code_root_tests {
    use super::*;
    use std::ffi::OsStr;

    const HOME: &str = "/Users/me";

    fn resolve(env: Option<&str>, cfg: Option<&str>) -> PathBuf {
        resolve_code_root(env.map(OsStr::new), cfg.map(Path::new), Path::new(HOME))
    }

    #[test]
    fn defaults_to_home_code_so_existing_setups_are_unchanged() {
        assert_eq!(resolve(None, None), PathBuf::from("/Users/me/Code"));
    }

    #[test]
    fn config_overrides_the_default() {
        assert_eq!(resolve(None, Some("/work/src")), PathBuf::from("/work/src"));
    }

    #[test]
    fn env_overrides_config() {
        assert_eq!(
            resolve(Some("/env"), Some("/work/src")),
            PathBuf::from("/env")
        );
    }

    #[test]
    fn empty_values_fall_through() {
        assert_eq!(resolve(Some(""), Some("")), PathBuf::from("/Users/me/Code"));
        assert_eq!(
            resolve(Some(""), Some("/work/src")),
            PathBuf::from("/work/src")
        );
    }

    #[test]
    fn tilde_expands() {
        assert_eq!(
            resolve(None, Some("~/Software Development")),
            PathBuf::from("/Users/me/Software Development")
        );
        assert_eq!(resolve(Some("~"), None), PathBuf::from("/Users/me"));
    }

    #[test]
    fn parses_from_toml() {
        let cfg: Config = toml::from_str("code_root = \"~/Software Development\"").unwrap();
        assert_eq!(cfg.code_root, Some(PathBuf::from("~/Software Development")));
    }
}

#[cfg(test)]
mod agents_tests {
    use super::*;

    fn parse(s: &str) -> Config {
        toml::from_str::<Config>(s).unwrap()
    }

    #[test]
    fn no_agents_table_enables_everything() {
        let (e, w) = parse("").resolve_agents();
        assert_eq!(e, crate::agents::EnabledAgents::all());
        assert!(w.is_empty());
    }

    #[test]
    fn fred_disabled_disables_only_fred() {
        let (e, _) = parse("[agents.fred]\nenabled = false\n").resolve_agents();
        assert!(!e.fred && e.perri && e.teri);
    }

    #[test]
    fn empty_agent_table_keeps_it_enabled() {
        let (e, _) = parse("[agents.perri]\n").resolve_agents();
        assert!(e.perri);
    }

    #[test]
    fn extra_keys_are_ignored() {
        let (e, w) =
            parse("[agents.fred]\nenabled = false\nmail_provider = \"gmail\"\n").resolve_agents();
        assert!(!e.fred);
        assert!(w.is_empty());
    }

    #[test]
    fn mother_disabled_is_ignored_with_a_warning() {
        let (e, w) = parse("[agents.mother]\nenabled = false\n").resolve_agents();
        assert_eq!(e, crate::agents::EnabledAgents::all());
        assert_eq!(w.len(), 1);
        assert!(w[0].contains("mother"));
    }

    #[test]
    fn unknown_agent_is_ignored_with_a_warning() {
        let (e, w) = parse("[agents.bob]\nenabled = false\n").resolve_agents();
        assert_eq!(e, crate::agents::EnabledAgents::all());
        assert_eq!(w.len(), 1);
        assert!(w[0].contains("bob"));
    }

    #[test]
    fn malformed_agents_shapes_never_fail_the_load() {
        for src in [
            "[agents]\nfred = false\n",
            "[agents.fred]\nenabled = \"no\"\n",
            "agents = 3\n",
        ] {
            let cfg = toml::from_str::<Config>(src).expect(src);
            let (e, w) = cfg.resolve_agents();
            assert_eq!(e, crate::agents::EnabledAgents::all(), "{src}");
            assert_eq!(w.len(), 1, "{src}");
        }
    }
}

#[cfg(test)]
mod fred_accounts_tests {
    use super::*;

    fn parse(s: &str) -> Config {
        toml::from_str::<Config>(s).unwrap()
    }

    #[test]
    fn absent_means_legacy() {
        let (a, w) = parse("").resolve_fred_accounts();
        assert_eq!(a, FredAccounts::Legacy);
        assert!(w.is_empty());
    }

    #[test]
    fn two_google_accounts_resolve_in_order_with_default_token_paths() {
        let cfg = parse(
            "[[fred_accounts]]\nlabel = \"personal\"\nprovider = \"google\"\nemail = \" Me@Gmail.com \"\n\
             [[fred_accounts]]\nlabel = \"family\"\nprovider = \"google\"\n",
        );
        let (a, w) = cfg.resolve_fred_accounts();
        assert!(w.is_empty(), "{w:?}");
        let FredAccounts::Configured(list) = a else {
            panic!("expected configured")
        };
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].label, "personal");
        assert_eq!(list[0].email.as_deref(), Some("me@gmail.com"));
        assert!(list[0]
            .token_cache
            .ends_with(".cache/nostromo/google-personal-token.json"));
        assert!(list[1].token_cache.ends_with("google-family-token.json"));
    }

    #[test]
    fn invalid_entries_are_skipped_with_a_warning_that_omits_values() {
        let cfg = parse(
            "[[fred_accounts]]\nlabel = \"Bad:Label\"\nprovider = \"google\"\n\
             [[fred_accounts]]\nlabel = \"ok\"\nprovider = \"google\"\n\
             [[fred_accounts]]\nlabel = \"OK\"\nprovider = \"google\"\n\
             [[fred_accounts]]\nlabel = \"odd\"\nprovider = \"yahoo\"\n\
             [[fred_accounts]]\nlabel = \"work\"\nprovider = \"microsoft\"\n\
             [[fred_accounts]]\nlabel = \"work2\"\nprovider = \"microsoft\"\n",
        );
        let (a, w) = cfg.resolve_fred_accounts();
        let FredAccounts::Configured(list) = a else {
            panic!("expected configured")
        };
        let labels: Vec<&str> = list.iter().map(|a| a.label.as_str()).collect();
        assert_eq!(labels, ["ok", "work"]);
        assert_eq!(w.len(), 4, "{w:?}");
        assert!(w
            .iter()
            .all(|m| !m.contains("Bad:Label") && !m.contains("yahoo")));
        assert!(w[0].contains("fred_accounts[0]"));
    }

    #[test]
    fn non_array_value_is_configured_empty_with_a_warning() {
        let (a, w) = parse("fred_accounts = 3\n").resolve_fred_accounts();
        assert_eq!(a, FredAccounts::Configured(vec![]));
        assert_eq!(w.len(), 1);
    }

    #[test]
    fn tilde_expands_in_token_cache() {
        let cfg = parse("[[fred_accounts]]\nlabel = \"a\"\nprovider = \"google\"\ntoken_cache = \"~/tok.json\"\n");
        let (a, _) = cfg.resolve_fred_accounts();
        let FredAccounts::Configured(list) = a else {
            panic!()
        };
        assert_eq!(list[0].token_cache, home_dir().join("tok.json"));
    }

    #[test]
    fn microsoft_entry_ignores_email_and_token_cache_with_a_warning() {
        let cfg = parse(
            "[[fred_accounts]]\nlabel = \"w\"\nprovider = \"microsoft\"\nemail = \"a@b.c\"\n",
        );
        let (a, w) = cfg.resolve_fred_accounts();
        let FredAccounts::Configured(list) = a else {
            panic!()
        };
        assert_eq!(list[0].email, None);
        assert_eq!(list[0].token_cache, cfg.graph_token_cache_path());
        assert_eq!(w.len(), 1);
    }

    #[test]
    fn malformed_shapes_never_fail_the_load() {
        for src in [
            "fred_accounts = \"x\"\n",
            "[fred_accounts]\nlabel = \"a\"\n",
            "fred_accounts = [1, 2]\n",
            "[[fred_accounts]]\nlabel = 5\n",
        ] {
            let cfg = toml::from_str::<Config>(src).expect(src);
            let (a, w) = cfg.resolve_fred_accounts();
            assert_eq!(a, FredAccounts::Configured(vec![]), "{src}");
            assert!(!w.is_empty(), "{src}");
        }
    }

    #[test]
    fn oauth_client_path_defaults_next_to_the_config_and_expands_tilde() {
        assert!(parse("")
            .google_oauth_client_path()
            .ends_with("google-oauth-client.json"));
        let cfg = parse("google_oauth_client = \"~/c.json\"\n");
        assert_eq!(cfg.google_oauth_client_path(), home_dir().join("c.json"));
    }
}

#[cfg(test)]
mod authored_prs_exclude_orgs_tests {
    use super::*;

    fn resolve(s: &str) -> (Vec<String>, Vec<String>) {
        toml::from_str::<Config>(s)
            .unwrap()
            .resolve_authored_prs_exclude_orgs()
    }

    #[test]
    fn absent_means_nothing_is_excluded() {
        let (orgs, warnings) = resolve("");
        assert!(orgs.is_empty() && warnings.is_empty());
        assert!(Config::default().authored_prs_exclude_orgs.is_none());
    }

    #[test]
    fn a_valid_list_is_lowercased_and_deduplicated() {
        let (orgs, w) =
            resolve("authored_prs_exclude_orgs = [\"Carefeed\", \" other-org \", \"carefeed\"]\n");
        assert_eq!(orgs, ["carefeed", "other-org"]);
        assert!(w.is_empty());
    }

    #[test]
    fn empty_entries_are_dropped_without_a_warning() {
        let (orgs, w) = resolve("authored_prs_exclude_orgs = [\"\", \"  \", \"a\"]\n");
        assert_eq!(orgs, ["a"]);
        assert!(w.is_empty());
    }

    #[test]
    fn invalid_entries_are_ignored_with_one_warning_naming_only_the_key() {
        let (orgs, w) = resolve(
            "authored_prs_exclude_orgs = [\"secretorg/repo\", \"bad org\", \"un_der\", 7, \"fine\"]\n",
        );
        assert_eq!(orgs, ["fine"]);
        assert_eq!(w.len(), 1);
        assert!(w[0].contains("authored_prs_exclude_orgs"));
        for v in ["secretorg", "bad org", "un_der"] {
            assert!(!w[0].contains(v), "{}", w[0]);
        }
    }

    #[test]
    fn entries_beyond_five_are_ignored_with_a_count_only_warning() {
        let (orgs, w) =
            resolve("authored_prs_exclude_orgs = [\"a\",\"b\",\"c\",\"d\",\"e\",\"f\",\"g\"]\n");
        assert_eq!(orgs, ["a", "b", "c", "d", "e"]);
        assert_eq!(w.len(), 1);
        assert!(w[0].contains("2 entries beyond the limit"));
        assert!(w[0].contains("will still appear"));
        assert!(!w[0].contains("\"f\"") && !w[0].contains("g,"));
    }

    #[test]
    fn an_ignored_invalid_entry_says_its_prs_will_still_appear() {
        let (_, w) = resolve("authored_prs_exclude_orgs = [\"secret/repo\"]\n");
        assert!(w[0].contains("will still appear"), "{}", w[0]);
        assert!(!w[0].contains("secret"), "{}", w[0]);
    }

    #[test]
    fn a_value_that_is_not_an_array_never_fails_the_load() {
        for src in [
            "authored_prs_exclude_orgs = \"carefeed\"\n",
            "authored_prs_exclude_orgs = 3\n",
            "[authored_prs_exclude_orgs]\nx = 1\n",
        ] {
            let (orgs, w) = resolve(src);
            assert!(orgs.is_empty(), "{src}");
            assert_eq!(w.len(), 1, "{src}");
            assert!(!w[0].contains("carefeed"), "{src}");
        }
    }
}

/// This host's outward-facing IPv4 address: the source address the OS would use
/// to reach a public address. A UDP `connect` sends no packet.
fn outbound_ipv4() -> Option<std::net::Ipv4Addr> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("192.0.2.1:9").ok()?;
    match sock.local_addr().ok()?.ip() {
        std::net::IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_link_local() => Some(ip),
        _ => None,
    }
}

#[cfg(test)]
mod ws_addr_tests {
    use super::*;

    fn parse(s: &str) -> Config {
        toml::from_str(s).expect("config parses")
    }

    #[test]
    fn the_websocket_listener_defaults_to_loopback() {
        assert_eq!(
            parse("").ws_listen_addr(),
            Some("127.0.0.1:47101".parse().unwrap())
        );
    }

    #[test]
    fn ws_addr_opts_in_to_a_wider_bind_and_off_disables_it() {
        assert_eq!(
            parse("ws_addr = \"0.0.0.0:47101\"").ws_listen_addr(),
            Some("0.0.0.0:47101".parse().unwrap())
        );
        assert_eq!(parse("ws_addr = \"off\"").ws_listen_addr(), None);
    }

    #[test]
    fn a_bad_ws_addr_warns_and_falls_back_to_loopback() {
        let (addr, warning) = parse_ws_addr(Some("not-an-address"));
        assert_eq!(addr, Some(DEFAULT_WS_ADDR.parse().unwrap()));
        assert!(warning.unwrap().contains("not-an-address"));
        assert_eq!(parse_ws_addr(Some("off")), (None, None));
        let good = parse_ws_addr(Some("10.0.0.2:47101"));
        assert_eq!(good, (Some("10.0.0.2:47101".parse().unwrap()), None));
        assert_eq!(
            parse_ws_addr(None),
            (Some(DEFAULT_WS_ADDR.parse().unwrap()), None)
        );
    }

    #[test]
    fn the_transport_line_says_what_tls_and_require_tls_mean_here() {
        let wide: SocketAddr = "0.0.0.0:47101".parse().unwrap();
        let loopback: SocketAddr = "127.0.0.1:47101".parse().unwrap();
        let fp = Some("4F2A 91C3 7B10 E5D2");
        let on = parse("[devices]\nrequire_tls = true\n");
        assert_eq!(
            on.transport_startup_line(wide, fp),
            Some((
                StartupLevel::Info,
                "require_tls on: plaintext from the network is refused (426)".to_string()
            ))
        );
        let (level, _) = on.transport_startup_line(wide, None).unwrap();
        assert_eq!(level, StartupLevel::Error, "fails closed, loudly");
        assert_eq!(
            parse("").transport_startup_line(wide, fp),
            Some((
                StartupLevel::Info,
                "TLS available on 0.0.0.0:47101 (fingerprint 4F2A 91C3 7B10 E5D2); plaintext still accepted (require_tls off)"
                    .to_string()
            ))
        );
        let (level, warning) = parse("").transport_startup_line(wide, None).unwrap();
        assert_eq!(level, StartupLevel::Warn);
        assert!(warning.contains("TLS is off"), "{warning}");
        assert!(parse("").transport_startup_line(loopback, None).is_none());
    }

    #[test]
    fn the_pair_host_is_configured_or_the_specific_bound_address() {
        let bound: SocketAddr = "10.1.2.3:47101".parse().unwrap();
        assert_eq!(parse("").resolve_pair_host(bound), "10.1.2.3");
        assert_eq!(
            parse("pair_host = \"mac.vpn\"").resolve_pair_host(bound),
            "mac.vpn"
        );
    }
}

/// The `[push]` table (W13).
#[cfg(test)]
mod push_config_tests {
    use super::*;
    use crate::push::wire::HostClass;

    fn parse(text: &str) -> Config {
        toml::from_str(text).unwrap_or_else(|e| panic!("{text}: {e}"))
    }

    #[test]
    fn there_is_no_push_table_unless_the_config_has_one() {
        assert!(parse("").push.is_none());
        assert!(Config::default().push.is_none());
    }

    #[test]
    fn the_engine_is_enabled_unless_the_table_says_otherwise() {
        assert!(PushConfig::default().enabled);
        assert!(
            parse("[push]\nrelay_url = \"https://relay.example\"\n")
                .push
                .unwrap()
                .enabled
        );
        assert!(parse("[push]\n").push.unwrap().enabled);
        assert!(!parse("[push]\nenabled = false\n").push.unwrap().enabled);
    }

    #[test]
    fn the_tables_keys_are_read() {
        let cfg = parse(
            r#"
relay_url = "https://github-relay.example"

[push]
relay_url = "https://push.example/"
relay_token_path = "/tmp/token"
decision_grace_secs = 5
grace_secs = 7
state_dir = "/tmp/push"
work_owners = ["Acme"]

[push.hosts]
kobe = "work"
sendai = "personal"
"#,
        );
        let push = cfg.push.unwrap();
        assert_eq!(
            push.relay_url.as_deref(),
            Some("https://push.example/"),
            "not the GitHub relay's"
        );
        assert_eq!(push.relay_token_path, Some(PathBuf::from("/tmp/token")));
        assert_eq!(push.decision_grace_secs, Some(5));
        assert_eq!(push.grace_secs, Some(7));
        assert_eq!(push.state_dir, Some(PathBuf::from("/tmp/push")));
        assert_eq!(push.hosts.get("kobe"), Some(&HostClass::Work));
        assert_eq!(push.hosts.get("sendai"), Some(&HostClass::Personal));
        assert_eq!(
            cfg.relay_url.as_deref(),
            Some("https://github-relay.example")
        );
    }

    #[test]
    fn the_timings_default_to_none_so_the_engine_uses_the_prds_numbers() {
        let push = parse("[push]\n").push.unwrap();
        assert_eq!(push.grace_secs, None);
        assert_eq!(push.decision_grace_secs, None);
        assert!(push.hosts.is_empty(), "every host is work until classified");
    }

    fn owners(configured: &[&str]) -> Vec<String> {
        PushConfig {
            work_owners: configured.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
        .resolved_work_owners()
    }

    #[test]
    fn carefeed_is_always_a_work_owner_whatever_the_config_says() {
        assert_eq!(owners(&[]), ["Carefeed"]);
        assert_eq!(owners(&["Acme"]), ["Carefeed", "Acme"]);
        assert_eq!(
            owners(&["carefeed"]),
            ["Carefeed"],
            "the default's own spelling wins, once"
        );
        assert_eq!(owners(&["CAREFEED", "Acme"]), ["Carefeed", "Acme"]);
        assert_eq!(
            owners(&["", "  ", "Acme"]),
            ["Carefeed", "Acme"],
            "blank entries are ignored"
        );
    }

    #[test]
    fn the_list_can_only_grow_and_never_repeats_an_owner() {
        assert_eq!(owners(&["Acme", "acme", "ACME"]), ["Carefeed", "Acme"]);
        assert_eq!(owners(&[" Acme "]), ["Carefeed", "Acme"], "trimmed");
        for configured in [
            &["Acme"][..],
            &["Acme", "Initech"][..],
            &[][..],
            &["initech", "Acme"][..],
        ] {
            let resolved = owners(configured);
            assert_eq!(resolved[0], "Carefeed");
            for c in configured {
                assert!(
                    resolved.iter().any(|r| r.eq_ignore_ascii_case(c)),
                    "{c} is kept: {resolved:?}"
                );
            }
            let lower: std::collections::BTreeSet<String> =
                resolved.iter().map(|o| o.to_ascii_lowercase()).collect();
            assert_eq!(lower.len(), resolved.len(), "no repeats: {resolved:?}");
        }
    }
}

#[cfg(test)]
mod share_pictures_tests {
    use super::*;

    fn uplink(toml: &str) -> UplinkConfig {
        toml::from_str::<Config>(toml).unwrap().uplink.unwrap()
    }

    #[test]
    fn an_absent_share_pictures_key_means_on() {
        let up = uplink("[uplink]\nurl = \"ws://primary:47101\"\n");
        assert!(up.share_pictures);
        assert!(UplinkConfig::default().share_pictures);
    }

    #[test]
    fn share_pictures_false_parses() {
        let up = uplink("[uplink]\nurl = \"ws://primary:47101\"\nshare_pictures = false\n");
        assert!(!up.share_pictures);
    }
}

#[cfg(test)]
mod share_transcripts_tests {
    use super::*;

    fn uplink(s: &str) -> UplinkConfig {
        toml::from_str::<Config>(s).unwrap().uplink.unwrap()
    }

    #[test]
    fn an_absent_share_transcripts_key_means_open() {
        let up = uplink("[uplink]\nurl = \"ws://primary:47101\"\negress = \"personal\"\n");
        assert!(up.share_transcripts);
        assert!(UplinkConfig::default().share_transcripts);
    }

    #[test]
    fn share_transcripts_false_parses() {
        let up = uplink("[uplink]\nurl = \"ws://primary:47101\"\nshare_transcripts = false\n");
        assert!(!up.share_transcripts);
    }
}

#[cfg(test)]
mod perri_review_wake_tests {
    use super::*;

    #[test]
    fn a_review_requested_of_the_user_does_not_wake_perri_unless_the_config_says_so() {
        let absent: Config = toml::from_str("").unwrap();
        assert!(!absent.perri_review_wake);
        assert!(!Config::default().perri_review_wake);
    }

    #[test]
    fn perri_review_wake_true_parses_and_false_stays_off() {
        let on: Config = toml::from_str("perri_review_wake = true\n").unwrap();
        assert!(on.perri_review_wake);
        let off: Config = toml::from_str("perri_review_wake = false\n").unwrap();
        assert!(!off.perri_review_wake);
    }
}

#[cfg(test)]
mod focus_subscriptions_tests {
    use super::*;

    #[test]
    fn subscriptions_are_off_unless_the_config_says_so() {
        let absent: Config = toml::from_str("").unwrap();
        assert!(!absent.focus_subscriptions);
        assert!(absent.subscriptions.is_none());
        assert!(!Config::default().focus_subscriptions);
        assert!(Config::default().subscriptions.is_none());
    }

    #[test]
    fn observe_peer_messages_is_off_unless_set() {
        let absent: Config = toml::from_str("").unwrap();
        assert!(!absent.observe_peer_messages);
        assert!(!Config::default().observe_peer_messages);
        let on: Config = toml::from_str("observe_peer_messages = true\n").unwrap();
        assert!(on.observe_peer_messages);
        let off: Config = toml::from_str("observe_peer_messages = false\n").unwrap();
        assert!(!off.observe_peer_messages);
    }

    #[test]
    fn focus_subscriptions_true_parses_and_false_stays_off() {
        let on: Config = toml::from_str("focus_subscriptions = true\n").unwrap();
        assert!(on.focus_subscriptions);
        let off: Config = toml::from_str("focus_subscriptions = false\n").unwrap();
        assert!(!off.focus_subscriptions);
    }

    #[test]
    fn the_subscriptions_table_array_is_kept_raw_for_the_notice_engine_to_resolve() {
        let config: Config = toml::from_str(
            r#"
focus_subscriptions = true

[[subscriptions]]
name = "standup"
focus = "teri"
calendar = { account = "work", series_id = "S1" }
action = "/standup-report --instance {instance_id}"
"#,
        )
        .unwrap();
        let raw = config.subscriptions.expect("the subscriptions key is kept");
        let list = raw.as_array().expect("an array of tables");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["name"].as_str(), Some("standup"));
        assert_eq!(list[0]["focus"].as_str(), Some("teri"));
        assert_eq!(list[0]["calendar"]["account"].as_str(), Some("work"));
    }

    #[test]
    fn a_subscriptions_value_of_the_wrong_type_never_fails_the_load() {
        let config: Config = toml::from_str("subscriptions = \"nope\"\n").unwrap();
        assert!(config.subscriptions.is_some());
        assert!(!config.focus_subscriptions);
    }
}

/// The PHI repository list and its one explicit exemption (`phi_repos_exempt`).
///
/// The built-in list (`admin-portal`, `referral-monitor`) can be added to by
/// `phi_repos`; the only way to take a built-in name off it is to name it, exactly,
/// in `phi_repos_exempt`. These pin that contract at its one resolution point and
/// through the config file.
#[cfg(test)]
mod phi_exemption_tests {
    use super::*;

    const AP: &str = "admin-portal";
    const RM: &str = "referral-monitor";

    fn v(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    fn parse(text: &str) -> Config {
        toml::from_str(text).unwrap_or_else(|e| panic!("{text}: {e}"))
    }

    fn satellite_toml(uplink_extra: &str) -> String {
        format!(
            "host_name = \"kobe\"\n[uplink]\nurl = \"ws://primary.example:47101\"\negress = \"personal\"\n{uplink_extra}\n"
        )
    }

    fn sorted(mut names: Vec<String>) -> Vec<String> {
        names.sort();
        names
    }

    // ── the default ───────────────────────────────────────────────────────────

    #[test]
    fn the_built_in_phi_list_is_exactly_admin_portal_and_referral_monitor() {
        assert_eq!(DEFAULT_PHI_REPOS, [AP, RM]);
        let r = resolve_phi_repos(&[], &[]).unwrap();
        assert_eq!(r.repos, [AP, RM]);
        assert!(r.exempted.is_empty(), "nothing is exempt by default");
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    }

    #[test]
    fn with_no_phi_repos_exempt_key_a_satellite_and_a_push_table_use_exactly_the_built_in_list() {
        let setup = parse(&satellite_toml("")).satellite_setup().unwrap();
        assert_eq!(setup.phi_repos, [AP, RM]);
        assert!(setup.uplink.phi_repos_exempt.is_empty());

        assert_eq!(PushConfig::default().resolved_phi_repos(), [AP, RM]);
        assert!(PushConfig::default().exempted_phi_repos().is_empty());
        let pushed = parse("[push]\n").push.unwrap();
        assert_eq!(pushed.resolved_phi_repos(), [AP, RM]);
    }

    // ── what an exemption removes ─────────────────────────────────────────────

    #[test]
    fn resolving_the_list_with_additions_and_exemptions() {
        // (case, added, exempt, repos, exempted)
        type Case = (
            &'static str,
            Vec<String>,
            Vec<String>,
            Vec<String>,
            Vec<String>,
        );
        let cases: Vec<Case> = vec![
            ("no exemption", v(&[]), v(&[]), v(&[AP, RM]), v(&[])),
            ("exempt one", v(&[]), v(&[AP]), v(&[RM]), v(&[AP])),
            ("exempt the other", v(&[]), v(&[RM]), v(&[AP]), v(&[RM])),
            ("exempt both", v(&[]), v(&[AP, RM]), v(&[]), v(&[AP, RM])),
            (
                "exempt both, listed the other way round",
                v(&[]),
                v(&[RM, AP]),
                v(&[]),
                v(&[AP, RM]),
            ),
            (
                "case does not matter to the exemption",
                v(&[]),
                v(&["Admin-Portal"]),
                v(&[RM]),
                v(&[AP]),
            ),
            (
                "upper case, both",
                v(&[]),
                v(&["ADMIN-PORTAL", "Referral-Monitor"]),
                v(&[]),
                v(&[AP, RM]),
            ),
            (
                "additions are appended after the surviving defaults",
                v(&["ledger", "billing"]),
                v(&[RM]),
                v(&[AP, "ledger", "billing"]),
                v(&[RM]),
            ),
            (
                "additions with nothing exempt still follow the defaults",
                v(&["ledger"]),
                v(&[]),
                v(&[AP, RM, "ledger"]),
                v(&[]),
            ),
            (
                "an exemption never touches an unrelated addition",
                v(&["ledger"]),
                v(&[AP, RM]),
                v(&["ledger"]),
                v(&[AP, RM]),
            ),
            (
                "duplicates in the exempt list collapse",
                v(&[]),
                v(&[AP, AP, "ADMIN-PORTAL"]),
                v(&[RM]),
                v(&[AP]),
            ),
            (
                "duplicates in the added list collapse, case ignored",
                v(&["ledger", "Ledger", "LEDGER"]),
                v(&[]),
                v(&[AP, RM, "ledger"]),
                v(&[]),
            ),
            (
                "blank additions are ignored",
                v(&["", "   "]),
                v(&[]),
                v(&[AP, RM]),
                v(&[]),
            ),
        ];
        for (why, added, exempt, repos, exempted) in cases {
            let r = resolve_phi_repos(&added, &exempt).unwrap_or_else(|e| panic!("{why}: {e:#}"));
            assert_eq!(r.repos, repos, "{why}: repos");
            assert_eq!(sorted(r.exempted), exempted, "{why}: exempted");
        }
    }

    #[test]
    fn an_exemption_in_effect_is_not_a_warning() {
        let r = resolve_phi_repos(&[], &v(&[AP])).unwrap();
        assert!(r.warnings.is_empty(), "{:?}", r.warnings);
    }

    // ── an operator-added name always wins ────────────────────────────────────

    #[test]
    fn a_name_in_both_phi_repos_and_phi_repos_exempt_stays_protected_with_a_warning() {
        for (added, exempt) in [
            (v(&[AP]), v(&[AP])),
            (v(&["Admin-Portal"]), v(&[AP])),
            (v(&[AP]), v(&["ADMIN-PORTAL"])),
            (v(&["admin_portal"]), v(&[AP])),
            (v(&["Admin Portal.git"]), v(&[AP])),
        ] {
            let r = resolve_phi_repos(&added, &exempt).unwrap();
            assert!(
                r.repos.iter().any(|n| n == AP),
                "{added:?} / {exempt:?}: still listed: {:?}",
                r.repos
            );
            assert!(
                !r.exempted.iter().any(|n| n == AP),
                "{added:?} / {exempt:?}: not exempted: {:?}",
                r.exempted
            );
            assert!(
                r.warnings.iter().any(|w| w.contains(AP)),
                "{added:?} / {exempt:?}: the operator is told: {:?}",
                r.warnings
            );
            // The other built-in is untouched.
            assert!(r.repos.iter().any(|n| n == RM));
        }
    }

    #[test]
    fn operator_wins_for_one_name_leaves_the_other_exemption_working() {
        let r = resolve_phi_repos(&v(&[AP]), &v(&[AP, RM])).unwrap();
        assert_eq!(
            r.repos,
            [AP],
            "admin-portal protected, referral-monitor exempt"
        );
        assert_eq!(r.exempted, [RM]);
        assert!(
            r.warnings.iter().any(|w| w.contains(AP)),
            "{:?}",
            r.warnings
        );
    }

    // ── a name that is not on the built-in list ───────────────────────────────

    #[test]
    fn exempting_a_name_that_is_not_built_in_warns_and_changes_nothing() {
        let r = resolve_phi_repos(&[], &v(&["ledger"])).unwrap();
        assert_eq!(r.repos, [AP, RM]);
        assert!(r.exempted.is_empty());
        assert!(
            r.warnings.iter().any(|w| w.contains("ledger")),
            "{:?}",
            r.warnings
        );
    }

    #[test]
    fn exempting_an_operator_added_name_does_not_remove_it() {
        // `phi_repos_exempt` loosens the built-in list only.
        let r = resolve_phi_repos(&v(&["ledger"]), &v(&["ledger"])).unwrap();
        assert_eq!(r.repos, [AP, RM, "ledger"]);
        assert!(r.exempted.is_empty());
        assert!(!r.warnings.is_empty());
    }

    #[test]
    fn a_name_is_exempted_only_when_it_matches_exactly_not_as_a_prefix_or_a_part() {
        for near in [
            "admin",
            "portal",
            "admin-portal-feat-x",
            "admin-portals",
            "referral",
        ] {
            let r = resolve_phi_repos(&[], &v(&[near])).unwrap();
            assert_eq!(r.repos, [AP, RM], "{near} exempts nothing");
            assert!(r.exempted.is_empty(), "{near}");
        }
    }

    // ── no wildcards, no blanks ───────────────────────────────────────────────

    #[test]
    fn an_empty_or_wildcard_exemption_is_refused_with_an_error_naming_the_key() {
        for bad in [
            "",
            "   ",
            "*",
            "**",
            "admin-*",
            "*-portal",
            "?",
            "admin-portal?",
            "[ab]",
            "admin[-]portal",
            "{admin-portal,referral-monitor}",
            "a]",
            "a}",
            "a{",
        ] {
            let err =
                resolve_phi_repos(&[], &v(&[bad])).expect_err(&format!("{bad:?} must be refused"));
            assert!(
                format!("{err:#}").contains("phi_repos_exempt"),
                "{bad:?}: {err:#}"
            );
        }
    }

    #[test]
    fn one_bad_entry_refuses_the_whole_list_so_nothing_is_half_exempted() {
        for list in [
            v(&[AP, "*"]),
            v(&["*", AP]),
            v(&[AP, ""]),
            v(&[RM, "admin-*"]),
        ] {
            assert!(resolve_phi_repos(&[], &list).is_err(), "{list:?}");
        }
    }

    #[test]
    fn a_wildcard_never_exempts_anything_even_when_added_names_are_present() {
        assert!(resolve_phi_repos(&v(&["ledger"]), &v(&["*"])).is_err());
    }

    // ── the config file ───────────────────────────────────────────────────────

    #[test]
    fn the_uplink_tables_phi_repos_exempt_key_is_read() {
        let cfg = parse(&satellite_toml(
            "phi_repos_exempt = [\"admin-portal\", \"Referral-Monitor\"]",
        ));
        let uplink = cfg.uplink.as_ref().unwrap();
        assert_eq!(
            uplink.phi_repos_exempt,
            ["admin-portal", "Referral-Monitor"]
        );
        assert!(parse(&satellite_toml(""))
            .uplink
            .unwrap()
            .phi_repos_exempt
            .is_empty());
    }

    #[test]
    fn the_push_tables_phi_repos_exempt_key_is_read() {
        let push = parse("[push]\nphi_repos_exempt = [\"admin-portal\"]\n")
            .push
            .unwrap();
        assert_eq!(push.phi_repos_exempt, ["admin-portal"]);
        assert!(parse("[push]\n").push.unwrap().phi_repos_exempt.is_empty());
    }

    #[test]
    fn a_satellite_honours_its_uplink_tables_exemption() {
        let setup = parse(&satellite_toml("phi_repos_exempt = [\"admin-portal\"]"))
            .satellite_setup()
            .unwrap();
        assert_eq!(setup.phi_repos, [RM]);

        let setup = parse(&satellite_toml(
            "phi_repos = [\"ledger\"]\nphi_repos_exempt = [\"Admin-Portal\", \"referral-monitor\"]",
        ))
        .satellite_setup()
        .unwrap();
        assert_eq!(setup.phi_repos, ["ledger"]);
    }

    #[test]
    fn a_satellite_whose_exemption_is_a_wildcard_does_not_set_up() {
        let err = parse(&satellite_toml("phi_repos_exempt = [\"*\"]"))
            .satellite_setup()
            .expect_err("a wildcard exemption is refused");
        assert!(format!("{err:#}").contains("phi_repos_exempt"), "{err:#}");
    }

    #[test]
    fn the_push_tables_exemption_resolves_through_the_same_list() {
        let push =
            parse("[push]\nphi_repos = [\"ledger\"]\nphi_repos_exempt = [\"admin-portal\"]\n")
                .push
                .unwrap();
        assert_eq!(push.resolved_phi_repos(), [RM, "ledger"]);
        assert_eq!(push.exempted_phi_repos(), [AP]);
    }

    #[test]
    fn a_push_table_that_names_a_name_in_both_lists_keeps_it_protected() {
        let push = parse(
            "[push]\nphi_repos = [\"admin-portal\"]\nphi_repos_exempt = [\"admin-portal\"]\n",
        )
        .push
        .unwrap();
        assert_eq!(push.resolved_phi_repos(), [AP, RM]);
        assert!(push.exempted_phi_repos().is_empty());
    }

    #[test]
    fn a_push_table_that_does_not_validate_exempts_nothing() {
        // Fails closed: a wildcard beside a valid name must not let the valid
        // name through, and the additions still apply.
        let push = parse(
            "[push]\nphi_repos = [\"ledger\"]\nphi_repos_exempt = [\"admin-portal\", \"*\"]\n",
        )
        .push
        .unwrap();
        assert_eq!(push.resolved_phi_repos(), [AP, RM, "ledger"]);
        assert!(push.exempted_phi_repos().is_empty());
    }

    #[test]
    fn the_two_tables_exemptions_are_independent() {
        let cfg = parse(&format!(
            "{}\n[push]\n",
            satellite_toml("phi_repos_exempt = [\"admin-portal\"]")
        ));
        assert_eq!(cfg.satellite_setup().unwrap().phi_repos, [RM]);
        assert_eq!(
            cfg.push.unwrap().resolved_phi_repos(),
            [AP, RM],
            "the satellite's exemption is not the push table's"
        );
    }

    #[test]
    fn a_config_file_with_a_wildcard_exemption_does_not_load() {
        let dir = tempfile::tempdir().unwrap();
        for (table, body) in [
            ("uplink", satellite_toml("phi_repos_exempt = [\"*\"]")),
            ("push", "[push]\nphi_repos_exempt = [\"*\"]\n".to_string()),
            (
                "push blank",
                "[push]\nphi_repos_exempt = [\"\"]\n".to_string(),
            ),
            (
                "push glob",
                "[push]\nphi_repos_exempt = [\"admin-*\"]\n".to_string(),
            ),
        ] {
            let path = dir.path().join("config.toml");
            std::fs::write(&path, body).unwrap();
            let err = Config::load(Some(&path))
                .err()
                .unwrap_or_else(|| panic!("{table}: a wildcard exemption must not load"));
            assert!(
                format!("{err:#}").contains("phi_repos_exempt"),
                "{table}: {err:#}"
            );
        }
    }

    #[test]
    fn a_config_file_with_valid_exemptions_loads_and_takes_effect() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            format!(
                "{}\n[push]\nphi_repos_exempt = [\"referral-monitor\"]\n",
                satellite_toml("phi_repos_exempt = [\"admin-portal\"]")
            ),
        )
        .unwrap();
        let cfg = Config::load(Some(&path)).expect("valid exemptions load");
        assert_eq!(cfg.satellite_setup().unwrap().phi_repos, [RM]);
        assert_eq!(cfg.push.unwrap().resolved_phi_repos(), [AP]);
    }

    #[test]
    fn a_config_file_without_an_exemption_still_loads_and_exempts_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, satellite_toml("phi_repos = [\"ledger\"]")).unwrap();
        let cfg = Config::load(Some(&path)).unwrap();
        assert_eq!(cfg.satellite_setup().unwrap().phi_repos, [AP, RM, "ledger"]);
        assert!(cfg.phi_exemptions().unwrap().is_empty());
    }

    #[test]
    fn the_exemptions_in_effect_are_reported_per_table_for_the_startup_audit() {
        let cfg = parse(&format!(
            "{}\n[push]\nphi_repos_exempt = [\"referral-monitor\"]\n",
            satellite_toml("phi_repos_exempt = [\"admin-portal\"]")
        ));
        let report = cfg.phi_exemptions().unwrap();
        let of = |table: &str| {
            report
                .iter()
                .find(|e| e.table == table)
                .unwrap_or_else(|| panic!("no report for {table}: {report:?}"))
        };
        assert_eq!(of("uplink").exempted, [AP]);
        assert_eq!(of("push").exempted, [RM]);
        assert!(parse("").phi_exemptions().unwrap().is_empty());
    }
}

#[cfg(test)]
mod devices_tests {
    use super::*;

    fn devices(s: &str) -> DevicesConfig {
        toml::from_str::<Config>(s).unwrap().devices
    }

    #[test]
    fn approvals_from_devices_is_off_unless_it_is_exactly_true() {
        assert!(!DevicesConfig::default().approvals_from_devices);
        assert!(!devices("").approvals_from_devices, "an absent key");
        assert!(!devices("[devices]\n").approvals_from_devices);
        assert!(devices("[devices]\napprovals_from_devices = true\n").approvals_from_devices);
        assert!(!devices("[devices]\napprovals_from_devices = false\n").approvals_from_devices);
        // A bad value warns and stays off; the rest of the file still loads.
        for bad in ["\"yes\"", "1", "[true]", "{ a = 1 }"] {
            let cfg =
                toml::from_str::<Config>(&format!("[devices]\napprovals_from_devices = {bad}\n"));
            assert!(
                cfg.is_ok_and(|c| !c.devices.approvals_from_devices),
                "{bad}"
            );
        }
    }

    #[test]
    fn decisions_from_devices_is_off_unless_it_is_exactly_true() {
        assert!(!DevicesConfig::default().decisions_from_devices);
        assert!(!devices("").decisions_from_devices, "an absent key");
        assert!(!devices("[devices]\n").decisions_from_devices);
        assert!(
            !devices("[devices]\napprovals_from_devices = true\n").decisions_from_devices,
            "the approvals switch does not turn it on"
        );
        assert!(devices("[devices]\ndecisions_from_devices = true\n").decisions_from_devices);
        assert!(!devices("[devices]\ndecisions_from_devices = false\n").decisions_from_devices);
        // A bad value warns and stays off; the rest of the file still loads.
        for bad in ["\"yes\"", "1", "[true]", "{ a = 1 }"] {
            let cfg = toml::from_str::<Config>(&format!(
                "[devices]\ndecisions_from_devices = {bad}\napprovals_from_devices = true\n"
            ));
            assert!(
                cfg.is_ok_and(
                    |c| !c.devices.decisions_from_devices && c.devices.approvals_from_devices
                ),
                "{bad}"
            );
        }
    }

    #[test]
    fn perri_from_devices_is_off_unless_it_is_exactly_true() {
        assert!(!DevicesConfig::default().perri_from_devices);
        assert!(!devices("").perri_from_devices, "an absent key");
        assert!(!devices("[devices]\n").perri_from_devices);
        assert!(
            !devices("[devices]\napprovals_from_devices = true\n").perri_from_devices,
            "the approvals switch does not turn it on"
        );
        assert!(devices("[devices]\nperri_from_devices = true\n").perri_from_devices);
        assert!(!devices("[devices]\nperri_from_devices = false\n").perri_from_devices);
        // A bad value warns and stays off; the rest of the file still loads.
        for bad in ["\"yes\"", "1", "[true]", "{ a = 1 }"] {
            let cfg = toml::from_str::<Config>(&format!(
                "[devices]\nperri_from_devices = {bad}\napprovals_from_devices = true\n"
            ));
            assert!(
                cfg.is_ok_and(
                    |c| !c.devices.perri_from_devices && c.devices.approvals_from_devices
                ),
                "{bad}"
            );
        }
    }

    #[test]
    fn require_tls_is_off_only_when_false_or_absent_and_any_other_value_turns_it_on() {
        assert!(!devices("").require_tls.is_on(), "off by default");
        assert!(!devices("[devices]\nrequire_tls = false\n")
            .require_tls
            .is_on());
        let on = devices("[devices]\nrequire_tls = true\n").require_tls;
        assert!(on.is_on());
        assert_eq!(on.invalid_type(), None);
        // A security switch fails safe: a value that is not a boolean is on,
        // and remembers its type for the startup error; the rest still loads.
        for (bad, kind) in [
            ("\"yes\"", "string"),
            ("\"false\"", "string"),
            ("1", "integer"),
            ("0", "integer"),
            ("[true]", "array"),
            ("{ a = 1 }", "table"),
        ] {
            let cfg = toml::from_str::<Config>(&format!(
                "[devices]\nrequire_tls = {bad}\napprovals_from_devices = true\n"
            ))
            .unwrap_or_else(|e| panic!("{bad}: {e}"));
            assert!(cfg.devices.require_tls.is_on(), "{bad}");
            assert_eq!(cfg.devices.require_tls.invalid_type(), Some(kind), "{bad}");
            assert!(cfg.devices.approvals_from_devices, "{bad}: the rest loads");
        }
    }
}

#[cfg(test)]
mod keep_awake_config_tests {
    use super::*;

    fn parse(toml_text: &str) -> Config {
        toml::from_str(toml_text).unwrap()
    }

    #[test]
    fn defaults_to_enabled() {
        assert!(parse("").keep_awake.enabled);
        assert!(parse("[keep_awake]\n").keep_awake.enabled);
    }

    #[test]
    fn an_explicit_value_is_honoured() {
        assert!(!parse("[keep_awake]\nenabled = false\n").keep_awake.enabled);
    }

    #[test]
    fn a_bad_value_falls_back_to_the_default_without_failing_the_load() {
        assert!(
            parse("[keep_awake]\nenabled = \"nope\"\n")
                .keep_awake
                .enabled
        );
        assert!(parse("keep_awake = 3\n").keep_awake.enabled);
    }
}

#[cfg(test)]
mod lambert_config_tests {
    use super::*;
    use lambert_core::config::LambertSettings;

    fn parse(s: &str) -> Config {
        toml::from_str::<Config>(s).unwrap()
    }

    #[test]
    fn the_lambert_root_defaults_to_the_nostromo_repo_under_the_code_root() {
        let cfg = parse("");
        assert_eq!(cfg.lambert_root(), cfg.code_root_dir().join("nostromo"));
        assert_eq!(
            Config::default().lambert_root(),
            Config::default().code_root_dir().join("nostromo")
        );
    }

    #[test]
    fn an_absolute_lambert_root_is_honoured() {
        let cfg = parse("[lambert]\nroot = \"/abs/path\"\n");
        assert_eq!(cfg.lambert_root(), PathBuf::from("/abs/path"));
    }

    #[test]
    fn a_tilde_lambert_root_is_expanded_to_the_home_directory() {
        let cfg = parse("[lambert]\nroot = \"~/x\"\n");
        assert_eq!(cfg.lambert_root(), home_dir().join("x"));
    }

    #[test]
    fn an_empty_lambert_table_parses_and_changes_nothing() {
        let cfg = parse("[lambert]\n");
        assert_eq!(cfg.lambert_root(), parse("").lambert_root());
        assert_eq!(cfg.lambert_settings(), parse("").lambert_settings());
    }

    /// `settings` with the job-plan part set aside.
    fn framer_only(settings: LambertSettings) -> LambertSettings {
        LambertSettings {
            job_plan: LambertSettings::default().job_plan,
            ..settings
        }
    }

    #[test]
    fn without_a_lambert_table_the_framer_settings_are_the_lambert_core_defaults() {
        assert_eq!(
            framer_only(parse("").lambert_settings()),
            LambertSettings::default()
        );
        assert_eq!(
            framer_only(Config::default().lambert_settings()),
            LambertSettings::default()
        );
    }

    #[test]
    fn job_plans_default_to_the_roots_folder_name_on_main_with_a_built_in_model_config() {
        let plan = parse("[lambert]\nroot = \"/abs/widgets\"\n")
            .lambert_settings()
            .job_plan;
        let crates = LambertSettings::default().job_plan;

        assert_eq!(plan.repo, "widgets");
        assert_eq!(plan.base_branch, "main");
        assert_eq!(plan.branch_prefix, crates.branch_prefix);
        assert_eq!(plan.plans_dir, crates.plans_dir);
        assert!(plan.rules.is_empty(), "{:?}", plan.rules);
        assert!(
            plan.suggested_config.contains("suggested_config"),
            "{:?}",
            plan.suggested_config
        );
        assert_eq!(parse("").lambert_settings().job_plan.repo, "nostromo");
    }

    #[test]
    fn every_job_plan_key_that_is_set_overrides_its_default() {
        let plan = parse(
            "[lambert]\n\
             root = \"/abs/widgets\"\n\
             job_plan_repo = \"gadgets\"\n\
             job_plan_base_branch = \"trunk\"\n\
             job_plan_branch_prefix = \"work/\"\n\
             job_plan_plans_dir = \"docs/plans\"\n\
             job_plan_rules = [\"Keep it small.\", \"Test it.\"]\n\
             job_plan_suggested_config = \"suggested_config: {}\"\n",
        )
        .lambert_settings()
        .job_plan;

        assert_eq!(plan.repo, "gadgets");
        assert_eq!(plan.base_branch, "trunk");
        assert_eq!(plan.branch_prefix, "work/");
        assert_eq!(plan.plans_dir, "docs/plans");
        assert_eq!(plan.rules, ["Keep it small.", "Test it."]);
        assert_eq!(plan.suggested_config, "suggested_config: {}");
    }

    #[test]
    fn every_framer_key_that_is_set_overrides_its_default() {
        let cfg = parse(
            "[lambert]\n\
             framer_model = \"sonnet-test\"\n\
             framer_step_budget_usd = 7.25\n\
             framer_run_budget_usd = 33.5\n\
             framer_parallel_steps = 9\n\
             framer_context_threshold_tokens = 123456\n",
        );

        assert_eq!(
            cfg.lambert_settings(),
            LambertSettings {
                framer_model: "sonnet-test".to_owned(),
                framer_step_budget_usd: 7.25,
                framer_run_budget_usd: 33.5,
                framer_parallel_steps: 9,
                framer_context_threshold_tokens: 123456,
                ..cfg.lambert_settings()
            }
        );
    }

    #[test]
    fn a_partly_set_lambert_table_keeps_the_defaults_for_the_rest() {
        let cfg = parse("[lambert]\nframer_model = \"sonnet-test\"\n");

        assert_eq!(
            framer_only(cfg.lambert_settings()),
            LambertSettings {
                framer_model: "sonnet-test".to_owned(),
                ..LambertSettings::default()
            }
        );
    }
}

#[cfg(test)]
mod perri_auto_section_tests {
    use super::*;

    #[test]
    fn an_old_perri_auto_section_is_one_warning_naming_keys_and_never_values() {
        let config: Config = toml::from_str(
            "[perri_auto]\nrepos = [\"SECRET-ORG/SECRET-REPO\"]\nmax_posts_per_hour = 7\nenabled = true\n",
        )
        .unwrap();
        let warning = config.perri_auto_warning().unwrap();
        for key in ["repos", "max_posts_per_hour", "enabled"] {
            assert!(warning.contains(key), "{warning}");
        }
        for value in ["SECRET", "7", "true"] {
            assert!(!warning.contains(value), "{warning}");
        }
        assert_eq!(Config::default().perri_auto_warning(), None);
        // A value that is no table never fails the load.
        let odd: Config = toml::from_str("perri_auto = \"on\"").unwrap();
        assert!(!odd.perri_auto_warning().unwrap().contains("\"on\""));
    }
}
