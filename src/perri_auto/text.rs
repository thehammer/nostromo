//! The injection text rule: may auto mode post this text with nobody looking?
//!
//! PR text can steer the model that wrote the draft, so a review posted without
//! a person must not be able to ping people, link anywhere, load an image, hide
//! HTML or drive a repository's bot. The rule is about the raw characters and knows nothing of
//! Markdown: a code span holding `Vec<String>` fails too, and the decision then
//! waits for a person. That is the intended side to be wrong on.

use crate::data::perri_decisions::PostedReview;

/// False when `text` holds any of: `@` before an ASCII letter or digit (a
/// mention, an e-mail address), `://`, `www.` or `mailto:` in any case, `![`,
/// `](`, `]:`, `<` before an ASCII letter, `/`, `!` or `?` (a tag, a comment, an
/// autolink), or an HTML character reference: GitHub renders `&#64;name` as
/// `@name`, so one could spell any of the others. A line that a repository's bot
/// would take as a command ([`is_bot_command`]) is refused too.
pub fn auto_text_ok(text: &str) -> bool {
    const FORBIDDEN: [&str; 6] = ["://", "www.", "mailto:", "![", "](", "]:"];
    let lower = text.to_ascii_lowercase();
    if FORBIDDEN.iter().any(|f| lower.contains(f)) {
        return false;
    }
    if has_character_reference(&lower) {
        return false;
    }
    if lower.split(LINE_ENDS).any(is_bot_command) {
        return false;
    }
    !lower.as_bytes().windows(2).any(|w| match w[0] {
        b'@' => w[1].is_ascii_alphanumeric(),
        b'<' => w[1].is_ascii_alphabetic() || matches!(w[1], b'/' | b'!' | b'?'),
        _ => false,
    })
}

/// What a bot's `^` may match after.
const LINE_ENDS: [char; 4] = ['\n', '\r', '\u{2028}', '\u{2029}'];

/// Would a repository's bot act on this (lowercased) line: a slash command
/// (`/merge`, `/lgtm`), or bors's (`bors r+`, `bors: merge`)?
fn is_bot_command(line: &str) -> bool {
    let line = line.trim_start();
    let next = |prefix: &str| line.strip_prefix(prefix).and_then(|l| l.chars().next());
    next("/").is_some_and(|c| c.is_ascii_alphabetic())
        || next("bors").is_some_and(|c| c.is_whitespace() || c == ':')
}

/// Is there an `&name;`, `&#64;` or `&#x40;`? CommonMark needs the `;`, so `&str`
/// and `a && b` are not references.
fn has_character_reference(text: &str) -> bool {
    text.split('&').skip(1).any(|after| {
        after.split_once(';').is_some_and(|(name, _)| {
            let name = name.strip_prefix('#').unwrap_or(name);
            !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric())
        })
    })
}

/// [`auto_text_ok`] on everything `review` would post: its body and every
/// inline comment. A bare approval has no text, so it passes.
pub fn review_text_ok(review: &PostedReview) -> bool {
    auto_text_ok(&review.body) && review.comments.iter().all(|c| auto_text_ok(&c.body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::perri_decisions::{InlineComment, ReviewEvent, Side};

    const UNSAFE: &[&str] = &[
        "thanks @someone",
        "cc @org/team",
        "@9lives",
        "mail a@example.com",
        "see https://example.com",
        "ftp://x",
        "WWW.example.com",
        "www.example.com",
        "MailTo:x",
        "[x](y)",
        "![x](y)",
        "![x][y]",
        "[x]: y",
        "<img src=x>",
        "<details>",
        "</details>",
        "<!-- hidden -->",
        "<?php",
        "Vec<String>",
        "`Vec<String>` in a code span",
        "```\n@decorator\n```",
        "thanks &#64;someone",
        "thanks &#x40;someone",
        "thanks &commat;someone",
        "thanks @&#97;b",
        "see https&#58;//example.com",
        "&lt;img&gt;",
    ];

    const SAFE: &[&str] = &[
        "",
        "Looks good. Two small things:\n- name\n- order",
        "a < b and b > a, x <= y, i<3",
        "an @ alone, and @ me",
        "arr[0] (then) [ok] : fine",
        "http and www without a dot",
        "50% <- that arrow",
        "ünïcode ✓",
        "ends with @",
        "ends with <",
        "take a &str or &mut self; not a String",
        "a && b; then c & d;",
        "ends with &",
    ];

    #[test]
    fn each_pattern_alone_is_refused_and_clean_text_passes() {
        for t in UNSAFE {
            assert!(!auto_text_ok(t), "{t:?} must be refused");
        }
        for t in SAFE {
            assert!(auto_text_ok(t), "{t:?} must pass");
        }
    }

    #[test]
    fn a_review_is_judged_on_its_body_and_on_every_comment() {
        let review = |body: &str, comment: &str| PostedReview {
            event: ReviewEvent::Approve,
            body: body.into(),
            comments: vec![
                InlineComment {
                    path: "a.rs".into(),
                    line: 1,
                    side: Side::Right,
                    body: "fine".into(),
                },
                InlineComment {
                    path: "b.rs".into(),
                    line: 1,
                    side: Side::Right,
                    body: comment.into(),
                },
            ],
        };
        assert!(review_text_ok(&review("ok", "ok")));
        assert!(review_text_ok(&PostedReview::bare_approval()));
        for t in UNSAFE {
            assert!(!review_text_ok(&review(t, "ok")), "body {t:?}");
            assert!(!review_text_ok(&review("ok", t)), "comment {t:?}");
        }
    }
}
