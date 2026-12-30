//! The auto-mode **status card** (`perri_auto_status`): the one thing about auto
//! mode that leaves a Mac. Closed words, a rules version and its digest, times
//! to the minute and one count. No repository, PR, title, text, login, review
//! id or head; a person's device or Mac name only on a personal Mac.
//!
//! [`for_work_host`] is what a work-egress Mac may send and [`is_work_shape`]
//! what the primary accepts from one.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{AutoState, AutoStatus, By, DeviceArm, HostEgress, Lapse, Trip, Unavailable};
use crate::approvals::device::is_b64url;

/// The most `posts_since_armed` says.
pub const MAX_POSTS: u32 = 10_000;
/// The longest name a card carries, in characters.
const MAX_NAME: usize = 80;
const MINUTE_MS: i64 = 60_000;

/// What a device is shown of auto mode on one Mac.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AutoCard {
    pub state: AutoStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why_unavailable: Option<Unavailable>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trip: Option<Trip>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lapse: Option<Lapse>,
    /// The arming's time. Every `_min` is wall-clock **milliseconds** floored to
    /// the minute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_min: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_min: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconfirm_due_min: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lapses_min: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_min: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub armed_by: Option<By>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_by: Option<By>,
    pub posts_since_armed: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_post_min: Option<i64>,
    pub rules_version: u32,
    pub scope_digest: String,
    pub device_arm: DeviceArm,
    /// Fields this build does not know. Read only so that a work host's card
    /// holding one can be refused; never sent on.
    #[serde(flatten, skip_serializing)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// `ms` floored to its minute.
fn minute(ms: i64) -> i64 {
    ms.div_euclid(MINUTE_MS) * MINUTE_MS
}

/// Whether a device could arm it here, first reason first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceArmFacts {
    pub egress: HostEgress,
    /// The "Perri from devices" switch.
    pub perri_from_devices: bool,
    pub perri_enabled: bool,
    pub configured_at_mac: bool,
    pub state: AutoStatus,
}

/// `at_mac_only` on every work host whatever its switches say, and on a Mac with
/// no uplink (no device's signed verb reaches one).
pub fn device_arm(f: &DeviceArmFacts) -> DeviceArm {
    if f.egress != HostEgress::Personal {
        DeviceArm::AtMacOnly
    } else if !f.perri_enabled {
        DeviceArm::PerriOff
    } else if !f.perri_from_devices {
        DeviceArm::SwitchedOff
    } else if f.state == AutoStatus::Unavailable {
        DeviceArm::Unavailable
    } else if !f.configured_at_mac {
        DeviceArm::NotConfiguredAtMac
    } else {
        DeviceArm::Allowed
    }
}

/// The card for `s`. The account, `configured_at_mac` and the grant are not in
/// it. A work host's is [`for_work_host`]'s already.
pub fn card_of(s: &AutoState) -> AutoCard {
    let name = |by: &Option<By>| {
        by.as_ref().map(|b| By {
            kind: b.kind,
            name: crate::ipc::peer::disclosable_text(&b.name, MAX_NAME).unwrap_or_default(),
        })
    };
    let card = AutoCard {
        state: s.state,
        why_unavailable: s.why_unavailable,
        trip: s.trip,
        lapse: s.lapse,
        since_min: s.armed_at_ms.map(minute),
        confirmed_min: s.confirmed_at_ms.map(minute),
        reconfirm_due_min: s.reconfirm_due_at_ms.map(minute),
        lapses_min: s.lapses_at_ms.map(minute),
        ended_min: s.ended_at_ms.map(minute),
        armed_by: name(&s.armed_by),
        ended_by: name(&s.ended_by),
        posts_since_armed: s.posts_since_armed.min(MAX_POSTS),
        last_post_min: s.last_post_at_ms.map(minute),
        rules_version: s.rules_version,
        scope_digest: s.scope_digest.clone(),
        device_arm: s.device_arm,
        extra: BTreeMap::new(),
    };
    if s.host_egress == HostEgress::Work {
        for_work_host(card)
    } else {
        card
    }
}

