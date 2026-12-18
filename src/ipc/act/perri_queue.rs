//! A device's signed change to the Perri queue (`perri_queue`): the pure parts.
//!
//! The signed body, its shape, the bounds on its content (the daemon's own
//! [`validate`], never a copy), and the words each queue refusal is told to the
//! device in (`docs/device-approvals.md`, "`perri_queue`").
//!
//! The body is
//! `"{op}\n{repo}\n{number}\n{until or -}\n{flags}\n{b64url sha256(reason)}\n{b64url sha256(deferred_to)}"`.
//! `flags` is `resurface_on_new_head` then `until_head_changes`, each `0` or `1`
//! (an absent flag is its default, `1`). The reason and `deferred_to` are signed
//! as digests, so what is signed stays one line however the reason is written.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use sha2::{Digest, Sha256};

use super::ActRefusal;
use crate::data::perri_curation::handle::{QueueOp, QueueOpError};
use crate::data::perri_curation::validate;
use crate::ipc::protocol::PerriQueueVerb;

/// The `tag` a `perri_queue` is signed for: it is about no session.
pub const PERRI_QUEUE_TAG: &str = "perri";

/// The longest `until` a device may send (an RFC 3339 instant is 35).
const MAX_UNTIL_BYTES: usize = 64;

/// What a `DeviceActPerriQueue` names.
#[derive(Debug, Clone, Copy)]
pub struct PerriQueueBody<'a> {
    pub op: PerriQueueVerb,
    pub repo: &'a str,
    pub number: u64,
    pub reason: Option<&'a str>,
    pub deferred_to: Option<&'a str>,
    pub until: Option<&'a str>,
    pub resurface_on_new_head: Option<bool>,
    pub until_head_changes: Option<bool>,
}

impl PerriQueueBody<'_> {
    /// The verb as a closed word (also the activity row's `op`).
    pub fn op_word(&self) -> Option<&'static str> {
        op_word(self.op)
    }
}

/// The closed word of a verb; `None` for one this build does not know.
pub fn op_word(op: PerriQueueVerb) -> Option<&'static str> {
    match op {
        PerriQueueVerb::Defer => Some("defer"),
        PerriQueueVerb::Ignore => Some("ignore"),
        PerriQueueVerb::Hold => Some("hold"),
        PerriQueueVerb::Unhide => Some("unhide"),
        PerriQueueVerb::Unknown => None,
    }
}

/// The closed word of a logged `op`, or `None`: nothing else is ever kept.
pub fn closed_op(word: &str) -> Option<&'static str> {
    ["defer", "ignore", "hold", "unhide"]
        .into_iter()
        .find(|w| *w == word)
}

fn digest(text: Option<&str>) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(text.unwrap_or_default().as_bytes()))
}

fn bit(flag: Option<bool>) -> char {
    if flag.unwrap_or(true) {
        '1'
    } else {
        '0'
    }
}

/// The bytes the body hash covers; `None` for a verb this build does not know.
pub fn perri_queue_body(b: &PerriQueueBody<'_>) -> Option<String> {
    Some(format!(
        "{}\n{}\n{}\n{}\n{}{}\n{}\n{}",
        b.op_word()?,
        b.repo,
        b.number,
        b.until.unwrap_or("-"),
        bit(b.resurface_on_new_head),
        bit(b.until_head_changes),
        digest(b.reason),
        digest(b.deferred_to),
    ))
}

/// The shape checks made before the signature: a known verb, a plausible PR,
/// a line-safe `until`, and only the arguments the verb takes. Never the
/// content of a reason (that is [`validate_content`], after the signature).
pub fn shape_ok(b: &PerriQueueBody<'_>) -> bool {
    let takes_reason = matches!(
        b.op,
        PerriQueueVerb::Defer | PerriQueueVerb::Ignore | PerriQueueVerb::Hold
    );
    let takes_until = takes_reason;
    b.op_word().is_some()
        && validate::pr(b.repo, b.number).is_ok()
        && b.until.is_none_or(|u| {
            takes_until
                && !u.is_empty()
                && u.len() <= MAX_UNTIL_BYTES
                && !u.chars().any(char::is_control)
        })
        && (b.reason.is_some() == takes_reason)
        && (b.deferred_to.is_none() || b.op == PerriQueueVerb::Defer)
        && (b.resurface_on_new_head.is_none() || b.op == PerriQueueVerb::Defer)
        && (b.until_head_changes.is_none() || b.op == PerriQueueVerb::Ignore)
}

