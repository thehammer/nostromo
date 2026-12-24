import XCTest
import AppKit
import Combine
import NostromoKit

// The four leading bars of a sidebar focus row.
//
// A row shows four FIXED 3 pt bar slots down its leading edge, at x = 0, 3, 6, 9, then the name:
//   slot 0  cornflower  the active focus
//   slot 1  red         an agent is BLOCKED on the operator (a pending approval) OR the focus's session has a PROBLEM
//   slot 2  amber       something is waiting on the operator
//   slot 3  near white  the quiet activity bar: FULL height = unread responses, HALF height (centred) = activity
//                       since the operator last looked, empty = nothing new (and while a problem shows in slot 1)
// A bar's place depends only on its slot, never on which other bars show; an absent bar leaves its slot empty.
// The row's FILL is red when blocked (a problem alone gets the red bar and NO fill), else cornflower when active,
// else none; waiting, unread, activity and problem never change it. The name starts at the same x whatever bars
// show (18 pt, plus the child indent; a no-codebase row puts its 8 pt speech bubble first and starts at 30 pt),
// and nothing about the row's height moves when a bar comes or goes. There is no separate activity mark.
//
// Sections:
//   FocusActivityRowDrawingTests  one row hosted as in NeedsYouPillsTests: which bars are drawn (read from the real
//                                 layers and frames) in both appearances and every highlight, the slot table over
//                                 every combination, tooltip, accessibility label composition, built-in rows, a
//                                 narrow-width sweep;
//   FocusActivityRowSidebarTests  the REAL path: buildNavRows -> TabBarView.setFocuses in a laid-out window,
//                                 the real NavTabItem instances found in the view tree; flipping the provider
//                                 and calling refreshActivity() moves nothing, rebuilds nothing, and the bars
//                                 follow the state;
//   FocusActivityColorTests       the colours and their WCAG non-text contrast on every row backdrop.
//
// Logic test (no host app, no `@testable import`): the app sources are compiled into this target directly.
// Nothing touches the standard defaults: the end-to-end test through `AppStore.shared` swaps in a coordinator
// on a private suite and restores the original in tearDown.
//
// Mutations caught here:
//   (M1) the slot-3 bar moves when another bar clears (its x computed from how many bars show, not its slot)
//       -> testTheActivityBarKeepsSlotThreeWhenOtherBarsClear,
//          testEverySlotComboKeepsEveryBarInItsSlotAndTheNameAndFillWhereTheyWere,
//          testEveryStateIsDrawnAsBarsInBothAppearancesAndEveryHighlight
//   (M2) the half-height activity bar drawn full height (or unread drawn half; the height is the non-colour cue)
//       -> testActivityIsAHalfHeightCentredBarAndUnreadIsFullHeightInTheSameColour,
//          testEverySlotComboKeepsEveryBarInItsSlotAndTheNameAndFillWhereTheyWere
//   (M3) a problem not shown in the red slot (shown nowhere, or in slot 3, or in a colour of its own)
//       -> testAProblemShowsInTheRedSlotAndLeavesTheActivitySlotEmpty,
//          testEverySlotComboKeepsEveryBarInItsSlotAndTheNameAndFillWhereTheyWere
//   (M4) the name shifts when unread / activity / problem appears (e.g. nameLeading depends on activityState)
//       -> testTheNameNeverShiftsWhenUnreadActivityOrProblemComesAndGoes,
//          testTheNameStartsAtNameLeadingWhateverTheBarsShow, testNarrowRowsNeverLetTheBarsOverlapTheName,
//          testABuiltInRowsBarsSitBesideItsOwnPillWithoutMovingEitherOrTheName,
//          testFlippingTheStateNeverMovesAnythingInTheRealRows, testNameLeadingIsEighteenAndNoActivityMarkViewExists
//   (M5) blockingRowFill applied for a problem alone
//       -> testAProblemAloneNeverShadesTheRowRed, testBlockedAndProblemTogetherShareOneRedBarAndTheRedFill,
//          testEverySlotComboKeepsEveryBarInItsSlotAndTheNameAndFillWhereTheyWere
//   (6) the old 8 pt ring / dot / "!" mark coming back, or the bubble stepping aside
//       -> testNameLeadingIsEighteenAndNoActivityMarkViewExists
//   (7) tooltip loses a line (counts, activity, secondary) or reorders them
//       -> testTheTooltipJoinsCountsThenTheStateThenTheBranch, testTheTooltipFollowsTheState
//   (8) the activity bar's colour drifting toward the active bar (or below 3:1) on any backdrop
//       -> FocusActivityColorTests
//   (9) UNREAD losing to ACTIVITY is a model rule: see FocusActivityModelTests and FocusActivityCoordinatorTests.

// MARK: - Shared helpers

private struct RGBA { var r: Double, g: Double, b: Double, a: Double }

private func rgba(_ color: NSColor) throws -> RGBA {
    let c = try XCTUnwrap(color.usingColorSpace(.sRGB), "colour has no sRGB form")
    return RGBA(r: Double(c.redComponent), g: Double(c.greenComponent), b: Double(c.blueComponent), a: Double(c.alphaComponent))
}

private func over(_ top: NSColor, _ bottom: NSColor) throws -> NSColor {
    let t = try rgba(top), b = try rgba(bottom)
    func mix(_ x: Double, _ y: Double) -> CGFloat { CGFloat(x * t.a + y * (1 - t.a)) }
    return NSColor(srgbRed: mix(t.r, b.r), green: mix(t.g, b.g), blue: mix(t.b, b.b), alpha: 1)
}

private func luminance(_ color: NSColor) throws -> Double {
    let c = try rgba(color)
    func lin(_ v: Double) -> Double { v <= 0.03928 ? v / 12.92 : pow((v + 0.055) / 1.055, 2.4) }
    return 0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
}

private func contrast(_ a: NSColor, _ b: NSColor) throws -> Double {
    let la = try luminance(a), lb = try luminance(b)
    return (max(la, lb) + 0.05) / (min(la, lb) + 0.05)
}

private func assertSameColor(_ actual: CGColor?, _ expected: NSColor, _ message: String = "",
                             file: StaticString = #filePath, line: UInt = #line) throws {
    let nsActual = try XCTUnwrap(actual.flatMap { NSColor(cgColor: $0) }, "colour is nil. \(message)", file: file, line: line)
    let got = try rgba(nsActual), want = try rgba(expected)
    XCTAssertEqual(got.r, want.r, accuracy: 0.005, "red. \(message)", file: file, line: line)
    XCTAssertEqual(got.g, want.g, accuracy: 0.005, "green. \(message)", file: file, line: line)
    XCTAssertEqual(got.b, want.b, accuracy: 0.005, "blue. \(message)", file: file, line: line)
    XCTAssertEqual(got.a, want.a, accuracy: 0.005, "alpha. \(message)", file: file, line: line)
}

private func assertSameRect(_ a: NSRect, _ b: NSRect, _ message: @autoclosure () -> String,
                            file: StaticString = #filePath, line: UInt = #line) {
    XCTAssertEqual(a.origin.x, b.origin.x, accuracy: 0.01, "x: \(message())", file: file, line: line)
    XCTAssertEqual(a.origin.y, b.origin.y, accuracy: 0.01, "y: \(message())", file: file, line: line)
    XCTAssertEqual(a.size.width, b.size.width, accuracy: 0.01, "width: \(message())", file: file, line: line)
    XCTAssertEqual(a.size.height, b.size.height, accuracy: 0.01, "height: \(message())", file: file, line: line)
}

private func assertSameOptionalRect(_ a: NSRect?, _ b: NSRect?, _ message: @autoclosure () -> String,
                                    file: StaticString = #filePath, line: UInt = #line) {
    switch (a, b) {
    case (nil, nil): break
    case let (x?, y?): assertSameRect(x, y, message(), file: file, line: line)
    default: XCTFail("one is nil and the other is not: \(message())", file: file, line: line)
    }
}

/// Every state the mark can be in, with the unread counts the spec calls out.
private let allStates: [(String, FocusActivityState)] = [
    ("none", .none),
    ("activity", .activity),
    ("unread 1", .unread(count: 1)),
    ("unread 99", .unread(count: 99)),
    ("unread 100000", .unread(count: 100_000)),
    ("problem crashed", .problem(.crashed)),
    ("problem unknown kind", .problem(nil)),
]

private let shownStates: [(String, FocusActivityState)] = allStates.filter { $0.1 != FocusActivityState.none }

private let appearances: [NSAppearance.Name] = [.aqua, .darkAqua]

// MARK: - What the four bars must look like

/// What slot 3 shows for a state (the model's precedence is problem > unread > activity; a problem shows in the
/// red slot instead, so it leaves slot 3 empty).
private enum Slot3 { case empty, half, full }

private func slot3(for state: FocusActivityState) -> Slot3 {
    switch state {
    case .unread: return .full
    case .activity: return .half
    case .none, .problem: return .empty
    }
}

private func isProblem(_ state: FocusActivityState) -> Bool {
    if case .problem = state { return true }
    return false
}

private let barColours: [NSColor] = [Theme.cornflower, Theme.needsYouNow, Theme.waitingPillText, Theme.focusActivityBar]

/// The four fixed slots of a row of `height`, and the half-height centred frame slot 3 takes for activity.
private func expectedSlot(_ index: Int, height: CGFloat) -> NSRect {
    NSRect(x: CGFloat(index) * 3, y: 0, width: 3, height: height)
}

private func expectedHalfBar(height: CGFloat) -> NSRect {
    NSRect(x: 9, y: height / 4, width: 3, height: height / 2)
}

