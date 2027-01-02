"""Backplane policy for the iOS client (W11): two source scans.

W11-16 (Ada D7, operator Q7). The phone shows nothing from the message queue, so no code the iOS
target uses may send `session_queue_watch`, `session_queue_take_back` or `session_queue_remove`.
The one allowed mention is `OutboundPolicy.refusedTypes` in Kit's WebSocketClient.swift, which is
the list of verbs the transport REFUSES to send. Scanned: `iOS/Nostromo/**` and
`Shared/NostromoKit/Sources/**`.

W11-21 (operator Q2, PRD AC56 and "Final v1 copy"). In v1 mail, calendar and todos stay on the Mac
with no way to turn sharing on, and the only sentence in the app about them is
"Mail, calendar and todos stay on your Mac in this version." (Fred tab, Teri tab, device Settings).
So no string literal under `iOS/Nostromo/**` may mention mail, calendar or todos, and the one
sentence lives in Kit's `PairingCopy.notShared` exactly as written.

W11 slice 2 (hosts on the phone) adds one more: the code that shows a satellite's focuses, Perri
rows and held decisions (the new Kit files, the scope picker, the merged queue list, the focus
list, and the hosted parts of the Perri tab and of the store's hosted-frame handler) names no
answering or mutating call and no `.send(`: the phone answers nothing for another Mac (B10).

W11 fix round 1 adds five more source checks (each with a "bites" test):
  - the client's `allowedTypes` equals the daemon's `NETWORK_ALLOWED` (`src/ipc/peer.rs`), and its
    separate `pairedDeviceTypes` is exactly the five push verbs (W13's `register_push`,
    `set_push_prefs`, `push_sent_log`, `push_waiting` and W16's `push_detail`) plus `described_interface_drawn`,
    `client_diagnostics_report` and `changes_watch`, none of them in `NETWORK_ALLOWED`, and
    `operator_presence` in neither list;
  - `Info.plist` allows local networking for App Transport Security and never arbitrary loads;
  - the pairing start screen reaches the legacy local-network transport;
  - the controls that change state on the Mac sit behind `canMutate`;
  - the confirmation screen shows the address, port and code.

Act tier slice 4 adds three more checks on the transport's outbound policy (each with "bites" tests):
  - `OutboundPolicy.actDeviceTypes` equals the daemon's `ACT_DEVICE_VERBS` plus
    `ACT_DEVICE_VERBS_AHEAD_OF_THE_PHONE` (both in `src/ipc/peer.rs`, in its tests module) in wire
    form: the signed Act verbs, including `device_act_pair_watch` (the daemon took it before the phone
    sent it, so it sat on the ahead list until the watch job);
  - `actDeviceTypes` shares nothing with `allowedTypes`, `pairedDeviceTypes` or `NETWORK_ALLOWED`;
  - `OutboundPolicy.allows(type:)` admits `allowedTypes`, `pairedDeviceTypes` and `actDeviceTypes`
    and nothing else.

Each check is a plain function over `(path, source)` pairs returning violations (empty == pass),
with a companion "bites" test on synthetic input. This suite must never report a skip.

Run with:
    python3 -I -m unittest discover -s tests/ios_policy -v
"""

import ast
import os
import plistlib
import re
import unittest

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
IOS_DIR = os.path.join(REPO_ROOT, "iOS", "Nostromo")
KIT_DIR = os.path.join(REPO_ROOT, "Shared", "NostromoKit", "Sources")
PAIRING_COPY = os.path.join(KIT_DIR, "NostromoKit", "Pairing", "PairingCopy.swift")
PEER_RS = os.path.join(REPO_ROOT, "src", "ipc", "peer.rs")
INFO_PLIST = os.path.join(IOS_DIR, "Info.plist")

QUEUE_VERBS = re.compile(r"session_queue_(?:watch|take_back|remove)|SessionQueue(?:Watch|TakeBack|Remove)")
QUEUE_ALLOWED_FILE = "WebSocketClient.swift"
WS_CLIENT = os.path.join(KIT_DIR, "NostromoKit", "Transport", QUEUE_ALLOWED_FILE)

NOT_SHARED = "Mail, calendar and todos stay on your Mac in this version."
TOPIC_WORDS = re.compile(r"\b(?:e-?mails?|mailbox(?:es)?|inbox(?:es)?|calendars?|todos?|to-dos?)\b", re.IGNORECASE)
STRING_LITERAL = re.compile(r'"((?:[^"\\\n]|\\.)*)"')


def _read(path):
    with open(path, "r", encoding="utf-8") as f:
        return f.read()


def _swift_files(root):
    out = []
    for dirpath, _dirs, names in os.walk(root):
        out.extend(os.path.join(dirpath, n) for n in names if n.endswith(".swift"))
    return sorted(out)


def _strip_line_comments(source):
    return "\n".join(re.sub(r"//.*$", "", line) for line in source.splitlines())


def queue_verb_violations(files):
    """A queue verb named anywhere but the transport's refusal list."""
    violations = []
    for path, source in files:
        if os.path.basename(path) == QUEUE_ALLOWED_FILE:
            continue
        for m in QUEUE_VERBS.finditer(_strip_line_comments(source)):
            violations.append((path, m.group(0)))
    return violations


def topic_string_violations(files):
    """A string literal that mentions mail, calendar or todos."""
    violations = []
    for path, source in files:
        for m in STRING_LITERAL.finditer(_strip_line_comments(source)):
            if TOPIC_WORDS.search(m.group(1)):
                violations.append((path, m.group(1)))
    return violations


RUST_ALLOWED_RE = re.compile(r"const NETWORK_ALLOWED: &\[&str\] = &\[(.*?)\];", re.S)
SWIFT_ALLOWED_RE = re.compile(r"static let allowedTypes: Set<String> = \[(.*?)\]", re.S)


def rust_network_allowed(source):
    """The wire `type` values of the daemon's `NETWORK_ALLOWED` (Rust variant names -> snake_case)."""
    m = RUST_ALLOWED_RE.search(source)
    if not m:
        return set()
    names = re.findall(r'"([A-Za-z0-9]+)"', m.group(1))
    return {re.sub(r"(?<!^)(?=[A-Z])", "_", n).lower() for n in names}


