//! The github-relay as a Jonesy source.
//!
//! [`RelaySource`] turns each [`RelayEvent`] the subscriber parses into one
//! Jonesy event, in Jonesy's GitHub vocabulary (`jonesy_github`): the kind,
//! the subject (the pull request, or the commit for a CI result), the relay's
//! fields as facts, and the PR title as untrusted content. A merge or a close
//! is staged, so a claim hears it once however often it is reported.
//!
//! The event's id is the relay's `event_id`, which is per webhook delivery
//! (`<X-GitHub-Delivery>-<discriminator>`): GitHub keeps it on a retry or a
//! redelivery, so the hub drops a repeat of one webhook. Two different
//! webhooks about one fact (a check re-run that fails again) have different
//! ids and are not deduped here. An id starting with `-` (the relay had no
//! delivery header) is no id. Staged outcomes (merged, closed) carry none: the
//! relay sends no closing time, so no id could match the poll's, the stage
//! already tells each claim an outcome once, and an id would make a later
//! claim on the PR miss the report.
//!
//! The daemon's event plane (the notice engine's hub) is the relay's one
//! consumer. Everything else that wants GitHub activity observes the plane:
//! [`relay_event_of`] gives an observer back the relay event it would have
//! received from the relay directly, field for field.

use chrono::{DateTime, Utc};
use jonesy_core::{Content, Event, Facts, Signal, Source, Trust};
use jonesy_github::fact;

use super::relay_client::{plausible_branch, RelayEvent};

/// The relay's own name for the event (`pr.merged`), kept as a fact so an
/// observer gets back exactly what the relay sent.
const RELAY_TYPE: &str = "relay_type";
const EVENT_ID: &str = "event_id";
/// The branch a pull request targets (the relay's `base_ref`), a local key like
/// [`RELAY_TYPE`]. Cleaned by [`plausible_branch`] before it enters the plane
/// and again on the way out, so only a bounded, whitespace-free name is ever a
/// fact. The plane itself neither logs nor persists event facts; a claim that
/// covers the PR's subject may hold the event's facts as a pending item (so
/// the name can sit in a focus's notice state or its `<facts>` block), and
/// that is the cleaned value.
const BASE_REF: &str = "relay_base_ref";
/// RFC 3339, to the precision the relay sent.
const DELIVERED_AT: &str = "delivered_at";

/// Every subject this source reports starts with this.
pub const SUBJECT_PREFIX: &str = "github://";

/// The Jonesy kind for a relay event type. A type this build does not know is
/// `github.<type>`: reported, observed, never routed to a focus.
fn kind_of(ev: &RelayEvent) -> String {
    match ev.event_type.as_str() {
        "pr.opened" => jonesy_github::PULL_OPENED,
        "pr.reopened" => jonesy_github::PULL_REOPENED,
        "pr.synchronize" => jonesy_github::PULL_SYNCHRONIZED,
        "pr.merged" => jonesy_github::PULL_MERGED,
        // A close that merged is a merge.
        "pr.closed" if ev.merged == Some(true) => jonesy_github::PULL_MERGED,
        "pr.closed" => jonesy_github::PULL_CLOSED,
        "pr.review_requested" => jonesy_github::REVIEW_REQUESTED,
        "pr.review_request_removed" => jonesy_github::REVIEW_REQUEST_REMOVED,
        "pr.review_submitted" => jonesy_github::REVIEW_SUBMITTED,
        "ci.completed" => jonesy_github::CI_COMPLETED,
        other => return format!("github.{other}"),
    }
    .to_owned()
}

/// What the event is about: the pull request when it names one, else the
/// commit, else the repository; `github://` alone when the relay named no
/// usable repository.
fn subject_of(ev: &RelayEvent) -> String {
    let Some((owner, name)) = ev.repo.as_deref().and_then(jonesy_github::split_repo) else {
        return SUBJECT_PREFIX.to_owned();
    };
    match (ev.number, ev.head_sha.as_deref()) {
        (Some(number), _) => jonesy_github::pull_subject(owner, name, number),
        (None, Some(sha)) if !sha.is_empty() => jonesy_github::commit_subject(owner, name, sha),
        _ => jonesy_github::repo_subject(owner, name),
    }
}

