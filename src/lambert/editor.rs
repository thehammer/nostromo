//! A lossless front-matter editor.
//!
//! The YAML is held as its original lines, grouped into top-level entries. An
//! edit replaces only the entry it names; everything else (comments, unknown
//! keys, key order, blank lines, line endings) is carried through byte for
//! byte. `render()` of an unedited text equals its input.

use chrono::NaiveDate;

/// A value to write.
#[derive(Debug, Clone, PartialEq)]
pub enum YamlOut {
    Null,
    Bool(bool),
    Str(String),
    Date(NaiveDate),
    List(Vec<YamlOut>),
    Map(Vec<(String, YamlOut)>),
}

impl YamlOut {
    fn is_scalar(&self) -> bool {
        !matches!(self, YamlOut::List(_) | YamlOut::Map(_))
    }

    /// Renders on one line: a scalar, or a list of scalars.
    fn is_inline(&self) -> bool {
        match self {
            YamlOut::List(items) => items.iter().all(YamlOut::is_scalar),
            YamlOut::Map(_) => false,
            _ => true,
        }
    }
}

/// One top-level entry: a `key:` and the lines it owns, or a standalone line
/// (a column-0 comment or anything else outside a key).
#[derive(Debug, Clone)]
struct Entry {
    key: Option<String>,
    lines: Vec<String>,
}

impl Entry {
    /// Lines up to and including the last non-blank one.
    fn content_len(&self) -> usize {
        self.lines
            .iter()
            .rposition(|l| !l.trim().is_empty())
            .map_or(0, |i| i + 1)
    }
}

/// The front matter text of one node file, editable entry by entry.
#[derive(Debug, Clone)]
pub struct FrontMatterText {
    entries: Vec<Entry>,
    eol: &'static str,
}

fn key_of(line: &str) -> Option<String> {
    let mut chars = line.char_indices();
    let (_, first) = chars.next()?;
    if !(first.is_ascii_alphabetic() || first == '_') {
        return None;
    }
    for (i, c) in chars {
        if c == ':' {
            return Some(line[..i].to_string());
        }
        if !(c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            return None;
        }
    }
    None
}

fn owned_by_key(line: &str) -> bool {
    let content = line.trim_end_matches(['\r', '\n']);
    content.trim().is_empty()
        || content.starts_with([' ', '\t'])
        || content.starts_with("- ")
        || content == "-"
}

impl FrontMatterText {
    /// Take the front matter text (no `---` fences).
    pub fn new(yaml: &str) -> Self {
        let eol = match yaml.find('\n') {
            Some(i) if yaml[..i].ends_with('\r') => "\r\n",
            _ => "\n",
        };
        let mut entries: Vec<Entry> = Vec::new();
        for line in yaml.split_inclusive('\n') {
            if let Some(key) = key_of(line) {
                entries.push(Entry {
                    key: Some(key),
                    lines: vec![line.to_string()],
                });
            } else if owned_by_key(line) && entries.last().is_some_and(|e| e.key.is_some()) {
                entries
                    .last_mut()
                    .expect("checked above")
                    .lines
                    .push(line.to_string());
            } else {
                entries.push(Entry {
                    key: None,
                    lines: vec![line.to_string()],
                });
            }
        }
        Self { entries, eol }
    }

    /// The raw text of the entry for `key`, line endings included.
    pub fn get_raw(&self, key: &str) -> Option<String> {
        self.find(key).map(|i| self.entries[i].lines.concat())
    }

    /// Replace (or append) the entry for `key`.
    pub fn set(&mut self, key: &str, value: &YamlOut) {
        match self.find(key) {
            Some(i) => {
                let entry = &self.entries[i];
                let content = entry.content_len();
                let suffix = if content == 1 {
                    comment_suffix(&entry.lines[0])
                } else {
                    String::new()
                };
                let mut new_lines = self.render_entry(key, value, &suffix);
                new_lines.extend(entry.lines[content..].iter().cloned());
                self.entries[i].lines = new_lines;
            }
            None => {
                if let Some(last) = self.entries.last_mut().and_then(|e| e.lines.last_mut()) {
                    if !last.ends_with('\n') {
                        last.push_str(self.eol);
                    }
                }
                let lines = self.render_entry(key, value, "");
                self.entries.push(Entry {
                    key: Some(key.to_string()),
                    lines,
                });
            }
        }
    }

    /// Remove the entry for `key`, if present.
    pub fn remove(&mut self, key: &str) {
        if let Some(i) = self.find(key) {
            self.entries.remove(i);
        }
    }

    /// The text, ready to splice between the fences.
    pub fn render(&self) -> String {
        self.entries
            .iter()
            .flat_map(|e| e.lines.iter())
            .fold(String::new(), |mut acc, l| {
                acc.push_str(l);
                acc
            })
    }

    fn find(&self, key: &str) -> Option<usize> {
        self.entries
            .iter()
            .position(|e| e.key.as_deref() == Some(key))
    }