def swift_allowed_types(source):
    """The strings in `OutboundPolicy.allowedTypes` (comments ignored)."""
    m = SWIFT_ALLOWED_RE.search(_strip_line_comments(source))
    if not m:
        return set()
    return set(re.findall(r'"([a-z0-9_]+)"', m.group(1)))


def allow_list_violations(rust_source, swift_source):
    rust, swift = rust_network_allowed(rust_source), swift_allowed_types(swift_source)
    if not rust:
        return ["NETWORK_ALLOWED was not found in src/ipc/peer.rs"]
    if not swift:
        return ["OutboundPolicy.allowedTypes was not found in WebSocketClient.swift"]
    out = ["daemon allows %r, the phone does not list it" % t for t in sorted(rust - swift)]
    out += ["the phone lists %r, the daemon's NETWORK_ALLOWED does not" % t for t in sorted(swift - rust)]
    return out


PUSH_VERBS = {"register_push", "set_push_prefs", "push_sent_log", "push_waiting", "push_detail"}
# A paired device's report of the described interface it drew (a2ui slice 1): not a network verb either.
DRAWN_VERB = "described_interface_drawn"
# A paired device's numbers-only performance snapshot (client diagnostics): not a network verb either.
DIAG_VERB = "client_diagnostics_report"
# A paired iPhone or iPad saying it is looking at Changes: starts a check, acts on no PR, not a network verb.
CHANGES_VERB = "changes_watch"
PAIRED_VERBS = PUSH_VERBS | {DRAWN_VERB, DIAG_VERB, CHANGES_VERB}
SWIFT_PAIRED_RE = re.compile(r"static let pairedDeviceTypes: Set<String> = \[(.*?)\]", re.S)


def swift_paired_device_types(source):
    """The strings in `OutboundPolicy.pairedDeviceTypes` (comments ignored)."""
    m = SWIFT_PAIRED_RE.search(_strip_line_comments(source))
    if not m:
        return set()
    return set(re.findall(r'"([a-z0-9_]+)"', m.group(1)))


def paired_device_violations(rust_source, swift_source):
    """`pairedDeviceTypes` is exactly the five push verbs plus `described_interface_drawn`, `client_diagnostics_report` and `changes_watch`, outside NETWORK_ALLOWED and `allowedTypes`;
    `operator_presence` (the Mac app's verb) is on neither list."""
    paired = swift_paired_device_types(swift_source)
    allowed = swift_allowed_types(swift_source)
    network = rust_network_allowed(rust_source)
    if not paired:
        return ["OutboundPolicy.pairedDeviceTypes was not found in WebSocketClient.swift"]
    out = ["pairedDeviceTypes lists %r, which is not a paired-device verb" % t for t in sorted(paired - PAIRED_VERBS)]
    out += ["pairedDeviceTypes does not list the paired-device verb %r" % t for t in sorted(PAIRED_VERBS - paired)]
    out += ["%r is in the daemon's NETWORK_ALLOWED; the paired-device verbs are not network verbs" % t
            for t in sorted(PAIRED_VERBS & network)]
    out += ["%r is in allowedTypes as well as pairedDeviceTypes" % t for t in sorted(PAIRED_VERBS & allowed)]
    for t in ("operator_presence",):
        if t in paired or t in allowed or t in network:
            out.append("%r must be on no list: only the Mac app sends it" % t)
    return out


# Act tier slice 4: the five signed Act verbs the phone may send, and nothing around them.
RUST_ACT_RE = re.compile(r"const ACT_DEVICE_VERBS: &\[&str\] = &\[(.*?)\];", re.S)
RUST_ACT_AHEAD_RE = re.compile(r"const ACT_DEVICE_VERBS_AHEAD_OF_THE_PHONE: &\[&str\] = &\[(.*?)\];", re.S)
RUST_ACT_UNSENT_RE = re.compile(r"const ACT_DEVICE_VERBS_NO_PHONE_SENDS_YET: &\[&str\] =\s*&\[(.*?)\];", re.S)
SWIFT_ACT_RE = re.compile(r"static let actDeviceTypes: Set<String> = \[(.*?)\]", re.S)
SWIFT_ALLOWS_RE = re.compile(r"static func allows\(type: String\) -> Bool \{(.*?)\}", re.S)
ALLOWS_SETS = {"allowedTypes", "pairedDeviceTypes", "actDeviceTypes"}


def _camel_to_snake(name):
    return re.sub(r"(?<!^)(?=[A-Z])", "_", name).lower()


def rust_act_device_verbs(source):
    """The wire `type` values of the daemon's `ACT_DEVICE_VERBS` (Rust variant names -> snake_case)."""
    m = RUST_ACT_RE.search(source)
    if not m:
        return set()
    return {_camel_to_snake(n) for n in re.findall(r'"([A-Za-z0-9]+)"', m.group(1))}


def swift_act_device_types(source):
    """The strings in `OutboundPolicy.actDeviceTypes` (comments ignored)."""
    m = SWIFT_ACT_RE.search(_strip_line_comments(source))
    if not m:
        return set()
    return set(re.findall(r'"([a-z0-9_]+)"', m.group(1)))


def rust_act_ahead_verbs(source):
    """The wire `type` values of `ACT_DEVICE_VERBS_AHEAD_OF_THE_PHONE`: verbs the daemon takes that the
    phone may already send (or is about to). Empty when the list is absent."""
    m = RUST_ACT_AHEAD_RE.search(source)
    if not m:
        return set()
    return {_camel_to_snake(n) for n in re.findall(r'"([A-Za-z0-9]+)"', m.group(1))}


def rust_act_unsent_verbs(source):
    """The wire `type` values of `ACT_DEVICE_VERBS_NO_PHONE_SENDS_YET`: verbs the daemon takes that the
    phone must not list until its own job adds them. Empty when the list is absent."""
    m = RUST_ACT_UNSENT_RE.search(source)
    if not m:
        return set()
    return {_camel_to_snake(n) for n in re.findall(r'"([A-Za-z0-9]+)"', m.group(1))}


def act_list_violations(rust_source, swift_source):
    """`actDeviceTypes` equals the daemon's `ACT_DEVICE_VERBS` plus `ACT_DEVICE_VERBS_AHEAD_OF_THE_PHONE`."""
    rust = rust_act_device_verbs(rust_source) | rust_act_ahead_verbs(rust_source)
    swift = swift_act_device_types(swift_source)
    if not rust:
        return ["ACT_DEVICE_VERBS was not found in src/ipc/peer.rs"]
    if not swift:
        return ["OutboundPolicy.actDeviceTypes was not found in WebSocketClient.swift"]
    out = ["daemon's ACT_DEVICE_VERBS has %r, the phone does not list it" % t for t in sorted(rust - swift)]
    out += ["the phone lists %r in actDeviceTypes, neither of the daemon's ACT_DEVICE_VERBS lists has it" % t
            for t in sorted(swift - rust)]
    return out


