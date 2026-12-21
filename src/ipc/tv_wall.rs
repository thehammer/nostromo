//! The Apple TV wall (`POST /v1/tv/wall`, `docs/device-tv.md` T5 and T6).
//!
//! Pure: [`build`] reads a TV's own device view (the frames its paired session
//! wrote, View tier, so everything withheld from phones is already withheld) and
//! answers one purpose-built model. It reads only an allowlist of frame types
//! (`glance::GLANCE_VIEW_FRAMES`) and only the fields T5 names, so a frame type
//! it never reads cannot leak. A host's level (hidden, counts, names, details)
//! is applied before anything is counted or named.

use std::collections::BTreeMap;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::devices::{Level, TvProfile};
use super::glance::{
    self, FocusGlance, FocusState, Glance, HostGlance, JobClass, JobGlance, Problem, RepoRule,
};
use super::peer::disclosable_text;
use super::protocol::FocusMeta;
use crate::push::vocab::{agent_name, host_label};

/// Tiles shown per host; the rest are `more`.
pub const MAX_TILES: usize = 50;
/// Mother jobs listed across all hosts.
pub const MAX_JOBS: usize = 20;
/// The longest a focus or job name is, in characters.
const NAME_MAX_CHARS: usize = 60;
/// The longest a Details label, summary or status line is, in characters.
const TEXT_MAX_CHARS: usize = 120;

