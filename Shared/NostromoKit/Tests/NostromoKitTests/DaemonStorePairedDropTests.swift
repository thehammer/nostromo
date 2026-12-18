// NostromoKit — DaemonStorePairedDropTests.swift
//
// When the paired machine refuses a focus (typed refusal, or an older daemon's generic refusal) or the
// focus leaves its focus list, the phone drops that focus's layout, region state and activity and
// shows the held card; a focus that comes back is asked for again. A refusal stamped with another host
// is not the primary's and drops nothing.

import XCTest
import Combine
@testable import NostromoKit

@MainActor
final class DaemonStorePairedDropTests: XCTestCase {

    private let tag = "t"
    private let other = "u"
    private var suite = ""
    private var defaults: UserDefaults!

    override func setUp() {
        suite = "DaemonStorePairedDropTests-\(UUID().uuidString)"
        defaults = UserDefaults(suiteName: suite)!
    }

    override func tearDown() {
        defaults.removePersistentDomain(forName: suite)
        defaults = nil
    }

    private func pump() async {
        for _ in 0..<3 {
            await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
                RunLoop.main.perform { continuation.resume() }
            }
        }
    }

    private func makeStore() async -> (DaemonStore, ChatFakeTransport) {
        let transport = ChatFakeTransport()
        let store = DaemonStore(client: transport, scopeDefaults: defaults)
        await pump()
        transport.connectedSubject.send(true)
        await pump()
        return (store, transport)
    }

    private func deliver(_ msg: ServerMsg, host: String? = nil, to transport: ChatFakeTransport) async {
        transport.frames.send(HostedServerMsg(host: host, msg: msg))
        await pump()
    }

    private func meta(_ tag: String) -> FocusMeta {
        FocusMeta(tag: tag, displayName: tag, agentName: "cody", projectName: nil, org: nil,
                  isBuiltIn: false, sessionSummary: nil)
    }

    private let tree = PaneTree.split(direction: .horizontal, children: [
        .leaf(paneId: "repl"),
        .tabs(children: [.leaf(paneId: "a"), .leaf(paneId: "b")], labels: ["A", "B"], active: 0, region: nil),
    ], ratios: [0.5, 0.5])

    private func activityEvent(_ tag: String) -> ActivityEvent {
        ActivityEvent(ts: Date(timeIntervalSince1970: 0), agent: "cody", kind: "tool_use", summary: "x",
                      focusTag: tag, sessionId: nil, agentId: nil, agentType: nil, parentAgentId: nil,
                      toolName: nil, toolUseId: nil, cwd: nil, seq: nil)
    }

    /// Lists `tags`, gives each a layout, a pane, activity, a pending activity snapshot request, a saved
    /// scroll key and a drawn report, and attaches a view to `tag`'s transcript.
    private func populate(_ store: DaemonStore, _ transport: ChatFakeTransport, tags: [String]) async -> TranscriptStore {
        await deliver(.focusListResp(tags.map(meta)), to: transport)
        for t in tags {
            await deliver(.focusLayout(tag: t, tree: tree, focusedPane: nil), to: transport)
            await deliver(.paneContent(tag: t, paneId: "a", content: .text("x"), freshness: nil, address: nil),
                          to: transport)
            await deliver(.activity(activityEvent(t)), to: transport)
            store.requestActivitySnapshot(tag: t)
            store.setScrollKey(tag: t, paneId: "repl", key: 3)
            store.reportDescribedInterfaceDrawn(tag: t, paneId: "a", version: 1, errors: 0)
        }
        for t in tags {
            XCTAssertNotNil(store.activityModels[t], "the fixture fills activity for \(t)")
            XCTAssertTrue(store.pendingActivitySnapshotRequests.contains(t))
            XCTAssertEqual(store.scrollRestore(tag: t, paneId: "repl", visibleRange: nil), .scrollTo(target: 3))
        }
        let transcript = store.transcriptStore(for: tag)
        transcript.attach(tag: tag, agentName: "cody", viewName: "View")
        await pump()
        return transcript
    }

    /// What the phone held for `tag` is gone and what it held for `kept` is not: activity, the pending
    /// snapshot request, the saved scroll key, and the drawn report (seen as what a reconnect re-sends).
    /// Reconnects, which resets the store: call it last.
    private func assertDropped(_ tag: String, keptFor kept: String, store: DaemonStore,
                               transport: ChatFakeTransport, file: StaticString = #filePath, line: UInt = #line) async {
        XCTAssertNil(store.activityModels[tag], file: file, line: line)
        XCTAssertFalse(store.pendingActivitySnapshotRequests.contains(tag), file: file, line: line)
        XCTAssertEqual(store.scrollRestore(tag: tag, paneId: "repl", visibleRange: nil), .none, file: file, line: line)
        XCTAssertNotNil(store.activityModels[kept], file: file, line: line)
        XCTAssertTrue(store.pendingActivitySnapshotRequests.contains(kept), file: file, line: line)
        XCTAssertEqual(store.scrollRestore(tag: kept, paneId: "repl", visibleRange: nil), .scrollTo(target: 3),
                       file: file, line: line)
        let before = transport.sends("described_interface_drawn").count
        transport.connectedSubject.send(false)
        await pump()
        transport.connectedSubject.send(true)
        await pump()
        let resent = transport.sends("described_interface_drawn").dropFirst(before).compactMap { $0["tag"] as? String }
        XCTAssertEqual(resent, [kept], "a reconnect re-sends only the kept focus's drawn report", file: file, line: line)
    }

    private func refusal(kept: AttachKept? = nil) -> ServerMsg {
        .sessionAttachRefused(tag: tag, reason: .staysOnHost, kept: kept)
    }

    // MARK: - Refusals

    func testATypedRefusalFromThePrimaryDropsTheFocusAndKeepsTheReason() async {
        let (store, transport) = await makeStore()
        let transcript = await populate(store, transport, tags: [tag, other])
        XCTAssertNotNil(store.focusLayouts[tag])
        XCTAssertNotNil(store.focusRegionStates[tag])

        await deliver(refusal(kept: AttachKept(reason: .workItem, shareable: false)), to: transport)

        XCTAssertNil(store.focusLayouts[tag])
        XCTAssertNil(store.focusRegionStates[tag])
        XCTAssertTrue(transcript.turns.isEmpty)
        XCTAssertEqual(transcript.held, TranscriptHeld(kept: AttachKept(reason: .workItem, shareable: false)))
        XCTAssertNotNil(store.focusLayouts[other], "another focus's layout is untouched")
        XCTAssertNotNil(store.focusRegionStates[other])
        XCTAssertNotNil(store.focuses[tag], "the focus itself stays in the registry")
        await assertDropped(tag, keptFor: other, store: store, transport: transport)
    }

    func testARefusalStampedWithASatelliteHostChangesNothing() async {
        let (store, transport) = await makeStore()
        let transcript = await populate(store, transport, tags: [tag])

        await deliver(refusal(), host: "studio", to: transport)

        XCTAssertNotNil(store.focusLayouts[tag])
        XCTAssertNotNil(store.focusRegionStates[tag])
        XCTAssertNil(transcript.held)
    }

    func testAnOlderDaemonsSecureConnectionRefusalWhileAwaitingTheSnapshotAlsoDrops() async {
        let (store, transport) = await makeStore()
        let transcript = await populate(store, transport, tags: [tag, other])

        await deliver(.error("requires_secure_connection: session_attach"), to: transport)

        XCTAssertNil(store.focusLayouts[tag])
        XCTAssertNil(store.focusRegionStates[tag])
        XCTAssertEqual(transcript.held, TranscriptHeld(kept: nil))
        await assertDropped(tag, keptFor: other, store: store, transport: transport)
    }

    // MARK: - Leaving and returning to the list

    func testAFocusThatLeavesTheListIsDroppedAndHeldWithNoReason() async {
        let (store, transport) = await makeStore()
        let transcript = await populate(store, transport, tags: [tag, other])

        await deliver(.focusListResp([meta(other)]), to: transport)

        XCTAssertNil(store.focusLayouts[tag])
        XCTAssertNil(store.focusRegionStates[tag])
        XCTAssertEqual(transcript.held, TranscriptHeld(kept: nil))
        XCTAssertNotNil(store.focusLayouts[other])
        await assertDropped(tag, keptFor: other, store: store, transport: transport)
    }

    func testAFocusThatComesBackIsAskedForAgainAndASnapshotClearsTheHold() async {
        let (store, transport) = await makeStore()
        let transcript = await populate(store, transport, tags: [tag])
        await deliver(.focusListResp([]), to: transport)
        let before = transport.sends("session_attach").count

        await deliver(.focusListResp([meta(tag)]), to: transport)

        XCTAssertEqual(transport.sends("session_attach").count, before + 1)
        XCTAssertEqual(transport.sends("session_attach").last?["tag"] as? String, tag)
        XCTAssertNotNil(transcript.held)

        await deliver(.sessionTurns(tag: tag, turns: []), to: transport)

        XCTAssertNil(transcript.held)
    }

    func testAFocusThatComesBackWithNoViewAttachedSendsNoAttach() async {
        let (store, transport) = await makeStore()
        let transcript = await populate(store, transport, tags: [tag])
        transcript.detach()
        await pump()
        await deliver(.focusListResp([]), to: transport)
        let before = transport.sends("session_attach").count

        await deliver(.focusListResp([meta(tag)]), to: transport)

        XCTAssertEqual(transport.sends("session_attach").count, before)
    }

    func testALayoutThatArrivesAfterTheFocusIsSharedAgainRepopulates() async {
        let (store, transport) = await makeStore()
        _ = await populate(store, transport, tags: [tag])
        await deliver(.focusListResp([]), to: transport)
        XCTAssertNil(store.focusLayouts[tag])

        await deliver(.focusListResp([meta(tag)]), to: transport)
        await deliver(.focusLayout(tag: tag, tree: tree, focusedPane: nil), to: transport)

        XCTAssertNotNil(store.focusLayouts[tag])
    }

    func testAFocusRefusedWhileAbsentIsAskedForAgainWhenItIsListedAgain() async {
        let (store, transport) = await makeStore()
        let transcript = await populate(store, transport, tags: [tag])
        await deliver(.focusListResp([]), to: transport)
        // The view comes back while the focus is out of the list: it asks, and the primary refuses
        // (the focus is withheld), which holds the store and ends the absence mark.
        transcript.attach(tag: tag, agentName: "cody", viewName: "View")
        await pump()
        await deliver(refusal(kept: AttachKept(reason: .keptByYou, shareable: false)), to: transport)
        let before = transport.sends("session_attach").count

        await deliver(.focusListResp([meta(tag)]), to: transport)

        XCTAssertEqual(transport.sends("session_attach").count, before + 1)
        XCTAssertEqual(transport.sends("session_attach").last?["tag"] as? String, tag)
        XCTAssertNotNil(transcript.held, "the held card stays until a snapshot answers")

        await deliver(.sessionTurns(tag: tag, turns: []), to: transport)
        XCTAssertNil(transcript.held)
    }
}