def act_disjoint_violations(rust_source, swift_source):
    """No Act verb is also an `allowedTypes`, `pairedDeviceTypes` or `NETWORK_ALLOWED` verb."""
    act = swift_act_device_types(swift_source)
    if not act:
        return ["OutboundPolicy.actDeviceTypes was not found in WebSocketClient.swift"]
    others = (("allowedTypes", swift_allowed_types(swift_source)),
              ("pairedDeviceTypes", swift_paired_device_types(swift_source)),
              ("the daemon's NETWORK_ALLOWED", rust_network_allowed(rust_source)))
    return ["%r is in actDeviceTypes and in %s" % (t, label)
            for label, other in others for t in sorted(act & other)]


def allows_violations(swift_source):
    """`OutboundPolicy.allows(type:)` is the union of the three sets and nothing else: it names
    exactly `allowedTypes`, `pairedDeviceTypes` and `actDeviceTypes`, each as `<set>.contains(type)`,
    joined only by `||`."""
    m = SWIFT_ALLOWS_RE.search(_strip_line_comments(swift_source))
    if not m:
        return ["OutboundPolicy.allows(type:) was not found in WebSocketClient.swift"]
    body = m.group(1)
    named = set(re.findall(r"\b(\w+)\.contains\(\s*type\s*\)", body))
    out = ["allows(type:) does not consult %s" % t for t in sorted(ALLOWS_SETS - named)]
    out += ["allows(type:) also consults %s" % t for t in sorted(named - ALLOWS_SETS)]
    rest = re.sub(r"\b\w+\.contains\(\s*type\s*\)", "", body)
    rest = re.sub(r"\breturn\b|\|\||\s", "", rest)
    if rest:
        out.append("allows(type:) has more than a union of the sets: %r" % rest)
    return out


def ats_violations(plist_bytes):
    """App Transport Security: local networking on, arbitrary loads never on."""
    info = plistlib.loads(plist_bytes)
    ats = info.get("NSAppTransportSecurity")
    if not isinstance(ats, dict):
        return ["Info.plist has no NSAppTransportSecurity dictionary"]
    out = []
    if ats.get("NSAllowsLocalNetworking") is not True:
        out.append("NSAllowsLocalNetworking is not true: iOS 17 blocks plain ws:// to IP literals")
    for key in ("NSAllowsArbitraryLoads", "NSAllowsArbitraryLoadsInWebContent", "NSAllowsArbitraryLoadsForMedia"):
        if ats.get(key):
            out.append("%s must stay absent or false (least privilege)" % key)
    if "NSExceptionDomains" in ats:
        out.append("NSExceptionDomains is not allowed without a documented, narrowly scoped reason")
    return out


def legacy_path_violations(start_view, flow_view):
    """The pairing start screen must offer the legacy transport and the flow must switch to it."""
    out = []
    if "Use local network (legacy)" not in start_view:
        out.append("PairWithNostromoView has no 'Use local network (legacy)' control")
    if "onUseLegacy" not in start_view:
        out.append("PairWithNostromoView does not call onUseLegacy")
    if not re.search(r"setTransport\(\s*\.legacyTCP\s*\)", flow_view):
        out.append("PairingFlowView does not switch the transport to .legacyTCP")
    return out


def gating_violations(files):
    """Every control that changes state on the Mac must sit behind `canMutate`.

    Checked per site: PerriView's Approve swipe action and rows, and the decision sheet's read-only
    flag. `files` maps a path suffix to its source. The focus screen (`TranscriptView.swift`,
    `DynamicFocusView.swift`, `Panes/`) no longer has any such control: `test_ios_paired_chat_policy.py`
    pins that it has none (one-focus-screen decision 14), so it is not listed here."""
    out = []
    for path, source in files.items():
        code = _strip_line_comments(source)
        if path.endswith("PerriView.swift"):
            for m in re.finditer(r"\.swipeActions\([^)]*\) \{(.*?)\n\s*\}\n", code, re.S):
                if "Approve" in m.group(1) and "if store.canMutate" not in m.group(1):
                    out.append("%s: an Approve swipe action is not behind `if store.canMutate`" % path)
            if path.endswith("PerriView.swift"):
                # The Perri tab draws its own row (the Kit's chip words); loading a PR by tap is the old
                # Load PR action, and stays behind `canMutate` like the Approve swipe.
                if "let canLoad = row.isPrimary && store.canMutate" not in code:
                    out.append("%s: a row's tap-to-load is not limited to store.canMutate" % path)
                if not re.search(r"onTapGesture \{ if canLoad \{ store\.perriLoadPr\(", code):
                    out.append("%s: perriLoadPr is not behind canLoad" % path)
            elif "actionsEnabled: store.canMutate" not in code:
                out.append("%s: PerriPRRow rows do not receive actionsEnabled: store.canMutate" % path)
        if path.endswith("NostromoApp.swift"):
            if not re.search(r"readOnlyDecisions: Bool \{ !store\.canMutate \}", code):
                out.append("%s: readOnlyDecisions is not derived from store.canMutate" % path)
    return out


def confirmation_violations(source):
    out = []
    for needle in ("confirmation.address", "confirmation.port", "confirmation.code"):
        if needle not in source:
            out.append("ConfirmPairingView does not show %s" % needle)
    return out


