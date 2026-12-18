// Nostromo iOS — PerriLinkCopy.swift
//
// "Copy link" on a Perri row's menu: a pull request's public GitHub address, put on the pasteboard by the
// operator's own tap. Never a message, a note or anything the operator typed (the pasteboard policy in
// `tests/ios_policy/test_ios_act_view_rules.py` allows this one function and no other place but the
// outgoing message's own Copy).

import UIKit

enum PerriLinkCopy {
    static func copyLink(_ url: URL) {
        UIPasteboard.general.string = url.absoluteString
    }
}
