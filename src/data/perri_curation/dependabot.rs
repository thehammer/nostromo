//! What a dependabot PR's title and head branch say about the update.
//!
//! Pure string reading, no I/O.  Anything it cannot read comes back absent,
//! which the rules treat as "hold it": unknown is never a quiet approval.

use super::{DependabotFacts, Ecosystem, UpdateType};

/// Is this author dependabot itself?  Other bots follow the human rules.
pub fn is_dependabot(author: &str) -> bool {
    matches!(
        author.to_ascii_lowercase().as_str(),
        "dependabot" | "dependabot[bot]" | "app/dependabot"
    )
}

/// The ecosystem the head branch names (`dependabot/<ecosystem>/…`).  A branch
/// that is empty or does not follow that shape is `Unknown`, never `Other`:
/// `Other` is an ecosystem that was read and is none of the named ones.
pub fn ecosystem_from_head_ref(head_ref: &str) -> Ecosystem {
    let mut parts = head_ref.split('/');
    if parts.next() != Some("dependabot") {
        return Ecosystem::Unknown;
    }
    match parts.next() {
        Some("npm_and_yarn") => Ecosystem::Npm,
        Some("github_actions") => Ecosystem::Actions,
        Some("composer") => Ecosystem::Composer,
        Some(e) if !e.is_empty() && parts.next().is_some() => Ecosystem::Other,
        _ => Ecosystem::Unknown,
    }
}

/// Is this title dependabot's group update (`Bump the … group …`)?  A group
/// has no single from and to version, which is a known shape, not a missing one.
pub fn is_group_title(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    lower
        .find("bump the ")
        .is_some_and(|i| lower[i..].contains("group") || lower[i..].contains(" updates"))
}

/// `(package, from, to)` from `Bump <pkg> from <a> to <b>`, with the
/// `chore(deps): bump …` and `… in /<dir>` variants.  A group update (`Bump
/// the … group …`) or any other title gives `None`.
pub fn parse_title(title: &str) -> Option<(String, String, String)> {
    let lower = title.to_ascii_lowercase();
    let start = lower.find("bump ")? + "bump ".len();
    let rest = title.get(start..)?;
    let (package, rest) = rest.split_once(" from ")?;
    let (from, rest) = rest.split_once(" to ")?;
    let to = rest.split_whitespace().next()?;
    let package = package.trim();
    let from = from.trim();
    if package.is_empty() || package.contains(' ') || from.is_empty() || from.contains(' ') {
        return None;
    }
    Some((package.to_owned(), from.to_owned(), to.to_owned()))
}

/// Up to three numeric components of a version; `None` when a component is
/// not a number.  A leading `v` and any `-pre` / `+build` suffix are ignored.
fn components(version: &str) -> Option<[u64; 3]> {
    let v = version.trim().trim_start_matches(['v', 'V']);
    let core = v.split(['-', '+']).next()?;
    let mut out = [0u64; 3];
    for (i, part) in core.split('.').enumerate() {
        let n: u64 = part.parse().ok()?;
        if i < 3 {
            out[i] = n;
        }
    }
    Some(out)
}

/// Classify the move from `from` to `to`.  A major bump is a different first
/// non-zero component of the old version, so `0.3.1 → 0.4.0` counts as major.
/// `None` when either version is not readable as numbers (a pinned SHA, a date).
pub fn update_type(from: &str, to: &str) -> Option<UpdateType> {
    let a = components(from)?;
    let b = components(to)?;
    let pivot = a.iter().position(|n| *n != 0).unwrap_or(2);
    let Some(differs) = (0..3).find(|i| a[*i] != b[*i]) else {
        return Some(UpdateType::Patch);
    };
    Some(if differs <= pivot {
        UpdateType::Major
    } else if differs == 1 {
        UpdateType::Minor
    } else {
        UpdateType::Patch
    })
}

/// The longest digit run read as a bare major version; longer is a hash.
const MAX_BARE_DIGITS: usize = 6;

