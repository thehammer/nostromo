//! Lambert NF1: the two host ports the framer needs, a headless-run process
//! runner and the notifier that tells the operator's session a run finished.
//!
//! Contract under test (`nostromo::lambert_host::runner::ProcessRunner` and
//! `nostromo::lambert_host::notifier::SessionNotifier`, implementing
//! `lambert_core`'s `HeadlessRunner` and `FrameNotifier`):
//!
//! * the runner starts `<executable> <spec.args...>` exactly as given (no
//!   shell), in `spec.cwd`, with the inherited environment plus `spec.env`
//!   plus `NOSTROMO_LAMBERT_FRAMER=1`, feeds `spec.stdin` and closes it, and
//!   answers what the child printed on stdout and how it exited; a non-zero
//!   exit is a finished run, a death by signal has no exit code;
//! * a run past `spec.timeout` answers `Timeout`, and a child is never left
//!   running after a timeout or after the run future is dropped;
//! * the child's stderr is discarded: nothing it writes (and no path of the
//!   executable) reaches the logs or the answer;
//! * a child that cannot be started answers `Spawn(<short class>)`, a class
//!   with no path in it;
//! * the notifier hands the operator's session exactly one notice per
//!   finished run under the key `lambert-frame:<tag>#<run id>`, which is its
//!   own notice class; a notice waiting unwritten is replaced by one that
//!   still says what the earlier one said; no tag or a dead session is not an
//!   error.
//!
//! The runner tests drive a fake `claude`, a `#!/bin/sh` script in a temp dir
//! that records what it was given and prints canned output. They hold a
//! process-wide gate so that no test forks while another is between writing
//! its script and executing it (the classic "text file busy" race), and so
//! the timing assertions are not made under the load of the other tests.

use std::collections::{HashMap, VecDeque};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use lambert_core::framer::runner::{HeadlessRunner, RunOutput, RunSpec, RunnerError};
use lambert_core::framer::{FrameNotifier, RunNotice};
use lambert_core::status::FrameRunState;
use nostromo::ipc::session_manager::{NoticeDelivery, LAMBERT_FRAME_KEY_PREFIX};
use nostromo::lambert_host::notifier::{NoticePort, SessionNotifier};
use nostromo::lambert_host::runner::ProcessRunner;

// ── rig ───────────────────────────────────────────────────────────────────────

/// A marker the fake `claude` writes to its stderr. It must appear nowhere.
const STDERR_MARKER: &str = "REDD-STDERR-MARKER-5d1f0c7e";

/// A directory-name fragment of the fake executable's path. It must appear in
/// no log line and in no `Spawn` class.
const SECRET_DIR_PREFIX: &str = "redd-secret-path-";

static GATE: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();

async fn serial() -> tokio::sync::MutexGuard<'static, ()> {
    GATE.get_or_init(|| tokio::sync::Mutex::new(()))
        .lock()
        .await
}

/// Every script starts by recording what it was given into `$REC`: its argv
/// (one `<arg>` per line), its working directory, its environment and its pid.
const PROLOGUE: &str = r#"#!/bin/sh
REC='__REC__'
: > "$REC/argv"
for a in "$@"; do printf '<%s>\n' "$a" >> "$REC/argv"; done
pwd -P > "$REC/pwd"
env > "$REC/env"
echo $$ > "$REC/pid"
"#;

/// A fake `claude` and the directories it works with.
struct Rig {
    _root: tempfile::TempDir,
    cwd: tempfile::TempDir,
    exe: PathBuf,
    rec: PathBuf,
}