class QueueVerbPolicyTests(unittest.TestCase):
    def test_no_ios_or_kit_code_names_a_queue_verb_outside_the_refusal_list(self):
        files = [(p, _read(p)) for p in _swift_files(IOS_DIR) + _swift_files(KIT_DIR)]
        self.assertGreater(len(files), 10, "the scan must not pass over an empty tree")
        self.assertEqual(queue_verb_violations(files), [])

    def test_the_transport_refuses_all_three_queue_verbs(self):
        # The transport is an allow-list, so a verb is refused by not being on it.
        allowed = swift_allowed_types(_read(WS_CLIENT))
        self.assertGreater(len(allowed), 5, "the allow-list must have been found")
        for verb in ("session_queue_watch", "session_queue_take_back", "session_queue_remove"):
            self.assertNotIn(verb, allowed)

    def test_bites_on_a_sender(self):
        bad = [("iOS/Nostromo/X.swift", 'let type_ = "session_queue_watch"')]
        self.assertEqual(len(queue_verb_violations(bad)), 1)
        bad = [("Shared/NostromoKit/Sources/ClientMsg.swift", "struct ClientSessionQueueWatch: Encodable {}")]
        self.assertEqual(len(queue_verb_violations(bad)), 1)

    def test_a_comment_or_the_refusal_list_is_not_a_violation(self):
        self.assertEqual(queue_verb_violations([("X.swift", "// never send session_queue_watch")]), [])
        self.assertEqual(
            queue_verb_violations([("Transport/WebSocketClient.swift", '"session_queue_watch",')]), [])


class OutboundAllowListTests(unittest.TestCase):
    def test_the_phone_allow_list_equals_the_daemons_network_allowed(self):
        self.assertEqual(allow_list_violations(_read(PEER_RS), _read(WS_CLIENT)), [])

    def test_the_paired_device_set_is_exactly_the_push_verbs_and_the_three_device_reports(self):
        self.assertEqual(paired_device_violations(_read(PEER_RS), _read(WS_CLIENT)), [])
        self.assertEqual(swift_paired_device_types(_read(WS_CLIENT)), PAIRED_VERBS)

    def test_paired_device_bites_on_a_fifth_verb_a_missing_verb_and_presence(self):
        rust = 'const NETWORK_ALLOWED: &[&str] = &["Hello"];'

        def swift(paired, allowed='"hello"'):
            return ('static let allowedTypes: Set<String> = [%s]\n'
                    'static let pairedDeviceTypes: Set<String> = [%s]' % (allowed, paired))
        four = ('"register_push", "set_push_prefs", "push_sent_log", "push_waiting", "push_detail", '
                '"described_interface_drawn", "client_diagnostics_report", "changes_watch"')
        self.assertEqual(paired_device_violations(rust, swift(four)), [])
        # the drawn report is required, not optional
        self.assertEqual(len(paired_device_violations(rust, swift(
            '"register_push", "set_push_prefs", "push_sent_log", "push_waiting", "push_detail", '
            '"client_diagnostics_report", "changes_watch"'))), 1)
        self.assertEqual(len(paired_device_violations(rust, swift(four + ', "mother_action"'))), 1)
        self.assertEqual(len(paired_device_violations(rust, swift('"register_push", "set_push_prefs", "push_waiting", "push_detail", "described_interface_drawn", "client_diagnostics_report", "changes_watch"'))), 1)
        self.assertEqual(len(paired_device_violations(rust, swift(four + ', "operator_presence"'))), 2)
        self.assertEqual(len(paired_device_violations(rust, swift(four, '"hello", "push_waiting"'))), 1)
        self.assertEqual(len(paired_device_violations(
            'const NETWORK_ALLOWED: &[&str] = &["Hello", "PushWaiting"];', swift(four))), 1)
        self.assertEqual(len(paired_device_violations(rust, "// gone")), 1)

    def test_the_rust_list_is_found_and_converted_to_wire_names(self):
        rust = rust_network_allowed(_read(PEER_RS))
        self.assertIn("session_list", rust)
        self.assertIn("activity_snapshot_request", rust)
        self.assertNotIn("perri_action", rust)

    def test_no_denied_verb_is_on_the_phone_list(self):
        allowed = swift_allowed_types(_read(WS_CLIENT))
        for verb in ("perri_action", "session_send", "session_interrupt", "close_pane",
                     "session_model_set", "approval_answer", "decision_answer", "mother_action"):
            self.assertNotIn(verb, allowed)

    def test_bites_when_the_phone_lists_a_verb_the_daemon_refuses(self):
        rust = 'const NETWORK_ALLOWED: &[&str] = &[\n"Hello",\n"SessionList",\n];'
        swift = 'static let allowedTypes: Set<String> = [\n"hello",\n"session_list",\n"perri_action",\n]'
        self.assertEqual(len(allow_list_violations(rust, swift)), 1)

    def test_bites_when_the_daemon_allows_a_verb_the_phone_forgot(self):
        rust = 'const NETWORK_ALLOWED: &[&str] = &[\n"Hello",\n"SessionList",\n"PtyList",\n];'
        swift = 'static let allowedTypes: Set<String> = [\n"hello",\n"session_list",\n]'
        self.assertEqual(len(allow_list_violations(rust, swift)), 1)

    def test_bites_when_either_list_is_missing(self):
        self.assertTrue(allow_list_violations("", 'static let allowedTypes: Set<String> = ["hello"]'))
        self.assertTrue(allow_list_violations('const NETWORK_ALLOWED: &[&str] = &["Hello"];', "// gone"))

    def test_a_commented_out_verb_does_not_count(self):
        rust = 'const NETWORK_ALLOWED: &[&str] = &["Hello"];'
        swift = 'static let allowedTypes: Set<String> = [\n"hello",\n// "perri_action",\n]'
        self.assertEqual(allow_list_violations(rust, swift), [])


