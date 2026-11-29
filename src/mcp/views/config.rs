//! The placement rules, as data (W5 — curated-agent-views, B10/D3).
//!
//! [`ViewPlacementConfig`] is the *entire* input the placement engine has
//! besides the current view state and the request. The PRD requires that
//! "placement rules are expressed as data resolvable from an on-disk override
//! … so changing them requires no rebuild", and names the signal that would
//! justify abandoning deterministic placement altogether: per-view-type
//! special cases accumulating in the rules. Keeping the rules in one small
//! serde type is what makes that signal observable — a rule that can't be said
//! here is a rule that has grown into code.
//!
//! ## Precedence
//!
//! [`load_from_dir`] checks `<dir>/views.yaml` first and falls back to the
//! compiled-in `src/mcp/views.yaml`, re-read on every call with no caching —
//! deliberately the same shape as [`crate::mcp::layout_schema::load_from_dir`],
//! so the two override stories are one story.

use std::path::{Path, PathBuf};

use super::PlacementError;

/// The compiled-in default rules. Only reached when no on-disk override
/// shadows them.
const COMPILED_IN: &str = include_str!("../views.yaml");

/// The whole rule set: which regions exist and what each view type's home is.
/// Hudson's [`hudson_core::placement::PlacementRules`], which is what the
/// engine reads; `views.yaml` is its YAML form.
///
/// `view(name)` is deliberately keyed on the *name* rather than on the
/// [`ViewType`] enum: an override that omits a type the binary knows about is
/// a configuration error the caller should see, not a silent fallback to a
/// compiled-in default the operator thought they had replaced.
///
/// [`ViewType`]: super::ViewType
pub use hudson_core::placement::PlacementRules as ViewPlacementConfig;
pub use hudson_core::placement::{EvictPolicy, RegionCreateRule, RegionRule, ViewRule};

/// Parse and validate a `views.yaml` document.
pub fn parse(yaml: &str) -> Result<ViewPlacementConfig, PlacementError> {
    let cfg: ViewPlacementConfig =
        serde_yaml::from_str(yaml).map_err(|e| PlacementError::InvalidConfig(e.to_string()))?;
    // Refused when the engine could only act on it by guessing: a view whose
    // home region isn't declared, a non-tabbed region with no pane id, a
    // tabbed region with no pane prefix, or a creation candidate whose split
    // isn't two-sided.
    cfg.validate()?;
    Ok(cfg)
}

/// Resolve the rules: an override at `<dir>/views.yaml` if present and
/// parseable, else the compiled-in default. Read fresh on every call.
///
/// A *present but malformed* override is an error rather than a silent
/// fallback — an operator who has edited the file wants to know their edit is
/// broken, and quietly reverting to the compiled-in rules would look exactly
/// like the edit having no effect.
pub fn load_from_dir(dir: &Path) -> Result<ViewPlacementConfig, PlacementError> {
    let override_path = dir.join("views.yaml");
    if let Ok(text) = std::fs::read_to_string(&override_path) {
        return parse(&text);
    }
    parse(COMPILED_IN)
}

/// Resolve the rules against the real `~/.nostromo` override directory.
pub fn load() -> Result<ViewPlacementConfig, PlacementError> {
    load_from_dir(&nostromo_dir())
}

/// `~/.nostromo`, the override directory `views.yaml` is looked up in.
pub fn nostromo_dir() -> PathBuf {
    dirs_next::home_dir()
        .unwrap_or_else(|| PathBuf::from("/tmp"))
        .join(".nostromo")
}

// ── tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    // ── 1. the compiled-in default ────────────────────────────────────────────

    #[test]
    fn the_compiled_in_default_parses_and_declares_one_tabbed_region() {
        let cfg = parse(COMPILED_IN).expect("compiled-in views.yaml must parse");
        assert_eq!(
            cfg.regions.keys().collect::<Vec<_>>(),
            vec!["detail"],
            "the queue is a tab of `detail`, not a region of its own"
        );
        assert!(cfg.regions["detail"].tabbed);
        assert_eq!(cfg.regions["detail"].tab_cap, Some(6));
        assert_eq!(
            cfg.regions["detail"].evict,
            Some(EvictPolicy::LeastRecentlyFocusedUnpinned)
        );
    }

    #[test]
    fn the_compiled_in_default_gives_every_v1_view_type_a_home_and_an_order() {
        let cfg = parse(COMPILED_IN).unwrap();
        for t in [
            "review_queue",
            "pr_conversation",
            "pr_diff",
            "ticket",
            "file",
        ] {
            assert_eq!(cfg.view(t).unwrap().region, "detail", "{t}");
        }
        let mut orders: Vec<u32> = cfg.views.values().map(|v| v.order).collect();
        orders.sort_unstable();
        orders.dedup();
        assert_eq!(orders.len(), cfg.views.len(), "orders must be distinct");
    }

    #[test]
    fn the_review_queue_has_a_fixed_pane_id_is_pinned_and_sorts_first() {
        let cfg = parse(COMPILED_IN).unwrap();
        let queue = cfg.view("review_queue").unwrap();
        assert_eq!(queue.pane.as_deref(), Some("queue"));
        assert!(
            queue.pinned,
            "the queue must always be reachable: never evicted"
        );
        let min_order = cfg.views.values().map(|v| v.order).min().unwrap();
        assert_eq!(queue.order, min_order, "the queue is the first tab");
        for t in ["pr_conversation", "pr_diff", "ticket", "file"] {
            let rule = cfg.view(t).unwrap();
            assert_eq!(rule.pane, None, "{t} gets generated detail.N ids");
            assert!(!rule.pinned, "{t}");
        }
    }

    #[test]
    fn the_compiled_in_default_declares_a_creation_path_for_every_region() {
        let cfg = parse(COMPILED_IN).unwrap();
        for (name, region) in &cfg.regions {
            assert!(
                !region.create.is_empty(),
                "region `{name}` must be creatable"
            );
        }
    }

    // ── 2. lookups ────────────────────────────────────────────────────────────

    #[test]
    fn an_undeclared_view_type_is_an_unknown_view_type_error() {
        let cfg = parse(COMPILED_IN).unwrap();
        assert!(matches!(
            cfg.view("activity").map_err(PlacementError::from),
            Err(PlacementError::UnknownViewType(t)) if t == "activity"
        ));
    }

    #[test]
    fn an_undeclared_region_is_an_unknown_region_error() {
        let cfg = parse(COMPILED_IN).unwrap();
        assert!(matches!(
            cfg.region("nowhere").map_err(PlacementError::from),
            Err(PlacementError::UnknownRegion(r)) if r == "nowhere"
        ));
    }

    // ── 3. validation ─────────────────────────────────────────────────────────

    #[test]
    fn a_view_naming_an_undeclared_region_is_refused() {
        let err = parse(
            "regions:\n  detail: { tabbed: true, pane_prefix: detail }\nviews:\n  file: { region: nope, order: 1 }\n",
        )
        .unwrap_err();
        assert_eq!(err.code(), "invalid_views_config");
    }

    #[test]
    fn an_untabbed_region_without_a_pane_id_is_refused() {
        let err = parse("regions:\n  queue: { tabbed: false }\nviews: {}\n").unwrap_err();
        assert_eq!(err.code(), "invalid_views_config");
    }

    #[test]
    fn a_tabbed_region_without_a_pane_prefix_is_refused() {
        let err = parse("regions:\n  detail: { tabbed: true }\nviews: {}\n").unwrap_err();
        assert_eq!(err.code(), "invalid_views_config");
    }

    #[test]
    fn a_create_rule_with_an_unrecognised_position_is_refused() {
        let err = parse(
            "regions:\n  detail:\n    tabbed: true\n    pane_prefix: detail\n    create:\n      - { relative_to: repl, position: sideways, ratios: [0.5, 0.5] }\nviews: {}\n",
        )
        .unwrap_err();
        assert_eq!(err.code(), "invalid_views_config");
    }

    #[test]
    fn a_create_rule_without_exactly_two_ratios_is_refused() {
        let err = parse(
            "regions:\n  detail:\n    tabbed: true\n    pane_prefix: detail\n    create:\n      - { relative_to: repl, position: split_above, ratios: [0.5] }\nviews: {}\n",
        )
        .unwrap_err();
        assert_eq!(err.code(), "invalid_views_config");
    }

    #[test]
    fn malformed_yaml_is_refused_rather_than_silently_defaulted() {
        assert_eq!(
            parse("regions: [not, a, map]\n").unwrap_err().code(),
            "invalid_views_config"
        );
    }

    // ── 4. override precedence ────────────────────────────────────────────────

    #[test]
    fn an_absent_override_directory_resolves_to_the_compiled_in_default() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            load_from_dir(dir.path()).unwrap(),
            parse(COMPILED_IN).unwrap()
        );
    }

    #[test]
    fn an_on_disk_override_wins_over_the_compiled_in_default() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("views.yaml"),
            "regions:\n  detail: { tabbed: true, pane_prefix: d, tab_cap: 2 }\nviews:\n  file: { region: detail, order: 0 }\n",
        )
        .unwrap();
        let cfg = load_from_dir(dir.path()).unwrap();
        assert_eq!(cfg.regions["detail"].tab_cap, Some(2));
        assert!(!cfg.views.contains_key("review_queue"));
    }

    #[test]
    fn an_edited_override_takes_effect_on_the_next_call_with_no_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("views.yaml");
        let write = |cap: usize| {
            std::fs::write(
                &path,
                format!("regions:\n  detail: {{ tabbed: true, pane_prefix: d, tab_cap: {cap} }}\nviews:\n  file: {{ region: detail, order: 0 }}\n"),
            )
            .unwrap()
        };
        write(2);
        assert_eq!(
            load_from_dir(dir.path()).unwrap().regions["detail"].tab_cap,
            Some(2)
        );
        write(9);
        assert_eq!(
            load_from_dir(dir.path()).unwrap().regions["detail"].tab_cap,
            Some(9)
        );
    }

    #[test]
    fn a_present_but_malformed_override_is_an_error_not_a_silent_fallback() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("views.yaml"), "regions: 42\n").unwrap();
        assert_eq!(
            load_from_dir(dir.path()).unwrap_err().code(),
            "invalid_views_config"
        );
    }
}
