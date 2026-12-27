"""No QA script may swipe, archive or undo: QA must never archive real mail.

Scans the QA shell scripts and helpers (not the tests) for steps, ignoring comments and docstrings, and checks
that neither the app CLI nor the read-only wrapper offers a way to do it. It reads source text only; it is a
guard against someone adding such a step, not a parser for every way of hiding one.
"""
import ast
import collections
import glob
import io
import os
import re
import shlex
import sys
import tokenize
import unittest

QA_DIR = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CLI = os.path.join(QA_DIR, "..", "..", "bin", "nostromo-app")
sys.path.insert(0, os.path.join(QA_DIR, "lib"))

import appctl   # noqa: E402

# A click/drag target that IS one of these (optionally followed by punctuation, e.g. "Undo (5)"). "Archived (1)"
# (the terminal drawer's footer, which only expands a list) and "Archive Commands After ..." are not.
FORBIDDEN_LABEL = re.compile(r"^\s*(archive|undo|grant permission|enable archive|turn off archive)\s*($|[^\w\s])", re.I)
FORBIDDEN_REQUEST = re.compile(r"\b(Fred(Undo)?Archive(Request)?|fred_(undo_)?archive)\b")
STEP_NAME = re.compile(r"^\w*(click|press|drag)\w*$", re.I)
SWIPE_NAME = re.compile(r"^[\w-]*swipe[\w-]*$", re.I)
CONTROL = {"ctrl", "control"}
COMMAND = {"cmd", "command"}

# The one existing step that looks like archiving: it presses the Archive label on a staged TERMINAL COMMAND row
# in the isolated QA instance, not on mail. Exempt by file AND exact stripped line, once.
EXEMPT_LINE = ("terminal-staging.sh",
               'ctl click --text "Archive" >/dev/null 2>&1 || inconc "could not press Archive"')
# Command-Z inside the Send sheet undoes the newline the smoke script just typed. Exempt by file and chord, and
# only for calls that say sheet=True. (appctl's ALLOWED_KEYS entry for it is checked separately below.)
SHEET_UNDO_FILE = "lib/smoke.py"

Finding = collections.namedtuple("Finding", "path line what")


# -- what a step is ---------------------------------------------------------------------------------------

def mod_set(text):
    return {m.strip().lower() for m in text.split(",") if m.strip()}


def chord_problem(chars, mods):
    if chars.lower() == "a" and mods & CONTROL:
        return "control-a chord (archive)"
    if chars.lower() == "z" and mods & COMMAND:
        return "command-z chord (undo)"
    return None


def token_problems(tokens):
    """What is forbidden about one command's words (shell words, or a Python argv list)."""
    found = []
    for i, tok in enumerate(tokens):
        rest = tokens[i + 1:]
        if SWIPE_NAME.match(tok):
            found.append("swipe step")
        if STEP_NAME.match(tok) or tok == "button":   # `button` = card_checks.py's find-the-point-to-click
            for arg in rest:
                value = arg[len("--text="):] if arg.startswith("--text=") else arg
                if FORBIDDEN_LABEL.match(value):
                    found.append(f"{tok} aimed at {value.strip()!r}")
        if tok == "key":
            mods, chars = set(), []
            words = iter(rest)
            for arg in words:
                flag, eq, value = arg.partition("=")
                if flag in ("--m", "--mo", "--mod"):
                    mods |= mod_set(value if eq else next(words, ""))
                elif flag == "--key-code":
                    if not eq:
                        next(words, None)
                elif not arg.startswith(("-", ">")) and not arg.isdigit():
                    chars.append(arg)
            if chars:
                problem = chord_problem(chars[0], mods)
                if problem:
                    found.append(problem)
    return found


def raw_json_problems(text):
    """A request written straight to the control socket: {"cmd": "click", "text": "Archive"}."""
    if not re.search(r'"cmd"\s*:\s*"(click|drag)"', text):
        return []
    return [f"raw request aimed at {v!r}" for v in re.findall(r'"text"\s*:\s*"([^"]*)"', text)
            if FORBIDDEN_LABEL.match(v)]


