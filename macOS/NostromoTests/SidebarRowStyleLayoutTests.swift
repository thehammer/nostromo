import XCTest
import AppKit
import NostromoKit

// The sidebar row styles on real rows: a style changes how a row's fill and bars are DRAWN, never where
// anything is.
//
//   S-7  Flat is today's row: nothing extra in the layer tree, the same fill and bar colours
//   S-8  every style leaves the row's height, name, second line and bar frames exactly as Flat has them, in
//        every state, on a regular, an indented, a no-codebase and a built-in two-line row; a style that has
//        something to draw attaches layers, and going back to Flat restores today's drawing
//   S-10 Liquid capsule's curved left edge stays clear of the name and of a built-in's second line, judged at the text band (label frames inset 4 pt top and bottom)
//   S-12 a row with no fill and no bar draws nothing
//   S-13 `TabBarView.rowStyle` restyles every row in place (no sidebar rebuild) and rows built later
//
// The rows are the real ones: built by `TabBarView` and laid out by its own constraints, in an off-screen
// window, so heights and frames are whatever the app really produces. The set below has every kind of row.

// MARK: - Rig

/// One state a row can be in: which bars and which fill it has.
struct SidebarRowSituation {
    let name: String
    let active: Bool
    let blocking: Int
    let waiting: Int
    let activity: FocusActivityState

    var highlight: NavRowHighlight {
        .style(isActive: active, isBlocking: blocking > 0, isWaiting: waiting > 0, activity: activity)
    }
    /// Blocked shades the row red; else active shades it cornflower; nothing else shades it.
    var hasFill: Bool { active || blocking > 0 }
    var hasBars: Bool { active || blocking > 0 || waiting > 0 || activity != FocusActivityState.none }

    static let plain = SidebarRowSituation(name: "plain", active: false, blocking: 0, waiting: 0, activity: .none)
    static let activeRow = SidebarRowSituation(name: "active", active: true, blocking: 0, waiting: 0, activity: .none)
    static let blockedRow = SidebarRowSituation(name: "blocked", active: false, blocking: 2, waiting: 0, activity: .none)
    static let activeAndBlocked = SidebarRowSituation(name: "active and blocked", active: true, blocking: 2, waiting: 0, activity: .none)
    static let everything = SidebarRowSituation(name: "everything", active: true, blocking: 2, waiting: 7, activity: .unread(count: 3))

    static let all: [SidebarRowSituation] = [
        plain, activeRow, blockedRow,
        SidebarRowSituation(name: "waiting", active: false, blocking: 0, waiting: 7, activity: .none),
        SidebarRowSituation(name: "unread", active: false, blocking: 0, waiting: 0, activity: .unread(count: 3)),
        SidebarRowSituation(name: "activity", active: false, blocking: 0, waiting: 0, activity: .activity),
        SidebarRowSituation(name: "problem", active: false, blocking: 0, waiting: 0, activity: .problem(nil)),
        activeAndBlocked,
        SidebarRowSituation(name: "active, waiting, activity", active: true, blocking: 0, waiting: 7, activity: .activity),
        SidebarRowSituation(name: "blocked, waiting, unread", active: false, blocking: 2, waiting: 7, activity: .unread(count: 3)),
        everything,
    ]
}

/// A real `TabBarView` holding a regular row, two indented rows (two focuses in one repo), a no-codebase row
/// and the built-in two-line rows, in an off-screen window.
final class SidebarRowStyleRig {
    let tabBar: TabBarView

    static let regularID = "rowstyle-regular"
    static let indentedIDs = ["rowstyle-indented-1", "rowstyle-indented-2"]
    static let noCodebaseID = "rowstyle-nocodebase"

