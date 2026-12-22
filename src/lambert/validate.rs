//! Splitting a file into front matter and body, and parsing front matter into
//! a [`Node`] while reporting **every** fault at once.

use super::schema::*;
use chrono::{DateTime, NaiveDate};
use serde_yaml::{Mapping, Value};

/// Where the front matter sits in a file, as byte offsets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Split {
    NoFrontMatter,
    Unclosed,
    /// `fm_start`: just after the opening `---` line. `fm_end`: start of the
    /// closing `---` line. `body_start`: just after the closing line.
    Block {
        fm_start: usize,
        fm_end: usize,
        body_start: usize,
    },
}

fn is_fence(line: &[u8]) -> bool {
    line == b"---" || line == b"---\r"
}

/// Find the front matter block: the first line is exactly `---` (optional
/// `\r`) and a later line is exactly `---`.
pub fn split(bytes: &[u8]) -> Split {
    let mut lines = bytes.split_inclusive(|&b| b == b'\n');
    let Some(first) = lines.next() else {
        return Split::NoFrontMatter;
    };
    let first_content = first.strip_suffix(b"\n").unwrap_or(first);
    if !is_fence(first_content) {
        return Split::NoFrontMatter;
    }
    let fm_start = first.len();
    let mut pos = fm_start;
    for line in lines {
        let content = line.strip_suffix(b"\n").unwrap_or(line);
        if is_fence(content) {
            return Split::Block {
                fm_start,
                fm_end: pos,
                body_start: pos + line.len(),
            };
        }
        pos += line.len();
    }
    Split::Unclosed
}

/// Why a field was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProblemCode {
    MissingField,
    InvalidValue,
    Unparseable,
}

/// One fault, naming the field (dotted for nested ones).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct FieldProblem {
    pub field: String,
    pub code: ProblemCode,
    pub detail: String,
}

/// Parse front matter text (without the fences). On failure, every problem.
pub fn parse(yaml: &str) -> Result<Node, Vec<FieldProblem>> {
    let value: Value = match serde_yaml::from_str(yaml) {
        Ok(v) => v,
        Err(e) => {
            return Err(vec![FieldProblem {
                field: String::new(),
                code: ProblemCode::Unparseable,
                detail: e.to_string(),
            }])
        }
    };
    let Value::Mapping(map) = value else {
        return Err(vec![FieldProblem {
            field: String::new(),
            code: ProblemCode::Unparseable,
            detail: "front matter is not a key: value mapping".into(),
        }]);
    };
    let mut c = Checker::default();
    let node = c.node(&map);
    if c.problems.is_empty() {
        Ok(node.expect("no problems means a node"))
    } else {
        Err(c.problems)
    }
}

