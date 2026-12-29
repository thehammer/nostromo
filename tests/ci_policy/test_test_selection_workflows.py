"""Policy for the three test-selection workflows, the Makefile hook and `ci.yml` (text scanning).

    .github/workflows/test-class-map-nightly.yml    records which files each Mac test class executes (main only)
    .github/workflows/test-selection-advisory.yml   reports, per pull request, what selection WOULD run
    .github/workflows/test-selection-outcomes.yml   joins that advice with what CI then did (main only)

None of them may gate, comment, write or run attacker-controlled text:

  * nightly: triggers only `schedule` and `workflow_dispatch`, a read-only token, every job guarded to
    `refs/heads/main` (so a dispatch on another ref publishes nothing), three shards, a test step that
    times out before its job does, and the same Xcode and font pin as the PR shards in `ci.yml`;
  * advisory: `pull_request` only, `contents: read` and `actions: read` only, `continue-on-error`, a
    Linux runner, a workflow and job name that is not a required check, and no way to comment on a
    pull request (no `gh pr comment`, no `pull-requests`/`issues` permission, no issues API);
  * outcomes: schedule and dispatch only, read permissions only, main only;
  * all three: no `pull_request_target`, no `workflow_run`, no `secrets.`, no `${{ }}` inside any
    `run:` block (expressions reach shell only through `env:`), no `write` permission;
  * `Makefile`: `MAC_TEST_EXTRA_FLAGS ?=` is empty and used in the `mac-test` recipe, so the PR
    command is unchanged; `ci.yml` never mentions the recorder, the selector or the coverage variable;
  * the recorder is a nightly-only build: the nightly passes the coverage flag AND the recorder
    condition, only the `NostromoTests` target maps that condition into its Swift compilation
    conditions (no other target, no `ci.yml`), and the five LLVM profile-runtime symbols are named
    only in `CoverageRecorderProfileRuntime.swift`, wholly inside `#if NOSTROMO_COVERAGE_RECORDER`
    (they are undefined in a build without instrumentation, so an unconditional reference would break
    every PR build's link);
  * the nightly's recorder check counts real per-class profiles only (not `_tail.profraw`), and the
    advisory diffs with `--no-renames` and tells `advise` when the map lookup itself failed;
  * the nightly's recorder check fails the shard when the test log holds the profile runtime's
    `Profile data not written to file` note (a write that returned 0 and wrote nothing).

The workflows are scanned as text (no YAML parser in this repo). Every check is a function returning
a list of violation labels: the real files must produce none, and each check has "bites" tests that
mutate the real text in memory and require its label to appear. The suite never skips
(`python-tooling-linux` fails on any reported skip).

Run with (from the repo root):
    python3 -I -m unittest discover -s tests/ci_policy -p 'test_test_selection_workflows.py' -v
"""

import ast
import re
import unittest
from pathlib import Path

from workflow_steps import step_blocks

ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / ".github" / "workflows"
NIGHTLY_PATH = WORKFLOWS / "test-class-map-nightly.yml"
ADVISORY_PATH = WORKFLOWS / "test-selection-advisory.yml"
OUTCOMES_PATH = WORKFLOWS / "test-selection-outcomes.yml"
CI_PATH = WORKFLOWS / "ci.yml"
MAKEFILE_PATH = ROOT / "Makefile"
PBXPROJ_PATH = ROOT / "macOS" / "Nostromo.xcodeproj" / "project.pbxproj"
RUNTIME_SWIFT = "macOS/NostromoTests/CoverageRecorderProfileRuntime.swift"
RECORDER_SWIFT = "macOS/NostromoTests/CoverageRecorder.swift"
HERE = Path(__file__).resolve().parent

MAIN_GUARD = "github.ref == 'refs/heads/main'"
BLOCK_INDICATOR = re.compile(r"^[|>][+-]?\d*[+-]?$")


def read(path):
    return path.read_text(encoding="utf-8")


# ---------------------------------------------------------------------------
# Text helpers (no YAML parser)
# ---------------------------------------------------------------------------

def strip_comment(line):
    """`line` without a trailing or whole-line YAML comment (a `#` after whitespace, outside quotes)."""
    quote = None
    for index, char in enumerate(line):
        if quote:
            if char == quote:
                quote = None
        elif char in "\"'":
            quote = char
        elif char == "#" and (index == 0 or line[index - 1] in " \t"):
            return line[:index].rstrip()
    return line.rstrip()


def code_lines(text):
    return [stripped for stripped in (strip_comment(line) for line in text.splitlines()) if stripped.strip()]


def code_text(text):
    return "\n".join(code_lines(text))


def top_level_block(text, key):
    """The lines under a top-level `key:` (an inline value is returned as the single line after the colon)."""
    lines = text.splitlines()
    for index, line in enumerate(lines):
        match = re.match(r"^" + re.escape(key) + r":[ \t]*(.*)$", line)
        if not match:
            continue
        inline = strip_comment(match.group(1)).strip()
        if inline:
            return [inline]
        block = []
        for following in lines[index + 1:]:
            if following.strip() and not following.lstrip().startswith("#") and not following.startswith((" ", "\t")):
                break
            block.append(following)
        return block
    return None


def on_triggers(text):
    block = top_level_block(text, "on")
    if block is None:
        return None
    if len(block) == 1 and not block[0].startswith(" "):
        return set(re.findall(r"[A-Za-z_]+", block[0]))
    return {m.group(1) for m in (re.match(r"^  ([A-Za-z_]+):", strip_comment(line)) for line in block) if m}


def top_permissions(text):
    """{permission: value} of the top-level `permissions:`; `{"*": value}` for `permissions: write-all`; None if absent."""
    block = top_level_block(text, "permissions")
    if block is None:
        return None
    if len(block) == 1 and not block[0].startswith(" "):
        return {"*": block[0]}
    out = {}
    for line in block:
        match = re.match(r"^  ([A-Za-z-]+):[ \t]*(\S+)[ \t]*$", strip_comment(line))
        if match:
            out[match.group(1)] = match.group(2)
    return out


def jobs(text):
    """{job id: [lines]} under the top-level `jobs:`."""
    block = top_level_block(text, "jobs") or []
    out, current = {}, None
    for line in block:
        match = re.match(r"^  ([A-Za-z0-9_-]+):[ \t]*$", strip_comment(line))
        if match:
            current = out.setdefault(match.group(1), [])
        elif current is not None:
            current.append(line)
    return out


def job_key(lines, key):
    """The value of a job-level (4-space indent) `key:` or None."""
    for line in lines:
        match = re.match(r"^    " + re.escape(key) + r":[ \t]*(.*)$", strip_comment(line))
        if match:
            return match.group(1).strip()
    return None


def workflow_name(text):
    match = re.search(r"^name:[ \t]*(.*)$", text, re.M)
    return strip_comment(match.group(1)).strip().strip("'\"") if match else None


def run_blocks(text):
    """The text of every `run:` value; a block scalar (`|`, `>-`, ...) is its indented body, comments included."""
    lines = text.splitlines()
    blocks = []
    for index, line in enumerate(lines):
        match = re.match(r"^(\s*)(- )?run:[ \t]*(.*)$", line)
        if not match:
            continue
        key_indent = len(match.group(1)) + (2 if match.group(2) else 0)
        value = match.group(3).strip()
        if BLOCK_INDICATOR.match(strip_comment(value).strip()):
            body = []
            for following in lines[index + 1:]:
                if following.strip() and len(following) - len(following.lstrip()) <= key_indent:
                    break
                body.append(following)
            blocks.append("\n".join(body))
        else:
            blocks.append(value)
    return blocks


def mutate(text, old, new, count=1):
    """`text` with `old` replaced; fails loudly when the anchor is gone, so a bites test can never go vacuous."""
    assert old in text, "mutation anchor missing: %r" % old
    return text.replace(old, new, count)


def mutate_line(text, pattern, replacement):
    """Replace the first line matching `pattern` (a whole line, no newline); `replacement` None deletes the line."""
    regex = re.compile(r"^" + pattern + r"\n?", re.M)
    assert regex.search(text), "mutation anchor missing: %r" % pattern
    return regex.sub("" if replacement is None else replacement + "\n", text, count=1)


def insert_after_line(text, pattern, addition):
    regex = re.compile(r"^(" + pattern + r")\n", re.M)
    assert regex.search(text), "mutation anchor missing: %r" % pattern
    return regex.sub(lambda m: m.group(1) + "\n" + addition, text, count=1)


