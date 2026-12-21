//! The config.toml a stranger's first run writes (`macOS/Nostromo/Setup/PublicDefaultConfig.toml`),
//! loaded by the daemon's own rules.

use nostromo::config::Config;

const TEMPLATE: &str = include_str!("../macOS/Nostromo/Setup/PublicDefaultConfig.toml");

fn load() -> Config {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, TEMPLATE).unwrap();
    Config::load(Some(&path)).expect("the template loads")
}

#[test]
fn the_template_enables_only_mother() {
    let (enabled, warnings) = load().resolve_agents();
    assert_eq!(enabled.wire_names(), vec!["mother".to_string()]);
    assert_eq!(
        enabled.disabled_names(),
        vec!["fred", "huey", "perri", "teri"]
    );
    assert!(warnings.is_empty(), "{warnings:?}");
}

#[test]
fn the_template_listens_on_the_lan_and_requires_tls() {
    let cfg = load();
    assert!(cfg.devices.require_tls.is_on());
    assert_eq!(cfg.devices.require_tls.invalid_type(), None);
    if std::env::var("NOSTROMD_WS_ADDR").is_err() {
        assert_eq!(cfg.ws_listen_addr().unwrap().to_string(), "0.0.0.0:47101");
    }
}

#[test]
fn every_template_line_is_commented() {
    // "Comment each line": a key line (table headers aside) carries a comment, or sits under a comment block.
    let lines: Vec<&str> = TEMPLATE.lines().collect();
    for (i, l) in lines.iter().enumerate() {
        let t = l.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with('[') {
            continue;
        }
        let inline = l.contains(" #");
        let above = i > 0 && lines[i - 1].trim_start().starts_with('#');
        assert!(inline || above, "line {} has no comment: {l}", i + 1);
    }
}
