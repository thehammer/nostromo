"""Source policy for T3: the iOS app and its notification extension reach the Mac over pinned `wss://`.

Six properties, each checkable as text (TL3-2, TL3-6):

1. App Transport Security. `iOS/Nostromo/Info.plist` and `iOS/NostromoNotificationService/Info.plist`
   hold no `NSAllowsArbitraryLoads*` key and no `NSExceptionDomains` anywhere; the app's
   `NSAppTransportSecurity` is exactly `{NSAllowsLocalNetworking: true}`, and so is the extension's when
   it has one. Trust comes from the pin, never from an ATS hole.
2. No plaintext URL is spelled out. No `"ws://` string literal and no `scheme = "ws"` (or `scheme: "ws"`)
   in the app's, the extension's or Kit's Swift sources, except `Transport/WebSocketChannel.swift`, the
   one place that decides scheme and pin together. (`Transport/NetworkClient.swift`, the legacy TCP
   client, holds no such literal today, so it needs no allow-list entry.)
3. `WebSocketChannel(` is constructed only in `Transport/WebSocketChannel.swift` (its factory),
   `Transport/WebSocketPushDetailTransport.swift` and `Transport/DeviceUnpairer.swift`, and every
   construction passes `pin:` and never a literal `pin: nil` (no hard-wired plaintext channel).
4. The extension never touches a rotation's previous token: `previousToken` is not named in the
   extension's sources, Kit's `Push/**`, `Transport/WebSocketPushDetailTransport.swift` or
   `Transport/DeviceUnpairer.swift`. The extension builds its `NotificationEnricher` with `credential:`
   (the Keychain item, read fresh) and never calls `.save(` / `.clear(`.
5. Every `PairingClient(` in the app passes `pin:` (new pairings are TLS only).
6. The typed or scanned code never goes out as `ClientPair` / `ClientPairCheck` from the secure path:
   `Transport/DeviceSecurer.swift` names neither (nor `PairingClient`, nor the `"pair"` / `"pair_check"`
   wire types). `device_rotate_token` / `ClientDeviceRotateToken` appear only in `Wire/ClientMsg.swift`
   and `Transport/DeviceSecurer.swift` across the app, extension and Kit sources, and
   `"device_rotate_token"` is in none of `OutboundPolicy`'s sets in `Transport/WebSocketClient.swift`.

Swift scans run on comment-stripped source (a doc comment may say "never `ws://`"). The stripper keeps
string literals whole, so a `//` inside `"ws://..."` is not a comment. Its limit: a string scan ends at
the first unescaped `"` or newline, so a quote nested inside an interpolation (`"\\(f("x"))"`) can
mis-split that one line; no file these rules target does that today.

Each check is a plain function over text returning violations (empty == pass), with a companion
"bites" test on synthetic input proving it can fail. This suite must never report a skip.

Run with:
    python3 -I -m unittest discover -s tests/ios_policy -v
"""

import ast
import os
import plistlib
import re
import unittest

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
APP_DIR = os.path.join(REPO_ROOT, "iOS", "Nostromo")
EXT_DIR = os.path.join(REPO_ROOT, "iOS", "NostromoNotificationService")
APP_PLIST = os.path.join(APP_DIR, "Info.plist")
EXT_PLIST = os.path.join(EXT_DIR, "Info.plist")
EXT_SOURCE = os.path.join(EXT_DIR, "NotificationService.swift")
KIT_SOURCES = os.path.join(REPO_ROOT, "Shared", "NostromoKit", "Sources")
KIT = os.path.join(KIT_SOURCES, "NostromoKit")
KIT_PUSH_DIR = os.path.join(KIT, "Push")
CHANNEL = "Transport/WebSocketChannel.swift"
DETAIL_TRANSPORT = "Transport/WebSocketPushDetailTransport.swift"
UNPAIRER = "Transport/DeviceUnpairer.swift"
SECURER = "Transport/DeviceSecurer.swift"
CLIENT_MSG = "Wire/ClientMsg.swift"
WS_CLIENT = "Transport/WebSocketClient.swift"