def mutate_re(text, pattern, replacement, flags=0):
    """`text` with the first match of `pattern` replaced; fails loudly when nothing matches."""
    regex = re.compile(pattern, flags)
    assert regex.search(text), "mutation anchor missing: %r" % pattern
    return regex.sub(lambda _m: replacement, text, count=1)


def with_trigger(text, trigger):
    return mutate(text, "\non:\n", "\non:\n  %s:\n" % trigger)


def with_step(text, body):
    """`text` with one more step appended to the last job (the files end inside a job's steps)."""
    return text.rstrip("\n") + "\n" + body


def has(violations, label):
    return any(v.startswith(label) for v in violations)


# ---------------------------------------------------------------------------
# The checks
# ---------------------------------------------------------------------------

def common_violations(text):
    """What none of the three workflows may contain."""
    code = code_text(text)
    out = []
    if "pull_request_target" in code:
        out.append("pull_request_target")
    if "workflow_run" in code:
        out.append("workflow_run")
    if re.search(r"\bsecrets\s*[.\[]", code):
        out.append("secrets")
    if any("${{" in block for block in run_blocks(text)):
        out.append("expression in run")
    if re.search(r"^\s*[\w-]+:\s*write(-all)?\s*$", code, re.M) or re.search(r"\bpermissions:\s*write-all\b", code):
        out.append("write permission")
    for job_id, lines in jobs(text).items():
        if any(re.match(r"^    permissions:", strip_comment(line)) for line in lines):
            out.append("job permissions: " + job_id)
    return out


def main_guard_violations(text):
    out = []
    for job_id, lines in jobs(text).items():
        condition = job_key(lines, "if")
        if condition is None or MAIN_GUARD not in condition:
            out.append("main guard: " + job_id)
    if not jobs(text):
        out.append("main guard: no jobs found")
    return out


def required_check_names(ci_text):
    """Every check name `ci.yml` can produce (its job `name:` literals, `{0}` expanded over the shards) plus `CI`."""
    names = {"CI"}
    for lines in jobs(ci_text).values():
        value = job_key(lines, "name") or ""
        if value and "${{" not in value:
            names.add(value.strip("'\""))
        for literal in re.findall(r"'([^']*)'", value):
            if literal == "workflow_dispatch":
                continue
            for name in ([literal.replace("{0}", str(n)) for n in (1, 2, 3)] if "{0}" in literal else [literal]):
                names.add(name)
                names.add(re.sub(r" \(dispatch\)$", "", name))
    return names


def ci_mac_shard_value(ci_text, pattern):
    shard_job = jobs(ci_text).get("swift-tests-mac-shard")
    assert shard_job is not None, "ci.yml has no swift-tests-mac-shard job"
    found = re.findall(pattern, code_text("\n".join(shard_job)), re.M)
    assert found, "ci.yml's shard job has no match for %r" % pattern
    return found[0]


def recorder_flag_violations(test_steps):
    """The sharded `make mac-test` must pass the coverage flag and the recorder condition through the hook."""
    out = []
    for block in test_steps:
        match = re.search(r'MAC_TEST_EXTRA_FLAGS="([^"]*)"', code_text(block))
        tokens = match.group(1).split() if match else []
        if not any(a == "-enableCodeCoverage" and b == "YES" for a, b in zip(tokens, tokens[1:])):
            out.append("coverage flag")
        if "NOSTROMO_COVERAGE_RECORDER_CONDITION=NOSTROMO_COVERAGE_RECORDER" not in tokens:
            out.append("recorder condition flag")
    return out


EXCLUDES_TAIL = re.compile(r"(?:!|-not)\s+-name\s+['\"]?_tail\.profraw['\"]?")


def profile_count_violations(steps):
    """The check step's profile count must not count `_tail.profraw` (written at exit even when no class ran)."""
    checks = [b for b in steps if "RECORDER-ERROR" in b]
    if len(checks) != 1:
        return ["recorder check step"]
    finds = [line for line in code_lines(checks[0]) if re.search(r"\bfind\b", line) and "profraw" in line]
    if len(finds) != 1:
        return ["profile count"]
    return [] if EXCLUDES_TAIL.search(finds[0]) else ["profile count includes _tail.profraw"]


RECORDER_CHECK_STEP = "Check the coverage recorder ran"
UNWRITTEN_SIGNATURE = "Profile data not written to file"
UNWRITTEN_IF = re.compile(
    r"^(\s*)if grep (?:-[qsFaE]+ )*([\"'])" + UNWRITTEN_SIGNATURE + r"\2 macOS/build/mac-test-full\.log; then\s*$"
)


def unwritten_profile_violations(steps):
    """The check step fails the shard, with an `::error::`, when the log holds the runtime's "not written" note."""
    checks = [b for b in steps if re.search(r"^\s*- name: " + re.escape(RECORDER_CHECK_STEP) + r"\s*$", b, re.M)]
    if len(checks) != 1:
        return ["unwritten profile: no check step"]
    lines = code_lines(checks[0])
    for index, line in enumerate(lines):
        match = UNWRITTEN_IF.match(line)
        if not match:
            continue
        indent = len(match.group(1))
        body = []
        for following in lines[index + 1:]:
            if len(following) - len(following.lstrip()) <= indent:
                break
            body.append(following)
        if not body:
            break
        # Only the branch's own lines count: an `exit 1` under a further condition may never run.
        inner = len(body[0]) - len(body[0].lstrip())
        direct = [b.strip() for b in body if len(b) - len(b.lstrip()) == inner]
        errors = [i for i, b in enumerate(direct) if re.match(r"""echo ["']::error::""", b)]
        exits = [i for i, b in enumerate(direct) if b == "exit 1"]
        out = []
        if not errors:
            out.append("unwritten profile: no ::error::")
        if not exits or (errors and exits[0] < errors[0]):
            out.append("unwritten profile: no exit 1 after the error")
        return out
    return ["unwritten profile: not checked"]


def nightly_violations(text, ci_text):
    out = common_violations(text) + main_guard_violations(text)
    if on_triggers(text) != {"schedule", "workflow_dispatch"}:
        out.append("triggers")
    if top_permissions(text) != {"contents": "read"}:
        out.append("permissions")
    code = code_text(text)
    if not re.search(r"^\s+shard:\s*\[1,\s*2,\s*3\]\s*$", code, re.M):
        out.append("matrix")

    test_steps = [b for b in step_blocks(text) if "make mac-test SHARD=" in code_text(b)]
    record_jobs = {j: lines for j, lines in jobs(text).items() if any("make mac-test SHARD=" in strip_comment(line) for line in lines)}
    if len(test_steps) != 1 or len(record_jobs) != 1:
        out.append("test step")
    else:
        step_timeout = re.search(r"^\s+timeout-minutes:\s*(\d+)\s*$", code_text(test_steps[0]), re.M)
        job_timeout = re.fullmatch(r"\d+", job_key(list(record_jobs.values())[0], "timeout-minutes") or "")
        if not step_timeout or not job_timeout or int(step_timeout.group(1)) >= int(job_timeout.group(0)):
            out.append("step timeout")

    out += recorder_flag_violations(test_steps)
    out += profile_count_violations(step_blocks(text))
    out += unwritten_profile_violations(step_blocks(text))

    xcode = re.findall(r"xcode-select -s (/Applications/Xcode_[^\s]+\.app)", code)
    if len(set(xcode)) != 1 or set(xcode) != {ci_mac_shard_value(ci_text, r"xcode-select -s (/Applications/Xcode_[^\s]+\.app)")}:
        out.append("xcode")
    for key in ("FIRA_VERSION", "FIRA_SHA256"):
        mine = re.findall(r"^\s*" + key + r":\s*(\S+)\s*$", code, re.M)
        if len(mine) != 1 or mine[0] != ci_mac_shard_value(ci_text, r"^\s*" + key + r":\s*(\S+)\s*$"):
            out.append("font pin: " + key)
    return out


ADVISORY_FORBIDDEN = ["gh pr comment", "gh pr review", "/issues", "/comments", "pull-requests:", "issues:"]


