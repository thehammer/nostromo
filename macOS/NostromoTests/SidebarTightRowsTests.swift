import XCTest
import AppKit
import NostromoKit

// Sidebar rows are tight, and the "needs you" bars have a fixed place.
//
//   * A regular (dynamic) focus row is ONE line, `Theme.navItemHeight` = 28 pt, in every state: no mark, each
//     activity bar, each bar, all bars, whatever its summary / branch / PR says (that text is only the
//     tooltip). A built-in row (Fred, Mother, Perri, Teri, Huey) keeps its second line and is
//     `Theme.navItemSubtitleHeight` = 40 pt. Nothing about a row's state changes its height or where its name sits.
//   * The blue (active), red (blocking or problem) and amber (waiting) bars are 3 pt wide, full-height, in fixed
//     slots at x = 0, 3 and 6 (the activity bar is slot 3, x = 9); a count going from 9 to 10 never changes a bar (the count is in the tooltip and the
//     spoken label, not drawn).
//   * The activity bar spans the row (unread) or is centred at half height (activity); the attention dot sits on the title line.
//
// Rows here are the real ones: built by `TabBarView` (through `buildNavRows`) and laid out by its own
// constraints, so the height is whatever the app really pins, never a number the test supplies.
//
// Retired with the count pills and then the marker cluster (the behaviour no longer exists): the 12 pt trailing
// inset of a pill, the equal width of every full pill, the 8 pt padding around a pill's glyph and count, and the
// marks' click targets.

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
        State(name: "activity half bar", activity: .activity, blocking: 0, waiting: 0),
        State(name: "unread full bar", activity: .unread(count: 3), blocking: 0, waiting: 0),
        State(name: "problem (red bar)", activity: .problem(nil), blocking: 0, waiting: 0),
        State(name: "red bar", activity: .none, blocking: 2, waiting: 0),
        State(name: "amber bar", activity: .none, blocking: 0, waiting: 7),
        State(name: "both bars", activity: .none, blocking: 2, waiting: 7),
        State(name: "both bars, three digits", activity: .none, blocking: 150, waiting: 150),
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

    // MARK: 3. The bars sit in their fixed slots, whatever the count

    private static let sampleCounts = [1, 9, 10, 99, 100]

    // Guards: a bar sized, moved or capped by its count, or by which other bars show.
    func testABarIsExactlyTheSameShapeInTheSameSlotForEveryCount() throws {
        for width in [Theme.sidebarWidth, 140] {
            let (tabBar, rows) = makeSidebar(width: width, focuses: Focus.builtIns + dynamicFocuses())
            for item in rows {
                for (kind, slotIndex) in [("blocking", 1), ("waiting", 2)] {
                    for count in Self.sampleCounts {
                        item.setBadge(kind == "blocking" ? counts(count, 0) : counts(0, count))
                        relayout(tabBar)
                        let at = "\(kind) \(count), \(item.focus.id), \(Int(width)) pt"
                        let bar = try XCTUnwrap(item.barFrames[slotIndex], at)
                        let slot = item.barSlotFrames[slotIndex]
                        XCTAssertEqual(bar.size, CGSize(width: 3, height: item.bounds.height), "3 pt wide, full height whatever the count: \(at)")
                        XCTAssertEqual(bar.minX, CGFloat(slotIndex) * 3, accuracy: 0.01, "in its slot: \(at)")
                        XCTAssertEqual(bar.minX, slot.minX, accuracy: 0.01, "in its slot: \(at)")
                        XCTAssertEqual(bar.minY, 0, accuracy: 0.01, "from the row's bottom: \(at)")
                        XCTAssertEqual(kind == "blocking" ? item.blockingPillText : item.waitingPillText,
                                       count > 99 ? "99+" : "\(count)", "the count is still capped at 99+: \(at)")
                    }
                    item.setBadge(nil)
                    relayout(tabBar)
                    XCTAssertNil(item.barFrames[slotIndex], "\(kind) bar gone with its count: \(item.focus.id)")
                }
            }
        }
    }

    // MARK: 5. The highlight bars span the whole row

    func testTheHighlightBarsSpanTheFullRowHeight() throws {
        let (tabBar, rows) = makeSidebar(focuses: Focus.builtIns + dynamicFocuses())
        // (name, active, blocking, waiting, shown slots)
        let cases: [(String, Bool, Int, Int, [Int])] = [
            ("blocking", false, 2, 0, [1]), ("active", true, 0, 0, [0]), ("active and blocking", true, 2, 0, [0, 1]),
            ("waiting", false, 0, 3, [2]), ("all three", true, 2, 3, [0, 1, 2]),
        ]
        for item in rows {
            for c in cases {
                item.isActive = c.1
                item.setBadge(counts(c.2, c.3))
                relayout(tabBar)
                let at = "\(c.0), \(item.focus.id)"
                let shown = item.barFrames.enumerated().filter { $0.element != nil }.map { $0.offset }
                XCTAssertEqual(shown, c.4, "bars shown: \(at)")
                for index in shown {
                    let bar = try XCTUnwrap(item.barFrames[index], at)
                    XCTAssertEqual(bar.minY, 0, accuracy: 0.01, "bar \(index) starts at the row's bottom: \(at)")
                    XCTAssertEqual(bar.height, expectedHeight(item), accuracy: 0.01, "bar \(index) spans the full row (\(expectedHeight(item)) pt): \(at)")
                    XCTAssertEqual(bar.height, item.bounds.height, accuracy: 0.01, "and the whole row: \(at)")
                }
            }
            item.isActive = false
            item.setBadge(nil)
        }
    }

    // MARK: 6. The activity bar spans the row (unread) or sits centred on it (activity)

    // Guards: the half-height activity bar anchored to the top or bottom, or drawn full height; the unread bar
    // not spanning the row; either leaving the row.
    func testTheActivityBarIsFullHeightForUnreadAndCentredHalfHeightForActivityInEveryState() throws {
        for width in [Theme.sidebarWidth, 140] {
            let (tabBar, rows) = makeSidebar(width: width, focuses: Focus.builtIns + dynamicFocuses())
            for s in states {
                for item in rows { show(s, on: item) }
                relayout(tabBar)
                for item in rows {
                    let at = "\(item.focus.id), \(s.name), \(Int(width)) pt"
                    let bar = item.barFrames[3]
                    switch s.activity {
                    case .unread:
                        let frame = try XCTUnwrap(bar, "unread shows the activity bar: \(at)")
                        XCTAssertEqual(frame.minY, 0, accuracy: 0.01, "from the row's bottom: \(at)")
                        XCTAssertEqual(frame.height, item.bounds.height, accuracy: 0.01, "the whole row: \(at)")
                    case .activity:
                        let frame = try XCTUnwrap(bar, "activity shows the activity bar: \(at)")
                        XCTAssertEqual(frame.height, item.bounds.height / 2, accuracy: 0.01, "half the row: \(at)")
                        XCTAssertEqual(frame.midY, item.bounds.midY, accuracy: 0.01, "centred on the row: \(at)")
                        XCTAssertGreaterThanOrEqual(frame.minY, 0)
                        XCTAssertLessThanOrEqual(frame.maxY, item.bounds.height)
                    case .none, .problem:
                        XCTAssertNil(bar, "no activity bar: \(at)")
                    }
                    XCTAssertEqual(item.nameAlignmentFrame.midY, item.labelFrame.midY, accuracy: 0.51, at)
                }
            }
        }
    }

    func testAnOwnPillAndTheAttentionDotAreCentredOnTheTitleLineAndClearOfTheBars() throws {
        let (tabBar, rows) = makeSidebar(focuses: Focus.builtIns + dynamicFocuses())
        for item in rows {
            item.needsAttention = true
            item.isActive = true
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
            for bar in item.barFrames.compactMap({ $0 }) {
                XCTAssertFalse(bar.intersects(dot), "a bar never covers the attention dot: \(item.focus.id)")
                XCTAssertFalse(bar.intersects(pill), "nor the row's own pill: \(item.focus.id)")
            }
        }
    }
}
