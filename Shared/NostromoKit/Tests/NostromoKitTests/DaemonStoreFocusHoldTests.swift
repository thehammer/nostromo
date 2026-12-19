// NostromoKit — DaemonStoreFocusHoldTests.swift
//
// The store's hold on an agent's show (one focus screen, decision 16) and its record of which focus
// screens were opened this run (decision 7): a held `focusLayout` leaves the frontmost tab and marks the
// named pane unread; releasing the hold lets the next show move it; a wipe or a refusal resets both.

import XCTest
import Combine
@testable import NostromoKit

@MainActor
final class DaemonStoreFocusHoldTests: XCTestCase {

    private let tag = "t"
    private let other = "u"
    private var suite = ""
    private var defaults: UserDefaults!

    override func setUp() {
        suite = "DaemonStoreFocusHoldTests-\(UUID().uuidString)"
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

    private func deliver(_ msg: ServerMsg, to transport: ChatFakeTransport) async {
        transport.frames.send(HostedServerMsg(host: nil, msg: msg))
        await pump()
    }

    private let tree = PaneTree.tabs(children: [.leaf(paneId: "repl"), .leaf(paneId: "a"), .leaf(paneId: "b")],
                                     labels: ["Chat", "A", "B"], active: 0, region: nil)
    private let region = FocusRegionState.compactRegion
    private let panes = ["repl", "a", "b"]

    private func front(_ store: DaemonStore, _ tag: String) -> String? {
        store.focusRegionStates[tag]?.frontmostPane(for: region, available: panes, fallback: "repl")
    }

    private func unread(_ store: DaemonStore, _ pane: String, tag: String) -> Bool {
        store.focusRegionStates[tag]?.isUnread(paneId: pane, regionPath: region, contentVersion: 0) ?? false
    }

    private func meta(_ tag: String) -> FocusMeta {
        FocusMeta(tag: tag, displayName: tag, agentName: "cody", projectName: nil, org: nil,
                  isBuiltIn: false, sessionSummary: nil)
    }

    private func showing(_ store: DaemonStore, _ transport: ChatFakeTransport, tag: String) async {
        await deliver(.focusLayout(tag: tag, tree: tree, focusedPane: nil), to: transport)
        store.selectPane(tag: tag, regionPath: region, paneId: "repl")
    }

    // MARK: - The hold

    func testAHeldShowLeavesTheFrontmostTabAndMarksTheNamedPaneUnread() async {
        let (store, transport) = await makeStore()
        await showing(store, transport, tag: tag)
        store.setFocusHold(tag: tag, holding: true)

        await deliver(.focusLayout(tag: tag, tree: tree, focusedPane: "b"), to: transport)

        XCTAssertEqual(front(store, tag), "repl")
        XCTAssertTrue(unread(store, "b", tag: tag))
    }

    func testReleasingTheHoldLetsTheNextShowMoveTheTab() async {
        let (store, transport) = await makeStore()
        await showing(store, transport, tag: tag)
        store.setFocusHold(tag: tag, holding: true)
        await deliver(.focusLayout(tag: tag, tree: tree, focusedPane: "b"), to: transport)
        store.setFocusHold(tag: tag, holding: false)

        await deliver(.focusLayout(tag: tag, tree: tree, focusedPane: "a"), to: transport)

        XCTAssertEqual(front(store, tag), "a")
    }

    func testAHoldIsForOneFocusOnly() async {
        let (store, transport) = await makeStore()
        await showing(store, transport, tag: tag)
        await showing(store, transport, tag: other)
        store.setFocusHold(tag: tag, holding: true)

        await deliver(.focusLayout(tag: other, tree: tree, focusedPane: "b"), to: transport)

        XCTAssertEqual(front(store, other), "b")
    }

    // MARK: - Screens opened this run

    func testFocusScreenOpenedSaysFalseThenTrue() async {
        let (store, _) = await makeStore()
        XCTAssertFalse(store.focusScreenOpened(tag: tag))
        XCTAssertTrue(store.focusScreenOpened(tag: tag))
        XCTAssertFalse(store.focusScreenOpened(tag: other), "another focus is its own")
    }

    // MARK: - Resets

    /// A wiped store ignores later frames (so a held show cannot be observed afterwards): what a wipe
    /// resets is observable only for the record of opens.
    func testAWipeForgetsWhichFocusScreensWereOpened() async {
        let (store, transport) = await makeStore()
        await showing(store, transport, tag: tag)
        store.setFocusHold(tag: tag, holding: true)
        XCTAssertFalse(store.focusScreenOpened(tag: tag))
        XCTAssertTrue(store.focusScreenOpened(tag: tag))

        store.wipeAll()

        XCTAssertFalse(store.focusScreenOpened(tag: tag), "the record of an open does not survive a wipe")
    }

    func testARefusalResetsTheHoldAndTheOpenedRecordOfThatFocusOnly() async {
        let (store, transport) = await makeStore()
        await deliver(.focusListResp([meta(tag), meta(other)]), to: transport)
        await showing(store, transport, tag: tag)
        await showing(store, transport, tag: other)
        for t in [tag, other] {
            store.setFocusHold(tag: t, holding: true)
            _ = store.focusScreenOpened(tag: t)
        }

        store.transcriptStore(for: tag).attach(tag: tag, agentName: "cody", viewName: "View")
        await pump()
        await deliver(.sessionAttachRefused(tag: tag, reason: .staysOnHost, kept: nil), to: transport)

        XCTAssertFalse(store.focusScreenOpened(tag: tag), "the refused focus's record is gone")
        XCTAssertTrue(store.focusScreenOpened(tag: other), "another focus's is kept")
        await showing(store, transport, tag: tag)
        await deliver(.focusLayout(tag: tag, tree: tree, focusedPane: "b"), to: transport)
        XCTAssertEqual(front(store, tag), "b", "the refused focus's hold is gone")
        await deliver(.focusLayout(tag: other, tree: tree, focusedPane: "b"), to: transport)
        XCTAssertEqual(front(store, other), "repl", "another focus's hold is kept")
    }
}