def diff_violations(text):
    """Every `git diff` of the advisory lists changes without rename detection (a rename is a delete and an add)."""
    diffs = [line for block in run_blocks(text) for line in block.splitlines() if re.search(r"\bgit diff\b", strip_comment(line))]
    if not diffs:
        return ["diff: no git diff command"]
    return ["diff without --no-renames"] if any("--no-renames" not in line for line in diffs) else []


def map_lookup_violations(text):
    """`advise` is told, from `find-map`'s `lookup` output, whether the map lookup itself failed."""
    steps = [b for b in step_blocks(text) if "test_selection.py advise" in b]
    if len(steps) != 1:
        return ["map lookup: no advise step"]
    code = code_text(steps[0])
    out = []
    if not re.search(r"^\s+MAP_LOOKUP:\s*\$\{\{\s*steps\.find\.outputs\.lookup\s*\}\}\s*$", code, re.M):
        out.append("map lookup env")
    if '--map-lookup "$MAP_LOOKUP"' not in code:
        out.append("map lookup arg")
    return out


def advisory_violations(text, ci_text):
    out = common_violations(text)
    if on_triggers(text) != {"pull_request"}:
        out.append("triggers")
    if top_permissions(text) != {"contents": "read", "actions": "read"}:
        out.append("permissions")
    required = required_check_names(ci_text)
    if workflow_name(text) in required:
        out.append("required name: workflow")
    job_list = jobs(text)
    if len(job_list) != 1:
        out.append("one job")
    for job_id, lines in job_list.items():
        if job_key(lines, "continue-on-error") != "true":
            out.append("continue-on-error")
        if job_key(lines, "runs-on") != "ubuntu-24.04":
            out.append("runs-on")
        if (job_key(lines, "name") or "").strip("'\"") in required:
            out.append("required name: job " + job_id)
    code = code_text(text)
    for token in ADVISORY_FORBIDDEN:
        if token in code:
            out.append("forbidden: " + token)
    out += diff_violations(text) + map_lookup_violations(text)
    return out


OUTCOMES_PERMISSIONS = {"actions", "contents", "pull-requests"}


def outcomes_violations(text):
    out = common_violations(text) + main_guard_violations(text)
    if on_triggers(text) != {"schedule", "workflow_dispatch"}:
        out.append("triggers")
    permissions = top_permissions(text)
    if not permissions or set(permissions) - OUTCOMES_PERMISSIONS or set(permissions.values()) != {"read"}:
        out.append("permissions")
    return out


def makefile_violations(text):
    out = []
    if not re.search(r"^MAC_TEST_EXTRA_FLAGS[ \t]*\?=[ \t]*$", text, re.M):
        out.append("empty default")
    recipe = []
    lines = text.splitlines()
    for index, line in enumerate(lines):
        if re.match(r"^mac-test:", line):
            for following in lines[index + 1:]:
                if following.strip() and not following.startswith("\t"):
                    break
                recipe.append(following)
            break
    if not any("$(MAC_TEST_EXTRA_FLAGS)" in line for line in recipe):
        out.append("used in the mac-test recipe")
    return out


CI_FORBIDDEN = ["MAC_TEST_EXTRA_FLAGS", "test_selection", "NOSTROMO_TEST_COVERAGE_DIR", "NOSTROMO_COVERAGE_RECORDER"]


def ci_violations(text):
    return ["forbidden: " + token for token in CI_FORBIDDEN if token in text]


TEST_TARGET_MARKER = "INFOPLIST_KEY_NSPrincipalClass = NostromoTestBundleSetup;"
RECORDER_CONDITION_LINE = 'SWIFT_ACTIVE_COMPILATION_CONDITIONS = "$(inherited) $(NOSTROMO_COVERAGE_RECORDER_CONDITION)";'
BLOCK_START = re.compile(r"^\t\t[0-9A-Fa-f]+ /\* .* \*/ = \{$")


def build_configuration_blocks(text):
    """[(first line, text)] of every `XCBuildConfiguration` block of a project file."""
    blocks, current, in_section = [], None, False
    for line in text.splitlines():
        if "Begin XCBuildConfiguration section" in line:
            in_section = True
        elif "End XCBuildConfiguration section" in line:
            in_section = False
        elif in_section and current is None and BLOCK_START.match(line):
            current = [line]
        elif current is not None:
            current.append(line)
            if line == "\t\t};":
                blocks.append((current[0], "\n".join(current)))
                current = None
    return blocks


def pbxproj_violations(text):
    """Only the NostromoTests target (both configurations) may map the recorder condition into the build."""
    blocks = build_configuration_blocks(text)
    test_blocks = [(first, body) for first, body in blocks if TEST_TARGET_MARKER in body]
    out = []
    if len(test_blocks) != 2:
        out.append("test target configurations: %d" % len(test_blocks))
    for first, body in test_blocks:
        mentions = [line.strip() for line in body.splitlines() if "NOSTROMO_COVERAGE_RECORDER" in line]
        if mentions != [RECORDER_CONDITION_LINE]:
            out.append("test target condition: " + first.strip())
    rest = text
    for _first, body in test_blocks:
        rest = rest.replace(body, "")
    if "NOSTROMO_COVERAGE_RECORDER" in rest:
        out.append("recorder condition outside the test target")
    return out


PROFILE_SYMBOLS = (
    "__llvm_profile_reset_counters",
    "__llvm_profile_set_filename",
    "__llvm_profile_write_file",
    "__llvm_profile_is_continuous_mode_enabled",
    "__llvm_profile_get_filename",
)
DLSYM_OF_PROFILE_SYMBOL = re.compile(
    r"\bdlsym\s*\((?:[^()]|\([^()]*\))*?(?:%s)" % "|".join(PROFILE_SYMBOLS), re.S
)
SKIPPED_DIRS = {"build", ".build", "DerivedData", "Pods", "checkouts"}


def swift_sources():
    """{repo-relative path: text} of every Swift file under macOS/ and Shared/ (build output excluded)."""
    out = {}
    for top in ("macOS", "Shared"):
        for path in sorted((ROOT / top).rglob("*.swift")):
            if SKIPPED_DIRS.isdisjoint(path.relative_to(ROOT).parts):
                out[path.relative_to(ROOT).as_posix()] = read(path)
    return out


def wrapper_violations(text):
    """Every code line of the runtime file lies between a first line `#if NOSTROMO_COVERAGE_RECORDER` and a last `#endif`."""
    code = [line.strip() for line in text.splitlines() if line.strip() and not line.strip().startswith("//")]
    if len(code) < 3 or code[0] != "#if NOSTROMO_COVERAGE_RECORDER":
        return ["runtime file: first code line is not #if NOSTROMO_COVERAGE_RECORDER"]
    if code[-1] != "#endif":
        return ["runtime file: last code line is not #endif"]
    depth, out = 0, []
    for index, line in enumerate(code):
        if re.match(r"#if\b", line):
            depth += 1
        elif re.match(r"#(else|elseif)\b", line) and depth == 1:
            out.append("runtime file: #else or #elseif at the top level of the wrapper")
        elif line == "#endif" or re.match(r"#endif\b", line):
            depth -= 1
        if depth < 1 and index != len(code) - 1:
            out.append("runtime file: code outside the wrapper: " + code[index + 1])
            break
    return out


def runtime_symbol_violations(sources):
    """`sources`: {repo-relative path: text}. The profile-runtime symbols live only in the wrapped runtime file."""
    out = []
    for path, text in sources.items():
        if path != RUNTIME_SWIFT and any(name in text for name in PROFILE_SYMBOLS):
            out.append("profile symbol outside the runtime file: " + path)
        if DLSYM_OF_PROFILE_SYMBOL.search(text):
            out.append("dlsym of a profile symbol: " + path)
    runtime = sources.get(RUNTIME_SWIFT)
    if runtime is None:
        out.append("runtime file missing")
    else:
        out += wrapper_violations(runtime)
    return out


NIGHTLY = read(NIGHTLY_PATH) if NIGHTLY_PATH.exists() else ""
ADVISORY = read(ADVISORY_PATH) if ADVISORY_PATH.exists() else ""
OUTCOMES = read(OUTCOMES_PATH) if OUTCOMES_PATH.exists() else ""
CI = read(CI_PATH)
MAKEFILE = read(MAKEFILE_PATH)
PBXPROJ = read(PBXPROJ_PATH)
SWIFT = swift_sources()
ALL_THREE = [("nightly", NIGHTLY), ("advisory", ADVISORY), ("outcomes", OUTCOMES)]


