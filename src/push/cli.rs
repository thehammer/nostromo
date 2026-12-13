//! `nostromo push ...` (W13): the operator's classification of hosts, edited
//! only from a shell on the primary (there is no wire message for it, S5), a
//! status read-out and a test send, neither of which prints a token.

use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use chrono::Utc;
use toml_edit::{value, DocumentMut, Item, Table};

use crate::config::edit::{read_doc, write_doc};
use crate::config::{Config, PushConfig};
use crate::ipc::protocol::ServerMsg;
use crate::push::apns_key::{current_euid, key_id_fingerprint, load_key, KeyProblem};
use crate::push::devices::DeviceStore;
use crate::push::sent_log::SentLog;
use crate::push::wire::{
    HostClass, PushAdminBody, PushAdminDevice, PushEnvironment, PushResultClass,
};

/// `[push.hosts]`: mark `host` as `work` or `personal`. The engine re-reads the
/// table on each render, so no restart is needed. Other keys and comments in the
/// file are kept.
pub fn set_host_class(config_path: &Path, host: &str, class: HostClass) -> Result<()> {
    if !crate::config::valid_host_name(host) {
        bail!("{host:?} is not a host name (^[a-z][a-z0-9-]{{0,15}}$)");
    }
    let mut doc = read_doc(config_path)?;
    let hosts = sub_table(push_table(&mut doc)?, "hosts")?;
    hosts[host] = value(match class {
        HostClass::Work => "work",
        HostClass::Personal => "personal",
    });
    write_doc(config_path, &doc)
}

/// `push.work_owners`: add an owner whose repositories never show a name. The
/// list only grows (`Carefeed` is always in it). `false` if it was there.
pub fn add_work_owner(config_path: &Path, owner: &str) -> Result<bool> {
    let owner = owner.trim();
    let valid = (1..=39).contains(&owner.len())
        && owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if !valid {
        bail!("{owner:?} is not a GitHub owner name");
    }
    let mut doc = read_doc(config_path)?;
    let push = push_table(&mut doc)?;
    let list = push
        .entry("work_owners")
        .or_insert_with(|| value(toml_edit::Array::new()))
        .as_array_mut()
        .context("push.work_owners is not a list")?;
    let known = std::iter::once(crate::config::DEFAULT_WORK_OWNER)
        .chain(list.iter().filter_map(|v| v.as_str()))
        .any(|o| o.eq_ignore_ascii_case(owner));
    if known {
        return Ok(false);
    }
    list.push(owner);
    write_doc(config_path, &doc)?;
    Ok(true)
}

/// Push's state, read from the config and the files (the daemon is not
/// running). Never a token.
pub fn status(config: &Config, out: &mut impl Write) -> Result<()> {
    status_with(config, None, out)
}

/// The same read-out. With `live` (the daemon's answer) the mode, key, token and
/// device lines are the daemon's; without it they come from the config and the
/// files, and the key is read-only checked (`load_key` prints only its class).
/// Never a token, a key or a JWT.
pub fn status_with(
    config: &Config,
    live: Option<&PushAdminBody>,
    out: &mut impl Write,
) -> Result<()> {
    let push = config.push.clone().unwrap_or_default();
    let dir = state_dir(&push);
    match live {
        Some(body) => write_live(body, out)?,
        None => write_offline(&push, out)?,
    }
    writeln!(out, "enabled: {}", push.enabled)?;
    for (host, class) in &push.hosts {
        writeln!(out, "host {host}: {class:?}")?;
    }
    writeln!(
        out,
        "work owners: {}",
        push.resolved_work_owners().join(", ")
    )?;
    let exempted = push.exempted_phi_repos();
    if !exempted.is_empty() {
        writeln!(
            out,
            "phi repositories exempted (phi_repos_exempt): {}",
            exempted.join(", ")
        )?;
    }
    let devices = DeviceStore::load(dir.join("devices.json"));
    // A corrupt file reads as no devices, and the phone only sees "failed": say why.
    if let Some(file) = devices.unreadable_file() {
        writeln!(
            out,
            "registrations refused until the file is moved aside: {}",
            file.display()
        )?;
    }
    match live {
        Some(body) => {
            for d in &body.devices {
                writeln!(out, "{}", device_line(d))?;
            }
            if body.devices.is_empty() && devices.unreadable_file().is_none() {
                writeln!(out, "no devices registered")?;
            }
        }
        None => {
            let log = SentLog::load(dir.join("sent.jsonl"), Utc::now());
            let mut any = false;
            for device in devices.iter() {
                any = true;
                let status = log.status(&device.push_id);
                writeln!(
                    out,
                    "{}",
                    device_line(&PushAdminDevice {
                        device_id: device.device_id.clone(),
                        reported_env: device.environment,
                        confirmed_env: device.env_confirmed,
                        last_result: device.last_result,
                        last_ok_at: status.last_ok_at,
                        failing_since: status.failing_since,
                    })
                )?;
            }
            if !any && devices.unreadable_file().is_none() {
                writeln!(out, "no devices registered")?;
            }
        }
    }
    Ok(())
}