/// Every bar of `item` is exactly where and what the rules say for this situation: slot 0 iff active, slot 1 iff
/// blocked or a problem, slot 2 iff waiting, slot 3 iff unread (full) or activity (half); shown bars sit at their
/// slot's frame (x = 0, 3, 6, 9, width 3, full height) except the half bar; absent bars are hidden.
private func assertBars(_ item: NavTabItem, active: Bool, blocked: Bool, waiting: Bool, state: FocusActivityState,
                        _ context: String, file: StaticString = #filePath, line: UInt = #line) throws {
    let height = item.bounds.height
    let slots = item.barSlotFrames
    let frames = item.barFrames
    let drawn = item.drawnBars
    XCTAssertEqual(slots.count, 4, "four bar slots: \(context)", file: file, line: line)
    XCTAssertEqual(frames.count, 4, "four bar frames: \(context)", file: file, line: line)
    XCTAssertEqual(drawn.count, 4, "four drawn bars: \(context)", file: file, line: line)
    guard slots.count == 4, frames.count == 4, drawn.count == 4 else { return }
    for index in 0 ..< 4 {
        assertSameRect(slots[index], expectedSlot(index, height: height), "slot \(index) is fixed: \(context)", file: file, line: line)
    }
    let extent = slot3(for: state)
    let shown = [active, blocked || isProblem(state), waiting, extent != .empty]
    for index in 0 ..< 4 {
        XCTAssertEqual(!drawn[index].isHidden, shown[index], "bar \(index) shown: \(context)", file: file, line: line)
        XCTAssertEqual(frames[index] != nil, shown[index], "bar \(index) frame: \(context)", file: file, line: line)
        guard shown[index], let frame = frames[index] else { continue }
        try assertSameColor(drawn[index].color, barColours[index], "bar \(index) colour: \(context)", file: file, line: line)
        let want = (index == 3 && extent == .half) ? expectedHalfBar(height: height) : expectedSlot(index, height: height)
        assertSameRect(frame, want, "bar \(index) frame: \(context)", file: file, line: line)
    }
}

/// The row's fill: red iff blocked, else cornflower at 12% iff active, else nothing. Never anything else.
private func assertFill(_ item: NavTabItem, active: Bool, blocked: Bool, _ context: String,
                        file: StaticString = #filePath, line: UInt = #line) throws {
    if blocked {
        try assertSameColor(item.drawnFill, Theme.blockingRowFill, "red fill: \(context)", file: file, line: line)
    } else if active {
        try assertSameColor(item.drawnFill, Theme.cornflower.withAlphaComponent(0.12), "cornflower fill: \(context)", file: file, line: line)
    } else if let fill = item.drawnFill, let color = NSColor(cgColor: fill) {
        XCTAssertEqual(try rgba(color).a, 0, accuracy: 0.005, "no fill: \(context)", file: file, line: line)
    }
}

// MARK: - One row: drawing, tooltip, accessibility

final class FocusActivityRowDrawingTests: XCTestCase {

    private var windows: [NSWindow] = []

    override func tearDown() {
        windows.forEach { $0.close() }
        windows = []
        super.tearDown()
    }

    private static func dynamicFocus() -> Focus {
        Focus(id: "22222222-bbbb", agentTag: "cody", projectPath: "/Users/hammer/Code/nostromo", isBuiltIn: false, org: "Carefeed")
    }

    private func builtIn(_ tag: String) -> Focus { Focus.builtIns.first { $0.agentTag == tag }! }

