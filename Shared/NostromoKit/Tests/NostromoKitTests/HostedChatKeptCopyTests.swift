// NostromoKit — HostedChatKeptCopyTests.swift
//
// The sentence the held view shows for each reason a Mac keeps a focus, and the second sentence that
// appears only when the focus can be shared from the Mac.

import XCTest
@testable import NostromoKit

final class HostedChatKeptCopyTests: XCTestCase {

    private let expected: [(KeptReason, String)] = [
        (.remoteShell, "Kept on Kobe: it followed a remote shell."),
        (.propagated, "Kept on Kobe: it got text from a session kept on Kobe."),
        (.workItem, "Kept on Kobe: it started from a Teri work item."),
        (.seeded, "Kept on Kobe: it started with context from another session."),
        (.resumedSensitive, "Kept on Kobe: it was resumed from a conversation kept on Kobe."),
        (.recordRecovery, "Kept on Kobe: it was marked while Nostromo recovered lost records."),
        (.noReasonRecorded, "Kept on Kobe: it was marked before Nostromo recorded reasons."),
        (.keptByYou, "Kept on Kobe: you chose to keep it there."),
        (.hostNotSharing, "Kept on Kobe: Kobe doesn't share transcripts."),
        (.sensitiveListUnreadable, "Kept on Kobe: Kobe can't read its list of sensitive sessions."),
        (.sharingChoicesUnreadable, "Kept on Kobe: Kobe can't read its list of sharing choices."),
        (.unknown, "This focus stays on Kobe."),
    ]
    private let share = "You can share it from this session on Kobe."

    func testEveryReasonHasItsSentenceAndNoShareLineWhenNotShareable() {
        for (reason, text) in expected {
            XCTAssertEqual(HostedChatCopy.kept("Kobe", AttachKept(reason: reason, shareable: false)), text)
            let lines = HostedChatCopy.heldLines("Kobe", AttachKept(reason: reason, shareable: false))
            XCTAssertEqual(lines.first, text)
            XCTAssertNil(lines.second)
        }
    }

    func testEveryReasonGainsTheShareSentenceWhenShareable() {
        for (reason, text) in expected {
            XCTAssertEqual(HostedChatCopy.kept("Kobe", AttachKept(reason: reason, shareable: true)), text + " " + share)
            let lines = HostedChatCopy.heldLines("Kobe", AttachKept(reason: reason, shareable: true))
            XCTAssertEqual(lines.first, text)
            XCTAssertEqual(lines.second, share)
        }
    }

    func testNoKeptIsExactlyTheOldSentence() {
        let lines = HostedChatCopy.heldLines("Kobe", nil)
        XCTAssertEqual(lines.first, "This focus stays on Kobe.")
        XCTAssertNil(lines.second)
    }

    func testTheCopyOffersNoActionVerb() {
        for (reason, _) in expected {
            let text = HostedChatCopy.kept("Kobe", AttachKept(reason: reason, shareable: true)).lowercased()
            XCTAssertFalse(text.contains("tap"), text)
            XCTAssertFalse(text.contains("button"), text)
        }
    }
}
