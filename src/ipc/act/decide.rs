//! Device answers to an open decision (`nostromo.ask_decision`): the pure parts.
//!
//! The card digest the phone and the Mac both compute, the rule that keeps a
//! decision on the Mac that raised it (`stays_on_host`), the signed body, and the
//! one truth table that says whether a device may answer (`docs/device-decisions.md`).

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use sha2::{Digest, Sha256};

use super::rules::DecideBody;
use crate::approvals::device::{is_b64url, is_hidden_char};
use crate::ipc::devices::DeviceKind;
use crate::ipc::protocol::{DecisionChoice, DecisionStay, DeviceDecisionAnswer};

/// The most choices a device is offered.
pub const MAX_DEVICE_CHOICES: usize = 4;
/// The most Unicode scalars (newlines not counted) a device card holds, over the
/// prompt, detail, every label and every choice detail together.
pub const MAX_CARD_SCALARS: usize = 4_000;
/// The most lines a device card holds, over the same text.
pub const MAX_CARD_LINES: usize = 80;
/// The longest choice id a device may name, in bytes.
pub const MAX_CHOICE_ID_BYTES: usize = 200;

/// The first line of the digest's bytes: names the format, so a change of it is a
/// different digest.
const DIGEST_DOMAIN: &str = "nostromo-decision-card/1";

/// `base64url(SHA-256(...))` of the card as it is drawn: the request id, the
/// deadline (milliseconds since the epoch, empty when there is none), the
/// prompt, the detail and each choice in the order offered. Every text is
/// length-prefixed in bytes, so no text can pass for the structure around it.
pub fn decision_card_digest(
    request_id: &str,
    deadline_ms: Option<i64>,
    prompt: &str,
    detail: Option<&str>,
    choices: &[DecisionChoice],
) -> String {
    let detail = detail.unwrap_or_default();
    let mut bytes = String::new();
    bytes.push_str(DIGEST_DOMAIN);
    bytes.push('\n');
    bytes.push_str(request_id);
    bytes.push('\n');
    if let Some(ms) = deadline_ms {
        bytes.push_str(&ms.to_string());
    }
    bytes.push('\n');
    push_text(&mut bytes, prompt);
    bytes.push('\n');
    push_text(&mut bytes, detail);
    bytes.push('\n');
    bytes.push_str(&choices.len().to_string());
    bytes.push('\n');
    for c in choices {
        push_text(&mut bytes, &c.id);
        bytes.push('\t');
        push_text(&mut bytes, &c.label);
        bytes.push('\t');
        push_text(&mut bytes, c.detail.as_deref().unwrap_or_default());
        bytes.push('\n');
    }
    URL_SAFE_NO_PAD.encode(Sha256::digest(bytes.as_bytes()))
}

fn push_text(out: &mut String, text: &str) {
    out.push_str(&text.len().to_string());
    out.push(':');
    out.push_str(text);
}

/// Why this decision cannot be answered from a device, from its content alone.
/// In this precedence: more than 4 choices, hidden characters (the approvals
/// rule, [`is_hidden_char`]), then too long (over [`MAX_CARD_SCALARS`] scalars,
/// newlines not counted, or [`MAX_CARD_LINES`] lines).
pub fn stays_on_host(
    prompt: &str,
    detail: Option<&str>,
    choices: &[DecisionChoice],
) -> Option<DecisionStay> {
    if choices.len() > MAX_DEVICE_CHOICES {
        return Some(DecisionStay::TooManyChoices);
    }
    let texts = || {
        std::iter::once(prompt).chain(detail).chain(
            choices
                .iter()
                .flat_map(|c| std::iter::once(c.label.as_str()).chain(c.detail.as_deref())),
        )
    };
    if texts().any(|t| t.chars().any(is_hidden_char)) {
        return Some(DecisionStay::HiddenCharacters);
    }
    let scalars: usize = texts()
        .map(|t| t.chars().filter(|c| *c != '\n').count())
        .sum();
    let lines: usize = texts().map(|t| t.split('\n').count()).sum();
    if scalars > MAX_CARD_SCALARS || lines > MAX_CARD_LINES {
        return Some(DecisionStay::TooLong);
    }
    None
}

/// The bytes a decide's body hash covers: `"{request_id}\n{card_digest}\n{answer}"`
/// with the answer `choice:{choice_id}` or `dismiss`. `None` for an answer that
/// is not one (never signed).
pub fn decide_body(
    request_id: &str,
    card_digest: &str,
    answer: &DeviceDecisionAnswer,
) -> Option<String> {
    Some(format!(
        "{request_id}\n{card_digest}\n{}",
        answer.signed_form()?
    ))
}