    /// A row hosted pinned as `TabBarView` pins one (required width and height, leading and top to its
    /// container) in an off-screen window. Layout facts (heights, real constraints) are asserted separately
    /// through the real `TabBarView` path below; this rig is for drawing, tooltips and labels.
    private func makeItem(focus: Focus? = nil, label: String = "Cody in Nostromo", branch: String = "main",
                          width: CGFloat = Theme.sidebarWidth, indented: Bool = false) -> NavTabItem {
        let item = NavTabItem(focus: focus ?? Self.dynamicFocus(), label: label, secondary: branch, indented: indented)
        // A dynamic row is one line; a built-in keeps its second line.
        let height = item.focus.isBuiltIn ? Theme.navItemSubtitleHeight : Theme.navItemHeight
        _ = NSApplication.shared
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: width, height: height + 20),
                              styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.setFrameOrigin(NSPoint(x: -30000, y: -30000))
        windows.append(window)
        let host = NSView(frame: NSRect(x: 0, y: 0, width: width, height: height + 20))
        window.contentView = host
        item.translatesAutoresizingMaskIntoConstraints = false
        host.addSubview(item)
        NSLayoutConstraint.activate([
            item.leadingAnchor.constraint(equalTo: host.leadingAnchor),
            item.topAnchor.constraint(equalTo: host.topAnchor),
            item.widthAnchor.constraint(equalToConstant: width),
            item.heightAnchor.constraint(equalToConstant: height),
        ])
        host.layoutSubtreeIfNeeded()
        return item
    }

    private func relayout(_ item: NavTabItem) { (item.superview ?? item).layoutSubtreeIfNeeded() }

    private func show(_ item: NavTabItem, _ state: FocusActivityState) {
        item.setActivity(state)
        relayout(item)
    }

    // MARK: What is drawn

    private struct Highlight {
        let name: String
        let active: Bool
        let blocking: Int
        let waiting: Int
    }

    private let highlights: [Highlight] = [
        Highlight(name: "plain row", active: false, blocking: 0, waiting: 0),
        Highlight(name: "active row", active: true, blocking: 0, waiting: 0),
        Highlight(name: "red marker (red row)", active: false, blocking: 2, waiting: 0),
        Highlight(name: "yellow marker", active: false, blocking: 0, waiting: 7),
        Highlight(name: "active and blocking", active: true, blocking: 2, waiting: 0),
        Highlight(name: "both markers, active", active: true, blocking: 2, waiting: 7),
    ]

    private func configure(_ item: NavTabItem, _ h: Highlight) {
        item.isActive = h.active
        setNeedsYou(item, blocking: h.blocking, waiting: h.waiting)
    }

    private func setNeedsYou(_ item: NavTabItem, blocking: Int, waiting: Int) {
        if blocking == 0 && waiting == 0 { item.setBadge(nil) }
        else { item.setBadge(FocusBadge.needsYou(blocking: blocking, waiting: waiting)) }
        relayout(item)
    }

    private func noCodebaseFocus() -> Focus {
        var f = Focus(id: "33333333-0000-0000-0000-000000000003", agentTag: "claudia", projectPath: nil,
                      isBuiltIn: false, org: "Personal")
        f.noCodebase = true
        f.workingDirectory = "/spaces/AAAA"
        return f
    }

    func testEveryStateIsDrawnAsBarsInBothAppearancesAndEveryHighlight() throws {
        for name in appearances {
            for h in highlights {
                let item = makeItem()
                item.appearance = try XCTUnwrap(NSAppearance(named: name))
                configure(item, h)
                // Forward, then backward, so a bar left over from the previous state would show.
                for (label, state) in allStates + allStates.reversed() {
                    show(item, state)
                    let at = "\(label), \(h.name), \(name.rawValue)"
                    XCTAssertEqual(item.activityState, state, at)
                    try assertBars(item, active: h.active, blocked: h.blocking > 0, waiting: h.waiting > 0, state: state, at)
                    try assertFill(item, active: h.active, blocked: h.blocking > 0, at)
                }
            }
        }
    }

    func testEveryStateIsDrawnAsBarsOnBuiltInRowsToo() throws {
        for name in appearances {
            for h in highlights {
                let item = makeItem(focus: builtIn("perri"), label: "Perri")
                item.appearance = try XCTUnwrap(NSAppearance(named: name))
                configure(item, h)
                for (label, state) in allStates + allStates.reversed() {
                    show(item, state)
                    let at = "built-in \(label), \(h.name), \(name.rawValue)"
                    try assertBars(item, active: h.active, blocked: h.blocking > 0, waiting: h.waiting > 0, state: state, at)
                    try assertFill(item, active: h.active, blocked: h.blocking > 0, at)
                }
            }
        }
    }

    // (M2) Height is the non-colour cue: unread is the full slot, activity is half of it, centred; same colour.
    func testActivityIsAHalfHeightCentredBarAndUnreadIsFullHeightInTheSameColour() throws {
        for indented in [false, true] {
            let item = makeItem(indented: indented)
            let height = item.bounds.height
            XCTAssertGreaterThan(height, 8)

            show(item, .unread(count: 3))
            let full = try XCTUnwrap(item.barFrames[3], "unread shows slot 3")
            let fullColor = item.drawnBars[3].color
            assertSameRect(full, NSRect(x: 9, y: 0, width: 3, height: height), "unread is the full slot")

            show(item, .activity)
            let half = try XCTUnwrap(item.barFrames[3], "activity shows slot 3")
            let halfColor = item.drawnBars[3].color
            assertSameRect(half, NSRect(x: 9, y: height / 4, width: 3, height: height / 2), "activity is half height, centred")
            XCTAssertEqual(half.height, full.height / 2, accuracy: 0.01)
            XCTAssertNotEqual(half.height, full.height, "the two read differently without colour")
            XCTAssertEqual(half.midY, full.midY, accuracy: 0.01, "centred on the row")
            XCTAssertEqual(half.minX, full.minX, accuracy: 0.01, "same slot")
            try assertSameColor(halfColor, Theme.focusActivityBar, "activity colour")
            try assertSameColor(fullColor, Theme.focusActivityBar, "unread colour")

            // And back, so the height constraint does not stick.
            show(item, .unread(count: 1))
            assertSameRect(try XCTUnwrap(item.barFrames[3]), full, "unread is full again after activity")
            show(item, .activity)
            assertSameRect(try XCTUnwrap(item.barFrames[3]), half, "activity is half again after unread")
            show(item, .none)
            XCTAssertNil(item.barFrames[3])
            show(item, .activity)
            assertSameRect(try XCTUnwrap(item.barFrames[3]), half, "activity from empty is half")
        }
    }

    func testTheUnreadCountChangesTheTooltipButNeverTheBar() throws {
        let item = makeItem()
        var seen: [NSRect] = []
        for count in [UInt64(1), 4, 99, 100_000] {
            show(item, .unread(count: count))
            seen.append(try XCTUnwrap(item.barFrames[3], "\(count)"))
        }
        for frame in seen.dropFirst() { assertSameRect(frame, seen[0], "the count is in the tooltip, not the bar") }
    }

    // (M1) The slot-3 bar never moves when another bar clears.
    func testTheActivityBarKeepsSlotThreeWhenOtherBarsClear() throws {
        for state in [FocusActivityState.unread(count: 3), .activity] {
            let item = makeItem()
            item.isActive = true
            setNeedsYou(item, blocking: 2, waiting: 7)
            show(item, state)
            let all = try XCTUnwrap(item.barFrames[3], "\(state)")
            XCTAssertEqual(all.minX, 9, accuracy: 0.01, "all four bars show: \(state)")
            XCTAssertEqual(item.barFrames.compactMap { $0 }.count, 4)

            let steps: [(String, () -> Void)] = [
                ("waiting clears", { self.setNeedsYou(item, blocking: 2, waiting: 0) }),
                ("blocking clears", { self.setNeedsYou(item, blocking: 0, waiting: 0) }),
                ("active clears", { item.isActive = false; self.relayout(item) }),
            ]
            for (what, step) in steps {
                step()
                let now = try XCTUnwrap(item.barFrames[3], "\(what): \(state)")
                assertSameRect(now, all, "slot 3 did not move when \(what): \(state)")
                XCTAssertEqual(now.minX, 9, accuracy: 0.01, "\(what): \(state)")
            }
            XCTAssertEqual(item.barFrames.compactMap { $0 }.count, 1, "only the activity bar is left: \(state)")

            // And the other bars coming back one at a time never push it.
            item.isActive = true; relayout(item)
            assertSameRect(try XCTUnwrap(item.barFrames[3]), all, "active returns: \(state)")
            setNeedsYou(item, blocking: 0, waiting: 7)
            assertSameRect(try XCTUnwrap(item.barFrames[3]), all, "waiting returns: \(state)")
            XCTAssertEqual(try XCTUnwrap(item.barFrames[2]).minX, 6, accuracy: 0.01)
        }
    }

    func testTheBarsAreDrawnBesideTheRedBlockingBarAndTheAmberWaitingBar() throws {
        let item = makeItem()
        setNeedsYou(item, blocking: 2, waiting: 7)
        show(item, .unread(count: 3))
        XCTAssertEqual(item.blockingPillText, "2")
        XCTAssertEqual(item.waitingPillText, "7")
        try assertBars(item, active: false, blocked: true, waiting: true, state: .unread(count: 3), "blocked and waiting and unread")
        let activityBar = try XCTUnwrap(item.barFrames[3])
        XCTAssertFalse(activityBar.intersects(try XCTUnwrap(item.barFrames[1])))
        XCTAssertFalse(activityBar.intersects(try XCTUnwrap(item.barFrames[2])))
    }

    func testSettingTheSameStateTwiceAndClearingItAreStable() throws {
        let item = makeItem()
        show(item, .unread(count: 4))
        let first = try XCTUnwrap(item.barFrames[3])
        show(item, .unread(count: 4))
        assertSameRect(try XCTUnwrap(item.barFrames[3]), first, "same state twice")
        show(item, .unread(count: 5))
        assertSameRect(try XCTUnwrap(item.barFrames[3]), first, "the count is in the tooltip, not the drawing")
        XCTAssertEqual(item.rowToolTip?.components(separatedBy: "\n").first, "5 new messages")
        show(item, .none)
        XCTAssertNil(item.barFrames[3])
        show(item, .none)
        XCTAssertNil(item.barFrames[3])
        XCTAssertTrue(item.drawnBars[3].isHidden)
    }

    // MARK: A problem folds into the red slot

    // (M3)
    func testAProblemShowsInTheRedSlotAndLeavesTheActivitySlotEmpty() throws {
        for name in appearances {
            for kind in [FocusActivityState.problem(.crashed), .problem(nil), .problem(.rateLimited)] {
                for active in [false, true] {
                    let item = makeItem()
                    item.appearance = try XCTUnwrap(NSAppearance(named: name))
                    item.isActive = active
                    show(item, kind)
                    let at = "\(kind), active \(active), \(name.rawValue)"
                    let red = try XCTUnwrap(item.barFrames[1], "the problem is the red bar: \(at)")
                    assertSameRect(red, item.barSlotFrames[1], "red bar is slot 1, full height: \(at)")
                    try assertSameColor(item.drawnBars[1].color, Theme.needsYouNow, "red: \(at)")
                    XCTAssertNil(item.barFrames[3], "slot 3 stays empty for a problem: \(at)")
                    XCTAssertTrue(item.drawnBars[3].isHidden, at)
                    XCTAssertNil(item.barFrames[2], "a problem is not waiting: \(at)")
                    XCTAssertEqual(item.barFrames[0] != nil, active, at)
                    try assertBars(item, active: active, blocked: false, waiting: false, state: kind, at)
                }
            }
        }
    }

    func testTheRedBarLeavesWhenTheProblemClearsAndSlotThreeTakesTheNewState() throws {
        let item = makeItem()
        show(item, .problem(.crashed))
        XCTAssertNotNil(item.barFrames[1])
        show(item, .unread(count: 2))
        XCTAssertNil(item.barFrames[1], "no blocking, no problem: no red bar")
        XCTAssertNotNil(item.barFrames[3])
        show(item, .problem(nil))
        XCTAssertNotNil(item.barFrames[1])
        XCTAssertNil(item.barFrames[3], "a problem displaces unread from slot 3")
        show(item, .none)
        XCTAssertNil(item.barFrames[1])
        XCTAssertNil(item.barFrames[3])
        XCTAssertEqual(item.barFrames.compactMap { $0 }.count, 0)
    }

    // (M5) A problem alone is a red bar, not a red row.
    func testAProblemAloneNeverShadesTheRowRed() throws {
        for name in appearances {
            let item = makeItem()
            item.appearance = try XCTUnwrap(NSAppearance(named: name))
            show(item, .problem(.crashed))
            try assertFill(item, active: false, blocked: false, "problem alone, \(name.rawValue)")
            if let fill = item.drawnFill, let color = NSColor(cgColor: fill) {
                XCTAssertEqual(try rgba(color).a, 0, accuracy: 0.005, "no fill at all for a problem alone, \(name.rawValue)")
            }
            XCTAssertNotNil(item.barFrames[1], "but the red bar shows")

            // Active keeps its own cornflower fill, not the red one.
            item.isActive = true
            relayout(item)
            try assertSameColor(item.drawnFill, Theme.cornflower.withAlphaComponent(0.12), "active + problem keeps the cornflower fill, \(name.rawValue)")

            // Clearing the problem restores the plain look, and a problem after a blocked row does not keep its red.
            item.isActive = false
            setNeedsYou(item, blocking: 1, waiting: 0)
            try assertSameColor(item.drawnFill, Theme.blockingRowFill, "blocked row is red, \(name.rawValue)")
            setNeedsYou(item, blocking: 0, waiting: 0)
            try assertFill(item, active: false, blocked: false, "blocking cleared, problem remains, \(name.rawValue)")
        }
    }

    func testBlockedAndProblemTogetherShareOneRedBarAndTheRedFill() throws {
        for name in appearances {
            let item = makeItem()
            item.appearance = try XCTUnwrap(NSAppearance(named: name))
            setNeedsYou(item, blocking: 1, waiting: 0)
            show(item, .none)
            let blockedOnly = try XCTUnwrap(item.barFrames[1])
            try assertSameColor(item.drawnBars[1].color, Theme.needsYouNow, "blocked only: red bar")
            try assertSameColor(item.drawnFill, Theme.blockingRowFill, "blocked only: red fill")

            show(item, .problem(.crashed))
            assertSameRect(try XCTUnwrap(item.barFrames[1]), blockedOnly, "both: still one red bar in slot 1")
            XCTAssertEqual(item.barFrames.compactMap { $0 }.count, 1, "both: exactly one bar, not two reds")
            try assertSameColor(item.drawnBars[1].color, Theme.needsYouNow, "both: red bar")
            try assertSameColor(item.drawnFill, Theme.blockingRowFill, "both: red fill")

            setNeedsYou(item, blocking: 0, waiting: 0)
            XCTAssertNotNil(item.barFrames[1], "problem only: the red bar stays")
            try assertFill(item, active: false, blocked: false, "problem only: no fill")

            show(item, .none)
            XCTAssertNil(item.barFrames[1], "neither: no red bar")
            try assertFill(item, active: false, blocked: false, "neither: no fill")
            XCTAssertEqual(item.barFrames.compactMap { $0 }.count, 0)
        }
    }

    // MARK: The slot table

    private struct RowKind {
        let name: String
        let focus: Focus
        let indented: Bool
        let noCodebase: Bool
    }

    private func rowKinds() -> [RowKind] {
        var kinds: [RowKind] = []
        for indented in [false, true] {
            kinds.append(RowKind(name: "dynamic", focus: Self.dynamicFocus(), indented: indented, noCodebase: false))
            kinds.append(RowKind(name: "dynamic no-codebase", focus: noCodebaseFocus(), indented: indented, noCodebase: true))
            kinds.append(RowKind(name: "built-in", focus: builtIn("perri"), indented: indented, noCodebase: false))
        }
        return kinds
    }

    /// (M1, M2, M3, M5) Every combination of {active, blocked, waiting} x slot-3 state {none, activity, unread, a
    /// problem} (a problem displaces slot 3), on every kind of row: each bar is in its own slot (the half bar
    /// excepted), absent bars are hidden, slot 1 is shown iff blocked or problem, slot 3 iff unread or activity, the
    /// name starts at the one x for its row kind, the fill is one of exactly three values chosen by (blocked,
    /// active) alone, and the row never changes height or moves its name.
    func testEverySlotComboKeepsEveryBarInItsSlotAndTheNameAndFillWhereTheyWere() throws {
        let states: [(String, FocusActivityState)] = [
            ("none", .none), ("activity", .activity), ("unread", .unread(count: 3)), ("problem", .problem(.crashed)),
        ]
        var combos: [(Bool, Bool, Bool, String, FocusActivityState)] = []
        for active in [false, true] {
            for blocked in [false, true] {
                for waiting in [false, true] {
                    for (label, state) in states { combos.append((active, blocked, waiting, label, state)) }
                }
            }
        }
        XCTAssertEqual(combos.count, 32)
        for kind in rowKinds() {
            // One row walked through every combination forward and backward, so a leftover from the previous one shows.
            let item = makeItem(focus: kind.focus, indented: kind.indented)
            let indent = kind.indented ? Theme.navChildIndent : 0
            let expectedNameX = (kind.noCodebase ? 30 : 18) + indent
            // An active row's name is semibold, so its text is wider: the baseline is per active state.
            let baselineLabels = [false, true].map { active -> NSRect in
                let row = makeItem(focus: kind.focus, indented: kind.indented)
                row.isActive = active
                relayout(row)
                return row.labelFrame
            }
            let baselineSecond = item.secondaryFrame
            let baselineHeight = item.frame.height
            let baselineBubble = item.noCodebaseGlyphFrame
            XCTAssertEqual(baselineBubble != nil, kind.noCodebase, "the bubble is static per focus: \(kind.name)")
            for (active, blocked, waiting, label, state) in combos + combos.reversed() {
                let at = "\(kind.name), indented \(kind.indented), active \(active), blocked \(blocked), waiting \(waiting), \(label)"
                item.isActive = active
                setNeedsYou(item, blocking: blocked ? 2 : 0, waiting: waiting ? 7 : 0)
                show(item, state)
                try assertBars(item, active: active, blocked: blocked, waiting: waiting, state: state, at)
                try assertFill(item, active: active, blocked: blocked, at)
                XCTAssertEqual(item.nameAlignmentFrame.minX, expectedNameX, accuracy: 0.01, "name x: \(at)")
                assertSameRect(item.labelFrame, baselineLabels[active ? 1 : 0], "the name does not move: \(at)")
                assertSameOptionalRect(item.secondaryFrame, baselineSecond, "the second line does not move: \(at)")
                assertSameOptionalRect(item.noCodebaseGlyphFrame, baselineBubble, "the bubble does not move or hide: \(at)")
                XCTAssertEqual(item.frame.height, baselineHeight, accuracy: 0.01, "row height: \(at)")
                if let bubble = item.noCodebaseGlyphFrame {
                    XCTAssertEqual(bubble.minX, 18 + indent, accuracy: 0.01, "the bubble sits after the bars: \(at)")
                    XCTAssertEqual(bubble.size, CGSize(width: 8, height: 8), at)
                    XCTAssertEqual(bubble.midY, item.nameAlignmentFrame.midY, accuracy: 0.51, at)
                }
            }
        }
    }

    /// The fill is one of exactly three values and nothing but (blocked, active) picks it.
    func testTheFillIsOneOfThreeValuesWhateverWaitingUnreadActivityOrProblemDo() throws {
        let others: [(Bool, FocusActivityState)] = allStates.flatMap { [(false, $0.1), (true, $0.1)] }
        for active in [false, true] {
            for blocked in [false, true] {
                let reference = makeItem()
                reference.isActive = active
                setNeedsYou(reference, blocking: blocked ? 1 : 0, waiting: 0)
                let baseline = reference.drawnFill.flatMap { NSColor(cgColor: $0) }
                for (waiting, state) in others {
                    let item = makeItem()
                    item.isActive = active
                    setNeedsYou(item, blocking: blocked ? 1 : 0, waiting: waiting ? 3 : 0)
                    show(item, state)
                    let now = item.drawnFill.flatMap { NSColor(cgColor: $0) }
                    let at = "active \(active), blocked \(blocked), waiting \(waiting), \(state)"
                    try assertFill(item, active: active, blocked: blocked, at)
                    if let baseline, let now {
                        let a = try rgba(baseline), b = try rgba(now)
                        XCTAssertEqual(a.r, b.r, accuracy: 0.005, at); XCTAssertEqual(a.g, b.g, accuracy: 0.005, at)
                        XCTAssertEqual(a.b, b.b, accuracy: 0.005, at); XCTAssertEqual(a.a, b.a, accuracy: 0.005, at)
                    } else {
                        XCTAssertEqual(baseline == nil, now == nil, at)
                    }
                }
            }
        }
    }

    // MARK: No separate mark view; where the name starts

    func testNameLeadingIsEighteenAndNoActivityMarkViewExists() throws {
        XCTAssertLessThan(NavTabItem.nameLeading, 22, "the 8 pt mark slot is gone from the name's inset")
        XCTAssertEqual(NavTabItem.nameLeading, 18)
        XCTAssertEqual(NavTabItem.nameLeading + Theme.navChildIndent, 30, "an indented row starts at 30")
        XCTAssertEqual(NavTabItem.noCodebaseNameLeading, 30)

        for kind in rowKinds() {
            let item = makeItem(focus: kind.focus, indented: kind.indented)
            let indent = kind.indented ? Theme.navChildIndent : 0
            // Everything lit at once: every bar, the heaviest slot-3 state, then each of the others.
            item.isActive = true
            setNeedsYou(item, blocking: 2, waiting: 7)
            for (label, state) in allStates {
                show(item, state)
                let at = "\(kind.name), indented \(kind.indented), \(label)"
                XCTAssertEqual(item.nameAlignmentFrame.minX, (kind.noCodebase ? 30 : 18) + indent, accuracy: 0.01, at)
                XCTAssertEqual(item.noCodebaseGlyphFrame != nil, kind.noCodebase, "bubble only on no-codebase rows: \(at)")
                if !kind.noCodebase { XCTAssertNil(item.noCodebaseGlyphFrame, at) }

                // The only visible views wholly in front of the name's inset are the bars (and the bubble).
                let limit = (kind.noCodebase ? NavTabItem.noCodebaseNameLeading : NavTabItem.nameLeading) + indent
                let allowed = item.barSlotFrames + [expectedHalfBar(height: item.bounds.height)] + [item.noCodebaseGlyphFrame].compactMap { $0 }
                let lead = item.subviews.filter { !$0.isHidden && $0.frame.maxX <= limit + 0.01 && $0.frame.minX < limit - 0.01 }
                XCTAssertLessThanOrEqual(lead.count, kind.noCodebase ? 5 : 4, "at most the four bars (and the bubble): \(at)")
                func sameFrame(_ a: NSRect, _ b: NSRect) -> Bool {
                    abs(a.minX - b.minX) < 0.01 && abs(a.minY - b.minY) < 0.01
                        && abs(a.width - b.width) < 0.01 && abs(a.height - b.height) < 0.01
                }
                for view in lead {
                    XCTAssertTrue(allowed.contains { sameFrame($0, view.frame) },
                                  "a view in the leading inset that is not a bar or the bubble: \(view.frame): \(at)")
                }
                // No ring, dot or glyph-sized view anywhere in the row other than the bubble.
                for view in item.subviews where !view.isHidden && view.frame.size == CGSize(width: 8, height: 8) {
                    XCTAssertEqual(view.frame, item.noCodebaseGlyphFrame, "only the no-codebase bubble is 8 x 8: \(at)")
                }
            }
        }
        // Regular and built-in rows have no bubble at all.
        XCTAssertNil(makeItem().noCodebaseGlyphFrame)
        XCTAssertNil(makeItem(focus: builtIn("mother"), label: "Mother").noCodebaseGlyphFrame)
    }

    // (M4)
    func testTheNameStartsAtNameLeadingWhateverTheBarsShow() throws {
        // The name's alignment rect (its frame less the text field's own 2 pt padding) starts at `nameLeading`,
        // plus the child indent for a nested row, however the bars are.
        for (indented, focus) in [(false, Optional<Focus>.none), (true, Optional<Focus>.none),
                                  (false, Optional(builtIn("perri"))), (true, Optional(builtIn("perri")))] {
            let expected = NavTabItem.nameLeading + (indented ? Theme.navChildIndent : 0)
            for (label, state) in allStates {
                let item = makeItem(focus: focus, indented: indented)
                show(item, state)
                XCTAssertEqual(item.nameAlignmentFrame.minX, expected, accuracy: 0.01,
                               "name, indented \(indented), built-in \(focus != nil), \(label)")
                if let second = item.secondaryFrame {
                    XCTAssertEqual(second.minX, item.labelFrame.minX, accuracy: 0.01,
                                   "a built-in's second line lines up with its name, indented \(indented), \(label)")
                }
            }
        }
    }

    // (M4)
    func testTheNameNeverShiftsWhenUnreadActivityOrProblemComesAndGoes() throws {
        for kind in rowKinds() {
            let item = makeItem(focus: kind.focus, indented: kind.indented)
            let at = "\(kind.name), indented \(kind.indented)"
            let label = item.labelFrame, aligned = item.nameAlignmentFrame, second = item.secondaryFrame
            let pill = item.pillFrame, bubble = item.noCodebaseGlyphFrame, frame = item.frame
            for (name, state) in allStates + allStates.reversed() + [("none", FocusActivityState.none)] {
                show(item, state)
                assertSameRect(item.labelFrame, label, "name: \(name), \(at)")
                assertSameRect(item.nameAlignmentFrame, aligned, "name alignment: \(name), \(at)")
                assertSameOptionalRect(item.secondaryFrame, second, "second line: \(name), \(at)")
                assertSameOptionalRect(item.pillFrame, pill, "pill: \(name), \(at)")
                assertSameOptionalRect(item.noCodebaseGlyphFrame, bubble, "bubble: \(name), \(at)")
                assertSameRect(item.frame, frame, "row height: \(name), \(at)")
            }
        }
    }

    // MARK: Narrow widths

    func testNarrowRowsNeverLetTheBarsOverlapTheName() throws {
        // 120 pt is far narrower than the sidebar is: the four bar slots take 12 pt and the name starts at 18 (indented: more).
        for width in stride(from: CGFloat(200), through: 120, by: -10) {
            for indented in [false, true] {
                for withBars in [false, true] {
                    let reference = makeItem(width: width, indented: indented)
                    let item = makeItem(width: width, indented: indented)
                    if withBars {
                        reference.isActive = true; setNeedsYou(reference, blocking: 2, waiting: 7)
                        item.isActive = true; setNeedsYou(item, blocking: 2, waiting: 7)
                    }
                    let referenceLabel = reference.labelFrame
                    let referenceSecond = reference.secondaryFrame
                    let referenceSlots = reference.barSlotFrames
                    for (label, state) in shownStates + [("none", FocusActivityState.none)] {
                        show(item, state)
                        let at = "\(label), \(Int(width)) pt, indented \(indented), markers \(withBars)"
                        assertSameRect(item.labelFrame, referenceLabel, "the name did not move: \(at)")
                        assertSameOptionalRect(item.secondaryFrame, referenceSecond, "the second line did not move: \(at)")
                        assertSameRect(item.frame, reference.frame, "row height: \(at)")
                        for (a, b) in zip(item.barSlotFrames, referenceSlots) { assertSameRect(a, b, "the slots did not move: \(at)") }
                        try assertBars(item, active: withBars, blocked: withBars, waiting: withBars, state: state, at)
                        XCTAssertGreaterThanOrEqual(item.nameAlignmentFrame.minX, 12, "the name starts after the four slots: \(at)")
                        for frame in item.barFrames.compactMap({ $0 }) {
                            XCTAssertFalse(frame.intersects(item.labelFrame), "a bar overlaps the name: \(at)")
                            XCTAssertLessThanOrEqual(frame.maxX, 12.01, "bars stay in the four slots: \(at)")
                            XCTAssertGreaterThanOrEqual(frame.minX, 0, "bar inside the row: \(at)")
                            if let second = item.secondaryFrame { XCTAssertFalse(frame.intersects(second), "a bar overlaps the second line: \(at)") }
                        }
                    }
                }
            }
        }
    }

    // MARK: Built-in rows keep their own pill

    func testABuiltInRowsBarsSitBesideItsOwnPillWithoutMovingEitherOrTheName() throws {
        for focus in Focus.builtIns {
            let tag = focus.agentTag
            let plain = makeItem(focus: focus, label: tag.capitalized)
            plain.setBadge(FocusBadge(pill: "12", accessibilityLabel: "\(tag), 12"))
            relayout(plain)
            let pill = try XCTUnwrap(plain.pillFrame, tag)

            for (label, state) in shownStates {
                let item = makeItem(focus: focus, label: tag.capitalized)
                item.setBadge(FocusBadge(pill: "12", accessibilityLabel: "\(tag), 12"))
                show(item, state)
                XCTAssertEqual(item.pillText, "12", "\(tag) \(label)")
                assertSameRect(try XCTUnwrap(item.pillFrame), pill, "own pill of \(tag), \(label)")
                assertSameRect(item.labelFrame, plain.labelFrame, "name of \(tag), \(label)")
                assertSameOptionalRect(item.secondaryFrame, plain.secondaryFrame, "second line of \(tag), \(label)")
                assertSameRect(item.frame, plain.frame, "row height of \(tag), \(label)")
                try assertBars(item, active: false, blocked: false, waiting: false, state: state, "\(tag) \(label)")
                for bar in item.barFrames.compactMap({ $0 }) {
                    XCTAssertFalse(bar.intersects(try XCTUnwrap(item.pillFrame)), "\(tag) \(label)")
                    XCTAssertLessThan(bar.maxX, item.pillFrame!.minX, "the bars are at the other end from the pill")
                }
            }
        }
    }

    func testTheBuiltInsAreTheFiveTheSpecNames() {
        XCTAssertEqual(Set(Focus.builtIns.map(\.agentTag)), ["fred", "mother", "perri", "teri", "huey"])
    }

    // MARK: Tooltip

    private func needsYou(_ item: NavTabItem, _ blocking: Int, _ waiting: Int) { setNeedsYou(item, blocking: blocking, waiting: waiting) }

    /// The row's tooltip is the counts, then what the state says, then the branch (a regular row has no second
    /// line, so the tooltip carries it); each present part on its own line.
    func testTheTooltipJoinsCountsThenTheStateThenTheBranch() {
        let cases: [(String, Int, Int, FocusActivityState, String?)] = [
            ("none", 0, 0, .none, "main"),
            ("blocked", 1, 0, .none, "1 approval blocking\nmain"),
            ("blocked 2, waiting 7", 2, 7, .none, "2 approvals blocking, 7 items waiting\nmain"),
            ("problem", 0, 0, .problem(.crashed), "Problem: the session crashed\nmain"),
            ("blocked and problem", 1, 0, .problem(.crashed), "1 approval blocking\nProblem: the session crashed\nmain"),
            ("unread", 0, 0, .unread(count: 3), "3 new messages\nmain"),
            ("unread 1", 0, 0, .unread(count: 1), "1 new message\nmain"),
            ("activity", 0, 0, .activity, "Activity since you last looked\nmain"),
            ("everything", 2, 7, .unread(count: 3), "2 approvals blocking, 7 items waiting\n3 new messages\nmain"),
        ]
        for (name, blocking, waiting, state, tip) in cases {
            let item = makeItem()
            needsYou(item, blocking, waiting)
            show(item, state)
            XCTAssertEqual(item.rowToolTip, tip, name)
        }
    }

    func testARegularRowWithNoBranchHasATooltipOnlyWhenThereIsSomethingToSay() {
        let item = makeItem(branch: "")
        XCTAssertNil(item.rowToolTip, "nothing to say")
        show(item, .none)
        XCTAssertNil(item.rowToolTip)
        show(item, .unread(count: 3))
        XCTAssertEqual(item.rowToolTip, "3 new messages")
        show(item, .problem(.crashed))
        XCTAssertEqual(item.rowToolTip, "Problem: the session crashed")
        needsYou(item, 1, 0)
        XCTAssertEqual(item.rowToolTip, "1 approval blocking\nProblem: the session crashed")
        show(item, .none)
        needsYou(item, 0, 0)
        XCTAssertNil(item.rowToolTip)
    }

    func testTheTooltipSaysWhatTheBarsMean() {
        let cases: [(FocusActivityState, String)] = [
            (.none, "main"),
            (.activity, "Activity since you last looked\nmain"),
            (.unread(count: 1), "1 new message\nmain"),
            (.unread(count: 3), "3 new messages\nmain"),
            (.unread(count: 100_000), "100000 new messages\nmain"),
            (.problem(.crashed), "Problem: the session crashed\nmain"),
            (.problem(.rateLimited), "Problem: a turn hit a usage limit\nmain"),
            (.problem(nil), "Problem: something went wrong\nmain"),
        ]
        for (state, tip) in cases {
            let item = makeItem()
            show(item, state)
            XCTAssertEqual(item.rowToolTip, tip, "\(state)")
        }
    }

    func testTheTooltipFollowsTheState() {
        let item = makeItem()
        show(item, .unread(count: 3))
        XCTAssertEqual(item.rowToolTip, "3 new messages\nmain")
        show(item, .problem(.crashed))
        XCTAssertEqual(item.rowToolTip, "Problem: the session crashed\nmain")
        show(item, .unread(count: 4))
        XCTAssertEqual(item.rowToolTip, "4 new messages\nmain")
        show(item, .none)
        XCTAssertEqual(item.rowToolTip, "main", "back to just the branch")
    }

    func testABuiltInRowsTooltipHasNoSecondaryLine() {
        // A built-in draws its own second line, so its tooltip carries only the counts and the state.
        let item = makeItem(focus: builtIn("perri"), label: "Perri", branch: "main")
        XCTAssertNil(item.rowToolTip)
        show(item, .unread(count: 3))
        XCTAssertEqual(item.rowToolTip, "3 new messages")
        show(item, .problem(.crashed))
        XCTAssertEqual(item.rowToolTip, "Problem: the session crashed")
        needsYou(item, 1, 0)
        XCTAssertEqual(item.rowToolTip, "1 approval blocking\nProblem: the session crashed")
        show(item, .activity)
        XCTAssertEqual(item.rowToolTip, "1 approval blocking\nActivity since you last looked")
        show(item, .none)
        needsYou(item, 0, 0)
        XCTAssertNil(item.rowToolTip)
    }

    // MARK: Accessibility

    private let attentionBadge = FocusBadge(pill: "1", detail: "1 awaiting", level: .attention, accessibilityLabel: "Mother, 1 awaiting")

    func testARowWithNoBadgeAndNoActivityAddsNothingToItsAccessibility() {
        // A regular focus row is always one element labelled with its name (#448); a built-in row with
        // nothing to say is not an element. Neither says anything about activity.
        let item = makeItem()
        XCTAssertTrue(item.isAccessibilityElement())
        XCTAssertEqual(item.accessibilityLabel(), "Cody in Nostromo")
        show(item, .none)
        XCTAssertTrue(item.isAccessibilityElement())
        XCTAssertEqual(item.accessibilityLabel(), "Cody in Nostromo")

        let builtIn = makeItem(focus: builtIn("mother"), label: "Mother")
        show(builtIn, .none)
        XCTAssertFalse(builtIn.isAccessibilityElement())
        XCTAssertNil(builtIn.accessibilityLabel())
    }

    func testABadgeAloneKeepsItsLabelExactlyAsBefore() {
        let item = makeItem(focus: builtIn("mother"), label: "Mother")
        item.setBadge(attentionBadge)
        XCTAssertTrue(item.isAccessibilityElement())
        XCTAssertEqual(item.accessibilityLabel(), "Mother, 1 awaiting, needs your attention")

        let pills = makeItem()
        pills.setBadge(FocusBadge.needsYou(blocking: 2, waiting: 7))
        XCTAssertEqual(pills.accessibilityLabel(), "2 approvals blocking, 7 items waiting")
    }

    func testActivityAloneMakesTheRowAButtonThatReadsItsNameAndThePhrase() {
        let cases: [(FocusActivityState, String)] = [
            (.activity, "Cody in Nostromo, activity since you last looked"),
            (.unread(count: 1), "Cody in Nostromo, unread response"),
            (.unread(count: 3), "Cody in Nostromo, 3 unread responses"),
            (.problem(.crashed), "Cody in Nostromo, problem: the session crashed"),
            (.problem(nil), "Cody in Nostromo, problem: something went wrong"),
        ]
        for (state, label) in cases {
            let item = makeItem(label: "Cody in Nostromo")
            show(item, state)
            XCTAssertTrue(item.isAccessibilityElement(), "\(state)")
            XCTAssertEqual(item.accessibilityRole(), .button, "\(state)")
            XCTAssertEqual(item.accessibilityLabel(), label, "\(state)")
        }
    }

    func testTheActivityLabelUsesTheRowsCurrentName() {
        let item = makeItem(label: "Cody in Nostromo")
        show(item, .unread(count: 2))
        item.displayOverride = "Renamed focus"
        XCTAssertEqual(item.accessibilityLabel(), "Renamed focus, 2 unread responses")
    }

    func testABadgeAndActivityReadTheBadgeFirstThenThePhrase() {
        let item = makeItem()
        item.setBadge(FocusBadge.needsYou(blocking: 2, waiting: 7))
        show(item, .unread(count: 3))
        XCTAssertEqual(item.accessibilityLabel(), "2 approvals blocking, 7 items waiting, 3 unread responses")
        XCTAssertTrue(item.isAccessibilityElement())
        XCTAssertEqual(item.accessibilityRole(), .button)

        let attention = makeItem(focus: builtIn("mother"), label: "Mother")
        attention.setBadge(attentionBadge)
        show(attention, .problem(.apiError))
        XCTAssertEqual(attention.accessibilityLabel(),
                       "Mother, 1 awaiting, needs your attention, problem: a turn ended on an API error",
                       "the badge's own attention suffix stays with the badge")
    }

    func testTheLabelDoesNotDependOnWhichOfBadgeAndActivityWasSetFirst() {
        let badgeFirst = makeItem()
        badgeFirst.setBadge(FocusBadge.needsYou(blocking: 2, waiting: 7))
        show(badgeFirst, .unread(count: 3))

        let activityFirst = makeItem()
        show(activityFirst, .unread(count: 3))
        activityFirst.setBadge(FocusBadge.needsYou(blocking: 2, waiting: 7))

        XCTAssertEqual(activityFirst.accessibilityLabel(), badgeFirst.accessibilityLabel())
        XCTAssertEqual(activityFirst.accessibilityLabel(), "2 approvals blocking, 7 items waiting, 3 unread responses")
    }

    func testClearingActivityRestoresTheBadgeOnlyLabelExactly() {
        let item = makeItem(focus: builtIn("mother"), label: "Mother")
        item.setBadge(attentionBadge)
        let badgeOnly = item.accessibilityLabel()
        show(item, .unread(count: 3))
        XCTAssertNotEqual(item.accessibilityLabel(), badgeOnly)
        show(item, .none)
        XCTAssertEqual(item.accessibilityLabel(), badgeOnly)
        XCTAssertEqual(item.accessibilityLabel(), "Mother, 1 awaiting, needs your attention")
        XCTAssertTrue(item.isAccessibilityElement())
    }

    func testClearingTheBadgeWhileActivityRemainsLeavesTheActivityLabelAlone() {
        let item = makeItem(label: "Cody in Nostromo")
        item.setBadge(FocusBadge.needsYou(blocking: 2, waiting: 7))
        show(item, .unread(count: 3))
        item.setBadge(nil)
        XCTAssertTrue(item.isAccessibilityElement())
        XCTAssertEqual(item.accessibilityLabel(), "Cody in Nostromo, 3 unread responses")
    }

    func testClearingBothRestoresTheRowsPlainAccessibility() {
        // Regular row: back to one element labelled with its name. Built-in row: back to a non-element.
        for (focus, label, plainIsElement) in [(Optional<Focus>.none, "Cody in Nostromo", true),
                                               (Optional(builtIn("mother")), "Mother", false)] {
            let item = makeItem(focus: focus, label: label)
            item.setBadge(FocusBadge.needsYou(blocking: 2, waiting: 7))
            show(item, .activity)
            show(item, .none)
            item.setBadge(nil)
            XCTAssertEqual(item.isAccessibilityElement(), plainIsElement, label)
            XCTAssertEqual(item.accessibilityLabel(), plainIsElement ? label : nil, label)

            let other = makeItem(focus: focus, label: label)
            show(other, .activity)
            other.setBadge(FocusBadge.needsYou(blocking: 1, waiting: 0))
            other.setBadge(nil)
            show(other, .none)
            XCTAssertEqual(other.isAccessibilityElement(), plainIsElement, label)
            XCTAssertEqual(other.accessibilityLabel(), plainIsElement ? label : nil, label)
        }
    }

    func testTheLabelFollowsTheStateAsItChanges() {
        let item = makeItem(label: "Cody in Nostromo")
        show(item, .activity)
        XCTAssertEqual(item.accessibilityLabel(), "Cody in Nostromo, activity since you last looked")
        show(item, .unread(count: 1))
        XCTAssertEqual(item.accessibilityLabel(), "Cody in Nostromo, unread response")
        show(item, .problem(.stopped))
        XCTAssertEqual(item.accessibilityLabel(), "Cody in Nostromo, problem: the session was stopped")
    }
}