# Rule 2: the only file that may spell `ws`. NetworkClient.swift (TCP, out of scope) is not listed
# because it holds no such literal; add it here with a reason only if that ever changes.
PLAINTEXT_ALLOWED = {CHANNEL}
# Rule 3: the only files that open a channel.
CHANNEL_BUILDERS = {CHANNEL, DETAIL_TRANSPORT, UNPAIRER}
# Rule 6: the only files that name the rotate verb.
ROTATE_ALLOWED = {CLIENT_MSG, SECURER}

ATS_ONLY = {"NSAllowsLocalNetworking": True}
PLAINTEXT_RE = re.compile(r'"ws://|\bscheme\s*[:=]\s*"ws"')
PREVIOUS_TOKEN_RE = re.compile(r"\bpreviousToken\b")
CREDENTIAL_WRITE_RE = re.compile(r"\.(?:save|clear)\s*\(")
PAIR_VERB_RE = re.compile(r'\b(?:ClientPair|ClientPairCheck|PairingClient)\b|"pair"|"pair_check"')
ROTATE_RE = re.compile(r'\bdevice_rotate_token\b|\bClientDeviceRotateToken\b')


def _read(path):
    with open(path, "r", encoding="utf-8") as f:
        return f.read()


def _swift_files(root):
    out = []
    for dirpath, _dirs, names in os.walk(root):
        out.extend(os.path.join(dirpath, n) for n in names if n.endswith(".swift"))
    return sorted(out)


def _kit_rel(path):
    """`Transport/X.swift` for a Kit file, else the repo-relative path."""
    rel = os.path.relpath(path, KIT)
    if rel.startswith(".."):
        rel = os.path.relpath(path, REPO_ROOT)
    return rel.replace(os.sep, "/")


def _product_sources():
    """(rel, source) for every Swift file the app, the extension and Kit are built from (no tests)."""
    paths = _swift_files(APP_DIR) + _swift_files(EXT_DIR) + _swift_files(KIT_SOURCES)
    return [(_kit_rel(p), _read(p)) for p in paths]


def _strip_comments(source):
    """`source` without `//` and (nested) `/* */` comments, newlines kept (line numbers hold). String
    literals are kept whole, so `"ws://"` survives and its `//` is not a comment. (Copied from
    test_ios_push_enrichment_policy.py: each file here runs standalone under `discover -s`.)"""
    out = []
    i, n = 0, len(source)
    while i < n:
        if source.startswith('"""', i):
            end = source.find('"""', i + 3)
            end = n if end < 0 else end + 3
            out.append(source[i:end])
            i = end
        elif source[i] == '"':
            j = i + 1
            while j < n and source[j] not in '"\n':
                j += 2 if source[j] == "\\" else 1
            out.append(source[i:j + 1])
            i = j + 1
        elif source.startswith("//", i):
            end = source.find("\n", i)
            i = n if end < 0 else end
        elif source.startswith("/*", i):
            depth, j = 1, i + 2
            while j < n and depth:
                if source.startswith("/*", j):
                    depth, j = depth + 1, j + 2
                elif source.startswith("*/", j):
                    depth, j = depth - 1, j + 2
                else:
                    out.append("\n" if source[j] == "\n" else "")
                    j += 1
            i = j
        else:
            out.append(source[i])
            i += 1
    return "".join(out)


def _line(text, offset):
    return text.count("\n", 0, offset) + 1


def _calls(code, name):
    """(line, argument text) for every `name(...)` / `name.init(...)` call in comment-stripped `code`,
    the arguments taken up to the matching parenthesis (calls may span lines)."""
    out = []
    for m in re.finditer(r"(?<![\w.])" + re.escape(name) + r"(?:\.init)?\s*\(", code):
        depth, j = 1, m.end()
        while j < len(code) and depth:
            if code[j] == "(":
                depth += 1
            elif code[j] == ")":
                depth -= 1
            j += 1
        out.append((_line(code, m.start()), code[m.end():j - 1]))
    return out


