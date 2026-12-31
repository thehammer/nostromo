//! `nostromo`: the command line for the local daemon. One subcommand group,
//! `device`, pairs and manages phones, iPads and satellite Macs. With no
//! subcommand it prints help and exits 0 (there is no TUI any more).

use std::io::Write;

use clap::{Parser, Subcommand};
use nostromo::device_cli;
use nostromo::ipc::devices::{Egress, SatelliteAdmin};

#[derive(Parser)]
#[command(
    name = "nostromo",
    about = "Manage the local Nostromo daemon",
    version = concat!(env!("CARGO_PKG_VERSION"), " (", env!("NOSTROMO_GIT_COMMIT"), ") ", env!("NOSTROMO_BUILD_FLAVOR"))
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Pair and manage phones, iPads and satellite Macs.
    #[command(subcommand)]
    Device(Device),
    /// Enrol this Mac as a satellite of a primary.
    #[command(subcommand)]
    Uplink(Uplink),
    /// Push notifications: classify hosts, set work owners, show status.
    #[command(subcommand)]
    Push(Push),
    /// The device listener's TLS key: show it, or replace it.
    #[command(subcommand)]
    Tls(Tls),
    /// Database tunnels the daemon opens for a launcher pinned in the
    /// environment policy (see docs/environment-access.md).
    #[command(subcommand)]
    Tunnel(Tunnel),
    /// The environment policy: hash a launcher, or check the policy file.
    #[command(subcommand)]
    Policy(Policy),
    /// Performance numbers the daemon holds (in memory only).
    #[command(subcommand)]
    Diag(Diag),
    /// The plan tree (Lambert), for scripts.
    #[command(subcommand)]
    Lambert(Lambert),
    /// Perri, the reviewer, on this Mac.
    #[command(subcommand)]
    Perri(Perri),
}

#[derive(Subcommand)]
enum Perri {
    /// Her auto mode: see it, turn it off, read what it did
    /// (docs/perri-auto-mode.md). It is turned on in the Mac app only.
    #[command(subcommand)]
    Auto(PerriAuto),
}

#[derive(Subcommand)]
enum PerriAuto {
    /// Whether it is on, what it posted, and when it must be kept on.
    Status,
    /// Turn it off now. Nothing new is posted; a review already sent stands.
    Off,
    /// What it did, oldest first: time, event, PR, short head, review id.
    Log {
        /// Only the last while, such as 30m, 24h or 7d.
        #[arg(long, value_parser = parse_since)]
        since: Option<chrono::Duration>,
        /// At most this many rows (200 is the most).
        #[arg(long, default_value_t = 50)]
        limit: u16,
    },
}

fn parse_since(s: &str) -> Result<chrono::Duration, String> {
    nostromo::perri_auto::cli::parse_since(s).map_err(|e| e.to_string())
}

#[derive(Subcommand)]
enum Lambert {
    /// The board `lambert.list` returns, from the daemon. Exits 3 with one
    /// line on stderr when the daemon cannot be reached or this is not the
    /// host with the plan tree.
    List {
        /// Print the tool's JSON; else one line per row.
        #[arg(long)]
        json: bool,
        /// Only this computed status (repeatable).
        #[arg(long)]
        status: Vec<String>,
        /// Only this grain.
        #[arg(long)]
        grain: Option<String>,
        /// Only nodes with this tag.
        #[arg(long)]
        tag: Option<String>,
        /// Only this priority (repeatable).
        #[arg(long)]
        priority: Vec<String>,
        /// Only nodes waiting on the operator.
        #[arg(long)]
        blocked_on_operator: bool,
        /// Include done and abandoned nodes.
        #[arg(long)]
        include_closed: bool,
        /// Levels of children to show: a count or `all`.
        #[arg(long)]
        depth: Option<String>,
        /// All nodes as one flat list.
        #[arg(long)]
        flat: bool,
    },
}

