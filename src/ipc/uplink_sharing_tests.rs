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
    fn what_the_raw_registry_withheld_for_teri_and_fred_is_still_withheld() {
        let h = H::new(on());
        let mut f = forwarder(&h.sensitive, true);
        for tag in ["fred", "teri", "huey", "teri-picks"] {
            assert!(f.publish(perri_state(tag)).is_none(), "{tag}");
        }
    }
}
