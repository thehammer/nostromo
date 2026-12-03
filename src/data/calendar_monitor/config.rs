//! `MonitorConfig`: the optional extra keys of `[agents.fred]` that switch
//! Fred's calendar monitor on.
//!
//! `enabled` belongs to [`crate::agents::resolve`]. A bad value warns (naming
//! the key, never the value) and falls back to its default.

use super::view::NotSetUpWhy;

/// The default lead, in minutes.
pub const DEFAULT_LEAD_MINUTES: u32 = 15;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorConfig {
    /// `starting_soon`: the monitor runs. Default off.
    pub enabled: bool,
    /// `starting_soon_lead_minutes`: 1..=120, default 15.
    pub lead_minutes: u32,
}

impl Default for MonitorConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            lead_minutes: DEFAULT_LEAD_MINUTES,
        }
    }
}

/// Why the monitor must not run, given its switch and whether Fred is enabled;
/// `None` when both are on. The switch is checked first.
pub fn not_set_up_why(switch: bool, fred: bool) -> Option<NotSetUpWhy> {
    match (switch, fred) {
        (false, _) => Some(NotSetUpWhy::MonitorOff),
        (true, false) => Some(NotSetUpWhy::FredOff),
        (true, true) => None,
    }
}

/// Read the monitor's keys of the `fred` table in `[agents]`. A missing or
/// non-table `agents` / `fred` gives the defaults with no warning (the agent
/// switch already warns about those shapes).
pub fn resolve(agents: Option<&toml::Value>) -> (MonitorConfig, Vec<String>) {
    let mut cfg = MonitorConfig::default();
    let mut warnings = Vec::new();
    let Some(table) = agents.and_then(toml::Value::as_table).and_then(|t| {
        // Same winner as `agents::resolve`: the last matching key that is a
        // usable table, so the switch and these settings share one table.
        t.iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("fred"))
            .filter_map(|(_, v)| v.as_table())
            .rfind(|t| matches!(t.get("enabled"), None | Some(toml::Value::Boolean(_))))
    }) else {
        return (cfg, warnings);
    };
    if let Some(value) = table.get("starting_soon") {
        match value.as_bool() {
            Some(b) => cfg.enabled = b,
            None => warnings
                .push("agents.fred.starting_soon must be true or false; using the default".into()),
        }
    }
    if let Some(value) = table.get("starting_soon_lead_minutes") {
        match value.as_integer().filter(|n| (1..=120).contains(n)) {
            Some(n) => cfg.lead_minutes = n as u32,
            None => warnings.push(format!(
                "agents.fred.starting_soon_lead_minutes must be a whole number of minutes from 1 to 120; using the default of {DEFAULT_LEAD_MINUTES}"
            )),
        }
    }
    (cfg, warnings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(src: &str) -> (MonitorConfig, Vec<String>) {
        let v: toml::Value = toml::from_str(src).unwrap();
        resolve(v.get("agents"))
    }

    #[test]
    fn the_reason_the_monitor_does_not_run() {
        assert_eq!(not_set_up_why(false, false), Some(NotSetUpWhy::MonitorOff));
        assert_eq!(not_set_up_why(false, true), Some(NotSetUpWhy::MonitorOff));
        assert_eq!(not_set_up_why(true, false), Some(NotSetUpWhy::FredOff));
        assert_eq!(not_set_up_why(true, true), None);
    }

    #[test]
    fn absent_is_off_with_a_lead_of_15() {
        let (c, w) = resolve(None);
        assert_eq!(
            c,
            MonitorConfig {
                enabled: false,
                lead_minutes: 15
            }
        );
        assert!(w.is_empty());
        let (c, w) = r("[agents.fred]\nenabled = true\n");
        assert!(!c.enabled && c.lead_minutes == 15 && w.is_empty());
    }

    #[test]
    fn starting_soon_turns_it_on_and_the_lead_applies() {
        let (c, w) = r("[agents.fred]\nstarting_soon = true\nstarting_soon_lead_minutes = 2\n");
        assert_eq!(
            c,
            MonitorConfig {
                enabled: true,
                lead_minutes: 2
            }
        );
        assert!(w.is_empty());
    }

    #[test]
    fn a_bad_lead_warns_by_key_and_keeps_the_default() {
        for bad in ["0", "121", "\"15\"", "-3", "1.5"] {
            let (c, w) = r(&format!(
                "[agents.fred]\nstarting_soon = true\nstarting_soon_lead_minutes = {bad}\n"
            ));
            assert_eq!(c.lead_minutes, 15, "{bad}");
            assert!(c.enabled);
            assert_eq!(w.len(), 1, "{bad}");
            assert!(w[0].contains("starting_soon_lead_minutes"), "{bad}");
        }
    }

    #[test]
    fn a_bad_switch_warns_by_key_and_stays_off() {
        let (c, w) = r("[agents.fred]\nstarting_soon = \"yes\"\n");
        assert!(!c.enabled);
        assert_eq!(w.len(), 1);
        assert!(w[0].contains("starting_soon"));
        assert!(!w[0].contains("yes"));
    }
}
