//! What an Apple Watch is sent of a snapshot (`docs/device-watch.md`): only what
//! it reads (NostromoKit's `WatchSnapshotContent` and `WatchNeedsYou`), small
//! enough for the phone to hand it over WatchConnectivity. Keys are only ever
//! removed (or a string cut or emptied), so every frame keeps its shape.
//!
//! First: jobs that wait or that a waiting item names (and why, nothing else),
//! sessions with a problem, the focuses' names and labels, decisions without
//! their words, no approval count of zero. If that is still too big, `push_waiting` lists as many items as
//! fit, under its true `badge`, and the watch says there are more on the iPhone;
//! only the jobs and focuses those items need stay, one session per frame and one
//! approval count per host.

use std::collections::HashSet;

use base64::Engine;
use serde_json::{json, Value};

use crate::push::items::job_ref;

/// The most bytes of the phone's reply to the watch, under `WatchRelay
/// .maxLinkPayload` (60 KiB).
const LINK_BUDGET: usize = 56 * 1024;
/// The reply's bytes around the base64 body (`status`, `headers`).
const LINK_ENVELOPE: usize = 128;
/// The longest focus label or name (the watch draws 60 characters of a label).
const MAX_NAME_CHARS: usize = 120;
/// The longest of a job's `paused_reason` and `activity` (a fixed vocabulary).
const MAX_WORD_CHARS: usize = 64;

const JOB_KEYS: &[&str] = &["id", "state", "paused_reason", "activity"];
const SESSION_KEYS: &[&str] = &[
    "tag",
    "agent_name",
    "view_name",
    "alive",
    "remote_control",
    "state",
    "agent_turns",
    "agent_messages",
    "agent_problems",
    "activity_epoch",
];
const FOCUS_KEYS: &[&str] = &["tag", "display_name", "agent_name", "is_built_in", "label"];
const DECISION_KEYS: &[&str] = &[
    "type",
    "host",
    "tag",
    "request_id",
    "prompt",
    "choices",
    "seq",
];

/// The snapshot's answer `body` cut to what the watch reads and can be handed.
pub(super) fn watch_sized(mut body: Value) -> Value {
    let Some(mut frames) = body
        .get_mut("frames")
        .and_then(Value::as_array_mut)
        .map(std::mem::take)
    else {
        return body;
    };
    let items = waiting_items(&frames);
    let named: HashSet<String> = items.iter().filter_map(mother_ref).collect();
    // A count of zero holds nothing, and the primary keeps one per tag.
    frames.retain(|f| kind_of(f) != "approval_pending" || f["count"].as_u64().unwrap_or(0) > 0);
    frames.iter_mut().for_each(|f| slim(f, &named));
    body["frames"] = Value::Array(frames.clone());
    if link_bytes(&body) <= LINK_BUDGET {
        return body;
    }
    // As many items as fit, best first; every host with one keeps one.
    let (order, hosts) = ranked(&items);
    let (mut fits, mut most) = (hosts, order.len());
    while fits < most {
        let mid = fits + (most - fits).div_ceil(2);
        body["frames"] = Value::Array(cut(&frames, &items, &order[..mid]));
        if link_bytes(&body) <= LINK_BUDGET {
            fits = mid;
        } else {
            most = mid - 1;
        }
    }
    body["frames"] = Value::Array(cut(&frames, &items, &order[..fits]));
    body
}

/// The length of the reply the phone builds around `body`: base64 in JSON, where
/// Foundation's encoder writes each `/` as `\/`.
fn link_bytes(body: &Value) -> usize {
    let bytes = serde_json::to_vec(body).unwrap_or_default();
    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    b64.len() + b64.matches('/').count() + LINK_ENVELOPE
}

fn kind_of(frame: &Value) -> &str {
    frame["type"].as_str().unwrap_or_default()
}

fn list_mut<'a>(frame: &'a mut Value, key: &str) -> Option<&'a mut Vec<Value>> {
    frame.get_mut(key).and_then(Value::as_array_mut)
}

fn waiting_items(frames: &[Value]) -> Vec<Value> {
    frames
        .iter()
        .find(|f| kind_of(f) == "push_waiting")
        .and_then(|f| f["items"].as_array().cloned())
        .unwrap_or_default()
}