/// The card as a work-egress Mac may send it, rebuilt field by field from what
/// is allowed: no names, the count capped, every time on its minute, and
/// `device_arm` always `at_mac_only`. A digest that is not one is emptied, which
/// [`is_work_shape`] then refuses.
pub fn for_work_host(card: AutoCard) -> AutoCard {
    let unnamed = |by: Option<By>| {
        by.map(|b| By {
            kind: b.kind,
            name: String::new(),
        })
    };
    AutoCard {
        state: card.state,
        why_unavailable: card.why_unavailable,
        trip: card.trip,
        lapse: card.lapse,
        since_min: card.since_min.map(minute),
        confirmed_min: card.confirmed_min.map(minute),
        reconfirm_due_min: card.reconfirm_due_min.map(minute),
        lapses_min: card.lapses_min.map(minute),
        ended_min: card.ended_min.map(minute),
        armed_by: unnamed(card.armed_by),
        ended_by: unnamed(card.ended_by),
        posts_since_armed: card.posts_since_armed.min(MAX_POSTS),
        last_post_min: card.last_post_min.map(minute),
        rules_version: card.rules_version,
        scope_digest: if is_b64url(&card.scope_digest, 43) {
            card.scope_digest
        } else {
            String::new()
        },
        device_arm: DeviceArm::AtMacOnly,
        extra: BTreeMap::new(),
    }
}

/// Is `card` exactly what a work-egress Mac may send? No name, no word outside
/// the vocabulary, no unknown field, every time on a minute, the count within
/// its cap, a digest that is one, and no device arm offered.
pub fn is_work_shape(card: &AutoCard) -> bool {
    let times = [
        card.since_min,
        card.confirmed_min,
        card.reconfirm_due_min,
        card.lapses_min,
        card.ended_min,
        card.last_post_min,
    ];
    let by_ok = |by: &Option<By>| {
        by.as_ref()
            .is_none_or(|b| b.name.is_empty() && b.kind != super::ByKind::Unknown)
    };
    card.extra.is_empty()
        && card.state != AutoStatus::Unknown
        && card.why_unavailable != Some(Unavailable::Unknown)
        && card.trip != Some(Trip::Unknown)
        && card.lapse != Some(Lapse::Unknown)
        && times
            .iter()
            .flatten()
            .all(|t| *t >= 0 && t % MINUTE_MS == 0)
        && by_ok(&card.armed_by)
        && by_ok(&card.ended_by)
        && card.posts_since_armed <= MAX_POSTS
        && is_b64url(&card.scope_digest, 43)
        && card.device_arm == DeviceArm::AtMacOnly
}

#[cfg(test)]
pub(crate) mod tests {
    use super::super::{scope_digest, ByKind};
    use super::*;

    /// A state with every field filled, names and account included.
    pub(crate) fn full_state(egress: HostEgress) -> AutoState {
        let t = 1_766_000_000_123;
        AutoState {
            state: AutoStatus::Tripped,
            why_unavailable: Some(Unavailable::NoLogin),
            trip: Some(Trip::GithubRefused),
            lapse: Some(Lapse::RulesChanged),
            armed_at_ms: Some(t),
            confirmed_at_ms: Some(t + 61_000),
            reconfirm_due_at_ms: Some(t + 122_000),
            lapses_at_ms: Some(t + 183_000),
            ended_at_ms: Some(t + 244_000),
            armed_by: Some(By::mac("MARKER-MAC")),
            ended_by: Some(By::device("MARKER-DEVICE")),
            posts_since_armed: 20_000,
            last_post_at_ms: Some(t + 305_000),
            rules_version: 1,
            scope_digest: scope_digest(1),
            configured_at_mac: true,
            account: "MARKER-LOGIN".into(),
            host_egress: egress,
            device_arm: DeviceArm::Allowed,
        }
    }

    #[test]
    fn a_personal_card_keeps_the_names_and_never_the_account() {
        let card = card_of(&full_state(HostEgress::Personal));
        assert_eq!(card.armed_by.as_ref().unwrap().name, "MARKER-MAC");
        assert_eq!(card.ended_by.as_ref().unwrap().name, "MARKER-DEVICE");
        assert_eq!(card.device_arm, DeviceArm::Allowed);
        assert_eq!(card.posts_since_armed, MAX_POSTS);
        let json = serde_json::to_string(&card).unwrap();
        for never in ["MARKER-LOGIN", "account", "configured_at_mac", "grant"] {
            assert!(!json.contains(never), "{never} in {json}");
        }
        assert_eq!(card.since_min.unwrap() % MINUTE_MS, 0);
    }

