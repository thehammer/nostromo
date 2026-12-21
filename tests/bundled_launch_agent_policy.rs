//! The launch agent bundled in Nostromo.app cannot share a launchd job with the from-source one,
//! and cannot name a path outside the bundle.

const PLIST: &str = include_str!("../macOS/LaunchAgents/dev.nostromo.nostromd.app.plist");
const SOURCE_PLIST: &str = include_str!("../dist/launchd/dev.nostromo.nostromd.plist");

fn value_after<'a>(key: &str) -> &'a str {
    let rest = PLIST.split(&format!("<key>{key}</key>")).nth(1).expect(key);
    let start = rest.find("<string>").unwrap() + "<string>".len();
    let end = rest.find("</string>").unwrap();
    &rest[start..end]
}

#[test]
fn it_has_its_own_label() {
    assert_eq!(value_after("Label"), "dev.nostromo.nostromd.app");
    assert_ne!(value_after("Label"), "dev.nostromo.nostromd");
    assert!(SOURCE_PLIST.contains("<string>dev.nostromo.nostromd</string>"));
}

#[test]
fn it_runs_the_bundled_daemon_for_the_app() {
    assert_eq!(value_after("BundleProgram"), "Contents/Helpers/nostromd");
    assert!(PLIST.contains("<string>dev.nostromo.mac</string>"));
    assert_eq!(value_after("NOSTROMD_LAUNCHED_BY"), "app");
    assert_eq!(value_after("NOSTROMD_TCP_ADDR"), "127.0.0.1:47100");
}

#[test]
fn it_names_no_log_file_and_no_home() {
    assert!(!PLIST.contains("StandardOutPath"));
    assert!(!PLIST.contains("StandardErrorPath"));
    assert!(!PLIST.contains("$HOME"));
    assert!(!PLIST.contains("__HOME__"));
    assert!(
        !PLIST.contains("<key>PATH</key>"),
        "the daemon builds PATH itself"
    );
}

#[test]
fn it_restarts_the_daemon_like_the_source_plist() {
    let keep = |p: &str| {
        p.split("<key>KeepAlive</key>")
            .nth(1)
            .unwrap()
            .split("</dict>")
            .next()
            .unwrap()
            .split_whitespace()
            .collect::<String>()
    };
    assert_eq!(keep(PLIST), keep(SOURCE_PLIST));
}