fn write_live(body: &PushAdminBody, out: &mut impl Write) -> Result<()> {
    writeln!(out, "mode: {}", body.mode)?;
    if body.mode != "apns" {
        writeln!(
            out,
            "{}",
            off_text(body.off_reason.as_deref().unwrap_or("not_configured"))
        )?;
        return Ok(());
    }
    if let Some(fp) = &body.key_id_fp {
        writeln!(out, "key: loaded (key id {fp})")?;
    }
    if let Some(team) = &body.team_id {
        writeln!(out, "team: {team}")?;
    }
    if let Some(topic) = &body.topic {
        writeln!(out, "topic: {topic}")?;
    }
    match body.jwt_age_min {
        Some(min) => writeln!(out, "provider token: {min} min old")?,
        None => writeln!(out, "provider token: none yet")?,
    }
    let c = body.cooldown;
    if c.sandbox_secs == 0 && c.production_secs == 0 {
        writeln!(out, "cooldown: none")?;
    } else {
        writeln!(
            out,
            "cooldown: sandbox {} s, production {} s",
            c.sandbox_secs, c.production_secs
        )?;
    }
    if body.credentials_refused {
        writeln!(out, "credentials: refused by Apple; sends are paused")?;
    }
    Ok(())
}

fn write_offline(push: &PushConfig, out: &mut impl Write) -> Result<()> {
    writeln!(out, "daemon: not running (showing what the files say)")?;
    if !push.enabled {
        writeln!(out, "mode: off")?;
        writeln!(out, "{}", off_text("disabled"))?;
        return Ok(());
    }
    match push.resolved_apns() {
        None => {
            writeln!(out, "mode: off")?;
            let relay = push
                .relay_url
                .as_deref()
                .is_some_and(|u| !u.trim().is_empty());
            writeln!(
                out,
                "{}",
                off_text(if relay {
                    "relay_removed"
                } else {
                    "not_configured"
                })
            )?;
        }
        Some(Err(problem)) => {
            writeln!(out, "mode: off")?;
            writeln!(out, "key: {}", problem.line())?;
        }
        Some(Ok(resolved)) => {
            match load_key(&resolved.key_path, current_euid()) {
                Ok(_) => writeln!(
                    out,
                    "key: loaded (key id {})",
                    key_id_fingerprint(&resolved.key_id)
                )?,
                Err(problem) => writeln!(out, "key: {}", problem.line())?,
            }
            writeln!(out, "team: {}", resolved.team_id)?;
            writeln!(out, "topic: {}", resolved.topic)?;
        }
    }
    Ok(())
}

/// What an `off_reason` word means, in one line.
fn off_text(word: &str) -> String {
    match word {
        "disabled" => "push is switched off ([push] enabled = false)".to_string(),
        "not_configured" => {
            "push is not configured: add [push.apns] (see docs/push.md)".to_string()
        }
        super::admin::NOT_HERE => "push is configured on the primary, not on this host".to_string(),
        "relay_removed" => "push: relay mode was removed; configure [push.apns]".to_string(),
        other => {
            match serde_json::from_value::<KeyProblem>(serde_json::Value::String(other.to_string()))
            {
                Ok(problem) => problem.line().to_string(),
                Err(_) => "push is off".to_string(),
            }
        }
    }
}

