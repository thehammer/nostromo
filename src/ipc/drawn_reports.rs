//! A renderer's report that it drew a version of a pane's described interface
//! (A2UI adoption PRD, Observe), and where it is recorded.
//!
//! The daemon broadcasting a described interface is not a person seeing it. A
//! Mac window or a paired phone says `DescribedInterfaceDrawn { tag, pane_id,
//! window_id, version, errors }` once it has applied a version to a pane it has
//! materialised; `nostromo.get_render_state` then reports, per renderer, the
//! version drawn and its error count. A renderer that never reported is unknown,
//! never drawn.
//!
//! Who may send it:
//!
//! * a **paired device** (`PeerTrust::Paired`, with a device id), at any tier and
//!   with no Act grant: [`dispatch`], called from the connection loop before the
//!   normal path. The renderer is recorded as `device:<device_id>/<window_id>`,
//!   the id taken from the connection, never from the frame. The report starts,
//!   answers, sends and injects nothing and changes only that device's own rows,
//!   so it is outside Act;
//! * the **verified Mac app**: [`from_local`], recorded as `<window_id>`;
//! * every other local process: ignored; TCP, routed and satellite peers are
//!   refused by `network_policy` / `satellite_allowed` before they get here.
//!
//! A report is fire-and-forget: a drop is never answered (a reply would be more
//! traffic for a flooder), stores nothing and changes nothing. Each drop has a
//! named [`DrawnDrop`] reason.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tracing::{debug, warn};

use super::device_hub::Dispatched;
use super::pane_registry::PaneRegistry;
use super::peer::{PeerTrust, SensitiveTags};
use super::protocol::ClientMsg;

/// Longest accepted `tag` (the Act tier's log tag bound), `pane_id`, `window_id`.
pub const TAG_MAX: usize = 256;
pub const PANE_ID_MAX: usize = 128;
pub const WINDOW_ID_MAX: usize = 64;

/// A renderer may report this many times in a burst, then this many per second.
pub const BURST: u64 = 120;
pub const REFILL_PER_SECOND: u64 = 20;

/// Distinct window ids one paired device / the Mac app may report for.
pub const DEVICE_WINDOWS_MAX: usize = 16;
pub const OPERATOR_WINDOWS_MAX: usize = 64;
/// Rows (tag, pane, window) one renderer identity may hold.
pub const ROWS_MAX: usize = 512;

/// How often a renderer's drops are warn-logged at most.
const WARN_EVERY: Duration = Duration::from_secs(60);

// A bucket holds millitokens so the refill is exact integer arithmetic: one
// report costs 1000, and one millisecond refills `REFILL_PER_SECOND`.
const COST: u64 = 1000;
const CAPACITY: u64 = BURST * COST;

/// Why a report was dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawnDrop {
    Oversize,
    RateLimited,
    TooManyRows,
    UnknownPane,
    NotReceivable,
    SensitiveFocus,
    FutureVersion,
    NotOperatorApp,
}

impl DrawnDrop {
    pub fn as_str(self) -> &'static str {
        match self {
            DrawnDrop::Oversize => "oversize",
            DrawnDrop::RateLimited => "rate_limited",
            DrawnDrop::TooManyRows => "too_many_rows",
            DrawnDrop::UnknownPane => "unknown_pane",
            DrawnDrop::NotReceivable => "not_receivable",
            DrawnDrop::SensitiveFocus => "sensitive_focus",
            DrawnDrop::FutureVersion => "future_version",
            DrawnDrop::NotOperatorApp => "not_operator_app",
        }
    }

    /// Drops a flooding or broken client causes: warn-logged, rate limited.
    fn is_abuse(self) -> bool {
        matches!(
            self,
            DrawnDrop::Oversize | DrawnDrop::RateLimited | DrawnDrop::TooManyRows
        )
    }
}

/// Who is reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RendererKind<'a> {
    /// A paired device, by the id the connection carries.
    Device(&'a str),
    /// The verified Mac app.
    OperatorApp,
}

/// The reporting connection.
#[derive(Debug, Clone, Copy)]
pub struct Renderer<'a> {
    pub kind: RendererKind<'a>,
    pub conn_key: &'a str,
}

