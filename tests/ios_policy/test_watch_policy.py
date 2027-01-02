"""The Apple Watch app pairs through the iPhone and stays a thin, network-free, decision-free client.

Source scan only (the watchOS compile is CI's; the behaviour is `Shared/NostromoKit/Tests`). Thirteen properties:

  (a) Nothing under `iOS/NostromoWatch/` or `iOS/NostromoWatchWidgets/` opens a connection or speaks an Act verb: no `URLSession` (and so
      no `URLSessionWebSocketTask`), no `NWConnection`, no `http://` or `https://` string literal, no
      `device_act_` text, no `ClientDeviceAct` type, no `/v1/watch/act`. The watch reaches the primary only
      through the iPhone (WatchConnectivity); it cannot decide anything.
  (b) Nothing under any `iOS/NostromoWatch*` directory defines notification actions: no
      `UNNotificationAction` (or text-input variant), no `UNNotificationCategory(` with a non-empty
      `actions:` list (`actions: []` is allowed), no `WKUserNotificationHostingController`, no
      `WKNotificationScene`. Mirrored phone actions only send the person to the iPhone.
  (c) `iOS/NostromoWatch/Info.plist` has no `NSAppTransportSecurity` and no `NSLocalNetworkUsageDescription`
      (the watch makes no network request), and does have `WKApplication` true and a
      `WKCompanionAppBundleIdentifier`.
  (d) `iOS/Nostromo/WatchLink.swift` (the phone's end of the relay) never has a string literal `token` or
      `proof`, never names `UserDefaults`, `FileManager`, `.write(to:`, `createFile`, `print(`, `NSLog`,
      `os_log` or `Logger(`, and does call `WatchRelay.forward(` (the allow-list is on the path).
  (e) The Xcode project has a `NostromoWatch` application target for watchOS (SDKROOT watchos,
      WATCHOS_DEPLOYMENT_TARGET 11.0), an "Embed Watch Content" copy phase (dstPath
      `$(CONTENTS_FOLDER_PATH)/Watch`, holding `NostromoWatch.app`) in the Nostromo target's build phases, a
      target dependency of Nostromo on NostromoWatch, no merge-conflict markers, and a shared
      `NostromoWatch.xcscheme`.
  (f) `iOS/NostromoWatch/NostromoWatch.entitlements` has `keychain-access-groups` and an
      `com.apple.security.application-groups` entry ending in `.watch`.
  (g) The relay handler (`iOS/Nostromo/WatchLink.swift` and Kit `Transport/WatchRelay.swift`) stores and logs
      nothing: neither names `UserDefaults`, `FileManager`, `FileHandle`, `.write(to:`, `createFile`,
      `print(`, `NSLog`, `os_log` or `Logger(`. `WatchLink.swift` also handles `didReceiveUserInfo` (the
      watch's queued request), and calls `WatchRelay.contextUpdate(` and `updateApplicationContext` (the
      latest snapshot body is the one thing the phone holds, as the application context).
  (h) The watch's list is read-only. No `.swift` under `iOS/NostromoWatch/` other than the pairing and relay
      files (`PairingView.swift`, `PhoneRelay.swift`) names `DeviceActClient` or `DeviceActStore`, calls
      `.send(`, `sendMessage`, `transferUserInfo` or `updateApplicationContext`, or has `.swipeActions` or a
      tap or long-press gesture; the only `Button` action allowed is the removed screen's
      `pairing.acknowledgeRemoved()`. `NeedsYouListView.swift` is one of the files scanned. The widget
      sources are held to the same rule.
  (i) Those sources read the system's `redactionReasons` for `.privacy`, so the Kit can redact the list.
  (j) The complication (`iOS/NostromoWatchWidgets/`) can change nothing (no `AppIntent`, no
      `import AppIntents`, no `Button(intent:`, no `Toggle`) and can name nobody (it never names
      `WatchNeedsYou`, `WatchSnapshotContent`, `HostRoster`, a roster, `PushWaitingItemWire`, `.host`,
      `.label` or a repository: what it reads is `WidgetSummary` / `ComplicationState`).
  (k) It offers the circular, corner, inline and rectangular families, marks its marker
      `.widgetAccentable()`, and has a `widgetURL`.
  (l) The project has a `NostromoWatchWidgets` watchOS app-extension target (bundle id under the watch
      app's), embedded in PlugIns by the NostromoWatch target, which depends on it; its entitlements hold
      the watch's app group and its Info.plist is a WidgetKit extension's.
  (m) The iPhone's wake is wired on both sides, which no Kit test can see: the watch app handles the
      connectivity background task and passes it and the wake to the Kit session; the watch's relay says
      whether content is pending and recognises the wake; the phone sends it by both transfers, withdraws
      its undelivered ones, reports changes and the watch's requests, and clears the record on both ways
      of unpairing.

Each check is a function over text (or a parsed plist) returning violations (empty == pass), with a
"bites" test on synthetic input. Each real-tree test first asserts the tree it scans is not empty, so a
scan cannot pass blind. This suite must never report a skip; SuiteNeverSkipsTests guards it.

Run with:
    python3 -I -m unittest discover -s tests/ios_policy -p 'test_watch_policy.py' -v
"""

import ast
import os
import plistlib
import re
import unittest

REPO_ROOT = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", ".."))
IOS = os.path.join(REPO_ROOT, "iOS")
WATCH_DIR = os.path.join(IOS, "NostromoWatch")
WATCH_PLIST = os.path.join(WATCH_DIR, "Info.plist")
WATCH_ENTITLEMENTS = os.path.join(WATCH_DIR, "NostromoWatch.entitlements")
WATCH_LINK = os.path.join(IOS, "Nostromo", "WatchLink.swift")
WATCH_RELAY = os.path.join(REPO_ROOT, "Shared", "NostromoKit", "Sources", "NostromoKit", "Transport",
                           "WatchRelay.swift")
PBXPROJ = os.path.join(IOS, "Nostromo.xcodeproj", "project.pbxproj")
WIDGET_DIR = os.path.join(IOS, "NostromoWatchWidgets")
WIDGET_PLIST = os.path.join(WIDGET_DIR, "Info.plist")
WIDGET_ENTITLEMENTS = os.path.join(WIDGET_DIR, "NostromoWatchWidgets.entitlements")
WATCH_APP_GROUP = "group.com.hammer.nostromo.ios.watch"
WATCH_SCHEME = os.path.join(IOS, "Nostromo.xcodeproj", "xcshareddata", "xcschemes", "NostromoWatch.xcscheme")


# --------------------------------------------------------------------------
# Reading and stripping
# --------------------------------------------------------------------------

def _read(path):
    if not os.path.isfile(path):
        raise AssertionError("missing file: %s" % os.path.relpath(path, REPO_ROOT))
    with open(path, encoding="utf-8") as fh:
        return fh.read()


def _swift_files(root):
    out = []
    for dirpath, _dirs, names in os.walk(root):
        out.extend(os.path.join(dirpath, n) for n in names if n.endswith(".swift"))
    return sorted(out)


def _rel(path):
    return os.path.relpath(path, REPO_ROOT).replace(os.sep, "/")


def strip_comments(source):
    """`source` without `//` and (nested) `/* */` comments, newlines kept. String literals are kept whole,
    so a `//` inside `"https://x"` is not a comment. (Copied from test_ios_tls_policy.py: each file here
    runs standalone under `discover -s`.)"""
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


_STRING_RE = re.compile(r'"""(?:.|\n)*?"""|"(?:\\.|[^"\\\n])*"')


def string_literals(code):
    """The contents of every string literal in comment-stripped `code`."""
    return [m.group(0).strip('"') if not m.group(0).startswith('"""') else m.group(0)[3:-3]
            for m in _STRING_RE.finditer(code)]


def blank_strings(code):
    """`code` with each string literal's contents removed (newlines kept), so a word inside text is not an
    identifier."""
    return _STRING_RE.sub(lambda m: '""' + "\n" * m.group(0).count("\n"), code)