# ---------------------------------------------------------------------------
# The helpers themselves
# ---------------------------------------------------------------------------

class HelperTests(unittest.TestCase):
    def test_strip_comment_keeps_quoted_hashes_and_drops_real_comments(self):
        self.assertEqual(strip_comment("  uses: a/b@abc # v1"), "  uses: a/b@abc")
        self.assertEqual(strip_comment("  # whole line"), "")
        self.assertEqual(strip_comment('  run: echo "a # b"'), '  run: echo "a # b"')
        self.assertEqual(strip_comment("  run: echo a#b"), "  run: echo a#b")
        self.assertEqual(strip_comment("  run: echo \"it's\" # why"), '  run: echo "it\'s"')

    def test_run_blocks_reads_single_line_literal_and_folded_values_and_stops_at_the_next_key(self):
        text = (
            "jobs:\n"
            "  j:\n"
            "    steps:\n"
            "      - name: a\n"
            "        run: echo ${{ one }}\n"
            "      - name: b\n"
            "        env:\n"
            "          X: ${{ not_in_run }}\n"
            "        run: |\n"
            "          echo literal\n"
            "          # ${{ in_comment }}\n"
            "\n"
            "          echo more\n"
            "      - name: c\n"
            "        run: >-\n"
            "          echo folded\n"
            "          ${{ folded }}\n"
            "        env:\n"
            "          Y: ${{ not_in_run_either }}\n"
            "      - run: echo dash\n"
        )
        blocks = run_blocks(text)
        self.assertEqual(len(blocks), 4)
        self.assertIn("${{ one }}", blocks[0])
        self.assertIn("echo more", blocks[1])
        self.assertIn("${{ in_comment }}", blocks[1])
        self.assertNotIn("not_in_run", blocks[1])
        self.assertIn("${{ folded }}", blocks[2])
        self.assertNotIn("not_in_run_either", blocks[2])
        self.assertEqual(blocks[3], "echo dash")

    def test_jobs_and_job_keys_read_only_the_job_level(self):
        text = (
            "name: x\n"
            "jobs:\n"
            "  a:\n"
            "    name: Job A\n"
            "    if: github.ref == 'refs/heads/main'\n"
            "    steps:\n"
            "      - name: not a job key\n"
            "        if: nope\n"
            "  b:\n"
            "    runs-on: ubuntu-24.04\n"
        )
        parsed = jobs(text)
        self.assertEqual(sorted(parsed), ["a", "b"])
        self.assertEqual(job_key(parsed["a"], "name"), "Job A")
        self.assertEqual(job_key(parsed["a"], "if"), "github.ref == 'refs/heads/main'")
        self.assertIsNone(job_key(parsed["b"], "if"))

    def test_on_triggers_and_permissions_read_the_blocks_and_the_inline_forms(self):
        text = "name: x\non:\n  push:\n    branches: [main]\n  workflow_dispatch:\npermissions:\n  contents: read\n  actions: read\njobs:\n  a:\n    steps: []\n"
        self.assertEqual(on_triggers(text), {"push", "workflow_dispatch"})
        self.assertEqual(top_permissions(text), {"contents": "read", "actions": "read"})
        self.assertEqual(on_triggers("on: [push, pull_request]\n"), {"push", "pull_request"})
        self.assertEqual(top_permissions("permissions: write-all\n"), {"*": "write-all"})
        self.assertIsNone(top_permissions("name: x\n"))

    def test_the_makefile_recipe_check_stops_at_the_next_target(self):
        text = "MAC_TEST_EXTRA_FLAGS ?=\nmac-test:\n\techo hi\nother:\n\t$(MAC_TEST_EXTRA_FLAGS)\n"
        self.assertEqual(makefile_violations(text), ["used in the mac-test recipe"])

    def test_the_required_check_names_cover_the_checks_branch_protection_can_name(self):
        names = required_check_names(CI)
        for expected in (
            "Build & Lint",
            "Swift tests (Mac app)",
            "Python tooling tests",
            "Swift tests (NostromoKit)",
            "iOS simulator build",
            "Rust format",
            "Mac tests shard 1/3",
            "Mac tests shard 2/3",
            "Mac tests shard 3/3",
        ):
            self.assertIn(expected, names)


# ---------------------------------------------------------------------------
# The real files satisfy every check
# ---------------------------------------------------------------------------

class RealFilesTests(unittest.TestCase):
    def test_the_three_workflows_exist(self):
        for path in (NIGHTLY_PATH, ADVISORY_PATH, OUTCOMES_PATH):
            self.assertTrue(path.exists(), str(path))

    def test_the_nightly_workflow_satisfies_its_policy(self):
        self.assertEqual(nightly_violations(NIGHTLY, CI), [])

    def test_the_advisory_workflow_satisfies_its_policy(self):
        self.assertEqual(advisory_violations(ADVISORY, CI), [])

    def test_the_outcomes_workflow_satisfies_its_policy(self):
        self.assertEqual(outcomes_violations(OUTCOMES), [])

    def test_the_makefile_hook_is_empty_and_used(self):
        self.assertEqual(makefile_violations(MAKEFILE), [])

    def test_ci_yml_knows_nothing_about_selection_or_coverage(self):
        self.assertEqual(ci_violations(CI), [])

    def test_the_project_file_confines_the_recorder_condition_to_the_test_target(self):
        self.assertEqual(pbxproj_violations(PBXPROJ), [])

    def test_the_profile_runtime_symbols_are_confined_to_the_wrapped_runtime_file(self):
        self.assertEqual(runtime_symbol_violations(SWIFT), [])

    def test_the_real_files_have_the_shape_the_checks_need(self):
        # Vacuity guard: the scanners must actually find what they check.
        self.assertEqual(on_triggers(NIGHTLY), {"schedule", "workflow_dispatch"})
        self.assertEqual(on_triggers(ADVISORY), {"pull_request"})
        self.assertEqual(on_triggers(OUTCOMES), {"schedule", "workflow_dispatch"})
        self.assertEqual(sorted(jobs(NIGHTLY)), ["merge", "record"])
        self.assertEqual(len(jobs(ADVISORY)), 1)
        self.assertEqual(len(jobs(OUTCOMES)), 1)
        for _name, text in ALL_THREE:
            self.assertGreater(len(run_blocks(text)), 0)
            self.assertIsNotNone(top_permissions(text))
        self.assertGreaterEqual(len(step_blocks(NIGHTLY)), 6)
        self.assertEqual(len(build_configuration_blocks(PBXPROJ)), len(re.findall(r"isa = XCBuildConfiguration;", PBXPROJ)))
        self.assertEqual(len([b for _f, b in build_configuration_blocks(PBXPROJ) if TEST_TARGET_MARKER in b]), 2)
        self.assertIn(RUNTIME_SWIFT, SWIFT)
        self.assertIn(RECORDER_SWIFT, SWIFT)
        self.assertGreater(len(SWIFT), 100)
        for name in PROFILE_SYMBOLS:
            self.assertIn(name, SWIFT[RUNTIME_SWIFT])
        self.assertEqual(len(profile_count_violations(step_blocks(NIGHTLY))), 0)


# ---------------------------------------------------------------------------
# Common checks bite, on each of the three files
# ---------------------------------------------------------------------------