# -- shell ------------------------------------------------------------------------------------------------

def split_shell_line(line):
    """(code without its comment, the commands in it). Quote-aware: a `#` starts a comment only at the start of
    a word outside quotes, so "#1", $# and ${#x} are left alone. A $( ... ) inside double quotes is its own
    command."""
    quote, i, start, commands, outer = None, 0, 0, [], []
    while i < len(line):
        c = line[i]
        if c == "\\" and quote != "'":
            i += 2
            continue
        if quote == '"' and line.startswith("$(", i):
            commands.append(line[start:i])
            outer.append(quote)
            quote, start, i = None, i + 2, i + 2
            continue
        if not quote and c == ")" and outer:
            commands.append(line[start:i])
            quote, start = outer.pop(), i + 1
        elif quote:
            if c == quote:
                quote = None
        elif c in "'\"":
            quote = c
        elif c == "#" and (i == 0 or line[i - 1] in " \t;|&("):
            line = line[:i]
            break
        elif c in ";|&()`" and not (c == "&" and i and line[i - 1] == ">"):
            commands.append(line[start:i])
            start = i + 1
        i += 1
    commands.append(line[start:])
    return line, commands


def shell_words(command):
    command = command.replace("$'", "'")
    try:
        return shlex.split(command)
    except ValueError:   # half of a multi-line string
        return [w.strip("'\"") for w in command.split()]


def scan_shell(path, source):
    found, variables = [], {}
    lines = source.split("\n")
    i = 0
    while i < len(lines):
        number = i + 1
        code, commands = split_shell_line(lines[i])
        i += 1
        while (len(code) - len(code.rstrip("\\"))) % 2 and i < len(lines):   # backslash continuation
            code, commands = split_shell_line(code[:-1] + " " + lines[i])
            i += 1
        problems = raw_json_problems(code)
        if FORBIDDEN_REQUEST.search(code):
            problems.append("direct archive/undo request")
        for command in commands:
            words = shell_words(command)
            for w in words:
                name, eq, value = w.partition("=")
                if eq and name.isidentifier() and FORBIDDEN_LABEL.match(value):
                    variables[name] = value
            if words[:1] == ["for"] and len(words) > 3:
                for value in words[3:]:
                    if FORBIDDEN_LABEL.match(value):
                        variables[words[1]] = value
            problems += token_problems([variables.get(w.strip("${}"), w) if w.startswith("$") else w for w in words])
        found += [Finding(path, number, p) for p in problems]

        heredoc = re.search(r"(?<!<)<<-?\s*['\"]?(PY\w*)['\"]?", code)
        if heredoc:   # embedded Python is scanned as Python, not as shell
            end = i
            while end < len(lines) and lines[end].strip() != heredoc.group(1):
                end += 1
            found += scan_python(path, "\n".join(lines[i:end]), offset=i)
            i = end + 1
    return found


# -- python -----------------------------------------------------------------------------------------------

def strings_in(node):
    return [n.value for n in ast.walk(node) if isinstance(n, ast.Constant) and isinstance(n.value, str)]


def argv_words(nodes):
    words = []
    for n in nodes:
        if isinstance(n, (ast.List, ast.Tuple)):
            words += argv_words(n.elts)
        elif isinstance(n, ast.BinOp):
            words += argv_words([n.left, n.right])
        elif isinstance(n, ast.Constant) and isinstance(n.value, str):
            words.append(n.value)
        else:
            words.append("")
    return words


def code_only(source, tree):
    """The source lines with comments and docstrings blanked."""
    lines = source.split("\n")
    for tok in tokenize.generate_tokens(io.StringIO(source).readline):
        if tok.type == tokenize.COMMENT:
            row, col = tok.start
            lines[row - 1] = lines[row - 1][:col]
    for n in ast.walk(tree):
        if isinstance(n, ast.Expr) and isinstance(n.value, ast.Constant) and isinstance(n.value.value, str):
            for row in range(n.lineno - 1, n.end_lineno):
                lines[row] = ""
    return lines