def _line(text, offset):
    return text.count("\n", 0, offset) + 1


# --------------------------------------------------------------------------
# (a) The watch opens no connection and speaks no Act verb
# --------------------------------------------------------------------------

WATCH_IDENTIFIERS = re.compile(r"\bURLSession\w*|\bNWConnection\b|\bClientDeviceAct\w*")
WATCH_TEXT = re.compile(r"device_act_|/v1/watch/act")
URL_LITERAL = re.compile(r"https?://", re.I)


def watch_network_violations(rel, source):
    code = strip_comments(source)
    out = []
    bare = blank_strings(code)
    for m in WATCH_IDENTIFIERS.finditer(bare):
        out.append("%s:%d: names %s" % (rel, _line(bare, m.start()), m.group(0)))
    for m in WATCH_TEXT.finditer(code):
        out.append("%s:%d: names %s" % (rel, _line(code, m.start()), m.group(0)))
    for lit in string_literals(code):
        if URL_LITERAL.search(lit):
            out.append("%s: has the URL literal %r" % (rel, lit))
    return out


# --------------------------------------------------------------------------
# (b) No notification actions on the watch
# --------------------------------------------------------------------------

WATCH_NOTIFICATION_NAMES = re.compile(
    r"\bUN\w*NotificationAction\b|\bWKUserNotificationHostingController\b|\bWKNotificationScene\b")


def _call_arguments(code, start):
    """The text between the parenthesis at/after `start` and its match."""
    i = code.index("(", start)
    depth, j = 1, i + 1
    while j < len(code) and depth:
        if code[j] == "(":
            depth += 1
        elif code[j] == ")":
            depth -= 1
        j += 1
    return code[i + 1:j - 1]


def watch_notification_violations(rel, source):
    code = strip_comments(source)
    bare = blank_strings(code)
    out = []
    for m in WATCH_NOTIFICATION_NAMES.finditer(bare):
        out.append("%s:%d: names %s" % (rel, _line(bare, m.start()), m.group(0)))
    for m in re.finditer(r"\bUNNotificationCategory\s*\(", bare):
        args = _call_arguments(bare, m.start())
        am = re.search(r"\bactions\s*:\s*(\[\s*\])?", args)
        # No `actions:` label would be a different initializer; only an explicit empty list passes.
        if am is None or am.group(1) is None:
            out.append("%s:%d: UNNotificationCategory with actions that are not an empty list"
                       % (rel, _line(bare, m.start())))
    return out


# --------------------------------------------------------------------------
# (c) The watch's Info.plist
# --------------------------------------------------------------------------

def watch_plist_violations(info):
    out = []
    for key in ("NSAppTransportSecurity", "NSLocalNetworkUsageDescription"):
        if key in info:
            out.append("Info.plist has %s: the watch makes no network request" % key)
    if info.get("WKApplication") is not True:
        out.append("Info.plist: WKApplication must be true")
    if not info.get("WKCompanionAppBundleIdentifier"):
        out.append("Info.plist has no WKCompanionAppBundleIdentifier")
    return out


# --------------------------------------------------------------------------
# (d) The phone's end of the relay
# --------------------------------------------------------------------------

WATCH_LINK_NAMES = re.compile(
    r"\bUserDefaults\b|\bFileManager\b|\.write\(to:|\bcreateFile\b|(?<![\w.])print\(|\bNSLog\b|\bos_log\b|\bLogger\(")
SECRET_LITERALS = {"token", "proof"}


def watch_link_violations(source):
    code = strip_comments(source)
    bare = blank_strings(code)
    out = []
    for lit in string_literals(code):
        if lit.strip().lower() in SECRET_LITERALS:
            out.append('WatchLink.swift has the string literal "%s"' % lit)
    for m in WATCH_LINK_NAMES.finditer(bare):
        out.append("WatchLink.swift:%d: uses %s" % (_line(bare, m.start()), m.group(0)))
    if "WatchRelay.forward(" not in bare:
        out.append("WatchLink.swift never calls WatchRelay.forward(: the allow-list is not on the path")
    return out


# --------------------------------------------------------------------------
# (g) The relay handler keeps and logs nothing; the phone's part of the snapshot path
# --------------------------------------------------------------------------

RELAY_STORAGE_NAMES = re.compile(WATCH_LINK_NAMES.pattern + r"|\bFileHandle\b")

SNAPSHOT_CALLS = (
    (re.compile(r"\bdidReceiveUserInfo\b"), "never handles didReceiveUserInfo: a queued request is dropped"),
    (re.compile(r"\bWatchRelay\.contextUpdate\("),
     "never calls WatchRelay.contextUpdate(: the Kit does not decide what is kept"),
    (re.compile(r"\bupdateApplicationContext\b"),
     "never calls updateApplicationContext: the watch gets no latest snapshot"),
)


def relay_storage_violations(rel, source):
    bare = blank_strings(strip_comments(source))
    return ["%s:%d: uses %s" % (rel, _line(bare, m.start()), m.group(0))
            for m in RELAY_STORAGE_NAMES.finditer(bare)]


def watch_link_snapshot_violations(source):
    bare = blank_strings(strip_comments(source))
    return ["WatchLink.swift " + why for pattern, why in SNAPSHOT_CALLS if not pattern.search(bare)]


# --------------------------------------------------------------------------
# (m) The wake is wired on both sides
# --------------------------------------------------------------------------

WAKE_IN_FILE = (
    ("NostromoWatchApp.swift", r"\.backgroundTask\(\s*\.watchConnectivity\s*\)",
     "never handles .backgroundTask(.watchConnectivity)"),
    ("PhoneRelay.swift", r"\bvar\s+hasContentPending\b", "does not implement hasContentPending"),
    ("PhoneRelay.swift", r"\bWatchNudge\.isWake\(", "does not recognise the wake"),
    ("WatchLink.swift", r"\btransferCurrentComplicationUserInfo\(", "never sends a complication transfer"),
    ("WatchLink.swift", r"\btransferUserInfo\(", "never sends a user info transfer"),
    ("WatchLink.swift", r"\boutstandingUserInfoTransfers\b", "never looks at its undelivered transfers"),
    ("WatchLink.swift", r"\bWatchNudge\.(?:isWake|key)\b", "never picks out its own undelivered wakes"),
)
# (which side, what some file there calls, what is wrong without it)
WAKE_ON_SIDE = (
    ("watch", r"\.connectivityWake\(", "nothing passes the background task to the session"),
    ("watch", r"\.woken\(", "nothing passes the wake to the session"),
    ("phone", r"\.waitingChanged\b", "nothing listens for a changed waiting list"),
    ("phone", r"\.snapshotRequested\(", "the watch's request is never noted"),
    ("phone", r"\.snapshotDelivered\(", "a delivered snapshot never drops a pending wake"),
)
UNPAIR_PATHS = ("unpair", "handleNotPaired")


def watch_wake_violations(watch, phone):
    """`watch` and `phone`: {file name: Swift source} of each app's directory."""
    sides = {"watch": {n: blank_strings(strip_comments(s)) for n, s in watch.items()},
             "phone": {n: blank_strings(strip_comments(s)) for n, s in phone.items()}}
    files = dict(sides["watch"], **sides["phone"])
    out = ["%s %s" % (name, why) for name, pattern, why in WAKE_IN_FILE
           if not re.search(pattern, files.get(name, ""))]
    out += [why for side, pattern, why in WAKE_ON_SIDE
            if not any(re.search(pattern, code) for code in sides[side].values())]
    session = files.get("AppSession.swift", "")
    for func in UNPAIR_PATHS:
        m = re.search(r"\bfunc\s+%s\s*\(" % func, session)
        if m is None or not re.search(r"\bwatchNudger\??\.reset\(\)", _block(session, m.start())):
            out.append("AppSession.swift: %s() does not call watchNudger?.reset()" % func)
    return out


