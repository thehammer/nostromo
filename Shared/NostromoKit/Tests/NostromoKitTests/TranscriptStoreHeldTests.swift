// NostromoKit — TranscriptStoreHeldTests.swift
//
// A paired phone reading a session hosted on the primary itself (Tokyo, or a Mac) is told, when the
// session may not be read, with the typed `session_attach_refused` (reason `stays_on_host`, host
// absent). `TranscriptStore` is the store behind that read: after `attach(tag:...)` it shows a held
// state instead of an empty transcript that never fills.
//
//   * a refusal for this tag from the primary (no host) makes the store `held`, with the reason the
//     primary gave (or none), and drops any turns an earlier snapshot loaded;
//   * the primary has no Keep or Share: whatever `shareable` the frame says, the stored value is false;
//   * a refusal for another tag, or from a satellite (a host), is not this store's business;
//   * an older daemon says the same thing as a generic `requires_secure_connection` error: it holds
//     the store before any snapshot and is ignored once a snapshot has arrived;
//   * a held store whose view attaches again asks again, and a snapshot then clears the hold;
//   * the held view's copy has no share line for a primary's refusal.
//
// The store's sink hops to the main run loop, so each helper lets the main loop turn before reading.

import XCTest
import Combine
@testable import NostromoKit

@MainActor
final class TranscriptStoreHeldTests: XCTestCase {

    private let tag = "cody-1"

    private func makeStore() -> (TranscriptStore, ChatFakeTransport) {
        let transport = ChatFakeTransport()
        let store = TranscriptStore(client: transport)
        store.attach(tag: tag, agentName: "cody", viewName: "View")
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

    private func refusal(tag: String? = nil, host: String? = nil, kept: String? = nil) -> String {
        let hostPart = host.map { #","host":"\#($0)""# } ?? ""
        let keptPart = kept.map { #","kept":\#($0)"# } ?? ""
        return #"{"type":"session_attach_refused","tag":"\#(tag ?? self.tag)"\#(hostPart),"reason":"stays_on_host"\#(keptPart)}"#
    }

    private let workItem = #"{"reason":"work_item","shareable":false}"#

    private func snapshot(ids: [String]) -> String {
        ChatFrames.snapshot(host: nil, tag: tag, turns: ids.map { ChatFrames.turn($0) })
    }

    // MARK: - A refusal from the primary

    func testARefusalFromThePrimaryHoldsTheStoreWithItsReason() async {
        let (store, transport) = makeStore()
        XCTAssertNil(store.held)

        await deliver(refusal(kept: workItem), to: transport)

        XCTAssertEqual(store.held, TranscriptHeld(kept: AttachKept(reason: .workItem, shareable: false)))
        XCTAssertTrue(store.turns.isEmpty)
    }

    func testARefusalDropsTheTurnsAnEarlierSnapshotLoaded() async {
        let (store, transport) = makeStore()
        await deliver(snapshot(ids: ["t1", "t2"]), to: transport)
        XCTAssertEqual(store.turns.map(\.id), ["t1", "t2"])

        await deliver(refusal(kept: workItem), to: transport)

        XCTAssertEqual(store.held, TranscriptHeld(kept: AttachKept(reason: .workItem, shareable: false)))
        XCTAssertTrue(store.turns.isEmpty, "a session that became held shows none of what it showed")
    }

    func testThePrimaryHasNoShareSoAShareableRefusalIsStoredAsNotShareable() async {
        let (store, transport) = makeStore()

        await deliver(refusal(kept: #"{"reason":"kept_by_you","shareable":true}"#), to: transport)

        XCTAssertEqual(store.held?.kept?.reason, .keptByYou)
        XCTAssertEqual(store.held?.kept?.shareable, false)
    }

    func testARefusalWithNoReasonHoldsTheStoreWithNoReason() async {
        let (store, transport) = makeStore()

        await deliver(refusal(), to: transport)

        XCTAssertEqual(store.held, TranscriptHeld(kept: nil))
    }

    // MARK: - Refusals that are not this store's

    func testARefusalForAnotherTagIsIgnored() async {
        let (store, transport) = makeStore()

        await deliver(refusal(tag: "cody-2", kept: workItem), to: transport)

        XCTAssertNil(store.held)
    }

    func testARefusalFromASatelliteIsIgnored() async {
        let (store, transport) = makeStore()

        await deliver(refusal(host: "studio", kept: workItem), to: transport)

        XCTAssertNil(store.held, "a satellite's refusal belongs to the hosted chat, not to the primary's own")
    }

    // MARK: - An older daemon's generic refusal

    func testALegacyGenericRefusalBeforeAnySnapshotHoldsTheStoreWithNoReason() async {
        let (store, transport) = makeStore()

        await deliver(#"{"type":"error","message":"requires_secure_connection: session_attach"}"#, to: transport)

        XCTAssertEqual(store.held, TranscriptHeld(kept: nil))
    }

    func testALegacyGenericRefusalAfterASnapshotIsIgnored() async {
        let (store, transport) = makeStore()
        await deliver(snapshot(ids: ["t1"]), to: transport)

        await deliver(#"{"type":"error","message":"requires_secure_connection: session_send"}"#, to: transport)

        XCTAssertNil(store.held, "a refused send on a readable chat does not hold it")
        XCTAssertEqual(store.turns.map(\.id), ["t1"])
    }

    // MARK: - Asking again

    func testAHeldStoreThatIsAttachedAgainAsksAgainAndASnapshotClearsTheHold() async {
        let (store, transport) = makeStore()
        await deliver(refusal(kept: workItem), to: transport)
        XCTAssertNotNil(store.held)
        let before = transport.sends("session_attach").count

        store.attach(tag: tag, agentName: "cody", viewName: "View")
        await pump()

        XCTAssertEqual(transport.sends("session_attach").count, before + 1,
                       "a held store asks the primary again")
        XCTAssertEqual(transport.sends("session_attach").last?["tag"] as? String, tag)

        await deliver(snapshot(ids: ["t1"]), to: transport)

        XCTAssertNil(store.held)
        XCTAssertEqual(store.turns.map(\.id), ["t1"])
    }

    // MARK: - Wording

    func testAPrimaryRefusalsCopyHasTheReasonAndNoShareLine() async {
        let (store, transport) = makeStore()
        await deliver(refusal(kept: workItem), to: transport)

        let lines = HostedChatCopy.heldLines("This Mac", store.held?.kept)

        XCTAssertNil(lines.second)
        XCTAssertEqual(lines.first, "Kept on This Mac: it started from a Teri work item.")
        XCTAssertEqual(
            HostedChatCopy.heldLines("This Mac", TranscriptHeld(kept: AttachKept(reason: .workItem, shareable: false)).kept).second,
            nil
        )
    }
}