class ActDeviceVerbPolicyTests(unittest.TestCase):
    RUST = ('const NETWORK_ALLOWED: &[&str] = &["Hello", "SessionList"];\n'
            'const ACT_DEVICE_VERBS: &[&str] = &[\n"DeviceActAnswer",\n"DeviceActApprove",\n"DeviceActConfirm",\n"DeviceActSend",\n'
            '"DeviceActStatus",\n"DeviceActStop",\n];')
    FIVE = ('"device_act_confirm", "device_act_send", "device_act_answer", "device_act_approve", '
            '"device_act_stop", "device_act_status"')
    ALLOWS = ("static func allows(type: String) -> Bool {\n"
              "    allowedTypes.contains(type) || pairedDeviceTypes.contains(type) || actDeviceTypes.contains(type)\n}")

    def swift(self, act=None, allowed='"hello", "session_list"', paired='"register_push"', allows=None):
        return ('static let allowedTypes: Set<String> = [%s]\n'
                'static let pairedDeviceTypes: Set<String> = [%s]\n'
                'static let actDeviceTypes: Set<String> = [%s]\n%s'
                % (allowed, paired, self.FIVE if act is None else act, self.ALLOWS if allows is None else allows))

    def test_the_phone_act_set_equals_the_daemons_act_device_verbs(self):
        self.assertEqual(act_list_violations(_read(PEER_RS), _read(WS_CLIENT)), [])
        self.assertEqual(swift_act_device_types(_read(WS_CLIENT)),
                         {"device_act_confirm", "device_act_send", "device_act_answer",
                          "device_act_approve", "device_act_decide", "device_act_perri_decide",
                          "device_act_perri_queue", "device_act_perri_start", "device_act_stop",
                          "device_act_status", "device_act_pair_watch", "perri_review_read",
                          "device_act_perri_auto", "device_perri_auto_off",
                          "device_act_session_create", "new_session_options_get"})

    def test_the_rust_act_list_is_found_and_converted_to_wire_names(self):
        rust = rust_act_device_verbs(_read(PEER_RS))
        self.assertEqual(len(rust), 15, "the fifteen verbs must have been found")
        self.assertIn("device_act_send", rust)
        self.assertIn("device_act_status", rust)
        self.assertEqual(rust_act_ahead_verbs(_read(PEER_RS)), {"device_act_pair_watch"},
                         "the watch pairing verb is the one the daemon takes ahead of the phone")

    def test_act_list_accepts_matching_lists(self):
        self.assertEqual(act_list_violations(self.RUST, self.swift()), [])

    def test_act_list_bites_on_an_extra_verb_a_missing_verb_and_a_renamed_verb(self):
        self.assertEqual(len(act_list_violations(self.RUST, self.swift(act=self.FIVE + ', "device_act_resume"'))), 1)
        self.assertEqual(len(act_list_violations(self.RUST, self.swift(
            act='"device_act_confirm", "device_act_send", "device_act_answer", "device_act_approve", '
                '"device_act_stop"'))), 1)
        self.assertEqual(len(act_list_violations(self.RUST, self.swift(
            act=self.FIVE.replace("device_act_stop", "device_act_cancel")))), 2)

    def test_act_list_bites_when_the_rust_list_differs(self):
        rust = self.RUST.replace('"DeviceActStop",', '"DeviceActStop",\n"DeviceActResume",')
        self.assertEqual(len(act_list_violations(rust, self.swift())), 1)
        rust = self.RUST.replace('"DeviceActStatus",', "")
        self.assertEqual(len(act_list_violations(rust, self.swift())), 1)

    AHEAD = '\nconst ACT_DEVICE_VERBS_AHEAD_OF_THE_PHONE: &[&str] = &["DeviceActPairWatch"];'

    def test_a_phone_verb_on_the_daemons_ahead_list_is_accepted(self):
        swift = self.swift(act=self.FIVE + ', "device_act_pair_watch"')
        self.assertEqual(act_list_violations(self.RUST + self.AHEAD, swift), [])

    def test_a_phone_verb_on_neither_daemon_list_is_still_caught_with_an_ahead_list_present(self):
        swift = self.swift(act=self.FIVE + ', "device_act_pair_watch", "device_act_resume"')
        violations = act_list_violations(self.RUST + self.AHEAD, swift)
        self.assertEqual(len(violations), 1)
        self.assertIn("device_act_resume", violations[0])

    def test_the_ahead_list_is_read_from_its_own_const_not_the_main_one(self):
        self.assertEqual(rust_act_ahead_verbs(self.RUST + self.AHEAD), {"device_act_pair_watch"})
        self.assertEqual(rust_act_device_verbs(self.RUST + self.AHEAD), rust_act_device_verbs(self.RUST))
        self.assertEqual(rust_act_ahead_verbs(self.RUST), set())

    def test_every_verb_the_daemon_takes_from_a_device_is_one_the_phone_sends(self):
        unsent = rust_act_unsent_verbs(_read(PEER_RS))
        self.assertEqual(unsent, set())
        phone = swift_act_device_types(_read(WS_CLIENT))
        self.assertTrue(phone, "the phone's act set must have been found")
        self.assertEqual(unsent & phone, set(),
                         "the phone sends it now: move it to ACT_DEVICE_VERBS in src/ipc/peer.rs")

    def test_a_phone_verb_the_daemon_says_no_phone_sends_yet_is_still_a_violation(self):
        rust = self.RUST + '\nconst ACT_DEVICE_VERBS_NO_PHONE_SENDS_YET: &[&str] = &["DeviceActPerriStart"];'
        self.assertEqual(rust_act_unsent_verbs(rust), {"device_act_perri_start"})
        self.assertEqual(act_list_violations(rust, self.swift()), [])
        swift = self.swift(act=self.FIVE + ', "device_act_perri_start"')
        self.assertEqual(len(act_list_violations(rust, swift)), 1)

    def test_act_list_bites_when_either_list_is_missing(self):
        self.assertTrue(act_list_violations("", self.swift()))
        self.assertTrue(act_list_violations(self.RUST, "// gone"))

    def test_a_commented_out_act_verb_does_not_count(self):
        swift = self.swift(act=self.FIVE + ',\n// "device_act_resume",\n')
        self.assertEqual(act_list_violations(self.RUST, swift), [])

    def test_act_verbs_are_disjoint_from_the_other_lists_in_the_real_tree(self):
        self.assertEqual(act_disjoint_violations(_read(PEER_RS), _read(WS_CLIENT)), [])
        act = swift_act_device_types(_read(WS_CLIENT))
        self.assertFalse(act & swift_allowed_types(_read(WS_CLIENT)))
        self.assertFalse(act & swift_paired_device_types(_read(WS_CLIENT)))
        self.assertFalse(act & rust_network_allowed(_read(PEER_RS)))

    def test_disjoint_accepts_separate_lists(self):
        self.assertEqual(act_disjoint_violations(self.RUST, self.swift()), [])

    def test_disjoint_bites_on_an_overlap_with_each_list(self):
        self.assertEqual(len(act_disjoint_violations(
            self.RUST, self.swift(allowed='"hello", "device_act_send"'))), 1)
        self.assertEqual(len(act_disjoint_violations(
            self.RUST, self.swift(paired='"register_push", "device_act_stop"'))), 1)
        rust = self.RUST.replace('"SessionList"', '"SessionList", "DeviceActAnswer"')
        self.assertEqual(len(act_disjoint_violations(rust, self.swift())), 1)
        self.assertEqual(len(act_disjoint_violations(
            rust, self.swift(allowed='"hello", "device_act_answer"', paired='"device_act_answer"'))), 3)

    def test_disjoint_bites_when_the_act_list_is_missing(self):
        self.assertTrue(act_disjoint_violations(self.RUST, "// gone"))

    def test_allows_admits_exactly_the_three_sets_in_the_real_tree(self):
        self.assertEqual(allows_violations(_read(WS_CLIENT)), [])

    def test_allows_accepts_the_union(self):
        self.assertEqual(allows_violations(self.swift()), [])
        multi = ("static func allows(type: String) -> Bool {\n    // the three sets\n    return allowedTypes.contains(type)\n"
                 "        || pairedDeviceTypes.contains(type)\n        || actDeviceTypes.contains(type)\n}")
        self.assertEqual(allows_violations(self.swift(allows=multi)), [])

    def test_allows_bites_when_a_set_is_dropped(self):
        for dropped in ("allowedTypes", "pairedDeviceTypes", "actDeviceTypes"):
            terms = [t for t in ("allowedTypes", "pairedDeviceTypes", "actDeviceTypes") if t != dropped]
            body = "static func allows(type: String) -> Bool { %s }" % " || ".join(t + ".contains(type)" for t in terms)
            self.assertEqual(len(allows_violations(self.swift(allows=body))), 1, dropped)

    def test_allows_bites_on_a_fourth_set_a_wider_rule_or_a_narrower_one(self):
        wide = "static func allows(type: String) -> Bool { allowedTypes.contains(type) || pairedDeviceTypes.contains(type) || actDeviceTypes.contains(type) || otherTypes.contains(type) }"
        self.assertEqual(len(allows_violations(self.swift(allows=wide))), 1)
        anything = "static func allows(type: String) -> Bool { allowedTypes.contains(type) || pairedDeviceTypes.contains(type) || actDeviceTypes.contains(type) || true }"
        self.assertEqual(len(allows_violations(self.swift(allows=anything))), 1)
        narrow = "static func allows(type: String) -> Bool { allowedTypes.contains(type) || pairedDeviceTypes.contains(type) || actDeviceTypes.contains(type) && type != \"x\" }"
        self.assertEqual(len(allows_violations(self.swift(allows=narrow))), 1)
        negated = "static func allows(type: String) -> Bool { allowedTypes.contains(type) || pairedDeviceTypes.contains(type) || !actDeviceTypes.contains(type) }"
        self.assertEqual(len(allows_violations(self.swift(allows=negated))), 1)

    def test_allows_ignores_a_commented_out_term_and_reports_a_missing_function(self):
        commented = ("static func allows(type: String) -> Bool {\n"
                     "    allowedTypes.contains(type) || pairedDeviceTypes.contains(type) || actDeviceTypes.contains(type)\n"
                     "    // || otherTypes.contains(type)\n}")
        self.assertEqual(allows_violations(self.swift(allows=commented)), [])
        self.assertTrue(allows_violations("// gone"))