# --------------------------------------------------------------------------
# (e) The Xcode project
# --------------------------------------------------------------------------

def _block(text, start):
    i = text.index("{", start)
    depth = 0
    for j in range(i, len(text)):
        if text[j] == "{":
            depth += 1
        elif text[j] == "}":
            depth -= 1
            if depth == 0:
                return text[i:j + 1]
    raise ValueError("unbalanced braces in the project file")


def _object(text, object_id):
    m = re.search(r"\n\t\t%s /\*[^\n]*?\*/ = \{" % re.escape(object_id), text)
    return _block(text, m.start()) if m else None


def _native_target(text, name):
    m = re.search(r"\n\t\t(\w+) /\* %s \*/ = \{\s*isa = PBXNativeTarget;" % re.escape(name), text)
    if not m:
        return None, None
    return m.group(1), _block(text, m.start())


def _list(body, key):
    m = re.search(r"\b%s = \((.*?)\);" % key, body, re.S)
    return re.findall(r"(\w+) /\*", m.group(1)) if m else []


def _setting(settings_text, key):
    m = re.search(r"\b%s = (\"[^\"]*\"|[^;\s]+);" % re.escape(key), settings_text)
    return m.group(1).strip('"') if m else None


def _target_settings(text, target_body):
    """The `buildSettings` text of each configuration of the target."""
    out = []
    m = re.search(r"buildConfigurationList = (\w+) ", target_body)
    cfg_list = _object(text, m.group(1)) if m else None
    for cfg_id in _list(cfg_list or "", "buildConfigurations"):
        cfg = _object(text, cfg_id) or ""
        sm = re.search(r"buildSettings = \{", cfg)
        out.append(_block(cfg, sm.start()) if sm else "")
    return out


def project_violations(text):
    out = []
    for n, line in enumerate(text.splitlines(), 1):
        if re.match(r"^(<{7}|={7}$|>{7})", line):
            out.append("project.pbxproj:%d: merge-conflict marker" % n)

    watch_id, watch = _native_target(text, "NostromoWatch")
    if watch is None:
        out.append("no native target named NostromoWatch")
    else:
        if _setting(watch, "productType") != "com.apple.product-type.application":
            out.append("NostromoWatch is not an application (productType)")
        configs = _target_settings(text, watch)
        if not configs:
            out.append("NostromoWatch has no build configurations")
        for settings in configs:
            if _setting(settings, "SDKROOT") != "watchos":
                out.append("a NostromoWatch configuration does not set SDKROOT = watchos")
            if _setting(settings, "WATCHOS_DEPLOYMENT_TARGET") != "11.0":
                out.append("a NostromoWatch configuration does not set WATCHOS_DEPLOYMENT_TARGET = 11.0")

    app_id, app = _native_target(text, "Nostromo")
    if app is None:
        out.append("no native target named Nostromo")
        return out

    phase_match = re.search(r"\n\t\t(\w+) /\* Embed Watch Content \*/ = \{\s*isa = PBXCopyFilesBuildPhase;", text)
    if not phase_match:
        out.append('no PBXCopyFilesBuildPhase named "Embed Watch Content"')
    else:
        phase = _block(text, phase_match.start())
        if _setting(phase, "dstPath") != "$(CONTENTS_FOLDER_PATH)/Watch":
            out.append('"Embed Watch Content" does not copy to $(CONTENTS_FOLDER_PATH)/Watch')
        if "NostromoWatch.app" not in (re.search(r"files = \((.*?)\);", phase, re.S) or [None, ""])[1]:
            out.append('"Embed Watch Content" does not list NostromoWatch.app')
        if phase_match.group(1) not in _list(app, "buildPhases"):
            out.append('"Embed Watch Content" is not one of the Nostromo target\'s buildPhases')

    depends = False
    for dep_id in _list(app, "dependencies"):
        dep = _object(text, dep_id) or ""
        if watch_id and re.search(r"\btarget = %s /\*" % re.escape(watch_id), dep):
            depends = True
    if watch_id and not depends:
        out.append("the Nostromo target has no target dependency on NostromoWatch")
    return out


def scheme_violations(exists):
    return [] if exists else ["iOS/Nostromo.xcodeproj/xcshareddata/xcschemes/NostromoWatch.xcscheme does not exist"]


# --------------------------------------------------------------------------
# (f) The watch's entitlements
# --------------------------------------------------------------------------

def entitlements_violations(ent):
    out = []
    if not ent.get("keychain-access-groups"):
        out.append("entitlements have no keychain-access-groups")
    groups = ent.get("com.apple.security.application-groups") or []
    if not any(isinstance(g, str) and g.endswith(".watch") for g in groups):
        out.append("com.apple.security.application-groups has no entry ending in .watch")
    return out


# --------------------------------------------------------------------------
# (h) The list sends nothing; (i) it honours privacy redaction
# --------------------------------------------------------------------------

PAIRING_AND_RELAY_FILES = {"PairingView.swift", "PhoneRelay.swift"}
LIST_VIEW = "NeedsYouListView.swift"

LIST_SENDERS = re.compile(
    r"\bDeviceActClient\b|\bDeviceActStore\b|\.send\s*\(|\bsendMessage\w*|\btransferUserInfo\b"
    r"|\bupdateApplicationContext\b|\.swipeActions\b|\.onTapGesture\b|\.onLongPressGesture\b|\bTapGesture\b")
ALLOWED_BUTTON_ACTION = "pairing.acknowledgeRemoved()"


def _group(code, start, open_ch, close_ch):
    """(what is inside, the index after the closer) of the group that opens at `start`."""
    depth = 0
    for j in range(start, len(code)):
        if code[j] == open_ch:
            depth += 1
        elif code[j] == close_ch:
            depth -= 1
            if depth == 0:
                return code[start + 1:j], j + 1
    return code[start + 1:], len(code)


def _skip_space(code, i):
    while i < len(code) and code[i].isspace():
        i += 1
    return i


def button_actions(bare):
    """(offset, action text) of every `Button` in `bare` code: its `action:` argument, else its first
    trailing closure; empty when neither is found."""
    for m in re.finditer(r"\bButton\b", bare):
        i = _skip_space(bare, m.end())
        args = ""
        if bare[i:i + 1] == "(":
            args, i = _group(bare, i, "(", ")")
        labelled = re.search(r"\baction\s*:\s*", args)
        if labelled:
            value = args[labelled.end():].strip()
            value = _group(value, 0, "{", "}")[0] if value.startswith("{") else value.split(",")[0]
            yield m.start(), value.strip()
            continue
        i = _skip_space(bare, i)
        yield m.start(), _group(bare, i, "{", "}")[0].strip() if bare[i:i + 1] == "{" else ""


def list_send_violations(rel, source):
    bare = blank_strings(strip_comments(source))
    out = ["%s:%d: uses %s" % (rel, _line(bare, m.start()), m.group(0).strip())
           for m in LIST_SENDERS.finditer(bare)]
    for offset, action in button_actions(bare):
        if action != ALLOWED_BUTTON_ACTION:
            out.append("%s:%d: a Button that does something other than %s"
                       % (rel, _line(bare, offset), ALLOWED_BUTTON_ACTION))
    return out


def redaction_violations(sources):
    bare = "\n".join(blank_strings(strip_comments(s)) for s in sources)
    out = []
    if not re.search(r"\bredactionReasons\b", bare):
        out.append("the watch list never reads redactionReasons")
    if not re.search(r"\.privacy\b", bare):
        out.append("the watch list never checks for .privacy")
    return out


# --------------------------------------------------------------------------
# (j) The complication changes nothing and names nobody
# --------------------------------------------------------------------------

WIDGET_ACTIONS = re.compile(
    r"\bimport\s+AppIntents\b|\b\w*AppIntent\w*|\bButton\s*\([^)]*?\bintent\s*:|\bToggle\b")