// MARK: - The real rows in a real TabBarView

final class FocusActivityRowSidebarTests: XCTestCase {

    private final class FixedWindow: NSWindow {
        override func constrainFrameRect(_ frameRect: NSRect, to screen: NSScreen?) -> NSRect { frameRect }
    }

    /// What the provider answers, changeable between `refreshActivity()` calls.
    private final class StateBox {
        var forAll: FocusActivityState = .none
        var perTag: [String: FocusActivityState] = [:]
        func state(_ tag: String) -> FocusActivityState { perTag[tag] ?? forAll }
    }

    private final class CountingRequester: SessionListRequesting {
        private(set) var requests = 0
        func requestSessionList() { requests += 1 }
    }

    private struct Sidebar {
        let tabBar: TabBarView
        let window: NSWindow
    }

    private struct Shot {
        let frame: NSRect
        let label: NSRect
        let secondary: NSRect?
        let bars: [NSRect?]
        let slots: [NSRect]
        let nameAlignment: NSRect
        let ownPill: NSRect?
        let attentionDot: NSRect?
        let bubble: NSRect?
    }

    private static let e2eWindowID = 9_000_011

    /// Every pull request runs one representative width (the first, the real sidebar width) of each sweep; with
    /// `NOSTROMO_FULL_SWEEP=1` (the nightly, or a dispatch) the whole list runs. docs/ci.md "Full width sweep".
    static func sweepWidths(_ all: [CGFloat], environment: [String: String] = ProcessInfo.processInfo.environment) -> [CGFloat] {
        environment["NOSTROMO_FULL_SWEEP"] == "1" ? all : Array(all.prefix(1))
    }