/// The shape of a decide's fields: a UUID request id, a 43-character digest, and
/// an answer that is a choice id of 1 to 200 bytes with no control character, or
/// Dismiss.
pub fn decide_shape_ok(d: &DecideBody<'_>) -> bool {
    uuid::Uuid::parse_str(d.request_id).is_ok()
        && d.request_id.len() == 36
        && is_b64url(d.card_digest, 43)
        && match d.answer {
            DeviceDecisionAnswer::Choice { choice_id } => {
                !choice_id.is_empty()
                    && choice_id.len() <= MAX_CHOICE_ID_BYTES
                    && !choice_id.chars().any(char::is_control)
            }
            DeviceDecisionAnswer::Dismiss => true,
            DeviceDecisionAnswer::Unknown => false,
        }
}

/// What the host knows about one open decision besides who is asking.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DecisionFacts {
    /// The switch is on and the focus is neither sensitive nor protected.
    pub may_answer: bool,
    /// Why the content keeps it on the Mac, if it does.
    pub stays_on_host: Option<DecisionStay>,
}

/// May this device answer this decision? The one rule the host's executor, the
/// primary's routing and the push engine all call: the host's facts allow it, the
/// device holds Act now, its host accepts it, and it is an iPhone or iPad (never
/// a watch).
pub fn device_may_answer_decision(
    facts: DecisionFacts,
    holds_act_now: bool,
    accepted_by_host: bool,
    kind: DeviceKind,
) -> bool {
    facts.may_answer
        && facts.stays_on_host.is_none()
        && holds_act_now
        && accepted_by_host
        && matches!(kind, DeviceKind::Iphone | DeviceKind::Ipad)
}

/// Where a focus's open decisions stand for one device on this Mac: the answer of
/// the one gate both the facts stamped on a decision and the executor use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionsGate {
    Open,
    /// The "Decisions from devices" switch is off.
    SwitchedOff,
    /// The device is not accepted here now, under its current key.
    NotAccepted,
    /// The focus is sensitive, protected, or not a satellite's to share.
    FocusClosed,
}

/// What a satellite's target is asked to do with a device's signed decide.
#[derive(Debug, Clone, Copy)]
pub struct DeviceDecide<'a> {
    pub tag: &'a str,
    pub request_id: &'a str,
    pub card_digest: &'a str,
    pub answer: &'a DeviceDecisionAnswer,
    pub signed_at_ms: u64,
    pub device_name: &'a str,
}