WIDGET_NAMES = re.compile(
    r"\bWatchNeedsYou\b|\bWatchSnapshotContent\b|\bHostRoster\b|\b\w*[Rr]oster\b|\bPushWaitingItemWire\b"
    r"|\.host\b|\.label\b|\b\w*(?:repo|Repo)(?:s|sitory|sitories|Name|Ref)?\b")


def widget_action_violations(rel, source):
    bare = blank_strings(strip_comments(source))
    return ["%s:%d: can act: %s" % (rel, _line(bare, m.start()), m.group(0).strip())
            for m in WIDGET_ACTIONS.finditer(bare)]


def widget_name_violations(rel, source):
    # String literals are kept, so a name inside an interpolation is seen.
    code = strip_comments(source)
    return ["%s:%d: can name somebody: %s" % (rel, _line(code, m.start()), m.group(0))
            for m in WIDGET_NAMES.finditer(code)]


# --------------------------------------------------------------------------
# (k) What the complication offers
# --------------------------------------------------------------------------

WIDGET_REQUIRED = (
    ".accessoryCircular", ".accessoryCorner", ".accessoryInline", ".accessoryRectangular",
    ".widgetAccentable()", ".widgetURL(", "WidgetSummary", "ComplicationState",
)


def widget_offer_violations(sources):
    bare = "\n".join(blank_strings(strip_comments(s)) for s in sources)
    return ["the widget sources never use %s" % need for need in WIDGET_REQUIRED
            if not re.search(re.escape(need) + (r"\b" if need[-1].isalnum() else ""), bare)]


# --------------------------------------------------------------------------
# (l) The widget extension in the project
# --------------------------------------------------------------------------

def widget_project_violations(text):
    out = []
    widget_id, widget = _native_target(text, "NostromoWatchWidgets")
    if widget is None:
        return ["no native target named NostromoWatchWidgets"]
    if _setting(widget, "productType") != "com.apple.product-type.app-extension":
        out.append("NostromoWatchWidgets is not an app extension (productType)")
    configs = _target_settings(text, widget)
    if not configs:
        out.append("NostromoWatchWidgets has no build configurations")
    for settings in configs:
        for key, want in (("SDKROOT", "watchos"), ("WATCHOS_DEPLOYMENT_TARGET", "11.0"),
                          ("PRODUCT_BUNDLE_IDENTIFIER", "$(APP_BUNDLE_IDENTIFIER).watchkitapp.widgets"),
                          ("CODE_SIGN_ENTITLEMENTS", "NostromoWatchWidgets/NostromoWatchWidgets.entitlements")):
            if _setting(settings, key) != want:
                out.append("a NostromoWatchWidgets configuration does not set %s = %s" % (key, want))

    _watch_id, watch = _native_target(text, "NostromoWatch")
    if watch is None:
        return out + ["no native target named NostromoWatch"]

    embedded = False
    for phase_id in _list(watch, "buildPhases"):
        phase = _object(text, phase_id) or ""
        files = re.search(r"files = \((.*?)\);", phase, re.S)
        if ("isa = PBXCopyFilesBuildPhase;" in phase and _setting(phase, "dstSubfolderSpec") == "13"
                and files and "NostromoWatchWidgets.appex" in files.group(1)):
            embedded = True
    if not embedded:
        out.append("no copy phase (dstSubfolderSpec 13) of the NostromoWatch target embeds NostromoWatchWidgets.appex")

    if not any(re.search(r"\btarget = %s /\*" % re.escape(widget_id), _object(text, dep_id) or "")
               for dep_id in _list(watch, "dependencies")):
        out.append("the NostromoWatch target has no target dependency on NostromoWatchWidgets")
    return out


def widget_entitlements_violations(ent):
    groups = ent.get("com.apple.security.application-groups") or []
    return [] if WATCH_APP_GROUP in groups else ["widget entitlements lack the app group %s" % WATCH_APP_GROUP]


def widget_plist_violations(info):
    point = (info.get("NSExtension") or {}).get("NSExtensionPointIdentifier")
    return [] if point == "com.apple.widgetkit-extension" else [
        "widget Info.plist: NSExtensionPointIdentifier is %r, not com.apple.widgetkit-extension" % point]


# --------------------------------------------------------------------------
# The real tree
# --------------------------------------------------------------------------

def _list_sources():
    return [f for f in _swift_files(WATCH_DIR) if os.path.basename(f) not in PAIRING_AND_RELAY_FILES]

def _widget_sources(case):
    files = _swift_files(WIDGET_DIR)
    case.assertGreater(len(files), 0, "no .swift under iOS/NostromoWatchWidgets: the scan would pass blind")
    return files


def _watch_dirs():
    return sorted(os.path.join(IOS, d) for d in os.listdir(IOS)
                  if d.startswith("NostromoWatch") and os.path.isdir(os.path.join(IOS, d)))


class WatchPolicyTests(unittest.TestCase):
    def test_a_the_watch_sources_open_no_connection_and_speak_no_act_verb(self):
        files = _swift_files(WATCH_DIR)
        self.assertGreater(len(files), 0, "no .swift under iOS/NostromoWatch: the scan would pass blind")
        files += _widget_sources(self)
        bad = [v for f in files for v in watch_network_violations(_rel(f), _read(f))]
        self.assertEqual(bad, [])

    def test_b_no_watch_directory_defines_notification_actions(self):
        dirs = _watch_dirs()
        self.assertGreater(len(dirs), 0, "no iOS/NostromoWatch* directory: the scan would pass blind")
        files = [f for d in dirs for f in _swift_files(d)]
        self.assertGreater(len(files), 0, "no .swift under iOS/NostromoWatch*: the scan would pass blind")
        bad = [v for f in files for v in watch_notification_violations(_rel(f), _read(f))]
        self.assertEqual(bad, [])

    def test_c_the_watch_info_plist_asks_for_no_network_and_names_its_companion(self):
        with open(WATCH_PLIST, "rb") as fh:
            info = plistlib.load(fh)
        self.assertTrue(info, "the Info.plist is empty")
        self.assertEqual(watch_plist_violations(info), [])

    def test_d_the_phones_watch_link_forwards_through_the_allow_list_and_keeps_nothing(self):
        source = _read(WATCH_LINK)
        self.assertGreater(len(source.strip()), 0)
        self.assertEqual(watch_link_violations(source), [])

    def test_g_the_relay_handler_stores_and_logs_nothing(self):
        for path in (WATCH_LINK, WATCH_RELAY):
            with self.subTest(path=_rel(path)):
                source = _read(path)
                self.assertIn("WatchRelay", source, "not the relay handler: the scan would pass blind")
                self.assertEqual(relay_storage_violations(_rel(path), source), [])

    def test_g_the_phone_takes_queued_requests_and_hands_the_watch_the_latest_snapshot(self):
        self.assertEqual(watch_link_snapshot_violations(_read(WATCH_LINK)), [])

    def test_e_the_project_embeds_a_watchos_application_the_phone_depends_on(self):
        text = _read(PBXPROJ)
        self.assertIn("PBXNativeTarget", text, "the project file is not being read")
        self.assertEqual(project_violations(text), [])

    def test_e_the_watch_scheme_is_shared(self):
        self.assertEqual(scheme_violations(os.path.isfile(WATCH_SCHEME)), [])

    def test_f_the_watch_entitlements_hold_the_keychain_and_a_watch_app_group(self):
        with open(WATCH_ENTITLEMENTS, "rb") as fh:
            ent = plistlib.load(fh)
        self.assertTrue(ent, "the entitlements are empty")
        self.assertEqual(entitlements_violations(ent), [])

    def test_h_the_watch_list_sends_nothing(self):
        files = _list_sources()
        self.assertIn(LIST_VIEW, [os.path.basename(f) for f in files],
                      "no %s: the scan would pass without the list" % LIST_VIEW)
        bad = [v for f in files for v in list_send_violations(_rel(f), _read(f))]
        self.assertEqual(bad, [])

    def test_i_the_watch_list_is_redacted_when_the_system_hides_private_content(self):
        files = _list_sources()
        self.assertIn(LIST_VIEW, [os.path.basename(f) for f in files],
                      "no %s: the scan would pass without the list" % LIST_VIEW)
        self.assertEqual(redaction_violations([_read(f) for f in files]), [])

    def test_h_the_complication_sends_nothing(self):
        bad = [v for f in _widget_sources(self) for v in list_send_violations(_rel(f), _read(f))]
        self.assertEqual(bad, [])

    def test_j_the_complication_can_change_nothing(self):
        bad = [v for f in _widget_sources(self) for v in widget_action_violations(_rel(f), _read(f))]
        self.assertEqual(bad, [])

    def test_j_the_complication_can_name_nobody(self):
        bad = [v for f in _widget_sources(self) for v in widget_name_violations(_rel(f), _read(f))]
        self.assertEqual(bad, [])

    def test_k_the_complication_offers_every_family_tints_its_marker_and_opens_the_app(self):
        files = _widget_sources(self)
        self.assertEqual(widget_offer_violations([_read(f) for f in files]), [])

    def test_l_the_project_embeds_the_widget_extension_in_the_watch_app(self):
        text = _read(PBXPROJ)
        self.assertIn("PBXNativeTarget", text, "the project file is not being read")
        self.assertEqual(widget_project_violations(text), [])

    def test_l_the_widget_shares_the_watchs_app_group(self):
        self.assertTrue(os.path.isfile(WIDGET_ENTITLEMENTS), "no %s" % _rel(WIDGET_ENTITLEMENTS))
        with open(WIDGET_ENTITLEMENTS, "rb") as fh:
            self.assertEqual(widget_entitlements_violations(plistlib.load(fh)), [])

    def test_l_the_widget_info_plist_is_a_widgetkit_extension(self):
        self.assertTrue(os.path.isfile(WIDGET_PLIST), "no %s" % _rel(WIDGET_PLIST))
        with open(WIDGET_PLIST, "rb") as fh:
            self.assertEqual(widget_plist_violations(plistlib.load(fh)), [])

    def test_m_the_iphones_wake_is_wired_on_both_sides(self):
        watch = {os.path.basename(f): _read(f) for f in _swift_files(WATCH_DIR)}
        phone = {os.path.basename(f): _read(f) for f in _swift_files(os.path.join(IOS, "Nostromo"))}
        self.assertIn("PhoneRelay.swift", watch, "the scan would pass blind")
        self.assertIn("WatchLink.swift", phone, "the scan would pass blind")
        self.assertEqual(watch_wake_violations(watch, phone), [])


