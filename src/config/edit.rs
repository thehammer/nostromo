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

/// Set `[keep_awake] enabled`. A file that does not parse is an error and
/// nothing is written; a missing file is created (mode 0600) with just that
/// table.
pub fn set_keep_awake_enabled(config_path: &Path, enabled: bool) -> Result<()> {
    let mut doc = read_doc(config_path)?;
    let item = doc
        .as_table_mut()
        .entry("keep_awake")
        .or_insert_with(|| Item::Table(Table::new()));
    let table = item.as_table_mut().context("keep_awake in config.toml is not a [keep_awake] table (an inline table `keep_awake = { .. }` is not supported here)")?;
    table["enabled"] = value(enabled);
    write_doc(config_path, &doc)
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
