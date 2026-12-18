// NostromoKit — SessionRowMarkerTests.swift
//
// What a Sessions row draws (`SessionRowMarker`), when a chat's end counts as seen
// (`SessionSeenRule`), and how a view's report reaches the tracker (`SessionSeenReporter`).

import XCTest
import CoreGraphics
@testable import NostromoKit

final class SessionRowMarkerTests: XCTestCase {
    private let states: [FocusActivityState] = [.none, .activity, .unread(count: 1), .unread(count: 3),
                                                .problem(.crashed), .problem(nil)]

    private func expected(_ state: FocusActivityState) -> SessionRowMarker {
        switch state {
        case .none: return .none
        case .activity: return .bar(.half, unread: 0)
        case .unread(let n): return .bar(.full, unread: n)
        case .problem(let k): return .problem(k)
        }
    }

    func testEveryStateApprovalAndAvailabilityCombination() {
        for state in states {
            for approvals in [0, 2] {
                for available in [true, false] {
                    let marker = SessionRowMarker.make(state: state, waitingForApproval: approvals, available: available)
                    let want: SessionRowMarker = (approvals == 0 && available) ? expected(state) : .none
                    XCTAssertEqual(marker, want, "\(state) approvals=\(approvals) available=\(available)")
                }
            }
        }
    }

    func testPhrases() {
        func marker(_ state: FocusActivityState) -> SessionRowMarker {
            .make(state: state, waitingForApproval: 0, available: true)
        }
        XCTAssertEqual(marker(.unread(count: 1)).accessibilityPhrase, "New reply")
        XCTAssertEqual(marker(.unread(count: 3)).accessibilityPhrase, "3 new replies")
        XCTAssertEqual(marker(.activity).accessibilityPhrase, "Activity")
        XCTAssertEqual(marker(.problem(.crashed)).accessibilityPhrase, "Problem: the session crashed")
        XCTAssertEqual(marker(.problem(nil)).accessibilityPhrase, "Problem: something went wrong")
        XCTAssertNil(SessionRowMarker.none.accessibilityPhrase)
        XCTAssertEqual(marker(.problem(.crashed)).problemLine, marker(.problem(.crashed)).accessibilityPhrase)
        XCTAssertNil(marker(.unread(count: 3)).problemLine)
        XCTAssertNil(marker(.activity).problemLine)
        XCTAssertNil(SessionRowMarker.none.problemLine)
    }

    // MARK: - endOnScreen / endVisible

    private let visible = CGRect(x: 0, y: 100, width: 300, height: 600)

    func testEndOnScreenPlaces() {
        let content = CGRect(x: 0, y: 0, width: 300, height: 2000)
        XCTAssertTrue(SessionSeenRule.endOnScreen(place: .atEnd, content: content, visible: visible))
        XCTAssertFalse(SessionSeenRule.endOnScreen(place: .above, content: content, visible: visible))
        XCTAssertFalse(SessionSeenRule.endOnScreen(place: .pastEnd, content: content, visible: visible))
    }

    func testEndOnScreenNeverCountsUnmeasuredInput() {
        let content = CGRect(x: 0, y: 0, width: 300, height: 200)
        for (c, v) in [(CGRect.null, visible), (content, CGRect.null), (CGRect.zero, visible), (content, CGRect.zero)] {
            XCTAssertFalse(SessionSeenRule.endOnScreen(place: .atEnd, content: c, visible: v))
        }
        XCTAssertTrue(SessionSeenRule.endOnScreen(place: .atEnd, content: content, visible: visible))
    }

    func testEndVisible() {
        func end(_ y: CGFloat) -> CGRect { CGRect(x: 0, y: y, width: 300, height: 1) }
        XCTAssertTrue(SessionSeenRule.endVisible(end: end(400), visible: visible))
        XCTAssertTrue(SessionSeenRule.endVisible(end: end(visible.maxY + ConversationScroll.endSlack), visible: visible))
        XCTAssertFalse(SessionSeenRule.endVisible(end: end(visible.maxY + ConversationScroll.endSlack + 1), visible: visible))
        XCTAssertFalse(SessionSeenRule.endVisible(end: end(10), visible: visible))
        XCTAssertFalse(SessionSeenRule.endVisible(end: .null, visible: visible))
        XCTAssertFalse(SessionSeenRule.endVisible(end: end(400), visible: .null))
        XCTAssertFalse(SessionSeenRule.endVisible(end: end(400), visible: .zero))
    }
}