def _matches(rel, source, pattern):
    code = _strip_comments(source)
    return [f"{rel}:{_line(code, m.start())}: {m.group(0)}" for m in pattern.finditer(code)]


# --------------------------------------------------------------------------
# Rule 1: App Transport Security
# --------------------------------------------------------------------------

def _keys(node, path=""):
    if isinstance(node, dict):
        for k, v in node.items():
            yield f"{path}/{k}", k
            yield from _keys(v, f"{path}/{k}")
    elif isinstance(node, list):
        for i, v in enumerate(node):
            yield from _keys(v, f"{path}[{i}]")


def ats_violations(name, data, require_ats):
    """`data` is a plist's bytes. No arbitrary-loads key or exception domain anywhere; the ATS dict is
    exactly local networking (required for the app, checked for the extension when present)."""
    plist = plistlib.loads(data)
    out = [f"{name}: {path}" for path, key in _keys(plist)
           if key.startswith("NSAllowsArbitraryLoads") or key == "NSExceptionDomains"]
    ats = plist.get("NSAppTransportSecurity")
    if ats is None:
        if require_ats:
            out.append(f"{name}: no NSAppTransportSecurity")
    elif ats != ATS_ONLY:
        out.append(f"{name}: NSAppTransportSecurity is {ats!r}, want exactly {ATS_ONLY!r}")
    return out


# --------------------------------------------------------------------------
# Rule 2: no plaintext URL outside WebSocketChannel.swift
# --------------------------------------------------------------------------

def plaintext_violations(files):
    out = []
    for rel, source in files:
        if rel not in PLAINTEXT_ALLOWED:
            out += _matches(rel, source, PLAINTEXT_RE)
    return out


# --------------------------------------------------------------------------
# Rule 3: who opens a WebSocketChannel, and always with a pin argument
# --------------------------------------------------------------------------

def channel_construction_violations(files):
    out = []
    for rel, source in files:
        for line, args in _calls(_strip_comments(source), "WebSocketChannel"):
            if rel not in CHANNEL_BUILDERS:
                out.append(f"{rel}:{line}: WebSocketChannel built outside {sorted(CHANNEL_BUILDERS)}")
            if not re.search(r"\bpin\s*:", args):
                out.append(f"{rel}:{line}: WebSocketChannel( without pin:")
            elif re.search(r"\bpin\s*:\s*nil\b", args):
                out.append(f"{rel}:{line}: WebSocketChannel( with a literal pin: nil")
    return out


# --------------------------------------------------------------------------
# Rule 4: the extension reads the current credential and never the previous token
# --------------------------------------------------------------------------

def previous_token_violations(files):
    out = []
    for rel, source in files:
        out += _matches(rel, source, PREVIOUS_TOKEN_RE)
    return out


def extension_credential_violations(source):
    """The extension builds its enricher from the Keychain credential and never writes a credential."""
    code = _strip_comments(source)
    calls = _calls(code, "NotificationEnricher")
    out = []
    if not calls:
        out.append("no NotificationEnricher( built")
    for line, args in calls:
        if not re.search(r"\bcredential\s*:", args):
            out.append(f"line {line}: NotificationEnricher( without credential:")
    out += [f"line {_line(code, m.start())}: {m.group(0)}" for m in CREDENTIAL_WRITE_RE.finditer(code)]
    return out


# --------------------------------------------------------------------------
# Rule 5: pairing is TLS only
# --------------------------------------------------------------------------

def pairing_client_violations(files):
    out = []
    for rel, source in files:
        for line, args in _calls(_strip_comments(source), "PairingClient"):
            if not re.search(r"\bpin\s*:", args) or re.search(r"\bpin\s*:\s*nil\b", args):
                out.append(f"{rel}:{line}: PairingClient( without a pin")
    return out


# --------------------------------------------------------------------------
# Rule 6: the code goes out only as device_rotate_token, only from DeviceSecurer
# --------------------------------------------------------------------------