    func testTheFullWidthSweepRunsEveryWidthOnlyWhenTheFlagIsSet() {
        let all: [CGFloat] = [Theme.sidebarWidth, 140, 220]
        XCTAssertEqual(Self.sweepWidths(all, environment: [:]), [Theme.sidebarWidth])
        XCTAssertEqual(Self.sweepWidths(all, environment: ["NOSTROMO_FULL_SWEEP": "0"]), [Theme.sidebarWidth])
        XCTAssertEqual(Self.sweepWidths(all, environment: ["NOSTROMO_FULL_SWEEP": "1"]), all)
    }

    private var box = StateBox()
    private var originalRefresher: SessionListRefresher!
    private var e2eTag: String?
    private var originalCoordinator: FocusActivityCoordinator!
    private var e2eSuite: String!

    override func setUp() {
        super.setUp()
        _ = NSApplication.shared
        box = StateBox()
        // The end-to-end test reports a visible window to the shared store: keep any request it causes off the daemon.
        originalRefresher = AppStore.shared.sessionListRefresher
        AppStore.shared.sessionListRefresher = SessionListRefresher(requester: CountingRequester(), schedule: { _, _, _ in {} })
        // A private defaults suite: the standard domain is never touched.
        e2eSuite = "test.fa-row.\(UUID())"
        let defaults = UserDefaults(suiteName: e2eSuite)!
        defaults.removePersistentDomain(forName: e2eSuite)
        originalCoordinator = AppStore.shared.focusActivity
        AppStore.shared.installFocusActivityForTesting(FocusActivityCoordinator(store: FocusSeenStore(defaults: defaults)))
        addTeardownBlock { [suite = self.e2eSuite!] in
            UserDefaults(suiteName: suite)?.removePersistentDomain(forName: suite)
            UserDefaults.standard.removeSuite(named: suite)
        }
    }