/// What a renderer says it drew.
#[derive(Debug, Clone, Copy)]
pub struct Drawn<'a> {
    pub tag: &'a str,
    pub pane_id: &'a str,
    pub window_id: &'a str,
    pub version: u64,
    pub errors: u32,
}

/// The latest report of one renderer about one pane.
#[derive(Debug, Clone)]
pub struct InterfaceReport {
    pub version: u64,
    pub errors: u32,
    pub conn_key: String,
    /// The daemon's receive time (the message carries no clock).
    pub reported_at: chrono::DateTime<chrono::Utc>,
    identity: String,
    window: String,
}

/// One renderer's report as render state reads it.
#[derive(Debug, Clone)]
pub struct ReportRow {
    pub renderer: String,
    pub pane_id: String,
    pub version: u64,
    pub errors: u32,
    pub reported_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug)]
struct Bucket {
    millitokens: u64,
    at: Instant,
}

#[derive(Debug, Default)]
struct Warn {
    last: Option<Instant>,
    dropped: u64,
}

/// The reports, the rate buckets and the warn state. Not persisted.
#[derive(Debug, Default)]
pub struct DrawnReports {
    /// (renderer label, tag, pane) → latest report.
    reports: HashMap<(String, String, String), InterfaceReport>,
    /// Renderer identity → bucket.
    buckets: HashMap<String, Bucket>,
    warns: HashMap<String, Warn>,
    last_sweep: Option<Instant>,
}

impl DrawnReports {
    /// Take a token from `identity`'s bucket.
    pub fn take_token(&mut self, identity: &str, now: Instant) -> bool {
        self.sweep(now);
        let bucket = self.buckets.entry(identity.to_string()).or_insert(Bucket {
            millitokens: CAPACITY,
            at: now,
        });
        let elapsed_ms = now.saturating_duration_since(bucket.at).as_millis() as u64;
        bucket.millitokens = CAPACITY.min(
            bucket
                .millitokens
                .saturating_add(elapsed_ms.saturating_mul(REFILL_PER_SECOND)),
        );
        bucket.at = now;
        if bucket.millitokens >= COST {
            bucket.millitokens -= COST;
            true
        } else {
            false
        }
    }

    /// Whether `identity` may hold a row for `key`: an existing row always may
    /// (it updates); a new one only within the window and row bounds.
    pub fn admits_row(
        &self,
        key: &(String, String, String),
        identity: &str,
        window: &str,
        windows_max: usize,
    ) -> bool {
        if self.reports.contains_key(key) {
            return true;
        }
        let mut rows = 0usize;
        let mut windows: HashSet<&str> = HashSet::new();
        for report in self.reports.values().filter(|r| r.identity == identity) {
            rows += 1;
            windows.insert(report.window.as_str());
        }
        rows < ROWS_MAX && (windows.contains(window) || windows.len() < windows_max)
    }

    /// Count a drop and warn at most once a minute per identity.
    pub fn note_drop(&mut self, identity: &str, label: &str, reason: DrawnDrop, now: Instant) {
        if !reason.is_abuse() {
            return;
        }
        let warn_state = self.warns.entry(identity.to_string()).or_default();
        warn_state.dropped += 1;
        let due = warn_state
            .last
            .is_none_or(|last| now.saturating_duration_since(last) >= WARN_EVERY);
        if due {
            warn!(
                renderer = label,
                reason = reason.as_str(),
                dropped = warn_state.dropped,
                "described interface reports dropped"
            );
            warn_state.last = Some(now);
            warn_state.dropped = 0;
        }
    }

    /// Latest report wins. Logs once when a version first shows errors.
    #[allow(clippy::too_many_arguments)]
    pub fn insert(
        &mut self,
        key: (String, String, String),
        identity: &str,
        window: &str,
        conn_key: &str,
        version: u64,
        errors: u32,
        now: chrono::DateTime<chrono::Utc>,
    ) {
        let already_logged = self
            .reports
            .get(&key)
            .is_some_and(|prev| prev.version == version && prev.errors > 0);
        if errors > 0 && !already_logged {
            warn!(
                tag = key.1.as_str(),
                pane = key.2.as_str(),
                version,
                errors,
                renderer = key.0.as_str(),
                "renderer reported errors drawing a described interface"
            );
        }
        self.reports.insert(
            key,
            InterfaceReport {
                version,
                errors,
                conn_key: conn_key.to_string(),
                reported_at: now,
                identity: identity.to_string(),
                window: window.to_string(),
            },
        );
    }

