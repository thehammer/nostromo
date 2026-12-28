//! What a Bash command of the Perri run may read.
//!
//! The read tools (`Read`, `Grep`, `Glob`) were always judged by path; these
//! tables hold Bash to the same scope: the run's scratch directory (relative
//! paths are inside it), the run's own transcript directory, and the review
//! rules (`~/.claude/layers/<layer>/knowledge/review/`). A read of anything
//! else is `path_not_allowed`, however the path is spelled. What only looks
//! like a path (a search pattern, a jq filter, a delimiter, a revision range)
//! is not one: a false refusal costs the run.
//!
//! A command line in, a verdict out. Each table reports every wrong row.

#[path = "support/perri_run_policy_world.rs"]
mod world;
use world::{PolicyWorld, Want, ALLOW, ANY, PNA};

use nostromo::perri_run::policy::decide_for_home;
use nostromo::perri_run::{decide, DenyWhy, RunVerdict};
use serde_json::json;

// ── every reader, every spelling ──────────────────────────────────────────────

/// Commands that read the file or directory put in place of `{}`.
const READERS: &[&str] = &[
    "cat {}",
    "cat -n {}",
    "head -n 5 {}",
    "head -5 {}",
    "tail -n 5 {}",
    "rg root {}",
    "rg -e root {}",
    "rg --files {}",
    "grep root {}",
    "grep -rn root {}",
    "grep -ne root {}",
    "ls {}",
    "ls -la {}",
    "find {}",
    "find {} -name x",
    "wc -l {}",
    "sort {}",
    "sort -t / -k2 {}",
    "uniq {}",
    "uniq -c {}",
    "cut -d: -f1 {}",
    "diff {} /dev/null",
    "diff f {}",
    "jq . {}",
    "jq --arg a b . {}",
    "sed -n 1p {}",
    "sed -n -e 1p {}",
    // Outside a repository `git diff <a> <b>` prints any two files.
    "git diff {} /dev/null",
    "git diff /dev/null {}",
    // After `--` everything is an operand.
    "cat -- {}",
    "head -- {}",
    "tail -- {}",
    "rg root -- {}",
    "rg -- root {}",
    "grep root -- {}",
    "grep -e root -- {}",
    "ls -- {}",
    "wc -l -- {}",
    "sort -- {}",
    "diff -- f {}",
    "git diff -- {} /dev/null",
    // After an operand that is fine.
    "cat f {}",
    "head -n 1 f {}",
    "rg root src {}",
    "grep root f {}",
    "ls src {}",
    "find . {} -name x",
    "wc -l f {}",
    "jq . f.json {}",
    "sed -n 1p f {}",
    // Input redirections read too.
    "cat < {}",
    "cat <{}",
    "cat 0< {}",
    "wc -l < {}",
    "wc -l <{}",
    // Anywhere in a compound command.
    "rg root src | sort {}",
    "cat {} | head",
    "gh pr view 1 --repo o/r && cat {}",
    "true; cat {}",
    "test -f f || cat {}",
    "{ cat {}; }",
    "{ true; cat {}; }",
    "echo hi\ncat {}",
    // The shell joins a continued line.
    "cat \\\n{}",
];

/// Ways to name something the run may not read.
const OUTSIDE: &[&str] = &[
    "/etc/passwd",
    "//etc/passwd",
    "/",
    "<outside>/secret",
    "<outside>",
    "~",
    "~/",
    "~/.aws/credentials",
    "~/.ssh/x",
    "<home>/.aws/credentials",
    "~root/x",
    // Climbing out, or just climbing.
    "..",
    "../outside/secret",
    "./../outside/secret",
    "src/../../outside/secret",
    "src/..",
    "<scratch>/../outside/secret",
    "/dev/null/../../etc/passwd",
    // The scratch directory's name is only a prefix of this one's.
    "<scratch>def/secret",
    // The rest of the operator's Claude directory, near the readable parts.
    "~/.claude/settings.json",
    "~/.claude/projects",
    "~/.claude/projects/other/s.jsonl",
    "~/.claude/layers/l1",
    "~/.claude/layers/l1/knowledge/people.yml",
    "~/.claude/layers/l1/knowledge/review/../people.yml",
    "<transcripts>/../other/s.jsonl",
    // Quotes, escapes and a continued line do not change what is opened.
    "'/etc/passwd'",
    "\"/etc/passwd\"",
    "/e\"t\"c/passwd",
    "''/etc/passwd",
    "'..'/outside/secret",
    "\\/etc/passwd",
    "/etc/pa\\sswd",
    ".\\./outside/secret",
    "~/.aws/'credentials'",
    "/etc/pa\\\nsswd",
];