    override func tearDown() {
        AppStore.shared.focusActivity.reportWindow(id: Self.e2eWindowID, sighting: nil)
        e2eTag = nil
        AppStore.shared.installFocusActivityForTesting(originalCoordinator)
        originalCoordinator = nil
        AppStore.shared.sessionListRefresher = originalRefresher
        originalRefresher = nil
        super.tearDown()
    }

    // MARK: Rig

    private func makeFocuses() -> [Focus] {
        func dynamic(_ id: String, _ agent: String, _ repo: String, org: String) -> Focus {
            Focus(id: id, agentTag: agent, projectPath: "/tmp/fa-row-nonexistent/\(repo)", isBuiltIn: false, org: org, sessionSummary: nil)
        }
        return Focus.builtIns + [
            dynamic("farow-1", "claudia", "admin-portal", org: "Carefeed"),
            dynamic("farow-2", "cody",    "admin-portal", org: "Carefeed"),
            dynamic("farow-3", "claudia", "nostromo",     org: "Carefeed"),
            dynamic("farow-4", "cody",    "acme-web",     org: "Acme"),
            dynamic("farow-5", "redd",    "acme-web",     org: "Acme"),
        ]
    }

    private func makeSidebar(width: CGFloat = Theme.sidebarWidth, focuses: [Focus]? = nil,
                             usingTestProvider: Bool = true) -> Sidebar {
        let size = NSSize(width: width, height: 900)
        let tabBar = TabBarView(frame: NSRect(origin: .zero, size: size))
        tabBar.autoresizingMask = [.width, .height]
        let window = FixedWindow(contentRect: NSRect(origin: NSPoint(x: 60, y: 60), size: size),
                                 styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.appearance = NSAppearance(named: .darkAqua)
        window.contentView = tabBar
        window.alphaValue = 0
        window.orderFront(nil)
        addTeardownBlock {
            window.orderOut(nil)
            window.contentView = nil
        }
        if usingTestProvider {
            let box = self.box
            tabBar.activityStateProvider = { box.state($0) }
        }
        tabBar.setFocuses(focuses ?? makeFocuses())
        settle(window)
        return Sidebar(tabBar: tabBar, window: window)
    }

    private func settle(_ window: NSWindow, turns: Int = 10) {
        for _ in 0 ..< turns {
            RunLoop.main.run(until: Date().addingTimeInterval(0.03))
            window.contentView?.layoutSubtreeIfNeeded()
            window.displayIfNeeded()
        }
    }

    @discardableResult
    private func waitUntil(timeout: TimeInterval = 5, file: StaticString = #filePath, line: UInt = #line,
                           _ condition: () -> Bool) -> Bool {
        let deadline = Date().addingTimeInterval(timeout)
        while !condition() {
            if Date() >= deadline { XCTFail("condition not met within \(timeout)s", file: file, line: line); return false }
            RunLoop.main.run(until: Date().addingTimeInterval(0.02))
        }
        return true
    }

    private func scrollView(in view: NSView) -> NSScrollView? {
        if let scroll = view as? NSScrollView { return scroll }
        for sub in view.subviews { if let found = scrollView(in: sub) { return found } }
        return nil
    }

    private func documentView(_ sidebar: Sidebar) throws -> NSView {
        let scroll = try XCTUnwrap(scrollView(in: sidebar.tabBar), "the sidebar has a scroll view")
        return try XCTUnwrap(scroll.documentView, "the sidebar has a document view")
    }

    private func items(_ sidebar: Sidebar) throws -> [NavTabItem] {
        try documentView(sidebar).subviews.compactMap { $0 as? NavTabItem }
    }

    private func documentHeight(_ sidebar: Sidebar) throws -> CGFloat { try documentView(sidebar).frame.height }

    private func shot(_ item: NavTabItem) -> Shot {
        Shot(frame: item.frame, label: item.labelFrame, secondary: item.secondaryFrame, bars: item.barFrames, slots: item.barSlotFrames,
             nameAlignment: item.nameAlignmentFrame, ownPill: item.pillFrame, attentionDot: item.attentionDotFrame,
             bubble: item.noCodebaseGlyphFrame)
    }

    private func assertSameShot(_ a: Shot, _ b: Shot, _ context: String, file: StaticString = #filePath, line: UInt = #line) {
        assertSameRect(a.frame, b.frame, "row frame (height!): \(context)", file: file, line: line)
        assertSameRect(a.label, b.label, "name: \(context)", file: file, line: line)
        assertSameOptionalRect(a.secondary, b.secondary, "second line: \(context)", file: file, line: line)
        assertSameRect(a.nameAlignment, b.nameAlignment, "name alignment: \(context)", file: file, line: line)
        // The bars' own frames legitimately differ by state (they are checked against the rules, not the baseline).
        XCTAssertEqual(a.bars.count, 4, "four bar frames: \(context)", file: file, line: line)
        assertSameOptionalRect(a.bubble, b.bubble, "bubble: \(context)", file: file, line: line)
        assertSameOptionalRect(a.ownPill, b.ownPill, "own pill: \(context)", file: file, line: line)
        assertSameOptionalRect(a.attentionDot, b.attentionDot, "attention dot: \(context)", file: file, line: line)
        XCTAssertEqual(a.slots.count, b.slots.count, "slot count: \(context)", file: file, line: line)
        for (x, y) in zip(a.slots, b.slots) { assertSameRect(x, y, "bar slot: \(context)", file: file, line: line) }
    }

    private struct Decoration {
        let name: String
        let environments: [String]
        let attention: Bool
        let pills: Bool   // the needs-you markers (and a built-in's own pill)
    }

    private let decorations: [Decoration] = [
        Decoration(name: "plain", environments: [], attention: false, pills: false),
        Decoration(name: "markers", environments: [], attention: false, pills: true),
        Decoration(name: "environment tag and attention dot", environments: ["production"], attention: true, pills: false),
        Decoration(name: "everything", environments: ["production"], attention: true, pills: true),
    ]

    private func decorate(_ sidebar: Sidebar, _ d: Decoration) throws {
        for item in try items(sidebar) {
            item.environments = d.environments
            item.needsAttention = d.attention
            if d.pills {
                if item.focus.isBuiltIn {
                    item.setBadge(FocusBadge(pill: "12", level: .needsYouNow, accessibilityLabel: "\(item.focus.agentTag), 12",
                                             blocking: 2, waiting: 7))
                } else {
                    item.setBadge(FocusBadge.needsYou(blocking: 2, waiting: 7))
                }
            } else {
                item.setBadge(nil)
            }
        }
        settle(sidebar.window, turns: 4)
    }

    private func flip(_ sidebar: Sidebar, to state: FocusActivityState) {
        box.forAll = state
        sidebar.tabBar.refreshActivity()
        settle(sidebar.window, turns: 4)
    }

    // MARK: The rig itself is not vacuous

    func testTheRowsAreRealAndLaidOutByTheAppsOwnConstraints() throws {
        let sidebar = makeSidebar()
        let rows = try items(sidebar)
        XCTAssertEqual(rows.count, Focus.builtIns.count + 5, "the built-ins and five dynamic focuses")
        for item in rows {
            XCTAssertGreaterThan(item.frame.width, Theme.sidebarWidth - 10, item.focus.id)
            XCTAssertEqual(item.frame.height, item.focus.isBuiltIn ? Theme.navItemSubtitleHeight : Theme.navItemHeight,
                           "\(item.focus.id) is pinned to its real row height by TabBarView (built-ins keep a second line)")
            XCTAssertGreaterThan(item.labelFrame.width, 10, "the name has been laid out: \(item.focus.id)")
        }
        XCTAssertGreaterThan(try documentHeight(sidebar), 8 * Theme.navItemHeight)
        let xs = Set(rows.map { $0.nameAlignmentFrame.minX })
        let top = NavTabItem.nameLeading, nested = NavTabItem.nameLeading + Theme.navChildIndent
        XCTAssertTrue(xs.isSubset(of: [top, nested]), "names start at nameLeading (and the child indent when nested): \(xs)")
        XCTAssertTrue(xs.contains(nested), "some rows are nested, so both indents are exercised")
    }

    // MARK: Nothing moves

    func testFlippingTheStateNeverMovesAnythingInTheRealRows() throws {
        for width in Self.sweepWidths([Theme.sidebarWidth, 140, 220]) {
            for d in decorations {
                let sidebar = makeSidebar(width: width)
                try decorate(sidebar, d)
                let rows = try items(sidebar)
                let ids = rows.map { ObjectIdentifier($0) }
                let baseline = rows.map(shot)
                let height = try documentHeight(sidebar)
                XCTAssertGreaterThan(height, 100)

                for (label, state) in allStates {
                    flip(sidebar, to: state)
                    let now = try items(sidebar)
                    XCTAssertEqual(now.map { ObjectIdentifier($0) }, ids, "no row was rebuilt: \(label), \(d.name), \(Int(width)) pt")
                    XCTAssertEqual(try documentHeight(sidebar), height, accuracy: 0.01,
                                   "document height: \(label), \(d.name), \(Int(width)) pt")
                    for (item, before) in zip(now, baseline) {
                        assertSameShot(shot(item), before, "\(item.focus.id), \(label), \(d.name), \(Int(width)) pt")
                        XCTAssertEqual(item.activityState, state, "\(item.focus.id) was refreshed in place")
                        try assertBars(item, active: item.isActive, blocked: item.blockingPillText != nil,
                                       waiting: item.waitingPillText != nil, state: state,
                                       "\(item.focus.id), \(label), \(d.name), \(Int(width)) pt")
                    }
                }
                flip(sidebar, to: .none)
                for (item, before) in zip(try items(sidebar), baseline) {
                    assertSameShot(shot(item), before, "back to none: \(item.focus.id), \(d.name), \(Int(width)) pt")
                    try assertBars(item, active: item.isActive, blocked: item.blockingPillText != nil,
                                   waiting: item.waitingPillText != nil, state: .none, "back to none: \(item.focus.id), \(d.name)")
                }
            }
        }
    }

    func testRefreshActivityUpdatesRowsInPlaceWithoutRebuildingThem() throws {
        let sidebar = makeSidebar()
        let rows = try items(sidebar)
        let ids = rows.map { ObjectIdentifier($0) }
        let rebuiltBefore = RebuildCounters.snapshot["sidebarRebuilt"] ?? 0

        for (_, state) in allStates + allStates.reversed() {
            flip(sidebar, to: state)
        }
        sidebar.tabBar.refreshActivity()
        sidebar.tabBar.refreshActivity()

        XCTAssertEqual(try items(sidebar).map { ObjectIdentifier($0) }, ids, "the very same NavTabItem instances remain")
        XCTAssertEqual(RebuildCounters.snapshot["sidebarRebuilt"] ?? 0, rebuiltBefore, "the sidebar was not torn down and rebuilt")
    }

    // MARK: Geometry that a pinned-height helper cannot fake

    func testTheBarsNeverTouchAnythingElseInARealRow() throws {
        for width in Self.sweepWidths([Theme.sidebarWidth, 140]) {
            for d in decorations {
                for highlighted in [false, true] {
                    let sidebar = makeSidebar(width: width)
                    try decorate(sidebar, d)
                    if highlighted {
                        // Selected rows draw the blue bar at the leading edge; blocked rows add the red one.
                        sidebar.tabBar.activeFocus = try XCTUnwrap(items(sidebar).first { !$0.focus.isBuiltIn }?.focus)
                        for item in try items(sidebar) where !item.focus.isBuiltIn && !d.pills {
                            item.setBadge(FocusBadge.needsYou(blocking: 2, waiting: 0))
                        }
                        settle(sidebar.window, turns: 4)
                    }
                    for (label, state) in allStates {
                        flip(sidebar, to: state)
                        for item in try items(sidebar) {
                            let at = "\(item.focus.id), \(label), \(d.name), highlighted \(highlighted), \(Int(width)) pt"
                            try assertBars(item, active: item.isActive, blocked: item.blockingPillText != nil,
                                           waiting: item.waitingPillText != nil, state: state, at)
                            for bar in item.barFrames.compactMap({ $0 }) {
                                XCTAssertTrue(item.bounds.insetBy(dx: -0.01, dy: -0.01).contains(bar), "inside the row: \(at)")
                                XCTAssertLessThanOrEqual(bar.maxX, 12.01, "inside the four bar slots: \(at)")
                                XCTAssertLessThan(bar.maxX, item.labelFrame.minX, "left of the name: \(at)")
                                XCTAssertLessThan(bar.maxX, item.nameAlignmentFrame.minX, "before the name: \(at)")
                                XCTAssertFalse(bar.intersects(item.labelFrame), "overlaps the name: \(at)")
                                if let second = item.secondaryFrame { XCTAssertFalse(bar.intersects(second), "overlaps the second line: \(at)") }
                                if let dot = item.attentionDotFrame { XCTAssertFalse(bar.intersects(dot), "overlaps the attention dot: \(at)") }
                                if let pill = item.pillFrame { XCTAssertFalse(bar.intersects(pill), "overlaps a pill: \(at)") }
                                if let bubble = item.noCodebaseGlyphFrame { XCTAssertFalse(bar.intersects(bubble), "overlaps the bubble: \(at)") }
                            }
                        }
                    }
                }
            }
        }
    }

    func testWithNoStateTheFourSlotsAreStillReservedAndSlotThreeIsEmpty() throws {
        let sidebar = makeSidebar()
        for item in try items(sidebar) {
            XCTAssertEqual(item.barSlotFrames.count, 4, item.focus.id)
            XCTAssertNil(item.barFrames[3], "no activity bar: \(item.focus.id)")
            XCTAssertGreaterThanOrEqual(item.nameAlignmentFrame.minX, NavTabItem.nameLeading, item.focus.id)
            XCTAssertLessThanOrEqual(item.barSlotFrames[3].maxX, item.nameAlignmentFrame.minX - 6, "the name is 6 pt after the slots: \(item.focus.id)")
        }
    }

    // MARK: The provider

    func testRowsTakeTheirStateFromTheProviderWhenTheyAreBuiltAndByTheirSessionTag() throws {
        let focuses = makeFocuses()
        let unread = try XCTUnwrap(focuses.first { $0.id == "farow-2" })
        let problem = try XCTUnwrap(focuses.first { $0.id == "perri" })
        box.perTag = [unread.sessionTag: .unread(count: 2), problem.sessionTag: .problem(.apiError)]

        let sidebar = makeSidebar(focuses: focuses)   // provider installed before setFocuses
        for item in try items(sidebar) {
            switch item.focus.id {
            case "farow-2":
                XCTAssertEqual(item.activityState, .unread(count: 2))
                try assertBars(item, active: item.isActive, blocked: item.blockingPillText != nil, waiting: item.waitingPillText != nil, state: .unread(count: 2), "unread: full bar in slot 3")
                XCTAssertTrue(item.rowToolTip?.components(separatedBy: "\n").contains("2 new messages") == true, "tooltip carries the count")
            case "perri":
                XCTAssertEqual(item.activityState, .problem(.apiError))
                try assertBars(item, active: item.isActive, blocked: item.blockingPillText != nil, waiting: item.waitingPillText != nil, state: .problem(.apiError), "problem: red bar, slot 3 empty")
            default:
                XCTAssertEqual(item.activityState, FocusActivityState.none, item.focus.id)
                try assertBars(item, active: item.isActive, blocked: item.blockingPillText != nil, waiting: item.waitingPillText != nil, state: .none, item.focus.id)
            }
        }

        // Change one focus's answer and refresh: only that row changes.
        box.perTag[unread.sessionTag] = .activity
        sidebar.tabBar.refreshActivity()
        settle(sidebar.window, turns: 4)   // the half height is a constraint change: it lands on the next layout pass
        for item in try items(sidebar) where item.focus.id == "farow-2" {
            XCTAssertEqual(item.activityState, .activity)
            try assertBars(item, active: item.isActive, blocked: item.blockingPillText != nil, waiting: item.waitingPillText != nil, state: .activity, "activity: half bar in slot 3")
        }
        for item in try items(sidebar) where item.focus.id == "perri" {
            XCTAssertEqual(item.activityState, .problem(.apiError))
        }
    }

    func testARowRebuiltBySetFocusesShowsTheProvidersStateStraightAway() throws {
        let sidebar = makeSidebar()
        box.forAll = .unread(count: 3)
        sidebar.tabBar.refreshActivity()
        var focuses = makeFocuses()
        focuses.append(Focus(id: "farow-6", agentTag: "cody", projectPath: "/tmp/fa-row-nonexistent/zeta", isBuiltIn: false,
                             org: "Zeta", sessionSummary: nil))
        sidebar.tabBar.setFocuses(focuses)
        settle(sidebar.window)
        let rows = try items(sidebar)
        XCTAssertEqual(rows.count, 11)
        for item in rows {
            XCTAssertEqual(item.activityState, .unread(count: 3), "\(item.focus.id): rebuilt rows start from the provider, not from none")
        }
    }

    // MARK: Through the shared store (the default provider)

    func testTheDefaultProviderFollowsTheSharedStoresCoordinatorAndClearsWhenTheFocusIsSeen() throws {
        let focus = Focus(id: "farow-e2e-\(UUID().uuidString.prefix(8))", agentTag: "cody", projectPath: "/tmp/fa-row-nonexistent/e2e",
                          isBuiltIn: false, org: "Carefeed", sessionSummary: nil)
        let tag = focus.sessionTag
        e2eTag = tag
        let sidebar = makeSidebar(focuses: [focus], usingTestProvider: false)
        func row() throws -> NavTabItem { try XCTUnwrap(try items(sidebar).first { $0.focus.id == focus.id }) }
        func counters(_ t: UInt64, _ m: UInt64) -> FocusActivityCounters {
            FocusActivityCounters(epoch: "e2e", turns: t, messages: m, problems: 0)
        }
        func ingest(_ c: FocusActivityCounters) {
            AppStore.shared.applyForTesting(.sessionListResp([SessionActivityEntry(tag: tag, activity: c)]))
        }

        ingest(counters(5, 3))
        waitUntil { self.settle(sidebar.window, turns: 1); return true }
        XCTAssertEqual(try row().activityState, FocusActivityState.none, "first sight baselines: no mark")

        ingest(counters(7, 5))
        waitUntil { self.settle(sidebar.window, turns: 1); return (try? row().activityState) == .unread(count: 2) }
        try assertBars(try row(), active: try row().isActive, blocked: try row().blockingPillText != nil, waiting: try row().waitingPillText != nil, state: .unread(count: 2), "the row follows the coordinator's change")
        XCTAssertTrue(try row().rowToolTip?.components(separatedBy: "\n").contains("2 new messages") == true)

        AppStore.shared.focusActivity.reportWindow(
            id: Self.e2eWindowID, sighting: FocusWindowSighting(tag: tag, isKey: true, isVisible: true))
        waitUntil { self.settle(sidebar.window, turns: 1); return (try? row().activityState) == FocusActivityState.none }
        try assertBars(try row(), active: try row().isActive, blocked: try row().blockingPillText != nil, waiting: try row().waitingPillText != nil, state: .none, "looking at the focus clears its bar")

        ingest(counters(9, 7))
        settle(sidebar.window, turns: 3)
        XCTAssertEqual(try row().activityState, FocusActivityState.none, "arrivals while it is seen never flag")

        AppStore.shared.focusActivity.reportWindow(id: Self.e2eWindowID, sighting: nil)
        ingest(counters(9, 7))      // the refresh that leaving asks for: what was watched stays unflagged
        ingest(counters(10, 7))
        waitUntil { self.settle(sidebar.window, turns: 1); return (try? row().activityState) == .activity }
        try assertBars(try row(), active: try row().isActive, blocked: try row().blockingPillText != nil, waiting: try row().waitingPillText != nil, state: .activity, "activity is the half bar")
    }
}

// MARK: - Colours and contrast

final class FocusActivityColorTests: XCTestCase {

