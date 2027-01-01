//! Edits to `config.toml` that keep every other key and comment: the shell
//! (`nostromo push`) and the keep-awake switch both write the file this way
//! (`toml_edit`, then an atomic 0600 write).

use std::path::Path;

use anyhow::{Context, Result};
use toml_edit::{value, DocumentMut, Item, Table};

use crate::push::devices::write_private_atomic;

/// Read and parse the file; a missing file is an empty document.
pub(crate) fn read_doc(path: &Path) -> Result<DocumentMut> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    text.parse()
        .with_context(|| format!("parsing {}", path.display()))
}

pub(crate) fn write_doc(path: &Path, doc: &DocumentMut) -> Result<()> {
    write_private_atomic(path, doc.to_string().as_bytes())
}

/// Read-modify-write the file under an exclusive lock on a sibling `.lock`
/// file, so two writers (this switch, keep-awake, `nostromo push`) cannot lose
/// each other's update. The lock is released when the call returns.
pub(crate) fn edit_locked<T>(
    path: &Path,
    f: impl FnOnce(&mut DocumentMut) -> Result<T>,
) -> Result<T> {
    use std::os::unix::io::AsRawFd;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut lock_name = path.as_os_str().to_owned();
    lock_name.push(".lock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_name)
        .with_context(|| format!("opening {}", Path::new(&lock_name).display()))?;
    // Blocks until the other writer is done; closing the file drops the lock.
    let rc = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error()).context("locking config.toml");
    }
    let mut doc = read_doc(path)?;
    let out = f(&mut doc)?;
    write_doc(path, &doc)?;
    Ok(out)
}

/// Set `[keep_awake] enabled`. A file that does not parse is an error and
/// nothing is written; a missing file is created (mode 0600) with just that
/// table.
pub fn set_keep_awake_enabled(config_path: &Path, enabled: bool) -> Result<()> {
    edit_locked(config_path, |doc| {
        let item = doc
            .as_table_mut()
            .entry("keep_awake")
            .or_insert_with(|| Item::Table(Table::new()));
        let table = item.as_table_mut().context("keep_awake in config.toml is not a [keep_awake] table (an inline table `keep_awake = { .. }` is not supported here)")?;
        table["enabled"] = value(enabled);
        Ok(())
    })
}

/// Set `[devices] approvals_from_devices`, keeping comments and everything
/// else. A file that does not parse is refused and left as it is.
pub fn set_approvals_from_devices(config_path: &Path, enabled: bool) -> Result<()> {
    edit_locked(config_path, |doc| {
        let item = doc
            .as_table_mut()
            .entry("devices")
            .or_insert_with(|| Item::Table(Table::new()));
        let table = item.as_table_mut().context("[devices] is not a table")?;
        table["approvals_from_devices"] = value(enabled);
        Ok(())
    })
}

/// Set `[devices] decisions_from_devices`, keeping comments and everything
/// else. A file that does not parse is refused and left as it is.
pub fn set_decisions_from_devices(config_path: &Path, enabled: bool) -> Result<()> {
    edit_locked(config_path, |doc| {
        let item = doc
            .as_table_mut()
            .entry("devices")
            .or_insert_with(|| Item::Table(Table::new()));
        let table = item.as_table_mut().context("[devices] is not a table")?;
        table["decisions_from_devices"] = value(enabled);
        Ok(())
    })
}

/// Set `[devices] perri_from_devices`, leaving every other key as it is. Same
/// rules as [`set_decisions_from_devices`].
pub fn set_perri_from_devices(config_path: &Path, enabled: bool) -> Result<()> {
    edit_locked(config_path, |doc| {
        let item = doc
            .as_table_mut()
            .entry("devices")
            .or_insert_with(|| Item::Table(Table::new()));
        let table = item.as_table_mut().context("[devices] is not a table")?;
        table["perri_from_devices"] = value(enabled);
        Ok(())
    })
}

/// Set `[devices] sessions_from_devices`, leaving every other key as it is.
/// Same rules as [`set_decisions_from_devices`].
pub fn set_sessions_from_devices(config_path: &Path, enabled: bool) -> Result<()> {
    edit_locked(config_path, |doc| {
        let item = doc
            .as_table_mut()
            .entry("devices")
            .or_insert_with(|| Item::Table(Table::new()));
        let table = item.as_table_mut().context("[devices] is not a table")?;
        table["sessions_from_devices"] = value(enabled);
        Ok(())
    })
}

