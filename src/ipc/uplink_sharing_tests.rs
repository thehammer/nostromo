//! The uplink's half of device sharing: what is published (built-ins never),
//! and what a refused attach says. Lives in its own file, inside a
//! `#[cfg(test)]` module, so the source scans of `tests/phi_single_resolution.rs`
//! (`Forwarder::new(` only in `ipc/uplink.rs`) read it as test code.

#[cfg(test)]
mod uplink_half {
    use crate::ipc::device_sharing::{MarkCode, MarkReason, SharingSetting};
    use crate::ipc::devices::Egress;
    use crate::ipc::peer::SensitiveTags;
    use crate::ipc::protocol::{AttachRefusal, FocusMeta, ServerMsg};
    use crate::ipc::sharing_hub::tests::{focus, on, t, H};
    use crate::ipc::uplink::Forwarder;
    use crate::terminal::audit::AuditLog;
    use serde_json::json;
    use std::sync::Arc;

    // ── the uplink's half: what is published, and what a refusal says ────────────

    fn forwarder(tags: &SensitiveTags, share_transcripts: bool) -> Forwarder {
        Forwarder::new(
            "sat".into(),
            Egress::Personal,
            [7u8; 32],
            tags.for_devices(),
            vec!["admin-portal".into()],
            None,
        )
        .with_share_transcripts(share_transcripts)
    }

    fn listed(msg: Option<ServerMsg>) -> Vec<FocusMeta> {
        match msg.expect("the frame is published") {
            ServerMsg::FocusListResp { focuses, .. }
            | ServerMsg::FocusRegistryUpdated { focuses, .. } => focuses,
            other => panic!("{other:?}"),
        }
    }

    fn the_builtins() -> Vec<FocusMeta> {
        vec![
            focus("fred", "fred", None),
            focus("teri", "teri", None),
            focus("mother", "mother", None),
            focus("perri", "perri", None),
            focus("huey", "huey", None),
            focus("huey-run", "claude", None),
            focus("teri-picks", "claude", None),
            focus("some-tag", "teri:teri", None),
        ]
    }

    #[test]
    fn built_in_focuses_are_not_published_in_a_focus_list_or_a_registry_update() {
        let h = H::new(on());
        let mut f = forwarder(&h.sensitive, true);
        let mut all = the_builtins();
        all.push(focus("cody-1", "cody", Some("/code/blog")));
        for frame in [
            ServerMsg::FocusListResp {
                focuses: all.clone(),
                host: None,
            },
            ServerMsg::FocusRegistryUpdated {
                focuses: all.clone(),
                host: None,
            },
        ] {
            let tags: Vec<String> = listed(f.publish(frame))
                .into_iter()
                .map(|m| m.tag)
                .collect();
            assert_eq!(tags, ["cody-1"]);
        }
    }

    #[test]
    fn a_focus_created_that_is_a_built_in_is_not_published() {
        let h = H::new(on());
        let mut f = forwarder(&h.sensitive, true);
        for meta in the_builtins() {
            let tag = meta.tag.clone();
            assert!(
                f.publish(ServerMsg::FocusCreated { meta, host: None })
                    .is_none(),
                "{tag}"
            );
        }
        assert!(f
            .publish(ServerMsg::FocusCreated {
                meta: focus("cody-1", "cody", Some("/code/blog")),
                host: None
            })
            .is_some());
    }

    #[test]
    fn a_routed_focus_list_reply_has_no_built_ins_either() {
        let h = H::new(on());
        let f = forwarder(&h.sensitive, true);
        let mut all = the_builtins();
        all.push(focus("cody-1", "cody", Some("/code/blog")));
        let tags: Vec<String> = listed(f.reply(ServerMsg::FocusListResp {
            focuses: all,
            host: None,
        }))
        .into_iter()
        .map(|m| m.tag)
        .collect();
        assert_eq!(tags, ["cody-1"]);
    }

