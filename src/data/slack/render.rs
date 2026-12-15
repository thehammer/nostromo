//! Slack `mrkdwn` to a closed list of display segments. Pure: user names come
//! in through a lookup closure, nothing is fetched or logged here.
//!
//! Only `http`, `https` and `mailto` links survive; every other `<...>` link
//! becomes plain text.

use super::emoji;

/// Deepest `*bold _italic_*` nesting parsed; deeper is plain text.
const MAX_DEPTH: u8 = 4;

#[derive(Clone, PartialEq, Eq)]
pub enum Segment {
    Text(String),
    Mention {
        name: String,
    },
    Group {
        name: String,
    },
    Channel {
        name: String,
    },
    Link {
        url: String,
        label: String,
    },
    /// A standard emoji has `unicode`; a custom or unknown one has only its name.
    Emoji {
        unicode: Option<String>,
        name: String,
    },
    Code(String),
    Pre(String),
    Bold(Vec<Segment>),
    Italic(Vec<Segment>),
    Strike(Vec<Segment>),
}

/// `Debug` names the variant and the size of what it holds, never the text.
impl std::fmt::Debug for Segment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Segment::Text(_) => f.write_str("Text(..)"),
            Segment::Mention { .. } => f.write_str("Mention(..)"),
            Segment::Group { .. } => f.write_str("Group(..)"),
            Segment::Channel { .. } => f.write_str("Channel(..)"),
            Segment::Link { .. } => f.write_str("Link(..)"),
            Segment::Emoji { .. } => f.write_str("Emoji(..)"),
            Segment::Code(_) => f.write_str("Code(..)"),
            Segment::Pre(_) => f.write_str("Pre(..)"),
            Segment::Bold(inner) => write!(f, "Bold({} segments)", inner.len()),
            Segment::Italic(inner) => write!(f, "Italic({} segments)", inner.len()),
            Segment::Strike(inner) => write!(f, "Strike({} segments)", inner.len()),
        }
    }
}

/// Render `text`. `user_name` resolves a user id; an unknown one shows as "someone".
pub fn render(text: &str, user_name: &dyn Fn(&str) -> Option<String>) -> Vec<Segment> {
    parse(text, user_name, 0)
}

/// The text without formatting, for a one-line title.
pub fn to_plain(segments: &[Segment]) -> String {
    let mut out = String::new();
    push_plain(segments, &mut out);
    out
}

fn push_plain(segments: &[Segment], out: &mut String) {
    for s in segments {
        match s {
            Segment::Text(t) | Segment::Code(t) | Segment::Pre(t) => out.push_str(t),
            Segment::Mention { name } | Segment::Group { name } => {
                out.push('@');
                out.push_str(name);
            }
            Segment::Channel { name } => {
                out.push('#');
                out.push_str(name);
            }
            Segment::Link { label, .. } => out.push_str(label),
            Segment::Emoji { unicode, name } => match unicode {
                Some(u) => out.push_str(u),
                None => {
                    out.push(':');
                    out.push_str(name);
                    out.push(':');
                }
            },
            Segment::Bold(inner) | Segment::Italic(inner) | Segment::Strike(inner) => {
                push_plain(inner, out)
            }
        }
    }
}

/// At most `max` characters of `s`, on a character boundary.
pub fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn parse(s: &str, names: &dyn Fn(&str) -> Option<String>, depth: u8) -> Vec<Segment> {
    let mut out: Vec<Segment> = Vec::new();
    let mut text = String::new();
    let mut i = 0;
    let flush = |text: &mut String, out: &mut Vec<Segment>| {
        if !text.is_empty() {
            out.push(Segment::Text(unescape(text)));
            text.clear();
        }
    };

    while i < s.len() {
        let rest = &s[i..];
        let c = rest.chars().next().unwrap_or(' ');
        let prev = s[..i].chars().next_back();
        let mut consumed = None;

        match c {
            '`' => {
                if let Some(body) = rest.strip_prefix("```") {
                    if let Some(end) = body.find("```") {
                        flush(&mut text, &mut out);
                        out.push(Segment::Pre(unescape(body[..end].trim_matches('\n'))));
                        consumed = Some(3 + end + 3);
                    }
                } else if let Some(end) = rest[1..].find('`') {
                    if end > 0 && !rest[1..1 + end].contains('\n') {
                        flush(&mut text, &mut out);
                        out.push(Segment::Code(unescape(&rest[1..1 + end])));
                        consumed = Some(1 + end + 1);
                    }
                }
            }
            '<' => {
                if let Some(end) = rest.find('>') {
                    if let Some(seg) = token(&rest[1..end], names) {
                        flush(&mut text, &mut out);
                        out.push(seg);
                        consumed = Some(end + 1);
                    }
                }
            }
            '*' | '_' | '~' if depth < MAX_DEPTH => {
                if let Some((inner, len)) = span(rest, c, prev) {
                    flush(&mut text, &mut out);
                    let kids = parse(inner, names, depth + 1);
                    out.push(match c {
                        '*' => Segment::Bold(kids),
                        '_' => Segment::Italic(kids),
                        _ => Segment::Strike(kids),
                    });
                    consumed = Some(len);
                }
            }
            ':' if prev.is_none_or(|p| !p.is_alphanumeric()) => {
                if let Some((name, len)) = shortcode(rest) {
                    flush(&mut text, &mut out);
                    if name.starts_with("skin-tone-") {
                        // A skin-tone modifier on the emoji before it: dropped.
                    } else {
                        out.push(Segment::Emoji {
                            unicode: emoji::lookup(name).map(str::to_owned),
                            name: name.to_owned(),
                        });
                    }
                    consumed = Some(len);
                }
            }
            _ => {}
        }

        match consumed {
            Some(n) => i += n,
            None => {
                text.push(c);
                i += c.len_utf8();
            }
        }
    }
    flush(&mut text, &mut out);
    out
}

