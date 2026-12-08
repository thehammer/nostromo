"""The code-identity tests stay honest on a host that does not enforce the hardened runtime.

`tests/peer_code_identity_macos.rs` checks the operator-app trust boundary against real signed
processes. On a host whose kernel does not enforce the hardened runtime (GitHub's hosted macOS
runners) the verifier refuses every peer `RuntimeNotEnforced` before most of what those tests are
about, by design. The rule for such a host (`tests/support/runtime_enforcement.rs`): assert the
early refusal exactly, say NOT EXERCISED, never skip; and `NOSTROMO_REQUIRE_RUNTIME_ENFORCED=1`
(`make test-code-identity`) fails every test there. This suite reads source text only (it needs no
Mac) and keeps a later edit from quietly dropping the rule:

* no `#[ignore]` in the file and no `return` in any test body;
* every test starts through the helper with its own name, so demand mode reaches all of them;
* every test but the five refused before the runtime check asserts through the helper;
* the helper honours the demand variable, and the Makefile target sets it.
"""

import os
import re
import unittest

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..")
TEST_FILE = os.path.join(ROOT, "tests", "peer_code_identity_macos.rs")
HELPER_FILE = os.path.join(ROOT, "tests", "support", "runtime_enforcement.rs")
HELPER_UNIT_TESTS = os.path.join(ROOT, "tests", "code_identity_host_modes.rs")
MAKEFILE = os.path.join(ROOT, "Makefile")

DEMAND_VAR = "NOSTROMO_REQUIRE_RUNTIME_ENFORCED"

# Refused before the runtime check (requirement, missing runtime, get-task-allow): the verifier
# says the same on both kinds of host, so they assert directly. They still start through the
# helper, so demand mode fails them too.
PASSES_ON_BOTH = {
    "a_fake_bundle_claiming_the_apps_id_fails_the_requirement",
    "a_binary_with_another_identifier_fails_the_requirement",
    "pinned_code_without_the_hardened_runtime_is_refused",
    "pinned_code_that_allows_a_debugger_to_attach_is_refused",
    "a_binary_with_the_apps_identifier_but_another_cdhash_fails_the_requirement_even_at_the_installed_path",
}

# What asserting "through the helper" looks like in a test body.
HELPER_ASSERTIONS = ("c.code(", "c.expected_here(", "runtime_enforcement::expected_on(")


def _read(path):
    with open(path, encoding="utf-8") as f:
        return f.read()


def _strip_strings_and_comments(src):
    """`src` with string literals, char-like literals and comments blanked (same length, newlines
    kept), so braces and keywords inside them don't count."""
    out = []
    i, n = 0, len(src)
    while i < n:
        ch = src[i]
        if src.startswith("//", i):
            j = src.find("\n", i)
            j = n if j < 0 else j
            out.append(" " * (j - i))
            i = j
        elif src.startswith("/*", i):
            j = src.find("*/", i + 2)
            j = n if j < 0 else j + 2
            out.append(re.sub(r"[^\n]", " ", src[i:j]))
            i = j
        elif ch == "r" and re.match(r'r#*"', src[i:]) and (i == 0 or not (src[i - 1].isalnum() or src[i - 1] == "_")):
            hashes = re.match(r'r(#*)"', src[i:]).group(1)
            end = src.find('"' + hashes, i + 2 + len(hashes))
            j = n if end < 0 else end + 1 + len(hashes)
            out.append(re.sub(r"[^\n]", " ", src[i:j]))
            i = j
        elif ch == '"':
            j = i + 1
            while j < n and src[j] != '"':
                j += 2 if src[j] == "\\" else 1
            j = min(j + 1, n)
            out.append(re.sub(r"[^\n]", " ", src[i:j]))
            i = j
        elif ch == "'" and re.match(r"'(\\.|[^\\'])'", src[i:]):
            m = re.match(r"'(\\.|[^\\'])'", src[i:])
            out.append(" " * len(m.group(0)))
            i += len(m.group(0))
        else:
            out.append(ch)
            i += 1
    return "".join(out)