class CommonChecksBiteTests(unittest.TestCase):
    def test_pull_request_target_is_caught(self):
        for name, text in ALL_THREE:
            with self.subTest(name):
                self.assertTrue(has(common_violations(with_trigger(text, "pull_request_target")), "pull_request_target"))

    def test_workflow_run_is_caught(self):
        for name, text in ALL_THREE:
            with self.subTest(name):
                self.assertTrue(has(common_violations(with_trigger(text, "workflow_run")), "workflow_run"))

    def test_a_secret_is_caught(self):
        step = "      - name: leak\n        env:\n          T: ${{ secrets.DEPLOY_TOKEN }}\n        run: echo hi\n"
        for name, text in ALL_THREE:
            with self.subTest(name):
                self.assertTrue(has(common_violations(with_step(text, step)), "secrets"))

    def test_an_expression_inside_a_run_block_is_caught_in_every_run_form(self):
        forms = {
            "a single-line run": "      - name: bad\n        run: echo ${{ github.head_ref }}\n",
            "a literal block": "      - name: bad\n        run: |\n          echo start\n          echo \"${{ github.event.pull_request.title }}\"\n",
            "a folded block": "      - name: bad\n        run: >-\n          echo\n          ${{ github.event.pull_request.title }}\n",
            "a shell comment inside a block": "      - name: bad\n        run: |\n          # ${{ github.head_ref }}\n          echo ok\n",
            "a dash-run step": "      - run: echo ${{ github.head_ref }}\n",
        }
        for name, text in ALL_THREE:
            for form, step in forms.items():
                with self.subTest("%s / %s" % (name, form)):
                    self.assertTrue(has(common_violations(with_step(text, step)), "expression in run"))

    def test_an_expression_in_env_is_not_a_violation(self):
        step = "      - name: fine\n        env:\n          T: ${{ github.head_ref }}\n        run: echo \"$T\"\n"
        for name, text in ALL_THREE:
            with self.subTest(name):
                self.assertFalse(has(common_violations(with_step(text, step)), "expression in run"))

    def test_a_write_permission_is_caught_at_the_top_level_and_the_job_level(self):
        for name, text in ALL_THREE:
            with self.subTest(name + " top-level"):
                self.assertTrue(has(common_violations(mutate(text, "contents: read", "contents: write")), "write permission"))
            with self.subTest(name + " write-all"):
                widened = re.sub(r"^permissions:\n(?:  .*\n)+", "permissions: write-all\n", text, count=1, flags=re.M)
                self.assertNotEqual(widened, text)
                self.assertTrue(has(common_violations(widened), "write permission"))
            with self.subTest(name + " job-level"):
                widened = insert_after_line(text, r"    runs-on: .*", "    permissions:\n      contents: write\n")
                violations = common_violations(widened)
                self.assertTrue(has(violations, "write permission"))
                self.assertTrue(has(violations, "job permissions"))

    def test_a_read_only_job_level_permissions_block_is_still_flagged_because_the_policy_is_one_top_level_block(self):
        for name, text in ALL_THREE:
            with self.subTest(name):
                widened = insert_after_line(text, r"    runs-on: .*", "    permissions:\n      contents: read\n")
                self.assertTrue(has(common_violations(widened), "job permissions"))


# ---------------------------------------------------------------------------
# Nightly
# ---------------------------------------------------------------------------

class NightlyBiteTests(unittest.TestCase):
    def v(self, text, ci=CI):
        return nightly_violations(text, ci)

    def test_extra_triggers_are_caught(self):
        for trigger in ("push", "pull_request", "pull_request_target", "workflow_run"):
            with self.subTest(trigger):
                self.assertTrue(has(self.v(with_trigger(NIGHTLY, trigger)), "triggers"))

    def test_a_missing_trigger_is_caught(self):
        self.assertTrue(has(self.v(mutate(NIGHTLY, "  workflow_dispatch:\n", "")), "triggers"))

    def test_widened_or_missing_permissions_are_caught(self):
        for name, mutated in [
            ("an extra read", mutate(NIGHTLY, "  contents: read\n", "  contents: read\n  actions: read\n")),
            ("a write", mutate(NIGHTLY, "contents: read", "contents: write")),
            ("no block", mutate(NIGHTLY, "permissions:\n  contents: read\n\n", "")),
        ]:
            with self.subTest(name):
                self.assertTrue(has(self.v(mutated), "permissions"))

    def test_a_job_without_the_main_guard_is_caught(self):
        for name, mutated in [
            ("record job guard replaced", mutate(NIGHTLY, "    if: " + MAIN_GUARD + "\n", "    if: always()\n")),
            ("record job guard removed", mutate_line(NIGHTLY, r"    if: " + re.escape(MAIN_GUARD), None)),
            ("merge job guard dropped", mutate(NIGHTLY, " && " + MAIN_GUARD, "")),
            ("merge job guard negated", mutate(NIGHTLY, "github.ref == 'refs/heads/main' }}", "github.ref != 'refs/heads/main' }}")),
        ]:
            with self.subTest(name):
                self.assertTrue(has(self.v(mutated), "main guard"))

    def test_a_changed_shard_matrix_is_caught(self):
        self.assertTrue(has(self.v(mutate(NIGHTLY, "shard: [1, 2, 3]", "shard: [1, 2]")), "matrix"))

    def test_a_test_step_that_does_not_run_the_sharded_make_target_is_caught(self):
        self.assertTrue(has(self.v(mutate(NIGHTLY, 'make mac-test SHARD="$SHARD"', 'make kit-test SHARD="$SHARD"')), "test step"))

    def test_a_step_timeout_that_does_not_beat_the_job_timeout_is_caught(self):
        self.assertTrue(has(self.v(mutate(NIGHTLY, "timeout-minutes: 55", "timeout-minutes: 120")), "step timeout"))
        self.assertTrue(has(self.v(mutate(NIGHTLY, "    timeout-minutes: 100", "    timeout-minutes: 50")), "step timeout"))
        self.assertTrue(has(self.v(mutate(NIGHTLY, "timeout-minutes: 55", "timeout-minutes: 100")), "step timeout"))

    def test_a_different_xcode_than_ci_is_caught_whichever_side_moved(self):
        self.assertTrue(has(self.v(mutate(NIGHTLY, "Xcode_26.4.1.app", "Xcode_26.0.app")), "xcode"))
        self.assertTrue(has(self.v(NIGHTLY, mutate(CI, "Xcode_26.4.1.app", "Xcode_26.9.app", count=-1)), "xcode"))

    def test_a_different_font_pin_than_ci_is_caught(self):
        self.assertTrue(has(self.v(mutate(NIGHTLY, "FIRA_VERSION: v3.4.0", "FIRA_VERSION: v3.5.0")), "font pin: FIRA_VERSION"))
        checksum = re.search(r"FIRA_SHA256: (\S)", NIGHTLY).group(1)
        other = "0" if checksum != "0" else "1"
        self.assertTrue(has(self.v(mutate(NIGHTLY, "FIRA_SHA256: " + checksum, "FIRA_SHA256: " + other)), "font pin: FIRA_SHA256"))
        self.assertTrue(has(self.v(mutate_line(NIGHTLY, r"\s+FIRA_SHA256: \S+", None)), "font pin: FIRA_SHA256"))
        self.assertTrue(has(self.v(NIGHTLY, mutate(CI, "FIRA_VERSION: v3.4.0", "FIRA_VERSION: v3.6.0", count=-1)), "font pin: FIRA_VERSION"))


class NightlyRecorderBiteTests(unittest.TestCase):
    def v(self, text, ci=CI):
        return nightly_violations(text, ci)

    def test_the_tail_profile_must_not_be_counted_as_a_class_profile(self):
        without = mutate_re(NIGHTLY, r"\s+(?:!|-not)\s+-name\s+'_tail\.profraw'", "")
        self.assertTrue(has(self.v(without), "profile count includes _tail.profraw"))

    def test_the_tail_exclusion_must_be_on_the_find_that_counts(self):
        elsewhere = mutate_re(NIGHTLY, r"\s+(?:!|-not)\s+-name\s+'_tail\.profraw'", "")
        elsewhere = mutate(elsewhere, "echo \"profiles: $count\"", "echo \"profiles: $count\"  # ! -name '_tail.profraw'")
        self.assertTrue(has(self.v(elsewhere), "profile count"))

    def test_both_ways_to_negate_a_name_test_are_accepted(self):
        negated = mutate_re(NIGHTLY, r"(?:!)\s+-name\s+'_tail\.profraw'", "-not -name '_tail.profraw'")
        self.assertEqual([v for v in self.v(negated) if v.startswith("profile count")], [])

    def test_a_missing_check_step_is_caught(self):
        self.assertTrue(has(self.v(mutate(NIGHTLY, "RECORDER-ERROR", "SOMETHING-ELSE", count=-1)), "recorder check step"))

    def test_the_test_step_must_pass_the_coverage_flag(self):
        for name, mutated in [
            ("flag removed", mutate_re(NIGHTLY, r"-enableCodeCoverage YES\s*", "")),
            ("flag turned off", mutate(NIGHTLY, "-enableCodeCoverage YES", "-enableCodeCoverage NO")),
            ("hook dropped", mutate_re(NIGHTLY, r"\s+MAC_TEST_EXTRA_FLAGS=\"[^\"]*\"", "")),
        ]:
            with self.subTest(name):
                self.assertTrue(has(self.v(mutated), "coverage flag"))

    def test_the_test_step_must_pass_the_recorder_condition_too(self):
        for name, mutated in [
            ("condition removed", mutate_re(NIGHTLY, r"\s*NOSTROMO_COVERAGE_RECORDER_CONDITION=NOSTROMO_COVERAGE_RECORDER", "")),
            ("condition set to nothing", mutate(NIGHTLY, "NOSTROMO_COVERAGE_RECORDER_CONDITION=NOSTROMO_COVERAGE_RECORDER", "NOSTROMO_COVERAGE_RECORDER_CONDITION=")),
            ("wrong variable", mutate(NIGHTLY, "NOSTROMO_COVERAGE_RECORDER_CONDITION=", "NOSTROMO_RECORDER=")),
            ("hook dropped", mutate_re(NIGHTLY, r"\s+MAC_TEST_EXTRA_FLAGS=\"[^\"]*\"", "")),
        ]:
            with self.subTest(name):
                self.assertTrue(has(self.v(mutated), "recorder condition flag"))