/// The `Job 3f9a1c2e` a Mother item names.
fn mother_ref(item: &Value) -> Option<String> {
    (item["kind"] == "mother").then(|| item["ref"].as_str().map(str::to_owned))?
}

fn is_named(job: &Value, named: &HashSet<String>) -> bool {
    job["id"]
        .as_str()
        .and_then(job_ref)
        .is_some_and(|r| named.contains(&format!("Job {r}")))
}

/// Keep only `keys` of `object`, and none that is `null`.
fn keep_keys(object: &mut Value, keys: &[&str]) {
    if let Some(o) = object.as_object_mut() {
        o.retain(|k, v| keys.contains(&k.as_str()) && !v.is_null());
    }
}

fn bound(object: &mut Value, keys: &[&str], max: usize) {
    for key in keys {
        if let Some(Value::String(s)) = object.get_mut(*key) {
            if let Some((end, _)) = s.char_indices().nth(max) {
                s.truncate(end);
            }
        }
    }
}

/// Drop what the watch never reads of `frame`. A list keeps its frame when empty.
fn slim(frame: &mut Value, named: &HashSet<String>) {
    match kind_of(frame) {
        "mother_jobs" => {
            if let Some(jobs) = list_mut(frame, "jobs") {
                jobs.retain(|j| j["state"] == "awaiting" || is_named(j, named));
                for job in jobs {
                    keep_keys(job, JOB_KEYS);
                    bound(job, &["paused_reason", "activity"], MAX_WORD_CHARS);
                }
            }
        }
        "session_list_resp" => {
            if let Some(sessions) = list_mut(frame, "sessions") {
                sessions.retain(|s| s["agent_problems"].as_u64().unwrap_or(0) > 0);
                for session in sessions {
                    keep_keys(session, SESSION_KEYS);
                    bound(session, &["agent_name", "view_name"], MAX_NAME_CHARS);
                }
            }
        }
        "focus_list_resp" | "focus_registry_updated" => {
            for focus in list_mut(frame, "focuses").into_iter().flatten() {
                keep_keys(focus, FOCUS_KEYS);
                bound(
                    focus,
                    &["display_name", "agent_name", "label"],
                    MAX_NAME_CHARS,
                );
            }
        }
        "decision_request" => {
            keep_keys(frame, DECISION_KEYS);
            frame["prompt"] = json!("");
            frame["choices"] = json!([]);
        }
        _ => {}
    }
}

/// The items' indices, best first, and how many of them stand for a host: one
/// per host (its best), then the rest; approvals before others, then oldest.
fn ranked(items: &[Value]) -> (Vec<usize>, usize) {
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by_cached_key(|&i| {
        let item = &items[i];
        let since = item["since"]
            .as_str()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok());
        (item["kind"] != "approval", since.is_none(), since)
    });
    let mut seen = HashSet::new();
    let (mut first, rest): (Vec<usize>, Vec<usize>) = order
        .into_iter()
        .partition(|&i| seen.insert(items[i]["host"].as_str().unwrap_or_default()));
    let hosts = first.len();
    first.extend(rest);
    (first, hosts)
}