class AppTransportSecurityPolicyTests(unittest.TestCase):
    PLIST = (b'<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict>'
             b'<key>NSAppTransportSecurity</key><dict>%s</dict></dict></plist>')

    def test_the_real_info_plist_allows_local_networking_and_no_arbitrary_loads(self):
        with open(INFO_PLIST, "rb") as f:
            self.assertEqual(ats_violations(f.read()), [])

    def test_bites_when_local_networking_is_removed_or_false(self):
        self.assertTrue(ats_violations(self.PLIST % b""))
        self.assertTrue(ats_violations(self.PLIST % b"<key>NSAllowsLocalNetworking</key><false/>"))
        self.assertTrue(ats_violations(b'<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict/></plist>'))

    def test_bites_on_arbitrary_loads_even_with_local_networking(self):
        ok = b"<key>NSAllowsLocalNetworking</key><true/>"
        self.assertEqual(ats_violations(self.PLIST % ok), [])
        self.assertTrue(ats_violations(self.PLIST % (ok + b"<key>NSAllowsArbitraryLoads</key><true/>")))
        self.assertTrue(ats_violations(self.PLIST % (ok + b"<key>NSAllowsArbitraryLoadsInWebContent</key><true/>")))
        self.assertEqual(ats_violations(self.PLIST % (ok + b"<key>NSAllowsArbitraryLoads</key><false/>")), [])

    def test_bites_on_an_exception_domains_entry(self):
        ok = b"<key>NSAllowsLocalNetworking</key><true/>"
        self.assertTrue(ats_violations(self.PLIST % (ok + b"<key>NSExceptionDomains</key><dict/>")))

    def test_no_ats_build_setting_overrides_the_plist(self):
        # An INFOPLIST_KEY_ build setting would be merged into the built plist behind its back.
        with open(os.path.join(REPO_ROOT, "iOS", "Nostromo.xcodeproj", "project.pbxproj"), encoding="utf-8") as f:
            self.assertNotRegex(f.read(), r"INFOPLIST_KEY_NSAppTransportSecurity|NSAllowsArbitraryLoads")


class LegacyPathPolicyTests(unittest.TestCase):
    def _views(self):
        base = os.path.join(IOS_DIR, "Views", "Pairing")
        return _read(os.path.join(base, "PairWithNostromoView.swift")), _read(os.path.join(base, "PairingFlowView.swift"))

    def test_the_start_screen_reaches_the_legacy_transport(self):
        self.assertEqual(legacy_path_violations(*self._views()), [])

    def test_bites_without_the_control_or_the_switch(self):
        start, flow = self._views()
        self.assertTrue(legacy_path_violations(start.replace("Use local network (legacy)", "Other"), flow))
        self.assertTrue(legacy_path_violations(start.replace("onUseLegacy", "onNothing"), flow))
        self.assertTrue(legacy_path_violations(start, flow.replace(".legacyTCP", ".webSocket")))

    def test_the_legacy_toggle_is_still_in_settings(self):
        self.assertIn("setTransport(on ? .legacyTCP : .webSocket)",
                      _read(os.path.join(IOS_DIR, "Views", "DeviceSettingsView.swift")))