def scan_python(path, source, offset=0):
    tree = ast.parse(source)
    code = code_only(source, tree)
    found = [Finding(path, n, "direct archive/undo request") for n, line in enumerate(code, 1)
             if FORBIDDEN_REQUEST.search(line)]
    targets = set()   # names bound to something found by a forbidden label
    for n in ast.walk(tree):
        if isinstance(n, ast.Assign) and any(FORBIDDEN_LABEL.match(s) for s in strings_in(n.value)):
            targets |= {t.id for t in n.targets if isinstance(t, ast.Name)}
    for n in ast.walk(tree):
        if isinstance(n, (ast.List, ast.Tuple)):
            found += [Finding(path, n.lineno, p) for p in token_problems(argv_words(n.elts))]
        if not isinstance(n, ast.Call):
            continue
        name = getattr(n.func, "attr", getattr(n.func, "id", ""))
        args = list(n.args) + [k.value for k in n.keywords]
        problems = token_problems(argv_words(n.args))
        if "swipe" in name.lower():
            problems.append("swipe step")
        if STEP_NAME.match(name):
            problems += [f"{name} aimed at {s!r}" for a in args for s in strings_in(a) if FORBIDDEN_LABEL.match(s)]
            problems += [f"{name} aimed at {x.id}" for a in args for x in ast.walk(a)
                         if isinstance(x, ast.Name) and x.id in targets]
        if name == "key" and n.args:
            keywords = {k.arg: k.value for k in n.keywords}
            mods_node = n.args[1] if len(n.args) > 1 else keywords.get("mods")
            mods = set().union(*(mod_set(s) for s in strings_in(mods_node))) if mods_node is not None else set()
            problem = chord_problem("".join(strings_in(n.args[0])), mods)
            sheet = keywords.get("sheet")
            sheet_undo = (path == SHEET_UNDO_FILE and problem == "command-z chord (undo)"
                          and isinstance(sheet, ast.Constant) and sheet.value is True)
            if problem and not sheet_undo:
                problems.append(problem)
        found += [Finding(path, n.lineno, p) for p in problems]
    found += [Finding(path, n, p) for n, line in enumerate(code, 1) for p in raw_json_problems(line)]
    return [Finding(f.path, f.line + offset, f.what) for f in found]


# -- the tree ---------------------------------------------------------------------------------------------

def scan(path, source):
    found = scan_python(path, source) if path.endswith(".py") else scan_shell(path, source)
    return sorted(set(found))


def apply_line_exemption(found, sources):
    """Drop at most ONE finding on the exempt file's exact line."""
    path, text = EXEMPT_LINE
    for i, f in enumerate(found):
        if f.path == path and sources[path].split("\n")[f.line - 1].strip() == text:
            return found[:i] + found[i + 1:], True
    return found, False


def qa_sources():
    paths = [p for pattern in ("*.sh", "lib/*.sh", "lib/*.py") for p in glob.glob(os.path.join(QA_DIR, pattern))]
    sources = {}
    for p in sorted(paths):
        with open(p, encoding="utf-8") as fh:
            sources[os.path.relpath(p, QA_DIR)] = fh.read()
    return sources


class TestQaScriptsNeverArchive(unittest.TestCase):
    def test_no_qa_script_swipes_archives_or_undoes(self):
        sources = qa_sources()
        self.assertIn("teri-fred-smoke.sh", sources)
        self.assertIn(SHEET_UNDO_FILE, sources)
        self.assertIn("lib/qa-common.sh", sources)
        found = [f for path, src in sources.items() for f in scan(path, src)]
        found, used = apply_line_exemption(found, sources)
        self.assertEqual([], [f"scripts/qa/{f.path}:{f.line}: {f.what}" for f in found])
        self.assertTrue(used, f"stale exemption, remove it: {EXEMPT_LINE}")