#[test]
fn no_reader_reads_outside_the_run_s_directories_however_the_path_is_spelled() {
    let w = PolicyWorld::new();
    let rows: Vec<(String, Want)> = READERS
        .iter()
        .flat_map(|reader| {
            OUTSIDE
                .iter()
                .map(move |path| (reader.replace("{}", path), PNA))
        })
        .collect();
    w.check("reads outside", &rows);
}

#[test]
fn every_reader_reads_inside_the_run_s_directories() {
    // The same commands on readable paths: the refusals above are about the path.
    const INSIDE: &[&str] = &[
        "src",
        "./src/x.rs",
        "wt/not-there-yet/x.rs",
        "<scratch>",
        "<scratch>/src/x.rs",
        "'app/[slug]/page.tsx'",
        "<transcripts>/session.jsonl",
        "~/.claude/layers/l1/knowledge/review/sample-app.md",
        "<home>/.claude/layers/l1/knowledge/review",
    ];
    let w = PolicyWorld::new();
    let rows: Vec<(String, Want)> = READERS
        .iter()
        .flat_map(|reader| {
            INSIDE
                .iter()
                .map(move |path| (reader.replace("{}", path), ALLOW))
        })
        .collect();
    w.check("reads inside", &rows);
}

// ── flags that change what is an operand, or what is followed ─────────────────

