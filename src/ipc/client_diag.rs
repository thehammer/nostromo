//! A paired iPhone's or iPad's numbers-only performance snapshot, and where it
//! is kept (`docs/client-diagnostics.md`).
//!
//! A snapshot is aggregated numbers and closed values (S1-S9): no free text. The
//! phone sends `ClientDiagnosticsReport`; [`dispatch`] judges the sender (a
//! paired, active iPhone or iPad, by the id the connection carries), rate limits
//! it, validates the snapshot and stores it in [`ClientDiagStore`]: in memory,
//! the newest 12 per device, 8 devices, never on disk and never uplinked.
//! [`report_json`] is what `nostromo.get_client_diagnostics` and the CLI show.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::debug;

use super::device_hub::Dispatched;
use super::devices::{DeviceKind, DeviceRegistry, DeviceStanding};
use super::peer::PeerTrust;
use super::protocol::{ClientMsg, ServerMsg};

/// Newest snapshots kept per device, devices kept, the size cap, series and row bounds.
pub const HISTORY_PER_DEVICE: usize = 12;
pub const DEVICES_MAX: usize = 8;
/// A snapshot older than this is dropped on the next read or write.
pub const RETENTION: Duration = Duration::from_secs(60 * 60);
pub const SNAPSHOT_MAX_BYTES: usize = 32 * 1024;
pub const SERIES_MAX: usize = 300;
pub const RENDER_ROWS_MAX: usize = 16;
/// Burst of 3, one more every 20 s.
pub const BURST: u64 = 3;
pub const REFILL_SECS: u64 = 20;

const COST: u64 = 1000;
const CAPACITY: u64 = BURST * COST;
/// One millitoken per this many milliseconds (1000 millitokens per 20 s).
const REFILL_MS_PER_MILLITOKEN: u64 = REFILL_SECS * 1000 / COST;

/// The outcome a report is answered with (C2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientDiagOutcome {
    Stored,
    RateLimited,
    Oversize,
    Invalid,
    UnsupportedSchema,
    NotAllowed,
}

impl ClientDiagOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stored => "stored",
            Self::RateLimited => "rate_limited",
            Self::Oversize => "oversize",
            Self::Invalid => "invalid",
            Self::UnsupportedSchema => "unsupported_schema",
            Self::NotAllowed => "not_allowed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagReason {
    Periodic,
    Manual,
    /// Any other value: the snapshot is `invalid`.
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagThermal {
    Nominal,
    Fair,
    Serious,
    Critical,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagOsFamily {
    Ios,
    Ipados,
    #[default]
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagView {
    ChatContent,
    TranscriptRows,
    Composer,
    WaitingList,
    QueueList,
    FocusList,
    RootTabs,
    #[default]
    #[serde(other)]
    Other,
}

impl DiagView {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ChatContent => "chat_content",
            Self::TranscriptRows => "transcript_rows",
            Self::Composer => "composer",
            Self::WaitingList => "waiting_list",
            Self::QueueList => "queue_list",
            Self::FocusList => "focus_list",
            Self::RootTabs => "root_tabs",
            Self::Other => "other",
        }
    }
}