    #[test]
    fn an_open_session_is_published_under_its_real_tag_and_a_held_one_under_an_opaque_id() {
        let h = H::new(SharingSetting::default());
        let mut f = forwarder(&h.sensitive, true);
        let mut open = focus("cody-open", "cody", Some("/code/blog"));
        open.label = Some("A readable label".into());
        let held = focus("cody-held", "cody", Some("/code/blog"));
        let shared = focus("cody-shared", "cody", Some("/code/blog"));
        h.sensitive
            .mark_tag_for("cody-held", MarkReason::new(MarkCode::WorkItem, t(0)));
        h.sensitive
            .mark_tag_for("cody-shared", MarkReason::new(MarkCode::WorkItem, t(0)));
        h.sensitive.share_session("cody-shared", "cody").unwrap();

        let out = listed(f.publish(ServerMsg::FocusRegistryUpdated {
            focuses: vec![open, held, shared],
            host: None,
        }));
        let tags: Vec<&str> = out.iter().map(|m| m.tag.as_str()).collect();
        assert!(tags.contains(&"cody-open"), "{tags:?}");
        assert!(
            tags.contains(&"cody-shared"),
            "an operator-shared session shows its real tag: {tags:?}"
        );
        assert!(
            !tags.contains(&"cody-held"),
            "a held session is never published under its tag: {tags:?}"
        );
        let opaque = out
            .iter()
            .find(|m| m.tag.starts_with("focus-"))
            .expect("the held session is still listed, under an opaque id");
        assert_eq!(opaque.label, None);
        assert_eq!(opaque.session_summary, None);
        assert_eq!(
            opaque.display_name, "cody",
            "its name is the agent's, not the session's"
        );
        assert_eq!(opaque.project_path, None);
        let open_row = out.iter().find(|m| m.tag == "cody-open").unwrap();
        assert_eq!(open_row.label.as_deref(), Some("A readable label"));
    }

    #[test]
    fn a_kept_session_is_republished_under_an_opaque_id() {
        let h = H::new(on());
        let mut f = forwarder(&h.sensitive, true);
        let metas = vec![focus("cody-1", "cody", Some("/code/blog"))];
        let before = listed(f.publish(ServerMsg::FocusRegistryUpdated {
            focuses: metas.clone(),
            host: None,
        }));
        assert_eq!(before[0].tag, "cody-1");

        h.sensitive.keep_session("cody-1").unwrap();
        let after = listed(f.republish(ServerMsg::FocusRegistryUpdated {
            focuses: metas,
            host: None,
        }));
        assert_eq!(after.len(), 1);
        assert_ne!(after[0].tag, "cody-1");
        assert!(after[0].tag.starts_with("focus-"));
    }

    #[test]
    fn a_routed_attach_is_allowed_for_open_and_shared_sessions_and_not_for_held_or_kept_ones() {
        let h = H::new(SharingSetting::default());
        let mut f = forwarder(&h.sensitive, true);
        f.refresh_registry(&[
            focus("cody-open", "cody", Some("/code/blog")),
            focus("cody-held", "cody", Some("/code/blog")),
            focus("cody-shared", "cody", Some("/code/blog")),
            focus("cody-kept", "cody", Some("/code/blog")),
        ]);
        h.sensitive
            .mark_tag_for("cody-held", MarkReason::remote_shell(None, t(0)));
        h.sensitive
            .mark_tag_for("cody-shared", MarkReason::remote_shell(None, t(0)));
        h.sensitive.share_session("cody-shared", "cody").unwrap();
        h.sensitive.keep_session("cody-kept").unwrap();

        assert!(f.attach_allowed("cody-open"));
        assert!(f.attach_allowed("cody-shared"));
        assert!(!f.attach_allowed("cody-held"));
        assert!(!f.attach_allowed("cody-kept"));
        assert!(!f.attach_allowed("never-heard-of"));
    }