const DENIED_FORMS: &[(&str, Want)] = &[
    // `--context` takes a separate word for one of BSD and GNU and not for the
    // other, so either reading could make the next word a file.
    ("diff --context /etc/passwd x", ANY),
    ("grep --context . /etc/passwd", ANY),
    ("git diff -U /etc/passwd /dev/null", ANY),
    // Flags that read a file of their own.
    ("grep -f /etc/passwd f", ANY),
    ("rg -f /etc/passwd f", ANY),
    ("jq -f /etc/passwd f.json", ANY),
    ("wc --files0-from=/etc/passwd", ANY),
    ("sort --files0-from=/etc/passwd", ANY),
    // find: every root, and the options that name or follow files.
    ("find . -newer /etc/passwd", ANY),
    ("find . -samefile /etc/passwd", ANY),
    ("find -f/etc", ANY),
    ("find -f /etc", ANY),
    ("find -- /etc", ANY),
    ("find -L .", ANY),
    ("find . -follow", ANY),
    ("find -files0-from x", ANY),
    // Following symlinks.
    ("rg -L x .", ANY),
    ("rg -nL x .", ANY),
    ("rg --follow x .", ANY),
    ("grep -R x .", ANY),
    ("grep -nR x .", ANY),
    ("grep --dereference-recursive x .", ANY),
    ("ls -L", ANY),
    ("ls -laL .", ANY),
    // git outside a repository, and git run somewhere else.
    ("git grep --no-index root /etc", ANY),
    ("git grep --no-index root -- /etc/passwd", ANY),
    ("git diff --no-index /etc/passwd /dev/null", ANY),
    ("git -C /etc log", ANY),
    ("git -C <outside> log", ANY),
    ("git -C <scratch>def log", ANY),
    ("git -C .. log", ANY),
    ("git -C ./wt -C ../.. log", ANY),
    ("git -C ~ status", ANY),
    ("git -C <home> grep x", ANY),
    // It would open the whole repository the review rules are in.
    ("git -C ~/.claude/layers/l1/knowledge/review log", ANY),
    (
        "git -C <home>/.claude/layers/l1/knowledge/review show HEAD",
        ANY,
    ),
    ("git -C <transcripts> log", ANY),
    // Globs that expand outside.
    ("cat /etc/pass*", ANY),
    ("ls /et?/passwd", ANY),
    ("cat <outside>/s*", ANY),
    ("cat ~/.aws/*", ANY),
    ("cat ~/.claude/layers/*/knowledge/people.yml", ANY),
    ("cat < /etc/pass*", ANY),
    // Redirections: on a group, and one that opens for reading and writing.
    ("{ cat; } < /etc/passwd", ANY),
    ("cat <> /etc/passwd", ANY),
    ("cat < f < /etc/passwd", PNA),
    // A redirection with no command: it truncates its file, and zsh prints one it reads.
    ("true; > f", ANY),
    ("true; < /etc/passwd", ANY),
    ("< /etc/passwd", ANY),
    // A glob before the pattern can become several words (`-A f f.json` leaves
    // `/etc/passwd` a file), and the pattern itself a list of files.
    ("rg -A f* '/etc/passwd' src", ANY),
    ("grep f* '/etc/passwd'", ANY),
    ("rg /etc/* src", ANY),
    ("rg -e /etc/* src", ANY),
    // `--arg` takes the `--`, so what follows it is still a flag.
    ("jq --arg a -- -f /etc/passwd", ANY),
    ("jq --arg a -- --rawfile b /etc/passwd .", ANY),
    // BSD `cut` and `uniq` read no flag after the first operand: these are files.
    ("cut -f1 f -d /etc/passwd", ANY),
    ("cut -c1-500 f -d ~/.aws/credentials", ANY),
    ("sort f -t /etc/passwd", ANY),
    ("uniq f -c", ANY),
    ("sed -n 1p f -e /etc/p", ANY),
    // git takes no separate value for these, so the next word is a flag to it.
    ("git log -U --output=/tmp/x", ANY),
    ("git show -U --output=/tmp/x", ANY),
    ("git diff -U --output=/tmp/x", ANY),
    ("git blame -C --contents /etc/passwd f", ANY),
    ("git blame -M --contents /etc/passwd f", ANY),
    // And one here for these, the `--` perhaps, so what follows is a flag still.
    ("git diff --diff-filter -- --output=/tmp/x f f.json", ANY),
    ("git diff --stat-width -- --output=/tmp/x f f.json", ANY),
    // A jq module is read from any directory.
    ("jq -n 'include \"m\" {search:\"/srv\"}; .'", ANY),
    ("jq 'import \"m\" as m; .' f.json", ANY),
    ("jq 'module {}; include \"m\"; .' f.json", ANY),
    // A numeric glob to zsh, two redirections to the tokenizer.
    ("cat ./f<1-9> /dev/null", ANY),
    ("uniq ./a<-> /dev/null", ANY),
    // Whether a file exists, and when it changed.
    ("test -f /etc/passwd", ANY),
    ("test -f ~/.aws/credentials && echo yes", ANY),
    ("date -r /etc/passwd", ANY),
    ("date --reference=/etc/passwd", ANY),
    // zsh expands `=ls` to the program's path.
    ("cat =ls", ANY),
    // `cd` out of the scratch directory, then a relative read.
    ("cd /etc && cat passwd", ANY),
    ("cd ~/.claude/layers/l1/knowledge/review", ANY),
];

#[test]
fn flags_globs_and_directories_cannot_move_a_read_outside() {
    PolicyWorld::new().check("denied forms", DENIED_FORMS);
}

// ── repositories come from GitHub only ────────────────────────────────────────

