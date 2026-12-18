// NostromoKit — SessionActivityTrackerTests.swift
//
// The phone's per-(host, tag) activity state over the shared `FocusActivityModel`: baselines, unread,
// activity, problems, epochs, work hosts, looking, leave-pending, pruning, wipe. No clock anywhere.

import XCTest
import Combine
@testable import NostromoKit

@MainActor
final class SessionActivityTrackerTests: XCTestCase {
    private var suite = ""
    private var defaults: UserDefaults!
    private var store: SessionSeenStore!
    private var tracker: SessionActivityTracker!

    override func setUp() {
        super.setUp()
        suite = UUID().uuidString
        defaults = UserDefaults(suiteName: suite)!
        store = SessionSeenStore(defaults: defaults)
        tracker = SessionActivityTracker(store: store)
    }

    override func tearDown() {
        defaults.removePersistentDomain(forName: suite)
        super.tearDown()
    }

    private func entry(_ tag: String, turns: UInt64 = 0, messages: UInt64 = 0, problems: UInt64 = 0,
                       epoch: String = "e1", problem: ProblemKind? = nil) -> SessionActivityEntry {
        SessionActivityEntry(tag: tag, activity: FocusActivityCounters(
            epoch: epoch, turns: turns, messages: messages, problems: problems, lastProblem: problem))
    }

    private func key(_ tag: String, host: String = "") -> SessionKey { SessionKey(host: host, tag: tag) }

    func testFirstListBaselinesSilently() {
        tracker.ingest(host: "", entries: [entry("a", turns: 5, messages: 2)])
        XCTAssertEqual(tracker.state(for: key("a")), .none)
        XCTAssertEqual(store.marks(for: key("a")), FocusSeenMarks(epoch: "e1", turns: 5, messages: 2, problems: 0))
    }

    func testMessagesRiseIsUnread() {
        tracker.ingest(host: "", entries: [entry("a", messages: 1)])
        tracker.ingest(host: "", entries: [entry("a", turns: 3, messages: 3)])
        XCTAssertEqual(tracker.state(for: key("a")), .unread(count: 2))
        XCTAssertEqual(SessionRowMarker.make(state: tracker.state(for: key("a")), waitingForApproval: 0, available: true),
                       .bar(.full, unread: 2))
    }

    func testOnlyTurnsRiseIsActivity() {
        tracker.ingest(host: "", entries: [entry("a")])
        tracker.ingest(host: "", entries: [entry("a", turns: 2)])
        XCTAssertEqual(tracker.state(for: key("a")), .activity)
    }

    func testProblemBeatsUnreadWithAndWithoutKind() {
        tracker.ingest(host: "", entries: [entry("a"), entry("b")])
        tracker.ingest(host: "", entries: [entry("a", messages: 4, problems: 1, problem: .crashed),
                                           entry("b", messages: 1, problems: 1)])
        XCTAssertEqual(tracker.state(for: key("a")), .problem(.crashed))
        XCTAssertEqual(tracker.state(for: key("b")), .problem(nil))
    }

    func testNewEpochBaselines() {
        tracker.ingest(host: "", entries: [entry("a", messages: 5)])
        tracker.ingest(host: "", entries: [entry("a", messages: 1, epoch: "e2")])
        XCTAssertEqual(tracker.state(for: key("a")), .none)
        XCTAssertEqual(store.marks(for: key("a"))?.epoch, "e2")
        XCTAssertEqual(store.marks(for: key("a"))?.messages, 1)
    }

    func testCounterGoingDownInTheSameEpochBaselines() {
        tracker.ingest(host: "", entries: [entry("a", turns: 9, messages: 5)])
        tracker.ingest(host: "", entries: [entry("a", turns: 2, messages: 1)])
        XCTAssertEqual(tracker.state(for: key("a")), .none)
        XCTAssertEqual(store.marks(for: key("a"))?.messages, 1)
    }

