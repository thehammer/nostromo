//! What a paired iPhone or iPad is told about a Mac's open PRs, as pure
//! functions: the projection (`changes_device::project`), the frame's wire
//! shape, who may receive it, and what a work host may publish of it.
//!
//! The rows in `tests/fixtures/authored_prs/changes-*.json` are shared with the
//! Kit (`ChangesDevicePresentationTests.swift`), which checks that a projected
//! row reads the same on a phone as the full row does on the Mac. The test
//! here keeps the two files equal to what the daemon's types really produce;
//! `UPDATE_CHANGES_FIXTURES=1` rewrites them.

use chrono::{DateTime, Utc};
use nostromo::data::authored_prs::budget::{LOOKS_PER_HOUR, LOOK_SEARCH_GAP};
use nostromo::data::authored_prs::exclude::ExcludedOrgs;
use nostromo::data::authored_prs::links::AckBy;
use nostromo::data::authored_prs::snapshot::*;
use nostromo::ipc::changes_device::{
    project, ChangesGate, ChangesPoll, ChangesPollState, ChangesRow, ChangesToken, Projection,
    ProjectionRules,
};
use nostromo::ipc::devices::{DeviceKind, SatelliteAdmin};
use nostromo::ipc::peer::{
    is_uplink_metadata_shape, kind_allows, may_receive, outbound, redact_for_uplink_metadata,
    PeerTrust, SensitiveTags,
};
use nostromo::ipc::protocol::{ClientMsg, ServerMsg, FEATURE_CHANGES_DEVICE};
use serde_json::{json, Value};

const KEY: [u8; 32] = [7u8; 32];

fn at(s: &str) -> DateTime<Utc> {
    s.parse().unwrap()
}

/// A plain open PR with nothing optional set.
fn pr(repo: &str, number: u64) -> AuthoredPr {
    AuthoredPr {
        repo: repo.into(),
        number,
        url: format!("https://github.com/{repo}/pull/{number}"),
        title: format!("Change number {number}"),
        draft: false,
        updated_at: at("2026-11-14T11:00:00Z"),
        group: Group::Waiting,
        lifecycle: Lifecycle::Open,
        ended_at: None,
        base_ref: None,
        details_unavailable: false,
        checks: Checks::none(),
        review: Review::none(),
        new_comments: 0,
        unresolved_threads: 0,
        threads_truncated: false,
        acknowledged: None,
        owner: Owner::unknown(),
        told: None,
        pill: false,
        head_sha_short: None,
        perri: None,
        merge_via: None,
        queue: None,
        conflicts: false,
        conflicts_checked_at: None,
        attention_key: String::new(),
        base_name: String::new(),
        ready: None,
    }
}

fn owned_by(kind: OwnerKind, tag: &str, name: &str, via: Via) -> Owner {
    Owner {
        kind,
        tag: Some(tag.into()),
        name: Some(name.into()),
        job_id: None,
        via: Some(via),
        candidates: Vec::new(),
    }
}

fn candidate(tag: &str, name: &str, via: Via) -> Candidate {
    Candidate {
        tag: tag.into(),
        name: name.into(),
        via,
        job_id: None,
        closed: false,
    }
}

fn perri(verdict: Verdict, by: &str, for_current_head: bool) -> PerriRow {
    PerriRow {
        verdict,
        at: at("2026-11-14T10:30:00Z"),
        by: Some(by.into()),
        for_current_head,
    }
}

/// The judgements one Mac brings to a projection.
#[derive(Default)]
struct Mac {
    /// Repositories that are protected.
    protected: Vec<&'static str>,
    /// Repositories whose protection cannot be decided.
    undecidable: Vec<&'static str>,
    excluded: Vec<&'static str>,
    /// Focus tags a paired device may not read.
    closed: Vec<&'static str>,
    /// `(PR number, focus tag that marked it handled)`.
    acked: Option<(u64, &'static str)>,
}

impl Mac {
    fn project(&self, prs: &[AuthoredPr]) -> Projection {
        let protected = |repo: &str| {
            if self.undecidable.contains(&repo) {
                None
            } else {
                Some(self.protected.contains(&repo))
            }
        };
        let may_read = |tag: &str| !self.closed.contains(&tag);
        let acked_by = |_repo: &str, number: u64| {
            self.acked
                .filter(|(n, _)| *n == number)
                .map(|(_, tag)| tag.to_string())
        };
        let excluded = ExcludedOrgs::new(&self.excluded);
        project(
            prs,
            &ProjectionRules {
                protected: &protected,
                excluded: &excluded,
                may_read: &may_read,
                acked_by: &acked_by,
            },
        )
    }