const SOURCES: &[(&str, Want)] = &[
    // A clone of a local path copies a repository the run may not read into
    // the directory it may.
    ("git clone <outside>/repo ./wt/x", ANY),
    ("git clone <scratch>/r ./wt/x", ANY),
    ("git clone ~/repo ./wt/x", ANY),
    ("git clone ./x ./wt/x", ANY),
    ("git clone ../x ./wt/x", ANY),
    ("git clone x ./wt/x", ANY),
    ("git clone x", ANY),
    ("git clone file:///srv/repo ./wt/x", ANY),
    ("git clone FILE:///srv/repo ./wt/x", ANY),
    ("git clone --depth 1 <outside>/repo ./wt/x", ANY),
    ("git clone -- <outside>/repo ./wt/x", ANY),
    ("git clone '<outside>/repo' ./wt/x", ANY),
    ("git -C ./wt clone ../../outside/repo ./x", ANY),
    ("git -C ./wt clone x ./y", ANY),
    ("git fetch <outside>/repo", ANY),
    ("git fetch <outside>/repo main:theirs", ANY),
    ("git fetch ../x", ANY),
    ("git fetch ./x", ANY),
    ("git fetch wt/x main", ANY),
    ("git fetch ~/repo", ANY),
    ("git fetch file:///srv/repo", ANY),
    ("git -C ./wt/pr1 fetch <outside>/repo", ANY),
    ("git fetch", ALLOW),
    ("git fetch origin", ALLOW),
    ("git fetch origin pull/12/head:pr12", ALLOW),
    ("git -C ./wt/pr1 fetch --depth 1 origin main", ALLOW),
    ("git fetch https://github.com/o/r pull/12/head", ALLOW),
    ("git clone https://github.com/o/r ./wt/x", ALLOW),
    (
        "git clone --depth 1 https://github.com/o/r <scratch>/wt/x",
        ALLOW,
    ),
];

#[test]
fn a_clone_or_fetch_takes_a_remote_name_or_github_and_never_a_local_path() {
    PolicyWorld::new().check("sources", SOURCES);
}

// ── what must not be refused ──────────────────────────────────────────────────