# --------------------------------------------------------------------------
# Bites: each check fails on synthetic input that breaks its rule
# --------------------------------------------------------------------------

class BitesTests(unittest.TestCase):
    def test_a_bites_on_each_forbidden_name_and_accepts_clean_code_and_comments(self):
        self.assertEqual(watch_network_violations("W.swift", "import SwiftUI\nstruct V: View {}\n"), [])
        for snippet in ("let s = URLSession.shared", "var t: URLSessionWebSocketTask?",
                        "let c = NWConnection(host: h, port: p, using: .tcp)",
                        'let u = "http://tokyo.example"', 'let u = "https://tokyo.example/x"',
                        'send("device_act_approve")', "let m = ClientDeviceActApprove()",
                        'let p = "/v1/watch/act"'):
            with self.subTest(snippet=snippet):
                self.assertTrue(watch_network_violations("W.swift", snippet + "\n"), snippet)
        self.assertEqual(watch_network_violations(
            "W.swift", "// URLSession is not allowed here\n/* https://x */\nlet ok = 1\n"), [])
        self.assertEqual(watch_network_violations("W.swift", 'let p = "/v1/watch/pair"\n'), [],
                         "the pair path is the phone's one allowed request and is built in Kit, not forbidden text")

    def test_a_a_url_in_a_string_after_a_slash_slash_inside_the_string_is_still_seen(self):
        self.assertTrue(watch_network_violations("W.swift", 'let u = "https://x" // fine\n'))

    def test_b_bites_on_actions_categories_and_notification_scenes(self):
        self.assertEqual(watch_notification_violations("W.swift", "let c = UNNotificationCategory(\n  identifier: \"x\",\n  actions: [],\n  intentIdentifiers: [])\n"), [])
        for snippet in ('let a = UNNotificationAction(identifier: "a", title: "t")',
                        'let a = UNTextInputNotificationAction(identifier: "a", title: "t", options: [])',
                        'let c = UNNotificationCategory(identifier: "x", actions: [a], intentIdentifiers: [])',
                        'let c = UNNotificationCategory(identifier: "x", actions: actions, intentIdentifiers: [])',
                        'let c = UNNotificationCategory(identifier: "x", actions: [\n a,\n], intentIdentifiers: [])',
                        "final class C: WKUserNotificationHostingController<V> {}",
                        "WKNotificationScene(controller: C.self, category: \"x\")"):
            with self.subTest(snippet=snippet):
                self.assertTrue(watch_notification_violations("W.swift", snippet + "\n"), snippet)
        self.assertEqual(watch_notification_violations("W.swift", "// UNNotificationAction is forbidden\n"), [])

    def test_c_bites_on_ats_local_network_and_a_missing_companion(self):
        good = {"WKApplication": True, "WKCompanionAppBundleIdentifier": "app.nostromo.ios"}
        self.assertEqual(watch_plist_violations(good), [])
        self.assertTrue(watch_plist_violations({**good, "NSAppTransportSecurity": {"NSAllowsLocalNetworking": True}}))
        self.assertTrue(watch_plist_violations({**good, "NSLocalNetworkUsageDescription": "x"}))
        self.assertTrue(watch_plist_violations({k: v for k, v in good.items() if k != "WKApplication"}))
        self.assertTrue(watch_plist_violations({**good, "WKApplication": False}))
        self.assertTrue(watch_plist_violations({k: v for k, v in good.items() if k != "WKCompanionAppBundleIdentifier"}))
        self.assertTrue(watch_plist_violations({**good, "WKCompanionAppBundleIdentifier": ""}))

    GOOD_LINK = ("final class WatchLink {\n"
                 "  func reply(_ m: [String: Any]) async -> [String: Any] {\n"
                 "    await WatchRelay.forward(message: m, server: s, pin: p, transport: t)\n  }\n}\n")

    def test_d_accepts_a_link_that_forwards_and_ignores_comments(self):
        self.assertEqual(watch_link_violations(self.GOOD_LINK), [])
        self.assertEqual(watch_link_violations(self.GOOD_LINK + '// "token" and UserDefaults and print(x)\n'), [])

    def test_d_bites_on_a_secret_literal_storage_and_logging(self):
        for snippet in ('let d = ["token": t]', 'let d = ["proof": p]', 'let k = "Token"',
                        "UserDefaults.standard.set(1, forKey: k)", "let f = FileManager.default",
                        "try data.write(to: url)", "FileManager.default.createFile(atPath: p, contents: d)",
                        "print(reply)", 'NSLog("x")', 'os_log("x")', 'let l = Logger(subsystem: "a", category: "b")'):
            with self.subTest(snippet=snippet):
                self.assertTrue(watch_link_violations(self.GOOD_LINK + snippet + "\n"), snippet)

    def test_d_bites_when_the_forward_is_gone(self):
        self.assertTrue(watch_link_violations("final class WatchLink {}\n"))
        self.assertTrue(watch_link_violations("// WatchRelay.forward(message: m)\nfinal class WatchLink {}\n"))

    def test_d_a_word_that_only_contains_token_or_print_is_not_a_violation(self):
        self.assertEqual(watch_link_violations(self.GOOD_LINK + 'let a = "tokenizer"\nlet b = blueprint(x)\n'), [])

    def test_g_bites_on_each_kind_of_storage_and_logging_and_ignores_comments_and_text(self):
        clean = ('enum WatchRelay {}\n// UserDefaults, print(x) and os_log are not allowed\n'
                 'let why = "never print( or write to UserDefaults"\n')
        self.assertEqual(relay_storage_violations("R.swift", clean), [])
        for snippet in ("UserDefaults.standard.set(body, forKey: k)", "let f = FileManager.default",
                        "let h = try FileHandle(forWritingTo: url)", "try reply.body.write(to: url)",
                        "fm.createFile(atPath: p, contents: body)", "print(response)", 'NSLog("x")',
                        'os_log("x")', 'let l = Logger(subsystem: "a", category: "b")'):
            with self.subTest(snippet=snippet):
                self.assertTrue(relay_storage_violations("R.swift", clean + snippet + "\n"), snippet)

    SNAPSHOT_LINK = ("final class WatchLink {\n"
                     "  func session(_ s: WCSession, didReceiveUserInfo userInfo: [String: Any] = [:]) {\n"
                     "    if let c = WatchRelay.contextUpdate(message: userInfo, reply: r) {\n"
                     "      try? s.updateApplicationContext(c)\n    }\n  }\n}\n")

    def test_g_bites_when_any_part_of_the_snapshot_path_is_missing_or_only_a_comment(self):
        self.assertEqual(watch_link_snapshot_violations(self.SNAPSHOT_LINK), [])
        for name in ("didReceiveUserInfo", "WatchRelay.contextUpdate(", "updateApplicationContext"):
            with self.subTest(name=name):
                self.assertIn(name, self.SNAPSHOT_LINK)
                gone = self.SNAPSHOT_LINK.replace(name, "other(")
                self.assertEqual(len(watch_link_snapshot_violations(gone)), 1, name)
                self.assertEqual(len(watch_link_snapshot_violations(gone + "// " + name + "\n")), 1, name)

    GOOD_PBX = (
        "// !$*UTF8*$!\n{\n\tobjects = {\n\n"
        "/* Begin PBXBuildFile section */\n"
        "\t\tAA01 /* NostromoWatch.app in Embed Watch Content */ = {isa = PBXBuildFile; fileRef = AA02 /* NostromoWatch.app */; "
        "settings = {ATTRIBUTES = (RemoveHeadersOnCopy, ); }; };\n"
        "/* End PBXBuildFile section */\n\n"
        "/* Begin PBXCopyFilesBuildPhase section */\n"
        "\t\tAA03 /* Embed Watch Content */ = {\n\t\t\tisa = PBXCopyFilesBuildPhase;\n\t\t\tbuildActionMask = 2147483647;\n"
        "\t\t\tdstPath = \"$(CONTENTS_FOLDER_PATH)/Watch\";\n\t\t\tdstSubfolderSpec = 16;\n\t\t\tfiles = (\n"
        "\t\t\t\tAA01 /* NostromoWatch.app in Embed Watch Content */,\n\t\t\t);\n\t\t\tname = \"Embed Watch Content\";\n"
        "\t\t\trunOnlyForDeploymentPostprocessing = 0;\n\t\t};\n"
        "/* End PBXCopyFilesBuildPhase section */\n\n"
        "/* Begin PBXNativeTarget section */\n"
        "\t\tAA10 /* Nostromo */ = {\n\t\t\tisa = PBXNativeTarget;\n"
        "\t\t\tbuildConfigurationList = AA11 /* Build configuration list for PBXNativeTarget \"Nostromo\" */;\n"
        "\t\t\tbuildPhases = (\n\t\t\t\tAA20 /* Sources */,\n\t\t\t\tAA03 /* Embed Watch Content */,\n\t\t\t);\n"
        "\t\t\tdependencies = (\n\t\t\t\tAA12 /* PBXTargetDependency */,\n\t\t\t);\n"
        "\t\t\tname = Nostromo;\n\t\t\tproductType = \"com.apple.product-type.application\";\n\t\t};\n"
        "\t\tAA30 /* NostromoWatch */ = {\n\t\t\tisa = PBXNativeTarget;\n"
        "\t\t\tbuildConfigurationList = AA31 /* Build configuration list for PBXNativeTarget \"NostromoWatch\" */;\n"
        "\t\t\tbuildPhases = (\n\t\t\t\tAA21 /* Sources */,\n\t\t\t);\n\t\t\tdependencies = (\n\t\t\t);\n"
        "\t\t\tname = NostromoWatch;\n\t\t\tproductReference = AA02 /* NostromoWatch.app */;\n"
        "\t\t\tproductType = \"com.apple.product-type.application\";\n\t\t};\n"
        "/* End PBXNativeTarget section */\n\n"
        "/* Begin PBXTargetDependency section */\n"
        "\t\tAA12 /* PBXTargetDependency */ = {\n\t\t\tisa = PBXTargetDependency;\n\t\t\ttarget = AA30 /* NostromoWatch */;\n"
        "\t\t\ttargetProxy = AA40 /* PBXContainerItemProxy */;\n\t\t};\n"
        "/* End PBXTargetDependency section */\n\n"
        "/* Begin XCBuildConfiguration section */\n"
        "\t\tAA32 /* Debug */ = {\n\t\t\tisa = XCBuildConfiguration;\n\t\t\tbuildSettings = {\n"
        "\t\t\t\tSDKROOT = watchos;\n\t\t\t\tWATCHOS_DEPLOYMENT_TARGET = 11.0;\n\t\t\t};\n\t\t\tname = Debug;\n\t\t};\n"
        "\t\tAA33 /* Release */ = {\n\t\t\tisa = XCBuildConfiguration;\n\t\t\tbuildSettings = {\n"
        "\t\t\t\tSDKROOT = watchos;\n\t\t\t\tWATCHOS_DEPLOYMENT_TARGET = 11.0;\n\t\t\t};\n\t\t\tname = Release;\n\t\t};\n"
        "\t\tAA13 /* Debug */ = {\n\t\t\tisa = XCBuildConfiguration;\n\t\t\tbuildSettings = {\n"
        "\t\t\t\tSDKROOT = iphoneos;\n\t\t\t};\n\t\t\tname = Debug;\n\t\t};\n"
        "/* End XCBuildConfiguration section */\n\n"
        "/* Begin XCConfigurationList section */\n"
        "\t\tAA11 /* Build configuration list for PBXNativeTarget \"Nostromo\" */ = {\n\t\t\tisa = XCConfigurationList;\n"
        "\t\t\tbuildConfigurations = (\n\t\t\t\tAA13 /* Debug */,\n\t\t\t);\n\t\t};\n"
        "\t\tAA31 /* Build configuration list for PBXNativeTarget \"NostromoWatch\" */ = {\n\t\t\tisa = XCConfigurationList;\n"
        "\t\t\tbuildConfigurations = (\n\t\t\t\tAA32 /* Debug */,\n\t\t\t\tAA33 /* Release */,\n\t\t\t);\n\t\t};\n"
        "/* End XCConfigurationList section */\n\t};\n}\n")

    def test_e_accepts_a_project_with_the_watch_embedded(self):
        self.assertEqual(project_violations(self.GOOD_PBX), [])

    def _mutated(self, old, new):
        self.assertIn(old, self.GOOD_PBX, "the bites fixture changed: %r is gone" % old)
        return self.GOOD_PBX.replace(old, new)

    def test_e_bites_on_each_missing_or_wrong_piece_of_the_project(self):
        cases = {
            "no watch target": self._mutated("\t\tAA30 /* NostromoWatch */ = {", "\t\tAA30 /* NostromoWatchX */ = {"),
            "not an application": self._mutated(
                'productReference = AA02 /* NostromoWatch.app */;\n\t\t\tproductType = "com.apple.product-type.application";',
                'productReference = AA02 /* NostromoWatch.app */;\n\t\t\tproductType = "com.apple.product-type.watchkit2-extension";'),
            "wrong sdk": self._mutated("SDKROOT = watchos;", "SDKROOT = iphoneos;"),
            "wrong deployment target": self._mutated("WATCHOS_DEPLOYMENT_TARGET = 11.0;", "WATCHOS_DEPLOYMENT_TARGET = 10.0;"),
            "no deployment target": self._mutated("\t\t\t\tWATCHOS_DEPLOYMENT_TARGET = 11.0;\n", ""),
            "no embed phase": self._mutated("/* Embed Watch Content */ = {", "/* Embed Something Else */ = {"),
            "wrong dstPath": self._mutated('"$(CONTENTS_FOLDER_PATH)/Watch"', '"$(CONTENTS_FOLDER_PATH)/PlugIns"'),
            "phase does not list the watch app": self._mutated(
                "\t\t\t\tAA01 /* NostromoWatch.app in Embed Watch Content */,\n\t\t\t);\n\t\t\tname", "\t\t\t);\n\t\t\tname"),
            "phase not on the Nostromo target": self._mutated("\t\t\t\tAA03 /* Embed Watch Content */,\n\t\t\t);\n\t\t\tdependencies = (\n\t\t\t\tAA12",
                                                                "\t\t\t);\n\t\t\tdependencies = (\n\t\t\t\tAA12"),
            "no dependency": self._mutated("\t\t\t\tAA12 /* PBXTargetDependency */,\n", ""),
            "dependency on another target": self._mutated("target = AA30 /* NostromoWatch */;", "target = AA99 /* Other */;"),
            "conflict start": self._mutated("// !$*UTF8*$!\n", "// !$*UTF8*$!\n<<<<<<< HEAD\n"),
            "conflict middle": self._mutated("// !$*UTF8*$!\n", "// !$*UTF8*$!\n=======\n"),
            "conflict end": self._mutated("// !$*UTF8*$!\n", "// !$*UTF8*$!\n>>>>>>> main\n"),
        }
        for label, text in cases.items():
            with self.subTest(label=label):
                self.assertTrue(project_violations(text), label)

    def test_e_a_row_of_equals_signs_inside_a_line_is_not_a_conflict_marker(self):
        self.assertEqual(project_violations(self._mutated("// !$*UTF8*$!\n", "// !$*UTF8*$!\n// a ======= b\n")), [])

    def test_e_bites_when_the_scheme_is_missing(self):
        self.assertEqual(scheme_violations(True), [])
        self.assertTrue(scheme_violations(False))

    def test_f_bites_without_a_keychain_group_or_a_watch_app_group(self):
        good = {"keychain-access-groups": ["$(AppIdentifierPrefix)app.nostromo.watch"],
                "com.apple.security.application-groups": ["group.app.nostromo.watch"]}
        self.assertEqual(entitlements_violations(good), [])
        self.assertTrue(entitlements_violations({k: v for k, v in good.items() if k != "keychain-access-groups"}))
        self.assertTrue(entitlements_violations({**good, "keychain-access-groups": []}))
        self.assertTrue(entitlements_violations({k: v for k, v in good.items() if k != "com.apple.security.application-groups"}))
        self.assertTrue(entitlements_violations({**good, "com.apple.security.application-groups": ["group.app.nostromo"]}))
        self.assertTrue(entitlements_violations({**good, "com.apple.security.application-groups": []}))

    READ_ONLY_LIST = (
        'struct V: View {\n'
        '  // never .send( here, and no Button { transport.send(x) }\n'
        '  var body: some View {\n'
        '    List { NavigationLink("Button .send(") { Text("x") } }.buttonStyle(.plain)\n'
        '    Button(WatchPairingCopy.pairWithPhone) { pairing.acknowledgeRemoved() }\n'
        '  }\n}\n')

    def test_h_accepts_a_read_only_list_with_the_removed_screens_button(self):
        self.assertEqual(list_send_violations("L.swift", self.READ_ONLY_LIST), [])

    def test_h_bites_on_each_way_of_sending_or_acting(self):
        for snippet in ("let c: DeviceActClient", "let s: DeviceActStore?", "transport.send(message)",
                        "session.sendMessage(m, replyHandler: nil)", "session.transferUserInfo(m)",
                        "try session.updateApplicationContext(m)", "row.swipeActions { x }",
                        "row.onTapGesture { x() }", "row.onLongPressGesture { x() }",
                        "row.gesture(TapGesture().onEnded { x() })",
                        'Button("Deny") { model.deny(row) }', 'Button("Deny", action: model.deny)',
                        "Button(action: { model.deny(row) }) { Text(row) }",
                        'Button(role: .destructive) { model.deny(row) } label: { Text("x") }',
                        "Button {\n  pairing.acknowledgeRemoved()\n  model.deny(row)\n} label: { Text(row) }"):
            with self.subTest(snippet=snippet):
                self.assertTrue(list_send_violations("L.swift", self.READ_ONLY_LIST + snippet + "\n"), snippet)

    def test_i_bites_when_redaction_is_not_read_or_only_mentioned_in_a_comment(self):
        good = ("@Environment(\\.redactionReasons) private var reasons\n"
                "let hidden = reasons.contains(.privacy)\n")
        self.assertEqual(redaction_violations([good]), [])
        self.assertTrue(redaction_violations(["// redactionReasons .privacy\nlet x = 1\n"]))
        self.assertTrue(redaction_violations([good.replace(".contains(.privacy)", ".isEmpty")]))
        self.assertTrue(redaction_violations(["Text(label).privacySensitive()\n"]))

    def test_j_bites_on_each_way_of_acting_and_ignores_comments(self):
        clean = ('import WidgetKit\n// no AppIntent, no Toggle(\nstruct V: View { var body: some View { Text("Toggle") } }\n')
        self.assertEqual(widget_action_violations("W.swift", clean), [])
        for snippet in ("import AppIntents", "struct Deny: AppIntent {}", "struct C: WidgetConfigurationIntent, AppIntent {}",
                        "AppIntentConfiguration(kind: k) {}", "Button(intent: Deny()) { Text(x) }",
                        "Button(role: .destructive, intent: Deny()) { x }", "Toggle(isOn: on) { x }",
                        "Toggle(\"x\", isOn: on, intent: i)"):
            with self.subTest(snippet=snippet):
                self.assertTrue(widget_action_violations("W.swift", clean + snippet + "\n"), snippet)

    def test_j_bites_on_each_way_of_naming_somebody(self):
        clean = ('// never .host or a roster\nlet s = WidgetSummary.read(from: d)\n'
                 'let t = Text(state.text ?? "").accessibilityLabel(state.accessibilityLabel)\n'
                 'let report = 1\n')
        self.assertEqual(widget_name_violations("W.swift", clean), [])
        for snippet in ("let x: WatchNeedsYou?", "let c = WatchSnapshotContent(frames: f)", "var r = HostRoster()",
                        'let f = "roster.json"; let roster = 1', "let i: PushWaitingItemWire", "Text(row.host)",
                        'Text("\\(row.label)")', "let repo = x", "let r: Repository", "Text(job.repoName)"):
            with self.subTest(snippet=snippet):
                self.assertTrue(widget_name_violations("W.swift", clean + snippet + "\n"), snippet)

    def test_k_bites_when_any_required_piece_is_missing_or_only_a_comment(self):
        good = ("let s = WidgetSummary.read(from: d); let c = ComplicationState.make(s, now: n)\n"
                "m.widgetAccentable()\nv.widgetURL(u)\n"
                ".supportedFamilies([.accessoryCircular, .accessoryCorner, .accessoryInline, .accessoryRectangular])\n")
        self.assertEqual(widget_offer_violations([good]), [])
        for need in WIDGET_REQUIRED:
            with self.subTest(need=need):
                gone = good.replace(need, ".other(")
                self.assertEqual(len(widget_offer_violations([gone + "// " + need + "\n"])), 1, need)

    GOOD_WIDGET_PBX = (
        "{\n\tobjects = {\n"
        "\t\tBB03 /* Embed Foundation Extensions */ = {\n\t\t\tisa = PBXCopyFilesBuildPhase;\n"
        "\t\t\tdstPath = \"\";\n\t\t\tdstSubfolderSpec = 13;\n\t\t\tfiles = (\n"
        "\t\t\t\tBB01 /* NostromoWatchWidgets.appex in Embed Foundation Extensions */,\n\t\t\t);\n\t\t};\n"
        "\t\tBB10 /* NostromoWatch */ = {\n\t\t\tisa = PBXNativeTarget;\n"
        "\t\t\tbuildPhases = (\n\t\t\t\tBB03 /* Embed Foundation Extensions */,\n\t\t\t);\n"
        "\t\t\tdependencies = (\n\t\t\t\tBB12 /* PBXTargetDependency */,\n\t\t\t);\n\t\t};\n"
        "\t\tBB20 /* NostromoWatchWidgets */ = {\n\t\t\tisa = PBXNativeTarget;\n"
        "\t\t\tbuildConfigurationList = BB21 /* list */;\n"
        "\t\t\tproductType = \"com.apple.product-type.app-extension\";\n\t\t};\n"
        "\t\tBB12 /* PBXTargetDependency */ = {\n\t\t\tisa = PBXTargetDependency;\n"
        "\t\t\ttarget = BB20 /* NostromoWatchWidgets */;\n\t\t};\n"
        "\t\tBB21 /* list */ = {\n\t\t\tisa = XCConfigurationList;\n"
        "\t\t\tbuildConfigurations = (\n\t\t\t\tBB22 /* Debug */,\n\t\t\t);\n\t\t};\n"
        "\t\tBB22 /* Debug */ = {\n\t\t\tisa = XCBuildConfiguration;\n\t\t\tbuildSettings = {\n"
        "\t\t\t\tCODE_SIGN_ENTITLEMENTS = NostromoWatchWidgets/NostromoWatchWidgets.entitlements;\n"
        "\t\t\t\tPRODUCT_BUNDLE_IDENTIFIER = \"$(APP_BUNDLE_IDENTIFIER).watchkitapp.widgets\";\n"
        "\t\t\t\tSDKROOT = watchos;\n\t\t\t\tWATCHOS_DEPLOYMENT_TARGET = 11.0;\n\t\t\t};\n\t\t};\n"
        "\t};\n}\n")

    def test_l_accepts_an_embedded_widget_and_bites_on_each_wrong_piece(self):
        good = self.GOOD_WIDGET_PBX
        self.assertEqual(widget_project_violations(good), [])
        for old, new in (("BB20 /* NostromoWatchWidgets */ = {", "BB20 /* Other */ = {"),
                         ("product-type.app-extension", "product-type.application"),
                         ("SDKROOT = watchos;", "SDKROOT = iphoneos;"),
                         ("TARGET = 11.0;", "TARGET = 10.0;"),
                         (".watchkitapp.widgets", ".widgets"),
                         ("CODE_SIGN_ENTITLEMENTS", "OTHER"),
                         ("dstSubfolderSpec = 13;", "dstSubfolderSpec = 16;"),
                         ("\t\t\t\tBB03 /* Embed Foundation Extensions */,\n", ""),
                         ("\t\t\t\tBB12 /* PBXTargetDependency */,\n", ""),
                         ("target = BB20 ", "target = BB99 ")):
            with self.subTest(old=old):
                self.assertIn(old, good)
                self.assertTrue(widget_project_violations(good.replace(old, new)), old)

    def test_l_bites_on_the_wrong_app_group_or_extension_point(self):
        group = "com.apple.security.application-groups"
        self.assertEqual(widget_entitlements_violations({group: [WATCH_APP_GROUP]}), [])
        self.assertTrue(widget_entitlements_violations({group: ["group.com.hammer.nostromo.ios"]}))
        self.assertTrue(widget_entitlements_violations({}))
        point = {"NSExtension": {"NSExtensionPointIdentifier": "com.apple.widgetkit-extension"}}
        self.assertEqual(widget_plist_violations(point), [])
        self.assertTrue(widget_plist_violations({}))
        self.assertTrue(widget_plist_violations({"NSExtension": {"NSExtensionPointIdentifier": "com.apple.usernotifications.service"}}))

    def test_m_accepts_a_wired_wake_and_bites_on_each_missing_piece(self):
        watch = {
            "NostromoWatchApp.swift": "scene.backgroundTask(.watchConnectivity) { await m.connectivityWake() }",
            "WatchAppModel.swift": "func connectivityWake() async { await session.connectivityWake() }\n"
                                   "func woken() { session.woken() }",
            "PhoneRelay.swift": "var hasContentPending: Bool { false }\nif WatchNudge.isWake(m) {}",
        }
        phone = {
            "WatchLink.swift": "for t in s.outstandingUserInfoTransfers where WatchNudge.isWake(t.userInfo) {}\n"
                               "s.transferCurrentComplicationUserInfo(m)\ns.transferUserInfo(m)\n"
                               "let at = n.snapshotRequested()\nn.snapshotDelivered(askedAt: at)",
            "AppSession.swift": "push.waitingChanged.sink {}\n"
                                "func unpair() async { watchNudger?.reset() }\n"
                                "private func handleNotPaired() { watchNudger?.reset() }",
        }
        self.assertEqual(watch_wake_violations(watch, phone), [])

        def broken(side, name, old, new):
            sides = {"watch": dict(watch), "phone": dict(phone)}
            self.assertIn(old, sides[side][name])
            sides[side][name] = sides[side][name].replace(old, new, 1)
            return watch_wake_violations(sides["watch"], sides["phone"])

        for side, name, old in (
                ("watch", "NostromoWatchApp.swift", ".backgroundTask(.watchConnectivity)"),
                ("watch", "PhoneRelay.swift", "var hasContentPending"),
                ("watch", "PhoneRelay.swift", "WatchNudge.isWake("),
                ("watch", "WatchAppModel.swift", "session.woken("),
                ("phone", "WatchLink.swift", "outstandingUserInfoTransfers"),
                ("phone", "WatchLink.swift", "WatchNudge.isWake"),
                ("phone", "WatchLink.swift", "transferCurrentComplicationUserInfo("),
                ("phone", "WatchLink.swift", "s.transferUserInfo("),
                ("phone", "WatchLink.swift", ".snapshotRequested("),
                ("phone", "WatchLink.swift", ".snapshotDelivered("),
                ("phone", "AppSession.swift", ".waitingChanged")):
            self.assertEqual(len(broken(side, name, old, "nothing")), 1, old)
            self.assertEqual(len(broken(side, name, old, "// " + old + "\n")), 1, "only a comment: " + old)

        for func in ("func unpair() async { ", "private func handleNotPaired() { "):
            bad = broken("phone", "AppSession.swift", func + "watchNudger?.reset()", func)
            self.assertEqual(len(bad), 1, func)

    def test_the_comment_stripper_keeps_strings_whole(self):
        code = strip_comments('let u = "https://x" // note\n/* gone */ let v = 1\n')
        self.assertIn('"https://x"', code)
        self.assertNotIn("note", code)
        self.assertNotIn("gone", code)


class SuiteNeverSkipsTests(unittest.TestCase):
    """Source-level guard (via ast) that this module defines no skip decorator and makes no skipTest call."""

    def test_this_module_defines_no_skip_decorator_or_skiptest_call(self):
        tree = ast.parse(_read(__file__))
        for node in ast.walk(tree):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                for dec in node.decorator_list:
                    self.assertNotIn("skip", ast.dump(dec).lower(), node.name)
            if isinstance(node, ast.Call):
                name = getattr(node.func, "attr", None) or getattr(node.func, "id", None)
                self.assertNotEqual(name, "skipTest", "a skipTest(...) call was found")


if __name__ == "__main__":
    unittest.main()