class NightlyUnwrittenProfileBiteTests(unittest.TestCase):
    """Bites against a synthetic check step, so they do not depend on the wording of the real error message."""

    SIGNATURE_IF = 'if grep -q "Profile data not written to file" macOS/build/mac-test-full.log; then'
    GOOD = (
        "    steps:\n"
        "      - name: Check the coverage recorder ran\n"
        "        run: |\n"
        "          set -euo pipefail\n"
        '          if grep -q "Profile data not written to file" macOS/build/mac-test-full.log; then\n'
        '            echo "::error::the profile runtime did not write"\n'
        "            exit 1\n"
        "          fi\n"
        '          echo "profiles: $count"\n'
    )

    def v(self, text):
        return unwritten_profile_violations(step_blocks(text))

    def assert_bites(self, mutated, label):
        violations = self.v(mutated)
        self.assertTrue(has(violations, label), violations)

    def test_the_synthetic_step_passes(self):
        self.assertEqual(self.v(self.GOOD), [])

    def test_the_nightly_policy_includes_this_check(self):
        renamed = mutate(NIGHTLY, RECORDER_CHECK_STEP, "Something else")
        self.assertTrue(has(nightly_violations(renamed, CI), "unwritten profile: no check step"))

    def test_a_removed_branch_is_caught(self):
        gone = mutate_re(self.GOOD, r" +if grep -q \"Profile data.*\n(?:.*\n){2} +fi\n", "")
        self.assert_bites(gone, "unwritten profile: not checked")

    def test_an_error_message_without_an_exit_is_caught(self):
        self.assert_bites(mutate(self.GOOD, "            exit 1\n", ""), "unwritten profile: no exit 1")
        self.assert_bites(mutate(self.GOOD, "exit 1", "exit 0"), "unwritten profile: no exit 1")

    def test_an_exit_without_an_error_annotation_is_caught(self):
        self.assert_bites(mutate(self.GOOD, "::error::", ""), "unwritten profile: no ::error::")

    def test_an_exit_before_the_message_or_outside_the_branch_is_caught(self):
        swapped = mutate(
            self.GOOD,
            '            echo "::error::the profile runtime did not write"\n            exit 1\n',
            '            exit 1\n            echo "::error::the profile runtime did not write"\n',
        )
        self.assert_bites(swapped, "unwritten profile: no exit 1")
        outside = mutate(self.GOOD, "            exit 1\n          fi\n", "          fi\n          exit 1\n")
        self.assert_bites(outside, "unwritten profile: no exit 1")

    def test_an_exit_under_a_further_condition_is_caught(self):
        nested = mutate(self.GOOD, "            exit 1\n", "            if false; then\n              exit 1\n            fi\n")
        self.assert_bites(nested, "unwritten profile: no exit 1")

    def test_the_signature_only_in_a_comment_is_caught(self):
        commented = mutate(self.GOOD, self.SIGNATURE_IF, "if false; then  # " + UNWRITTEN_SIGNATURE)
        self.assert_bites(commented, "unwritten profile: not checked")
        whole_line = mutate(self.GOOD, self.SIGNATURE_IF, "# " + self.SIGNATURE_IF + "\n          if false; then")
        self.assert_bites(whole_line, "unwritten profile: not checked")

    def test_a_negated_or_inverted_or_misdirected_grep_is_caught(self):
        for name, mutated in [
            ("negated", mutate(self.GOOD, "if grep", "if ! grep")),
            ("inverted", mutate(self.GOOD, "grep -q", "grep -qv")),
            ("another file", mutate(self.GOOD, "macOS/build/mac-test-full.log", "/dev/null")),
            ("another text", mutate(self.GOOD, UNWRITTEN_SIGNATURE, "Profile data written")),
        ]:
            with self.subTest(name):
                self.assert_bites(mutated, "unwritten profile: not checked")


# ---------------------------------------------------------------------------
# Advisory
# ---------------------------------------------------------------------------

class AdvisoryBiteTests(unittest.TestCase):
    def v(self, text, ci=CI):
        return advisory_violations(text, ci)

    def test_extra_triggers_are_caught(self):
        for trigger in ("push", "workflow_dispatch", "schedule", "pull_request_target", "workflow_run"):
            with self.subTest(trigger):
                self.assertTrue(has(self.v(with_trigger(ADVISORY, trigger)), "triggers"))

    def test_a_missing_pull_request_trigger_is_caught(self):
        self.assertTrue(has(self.v(mutate(ADVISORY, "  pull_request:\n", "  push:\n")), "triggers"))

    def test_widened_or_narrowed_permissions_are_caught(self):
        for name, mutated in [
            ("pull-requests added", mutate(ADVISORY, "  actions: read\n", "  actions: read\n  pull-requests: read\n")),
            ("issues added", mutate(ADVISORY, "  actions: read\n", "  actions: read\n  issues: read\n")),
            ("actions removed", mutate(ADVISORY, "  actions: read\n", "")),
            ("contents removed", mutate(ADVISORY, "  contents: read\n", "")),
            ("no block", mutate(ADVISORY, "permissions:\n  contents: read\n  actions: read\n\n", "")),
        ]:
            with self.subTest(name):
                self.assertTrue(has(self.v(mutated), "permissions"))

    def test_the_job_must_not_fail_the_run(self):
        self.assertTrue(has(self.v(mutate_line(ADVISORY, r"    continue-on-error: true", "    continue-on-error: false")), "continue-on-error"))
        self.assertTrue(has(self.v(mutate_line(ADVISORY, r"    continue-on-error: true", None)), "continue-on-error"))

    def test_the_job_must_run_on_the_pinned_linux_image(self):
        self.assertTrue(has(self.v(mutate(ADVISORY, "runs-on: ubuntu-24.04", "runs-on: macos-26")), "runs-on"))
        self.assertTrue(has(self.v(mutate(ADVISORY, "runs-on: ubuntu-24.04", "runs-on: ubuntu-latest")), "runs-on"))

    def test_the_workflow_name_must_not_be_a_required_check_name(self):
        for required in ("Build & Lint", "Swift tests (Mac app)", "Python tooling tests", "Rust format", "Mac tests shard 1/3", "CI"):
            with self.subTest(required):
                self.assertTrue(has(self.v(mutate_line(ADVISORY, r"name: .*", "name: " + required)), "required name: workflow"))

    def test_the_job_name_must_not_be_a_required_check_name(self):
        for required in ("Build & Lint", "Swift tests (NostromoKit)", "iOS simulator build", "Mac tests shard 3/3"):
            with self.subTest(required):
                self.assertTrue(has(self.v(mutate_line(ADVISORY, r"    name: .*", "    name: " + required)), "required name: job"))

    def test_a_name_that_becomes_required_in_ci_is_caught(self):
        renamed_ci = CI + "\n  extra:\n    name: Test selection (advisory)\n"
        self.assertTrue(has(self.v(ADVISORY, renamed_ci), "required name"))

    def test_every_way_to_comment_on_a_pull_request_is_caught(self):
        steps = {
            "gh pr comment": "      - run: gh pr comment 1 --body hi\n",
            "gh pr review": "      - run: gh pr review 1 --approve\n",
            "/issues": "      - run: gh api repos/o/r/issues/1\n",
            "/comments": "      - run: gh api repos/o/r/pulls/1/comments\n",
        }
        for token, step in steps.items():
            with self.subTest(token):
                self.assertTrue(has(self.v(with_step(ADVISORY, step)), "forbidden: " + token))

    def test_the_pull_requests_and_issues_permission_keys_are_caught_even_read_only(self):
        self.assertTrue(has(self.v(mutate(ADVISORY, "  actions: read\n", "  actions: read\n  pull-requests: read\n")), "forbidden: pull-requests:"))
        self.assertTrue(has(self.v(mutate(ADVISORY, "  actions: read\n", "  actions: read\n  issues: read\n")), "forbidden: issues:"))

    def test_the_changed_files_are_listed_without_rename_detection(self):
        self.assertTrue(has(self.v(mutate(ADVISORY, " --no-renames", "")), "diff without --no-renames"))

    def test_a_second_diff_without_the_flag_is_caught(self):
        extra = with_step(ADVISORY, "      - run: git diff --name-only 'HEAD^1' HEAD\n")
        self.assertTrue(has(self.v(extra), "diff without --no-renames"))

    def test_a_workflow_with_no_diff_at_all_is_caught(self):
        gone = mutate_re(ADVISORY, r"      - name: List the changed files\n(?:        .*\n)+", "")
        self.assertTrue(has(self.v(gone), "diff: no git diff command"))

    def test_advise_is_told_when_the_map_lookup_failed(self):
        for name, mutated in [
            ("env line removed", mutate_line(ADVISORY, r"          MAP_LOOKUP: .*", None)),
            ("env reads the run id", mutate(ADVISORY, "MAP_LOOKUP: ${{ steps.find.outputs.lookup }}", "MAP_LOOKUP: ${{ steps.find.outputs.run_id }}")),
            ("env is a constant", mutate(ADVISORY, "MAP_LOOKUP: ${{ steps.find.outputs.lookup }}", "MAP_LOOKUP: found")),
        ]:
            with self.subTest(name):
                self.assertTrue(has(self.v(mutated), "map lookup env"))
        for name, mutated in [
            ("argument removed", mutate(ADVISORY, ' --map-lookup "$MAP_LOOKUP"', "")),
            ("argument reads another variable", mutate(ADVISORY, '--map-lookup "$MAP_LOOKUP"', '--map-lookup "$MAP_RUN_ID"')),
            ("expression inline", mutate(ADVISORY, '--map-lookup "$MAP_LOOKUP"', '--map-lookup "${{ steps.find.outputs.lookup }}"')),
        ]:
            with self.subTest(name):
                violations = self.v(mutated)
                self.assertTrue(has(violations, "map lookup arg"), violations)

    def test_the_forbidden_words_in_a_comment_are_not_violations(self):
        commented = with_step(ADVISORY, "      # never `gh pr comment`, never pull-requests: write, never /issues or /comments\n")
        self.assertEqual(self.v(commented), [])