impl Rig {
    /// A script that records (see [`PROLOGUE`]) and then runs `body`, in which
    /// `$REC` is the record directory and `$REC/canned` the canned stdout.
    fn new(body: &str) -> Self {
        let root = tempfile::Builder::new()
            .prefix(SECRET_DIR_PREFIX)
            .tempdir()
            .unwrap();
        let rec = root.path().join("rec");
        std::fs::create_dir(&rec).unwrap();
        let exe = root.path().join("claude");
        let script = format!(
            "{}{}\n",
            PROLOGUE.replace("__REC__", rec.to_str().unwrap()),
            body
        );
        std::fs::write(&exe, script).unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        Rig {
            _root: root,
            cwd: tempfile::tempdir().unwrap(),
            exe,
            rec,
        }
    }

    fn canned(self, stdout: &str) -> Self {
        std::fs::write(self.rec.join("canned"), stdout).unwrap();
        self
    }

    fn runner(&self) -> ProcessRunner {
        ProcessRunner::with_executable(&self.exe)
    }

    /// No args, no stdin, no extra env, the rig's own cwd, a generous timeout.
    fn spec(&self) -> RunSpec {
        RunSpec {
            args: vec![],
            stdin: String::new(),
            cwd: self.cwd.path().to_path_buf(),
            env: vec![],
            timeout: Duration::from_secs(30),
        }
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.rec.join(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
    }

    fn argv(&self) -> Vec<String> {
        self.read("argv")
            .lines()
            .map(|l| l[1..l.len() - 1].to_string())
            .collect()
    }

    fn env(&self) -> HashMap<String, String> {
        self.read("env")
            .lines()
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }
}

/// Stdin recorded to `$REC/stdin`, then the canned stdout.
const RECORD_STDIN_THEN_CANNED: &str = r#"cat > "$REC/stdin"
cat "$REC/canned""#;

fn pid_alive(pid: i32) -> bool {
    // A killed child nobody has reaped yet is a zombie: gone, as far as "not
    // left running" goes.
    if let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        let state = stat
            .rsplit(')')
            .next()
            .unwrap_or("")
            .trim_start()
            .chars()
            .next();
        return state != Some('Z');
    }
    if Path::new("/proc/self").exists() {
        return false; // Linux, and no such process
    }
    let out = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .expect("ps");
    let stat = String::from_utf8_lossy(&out.stdout);
    let stat = stat.trim();
    !stat.is_empty() && !stat.starts_with('Z')
}