/// `device <id>: reported production, confirmed sandbox, last result delivered,
/// last delivery <rfc3339>`.
fn device_line(d: &PushAdminDevice) -> String {
    let env = |e: PushEnvironment| match e {
        PushEnvironment::Production => "production",
        PushEnvironment::Sandbox => "sandbox",
    };
    format!(
        "device {}: reported {}, confirmed {}, last result {}, last delivery {}{}",
        d.device_id,
        env(d.reported_env),
        d.confirmed_env.map_or("none", env),
        d.last_result.map_or("none", PushResultClass::as_str),
        d.last_ok_at.map_or("never".to_string(), |t| t.to_rfc3339()),
        d.failing_since.map_or(String::new(), |t| format!(
            ", failing since {}",
            t.to_rfc3339()
        )),
    )
}

/// The one line `nostromo push test` prints, and whether it is a success.
pub fn test_line(msg: &ServerMsg) -> (String, bool) {
    let ServerMsg::PushAdminTestResult {
        class,
        status,
        reason,
        environment,
        refused,
        ..
    } = msg
    else {
        return ("the daemon sent an unexpected reply".to_string(), false);
    };
    if let Some(refused) = refused {
        let line = match refused.strip_prefix("off:") {
            Some(word) => format!("off: {word}"),
            None if refused == "rate_limited" => {
                "rate limited: one test a minute for each device".to_string()
            }
            None if refused == "unknown_device" => "unknown device".to_string(),
            None => refused.clone(),
        };
        return (line, false);
    }
    let answer = || {
        format!(
            "{} {}",
            status.map_or(String::new(), |s| s.to_string()),
            reason.as_deref().unwrap_or("")
        )
        .trim()
        .to_string()
    };
    match class {
        Some(PushResultClass::Delivered) => (
            match environment {
                Some(PushEnvironment::Production) => "delivered (production)".to_string(),
                Some(PushEnvironment::Sandbox) => "delivered (sandbox)".to_string(),
                None => "delivered".to_string(),
            },
            true,
        ),
        Some(PushResultClass::Rejected) => {
            (format!("rejected {}", answer()).trim().to_string(), false)
        }
        Some(PushResultClass::DeadToken) => (
            format!("dead token {}; the phone must register again", answer()).replace("  ", " "),
            false,
        ),
        Some(PushResultClass::Unreachable) => {
            ("unreachable (Apple not reached)".to_string(), false)
        }
        Some(PushResultClass::CoolingDown) => ("unreachable (cooling down)".to_string(), false),
        Some(PushResultClass::CredentialsRefused) => (
            "credentials refused by Apple; sends are paused".to_string(),
            false,
        ),
        Some(PushResultClass::RateFused) => ("unreachable (send limit reached)".to_string(), false),
        Some(PushResultClass::NoToken) => (
            "no token; the phone must open the app to register again".to_string(),
            false,
        ),
        None => ("no result".to_string(), false),
    }
}

fn state_dir(push: &PushConfig) -> PathBuf {
    push.state_dir.clone().unwrap_or_else(|| {
        dirs_next::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".nostromo")
            .join("push")
    })
}

fn push_table(doc: &mut DocumentMut) -> Result<&mut Table> {
    sub_table(doc.as_table_mut(), "push")
}