    fn render_entry(&self, key: &str, value: &YamlOut, comment: &str) -> Vec<String> {
        let mut out = Vec::new();
        if value.is_inline() {
            out.push(format!("{key}: {}{comment}{}", inline(value), self.eol));
        } else {
            let empty = matches!(value, YamlOut::Map(m) if m.is_empty());
            if empty {
                out.push(format!("{key}: {{}}{}", self.eol));
            } else {
                out.push(format!("{key}:{}", self.eol));
                self.block(value, 1, &mut out);
            }
        }
        out
    }

    /// Block-style body of a map or list, indented `depth` levels (2 spaces).
    fn block(&self, value: &YamlOut, depth: usize, out: &mut Vec<String>) {
        let pad = "  ".repeat(depth);
        match value {
            YamlOut::Map(pairs) => {
                for (k, v) in pairs {
                    self.pair(&pad, k, v, depth, out);
                }
            }
            YamlOut::List(items) => {
                for item in items {
                    match item {
                        YamlOut::Map(pairs) if !pairs.is_empty() => {
                            for (i, (k, v)) in pairs.iter().enumerate() {
                                let lead = if i == 0 {
                                    format!("{pad}- ")
                                } else {
                                    format!("{pad}  ")
                                };
                                self.pair(&lead, k, v, depth + 1, out);
                            }
                        }
                        other if other.is_inline() => {
                            out.push(format!("{pad}- {}{}", inline(other), self.eol));
                        }
                        other => {
                            // A nested list or an empty map inside a list.
                            out.push(format!("{pad}-{}", self.eol));
                            self.block(other, depth + 1, out);
                        }
                    }
                }
            }
            _ => unreachable!("block() is only called for maps and lists"),
        }
    }

    /// One `key: value` of a map. `lead` is the text before the key; `depth`
    /// is the indent level children of this pair take.
    fn pair(&self, lead: &str, k: &str, v: &YamlOut, depth: usize, out: &mut Vec<String>) {
        let k = key_text(k);
        match v {
            YamlOut::Map(m) if m.is_empty() => out.push(format!("{lead}{k}: {{}}{}", self.eol)),
            _ if v.is_inline() => out.push(format!("{lead}{k}: {}{}", inline(v), self.eol)),
            _ => {
                out.push(format!("{lead}{k}:{}", self.eol));
                self.block(v, depth + 1, out);
            }
        }
    }
}

/// ` # comment` (with the whitespace before it) at the end of a one-line
/// entry, or empty. Quotes and flow brackets hide a `#`.
fn comment_suffix(line: &str) -> String {
    let content = line.trim_end_matches(['\r', '\n']);
    let Some(colon) = content.find(':') else {
        return String::new();
    };
    let mut quote: Option<char> = None;
    let mut prev_space = false;
    for (i, c) in content[colon + 1..].char_indices() {
        let at = colon + 1 + i;
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                }
            }
            None => {
                if (c == '"' || c == '\'') && prev_space_or_start(content, at) {
                    quote = Some(c);
                } else if c == '#' && prev_space {
                    let start = content[..at].trim_end().len();
                    return content[start..].to_string();
                }
            }
        }
        prev_space = c == ' ' || c == '\t';
    }
    String::new()
}

fn prev_space_or_start(content: &str, at: usize) -> bool {
    let before = &content[..at];
    before.ends_with([' ', '\t', '[', ',']) || before.ends_with(':')
}

fn key_text(k: &str) -> String {
    if k.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && !k.is_empty()
    {
        k.to_string()
    } else {
        quoted(k)
    }
}

fn inline(v: &YamlOut) -> String {
    match v {
        YamlOut::Null => "null".into(),
        YamlOut::Bool(b) => b.to_string(),
        YamlOut::Str(s) => string_text(s),
        YamlOut::Date(d) => d.format("%Y-%m-%d").to_string(),
        YamlOut::List(items) if items.is_empty() => "[]".into(),
        YamlOut::List(items) => {
            let parts: Vec<String> = items.iter().map(inline).collect();
            format!("[{}]", parts.join(", "))
        }
        YamlOut::Map(_) => unreachable!("maps are never inline"),
    }
}

fn quoted(s: &str) -> String {
    serde_json::to_string(s).expect("a string always serializes")
}

fn string_text(s: &str) -> String {
    if is_plain_safe(s) {
        s.to_string()
    } else {
        quoted(s)
    }
}

fn is_plain_safe(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() || s.ends_with(' ') {
        return false;
    }
    if !s.chars().all(|c| {
        c.is_ascii_alphanumeric() || matches!(c, ' ' | '_' | '.' | '/' | ':' | '@' | '#' | '-')
    }) {
        return false;
    }
    if s.contains(": ") || s.contains(" #") || s.ends_with(':') {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "true" | "false" | "yes" | "no" | "on" | "off" | "null" | "y" | "n"
    ) {
        return false;
    }
    !looks_numeric_or_date(&lower)
}

fn looks_numeric_or_date(lower: &str) -> bool {
    if lower.parse::<f64>().is_ok()
        || lower.starts_with("0x")
        || lower.starts_with("0o")
        || lower.starts_with("0b")
    {
        return true;
    }
    if lower.chars().all(|c| c.is_ascii_digit() || c == '_') {
        return true;
    }
    // YYYY-MM-DD prefix: other YAML parsers read it as a timestamp.
    let b = lower.as_bytes();
    b.len() >= 10
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
}