/// The pid the fake `claude` recorded (waits for the script to get that far).
async fn recorded_pid(rec: &Path) -> i32 {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(pid) = std::fs::read_to_string(rec.join("pid"))
            .ok()
            .and_then(|s| s.trim().parse().ok())
        {
            return pid;
        }
        assert!(Instant::now() < deadline, "the fake claude never started");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn assert_gone_soon(pid: i32) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while pid_alive(pid) {
        assert!(Instant::now() < deadline, "child {pid} was left running");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn same_dir(a: &Path, b: &Path) -> bool {
    a.canonicalize().unwrap() == b.canonicalize().unwrap()
}

// ── the runner: what the child is given ───────────────────────────────────────

#[tokio::test]
async fn the_child_is_given_exactly_the_args_it_was_handed_with_no_shell_in_between() {
    let _gate = serial().await;
    let rig = Rig::new(RECORD_STDIN_THEN_CANNED).canned("{}\n");
    let args: Vec<String> = [
        "-p",
        "--output-format",
        "json",
        "--json-schema",
        r#"{"type":"object","a b":"c>d"}"#,
        "two words",
        r#"say "hi" and 'bye'"#,
        "",
        "  ",
        "$HOME `uname` ; true && echo nope",
        "--flag=value with = sign",
        "unicode é 日本語",
        "*",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    let mut spec = rig.spec();
    spec.args = args.clone();

    rig.runner().run(spec).await.expect("the run finishes");

    assert_eq!(rig.argv(), args);
}

#[tokio::test]
async fn the_child_runs_in_the_requested_working_directory() {
    let _gate = serial().await;
    let rig = Rig::new(RECORD_STDIN_THEN_CANNED).canned("{}\n");
    let elsewhere = tempfile::tempdir().unwrap();
    let mut spec = rig.spec();
    spec.cwd = elsewhere.path().to_path_buf();

    rig.runner().run(spec).await.expect("the run finishes");

    let pwd = PathBuf::from(rig.read("pwd").trim());
    assert!(
        same_dir(&pwd, elsewhere.path()),
        "ran in {pwd:?}, wanted {:?}",
        elsewhere.path()
    );
}

#[tokio::test]
async fn the_child_sees_the_requested_env_the_framer_marker_and_the_inherited_env() {
    let _gate = serial().await;
    let rig = Rig::new(RECORD_STDIN_THEN_CANNED).canned("{}\n");
    let mut spec = rig.spec();
    spec.env = vec![
        ("REDD_PLAIN".into(), "v1".into()),
        ("REDD_SPACES".into(), "a b  c".into()),
        ("REDD_EQUALS".into(), "x=y=z".into()),
        ("REDD_UNICODE".into(), "é日本".into()),
        ("REDD_EMPTY".into(), "".into()),
    ];

    rig.runner().run(spec).await.expect("the run finishes");

    let env = rig.env();
    assert_eq!(env.get("REDD_PLAIN").map(String::as_str), Some("v1"));
    assert_eq!(env.get("REDD_SPACES").map(String::as_str), Some("a b  c"));
    assert_eq!(env.get("REDD_EQUALS").map(String::as_str), Some("x=y=z"));
    assert_eq!(env.get("REDD_UNICODE").map(String::as_str), Some("é日本"));
    assert_eq!(env.get("REDD_EMPTY").map(String::as_str), Some(""));
    assert_eq!(
        env.get("NOSTROMO_LAMBERT_FRAMER").map(String::as_str),
        Some("1"),
        "the child is told it is a framer run"
    );
    assert!(
        env.get("PATH").is_some_and(|p| !p.is_empty()),
        "the environment is inherited, not replaced: {env:?}"
    );
}

#[tokio::test]
async fn multi_line_unicode_stdin_reaches_the_child_intact() {
    let _gate = serial().await;
    let rig = Rig::new(RECORD_STDIN_THEN_CANNED).canned("{}\n");
    let mut spec = rig.spec();
    spec.stdin = "first line\n\n  indented é\n日本語 — dash\nno trailing newline".into();

    rig.runner()
        .run(spec.clone())
        .await
        .expect("the run finishes");

    assert_eq!(rig.read("stdin"), spec.stdin);
}

#[tokio::test]
async fn a_stdin_larger_than_a_pipe_buffer_reaches_the_child_intact() {
    let _gate = serial().await;
    let rig = Rig::new(RECORD_STDIN_THEN_CANNED).canned("{}\n");
    let mut spec = rig.spec();
    spec.stdin = (0..8000)
        .map(|i| format!("line {i:05} with some padding é日本\n"))
        .collect();
    assert!(spec.stdin.len() > 200_000);

    let out = tokio::time::timeout(Duration::from_secs(30), rig.runner().run(spec.clone()))
        .await
        .expect("the run does not hang")
        .expect("the run finishes");

    assert_eq!(out.exit_code, Some(0));
    assert_eq!(rig.read("stdin"), spec.stdin);
}

#[tokio::test]
async fn a_child_echoing_a_large_stdin_back_while_it_reads_does_not_deadlock_the_runner() {
    let _gate = serial().await;
    // Passes stdin straight to stdout: the child stops reading when its stdout
    // pipe is full, so a runner that finishes writing stdin before it starts
    // reading stdout would wait forever.
    let rig = Rig::new("cat");
    let mut spec = rig.spec();
    spec.stdin = (0..8000)
        .map(|i| format!("echo {i:05} with some padding é日本\n"))
        .collect();

    let out = tokio::time::timeout(Duration::from_secs(30), rig.runner().run(spec.clone()))
        .await
        .expect("the run does not deadlock")
        .expect("the run finishes");

    assert_eq!(out.exit_code, Some(0));
    assert_eq!(out.stdout, spec.stdin);
}

#[tokio::test]
async fn a_child_that_exits_without_reading_its_stdin_is_a_normal_finish() {
    let _gate = serial().await;
    let rig = Rig::new("echo early; exit 4");
    let mut spec = rig.spec();
    spec.stdin = "x".repeat(400_000);

    let out = tokio::time::timeout(Duration::from_secs(30), rig.runner().run(spec))
        .await
        .expect("the run does not hang")
        .expect("a child that closes its stdin early is still a finished run");

    assert_eq!(out.exit_code, Some(4));
    assert_eq!(out.stdout, "early\n");
}

// ── the runner: what it answers ───────────────────────────────────────────────

#[tokio::test]
async fn what_the_child_prints_on_stdout_comes_back_and_a_clean_exit_is_code_zero() {
    let _gate = serial().await;
    let canned = "{\"type\":\"result\",\"result\":\"é 日本\"}\nsecond line\n";
    let rig = Rig::new(&format!(
        "echo {STDERR_MARKER} >&2\n{RECORD_STDIN_THEN_CANNED}"
    ))
    .canned(canned);

    let out = rig
        .runner()
        .run(rig.spec())
        .await
        .expect("the run finishes");

    assert_eq!(
        out,
        RunOutput {
            exit_code: Some(0),
            stdout: canned.to_string()
        }
    );
    assert!(
        !out.stdout.contains(STDERR_MARKER),
        "stderr is not part of the answer"
    );
}

#[tokio::test]
async fn a_non_zero_exit_is_a_finished_run_with_its_code_and_its_output() {
    let _gate = serial().await;
    let rig = Rig::new(&format!("{RECORD_STDIN_THEN_CANNED}\nexit 3")).canned("partial output\n");

    let out = rig.runner().run(rig.spec()).await;

    assert_eq!(
        out,
        Ok(RunOutput {
            exit_code: Some(3),
            stdout: "partial output\n".into()
        })
    );
}

#[tokio::test]
async fn a_child_killed_by_a_signal_has_no_exit_code() {
    let _gate = serial().await;
    let rig = Rig::new("kill -9 $$");

    let out = rig
        .runner()
        .run(rig.spec())
        .await
        .expect("a signalled child is still a finished run");

    assert_eq!(out.exit_code, None);
}

// ── the runner: timeout and kill on drop ──────────────────────────────────────

#[tokio::test]
async fn a_run_past_its_timeout_answers_timeout_and_the_child_is_killed() {
    let _gate = serial().await;
    // `exec`: the recorded pid is the sleeping process itself.
    let rig = Rig::new("exec sleep 30");
    let mut spec = rig.spec();
    spec.timeout = Duration::from_millis(1000);
    let started = Instant::now();

    let result = rig.runner().run(spec).await;

    assert_eq!(result, Err(RunnerError::Timeout));
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the timeout was not honoured promptly: {:?}",
        started.elapsed()
    );
    let pid = recorded_pid(&rig.rec).await;
    assert_gone_soon(pid).await;
}

#[tokio::test]
async fn dropping_the_run_future_kills_the_child() {
    let _gate = serial().await;
    let rig = Rig::new("exec sleep 30");
    let mut spec = rig.spec();
    spec.timeout = Duration::from_secs(60);
    let runner = rig.runner();

    // Abandon the run as soon as the child is up.
    let pid = tokio::select! {
        out = runner.run(spec) => panic!("the child should still be sleeping: {out:?}"),
        pid = recorded_pid(&rig.rec) => pid,
    };

    assert_gone_soon(pid).await;
}

// ── the runner: stderr and paths never reach the logs ─────────────────────────

#[derive(Clone, Default)]
struct LogBuf(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogBuf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogBuf {
    type Writer = LogBuf;
    fn make_writer(&'a self) -> LogBuf {
        self.clone()
    }
}

impl LogBuf {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }

    /// Captures every event, at every level, on this thread. `#[tokio::test]`
    /// runs on a current-thread runtime, so the runner's own tasks run here.
    fn capture(&self) -> tracing::subscriber::DefaultGuard {
        // Keeps the callsite registry in its multi-dispatcher mode, so a
        // callsite first hit on another test's thread is not cached as
        // "never" for this capture.
        static KEEP_MULTI_DISPATCH: OnceLock<tracing::Dispatch> = OnceLock::new();
        KEEP_MULTI_DISPATCH
            .get_or_init(|| tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default()));
        let subscriber = tracing_subscriber::fmt()
            .with_writer(self.clone())
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .finish();
        tracing::subscriber::set_default(subscriber)
    }
}

/// The capture is live (a canary got through) and neither the stderr marker
/// nor any part of the executable's path was logged.
fn assert_nothing_leaked(log: &LogBuf, also_absent: &[&str]) {
    let text = log.text();
    assert!(
        text.contains("redd-canary"),
        "the log capture is not live: {text:?}"
    );
    for needle in [STDERR_MARKER, SECRET_DIR_PREFIX]
        .into_iter()
        .chain(also_absent.iter().copied())
    {
        assert!(
            !text.contains(needle),
            "{needle:?} leaked into the logs: {text}"
        );
    }
}

#[tokio::test]
async fn what_the_child_writes_to_stderr_is_never_logged() {
    let _gate = serial().await;
    let log = LogBuf::default();
    let _guard = log.capture();
    let rig = Rig::new(&format!(
        "echo {STDERR_MARKER} >&2\n{RECORD_STDIN_THEN_CANNED}"
    ))
    .canned("ok\n");
    let mut spec = rig.spec();
    spec.args = vec!["-p".into()];

    let out = rig.runner().run(spec).await.expect("the run finishes");

    assert_eq!(out.stdout, "ok\n");
    tracing::info!("redd-canary");
    assert_nothing_leaked(&log, &[]);
}

#[tokio::test]
async fn a_timed_out_runs_stderr_and_path_are_never_logged() {
    let _gate = serial().await;
    let log = LogBuf::default();
    let _guard = log.capture();
    let rig = Rig::new(&format!("echo {STDERR_MARKER} >&2\nexec sleep 30"));
    let mut spec = rig.spec();
    spec.timeout = Duration::from_millis(1000);

    let result = rig.runner().run(spec).await;

    assert_eq!(result, Err(RunnerError::Timeout));
    tracing::info!("redd-canary");
    assert_nothing_leaked(&log, &[]);
}

#[tokio::test]
async fn a_spawn_failures_path_is_never_logged() {
    let _gate = serial().await;
    let log = LogBuf::default();
    let _guard = log.capture();
    let rig = Rig::new("true");
    let missing = rig.exe.parent().unwrap().join("does-not-exist-tool");
    let not_executable = rig.exe.parent().unwrap().join("not-executable-tool");
    std::fs::write(&not_executable, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&not_executable, std::fs::Permissions::from_mode(0o644)).unwrap();

    let a = ProcessRunner::with_executable(&missing)
        .run(rig.spec())
        .await;
    let b = ProcessRunner::with_executable(&not_executable)
        .run(rig.spec())
        .await;

    assert!(matches!(a, Err(RunnerError::Spawn(_))), "{a:?}");
    assert!(matches!(b, Err(RunnerError::Spawn(_))), "{b:?}");
    tracing::info!("redd-canary");
    assert_nothing_leaked(&log, &["does-not-exist-tool", "not-executable-tool"]);
}

// ── the runner: a child that cannot start ─────────────────────────────────────

/// A `Spawn` class is short and names no path.
fn assert_path_free_class(result: Result<RunOutput, RunnerError>, forbidden: &[&str]) {
    match result {
        Err(RunnerError::Spawn(class)) => {
            assert!(!class.is_empty(), "the class is not empty");
            assert!(
                class.len() < 40,
                "a short class, not an OS message: {class:?}"
            );
            assert!(!class.contains('/'), "no path in the class: {class:?}");
            for word in forbidden {
                assert!(!class.contains(word), "{word:?} in the class: {class:?}");
            }
        }
        other => panic!("expected Err(Spawn(class)), got {other:?}"),
    }
}

#[tokio::test]
async fn an_executable_that_does_not_exist_is_a_spawn_error_with_a_short_class_and_no_path() {
    let _gate = serial().await;
    let rig = Rig::new("true");

    let result = ProcessRunner::with_executable("/nonexistent/dir/claude")
        .run(rig.spec())
        .await;

    assert_path_free_class(result, &["nonexistent", "claude", "dir"]);
}

#[tokio::test]
async fn an_executable_that_is_not_executable_is_a_spawn_error_with_no_path() {
    let _gate = serial().await;
    let rig = Rig::new("true");
    let plain = rig.exe.parent().unwrap().join("plain-file-tool");
    std::fs::write(&plain, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o644)).unwrap();

    let result = ProcessRunner::with_executable(&plain).run(rig.spec()).await;

    assert_path_free_class(result, &["plain-file-tool", SECRET_DIR_PREFIX, "tmp"]);
}