/// Set `[device_sharing] share_sessions_with_devices` and
/// `also_share_remote_shell_sessions`, leaving every other key (and the third
/// sharing key) as it is. Same rules as [`set_keep_awake_enabled`].
pub fn set_device_sharing_keys(config_path: &Path, share: bool, also: bool) -> Result<()> {
    let mut doc = read_doc(config_path)?;
    let item = doc
        .as_table_mut()
        .entry("device_sharing")
        .or_insert_with(|| Item::Table(Table::new()));
    let table = item
        .as_table_mut()
        .context("device_sharing in config.toml is not a [device_sharing] table")?;
    table["share_sessions_with_devices"] = value(share);
    table["also_share_remote_shell_sessions"] = value(also);
    write_doc(config_path, &doc)
}

/// Why `[uplink] url` and `pin` cannot be rewritten. A closed class: never
/// the file's text (it may hold secrets).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UplinkEditProblem {
    /// The file exists and cannot be read.
    Unreadable,
    /// The file does not parse as TOML.
    Unparseable,
    /// `uplink` is not an `[uplink]` table (e.g. an inline `uplink = { … }`).
    NotATable,
    /// The file, its folder or its lock file cannot be written by this account.
    NotWritable,
}

/// Set `[uplink] url` and `pin` (a pinned `wss://` uplink), keeping every
/// other key and comment (a trailing comment on the `url` or `pin` line
/// too). `pin: None` removes the key.
pub fn set_uplink_url_pin(config_path: &Path, url: &str, pin: Option<&str>) -> Result<()> {
    edit_locked(config_path, |doc| {
        apply_uplink_url_pin(doc, url, pin)
            .map_err(|_| anyhow::anyhow!("uplink in config.toml is not an [uplink] table"))
    })
}

/// A dry run of [`set_uplink_url_pin`]: the file parses, the edit applies, and
/// the file, its folder and its lock file can be written. Writes nothing.
pub fn check_uplink_url_pin(
    config_path: &Path,
    url: &str,
    pin: Option<&str>,
) -> std::result::Result<(), UplinkEditProblem> {
    let text = match std::fs::read_to_string(config_path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => return Err(UplinkEditProblem::Unreadable),
    };
    let mut doc: DocumentMut = text.parse().map_err(|_| UplinkEditProblem::Unparseable)?;
    apply_uplink_url_pin(&mut doc, url, pin)?;
    let mut lock_name = config_path.as_os_str().to_owned();
    lock_name.push(".lock");
    let dir = config_path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    for path in [config_path, Path::new(&lock_name), dir] {
        if path.exists() && !writable(path) {
            return Err(UplinkEditProblem::NotWritable);
        }
    }
    Ok(())
}

