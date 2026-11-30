import XCTest
import AppKit
import NostromoKit

// Sidebar rows are tight, and the "needs you" markers have a fixed place.
//
//   * A regular (dynamic) focus row is ONE line, `Theme.navItemHeight` = 28 pt, in every state: no mark, each
//     activity mark, each marker, both markers, whatever its summary / branch / PR says (that text is only the
//     tooltip). A built-in row (Fred, Mother, Perri, Teri, Huey) keeps its second line and is
//     `Theme.navItemSubtitleHeight` = 40 pt. Nothing about a row's state changes its height or where its name sits.
//   * The red (blocking) and yellow (waiting) markers are 8 pt marks in fixed slots 2 and 3 of the marker
//     cluster, each with a click target 14 pt wide and as tall as the row; a count going from 9 to 10 never
//     resizes a marker (the count is in the tooltip and the spoken label, not drawn).
//   * The highlight bars span the whole row, and the activity mark, the markers and the attention dot sit on
//     the title line.
//
// Rows here are the real ones: built by `TabBarView` (through `buildNavRows`) and laid out by its own
// constraints, so the height is whatever the app really pins, never a number the test supplies.
//
// Retired with the count pills (the behaviour no longer exists): the 12 pt trailing inset of a pill, the
// equal width of every full pill, and the 8 pt padding around a pill's glyph and count.

final class SidebarTightRowsTests: XCTestCase {

    /// Literal on purpose: these are the product's numbers, so a change to the constants must fail here.
    private let dynamicRowHeight: CGFloat = 28
    private let builtInRowHeight: CGFloat = 40

    private func expectedHeight(_ item: NavTabItem) -> CGFloat { item.focus.isBuiltIn ? builtInRowHeight : dynamicRowHeight }

    // MARK: Rig

    private func dynamicFocuses() -> [Focus] {
        [
            Focus(id: "11111111-aaaa", agentTag: "cody", projectPath: "/tmp/tight-rows-nonexistent/nostromo",
                  isBuiltIn: false, org: "Carefeed", sessionSummary: "Wiring the sidebar"),
            Focus(id: "22222222-bbbb", agentTag: "cody", projectPath: nil, isBuiltIn: false, org: "Carefeed"),
            Focus(id: "33333333-cccc", agentTag: "redd", projectPath: "/tmp/tight-rows-nonexistent/admin-portal",
                  isBuiltIn: false, org: "Carefeed"),
        ]
    }

