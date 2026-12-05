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
    let table = item.as_table_mut().context("keep_awake is not a table")?;
    table["enabled"] = value(enabled);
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
}