/// Whether this process may write `path` (`access(2)`, `W_OK`).
fn writable(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c` is a valid NUL-terminated path for the call's duration.
    unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
}

fn apply_uplink_url_pin(
    doc: &mut DocumentMut,
    url: &str,
    pin: Option<&str>,
) -> std::result::Result<(), UplinkEditProblem> {
    let item = doc
        .as_table_mut()
        .entry("uplink")
        .or_insert_with(|| Item::Table(Table::new()));
    let table = item.as_table_mut().ok_or(UplinkEditProblem::NotATable)?;
    set_keeping_comment(table, "url", url);
    match pin {
        Some(pin) => set_keeping_comment(table, "pin", pin),
        None => {
            table.remove("pin");
        }
    }
    Ok(())
}

/// `table[key] = v`, keeping the old value's spacing and trailing comment.
fn set_keeping_comment(table: &mut Table, key: &str, v: &str) {
    let mut new = toml_edit::Value::from(v);
    if let Some(old) = table.get(key).and_then(Item::as_value) {
        *new.decor_mut() = old.decor().clone();
    }
    table[key] = Item::Value(new);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_uplink_edit_keeps_every_other_byte_and_the_urls_comment() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let before = "# top\nhost_name = \"kobe\"\n\n[uplink]\nurl = \"ws://10.0.0.1:47101\" # the primary\negress = \"personal\"\n\n[relay] # mine\ntoken = \"rly_TEST_x\"\n";
        std::fs::write(&path, before).unwrap();
        assert_eq!(
            check_uplink_url_pin(&path, "wss://10.0.0.1:47101", Some("sha256/P")),
            Ok(())
        );
        set_uplink_url_pin(&path, "wss://10.0.0.1:47101", Some("sha256/P")).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "# top\nhost_name = \"kobe\"\n\n[uplink]\nurl = \"wss://10.0.0.1:47101\" # the primary\negress = \"personal\"\npin = \"sha256/P\"\n\n[relay] # mine\ntoken = \"rly_TEST_x\"\n"
        );
    }

    #[test]
    fn the_uplink_dry_run_refuses_an_inline_table_bad_toml_and_a_read_only_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let check = |p: &Path| check_uplink_url_pin(p, "wss://h:1", Some("sha256/P"));
        std::fs::write(&path, "uplink = { url = \"ws://h:1\" }\n").unwrap();
        assert_eq!(check(&path), Err(UplinkEditProblem::NotATable));
        std::fs::write(&path, "[uplink\n").unwrap();
        assert_eq!(check(&path), Err(UplinkEditProblem::Unparseable));
        std::fs::write(&path, "[uplink]\nurl = \"ws://h:1\"\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400)).unwrap();
        // Root may write anything; the CLI refuses root before this runs.
        if unsafe { libc::geteuid() } != 0 {
            assert_eq!(check(&path), Err(UplinkEditProblem::NotWritable));
        }
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(check(&path), Ok(()));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[uplink]\nurl = \"ws://h:1\"\n",
            "a dry run writes nothing"
        );
        assert!(!dir.path().join("config.toml.lock").exists());
    }

    #[test]
    fn keeps_other_keys_and_comments() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "# mine\nhost_name = \"kobe\"\n\n[push]\nrelay_url = \"https://r\"\n",
        )
        .unwrap();
        set_keep_awake_enabled(&path, false).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# mine"));
        assert!(text.contains("host_name = \"kobe\""));
        assert!(text.contains("relay_url = \"https://r\""));
        assert!(text.contains("[keep_awake]"));
        assert!(text.contains("enabled = false"));
        set_keep_awake_enabled(&path, true).unwrap();
        let cfg = crate::config::Config::load(Some(&path)).unwrap();
        assert!(cfg.keep_awake.enabled);
    }

    #[test]
    fn an_unparseable_file_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "this is = = not toml\n").unwrap();
        assert!(set_keep_awake_enabled(&path, false).is_err());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "this is = = not toml\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_file_is_created_private_with_only_the_table() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("config.toml");
        set_keep_awake_enabled(&path, false).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.trim(), "[keep_awake]\nenabled = false");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    /// Everything but `[keep_awake].enabled` survives a switch flip, byte for byte.
    #[test]
    fn flipping_the_switch_changes_nothing_but_the_enabled_key() {
        let with_table = "# top comment\nhost_name = \"kobe\" # inline\n\n\
            [push]\n# why this relay\nrelay_url = \"https://r\"\n\n\
            [keep_awake]\n# my note about keep-awake\nenabled = true\n# trailing note\n\n\
            [other]\nkey = [1, 2]\n";
        let table_without_enabled =
            "# top\n[keep_awake]\n# only a comment here\n\n[other]\nk = 1\n";
        let no_table =
            "# top comment\nhost_name = \"kobe\"\n\n[push]\n# keep me\nrelay_url = \"https://r\"\n";
        for (label, before_text) in [
            ("existing keep_awake with enabled", with_table),
            ("existing keep_awake without enabled", table_without_enabled),
            ("no keep_awake table", no_table),
        ] {
            for enabled in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let path = dir.path().join("config.toml");
                std::fs::write(&path, before_text).unwrap();
                let had_table = before_text.contains("[keep_awake]");
                set_keep_awake_enabled(&path, enabled).unwrap();

                let after_text = std::fs::read_to_string(&path).unwrap();
                let mut after: DocumentMut = after_text.parse().unwrap();
                assert_eq!(
                    after["keep_awake"]["enabled"].as_bool(),
                    Some(enabled),
                    "{label}"
                );
                let table = after["keep_awake"].as_table_mut().unwrap();
                table.remove("enabled");
                if !had_table {
                    after.as_table_mut().remove("keep_awake");
                } else if before_text == table_without_enabled {
                    // The table was there already; it stays.
                    assert!(after.contains_key("keep_awake"));
                }
                let before: DocumentMut = before_text.parse().unwrap();
                if before_text == with_table {
                    // `enabled = true` was removed from the after-document; do
                    // the same to the before-document to compare the rest.
                    let mut before = before;
                    before["keep_awake"]
                        .as_table_mut()
                        .unwrap()
                        .remove("enabled");
                    assert_eq!(after.to_string(), before.to_string(), "{label}");
                } else {
                    assert_eq!(after.to_string(), before.to_string(), "{label}");
                }
                for comment in before_text
                    .lines()
                    .filter(|l| l.trim_start().starts_with('#'))
                {
                    assert!(after_text.contains(comment), "{label}: lost {comment:?}");
                }
            }
        }
    }

    #[test]
    fn approvals_switch_keeps_comments_and_everything_else() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "# my config\nhost_name = \"kobe\" # the name\n\n[uplink]\nurl = \"ws://p:1\"\n",
        )
        .unwrap();
        set_approvals_from_devices(&path, true).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("# my config") && text.contains("# the name"),
            "{text}"
        );
        assert!(text.contains("url = \"ws://p:1\""), "{text}");
        assert!(
            crate::config::Config::load(Some(&path))
                .unwrap()
                .devices
                .approvals_from_devices
        );
        set_approvals_from_devices(&path, false).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("approvals_from_devices = false") && text.contains("# my config"));
    }

    #[test]
    fn decisions_switch_keeps_comments_and_the_other_switch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "# my config\n[devices]\napprovals_from_devices = true # kept\n",
        )
        .unwrap();
        set_decisions_from_devices(&path, true).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("# my config") && text.contains("# kept"),
            "{text}"
        );
        let cfg = crate::config::Config::load(Some(&path)).unwrap();
        assert!(cfg.devices.decisions_from_devices);
        assert!(cfg.devices.approvals_from_devices);
        set_decisions_from_devices(&path, false).unwrap();
        let cfg = crate::config::Config::load(Some(&path)).unwrap();
        assert!(!cfg.devices.decisions_from_devices);
        assert!(cfg.devices.approvals_from_devices);
    }

    #[test]
    fn decisions_switch_refuses_a_file_that_does_not_parse_and_creates_a_missing_one_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "this is [not toml").unwrap();
        assert!(set_decisions_from_devices(&path, true).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "this is [not toml");
        let fresh = dir.path().join("nested").join("config.toml");
        set_decisions_from_devices(&fresh, true).unwrap();
        assert_eq!(
            std::fs::metadata(&fresh).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn perri_switch_keeps_comments_and_the_other_switch() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "# my config\n[devices]\napprovals_from_devices = true # kept\n",
        )
        .unwrap();
        set_perri_from_devices(&path, true).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("# my config") && text.contains("# kept"),
            "{text}"
        );
        let cfg = crate::config::Config::load(Some(&path)).unwrap();
        assert!(cfg.devices.perri_from_devices);
        assert!(cfg.devices.approvals_from_devices);
        set_perri_from_devices(&path, false).unwrap();
        let cfg = crate::config::Config::load(Some(&path)).unwrap();
        assert!(!cfg.devices.perri_from_devices);
        assert!(cfg.devices.approvals_from_devices);
    }

    #[test]
    fn perri_switch_refuses_a_file_that_does_not_parse_and_creates_a_missing_one_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "this is [not toml").unwrap();
        assert!(set_perri_from_devices(&path, true).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "this is [not toml");
        let fresh = dir.path().join("nested").join("config.toml");
        set_perri_from_devices(&fresh, true).unwrap();
        assert_eq!(
            std::fs::metadata(&fresh).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn approvals_switch_refuses_a_file_that_does_not_parse() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "this is [not toml").unwrap();
        assert!(set_approvals_from_devices(&path, true).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "this is [not toml");
    }

    #[test]
    fn approvals_switch_creates_a_missing_file_private() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("config.toml");
        set_approvals_from_devices(&path, true).unwrap();
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(
            crate::config::Config::load(Some(&path))
                .unwrap()
                .devices
                .approvals_from_devices
        );
    }

    /// The two switches write the same file from different threads, many times;
    /// each one's last value must survive (no lost update).
    #[test]
    fn concurrent_toggles_of_both_switches_both_survive() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        for round in 0..20 {
            let a_on = round % 2 == 0;
            let p1 = path.clone();
            let p2 = path.clone();
            let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
            let (b1, b2) = (barrier.clone(), barrier);
            let t1 = std::thread::spawn(move || {
                b1.wait();
                for _ in 0..10 {
                    set_approvals_from_devices(&p1, a_on).unwrap();
                }
            });
            let t2 = std::thread::spawn(move || {
                b2.wait();
                for _ in 0..10 {
                    set_keep_awake_enabled(&p2, !a_on).unwrap();
                }
            });
            t1.join().unwrap();
            t2.join().unwrap();
            let cfg = crate::config::Config::load(Some(&path)).unwrap();
            assert_eq!(cfg.devices.approvals_from_devices, a_on, "round {round}");
            assert_eq!(cfg.keep_awake.enabled, !a_on, "round {round}");
        }
    }
}