class TestAppOffersNoArchiving(unittest.TestCase):
    def test_the_app_cli_has_no_archive_undo_or_swipe_subcommand(self):
        with open(CLI, encoding="utf-8") as fh:
            tree = ast.parse(fh.read())
        loops = {}   # `for name in ("a", "b"): sub.add_parser(name)`
        for n in ast.walk(tree):
            if isinstance(n, ast.For) and isinstance(n.target, ast.Name):
                loops[n.target.id] = strings_in(n.iter)
        names = []
        for n in ast.walk(tree):
            if isinstance(n, ast.Call) and getattr(n.func, "attr", "") == "add_parser":
                first = n.args[0]
                resolved = strings_in(first) or loops.get(getattr(first, "id", None), [])
                self.assertTrue(resolved, f"bin/nostromo-app:{n.lineno}: cannot tell the subcommand's name")
                names += resolved + [s for k in n.keywords if k.arg == "aliases" for s in strings_in(k.value)]
        for expected in ("ping", "windows", "click", "key", "tasks"):
            self.assertIn(expected, names)
        self.assertEqual([], [n for n in names if re.search("archive|undo|swipe", n, re.I)])

    def test_the_wrapper_has_no_control_chord(self):
        self.assertEqual([], [c for c in appctl.ALLOWED_KEYS if CONTROL & {m.lower() for m in c[1]}])

    def test_the_only_undo_chord_is_command_z_in_the_send_sheet(self):
        undo = [c for c in appctl.ALLOWED_KEYS if c[0].lower() == "z"]
        self.assertEqual([("z", ("cmd",))], undo)
        self.assertIs(appctl.ALLOWED_KEYS[("z", ("cmd",))], True)

    def test_the_wrapper_cannot_drag_or_click_a_button_in_a_fred_row(self):
        self.assertNotIn("drag", appctl.ALLOWED_COMMANDS)
        self.assertIs(appctl.CLICK_KINDS["fred-row"]["no_button"], True)