    fn kept_of(m: Option<ServerMsg>) -> Option<(String, bool)> {
        match m.expect("a personal host answers") {
            ServerMsg::SessionAttachRefused {
                reason: AttachRefusal::StaysOnHost,
                kept,
                host,
                ..
            } => {
                assert_eq!(host.as_deref(), Some("sat"));
                kept.map(|k| (k.reason, k.shareable))
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_refusal_says_why_a_session_is_held_when_a_device_may_be_told() {
        let h = H::new(on());
        let mut f = forwarder(&h.sensitive, true);
        f.refresh_registry(&[
            focus("cody-kept", "cody", Some("/code/blog")),
            focus("cody-remote", "cody", Some("/code/blog")),
            focus("cody-work", "cody", Some("/code/blog")),
            focus("cody-phi", "cody", Some("/code/admin-portal-feat-x")),
        ]);
        h.sensitive.keep_session("cody-kept").unwrap();
        h.sensitive
            .mark_tag_for("cody-remote", MarkReason::remote_shell(None, t(0)));
        h.sensitive
            .mark_tag_for("cody-work", MarkReason::new(MarkCode::WorkItem, t(0)));
        h.sensitive.keep_session("cody-work").unwrap();

        assert_eq!(
            kept_of(f.stays_on_host_refusal("cody-kept")),
            Some(("kept_by_you".to_string(), true))
        );
        assert_eq!(
            kept_of(f.stays_on_host_refusal("cody-work")),
            Some(("kept_by_you".to_string(), true)),
            "a keep is what a device is told, not the mark underneath it"
        );
        assert_eq!(
            kept_of(f.stays_on_host_refusal("cody-remote")),
            Some(("remote_shell".to_string(), true))
        );
        // A protected repo and an unknown tag are told nothing.
        assert_eq!(kept_of(f.stays_on_host_refusal("cody-phi")), None);
        assert_eq!(kept_of(f.stays_on_host_refusal("never-heard-of")), None);
    }

    #[test]
    fn a_refusal_from_a_host_that_shares_no_transcripts_says_so_and_cannot_be_overridden() {
        let h = H::new(on());
        let mut f = forwarder(&h.sensitive, false);
        f.refresh_registry(&[focus("cody-1", "cody", Some("/code/blog"))]);
        assert_eq!(
            kept_of(f.stays_on_host_refusal("cody-1")),
            Some(("host_not_sharing".to_string(), false))
        );
    }

    #[test]
    fn a_refusal_while_the_choices_are_unreadable_says_so() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("session-sharing.json"), b"corrupt").unwrap();
        let tags = SensitiveTags::persisted(dir.path().join("sensitive-tags.json"));
        tags.configure_sharing(
            on(),
            dir.path().join("session-sharing.json"),
            Arc::new(AuditLog::disabled()),
        );
        let mut f = forwarder(&tags, true);
        f.refresh_registry(&[focus("cody-1", "cody", Some("/code/blog"))]);
        assert_eq!(
            kept_of(f.stays_on_host_refusal("cody-1")),
            Some(("sharing_choices_unreadable".to_string(), false))
        );
        assert!(!f.attach_allowed("cody-1"));
    }

    #[test]
    fn a_refusal_carries_no_text_beyond_the_tag_the_device_asked_for() {
        let h = H::new(on());
        let mut f = forwarder(&h.sensitive, true);
        f.refresh_registry(&[focus("cody-1", "cody", Some("/code/blog"))]);
        h.sensitive.keep_session("cody-1").unwrap();
        let frame = f.stays_on_host_refusal("cody-1").unwrap();
        assert_eq!(
            serde_json::to_value(&frame).unwrap(),
            json!({
                "type": "session_attach_refused", "tag": "cody-1", "host": "sat",
                "reason": "stays_on_host",
                "kept": {"reason": "kept_by_you", "shareable": true},
            })
        );
    }

    #[test]
    fn a_refusal_for_an_opaque_id_this_host_issued_says_why_and_names_only_that_id() {
        let h = H::new(SharingSetting::default());
        let mut f = forwarder(&h.sensitive, true);
        f.refresh_registry(&[focus("cody-held", "cody", Some("/code/blog"))]);
        h.sensitive
            .mark_tag_for("cody-held", MarkReason::new(MarkCode::WorkItem, t(0)));
        let out = listed(f.publish(ServerMsg::FocusRegistryUpdated {
            focuses: vec![focus("cody-held", "cody", Some("/code/blog"))],
            host: None,
        }));
        let opaque = out[0].tag.clone();
        assert!(opaque.starts_with("focus-"));
        assert_eq!(
            kept_of(f.stays_on_host_refusal(&opaque)),
            Some(("work_item".to_string(), true))
        );
        let frame = serde_json::to_string(&f.stays_on_host_refusal(&opaque)).unwrap();
        assert!(!frame.contains("cody-held"), "{frame}");
        // An id it never issued is an unknown tag.
        assert_eq!(
            kept_of(f.stays_on_host_refusal("focus-0123456789abcdef")),
            None
        );
    }

    #[test]
    fn a_work_hosts_forwarder_reads_the_raw_registry_whatever_the_setting() {
        let h = H::new(on());
        h.sensitive
            .mark_tag_for("cody-1", MarkReason::new(MarkCode::WorkItem, t(0)));
        // The devices' view calls it open; the raw registry still says sensitive.
        assert!(!h.sensitive.for_devices().tag_is_sensitive("cody-1"));
        assert!(Forwarder::registry_for(Egress::Work, &h.sensitive).tag_is_sensitive("cody-1"));
        assert!(!Forwarder::registry_for(Egress::Personal, &h.sensitive).tag_is_sensitive("cody-1"));
    }

    fn perri_state(tag: &str) -> ServerMsg {
        ServerMsg::PerriState {
            tag: tag.into(),
            queue: vec![],
            current: None,
            jira_site: None,
            host: None,
            queue_unfetched: false,
            queue_stale: false,
            queue_hidden: vec![],
            curation: None,
        }
    }

    #[test]
    fn the_perri_tabs_state_flows_with_perri_unregistered_and_the_setting_on_or_off() {
        for setting in [SharingSetting::default(), on()] {
            let h = H::new(setting);
            let mut f = forwarder(&h.sensitive, true);
            // The Perri focus is in the registry the Mac pushes, as ever.
            f.refresh_registry(&[focus("perri", "perri", None)]);
            let out = f.publish(perri_state("perri"));
            assert!(
                matches!(out, Some(ServerMsg::PerriState { ref tag, .. }) if tag == "perri"),
                "{out:?}"
            );
            // Not a session a device may attach, though.
            assert!(!f.attach_allowed("perri"));
        }
    }

    #[test]
    fn a_personal_hosts_review_frame_keeps_that_its_queue_is_stale() {
        let h = H::new(on());
        let mut f = forwarder(&h.sensitive, true);
        f.refresh_registry(&[focus("perri", "perri", None)]);
        let mut frame = perri_state("perri");
        if let ServerMsg::PerriState { queue_stale, .. } = &mut frame {
            *queue_stale = true;
        }
        let out = f.publish(frame);
        assert!(
            matches!(
                out,
                Some(ServerMsg::PerriState {
                    queue_stale: true,
                    ..
                })
            ),
            "{out:?}"
        );
    }

    #[test]
    fn what_the_raw_registry_withheld_for_teri_and_fred_is_still_withheld() {
        let h = H::new(on());
        let mut f = forwarder(&h.sensitive, true);
        for tag in ["fred", "teri", "huey", "teri-picks"] {
            assert!(f.publish(perri_state(tag)).is_none(), "{tag}");
        }
    }
}

/// What a paired device is sent of a session hosted on the primary itself is
/// what a personal satellite sends of its own: the same redaction and caps, and
/// a local peer is never trimmed.
#[cfg(test)]
mod primary_device_read_parity {
    use crate::ipc::devices::Egress;
    use crate::ipc::peer::{outbound, PeerTrust};
    use crate::ipc::protocol::{PaneContentWire, ServerMsg};
    use crate::ipc::sharing_hub::tests::{focus, on, H};
    use crate::ipc::stream_json::{Turn, TurnBlock, TurnDelta};
    use crate::ipc::uplink::Forwarder;
    use serde_json::{json, Value};