    #[test]
    fn a_work_card_has_no_name_and_no_device_arm_and_is_in_the_accepted_shape() {
        let card = card_of(&full_state(HostEgress::Work));
        assert_eq!(card.armed_by, Some(By::new(ByKind::Mac, "")));
        assert_eq!(card.ended_by, Some(By::new(ByKind::Device, "")));
        assert_eq!(card.device_arm, DeviceArm::AtMacOnly);
        assert!(is_work_shape(&card));
        assert!(!serde_json::to_string(&card).unwrap().contains("MARKER"));
        assert_eq!(for_work_host(card.clone()), card, "already redacted");
    }

    #[test]
    fn each_tampered_field_takes_a_work_card_out_of_shape() {
        let good = card_of(&full_state(HostEgress::Work));
        type Tamper = Box<dyn Fn(&mut AutoCard)>;
        let bad: Vec<(&str, Tamper)> = vec![
            ("state", Box::new(|c| c.state = AutoStatus::Unknown)),
            (
                "why",
                Box::new(|c| c.why_unavailable = Some(Unavailable::Unknown)),
            ),
            ("trip", Box::new(|c| c.trip = Some(Trip::Unknown))),
            ("lapse", Box::new(|c| c.lapse = Some(Lapse::Unknown))),
            ("since", Box::new(|c| c.since_min = Some(60_001))),
            ("confirmed", Box::new(|c| c.confirmed_min = Some(1))),
            ("due", Box::new(|c| c.reconfirm_due_min = Some(1))),
            ("lapses", Box::new(|c| c.lapses_min = Some(1))),
            ("ended", Box::new(|c| c.ended_min = Some(-60_000))),
            ("last post", Box::new(|c| c.last_post_min = Some(1))),
            ("armed_by", Box::new(|c| c.armed_by = Some(By::mac("x")))),
            ("ended_by", Box::new(|c| c.ended_by = Some(By::device("x")))),
            (
                "by kind",
                Box::new(|c| c.ended_by = Some(By::new(ByKind::Unknown, ""))),
            ),
            ("count", Box::new(|c| c.posts_since_armed = MAX_POSTS + 1)),
            ("digest", Box::new(|c| c.scope_digest = "short".into())),
            ("arm", Box::new(|c| c.device_arm = DeviceArm::Allowed)),
            (
                "extra",
                Box::new(|c| {
                    c.extra.insert("repo".into(), "owner/repo".into());
                }),
            ),
        ];
        assert!(is_work_shape(&good));
        for (what, tamper) in bad {
            let mut c = good.clone();
            tamper(&mut c);
            assert!(!is_work_shape(&c), "{what} was accepted");
        }
    }

    #[test]
    fn an_extra_field_is_seen_on_decode_and_never_sent_on() {
        let mut v = serde_json::to_value(card_of(&full_state(HostEgress::Work))).unwrap();
        v["note"] = "MARKER".into();
        let card: AutoCard = serde_json::from_value(v).unwrap();
        assert!(!is_work_shape(&card));
        assert!(!serde_json::to_string(&card).unwrap().contains("MARKER"));
    }

    #[test]
    fn a_device_may_arm_only_a_personal_mac_that_is_ready_for_it() {
        let ready = DeviceArmFacts {
            egress: HostEgress::Personal,
            perri_from_devices: true,
            perri_enabled: true,
            configured_at_mac: true,
            state: AutoStatus::Off,
        };
        assert_eq!(device_arm(&ready), DeviceArm::Allowed);
        for (f, want) in [
            (
                DeviceArmFacts {
                    egress: HostEgress::Work,
                    ..ready
                },
                DeviceArm::AtMacOnly,
            ),
            (
                DeviceArmFacts {
                    egress: HostEgress::Standalone,
                    ..ready
                },
                DeviceArm::AtMacOnly,
            ),
            (
                DeviceArmFacts {
                    perri_from_devices: false,
                    ..ready
                },
                DeviceArm::SwitchedOff,
            ),
            (
                DeviceArmFacts {
                    perri_enabled: false,
                    ..ready
                },
                DeviceArm::PerriOff,
            ),
            (
                DeviceArmFacts {
                    configured_at_mac: false,
                    ..ready
                },
                DeviceArm::NotConfiguredAtMac,
            ),
            (
                DeviceArmFacts {
                    state: AutoStatus::Unavailable,
                    ..ready
                },
                DeviceArm::Unavailable,
            ),
        ] {
            assert_eq!(device_arm(&f), want);
        }
    }
}