    /// Drop what `conn_key` reported.
    pub fn prune_conn(&mut self, conn_key: &str) {
        self.reports.retain(|_, r| r.conn_key != conn_key);
    }

    /// Keep only the reports whose (tag, pane) still `holds_content`.
    pub fn retain_content(&mut self, holds_content: impl Fn(&str, &str) -> bool) {
        self.reports
            .retain(|(_, tag, pane), _| holds_content(tag, pane));
    }

    /// Every report about `tag`, sorted by renderer then pane.
    pub fn rows_for_tag(&self, tag: &str) -> Vec<ReportRow> {
        let mut rows: Vec<ReportRow> = self
            .reports
            .iter()
            .filter(|((_, t, _), _)| t == tag)
            .map(|((renderer, _, pane), r)| ReportRow {
                renderer: renderer.clone(),
                pane_id: pane.clone(),
                version: r.version,
                errors: r.errors,
                reported_at: r.reported_at,
            })
            .collect();
        rows.sort_by(|a, b| (&a.renderer, &a.pane_id).cmp(&(&b.renderer, &b.pane_id)));
        rows
    }

    /// Age out idle buckets (full again) and spent warn state, at most once a
    /// minute, so a revoked or gone device leaves nothing behind.
    fn sweep(&mut self, now: Instant) {
        if self
            .last_sweep
            .is_some_and(|last| now.saturating_duration_since(last) < WARN_EVERY)
        {
            return;
        }
        self.last_sweep = Some(now);
        self.buckets.retain(|_, b| {
            let elapsed_ms = now.saturating_duration_since(b.at).as_millis() as u64;
            b.millitokens
                .saturating_add(elapsed_ms.saturating_mul(REFILL_PER_SECOND))
                < CAPACITY
        });
        self.warns.retain(|_, w| {
            w.dropped > 0
                || w.last
                    .is_some_and(|last| now.saturating_duration_since(last) < WARN_EVERY)
        });
    }

    #[cfg(test)]
    pub fn bucket_count(&self) -> usize {
        self.buckets.len()
    }
}

/// The pre-dispatch hook for a paired device's report. Handles
/// `DescribedInterfaceDrawn` for `(Paired, Some(device_id))` only, whether it is
/// recorded or dropped (it never falls through to the refusal path); returns
/// `NotHandled` for everything else. The device id comes from the connection.
pub fn dispatch(
    msg: &ClientMsg,
    trust: PeerTrust,
    ws_device: Option<&str>,
    conn_key: &str,
    sensitive: &SensitiveTags,
    registry: Option<&Arc<Mutex<PaneRegistry>>>,
    now: Instant,
) -> Dispatched {
    let (PeerTrust::Paired, Some(device_id)) = (trust, ws_device) else {
        return Dispatched::NotHandled;
    };
    let ClientMsg::DescribedInterfaceDrawn {
        tag,
        pane_id,
        window_id,
        version,
        errors,
    } = msg
    else {
        return Dispatched::NotHandled;
    };
    let Some(registry) = registry else {
        return Dispatched::Handled;
    };
    let who = Renderer {
        kind: RendererKind::Device(device_id),
        conn_key,
    };
    let drawn = Drawn {
        tag,
        pane_id,
        window_id,
        version: *version,
        errors: *errors,
    };
    let _ = record(&mut registry.lock().unwrap(), &who, &drawn, sensitive, now);
    Dispatched::Handled
}

/// The Mac app's report (`handle_client_msg`). From any other local process it
/// is ignored with `NotOperatorApp`.
#[allow(clippy::too_many_arguments)]
pub fn from_local(
    trust: PeerTrust,
    conn_key: &str,
    drawn: &Drawn<'_>,
    sensitive: &SensitiveTags,
    registry: Option<&Arc<Mutex<PaneRegistry>>>,
    now: Instant,
) -> Result<(), DrawnDrop> {
    if trust != PeerTrust::OperatorApp {
        debug!(
            ?trust,
            reason = DrawnDrop::NotOperatorApp.as_str(),
            "described interface report ignored"
        );
        return Err(DrawnDrop::NotOperatorApp);
    }
    let Some(registry) = registry else {
        return Ok(());
    };
    let who = Renderer {
        kind: RendererKind::OperatorApp,
        conn_key,
    };
    record(&mut registry.lock().unwrap(), &who, drawn, sensitive, now)
}