#[derive(Subcommand)]
enum Diag {
    /// The latest numbers-only performance snapshot from each paired iPhone or
    /// iPad, with verdicts (docs/client-diagnostics.md). Exits 1 on a satellite.
    Client {
        /// Only this device id.
        #[arg(long)]
        device: Option<String>,
        /// Also the older snapshots, newest first.
        #[arg(long)]
        history: bool,
        /// Print the value `nostromo.get_client_diagnostics` returns.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum Tunnel {
    /// Ask the daemon to open a policy tunnel; waits for it (and for the
    /// person's click where the policy needs one). Prints one JSON line;
    /// exits 0 when open, 3 when refused.
    Open { id: String },
    /// Close an open tunnel.
    Close { id: String },
    /// The tunnels open now (one JSON line).
    List,
}

#[derive(Subcommand)]
enum Policy {
    /// The SHA-256 of a file (a launcher to pin). Reads only that file.
    Hash { path: std::path::PathBuf },
    /// Check the policy file the daemon would read and print its state.
    /// Changes nothing.
    Check,
}

async fn run_tunnel(tunnel: Tunnel) -> anyhow::Result<i32> {
    use nostromo::env_access::cli;
    let mut out = std::io::stdout();
    let Ok(client) = device_cli::connect().await else {
        writeln!(out, "{}", cli::refused_line(cli::DAEMON_UNAVAILABLE))?;
        return Ok(cli::EXIT_REFUSED);
    };
    match tunnel {
        Tunnel::Open { id } => cli::tunnel_open(&client, &id, &mut out).await,
        Tunnel::Close { id } => cli::tunnel_close(&client, &id, &mut out).await,
        Tunnel::List => cli::tunnel_list(&client, &mut out).await,
    }
}

fn run_policy(policy: Policy) -> anyhow::Result<i32> {
    use nostromo::env_access::{cli, PolicyLocation};
    let mut out = std::io::stdout();
    match policy {
        Policy::Hash { path } => cli::policy_hash(&path, &mut out),
        Policy::Check => cli::policy_check(&PolicyLocation::from_env(), &mut out),
    }
}

#[derive(Subcommand)]
enum Tls {
    /// The pin, fingerprint and certificate (read from the files; works with
    /// the daemon down). Never the key.
    Show,
    /// Replace the TLS key. Every device and satellite must be secured again.
    Rotate {
        /// Do it (without this, explains and changes nothing).
        #[arg(long)]
        yes: bool,
    },
}

fn run_tls(tls: Tls) -> anyhow::Result<i32> {
    let dir = nostromo::ipc::tls::default_tls_dir();
    let config = nostromo::config::Config::load(None).ok();
    let now = chrono::Utc::now();
    let text = match tls {
        Tls::Show => device_cli::tls_show_text(
            &dir,
            config
                .as_ref()
                .map(|c| c.devices.require_tls)
                .unwrap_or_default(),
            Some(&nostromo::ipc::devices::default_devices_path()),
            now,
        ),
        Tls::Rotate { yes } => device_cli::tls_rotate_text(&dir, yes, now)?,
    };
    print!("{text}");
    Ok(device_cli::EXIT_OK)
}

#[derive(Subcommand)]
enum Push {
    /// Mark a host as `work` (default for any host) or `personal`. Only a shell
    /// on the primary can; the phone shows the class read-only.
    Host {
        name: String,
        #[arg(value_parser = parse_host_class)]
        class: nostromo::push::wire::HostClass,
    },
    /// Manage the owners whose repository names never appear in a notification.
    #[command(subcommand)]
    WorkOwner(WorkOwner),
    /// The direct sender's state: key fingerprint, provider token age, cooldowns
    /// and each device's environment and last result (no tokens, keys or JWTs).
    Status,
    /// Send one fixed test notification to a device. Prints the result; exits 0
    /// only when Apple accepted it. One test a minute per device.
    Test { device: String },
}

#[derive(Subcommand)]
enum WorkOwner {
    /// Add an owner (`Carefeed` is always in the list and cannot be removed).
    Add { owner: String },
}

fn parse_host_class(s: &str) -> Result<nostromo::push::wire::HostClass, String> {
    match s {
        "work" => Ok(nostromo::push::wire::HostClass::Work),
        "personal" => Ok(nostromo::push::wire::HostClass::Personal),
        _ => Err(format!("'{s}': expected work or personal")),
    }
}

#[derive(Subcommand)]
enum Uplink {
    /// Redeem a satellite enrolment code (from `nostromo device pair --satellite <host>`
    /// on the primary) and save the token for the uplink.
    Pair {
        /// The primary's URL: wss://10.0.0.5:47101 (with --pin), or ws://… (not encrypted)
        #[arg(long)]
        url: String,
        /// The primary's key, from `nostromo tls show` on the primary (sha256/…). Required for wss://.
        #[arg(long)]
        pin: Option<String>,
        /// The code shown on the primary.
        code: String,
        /// Where to save the token (default: the `[uplink]` token_path, else ~/.nostromo/uplink-token).
        #[arg(long)]
        token_path: Option<std::path::PathBuf>,
    },
    /// Secure this satellite's link: switch the uplink to wss:// pinned to the primary's key and
    /// replace its token. Run the `Already enrolled:` line `nostromo device pair --satellite <host>`
    /// prints on the primary.
    Secure {
        /// The primary's key, as the primary printed it (sha256/…).
        #[arg(long)]
        pin: String,
        /// The code from `nostromo device pair --satellite <this host>` on the primary.
        code: Option<String>,
    },
    /// Show the uplink's url, its pin, and whether the primary's key matches (sends no token).
    Status,
}

#[derive(Subcommand)]
enum Device {
    /// Show a pairing code and QR; stays running until the device pairs.
    Pair {
        /// A name to suggest for the device.
        name: Option<String>,
        /// Issue a satellite enrolment code for this host instead.
        #[arg(long, value_name = "HOST")]
        satellite: Option<String>,
        /// The satellite's device-admin level: full, revoke-only, read-only or off.
        #[arg(long, value_parser = parse_admin, requires = "satellite")]
        admin: Option<SatelliteAdmin>,
        /// What the satellite may publish upstream: work (default) or personal.
        #[arg(long, value_parser = parse_egress, requires = "satellite")]
        egress: Option<Egress>,
    },
    /// List paired devices.
    List {
        /// Include satellite Macs and their admin level.
        #[arg(long)]
        all: bool,
        /// Show the Apple TVs asking to pair instead.
        #[arg(long, conflicts_with = "all")]
        pending: bool,
    },
    /// Approve the Apple TV whose screen shows this code (primary only).
    Approve {
        /// The six digits on the TV.
        code: String,
        /// Do not ask first.
        #[arg(long)]
        yes: bool,
    },
    /// Deny the Apple TV whose screen shows this code (primary only).
    Deny {
        /// The six digits on the TV.
        code: String,
    },
    /// Set the level an Apple TV shows a host or one focus (primary only).
    TvLevel {
        /// The Apple TV's name or id.
        device: String,
        /// `<host>` or `<host>/<focus tag>`.
        target: String,
        /// hidden, counts, names, details, or default (remove the override).
        level: String,
    },
    /// Show what an Apple TV shows of each host and the focus overrides.
    TvProfile {
        /// The Apple TV's name or id.
        device: String,
    },
    /// Revoke a device by name or id.
    Revoke { device: String },
    /// Rename a paired device; it stays paired. Not for satellite Macs.
    Rename {
        /// The device's name or id.
        device: String,
        /// The new name.
        new_name: String,
    },
    /// Raise a phone or iPad to Act, then wait for it to confirm on the device
    /// (10 minutes). Changes nothing until the device confirms.
    Act { device: String },
    /// Put a phone or iPad back on View, at once.
    #[command(alias = "watch")]
    View { device: String },
    /// Change a satellite's device-admin level.
    Admin {
        host: String,
        #[arg(value_parser = parse_admin)]
        level: SatelliteAdmin,
    },
}

fn parse_admin(s: &str) -> Result<SatelliteAdmin, String> {
    SatelliteAdmin::parse(s)
        .ok_or_else(|| format!("'{s}': expected full, revoke-only, read-only or off"))
}

fn parse_egress(s: &str) -> Result<Egress, String> {
    Egress::parse(s).ok_or_else(|| format!("'{s}': expected work or personal"))
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let cli = Cli::parse();
    let result = match cli.command {
        Some(Command::Device(device)) => run(device).await,
        Some(Command::Uplink(uplink)) => run_uplink(uplink).await,
        Some(Command::Push(push)) => run_push(push).await,
        Some(Command::Tls(tls)) => run_tls(tls),
        Some(Command::Tunnel(tunnel)) => run_tunnel(tunnel).await,
        Some(Command::Policy(policy)) => run_policy(policy),
        Some(Command::Diag(diag)) => run_diag(diag).await,
        Some(Command::Lambert(lambert)) => Ok(run_lambert(lambert).await),
        Some(Command::Perri(Perri::Auto(auto))) => run_perri_auto(auto).await,
        None => {
            use clap::CommandFactory;
            let _ = Cli::command().print_help();
            println!();
            return;
        }
    };
    let code = match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!("{e:#}");
            device_cli::EXIT_FAILED
        }
    };
    let _ = std::io::stdout().flush();
    std::process::exit(code);
}