/// `app`: identifiers validated by pattern, else `"unknown"`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DiagApp {
    pub version: String,
    pub build: String,
    pub commit: String,
    pub dirty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DiagOs {
    pub family: DiagOsFamily,
    pub version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DiagDevice {
    pub model: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DiagState {
    pub thermal: DiagThermal,
    pub low_power: bool,
    pub memory_footprint_mb: u32,
    pub memory_available_mb: u32,
    pub foreground_s: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DiagMainThread {
    pub probes: u32,
    pub hangs_100ms: u32,
    pub hangs_250ms: u32,
    pub max_ms: u32,
    pub p50_ms: u32,
    pub p95_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DiagComposer {
    pub keystrokes: u32,
    pub frame_p50_ms: u32,
    pub frame_p95_ms: u32,
    pub frame_max_ms: u32,
    pub update_p95_ms: u32,
    pub update_max_ms: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DiagRender {
    pub view: DiagView,
    pub count: u32,
    pub peak_per_s: u32,
    pub mean_per_s_x10: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DiagSeries {
    pub hangs_100ms: Vec<u32>,
    pub main_max_ms: Vec<u32>,
    pub keystrokes: Vec<u32>,
    pub key_frame_max_ms: Vec<u32>,
    pub renders: Vec<u32>,
}

/// Every key is present on the wire, `null` when missing.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DiagMetricKit {
    pub period_h: Option<u32>,
    pub hang_count: Option<u32>,
    pub hang_max_ms: Option<u32>,
    pub hang_total_ms: Option<u32>,
    pub cpu_time_s: Option<u32>,
    pub launch_p50_ms: Option<u32>,
    pub resume_p50_ms: Option<u32>,
    pub scroll_hitch_ms_per_s: Option<u32>,
}

/// The snapshot (S1-S9). Decoding is lenient; [`ClientDiagSnapshot::validate`]
/// is the judge.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientDiagSnapshot {
    pub schema: u32,
    pub reason: DiagReason,
    pub window_s: u32,
    pub bucket_s: u32,
    pub app: DiagApp,
    pub os: DiagOs,
    pub device: DiagDevice,
    pub state: DiagState,
    pub main_thread: DiagMainThread,
    pub composer: DiagComposer,
    pub renders: Vec<DiagRender>,
    pub series: DiagSeries,
    pub metrickit: Option<DiagMetricKit>,
}

impl ClientDiagSnapshot {
    /// Judge and clean: identifiers that fail their pattern become `"unknown"`.
    /// Order of checks: `oversize` (re-serialized length), `unsupported_schema`,
    /// then `invalid` (unknown reason, `window_s` > 300, unequal or over-long
    /// series, more than 16 render rows).
    pub fn validate(&mut self) -> Result<(), ClientDiagOutcome> {
        // The size check is on what would be stored: unknown keys are already
        // gone, so only known (numeric) fields can make it large.
        let len = serde_json::to_vec(self).map_or(usize::MAX, |v| v.len());
        if len > SNAPSHOT_MAX_BYTES {
            return Err(ClientDiagOutcome::Oversize);
        }
        if self.schema != 1 {
            return Err(ClientDiagOutcome::UnsupportedSchema);
        }
        let series = [
            self.series.hangs_100ms.len(),
            self.series.main_max_ms.len(),
            self.series.keystrokes.len(),
            self.series.key_frame_max_ms.len(),
            self.series.renders.len(),
        ];
        if self.reason == DiagReason::Unknown
            || self.window_s > 300
            || series.iter().any(|n| *n != series[0] || *n > SERIES_MAX)
            || self.renders.len() > RENDER_ROWS_MAX
        {
            return Err(ClientDiagOutcome::Invalid);
        }
        clamp(&mut self.app.version, is_version);
        clamp(&mut self.app.build, is_build);
        clamp(&mut self.app.commit, is_commit);
        clamp(&mut self.os.version, is_version);
        clamp(&mut self.device.model, is_model);
        if self.app.commit == UNKNOWN {
            self.app.dirty = false;
        }
        Ok(())
    }
}

const UNKNOWN: &str = "unknown";

fn clamp(value: &mut String, valid: fn(&str) -> bool) {
    if !valid(value) {
        *value = UNKNOWN.to_string();
    }
}

/// `groups` dot-separated runs of ASCII digits; the first is at most
/// `first_max` digits, the rest at most `rest_max`.
fn dotted(s: &str, first_max: usize, rest_max: usize, max_groups: usize) -> bool {
    let groups: Vec<&str> = s.split('.').collect();
    groups.len() <= max_groups
        && groups.iter().enumerate().all(|(i, g)| {
            let max = if i == 0 { first_max } else { rest_max };
            (1..=max).contains(&g.len()) && g.bytes().all(|b| b.is_ascii_digit())
        })
}

fn is_version(s: &str) -> bool {
    s == UNKNOWN || dotted(s, 4, 4, 4)
}

fn is_build(s: &str) -> bool {
    s == UNKNOWN || dotted(s, 6, 4, 3)
}

fn is_commit(s: &str) -> bool {
    s == UNKNOWN
        || ((7..=40).contains(&s.len())
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
}

fn is_model(s: &str) -> bool {
    if s == UNKNOWN || s == "simulator" {
        return true;
    }
    let Some(rest) = s.strip_prefix("iPhone").or_else(|| s.strip_prefix("iPad")) else {
        return false;
    };
    let Some((major, minor)) = rest.split_once(',') else {
        return false;
    };
    let digits =
        |t: &str, max: usize| (1..=max).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_digit());
    digits(major, 3) && digits(minor, 2)
}

/// One stored snapshot with its receive time.
#[derive(Debug, Clone)]
pub struct StoredSnapshot {
    pub received_at: Instant,
    pub snapshot: ClientDiagSnapshot,
}

#[derive(Debug)]
struct DeviceEntry {
    device_id: String,
    /// Newest first.
    snapshots: VecDeque<StoredSnapshot>,
    last_reported: Instant,
}

/// A device's rate-limit bucket. Kept apart from the snapshots so a refused
/// report never creates (or evicts) a snapshot entry.
#[derive(Debug)]
struct Bucket {
    millitokens: u64,
    bucket_at: Instant,
}

#[derive(Debug, Default)]
struct Inner {
    devices: Vec<DeviceEntry>,
    buckets: HashMap<String, Bucket>,
}

/// The ring (C6): in memory only, 12 per device, 8 devices, an hour.
#[derive(Debug, Default)]
pub struct ClientDiagStore {
    inner: Mutex<Inner>,
}

impl ClientDiagStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Take a token from `device_id`'s bucket (burst 3, +1 per 20 s).
    pub fn take_token(&self, device_id: &str, now: Instant) -> bool {
        let mut inner = self.inner.lock().unwrap();
        let bucket = inner
            .buckets
            .entry(device_id.to_string())
            .or_insert(Bucket {
                millitokens: CAPACITY,
                bucket_at: now,
            });
        // Integer millitokens: one report costs 1000, 20 ms refills 1.
        let elapsed_ms = now.saturating_duration_since(bucket.bucket_at).as_millis() as u64;
        let refill = elapsed_ms / REFILL_MS_PER_MILLITOKEN;
        if bucket.millitokens + refill >= CAPACITY {
            bucket.millitokens = CAPACITY;
            bucket.bucket_at = now;
        } else {
            bucket.millitokens += refill;
            bucket.bucket_at += Duration::from_millis(refill * REFILL_MS_PER_MILLITOKEN);
        }
        if bucket.millitokens >= COST {
            bucket.millitokens -= COST;
            true
        } else {
            false
        }
    }

    /// Drop every snapshot received more than [`RETENTION`] before `now`.
    pub fn expire(&self, now: Instant) {
        self.inner.lock().unwrap().expire(now);
    }

    /// Forget a device entirely: its snapshots and its rate-limit bucket. Called
    /// when the device is revoked or unpairs.
    pub fn forget(&self, device_id: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.devices.retain(|d| d.device_id != device_id);
        inner.buckets.remove(device_id);
    }

    /// Store an already validated snapshot as the device's newest; evicts the
    /// device's 13th-oldest, and when a 9th device arrives the device that
    /// reported least recently.
    pub fn store(&self, device_id: &str, snapshot: ClientDiagSnapshot, now: Instant) {
        let mut inner = self.inner.lock().unwrap();
        inner.expire(now);
        let entry = inner.entry_mut(device_id, now);
        entry.last_reported = now;
        entry.snapshots.push_front(StoredSnapshot {
            received_at: now,
            snapshot,
        });
        entry.snapshots.truncate(HISTORY_PER_DEVICE);
    }

    /// A device's snapshots, newest first.
    pub fn snapshots_of(&self, device_id: &str) -> Vec<StoredSnapshot> {
        let inner = self.inner.lock().unwrap();
        inner
            .devices
            .iter()
            .find(|d| d.device_id == device_id)
            .map(|d| d.snapshots.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Device ids that hold a snapshot, sorted.
    pub fn device_ids(&self) -> Vec<String> {
        let inner = self.inner.lock().unwrap();
        let mut ids: Vec<String> = inner
            .devices
            .iter()
            .filter(|d| !d.snapshots.is_empty())
            .map(|d| d.device_id.clone())
            .collect();
        ids.sort();
        ids
    }
}

impl Inner {
    fn expire(&mut self, now: Instant) {
        for d in &mut self.devices {
            d.snapshots
                .retain(|s| now.saturating_duration_since(s.received_at) <= RETENTION);
        }
        self.devices.retain(|d| !d.snapshots.is_empty());
    }

    /// The device's entry, made (evicting the device that reported least
    /// recently when 8 are held) if it has none.
    fn entry_mut(&mut self, device_id: &str, now: Instant) -> &mut DeviceEntry {
        if let Some(i) = self.devices.iter().position(|d| d.device_id == device_id) {
            return &mut self.devices[i];
        }
        if self.devices.len() >= DEVICES_MAX {
            if let Some(oldest) = self
                .devices
                .iter()
                .enumerate()
                .min_by_key(|(_, d)| d.last_reported)
                .map(|(i, _)| i)
            {
                self.devices.swap_remove(oldest);
            }
        }
        self.devices.push(DeviceEntry {
            device_id: device_id.to_string(),
            snapshots: VecDeque::new(),
            last_reported: now,
        });
        self.devices.last_mut().unwrap()
    }
}

/// Ingest one report from device `device_id` of `kind` (None: not in the
/// registry), `active`: its standing is Active. Applies kind gate, rate limit,
/// size, schema and validation, stores, and returns the outcome. A drop stores
/// nothing. `byte_len` is the length of the frame as received, for the log.
pub fn ingest(
    store: &ClientDiagStore,
    device_id: &str,
    kind: Option<DeviceKind>,
    active: bool,
    mut snapshot: ClientDiagSnapshot,
    now: Instant,
) -> ClientDiagOutcome {
    if !active || !kind.is_some_and(|k| k.rules().may_report_diagnostics) {
        return ClientDiagOutcome::NotAllowed;
    }
    if !store.take_token(device_id, now) {
        return ClientDiagOutcome::RateLimited;
    }
    match snapshot.validate() {
        Ok(()) => {
            store.store(device_id, snapshot, now);
            ClientDiagOutcome::Stored
        }
        Err(outcome) => outcome,
    }
}

/// Whether `device_id` is a record in `registry` that has not been revoked or
/// unpaired. Only an active device's data is ever reported.
pub fn is_active(registry: &DeviceRegistry, device_id: &str) -> bool {
    matches!(registry.standing(device_id), Some(DeviceStanding::Active))
}

/// The pre-dispatch hook for a paired device's report. `Handled` for
/// `(Paired, Some(device_id))` and a `ClientDiagnosticsReport`, after sending
/// `ClientDiagnosticsResult` to `targeted_tx`; `NotHandled` otherwise.
pub fn dispatch(
    msg: &ClientMsg,
    trust: PeerTrust,
    ws_device: Option<&str>,
    registry: Option<&DeviceRegistry>,
    store: &ClientDiagStore,
    targeted_tx: &tokio::sync::mpsc::UnboundedSender<ServerMsg>,
    now: Instant,
) -> Dispatched {
    let (PeerTrust::Paired, Some(device_id)) = (trust, ws_device) else {
        return Dispatched::NotHandled;
    };
    let ClientMsg::ClientDiagnosticsReport { seq, snapshot } = msg else {
        return Dispatched::NotHandled;
    };
    let kind = registry.and_then(|r| r.kind_of(device_id));
    let active = registry.is_some_and(|r| is_active(r, device_id));
    let outcome = ingest(store, device_id, kind, active, (**snapshot).clone(), now);
    // The device id, the outcome and a length: never a value from the snapshot.
    debug!(
        device_id,
        outcome = outcome.as_str(),
        bytes = serde_json::to_vec(snapshot).map_or(0, |v| v.len()),
        "client diagnostics report"
    );
    let _ = targeted_tx.send(ServerMsg::ClientDiagnosticsResult { seq: *seq, outcome });
    Dispatched::Handled
}

/// A local peer's verbs, taken ahead of `handle_client_msg` where the hub is at
/// hand. `ClientDiagnosticsReport` from `OperatorApp`/`LocalOther` is answered
/// `not_allowed` and stores nothing; `ClientDiagnosticsGet` is answered with
/// `ClientDiagnosticsResp` (`report_json` with `registry`'s kinds, or
/// [`no_hub_json`] when `registry` is `None`). `NotHandled` for any other trust
/// or message, so a paired or network peer meets its refusal on the normal path.
pub fn handle_local(
    msg: &ClientMsg,
    trust: PeerTrust,
    registry: Option<&DeviceRegistry>,
    store: &ClientDiagStore,
    targeted_tx: &tokio::sync::mpsc::UnboundedSender<ServerMsg>,
    now: Instant,
) -> Dispatched {
    if !matches!(trust, PeerTrust::OperatorApp | PeerTrust::LocalOther) {
        return Dispatched::NotHandled;
    }
    match msg {
        ClientMsg::ClientDiagnosticsReport { seq, .. } => {
            let _ = targeted_tx.send(ServerMsg::ClientDiagnosticsResult {
                seq: *seq,
                outcome: ClientDiagOutcome::NotAllowed,
            });
            Dispatched::Handled
        }
        ClientMsg::ClientDiagnosticsGet {
            request_id,
            device,
            history,
        } => {
            let report = match registry {
                Some(r) => report_json(
                    store,
                    &|id| r.kind_of(id),
                    &|id| is_active(r, id),
                    device.as_deref(),
                    *history,
                    now,
                ),
                None => no_hub_json(),
            };
            let _ = targeted_tx.send(ServerMsg::ClientDiagnosticsResp {
                request_id: request_id.clone(),
                report,
            });
            Dispatched::Handled
        }
        _ => Dispatched::NotHandled,
    }
}

// ── verdicts ─────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ComposerVerdict {
    Insufficient,
    Ok,
    Sluggish,
    Slow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MainThreadVerdict {
    Ok,
    Hitching,
    Hanging,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Likely {
    Inconclusive,
    AppRerender,
    PhoneConstrained,
    AppMainThread,
    AppUnexplained,
    Healthy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdicts {
    pub composer_p95_ms: u32,
    pub composer: ComposerVerdict,
    pub main_thread_hangs_per_min: u32,
    pub main_thread: MainThreadVerdict,
    pub phone_constrained: bool,
    pub likely: Likely,
}

/// The pure verdict table (`docs/client-diagnostics.md`, "On the Mac").
pub fn verdicts(snapshot: &ClientDiagSnapshot) -> Verdicts {
    let s = snapshot;
    let composer_p95_ms = s.composer.frame_p95_ms;
    let composer = if s.composer.keystrokes < 10 {
        ComposerVerdict::Insufficient
    } else if composer_p95_ms <= 50 {
        ComposerVerdict::Ok
    } else if composer_p95_ms <= 120 {
        ComposerVerdict::Sluggish
    } else {
        ComposerVerdict::Slow
    };

    let per_min = |n: u32| -> u32 {
        let fg = u64::from(s.state.foreground_s.max(1));
        ((u64::from(n) * 60 * 2 + fg) / (2 * fg)) as u32
    };
    let hangs_per_min = per_min(s.main_thread.hangs_100ms);
    let main_thread = if hangs_per_min >= 3 || per_min(s.main_thread.hangs_250ms) >= 1 {
        MainThreadVerdict::Hanging
    } else if hangs_per_min == 0 {
        MainThreadVerdict::Ok
    } else {
        MainThreadVerdict::Hitching
    };

    let phone_constrained = matches!(
        s.state.thermal,
        DiagThermal::Serious | DiagThermal::Critical
    ) || s.state.low_power
        || s.state.memory_available_mb < 200;

    let composer_ok = composer == ComposerVerdict::Ok;
    let composer_slow = matches!(composer, ComposerVerdict::Sluggish | ComposerVerdict::Slow);
    let main_ok = main_thread == MainThreadVerdict::Ok;
    let rerender_peak = s
        .renders
        .iter()
        .filter(|r| matches!(r.view, DiagView::ChatContent | DiagView::TranscriptRows))
        .map(|r| r.peak_per_s)
        .max()
        .unwrap_or(0);
    let key_peak = s.series.keystrokes.iter().copied().max().unwrap_or(0);
    let likely = if composer == ComposerVerdict::Insufficient && main_ok {
        Likely::Inconclusive
    } else if composer_slow && rerender_peak > 0 && rerender_peak >= key_peak {
        Likely::AppRerender
    } else if phone_constrained && (!composer_ok || !main_ok) {
        Likely::PhoneConstrained
    } else if !main_ok {
        Likely::AppMainThread
    } else if !composer_ok {
        Likely::AppUnexplained
    } else {
        Likely::Healthy
    };

    Verdicts {
        composer_p95_ms,
        composer,
        main_thread_hangs_per_min: hangs_per_min,
        main_thread,
        phone_constrained,
        likely,
    }
}

// ── the read side ────────────────────────────────────────────────────────────

/// The value `nostromo.get_client_diagnostics` returns and the CLI prints with
/// `--json`. `kind_of` maps a device id to its kind and `is_active` says whether
/// it is still paired and unrevoked (both from the registry on a primary); a
/// device that is not active is never listed. Snapshots past [`RETENTION`] are
/// dropped first. Never includes a device's name. `now` is the injected clock.
pub fn report_json(
    store: &ClientDiagStore,
    kind_of: &dyn Fn(&str) -> Option<DeviceKind>,
    is_active: &dyn Fn(&str) -> bool,
    device_filter: Option<&str>,
    history: bool,
    now: Instant,
) -> Value {
    store.expire(now);
    let devices: Vec<Value> = store
        .device_ids()
        .iter()
        .filter(|id| is_active(id))
        .filter(|id| device_filter.is_none_or(|f| f == id.as_str()))
        .filter_map(|id| device_json(id, &store.snapshots_of(id), kind_of, history, now))
        .collect();
    json!({ "devices": devices, "note": NOTE })
}

fn device_json(
    id: &str,
    snapshots: &[StoredSnapshot],
    kind_of: &dyn Fn(&str) -> Option<DeviceKind>,
    history: bool,
    now: Instant,
) -> Option<Value> {
    let latest = snapshots.first()?;
    let snap = &latest.snapshot;
    let age = |at: Instant| now.saturating_duration_since(at).as_secs();
    let v = verdicts(snap);
    let mut device = json!({
        "device_id": id,
        "kind": kind_of(id).map_or(json!("unknown"), |k| json!(k)),
        "model": snap.device.model,
        "app": snap.app,
        "os": snap.os,
        "latest": {
            "age_s": age(latest.received_at),
            "reason": snap.reason,
            "snapshot": snap,
        },
        "verdicts": {
            "composer_p95_ms": v.composer_p95_ms,
            "composer": v.composer,
            "main_thread_hangs_per_min": v.main_thread_hangs_per_min,
            "main_thread": v.main_thread,
            "top_renders": top_renders_json(&snap.renders),
            "phone_constrained": v.phone_constrained,
            "likely": v.likely,
        },
    });
    if history {
        device["history"] = snapshots
            .iter()
            .map(|h| {
                json!({
                    "age_s": age(h.received_at),
                    "composer_p95_ms": h.snapshot.composer.frame_p95_ms,
                    "hangs_100ms": h.snapshot.main_thread.hangs_100ms,
                    "thermal": h.snapshot.state.thermal,
                })
            })
            .collect();
    }
    Some(device)
}

/// The three views that re-rendered fastest (by peak), busiest first.
fn top_renders_json(renders: &[DiagRender]) -> Vec<Value> {
    let mut top: Vec<&DiagRender> = renders.iter().collect();
    top.sort_by_key(|r| std::cmp::Reverse(r.peak_per_s));
    top.iter()
        .take(3)
        .map(|r| {
            json!({
                "view": r.view.as_str(),
                "peak_per_s": r.peak_per_s,
                "mean_per_s_x10": r.mean_per_s_x10,
            })
        })
        .collect()
}

/// The note when the daemon has no device hub.
pub const NOTE_NO_HUB: &str =
    "Client diagnostics are kept on the primary; this daemon has no device hub.";
/// The note on every report from a primary.
pub const NOTE: &str = "Numbers only, held in memory on this Mac for up to an hour; revoked or unpaired devices are never listed; send a fresh one from the phone: Settings > Performance > Send snapshot now.";

/// The value a daemon with no device hub returns: `devices: []` and [`NOTE_NO_HUB`].
pub fn no_hub_json() -> Value {
    json!({ "devices": [], "note": NOTE_NO_HUB })
}

/// The CLI's text for a report value: one line per device, then the verdict lines.
pub fn render_text(report: &Value) -> String {
    let text_of = |v: &Value| v.as_str().unwrap_or("?").to_string();
    let devices = report["devices"]
        .as_array()
        .map_or(&[][..], |d| d.as_slice());
    let mut out = String::new();
    for d in devices {
        let v = &d["verdicts"];
        let commit: String = text_of(&d["app"]["commit"]).chars().take(7).collect();
        out.push_str(&format!(
            "{} {}  app {} ({}) {}  {}  composer p95 {} ms ({})  hangs {}/min  thermal {}  likely: {}\n",
            text_of(&d["kind"]),
            text_of(&d["model"]),
            text_of(&d["app"]["version"]),
            text_of(&d["app"]["build"]),
            commit,
            age_text(d["latest"]["age_s"].as_u64().unwrap_or(0)),
            v["composer_p95_ms"],
            text_of(&v["composer"]),
            v["main_thread_hangs_per_min"],
            text_of(&d["latest"]["snapshot"]["state"]["thermal"]),
            text_of(&v["likely"]),
        ));
        let constrained = if v["phone_constrained"].as_bool().unwrap_or(false) {
            "yes"
        } else {
            "no"
        };
        out.push_str(&format!(
            "  composer {}, main thread {}, phone constrained: {constrained}\n",
            text_of(&v["composer"]),
            text_of(&v["main_thread"]),
        ));
        for r in v["top_renders"].as_array().into_iter().flatten() {
            let mean_x10 = r["mean_per_s_x10"].as_u64().unwrap_or(0);
            out.push_str(&format!(
                "  renders {}: peak {}/s, mean {}.{}/s\n",
                text_of(&r["view"]),
                r["peak_per_s"],
                mean_x10 / 10,
                mean_x10 % 10,
            ));
        }
        for h in d["history"].as_array().into_iter().flatten() {
            out.push_str(&format!(
                "  history {}: composer p95 {} ms, hangs {}, thermal {}\n",
                age_text(h["age_s"].as_u64().unwrap_or(0)),
                h["composer_p95_ms"],
                h["hangs_100ms"],
                text_of(&h["thermal"]),
            ));
        }
    }
    if devices.is_empty() {
        out.push_str(&text_of(&report["note"]));
        out.push('\n');
    }
    out
}

fn age_text(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs} sec ago"),
        60..=3599 => format!("{} min ago", secs / 60),
        _ => format!("{} h ago", secs / 3600),
    }
}

// ── tests ────────────────────────────────────────────────────────────────────
//
// The contract is `docs/client-diagnostics.md` and the job spec (CD1). Nothing
// here reaches into the store's or the ring's layout: only the public verbs.

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    const FULL: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/client_diag/snapshot-v1.json"
    ));
    const MINIMAL: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/client_diag/snapshot-v1-minimal.json"
    ));
    const REPORT_FRAME: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/client_diag/client-diagnostics-report.json"
    ));

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    /// A snapshot every verdict calls healthy, with 60 zeroed buckets.
    fn snap() -> ClientDiagSnapshot {
        ClientDiagSnapshot {
            schema: 1,
            reason: DiagReason::Periodic,
            window_s: 300,
            bucket_s: 5,
            app: DiagApp {
                version: "1.4".into(),
                build: "212".into(),
                commit: "81f40b0".into(),
                dirty: false,
            },
            os: DiagOs {
                family: DiagOsFamily::Ios,
                version: "18.2".into(),
            },
            device: DiagDevice {
                model: "iPhone17,2".into(),
            },
            state: DiagState {
                thermal: DiagThermal::Nominal,
                low_power: false,
                memory_footprint_mb: 300,
                memory_available_mb: 2000,
                foreground_s: 60,
            },
            main_thread: DiagMainThread::default(),
            composer: DiagComposer {
                keystrokes: 100,
                frame_p95_ms: 20,
                ..Default::default()
            },
            renders: vec![],
            series: DiagSeries {
                hangs_100ms: vec![0; 60],
                main_max_ms: vec![0; 60],
                keystrokes: vec![0; 60],
                key_frame_max_ms: vec![0; 60],
                renders: vec![0; 60],
            },
            metrickit: None,
        }
    }

    fn full() -> ClientDiagSnapshot {
        serde_json::from_str(FULL).unwrap()
    }

    fn row(view: DiagView, peak: u32) -> DiagRender {
        DiagRender {
            view,
            count: peak * 10,
            peak_per_s: peak,
            mean_per_s_x10: peak,
        }
    }

    fn with_series_len(s: &mut ClientDiagSnapshot, n: usize) {
        s.series = DiagSeries {
            hangs_100ms: vec![0; n],
            main_max_ms: vec![0; n],
            keystrokes: vec![0; n],
            key_frame_max_ms: vec![0; n],
            renders: vec![0; n],
        };
    }

    // ── golden: the Swift side's files decode into the Rust types ────────────

    #[test]
    fn the_swift_snapshot_fixtures_decode_and_encode_back_to_the_same_json() {
        for (name, text) in [("snapshot-v1", FULL), ("snapshot-v1-minimal", MINIMAL)] {
            let want: Value = serde_json::from_str(text).unwrap();
            let decoded: ClientDiagSnapshot = serde_json::from_str(text)
                .unwrap_or_else(|e| panic!("{name} does not decode: {e}"));
            assert_eq!(serde_json::to_value(&decoded).unwrap(), want, "{name}");
        }
    }

    #[test]
    fn the_swift_snapshot_fixtures_are_valid_and_unchanged_by_validation() {
        for text in [FULL, MINIMAL] {
            let mut s: ClientDiagSnapshot = serde_json::from_str(text).unwrap();
            let before = s.clone();
            assert_eq!(s.validate(), Ok(()));
            assert_eq!(s, before, "a clean snapshot is stored as it arrived");
        }
    }

    #[test]
    fn the_swift_report_frame_decodes_as_a_client_msg_and_encodes_back_to_the_same_json() {
        let want: Value = serde_json::from_str(REPORT_FRAME).unwrap();
        let msg: ClientMsg = serde_json::from_str(REPORT_FRAME).expect("a ClientMsg");
        match &msg {
            ClientMsg::ClientDiagnosticsReport { seq, snapshot } => {
                assert_eq!(*seq, 7);
                assert_eq!(**snapshot, full());
            }
            other => panic!("decoded as {other:?}"),
        }
        assert_eq!(serde_json::to_value(&msg).unwrap(), want);
    }

    #[test]
    fn decoding_discards_unknown_keys_at_every_level_and_reads_unknown_enum_values_as_the_fallback()
    {
        let mut v: Value = serde_json::from_str(FULL).unwrap();
        let want = v.clone();
        v["extra"] = json!("x");
        for k in [
            "app",
            "os",
            "device",
            "state",
            "main_thread",
            "composer",
            "series",
        ] {
            v[k]["host"] = json!("x");
        }
        v["renders"][0]["text"] = json!("x");
        v["metrickit"]["name"] = json!("x");
        let decoded: ClientDiagSnapshot = serde_json::from_value(v).unwrap();
        assert_eq!(serde_json::to_value(&decoded).unwrap(), want);

        let mut v: Value = serde_json::from_str(FULL).unwrap();
        v["state"]["thermal"] = json!("meltdown");
        v["os"]["family"] = json!("windows");
        v["renders"][0]["view"] = json!("secret_screen");
        v["reason"] = json!("whenever");
        let decoded: ClientDiagSnapshot = serde_json::from_value(v).unwrap();
        assert_eq!(decoded.state.thermal, DiagThermal::Unknown);
        assert_eq!(decoded.os.family, DiagOsFamily::Unknown);
        assert_eq!(decoded.renders[0].view, DiagView::Other);
        assert_eq!(decoded.reason, DiagReason::Unknown);
    }

    // ── validation (S1-S9) ───────────────────────────────────────────────────

    #[test]
    fn an_unsupported_schema_is_refused_as_such() {
        for schema in [0u32, 2, 99] {
            let mut s = snap();
            s.schema = schema;
            assert_eq!(
                s.validate(),
                Err(ClientDiagOutcome::UnsupportedSchema),
                "schema {schema}"
            );
        }
    }

    #[test]
    fn a_reason_the_daemon_does_not_know_is_invalid_and_both_known_ones_pass() {
        for reason in [DiagReason::Periodic, DiagReason::Manual] {
            let mut s = snap();
            s.reason = reason;
            assert_eq!(s.validate(), Ok(()));
        }
        let mut s = snap();
        s.reason = DiagReason::Unknown;
        assert_eq!(s.validate(), Err(ClientDiagOutcome::Invalid));
    }

    #[test]
    fn a_frame_with_no_reason_is_invalid_not_defaulted() {
        let mut s: ClientDiagSnapshot = serde_json::from_value(json!({"schema": 1})).unwrap();
        assert_eq!(s.validate(), Err(ClientDiagOutcome::Invalid));
    }

    #[test]
    fn a_window_over_300_seconds_is_invalid() {
        let mut ok = snap();
        ok.window_s = 300;
        assert_eq!(ok.validate(), Ok(()));
        let mut bad = snap();
        bad.window_s = 301;
        assert_eq!(bad.validate(), Err(ClientDiagOutcome::Invalid));
    }

    #[test]
    fn series_of_unequal_length_are_invalid() {
        let mut s = snap();
        s.series.renders.pop();
        assert_eq!(s.validate(), Err(ClientDiagOutcome::Invalid));
        let mut s = snap();
        s.series.hangs_100ms.push(0);
        assert_eq!(s.validate(), Err(ClientDiagOutcome::Invalid));
    }

    #[test]
    fn series_of_300_entries_pass_and_of_301_are_invalid() {
        let mut ok = snap();
        with_series_len(&mut ok, 300);
        assert_eq!(ok.validate(), Ok(()));
        let mut bad = snap();
        with_series_len(&mut bad, 301);
        assert_eq!(bad.validate(), Err(ClientDiagOutcome::Invalid));
    }

    #[test]
    fn sixteen_render_rows_pass_and_seventeen_are_invalid() {
        let mut ok = snap();
        ok.renders = vec![row(DiagView::Other, 1); 16];
        assert_eq!(ok.validate(), Ok(()));
        let mut bad = snap();
        bad.renders = vec![row(DiagView::Other, 1); 17];
        assert_eq!(bad.validate(), Err(ClientDiagOutcome::Invalid));
    }

    #[test]
    fn a_snapshot_over_32_kib_is_oversize_even_when_its_series_are_also_too_long() {
        let mut s = snap();
        with_series_len(&mut s, 1000);
        for series in [
            &mut s.series.hangs_100ms,
            &mut s.series.main_max_ms,
            &mut s.series.keystrokes,
            &mut s.series.key_frame_max_ms,
            &mut s.series.renders,
        ] {
            series.iter_mut().for_each(|v| *v = u32::MAX);
        }
        assert!(serde_json::to_vec(&s).unwrap().len() > SNAPSHOT_MAX_BYTES);
        assert_eq!(s.validate(), Err(ClientDiagOutcome::Oversize));
    }

    #[test]
    fn the_schema_is_judged_before_the_rest_of_the_snapshot() {
        let mut s = snap();
        s.schema = 2;
        s.reason = DiagReason::Unknown;
        s.window_s = 9999;
        assert_eq!(s.validate(), Err(ClientDiagOutcome::UnsupportedSchema));
    }

    #[test]
    fn a_missing_identifier_reads_as_unknown_and_the_snapshot_is_kept() {
        let mut s: ClientDiagSnapshot =
            serde_json::from_value(json!({"schema": 1, "reason": "periodic"})).unwrap();
        assert_eq!(s.validate(), Ok(()));
        assert_eq!(s.app.version, "unknown");
        assert_eq!(s.app.build, "unknown");
        assert_eq!(s.app.commit, "unknown");
        assert_eq!(s.os.version, "unknown");
        assert_eq!(s.device.model, "unknown");
    }

    /// Validate a snapshot after `set` changed one identifier; the identifier it left.
    fn cleaned(
        set: impl FnOnce(&mut ClientDiagSnapshot),
        get: fn(&ClientDiagSnapshot) -> String,
    ) -> String {
        let mut s = snap();
        set(&mut s);
        assert_eq!(
            s.validate(),
            Ok(()),
            "a bad identifier is clamped, not refused"
        );
        get(&s)
    }

    #[test]
    fn app_and_os_versions_keep_the_pattern_and_clamp_everything_else_to_unknown() {
        let good = [
            "1",
            "1.4",
            "12.34",
            "1.2.3",
            "1.2.3.4",
            "9999",
            "9999.9999.9999.9999",
            "18.2",
        ];
        let bad = [
            "",
            "1.",
            ".1",
            "v1.4",
            "1.4 beta",
            "1.2.3.4.5",
            "12345",
            "1.12345",
            "1..4",
            "-1",
            "1.4\n",
            " 1.4",
            "1,4",
            "CLIENTDIAG-MARKER-HOST studio",
            "one.two",
            "1.4-rc1",
        ];
        for v in good {
            assert_eq!(
                cleaned(|s| s.app.version = v.into(), |s| s.app.version.clone()),
                v
            );
            assert_eq!(
                cleaned(|s| s.os.version = v.into(), |s| s.os.version.clone()),
                v
            );
        }
        for v in bad {
            assert_eq!(
                cleaned(|s| s.app.version = v.into(), |s| s.app.version.clone()),
                "unknown",
                "app.version {v:?}"
            );
            assert_eq!(
                cleaned(|s| s.os.version = v.into(), |s| s.os.version.clone()),
                "unknown",
                "os.version {v:?}"
            );
        }
    }

    #[test]
    fn app_build_keeps_the_pattern_and_clamps_everything_else_to_unknown() {
        let good = ["1", "212", "999999", "212.1", "1.2.3", "999999.9999.9999"];
        let bad = [
            "",
            "1234567",
            "1.2.3.4",
            "1.12345",
            "212a",
            "b212",
            "1.",
            ".5",
            "Run the tests MARKER",
            "212 ",
        ];
        for v in good {
            assert_eq!(
                cleaned(|s| s.app.build = v.into(), |s| s.app.build.clone()),
                v,
                "{v}"
            );
        }
        for v in bad {
            assert_eq!(
                cleaned(|s| s.app.build = v.into(), |s| s.app.build.clone()),
                "unknown",
                "app.build {v:?}"
            );
        }
    }

    #[test]
    fn app_commit_is_seven_to_forty_lowercase_hex_characters_or_unknown() {
        let forty = "0123456789abcdef0123456789abcdef01234567";
        let good = ["81f40b0", "81f40b076db1", forty, "unknown"];
        // (A 10-digit number passes as a commit on purpose: docs/client-diagnostics.md,
        // "Commit exception". It is deliberately not listed either way.)
        let bad = [
            "",
            "81f40b",
            "81F40B0",
            "g1f40b0",
            "81f40b0 ",
            "81f40b0\n",
            "81f40b0-dirty",
            "CLIENTDIAG-MARKER-HOST studio",
            "someone@example.test",
        ];
        let too_long = format!("{forty}a");
        for v in good {
            assert_eq!(
                cleaned(|s| s.app.commit = v.into(), |s| s.app.commit.clone()),
                v,
                "{v}"
            );
        }
        for v in bad.iter().copied().chain([too_long.as_str()]) {
            assert_eq!(
                cleaned(|s| s.app.commit = v.into(), |s| s.app.commit.clone()),
                "unknown",
                "app.commit {v:?}"
            );
        }
    }

    #[test]
    fn device_model_is_an_iphone_or_ipad_identifier_or_simulator_or_unknown() {
        let good = [
            "iPhone17,2",
            "iPad14,3",
            "iPhone1,1",
            "iPhone100,12",
            "simulator",
            "unknown",
        ];
        let bad = [
            "",
            "iPhone",
            "iPhone17",
            "iPhone17,",
            "iPhone1000,1",
            "iPhone17,123",
            "iphone17,2",
            "Watch7,1",
            "AppleTV11,1",
            "Mac14,2",
            "iPhone17,2 ",
            "Sam's iPhone",
            "Simulator",
            "someone@example.test",
        ];
        for v in good {
            assert_eq!(
                cleaned(|s| s.device.model = v.into(), |s| s.device.model.clone()),
                v,
                "{v}"
            );
        }
        for v in bad {
            assert_eq!(
                cleaned(|s| s.device.model = v.into(), |s| s.device.model.clone()),
                "unknown",
                "device.model {v:?}"
            );
        }
    }

    // ── the token bucket ─────────────────────────────────────────────────────

    #[test]
    fn a_device_gets_a_burst_of_three_then_one_more_every_twenty_seconds() {
        let store = ClientDiagStore::new();
        let t0 = Instant::now();
        for i in 0..3 {
            assert!(store.take_token("dev-a", t0), "burst token {i}");
        }
        assert!(!store.take_token("dev-a", t0), "the fourth at once");
        assert!(
            !store.take_token("dev-a", t0 + secs(19)),
            "19 s is not enough"
        );
        assert!(
            store.take_token("dev-a", t0 + secs(20)),
            "+20 s allows one more"
        );
        assert!(!store.take_token("dev-a", t0 + secs(20)), "and only one");
        assert!(!store.take_token("dev-a", t0 + secs(39)));
        assert!(store.take_token("dev-a", t0 + secs(40)));
    }

    #[test]
    fn idle_time_never_banks_more_than_the_burst() {
        let store = ClientDiagStore::new();
        let t0 = Instant::now();
        for _ in 0..3 {
            assert!(store.take_token("dev-a", t0));
        }
        let later = t0 + secs(3600);
        for i in 0..3 {
            assert!(store.take_token("dev-a", later), "token {i} after an hour");
        }
        assert!(
            !store.take_token("dev-a", later),
            "an hour idle is still only a burst of three"
        );
    }

    #[test]
    fn one_devices_flood_does_not_spend_another_devices_tokens() {
        let store = ClientDiagStore::new();
        let t0 = Instant::now();
        while store.take_token("dev-flood", t0) {}
        for i in 0..3 {
            assert!(store.take_token("dev-calm", t0), "calm device token {i}");
        }
    }

    // ── the ring ─────────────────────────────────────────────────────────────

    fn tagged(n: u32) -> ClientDiagSnapshot {
        let mut s = snap();
        s.window_s = n;
        s
    }

    #[test]
    fn a_new_store_is_empty() {
        let store = ClientDiagStore::new();
        assert!(store.device_ids().is_empty());
        assert!(store.snapshots_of("anyone").is_empty());
    }

    #[test]
    fn a_device_that_only_took_a_token_holds_no_snapshot() {
        let store = ClientDiagStore::new();
        assert!(store.take_token("dev-a", Instant::now()));
        assert!(store.device_ids().is_empty());
        assert!(store.snapshots_of("dev-a").is_empty());
    }

    #[test]
    fn the_newest_snapshot_comes_first_with_its_receive_time() {
        let store = ClientDiagStore::new();
        let t0 = Instant::now();
        store.store("dev-a", tagged(1), t0);
        store.store("dev-a", tagged(2), t0 + secs(5));
        let got = store.snapshots_of("dev-a");
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].snapshot.window_s, 2);
        assert_eq!(got[0].received_at, t0 + secs(5));
        assert_eq!(got[1].snapshot.window_s, 1);
        assert_eq!(got[1].received_at, t0);
    }

    #[test]
    fn a_device_keeps_its_newest_twelve_snapshots() {
        let store = ClientDiagStore::new();
        let t0 = Instant::now();
        for n in 1..=15u32 {
            store.store("dev-a", tagged(n), t0 + secs(u64::from(n)));
        }
        let got: Vec<u32> = store
            .snapshots_of("dev-a")
            .iter()
            .map(|s| s.snapshot.window_s)
            .collect();
        assert_eq!(got, (4..=15).rev().collect::<Vec<u32>>());
        assert_eq!(HISTORY_PER_DEVICE, 12);
    }

    #[test]
    fn the_store_keeps_eight_devices_and_drops_the_one_that_reported_least_recently() {
        let store = ClientDiagStore::new();
        let t0 = Instant::now();
        for i in 1..=8u64 {
            store.store(&format!("dev-{i}"), tagged(1), t0 + secs(i));
        }
        assert_eq!(store.device_ids().len(), DEVICES_MAX);
        // dev-1 reports again, so dev-2 is now the one that reported least recently.
        store.store("dev-1", tagged(2), t0 + secs(10));
        store.store("dev-9", tagged(1), t0 + secs(11));
        let ids = store.device_ids();
        assert_eq!(ids.len(), 8, "{ids:?}");
        assert!(!ids.contains(&"dev-2".to_string()), "{ids:?}");
        assert!(ids.contains(&"dev-1".to_string()) && ids.contains(&"dev-9".to_string()));
        assert!(store.snapshots_of("dev-2").is_empty());
        assert_eq!(
            store.snapshots_of("dev-1").len(),
            2,
            "dev-1 kept its history"
        );
    }

    #[test]
    fn device_ids_are_sorted() {
        let store = ClientDiagStore::new();
        let t0 = Instant::now();
        for id in ["dev-c", "dev-a", "dev-b"] {
            store.store(id, tagged(1), t0);
        }
        assert_eq!(store.device_ids(), vec!["dev-a", "dev-b", "dev-c"]);
    }

    #[test]
    fn a_snapshot_is_kept_for_an_hour_then_gone_on_read_and_on_write() {
        let t0 = Instant::now();
        let store = ClientDiagStore::new();
        store.store("dev-a", tagged(1), t0);
        let at = |m: u64| report_json(&store, &kinds, &|_| true, None, false, t0 + secs(m * 60));
        assert_eq!(at(59)["devices"].as_array().unwrap().len(), 1);
        assert_eq!(
            at(60)["devices"].as_array().unwrap().len(),
            1,
            "exactly an hour old is kept"
        );
        assert!(at(61)["devices"].as_array().unwrap().is_empty());
        assert!(
            store.snapshots_of("dev-a").is_empty(),
            "dropped, not hidden"
        );

        // On write: only the old one of two goes.
        let store = ClientDiagStore::new();
        store.store("dev-a", tagged(1), t0);
        store.store("dev-a", tagged(2), t0 + secs(30 * 60));
        store.store("dev-a", tagged(3), t0 + secs(61 * 60));
        let kept: Vec<u32> = store
            .snapshots_of("dev-a")
            .iter()
            .map(|s| s.snapshot.window_s)
            .collect();
        assert_eq!(kept, vec![3, 2]);
    }

    #[test]
    fn a_refused_report_neither_creates_a_device_nor_evicts_another() {
        let t0 = Instant::now();
        let store = ClientDiagStore::new();
        for i in 1..=DEVICES_MAX as u64 {
            store.store(&format!("dev-{i}"), tagged(1), t0 + secs(i));
        }
        // A ninth phone: rate limited after its burst, and then invalid.
        let mut bad = snap();
        bad.schema = 2;
        for _ in 0..3 {
            ingest(
                &store,
                "dev-new",
                Some(DeviceKind::Iphone),
                true,
                bad.clone(),
                t0 + secs(20),
            );
        }
        let out = ingest(
            &store,
            "dev-new",
            Some(DeviceKind::Iphone),
            true,
            snap(),
            t0 + secs(20),
        );
        assert_eq!(out, ClientDiagOutcome::RateLimited);
        let ids = store.device_ids();
        assert_eq!(ids.len(), DEVICES_MAX, "{ids:?}");
        assert!(ids.contains(&"dev-1".to_string()), "{ids:?}");
        assert!(!ids.contains(&"dev-new".to_string()), "{ids:?}");
    }

    #[test]
    fn forgetting_a_device_drops_its_snapshots_and_leaves_the_others() {
        let t0 = Instant::now();
        let store = ClientDiagStore::new();
        store.store("dev-a", tagged(1), t0);
        store.store("dev-b", tagged(1), t0);
        store.forget("dev-a");
        assert_eq!(store.device_ids(), vec!["dev-b"]);
    }

    // ── revoked and unpaired devices ─────────────────────────────────────────

    fn hub_with_phone() -> (
        tempfile::TempDir,
        std::sync::Arc<super::super::device_hub::DeviceHub>,
        String,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let registry =
            std::sync::Arc::new(DeviceRegistry::load(dir.path().join("devices.json")).unwrap());
        let hub = super::super::device_hub::DeviceHub::new(
            registry,
            Duration::from_secs(300),
            "127.0.0.1".into(),
            1,
        );
        let phone = hub
            .registry()
            .redeem("iPhone", DeviceKind::Iphone, None, None)
            .unwrap();
        (dir, hub, phone.device_id)
    }

    fn reported_ids(hub: &super::super::device_hub::DeviceHub, t: Instant) -> Vec<String> {
        let r = hub.registry();
        let report = report_json(
            hub.client_diag(),
            &|id| r.kind_of(id),
            &|id| is_active(r, id),
            None,
            false,
            t,
        );
        report["devices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["device_id"].as_str().unwrap().to_string())
            .collect()
    }

    #[test]
    fn a_revoked_device_is_never_reported_and_its_data_is_cleared() {
        let (_d, hub, id) = hub_with_phone();
        let t0 = Instant::now();
        let reg = hub.registry();
        let out = ingest(
            hub.client_diag(),
            &id,
            reg.kind_of(&id),
            is_active(reg, &id),
            snap(),
            t0,
        );
        assert_eq!(out, ClientDiagOutcome::Stored);
        assert_eq!(reported_ids(&hub, t0), vec![id.clone()]);

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        hub.dispatch(
            &ClientMsg::DeviceRevoke {
                request_id: "r1".into(),
                device: id.clone(),
            },
            PeerTrust::LocalOther,
            None,
            "admin",
            &tx,
        );
        assert!(reported_ids(&hub, t0).is_empty());
        assert!(hub.client_diag().snapshots_of(&id).is_empty(), "purged");
        // Even data that slipped in after the revoke is not listed.
        hub.client_diag().store(&id, snap(), t0);
        assert!(reported_ids(&hub, t0).is_empty());
        // And a revoked device cannot report again.
        let out = ingest(
            hub.client_diag(),
            &id,
            reg.kind_of(&id),
            is_active(reg, &id),
            snap(),
            t0,
        );
        assert_eq!(out, ClientDiagOutcome::NotAllowed);
    }

    #[test]
    fn an_unpaired_device_is_never_reported_and_a_repaired_phone_starts_clean() {
        let (_d, hub, id) = hub_with_phone();
        let t0 = Instant::now();
        let reg = hub.registry();
        ingest(
            hub.client_diag(),
            &id,
            reg.kind_of(&id),
            is_active(reg, &id),
            snap(),
            t0,
        );
        hub.unpair_self(&id);
        assert!(reported_ids(&hub, t0).is_empty());
        assert!(hub.client_diag().snapshots_of(&id).is_empty(), "purged");

        let again = reg
            .redeem("iPhone", DeviceKind::Iphone, None, None)
            .unwrap();
        assert_ne!(again.device_id, id, "re-pairing is a fresh device id");
        assert!(reported_ids(&hub, t0).is_empty(), "nothing is resurrected");
    }

    // ── ingest: who may report, how often, and what is kept ──────────────────

    fn ingest_one(
        store: &ClientDiagStore,
        id: &str,
        kind: Option<DeviceKind>,
        active: bool,
        s: ClientDiagSnapshot,
        now: Instant,
    ) -> ClientDiagOutcome {
        ingest(store, id, kind, active, s, now)
    }

    #[test]
    fn an_active_iphone_or_ipad_report_is_stored_under_its_device_id() {
        for kind in [DeviceKind::Iphone, DeviceKind::Ipad] {
            let store = ClientDiagStore::new();
            let t0 = Instant::now();
            let out = ingest_one(&store, "dev-a", Some(kind), true, snap(), t0);
            assert_eq!(out, ClientDiagOutcome::Stored, "{kind:?}");
            let got = store.snapshots_of("dev-a");
            assert_eq!(got.len(), 1);
            assert_eq!(got[0].received_at, t0);
            assert_eq!(got[0].snapshot, snap());
        }
    }

    #[test]
    fn every_other_kind_standing_or_unknown_device_is_not_allowed_and_stores_nothing() {
        let cases: [(Option<DeviceKind>, bool); 7] = [
            (Some(DeviceKind::Watch), true),
            (Some(DeviceKind::AppleTv), true),
            (Some(DeviceKind::Unknown), true),
            (Some(DeviceKind::Satellite), true),
            (None, true),
            (Some(DeviceKind::Iphone), false),
            (Some(DeviceKind::Ipad), false),
        ];
        for (kind, active) in cases {
            let store = ClientDiagStore::new();
            let out = ingest_one(&store, "dev-a", kind, active, snap(), Instant::now());
            assert_eq!(
                out,
                ClientDiagOutcome::NotAllowed,
                "{kind:?} active={active}"
            );
            assert!(store.device_ids().is_empty(), "{kind:?} active={active}");
        }
    }

    #[test]
    fn a_report_that_fails_validation_is_answered_with_the_reason_and_stores_nothing() {
        let t0 = Instant::now();
        let mut bad_schema = snap();
        bad_schema.schema = 2;
        let mut bad_reason = snap();
        bad_reason.reason = DiagReason::Unknown;
        let mut oversize = snap();
        with_series_len(&mut oversize, 1000);
        oversize
            .series
            .renders
            .iter_mut()
            .for_each(|v| *v = u32::MAX);
        oversize
            .series
            .main_max_ms
            .iter_mut()
            .for_each(|v| *v = u32::MAX);
        oversize
            .series
            .hangs_100ms
            .iter_mut()
            .for_each(|v| *v = u32::MAX);
        oversize
            .series
            .keystrokes
            .iter_mut()
            .for_each(|v| *v = u32::MAX);
        oversize
            .series
            .key_frame_max_ms
            .iter_mut()
            .for_each(|v| *v = u32::MAX);
        for (s, want) in [
            (bad_schema, ClientDiagOutcome::UnsupportedSchema),
            (bad_reason, ClientDiagOutcome::Invalid),
            (oversize, ClientDiagOutcome::Oversize),
        ] {
            let store = ClientDiagStore::new();
            let out = ingest_one(&store, "dev-a", Some(DeviceKind::Iphone), true, s, t0);
            assert_eq!(out, want);
            assert!(store.device_ids().is_empty(), "{want:?} stored something");
        }
    }

    #[test]
    fn what_is_stored_is_the_cleaned_snapshot() {
        let store = ClientDiagStore::new();
        let mut s = snap();
        s.app.version = "someone@example.test".into();
        s.device.model = "Sam's iPhone".into();
        let out = ingest_one(
            &store,
            "dev-a",
            Some(DeviceKind::Iphone),
            true,
            s,
            Instant::now(),
        );
        assert_eq!(out, ClientDiagOutcome::Stored);
        let kept = &store.snapshots_of("dev-a")[0].snapshot;
        assert_eq!(kept.app.version, "unknown");
        assert_eq!(kept.device.model, "unknown");
    }

    #[test]
    fn the_fourth_report_in_a_burst_is_rate_limited_not_stored_and_twenty_seconds_allow_one_more() {
        let store = ClientDiagStore::new();
        let t0 = Instant::now();
        let go = |n: u64| {
            ingest_one(
                &store,
                "dev-a",
                Some(DeviceKind::Iphone),
                true,
                snap(),
                t0 + secs(n),
            )
        };
        assert_eq!(go(0), ClientDiagOutcome::Stored);
        assert_eq!(go(0), ClientDiagOutcome::Stored);
        assert_eq!(go(0), ClientDiagOutcome::Stored);
        assert_eq!(go(0), ClientDiagOutcome::RateLimited);
        assert_eq!(
            store.snapshots_of("dev-a").len(),
            3,
            "the limited one is not kept"
        );
        assert_eq!(go(19), ClientDiagOutcome::RateLimited);
        assert_eq!(go(20), ClientDiagOutcome::Stored);
        assert_eq!(store.snapshots_of("dev-a").len(), 4);
        assert_eq!(go(20), ClientDiagOutcome::RateLimited);
    }

    #[test]
    fn rate_limits_are_per_device() {
        let store = ClientDiagStore::new();
        let t0 = Instant::now();
        for _ in 0..3 {
            ingest_one(&store, "dev-a", Some(DeviceKind::Iphone), true, snap(), t0);
        }
        assert_eq!(
            ingest_one(&store, "dev-a", Some(DeviceKind::Iphone), true, snap(), t0),
            ClientDiagOutcome::RateLimited
        );
        assert_eq!(
            ingest_one(&store, "dev-b", Some(DeviceKind::Ipad), true, snap(), t0),
            ClientDiagOutcome::Stored
        );
    }

    // ── verdicts ─────────────────────────────────────────────────────────────

    #[test]
    fn composer_is_insufficient_below_ten_keystrokes_whatever_the_latency() {
        for (keys, p95) in [(0, 0), (9, 10), (9, 5000)] {
            let mut s = snap();
            s.composer.keystrokes = keys;
            s.composer.frame_p95_ms = p95;
            let v = verdicts(&s);
            assert_eq!(
                v.composer,
                ComposerVerdict::Insufficient,
                "{keys} keys, p95 {p95}"
            );
            assert_eq!(v.composer_p95_ms, p95, "the number is still reported");
        }
    }

    #[test]
    fn composer_is_ok_to_50_ms_sluggish_to_120_and_slow_above() {
        for (p95, want) in [
            (0, ComposerVerdict::Ok),
            (50, ComposerVerdict::Ok),
            (51, ComposerVerdict::Sluggish),
            (120, ComposerVerdict::Sluggish),
            (121, ComposerVerdict::Slow),
            (900, ComposerVerdict::Slow),
        ] {
            let mut s = snap();
            s.composer.keystrokes = 10;
            s.composer.frame_p95_ms = p95;
            let v = verdicts(&s);
            assert_eq!(v.composer, want, "p95 {p95}");
            assert_eq!(v.composer_p95_ms, p95);
        }
    }

    #[test]
    fn main_thread_hangs_per_minute_is_rounded_and_graded() {
        // (hangs_100ms, hangs_250ms, foreground_s, per minute, verdict)
        let cases = [
            (0, 0, 60, 0, MainThreadVerdict::Ok),
            (1, 0, 60, 1, MainThreadVerdict::Hitching),
            (2, 0, 60, 2, MainThreadVerdict::Hitching),
            (11, 0, 300, 2, MainThreadVerdict::Hitching),
            (3, 0, 60, 3, MainThreadVerdict::Hanging),
            (7, 0, 140, 3, MainThreadVerdict::Hanging),
            (14, 3, 287, 3, MainThreadVerdict::Hanging),
            (120, 0, 60, 120, MainThreadVerdict::Hanging),
            // No foreground time counts as one second, never a division by zero.
            (1, 0, 0, 60, MainThreadVerdict::Hanging),
        ];
        for (h100, h250, fg, per_min, want) in cases {
            let mut s = snap();
            s.main_thread.hangs_100ms = h100;
            s.main_thread.hangs_250ms = h250;
            s.state.foreground_s = fg;
            let v = verdicts(&s);
            assert_eq!(
                v.main_thread_hangs_per_min, per_min,
                "{h100}/{h250} in {fg}s"
            );
            assert_eq!(v.main_thread, want, "{h100}/{h250} in {fg}s");
        }
    }

    #[test]
    fn a_250_ms_hang_a_minute_is_hanging_however_few_100_ms_hangs_there_are() {
        let mut s = snap();
        s.state.foreground_s = 60;
        s.main_thread.hangs_100ms = 1;
        s.main_thread.hangs_250ms = 0;
        assert_eq!(verdicts(&s).main_thread, MainThreadVerdict::Hitching);
        s.main_thread.hangs_250ms = 1;
        assert_eq!(verdicts(&s).main_thread, MainThreadVerdict::Hanging);
        // 0.6 a minute rounds to 1.
        s.state.foreground_s = 100;
        assert_eq!(verdicts(&s).main_thread, MainThreadVerdict::Hanging);
    }

    #[test]
    fn the_phone_is_constrained_when_hot_in_low_power_or_short_of_memory() {
        for (thermal, low_power, mem, want) in [
            (DiagThermal::Nominal, false, 2000, false),
            (DiagThermal::Fair, false, 2000, false),
            (DiagThermal::Unknown, false, 2000, false),
            (DiagThermal::Serious, false, 2000, true),
            (DiagThermal::Critical, false, 2000, true),
            (DiagThermal::Nominal, true, 2000, true),
            (DiagThermal::Nominal, false, 199, true),
            (DiagThermal::Nominal, false, 200, false),
        ] {
            let mut s = snap();
            s.state.thermal = thermal;
            s.state.low_power = low_power;
            s.state.memory_available_mb = mem;
            assert_eq!(
                verdicts(&s).phone_constrained,
                want,
                "{thermal:?} low_power={low_power} available={mem} MB"
            );
        }
    }

    /// A snapshot whose composer is `slow`, with the keystroke series peaking at 5 a bucket.
    fn slow_composer() -> ClientDiagSnapshot {
        let mut s = snap();
        s.composer.keystrokes = 100;
        s.composer.frame_p95_ms = 200;
        s.series.keystrokes[3] = 5;
        s
    }

    fn hanging(s: &mut ClientDiagSnapshot) {
        s.state.foreground_s = 60;
        s.main_thread.hangs_100ms = 5;
    }

    fn constrained(s: &mut ClientDiagSnapshot) {
        s.state.thermal = DiagThermal::Serious;
    }

    #[test]
    fn likely_is_inconclusive_when_there_is_too_little_typing_and_the_main_thread_is_fine() {
        let mut s = snap();
        s.composer.keystrokes = 3;
        assert_eq!(verdicts(&s).likely, Likely::Inconclusive);
        // First rule wins over everything below it, constrained included.
        constrained(&mut s);
        assert_eq!(verdicts(&s).likely, Likely::Inconclusive);
    }

    #[test]
    fn likely_is_app_rerender_when_a_slow_composer_meets_a_chat_view_rendering_as_fast_as_typing() {
        let mut s = slow_composer();
        s.renders = vec![row(DiagView::ChatContent, 30)];
        assert_eq!(verdicts(&s).likely, Likely::AppRerender);
        // The transcript rows count the same way.
        s.renders = vec![row(DiagView::TranscriptRows, 10)];
        assert_eq!(verdicts(&s).likely, Likely::AppRerender);
        // Equal is enough.
        s.renders = vec![row(DiagView::ChatContent, 5)];
        assert_eq!(verdicts(&s).likely, Likely::AppRerender);
        // It beats a constrained phone and a hanging main thread.
        constrained(&mut s);
        hanging(&mut s);
        assert_eq!(verdicts(&s).likely, Likely::AppRerender);
    }

    #[test]
    fn a_hanging_main_thread_with_almost_no_typing_is_never_blamed_on_rerendering() {
        let mut s = snap();
        s.composer.keystrokes = 2;
        s.series.keystrokes[3] = 2;
        s.renders = vec![row(DiagView::ChatContent, 30)];
        hanging(&mut s);
        assert_eq!(verdicts(&s).composer, ComposerVerdict::Insufficient);
        assert_eq!(verdicts(&s).likely, Likely::AppMainThread);
        constrained(&mut s);
        assert_eq!(verdicts(&s).likely, Likely::PhoneConstrained);
    }

    #[test]
    fn an_empty_series_and_no_renders_read_inconclusive_not_rerender() {
        let mut s = snap();
        s.composer.keystrokes = 0;
        s.series.keystrokes = vec![];
        s.renders = vec![];
        assert_eq!(verdicts(&s).likely, Likely::Inconclusive);
        // A slow composer with no chat rendering at all is unexplained, not a re-render.
        let mut s = slow_composer();
        s.renders = vec![];
        s.series.keystrokes = vec![];
        assert_eq!(verdicts(&s).likely, Likely::AppUnexplained);
    }

    #[test]
    fn a_composer_view_rendering_a_lot_is_not_the_chat_rerendering() {
        let mut s = slow_composer();
        s.renders = vec![row(DiagView::Composer, 99), row(DiagView::ChatContent, 2)];
        assert_eq!(verdicts(&s).likely, Likely::AppUnexplained);
    }

    #[test]
    fn a_fine_composer_is_never_blamed_on_rerendering() {
        let mut s = snap();
        s.series.keystrokes[3] = 5;
        s.renders = vec![row(DiagView::ChatContent, 99)];
        assert_eq!(verdicts(&s).likely, Likely::Healthy);
    }

    #[test]
    fn likely_is_phone_constrained_when_the_phone_is_hot_and_something_is_slow() {
        let mut s = slow_composer();
        s.renders = vec![row(DiagView::ChatContent, 1)];
        constrained(&mut s);
        assert_eq!(verdicts(&s).likely, Likely::PhoneConstrained);
        // A main thread that is not ok counts as something slow too.
        let mut s = snap();
        constrained(&mut s);
        hanging(&mut s);
        assert_eq!(verdicts(&s).likely, Likely::PhoneConstrained);
        // An insufficient composer is not ok.
        let mut s = snap();
        s.composer.keystrokes = 2;
        s.series.keystrokes[3] = 5;
        s.renders = vec![row(DiagView::ChatContent, 1)];
        constrained(&mut s);
        hanging(&mut s);
        assert_eq!(verdicts(&s).likely, Likely::PhoneConstrained);
    }

    #[test]
    fn a_constrained_phone_with_nothing_slow_is_healthy() {
        let mut s = snap();
        constrained(&mut s);
        let v = verdicts(&s);
        assert!(v.phone_constrained);
        assert_eq!(v.likely, Likely::Healthy);
    }

    #[test]
    fn likely_is_app_main_thread_when_the_main_thread_is_not_ok_and_the_phone_is_fine() {
        let mut s = snap();
        hanging(&mut s);
        assert_eq!(verdicts(&s).likely, Likely::AppMainThread);
        let mut s = snap();
        s.state.foreground_s = 60;
        s.main_thread.hangs_100ms = 1;
        assert_eq!(verdicts(&s).main_thread, MainThreadVerdict::Hitching);
        assert_eq!(verdicts(&s).likely, Likely::AppMainThread);
        // An insufficient composer with a hanging main thread: rule 1 does not apply.
        let mut s = snap();
        s.composer.keystrokes = 2;
        s.series.keystrokes[3] = 5;
        s.renders = vec![row(DiagView::ChatContent, 1)];
        hanging(&mut s);
        assert_eq!(verdicts(&s).likely, Likely::AppMainThread);
    }

    #[test]
    fn likely_is_app_unexplained_when_the_composer_is_slow_and_nothing_else_is() {
        let mut s = slow_composer();
        s.renders = vec![row(DiagView::ChatContent, 1)];
        assert_eq!(verdicts(&s).likely, Likely::AppUnexplained);
        let mut s = slow_composer();
        s.composer.frame_p95_ms = 80; // sluggish
        s.renders = vec![row(DiagView::ChatContent, 1)];
        assert_eq!(verdicts(&s).composer, ComposerVerdict::Sluggish);
        assert_eq!(verdicts(&s).likely, Likely::AppUnexplained);
    }

    #[test]
    fn likely_is_healthy_when_everything_is_fine() {
        let v = verdicts(&snap());
        assert_eq!(v.composer, ComposerVerdict::Ok);
        assert_eq!(v.main_thread, MainThreadVerdict::Ok);
        assert!(!v.phone_constrained);
        assert_eq!(v.likely, Likely::Healthy);
    }

    #[test]
    fn the_swift_fixtures_get_the_verdicts_worked_out_by_hand() {
        // 143 keystrokes at p95 64 ms: sluggish. 14 hangs in 287 s: 3 a minute.
        // Low Power Mode and a serious thermal state. Chat rendering peaks at 30
        // a second against 5 keystrokes a bucket.
        let v = verdicts(&full());
        assert_eq!(v.composer_p95_ms, 64);
        assert_eq!(v.composer, ComposerVerdict::Sluggish);
        assert_eq!(v.main_thread_hangs_per_min, 3);
        assert_eq!(v.main_thread, MainThreadVerdict::Hanging);
        assert!(v.phone_constrained);
        assert_eq!(v.likely, Likely::AppRerender);

        // No keystrokes at all and nothing hanging.
        let v = verdicts(&serde_json::from_str::<ClientDiagSnapshot>(MINIMAL).unwrap());
        assert_eq!(v.composer, ComposerVerdict::Insufficient);
        assert_eq!(v.main_thread, MainThreadVerdict::Ok);
        assert_eq!(v.likely, Likely::Inconclusive);
    }

    // ── the report (what the MCP tool returns and `--json` prints) ───────────

    fn kinds(id: &str) -> Option<DeviceKind> {
        match id {
            "dev-a" => Some(DeviceKind::Iphone),
            "dev-b" => Some(DeviceKind::Ipad),
            _ => None,
        }
    }

    fn device_of<'a>(report: &'a Value, id: &str) -> &'a Value {
        report["devices"]
            .as_array()
            .expect("devices is an array")
            .iter()
            .find(|d| d["device_id"] == id)
            .unwrap_or_else(|| panic!("{id} is not in {report}"))
    }

    fn keys_of(v: &Value) -> Vec<String> {
        let mut k: Vec<String> = v.as_object().expect("an object").keys().cloned().collect();
        k.sort();
        k
    }

    #[test]
    fn an_empty_store_reports_no_devices_and_the_note() {
        let report = report_json(
            &ClientDiagStore::new(),
            &kinds,
            &|_| true,
            None,
            false,
            Instant::now(),
        );
        assert_eq!(report, json!({"devices": [], "note": NOTE}));
    }

    #[test]
    fn a_daemon_with_no_hub_says_so() {
        assert_eq!(no_hub_json(), json!({"devices": [], "note": NOTE_NO_HUB}));
        assert_ne!(NOTE, NOTE_NO_HUB, "the CLI tells them apart by the note");
    }

    #[test]
    fn a_device_is_reported_with_its_kind_its_latest_snapshot_and_its_verdicts() {
        let store = ClientDiagStore::new();
        let t0 = Instant::now();
        let older = {
            let mut s = full();
            s.reason = DiagReason::Periodic;
            s
        };
        store.store("dev-a", older, t0);
        store.store("dev-a", full(), t0 + secs(60));
        let report = report_json(
            &store,
            &kinds,
            &|_| true,
            None,
            false,
            t0 + Duration::from_millis(185_900),
        );
        assert_eq!(keys_of(&report), vec!["devices", "note"]);
        assert_eq!(report["note"], NOTE);
        let d = device_of(&report, "dev-a");
        assert_eq!(
            keys_of(d),
            vec![
                "app",
                "device_id",
                "kind",
                "latest",
                "model",
                "os",
                "verdicts"
            ],
            "no history key unless it was asked for; no name"
        );
        assert_eq!(d["kind"], "iphone");
        assert_eq!(d["model"], "iPhone17,2");
        assert_eq!(d["app"]["version"], "1.4");
        assert_eq!(d["app"]["build"], "212");
        assert!(d["app"]["commit"].as_str().unwrap().starts_with("81f40b0"));
        assert_eq!(d["os"]["family"], "ios");
        assert_eq!(d["os"]["version"], "18.2");

        // The newest one, aged in whole seconds from the injected clock.
        assert_eq!(d["latest"]["age_s"], 125);
        assert_eq!(d["latest"]["reason"], "manual");
        assert_eq!(
            d["latest"]["snapshot"],
            serde_json::to_value(full()).unwrap(),
            "the snapshot as stored"
        );

        let v = &d["verdicts"];
        assert_eq!(
            keys_of(v),
            vec![
                "composer",
                "composer_p95_ms",
                "likely",
                "main_thread",
                "main_thread_hangs_per_min",
                "phone_constrained",
                "top_renders"
            ]
        );
        assert_eq!(v["composer_p95_ms"], 64);
        assert_eq!(v["composer"], "sluggish");
        assert_eq!(v["main_thread_hangs_per_min"], 3);
        assert_eq!(v["main_thread"], "hanging");
        assert_eq!(v["phone_constrained"], true);
        assert_eq!(v["likely"], "app_rerender");
        assert_eq!(
            v["top_renders"],
            json!([
                {"view": "chat_content", "peak_per_s": 30, "mean_per_s_x10": 52},
                {"view": "transcript_rows", "peak_per_s": 12, "mean_per_s_x10": 28},
                {"view": "composer", "peak_per_s": 9, "mean_per_s_x10": 5},
            ])
        );
    }

    #[test]
    fn top_renders_are_the_three_busiest_views_by_peak() {
        let mut s = snap();
        s.renders = vec![
            row(DiagView::WaitingList, 4),
            row(DiagView::QueueList, 40),
            row(DiagView::Composer, 9),
            row(DiagView::RootTabs, 1),
            row(DiagView::FocusList, 22),
        ];
        let store = ClientDiagStore::new();
        let t0 = Instant::now();
        store.store("dev-a", s, t0);
        let report = report_json(&store, &kinds, &|_| true, None, false, t0);
        let top: Vec<(String, u64)> = device_of(&report, "dev-a")["verdicts"]["top_renders"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r["view"].as_str().unwrap().to_string(),
                    r["peak_per_s"].as_u64().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            top,
            vec![
                ("queue_list".to_string(), 40),
                ("focus_list".to_string(), 22),
                ("composer".to_string(), 9)
            ]
        );
    }

    #[test]
    fn history_is_present_only_when_asked_for_newest_first_and_at_most_twelve_rows() {
        let store = ClientDiagStore::new();
        let t0 = Instant::now();
        for n in 1..=14u32 {
            let mut s = snap();
            s.composer.frame_p95_ms = n;
            s.main_thread.hangs_100ms = n;
            s.state.thermal = if n % 2 == 0 {
                DiagThermal::Fair
            } else {
                DiagThermal::Nominal
            };
            store.store("dev-a", s, t0 + secs(u64::from(n) * 10));
        }
        let now = t0 + secs(200);

        let without = report_json(&store, &kinds, &|_| true, None, false, now);
        assert!(device_of(&without, "dev-a").get("history").is_none());

        let with = report_json(&store, &kinds, &|_| true, None, true, now);
        let history = device_of(&with, "dev-a")["history"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(history.len(), 12);
        assert_eq!(
            keys_of(&history[0]),
            vec!["age_s", "composer_p95_ms", "hangs_100ms", "thermal"]
        );
        // Newest first: n = 14 was stored at +140 s, so it is 60 s old; then 70 s, ...
        let ages: Vec<u64> = history
            .iter()
            .map(|r| r["age_s"].as_u64().unwrap())
            .collect();
        assert_eq!(ages, (0..12).map(|i| 60 + 10 * i).collect::<Vec<u64>>());
        let p95s: Vec<u64> = history
            .iter()
            .map(|r| r["composer_p95_ms"].as_u64().unwrap())
            .collect();
        assert_eq!(p95s, (3..=14).rev().collect::<Vec<u64>>());
        assert_eq!(history[0]["hangs_100ms"], 14);
        assert_eq!(history[0]["thermal"], "fair");
        assert_eq!(history[1]["thermal"], "nominal");
    }

    #[test]
    fn a_device_filter_restricts_the_report_to_that_device() {
        let store = ClientDiagStore::new();
        let t0 = Instant::now();
        store.store("dev-a", snap(), t0);
        store.store("dev-b", snap(), t0);
        let both = report_json(&store, &kinds, &|_| true, None, false, t0);
        assert_eq!(both["devices"].as_array().unwrap().len(), 2);
        assert_eq!(device_of(&both, "dev-b")["kind"], "ipad");

        let only_b = report_json(&store, &kinds, &|_| true, Some("dev-b"), false, t0);
        let devices = only_b["devices"].as_array().unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0]["device_id"], "dev-b");

        let nobody = report_json(&store, &kinds, &|_| true, Some("dev-zzz"), false, t0);
        assert_eq!(nobody["devices"], json!([]));
        assert_eq!(nobody["note"], NOTE);
    }

    // ── the CLI's text ───────────────────────────────────────────────────────

    /// A report for one iPhone whose newest snapshot is `age` seconds old.
    fn one_device_report(s: ClientDiagSnapshot, age: u64) -> Value {
        // Built from the device directly: a report at 2 hours would find the
        // snapshot expired, and these tests are about how an age reads.
        let t0 = Instant::now();
        let stored = [StoredSnapshot {
            received_at: t0,
            snapshot: s,
        }];
        let device = device_json("dev-a", &stored, &kinds, false, t0 + secs(age)).unwrap();
        json!({ "devices": [device], "note": NOTE })
    }

    /// Slow composer (180 ms), one hang a minute, nominal, chat rendering faster than typing.
    fn text_snapshot() -> ClientDiagSnapshot {
        let mut s = snap();
        s.app.commit = "81f40b076db1".into();
        s.composer.frame_p95_ms = 180;
        s.state.foreground_s = 60;
        s.main_thread.hangs_100ms = 1;
        s.series.keystrokes[3] = 3;
        s.renders = vec![row(DiagView::ChatContent, 20)];
        s
    }

    #[test]
    fn the_device_line_has_the_documented_format() {
        let text = render_text(&one_device_report(text_snapshot(), 120));
        assert_eq!(
            text.lines().next().unwrap(),
            "iphone iPhone17,2  app 1.4 (212) 81f40b0  2 min ago  composer p95 180 ms (slow)  \
             hangs 1/min  thermal nominal  likely: app_rerender",
            "{text}"
        );
    }

    #[test]
    fn the_age_reads_in_seconds_under_a_minute_minutes_under_an_hour_else_hours() {
        for (age, want) in [
            (0, "0 sec ago"),
            (5, "5 sec ago"),
            (59, "59 sec ago"),
            (60, "1 min ago"),
            (125, "2 min ago"),
            (3599, "59 min ago"),
            (3600, "1 h ago"),
            (7300, "2 h ago"),
        ] {
            let text = render_text(&one_device_report(text_snapshot(), age));
            assert!(
                text.lines()
                    .next()
                    .unwrap()
                    .contains(&format!("  {want}  ")),
                "age {age} s should read {want:?}: {text}"
            );
        }
    }

    #[test]
    fn there_is_a_line_for_each_device_with_its_kind_first() {
        let store = ClientDiagStore::new();
        let t0 = Instant::now();
        store.store("dev-a", text_snapshot(), t0);
        let mut ipad = text_snapshot();
        ipad.device.model = "iPad14,3".into();
        store.store("dev-b", ipad, t0);
        let text = render_text(&report_json(
            &store,
            &kinds,
            &|_| true,
            None,
            false,
            t0 + secs(30),
        ));
        let lines: Vec<&str> = text.lines().collect();
        assert!(
            lines.iter().any(|l| l.starts_with("iphone iPhone17,2  ")),
            "{text}"
        );
        assert!(
            lines.iter().any(|l| l.starts_with("ipad iPad14,3  ")),
            "{text}"
        );
    }

    #[test]
    fn the_text_of_a_report_with_no_hub_carries_the_note() {
        let text = render_text(&no_hub_json());
        assert!(text.contains(NOTE_NO_HUB), "{text}");
    }

    // ── fixtures for the frames CD1 adds: the generator and the comparison ───

    const FIXTURE_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/client_diag");

    /// Compact JSON with keys sorted at every level, no trailing newline (what the
    /// Swift fixtures use), whichever way serde_json is built.
    fn canonical(v: &Value) -> String {
        fn go(v: &Value, out: &mut String) {
            match v {
                Value::Object(m) => {
                    let mut keys: Vec<&String> = m.keys().collect();
                    keys.sort();
                    out.push('{');
                    for (i, k) in keys.into_iter().enumerate() {
                        if i > 0 {
                            out.push(',');
                        }
                        out.push_str(&serde_json::to_string(k).unwrap());
                        out.push(':');
                        go(&m[k], out);
                    }
                    out.push('}');
                }
                Value::Array(a) => {
                    out.push('[');
                    for (i, x) in a.iter().enumerate() {
                        if i > 0 {
                            out.push(',');
                        }
                        go(x, out);
                    }
                    out.push(']');
                }
                other => out.push_str(&serde_json::to_string(other).unwrap()),
            }
        }
        let mut s = String::new();
        go(v, &mut s);
        s
    }

    fn result_frame() -> ServerMsg {
        ServerMsg::ClientDiagnosticsResult {
            seq: 7,
            outcome: ClientDiagOutcome::Stored,
        }
    }

    fn get_frame() -> ClientMsg {
        ClientMsg::ClientDiagnosticsGet {
            request_id: "r1".into(),
            device: Some("device-1".into()),
            history: true,
        }
    }

    fn resp_frame() -> ServerMsg {
        let store = ClientDiagStore::new();
        let t0 = Instant::now();
        store.store("device-1", full(), t0);
        let report = report_json(
            &store,
            &|id| (id == "device-1").then_some(DeviceKind::Iphone),
            &|_| true,
            None,
            true,
            t0 + secs(125),
        );
        ServerMsg::ClientDiagnosticsResp {
            request_id: "r1".into(),
            report,
        }
    }

    fn fixture_path(name: &str) -> std::path::PathBuf {
        std::path::Path::new(FIXTURE_DIR).join(name)
    }

    /// `CLIENT_DIAG_WRITE_FIXTURES=1 cargo test --lib client_diag::tests::write_the_daemon_frame_fixtures`
    /// writes the three files the Swift side decodes; without the variable it does nothing.
    #[test]
    fn write_the_daemon_frame_fixtures() {
        if std::env::var("CLIENT_DIAG_WRITE_FIXTURES").as_deref() != Ok("1") {
            return;
        }
        let files = [
            (
                "client-diagnostics-result.json",
                serde_json::to_value(result_frame()).unwrap(),
            ),
            (
                "client-diagnostics-get.json",
                serde_json::to_value(get_frame()).unwrap(),
            ),
            (
                "client-diagnostics-resp.json",
                serde_json::to_value(resp_frame()).unwrap(),
            ),
        ];
        for (name, value) in files {
            std::fs::write(fixture_path(name), canonical(&value)).unwrap();
        }
    }

    const RESULT_FIXTURE: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/client_diag/client-diagnostics-result.json"
    ));
    const GET_FIXTURE: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/client_diag/client-diagnostics-get.json"
    ));
    const RESP_FIXTURE: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/client_diag/client-diagnostics-resp.json"
    ));

    #[test]
    fn the_result_fixture_is_what_the_daemon_writes_and_decodes_back() {
        let text = RESULT_FIXTURE;
        let value = serde_json::to_value(result_frame()).unwrap();
        assert_eq!(text, canonical(&value));
        assert_eq!(
            value,
            json!({"type": "client_diagnostics_result", "seq": 7, "outcome": "stored"})
        );
        let back: ServerMsg = serde_json::from_str(text).unwrap();
        assert_eq!(serde_json::to_value(back).unwrap(), value);
    }

    #[test]
    fn the_get_fixture_is_what_the_daemon_reads_and_writes() {
        let text = GET_FIXTURE;
        let value = serde_json::to_value(get_frame()).unwrap();
        assert_eq!(text, canonical(&value));
        assert_eq!(
            value,
            json!({"type": "client_diagnostics_get", "request_id": "r1",
                   "device": "device-1", "history": true})
        );
        let back: ClientMsg = serde_json::from_str(text).unwrap();
        assert_eq!(serde_json::to_value(back).unwrap(), value);
    }

    #[test]
    fn the_resp_fixture_is_what_the_daemon_writes_and_decodes_back() {
        let text = RESP_FIXTURE;
        let value = serde_json::to_value(resp_frame()).unwrap();
        assert_eq!(text, canonical(&value));
        let back: ServerMsg = serde_json::from_str(text).unwrap();
        assert_eq!(serde_json::to_value(back).unwrap(), value);
        assert_eq!(value["type"], "client_diagnostics_resp");
        assert_eq!(value["request_id"], "r1");
        assert_eq!(value["report"]["devices"][0]["latest"]["age_s"], 125);
    }
}