    private static let nonText = 3.0

    func testTheActivityBarAndTheBubbleAreExactlyTheSpecifiedColours() throws {
        let bar = try rgba(Theme.focusActivityBar), bubble = try rgba(Theme.focusMark)
        XCTAssertEqual(bar.r, 210 / 255, accuracy: 0.003)
        XCTAssertEqual(bar.g, 220 / 255, accuracy: 0.003)
        XCTAssertEqual(bar.b, 240 / 255, accuracy: 0.003)
        XCTAssertEqual(bar.a, 1, accuracy: 0.001)
        XCTAssertEqual(bubble.r, 130 / 255, accuracy: 0.003)
        XCTAssertEqual(bubble.g, 150 / 255, accuracy: 0.003)
        XCTAssertEqual(bubble.b, 190 / 255, accuracy: 0.003)
        XCTAssertEqual(bubble.a, 1, accuracy: 0.001)
    }

    func testTheActivityBarIsNotAnyColourTheRowAlreadyUses() throws {
        let taken: [(String, NSColor)] = [
            ("blocking red", Theme.needsYouNow), ("amber", Theme.amber), ("yellow marker", Theme.waitingPillText),
            ("purple decision dot", Theme.attention),
        ]
        let m = try rgba(Theme.focusActivityBar)
        for (name, other) in taken {
            let o = try rgba(other)
            let distance = abs(m.r - o.r) + abs(m.g - o.g) + abs(m.b - o.b)
            XCTAssertGreaterThan(distance, 0.15, "the activity bar must not read as \(name)")
        }
    }