def test_functions(src):
    """{name: body text} of every `#[test]` / `#[tokio::test]` function in `src` (the body is the
    original text between the function's braces)."""
    bare = _strip_strings_and_comments(src)
    found = {}
    for m in re.finditer(r"#\[(?:tokio::)?test\b[^\]]*\]", bare):
        fn = re.compile(r"\bfn\s+([A-Za-z0-9_]+)\s*\(").search(bare, m.end())
        assert fn, "a test attribute with no function after it"
        open_brace = bare.index("{", fn.end())
        depth, j = 0, open_brace
        while True:
            if bare[j] == "{":
                depth += 1
            elif bare[j] == "}":
                depth -= 1
                if depth == 0:
                    break
            j += 1
        found[fn.group(1)] = (src[open_brace + 1 : j], bare[open_brace + 1 : j])
    return found


def attributes_above_tests(src):
    """{name: the outer attributes written directly above} of every test function in `src`."""
    bare = _strip_strings_and_comments(src)
    found = {}
    for m in re.finditer(r"#\[(?:tokio::)?test\b[^\]]*\]", bare):
        fn = re.compile(r"\bfn\s+([A-Za-z0-9_]+)\s*\(").search(bare, m.end())
        assert fn, "a test attribute with no function after it"
        head = bare[: fn.start()]
        above = re.search(r"((?:\s*#\[[^\]]*(?:\[[^\]]*\][^\]]*)*\])+)\s*(?:(?:pub|async)\s+)*$", head)
        found[fn.group(1)] = above.group(1) if above else ""
    return found


def problems(src, passes_on_both=frozenset(PASSES_ON_BOTH)):
    """What breaks the rule in the code-identity test file `src`, as readable lines."""
    out = []
    bare = _strip_strings_and_comments(src)
    if re.search(r"#\[\s*ignore\b", bare):
        out.append("has an #[ignore]")
    for name, attrs in sorted(attributes_above_tests(src).items()):
        if re.search(r"\bignore\b", attrs) and "has an #[ignore]" not in out:
            out.append(f"{name}: has an attribute that ignores it")
        if re.search(r"#\[\s*cfg\s*\(", attrs):
            out.append(f"{name}: has a #[cfg(...)] that could compile it out")
    tests = test_functions(src)
    if not tests:
        out.append("has no tests")
    for name, (text, body) in sorted(tests.items()):
        if re.search(r"\breturn\b", body):
            out.append(f"{name}: returns early")
        if re.search(r"\bstd::process::exit\b|\bexit\s*\(", body):
            out.append(f"{name}: exits")
        if not re.search(r'\bcheck\(\s*"' + re.escape(name) + r'"\s*,?\s*\)', text):
            out.append(f'{name}: does not start through the helper with check("{name}")')
        if name not in passes_on_both and not any(a in body for a in HELPER_ASSERTIONS):
            out.append(f"{name}: asserts no code identity through the helper")
    for name in sorted(passes_on_both - tests.keys()):
        out.append(f"{name}: listed as passing on both kinds of host but not a test in the file")
    return out


class CodeIdentityTestFileTests(unittest.TestCase):
    def test_the_code_identity_tests_follow_the_host_mode_rule(self):
        self.assertEqual(problems(_read(TEST_FILE)), [])

    def test_every_test_is_found(self):
        # A parse that silently finds fewer tests would make the rule check vacuous.
        src = _read(TEST_FILE)
        tests = test_functions(src)
        self.assertEqual(len(tests), len(re.findall(r"(?m)^#\[(?:tokio::)?test\b", src)))
        self.assertGreaterEqual(len(tests), 19)
        self.assertTrue(PASSES_ON_BOTH <= tests.keys())