/// `*text*` and friends: the opener follows a boundary and a non-space, the
/// closer follows a non-space and precedes a boundary. Returns the inside and
/// the whole length.
fn span(rest: &str, marker: char, prev: Option<char>) -> Option<(&str, usize)> {
    if prev.is_some_and(|p| p.is_alphanumeric()) {
        return None;
    }
    let body = &rest[1..];
    if body
        .chars()
        .next()
        .is_none_or(|c| c.is_whitespace() || c == marker)
    {
        return None;
    }
    let mut search_from = 0;
    while let Some(off) = body[search_from..].find(marker) {
        let at = search_from + off;
        let before = body[..at].chars().next_back();
        let after = body[at + 1..].chars().next();
        if at > 0
            && before.is_some_and(|c| !c.is_whitespace())
            && after.is_none_or(|c| !c.is_alphanumeric())
        {
            return Some((&body[..at], at + 2));
        }
        search_from = at + 1;
    }
    None
}

/// `:name:` at the start of `rest`.
fn shortcode(rest: &str) -> Option<(&str, usize)> {
    let body = &rest[1..];
    let end = body.find(':')?;
    let name = &body[..end];
    let ok = !name.is_empty()
        && name.len() <= 50
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-'));
    ok.then_some((name, end + 2))
}

