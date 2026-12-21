// NostromoKit — ComposerDraftIsolationTests.swift
//
// Typing must redraw only the composer: the draft text lives in its own `ComposerDraft` object, and
// `HostedChatActions` (which the whole chat observes) stays quiet on a keystroke.

import XCTest
import Combine
@testable import NostromoKit

@MainActor
final class ComposerDraftIsolationTests: XCTestCase {

    func testSettingDraftDoesNotPublishOnActionsButDoesOnComposerDraft() async {
        let actions = await ActRig(hasKey: true, deviceName: "Ada's iPhone").makeActions()
        var actionsFires = 0, draftFires = 0
        let a = actions.objectWillChange.sink { _ in actionsFires += 1 }
        let d = actions.composerDraft.objectWillChange.sink { _ in draftFires += 1 }

        actions.draft = "h"
        actions.draft = "hi"
        actions.composerDraft.text = "hi!"

        XCTAssertEqual(actionsFires, 0, "a keystroke must not redraw what observes the actions object")
        XCTAssertEqual(draftFires, 3)
        XCTAssertEqual(actions.draft, "hi!", "the plain property reads through to the composer's text")
        a.cancel(); d.cancel()
    }

    func testChatContentDoesNotReadTheDraft() throws {
        let root = #filePath.replacingOccurrences(of: "Shared/NostromoKit/Tests/NostromoKitTests/ComposerDraftIsolationTests.swift", with: "")
        let chat = try String(contentsOfFile: root + "iOS/Nostromo/Views/HostedChatView.swift", encoding: .utf8)
        let composer = try String(contentsOfFile: root + "iOS/Nostromo/Views/HostedChatComposer.swift", encoding: .utf8)
        XCTAssertFalse(chat.contains("actions.draft"), "HostedChatContent must not read the draft text")
        XCTAssertFalse(chat.contains("composerDraft.text"), "…nor the composer draft's text")
        XCTAssertFalse(chat.contains("outgoingText"), "…nor anything derived from it")
        XCTAssertFalse(composer.contains("actions.draft"), "the composer reads the draft object, not the actions forward")
        XCTAssertTrue(composer.contains("@ObservedObject var draft: ComposerDraft"))
    }
}