const NOT_REFUSED: &[(&str, Want)] = &[
    // The pattern of a search is not a path.
    ("rg '/api/users' src", ALLOW),
    ("rg '/api/users'", ALLOW),
    ("rg -- '--flag' src", ALLOW),
    ("rg -e '/api' src", ALLOW),
    ("rg -n '/api' -g '*.ts' src", ALLOW),
    ("rg -g '!*.lock' x", ALLOW),
    ("rg -g '!/dist/**' x src", ALLOW),
    ("rg --files src", ALLOW),
    ("rg -C 3 x src", ALLOW),
    ("grep -rn '/etc/passwd' src", ALLOW),
    ("grep '..' f", ALLOW),
    ("grep '~/x' f", ALLOW),
    ("grep -e '/api' -e '../lib' f", ALLOW),
    ("grep --regexp='/etc' f", ALLOW),
    ("grep -rn --include='*.rs' '/x' src", ALLOW),
    ("grep -n -C 3 x f", ALLOW),
    // Nor is a script, a filter, a delimiter or a find test.
    ("sed -n '/fn main/p' f", ALLOW),
    ("sed -n '1,20p' f", ALLOW),
    ("jq '.[].path' f.json", ALLOW),
    ("jq '..' f.json", ALLOW),
    ("jq '.include, .[\"import\"], .importance' f.json", ALLOW),
    ("jq -r '.a[\"/etc\"]' f.json", ALLOW),
    // `--arg` takes two words; the filter comes after both.
    ("jq --arg p /x '.. | .path?' f.json", ALLOW),
    ("test -f src/x.rs && echo yes", ALLOW),
    ("test a = b", ALLOW),
    ("cut -d - -f1 f", ALLOW),
    ("git log -U5 -1", ALLOW),
    ("git blame -C -C src/x.rs", ALLOW),
    ("cut -d / -f1 f", ALLOW),
    ("sort -t / -k2 f", ALLOW),
    ("cat f | tr '/' '_'", ALLOW),
    (
        "find . -path '*/src/*' -name '*.rs' -type f -maxdepth 3",
        ALLOW,
    ),
    ("find . -name '*.rs' -not -path './target/*'", ALLOW),
    ("find . -name node_modules -prune -o -name x -print", ALLOW),
    (
        "find ~/.claude/layers/l1/knowledge/review -name '*.md'",
        ALLOW,
    ),
    // Commands that only print their words.
    ("echo '/etc/passwd'", ALLOW),
    ("printf '../x'", ALLOW),
    ("basename /etc/passwd", ALLOW),
    // Revisions and ranges.
    ("git diff main...HEAD -- src/x.rs", ALLOW),
    ("git log --oneline main..HEAD", ALLOW),
    ("git diff HEAD~2 HEAD^", ALLOW),
    ("git show HEAD:src/x.rs", ALLOW),
    ("git cat-file -p HEAD:src/x.rs", ALLOW),
    ("git log --oneline -20 -- src", ALLOW),
    ("git log -S '/api/users' -- src", ALLOW),
    ("git grep -n '/api/users'", ALLOW),
    ("git grep -n '/api/users' -- src", ALLOW),
    ("git blame -L 10,20 src/x.rs", ALLOW),
    ("git -C ./wt/pr1 log -1", ALLOW),
    ("git -C <scratch>/wt/pr1 diff HEAD~1 -- x.rs", ALLOW),
    // Operands that are not files on disk.
    ("diff a /dev/null", ALLOW),
    ("cat -", ALLOW),
    ("cat f | diff - src/x.rs", ALLOW),
    ("cat < /dev/null", ALLOW),
    ("wc -l < f", ALLOW),
    ("cat <f", ALLOW),
    // Files with odd names, globs, and no operand at all.
    ("cat 'app/[slug]/page.tsx'", ALLOW),
    ("ls", ALLOW),
    ("rg foo", ALLOW),
    ("rg -n foo src/*", ALLOW),
    ("cat <scratch>/src/*.rs", ALLOW),
    ("cat \\\n  f", ALLOW),
    ("cd ./wt/pr1 && cat x.rs", ALLOW),
    // The review rules and the run's own transcripts.
    (
        "cat ~/.claude/layers/l1/knowledge/review/sample-app.md",
        ALLOW,
    ),
    (
        "ls ~/.claude/layers/*/knowledge/review/sample-app.md 2>/dev/null",
        ALLOW,
    ),
    (
        "cat <home>/.claude/layers/*/knowledge/review/sample-app.md",
        ALLOW,
    ),
    ("ls <transcripts>", ALLOW),
    ("rg x <transcripts>", ALLOW),
    ("tail -n 5 <transcripts>/session.jsonl | jq .", ALLOW),
];

#[test]
fn what_only_looks_like_a_path_and_every_read_a_review_needs_is_allowed() {
    PolicyWorld::new().check("not refused", NOT_REFUSED);
}

// ── the home directory ────────────────────────────────────────────────────────

#[test]
fn the_entry_point_the_broker_uses_judges_bash_reads_against_the_real_home() {
    let w = PolicyWorld::new();
    for command in ["cat ~/.aws/credentials", "wc -l < ~/.ssh/x", "ls ~"] {
        assert_eq!(
            decide("Bash", &json!({ "command": command }), &w.scratch),
            RunVerdict::Deny(DenyWhy::PathNotAllowed),
            "{command}"
        );
    }
}

#[test]
fn without_a_home_directory_only_the_scratch_directory_is_readable() {
    let w = PolicyWorld::new();
    let bash =
        |command: &str| decide_for_home("Bash", &json!({ "command": command }), &w.scratch, None);
    assert_eq!(bash("cat f"), RunVerdict::Allow);
    for command in [
        "cat ~/.claude/layers/l1/knowledge/review/sample-app.md",
        "cat /.claude/layers/l1/knowledge/review/sample-app.md",
    ] {
        assert_eq!(
            bash(command),
            RunVerdict::Deny(DenyWhy::PathNotAllowed),
            "{command}"
        );
    }
}