async fn run(device: Device) -> anyhow::Result<i32> {
    let client = device_cli::connect().await?;
    let mut out = std::io::stdout();
    match device {
        Device::Pair {
            name,
            satellite,
            admin,
            egress,
        } => {
            let cancel = async {
                let _ = tokio::signal::ctrl_c().await;
            };
            device_cli::pair(&client, name, satellite, admin, egress, &mut out, cancel).await
        }
        Device::List { all, pending } => {
            if pending {
                device_cli::list_pending(&client, &mut out).await
            } else {
                device_cli::list(&client, all, &mut out).await
            }
        }
        Device::Approve { code, yes } => {
            let fingerprint = nostromo::ipc::tls::load(&nostromo::ipc::tls::default_tls_dir())
                .ok()
                .flatten()
                .map(|id| id.fingerprint().to_string());
            let answer = || {
                let mut line = String::new();
                let _ = std::io::stdin().read_line(&mut line);
                line
            };
            device_cli::approve(
                &client,
                &code,
                yes,
                fingerprint.as_deref(),
                answer,
                &mut out,
            )
            .await
        }
        Device::Deny { code } => device_cli::deny(&client, &code, &mut out).await,
        Device::TvLevel {
            device,
            target,
            level,
        } => device_cli::tv_level(&client, &device, &target, &level, &mut out).await,
        Device::TvProfile { device } => device_cli::tv_profile(&client, &device, &mut out).await,
        Device::Revoke { device } => device_cli::revoke(&client, &device, &mut out).await,
        Device::Rename { device, new_name } => {
            device_cli::rename(&client, &device, &new_name, &mut out).await
        }
        Device::Act { device } => device_cli::act(&client, &device, &mut out).await,
        Device::View { device } => device_cli::watch(&client, &device, &mut out).await,
        Device::Admin { host, level } => {
            device_cli::set_admin(&client, &host, level, &mut out).await
        }
    }
}

