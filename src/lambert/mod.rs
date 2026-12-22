//! Lambert: hierarchical planning. Everything is a **node**, and every node is
//! a markdown file whose YAML front matter is the node (B1). A PRD file is a
//! root node; Lambert creates files for child nodes.
//!
//! The markdown files are the only store of record (B2): the operator edits
//! front matter by hand, tools see it at their next call, and a tool write
//! never disturbs a body or loses a hand edit. Most PRD files have no git
//! history, so every write here is byte-exact and conflict-checked.
//!
//! This module is the pure library under the rest of Lambert: the schema and
//! validation, a lossless front-matter editor, conflict-safe single- and
//! multi-file writes, the history log of tool writes, a Chicago-date clock.

pub mod clock;
pub mod editor;
pub mod history;
pub mod schema;
pub mod validate;
pub mod write;