/// The wall's colour for a host or the whole screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Dot {
    Red,
    Amber,
    Green,
    /// A host that is offline. The summary never says it: grey there is the
    /// TV's own judgement.
    Grey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Section {
    Now,
    Waiting,
    Working,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TileState {
    Blocked,
    Problem,
    Waiting,
    Working,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TileProblem {
    Crashed,
    Errored,
    Held,
    NoReply,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    /// `red`, `amber` or `green`, never `grey`.
    pub state: Dot,
    pub now: u32,
    pub waiting: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Counts {
    pub blocked: u32,
    pub problem: u32,
    pub waiting: u32,
    pub working: u32,
    pub idle: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct WaitingItems {
    pub approvals: u32,
    pub decisions: u32,
    pub tracker: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tile {
    pub id: String,
    pub section: Section,
    pub state: TileState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<TileProblem>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<i64>,
    pub name: String,
    pub waiting_items: WaitingItems,
    pub focus_level: Level,
    /// Only at Details, as `disclosable_text` produced it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostColumn {
    pub host: String,
    pub level: Level,
    pub primary: bool,
    pub online: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offline_since_ms: Option<i64>,
    pub dot: Dot,
    pub counts: Counts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tiles: Option<Vec<Tile>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub more: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Running,
    Awaiting,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRow {
    pub id: String,
    pub host: String,
    pub state: JobState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Only at Details, as `disclosable_text` produced it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_line: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MotherBand {
    pub running: u32,
    pub awaiting: u32,
    pub failed: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jobs: Option<Vec<JobRow>>,
}

/// The whole answer (T5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TvWall {
    pub v: u32,
    pub rev: String,
    pub as_of_ms: i64,
    pub privacy: bool,
    pub summary: Summary,
    pub hosts: Vec<HostColumn>,
    pub mother: MotherBand,
}

/// The `unchanged` answer: the TV's `after` is still the current `rev`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unchanged {
    pub v: u32,
    pub rev: String,
    pub as_of_ms: i64,
    pub unchanged: bool,
}

/// A registered satellite, whether or not it is connected now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SatelliteState {
    pub host: String,
    pub last_seen: Option<DateTime<Utc>>,
}

/// What the primary knows of its hosts besides the view.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HostStates {
    /// The primary's own host label.
    pub primary: String,
    /// Every registered satellite; one the view's `hosts` frame does not list
    /// is offline since it was last seen.
    pub satellites: Vec<SatelliteState>,
    /// `[devices.tv] names_hosts`.
    pub names_hosts: Vec<String>,
    /// Which repository names a tile may carry.
    pub repos: RepoRule,
}

/// The level a host (`tag` none) or one of its focuses is shown at: the one
/// place levels are resolved. A Hidden host stays hidden whatever its focuses
/// say; a focus override otherwise raises or lowers one focus; `privacy` caps
/// everything at Counts for this answer (the TV may only ask for less).
fn effective_level(
    profile: &TvProfile,
    privacy: bool,
    host: &str,
    tag: Option<&str>,
    host_default: Level,
) -> Level {
    let host_level = profile.hosts.get(host).copied().unwrap_or(host_default);
    let level = match tag {
        Some(_) if host_level == Level::Hidden => Level::Hidden,
        Some(tag) => profile
            .focuses
            .get(&format!("{host}/{tag}"))
            .copied()
            .unwrap_or(host_level),
        None => host_level,
    };
    if privacy {
        level.min(Level::Counts)
    } else {
        level
    }
}

/// Build the wall. `salt` keys the opaque tile and job ids (per TV);
/// `privacy` lowers every host to at most Counts for this answer.
pub fn build(
    view: &[Value],
    hosts: &HostStates,
    profile: &TvProfile,
    privacy: bool,
    salt: &[u8],
    now: DateTime<Utc>,
) -> TvWall {
    let primary = host_label(&hosts.primary).to_string();
    let glance = Glance::read(view, &primary, glance::failed_since(now));
    let empty = HostGlance::default();

    let mut columns = Vec::new();
    let (mut now_total, mut waiting_total) = (0u32, 0u32);
    let mut mother = MotherBand {
        running: 0,
        awaiting: 0,
        failed: 0,
        jobs: None,
    };
    let mut job_rows: Vec<JobRow> = Vec::new();

    for (host, last_seen) in host_order(&glance, hosts, &primary) {
        let is_primary = host == primary;
        let default = default_level(&host, is_primary, &hosts.names_hosts);
        let level = effective_level(profile, privacy, &host, None, default);
        if level == Level::Hidden {
            continue;
        }
        if !is_primary && !glance.connected.contains(&host) {
            columns.push(offline_column(host, level, last_seen));
            continue;
        }

        let seen = glance.hosts.get(&host).unwrap_or(&empty);
        let focuses = read_focuses(seen, profile, privacy, &host, default, salt, &hosts.repos);
        let jobs = read_jobs(&seen.jobs, level, &host, salt, &hosts.repos);
        mother.running += jobs.running;
        mother.awaiting += jobs.awaiting;
        mother.failed += jobs.failed;
        job_rows.extend(jobs.rows);

        let now_count = focuses.counts.blocked + focuses.counts.problem;
        let waiting_count = focuses.counts.waiting + jobs.awaiting + jobs.failed;
        now_total += now_count;
        waiting_total += waiting_count;
        columns.push(HostColumn {
            host,
            level,
            primary: is_primary,
            online: true,
            offline_since_ms: None,
            dot: dot_of(now_count, waiting_count),
            counts: focuses.counts,
            tiles: focuses.any_tiles.then_some(focuses.tiles),
            more: (focuses.more > 0).then_some(focuses.more),
        });
    }

    mother.jobs = capped_job_rows(job_rows);
    let mut wall = TvWall {
        v: 1,
        rev: String::new(),
        as_of_ms: now.timestamp_millis().max(0),
        privacy,
        summary: Summary {
            state: dot_of(now_total, waiting_total),
            now: now_total,
            waiting: waiting_total,
        },
        hosts: columns,
        mother,
    };
    wall.rev = rev_of(&wall);
    wall
}

/// The primary first, then every satellite by name: the registered ones and
/// any the view lists that no registry knows (first seen after pairing). Each
/// comes with when it was last seen, when the registry knows.
fn host_order(
    glance: &Glance,
    hosts: &HostStates,
    primary: &str,
) -> Vec<(String, Option<DateTime<Utc>>)> {
    let mut satellites: BTreeMap<String, Option<DateTime<Utc>>> = BTreeMap::new();
    for s in &hosts.satellites {
        satellites.insert(host_label(&s.host).to_string(), s.last_seen);
    }
    for name in &glance.connected {
        satellites.entry(name.clone()).or_insert(None);
    }
    satellites.remove(primary);
    std::iter::once((primary.to_string(), None))
        .chain(satellites)
        .collect()
}

/// A host's level when the TV's profile says nothing (T6): the primary and the
/// hosts `[devices.tv] names_hosts` lists are named, the rest counted.
pub fn default_level(host: &str, is_primary: bool, names_hosts: &[String]) -> Level {
    if is_primary || names_hosts.iter().any(|h| host_label(h) == host) {
        Level::Names
    } else {
        Level::Counts
    }
}

/// A satellite that is not connected: no counts, no tiles, a grey dot.
fn offline_column(host: String, level: Level, last_seen: Option<DateTime<Utc>>) -> HostColumn {
    HostColumn {
        host,
        level,
        primary: false,
        online: false,
        offline_since_ms: last_seen.map(|t| t.timestamp_millis()),
        dot: Dot::Grey,
        counts: Counts::default(),
        tiles: None,
        more: None,
    }
}

/// One host's focuses, counted and tiled.
struct FocusColumn {
    counts: Counts,
    tiles: Vec<Tile>,
    /// Tiles beyond [`MAX_TILES`].
    more: u32,
    /// Whether the column carries a `tiles` list at all (even an empty one):
    /// the host or any of its focuses is shown at Names or above.
    any_tiles: bool,
}

/// Count every focus of `seen` that is not Hidden; tile those shown at Names
/// or above, in section order, capped at [`MAX_TILES`].
fn read_focuses(
    seen: &HostGlance,
    profile: &TvProfile,
    privacy: bool,
    host: &str,
    default: Level,
    salt: &[u8],
    repos: &RepoRule,
) -> FocusColumn {
    let mut counts = Counts::default();
    // Fred's and Teri's trouble counts, with no name, host or agent (a Hidden
    // override still removes one).
    for (tag, state) in &seen.private_red {
        if effective_level(profile, privacy, host, Some(tag), default) == Level::Hidden {
            continue;
        }
        match state {
            FocusState::Blocked => counts.blocked += 1,
            _ => counts.problem += 1,
        }
    }
    let mut tiles: Vec<Tile> = Vec::new();
    let mut any_tiles = effective_level(profile, privacy, host, None, default) >= Level::Names;
    for focus in seen.focuses.values() {
        let focus_level = effective_level(profile, privacy, host, Some(&focus.tag), default);
        if focus_level == Level::Hidden {
            continue;
        }
        let state = focus.state();
        match state {
            FocusState::Blocked => counts.blocked += 1,
            FocusState::Problem => counts.problem += 1,
            FocusState::Waiting => counts.waiting += 1,
            FocusState::Working => counts.working += 1,
            FocusState::Idle => counts.idle += 1,
        }
        if focus_level >= Level::Names {
            any_tiles = true;
            if let Some(tile) = tile_of(focus, state, focus_level, host, salt, repos) {
                tiles.push(tile);
            }
        }
    }
    tiles.sort_by_key(|t| (t.section, t.since_ms.unwrap_or(i64::MAX)));
    let more = tiles.len().saturating_sub(MAX_TILES) as u32;
    tiles.truncate(MAX_TILES);
    FocusColumn {
        counts,
        tiles,
        more,
        any_tiles,
    }
}

/// One host's Mother jobs: the counts always, a row per job at Names or above.
struct JobColumn {
    running: u32,
    awaiting: u32,
    failed: u32,
    rows: Vec<JobRow>,
}

fn read_jobs(
    jobs: &[JobGlance],
    level: Level,
    host: &str,
    salt: &[u8],
    repos: &RepoRule,
) -> JobColumn {
    let mut out = JobColumn {
        running: 0,
        awaiting: 0,
        failed: 0,
        rows: Vec::new(),
    };
    for j in jobs {
        let state = match j.class {
            JobClass::Running => {
                out.running += 1;
                JobState::Running
            }
            JobClass::Waiting => {
                out.awaiting += 1;
                JobState::Awaiting
            }
            JobClass::Failed => {
                out.failed += 1;
                JobState::Failed
            }
            JobClass::Other => continue,
        };
        // A PHI or work job is counted, never named.
        if level >= Level::Names && repos.job_shown(&j.job) {
            out.rows.push(job_row(j, state, level, host, salt));
        }
    }
    out
}

fn job_row(j: &JobGlance, state: JobState, level: Level, host: &str, salt: &[u8]) -> JobRow {
    let status_line = (level >= Level::Details)
        .then_some(j.job.status_line.as_deref())
        .flatten()
        .and_then(|t| disclosable_text(t, TEXT_MAX_CHARS));
    JobRow {
        id: opaque_id(salt, host, &j.job.id),
        host: host.to_string(),
        state,
        name: disclosable_text(&j.job.title, NAME_MAX_CHARS),
        status_line,
    }
}

/// The jobs listed across hosts: awaiting first, then failed, then running,
/// at most [`MAX_JOBS`]; none when there are none.
fn capped_job_rows(mut rows: Vec<JobRow>) -> Option<Vec<JobRow>> {
    rows.sort_by_key(|j| match j.state {
        JobState::Awaiting => 0,
        JobState::Failed => 1,
        JobState::Running => 2,
    });
    rows.truncate(MAX_JOBS);
    (!rows.is_empty()).then_some(rows)
}

fn dot_of(now: u32, waiting: u32) -> Dot {
    if now > 0 {
        Dot::Red
    } else if waiting > 0 {
        Dot::Amber
    } else {
        Dot::Green
    }
}

/// One tile; none for an idle focus (counted, never tiled).
fn tile_of(
    focus: &FocusGlance,
    state: FocusState,
    level: Level,
    host: &str,
    salt: &[u8],
    repos: &RepoRule,
) -> Option<Tile> {
    let (section, tile_state) = match state {
        FocusState::Blocked => (Section::Now, TileState::Blocked),
        FocusState::Problem => (Section::Now, TileState::Problem),
        FocusState::Waiting => (Section::Waiting, TileState::Waiting),
        FocusState::Working => (Section::Working, TileState::Working),
        FocusState::Idle => return None,
    };
    let who = agent_name(focus.agent);
    let shown = focus.meta.as_ref().and_then(|m| repos.shown(m));
    let repo_shown = shown.is_some();
    let repo = shown.and_then(|r| disclosable_text(r, NAME_MAX_CHARS));
    let name = match repo {
        Some(repo) => format!("{who} in {repo}"),
        None => who.to_string(),
    };
    // The label and summary can carry what the repo name is withheld for (a
    // ticket key, a doc title, the repo name itself): they follow it.
    let details = level >= Level::Details && repo_shown;
    let text = |pick: fn(&FocusMeta) -> Option<&str>| {
        focus
            .meta
            .as_ref()
            .and_then(pick)
            .and_then(|t| disclosable_text(t, TEXT_MAX_CHARS))
            .filter(|_| details)
    };
    Some(Tile {
        id: opaque_id(salt, host, &focus.tag),
        section,
        state: tile_state,
        problem: focus.problem.map(|p| match p {
            Problem::Crashed => TileProblem::Crashed,
            Problem::Errored => TileProblem::Errored,
            Problem::Held => TileProblem::Held,
            Problem::NoReply => TileProblem::NoReply,
            Problem::Stopped => TileProblem::Stopped,
        }),
        since_ms: None,
        name,
        waiting_items: WaitingItems {
            approvals: focus.approvals,
            decisions: focus.decisions,
            tracker: focus.tracker_needs_you,
        },
        focus_level: level,
        label: text(|m| m.label.as_deref()),
        summary: text(|m| m.session_summary.as_deref()),
    })
}

/// A tile or job id: HMAC-SHA256(salt, host || 0x00 || key), the first 12
/// bytes, base64url. Stable for one TV, unrelated across TVs, never the tag.
fn opaque_id(salt: &[u8], host: &str, key: &str) -> String {
    let mut msg = Vec::with_capacity(host.len() + key.len() + 1);
    msg.extend_from_slice(host.as_bytes());
    msg.push(0);
    msg.extend_from_slice(key.as_bytes());
    URL_SAFE_NO_PAD.encode(&hmac_sha256(salt, &msg)[..12])
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut k = [0u8; BLOCK];
    if key.len() > BLOCK {
        k[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let pad = |byte: u8| -> Vec<u8> { k.iter().map(|b| b ^ byte).collect() };
    let mut inner = Sha256::new();
    inner.update(pad(0x36));
    inner.update(msg);
    let mut outer = Sha256::new();
    outer.update(pad(0x5c));
    outer.update(inner.finalize());
    outer.finalize().into()
}

/// The first 16 hex characters of SHA-256 over the serialised answer without
/// `rev` and `as_of_ms`.
pub fn rev_of(wall: &TvWall) -> String {
    let Ok(Value::Object(mut body)) = serde_json::to_value(wall) else {
        return String::new();
    };
    body.remove("rev");
    body.remove("as_of_ms");
    let digest = Sha256::digest(Value::Object(body).to_string().as_bytes());
    digest.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests;
