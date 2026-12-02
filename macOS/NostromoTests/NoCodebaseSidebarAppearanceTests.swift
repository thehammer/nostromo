import AppKit
import XCTest
import NostromoKit

/// What a "No codebase" row actually draws, read back from rendered pixels (frames alone cannot see a glyph
/// that is missing, tinted away, or a second line clipped by a field that is too narrow). A pixel is "ink"
/// when it differs from the row's own background, sampled at a quiet spot on the row.
final class NoCodebaseSidebarAppearanceTests: XCTestCase {

    private var windows: [NSWindow] = []

    override func tearDown() {
        windows.forEach { $0.close() }
        windows = []
        super.tearDown()
    }

    // MARK: Rig

    private func noCodebaseFocus(label: String? = nil) -> Focus {
        var f = Focus(id: "33333333-0000-0000-0000-000000000003", agentTag: "claudia", projectPath: nil,
                      isBuiltIn: false, org: "Personal")
        f.label = label
        f.noCodebase = true
        f.workingDirectory = "/spaces/AAAA"
        return f
    }

    private func repoFocus() -> Focus {
        Focus(id: "44444444-0000-0000-0000-000000000004", agentTag: "claudia",
              projectPath: "/Users/hammer/Code/nostromo", isBuiltIn: false, org: "Carefeed")
    }

