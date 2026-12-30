//! What a watch reads of a frame a phone is sent, written from the watch's own
//! reader (`NeedsYou/WatchNeedsYou.swift` in NostromoKit) and not from the
//! daemon's trimming, so a test can say "the watch holds exactly this part of
//! what the phone holds".
//!
//! Included as `#[path = "support/watch_projection.rs"] mod projection;`.

#![allow(dead_code)]

use serde_json::{json, Value};

pub const JOB_KEYS: &[&str] = &["id", "state", "paused_reason", "activity"];

pub const SESSION_KEYS: &[&str] = &[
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

pub const FOCUS_KEYS: &[&str] = &["tag", "display_name", "agent_name", "is_built_in", "label"];

/// `seq` is the live stream's numbering, not the frame's content.
pub const DECISION_KEYS: &[&str] = &[
    "type",
    "host",
    "tag",
    "request_id",
    "prompt",
    "choices",
    "seq",
];

/// `Job 3f9a1c2e` for `20261214T095000Z-3f9a1c2e`: how a waiting item names a job.
pub fn job_name(id: &str) -> String {
    format!("Job {}", id.rsplit('-').next().unwrap_or_default())
}

fn keep_keys(object: &mut Value, keys: &[&str]) {
    if let Some(o) = object.as_object_mut() {
        o.retain(|k, v| keys.contains(&k.as_str()) && !v.is_null());
    }
}

fn each_of(frame: &mut Value, list: &str, f: impl Fn(&mut Value)) {
    if let Some(items) = frame.get_mut(list).and_then(Value::as_array_mut) {
        items.iter_mut().for_each(f);
    }
}

/// The part of a phone's `frame` a watch is sent. `named` holds the `ref`s of
/// the Mother items on the watch's own waiting list: their jobs are listed
/// whatever their state.
pub fn as_the_watch_reads_it(mut frame: Value, named: &[String]) -> Value {
    let kind = frame["type"].as_str().unwrap_or_default().to_string();
    match kind.as_str() {
        "mother_jobs" => {
            if let Some(jobs) = frame["jobs"].as_array_mut() {
                jobs.retain(|j| {
                    j["state"] == "awaiting"
                        || named.contains(&job_name(j["id"].as_str().unwrap_or_default()))
                });
            }
            each_of(&mut frame, "jobs", |j| keep_keys(j, JOB_KEYS));
        }
        "session_list_resp" => {
            if let Some(sessions) = frame["sessions"].as_array_mut() {
                sessions.retain(|s| s["agent_problems"].as_u64().unwrap_or(0) > 0);
            }
            each_of(&mut frame, "sessions", |s| keep_keys(s, SESSION_KEYS));
        }
        "focus_list_resp" | "focus_registry_updated" => {
            each_of(&mut frame, "focuses", |f| keep_keys(f, FOCUS_KEYS));
        }
        "decision_request" => {
            keep_keys(&mut frame, DECISION_KEYS);
            frame["prompt"] = json!("");
            frame["choices"] = json!([]);
        }
        _ => {}
    }
    frame
}

/// A frame with the `null` fields of its listed jobs, sessions and focuses
/// dropped: an optional key that is absent and one that is `null` read the same.
pub fn without_null_fields(mut frame: Value) -> Value {
    for list in ["jobs", "sessions", "focuses"] {
        each_of(&mut frame, list, |o| {
            if let Some(o) = o.as_object_mut() {
                o.retain(|_, v| !v.is_null());
            }
        });
    }
    frame
}