def securer_pair_verb_violations(source):
    return _matches(SECURER, source, PAIR_VERB_RE)


def rotate_verb_location_violations(files):
    out = []
    for rel, source in files:
        if rel not in ROTATE_ALLOWED:
            out += _matches(rel, source, ROTATE_RE)
    return out


def outbound_policy_violations(source):
    """`"device_rotate_token"` is in none of `OutboundPolicy`'s string sets."""
    code = _strip_comments(source)
    m = re.search(r"\benum OutboundPolicy\b[^{]*\{", code)
    if not m:
        return ["no `enum OutboundPolicy` found"]
    depth, j = 1, m.end()
    while j < len(code) and depth:
        depth += {"{": 1, "}": -1}.get(code[j], 0)
        j += 1
    body = code[m.end():j]
    sets = re.findall(r"Set<String>\s*=\s*\[(.*?)\]", body, re.S)
    if not sets:
        return ["OutboundPolicy has no Set<String> literal (the scan is not reading the right file)"]
    return [f"OutboundPolicy set {i} allows device_rotate_token"
            for i, s in enumerate(sets) if '"device_rotate_token"' in s]


# --------------------------------------------------------------------------
# Tests over the real tree
# --------------------------------------------------------------------------

class TlsPolicyTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.files = _product_sources()
        cls.by_rel = dict(cls.files)

    def _subset(self, rels=(), dirs=()):
        picked = [(r, s) for r, s in self.files
                  if r in rels or any(r.startswith(d) for d in dirs)]
        self.assertTrue(picked, "the scan found none of the files it targets")
        return picked

    def test_scan_reads_the_app_extension_and_kit(self):
        for rel in (CHANNEL, SECURER, CLIENT_MSG, WS_CLIENT, "iOS/Nostromo/AppSession.swift",
                    "iOS/NostromoNotificationService/NotificationService.swift"):
            self.assertIn(rel, self.by_rel)
        self.assertFalse(any("/Tests/" in r or "NostromoTests" in r for r in self.by_rel))

    def test_app_plist_allows_only_local_networking(self):
        with open(APP_PLIST, "rb") as f:
            self.assertEqual(ats_violations("iOS/Nostromo/Info.plist", f.read(), require_ats=True), [])

    def test_extension_plist_allows_only_local_networking(self):
        with open(EXT_PLIST, "rb") as f:
            self.assertEqual(ats_violations("NostromoNotificationService/Info.plist", f.read(),
                                            require_ats=False), [])

    def test_no_plaintext_websocket_url_outside_the_channel(self):
        self.assertEqual(plaintext_violations(self.files), [])

    def test_channels_are_opened_only_by_the_kit_transports_and_always_with_a_pin(self):
        seen = {r for r, s in self.files if _calls(_strip_comments(s), "WebSocketChannel")}
        self.assertTrue(seen, "found no WebSocketChannel( construction: the scan is blind")
        self.assertEqual(channel_construction_violations(self.files), [])

    def test_extension_paths_never_name_the_previous_token(self):
        files = self._subset(rels={DETAIL_TRANSPORT, UNPAIRER},
                             dirs=("iOS/NostromoNotificationService/", "Push/"))
        self.assertEqual(previous_token_violations(files), [])

    def test_extension_reads_the_keychain_credential_and_never_writes_it(self):
        self.assertEqual(extension_credential_violations(_read(EXT_SOURCE)), [])

    def test_extension_sources_never_write_a_credential(self):
        for rel, source in self._subset(dirs=("iOS/NostromoNotificationService/",)):
            self.assertEqual(_matches(rel, source, CREDENTIAL_WRITE_RE), [])

    def test_every_app_pairing_client_is_pinned(self):
        files = self._subset(dirs=("iOS/Nostromo/",))
        self.assertTrue(any(_calls(_strip_comments(s), "PairingClient") for _, s in files),
                        "found no PairingClient( in the app: the scan is blind")
        self.assertEqual(pairing_client_violations(files), [])

    def test_device_securer_never_sends_pair_or_pair_check(self):
        self.assertEqual(securer_pair_verb_violations(self.by_rel[SECURER]), [])

    def test_rotate_verb_is_named_only_by_the_wire_and_the_securer(self):
        for rel in ROTATE_ALLOWED:
            self.assertTrue(ROTATE_RE.search(_strip_comments(self.by_rel[rel])), f"{rel} no longer names it")
        self.assertEqual(rotate_verb_location_violations(self.files), [])

    def test_rotate_verb_is_not_in_the_websocket_outbound_allow_list(self):
        self.assertEqual(outbound_policy_violations(self.by_rel[WS_CLIENT]), [])


