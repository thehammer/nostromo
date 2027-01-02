#!/usr/bin/env python3
"""Source check for the Voice Probe spike: it cannot reach the network or Nostromo's keys and
pairing, and it signs nothing but its one test message. Stdlib only. Exits 1 with each violation."""

import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent

FORBIDDEN = [
    "URLSession", "URLRequest", "NWConnection", "import Network", "CFSocket", "WKWebView", "NostromoKit",
    # Nostromo's signing key and pairing items, under any prefix
    "nostromo.act-key", "nostromo.device",
    # access groups
    "kSecAttrAccessGroup", "keychain-access-groups",
    # app groups
    "application-groups", "APP_GROUP", "forSecurityApplicationGroupIdentifier", "suiteName",
    # entitlements
    "CODE_SIGN_ENTITLEMENTS",
    # URL schemes
    "CFBundleURLTypes", "CFBundleURLSchemes", "onOpenURL",
    # another way to sign, which the argument check below would not see
    "SecKeyCreateSignature",
]
MESSAGE = 'static let testMessage = Data("voice-probe test, not an action".utf8)'
SIGN_CALL = re.compile(r"(?:\.signature|\.sign)\s*\(\s*(?:for\s*:)?\s*([^)]*)\)")
ALLOWED_ARGUMENT = "ProbeKeys.testMessage"
SCANNED = {".swift", ".pbxproj", ".plist", ".xcconfig", ".xcscheme", ".entitlements"}


def violations(root):
    out = []
    files = [p for p in sorted(root.rglob("*")) if p.is_file() and p.suffix in SCANNED]
    if not any(p.suffix == ".swift" for p in files) or not any(p.suffix == ".pbxproj" for p in files):
        return ["found no Swift sources or no project; the check is reading the wrong place"]
    signs = messages = 0
    for path in files:
        name = path.relative_to(root).as_posix()
        if path.suffix == ".entitlements":
            out.append("%s: an entitlements file" % name)
        text = path.read_text(encoding="utf-8", errors="replace")
        for number, line in enumerate(text.splitlines(), 1):
            out += ["%s:%d: forbidden `%s`" % (name, number, word) for word in FORBIDDEN if word in line]
        if path.suffix != ".swift":
            continue
        messages += text.count(MESSAGE)
        if len(re.findall(r"\btestMessage\s*(?::[^=\n]*)?=(?!=)", text)) != text.count(MESSAGE):
            out.append("%s: testMessage is defined as something else" % name)
        for call in SIGN_CALL.finditer(text):
            signs += 1
            if call.group(1).strip() != ALLOWED_ARGUMENT:
                out.append("%s: a sign call takes `%s`, not %s" % (name, call.group(1).strip(), ALLOWED_ARGUMENT))
    if messages != 1:
        out.append("the test message constant must be defined exactly once, found %d" % messages)
    if not signs:
        out.append("found no sign call; the check is reading the wrong thing")
    return out


if __name__ == "__main__":
    found = violations(Path(sys.argv[1]) if len(sys.argv) > 1 else HERE)
    for line in found:
        print(line)
    print("check_probe: %s" % ("FAILED" if found else "OK"))
    sys.exit(1 if found else 0)