    fn one(&self, pr: AuthoredPr) -> Value {
        let p = self.project(&[pr]);
        assert_eq!(p.rows.len(), 1, "the PR should be listed");
        serde_json::to_value(&p.rows[0]).unwrap()
    }
}

fn keys(v: &Value) -> Vec<String> {
    let mut k: Vec<String> = v
        .as_object()
        .unwrap_or_else(|| panic!("not an object: {v}"))
        .keys()
        .cloned()
        .collect();
    k.sort();
    k
}

fn sorted(names: &[&str]) -> Vec<String> {
    let mut k: Vec<String> = names.iter().map(|s| s.to_string()).collect();
    k.sort();
    k
}

// ── CH1-6: every field is classified ─────────────────────────────────────────

/// Never run for its effect: it exists so that a field added to any type a row
/// is made of stops this file compiling until someone says here, and in the key
/// lists below, whether a phone is sent it. No `..` anywhere.
fn every_field_is_classified(pr: &AuthoredPr) {
    let AuthoredPr {
        // SENT
        repo: _,
        number: _,
        url: _,   // rebuilt from repo and number
        title: _, // redacted, plain, capped
        draft: _,
        updated_at: _,
        group: _,
        lifecycle: _,
        ended_at: _,
        details_unavailable: _,
        checks,
        review,
        new_comments: _,
        unresolved_threads: _,
        threads_truncated: _,
        acknowledged,
        owner,
        head_sha_short: _,
        perri,
        merge_via: _,
        queue,
        conflicts: _,
        conflicts_checked_at: _,
        // WITHHELD
        base_ref: _,
        told: _,
        pill: _,
        attention_key: _, // serde(skip)
        base_name: _,     // serde(skip)
        ready: _,         // serde(skip)
    } = pr;

    let Checks {
        // SENT
        state: _,
        passed: _,
        failed: _,
        pending: _,
        // WITHHELD
        failing_names: _,
    } = checks;

    let Review {
        // SENT
        state: _,
        logins: _,
    } = review;

    for Acknowledged {
        // SENT
        by: _,
        name: _, // only when that focus may be read
        at: _,
        hides_comments: _,
        hides_threads: _,
    } in acknowledged.iter()
    {}

    let Owner {
        // SENT (kind becomes `owned` when the session may not be read)
        kind: _,
        tag: _,
        name: _,
        via: _,
        candidates,
        // WITHHELD
        job_id: _,
    } = owner;

    for Candidate {
        // SENT (tag and name blank when the session may not be read)
        tag: _,
        name: _,
        via: _,
        closed: _,
        // WITHHELD
        job_id: _,
    } in candidates
    {}

    for PerriRow {
        // SENT
        verdict: _,
        at: _,
        by: _, // `<agent>:hidden` when the session may not be read
        for_current_head: _,
    } in perri.iter()
    {}

    for QueueRow {
        // SENT
        state: _,
        position: _,
    } in queue.iter()
    {}
}

/// A PR with every field set to something.
fn full_pr() -> AuthoredPr {
    AuthoredPr {
        draft: true,
        group: Group::Ready,
        lifecycle: Lifecycle::Merged,
        ended_at: Some(at("2026-11-14T11:30:00Z")),
        base_ref: Some("BASEREFCANARY".into()),
        details_unavailable: true,
        checks: Checks {
            state: ChecksState::Failing,
            passed: 1,
            failed: 2,
            pending: 3,
            failing_names: vec!["CHECKNAMECANARY".into()],
        },
        review: Review {
            state: ReviewState::Approved,
            logins: vec!["sam-example".into()],
        },
        new_comments: 4,
        unresolved_threads: 5,
        threads_truncated: true,
        acknowledged: Some(Acknowledged {
            by: AckBy::Focus,
            name: Some("Blog focus".into()),
            at: at("2026-11-14T10:00:00Z"),
            hides_comments: 1,
            hides_threads: 2,
        }),
        owner: Owner {
            job_id: Some("JOBIDCANARY".into()),
            candidates: vec![Candidate {
                job_id: Some("CANDIDATEJOBCANARY".into()),
                closed: true,
                ..candidate("blog-1", "Blog focus", Via::Linked)
            }],
            ..owned_by(OwnerKind::Linked, "blog-1", "Blog focus", Via::Linked)
        },
        told: Some(Told {
            tag: "TOLDTAGCANARY".into(),
            name: "TOLDNAMECANARY".into(),
            at: at("2026-11-14T10:00:00Z"),
        }),
        pill: true,
        head_sha_short: Some("a1b2c3d4".into()),
        perri: Some(perri(Verdict::Approved, "perri:blog-1", true)),
        merge_via: Some(MergeVia::Queue),
        queue: Some(QueueRow {
            state: QueueState::Queued,
            position: Some(2),
        }),
        conflicts: true,
        conflicts_checked_at: Some(at("2026-11-14T10:45:00Z")),
        attention_key: "ATTENTIONCANARY".into(),
        base_name: "BASENAMECANARY".into(),
        ready: Some(ReadyRow {
            head: "f".repeat(40),
            none_required: true,
            review_blocks: true,
            read_at: at("2026-11-14T10:00:00Z"),
        }),
        ..pr("example-org/app", 7)
    }
}

#[test]
fn a_projected_row_carries_exactly_the_sent_fields_and_none_of_the_withheld_ones() {
    every_field_is_classified(&full_pr());
    // `acked_by` names the focus behind the acknowledgement; it is readable here.
    let mac = Mac {
        acked: Some((7, "blog-1")),
        ..Mac::default()
    };
    let row = mac.one(full_pr());

    assert_eq!(
        keys(&row),
        sorted(&[
            "repo",
            "number",
            "url",
            "title",
            "draft",
            "updated_at",
            "group",
            "lifecycle",
            "ended_at",
            "details_unavailable",
            "checks",
            "review",
            "new_comments",
            "unresolved_threads",
            "threads_truncated",
            "acknowledged",
            "owner",
            "head_sha_short",
            "perri",
            "merge_via",
            "queue",
            "conflicts",
            "conflicts_checked_at",
        ])
    );
    assert_eq!(
        keys(&row["checks"]),
        sorted(&["state", "passed", "failed", "pending"])
    );
    assert_eq!(keys(&row["review"]), sorted(&["state", "logins"]));
    assert_eq!(
        keys(&row["acknowledged"]),
        sorted(&["by", "name", "at", "hides_comments", "hides_threads"])
    );
    assert_eq!(
        keys(&row["owner"]),
        sorted(&["kind", "tag", "name", "via", "candidates"])
    );
    assert_eq!(
        keys(&row["owner"]["candidates"][0]),
        sorted(&["tag", "name", "via", "closed"])
    );
    assert_eq!(
        keys(&row["perri"]),
        sorted(&["verdict", "at", "by", "for_current_head"])
    );
    assert_eq!(keys(&row["queue"]), sorted(&["state", "position"]));

    let text = row.to_string();
    for canary in [
        "BASEREFCANARY",
        "CHECKNAMECANARY",
        "JOBIDCANARY",
        "CANDIDATEJOBCANARY",
        "TOLDTAGCANARY",
        "TOLDNAMECANARY",
        "ATTENTIONCANARY",
        "BASENAMECANARY",
        &"f".repeat(40),
    ] {
        assert!(!text.contains(canary), "{canary} reached a phone: {text}");
    }
}

#[test]
fn a_plain_row_says_the_same_as_the_macs_row() {
    let full = pr("example-org/app", 3);
    let row = Mac::default().one(full.clone());
    assert_eq!(row, serde_json::to_value(&full).unwrap());
}

#[test]
fn rows_keep_the_order_the_mac_has_them_in() {
    let prs = [
        pr("example-org/app", 9),
        pr("example-org/app", 2),
        pr("example-org/tools", 5),
    ];
    let numbers: Vec<u64> = Mac::default()
        .project(&prs)
        .rows
        .iter()
        .map(|r| r.number)
        .collect();
    assert_eq!(numbers, [9, 2, 5]);
}

// ── what is rebuilt or cleaned ───────────────────────────────────────────────

#[test]
fn the_url_is_rebuilt_from_the_repository_and_number() {
    let row = Mac::default().one(AuthoredPr {
        url: "https://evil.example/steal?q=1".into(),
        ..pr("example-org/app", 12)
    });
    assert_eq!(row["url"], "https://github.com/example-org/app/pull/12");
}

#[test]
fn a_secret_in_a_title_is_redacted() {
    // Built here so no secret-shaped literal sits in the repository.
    let secret = ["gh", "p_", "Zk3Qx8Lm2Vb7Nc4Rd9Tw6Yh1Jp5Ua0Es8Xf0"].concat();
    let row = Mac::default().one(AuthoredPr {
        title: format!("Rotate {secret} today"),
        ..pr("example-org/app", 1)
    });
    let title = row["title"].as_str().unwrap();
    assert!(!title.contains(&secret), "{title}");
    assert!(title.starts_with("Rotate "), "{title}");
}

#[test]
fn a_title_has_no_control_or_direction_characters_and_at_most_300_characters() {
    let row = Mac::default().one(AuthoredPr {
        title: "Fix\u{202E} the\u{0007} thing\n now\u{200B}".into(),
        ..pr("example-org/app", 1)
    });
    let title = row["title"].as_str().unwrap();
    for c in ['\u{202E}', '\u{0007}', '\n', '\u{200B}'] {
        assert!(!title.contains(c), "{c:?} in {title:?}");
    }

    let row = Mac::default().one(AuthoredPr {
        title: "word ".repeat(200),
        ..pr("example-org/app", 2)
    });
    let title = row["title"].as_str().unwrap();
    assert!(title.chars().count() <= 300, "{}", title.chars().count());
    assert!(title.chars().count() > 250, "cut far too short: {title:?}");
}

// ── CH1-3, CH1-4: protected and excluded repositories ────────────────────────

/// A PR whose every identifying word is distinctive.
fn telltale(repo: &str) -> AuthoredPr {
    AuthoredPr {
        title: "TITLECANARY rotate the keys".into(),
        owner: owned_by(OwnerKind::OnBranch, "blog-1", "Blog focus", Via::OnBranch),
        ..pr(repo, 987_654)
    }
}

#[test]
fn a_protected_repositorys_pr_is_only_counted() {
    let mac = Mac {
        protected: vec!["secretive-org/patient-vault"],
        ..Mac::default()
    };
    let p = mac.project(&[
        pr("example-org/app", 1),
        telltale("secretive-org/patient-vault"),
    ]);
    assert_eq!(p.withheld_count, 1);
    assert_eq!(p.rows.len(), 1);
    assert_eq!(p.rows[0].number, 1);
    let text = serde_json::to_string(&p.rows).unwrap();
    for word in [
        "secretive-org",
        "patient-vault",
        "TITLECANARY",
        "987654",
        "Blog focus",
    ] {
        assert!(!text.contains(word), "{word} reached a phone: {text}");
    }
}

#[test]
fn a_repository_whose_protection_cannot_be_decided_is_withheld() {
    let mac = Mac {
        undecidable: vec!["secretive-org/unreadable"],
        ..Mac::default()
    };
    let p = mac.project(&[telltale("secretive-org/unreadable")]);
    assert!(p.rows.is_empty());
    assert_eq!(p.withheld_count, 1);
}

#[test]
fn a_repository_the_mac_exempts_is_listed_as_usual() {
    // The exemption is already in the answer the Mac gives for the repository.
    let mac = Mac {
        protected: vec!["example-org/admin-portal"],
        ..Mac::default()
    };
    let p = mac.project(&[
        pr("example-org/admin-portal", 1),
        pr("example-org/referral-monitor", 2),
    ]);
    assert_eq!(p.withheld_count, 1);
    assert_eq!(p.rows.len(), 1);
    assert_eq!(p.rows[0].repo, "example-org/referral-monitor");
}

#[test]
fn an_excluded_organisations_pr_is_neither_listed_nor_counted() {
    for protected in [false, true] {
        let mac = Mac {
            excluded: vec!["Elsewhere-Org"],
            protected: if protected {
                vec!["elsewhere-org/thing"]
            } else {
                vec![]
            },
            ..Mac::default()
        };
        let p = mac.project(&[telltale("elsewhere-org/thing"), pr("example-org/app", 1)]);
        assert_eq!(p.withheld_count, 0, "protected={protected}");
        assert_eq!(p.rows.len(), 1, "protected={protected}");
        let text = serde_json::to_string(&p.rows).unwrap();
        assert!(!text.contains("elsewhere-org"), "{text}");
        assert!(!text.contains("TITLECANARY"), "{text}");
    }
}

// ── CH1-5: sessions a device may not read ────────────────────────────────────

fn closing(tags: &[&'static str]) -> Mac {
    Mac {
        closed: tags.to_vec(),
        ..Mac::default()
    }
}

#[test]
fn a_pr_owned_by_a_session_closed_to_devices_says_only_that_it_is_owned() {
    for (kind, via) in [
        (OwnerKind::MotherJob, Via::MotherJob),
        (OwnerKind::Linked, Via::Linked),
        (OwnerKind::OnBranch, Via::OnBranch),
        (OwnerKind::Linked, Via::Claimed),
    ] {
        let row = closing(&["secret-1"]).one(AuthoredPr {
            owner: Owner {
                job_id: Some("job-0001".into()),
                ..owned_by(kind, "secret-1", "Secret focus", via)
            },
            ..pr("example-org/app", 1)
        });
        assert_eq!(row["owner"], json!({"kind": "owned"}), "{kind:?}");
    }
}

#[test]
fn a_closed_owner_a_device_may_not_read_is_not_named() {
    let row = closing(&["secret-1"]).one(AuthoredPr {
        owner: owned_by(OwnerKind::Closed, "secret-1", "Secret focus", Via::Linked),
        ..pr("example-org/app", 1)
    });
    let owner = row["owner"].to_string();
    assert!(!owner.contains("secret-1"), "{owner}");
    assert!(!owner.contains("Secret focus"), "{owner}");
}

#[test]
fn a_readable_owner_keeps_its_tag_name_and_evidence() {
    let row = closing(&["secret-1"]).one(AuthoredPr {
        owner: owned_by(OwnerKind::OnBranch, "blog-1", "Blog focus", Via::OnBranch),
        ..pr("example-org/app", 1)
    });
    assert_eq!(
        row["owner"],
        json!({"kind": "on_branch", "tag": "blog-1", "name": "Blog focus", "via": "on_branch"})
    );
}

#[test]
fn an_unknown_owner_stays_unknown() {
    let row = closing(&["secret-1"]).one(pr("example-org/app", 1));
    assert_eq!(row["owner"], json!({"kind": "unknown"}));
}

#[test]
fn a_candidate_a_device_may_not_read_has_no_tag_or_name() {
    let row = closing(&["secret-1"]).one(AuthoredPr {
        owner: Owner {
            kind: OwnerKind::Ambiguous,
            tag: None,
            name: None,
            job_id: None,
            via: None,
            candidates: vec![
                candidate("blog-1", "Blog focus", Via::OnBranch),
                candidate("secret-1", "Secret focus", Via::Linked),
            ],
        },
        ..pr("example-org/app", 1)
    });
    assert_eq!(row["owner"]["kind"], "ambiguous");
    assert_eq!(
        row["owner"]["candidates"],
        json!([
            {"tag": "blog-1", "name": "Blog focus", "via": "on_branch"},
            {"tag": "", "name": "", "via": "linked"},
        ])
    );
}

#[test]
fn an_acknowledging_session_is_named_only_when_a_device_may_read_it() {
    let acked = || AuthoredPr {
        acknowledged: Some(Acknowledged {
            by: AckBy::Focus,
            name: Some("Secret focus".into()),
            at: at("2026-11-14T10:00:00Z"),
            hides_comments: 1,
            hides_threads: 0,
        }),
        ..pr("example-org/app", 4)
    };
    let hidden = Mac {
        acked: Some((4, "secret-1")),
        ..closing(&["secret-1"])
    }
    .one(acked());
    assert!(!hidden.to_string().contains("Secret focus"), "{hidden}");
    assert_eq!(hidden["acknowledged"]["by"], "focus");
    assert_eq!(hidden["acknowledged"]["hides_comments"], 1);

    let open = Mac {
        acked: Some((4, "secret-1")),
        ..Mac::default()
    }
    .one(acked());
    assert_eq!(open["acknowledged"]["name"], "Secret focus");
}

#[test]
fn perris_recorder_hides_the_session_a_device_may_not_read() {
    let with = |by: &str| AuthoredPr {
        perri: Some(perri(Verdict::Approved, by, true)),
        ..pr("example-org/app", 1)
    };
    let mac = closing(&["secret-1"]);
    assert_eq!(mac.one(with("cody:secret-1"))["perri"]["by"], "cody:hidden");
    assert_eq!(
        mac.one(with("perri:secret-1"))["perri"]["by"],
        "perri:hidden"
    );
    assert_eq!(mac.one(with("cody:blog-1"))["perri"]["by"], "cody:blog-1");
}

// ── the fixtures the Kit reads ───────────────────────────────────────────────

/// One of each kind of row the Mac's tab draws.
fn fixture_rows() -> Vec<AuthoredPr> {
    let logins = |l: &str, state| Review {
        state,
        logins: vec![l.into()],
    };
    let checks = |state, passed, failed, pending| Checks {
        state,
        passed,
        failed,
        pending,
        failing_names: Vec::new(),
    };
    vec![
        // Needs you: red checks, changes requested, a hidden owner.
        AuthoredPr {
            group: Group::NeedsYou,
            base_ref: Some("main".into()),
            checks: Checks {
                failing_names: vec!["build".into(), "lint".into()],
                ..checks(ChecksState::Failing, 1, 2, 0)
            },
            review: logins("kim-example", ReviewState::ChangesRequested),
            new_comments: 2,
            unresolved_threads: 1,
            owner: Owner {
                job_id: Some("job-0001".into()),
                ..owned_by(
                    OwnerKind::MotherJob,
                    "secret-1",
                    "Secret focus",
                    Via::MotherJob,
                )
            },
            told: Some(Told {
                tag: "secret-1".into(),
                name: "Secret focus".into(),
                at: at("2026-11-14T10:00:00Z"),
            }),
            pill: true,
            head_sha_short: Some("0badf00d".into()),
            perri: Some(perri(Verdict::ChangesRequested, "perri:review-1", true)),
            merge_via: Some(MergeVia::Direct),
            ..pr("example-org/app", 11)
        },
        // Ready: mergeable directly, approved by Perri at this head.
        AuthoredPr {
            group: Group::Ready,
            base_ref: Some("main".into()),
            checks: checks(ChecksState::Passing, 3, 0, 0),
            review: logins("sam-example", ReviewState::Approved),
            owner: owned_by(OwnerKind::OnBranch, "blog-1", "Blog focus", Via::OnBranch),
            head_sha_short: Some("a1b2c3d4".into()),
            perri: Some(perri(Verdict::Approved, "perri:review-1", true)),
            merge_via: Some(MergeVia::Direct),
            ..pr("example-org/app", 12)
        },
        // Ready: in a merge queue, the verdict recorded by a hidden session.
        AuthoredPr {
            group: Group::Ready,
            checks: checks(ChecksState::Passing, 2, 0, 0),
            review: logins("sam-example", ReviewState::Approved),
            owner: owned_by(OwnerKind::Linked, "secret-1", "Secret focus", Via::Linked),
            head_sha_short: Some("cafe0001".into()),
            perri: Some(perri(Verdict::Approved, "cody:secret-1", true)),
            merge_via: Some(MergeVia::Queue),
            queue: Some(QueueRow {
                state: QueueState::Queued,
                position: Some(2),
            }),
            ..pr("example-org/tools", 13)
        },
        // Waiting: conflicts, two candidates, handled by a hidden session.
        AuthoredPr {
            checks: checks(ChecksState::Pending, 1, 0, 2),
            review: logins("kim-example", ReviewState::ReviewRequested),
            new_comments: 1,
            unresolved_threads: 1,
            acknowledged: Some(Acknowledged {
                by: AckBy::Focus,
                name: Some("Secret focus".into()),
                at: at("2026-11-14T10:15:00Z"),
                hides_comments: 1,
                hides_threads: 1,
            }),
            owner: Owner {
                kind: OwnerKind::Ambiguous,
                tag: None,
                name: None,
                job_id: None,
                via: None,
                candidates: vec![
                    candidate("blog-1", "Blog focus", Via::OnBranch),
                    Candidate {
                        job_id: Some("job-0002".into()),
                        closed: true,
                        ..candidate("secret-1", "Secret focus", Via::Linked)
                    },
                ],
            },
            head_sha_short: Some("beefbeef".into()),
            perri: Some(perri(Verdict::Approved, "perri:review-1", false)),
            conflicts: true,
            conflicts_checked_at: Some(at("2026-11-14T10:45:00Z")),
            ..pr("example-org/app", 14)
        },
        // Draft, with details GitHub would not give.
        AuthoredPr {
            group: Group::Draft,
            draft: true,
            details_unavailable: true,
            threads_truncated: true,
            ..pr("example-org/app", 15)
        },
        // Merged a moment ago.
        AuthoredPr {
            group: Group::Ready,
            lifecycle: Lifecycle::Merged,
            ended_at: Some(at("2026-11-14T11:59:30Z")),
            checks: checks(ChecksState::Passing, 1, 0, 0),
            owner: owned_by(OwnerKind::Closed, "blog-1", "Blog focus", Via::Linked),
            ..pr("example-org/app", 16)
        },
    ]
}

fn fixture(name: &str, actual: Value) {
    let path = format!(
        "{}/tests/fixtures/authored_prs/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    if std::env::var_os("UPDATE_CHANGES_FIXTURES").is_some() {
        let text = serde_json::to_string_pretty(&actual).unwrap() + "\n";
        std::fs::write(&path, text).unwrap();
        return;
    }
    let on_disk: Value = serde_json::from_str(
        &std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}")),
    )
    .unwrap();
    assert_eq!(
        actual, on_disk,
        "{name} no longer matches the daemon's types (UPDATE_CHANGES_FIXTURES=1 rewrites it)"
    );
}

#[test]
fn the_rows_the_kit_compares_are_what_the_daemon_produces() {
    let full = fixture_rows();
    let mac = Mac {
        closed: vec!["secret-1"],
        acked: Some((14, "secret-1")),
        ..Mac::default()
    };
    let projected = mac.project(&full);
    assert_eq!(projected.withheld_count, 0);
    fixture(
        "changes-full-rows.json",
        serde_json::to_value(&full).unwrap(),
    );
    fixture(
        "changes-device-rows.json",
        serde_json::to_value(&projected.rows).unwrap(),
    );
}

// ── the wire ─────────────────────────────────────────────────────────────────

fn frame(host: Option<&str>, gate: ChangesGate) -> ServerMsg {
    ServerMsg::ChangesDeviceState {
        host: host.map(str::to_string),
        gate,
        rows: Vec::new(),
        withheld_count: None,
        truncated: false,
        checked_at: None,
        poll: None,
        token: None,
        updated_at: None,
        local: false,
    }
}

fn some_rows() -> Vec<ChangesRow> {
    Mac::default().project(&[telltale("example-org/app")]).rows
}

/// An open frame with everything a personal Mac says.
fn filled(host: Option<&str>, local: bool) -> ServerMsg {
    let t = at("2026-11-14T12:00:00Z");
    ServerMsg::ChangesDeviceState {
        host: host.map(str::to_string),
        gate: ChangesGate::Open,
        rows: some_rows(),
        withheld_count: Some(3),
        truncated: true,
        checked_at: Some(t),
        poll: Some(ChangesPoll {
            state: ChangesPollState::RateLimited,
            until: Some(t),
        }),
        token: Some(ChangesToken::Ok),
        updated_at: Some(t),
        local,
    }
}

#[test]
fn a_looking_device_says_so_with_changes_watch_and_refresh_is_optional() {
    let msg: ClientMsg =
        serde_json::from_value(json!({"type": "changes_watch", "visible": true})).unwrap();
    assert!(matches!(
        msg,
        ClientMsg::ChangesWatch {
            visible: true,
            refresh: false
        }
    ));
    let out = serde_json::to_value(ClientMsg::ChangesWatch {
        visible: false,
        refresh: true,
    })
    .unwrap();
    assert_eq!(
        out,
        json!({"type": "changes_watch", "visible": false, "refresh": true})
    );
}

#[test]
fn an_empty_frame_carries_only_its_type_host_and_gate() {
    assert_eq!(
        serde_json::to_value(frame(None, ChangesGate::Off)).unwrap(),
        json!({"type": "changes_device_state", "gate": "off"})
    );
    assert_eq!(
        serde_json::to_value(frame(Some("office"), ChangesGate::StaysOnHost)).unwrap(),
        json!({"type": "changes_device_state", "host": "office", "gate": "stays_on_host"})
    );
}

#[test]
fn a_full_frame_uses_the_wire_names_and_never_says_whose_it_is() {
    let v = serde_json::to_value(filled(Some("sat"), true)).unwrap();
    assert_eq!(
        keys(&v),
        sorted(&[
            "type",
            "host",
            "gate",
            "rows",
            "withheld_count",
            "truncated",
            "checked_at",
            "poll",
            "token",
            "updated_at",
        ])
    );
    assert_eq!(v["gate"], "open");
    assert_eq!(
        v["poll"],
        json!({"state": "rate_limited", "until": "2026-11-14T12:00:00Z"})
    );
    assert_eq!(v["token"], "ok");

    let back: ServerMsg = serde_json::from_value(v).unwrap();
    assert!(matches!(
        back,
        ServerMsg::ChangesDeviceState { local: false, .. }
    ));
}

#[test]
fn the_feature_and_the_look_bounds_have_their_agreed_values() {
    assert_eq!(FEATURE_CHANGES_DEVICE, "changes_device_v1");
    assert_eq!(LOOK_SEARCH_GAP, std::time::Duration::from_secs(15));
    assert_eq!(LOOKS_PER_HOUR as u64, 20);
}

// ── CH1-1: who may be sent it, and who may ask ───────────────────────────────

#[test]
fn no_tcp_peer_or_satellite_is_ever_sent_a_changes_frame() {
    let tags = SensitiveTags::in_memory();
    for local in [false, true] {
        let msg = filled(Some("sat"), local);
        assert!(may_receive(PeerTrust::Paired, &msg, &tags));
        for trust in [
            PeerTrust::Tcp,
            PeerTrust::Satellite {
                admin: SatelliteAdmin::Full,
            },
            PeerTrust::Satellite {
                admin: SatelliteAdmin::ReadOnly,
            },
        ] {
            assert!(!may_receive(trust, &msg, &tags), "{trust:?} local={local}");
            assert!(outbound(trust, msg.clone(), &tags).is_none(), "{trust:?}");
        }
    }
}

#[test]
fn only_an_iphone_or_ipad_may_say_it_is_looking() {
    let msg = ClientMsg::ChangesWatch {
        visible: true,
        refresh: true,
    };
    assert!(kind_allows(DeviceKind::Iphone, &msg));
    assert!(kind_allows(DeviceKind::Ipad, &msg));
    assert!(!kind_allows(DeviceKind::AppleTv, &msg));
    assert!(!kind_allows(DeviceKind::Unknown, &msg));
}

// ── CH1-2: a work host's frame says only that it stays there ─────────────────

#[test]
fn whatever_a_work_hosts_frame_holds_only_its_gate_leaves() {
    let tags = SensitiveTags::in_memory();
    for gate in [
        ChangesGate::Open,
        ChangesGate::Off,
        ChangesGate::StaysOnHost,
    ] {
        let mut msg = filled(Some("office"), false);
        if let ServerMsg::ChangesDeviceState { gate: g, .. } = &mut msg {
            *g = gate;
        }
        let out = redact_for_uplink_metadata(msg, &KEY, &tags)
            .expect("a work host still says its PRs stay there");
        assert_eq!(
            serde_json::to_value(&out).unwrap(),
            json!({"type": "changes_device_state", "host": "office", "gate": "stays_on_host"}),
            "{gate:?}"
        );
        assert!(is_uplink_metadata_shape(&out));
    }
}

#[test]
fn the_primary_accepts_from_a_work_host_nothing_but_the_bare_gate() {
    let bare = frame(Some("office"), ChangesGate::StaysOnHost);
    assert!(is_uplink_metadata_shape(&bare));
    for gate in [ChangesGate::Open, ChangesGate::Off, ChangesGate::Unknown] {
        assert!(
            !is_uplink_metadata_shape(&frame(Some("office"), gate)),
            "{gate:?}"
        );
    }

    let t = at("2026-11-14T12:00:00Z");
    type Add = Box<dyn Fn(&mut ServerMsg)>;
    macro_rules! adding {
        ($field:ident, $value:expr) => {
            (
                stringify!($field),
                Box::new(move |m: &mut ServerMsg| {
                    if let ServerMsg::ChangesDeviceState { $field, .. } = m {
                        *$field = $value;
                    }
                }) as Add,
            )
        };
    }
    let additions: Vec<(&str, Add)> = vec![
        adding!(rows, some_rows()),
        adding!(withheld_count, Some(0)),
        adding!(truncated, true),
        adding!(checked_at, Some(t)),
        adding!(
            poll,
            Some(ChangesPoll {
                state: ChangesPollState::Ok,
                until: None
            })
        ),
        adding!(token, Some(ChangesToken::Ok)),
        adding!(updated_at, Some(t)),
    ];
    for (name, add) in additions {
        let mut msg = bare.clone();
        add(&mut msg);
        assert!(
            !is_uplink_metadata_shape(&msg),
            "a work host's frame carrying {name} was accepted"
        );
    }
}