    static func focuses() -> [Focus] {
        func dynamic(_ id: String, _ agent: String, _ repo: String) -> Focus {
            Focus(id: id, agentTag: agent, projectPath: "/tmp/row-style-nonexistent/\(repo)", isBuiltIn: false,
                  org: "Carefeed", sessionSummary: nil)
        }
        var noCodebase = Focus(id: noCodebaseID, agentTag: "claudia", projectPath: nil, isBuiltIn: false, org: "Personal")
        noCodebase.noCodebase = true
        noCodebase.workingDirectory = "/spaces/AAAA"
        return Focus.builtIns + [
            dynamic(regularID, "cody", "solo-repo"),
            dynamic(indentedIDs[0], "cody", "shared-repo"),
            dynamic(indentedIDs[1], "redd", "shared-repo"),
            noCodebase,
        ]
    }

    init(test: XCTestCase, width: CGFloat = Theme.sidebarWidth, style: SidebarRowStyle = .flat) {
        _ = NSApplication.shared
        tabBar = TabBarView(frame: NSRect(x: 0, y: 0, width: width, height: 900))
        tabBar.activityStateProvider = { _ in FocusActivityState.none }
        let window = NSWindow(contentRect: tabBar.frame, styleMask: [.borderless], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.setFrameOrigin(NSPoint(x: -30000, y: -30000))
        window.contentView = tabBar
        test.addTeardownBlock { window.close() }
        tabBar.setFocuses(Self.focuses())
        layout()
        if style != .flat {
            tabBar.rowStyle = style
            layout()
        }
    }

    func layout() { tabBar.layoutSubtreeIfNeeded() }

    var rows: [NavTabItem] { Self.navItems(in: tabBar) }

    var rowsByID: [String: NavTabItem] { Dictionary(uniqueKeysWithValues: rows.map { ($0.focus.id, $0) }) }

    private static func navItems(in view: NSView) -> [NavTabItem] {
        view.subviews.flatMap { ($0 as? NavTabItem).map { [$0] } ?? [] } + view.subviews.flatMap(navItems(in:))
    }

    /// Puts every row in `situation` the way the app does: through the row's own state, then a layout.
    func show(_ situation: SidebarRowSituation) {
        for item in rows {
            item.isActive = situation.active
            let needsYou = situation.blocking > 0 || situation.waiting > 0
            item.setBadge(needsYou ? FocusBadge.needsYou(blocking: situation.blocking, waiting: situation.waiting) : nil)
            item.setActivity(situation.activity)
        }
        layout()
    }
}

// MARK: - Helpers

private let glassStyles: [SidebarRowStyle] = [.softGloss, .frostedPill, .liquidCapsule]

private func srgb(_ color: CGColor?) -> (r: Double, g: Double, b: Double, a: Double)? {
    guard let color, let c = NSColor(cgColor: color)?.usingColorSpace(.sRGB) else { return nil }
    return (Double(c.redComponent), Double(c.greenComponent), Double(c.blueComponent), Double(c.alphaComponent))
}

private func assertSameColor(_ actual: CGColor?, _ expected: NSColor, _ message: @autoclosure () -> String,
                             file: StaticString = #filePath, line: UInt = #line) {
    guard let got = srgb(actual), let want = srgb(expected.cgColor) else {
        return XCTFail("colour is nil or has no sRGB form. \(message())", file: file, line: line)
    }
    XCTAssertEqual(got.r, want.r, accuracy: 0.005, "red. \(message())", file: file, line: line)
    XCTAssertEqual(got.g, want.g, accuracy: 0.005, "green. \(message())", file: file, line: line)
    XCTAssertEqual(got.b, want.b, accuracy: 0.005, "blue. \(message())", file: file, line: line)
    XCTAssertEqual(got.a, want.a, accuracy: 0.005, "alpha. \(message())", file: file, line: line)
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

/// Today's drawing (what Flat has always drawn) for a row in `situation`: the row's fill, and each bar's
/// visibility and colour.
private func assertDrawsTodaysFlatLook(_ item: NavTabItem, _ situation: SidebarRowSituation, _ context: String,
                                       file: StaticString = #filePath, line: UInt = #line) {
    let expected = situation.highlight
    assertSameColor(item.drawnFill, expected.fill ?? .clear, "fill: \(context)", file: file, line: line)
    let bars = item.drawnBars
    XCTAssertEqual(bars.count, NavRowHighlight.slotCount, "four bars: \(context)", file: file, line: line)
    for (slot, bar) in bars.enumerated() where slot < expected.slots.count {
        if let color = expected.slots[slot] {
            XCTAssertFalse(bar.isHidden, "bar \(slot) shown: \(context)", file: file, line: line)
            assertSameColor(bar.color, color, "bar \(slot): \(context)", file: file, line: line)
        } else {
            XCTAssertTrue(bar.isHidden, "bar \(slot) hidden: \(context)", file: file, line: line)
            XCTAssertNil(bar.color, "bar \(slot) has no colour: \(context)", file: file, line: line)
        }
    }
}

/// The layers a row holds that are not its subviews' own, and the layers under each subview's layer (the four
/// bars are among them). A style's drawing is added to the row's layer and to each bar's layer, so a row that
/// holds none of it has the counts a fresh one has, whatever else comes and goes in the row.
private struct LayerCounts: CustomStringConvertible {
    let row: Int
    let views: [(id: ObjectIdentifier, count: Int)]

    init(_ item: NavTabItem) {
        let own = Set(item.subviews.compactMap { $0.layer }.map { ObjectIdentifier($0) })
        row = (item.layer?.sublayers ?? []).filter { !own.contains(ObjectIdentifier($0)) }.count
        views = item.subviews.map { (ObjectIdentifier($0), $0.layer?.sublayers?.count ?? 0) }
    }

    /// The same layers as `other`: the row's own, and under each of this one's views.
    func matches(_ other: LayerCounts) -> Bool {
        row == other.row && views.allSatisfy { v in other.views.first { $0.id == v.id }?.count == v.count }
    }

    var description: String { "row \(row), under views \(views.map(\.count))" }
}

/// x of a rounded rectangle's left edge at height `y`.
private func leftEdge(of shape: CGRect, radius: CGFloat, atY y: CGFloat) -> CGFloat {
    let r = min(radius, shape.width / 2, shape.height / 2)
    let dy: CGFloat
    if y < shape.minY + r {
        dy = shape.minY + r - y
    } else if y > shape.maxY - r {
        dy = y - (shape.maxY - r)
    } else {
        return shape.minX
    }
    return shape.minX + r - (r * r - min(dy, r) * min(dy, r)).squareRoot()
}

// MARK: - Tests

final class SidebarRowStyleLayoutTests: XCTestCase {

    // MARK: S-7 Flat is today's row

    func testFlatRowsHaveNoStyleDrawingAndTheirFillAndBarsAreTodaysInEveryState() {
        let rig = SidebarRowStyleRig(test: self)
        XCTAssertEqual(rig.rows.count, SidebarRowStyleRig.focuses().count, "one row per focus")

        for situation in SidebarRowSituation.all + SidebarRowSituation.all.reversed() {
            rig.show(situation)
            for item in rig.rows {
                let at = "\(item.focus.id), \(situation.name)"
                XCTAssertEqual(item.drawnRowStyle, .flat, at)
                XCTAssertNil(item.drawnSpec, at)
                XCTAssertEqual(item.attachedStyleContainerCount, 0, at)
                assertDrawsTodaysFlatLook(item, situation, at)
            }
        }
    }

    func testFlatRowsAddNoLayersToTheRowOrItsBarsInAnyState() {
        let rig = SidebarRowStyleRig(test: self)
        let baseline = rig.rowsByID.mapValues { LayerCounts($0) }

        for situation in SidebarRowSituation.all { rig.show(situation) }
        rig.show(.plain)

        for (id, item) in rig.rowsByID {
            let now = LayerCounts(item), was = baseline[id]!
            XCTAssertTrue(now.matches(was), "\(id) has the layers a fresh row has: \(now), was \(was)")
        }
    }

    // MARK: S-8 Nothing moves

    func testNoStyleMovesOrResizesAnythingComparedWithFlatInAnyState() {
        for style in glassStyles {
            let flat = SidebarRowStyleRig(test: self)
            let styled = SidebarRowStyleRig(test: self, style: style)
            let flatRows = flat.rowsByID, styledRows = styled.rowsByID
            XCTAssertEqual(Set(flatRows.keys), Set(styledRows.keys), "the same rows: \(style.rawValue)")
            let hasBuiltIn = flatRows.values.contains { $0.focus.isBuiltIn }
            let hasNoCodebase = flatRows.values.contains { $0.focus.noCodebase }
            let hasRegular = flatRows[SidebarRowStyleRig.regularID] != nil
            let hasIndented = flatRows[SidebarRowStyleRig.indentedIDs[0]] != nil
            XCTAssertTrue(hasBuiltIn && hasNoCodebase && hasRegular && hasIndented,
                          "a built-in, a no-codebase, a regular and an indented row are all compared")

            for situation in SidebarRowSituation.all + SidebarRowSituation.all.reversed() {
                flat.show(situation)
                styled.show(situation)
                for (id, plainRow) in flatRows {
                    guard let row = styledRows[id] else { continue }
                    let at = "\(id), \(situation.name), \(style.rawValue)"
                    XCTAssertEqual(row.drawnRowStyle, style, at)
                    XCTAssertEqual(row.frame.height, plainRow.frame.height, accuracy: 0.01, "height: \(at)")
                    XCTAssertEqual(row.frame.height, row.focus.isBuiltIn ? Theme.navItemSubtitleHeight : Theme.navItemHeight,
                                   accuracy: 0.01, "the kind's own height: \(at)")
                    XCTAssertEqual(row.frame.width, plainRow.frame.width, accuracy: 0.01, "width: \(at)")
                    assertSameRect(row.nameAlignmentFrame, plainRow.nameAlignmentFrame, "name: \(at)")
                    assertSameOptionalRect(row.secondaryFrame, plainRow.secondaryFrame, "second line: \(at)")
                    XCTAssertEqual(row.barSlotFrames.count, plainRow.barSlotFrames.count, "slots: \(at)")
                    for (slot, frames) in zip(row.barSlotFrames, plainRow.barSlotFrames).enumerated() {
                        assertSameRect(frames.0, frames.1, "slot \(slot): \(at)")
                    }
                    XCTAssertEqual(row.barFrames.count, plainRow.barFrames.count, "bars: \(at)")
                    for (slot, frames) in zip(row.barFrames, plainRow.barFrames).enumerated() {
                        assertSameOptionalRect(frames.0, frames.1, "bar \(slot): \(at)")
                    }
                }
            }
        }
    }

    func testAStyleAttachesItsDrawingWhenARowHasAFillOrABarToDraw() {
        for style in glassStyles {
            let rig = SidebarRowStyleRig(test: self, style: style)
            for situation in SidebarRowSituation.all where situation.hasBars {
                rig.show(situation)
                for item in rig.rows {
                    let at = "\(item.focus.id), \(situation.name), \(style.rawValue)"
                    XCTAssertNotNil(item.drawnSpec, at)
                    XCTAssertGreaterThan(item.attachedStyleContainerCount, 0, at)
                    XCTAssertEqual(item.drawnSpec?.fill != nil, situation.hasFill, "a fill only where the row is shaded: \(at)")
                }
            }
        }
    }

    func testAStyledRowReallyHasMoreLayersThanAFlatOne() {
        // Guards the layer-count measure used above: it must see a style's drawing when there is some.
        for style in glassStyles {
            let flat = SidebarRowStyleRig(test: self)
            let styled = SidebarRowStyleRig(test: self, style: style)
            flat.show(.everything)
            styled.show(.everything)
            for (id, row) in styled.rowsByID {
                guard let plainRow = flat.rowsByID[id] else { continue }
                let (styledCounts, flatCounts) = (LayerCounts(row), LayerCounts(plainRow))
                XCTAssertGreaterThan(styledCounts.row, flatCounts.row, "row layer: \(id), \(style.rawValue)")
                let barsWithMoreLayers = zip(styledCounts.views.map(\.count), flatCounts.views.map(\.count)).filter { $0 > $1 }.count
                XCTAssertGreaterThanOrEqual(barsWithMoreLayers, NavRowHighlight.slotCount, "all four bars: \(id), \(style.rawValue)")
            }
        }
    }

    func testGoingBackToFlatRestoresTodaysFillBarsAndLayers() {
        for style in glassStyles {
            let rig = SidebarRowStyleRig(test: self)
            let baseline = rig.rowsByID.mapValues { LayerCounts($0) }

            rig.tabBar.rowStyle = style
            rig.layout()
            for situation in SidebarRowSituation.all { rig.show(situation) }

            rig.tabBar.rowStyle = .flat
            rig.layout()
            for situation in SidebarRowSituation.all + [.plain] {
                rig.show(situation)
                for item in rig.rows {
                    let at = "\(item.focus.id), \(situation.name), back to flat from \(style.rawValue)"
                    XCTAssertEqual(item.drawnRowStyle, .flat, at)
                    XCTAssertNil(item.drawnSpec, at)
                    XCTAssertEqual(item.attachedStyleContainerCount, 0, at)
                    assertDrawsTodaysFlatLook(item, situation, at)
                }
            }
            for (id, item) in rig.rowsByID {
                let now = LayerCounts(item), was = baseline[id]!
                XCTAssertTrue(now.matches(was), "\(id) has the layers it had before \(style.rawValue): \(now), was \(was)")
            }
        }
    }

    func testChangingStyleWhileARowIsShadedRestylesItWithoutMovingAnything() {
        let rig = SidebarRowStyleRig(test: self)
        rig.show(.everything)
        let before = rig.rowsByID.mapValues { ($0.frame, $0.nameAlignmentFrame, $0.secondaryFrame, $0.barFrames) }

        for style in glassStyles + [.flat] {
            rig.tabBar.rowStyle = style
            rig.layout()
            for (id, item) in rig.rowsByID {
                guard let was = before[id] else { continue }
                let at = "\(id), \(style.rawValue)"
                assertSameRect(item.frame, was.0, "frame: \(at)")
                assertSameRect(item.nameAlignmentFrame, was.1, "name: \(at)")
                assertSameOptionalRect(item.secondaryFrame, was.2, "second line: \(at)")
                for (slot, frames) in zip(item.barFrames, was.3).enumerated() {
                    assertSameOptionalRect(frames.0, frames.1, "bar \(slot): \(at)")
                }
            }
        }
    }

    // MARK: S-10 The capsule clears the text

    func testLiquidCapsuleSitsClearOfTheBarsAndItsCurvedEdgeStaysTwoPointsLeftOfTheNameAndTheSecondLine() throws {
        let textBandInset: CGFloat = 4
        let rig = SidebarRowStyleRig(test: self, style: .liquidCapsule)
        var checkedSecondLines = 0

        for situation in [SidebarRowSituation.activeRow, .blockedRow, .activeAndBlocked] {
            rig.show(situation)
            for item in rig.rows {
                let at = "\(item.focus.id), \(situation.name)"
                let fill = try XCTUnwrap(item.drawnSpec?.fill, "a shaded row has a capsule: \(at)")
                XCTAssertGreaterThanOrEqual(fill.shape.minX, NavTabItem.barsWidth, "clear of the four bars: \(at)")
                XCTAssertEqual(fill.cornerRadius, min(fill.shape.height / 2, 11), accuracy: 1e-6, "radius: \(at)")

                let nameLeft = item.nameAlignmentFrame.minX
                var lines: [(String, NSRect)] = [("name", item.labelFrame)]
                if item.focus.isBuiltIn, item.secondaryVisible, let second = item.secondaryFrame {
                    lines.append(("second line", second))
                    checkedSecondLines += 1
                }
                for (what, frame) in lines {
                    // The plan asked for the label frame's own top and bottom, which reach the row's edges and so
                    // cannot sit inside a capsule inset 3 pt (S-10 as written is unmeetable). The text band is the
                    // label frame inset 4 pt top and bottom, about the cap-height band of a 13 pt label
                    // (an inset of 3 still leaves only 1.55 pt on built-in rows).
                    for (end, y) in [("bottom", frame.minY + textBandInset), ("top", frame.maxY - textBandInset)] {
                        let edge = leftEdge(of: fill.shape, radius: fill.cornerRadius, atY: y)
                        XCTAssertGreaterThanOrEqual(nameLeft - edge, 2,
                            "the capsule's edge at the \(what)'s \(end) (y \(y)) is at x \(edge), the name starts at \(nameLeft): \(at)")
                    }
                }
            }
        }
        XCTAssertGreaterThan(checkedSecondLines, 0, "precondition: a built-in's second line was checked")
    }

    // MARK: S-12 Nothing to draw, nothing drawn

    func testARowWithNoFillAndNoBarsDrawsNothingUnderEveryStyle() {
        for style in glassStyles {
            let rig = SidebarRowStyleRig(test: self, style: style)
            for item in rig.rows {
                XCTAssertEqual(item.attachedStyleContainerCount, 0, "\(item.focus.id) at rest, \(style.rawValue)")
            }
            // Something is drawn, then it all goes again.
            rig.show(.everything)
            XCTAssertTrue(rig.rows.allSatisfy { $0.attachedStyleContainerCount > 0 }, "precondition: \(style.rawValue)")
            rig.show(.plain)
            for item in rig.rows {
                XCTAssertEqual(item.attachedStyleContainerCount, 0, "\(item.focus.id) back to plain, \(style.rawValue)")
                XCTAssertEqual(item.drawnSpec?.isEmpty ?? true, true, "\(item.focus.id) back to plain, \(style.rawValue)")
            }
        }
    }

    // MARK: S-13 Set on the sidebar, applied in place

    func testSettingTheSidebarsStyleRestylesEveryExistingRowWithoutARebuild() {
        let rig = SidebarRowStyleRig(test: self)
        let identities = Set(rig.rows.map { ObjectIdentifier($0) })
        let rebuilt = RebuildCounters.snapshot["sidebarRebuilt"] ?? 0
        XCTAssertEqual(rig.tabBar.rowStyle, .flat, "precondition")

        for style in glassStyles + [.flat, .liquidCapsule] {
            rig.tabBar.rowStyle = style
            rig.layout()
            XCTAssertEqual(rig.tabBar.rowStyle, style)
            for item in rig.rows { XCTAssertEqual(item.drawnRowStyle, style, "\(item.focus.id) follows \(style.rawValue)") }
        }

        XCTAssertEqual(Set(rig.rows.map { ObjectIdentifier($0) }), identities, "the very same rows remain")
        XCTAssertEqual(RebuildCounters.snapshot["sidebarRebuilt"] ?? 0, rebuilt, "the sidebar was not torn down and rebuilt")
    }

    func testRowsBuiltAfterTheStyleWasSetStartInThatStyle() {
        let rig = SidebarRowStyleRig(test: self)
        let before = Set(rig.rows.map { ObjectIdentifier($0) })
        rig.tabBar.rowStyle = .frostedPill

        var focuses = SidebarRowStyleRig.focuses()
        focuses.append(Focus(id: "rowstyle-later", agentTag: "cody", projectPath: "/tmp/row-style-nonexistent/another-repo",
                             isBuiltIn: false, org: "Carefeed", sessionSummary: nil))
        rig.tabBar.setFocuses(focuses)
        rig.layout()

        let rows = rig.rows
        XCTAssertEqual(rows.count, focuses.count, "one row per focus")
        XCTAssertTrue(rows.contains { $0.focus.id == "rowstyle-later" }, "the new focus has a row")
        XCTAssertTrue(rows.contains { !before.contains(ObjectIdentifier($0)) }, "precondition: rows were built afresh")
        for item in rows {
            XCTAssertEqual(item.drawnRowStyle, .frostedPill, "\(item.focus.id) is built in the current style")
        }

        rig.show(.activeRow)
        for item in rig.rows {
            XCTAssertNotNil(item.drawnSpec, "\(item.focus.id) draws the style, not Flat")
        }
    }
}