class TheCheckerCatchesBreakage(unittest.TestCase):
    """The checker itself, on small files: each violation is reported."""

    GOOD = (
        "#[test]\n"
        "fn a() {\n"
        '    let c = check("a");\n'
        '    let s = "{ return }";\n'
        "    c.code(&x, pinned_as_the_app(), \"x\");\n"
        "}\n"
    )

    def test_a_good_file_has_no_problems(self):
        self.assertEqual(problems(self.GOOD, passes_on_both=set()), [])

    def test_a_listed_test_that_is_missing_is_reported(self):
        self.assertIn(
            "gone: listed as passing on both kinds of host but not a test in the file",
            problems(self.GOOD, passes_on_both={"gone"}),
        )

    def test_a_test_listed_as_passing_on_both_may_assert_directly(self):
        direct = self.GOOD.replace('c.code(&x, pinned_as_the_app(), "x");', "assert_eq!(x, y);")
        self.assertEqual(problems(direct, passes_on_both={"a"}), [])

    def test_an_ignore_is_reported(self):
        self.assertIn("has an #[ignore]", problems(self.GOOD.replace("#[test]\n", "#[test]\n#[ignore]\n"), passes_on_both=set()))

    def test_an_ignore_inside_any_attribute_is_reported(self):
        bad = self.GOOD.replace("#[test]\n", '#[test]\n#[cfg_attr(target_os = "macos", ignore)]\n')
        self.assertIn("a: has an attribute that ignores it", problems(bad, passes_on_both=set()))

    def test_a_cfg_on_a_test_function_is_reported(self):
        for cfg in ('#[cfg(target_os = "macos")]', '#[cfg(not(ci))]'):
            bad = self.GOOD.replace("#[test]\n", "#[test]\n" + cfg + "\n")
            self.assertIn("a: has a #[cfg(...)] that could compile it out", problems(bad, passes_on_both=set()), cfg)
            bad = self.GOOD.replace("#[test]\n", cfg + "\n#[test]\n")
            self.assertIn("a: has a #[cfg(...)] that could compile it out", problems(bad, passes_on_both=set()), cfg)

    def test_the_file_level_cfg_is_allowed(self):
        ok = '#![cfg(target_os = "macos")]\n' + self.GOOD
        self.assertEqual(problems(ok, passes_on_both=set()), [])

    def test_a_return_in_a_test_is_reported(self):
        bad = self.GOOD.replace('    let s =', "    if host() == Host::DoesNotEnforceRuntime { return; }\n    let s =")
        self.assertIn("a: returns early", problems(bad, passes_on_both=set()))

    def test_a_test_that_does_not_start_through_the_helper_is_reported(self):
        bad = self.GOOD.replace('check("a")', 'check("b")')
        self.assertIn('a: does not start through the helper with check("a")', problems(bad, passes_on_both=set()))

    def test_a_test_that_asserts_directly_is_reported(self):
        bad = self.GOOD.replace('c.code(&x, pinned_as_the_app(), "x");', "assert_eq!(x, pinned_as_the_app());")
        self.assertIn("a: asserts no code identity through the helper", problems(bad, passes_on_both=set()))

    def test_a_tokio_test_is_checked_too(self):
        bad = "#[tokio::test(flavor = \"multi_thread\")]\nasync fn t() {\n    assert!(true);\n}\n"
        self.assertIn('t: does not start through the helper with check("t")', problems(bad, passes_on_both=set()))


class DemandModeTests(unittest.TestCase):
    def test_the_helper_fails_every_test_in_demand_mode_on_a_host_that_does_not_enforce_the_runtime(self):
        helper = _read(HELPER_FILE)
        self.assertIn(f'pub const DEMAND_VAR: &str = "{DEMAND_VAR}";', helper)
        self.assertRegex(helper, r"std::env::var_os\(DEMAND_VAR\)")
        begin = re.search(r"pub fn begin\([^)]*\)[^{]*\{(.*?)\n    \}", helper, re.S)
        self.assertTrue(begin, "CodeCheck::begin not found")
        self.assertRegex(
            begin.group(1),
            r"if demand && host == Host::DoesNotEnforceRuntime \{\s*panic!\(\"\{\}\", demand_failure\(test\)\);",
        )

    def test_the_test_file_starts_every_test_with_the_demand_from_the_environment(self):
        src = _read(TEST_FILE)
        self.assertRegex(src, r"CodeCheck::begin\(test, host\(\), runtime_enforcement::demanded\(\)\)")

    def test_the_makefile_target_demands_an_enforcing_host_for_the_code_identity_tests(self):
        mk = _read(MAKEFILE)
        recipe = re.search(r"(?m)^test-code-identity:\n((?:\t.*\n)+)", mk)
        self.assertTrue(recipe, "no test-code-identity target")
        self.assertRegex(recipe.group(1), DEMAND_VAR + r"=1 cargo test [^\n]*--test peer_code_identity_macos")
        self.assertIn("--lib ipc::peer_verify", recipe.group(1))

    def test_the_helpers_unit_tests_are_portable(self):
        # They prove the rule without a Mac, so they must run on the Linux jobs too.
        src = _read(HELPER_UNIT_TESTS)
        self.assertIn('#[path = "support/runtime_enforcement.rs"]', src)
        self.assertNotRegex(src, r"#!\[cfg\(target_os")


if __name__ == "__main__":
    unittest.main()