#[tokio::test]
async fn a_working_directory_that_does_not_exist_is_a_spawn_error_with_no_path() {
    let _gate = serial().await;
    let rig = Rig::new("true");
    let mut spec = rig.spec();
    spec.cwd = PathBuf::from("/nonexistent/redd-working-dir");

    let result = rig.runner().run(spec).await;

    assert_path_free_class(
        result,
        &["nonexistent", "redd-working-dir", SECRET_DIR_PREFIX],
    );
}

// ── the key prefix ────────────────────────────────────────────────────────────

#[test]
fn the_lambert_frame_key_prefix_is_lambert_frame_colon() {
    assert_eq!(LAMBERT_FRAME_KEY_PREFIX, "lambert-frame:");
}

// ── the notifier ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq)]
struct Call {
    tag: String,
    key: String,
    merged: String,
    fresh: String,
}

/// Records every delivery; answers from a script (then `Woke`).
#[derive(Default)]
struct FakePort {
    calls: Mutex<Vec<Call>>,
    answers: Mutex<VecDeque<anyhow::Result<NoticeDelivery>>>,
}

impl FakePort {
    fn answering(answers: Vec<anyhow::Result<NoticeDelivery>>) -> Arc<Self> {
        Arc::new(Self {
            calls: Mutex::default(),
            answers: Mutex::new(answers.into()),
        })
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }
}