    /// A row hosted pinned as `TabBarView` pins one (required width and height, leading and top to its
    /// container) in an off-screen window, at the real sidebar width unless said otherwise.
    private func makeItem(focus: Focus, label: String, secondary: String,
                          width: CGFloat = Theme.sidebarWidth, indented: Bool = false) -> NavTabItem {
        let item = NavTabItem(focus: focus, label: label, secondary: secondary, indented: indented)
        let height = focus.isBuiltIn ? Theme.navItemSubtitleHeight : Theme.navItemHeight   // a regular row is one line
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

    private func ncItem(label: String? = nil, indented: Bool = false) -> NavTabItem {
        let f = noCodebaseFocus(label: label)
        return makeItem(focus: f, label: label ?? f.displayName, secondary: "No codebase", indented: indented)
    }

    private func repoItem() -> NavTabItem {
        makeItem(focus: repoFocus(), label: "Claudia in Nostromo", secondary: "main")
    }

    // MARK: Pixels

    private struct Raster {
        let rep: NSBitmapImageRep
        let item: NavTabItem
        let scale: CGFloat
        let background: NSColor

        init(_ item: NavTabItem) throws {
            self.item = item
            let rep = try XCTUnwrap(item.bitmapImageRepForCachingDisplay(in: item.bounds), "could not render the row")
            item.cacheDisplay(in: item.bounds, to: rep)
            self.rep = rep
            scale = CGFloat(rep.pixelsWide) / item.bounds.width
            // The row's own background, from a quiet spot: the right edge, mid-height (no markers in these rows).
            background = try XCTUnwrap(rep.colorAt(x: rep.pixelsWide - 2, y: rep.pixelsHigh / 2)?.usingColorSpace(.sRGB))
        }

        private func differs(_ c: NSColor) -> Bool {
            guard let c = c.usingColorSpace(.sRGB) else { return false }
            let d = [abs(c.redComponent - background.redComponent), abs(c.greenComponent - background.greenComponent),
                     abs(c.blueComponent - background.blueComponent), abs(c.alphaComponent - background.alphaComponent)]
            return (d.max() ?? 0) > 0.25
        }

        /// How much ink is in `rect` (this view's coordinates), and the horizontal extent of it in points.
        func ink(in rect: NSRect) -> (count: Int, minX: CGFloat, maxX: CGFloat) {
            let r = rect.intersection(item.bounds)
            guard !r.isNull, r.width > 0, r.height > 0 else { return (0, 0, 0) }
            let top = item.isFlipped ? r.minY : item.bounds.height - r.maxY   // bitmap rows run top-down
            let xs = Int((r.minX * scale).rounded(.down)) ..< Int((r.maxX * scale).rounded(.up))
            let ys = Int((top * scale).rounded(.down)) ..< Int(((top + r.height) * scale).rounded(.up))
            var count = 0
            var first = Int.max, last = -1
            for y in ys where y >= 0 && y < rep.pixelsHigh {
                for x in xs where x >= 0 && x < rep.pixelsWide {
                    guard let c = rep.colorAt(x: x, y: y), differs(c) else { continue }
                    count += 1
                    first = min(first, x)
                    last = max(last, x)
                }
            }
            guard count > 0 else { return (0, 0, 0) }
            return (count, CGFloat(first) / scale, CGFloat(last + 1) / scale)
        }
    }

    // MARK: The speech bubble

    func testTheBubbleIsDrawnBetweenTheBarsAndTheNameInBothAppearances() throws {
        for name in [NSAppearance.Name.aqua, .darkAqua] {
            let item = ncItem()
            item.appearance = try XCTUnwrap(NSAppearance(named: name))
            relayout(item)
            let glyph = try XCTUnwrap(item.noCodebaseGlyphFrame, "a no-codebase row shows its bubble (\(name.rawValue))")
            XCTAssertGreaterThanOrEqual(glyph.minX, NavTabItem.barsWidth, "clear of the four bar slots")
            XCTAssertEqual(glyph.size, NSSize(width: 8, height: 8), "8 pt")
            let ink = try Raster(item).ink(in: glyph)
            XCTAssertGreaterThanOrEqual(ink.count, 6, "the bubble puts ink on the screen (\(name.rawValue))")
        }
    }

    func testTheBubbleIsDrawnOnTheSelectedRowToo() throws {
        let item = ncItem()
        item.isActive = true
        relayout(item)
        let glyph = try XCTUnwrap(item.noCodebaseGlyphFrame)
        XCTAssertGreaterThanOrEqual(try Raster(item).ink(in: glyph).count, 6)
    }

    func testARepoRowDrawsNoBubbleAndNothingInTheSlot() throws {
        let item = repoItem()
        XCTAssertNil(item.noCodebaseGlyphFrame)
        let betweenBarsAndName = NSRect(x: NavTabItem.barsWidth, y: 0, width: item.nameAlignmentFrame.minX - NavTabItem.barsWidth - 1,
                                        height: item.bounds.height)
        XCTAssertEqual(try Raster(item).ink(in: betweenBarsAndName).count, 0, "nothing between the bars and the name on a repo row")
    }

    func testARowThatIsNotNoCodebaseNeverGetsTheBubbleWhateverItsWords() throws {
        // A repo focus labelled "No codebase" is still a repo focus.
        var f = repoFocus()
        f.label = "No codebase"
        let item = makeItem(focus: f, label: "No codebase", secondary: "main")
        XCTAssertNil(item.noCodebaseGlyphFrame)
    }

    func testTheBubbleSitsInsideTheRowClearOfTheBarsAndLeftOfTheName() throws {
        let item = ncItem()
        let glyph = try XCTUnwrap(item.noCodebaseGlyphFrame)
        XCTAssertTrue(item.bounds.insetBy(dx: -0.5, dy: -0.5).contains(glyph), "inside the row")
        XCTAssertGreaterThanOrEqual(glyph.minX, 12, "clear of the four 3 pt bar slots")
        XCTAssertLessThanOrEqual(glyph.maxX, item.nameAlignmentFrame.minX, "it never overlaps the name")
        XCTAssertEqual(glyph.midY, item.labelFrame.midY, accuracy: 1.0, "level with the name")
    }

    // Guards: the bubble hiding or moving for an activity state (it has no slot to share any more), or the
    // activity bar drawn on top of it.
    func testTheBubbleStaysPutWhileTheActivityBarShowsAndTheNameDoesNotMove() throws {
        let item = ncItem()
        let glyph = try XCTUnwrap(item.noCodebaseGlyphFrame)
        let name = item.nameAlignmentFrame
        for state in [FocusActivityState.unread(count: 1), .activity, .problem(.crashed), .none] {
            item.setActivity(state)
            relayout(item)
            XCTAssertEqual(item.noCodebaseGlyphFrame, glyph, "the bubble does not move for \(state)")
            XCTAssertEqual(item.nameAlignmentFrame, name, "the name does not move for \(state)")
            XCTAssertGreaterThanOrEqual(try Raster(item).ink(in: glyph).count, 6, "and it is still drawn: \(state)")
            for bar in item.barFrames.compactMap({ $0 }) {
                XCTAssertFalse(bar.intersects(glyph), "no bar overlaps the bubble: \(state)")
            }
        }
    }

    func testTheBubbleIsNotItsOwnAccessibilityElement() throws {
        let item = ncItem()
        let glyph = try XCTUnwrap(item.noCodebaseGlyphFrame)
        let view = try XCTUnwrap(item.subviews.first { !$0.isHidden && $0.frame == glyph },
                                 "the bubble view is in the row")
        XCTAssertFalse(view.isAccessibilityElement(), "the row's name and second line say it in words")
    }

    // MARK: The words (a regular row has no second line: they are its tooltip and spoken help)

    func testTheNoCodebaseRowIsOneLineAndTheWordsAreItsTooltipAndHelp() throws {
        let item = ncItem()
        XCTAssertEqual(item.bounds.width, Theme.sidebarWidth, "the real sidebar width")
        XCTAssertEqual(item.bounds.height, Theme.navItemHeight, "one line, like every regular row")
        XCTAssertNil(item.secondaryText, "no second line")
        XCTAssertFalse(item.secondaryVisible)
        XCTAssertNil(item.secondaryFrame)
        XCTAssertEqual(item.toolTip, "No codebase", "the words are the row's tooltip")
        XCTAssertEqual(item.accessibilityHelp(), "No codebase", "and its accessibility help")
        XCTAssertTrue(item.accessibilityLabel()?.lowercased().contains("no codebase") == true,
                      "and the spoken name says it too: \(item.accessibilityLabel() ?? "nil")")
        XCTAssertTrue(item.bounds.insetBy(dx: -0.5, dy: -0.5).contains(item.labelFrame), "the name is inside the row")
    }

    // Guards: the name not moved right of the bubble (overlap), or moved by anything but the bubble's width + gap.
    func testTheBubbleComesBeforeTheNameAndTheNameIsShiftedByExactlyTheBubbleAndItsGap() throws {
        let item = ncItem()
        let glyph = try XCTUnwrap(item.noCodebaseGlyphFrame)
        XCTAssertLessThan(glyph.maxX, item.nameAlignmentFrame.minX, "the name starts right of the cluster, after the bubble")
        XCTAssertEqual(glyph.minX, NavTabItem.nameLeading, accuracy: 0.01, "the bubble starts where a regular row's name would")
        XCTAssertEqual(glyph.maxX + NavTabItem.noCodebaseGlyphGap, item.nameAlignmentFrame.minX, accuracy: 0.01, "4 pt after the bubble")
        XCTAssertEqual(item.nameAlignmentFrame.minX, NavTabItem.nameLeading + 8 + 4, accuracy: 0.01,
                       "the regular name x (18) plus the bubble's width (8) and gap (4)")
        XCTAssertEqual(item.nameAlignmentFrame.minX, NavTabItem.noCodebaseNameLeading, accuracy: 0.01)
        XCTAssertEqual(item.nameAlignmentFrame.minX, repoItem().nameAlignmentFrame.minX + 12, accuracy: 0.01,
                       "exactly 12 pt right of a repo row's name")
    }

    // Guards: the name of a no-codebase row depending on which bars or activity state show (it is a static
    // property of the focus).
    func testTheNameOnANoCodebaseRowIsAtTheSameXWhateverBarsShow() throws {
        let states: [FocusActivityState] = [.none, .activity, .unread(count: 4), .problem(.crashed)]
        for indented in [false, true] {
            var expected: CGFloat?
            for active in [false, true] {
                for blocking in [0, 2] {
                    for waiting in [0, 7] {
                        for state in states {
                            let item = ncItem(indented: indented)
                            item.isActive = active
                            item.setBadge(blocking == 0 && waiting == 0 ? nil : FocusBadge.needsYou(blocking: blocking, waiting: waiting))
                            item.setActivity(state)
                            relayout(item)
                            let x = item.nameAlignmentFrame.minX
                            expected = expected ?? x
                            XCTAssertEqual(x, expected ?? x, accuracy: 0.01,
                                           "indented \(indented), active \(active), blocking \(blocking), waiting \(waiting), \(state)")
                            let glyph = try XCTUnwrap(item.noCodebaseGlyphFrame, "the bubble stays: \(state)")
                            XCTAssertEqual(glyph.minX, NavTabItem.nameLeading + (indented ? Theme.navChildIndent : 0), accuracy: 0.01)
                        }
                    }
                }
            }
            XCTAssertEqual(try XCTUnwrap(expected), NavTabItem.noCodebaseNameLeading + (indented ? Theme.navChildIndent : 0), accuracy: 0.01)
        }
    }

    func testARepoRowIsOneLineToo() throws {
        let item = repoItem()
        XCTAssertNil(item.secondaryFrame)
        XCTAssertEqual(item.bounds.height, Theme.navItemHeight)
        XCTAssertEqual(item.toolTip, "main", "its branch is the tooltip")
    }
}