async fn run_uplink(uplink: Uplink) -> anyhow::Result<i32> {
    // Before the config is read, the network is touched or a file is written.
    if matches!(uplink, Uplink::Pair { .. } | Uplink::Secure { .. })
        && nostromo::uplink_cli::running_as_root()
    {
        println!("{}", nostromo::uplink_cli::ROOT_REFUSAL);
        return Ok(nostromo::uplink_cli::EXIT_FAILED);
    }
    let config = nostromo::config::Config::load(None)?;
    let config_path = nostromo::config::default_config_path()?;
    let mut out = std::io::stdout();
    match uplink {
        Uplink::Pair {
            url,
            pin,
            code,
            token_path,
        } => {
            let host = satellite_host(&config)?;
            let token_path = token_path
                .or_else(|| config.uplink.as_ref().map(|u| u.token_path.clone()))
                .unwrap_or_else(nostromo::config::default_uplink_token_path);
            let args = nostromo::uplink_cli::PairArgs {
                url: &url,
                pin: pin.as_deref(),
                code: &code,
                host_name: &host,
                token_path: &token_path,
                config_path: &config_path,
            };
            nostromo::uplink_cli::pair_with(&args, &mut out).await
        }
        Uplink::Secure { pin, code } => {
            let host = satellite_host(&config)?;
            let Some(uplink) = config.uplink.as_ref().filter(|u| !u.url.is_empty()) else {
                eprintln!(
                    "This Mac has no [uplink] url yet: enrol it with `nostromo uplink pair --url wss://… --pin sha256/… <code>`."
                );
                return Ok(nostromo::uplink_cli::EXIT_FAILED);
            };
            let args = nostromo::uplink_cli::SecureArgs {
                pin: &pin,
                code: code.as_deref().unwrap_or(""),
                host_name: &host,
                egress: uplink.egress,
                url: &uplink.url,
                token_path: &uplink.token_path,
                config_path: &config_path,
                fail_after: None,
            };
            nostromo::uplink_cli::secure(&args, &mut out).await
        }
        Uplink::Status => {
            let Some(uplink) = config.uplink.as_ref().filter(|u| !u.url.is_empty()) else {
                writeln!(out, "No [uplink] url: this Mac is not a satellite.")?;
                return Ok(nostromo::uplink_cli::EXIT_FAILED);
            };
            nostromo::uplink_cli::status(
                &uplink.url,
                uplink.pin.as_deref(),
                Some(&uplink.token_path),
                &mut out,
            )
            .await
        }
    }
}

