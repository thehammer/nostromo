//! Is the Mac on power or on battery? Slack polling slows down on battery.
//!
//! `pmset -g ps` answers; any failure (no `pmset`, a timeout, odd output) counts
//! as power. No platform `cfg`: off macOS the command does not exist and the
//! answer is power.

use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tokio::process::Command;

/// How long `pmset` may take.
pub const PMSET_TIMEOUT: Duration = Duration::from_secs(5);
/// How often the answer is read again.
pub const REREAD_EVERY: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Power {
    Ac,
    Battery,
}

/// Parse the text of `pmset -g ps`: `'Battery Power'` or `'AC Power'`; anything
/// else is [`Power::Ac`].
pub fn parse_pmset(text: &str) -> Power {
    if text.contains("'Battery Power'") {
        Power::Battery
    } else {
        Power::Ac
    }
}

/// Where the engine reads the power state from.
#[derive(Clone)]
pub enum PowerSource {
    /// Run `pmset -g ps`.
    System,
    /// A fixed answer tests can flip.
    Fixed(Arc<AtomicBool>),
}

impl PowerSource {
    /// A source tests control: `true` is battery.
    pub fn fixed(on_battery: bool) -> (Self, Arc<AtomicBool>) {
        let flag = Arc::new(AtomicBool::new(on_battery));
        (Self::Fixed(flag.clone()), flag)
    }

    pub async fn read(&self) -> Power {
        match self {
            Self::System => read_system().await,
            Self::Fixed(flag) => {
                if flag.load(Ordering::Relaxed) {
                    Power::Battery
                } else {
                    Power::Ac
                }
            }
        }
    }
}

async fn read_system() -> Power {
    let mut cmd = Command::new("pmset");
    cmd.args(["-g", "ps"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let run = async { cmd.output().await };
    match tokio::time::timeout(PMSET_TIMEOUT, run).await {
        Ok(Ok(out)) if out.status.success() => {
            parse_pmset(&String::from_utf8_lossy(&out.stdout))
        }
        _ => Power::Ac,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        std::fs::read_to_string(format!(
            "{}/tests/fixtures/slack/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    #[test]
    fn captured_pmset_output_parses() {
        assert_eq!(parse_pmset(&fixture("pmset-ac.txt")), Power::Ac);
        assert_eq!(parse_pmset(&fixture("pmset-battery.txt")), Power::Battery);
        assert_eq!(parse_pmset(&fixture("pmset-desktop.txt")), Power::Ac);
    }

    #[test]
    fn anything_unreadable_is_power() {
        assert_eq!(parse_pmset(&fixture("pmset-garbage.txt")), Power::Ac);
        assert_eq!(parse_pmset(""), Power::Ac);
    }

    #[tokio::test]
    async fn the_fixed_source_follows_its_flag() {
        let (src, flag) = PowerSource::fixed(false);
        assert_eq!(src.read().await, Power::Ac);
        flag.store(true, Ordering::Relaxed);
        assert_eq!(src.read().await, Power::Battery);
    }
}