/// The Jonesy event for one relay event.
pub fn event_of(ev: &RelayEvent, now: i64) -> Event {
    let kind = kind_of(ev);
    let mut facts = Facts::new();
    let mut text = |key: &str, value: &Option<String>| {
        if let Some(v) = value {
            facts.insert(key.to_owned(), v.as_str().into());
        }
    };
    text(EVENT_ID, &ev.event_id);
    text(fact::REPO, &ev.repo);
    text(fact::HEAD_SHA, &ev.head_sha);
    text(fact::REVIEWER, &ev.reviewer);
    text(fact::REVIEW_STATE, &ev.review_state);
    text(fact::STATE, &ev.state);
    text(fact::AUTHOR, &ev.author);
    text(fact::CI_STATE, &ev.ci_state);
    text(fact::URL, &ev.url);
    text(fact::CHECK, &ev.name);
    text(DELIVERED_AT, &ev.delivered_at.map(|t| t.to_rfc3339()));
    text(BASE_REF, &plausible_branch(ev.base_ref.clone()));
    facts.insert(RELAY_TYPE.to_owned(), ev.event_type.as_str().into());
    if let Some(number) = ev.number {
        facts.insert(fact::NUMBER.to_owned(), number.into());
    }
    for (key, value) in [
        (fact::MERGED, ev.merged),
        (fact::DRAFT, ev.draft),
        (fact::IS_BOT, ev.is_bot),
    ] {
        if let Some(v) = value {
            facts.insert(key.to_owned(), v.into());
        }
    }
    let stage = match kind.as_str() {
        jonesy_github::PULL_MERGED => Some(jonesy_github::STAGE_MERGED),
        jonesy_github::PULL_CLOSED => Some(jonesy_github::STAGE_CLOSED),
        _ => None,
    };
    // The relay's id is per webhook delivery. A staged outcome carries none.
    let id = stage
        .is_none()
        .then(|| ev.event_id.clone())
        .flatten()
        .filter(|id| !id.is_empty() && !id.starts_with('-'));
    Event {
        id,
        source: jonesy_github::SOURCE.to_owned(),
        waking: kind == jonesy_github::PULL_MERGED,
        kind,
        subject: subject_of(ev),
        time_ms: ev.delivered_at.map(|t| t.timestamp_millis()).unwrap_or(now),
        facts,
        // A PR title is whatever its author typed.
        content: ev.title.as_ref().map(|title| Content {
            trust: Trust::Untrusted,
            author: ev.author.clone(),
            text: title.clone(),
        }),
        stage,
        append: false,
    }
}

/// The relay event an event from [`RelaySource`] was made from; `None` for an
/// event some other source reported.
pub fn relay_event_of(event: &Event) -> Option<RelayEvent> {
    if event.source != jonesy_github::SOURCE {
        return None;
    }
    let text = |key: &str| {
        event
            .facts
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::to_owned)
    };
    let flag = |key: &str| event.facts.get(key).and_then(|v| v.as_bool());
    Some(RelayEvent {
        event_type: text(RELAY_TYPE)?,
        event_id: text(EVENT_ID),
        delivered_at: text(DELIVERED_AT)
            .and_then(|s| DateTime::parse_from_rfc3339(&s).ok())
            .map(|t| t.with_timezone(&Utc)),
        repo: text(fact::REPO),
        number: event.facts.get(fact::NUMBER).and_then(|v| v.as_u64()),
        head_sha: text(fact::HEAD_SHA),
        reviewer: text(fact::REVIEWER),
        review_state: text(fact::REVIEW_STATE),
        state: text(fact::STATE),
        merged: flag(fact::MERGED),
        draft: flag(fact::DRAFT),
        author: text(fact::AUTHOR),
        is_bot: flag(fact::IS_BOT),
        ci_state: text(fact::CI_STATE),
        title: event.content.as_ref().map(|c| c.text.clone()),
        url: text(fact::URL),
        name: text(fact::CHECK),
        base_ref: plausible_branch(text(BASE_REF)),
    })
}

