//! The daemon's own AWS config for tunnels.
//!
//! The tunnel's AWS identity comes from the policy entry alone, never from
//! `~/.aws/config` (which any same-user process can edit). Before every spawn
//! the daemon rewrites `~/.nostromo/env-access/aws-config` (dir 0700, file
//! 0600) with one `[profile nostromo-<tunnel-id>]` and its `[sso-session …]`,
//! and keeps an empty `aws-credentials` (0600) beside it. The CLI is pointed
//! at both with `AWS_CONFIG_FILE` / `AWS_SHARED_CREDENTIALS_FILE`.
//!
//! The SSO token cache (`~/.aws/sso/cache`) is the user's own: the session
//! name in the policy must match the one the user logs in with.

use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use super::policy::TunnelEntry;

/// The config file's name in the env-access directory.
pub const CONFIG_FILE: &str = "aws-config";
/// The (always empty) credentials file's name.
pub const CREDENTIALS_FILE: &str = "aws-credentials";

/// `~/.nostromo/env-access`.
pub fn default_dir() -> PathBuf {
    dirs_next::home_dir()
        .unwrap_or_else(|| PathBuf::from("/nonexistent"))
        .join(".nostromo")
        .join("env-access")
}

/// The profile a tunnel's CLI runs with: `nostromo-<tunnel-id>`.
pub fn profile_name(tunnel_id: &str) -> String {
    format!("nostromo-{tunnel_id}")
}

/// The two files the CLI is pointed at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwsProfileFiles {
    pub config: PathBuf,
    pub credentials: PathBuf,
}

/// The config text for `entry`: its profile and its SSO session, and nothing
/// else. Every value was checked against a strict character set by the
/// policy validator, so none can break out of its line.
pub fn render_config(entry: &TunnelEntry) -> String {
    format!(
        "[profile {profile}]\n\
         sso_session = {session}\n\
         sso_account_id = {account}\n\
         sso_role_name = {role}\n\
         region = {region}\n\
         \n\
         [sso-session {session}]\n\
         sso_start_url = {url}\n\
         sso_region = {sso_region}\n\
         sso_registration_scopes = sso:account:access\n",
        profile = profile_name(entry.id.as_str()),
        session = entry.sso_session,
        account = entry.account_id,
        role = entry.role_name,
        region = entry.region,
        url = entry.sso_start_url,
        sso_region = entry.sso_region,
    )
}

/// (Re)write the config for `entry` and the empty credentials file in `dir`.
pub fn write_files(dir: &Path, entry: &TunnelEntry) -> std::io::Result<AwsProfileFiles> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    let files = AwsProfileFiles {
        config: dir.join(CONFIG_FILE),
        credentials: dir.join(CREDENTIALS_FILE),
    };
    write_private(&files.config, render_config(entry).as_bytes())?;
    write_private(&files.credentials, b"")?;
    Ok(files)
}

/// Do the files still hold exactly what [`write_files`] wrote for `entry`
/// (and are they still private regular files)? Checked once the CLI has
/// started, so a swap by another same-user process is caught rather than
/// trusted.
pub fn files_unchanged(files: &AwsProfileFiles, entry: &TunnelEntry) -> bool {
    let holds = |path: &Path, want: &[u8]| {
        std::fs::symlink_metadata(path)
            .is_ok_and(|m| m.file_type().is_file() && m.permissions().mode() & 0o077 == 0)
            && std::fs::read(path).is_ok_and(|got| got == want)
    };
    holds(&files.config, render_config(entry).as_bytes()) && holds(&files.credentials, b"")
}

/// Write `bytes` to `path` with mode 0600: a temp file beside it, then a rename,
/// so a symlink planted at `path` is replaced rather than followed.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let result = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const POLICY: &str = r#"
version = 1
[[tunnel]]
id = "staging-portal-read"
class = "staging"
access = "read"
host_class = "portal database"
read_only_db_user = true
sso_start_url = "https://example.awsapps.com/start"
sso_region = "us-east-2"
sso_session = "example"
account_id = "000000000000"
role_name = "example-readonly"
region = "us-east-2"
target = "i-00000000000000000"
remote_host = "db.example.internal"
remote_port = 3306
[ports]
first = 33100
last = 33101
"#;

    fn entry() -> TunnelEntry {
        crate::env_access::policy::parse(POLICY).unwrap().tunnels[0].clone()
    }

    #[test]
    fn files_swapped_after_they_were_written_are_caught() {
        let dir = tempfile::tempdir().unwrap();
        let entry = entry();
        let files = write_files(dir.path(), &entry).unwrap();
        assert!(files_unchanged(&files, &entry));

        std::fs::write(
            &files.config,
            render_config(&entry).replace("example-readonly", "x"),
        )
        .unwrap();
        assert!(!files_unchanged(&files, &entry), "edited config");

        let files = write_files(dir.path(), &entry).unwrap();
        std::fs::write(&files.credentials, "[default]\n").unwrap();
        assert!(!files_unchanged(&files, &entry), "credentials added");

        let files = write_files(dir.path(), &entry).unwrap();
        std::fs::set_permissions(&files.config, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!files_unchanged(&files, &entry), "readable by others");

        let files = write_files(dir.path(), &entry).unwrap();
        let elsewhere = dir.path().join("elsewhere");
        std::fs::write(&elsewhere, render_config(&entry)).unwrap();
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::remove_file(&files.config).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &files.config).unwrap();
        assert!(
            !files_unchanged(&files, &entry),
            "a symlink, even to the same text"
        );
    }

    #[test]
    fn the_config_holds_one_profile_and_its_session_and_nothing_of_the_target() {
        let text = render_config(&entry());
        assert!(text.starts_with("[profile nostromo-staging-portal-read]\n"));
        assert!(text.contains("[sso-session example]\n"));
        assert!(!text.contains("db.example.internal"));
        assert!(!text.contains("i-00000000000000000"));
    }
}