class MutatingControlGatingPolicyTests(unittest.TestCase):
    PATHS = ("Views/PerriView.swift", "NostromoApp.swift")

    def _files(self):
        return {p: _read(os.path.join(IOS_DIR, p)) for p in self.PATHS}

    def test_every_state_changing_control_is_behind_can_mutate(self):
        self.assertEqual(gating_violations(self._files()), [])

    def test_bites_when_a_gate_is_removed(self):
        files = self._files()
        cases = (
            ("Views/PerriView.swift", "if store.canMutate && approvable {", "if true && approvable {"),
            ("Views/PerriView.swift", "let canLoad = row.isPrimary && store.canMutate", "let canLoad = row.isPrimary"),
            ("NostromoApp.swift", "{ !store.canMutate }", "{ false }"),
        )
        for path, old, new in cases:
            self.assertIn(old, files[path], "%s: the pattern to mutate must exist" % path)
            mutated = dict(files)
            mutated[path] = files[path].replace(old, new, 1)
            self.assertTrue(gating_violations(mutated), "%s: %r -> %r must be caught" % (path, old, new))


class ConfirmationScreenPolicyTests(unittest.TestCase):
    def test_the_confirmation_shows_address_port_and_code(self):
        source = _read(os.path.join(IOS_DIR, "Views", "Pairing", "ConfirmPairingView.swift"))
        self.assertEqual(confirmation_violations(source), [])

    def test_bites_when_one_is_dropped(self):
        source = _read(os.path.join(IOS_DIR, "Views", "Pairing", "ConfirmPairingView.swift"))
        for needle in ("confirmation.port", "confirmation.code"):
            self.assertTrue(confirmation_violations(source.replace(needle, "x")), needle)


class MailCalendarTodosCopyPolicyTests(unittest.TestCase):
    def test_no_ios_string_mentions_mail_calendar_or_todos(self):
        files = [(p, _read(p)) for p in _swift_files(IOS_DIR)]
        self.assertGreater(len(files), 10, "the scan must not pass over an empty tree")
        self.assertEqual(topic_string_violations(files), [])

    def test_the_one_sentence_is_exactly_the_final_v1_copy(self):
        source = _read(PAIRING_COPY)
        self.assertIn('"%s"' % NOT_SHARED, source)
        self.assertEqual(len(re.findall(re.escape(NOT_SHARED), source)), 1)

    def test_fred_teri_and_settings_use_that_sentence(self):
        for rel in ("Views/FredView.swift", "Views/TeriView.swift", "Views/DeviceSettingsView.swift"):
            source = _read(os.path.join(IOS_DIR, rel))
            self.assertTrue("PairingCopy.notShared" in source or "NotSharedView" in source, rel)

    def test_no_control_can_turn_sharing_on(self):
        # Nothing on a device names a sharing scope: no `sensitive`, `device_scope` or `share` setting.
        for path in _swift_files(IOS_DIR):
            code = _strip_line_comments(_read(path))
            self.assertNotRegex(code, r"device_scope|deviceScope|sharesMail|shareMail", path)

    def test_bites_on_a_mail_string(self):
        for text in ("Inbox empty", "Error loading mailbox", "No events today and a Calendar", "Teri's todo list"):
            bad = [("iOS/Nostromo/V.swift", 'Text("%s")' % text)]
            self.assertEqual(len(topic_string_violations(bad)), 1, text)

    def test_ignores_code_and_comments_that_only_name_the_words(self):
        ok = [("iOS/Nostromo/V.swift", "// the mail tab\nlet todoCount = 3\nText(PairingCopy.notShared)")]
        self.assertEqual(topic_string_violations(ok), [])


# W11 slice 2: what the hosted-content code may not name. Every one of these changes state on a Mac.
ANSWERING_CALL = re.compile(
    r"\b(?:perriApprove|perriLoadPr|perriClear|motherAction|motherResume|answerDecision|closeDecision"
    r"|ClientPerriAction|ClientMotherAction|ClientMotherResume|ClientDecisionAnswer|ClientApproval\w*)\b"
    r"|\.send\(|\"(?:approve|perri_action|mother_action|decision_answer)\"|swipeActions|\bApprove\b")

HOSTED_WHOLE_FILES = (
    os.path.join(KIT_DIR, "NostromoKit", "Store", "HostScope.swift"),
    os.path.join(KIT_DIR, "NostromoKit", "Store", "HostedContent.swift"),
    os.path.join(IOS_DIR, "Views", "HostScopePicker.swift"),
    os.path.join(IOS_DIR, "Views", "MergedQueueList.swift"),
    os.path.join(IOS_DIR, "Views", "FocusListView.swift"),
    os.path.join(IOS_DIR, "Views", "HostedChatView.swift"),
    os.path.join(IOS_DIR, "Views", "TranscriptBlocks.swift"),
)
PERRI_VIEW = os.path.join(IOS_DIR, "Views", "PerriView.swift")
DAEMON_STORE = os.path.join(KIT_DIR, "NostromoKit", "Store", "DaemonStore.swift")


def between(source, start, end):
    """The text from the first `start` to the next `end` after it ('' if either is missing)."""
    i = source.find(start)
    if i < 0:
        return ""
    j = source.find(end, i + len(start))
    return source[i:j] if j >= 0 else source[i:]


def answering_call_violations(files):
    """An answering or mutating call named in code that only displays another Mac's content."""
    out = []
    for path, source in files:
        for m in ANSWERING_CALL.finditer(_strip_line_comments(source)):
            out.append((path, m.group(0)))
    return out


def hosted_regions():
    """(label, text) for every piece of code that shows a satellite's content."""
    regions = [(os.path.relpath(p, REPO_ROOT), _read(p)) for p in HOSTED_WHOLE_FILES]
    perri = _read(PERRI_VIEW)
    regions.append(("PerriView.swift (hosted rows)",
                    between(perri, "// MARK: - A satellite's queue (read-only)", "// MARK: - Queue section")))
    regions.append(("PerriView.swift (hosted row view)",
                    between(perri, "// MARK: - A satellite's PR row", "// MARK: - Preview")))
    store = _read(DAEMON_STORE)
    regions.append(("DaemonStore.swift (handle(_:host:))",
                    between(store, "private func handle(_ msg: ServerMsg, host: String?) {",
                            "private func handle(_ msg: ServerMsg) {")))
    return regions


FOCUS_LIST_VIEW = os.path.join(IOS_DIR, "Views", "FocusListView.swift")
PRIMARY_GUARD = re.compile(r"\bif\s+section\.host\.isPrimary\s*\{")
# What only the primary's branch may do: a focus's tags collide across Macs (the fixtures share
# `f-48a0007a`), so the primary's client, transcript or navigation reached from a satellite's row
# would open the PRIMARY's focus with that tag.
PRIMARY_ONLY = re.compile(r"\bDynamicFocusView\b|\bTranscriptView\b|\bNavigationLink\b|\bstore\.client\b")