    const HOST: &str = "sat";
    const AWS_MARKER: &str = "[redacted: aws-access-key]";

    /// Secrets assembled at run time: no literal of either is in this file.
    fn aws_key() -> String {
        ["AKIA", "7Q2ZK9M4", "TXW8B3PD"].concat()
    }

    fn bearer() -> String {
        ["a1B2c3D4e5", "F6g7H8i9J0", "k1L2m3N4o5", "P6q7R8s9T0"].concat()
    }

    fn big(prefix: &str) -> String {
        let mut s = format!("{prefix} ");
        while s.len() < 40 * 1024 {
            s.push_str("a line of ordinary output\n");
        }
        s
    }

    fn secret_turn(id: &str) -> Turn {
        Turn {
            id: id.into(),
            user_input: format!("use {} for {}", aws_key(), big("the user said")),
            timestamp: None,
            blocks: vec![
                TurnBlock::text(format!(
                    "key {} and Authorization: Bearer {} then {}",
                    aws_key(),
                    bearer(),
                    big("prose")
                )),
                TurnBlock::ToolCall {
                    tool_name: "Bash".into(),
                    input_summary: format!("echo {}", aws_key()),
                    input_full: format!("{{\"command\": \"echo {}\"}}", aws_key()),
                    tool_use_id: Some("toolu_1".into()),
                    target: None,
                    ts: None,
                    parent_tool_use_id: None,
                },
                TurnBlock::ToolResult {
                    content: format!("{}\n{}", aws_key(), big("output")),
                    is_error: false,
                    tool_use_id: Some("toolu_1".into()),
                    ts: None,
                    parent_tool_use_id: None,
                },
            ],
            is_complete: true,
            origin: None,
            user_parts: Vec::new(),
            sent_from: None,
            image_count: 0,
        }
    }