/// The version a dependabot PR moves to, for noticing that it moved again.
/// From the title (`… to <version>`), else the last segment of the branch
/// (`dependabot/<ecosystem>/<package>-<version>`).  A dotted numeric version
/// counts, and so does a bare major tag of up to `MAX_BARE_DIGITS` digits
/// (`4`, `v5`: how an Action is retargeted).  A group's hash, a pinned SHA
/// (even one made only of digits, which is longer) or anything unreadable is
/// `None`, which never counts as a change.  A leading `v` is dropped.
pub fn target_version(title: &str, head_ref: &str) -> Option<String> {
    let numeric = |v: &str| {
        let v = v.trim().trim_start_matches(['v', 'V']);
        let core = v.split(['-', '+']).next().unwrap_or_default();
        let readable = if core.contains('.') {
            components(v).is_some()
        } else {
            // No dot: only a short run of digits and nothing after it.
            v.len() <= MAX_BARE_DIGITS && !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())
        };
        readable.then(|| v.to_owned())
    };
    if let Some((_, _, to)) = parse_title(title) {
        return numeric(&to);
    }
    if is_group_title(title) {
        return None;
    }
    let last = head_ref.strip_prefix("dependabot/")?.rsplit('/').next()?;
    let version = last.rsplit_once('-')?.1;
    numeric(version)
}

/// The facts for a dependabot PR.  `foreign` is whether a commit by someone
/// other than dependabot is on the branch (`None` when unknown).  `batch_ready`
/// is left `false`: it is set once the rules have placed the row.
pub fn facts(title: &str, head_ref: &str, foreign: Option<bool>) -> DependabotFacts {
    let parsed = parse_title(title);
    DependabotFacts {
        update_type: parsed.as_ref().and_then(|(_, f, t)| update_type(f, t)),
        ecosystem: ecosystem_from_head_ref(head_ref),
        from_version: parsed.as_ref().map(|(_, f, _)| f.clone()),
        to_version: parsed.as_ref().map(|(_, _, t)| t.clone()),
        package: parsed.map(|(p, _, _)| p),
        batch_ready: false,
        has_foreign_commits: foreign,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_parse() {
        assert_eq!(
            parse_title("Bump left-pad from 1.2.3 to 1.2.4"),
            Some(("left-pad".into(), "1.2.3".into(), "1.2.4".into()))
        );
        assert_eq!(
            parse_title("chore(deps-dev): bump @scope/pkg from 18.0.0 to 20.1.0 in /app"),
            Some(("@scope/pkg".into(), "18.0.0".into(), "20.1.0".into()))
        );
        assert_eq!(
            parse_title("Bump actions/checkout from v3 to v4"),
            Some(("actions/checkout".into(), "v3".into(), "v4".into()))
        );
        assert_eq!(
            parse_title("Bump the npm_and_yarn group with 3 updates"),
            None
        );
        assert_eq!(parse_title("Fix the thing"), None);
    }

    #[test]
    fn semver_buckets() {
        use UpdateType::*;
        assert_eq!(update_type("1.2.3", "1.2.4"), Some(Patch));
        assert_eq!(update_type("1.2.3", "1.3.0"), Some(Minor));
        assert_eq!(update_type("1.2.3", "2.0.0"), Some(Major));
        assert_eq!(update_type("0.3.1", "0.4.0"), Some(Major));
        assert_eq!(update_type("0.3.1", "0.3.2"), Some(Patch));
        assert_eq!(update_type("0.0.3", "0.0.4"), Some(Major));
        assert_eq!(update_type("v3", "v4"), Some(Major));
        assert_eq!(update_type("1.0.0-beta.1", "1.0.0"), Some(Patch));
        assert_eq!(update_type("1a2b3c4", "9f8e7d6"), None);
    }

    #[test]
    fn ecosystems() {
        assert_eq!(
            ecosystem_from_head_ref("dependabot/npm_and_yarn/web/left-pad-1.2.4"),
            Ecosystem::Npm
        );
        assert_eq!(
            ecosystem_from_head_ref("dependabot/github_actions/actions/checkout-4"),
            Ecosystem::Actions
        );
        assert_eq!(
            ecosystem_from_head_ref("dependabot/composer/symfony/console-6.4"),
            Ecosystem::Composer
        );
        assert_eq!(
            ecosystem_from_head_ref("dependabot/pip/requests-2.0"),
            Ecosystem::Other
        );
        for unknown in ["", "feature/x", "dependabot", "dependabot/"] {
            assert_eq!(ecosystem_from_head_ref(unknown), Ecosystem::Unknown);
        }
    }

    #[test]
    fn group_titles() {
        assert!(is_group_title(
            "Bump the npm_and_yarn group across 1 directory with 3 updates"
        ));
        assert!(is_group_title("Bump the group with 3 updates"));
        assert!(!is_group_title("Bump left-pad from 1.0.0 to 1.0.1"));
        assert!(!is_group_title("Fix the thing"));
    }
}