    func testMissingFieldsShowNothingAndKeepEarlierMarks() {
        tracker.ingest(host: "", entries: [entry("a", messages: 2)])
        let before = store.marks(for: key("a"))
        tracker.ingest(host: "", entries: [SessionActivityEntry(tag: "a", activity: nil)])
        XCTAssertEqual(tracker.state(for: key("a")), .none)
        XCTAssertEqual(store.marks(for: key("a")), before)
    }

    func testWorkHostRowsShowNothingAndSaveNothing() {
        tracker.ingest(host: "work", entries: [SessionActivityEntry(tag: "a", activity: nil)])
        tracker.ingest(host: "work", entries: [SessionActivityEntry(tag: "a", activity: nil)])
        XCTAssertEqual(tracker.state(for: key("a", host: "work")), .none)
        XCTAssertTrue(store.keys.isEmpty)
    }

    func testSameTagOnTwoHostsIsIndependent() {
        tracker.ingest(host: "", entries: [entry("a")])
        tracker.ingest(host: "studio", entries: [entry("a")])
        tracker.ingest(host: "studio", entries: [entry("a", messages: 1)])
        XCTAssertEqual(tracker.state(for: key("a", host: "studio")), .unread(count: 1))
        XCTAssertEqual(tracker.state(for: key("a")), .none)
        XCTAssertEqual(store.marks(for: key("a"))?.messages, 0)
        XCTAssertEqual(store.marks(for: key("a", host: "studio"))?.messages, 0)
    }

    func testAListForOneHostLeavesAnotherHostsStatesAlone() {
        tracker.ingest(host: "", entries: [entry("a")])
        tracker.ingest(host: "", entries: [entry("a", messages: 1)])
        tracker.ingest(host: "studio", entries: [entry("a")])
        XCTAssertEqual(tracker.state(for: key("a")), .unread(count: 1))
        XCTAssertEqual(tracker.states.count, 1)
    }

    func testLookingCatchesUpAndFiresOnce() {
        var became: [SessionKey] = []
        tracker.onBecameSeen = { became.append($0) }
        tracker.ingest(host: "", entries: [entry("a")])
        tracker.ingest(host: "", entries: [entry("a", messages: 2)])
        let viewer = UUID()
        tracker.setLooking(viewer: viewer, at: key("a"))
        XCTAssertEqual(tracker.state(for: key("a")), .none)
        XCTAssertEqual(store.marks(for: key("a"))?.messages, 2)
        tracker.setLooking(viewer: viewer, at: key("a"))
        XCTAssertEqual(became, [key("a")])
    }

    func testCountersRisingWhileSeenStayNone() {
        let viewer = UUID()
        tracker.ingest(host: "", entries: [entry("a")])
        tracker.setLooking(viewer: viewer, at: key("a"))
        tracker.ingest(host: "", entries: [entry("a", turns: 4, messages: 3)])
        XCTAssertEqual(tracker.state(for: key("a")), .none)
    }

    func testLeavePendingAbsorbsTheNextListOnly() {
        var stopped: [SessionKey] = []
        tracker.onStoppedBeingSeen = { stopped.append($0) }
        let viewer = UUID()
        tracker.ingest(host: "", entries: [entry("a")])
        tracker.setLooking(viewer: viewer, at: key("a"))
        tracker.setLooking(viewer: viewer, at: nil)
        XCTAssertEqual(stopped, [key("a")])
        tracker.ingest(host: "", entries: [entry("a", messages: 1)])   // arrived while looking: absorbed
        XCTAssertEqual(tracker.state(for: key("a")), .none)
        tracker.ingest(host: "", entries: [entry("a", messages: 2)])
        XCTAssertEqual(tracker.state(for: key("a")), .unread(count: 1))
    }

