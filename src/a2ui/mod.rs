//! A2UI (the open "agent to UI" protocol, v1.0, pinned at tag `v0.12.0+swift`,
//! revision `0c08d86cc0437474d860533096a1fe127f133e71`) as the daemon emits it.
//!
//! There is no Rust SDK: the daemon builds plain `serde_json` values. A
//! *described interface* is one A2UI tree (A2UI's own messages call it a
//! "surface"): components plus a data model, drawn by a renderer on a device.
//! In slice 1 the daemon builds the interface itself from an agent's
//! `json_snapshot` value ([`json_snapshot`]): daemon structure, agent data.
//!
//! See `docs/prds/a2ui-adoption.md`.

pub mod json_snapshot;

pub use json_snapshot::build_json_snapshot_interface;

/// The A2UI protocol version every emitted message carries.
pub const A2UI_PROTOCOL: &str = "1.0";

/// A2UI's basic catalog: `List` and the other stock components.
pub const BASIC_CATALOG_ID: &str =
    "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json";

/// Hudson's instruments catalog, the home of `KeyValueRow`.
pub const INSTRUMENTS_CATALOG_ID: &str =
    "https://github.com/thehammer/hudson/catalogs/instruments/v1/catalog.json";

/// The most components one described interface may hold.
pub const MAX_COMPONENTS: usize = 500;

/// The most bytes the serialized data model of one described interface may take.
pub const MAX_DATA_MODEL_BYTES: usize = 1_048_576;

/// Why the daemon refused to build a described interface. Named, so the agent
/// that sent it learns about it from its tool call (PRD T8).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// More than [`MAX_COMPONENTS`] components.
    TooManyComponents { count: usize },
    /// A data model over [`MAX_DATA_MODEL_BYTES`].
    DataModelTooLarge { bytes: usize },
}

impl Refusal {
    /// The stable snake_case code the tool layer surfaces to agents.
    pub fn code(&self) -> &'static str {
        "too_large"
    }

    /// What was measured and what the limit is.
    pub fn detail(&self) -> String {
        match self {
            Refusal::TooManyComponents { count } => format!(
                "the interface would have {count} components; the limit is {MAX_COMPONENTS}"
            ),
            Refusal::DataModelTooLarge { bytes } => format!(
                "the drawn data is {bytes} bytes; the limit is {MAX_DATA_MODEL_BYTES} bytes"
            ),
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code(), self.detail())
    }
}