/// How the registry decided a device's decide.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceDecideResult {
    /// The device's answer resolved the decision.
    Applied,
    /// Someone else got there first: the Mac itself (`by: None`) or another
    /// device, and the choice they made (`None`: Dismiss or no choice).
    AnsweredElsewhere {
        by: Option<String>,
        choice: Option<String>,
    },
    /// The request ended by its own timeout (or was withdrawn).
    TimedOut,
    /// No such request is open or recently ended on this Mac.
    NotPending,
    /// The request is open but its digest differs from the one signed.
    RequestChanged,
    /// The card stays on the Mac.
    NotAnswerable,
    /// A choice the request did not offer; the request stays open.
    Malformed,
    /// The signature is dated before the request was shown.
    ClockSkew,
    /// The request belongs to another focus than the one signed for.
    WrongTag,
    /// The gate closed between the executor's check and the answer (the
    /// switch turned off, the focus marked or protected): nothing was applied
    /// and the request stays open.
    FocusClosed,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(id: &str, label: &str, detail: Option<&str>) -> DecisionChoice {
        DecisionChoice {
            id: id.into(),
            label: label.into(),
            detail: detail.map(str::to_string),
            is_default: false,
        }
    }

    fn two() -> Vec<DecisionChoice> {
        vec![choice("a", "Yes", None), choice("b", "No", None)]
    }

    #[test]
    fn the_digest_is_pinned_to_its_documented_bytes() {
        // The bytes, written out: a change to them is a change of the contract.
        let bytes = "nostromo-decision-card/1\nreq\n1700000000000\n2:Hi\n0:\n1\n1:a\t3:Yes\t0:\n";
        let expected = URL_SAFE_NO_PAD.encode(Sha256::digest(bytes.as_bytes()));
        let got = decision_card_digest(
            "req",
            Some(1_700_000_000_000),
            "Hi",
            None,
            &[choice("a", "Yes", None)],
        );
        assert_eq!(got, expected);
        assert_eq!(got.len(), 43);
    }

    #[test]
    fn a_sub_second_deadline_is_hashed_as_whole_milliseconds() {
        // 2026-12-13T23:17:54.841Z
        let ms = 1_797_203_874_841_i64;
        let bytes = format!("nostromo-decision-card/1\nreq\n{ms}\n2:Hi\n0:\n1\n1:a\t3:Yes\t0:\n");
        let expected = URL_SAFE_NO_PAD.encode(Sha256::digest(bytes.as_bytes()));
        let got = decision_card_digest("req", Some(ms), "Hi", None, &[choice("a", "Yes", None)]);
        assert_eq!(got, expected);
        let parsed = chrono::DateTime::parse_from_rfc3339("2026-12-13T23:17:54.841Z")
            .unwrap()
            .timestamp_millis();
        assert_eq!(parsed, ms);
    }

    #[test]
    fn no_deadline_is_an_empty_field_not_zero() {
        let with = decision_card_digest("r", Some(0), "p", None, &two());
        let without = decision_card_digest("r", None, "p", None, &two());
        assert_ne!(with, without);
    }

    #[test]
    fn every_part_of_the_card_changes_the_digest() {
        let base = decision_card_digest("r", Some(5), "p", Some("d"), &two());
        let others = [
            decision_card_digest("r2", Some(5), "p", Some("d"), &two()),
            decision_card_digest("r", Some(6), "p", Some("d"), &two()),
            decision_card_digest("r", Some(5), "p2", Some("d"), &two()),
            decision_card_digest("r", Some(5), "p", Some("d2"), &two()),
            decision_card_digest("r", Some(5), "p", None, &two()),
            decision_card_digest("r", Some(5), "p", Some("d"), &two()[..1]),
            decision_card_digest(
                "r",
                Some(5),
                "p",
                Some("d"),
                &[choice("b", "No", None), choice("a", "Yes", None)],
            ),
            decision_card_digest(
                "r",
                Some(5),
                "p",
                Some("d"),
                &[choice("a", "Yes", Some("x")), choice("b", "No", None)],
            ),
        ];
        for (i, o) in others.iter().enumerate() {
            assert_ne!(&base, o, "variation {i} left the digest unchanged");
        }
    }

    #[test]
    fn a_text_cannot_pass_for_the_structure_around_it() {
        // Length prefixes: moving a byte between fields changes the digest.
        let a = decision_card_digest("r", None, "ab", Some("c"), &two());
        let b = decision_card_digest("r", None, "a", Some("bc"), &two());
        assert_ne!(a, b);
        let c = decision_card_digest("r", None, "p", None, &[choice("a", "x\ty", None)]);
        let d = decision_card_digest("r", None, "p", None, &[choice("a", "x", Some("y"))]);
        assert_ne!(c, d);
    }

    #[test]
    fn the_length_is_in_bytes_not_characters() {
        let bytes = "nostromo-decision-card/1\nr\n\n2:é\n0:\n1\n1:a\t1:b\t0:\n";
        let expected = URL_SAFE_NO_PAD.encode(Sha256::digest(bytes.as_bytes()));
        assert_eq!(
            decision_card_digest("r", None, "é", None, &[choice("a", "b", None)]),
            expected
        );
    }

    #[test]
    fn five_choices_stay_on_the_host_and_four_do_not() {
        let many = |n: usize| -> Vec<DecisionChoice> {
            (0..n)
                .map(|i| choice(&format!("c{i}"), "L", None))
                .collect()
        };
        assert_eq!(stays_on_host("p", None, &many(4)), None);
        assert_eq!(
            stays_on_host("p", None, &many(5)),
            Some(DecisionStay::TooManyChoices)
        );
    }

    #[test]
    fn the_scalar_limit_is_over_every_text_together() {
        let labels = 5; // "Yes" + "No"
        let fits = "x".repeat(MAX_CARD_SCALARS - labels);
        assert_eq!(stays_on_host(&fits, None, &two()), None);
        let over = "x".repeat(MAX_CARD_SCALARS - labels + 1);
        assert_eq!(
            stays_on_host(&over, None, &two()),
            Some(DecisionStay::TooLong)
        );
        // Detail and a choice's detail count too.
        let half = "x".repeat(2_000);
        assert_eq!(
            stays_on_host("p", Some(&half), &[choice("a", &half, Some("yy"))]),
            Some(DecisionStay::TooLong)
        );
    }

    #[test]
    fn newlines_are_not_scalars_but_lines_are_limited() {
        // 80 lines of nothing is 79 newlines: not too long by scalars.
        let eighty = vec!["a"; 80].join("\n");
        assert_eq!(
            stays_on_host(&eighty, None, &[choice("a", "", None)]),
            Some(DecisionStay::TooLong),
            "80 lines plus the label's one line is 81"
        );
        let seventy_nine = vec!["a"; 79].join("\n");
        assert_eq!(
            stays_on_host(&seventy_nine, None, &[choice("a", "L", None)]),
            None
        );
        // Newlines alone do not count toward the scalars.
        let newlines = "\n".repeat(60);
        assert_eq!(
            stays_on_host(&newlines, None, &[choice("a", "L", None)]),
            None
        );
    }

    #[test]
    fn a_hidden_character_anywhere_in_the_text_keeps_it_on_the_host() {
        for hidden in ['\u{200B}', '\u{202E}', '\u{2066}', '\u{0007}'] {
            let h = hidden.to_string();
            assert_eq!(
                stays_on_host(&format!("a{h}b"), None, &two()),
                Some(DecisionStay::HiddenCharacters),
                "prompt {hidden:?}"
            );
            assert_eq!(
                stays_on_host("p", Some(&format!("a{h}")), &two()),
                Some(DecisionStay::HiddenCharacters),
                "detail {hidden:?}"
            );
            assert_eq!(
                stays_on_host("p", None, &[choice("a", &format!("L{h}"), None)]),
                Some(DecisionStay::HiddenCharacters),
                "label {hidden:?}"
            );
            assert_eq!(
                stays_on_host("p", None, &[choice("a", "L", Some(&format!("{h}d")))]),
                Some(DecisionStay::HiddenCharacters),
                "choice detail {hidden:?}"
            );
        }
        // A newline and a tab are ordinary.
        assert_eq!(stays_on_host("a\nb\tc", None, &two()), None);
    }

    #[test]
    fn the_precedence_is_choices_then_hidden_then_long() {
        let five: Vec<DecisionChoice> = (0..5)
            .map(|i| choice(&format!("c{i}"), "L", None))
            .collect();
        let long_hidden = format!("{}\u{200B}", "x".repeat(5_000));
        assert_eq!(
            stays_on_host(&long_hidden, None, &five),
            Some(DecisionStay::TooManyChoices)
        );
        assert_eq!(
            stays_on_host(&long_hidden, None, &two()),
            Some(DecisionStay::HiddenCharacters)
        );
        assert_eq!(
            stays_on_host(&"x".repeat(5_000), None, &two()),
            Some(DecisionStay::TooLong)
        );
    }

    #[test]
    fn the_signed_body_names_the_answer() {
        let c = DeviceDecisionAnswer::Choice {
            choice_id: "ship".into(),
        };
        assert_eq!(decide_body("r", "d", &c).unwrap(), "r\nd\nchoice:ship");
        assert_eq!(
            decide_body("r", "d", &DeviceDecisionAnswer::Dismiss).unwrap(),
            "r\nd\ndismiss"
        );
        assert_eq!(decide_body("r", "d", &DeviceDecisionAnswer::Unknown), None);
    }

    #[test]
    fn shape_rules_hold_for_the_id_digest_and_choice() {
        let id = "7b2f5f3e-3a58-4c1e-9e53-0f6c1d2a9b11";
        let digest = "d".repeat(43);
        let ok = |request_id: &str, d: &str, a: &DeviceDecisionAnswer| {
            decide_shape_ok(&DecideBody {
                request_id,
                card_digest: d,
                answer: a,
            })
        };
        let choice = |s: &str| DeviceDecisionAnswer::Choice {
            choice_id: s.to_string(),
        };
        assert!(ok(id, &digest, &choice("a")));
        assert!(ok(id, &digest, &DeviceDecisionAnswer::Dismiss));
        assert!(!ok("not-a-uuid", &digest, &choice("a")));
        assert!(!ok(id, &"d".repeat(42), &choice("a")));
        assert!(!ok(id, &"d".repeat(44), &choice("a")));
        assert!(!ok(id, &digest, &choice("")));
        assert!(ok(id, &digest, &choice(&"a".repeat(200))));
        assert!(!ok(id, &digest, &choice(&"a".repeat(201))));
        assert!(!ok(id, &digest, &choice("a\nb")));
        assert!(!ok(id, &digest, &choice("a\u{7f}")));
        assert!(!ok(id, &digest, &DeviceDecisionAnswer::Unknown));
    }

    #[test]
    fn who_may_answer_is_every_condition_and_never_a_watch() {
        let open = DecisionFacts {
            may_answer: true,
            stays_on_host: None,
        };
        for kind in [DeviceKind::Iphone, DeviceKind::Ipad] {
            assert!(
                device_may_answer_decision(open, true, true, kind),
                "{kind:?}"
            );
            assert!(!device_may_answer_decision(open, false, true, kind));
            assert!(!device_may_answer_decision(open, true, false, kind));
            assert!(!device_may_answer_decision(
                DecisionFacts {
                    may_answer: false,
                    ..open
                },
                true,
                true,
                kind
            ));
            assert!(!device_may_answer_decision(
                DecisionFacts {
                    stays_on_host: Some(DecisionStay::TooLong),
                    ..open
                },
                true,
                true,
                kind
            ));
        }
        for kind in [
            DeviceKind::Watch,
            DeviceKind::Satellite,
            DeviceKind::Unknown,
        ] {
            assert!(
                !device_may_answer_decision(open, true, true, kind),
                "{kind:?}"
            );
        }
    }
}