/// The op the body asks for, once its content passed [`validate_content`].
pub fn queue_op(b: &PerriQueueBody<'_>) -> Option<QueueOp> {
    let (repo, number) = (b.repo.to_owned(), b.number);
    let reason = b.reason.map(str::to_owned);
    let until = b.until.map(str::to_owned);
    Some(match b.op {
        PerriQueueVerb::Defer => QueueOp::Defer {
            repo,
            number,
            reason: reason?,
            deferred_to: b.deferred_to.map(str::to_owned),
            until,
            resurface_on_new_head: b.resurface_on_new_head,
        },
        PerriQueueVerb::Ignore => QueueOp::Ignore {
            repo,
            number,
            reason: reason?,
            until,
            until_head_changes: b.until_head_changes,
        },
        PerriQueueVerb::Hold => QueueOp::Hold {
            repo,
            number,
            reason: reason?,
            until,
        },
        PerriQueueVerb::Unhide => QueueOp::Unhide { repo, number },
        PerriQueueVerb::Unknown => return None,
    })
}

/// The bounds on what the body writes, by the daemon's own validator: the
/// reason, `deferred_to` and the PR. (`until` is judged against the clock when
/// the op is applied.) A reason over its length is `too_long`; anything else
/// out of bounds is `malformed`.
pub fn validate_content(b: &PerriQueueBody<'_>) -> Result<(), ActRefusal> {
    let refusal = |e: QueueOpError| match e {
        QueueOpError::InvalidArgs("reason_too_long") => ActRefusal::TooLong,
        _ => ActRefusal::Malformed,
    };
    validate::pr(b.repo, b.number).map_err(refusal)?;
    if let Some(reason) = b.reason {
        validate::reason(reason).map_err(refusal)?;
    }
    if let Some(to) = b.deferred_to {
        validate::deferred_to(to).map_err(refusal)?;
    }
    Ok(())
}

/// What a refusal of the queue is told to the device as.
pub fn refusal_of(e: QueueOpError) -> ActRefusal {
    match e {
        QueueOpError::InvalidArgs("reason_too_long") => ActRefusal::TooLong,
        QueueOpError::InvalidArgs(_) => ActRefusal::Malformed,
        QueueOpError::NotFound | QueueOpError::HeadUnknown => ActRefusal::NotFound,
        QueueOpError::NoEffectOnChecks => ActRefusal::NoEffectOnChecks,
        // Not written: the same as a queue that is not running.
        QueueOpError::NotSaved | QueueOpError::PerriOff => ActRefusal::PerriOff,
        // The states live on the primary and only it runs this.
        QueueOpError::PrimaryUnreachable | QueueOpError::NotOnThisMac => {
            ActRefusal::HostUnreachable
        }
    }
}