fn is_kebab(s: &str) -> bool {
    !s.is_empty()
        && s.split('-').all(|seg| {
            !seg.is_empty()
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

fn is_root_id(s: &str) -> bool {
    is_kebab(s)
}

fn is_child_id(s: &str) -> bool {
    let mut n = 0;
    for seg in s.split('.') {
        if !is_kebab(seg) {
            return false;
        }
        n += 1;
    }
    n >= 2
}

fn is_any_id(s: &str) -> bool {
    is_root_id(s) || is_child_id(s)
}

fn parse_stamp(s: &str) -> Option<Stamp> {
    if s.len() == 10 {
        if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
            return Some(Stamp::Date(d));
        }
    }
    DateTime::parse_from_rfc3339(s).ok().map(Stamp::At)
}

#[derive(Default)]
struct Checker {
    problems: Vec<FieldProblem>,
}

type Opt<T> = Option<T>;

impl Checker {
    fn add(&mut self, field: &str, code: ProblemCode, detail: impl Into<String>) {
        self.problems.push(FieldProblem {
            field: field.to_string(),
            code,
            detail: detail.into(),
        });
    }

    fn missing(&mut self, field: &str) {
        self.add(
            field,
            ProblemCode::MissingField,
            "required field is missing",
        );
    }

    fn invalid(&mut self, field: &str, detail: impl Into<String>) {
        self.add(field, ProblemCode::InvalidValue, detail);
    }

    /// The value for `key`, treating an explicit null like absence.
    fn get<'a>(m: &'a Mapping, key: &str) -> Option<&'a Value> {
        match m.get(key) {
            None | Some(Value::Null) => None,
            Some(v) => Some(v),
        }
    }

    fn has_key(m: &Mapping, key: &str) -> bool {
        m.contains_key(key)
    }

    /// A one-line string (`required` controls whether absence is a fault).
    fn line(&mut self, m: &Mapping, key: &str, path: &str, required: bool) -> Opt<String> {
        match Self::get(m, key) {
            None => {
                if required {
                    self.missing(path);
                }
                None
            }
            Some(Value::String(s)) => {
                if s.trim().is_empty() {
                    self.invalid(path, "must not be empty");
                    None
                } else if s.contains('\n') {
                    self.invalid(path, "must be a single line");
                    None
                } else {
                    Some(s.clone())
                }
            }
            Some(_) => {
                self.invalid(path, "must be a string");
                None
            }
        }
    }

    /// A non-empty string that may span lines.
    fn text(&mut self, m: &Mapping, key: &str, path: &str, required: bool) -> Opt<String> {
        match Self::get(m, key) {
            None => {
                if required {
                    self.missing(path);
                }
                None
            }
            Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
            Some(Value::String(_)) => {
                self.invalid(path, "must not be empty");
                None
            }
            Some(_) => {
                self.invalid(path, "must be a string");
                None
            }
        }
    }

    fn strings(&mut self, m: &Mapping, key: &str, path: &str) -> Vec<String> {
        match Self::get(m, key) {
            None => Vec::new(),
            Some(Value::Sequence(items)) => {
                let mut out = Vec::new();
                for (i, item) in items.iter().enumerate() {
                    match item {
                        Value::String(s) => out.push(s.clone()),
                        _ => self.invalid(&format!("{path}[{i}]"), "must be a string"),
                    }
                }
                out
            }
            Some(_) => {
                self.invalid(path, "must be a list");
                Vec::new()
            }
        }
    }

    fn ids(&mut self, m: &Mapping, key: &str, path: &str) -> Vec<String> {
        let items = self.strings(m, key, path);
        for (i, s) in items.iter().enumerate() {
            if !is_any_id(s) {
                self.invalid(&format!("{path}[{i}]"), format!("{s:?} is not a node id"));
            }
        }
        items
    }

    fn id(&mut self, m: &Mapping, key: &str, path: &str) -> Opt<String> {
        let s = self.line(m, key, path, false)?;
        if is_any_id(&s) {
            Some(s)
        } else {
            self.invalid(path, format!("{s:?} is not a node id"));
            None
        }
    }

    fn date(&mut self, m: &Mapping, key: &str, path: &str) -> Opt<NaiveDate> {
        match Self::get(m, key) {
            None => {
                self.missing(path);
                None
            }
            Some(Value::String(s)) => match NaiveDate::parse_from_str(s, "%Y-%m-%d") {
                Ok(d) if s.len() == 10 => Some(d),
                _ => {
                    self.invalid(path, format!("{s:?} is not a YYYY-MM-DD date"));
                    None
                }
            },
            Some(_) => {
                self.invalid(path, "must be a YYYY-MM-DD date");
                None
            }
        }
    }

    fn stamp(&mut self, m: &Mapping, key: &str, path: &str, required: bool) -> Opt<Stamp> {
        match Self::get(m, key) {
            None => {
                if required {
                    self.missing(path);
                }
                None
            }
            Some(Value::String(s)) => {
                let st = parse_stamp(s);
                if st.is_none() {
                    self.invalid(
                        path,
                        format!("{s:?} is not YYYY-MM-DD or an RFC 3339 timestamp with offset"),
                    );
                }
                st
            }
            Some(_) => {
                self.invalid(path, "must be a date or RFC 3339 timestamp");
                None
            }
        }
    }

    /// A string restricted to `allowed`; returns the matching index.
    fn choice(
        &mut self,
        m: &Mapping,
        key: &str,
        path: &str,
        allowed: &[&str],
        required: bool,
    ) -> Opt<usize> {
        let s = self.line(m, key, path, required)?;
        match allowed.iter().position(|a| *a == s) {
            Some(i) => Some(i),
            None => {
                self.invalid(path, format!("{s:?} is not one of {}", allowed.join(", ")));
                None
            }
        }
    }

    fn mapping<'a>(&mut self, v: &'a Value, path: &str) -> Opt<&'a Mapping> {
        match v {
            Value::Mapping(m) => Some(m),
            _ => {
                self.invalid(path, "must be a mapping");
                None
            }
        }
    }

    fn node(&mut self, m: &Mapping) -> Opt<Node> {
        let before = self.problems.len();

        // parent_id: required key, null for a root.
        let parent_key_present = Self::has_key(m, "parent_id");
        let parent_id = self.id(m, "parent_id", "parent_id");
        if !parent_key_present {
            self.missing("parent_id");
        }
        let is_root = parent_key_present && Self::get(m, "parent_id").is_none();
        let is_child = parent_id.is_some();

        let node_id = self.line(m, "node_id", "node_id", true);
        if let Some(id) = &node_id {
            if is_child && !is_child_id(id) {
                self.invalid("node_id", format!("{id:?} is not a dotted child id"));
            } else if is_root && !is_root_id(id) {
                self.invalid("node_id", format!("{id:?} is not a kebab-case root id"));
            } else if !is_any_id(id) {
                self.invalid("node_id", format!("{id:?} is not a node id"));
            }
        }
        let title = self.line(m, "title", "title", true);
        let grain = self
            .choice(m, "grain", "grain", &["goal", "task"], true)
            .map(|i| [Grain::Goal, Grain::Task][i]);
        let status_names: Vec<&str> = Status::ALL.iter().map(|s| s.as_str()).collect();
        let status = self
            .choice(m, "status", "status", &status_names, true)
            .map(|i| Status::ALL[i]);

        let after = self.ids(m, "after", "after");
        let blocked_on = self.blocked_on(m);
        let needs_reason = blocked_on
            .iter()
            .any(|b| b == "operator" || b.starts_with("question:"));
        let blocked_reason = self.blocked_reason(m, needs_reason);

        let is_task = grain == Some(Grain::Task);
        let approach = match Self::get(m, "approach") {
            None => {
                if is_task {
                    self.missing("approach");
                }
                None
            }
            Some(v) => self.approach(v),
        };
        let done_when = self.line(m, "done_when", "done_when", is_task);
        let conflicts_with = self.ids(m, "conflicts_with", "conflicts_with");
        let resolution = self.resolutions(m);
        let framer_mode = self
            .choice(
                m,
                "framer_mode",
                "framer_mode",
                &["stop_and_ask", "pick_and_record"],
                false,
            )
            .map(|i| [FramerMode::StopAndAsk, FramerMode::PickAndRecord][i]);
        let lineage = match Self::get(m, "lineage") {
            None => None,
            Some(v) => self.lineage(v),
        };
        let superseded_by = self.id(m, "superseded_by", "superseded_by");
        let mother_jobs = self.strings(m, "mother_jobs", "mother_jobs");
        let prs = self.strings(m, "prs", "prs");
        let plan_docs = self.strings(m, "plan_docs", "plan_docs");

        let priority = self
            .choice(
                m,
                "priority",
                "priority",
                &["high", "medium", "low", "someday"],
                false,
            )
            .map(|i| {
                [
                    Priority::High,
                    Priority::Medium,
                    Priority::Low,
                    Priority::Someday,
                ][i]
            });
        let tags = self.strings(m, "tags", "tags");
        for (i, t) in tags.iter().enumerate() {
            if !is_kebab(t) {
                self.invalid(&format!("tags[{i}]"), format!("{t:?} is not kebab-case"));
            }
        }
        if is_child {
            if Self::get(m, "priority").is_some() {
                self.invalid("priority", "roots only");
            }
            if Self::get(m, "tags").is_some() {
                self.invalid("tags", "roots only");
            }
        }

        let created = self.date(m, "created", "created");
        let updated = self.date(m, "updated", "updated");

        if self.problems.len() > before {
            return None;
        }
        Some(Node {
            node_id: node_id?,
            title: title?,
            grain: grain?,
            status: status?,
            parent_id,
            after,
            blocked_on,
            blocked_reason,
            approach,
            done_when,
            conflicts_with,
            resolution,
            framer_mode,
            lineage,
            superseded_by,
            mother_jobs,
            prs,
            plan_docs,
            priority,
            tags,
            created: created?,
            updated: updated?,
        })
    }

    fn blocked_on(&mut self, m: &Mapping) -> Vec<String> {
        let items = self.strings(m, "blocked_on", "blocked_on");
        for (i, s) in items.iter().enumerate() {
            let ok = s == "operator"
                || s.strip_prefix("job:").is_some_and(|r| !r.is_empty())
                || s.strip_prefix("question:").is_some_and(|r| !r.is_empty())
                || is_any_id(s);
            if !ok {
                self.invalid(
                    &format!("blocked_on[{i}]"),
                    format!("{s:?} is not operator, job:<id>, question:<id> or a node id"),
                );
            }
        }
        items
    }

    fn blocked_reason(&mut self, m: &Mapping, needed: bool) -> Opt<BlockedReason> {
        match Self::get(m, "blocked_reason") {
            None => {
                if needed {
                    self.add(
                        "blocked_reason",
                        ProblemCode::MissingField,
                        "required when blocked_on has operator or a question: entry",
                    );
                }
                None
            }
            Some(Value::String(s)) => {
                if s.trim().is_empty() || s.contains('\n') {
                    self.invalid("blocked_reason", "must be a non-empty single line");
                    None
                } else {
                    Some(BlockedReason::Line(s.clone()))
                }
            }
            Some(Value::Mapping(q)) => self.question(q).map(BlockedReason::Question),
            Some(_) => {
                self.invalid(
                    "blocked_reason",
                    "must be a one-line string or a question mapping",
                );
                None
            }
        }
    }

    fn question(&mut self, q: &Mapping) -> Opt<Question> {
        let p = "blocked_reason";
        let question_id = self.line(q, "question_id", &format!("{p}.question_id"), true);
        let what = self.text(q, "what", &format!("{p}.what"), true);
        let context = self.text(q, "context", &format!("{p}.context"), true);
        let mut options = Vec::new();
        match Self::get(q, "options") {
            None => self.missing(&format!("{p}.options")),
            Some(Value::Sequence(items)) => {
                for (i, item) in items.iter().enumerate() {
                    let ip = format!("{p}.options[{i}]");
                    let Some(om) = self.mapping(item, &ip) else {
                        continue;
                    };
                    let label = self.line(om, "label", &format!("{ip}.label"), true);
                    let summary = self.text(om, "summary", &format!("{ip}.summary"), true);
                    if let (Some(label), Some(summary)) = (label, summary) {
                        options.push(QuestionOption { label, summary });
                    }
                }
                if items.len() < 2 {
                    self.invalid(&format!("{p}.options"), "needs at least two options");
                }
            }
            Some(_) => self.invalid(&format!("{p}.options"), "must be a list"),
        }
        let escalated_from = self.line(q, "escalated_from", &format!("{p}.escalated_from"), false);
        let escalated_at = self.stamp(q, "escalated_at", &format!("{p}.escalated_at"), false);
        Some(Question {
            question_id: question_id?,
            what: what?,
            context: context?,
            options,
            escalated_from,
            escalated_at,
        })
    }

    fn approach(&mut self, v: &Value) -> Opt<Approach> {
        let m = self.mapping(v, "approach")?;
        let summary = self.text(m, "summary", "approach.summary", true);
        let commits_to = self.strings(m, "commits_to", "approach.commits_to");
        let touches = self.strings(m, "touches", "approach.touches");
        for (i, t) in touches.iter().enumerate() {
            if t.starts_with('/') || t.split('/').any(|s| s == "..") {
                self.invalid(
                    &format!("approach.touches[{i}]"),
                    format!("{t:?} is not a repo-relative path"),
                );
            }
        }
        let interfaces = match Self::get(m, "interfaces") {
            None => None,
            Some(iv) => self
                .mapping(iv, "approach.interfaces")
                .map(|im| Interfaces {
                    changes: self.strings(im, "changes", "approach.interfaces.changes"),
                    uses: self.strings(im, "uses", "approach.interfaces.uses"),
                }),
        };
        let constraints_read = self.ids(m, "constraints_read", "approach.constraints_read");
        let committed_at = self.stamp(m, "committed_at", "approach.committed_at", false);
        let mut pick_reason = Vec::new();
        match Self::get(m, "pick_reason") {
            None => {}
            Some(Value::Sequence(items)) => {
                for (i, item) in items.iter().enumerate() {
                    let ip = format!("approach.pick_reason[{i}]");
                    let Some(pm) = self.mapping(item, &ip) else {
                        continue;
                    };
                    let question = self.text(pm, "question", &format!("{ip}.question"), true);
                    let chose = self.text(pm, "chose", &format!("{ip}.chose"), true);
                    let rejected = self.strings(pm, "rejected", &format!("{ip}.rejected"));
                    let reason = self.text(pm, "reason", &format!("{ip}.reason"), true);
                    let at = self.stamp(pm, "at", &format!("{ip}.at"), true);
                    if let (Some(question), Some(chose), Some(reason), Some(at)) =
                        (question, chose, reason, at)
                    {
                        pick_reason.push(Pick {
                            question,
                            chose,
                            rejected,
                            reason,
                            at,
                        });
                    }
                }
            }
            Some(_) => self.invalid("approach.pick_reason", "must be a list"),
        }
        Some(Approach {
            summary: summary?,
            commits_to,
            touches,
            interfaces,
            constraints_read,
            committed_at,
            pick_reason,
        })
    }

    fn resolutions(&mut self, m: &Mapping) -> Vec<Resolution> {
        let mut out = Vec::new();
        match Self::get(m, "resolution") {
            None => {}
            Some(Value::Sequence(items)) => {
                for (i, item) in items.iter().enumerate() {
                    let p = format!("resolution[{i}]");
                    let Some(rm) = self.mapping(item, &p) else {
                        continue;
                    };
                    let with = self.id(rm, "with", &format!("{p}.with"));
                    if with.is_none() && Self::get(rm, "with").is_none() {
                        self.missing(&format!("{p}.with"));
                    }
                    let kind = self
                        .choice(
                            rm,
                            "kind",
                            &format!("{p}.kind"),
                            &["reorder", "merge", "resolution_node", "accept"],
                            true,
                        )
                        .map(|i| {
                            [
                                ResolutionKind::Reorder,
                                ResolutionKind::Merge,
                                ResolutionKind::ResolutionNode,
                                ResolutionKind::Accept,
                            ][i]
                        });
                    let conflict = self
                        .choice(
                            rm,
                            "conflict",
                            &format!("{p}.conflict"),
                            &["file", "interface", "semantic"],
                            true,
                        )
                        .map(|i| {
                            [
                                ConflictKind::File,
                                ConflictKind::Interface,
                                ConflictKind::Semantic,
                            ][i]
                        });
                    let detail = self.text(rm, "detail", &format!("{p}.detail"), true);
                    let at = self.stamp(rm, "at", &format!("{p}.at"), true);
                    let first = self.id(rm, "first", &format!("{p}.first"));
                    let node = self.id(rm, "node", &format!("{p}.node"));
                    let reason = self.text(rm, "reason", &format!("{p}.reason"), false);
                    if let (Some(with), Some(kind), Some(conflict), Some(detail), Some(at)) =
                        (with, kind, conflict, detail, at)
                    {
                        out.push(Resolution {
                            with,
                            kind,
                            conflict,
                            detail,
                            at,
                            first,
                            node,
                            reason,
                        });
                    }
                }
            }
            Some(_) => self.invalid("resolution", "must be a list"),
        }
        out
    }

    fn lineage(&mut self, v: &Value) -> Opt<Lineage> {
        let m = self.mapping(v, "lineage")?;
        let session_id = self.line(m, "session_id", "lineage.session_id", true);
        let event_index = match Self::get(m, "event_index") {
            None => {
                self.missing("lineage.event_index");
                None
            }
            Some(Value::Number(n)) if n.as_u64().is_some() => n.as_u64(),
            Some(_) => {
                self.invalid("lineage.event_index", "must be a non-negative integer");
                None
            }
        };
        let epoch = match Self::get(m, "epoch") {
            None => Some(0),
            Some(Value::Number(n)) => match n.as_u64().and_then(|e| u32::try_from(e).ok()) {
                Some(e) => Some(e),
                None => {
                    self.invalid("lineage.epoch", "must be a non-negative integer");
                    None
                }
            },
            Some(_) => {
                self.invalid("lineage.epoch", "must be a non-negative integer");
                None
            }
        };
        Some(Lineage {
            session_id: session_id?,
            event_index: event_index?,
            epoch: epoch?,
        })
    }
}
