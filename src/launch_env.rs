//! The environment a launch agent cannot spell out itself.
//!
//! The bundled launch agent (`macOS/LaunchAgents/dev.nostromo.nostromd.app.plist`) is a static
//! file inside the app, so it cannot name `$HOME`. It sets `NOSTROMD_LAUNCHED_BY=app` and the
//! daemon builds the `PATH` that `dist/launchd/*.plist` hard-codes for a from-source install.

/// The value of `NOSTROMD_LAUNCHED_BY` that the bundled launch agent sets.
pub const LAUNCHED_BY_ENV: &str = "NOSTROMD_LAUNCHED_BY";

/// True when `NOSTROMD_LAUNCHED_BY` is exactly `app`.
pub fn launched_by_app(value: Option<&str>) -> bool {
    value == Some("app")
}

/// The `PATH` of a daemon the app launched: the user's tool directories under `home`, Homebrew,
/// `/usr/local/bin`, then the system directories. Same entries, same order, as
/// `dist/launchd/dev.nostromo.nostromd.plist`.
pub fn app_launch_path(home: &str) -> String {
    let home = home.trim_end_matches('/');
    [
        format!("{home}/bin"),
        format!("{home}/.local/bin"),
        format!("{home}/.cargo/bin"),
        format!("{home}/.claude/bin"),
        "/opt/homebrew/bin".to_string(),
        "/opt/homebrew/sbin".to_string(),
        "/usr/local/bin".to_string(),
        "/usr/bin".to_string(),
        "/bin".to_string(),
        "/usr/sbin".to_string(),
        "/sbin".to_string(),
    ]
    .join(":")
}

/// Set `PATH` when the app launched this process. Call early in `main`: under `#[tokio::main]` worker threads
/// already exist, so this narrows the window in which another thread could read the environment but does not
/// close it.
pub fn apply_app_launch_env() {
    if !launched_by_app(std::env::var(LAUNCHED_BY_ENV).ok().as_deref()) {
        return;
    }
    if let Some(home) = std::env::var("HOME").ok().filter(|h| !h.is_empty()) {
        std::env::set_var("PATH", app_launch_path(&home));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_path_has_the_plists_entries_in_order() {
        assert_eq!(
            app_launch_path("/Users/pat"),
            "/Users/pat/bin:/Users/pat/.local/bin:/Users/pat/.cargo/bin:/Users/pat/.claude/bin:\
             /opt/homebrew/bin:/opt/homebrew/sbin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin"
        );
    }

    #[test]
    fn a_trailing_slash_on_home_does_not_double_up() {
        assert!(app_launch_path("/Users/pat/").starts_with("/Users/pat/bin:/Users/pat/.local/bin:"));
    }

    #[test]
    fn only_exactly_app_counts_as_launched_by_the_app() {
        assert!(launched_by_app(Some("app")));
        assert!(!launched_by_app(Some("App")));
        assert!(!launched_by_app(Some("")));
        assert!(!launched_by_app(None));
    }
}