/// This satellite's host name: from its setup, else `host_name`.
fn satellite_host(config: &nostromo::config::Config) -> anyhow::Result<String> {
    config.satellite_setup().map(|s| s.host).or_else(|_| {
        let name = config
            .host_name
            .clone()
            .ok_or_else(|| anyhow::anyhow!("set host_name in config.toml first"))?;
        if nostromo::config::valid_host_name(&name) {
            Ok(name)
        } else {
            Err(anyhow::anyhow!(
                "host_name {name:?} is not a valid host name (^[a-z][a-z0-9-]{{0,15}}$); fix config.toml first"
            ))
        }
    })
}

async fn run_lambert(lambert: Lambert) -> i32 {
    use nostromo::lambert_host::cli;
    let Lambert::List {
        json,
        status,
        grain,
        tag,
        priority,
        blocked_on_operator,
        include_closed,
        depth,
        flat,
    } = lambert;
    let args = cli::ListArgs {
        status,
        grain,
        tag,
        priority,
        blocked_on_operator,
        include_closed,
        depth,
        flat,
    };
    cli::list(
        &nostromo::mcp::socket::daemon_socket_path(),
        &args,
        json,
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    )
    .await
}

async fn run_perri_auto(auto: PerriAuto) -> anyhow::Result<i32> {
    use nostromo::perri_auto::cli;
    let client = device_cli::connect().await?;
    let mut out = std::io::stdout();
    match auto {
        PerriAuto::Status => cli::status(&client, &mut out).await,
        PerriAuto::Off => cli::off(&client, &mut out).await,
        PerriAuto::Log { since, limit } => cli::log(&client, since, limit, &mut out).await,
    }
}