@MainActor
final class SessionSeenReporterTests: XCTestCase {
    private var suite = ""
    private var defaults: UserDefaults!
    private var tracker: SessionActivityTracker!
    private let all = SessionSeenReporter.Inputs(sceneActive: true, coverUp: false, contentLive: true)

    override func setUp() {
        super.setUp()
        suite = UUID().uuidString
        defaults = UserDefaults(suiteName: suite)!
        tracker = SessionActivityTracker(store: SessionSeenStore(defaults: defaults))
    }

    override func tearDown() {
        defaults.removePersistentDomain(forName: suite)
        super.tearDown()
    }

    private func counters(_ tag: String, messages: UInt64) -> SessionActivityEntry {
        SessionActivityEntry(tag: tag, activity: FocusActivityCounters(epoch: "e", turns: 0, messages: messages, problems: 0))
    }

    func testLookingOnlyWhenAllInputsHold() {
        let reporter = SessionSeenReporter()
        let key = SessionKey(host: "", tag: "a")
        tracker.ingest(host: "", entries: [counters("a", messages: 0)])
        reporter.follow(tracker, key: key)
        var seenKeys: [SessionKey] = []
        tracker.onBecameSeen = { seenKeys.append($0) }

        reporter.inputs = all
        XCTAssertTrue(seenKeys.isEmpty, "the end is not on screen yet")
        reporter.endOnScreen = true
        XCTAssertEqual(seenKeys, [key])

        for broken in [SessionSeenReporter.Inputs(sceneActive: false, coverUp: false, contentLive: true),
                       SessionSeenReporter.Inputs(sceneActive: true, coverUp: true, contentLive: true)] {
            var stopped = 0
            tracker.onStoppedBeingSeen = { _ in stopped += 1 }
            reporter.inputs = broken
            XCTAssertEqual(stopped, 1)
            reporter.inputs = all
        }
    }

    func testContentNotLiveResetsEndOnScreen() {
        let reporter = SessionSeenReporter()
        reporter.follow(tracker, key: SessionKey(host: "", tag: "a"))
        reporter.inputs = all
        reporter.endOnScreen = true
        reporter.inputs = SessionSeenReporter.Inputs(sceneActive: true, coverUp: false, contentLive: false)
        XCTAssertFalse(reporter.endOnScreen)
        var became = 0
        tracker.onBecameSeen = { _ in became += 1 }
        reporter.inputs = all
        XCTAssertEqual(became, 0, "live again, but the end must be measured again")
    }

    func testStopStopsLooking() {
        let reporter = SessionSeenReporter()
        let key = SessionKey(host: "", tag: "a")
        reporter.follow(tracker, key: key)
        reporter.inputs = all
        reporter.endOnScreen = true
        var stopped: [SessionKey] = []
        tracker.onStoppedBeingSeen = { stopped.append($0) }
        reporter.stop()
        XCTAssertEqual(stopped, [key])
        reporter.stop()
        XCTAssertEqual(stopped, [key])
    }

    func testAttachingANewKeyMovesTheLook() {
        let reporter = SessionSeenReporter()
        let a = SessionKey(host: "", tag: "a"), b = SessionKey(host: "", tag: "b")
        reporter.follow(tracker, key: a)
        reporter.inputs = all
        reporter.endOnScreen = true
        var became: [SessionKey] = [], stopped: [SessionKey] = []
        tracker.onBecameSeen = { became.append($0) }
        tracker.onStoppedBeingSeen = { stopped.append($0) }
        reporter.follow(tracker, key: a)   // idempotent
        XCTAssertTrue(became.isEmpty && stopped.isEmpty)
        reporter.follow(tracker, key: b)
        XCTAssertEqual(became, [b])
        XCTAssertEqual(stopped, [a])
    }
}