/// The name a device's change is recorded under: one line, nothing a person
/// cannot see, at most 64 scalars.
pub fn actor_label(device_name: &str) -> String {
    use crate::approvals::device::is_hidden_char;
    device_name
        .chars()
        .filter(|c| !c.is_control() && !is_hidden_char(*c))
        .take(64)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPO: &str = "example-org/app";
    // base64url (no padding) of SHA-256, computed outside this crate.
    const EMPTY: &str = "47DEQpj8HBSa-_TImW-5JCeuQeRkm5NMpJWZG3hSuFU";
    const PARKED: &str = "u-fT0uMo4fa_2pIKJoshbR4iv0G9AozfYWK_zSuCYXg";
    const DAVE: &str = "YeoIA_iFNSO3d9QUrOMTDNTT-S3izX_4aVwzfXnC7u4";
    const SCHEMA_REVIEW: &str = "RuVJS0K6Cbqvs-6iWX0NEWZ1KA-OzYJ6cLnZ31WgCLQ";

    fn hold(reason: &str) -> PerriQueueBody<'_> {
        PerriQueueBody {
            op: PerriQueueVerb::Hold,
            repo: REPO,
            number: 102,
            reason: Some(reason),
            deferred_to: None,
            until: None,
            resurface_on_new_head: None,
            until_head_changes: None,
        }
    }

    fn unhide() -> PerriQueueBody<'static> {
        PerriQueueBody {
            op: PerriQueueVerb::Unhide,
            reason: None,
            ..hold("")
        }
    }

    fn defer() -> PerriQueueBody<'static> {
        PerriQueueBody {
            op: PerriQueueVerb::Defer,
            ..hold("waiting on the schema review")
        }
    }

    fn ignore() -> PerriQueueBody<'static> {
        PerriQueueBody {
            op: PerriQueueVerb::Ignore,
            ..hold("not mine")
        }
    }

    // ── the signed bytes, spelled out independently of the builder ───────────

    #[test]
    fn a_hold_is_signed_over_its_seven_lines_with_a_dash_for_no_until_and_default_flags() {
        let want = format!("hold\nexample-org/app\n102\n-\n11\n{PARKED}\n{EMPTY}");
        assert_eq!(perri_queue_body(&hold("parked")).as_deref(), Some(&*want));
    }

    #[test]
    fn a_defer_signs_its_until_its_flags_in_order_and_the_digests_of_reason_and_deferred_to() {
        let b = PerriQueueBody {
            deferred_to: Some("dave"),
            until: Some("2026-12-20"),
            resurface_on_new_head: Some(false),
            ..defer()
        };
        // resurface_on_new_head (0) then until_head_changes (absent: 1).
        let want = format!("defer\nexample-org/app\n102\n2026-12-20\n01\n{SCHEMA_REVIEW}\n{DAVE}");
        assert_eq!(perri_queue_body(&b).as_deref(), Some(&*want));
    }

    #[test]
    fn an_ignore_signs_until_head_changes_as_the_second_flag() {
        let b = PerriQueueBody {
            until_head_changes: Some(false),
            ..ignore()
        };
        let want = format!(
            "ignore\nexample-org/app\n102\n-\n10\n{}\n{EMPTY}",
            "d2mfOnmMjWTD6c70Imh9cP2pzjwrwWjGvMDHtyt2mJg"
        );
        assert_eq!(perri_queue_body(&b).as_deref(), Some(&*want));
    }

    #[test]
    fn an_unhide_signs_the_digest_of_nothing_for_both_texts() {
        let want = format!("unhide\nexample-org/app\n102\n-\n11\n{EMPTY}\n{EMPTY}");
        assert_eq!(perri_queue_body(&unhide()).as_deref(), Some(&*want));
    }

    #[test]
    fn an_absent_flag_and_its_default_are_signed_the_same() {
        let absent = defer();
        let spelled = PerriQueueBody {
            resurface_on_new_head: Some(true),
            until_head_changes: Some(true),
            ..defer()
        };
        assert_eq!(perri_queue_body(&absent), perri_queue_body(&spelled));
    }

    #[test]
    fn a_reason_with_a_line_break_still_signs_as_one_body_of_seven_lines() {
        let body = perri_queue_body(&hold("first\nsecond\r\nthird")).unwrap();
        assert_eq!(body.split('\n').count(), 7, "{body:?}");
        assert!(!body.contains("second"));
    }

    #[test]
    fn a_verb_this_build_does_not_know_has_no_body_and_no_word() {
        let b = PerriQueueBody {
            op: PerriQueueVerb::Unknown,
            ..hold("x")
        };
        assert_eq!(perri_queue_body(&b), None);
        assert_eq!(b.op_word(), None);
        assert!(queue_op(&b).is_none());
    }

    #[test]
    fn the_logged_op_is_one_of_four_closed_words_and_nothing_else() {
        for w in ["defer", "ignore", "hold", "unhide"] {
            assert_eq!(closed_op(w), Some(w));
        }
        for w in ["", "Hold", "hold ", "merge", "example-org/app", "frob"] {
            assert_eq!(closed_op(w), None, "{w:?}");
        }
    }

    // ── the shape checks (before the signature) ──────────────────────────────

    #[test]
    fn a_body_of_every_verb_with_only_the_arguments_it_takes_has_the_shape() {
        let ok = [
            hold("parked"),
            PerriQueueBody {
                until: Some("2026-12-20T10:00:00Z"),
                ..hold("parked")
            },
            defer(),
            PerriQueueBody {
                deferred_to: Some("dave"),
                until: Some("2026-12-20"),
                resurface_on_new_head: Some(false),
                ..defer()
            },
            ignore(),
            PerriQueueBody {
                until: Some("2026-12-20"),
                until_head_changes: Some(false),
                ..ignore()
            },
            unhide(),
        ];
        for (i, b) in ok.iter().enumerate() {
            assert!(shape_ok(b), "case {i}: {b:?}");
        }
    }

    #[test]
    fn a_body_with_an_argument_its_verb_does_not_take_or_without_one_it_needs_has_no_shape() {
        let long_until = "2".repeat(65);
        let bad: Vec<(&str, PerriQueueBody)> = vec![
            (
                "an unknown verb",
                PerriQueueBody {
                    op: PerriQueueVerb::Unknown,
                    ..hold("x")
                },
            ),
            (
                "a repo with no owner",
                PerriQueueBody {
                    repo: "app",
                    ..hold("x")
                },
            ),
            (
                "an empty repo",
                PerriQueueBody {
                    repo: "",
                    ..hold("x")
                },
            ),
            (
                "PR number zero",
                PerriQueueBody {
                    number: 0,
                    ..hold("x")
                },
            ),
            (
                "a hold with no reason",
                PerriQueueBody {
                    reason: None,
                    ..hold("x")
                },
            ),
            (
                "a defer with no reason",
                PerriQueueBody {
                    reason: None,
                    ..defer()
                },
            ),
            (
                "an ignore with no reason",
                PerriQueueBody {
                    reason: None,
                    ..ignore()
                },
            ),
            (
                "an unhide with a reason",
                PerriQueueBody {
                    reason: Some("x"),
                    ..unhide()
                },
            ),
            (
                "an unhide with an until",
                PerriQueueBody {
                    until: Some("2026-12-20"),
                    ..unhide()
                },
            ),
            (
                "an unhide with deferred_to",
                PerriQueueBody {
                    deferred_to: Some("dave"),
                    ..unhide()
                },
            ),
            (
                "a hold with deferred_to",
                PerriQueueBody {
                    deferred_to: Some("dave"),
                    ..hold("x")
                },
            ),
            (
                "an ignore with deferred_to",
                PerriQueueBody {
                    deferred_to: Some("dave"),
                    ..ignore()
                },
            ),
            (
                "a hold with resurface_on_new_head",
                PerriQueueBody {
                    resurface_on_new_head: Some(true),
                    ..hold("x")
                },
            ),
            (
                "an ignore with resurface_on_new_head",
                PerriQueueBody {
                    resurface_on_new_head: Some(false),
                    ..ignore()
                },
            ),
            (
                "a hold with until_head_changes",
                PerriQueueBody {
                    until_head_changes: Some(true),
                    ..hold("x")
                },
            ),
            (
                "a defer with until_head_changes",
                PerriQueueBody {
                    until_head_changes: Some(false),
                    ..defer()
                },
            ),
            (
                "an empty until",
                PerriQueueBody {
                    until: Some(""),
                    ..hold("x")
                },
            ),
            (
                "an until with a line break",
                PerriQueueBody {
                    until: Some("2026-12-20\nhold"),
                    ..hold("x")
                },
            ),
            (
                "an until with a tab",
                PerriQueueBody {
                    until: Some("2026-12-20\t"),
                    ..hold("x")
                },
            ),
            (
                "an until of 65 bytes",
                PerriQueueBody {
                    until: Some(&long_until),
                    ..hold("x")
                },
            ),
        ];
        for (what, b) in &bad {
            assert!(!shape_ok(b), "{what} has a shape: {b:?}");
        }
    }

    #[test]
    fn an_until_of_64_bytes_has_the_shape_and_what_a_reason_says_is_not_judged_there() {
        let at_limit = "2".repeat(64);
        assert!(shape_ok(&PerriQueueBody {
            until: Some(&at_limit),
            ..hold("x")
        }));
        // Content is `validate_content`'s, after the signature: a long reason
        // or one with a line break has a shape.
        assert!(shape_ok(&hold(&"x".repeat(500))));
        assert!(shape_ok(&hold("one\ntwo")));
    }

    // ── the bounds on content (after the signature) ──────────────────────────

    #[test]
    fn a_reason_of_140_characters_is_in_bounds_and_141_is_too_long() {
        assert_eq!(validate_content(&hold(&"é".repeat(140))), Ok(()));
        assert_eq!(
            validate_content(&hold(&"é".repeat(141))),
            Err(ActRefusal::TooLong)
        );
    }

    #[test]
    fn a_reason_that_is_empty_has_a_line_break_or_a_hidden_character_is_malformed() {
        for (what, reason) in [
            ("empty", ""),
            ("blank", "   "),
            ("a line break", "one\ntwo"),
            ("a tab", "one\ttwo"),
            ("a zero-width space", "one\u{200b}two"),
            ("a right-to-left override", "one\u{202e}two"),
        ] {
            assert_eq!(
                validate_content(&hold(reason)),
                Err(ActRefusal::Malformed),
                "{what}"
            );
        }
    }

    #[test]
    fn deferred_to_may_carry_a_leading_at_and_is_bounded_like_a_login() {
        let with = |to| {
            validate_content(&PerriQueueBody {
                deferred_to: Some(to),
                ..defer()
            })
        };
        assert_eq!(with("dave"), Ok(()));
        assert_eq!(with("@dave"), Ok(()));
        let (longest, too_long) = ("a".repeat(39), "a".repeat(40));
        assert_eq!(with(&longest), Ok(()));
        for bad in ["", "@", "da ve", "dave\n", "dave/x", too_long.as_str()] {
            assert_eq!(with(bad), Err(ActRefusal::Malformed), "{bad:?}");
        }
    }

    #[test]
    fn a_pr_that_cannot_be_one_is_malformed() {
        assert_eq!(
            validate_content(&PerriQueueBody {
                repo: "not a repo",
                ..hold("x")
            }),
            Err(ActRefusal::Malformed)
        );
        assert_eq!(
            validate_content(&PerriQueueBody {
                number: 0,
                ..hold("x")
            }),
            Err(ActRefusal::Malformed)
        );
    }

    // ── the op the store is asked for ────────────────────────────────────────

    #[test]
    fn the_store_is_asked_for_the_op_the_body_names_with_its_arguments() {
        assert_eq!(
            queue_op(&PerriQueueBody {
                deferred_to: Some("@dave"),
                until: Some("2026-12-20"),
                resurface_on_new_head: Some(false),
                ..defer()
            }),
            Some(QueueOp::Defer {
                repo: REPO.into(),
                number: 102,
                reason: "waiting on the schema review".into(),
                deferred_to: Some("@dave".into()),
                until: Some("2026-12-20".into()),
                resurface_on_new_head: Some(false),
            })
        );
        assert_eq!(
            queue_op(&PerriQueueBody {
                until_head_changes: Some(false),
                ..ignore()
            }),
            Some(QueueOp::Ignore {
                repo: REPO.into(),
                number: 102,
                reason: "not mine".into(),
                until: None,
                until_head_changes: Some(false),
            })
        );
        assert_eq!(
            queue_op(&hold("parked")),
            Some(QueueOp::Hold {
                repo: REPO.into(),
                number: 102,
                reason: "parked".into(),
                until: None,
            })
        );
        assert_eq!(
            queue_op(&unhide()),
            Some(QueueOp::Unhide {
                repo: REPO.into(),
                number: 102,
            })
        );
    }

    // ── what each refusal of the store is told as ────────────────────────────

    #[test]
    fn each_refusal_of_the_store_is_told_to_the_device_in_its_own_word() {
        let cases = [
            (
                QueueOpError::InvalidArgs("reason_too_long"),
                ActRefusal::TooLong,
            ),
            (
                QueueOpError::InvalidArgs("reason_characters"),
                ActRefusal::Malformed,
            ),
            (
                QueueOpError::InvalidArgs("until_past"),
                ActRefusal::Malformed,
            ),
            (
                QueueOpError::InvalidArgs("until_too_far"),
                ActRefusal::Malformed,
            ),
            (
                QueueOpError::InvalidArgs("deferred_to"),
                ActRefusal::Malformed,
            ),
            (QueueOpError::NotFound, ActRefusal::NotFound),
            (QueueOpError::HeadUnknown, ActRefusal::NotFound),
            (QueueOpError::NoEffectOnChecks, ActRefusal::NoEffectOnChecks),
            (QueueOpError::NotSaved, ActRefusal::PerriOff),
            (QueueOpError::PerriOff, ActRefusal::PerriOff),
            (
                QueueOpError::PrimaryUnreachable,
                ActRefusal::HostUnreachable,
            ),
            (QueueOpError::NotOnThisMac, ActRefusal::HostUnreachable),
        ];
        for (error, told) in cases {
            assert_eq!(refusal_of(error), told, "{error:?}");
        }
    }

    // ── the name a change is recorded under ──────────────────────────────────

    #[test]
    fn the_recorded_name_is_one_visible_line_of_at_most_64_characters() {
        assert_eq!(actor_label("Rivera iPhone"), "Rivera iPhone");
        assert_eq!(
            actor_label("Riv\nera\u{7}\u{200b} iPhone\u{202e}"),
            "Rivera iPhone"
        );
        assert_eq!(actor_label(&"é".repeat(70)), "é".repeat(64));
        assert_eq!(actor_label("\n\t"), "");
    }
}