async fn run_diag(diag: Diag) -> anyhow::Result<i32> {
    let Diag::Client {
        device,
        history,
        json,
    } = diag;
    let client = device_cli::connect().await?;
    let report = device_cli::client_diagnostics(&client, device, history).await?;
    device_cli::print_client_diagnostics(&report, json, &mut std::io::stdout())
}

async fn run_push(push: Push) -> anyhow::Result<i32> {
    let mut out = std::io::stdout();
    match push {
        Push::Status => {
            let config = nostromo::config::Config::load(None)?;
            // The daemon knows the live figures; without it, the files.
            let live = match device_cli::connect().await {
                Ok(client) => Some(device_cli::push_status(&client).await?),
                Err(_) => None,
            };
            nostromo::push::cli::status_with(&config, live.as_ref(), &mut out)?;
        }
        Push::Test { device } => {
            let client = device_cli::connect().await?;
            let reply = device_cli::push_test(&client, &device).await?;
            let (line, ok) = nostromo::push::cli::test_line(&reply);
            writeln!(out, "{line}")?;
            return Ok(if ok { 0 } else { 1 });
        }
        Push::Host { name, class } => {
            let path = nostromo::config::default_config_path()?;
            nostromo::push::cli::set_host_class(&path, &name, class)?;
            writeln!(out, "{name}: {class:?}")?;
        }
        Push::WorkOwner(WorkOwner::Add { owner }) => {
            let path = nostromo::config::default_config_path()?;
            let added = nostromo::push::cli::add_work_owner(&path, &owner)?;
            writeln!(
                out,
                "{owner}: {}",
                if added {
                    "added"
                } else {
                    "already a work owner"
                }
            )?;
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    /// Acceptance happens in the satellite's Mac app alone: the command line
    /// has no way to do it.
    #[test]
    fn device_has_no_accept_command() {
        let mut cli = Cli::command();
        let device = cli.find_subcommand_mut("device").expect("device group");
        let names: Vec<String> = device
            .get_subcommands()
            .map(|c| c.get_name().to_string())
            .collect();
        assert!(names.iter().any(|n| n == "act"), "{names:?}");
        assert!(names.iter().any(|n| n == "view"), "{names:?}");
        assert!(!names.iter().any(|n| n.contains("accept")), "{names:?}");
        let help = device.render_long_help().to_string().to_lowercase();
        assert!(!help.contains("accept"), "{help}");
        assert!(help.contains("view"), "{help}");
    }

    /// The command line can stop auto mode and never start it.
    #[test]
    fn perri_auto_has_status_off_and_log_and_no_way_to_turn_it_on() {
        let mut cli = Cli::command();
        let auto = cli
            .find_subcommand_mut("perri")
            .and_then(|p| p.find_subcommand_mut("auto"))
            .expect("perri auto group");
        let names: Vec<String> = auto
            .get_subcommands()
            .map(|c| c.get_name().to_string())
            .collect();
        assert_eq!(names, ["status", "off", "log"]);
        for verb in ["on", "enable", "arm", "reconfirm", "keep"] {
            assert!(
                Cli::try_parse_from(["nostromo", "perri", "auto", verb]).is_err(),
                "{verb}"
            );
        }
        assert!(
            Cli::try_parse_from(["nostromo", "perri", "auto", "log", "--since", "24h"]).is_ok()
        );
    }

    /// The old verb keeps working (hidden alias) and means the same command.
    #[test]
    fn device_watch_is_a_hidden_alias_of_view() {
        for verb in ["view", "watch"] {
            let cli = Cli::try_parse_from(["nostromo", "device", verb, "iPad"]).expect(verb);
            assert!(
                matches!(
                    cli.command,
                    Some(Command::Device(Device::View { ref device })) if device == "iPad"
                ),
                "{verb}"
            );
        }
        let mut cli = Cli::command();
        let device = cli.find_subcommand_mut("device").expect("device group");
        let help = device.render_long_help().to_string();
        assert!(!help.contains("watch"), "{help}");
    }
}