# ---------------------------------------------------------------------------
# Outcomes
# ---------------------------------------------------------------------------

class OutcomesBiteTests(unittest.TestCase):
    def test_extra_or_missing_triggers_are_caught(self):
        for trigger in ("push", "pull_request", "pull_request_target", "workflow_run"):
            with self.subTest(trigger):
                self.assertTrue(has(outcomes_violations(with_trigger(OUTCOMES, trigger)), "triggers"))
        self.assertTrue(has(outcomes_violations(mutate(OUTCOMES, "  workflow_dispatch:\n", "")), "triggers"))

    def test_any_permission_beyond_the_three_read_ones_is_caught(self):
        for name, mutated in [
            ("pull-requests write", mutate(OUTCOMES, "pull-requests: read", "pull-requests: write")),
            ("actions write", mutate(OUTCOMES, "actions: read", "actions: write")),
            ("issues read", mutate(OUTCOMES, "  actions: read\n", "  actions: read\n  issues: read\n")),
            ("statuses read", mutate(OUTCOMES, "  actions: read\n", "  actions: read\n  statuses: read\n")),
            ("contents none", mutate(OUTCOMES, "contents: read", "contents: none")),
            ("no block", mutate(OUTCOMES, "permissions:\n  actions: read\n  contents: read\n  pull-requests: read\n\n", "")),
        ]:
            with self.subTest(name):
                self.assertTrue(has(outcomes_violations(mutated), "permissions"))

    def test_the_job_must_be_guarded_to_main(self):
        for name, mutated in [
            ("replaced", mutate(OUTCOMES, "    if: " + MAIN_GUARD + "\n", "    if: always()\n")),
            ("removed", mutate_line(OUTCOMES, r"    if: " + re.escape(MAIN_GUARD), None)),
        ]:
            with self.subTest(name):
                self.assertTrue(has(outcomes_violations(mutated), "main guard"))


# ---------------------------------------------------------------------------
# Makefile and ci.yml
# ---------------------------------------------------------------------------

class MakefileBiteTests(unittest.TestCase):
    def test_a_non_empty_default_is_caught(self):
        for name, mutated in [
            ("a value", mutate(MAKEFILE, "MAC_TEST_EXTRA_FLAGS ?=\n", "MAC_TEST_EXTRA_FLAGS ?= -enableCodeCoverage YES\n")),
            ("an immediate assignment", mutate(MAKEFILE, "MAC_TEST_EXTRA_FLAGS ?=\n", "MAC_TEST_EXTRA_FLAGS :=\n")),
            ("an unconditional assignment", mutate(MAKEFILE, "MAC_TEST_EXTRA_FLAGS ?=\n", "MAC_TEST_EXTRA_FLAGS =\n")),
            ("a removed definition", mutate(MAKEFILE, "MAC_TEST_EXTRA_FLAGS ?=\n", "")),
        ]:
            with self.subTest(name):
                self.assertTrue(has(makefile_violations(mutated), "empty default"))

    def test_a_recipe_that_does_not_use_the_variable_is_caught(self):
        self.assertTrue(has(makefile_violations(mutate(MAKEFILE, "$(MAC_TEST_EXTRA_FLAGS) ", "")), "used in the mac-test recipe"))

    def test_the_variable_used_only_outside_the_recipe_is_caught(self):
        moved = mutate(MAKEFILE, "$(MAC_TEST_EXTRA_FLAGS) ", "")
        moved = moved.rstrip("\n") + "\n\nunrelated-target:\n\t@echo $(MAC_TEST_EXTRA_FLAGS)\n"
        self.assertTrue(has(makefile_violations(moved), "used in the mac-test recipe"))


class CiYmlBiteTests(unittest.TestCase):
    def test_each_forbidden_mention_is_caught(self):
        for token in CI_FORBIDDEN:
            with self.subTest(token):
                self.assertTrue(has(ci_violations(CI + "\n# " + token + "\n"), "forbidden: " + token))
                self.assertTrue(has(ci_violations(with_step(CI, "      - run: make mac-test " + token + "=1\n")), "forbidden: " + token))


class ProjectFileBiteTests(unittest.TestCase):
    def test_a_test_target_configuration_without_the_condition_is_caught(self):
        lacking = mutate(PBXPROJ, "\t\t\t\t" + RECORDER_CONDITION_LINE + "\n", "")
        violations = pbxproj_violations(lacking)
        self.assertTrue(has(violations, "test target condition"), violations)

    def test_a_test_target_configuration_with_another_condition_is_caught(self):
        for name, replacement in [
            ("unconditional", 'SWIFT_ACTIVE_COMPILATION_CONDITIONS = "$(inherited) NOSTROMO_COVERAGE_RECORDER";'),
            ("no inherited", 'SWIFT_ACTIVE_COMPILATION_CONDITIONS = "$(NOSTROMO_COVERAGE_RECORDER_CONDITION)";'),
            ("only a debug condition", "SWIFT_ACTIVE_COMPILATION_CONDITIONS = DEBUG;"),
        ]:
            with self.subTest(name):
                mutated = mutate(PBXPROJ, RECORDER_CONDITION_LINE, replacement)
                self.assertTrue(has(pbxproj_violations(mutated), "test target condition"))

    def test_the_condition_in_the_app_target_is_caught(self):
        anchor = "\t\t\t\tINFOPLIST_FILE = Nostromo/Info.plist;\n"  # the app target's configurations
        for count_name, mutated in [
            ("the line", mutate(PBXPROJ, anchor, "\t\t\t\t" + RECORDER_CONDITION_LINE + "\n" + anchor)),
            ("a user-defined setting", mutate(PBXPROJ, anchor, "\t\t\t\tNOSTROMO_COVERAGE_RECORDER_CONDITION = NOSTROMO_COVERAGE_RECORDER;\n" + anchor)),
        ]:
            with self.subTest(count_name):
                self.assertTrue(has(pbxproj_violations(mutated), "recorder condition outside the test target"))

    def test_the_condition_at_the_project_level_is_caught(self):
        mutated = mutate(PBXPROJ, "SWIFT_ACTIVE_COMPILATION_CONDITIONS = DEBUG;", 'SWIFT_ACTIVE_COMPILATION_CONDITIONS = "DEBUG NOSTROMO_COVERAGE_RECORDER";')
        self.assertTrue(has(pbxproj_violations(mutated), "recorder condition outside the test target"))

    def test_a_third_test_target_configuration_or_a_missing_one_is_caught(self):
        self.assertTrue(has(pbxproj_violations(mutate(PBXPROJ, TEST_TARGET_MARKER, "INFOPLIST_KEY_NSPrincipalClass = Other;")), "test target configurations: 1"))

    def test_an_extra_recorder_mention_inside_a_test_configuration_is_caught(self):
        extra = mutate(PBXPROJ, RECORDER_CONDITION_LINE, RECORDER_CONDITION_LINE + "\n\t\t\t\tOTHER_SWIFT_FLAGS = \"-DNOSTROMO_COVERAGE_RECORDER\";")
        self.assertTrue(has(pbxproj_violations(extra), "test target condition"))