    fn snapshot(host: Option<&str>) -> ServerMsg {
        ServerMsg::SessionTurns {
            tag: "cody-1".into(),
            turns: vec![secret_turn("t1")],
            host: host.map(str::to_string),
        }
    }

    fn deltas(host: Option<&str>) -> Vec<ServerMsg> {
        let delta = |delta| ServerMsg::SessionTurnDelta {
            tag: "cody-1".into(),
            delta,
            host: host.map(str::to_string),
        };
        vec![
            delta(TurnDelta::TurnStarted {
                turn: secret_turn("t2"),
            }),
            delta(TurnDelta::BlockAppended {
                turn_id: "t2".into(),
                block: TurnBlock::text(format!(
                    "key {} and Authorization: Bearer {} then {}",
                    aws_key(),
                    bearer(),
                    big("prose")
                )),
            }),
            delta(TurnDelta::BlockAppended {
                turn_id: "t2".into(),
                block: TurnBlock::ToolResult {
                    content: format!("{}\n{}", aws_key(), big("output")),
                    is_error: false,
                    tool_use_id: Some("toolu_2".into()),
                    ts: None,
                    parent_tool_use_id: None,
                },
            }),
        ]
    }

    fn without_host(msg: &ServerMsg) -> Value {
        let mut v = serde_json::to_value(msg).unwrap();
        v.as_object_mut().unwrap().remove("host");
        v
    }

    fn forwarder(h: &H) -> Forwarder {
        let mut f = Forwarder::new(
            HOST.into(),
            Egress::Personal,
            [7u8; 32],
            h.sensitive.for_devices(),
            vec!["admin-portal".into()],
            None,
        )
        .with_share_transcripts(true);
        f.refresh_registry(&[focus("cody-1", "cody", Some("/code/blog"))]);
        f
    }

    #[test]
    fn a_paired_device_is_sent_a_snapshot_exactly_as_a_personal_satellite_would_send_it() {
        let h = H::new(on());
        let f = forwarder(&h);
        let via_satellite = f.reply(snapshot(None)).expect("the satellite answers");
        let via_primary = outbound(
            PeerTrust::Paired,
            snapshot(Some(HOST)),
            &h.sensitive.for_devices(),
        )
        .expect("the primary sends a paired device the frame");

        assert_eq!(without_host(&via_primary), without_host(&via_satellite));
        let text = serde_json::to_string(&via_primary).unwrap();
        assert!(
            text.contains(AWS_MARKER),
            "{}",
            &text[..200.min(text.len())]
        );
        assert!(!text.contains(&aws_key()));
        assert!(!text.contains(&bearer()));
    }