/// `frames` with only the items at `kept` listed, and only what their rows and
/// the list's colour need. `badge` stays the true total.
fn cut(frames: &[Value], items: &[Value], kept: &[usize]) -> Vec<Value> {
    let kept: HashSet<usize> = kept.iter().copied().collect();
    let listed: Vec<&Value> = (0..items.len())
        .filter(|i| kept.contains(i))
        .map(|i| &items[i])
        .collect();
    let named: HashSet<String> = listed.iter().filter_map(|i| mother_ref(i)).collect();
    // The focuses a row is labelled from: by the item's tag, or its decision's.
    let requests: HashSet<&str> = listed
        .iter()
        .filter_map(|i| i["request_id"].as_str())
        .collect();
    let tags: HashSet<&str> = listed
        .iter()
        .filter_map(|i| i["tag"].as_str())
        .chain(
            frames
                .iter()
                .filter(|f| {
                    kind_of(f) == "decision_request"
                        && f["request_id"]
                            .as_str()
                            .is_some_and(|r| requests.contains(r))
                })
                .filter_map(|f| f["tag"].as_str()),
        )
        .collect();
    let mut out = frames.to_vec();
    for frame in &mut out {
        match kind_of(frame) {
            "push_waiting" => frame["items"] = listed.iter().copied().cloned().collect(),
            "mother_jobs" => {
                if let Some(jobs) = list_mut(frame, "jobs") {
                    jobs.retain(|j| is_named(j, &named));
                }
            }
            "focus_list_resp" | "focus_registry_updated" => {
                if let Some(focuses) = list_mut(frame, "focuses") {
                    focuses.retain(|f| f["tag"].as_str().is_some_and(|t| tags.contains(t)));
                }
            }
            // One is enough to turn the host red.
            "session_list_resp" => {
                if let Some(sessions) = list_mut(frame, "sessions") {
                    sessions.truncate(1);
                }
            }
            _ => {}
        }
    }
    // One is enough to say a host holds an approval.
    let mut holding = HashSet::new();
    out.retain(|f| {
        kind_of(f) != "approval_pending"
            || holding.insert(f["host"].as_str().unwrap_or_default().to_owned())
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::protocol::ServerMsg;

    /// A satellite's decision cannot reach a snapshot from outside the daemon
    /// (the primary retains none), so its trimming is pinned here.
    #[test]
    fn a_decision_keeps_its_ids_and_none_of_its_words_and_still_decodes() {
        let body = json!({"frames": [{
            "type": "decision_request", "host": "kobe", "tag": "cody-1", "request_id": "req-1",
            "prompt": "Which database?", "detail": "the long version",
            "choices": [{"id": "a", "label": "Postgres"}],
        }]});
        let frame = watch_sized(body)["frames"][0].clone();
        assert_eq!(
            frame,
            json!({"type": "decision_request", "host": "kobe", "tag": "cody-1",
                   "request_id": "req-1", "prompt": "", "choices": []})
        );
        serde_json::from_value::<ServerMsg>(frame).expect("still a ServerMsg");
    }

    /// The label of a waiting decision is found through the decision's tag, so
    /// that focus is kept when the rest are cut.
    #[test]
    fn a_cut_snapshot_keeps_the_focus_a_listed_decision_is_labelled_from() {
        let items = vec![json!({"kind": "decision", "host": "kobe", "request_id": "req-1"})];
        let frames = vec![
            json!({"type": "decision_request", "host": "kobe", "tag": "cody-2",
                   "request_id": "req-1"}),
            json!({"type": "focus_registry_updated", "host": "kobe",
                   "focuses": [{"tag": "cody-1"}, {"tag": "cody-2"}]}),
        ];
        let out = cut(&frames, &items, &[0]);
        assert_eq!(out[1]["focuses"], json!([{"tag": "cody-2"}]));
    }

    #[test]
    fn a_count_of_zero_approvals_is_not_sent() {
        let body = json!({"frames": [
            {"type": "approval_pending", "host": "kobe", "tag": "cody-1", "count": 0},
            {"type": "approval_pending", "host": "kobe", "tag": "cody-2", "count": 2},
        ]});
        assert_eq!(
            watch_sized(body)["frames"],
            json!([{"type": "approval_pending", "host": "kobe", "tag": "cody-2", "count": 2}])
        );
    }

    /// What turns a host red survives the cut, once.
    #[test]
    fn a_cut_snapshot_keeps_one_problem_session_and_one_approval_count_per_host() {
        let approval = |host: &str, tag: &str| {
            json!({"type": "approval_pending", "host": host, "tag": tag, "count": 1})
        };
        let frames = vec![
            json!({"type": "session_list_resp",
                   "sessions": [{"tag": "cody-1"}, {"tag": "cody-2"}]}),
            approval("kobe", "cody-1"),
            approval("kobe", "cody-2"),
            approval("osaka", "cody-3"),
        ];
        assert_eq!(
            cut(&frames, &[], &[]),
            vec![
                json!({"type": "session_list_resp", "sessions": [{"tag": "cody-1"}]}),
                approval("kobe", "cody-1"),
                approval("osaka", "cody-3"),
            ]
        );
    }
}