fn record(
    reg: &mut PaneRegistry,
    who: &Renderer<'_>,
    drawn: &Drawn<'_>,
    sensitive: &SensitiveTags,
    now: Instant,
) -> Result<(), DrawnDrop> {
    let result = reg.record_interface_drawn(who, drawn, sensitive, now);
    if let Err(reason) = result {
        debug!(
            reason = reason.as_str(),
            renderer = %log_label(who, drawn.window_id),
            "described interface report dropped"
        );
    }
    result
}

/// The identity a renderer's rate and rows are counted under.
pub fn identity(who: &Renderer<'_>) -> String {
    match who.kind {
        RendererKind::Device(id) => format!("device:{id}"),
        RendererKind::OperatorApp => format!("conn:{}", who.conn_key),
    }
}

/// The label render state shows: `device:<id>/<window>` or the window id.
pub fn label(who: &Renderer<'_>, window_id: &str) -> String {
    match who.kind {
        RendererKind::Device(id) => format!("device:{id}/{window_id}"),
        RendererKind::OperatorApp => window_id.to_string(),
    }
}

/// A label for the log: the identity, and the window id cut short.
pub fn log_label(who: &Renderer<'_>, window_id: &str) -> String {
    let window: String = window_id.chars().take(32).collect();
    match who.kind {
        RendererKind::Device(id) => format!("device:{id}/{window:?}"),
        RendererKind::OperatorApp => format!("operator-app/{window:?}"),
    }
}

