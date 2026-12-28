//! A symlink inside what the Perri run may read is judged by where it leads.
//!
//! The run's git settings check out no symlinks, but the policy does not lean
//! on that: a path that goes through a link to somewhere the run may not read
//! is refused, for the read tools and for Bash, and so is a link that leads
//! nowhere or in a circle. A link that stays inside the scratch directory is
//! an ordinary path.
//!
//! Real directories and real links. Each table reports every wrong row.

#[path = "support/perri_run_policy_world.rs"]
mod world;
use world::{link, write, PolicyWorld, Want, ALLOW, ANY, PNA};

/// A world whose scratch directory holds links of every kind.
fn linked() -> PolicyWorld {
    let w = PolicyWorld::new();
    let s = &w.scratch;
    write(&s.join("real/file.txt"), "one\n");
    write(&s.join("safe/a.txt"), "one\n");
    write(&s.join("safe/lib.rs"), "fn main() {}\n");
    write(&s.join("wt/plain.txt"), "one\n");
    write(&s.join("sub/plain.txt"), "one\n");
    // Out of the scratch directory.
    link(&s.join("file-abs"), w.outside.join("secret"));
    link(&s.join("file-rel"), "../outside/secret");
    link(&s.join("dir-abs"), &w.outside);
    link(&s.join("dir-rel"), "../outside");
    link(&s.join("chain-1"), "chain-2");
    link(&s.join("chain-2"), "real/../file-rel");
    link(&s.join("wt/link"), "../../outside/secret");
    // Nowhere, and in a circle.
    link(&s.join("dangling-out"), w.outside.join("missing"));
    link(&s.join("dangling-in"), "real/missing");
    link(&s.join("loop-a"), "loop-b");
    link(&s.join("loop-b"), "loop-a");
    // Inside the scratch directory.
    link(&s.join("ok-file"), "real/file.txt");
    link(&s.join("ok-dir"), s.join("real"));
    link(&s.join("ok-chain"), "ok-file");
    // Only reachable after a `cd ./sub`: the same names at the top do not exist.
    link(&s.join("sub/evil"), w.outside.join("secret"));
    link(&s.join("sub/evil-dir"), "../../outside");
    write(&s.join("sub/deeper/plain.txt"), "one\n");
    link(&s.join("sub/deeper/evil2"), w.outside.join("secret"));
    w
}

/// Paths in [`linked`] that lead somewhere the run may not read, or nowhere.
const ESCAPING: &[&str] = &[
    "file-abs",
    "./file-abs",
    "<scratch>/file-abs",
    "file-rel",
    "dir-abs",
    "dir-abs/",
    "dir-abs/secret",
    "<scratch>/dir-abs/secret",
    "dir-rel",
    "./dir-rel/secret",
    // Not there yet, but under a link that leads out.
    "dir-abs/not-yet/x",
    "chain-1",
    "wt/link",
    "sub/evil-dir/secret",
    "dangling-out",
    "dangling-in",
    "loop-a",
    "loop-a/x",
];

/// Paths in [`linked`] that stay inside.
const STAYING: &[&str] = &[
    "real/file.txt",
    "ok-file",
    "<scratch>/ok-file",
    "ok-chain",
    "ok-dir",
    "ok-dir/file.txt",
    // Not there yet, under a real directory.
    "real/not-yet",
    "real/not-yet/x.rs",
    "ok-dir/not-yet",
];

const BASH_READS: &[&str] = &[
    "cat {}",
    "head -n 5 {}",
    "rg x {}",
    "grep -rn x {}",
    "ls {}",
    "find {} -name x",
    "diff real/file.txt {}",
    "git diff {} /dev/null",
    "jq . {}",
    "sed -n 1p {}",
    "cat < {}",
    "wc -l <{}",
    "true && cat {}",
];

fn bash_rows(paths: &[&str], want: Want) -> Vec<(String, Want)> {
    BASH_READS
        .iter()
        .flat_map(|read| paths.iter().map(move |p| (read.replace("{}", p), want)))
        .collect()
}

#[test]
fn a_bash_read_through_a_link_that_leads_out_nowhere_or_in_a_circle_is_refused() {
    linked().check("escaping links", &bash_rows(ESCAPING, PNA));
}

#[test]
fn a_bash_read_through_a_link_that_stays_inside_or_of_a_file_not_there_yet_is_allowed() {
    linked().check("staying links", &bash_rows(STAYING, ALLOW));
}

// ── the read tools ────────────────────────────────────────────────────────────