    /// A real `TabBarView` in an off-screen window, at `width` (the rows are one point narrower: the
    /// sidebar's right border).
    private func makeSidebar(width: CGFloat = Theme.sidebarWidth, focuses: [Focus]) -> (tabBar: TabBarView, rows: [NavTabItem]) {
        _ = NSApplication.shared
        let tabBar = TabBarView(frame: NSRect(x: 0, y: 0, width: width, height: 900))
        tabBar.activityStateProvider = { _ in .none }
        let window = NSWindow(contentRect: tabBar.frame, styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.setFrameOrigin(NSPoint(x: -30000, y: -30000))
        window.contentView = tabBar
        addTeardownBlock { window.close() }
        tabBar.setFocuses(focuses)
        tabBar.layoutSubtreeIfNeeded()
        let rows = navItems(in: tabBar)
        XCTAssertEqual(rows.count, focuses.count, "one row per focus")
        return (tabBar, rows)
    }

    private func navItems(in v: NSView) -> [NavTabItem] {
        v.subviews.flatMap { ($0 as? NavTabItem).map { [$0] } ?? [] } + v.subviews.flatMap(navItems(in:))
    }

    private func relayout(_ tabBar: TabBarView) { tabBar.layoutSubtreeIfNeeded() }

    private func counts(_ blocking: Int, _ waiting: Int) -> FocusBadge? {
        blocking == 0 && waiting == 0 ? nil : FocusBadge.needsYou(blocking: blocking, waiting: waiting)
    }

    private struct State {
        let name: String
        let activity: FocusActivityState
        let blocking: Int
        let waiting: Int
        var attention = false
    }

    private let states: [State] = [
        State(name: "none", activity: .none, blocking: 0, waiting: 0),
        State(name: "activity ring", activity: .activity, blocking: 0, waiting: 0),
        State(name: "unread dot", activity: .unread(count: 3), blocking: 0, waiting: 0),
        State(name: "problem mark", activity: .problem(nil), blocking: 0, waiting: 0),
        State(name: "red marker", activity: .none, blocking: 2, waiting: 0),
        State(name: "yellow marker", activity: .none, blocking: 0, waiting: 7),
        State(name: "both markers", activity: .none, blocking: 2, waiting: 7),
        State(name: "both markers, three digits", activity: .none, blocking: 150, waiting: 150),
        State(name: "everything", activity: .problem(nil), blocking: 2, waiting: 7, attention: true),
    ]

    private func show(_ s: State, on item: NavTabItem) {
        item.setBadge(counts(s.blocking, s.waiting))
        item.setActivity(s.activity)
        item.needsAttention = s.attention
    }

    // MARK: 1. Height

    func testTheConstantsSayADynamicRowIsOneLineAndABuiltInKeepsItsSecondLine() {
        XCTAssertEqual(Theme.navItemHeight, dynamicRowHeight)
        XCTAssertEqual(Theme.navItemSubtitleHeight, builtInRowHeight)
    }

    // Guards: a dynamic row's height following its content or state (e.g. `height = secondary != nil ? subtitle : item`).
    func testEveryFocusRowHasItsKindsHeightInEveryStateAndTheSameAcrossStates() {
        for width in [Theme.sidebarWidth, 140] {
            let (tabBar, rows) = makeSidebar(width: width, focuses: Focus.builtIns + dynamicFocuses())
            XCTAssertTrue(rows.contains { $0.focus.isBuiltIn } && rows.contains { !$0.focus.isBuiltIn },
                          "built-ins and dynamic focuses are both exercised")
            for item in rows {
                XCTAssertEqual(item.frame.height, expectedHeight(item), "\(item.focus.id) at rest, \(Int(width)) pt")
            }
            for s in states {
                for item in rows { show(s, on: item) }
                relayout(tabBar)
                for item in rows {
                    let at = "\(item.focus.id), \(s.name), \(Int(width)) pt"
                    XCTAssertEqual(item.frame.height, expectedHeight(item), at)
                    XCTAssertEqual(item.bounds.height, expectedHeight(item), at)
                }
            }
            // And back to nothing.
            for item in rows { show(State(name: "none", activity: .none, blocking: 0, waiting: 0), on: item) }
            relayout(tabBar)
            for item in rows { XCTAssertEqual(item.frame.height, expectedHeight(item), "back to none: \(item.focus.id)") }
        }
    }

    // MARK: 2. The name does not move

    func testTheNameLabelIsInTheSameFrameInEveryState() {
        for width in [Theme.sidebarWidth, 140] {
            let (tabBar, rows) = makeSidebar(width: width, focuses: Focus.builtIns + dynamicFocuses())
            let baseline = rows.map { $0.labelFrame }
            for s in states {
                for item in rows { show(s, on: item) }
                relayout(tabBar)
                for (item, before) in zip(rows, baseline) {
                    // The name's position and height never change; its width may follow the attention dot (as before).
                    XCTAssertEqual(item.labelFrame.origin, before.origin, "name origin: \(item.focus.id), \(s.name), \(Int(width)) pt")
                    XCTAssertEqual(item.labelFrame.height, before.height, "name height: \(item.focus.id), \(s.name), \(Int(width)) pt")
                }
            }
        }
    }

    // MARK: 3. The markers fit, in their slots, whatever the count

    private static let sampleCounts = [1, 9, 10, 99, 100]

    private func markerFrame(_ kind: String, on item: NavTabItem) -> NSRect? {
        kind == "blocking" ? item.blockingMarkerFrame : item.waitingMarkerFrame
    }

    private func hitFrame(_ kind: String, on item: NavTabItem) -> NSRect? {
        kind == "blocking" ? item.blockingMarkerHitFrame : item.waitingMarkerHitFrame
    }

    // Guards: a marker sized, moved or capped by its count (the old pill grew with its digits).
    func testAMarkerIsExactlyTheSameShapeInTheSameSlotForEveryCount() throws {
        for width in [Theme.sidebarWidth, 140] {
            let (tabBar, rows) = makeSidebar(width: width, focuses: Focus.builtIns + dynamicFocuses())
            for item in rows {
                for (kind, slotIndex) in [("blocking", 1), ("waiting", 2)] {
                    for count in Self.sampleCounts {
                        item.setBadge(kind == "blocking" ? counts(count, 0) : counts(0, count))
                        relayout(tabBar)
                        let at = "\(kind) \(count), \(item.focus.id), \(Int(width)) pt"
                        let marker = try XCTUnwrap(markerFrame(kind, on: item), at)
                        XCTAssertEqual(marker.size, CGSize(width: 8, height: 8), "8 pt whatever the count: \(at)")
                        XCTAssertEqual(marker.minX, item.markerSlotFrames[slotIndex].minX, accuracy: 0.01, "in its slot: \(at)")
                        XCTAssertEqual(marker.minY, item.markerSlotFrames[slotIndex].minY, accuracy: 0.51, "in its slot: \(at)")
                        XCTAssertTrue(item.bounds.insetBy(dx: -0.5, dy: -0.5).contains(marker), "inside the row: \(at)")
                        XCTAssertEqual(kind == "blocking" ? item.blockingPillText : item.waitingPillText,
                                       count > 99 ? "99+" : "\(count)", "the count is still capped at 99+: \(at)")
                    }
                    item.setBadge(nil)
                    relayout(tabBar)
                    XCTAssertNil(markerFrame(kind, on: item), "\(kind) marker gone with its count: \(item.focus.id)")
                }
            }
        }
    }

    // Guards: a click target that is only as big as the 8 pt shape, or not as tall as the row.
    func testEachMarkersClickTargetIsFourteenWideAsTallAsTheRowAndHoldsTheShape() throws {
        let (tabBar, rows) = makeSidebar(focuses: Focus.builtIns + dynamicFocuses())
        for item in rows {
            item.setBadge(counts(2, 7))
            relayout(tabBar)
            for kind in ["blocking", "waiting"] {
                let at = "\(kind), \(item.focus.id)"
                let hit = try XCTUnwrap(hitFrame(kind, on: item), at), marker = try XCTUnwrap(markerFrame(kind, on: item), at)
                XCTAssertGreaterThanOrEqual(hit.width, 14 - 0.01, "14 pt wide: \(at)")
                XCTAssertEqual(hit.height, item.bounds.height, accuracy: 0.01, "as tall as the row: \(at)")
                XCTAssertTrue(hit.insetBy(dx: -0.01, dy: -0.01).contains(marker), "holds the shape: \(at)")
            }
            let blocking = try XCTUnwrap(item.blockingMarkerHitFrame), waiting = try XCTUnwrap(item.waitingMarkerHitFrame)
            XCTAssertFalse(blocking.intersects(waiting.insetBy(dx: 0.01, dy: 0.01)), "the two targets do not overlap: \(item.focus.id)")
            item.setBadge(nil)
        }
    }

    // MARK: 5. The highlight bars span the whole row

    private func barViews(of item: NavTabItem) -> [NSView?] {
        // The bars are the 3 pt wide subviews at x = 0 and x = 3 (see `NavRowHighlight`).
        (0 ..< 2).map { index in
            item.subviews.first { $0.frame.width == 3 && abs($0.frame.minX - CGFloat(index) * 3) < 0.01 }
        }
    }

    func testTheHighlightBarsSpanTheFullRowHeight() throws {
        let (tabBar, rows) = makeSidebar(focuses: dynamicFocuses())
        let cases: [(name: String, active: Bool, blocking: Int, visibleBars: Int)] = [
            ("blocking", false, 2, 1), ("active", true, 0, 1), ("active and blocking", true, 2, 2),
        ]
        for item in rows {
            for c in cases {
                item.isActive = c.active
                item.setBadge(counts(c.blocking, 0))
                relayout(tabBar)
                let at = "\(c.name), \(item.focus.id)"
                let shown = item.drawnBars.enumerated().filter { !$0.element.isHidden }.map { $0.offset }
                XCTAssertEqual(shown.count, c.visibleBars, "bars shown: \(at)")
                let views = barViews(of: item)
                for index in shown {
                    let bar = try XCTUnwrap(views[index], "bar \(index) is a 3 pt wide view at x = \(index * 3): \(at)")
                    XCTAssertEqual(bar.frame.minY, 0, accuracy: 0.01, "bar \(index) starts at the row's bottom: \(at)")
                    XCTAssertEqual(bar.frame.height, Theme.navItemHeight, accuracy: 0.01, "bar \(index) spans the full 28 pt: \(at)")
                    XCTAssertEqual(bar.frame.height, item.bounds.height, accuracy: 0.01, "and the whole row: \(at)")
                }
            }
            item.isActive = false
            item.setBadge(nil)
        }
    }

    // MARK: 6. The marks sit on the title line

    func testTheActivityMarkAndTheMarkersAreCentredOnTheTitleLineInEveryState() {
        for width in [Theme.sidebarWidth, 140] {
            let (tabBar, rows) = makeSidebar(width: width, focuses: Focus.builtIns + dynamicFocuses())
            for s in states {
                for item in rows { show(s, on: item) }
                relayout(tabBar)
                for item in rows {
                    let at = "\(item.focus.id), \(s.name), \(Int(width)) pt"
                    XCTAssertEqual(item.activitySlotFrame.midY, item.labelFrame.midY, accuracy: 0.51, "mark on the title line: \(at)")
                    XCTAssertGreaterThanOrEqual(item.activitySlotFrame.minY, 0)
                    XCTAssertLessThanOrEqual(item.activitySlotFrame.maxY, item.bounds.height)
                    for marker in [item.blockingMarkerFrame, item.waitingMarkerFrame].compactMap({ $0 }) {
                        XCTAssertEqual(marker.midY, item.labelFrame.midY, accuracy: 0.51, "marker on the title line: \(at)")
                        XCTAssertGreaterThanOrEqual(marker.minY, 0, at)
                        XCTAssertLessThanOrEqual(marker.maxY, item.bounds.height, at)
                    }
                }
            }
        }
    }

    func testAnOwnPillAndTheAttentionDotAreCentredOnTheTitleLineAndClearOfTheMarkers() throws {
        let (tabBar, rows) = makeSidebar(focuses: Focus.builtIns + dynamicFocuses())
        for item in rows {
            item.needsAttention = true
            item.setBadge(FocusBadge(pill: "12", level: .attention, accessibilityLabel: "\(item.focus.agentTag), 12",
                                     blocking: 2, waiting: 7))
            relayout(tabBar)
            let dot = try XCTUnwrap(item.attentionDotFrame, "dot shows: \(item.focus.id)")
            let pill = try XCTUnwrap(item.pillFrame, "pill shows: \(item.focus.id)")
            XCTAssertEqual(dot.midY, item.labelFrame.midY, accuracy: 0.51, "attention dot on the title line: \(item.focus.id)")
            XCTAssertEqual(pill.midY, item.labelFrame.midY, accuracy: 0.51, "own pill on the title line: \(item.focus.id)")
            XCTAssertGreaterThanOrEqual(dot.minY, 0)
            XCTAssertLessThanOrEqual(dot.maxY, item.bounds.height)
            XCTAssertGreaterThanOrEqual(pill.minY, 0)
            XCTAssertLessThanOrEqual(pill.maxY, item.bounds.height)
            for hit in [item.blockingMarkerHitFrame, item.waitingMarkerHitFrame].compactMap({ $0 }) {
                XCTAssertFalse(hit.intersects(dot), "a marker's click target never covers the attention dot: \(item.focus.id)")
                XCTAssertFalse(hit.intersects(pill), "nor the row's own pill: \(item.focus.id)")
            }
        }
    }
}