impl NoticePort for FakePort {
    fn deliver(
        &self,
        tag: &str,
        key: &str,
        merged: &str,
        fresh: &str,
    ) -> anyhow::Result<NoticeDelivery> {
        self.calls.lock().unwrap().push(Call {
            tag: tag.into(),
            key: key.into(),
            merged: merged.into(),
            fresh: fresh.into(),
        });
        self.answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Ok(NoticeDelivery::Woke))
    }
}

fn notifier(port: &Arc<FakePort>) -> SessionNotifier {
    SessionNotifier::new(port.clone())
}

fn notice(run_id: &str, node_id: &str, state: FrameRunState, questions: usize) -> RunNotice {
    RunNotice {
        run_id: run_id.into(),
        node_id: node_id.into(),
        state,
        questions,
    }
}

/// The `<nostromo-lambert-frame .../>` line of `text` (there is exactly one
/// per notice).
fn element_line(text: &str) -> &str {
    let lines: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with("<nostromo-lambert-frame "))
        .collect();
    assert_eq!(lines.len(), 1, "one element line in {text:?}");
    lines[0]
}

/// The value of attribute `name` in `line`, unescaped.
fn attr(line: &str, name: &str) -> String {
    let start = line
        .find(&format!(" {name}=\""))
        .unwrap_or_else(|| panic!("no {name} attribute in {line:?}"))
        + name.len()
        + 3;
    let raw = &line[start..];
    let end = raw
        .find('"')
        .unwrap_or_else(|| panic!("unterminated {name} attribute in {line:?}"));
    raw[..end]
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#34;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

fn assert_notice_for_state(state: FrameRunState, name: &str) {
    let port = FakePort::answering(vec![]);

    notifier(&port)
        .run_finished(Some("focus-1"), notice("run-7", "node-3", state, 2))
        .expect("delivering is not an error");

    let calls = port.calls();
    assert_eq!(
        calls.len(),
        1,
        "exactly one notice per finished run: {calls:?}"
    );
    let call = &calls[0];
    assert_eq!(call.tag, "focus-1");
    assert_eq!(call.key, "lambert-frame:focus-1#run-7");
    assert_eq!(
        element_line(&call.fresh),
        format!(
            r#"<nostromo-lambert-frame run_id="run-7" node_id="node-3" state="{name}" questions="2"/>"#
        )
    );
    assert_eq!(
        call.fresh.lines().next().unwrap(),
        element_line(&call.fresh),
        "the element leads the message"
    );
    assert!(
        element_line(&call.merged) == element_line(&call.fresh),
        "the merged text always carries this run's element: {:?}",
        call.merged
    );
    let hint: Vec<&str> = call
        .fresh
        .lines()
        .skip(1)
        .filter(|l| !l.is_empty())
        .collect();
    assert!(!hint.is_empty(), "a hint follows the element");
    let hint = hint.join("\n");
    assert!(hint.contains("lambert.get"), "{hint:?}");
    assert!(hint.contains("node-3"), "{hint:?}");
    assert!(hint.contains("include_context: true"), "{hint:?}");
}

#[test]
fn a_running_run_is_one_notice_under_its_own_key_with_its_state_and_questions() {
    assert_notice_for_state(FrameRunState::Running, "running");
}

#[test]
fn a_proposed_run_is_one_notice_under_its_own_key_with_its_state_and_questions() {
    assert_notice_for_state(FrameRunState::Proposed, "proposed");
}

#[test]
fn an_applied_run_is_one_notice_under_its_own_key_with_its_state_and_questions() {
    assert_notice_for_state(FrameRunState::Applied, "applied");
}

#[test]
fn a_run_that_needs_the_operator_is_one_notice_under_its_own_key_with_its_state_and_questions() {
    assert_notice_for_state(FrameRunState::NeedsOperator, "needs_operator");
}

#[test]
fn a_failed_run_is_one_notice_under_its_own_key_with_its_state_and_questions() {
    assert_notice_for_state(FrameRunState::Failed, "failed");
}

#[test]
fn attribute_values_are_xml_escaped_so_an_id_cannot_forge_an_element() {
    let port = FakePort::answering(vec![]);
    let node_id = r#"n"<nostromo-mother-job id="x"/>&y>"#;
    let run_id = r#"r&"1<"#;

    notifier(&port)
        .run_finished(
            Some("t"),
            notice(run_id, node_id, FrameRunState::Proposed, 0),
        )
        .unwrap();

    let calls = port.calls();
    assert_eq!(calls.len(), 1);
    for text in [&calls[0].fresh, &calls[0].merged] {
        let line = element_line(text);
        assert_eq!(attr(line, "node_id"), node_id, "{line:?}");
        assert_eq!(attr(line, "run_id"), run_id, "{line:?}");
        assert_eq!(attr(line, "state"), "proposed");
        assert_eq!(
            line.matches('<').count(),
            1,
            "only the element's own opening bracket is raw: {line:?}"
        );
        assert!(line.ends_with("/>"), "{line:?}");
        assert_eq!(
            text.lines().filter(|l| l.starts_with("<nostromo-")).count(),
            1,
            "no line of the message can start a second element: {text:?}"
        );
    }
}

#[test]
fn without_a_session_tag_there_is_nobody_to_tell_and_that_is_not_an_error() {
    let port = FakePort::answering(vec![]);

    let result = notifier(&port).run_finished(None, notice("r", "n", FrameRunState::Failed, 0));

    assert_eq!(result, Ok(()));
    assert!(
        port.calls().is_empty(),
        "the port is not called: {:?}",
        port.calls()
    );
}

#[test]
fn a_dead_or_unknown_session_is_not_an_error_and_does_not_stop_later_notices() {
    let port = FakePort::answering(vec![Err(anyhow::anyhow!("unknown session tag: gone"))]);
    let n = notifier(&port);

    let first = n.run_finished(Some("gone"), notice("r-1", "n", FrameRunState::Proposed, 0));
    let second = n.run_finished(
        Some("alive"),
        notice("r-2", "n", FrameRunState::Proposed, 0),
    );

    assert_eq!(first, Ok(()));
    assert_eq!(second, Ok(()));
    let calls = port.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert_eq!(calls[1].tag, "alive");
    assert_eq!(calls[1].key, "lambert-frame:alive#r-2");
}

#[test]
fn a_notice_that_replaces_a_waiting_one_still_says_what_the_waiting_one_said() {
    let port = FakePort::answering(vec![
        Ok(NoticeDelivery::Queued),
        Ok(NoticeDelivery::Replaced),
    ]);
    let n = notifier(&port);

    n.run_finished(
        Some("focus"),
        notice("run-A", "node-a", FrameRunState::Proposed, 1),
    )
    .unwrap();
    n.run_finished(
        Some("focus"),
        notice("run-B", "node-b", FrameRunState::NeedsOperator, 3),
    )
    .unwrap();

    let calls = port.calls();
    assert_eq!(calls.len(), 2);
    let first = &calls[0];
    let second = &calls[1];
    assert_eq!(first.key, "lambert-frame:focus#run-A");
    assert_eq!(second.key, "lambert-frame:focus#run-B");

    // Fresh is only the new run: it is what a session with nothing waiting
    // is told.
    assert!(second.fresh.contains("run-B"));
    assert!(!second.fresh.contains("run-A"), "{:?}", second.fresh);
    assert!(!second.fresh.contains("node-a"), "{:?}", second.fresh);

    // Merged is what replaces the waiting message: both runs are in it, each
    // with its own element line.
    let a_line = element_line(&first.fresh);
    let b_line = element_line(&second.fresh);
    assert!(second.merged.contains(a_line), "{:?}", second.merged);
    assert!(second.merged.contains(b_line), "{:?}", second.merged);
    assert!(
        second.merged.find(a_line) < second.merged.find(b_line),
        "oldest first: {:?}",
        second.merged
    );
}

#[test]
fn a_waiting_notice_of_one_session_is_never_merged_into_another_sessions() {
    let port = FakePort::answering(vec![
        Ok(NoticeDelivery::Queued),
        Ok(NoticeDelivery::Replaced),
    ]);
    let n = notifier(&port);

    n.run_finished(
        Some("focus-a"),
        notice("run-A", "node-a", FrameRunState::Proposed, 0),
    )
    .unwrap();
    n.run_finished(
        Some("focus-b"),
        notice("run-B", "node-b", FrameRunState::Proposed, 0),
    )
    .unwrap();

    let calls = port.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1].tag, "focus-b");
    assert!(calls[1].merged.contains("run-B"));
    assert!(
        !calls[1].merged.contains("run-A") && !calls[1].merged.contains("node-a"),
        "another session's run leaked into this one's notice: {:?}",
        calls[1].merged
    );
}