    #[test]
    fn a_paired_device_is_sent_live_deltas_exactly_as_a_personal_satellite_would_send_them() {
        let h = H::new(on());
        let f = forwarder(&h);
        let live = deltas(None);
        let stamped = deltas(Some(HOST));
        for (raw, stamped) in live.into_iter().zip(stamped) {
            let via_satellite = f.reply(raw).expect("the satellite answers");
            let via_primary = outbound(PeerTrust::Paired, stamped, &h.sensitive.for_devices())
                .expect("the primary sends a paired device the frame");
            assert_eq!(without_host(&via_primary), without_host(&via_satellite));
            let text = serde_json::to_string(&via_primary).unwrap();
            assert!(!text.contains(&aws_key()));
            assert!(!text.contains(&bearer()));
        }
    }

    #[test]
    fn an_unstamped_frame_to_a_paired_device_is_trimmed_too() {
        let h = H::new(on());
        let out = outbound(
            PeerTrust::Paired,
            snapshot(None),
            &h.sensitive.for_devices(),
        )
        .expect("sent");
        let text = serde_json::to_string(&out).unwrap();
        assert!(text.contains(AWS_MARKER));
        assert!(!text.contains(&aws_key()));
        assert!(!text.contains(&bearer()));
    }

    #[test]
    fn a_paired_device_is_sent_at_most_twenty_turns_in_a_snapshot() {
        let h = H::new(on());
        let turns = (0..30)
            .map(|i| Turn {
                id: format!("t{i}"),
                user_input: "hi".into(),
                timestamp: None,
                blocks: vec![TurnBlock::text("ok")],
                is_complete: true,
                origin: None,
                user_parts: Vec::new(),
                sent_from: None,
                image_count: 0,
            })
            .collect();
        let msg = ServerMsg::SessionTurns {
            tag: "cody-1".into(),
            turns,
            host: None,
        };
        match outbound(PeerTrust::Paired, msg, &h.sensitive.for_devices()) {
            Some(ServerMsg::SessionTurns { turns, .. }) => {
                assert_eq!(turns.len(), crate::ipc::chat_safe::CHAT_MAX_TURNS);
                assert_eq!(turns.last().unwrap().id, "t29", "the newest turns are kept");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_local_peer_is_sent_the_frame_unchanged_and_a_paired_device_is_not() {
        let h = H::new(on());
        let tags = h.sensitive.for_devices();
        let frames = std::iter::once(snapshot(Some(HOST))).chain(deltas(Some(HOST)));
        for msg in frames {
            let before = serde_json::to_string(&msg).unwrap();
            for trust in [PeerTrust::OperatorApp, PeerTrust::LocalOther] {
                let out = outbound(trust, msg.clone(), &tags).expect("a local peer is sent it");
                assert_eq!(serde_json::to_string(&out).unwrap(), before, "{trust:?}");
                assert!(before.contains(&aws_key()), "control: the secret is in it");
            }
            let paired = outbound(PeerTrust::Paired, msg, &tags).expect("sent");
            let paired = serde_json::to_string(&paired).unwrap();
            assert_ne!(paired, before);
            assert!(!paired.contains(&aws_key()));
        }
    }

    #[test]
    fn a_pane_frame_reaches_a_paired_device_byte_for_byte() {
        let h = H::new(on());
        let tags = h.sensitive.for_devices();
        assert!(!tags.tag_is_sensitive("cody-1"), "control: an ordinary tag");
        let msg = ServerMsg::PaneContent {
            tag: "cody-1".into(),
            pane_id: "notes".into(),
            content: PaneContentWire::Text {
                text: format!("pane text with {}", json!("anything")),
            },
            freshness: None,
            address: None,
            author: None,
        };
        let before = serde_json::to_string(&msg).unwrap();
        let out = outbound(PeerTrust::Paired, msg, &tags).expect("a pane frame is sent");
        assert_eq!(serde_json::to_string(&out).unwrap(), before);
    }
}