class ProfileRuntimeBiteTests(unittest.TestCase):
    RUNTIME = SWIFT.get(RUNTIME_SWIFT, "")

    def v(self, runtime=None, **others):
        sources = dict(SWIFT)
        sources[RUNTIME_SWIFT] = self.RUNTIME if runtime is None else runtime
        sources.update(others)
        return runtime_symbol_violations(sources)

    def test_unwrapping_the_runtime_file_is_caught(self):
        for name, mutated in [
            ("opening condition removed", mutate_line(self.RUNTIME, r"#if NOSTROMO_COVERAGE_RECORDER", None)),
            ("closing endif removed", mutate_re(self.RUNTIME, r"\n#endif\s*$", "\n")),
            ("the negated condition", mutate(self.RUNTIME, "#if NOSTROMO_COVERAGE_RECORDER", "#if !NOSTROMO_COVERAGE_RECORDER")),
            ("a wider condition", mutate(self.RUNTIME, "#if NOSTROMO_COVERAGE_RECORDER", "#if NOSTROMO_COVERAGE_RECORDER || DEBUG")),
            ("a different condition", mutate(self.RUNTIME, "#if NOSTROMO_COVERAGE_RECORDER", "#if DEBUG")),
        ]:
            with self.subTest(name):
                self.assertTrue(has(self.v(mutated), "runtime file"), name)

    def test_code_before_the_wrapper_is_caught(self):
        before = mutate(self.RUNTIME, "#if NOSTROMO_COVERAGE_RECORDER", "import Foundation\n#if NOSTROMO_COVERAGE_RECORDER")
        self.assertTrue(has(self.v(before), "runtime file"))

    def test_code_after_the_wrapper_is_caught(self):
        after = self.RUNTIME.rstrip("\n") + "\n\n@_silgen_name(\"__llvm_profile_write_file\")\nprivate func unguarded() -> Int32\n"
        self.assertTrue(has(self.v(after), "runtime file"))

    def test_an_early_endif_that_leaves_a_declaration_outside_is_caught(self):
        early = mutate(self.RUNTIME, "import Foundation\n", "import Foundation\n#endif\n#if NOSTROMO_COVERAGE_RECORDER\n")
        self.assertTrue(has(self.v(early), "runtime file"))
        split = mutate(self.RUNTIME, "\nfinal class LLVMProfileRuntime", "\n#endif\nfinal class LLVMProfileRuntime")
        self.assertTrue(has(self.v(split), "runtime file"))

    def test_an_else_branch_at_the_top_of_the_wrapper_is_caught(self):
        for keyword in ("#else", "#elseif DEBUG"):
            with self.subTest(keyword):
                body = self.RUNTIME.rstrip("\n")
                assert body.endswith("#endif")
                mutated = body[: -len("#endif")] + keyword + "\nfinal class LLVMProfileRuntime2 {}\n#endif\n"
                self.assertTrue(has(self.v(mutated), "runtime file: #else or #elseif"))

    def test_a_nested_conditional_inside_the_wrapper_is_not_a_violation(self):
        nested = mutate(self.RUNTIME, "import Foundation\n", "import Foundation\n#if DEBUG\n#else\n#endif\n")
        self.assertEqual(self.v(nested), [])

    def test_comments_before_inside_and_after_the_wrapper_are_not_code(self):
        commented = "// __llvm_profile_write_file is named here only in a comment\n" + self.RUNTIME.rstrip("\n") + "\n// trailing note\n"
        self.assertEqual(self.v(commented), [])

    def test_a_declaration_moved_into_the_recorder_is_caught(self):
        moved = SWIFT[RECORDER_SWIFT] + '\n@_silgen_name("__llvm_profile_write_file")\nprivate func llvmProfileWriteFile() -> Int32\n'
        violations = self.v(**{RECORDER_SWIFT: moved})
        self.assertTrue(has(violations, "profile symbol outside the runtime file: " + RECORDER_SWIFT), violations)

    def test_each_of_the_five_symbols_is_caught_in_any_other_file(self):
        # Named here rather than read from PROFILE_SYMBOLS, so dropping one from the tuple is caught.
        for name in (
            "__llvm_profile_reset_counters",
            "__llvm_profile_set_filename",
            "__llvm_profile_write_file",
            "__llvm_profile_is_continuous_mode_enabled",
            "__llvm_profile_get_filename",
        ):
            with self.subTest(name):
                violations = self.v(**{"macOS/Nostromo/Anything.swift": 'let n = "%s"\n' % name})
                self.assertTrue(has(violations, "profile symbol outside the runtime file"), violations)

    def test_a_dlsym_lookup_of_a_profile_symbol_is_caught_anywhere_including_the_runtime_file(self):
        for name in PROFILE_SYMBOLS:
            with self.subTest(name):
                call = 'let f = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "%s")\n' % name
                elsewhere = self.v(**{"macOS/Nostromo/Anything.swift": call})
                self.assertTrue(has(elsewhere, "dlsym of a profile symbol: macOS/Nostromo/Anything.swift"), elsewhere)
                inside = self.v(mutate(self.RUNTIME, "import Foundation\n", "import Foundation\n" + call))
                self.assertTrue(has(inside, "dlsym of a profile symbol: " + RUNTIME_SWIFT), inside)

    def test_dlsym_of_an_unrelated_symbol_is_not_a_violation(self):
        call = 'let f = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "CGWindowListCreateImage")\n'
        self.assertEqual(self.v(**{"macOS/Nostromo/Anything.swift": call}), [])

    def test_a_missing_runtime_file_is_caught(self):
        sources = {k: v for k, v in SWIFT.items() if k != RUNTIME_SWIFT}
        self.assertTrue(has(runtime_symbol_violations(sources), "runtime file missing"))


# ---------------------------------------------------------------------------
# This suite's own files never skip
# ---------------------------------------------------------------------------

class SuiteNeverSkipsTests(unittest.TestCase):
    FILES = (
        "test_test_selection_decide.py",
        "test_test_selection_map.py",
        "test_test_selection_outcomes.py",
        "test_test_selection_workflows.py",
        "test_test_selection_map_health.py",
        "test_test_class_map_watchdog.py",
    )

    def test_none_of_the_selection_test_modules_defines_a_skip_decorator_or_skip_call(self):
        for filename in self.FILES:
            with self.subTest(filename):
                tree = ast.parse((HERE / filename).read_text(encoding="utf-8"))
                for node in ast.walk(tree):
                    if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                        for decorator in node.decorator_list:
                            self.assertNotIn("skip", ast.dump(decorator).lower(), "%s: %s" % (filename, node.name))
                    if isinstance(node, ast.Call):
                        name = getattr(node.func, "attr", None) or getattr(node.func, "id", None)
                        self.assertNotIn(name, ("skipTest", "skip", "skipIf", "skipUnless"), filename)


if __name__ == "__main__":
    unittest.main()