    func testTwoViewersKeepItSeenUntilBothStop() {
        let one = UUID(), two = UUID()
        var stopped = 0
        tracker.onStoppedBeingSeen = { _ in stopped += 1 }
        tracker.ingest(host: "", entries: [entry("a")])
        tracker.setLooking(viewer: one, at: key("a"))
        tracker.setLooking(viewer: two, at: key("a"))
        tracker.setLooking(viewer: one, at: nil)
        XCTAssertEqual(stopped, 0)
        tracker.ingest(host: "", entries: [entry("a", messages: 1)])
        XCTAssertEqual(tracker.state(for: key("a")), .none)
        tracker.setLooking(viewer: two, at: nil)
        XCTAssertEqual(stopped, 1)
    }

    func testPruneLosesMarksAndReturnBaselinesSilently() {
        tracker.ingest(host: "", entries: [entry("a"), entry("b")])
        tracker.ingest(host: "", entries: [entry("b")])
        tracker.ingest(host: "", entries: [entry("b")])
        XCTAssertNil(store.marks(for: key("a")))
        tracker.ingest(host: "", entries: [entry("a", messages: 7), entry("b")])
        XCTAssertEqual(tracker.state(for: key("a")), .none)
        XCTAssertEqual(store.marks(for: key("a"))?.messages, 7)
    }

    func testWipeForgetsEverything() {
        tracker.ingest(host: "", entries: [entry("a")])
        tracker.ingest(host: "", entries: [entry("a", messages: 1)])
        tracker.wipe()
        XCTAssertTrue(tracker.states.isEmpty)
        XCTAssertTrue(store.keys.isEmpty)
        XCTAssertNil(defaults.object(forKey: SessionSeenStore.defaultsKey))
    }

    func testChangesFiresOnlyOnARealChange() {
        var fired = 0
        let sub = tracker.changes.sink { fired += 1 }
        tracker.ingest(host: "", entries: [entry("a")])
        tracker.ingest(host: "", entries: [entry("a")])
        XCTAssertEqual(fired, 0)
        tracker.ingest(host: "", entries: [entry("a", messages: 1)])
        XCTAssertEqual(fired, 1)
        tracker.ingest(host: "", entries: [entry("a", messages: 1)])
        XCTAssertEqual(fired, 1)
        sub.cancel()
    }

    func testOneMissedListKeepsTheMarks() {
        tracker.ingest(host: "", entries: [entry("a", messages: 1)])
        tracker.ingest(host: "", entries: [])
        XCTAssertNotNil(store.marks(for: key("a")), "one empty reply does not wipe")
        tracker.ingest(host: "", entries: [entry("a", messages: 3)])
        XCTAssertEqual(tracker.state(for: key("a")), .unread(count: 2), "and the marks still count")
    }

    func testTwoConsecutiveMissesPrune() {
        tracker.ingest(host: "", entries: [entry("a", messages: 1)])
        tracker.ingest(host: "", entries: [])
        tracker.ingest(host: "", entries: [])
        XCTAssertNil(store.marks(for: key("a")))
        tracker.ingest(host: "", entries: [entry("a", messages: 5)])
        XCTAssertEqual(tracker.state(for: key("a")), .none, "a first sight again: baselined silently")
    }

    func testReappearingResetsTheMissCount() {
        tracker.ingest(host: "", entries: [entry("a", messages: 1)])
        tracker.ingest(host: "", entries: [])
        tracker.ingest(host: "", entries: [entry("a", messages: 1)])
        tracker.ingest(host: "", entries: [])
        XCTAssertNotNil(store.marks(for: key("a")), "miss, seen, miss: not two in a row")
        tracker.ingest(host: "", entries: [])
        XCTAssertNil(store.marks(for: key("a")))
    }

    func testMissesAreCountedPerHost() {
        tracker.ingest(host: "s", entries: [entry("a")])
        tracker.ingest(host: "", entries: [])
        tracker.ingest(host: "", entries: [])
        XCTAssertNotNil(store.marks(for: key("a", host: "s")), "another host's lists are not this host's misses")
    }
}
