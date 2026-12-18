//! The fake GitHub of the curated Perri queue, shared by the tests that run the
//! queue source against it (`#[path]` include, like the other `tests/support`
//! files).  The world is the synthetic 13-PR queue of
//! `tests/fixtures/perri_curation/queue_2026_12_15.json`; `mount` serves it
//! from a `wiremock` server.  Copied from `tests/perri_curation_manual.rs`,
//! with a `/user` answer added for a source that runs its own loop.

#![allow(dead_code)]

use std::collections::{HashMap, HashSet};

use serde_json::{json, Value};
use wiremock::matchers::{body_string_contains, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

pub const FIXTURE: &str = include_str!("../fixtures/perri_curation/queue_2026_12_15.json");
pub const REPO: &str = "example-org/app";
pub const LATER: &str = "2026-12-15T12:00:00Z";
/// The GitHub login the fake token belongs to.
pub const ME: &str = "operator";

// ── The world ────────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct World {
    pub prs: Vec<Value>,
    /// What the PrProbe read answers for a PR number: `(state, merged)`.
    pub probes: HashMap<u64, (&'static str, bool)>,
    /// PRs whose `/pulls/{n}` read (the head) fails with an HTTP 500.
    pub pulls_fail: HashSet<u64>,
    /// PRs whose PrActivity (timeline) read fails with an HTTP 500.
    pub activity_fail: HashSet<u64>,
}

impl World {
    pub fn load() -> Self {
        let v: Value = serde_json::from_str(FIXTURE).unwrap();
        World {
            prs: v["prs"].as_array().unwrap().clone(),
            probes: HashMap::new(),
            pulls_fail: HashSet::new(),
            activity_fail: HashSet::new(),
        }
    }

    pub fn pr(&mut self, id: &str) -> &mut Value {
        self.prs
            .iter_mut()
            .find(|p| p["id"] == id)
            .unwrap_or_else(|| panic!("no PR {id}"))
    }

    pub fn id_of(&self, number: u64) -> String {
        self.prs.iter().find(|p| p["number"] == number).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    pub fn touch(&mut self, id: &str) {
        self.pr(id)["updated_at"] = json!(LATER);
    }

    pub fn push_timeline(&mut self, id: &str, node: Value) {
        self.pr(id)["timeline"].as_array_mut().unwrap().push(node);
        self.touch(id);
    }

    /// The PR left every search and GitHub says it is `state`.
    pub fn finish(&mut self, id: &str, state: &'static str, merged: bool) {
        let n = self.pr(id)["number"].as_u64().unwrap();
        self.pr(id)["search"] = json!([]);
        self.pr(id)["state"] = json!("closed");
        self.probes.insert(n, (state, merged));
    }

    pub async fn mount(&self, server: &MockServer) {
        let search = |kind: &str| -> Vec<Value> {
            self.prs
                .iter()
                .filter(|p| p["search"].as_array().unwrap().iter().any(|s| s == kind))
                .map(|p| {
                    json!({
                        "number": p["number"],
                        "title": p["title"],
                        "html_url": format!("https://github.com/{REPO}/pull/{}", p["number"]),
                        "repository_url": format!("https://api.github.com/repos/{REPO}"),
                        "user": { "login": p["author"] },
                        "draft": false,
                        "updated_at": p["updated_at"],
                    })
                })
                .collect()
        };
        for (q, kind) in [
            (
                "is:open is:pr review-requested:@me org:Carefeed archived:false",
                "requested",
            ),
            (
                "is:open is:pr review:required org:Carefeed archived:false",
                "needs",
            ),
            (
                "is:open is:pr reviewed-by:@me org:Carefeed archived:false",
                "reviewed",
            ),
        ] {
            Mock::given(method("GET"))
                .and(path("/search/issues"))
                .and(query_param("q", q))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(json!({"items": search(kind)})),
                )
                .mount(server)
                .await;
        }

        for p in &self.prs {
            let n = p["number"].as_u64().unwrap();
            let head = p["head"].as_str().unwrap();
            let pulls = if self.pulls_fail.contains(&n) {
                ResponseTemplate::new(500)
            } else {
                ResponseTemplate::new(200).set_body_json(json!({
                    "head": {"sha": head, "ref": p["head_ref"]},
                    "state": p.get("state").and_then(|s| s.as_str()).unwrap_or("open"),
                    "merged_at": null,
                }))
            };
            Mock::given(method("GET"))
                .and(path(format!("/repos/{REPO}/pulls/{n}")))
                .respond_with(pulls)
                .mount(server)
                .await;
            let reviews: Vec<Value> = p["reviews"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| {
                    json!({"state": r["state"], "submitted_at": r["at"],
                           "user": {"login": r["author"]}})
                })
                .collect();
            Mock::given(method("GET"))
                .and(path(format!("/repos/{REPO}/pulls/{n}/reviews")))
                .respond_with(ResponseTemplate::new(200).set_body_json(reviews))
                .mount(server)
                .await;
            let conclusion = match p["ci"].as_str().unwrap() {
                "failure" => json!("failure"),
                "pending" => Value::Null,
                _ => json!("success"),
            };
            let status = if p["ci"] == "pending" {
                "in_progress"
            } else {
                "completed"
            };
            let runs = if p["ci"] == "unknown" {
                json!([])
            } else {
                json!([{
                    "name": "build", "status": status, "conclusion": conclusion,
                    "id": 1, "app": {"slug": "github-actions"}, "output": {}
                }])
            };
            Mock::given(method("GET"))
                .and(path(format!("/repos/{REPO}/commits/{head}/check-runs")))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "check_runs": runs
                })))
                .mount(server)
                .await;
            let activity = if self.activity_fail.contains(&n) {
                ResponseTemplate::new(500)
            } else {
                ResponseTemplate::new(200).set_body_json(self.activity(p))
            };
            Mock::given(method("POST"))
                .and(path("/graphql"))
                .and(body_string_contains("PrActivity"))
                .and(body_string_contains(format!("\"number\":{n}")))
                .respond_with(activity)
                .mount(server)
                .await;
        }

        for (n, (state, merged)) in &self.probes {
            Mock::given(method("POST"))
                .and(path("/graphql"))
                .and(body_string_contains("PrProbe"))
                .and(body_string_contains(format!("\"number\":{n}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "data": {"repository": {"pullRequest": {
                        "number": n,
                        "title": "gone",
                        "url": format!("https://github.com/{REPO}/pull/{n}"),
                        "isDraft": false,
                        "state": state,
                        "merged": merged,
                        "updatedAt": LATER,
                        "headRefOid": "sha-gone",
                        "headRefName": "gone",
                        "author": {"login": "carol", "__typename": "User"},
                    }}}
                })))
                .mount(server)
                .await;
        }
    }

    pub fn activity(&self, p: &Value) -> Value {
        let bot = p["author_type"] == "Bot";
        let login = if bot {
            "dependabot"
        } else {
            p["author"].as_str().unwrap()
        };
        let reviews: Vec<Value> = p["reviews"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                json!({
                    "state": r["state"], "submittedAt": r["at"],
                    "author": {"login": r["author"], "__typename": "User"},
                    "commit": {"oid": r["commit"]},
                })
            })
            .collect();
        let mut pr = json!({
            "headRefOid": p["head"],
            "headRefName": p["head_ref"],
            "isDraft": false,
            "state": "OPEN",
            "merged": false,
            "author": {"login": login, "__typename": p["author_type"]},
            "reviews": {"nodes": reviews},
            "timelineItems": {"nodes": p["timeline"]},
        });
        if let Some(commits) = p["commits"].as_array() {
            let nodes: Vec<Value> = commits
                .iter()
                .map(|c| {
                    let user = if c["login"].is_null() {
                        Value::Null
                    } else {
                        json!({"login": c["login"]})
                    };
                    json!({"commit": {
                        "oid": "c",
                        "signature": {"isValid": true, "wasSignedByGitHub": c["signed_by_github"]},
                        "authors": {"totalCount": 1, "nodes": [{
                            "user": user,
                            "name": c.get("name").cloned().unwrap_or(Value::Null),
                            "email": c.get("email").cloned().unwrap_or(Value::Null),
                        }]},
                    }})
                })
                .collect();
            pr["commits"] = json!({"totalCount": commits.len(), "nodes": nodes});
        }
        json!({"data": {"repository": {"pullRequest": pr}}})
    }
}

/// What a source that runs its own loop asks first: whose queue this is.
pub async fn mount_user(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/user"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "login": ME })))
        .mount(server)
        .await;
}