class TestTheGuardItself(unittest.TestCase):
    def assert_reported(self, path, sample, line=2):
        found = scan(path, sample)
        self.assertTrue(found, f"not reported: {sample!r}")
        self.assertEqual({(path, line)}, {(f.path, f.line) for f in found}, found)

    def test_reports_every_forbidden_shell_step_with_file_and_line(self):
        steps = [
            'ctl click --text "Archive"', "ctl click --text Undo >/dev/null 2>&1", "ctl click --text='Undo (5)'",
            '"$app" click --text "Grant permission"', 'app click --text "Enable archive"',
            '"$APP" --screen "$SCREEN" click --text "Turn off archive…"', "sctl click --text $'Undo'",
            'ctl drag --text "Archive" --to 0 0', 'click_card_button "$rid" "Archive"',
            'xy="$(python3 "$checks" button "$rid" "Undo" a b)"', 'x=$(ctl click --text Archive)',
            'ctl swipe left', 'swipe_row 1', 'ctl key a --mod ctrl', 'ctl key a --mod cmd,ctrl',
            'ctl key a --mod control,command', 'ctl -w 1 key --mod=ctrl,cmd A', 'ctl key z --mod cmd',
            'ctl key z --mod command', "printf '%s' '{\"type\":\"fred_archive\"}' | nc -U \"$sock\"",
            'send FredUndoArchive "$id"', "ctl '{\"cmd\":\"click\",\"text\":\"Archive\"}'",
            'true && ctl click --text "Archive" || fail "no"', 'echo "#1"; ctl click --text "Undo"  # why',
            '[ $# -gt ${#x} ] && ctl click --text "Undo"',
        ]
        for step in steps:
            with self.subTest(step):
                self.assert_reported("x.sh", f"#!/bin/sh\n{step}\n")

    def test_follows_continuations_variables_loops_and_python_heredocs(self):
        self.assert_reported("x.sh", '#!/bin/sh\nctl click \\\n    --text \\\n    "Archive"\n')
        self.assert_reported("x.sh", 'label="Archive"\nctl click --text "$label"\n')
        self.assert_reported("x.sh", 'for b in Keep Undo; do\n  ctl click --text "${b}"; done\n')
        self.assert_reported("x.sh", "python3 - <<'PY'\napp.key(\"a\", mods=(\"ctrl\",))\nPY\n")

    def test_reports_every_forbidden_python_step_with_file_and_line(self):
        steps = [
            'app.key("a", mods=("ctrl",))', 'app.key("a", ("cmd", "control"))',
            'app._run("key", ["a", "--mod", "cmd,ctrl"])', 'app._run("click", ["--text", "Archive"])',
            'qi.run(ctl + ["click", "--text", "Undo"])', 'run([cli, "swipe", "left"])', 'app.swipe(row)',
            'app.click_node(U.first(tree, text="Archive"), "tab")', 'find_and_click(app, "Grant permission")',
            'app.key("z", ("cmd",), sheet=True)', 'send({"type": "fred_undo_archive"})', 'FredArchive(mid)',
            's.sendall(\'{"cmd": "click", "text": "Turn off archive"}\')',
        ]
        for step in steps:
            with self.subTest(step):
                self.assert_reported("lib/x.py", f"import x\n{step}\n")
        self.assert_reported("lib/x.py", 'b = U.first(t, text="Undo")\napp.click_node(b, "tab")\n')

    def test_ignores_comments_docstrings_and_steps_that_only_read(self):
        shell = ('# ctl click --text "Archive"; ctl swipe\n'
                 'true   # ctl key a --mod ctrl\n'
                 'tree_has "Archive"\n'
                 "stage stage '{\"command\": \"echo archive-me\"}'\n"
                 'ctl click --text "echo archive-me"\n'
                 'ctl click --text "Archived (1)"\n'
                 'ok_if "Archive Commands After I Run Them" tree_has "Undo"\n'
                 'inconc "could not press Archive"\n'
                 'ctl key a >/dev/null; ctl key t --mod ctrl,cmd\n')
        self.assertEqual([], scan("x.sh", shell))
        python = ('"""ctl click --text Archive; FredArchive; app.swipe()"""\n'
                  'def f():\n    """undo with FredUndoArchive"""\n'
                  '    # app.key("a", mods=("ctrl",))\n'
                  '    U.first(t, text="Archive")\n'
                  '    r.info("undo", "not clicking Archive")\n')
        self.assertEqual([], scan("lib/x.py", python))

    def test_the_sheet_undo_exemption_is_only_for_sheet_calls_in_smoke(self):
        call = 'import x\nself.app.key("z", ("cmd",), key_code=6, sheet=True)\n'
        self.assertEqual([], scan(SHEET_UNDO_FILE, call))
        self.assert_reported("lib/other.py", call)
        self.assert_reported(SHEET_UNDO_FILE, call.replace("sheet=True", "sheet=False"))
        self.assert_reported(SHEET_UNDO_FILE, call.replace(", sheet=True", ""))
        self.assert_reported(SHEET_UNDO_FILE, call.replace('("cmd",)', '("cmd", "ctrl")').replace('"z"', '"a"'))

    def test_the_terminal_archive_exemption_covers_one_exact_line_in_one_file(self):
        path, text = EXEMPT_LINE

        def left(name, source):
            found, _ = apply_line_exemption(scan(name, source), {name: source, path: source})
            return [(f.path, f.line) for f in found]

        self.assertEqual([], left(path, f"  {text}\n"))
        self.assertEqual([(path, 2)], left(path, f"{text}\n{text}\n"))
        self.assertEqual([("other.sh", 1)], left("other.sh", f"{text}\n"))
        self.assertEqual([(path, 1)], left(path, 'ctl click --text "Archive"\n'))


if __name__ == "__main__":
    unittest.main()