/// The relay as a source: one event per relay event.
#[derive(Debug, Clone, Copy, Default)]
pub struct RelaySource;

impl Source for RelaySource {
    type Input<'a> = &'a RelayEvent;

    fn id(&self) -> &str {
        jonesy_github::SOURCE
    }

    fn ingest(&mut self, ev: &RelayEvent, now: i64) -> Vec<Signal> {
        vec![Signal::Event(event_of(ev, now))]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn full(event_type: &str) -> RelayEvent {
        RelayEvent {
            event_type: event_type.to_owned(),
            event_id: Some("evt-1".into()),
            delivered_at: Some(Utc.timestamp_opt(1_800_000_000, 123_456_000).unwrap()),
            repo: Some("Acme/App".into()),
            number: Some(7),
            head_sha: Some("ABC123".into()),
            reviewer: Some("rev".into()),
            review_state: Some("approved".into()),
            state: Some("open".into()),
            merged: Some(false),
            draft: Some(true),
            author: Some("someone".into()),
            is_bot: Some(false),
            ci_state: Some("failure".into()),
            title: Some("Fix <the> \"export\"".into()),
            url: Some("https://github.com/Acme/App/pull/7".into()),
            name: Some("build".into()),
            base_ref: Some("release/1.x".into()),
        }
    }

    fn same(a: &RelayEvent, b: &RelayEvent) -> bool {
        format!("{a:?}") == format!("{b:?}")
    }

    #[test]
    fn an_observer_gets_back_exactly_the_relay_event_whatever_its_type_or_missing_fields() {
        let types = [
            "pr.opened",
            "pr.reopened",
            "pr.synchronize",
            "pr.merged",
            "pr.closed",
            "pr.review_requested",
            "pr.review_request_removed",
            "pr.review_submitted",
            "ci.completed",
            "pr.something_new",
        ];
        for ty in types {
            let ev = full(ty);
            let back = relay_event_of(&event_of(&ev, 5)).expect("a relay event");
            assert!(same(&ev, &back), "{ty}: {ev:?} != {back:?}");
        }
        let bare = RelayEvent {
            event_type: "ci.completed".into(),
            ..RelayEvent::default()
        };
        let back = relay_event_of(&event_of(&bare, 5)).expect("a relay event");
        assert!(same(&bare, &back), "{bare:?} != {back:?}");
    }

    #[test]
    fn the_base_branch_is_a_fact_only_when_it_is_a_plausible_branch_name() {
        for bad in ["", "has space", "new\nline", &"x".repeat(256)] {
            let ev = RelayEvent {
                base_ref: Some(bad.to_owned()),
                ..full("pr.merged")
            };
            let event = event_of(&ev, 5);
            assert!(!event.facts.contains_key(BASE_REF), "{bad:?} is kept");
            assert_eq!(relay_event_of(&event).unwrap().base_ref, None);
        }
        // A fact some other writer put there is cleaned on the way out too.
        let mut event = event_of(&full("pr.merged"), 5);
        event.facts.insert(BASE_REF.to_owned(), "a b".into());
        assert_eq!(relay_event_of(&event).unwrap().base_ref, None);
        assert_eq!(
            relay_event_of(&event_of(&full("pr.merged"), 5))
                .unwrap()
                .base_ref
                .as_deref(),
            Some("release/1.x")
        );
    }

    #[test]
    fn an_event_from_another_source_is_not_a_relay_event() {
        let mut event = event_of(&full("pr.merged"), 5);
        event.source = "mother".into();
        assert!(relay_event_of(&event).is_none());
        let mut event = event_of(&full("pr.merged"), 5);
        event.facts.remove(RELAY_TYPE);
        assert!(relay_event_of(&event).is_none());
    }

    #[test]
    fn a_pr_event_is_about_the_pr_and_a_ci_result_about_its_commit() {
        assert_eq!(
            event_of(&full("pr.opened"), 5).subject,
            "github://acme/app/pull/7"
        );
        let ci = RelayEvent {
            number: None,
            ..full("ci.completed")
        };
        assert_eq!(event_of(&ci, 5).subject, "github://acme/app/commit/abc123");
        let repo_only = RelayEvent {
            number: None,
            head_sha: None,
            ..full("ci.completed")
        };
        assert_eq!(event_of(&repo_only, 5).subject, "github://acme/app");
        for bad in [None, Some("no-slash".to_owned()), Some("a/b c".to_owned())] {
            let ev = RelayEvent {
                repo: bad,
                ..full("pr.opened")
            };
            assert_eq!(event_of(&ev, 5).subject, SUBJECT_PREFIX);
        }
    }

    #[test]
    fn a_merge_is_waking_and_final_a_close_is_quiet_and_the_rest_are_neither() {
        let merged = event_of(&full("pr.merged"), 5);
        assert_eq!(merged.kind, jonesy_github::PULL_MERGED);
        assert!(merged.waking);
        assert_eq!(merged.stage, Some(jonesy_github::STAGE_MERGED));

        let closed_merged = event_of(
            &RelayEvent {
                merged: Some(true),
                ..full("pr.closed")
            },
            5,
        );
        assert_eq!(closed_merged.kind, jonesy_github::PULL_MERGED);

        let closed = event_of(&full("pr.closed"), 5);
        assert_eq!(closed.kind, jonesy_github::PULL_CLOSED);
        assert!(!closed.waking);
        assert_eq!(closed.stage, Some(jonesy_github::STAGE_CLOSED));

        for ty in ["pr.opened", "pr.review_submitted", "ci.completed", "pr.x"] {
            let e = event_of(&full(ty), 5);
            assert!(!e.waking && e.stage.is_none(), "{ty}");
        }
        assert_eq!(event_of(&full("pr.x"), 5).kind, "github.pr.x");
    }

    #[test]
    fn a_non_staged_event_carries_the_relays_delivery_id() {
        for ty in [
            "pr.opened",
            "pr.reopened",
            "pr.synchronize",
            "pr.review_requested",
            "pr.review_request_removed",
            "pr.review_submitted",
            "ci.completed",
            "pr.something_new",
        ] {
            let e = event_of(&full(ty), 5);
            assert_eq!(e.id.as_deref(), Some("evt-1"), "{ty}");
            assert_eq!(
                e.facts.get(EVENT_ID).and_then(|v| v.as_str()),
                Some("evt-1")
            );
        }
    }

    #[test]
    fn a_merge_or_close_carries_no_id() {
        for merged in [None, Some(false), Some(true)] {
            for ty in ["pr.merged", "pr.closed"] {
                let ev = RelayEvent { merged, ..full(ty) };
                assert_eq!(event_of(&ev, 5).id, None, "{ty} {merged:?}");
            }
        }
    }

    #[test]
    fn a_missing_empty_or_dash_led_event_id_is_no_id() {
        for bad in [None, Some(""), Some("-rev-sub")] {
            let ev = RelayEvent {
                event_id: bad.map(str::to_owned),
                ..full("pr.review_submitted")
            };
            assert_eq!(event_of(&ev, 5).id, None, "{bad:?}");
        }
    }

    #[test]
    fn the_title_is_untrusted_content_and_never_a_fact() {
        let e = event_of(&full("pr.opened"), 5);
        let content = e.content.expect("the title");
        assert_eq!(content.trust, Trust::Untrusted);
        assert_eq!(content.author.as_deref(), Some("someone"));
        assert_eq!(content.text, "Fix <the> \"export\"");
        assert!(!e.facts.values().any(|v| v.as_str() == Some(&content.text)));
    }

    #[test]
    fn the_time_is_the_relays_and_the_receipt_time_only_when_it_gave_none() {
        assert_eq!(event_of(&full("pr.opened"), 5).time_ms, 1_800_000_000_123);
        let untimed = RelayEvent {
            delivered_at: None,
            ..full("pr.opened")
        };
        assert_eq!(event_of(&untimed, 5).time_ms, 5);
    }
}