# --------------------------------------------------------------------------
# Bites: each check fails on synthetic bad input
# --------------------------------------------------------------------------

def _plist(d):
    return plistlib.dumps(d)


class BitesTests(unittest.TestCase):
    def test_ats_passes_on_local_networking_only(self):
        self.assertEqual(ats_violations("p", _plist({"NSAppTransportSecurity": ATS_ONLY}), True), [])
        self.assertEqual(ats_violations("p", _plist({"NSExtension": {}}), False), [])

    def test_ats_bites_on_arbitrary_loads(self):
        for key in ("NSAllowsArbitraryLoads", "NSAllowsArbitraryLoadsInWebContent",
                    "NSAllowsArbitraryLoadsForMedia"):
            ats = dict(ATS_ONLY, **{key: True})
            self.assertTrue(ats_violations("p", _plist({"NSAppTransportSecurity": ats}), True), key)

    def test_ats_bites_on_exception_domains_anywhere(self):
        nested = {"NSAppTransportSecurity": ATS_ONLY, "Other": {"NSExceptionDomains": {"local": {}}}}
        self.assertTrue(ats_violations("p", _plist(nested), True))

    def test_ats_bites_on_missing_or_extra_or_false_local_networking(self):
        self.assertTrue(ats_violations("p", _plist({}), True))
        self.assertTrue(ats_violations("p", _plist({"NSAppTransportSecurity": {"NSAllowsLocalNetworking": False}}), False))
        extra = dict(ATS_ONLY, NSRequiresCertificateTransparency=False)
        self.assertTrue(ats_violations("p", _plist({"NSAppTransportSecurity": extra}), False))

    def test_plaintext_bites_on_ws_literal_and_scheme(self):
        self.assertTrue(plaintext_violations([("A.swift", 'let u = URL(string: "ws://\\(host):7777/")')]))
        self.assertTrue(plaintext_violations([("A.swift", 'components.scheme = "ws"')]))
        self.assertTrue(plaintext_violations([("A.swift", 'make(scheme: "ws", host: h)')]))

    def test_plaintext_ignores_comments_and_the_channel_file(self):
        self.assertEqual(plaintext_violations([("A.swift", '/// never "ws://" here\n// scheme = "ws"\nlet a = 1')]), [])
        self.assertEqual(plaintext_violations([(CHANNEL, 'let scheme = secure ? "wss" : "ws"\nx.scheme = "ws"')]), [])
        self.assertEqual(plaintext_violations([("A.swift", 'let u = "wss://host/" // a ws:// note')]), [])

    def test_plaintext_sees_a_literal_after_code_on_the_same_line(self):
        self.assertTrue(plaintext_violations([("A.swift", 'let a = 1; let u = "ws://h/" // trailing')]))

    def test_channel_construction_passes_on_a_pinned_multiline_call(self):
        src = "let c = try WebSocketChannel(host: h, port: p, bearer: t,\n    pin: credential.serverPin)\n"
        self.assertEqual(channel_construction_violations([(UNPAIRER, src)]), [])

    def test_channel_construction_bites_outside_the_builders(self):
        src = "let c = try WebSocketChannel(host: h, port: p, bearer: t, pin: pin)"
        self.assertTrue(channel_construction_violations([("Transport/WebSocketClient.swift", src)]))
        self.assertTrue(channel_construction_violations([("iOS/Nostromo/AppSession.swift", src)]))

    def test_channel_construction_bites_without_a_pin_or_with_nil(self):
        self.assertTrue(channel_construction_violations([(UNPAIRER, "WebSocketChannel(host: h, port: p, bearer: t)")]))
        self.assertTrue(channel_construction_violations([(UNPAIRER, "WebSocketChannel(host: h, port: p, bearer: t, pin: nil)")]))
        self.assertTrue(channel_construction_violations([(UNPAIRER, "WebSocketChannel.init(host: h, port: p, bearer: t)")]))

    def test_previous_token_bites_in_code_not_comments(self):
        self.assertTrue(previous_token_violations([("Push/X.swift", "let t = credential.previousToken ?? x")]))
        self.assertEqual(previous_token_violations([("Push/X.swift", "// never previousToken\nlet a = 1")]), [])

    def test_extension_credential_passes_on_the_keychain_reader(self):
        src = "NotificationEnricher(state: s,\n  credential: { KeychainDeviceCredentialStore().load() })"
        self.assertEqual(extension_credential_violations(src), [])

    def test_extension_credential_bites_without_credential_or_with_a_write(self):
        self.assertTrue(extension_credential_violations("NotificationEnricher(state: s, token: { t })"))
        self.assertTrue(extension_credential_violations("let x = 1"))
        good = "NotificationEnricher(state: s, credential: { store.load() })\n"
        self.assertTrue(extension_credential_violations(good + "try? store.save(c)"))
        self.assertTrue(extension_credential_violations(good + "store.clear()"))

    def test_pairing_client_bites_without_a_pin(self):
        self.assertEqual(pairing_client_violations([("A.swift", "PairingClient(host: a, port: p, pin: pin)")]), [])
        self.assertTrue(pairing_client_violations([("A.swift", "PairingClient(host: a, port: p)")]))
        self.assertTrue(pairing_client_violations([("A.swift", "PairingClient(host: a, port: p, pin: nil)")]))

    def test_securer_bites_on_pair_verbs(self):
        self.assertEqual(securer_pair_verb_violations("let r = ClientDeviceRotateToken(code: c)"), [])
        for bad in ("ClientPair(code: c)", "ClientPairCheck(code: c)", "PairingClient(host: h, port: p, pin: x)",
                    'let type_ = "pair_check"', 'let type_ = "pair"'):
            self.assertTrue(securer_pair_verb_violations(bad), bad)

    def test_rotate_location_bites_outside_the_wire_and_securer(self):
        self.assertEqual(rotate_verb_location_violations([(SECURER, "ClientDeviceRotateToken(code: c)")]), [])
        self.assertEqual(rotate_verb_location_violations([("Wire/ServerMsg.swift", "/// answers `device_rotate_token`\n")]), [])
        self.assertTrue(rotate_verb_location_violations([("Pairing/PairingFlowModel.swift", "send(ClientDeviceRotateToken(code: c))")]))
        self.assertTrue(rotate_verb_location_violations([("iOS/Nostromo/AppSession.swift", 'let t = "device_rotate_token"')]))

    def test_outbound_policy_bites_when_the_rotate_verb_is_allowed(self):
        good = 'public enum OutboundPolicy {\n  public static let allowedTypes: Set<String> = [\n    "hello",\n  ]\n}\n'
        self.assertEqual(outbound_policy_violations(good), [])
        self.assertTrue(outbound_policy_violations(good.replace('"hello",', '"hello",\n    "device_rotate_token",')))
        self.assertTrue(outbound_policy_violations("enum Other {}"))


class SuiteNeverSkipsTests(unittest.TestCase):
    def test_this_module_defines_no_skip_decorator_or_skiptest_call(self):
        tree = ast.parse(_read(__file__))
        for node in ast.walk(tree):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                for dec in node.decorator_list:
                    self.assertNotIn("skip", ast.dump(dec).lower(), node.name)
            if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute):
                self.assertNotEqual(node.func.attr, "skipTest")


if __name__ == "__main__":
    unittest.main()
