// NostromoKit — TranscriptStoreListedTests.swift
//
// A focus that leaves the primary's focus list is held with no reason (`focusLeftList()`); when it is
// listed again and a view is attached, the store asks for it again (`focusListed()`) and keeps the held
// card until a snapshot answers.

import XCTest
import Combine
@testable import NostromoKit

@MainActor
final class TranscriptStoreListedTests: XCTestCase {

    private let tag = "cody-1"

    private func makeStore(attached: Bool = true) -> (TranscriptStore, ChatFakeTransport) {
        let transport = ChatFakeTransport()
        let store = TranscriptStore(client: transport)
        if attached { store.attach(tag: tag, agentName: "cody", viewName: "View") }
        return (store, transport)
    }

    private func pump() async {
        for _ in 0..<3 {
            await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
                RunLoop.main.perform { continuation.resume() }
            }
        }
    }

    private func deliver(_ json: String, to transport: ChatFakeTransport) async {
        transport.frames.send(ServerMsg.decodeHosted(from: Data(json.utf8)))
        await pump()
    }

    private func snapshot(ids: [String]) -> String {
        ChatFrames.snapshot(host: nil, tag: tag, turns: ids.map { ChatFrames.turn($0) })
    }

    func testLeavingTheListHoldsTheStoreWithNoReasonAndClearsTurns() async {
        let (store, transport) = makeStore()
        await deliver(snapshot(ids: ["t1"]), to: transport)

        store.focusLeftList()

        XCTAssertEqual(store.held, TranscriptHeld(kept: nil))
        XCTAssertTrue(store.turns.isEmpty)
    }

    func testLeavingTheListIsNotARefusalSoItCallsNoOwner() async {
        let (store, _) = makeStore()
        var heldTags: [String] = []
        store.onHeld = { heldTags.append($0) }

        store.focusLeftList()

        XCTAssertTrue(heldTags.isEmpty)
    }

    func testBeingListedAgainWithAViewAttachedAsksAgainAndKeepsTheHeldCardUntilASnapshot() async {
        let (store, transport) = makeStore()
        store.focusLeftList()
        let before = transport.sends("session_attach").count

        store.focusListed()
        await pump()

        XCTAssertEqual(transport.sends("session_attach").count, before + 1)
        XCTAssertEqual(transport.sends("session_attach").last?["tag"] as? String, tag)
        XCTAssertNotNil(store.held, "the held card stays until a snapshot answers")

        await deliver(snapshot(ids: ["t1"]), to: transport)

        XCTAssertNil(store.held)
        XCTAssertEqual(store.turns.map(\.id), ["t1"])
    }

    func testBeingListedAgainAsksOnlyOnce() async {
        let (store, transport) = makeStore()
        store.focusLeftList()
        store.focusListed()
        let after = transport.sends("session_attach").count

        store.focusListed()

        XCTAssertEqual(transport.sends("session_attach").count, after)
    }

    func testBeingListedAgainWithNoViewAttachedSendsNothing() async {
        let (store, transport) = makeStore(attached: false)
        store.focusLeftList()

        store.focusListed()

        XCTAssertTrue(transport.sends("session_attach").isEmpty)
    }

    func testListedWithoutHavingLeftSendsNothing() async {
        let (store, transport) = makeStore()
        await deliver(snapshot(ids: ["t1"]), to: transport)
        let before = transport.sends("session_attach").count

        store.focusListed()

        XCTAssertEqual(transport.sends("session_attach").count, before)
    }

    func testASnapshotClearsTheAbsenceSoALaterListingAsksNothing() async {
        let (store, transport) = makeStore()
        store.focusLeftList()
        await deliver(snapshot(ids: ["t1"]), to: transport)
        let before = transport.sends("session_attach").count

        store.focusListed()

        XCTAssertEqual(transport.sends("session_attach").count, before)
    }

    func testATypedRefusalAfterBeingListedAgainHoldsWithItsReason() async {
        let (store, transport) = makeStore()
        store.focusLeftList()
        store.focusListed()

        await deliver(#"{"type":"session_attach_refused","tag":"\#(tag)","reason":"stays_on_host","kept":{"reason":"kept_by_you","shareable":false}}"#,
                      to: transport)

        XCTAssertEqual(store.held, TranscriptHeld(kept: AttachKept(reason: .keptByYou, shareable: false)))
    }

    func testATypedRefusalCallsTheOwnerWithTheTag() async {
        let (store, transport) = makeStore()
        var heldTags: [String] = []
        store.onHeld = { heldTags.append($0) }

        await deliver(#"{"type":"session_attach_refused","tag":"\#(tag)","reason":"stays_on_host"}"#, to: transport)

        XCTAssertEqual(heldTags, [tag])
    }

    func testReturningAHeldFocusAsksAgainEvenAfterARefusalClearedTheAbsenceMark() async {
        let (store, transport) = makeStore()
        store.focusLeftList()
        await deliver(#"{"type":"session_attach_refused","tag":"\#(tag)","reason":"stays_on_host"}"#, to: transport)
        let before = transport.sends("session_attach").count

        store.focusListed()
        XCTAssertEqual(transport.sends("session_attach").count, before, "the mark is gone: focusListed asks nothing")

        store.focusReturned()

        XCTAssertEqual(transport.sends("session_attach").count, before + 1)
        XCTAssertNotNil(store.held, "the held card stays until a snapshot answers")
    }

    func testReturningAFocusThatIsNotHeldOrHasNoViewSendsNothing() async {
        let (store, transport) = makeStore()
        await deliver(snapshot(ids: ["t1"]), to: transport)
        let before = transport.sends("session_attach").count
        store.focusReturned()
        XCTAssertEqual(transport.sends("session_attach").count, before)

        let (detached, detachedTransport) = makeStore(attached: false)
        detached.focusLeftList()
        detached.focusReturned()
        XCTAssertTrue(detachedTransport.sends("session_attach").isEmpty)
    }
}
