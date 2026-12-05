//! The pure keep-awake decision: facts in, hold-or-not and a closed reason out.
//!
//! The assertion kind is always `PreventUserIdleSystemSleep`; a display
//! assertion is never used, so displays sleep and lock as usual.

use super::wire::Reason;

/// Release on battery below this percentage.
pub const RELEASE_BELOW: u8 = 50;
/// Once released for low battery, take again only at or above this percentage.
pub const RETAKE_AT: u8 = 55;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lid {
    Open,
    Closed,
    /// No lid (a desktop): counts as open.
    None,
    /// The lid state could not be read: counts as closed (fail toward not
    /// holding) unless an external display is attached.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Power {
    Mains,
    Battery,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Inputs {
    pub supported: bool,
    pub enabled: bool,
    pub paired: bool,
    pub lid: Lid,
    /// Attached external displays; `None` when they could not be read.
    pub external_displays: Option<u32>,
    pub power: Power,
    pub battery_percent: Option<u8>,
    /// The previous latch (battery was below the release threshold).
    pub latched_low: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    pub hold: bool,
    pub reason: Reason,
    /// The latch to carry into the next call.
    pub latched_low: bool,
}

fn next_latch(i: &Inputs) -> bool {
    match (i.power, i.battery_percent) {
        (Power::Mains, _) => false,
        (Power::Battery, Some(p)) if p < RELEASE_BELOW => true,
        (Power::Battery, Some(p)) if p >= RETAKE_AT => false,
        _ => i.latched_low,
    }
}

pub fn decide(i: &Inputs) -> Decision {
    let latched_low = next_latch(i);
    let reason = if !i.enabled {
        Reason::SwitchedOff
    } else if !i.supported {
        Reason::Unsupported
    } else if !i.paired {
        Reason::NoDevicePaired
    } else if matches!(i.lid, Lid::Closed | Lid::Unknown)
        && matches!(i.external_displays, Some(0) | None)
    {
        if i.lid == Lid::Closed {
            Reason::LidClosed
        } else {
            Reason::LidUnknown
        }
    } else if i.power == Power::Unknown
        || (i.power == Power::Battery && i.battery_percent.is_none())
    {
        Reason::FactsUnavailable
    } else if i.power == Power::Battery && latched_low {
        Reason::BatteryLow
    } else {
        Reason::Holding
    };
    Decision {
        hold: reason == Reason::Holding,
        reason,
        latched_low,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Inputs {
        Inputs {
            supported: true,
            enabled: true,
            paired: true,
            lid: Lid::Open,
            external_displays: Some(0),
            power: Power::Mains,
            battery_percent: None,
            latched_low: false,
        }
    }

    fn battery(p: u8, latched_low: bool) -> Inputs {
        Inputs {
            power: Power::Battery,
            battery_percent: Some(p),
            latched_low,
            ..base()
        }
    }

    #[test]
    fn mains_open_paired_enabled_holds() {
        let d = decide(&base());
        assert!(d.hold);
        assert_eq!(d.reason, Reason::Holding);
    }

    #[test]
    fn each_single_failing_condition_gives_its_reason() {
        let cases: Vec<(Inputs, Reason)> = vec![
            (
                Inputs {
                    enabled: false,
                    ..base()
                },
                Reason::SwitchedOff,
            ),
            (
                Inputs {
                    supported: false,
                    ..base()
                },
                Reason::Unsupported,
            ),
            (
                Inputs {
                    paired: false,
                    ..base()
                },
                Reason::NoDevicePaired,
            ),
            (
                Inputs {
                    lid: Lid::Closed,
                    ..base()
                },
                Reason::LidClosed,
            ),
            (
                Inputs {
                    lid: Lid::Unknown,
                    ..base()
                },
                Reason::LidUnknown,
            ),
            (
                Inputs {
                    power: Power::Unknown,
                    ..base()
                },
                Reason::FactsUnavailable,
            ),
            (
                Inputs {
                    power: Power::Battery,
                    battery_percent: None,
                    ..base()
                },
                Reason::FactsUnavailable,
            ),
            (battery(40, false), Reason::BatteryLow),
        ];
        for (inputs, reason) in cases {
            let d = decide(&inputs);
            assert!(!d.hold, "{reason:?}");
            assert_eq!(d.reason, reason);
        }
    }

    #[test]
    fn precedence_runs_in_the_documented_order() {
        let all_bad = Inputs {
            supported: false,
            enabled: false,
            paired: false,
            lid: Lid::Closed,
            external_displays: None,
            power: Power::Unknown,
            battery_percent: None,
            latched_low: false,
        };
        assert_eq!(decide(&all_bad).reason, Reason::SwitchedOff);
        let i = Inputs {
            enabled: true,
            ..all_bad
        };
        assert_eq!(decide(&i).reason, Reason::Unsupported);
        let i = Inputs {
            supported: true,
            ..i
        };
        assert_eq!(decide(&i).reason, Reason::NoDevicePaired);
        let i = Inputs { paired: true, ..i };
        assert_eq!(decide(&i).reason, Reason::LidClosed);
        let i = Inputs {
            lid: Lid::Open,
            ..i
        };
        assert_eq!(decide(&i).reason, Reason::FactsUnavailable);
        // Low battery beats nothing above it but loses to unreadable facts.
        let i = Inputs {
            power: Power::Battery,
            battery_percent: Some(10),
            latched_low: true,
            ..i
        };
        assert_eq!(decide(&i).reason, Reason::BatteryLow);
    }

    #[test]
    fn lid_closed_depends_on_an_external_display() {
        let closed = |ext| Inputs {
            lid: Lid::Closed,
            external_displays: ext,
            ..base()
        };
        assert_eq!(decide(&closed(Some(1))).reason, Reason::Holding);
        assert_eq!(decide(&closed(Some(0))).reason, Reason::LidClosed);
        assert_eq!(decide(&closed(None)).reason, Reason::LidClosed);
    }

    #[test]
    fn an_unreadable_lid_counts_as_closed_unless_a_display_is_attached() {
        let unknown = |ext| Inputs {
            lid: Lid::Unknown,
            external_displays: ext,
            ..base()
        };
        assert_eq!(decide(&unknown(Some(1))).reason, Reason::Holding);
        assert_eq!(decide(&unknown(Some(0))).reason, Reason::LidUnknown);
        assert_eq!(decide(&unknown(None)).reason, Reason::LidUnknown);
        assert!(!decide(&unknown(Some(0))).hold);
    }

    #[test]
    fn a_desktop_with_no_lid_counts_as_open() {
        let d = decide(&Inputs {
            lid: Lid::None,
            external_displays: Some(0),
            ..base()
        });
        assert!(d.hold);
    }

    #[test]
    fn ups_style_mains_with_a_battery_percent_ignores_it() {
        let d = decide(&Inputs {
            battery_percent: Some(5),
            latched_low: true,
            ..base()
        });
        assert!(d.hold);
        assert!(!d.latched_low);
    }

    #[test]
    fn hysteresis_walk() {
        // (percent or None for mains, expected reason)
        let steps: [(Option<u8>, Reason); 10] = [
            (Some(60), Reason::Holding),
            (Some(50), Reason::Holding),
            (Some(49), Reason::BatteryLow),
            (Some(52), Reason::BatteryLow),
            (Some(54), Reason::BatteryLow),
            (Some(55), Reason::Holding),
            (Some(50), Reason::Holding),
            (Some(49), Reason::BatteryLow),
            (None, Reason::Holding),
            (Some(51), Reason::Holding),
        ];
        let mut latch = false;
        for (pct, reason) in steps {
            let i = match pct {
                Some(p) => battery(p, latch),
                None => Inputs {
                    latched_low: latch,
                    ..base()
                },
            };
            let d = decide(&i);
            assert_eq!(d.reason, reason, "at {pct:?}");
            assert_eq!(d.hold, reason == Reason::Holding, "at {pct:?}");
            latch = d.latched_low;
        }
    }

    #[test]
    fn starting_at_52_holds_and_at_49_is_low() {
        assert_eq!(decide(&battery(52, false)).reason, Reason::Holding);
        assert_eq!(decide(&battery(49, false)).reason, Reason::BatteryLow);
    }

    #[test]
    fn the_latch_updates_while_switched_off() {
        let off = Inputs {
            enabled: false,
            ..battery(40, false)
        };
        let d = decide(&off);
        assert_eq!(d.reason, Reason::SwitchedOff);
        assert!(d.latched_low);
        let on = Inputs {
            enabled: true,
            ..battery(52, d.latched_low)
        };
        assert_eq!(decide(&on).reason, Reason::BatteryLow);
    }

    #[test]
    fn unknown_power_or_missing_percent_leaves_the_latch_alone() {
        let d = decide(&Inputs {
            power: Power::Unknown,
            latched_low: true,
            ..base()
        });
        assert!(d.latched_low);
        let d = decide(&Inputs {
            power: Power::Battery,
            battery_percent: None,
            latched_low: true,
            ..base()
        });
        assert!(d.latched_low);
    }
}