def _block_end(code, open_index):
    """Index just past the `}` matching the `{` at `open_index` (-1 when unbalanced)."""
    depth = 0
    for i in range(open_index, len(code)):
        if code[i] == "{":
            depth += 1
        elif code[i] == "}":
            depth -= 1
            if depth == 0:
                return i + 1
    return -1


def focus_list_routing_violations(source):
    """`FocusListView`, after the one focus screen (S1b): every personal focus opens ONE destination,
    `FocusScreen(`, decided by `FocusEntry.destination(`; the `work` sheet (`HostedFocusSheet(`) survives for
    `.workSheet`. The list names neither screen type directly, nor the primary's client or transcript, so a
    satellite's row can never be wired to the primary's own machinery from here."""
    code = _strip_line_comments(source)
    out = []
    for needed in ("FocusScreen(", "FocusEntry.destination(", "HostedFocusSheet(", "case .workSheet"):
        if needed not in code:
            out.append("the focus list no longer names %r: the scan is stale" % needed)
    for m in PRIMARY_ONLY.finditer(code):
        out.append("%r named in the focus list" % m.group(0))
    for banned in ("DynamicFocusView(", "HostedChatView("):
        if banned in code:
            out.append("%r named in the focus list: one destination is FocusScreen(" % banned)
    return out


class HostedContentReadOnlyPolicyTests(unittest.TestCase):
    def test_every_hosted_region_is_found_and_not_empty(self):
        for label, text in hosted_regions():
            self.assertGreater(len(text.strip()), 200, "%s: the scan must not pass over an empty region" % label)

    def test_no_hosted_code_names_an_answering_or_mutating_call(self):
        self.assertEqual(answering_call_violations(hosted_regions()), [])

    def test_the_shared_transcript_blocks_are_scanned_and_bite_on_a_send(self):
        # Mutation: `store.send` added inside `BlockView` in TranscriptBlocks.swift.
        path = os.path.join(IOS_DIR, "Views", "TranscriptBlocks.swift")
        self.assertIn(path, HOSTED_WHOLE_FILES)
        real = _read(path)
        self.assertEqual(answering_call_violations([(path, real)]), [])
        mutated = real.replace("struct BlockView: View {", "struct BlockView: View {\n    func x() { store.send(m) }", 1)
        self.assertNotEqual(mutated, real)
        self.assertTrue(answering_call_violations([(path, mutated)]))

    def test_the_hosted_handler_sends_nothing(self):
        text = dict(hosted_regions())["DaemonStore.swift (handle(_:host:))"]
        self.assertNotIn("send(", text)

    def test_bites_on_each_kind_of_call(self):
        for code in ("store.perriApprove(number: 1, repo: r)", "store.answerDecision(requestId: a, choiceId: b)",
                     "store.motherAction(jobId: j, action: a)", "client.send(ClientFocusList())",
                     'let verb = "decision_answer"', ".swipeActions { }", 'Button("Approve") {}',
                     "ClientPerriAction(action: a)"):
            self.assertEqual(len(answering_call_violations([("V.swift", code)])), 1, code)

    def test_ignores_comments_and_the_words_inside_other_names(self):
        ok = [("V.swift", "// Approve is hidden: the phone answers nothing\nlet approvalLine = 1\nlet x = 2")]
        self.assertEqual(answering_call_violations(ok), [])

    def test_the_focus_list_has_one_destination_and_the_work_sheet_survives(self):
        self.assertEqual(focus_list_routing_violations(_read(FOCUS_LIST_VIEW)), [])

    def test_bites_when_the_focus_list_routes_around_the_one_destination(self):
        real = _read(FOCUS_LIST_VIEW)
        # (a) a row opens the primary's screen directly
        a = real.replace("FocusScreen(host: selection.host", "DynamicFocusView(tag: meta.tag, label: label); FocusScreen(host: selection.host", 1)
        self.assertNotEqual(a, real)
        self.assertTrue(focus_list_routing_violations(a))
        # (b) a satellite's row opens the chat directly
        b = real.replace("FocusScreen(host: selection.host", "HostedChatView(host: selection.host, tag: t, label: l); FocusScreen(host: selection.host", 1)
        self.assertNotEqual(b, real)
        self.assertTrue(focus_list_routing_violations(b))
        # (c) the primary's client is reached from the list
        c = real.replace("Button(\"Done\") { dismiss() }", "Button(\"Done\") { _ = store.client }", 1)
        self.assertNotEqual(c, real)
        self.assertTrue(focus_list_routing_violations(c))
        # (d) the work sheet is dropped
        d = real.replace("HostedFocusSheet(selection: selection)", "EmptyView()", 1)
        self.assertNotEqual(d, real)
        self.assertTrue(focus_list_routing_violations(d))
        # (e) the decision no longer comes from the Kit's rule
        e = real.replace("FocusEntry.destination(", "somethingElse(", 1)
        self.assertNotEqual(e, real)
        self.assertTrue(focus_list_routing_violations(e))
        # (f) a NavigationLink to the transcript
        f = real + "\nlet x = NavigationLink(destination: TranscriptView())\n"
        self.assertTrue(focus_list_routing_violations(f))

    def test_ignores_comments_in_the_focus_list(self):
        ok = _read(FOCUS_LIST_VIEW) + "\n// not DynamicFocusView(, not HostedChatView(, not store.client\n"
        self.assertEqual(focus_list_routing_violations(ok), [])

    def test_between_finds_and_bounds_a_region(self):
        self.assertEqual(between("a START b END c", "START", "END"), "START b ")
        self.assertEqual(between("a b", "START", "END"), "")


class SuiteNeverSkipsTests(unittest.TestCase):
    def test_this_module_defines_no_skip_decorator_or_skiptest_call(self):
        tree = ast.parse(_read(__file__))
        for node in ast.walk(tree):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                for dec in node.decorator_list:
                    self.assertNotIn("skip", ast.dump(dec).lower(), node.name)
            if isinstance(node, ast.Call) and isinstance(node.func, ast.Attribute):
                self.assertNotEqual(node.func.attr, "skipTest")


if __name__ == "__main__":
    unittest.main()