/// The size check: each field non-empty, within its bound, free of controls.
pub fn within_size(drawn: &Drawn<'_>) -> bool {
    [
        (drawn.tag, TAG_MAX),
        (drawn.pane_id, PANE_ID_MAX),
        (drawn.window_id, WINDOW_ID_MAX),
    ]
    .iter()
    .all(|(field, max)| {
        !field.is_empty() && field.len() <= *max && !field.chars().any(char::is_control)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::pane_registry::SplitPosition;
    use crate::ipc::protocol::PaneAuthor;
    use serde_json::json;

    const TAG: &str = "cody-1";

    fn author(local_only: bool) -> PaneAuthor {
        PaneAuthor {
            tag: TAG.into(),
            local_only,
        }
    }

    fn registry_with_pane(local_only: bool) -> (Arc<Mutex<PaneRegistry>>, u64) {
        let mut reg = PaneRegistry::in_memory();
        reg.init_focus(TAG);
        reg.create_pane(TAG, "notes", SplitPosition::Right, "repl")
            .unwrap();
        reg.store_agent_snapshot(TAG, "notes", json!({"a": 1}), &author(local_only))
            .unwrap();
        let version = reg.agent_content_for(TAG, "notes").unwrap().version;
        (Arc::new(Mutex::new(reg)), version)
    }

    fn report(window: &str, version: u64, errors: u32) -> ClientMsg {
        ClientMsg::DescribedInterfaceDrawn {
            tag: TAG.into(),
            pane_id: "notes".into(),
            window_id: window.into(),
            version,
            errors,
        }
    }

    fn device_report(
        reg: &Arc<Mutex<PaneRegistry>>,
        device: &str,
        conn: &str,
        msg: &ClientMsg,
        now: Instant,
    ) -> Dispatched {
        dispatch(
            msg,
            PeerTrust::Paired,
            Some(device),
            conn,
            &SensitiveTags::default(),
            Some(reg),
            now,
        )
    }

    fn drawn<'a>(window: &'a str, version: u64) -> Drawn<'a> {
        Drawn {
            tag: TAG,
            pane_id: "notes",
            window_id: window,
            version,
            errors: 0,
        }
    }

    fn device(id: &str) -> Renderer<'_> {
        Renderer {
            kind: RendererKind::Device(id),
            conn_key: "c1",
        }
    }

    fn record_for(
        reg: &Arc<Mutex<PaneRegistry>>,
        who: &Renderer<'_>,
        d: &Drawn<'_>,
        now: Instant,
    ) -> Result<(), DrawnDrop> {
        reg.lock()
            .unwrap()
            .record_interface_drawn(who, d, &SensitiveTags::default(), now)
    }

    fn rows(reg: &Arc<Mutex<PaneRegistry>>) -> Vec<ReportRow> {
        reg.lock().unwrap().interface_reports_for_tag(TAG)
    }

    #[test]
    fn dispatch_handles_only_a_paired_devices_report() {
        let (reg, v) = registry_with_pane(false);
        let msg = report("main", v, 0);
        let sens = SensitiveTags::default();
        let now = Instant::now();
        for (trust, dev) in [
            (PeerTrust::Paired, None),
            (PeerTrust::Tcp, Some("d1")),
            (PeerTrust::Routed, Some("d1")),
            (PeerTrust::OperatorApp, Some("d1")),
            (PeerTrust::LocalOther, Some("d1")),
            (
                PeerTrust::Satellite {
                    admin: crate::ipc::devices::SatelliteAdmin::Off,
                },
                Some("d1"),
            ),
        ] {
            assert_eq!(
                dispatch(&msg, trust, dev, "c", &sens, Some(&reg), now),
                Dispatched::NotHandled,
                "{trust:?} {dev:?}"
            );
        }
        assert!(rows(&reg).is_empty());
        assert_eq!(
            dispatch(
                &ClientMsg::Ping,
                PeerTrust::Paired,
                Some("d1"),
                "c",
                &sens,
                Some(&reg),
                now
            ),
            Dispatched::NotHandled
        );
    }

    #[test]
    fn dispatch_handles_a_paired_report_whether_recorded_or_dropped() {
        let (reg, v) = registry_with_pane(false);
        let now = Instant::now();
        assert_eq!(
            device_report(&reg, "d1", "c1", &report("main", v, 0), now),
            Dispatched::Handled
        );
        assert_eq!(rows(&reg).len(), 1);
        // Future version: dropped, still handled.
        assert_eq!(
            device_report(&reg, "d1", "c1", &report("main", v + 5, 0), now),
            Dispatched::Handled
        );
        assert_eq!(rows(&reg)[0].version, v);
    }

    #[test]
    fn a_paired_device_is_recorded_under_its_own_id() {
        let (reg, v) = registry_with_pane(false);
        device_report(&reg, "d1", "c1", &report("main", v, 0), Instant::now());
        assert_eq!(rows(&reg)[0].renderer, "device:d1/main");
    }

    #[test]
    fn latest_report_wins() {
        let (reg, v) = registry_with_pane(false);
        let now = Instant::now();
        record_for(&reg, &device("d1"), &drawn("main", v), now).unwrap();
        let mut again = drawn("main", v);
        again.errors = 3;
        record_for(&reg, &device("d1"), &again, now).unwrap();
        let rows = rows(&reg);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].errors, 3);
    }

    #[test]
    fn reports_die_with_their_connection() {
        let (reg, v) = registry_with_pane(false);
        let now = Instant::now();
        record_for(&reg, &device("d1"), &drawn("main", v), now).unwrap();
        let other = Renderer {
            kind: RendererKind::Device("d2"),
            conn_key: "c2",
        };
        record_for(&reg, &other, &drawn("main", v), now).unwrap();
        reg.lock().unwrap().prune_rendered_shapes_for_conn("c1");
        let rows = rows(&reg);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].renderer, "device:d2/main");
    }

    #[test]
    fn a_reconnect_is_not_pruned_by_the_old_connections_close() {
        let (reg, v) = registry_with_pane(false);
        let now = Instant::now();
        record_for(&reg, &device("d1"), &drawn("main", v), now).unwrap();
        let again = Renderer {
            kind: RendererKind::Device("d1"),
            conn_key: "c9",
        };
        record_for(&reg, &again, &drawn("main", v), now).unwrap();
        reg.lock().unwrap().prune_rendered_shapes_for_conn("c1");
        assert_eq!(rows(&reg).len(), 1);
    }

    #[test]
    fn dropping_kept_content_drops_its_reports() {
        let (reg, v) = registry_with_pane(false);
        record_for(&reg, &device("d1"), &drawn("main", v), Instant::now()).unwrap();
        reg.lock().unwrap().drop_agent_content(TAG, "notes");
        assert!(rows(&reg).is_empty());
    }

    #[test]
    fn dropping_a_focus_content_drops_its_reports() {
        let (reg, v) = registry_with_pane(false);
        record_for(&reg, &device("d1"), &drawn("main", v), Instant::now()).unwrap();
        reg.lock().unwrap().drop_agent_content_for_tag(TAG);
        assert!(rows(&reg).is_empty());
    }

    // ── bounds: one per named reason ─────────────────────────────────────────

    #[test]
    fn oversize_fields_are_dropped_and_the_boundaries_accepted() {
        let (reg, v) = registry_with_pane(false);
        let now = Instant::now();
        let who = device("d1");
        let long_tag = "t".repeat(257);
        let long_pane = "p".repeat(129);
        let long_window = "w".repeat(65);
        let bad = [
            Drawn {
                tag: &long_tag,
                ..drawn("main", v)
            },
            Drawn {
                pane_id: &long_pane,
                ..drawn("main", v)
            },
            Drawn {
                window_id: &long_window,
                ..drawn("main", v)
            },
            Drawn {
                tag: "",
                ..drawn("main", v)
            },
            Drawn {
                pane_id: "",
                ..drawn("main", v)
            },
            drawn("", v),
            drawn("ma\nin", v),
            Drawn {
                tag: "a\u{7}b",
                ..drawn("main", v)
            },
        ];
        for d in &bad {
            assert_eq!(record_for(&reg, &who, d, now), Err(DrawnDrop::Oversize));
        }
        assert!(rows(&reg).is_empty());
        // The boundary values pass the size check (and then are unknown panes).
        let tag = "t".repeat(256);
        let pane = "p".repeat(128);
        let window = "w".repeat(64);
        let edge = Drawn {
            tag: &tag,
            pane_id: &pane,
            window_id: &window,
            version: 1,
            errors: 0,
        };
        assert_eq!(
            record_for(&reg, &who, &edge, now),
            Err(DrawnDrop::UnknownPane)
        );
        assert!(rows(&reg).is_empty());
    }

    #[test]
    fn the_rate_is_a_burst_of_120_then_20_a_second_per_device() {
        let (reg, v) = registry_with_pane(false);
        let t0 = Instant::now();
        let who = device("d1");
        for i in 0..120 {
            assert_eq!(record_for(&reg, &who, &drawn("main", v), t0), Ok(()), "{i}");
        }
        assert_eq!(
            record_for(&reg, &who, &drawn("main", v), t0),
            Err(DrawnDrop::RateLimited)
        );
        // A dropped report stores nothing: a different window is not recorded.
        assert_eq!(
            record_for(&reg, &who, &drawn("other", v), t0),
            Err(DrawnDrop::RateLimited)
        );
        assert_eq!(rows(&reg).len(), 1);
        // A second device is unaffected.
        assert_eq!(
            record_for(&reg, &device("d2"), &drawn("main", v), t0),
            Ok(())
        );
        // Reconnecting the same device does not refill the bucket.
        let reconnected = Renderer {
            kind: RendererKind::Device("d1"),
            conn_key: "c-new",
        };
        assert_eq!(
            record_for(&reg, &reconnected, &drawn("main", v), t0),
            Err(DrawnDrop::RateLimited)
        );
        let t1 = t0 + Duration::from_secs(1);
        for i in 0..20 {
            assert_eq!(record_for(&reg, &who, &drawn("main", v), t1), Ok(()), "{i}");
        }
        assert_eq!(
            record_for(&reg, &who, &drawn("main", v), t1),
            Err(DrawnDrop::RateLimited)
        );
    }

    #[test]
    fn a_17th_window_is_dropped_and_an_existing_row_still_updates() {
        let (reg, v) = registry_with_pane(false);
        let now = Instant::now();
        let who = device("d1");
        for w in 0..DEVICE_WINDOWS_MAX {
            let name = format!("w{w}");
            assert_eq!(record_for(&reg, &who, &drawn(&name, v), now), Ok(()));
        }
        assert_eq!(
            record_for(&reg, &who, &drawn("w16", v), now),
            Err(DrawnDrop::TooManyRows)
        );
        assert_eq!(rows(&reg).len(), 16);
        let mut update = drawn("w0", v);
        update.errors = 2;
        assert_eq!(record_for(&reg, &who, &update, now), Ok(()));
        let w0 = rows(&reg)
            .into_iter()
            .find(|r| r.renderer == "device:d1/w0")
            .unwrap();
        assert_eq!(w0.errors, 2);
    }

    #[test]
    fn the_513th_row_is_dropped() {
        let mut reg = PaneRegistry::in_memory();
        reg.init_focus(TAG);
        let mut panes = Vec::new();
        for i in 0..40 {
            let pane = format!("p{i}");
            reg.create_pane(TAG, &pane, SplitPosition::Right, "repl")
                .unwrap();
            reg.store_agent_snapshot(TAG, &pane, json!({"a": i}), &author(false))
                .unwrap();
            panes.push(pane);
        }
        let reg = Arc::new(Mutex::new(reg));
        let mut now = Instant::now();
        // Operator app: 64 windows allowed, so the 512-row cap is what bites.
        let who = Renderer {
            kind: RendererKind::OperatorApp,
            conn_key: "op",
        };
        let mut accepted = 0;
        let mut dropped = None;
        'outer: for w in 0..14 {
            let window = format!("w{w}");
            for pane in &panes {
                now += Duration::from_millis(100); // stay inside the rate
                let version = reg
                    .lock()
                    .unwrap()
                    .agent_content_for(TAG, pane)
                    .unwrap()
                    .version;
                let d = Drawn {
                    tag: TAG,
                    pane_id: pane,
                    window_id: &window,
                    version,
                    errors: 0,
                };
                match record_for(&reg, &who, &d, now) {
                    Ok(()) => accepted += 1,
                    Err(e) => {
                        dropped = Some(e);
                        break 'outer;
                    }
                }
            }
        }
        assert_eq!(accepted, ROWS_MAX);
        assert_eq!(dropped, Some(DrawnDrop::TooManyRows));
        assert_eq!(rows(&reg).len(), ROWS_MAX);
    }

    #[test]
    fn an_unknown_pane_is_dropped() {
        let (reg, v) = registry_with_pane(false);
        let d = Drawn {
            pane_id: "ghost",
            ..drawn("main", v)
        };
        assert_eq!(
            record_for(&reg, &device("d1"), &d, Instant::now()),
            Err(DrawnDrop::UnknownPane)
        );
        let d = Drawn {
            tag: "nobody",
            ..drawn("main", v)
        };
        assert_eq!(
            record_for(&reg, &device("d1"), &d, Instant::now()),
            Err(DrawnDrop::UnknownPane)
        );
        assert!(rows(&reg).is_empty());
    }

    #[test]
    fn a_local_only_pane_is_not_receivable_by_a_device() {
        let (reg, v) = registry_with_pane(true);
        assert_eq!(
            record_for(&reg, &device("d1"), &drawn("main", v), Instant::now()),
            Err(DrawnDrop::NotReceivable)
        );
        assert!(rows(&reg).is_empty());
        // The Mac app receives everything.
        let op = Renderer {
            kind: RendererKind::OperatorApp,
            conn_key: "op",
        };
        assert_eq!(
            record_for(&reg, &op, &drawn("0", v), Instant::now()),
            Ok(())
        );
    }

    #[test]
    fn an_author_focus_made_sensitive_after_the_push_is_not_receivable() {
        let (reg, v) = registry_with_pane(false);
        let sens = SensitiveTags::default();
        // The author's focus is sensitive, the pane's focus is another one.
        let _hold = sens.hold_sensitive("author-focus");
        let mut r = reg.lock().unwrap();
        let author = PaneAuthor {
            tag: "author-focus".into(),
            local_only: false,
        };
        r.store_agent_snapshot(TAG, "notes", json!({"a": 1}), &author)
            .unwrap();
        let v = r.agent_content_for(TAG, "notes").unwrap().version.max(v);
        let out = r.record_interface_drawn(&device("d1"), &drawn("main", v), &sens, Instant::now());
        assert_eq!(out, Err(DrawnDrop::NotReceivable));
        assert!(r.interface_reports_for_tag(TAG).is_empty());
    }

    #[test]
    fn a_sensitive_focus_is_dropped() {
        let (reg, v) = registry_with_pane(false);
        let sens = SensitiveTags::default();
        let _hold = sens.hold_sensitive(TAG);
        let out = reg.lock().unwrap().record_interface_drawn(
            &device("d1"),
            &drawn("main", v),
            &sens,
            Instant::now(),
        );
        assert_eq!(out, Err(DrawnDrop::SensitiveFocus));
        assert!(rows(&reg).is_empty());
    }

    #[test]
    fn a_version_the_daemon_never_sent_is_dropped() {
        let (reg, v) = registry_with_pane(false);
        assert_eq!(
            record_for(&reg, &device("d1"), &drawn("main", v + 1), Instant::now()),
            Err(DrawnDrop::FutureVersion)
        );
        assert_eq!(
            record_for(&reg, &device("d1"), &drawn("main", v), Instant::now()),
            Ok(())
        );
        assert_eq!(
            record_for(&reg, &device("d1"), &drawn("main", 0), Instant::now()),
            Ok(())
        );
    }

    #[test]
    fn another_local_process_is_not_the_operator_app() {
        let (reg, v) = registry_with_pane(false);
        let out = from_local(
            PeerTrust::LocalOther,
            "c",
            &drawn("0", v),
            &SensitiveTags::default(),
            Some(&reg),
            Instant::now(),
        );
        assert_eq!(out, Err(DrawnDrop::NotOperatorApp));
        assert!(rows(&reg).is_empty());
        let out = from_local(
            PeerTrust::OperatorApp,
            "c",
            &drawn("0", v),
            &SensitiveTags::default(),
            Some(&reg),
            Instant::now(),
        );
        assert_eq!(out, Ok(()));
        assert_eq!(rows(&reg)[0].renderer, "0");
    }

    #[test]
    fn the_abuse_warning_is_once_a_minute_per_identity_with_the_dropped_count() {
        #[derive(Clone)]
        struct Sink(Arc<Mutex<Vec<u8>>>);
        impl std::io::Write for Sink {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Sink {
            type Writer = Sink;
            fn make_writer(&'a self) -> Sink {
                self.clone()
            }
        }
        let buf = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_ansi(false)
            .without_time()
            .with_writer(Sink(Arc::clone(&buf)))
            .finish();
        let (reg, v) = registry_with_pane(false);
        let t0 = Instant::now();
        tracing::subscriber::with_default(subscriber, || {
            let who = device("d1");
            for _ in 0..125 {
                let _ = record_for(&reg, &who, &drawn("main", v), t0);
            }
            // Past the minute the first drop warns again, with the count since the last warning.
            let _ = record_for(
                &reg,
                &device("d2"),
                &Drawn {
                    tag: "t".repeat(300).as_str(),
                    ..drawn("main", v)
                },
                t0,
            );
            let later = t0 + Duration::from_secs(61);
            for _ in 0..30 {
                let _ = record_for(
                    &reg,
                    &who,
                    &Drawn {
                        tag: "",
                        ..drawn("main", v)
                    },
                    later,
                );
            }
        });
        let logs = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        let d1: Vec<&str> = logs.lines().filter(|l| l.contains("device:d1")).collect();
        assert_eq!(d1.len(), 2, "{logs}");
        assert!(
            d1[0].contains("dropped=1") && d1[0].contains("rate_limited"),
            "{}",
            d1[0]
        );
        assert!(
            d1[1].contains("dropped=5") && d1[1].contains("oversize"),
            "{}",
            d1[1]
        );
        let d2: Vec<&str> = logs.lines().filter(|l| l.contains("device:d2")).collect();
        assert_eq!(d2.len(), 1, "{logs}");
        assert!(!logs.contains("cody-1"), "no content: {logs}");
    }

    #[test]
    fn idle_buckets_age_out() {
        let (reg, v) = registry_with_pane(false);
        let t0 = Instant::now();
        record_for(&reg, &device("d1"), &drawn("main", v), t0).unwrap();
        assert_eq!(reg.lock().unwrap().drawn_bucket_count(), 1);
        let later = t0 + Duration::from_secs(120);
        record_for(&reg, &device("d2"), &drawn("main", v), later).unwrap();
        // d1's bucket was full again and swept; d2's is in use.
        assert_eq!(reg.lock().unwrap().drawn_bucket_count(), 1);
    }
}