/// The inside of a `<...>` token.
fn token(inner: &str, names: &dyn Fn(&str) -> Option<String>) -> Option<Segment> {
    let (head, label) = match inner.split_once('|') {
        Some((h, l)) => (h, Some(l)),
        None => (inner, None),
    };
    if let Some(id) = head.strip_prefix('@') {
        let name = names(id).unwrap_or_else(|| "someone".to_owned());
        return Some(Segment::Mention { name });
    }
    if head.starts_with('#') {
        let name = label.filter(|l| !l.is_empty()).unwrap_or("channel");
        return Some(Segment::Channel {
            name: name.to_owned(),
        });
    }
    if let Some(bang) = head.strip_prefix('!') {
        if bang.starts_with("subteam^") {
            let name = label
                .map(|l| l.trim_start_matches('@'))
                .filter(|l| !l.is_empty())
                .unwrap_or("group");
            return Some(Segment::Group {
                name: name.to_owned(),
            });
        }
        return match bang {
            "here" | "channel" | "everyone" => Some(Segment::Text(format!("@{bang}"))),
            _ => label.map(|l| Segment::Text(l.to_owned())),
        };
    }
    let scheme_ok = ["http://", "https://", "mailto:"].iter().any(|p| {
        head.as_bytes()
            .get(..p.len())
            .is_some_and(|h| h.eq_ignore_ascii_case(p.as_bytes()))
    });
    if scheme_ok {
        let shown = label
            .filter(|l| !l.is_empty())
            .unwrap_or_else(|| head.strip_prefix("mailto:").unwrap_or(head));
        return Some(Segment::Link {
            url: unescape(head),
            label: unescape(shown),
        });
    }
    // Any other `<...>`: shown as text, never as a link.
    Some(Segment::Text(unescape(label.unwrap_or(head))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_of_a_segment_prints_no_text() {
        let leak = || "LEAK".to_owned();
        let all = vec![
            Segment::Text(leak()),
            Segment::Mention { name: leak() },
            Segment::Group { name: leak() },
            Segment::Channel { name: leak() },
            Segment::Link {
                url: leak(),
                label: leak(),
            },
            Segment::Emoji {
                unicode: Some(leak()),
                name: leak(),
            },
            Segment::Code(leak()),
            Segment::Pre(leak()),
            Segment::Bold(vec![Segment::Text(leak())]),
            Segment::Italic(vec![Segment::Text(leak())]),
            Segment::Strike(vec![Segment::Text(leak())]),
        ];
        for printed in [format!("{all:?}"), format!("{all:#?}")] {
            assert!(!printed.contains("LEAK"), "Debug leaked: {printed}");
        }
    }

    fn names(id: &str) -> Option<String> {
        (id == "U1").then(|| "Pat".to_owned())
    }

    fn r(s: &str) -> Vec<Segment> {
        render(s, &names)
    }

    fn t(s: &str) -> Segment {
        Segment::Text(s.to_owned())
    }

    #[test]
    fn mentions_resolve_through_the_cache_unknown_is_someone() {
        assert_eq!(
            r("hi <@U1> and <@U9>"),
            vec![
                t("hi "),
                Segment::Mention { name: "Pat".into() },
                t(" and "),
                Segment::Mention {
                    name: "someone".into()
                }
            ]
        );
    }

    #[test]
    fn groups_channels_and_broadcasts() {
        assert_eq!(
            r("<!subteam^S1|@oncall> <#C1|general> <!here> <!channel|channel>"),
            vec![
                Segment::Group {
                    name: "oncall".into()
                },
                t(" "),
                Segment::Channel {
                    name: "general".into()
                },
                t(" "),
                t("@here"),
                t(" "),
                t("@channel"),
            ]
        );
    }

    #[test]
    fn only_http_https_and_mailto_links_survive() {
        assert_eq!(
            r("<https://example.com|site> <http://a.b> <mailto:a@b.c|mail>"),
            vec![
                Segment::Link {
                    url: "https://example.com".into(),
                    label: "site".into()
                },
                t(" "),
                Segment::Link {
                    url: "http://a.b".into(),
                    label: "http://a.b".into()
                },
                t(" "),
                Segment::Link {
                    url: "mailto:a@b.c".into(),
                    label: "mail".into()
                },
            ]
        );
        for bad in [
            "<é://x|y> <ééééé>",
            "<javascript:alert(1)|click>",
            "<file:///etc/passwd>",
            "<slack://channel?id=1|x>",
            "<data:text/html,x>",
        ] {
            let segs = r(bad);
            assert!(
                segs.iter().all(|s| matches!(s, Segment::Text(_))),
                "{bad}: {segs:?}"
            );
        }
    }

    #[test]
    fn code_and_pre_are_not_formatted_inside() {
        assert_eq!(
            r("run `*x*` now ```a\n_b_\n```"),
            vec![
                t("run "),
                Segment::Code("*x*".into()),
                t(" now "),
                Segment::Pre("a\n_b_".into())
            ]
        );
    }

    #[test]
    fn bold_italic_strike_nest() {
        assert_eq!(
            r("*bold _both_* ~gone~ _it_"),
            vec![
                Segment::Bold(vec![t("bold "), Segment::Italic(vec![t("both")])]),
                t(" "),
                Segment::Strike(vec![t("gone")]),
                t(" "),
                Segment::Italic(vec![t("it")]),
            ]
        );
    }

    #[test]
    fn markers_inside_words_and_loose_markers_stay_text() {
        assert_eq!(r("snake_case_name"), vec![t("snake_case_name")]);
        assert_eq!(r("2 * 3 * 4"), vec![t("2 * 3 * 4")]);
        assert_eq!(r("*unclosed"), vec![t("*unclosed")]);
    }

    #[test]
    fn emoji_standard_custom_and_skin_tone() {
        assert_eq!(
            r(":tada: :partyparrot: :+1::skin-tone-3:"),
            vec![
                Segment::Emoji {
                    unicode: Some("🎉".into()),
                    name: "tada".into()
                },
                t(" "),
                Segment::Emoji {
                    unicode: None,
                    name: "partyparrot".into()
                },
                t(" "),
                Segment::Emoji {
                    unicode: Some("👍".into()),
                    name: "+1".into()
                },
            ]
        );
        assert_eq!(r("time 10:30:45 ok"), vec![t("time 10:30:45 ok")]);
    }

    #[test]
    fn entities_unescape() {
        assert_eq!(r("a &lt;b&gt; &amp; c"), vec![t("a <b> & c")]);
    }

    #[test]
    fn plain_text_flattens_everything() {
        let segs = r("*hi* <@U1> :tada: <https://x.y|link> <#C1|dev> :custom:");
        assert_eq!(to_plain(&segs), "hi @Pat 🎉 link #dev :custom:");
    }

    #[test]
    fn truncation_respects_characters() {
        assert_eq!(truncate_chars("héllo wörld", 5), "héllo");
    }

    #[test]
    fn deep_nesting_terminates() {
        let s = "*_*_*_*_*_*x*_*_*_*_*_*";
        let _ = r(s);
        let long = "*a ".repeat(2000);
        let _ = r(&long);
    }
}