fn sub_table<'a>(table: &'a mut Table, key: &str) -> Result<&'a mut Table> {
    let item = table.entry(key).or_insert_with(|| {
        let mut t = Table::new();
        t.set_implicit(true);
        Item::Table(t)
    });
    item.as_table_mut()
        .with_context(|| format!("{key} is not a table"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifying_a_host_keeps_the_rest_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "# mine\nhost_name = \"tokyo\"\n\n[push]\nrelay_url = \"https://r\"\n",
        )
        .unwrap();
        set_host_class(&path, "sendai", HostClass::Personal).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# mine") && text.contains("host_name = \"tokyo\""));
        let cfg: Config = toml::from_str(&text).unwrap();
        let push = cfg.push.unwrap();
        assert_eq!(push.relay_url.as_deref(), Some("https://r"));
        assert_eq!(push.hosts.get("sendai"), Some(&HostClass::Personal));
    }

    #[test]
    fn a_work_owner_is_added_once_and_the_default_cannot_be_added_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert!(add_work_owner(&path, "Acme").unwrap());
        assert!(!add_work_owner(&path, "acme").unwrap());
        assert!(!add_work_owner(&path, "carefeed").unwrap());
        let cfg: Config = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            cfg.push.unwrap().resolved_work_owners(),
            ["Carefeed", "Acme"]
        );
        assert!(add_work_owner(&path, "bad owner").is_err());
    }

    fn status_text(state_dir: &Path) -> String {
        let config = Config {
            push: Some(PushConfig {
                state_dir: Some(state_dir.to_path_buf()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let mut out = Vec::new();
        status(&config, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn a_corrupt_devices_file_is_named_in_the_status_instead_of_reading_as_no_devices() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("devices.json");
        std::fs::write(&file, b"{ not json").unwrap();
        let text = status_text(dir.path());
        assert!(
            text.contains(&format!(
                "registrations refused until the file is moved aside: {}",
                file.display()
            )),
            "{text}"
        );
        assert!(!text.contains("no devices registered"), "{text}");
    }

    #[test]
    fn a_missing_devices_file_is_no_devices_and_not_a_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let text = status_text(dir.path());
        assert!(text.contains("no devices registered"), "{text}");
        assert!(!text.contains("refused"), "{text}");
    }

    fn status_text_for(push: PushConfig) -> String {
        let dir = tempfile::tempdir().unwrap();
        let config = Config {
            push: Some(PushConfig {
                state_dir: Some(dir.path().to_path_buf()),
                ..push
            }),
            ..Default::default()
        };
        let mut out = Vec::new();
        status(&config, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn status_says_which_phi_repositories_are_exempted_and_says_nothing_by_default() {
        let by_default = status_text_for(PushConfig::default());
        assert!(!by_default.contains("phi_repos_exempt"), "{by_default}");
        assert!(!by_default.contains("exempt"), "{by_default}");

        let exempted = status_text_for(PushConfig {
            phi_repos_exempt: vec!["Admin-Portal".into()],
            ..Default::default()
        });
        let line = exempted
            .lines()
            .find(|l| l.contains("phi_repos_exempt"))
            .unwrap_or_else(|| panic!("an exemption line is shown: {exempted}"));
        assert!(line.contains("admin-portal"), "{line}");
        assert!(
            !line.contains("referral-monitor"),
            "only what is exempt: {line}"
        );

        let both = status_text_for(PushConfig {
            phi_repos_exempt: vec!["admin-portal".into(), "referral-monitor".into()],
            ..Default::default()
        });
        let line = both
            .lines()
            .find(|l| l.contains("phi_repos_exempt"))
            .unwrap();
        assert!(
            line.contains("admin-portal") && line.contains("referral-monitor"),
            "{line}"
        );
    }

    #[test]
    fn status_shows_no_exemption_for_one_that_did_not_take_effect() {
        // Named in both lists: the operator's addition wins, so nothing is exempt.
        let overridden = status_text_for(PushConfig {
            phi_repos: vec!["admin-portal".into()],
            phi_repos_exempt: vec!["admin-portal".into()],
            ..Default::default()
        });
        assert!(!overridden.contains("exempt"), "{overridden}");
        // An invalid table fails closed: nothing is exempt.
        let invalid = status_text_for(PushConfig {
            phi_repos_exempt: vec!["admin-portal".into(), "*".into()],
            ..Default::default()
        });
        assert!(!invalid.contains("exempt"), "{invalid}");
    }

    #[test]
    fn a_host_name_that_is_not_valid_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert!(set_host_class(&path, "Not A Host", HostClass::Work).is_err());
        assert!(!path.exists());
    }
}