fn tool_rows(paths: &[&str], want: Want) -> Vec<(&'static str, String, Want)> {
    paths
        .iter()
        .flat_map(|p| {
            [
                ("Read", format!(r#"{{"file_path":"{p}"}}"#), want),
                ("Grep", format!(r#"{{"pattern":"x","path":"{p}"}}"#), want),
                ("Glob", format!(r#"{{"pattern":"*","path":"{p}"}}"#), want),
            ]
        })
        .collect()
}

#[track_caller]
fn check_tool_rows(table: &str, rows: &[(&'static str, String, Want)]) {
    let rows: Vec<(&str, &str, Want)> = rows.iter().map(|(t, i, w)| (*t, i.as_str(), *w)).collect();
    linked().check_tools(table, &rows);
}

#[test]
fn a_read_tool_through_a_link_that_leads_out_nowhere_or_in_a_circle_is_refused() {
    check_tool_rows("escaping links", &tool_rows(ESCAPING, PNA));
    linked().check_tools(
        "glob patterns through a link",
        &[
            ("Glob", r#"{"pattern":"dir-abs/*"}"#, PNA),
            ("Glob", r#"{"pattern":"<scratch>/dir-rel/*"}"#, PNA),
            (
                "Glob",
                r#"{"pattern":"evil-dir/*","path":"<scratch>/sub"}"#,
                PNA,
            ),
            ("Glob", r#"{"pattern":"safe/*"}"#, ALLOW),
        ],
    );
}

#[test]
fn a_read_tool_through_a_link_that_stays_inside_or_of_a_file_not_there_yet_is_allowed() {
    let rows: Vec<_> = tool_rows(STAYING, ALLOW)
        .into_iter()
        // `Glob` looks under a directory; most of these are files.
        .filter(|(tool, ..)| *tool != "Glob")
        .collect();
    check_tool_rows("staying links", &rows);
    linked().check_tools(
        "glob patterns that stay inside",
        &[
            ("Glob", r#"{"pattern":"*","path":"ok-dir"}"#, ALLOW),
            (
                "Glob",
                r#"{"pattern":"*.txt","path":"<scratch>/real"}"#,
                ALLOW,
            ),
            (
                "Glob",
                r#"{"pattern":"**/*.rs","path":"real/not-yet"}"#,
                ALLOW,
            ),
        ],
    );
}

// ── globs ─────────────────────────────────────────────────────────────────────

#[test]
fn a_glob_that_expands_to_a_link_that_leads_out_is_refused_and_one_that_does_not_is_allowed() {
    linked().check(
        "globs",
        &[
            ("cat ./*", ANY),
            ("cat <scratch>/*", ANY),
            ("cat wt/*", ANY),
            ("cat wt/l*", ANY),
            ("cat w?/link", ANY),
            ("cat w*/link", ANY),
            ("cat s*/evil", ANY),
            ("cat file-[ar]*", ANY),
            ("rg x ./d*", ANY),
            ("ls dir-*/secret", ANY),
            ("cat safe/a.txt wt/l*", ANY),
            ("cat loop-*", ANY),
            ("cat safe/*", ALLOW),
            ("cat ./safe/*", ALLOW),
            ("cat safe/l*", ALLOW),
            ("cat s?fe/lib.rs", ALLOW),
            ("cat wt/p*", ALLOW),
            ("cat ok-*/file.txt", ALLOW),
        ],
    );
    // The same command where every entry is an ordinary one.
    PolicyWorld::new().check(
        "globs without links",
        &[("cat ./*", ALLOW), ("rg x <scratch>/*", ALLOW)],
    );
}

// ── git, cd and where a relative path is read from ────────────────────────────

#[test]
fn git_directories_and_the_paths_git_writes_do_not_go_through_a_link_that_leads_out() {
    linked().check(
        "git through links",
        &[
            ("git -C ./dir-abs log", ANY),
            ("git -C <scratch>/dir-rel log", ANY),
            ("git -C ./loop-a log", ANY),
            ("git -C ./dir-abs fetch origin", ANY),
            ("git -C ./sub/evil-dir log", ANY),
            ("git -C ./sub -C ./evil-dir log", ANY),
            // An operand is read from the `-C` directory.
            ("git -C ./sub diff evil /dev/null", ANY),
            ("git worktree add ./dir-abs/x abc", ANY),
            ("git worktree add ./dir-abs/not-yet/x abc", ANY),
            ("git -C ./sub worktree add ./evil-dir/x abc", ANY),
            ("git worktree remove ./dir-abs/x", ANY),
            ("git clone https://github.com/o/r ./dir-abs/x", ANY),
            ("git clone https://github.com/o/r ./dangling-out", ANY),
            // With no directory given, git names it after the repository.
            ("git clone https://github.com/o/dir-abs", ANY),
            ("git clone https://github.com/o/dir-abs.git", ANY),
            ("git fetch dir-abs", ANY),
            (
                "git -C ./sub clone https://github.com/o/r ./evil-dir/x",
                ANY,
            ),
            ("git -C ./real log", ALLOW),
            ("git -C ./ok-dir log", ALLOW),
            ("git worktree add ./real/x abc", ALLOW),
            ("git worktree add ./real/not-yet/x abc", ALLOW),
            ("git clone https://github.com/o/r ./real/r", ALLOW),
        ],
    );
}

#[test]
fn a_relative_path_after_a_cd_is_judged_from_every_directory_it_could_be_read_from() {
    linked().check(
        "cd",
        &[
            ("cd ./dir-abs", ANY),
            ("cd <scratch>/dir-rel", ANY),
            ("cd ./loop-a", ANY),
            ("cd ./dir-abs && cat secret", ANY),
            ("cd ./sub && cat evil", ANY),
            ("cd ./sub; cat evil", ANY),
            ("cd ./sub\ncat evil", ANY),
            ("cd <scratch>/sub && cat evil", ANY),
            ("{ cd ./sub; cat evil; }", ANY),
            ("{ cd ./sub; }; cat evil", ANY),
            ("cd ./sub && rg x evil", ANY),
            ("cd ./sub && cat < evil", ANY),
            ("cd ./sub && cat ./e*", ANY),
            ("cd ./sub && ls evil-dir", ANY),
            ("cd ./sub && git -C ./evil-dir log", ANY),
            ("cd ./sub && git worktree add ./evil-dir/x abc", ANY),
            ("cd ./sub && cd ./evil-dir", ANY),
            ("cd ./sub && cd ./deeper && cat evil2", ANY),
            ("cd ./sub && true && cat plain.txt evil", ANY),
            // The `cd` that fails, runs in a pipeline's subshell or is skipped
            // leaves the shell where it was.
            ("cd ./missing; cat file-abs", ANY),
            ("cd ./sub | cat file-abs", ANY),
            ("test -f missing && cd ./sub; cat file-abs", ANY),
            ("cd ./sub && cat plain.txt", ALLOW),
            ("cd ./sub; cat plain.txt", ALLOW),
            ("cd ./sub && cd ./deeper && cat plain.txt", ALLOW),
            ("cd ./real && cat file.txt", ALLOW),
        ],
    );
}

#[test]
fn a_recursive_diff_does_not_read_through_a_link_inside_the_directories_it_compares() {
    // `diff -r` follows the links it meets.
    linked().check(
        "diff -r",
        &[
            ("diff -r sub safe", ANY),
            ("diff -ru safe wt", ANY),
            ("diff --recursive sub safe", ANY),
            // Without it, the files the two directories share by name.
            ("diff sub safe", PNA),
            ("diff safe sub", PNA),
            ("diff safe real", ALLOW),
        ],
    );
}

// ── the review rules ──────────────────────────────────────────────────────────

#[test]
fn a_link_in_the_review_rules_that_leads_out_is_refused_but_a_layer_may_itself_be_a_link() {
    let w = PolicyWorld::new();
    let layers = w.home.join(".claude/layers");
    let review = layers.join("l1/knowledge/review");
    link(&review.join("leak"), w.outside.join("secret"));
    link(&review.join("leak-dir"), &w.outside);
    // Another layer, kept elsewhere by the operator and linked in.
    let kept = w.home.join("kept-elsewhere/layer");
    write(&kept.join("knowledge/review/sample-app.md"), "rules\n");
    write(&kept.join("knowledge/people.yml"), "x\n");
    link(
        &kept.join("knowledge/review/leak"),
        w.outside.join("secret"),
    );
    link(&layers.join("linked"), &kept);

    w.check(
        "review rules",
        &[
            ("cat ~/.claude/layers/l1/knowledge/review/leak", PNA),
            (
                "cat <home>/.claude/layers/l1/knowledge/review/leak-dir/secret",
                PNA,
            ),
            ("cat ~/.claude/layers/linked/knowledge/review/leak", PNA),
            ("cat ~/.claude/layers/linked/knowledge/people.yml", PNA),
            ("cat ~/.claude/layers/l1/knowledge/review/*", ANY),
            ("cat ~/.claude/layers/*/knowledge/review/leak", ANY),
            // Only as the layer: not by where it is kept.
            (
                "cat ~/kept-elsewhere/layer/knowledge/review/sample-app.md",
                PNA,
            ),
            (
                "cat ~/.claude/layers/l1/knowledge/review/sample-app.md",
                ALLOW,
            ),
            (
                "cat ~/.claude/layers/linked/knowledge/review/sample-app.md",
                ALLOW,
            ),
            ("rg x ~/.claude/layers/linked/knowledge/review", ALLOW),
            (
                "ls ~/.claude/layers/*/knowledge/review/sample-app.md",
                ALLOW,
            ),
        ],
    );
    w.check_tools(
        "review rules",
        &[
            (
                "Read",
                r#"{"file_path":"~/.claude/layers/l1/knowledge/review/leak"}"#,
                PNA,
            ),
            (
                "Grep",
                r#"{"pattern":"x","path":"<home>/.claude/layers/l1/knowledge/review/leak-dir"}"#,
                PNA,
            ),
            (
                "Read",
                r#"{"file_path":"<home>/.claude/layers/linked/knowledge/review/leak"}"#,
                PNA,
            ),
            (
                "Read",
                r#"{"file_path":"~/.claude/layers/linked/knowledge/people.yml"}"#,
                PNA,
            ),
            (
                "Read",
                r#"{"file_path":"~/.claude/layers/linked/knowledge/review/sample-app.md"}"#,
                ALLOW,
            ),
            (
                "Glob",
                r#"{"pattern":"*/knowledge/review/sample-app.md","path":"<home>/.claude/layers"}"#,
                ALLOW,
            ),
        ],
    );
}
