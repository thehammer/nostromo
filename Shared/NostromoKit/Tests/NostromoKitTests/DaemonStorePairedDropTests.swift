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

    /// Lists `tags`, gives each a layout and a pane, and attaches a view to `tag`'s transcript.
    private func populate(_ store: DaemonStore, _ transport: ChatFakeTransport, tags: [String]) async -> TranscriptStore {
        await deliver(.focusListResp(tags.map(meta)), to: transport)
        for t in tags {
            await deliver(.focusLayout(tag: t, tree: tree, focusedPane: nil), to: transport)
            await deliver(.paneContent(tag: t, paneId: "a", content: .text("x"), freshness: nil, address: nil),
                          to: transport)
        }
        let transcript = store.transcriptStore(for: tag)
        transcript.attach(tag: tag, agentName: "cody", viewName: "View")
        await pump()
        return transcript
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
        XCTAssertNil(store.activityModels[tag])
        XCTAssertTrue(transcript.turns.isEmpty)
        XCTAssertEqual(transcript.held, TranscriptHeld(kept: AttachKept(reason: .workItem, shareable: false)))
        XCTAssertNotNil(store.focusLayouts[other], "another focus's layout is untouched")
        XCTAssertNotNil(store.focusRegionStates[other])
        XCTAssertNotNil(store.focuses[tag], "the focus itself stays in the registry")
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
        let transcript = await populate(store, transport, tags: [tag])

        await deliver(.error("requires_secure_connection: session_attach"), to: transport)

        XCTAssertNil(store.focusLayouts[tag])
        XCTAssertNil(store.focusRegionStates[tag])
        XCTAssertEqual(transcript.held, TranscriptHeld(kept: nil))
    }

    // MARK: - Leaving and returning to the list

    func testAFocusThatLeavesTheListIsDroppedAndHeldWithNoReason() async {
        let (store, transport) = await makeStore()
        let transcript = await populate(store, transport, tags: [tag, other])

        await deliver(.focusListResp([meta(other)]), to: transport)

        XCTAssertNil(store.focusLayouts[tag])
        XCTAssertNil(store.focusRegionStates[tag])
        XCTAssertNil(store.activityModels[tag])
        XCTAssertEqual(transcript.held, TranscriptHeld(kept: nil))
        XCTAssertNotNil(store.focusLayouts[other])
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
}