    func testTheNoCodebaseBubbleIsNotAnyColourTheRowAlreadyUses() throws {
        let taken: [(String, NSColor)] = [
            ("blocking red", Theme.needsYouNow), ("amber", Theme.amber), ("yellow marker", Theme.waitingPillText),
            ("purple decision dot", Theme.attention), ("cornflower", Theme.cornflower),
        ]
        let m = try rgba(Theme.focusMark)
        for (name, other) in taken {
            let o = try rgba(other)
            XCTAssertGreaterThan(abs(m.r - o.r) + abs(m.g - o.g) + abs(m.b - o.b), 0.15, "the bubble must not read as \(name)")
        }
    }

    func testTheActivityBarCannotBeMistakenForTheActiveBar() throws {
        // Slot 3 sits two slots from slot 0 (cornflower): the two must differ in lightness and in colour.
        let bar = Theme.focusActivityBar, active = Theme.cornflower
        let ratio = try contrast(bar, active)
        XCTAssertGreaterThanOrEqual(ratio, 1.8, "luminance difference between the activity bar and the active bar: \(ratio)")
        let a = try rgba(bar), c = try rgba(active)
        let distance = abs(a.r - c.r) + abs(a.g - c.g) + abs(a.b - c.b)
        XCTAssertGreaterThanOrEqual(distance, 0.5, "RGB distance between the activity bar and the active bar: \(distance)")
    }

    private func nonTextRatios() throws -> [String: Double] {
        let bar = Theme.bgBar
        let backdrops: [(String, NSColor)] = [
            ("the bar", bar),
            ("the active row", try over(Theme.cornflower.withAlphaComponent(0.12), bar)),
            ("the blocking row (also active and blocking)", try over(Theme.blockingRowFill, bar)),
        ]
        var result: [String: Double] = [:]
        for (name, backdrop) in backdrops {
            result["activity bar on \(name)"] = try contrast(Theme.focusActivityBar, backdrop)
            result["bubble on \(name)"] = try contrast(Theme.focusMark, backdrop)
        }
        return result
    }

    func testTheActivityBarAndTheBubbleMeetThreeToOneOnEveryRowBackdropInBothAppearances() throws {
        var perAppearance: [NSAppearance.Name: [String: Double]] = [:]
        for name in appearances {
            let appearance = try XCTUnwrap(NSAppearance(named: name))
            var computed: [String: Double] = [:]
            var failure: Error?
            appearance.performAsCurrentDrawingAppearance {
                do { computed = try nonTextRatios() } catch { failure = error }
            }
            if let failure { throw failure }
            XCTAssertEqual(computed.count, 6)
            for (pair, ratio) in computed {
                XCTAssertGreaterThanOrEqual(ratio, Self.nonText, "\(pair) under \(name.rawValue): \(ratio)")
            }
            perAppearance[name] = computed
        }
        let light = try XCTUnwrap(perAppearance[.aqua]), dark = try XCTUnwrap(perAppearance[.darkAqua])
        for (pair, ratio) in light {
            XCTAssertEqual(ratio, try XCTUnwrap(dark[pair]), accuracy: 1e-9, "\(pair) differs between appearances")
        }
    }
}
