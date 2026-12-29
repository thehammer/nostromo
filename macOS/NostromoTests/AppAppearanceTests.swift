import XCTest
import AppKit

/// The UI is dark by construction. If the app follows a Light system appearance, every
/// system-drawn label resolves to dark-on-dark and is invisible (the Teri tabs and the
/// list toolbars on the user's Light-mode Mac). These tests render real controls into a
/// bitmap with the app appearance the way the running app now sets it.
final class AppAppearanceTests: XCTestCase {
    private var previousAppearance: NSAppearance?

    override func setUp() {
        super.setUp()
        previousAppearance = NSApplication.shared.appearance
    }

    override func tearDown() {
        NSApplication.shared.appearance = previousAppearance
        super.tearDown()
    }

    private struct Measure {
        /// Brightest pixel anywhere in the host.
        var label: Double
        /// The host's background (a pixel outside the control).
        var background: Double
        /// The control's surface: the median luminance of its text area (the bezel, or the
        /// field, that the label is drawn on).
        var surface: Double
        /// The brightest pixel inside the text area.
        var textAreaBrightest: Double
    }

    private static let controlFrame = NSRect(x: 10, y: 10, width: 200, height: 28)

    /// Luminance figures for the control drawn on a near-black host.
    private func measure(_ make: () -> NSView) -> Measure {
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 300, height: 60),
                              styleMask: [.titled], backing: .buffered, defer: false)
        let host = NSView(frame: NSRect(x: 0, y: 0, width: 300, height: 60))
        host.wantsLayer = true
        host.layer?.backgroundColor = NSColor(calibratedWhite: 0.05, alpha: 1).cgColor
        window.contentView = host
        let control = make()
        control.frame = Self.controlFrame
        host.addSubview(control)
        host.layoutSubtreeIfNeeded()
        guard let rep = host.bitmapImageRepForCachingDisplay(in: host.bounds) else {
            return Measure(label: 0, background: 0, surface: 0, textAreaBrightest: 0)
        }
        host.cacheDisplay(in: host.bounds, to: rep)
        // The control's text area in bitmap rows (the bitmap's origin is top-left, the host's bottom-left).
        let area = Self.controlFrame.insetBy(dx: 8, dy: 5)
        let scale = CGFloat(rep.pixelsWide) / host.bounds.width   // 2 on a Retina display
        let rows = Int((host.bounds.height - area.maxY) * scale)..<Int((host.bounds.height - area.minY) * scale)
        let columns = Int(area.minX * scale)..<Int(area.maxX * scale)
        var brightest = 0.0
        var background = 0.0
        var areaLuminances: [Double] = []
        for x in 0..<rep.pixelsWide {
            for y in 0..<rep.pixelsHigh {
                guard let c = rep.colorAt(x: x, y: y)?.usingColorSpace(.sRGB) else { continue }
                let l = 0.2126 * Double(c.redComponent) + 0.7152 * Double(c.greenComponent) + 0.0722 * Double(c.blueComponent)
                brightest = max(brightest, l)
                if x == 2 && y == 2 { background = l }
                if columns.contains(x) && rows.contains(y) { areaLuminances.append(l) }
            }
        }
        let sorted = areaLuminances.sorted()
        return Measure(label: brightest, background: background,
                       surface: sorted.isEmpty ? 0 : sorted[sorted.count / 2],
                       textAreaBrightest: sorted.last ?? 0)
    }

    private func recessedTabButton() -> NSView {
        let b = NSButton(title: "Todos 2", target: nil, action: nil)
        b.setButtonType(.pushOnPushOff)
        b.bezelStyle = .recessed
        b.attributedTitle = NSAttributedString(string: "Todos 2", attributes: [.foregroundColor: NSColor.labelColor])
        b.state = .off
        return b
    }

    private func toolbarPopup() -> NSView {
        let p = NSPopUpButton(frame: .zero, pullsDown: true)
        p.addItems(withTitles: ["Open in\u{2026}", "Jira"])
        return p
    }

    private func searchField() -> NSView {
        let f = NSSearchField(frame: .zero)
        f.stringValue = "Filter issues"
        return f
    }

    private func plainButton() -> NSView {
        let b = NSButton(title: "Send to agent\u{2026}", target: nil, action: nil)
        b.bezelStyle = .rounded
        return b
    }

    func testTheAppIsPinnedToDarkAqua() {
        AppAppearance.apply(to: NSApplication.shared)
        XCTAssertEqual(NSApplication.shared.appearance?.name, .darkAqua)
    }

    private func allControls() -> [(String, () -> NSView)] {
        [("recessed tab button", recessedTabButton), ("toolbar popup", toolbarPopup),
         ("bezelled button", plainButton), ("search field", searchField)]
    }

    func testSystemDrawnLabelsAreLegibleOnTheDarkSurfaceWhateverTheSystemAppearanceIs() {
        AppAppearance.apply(to: NSApplication.shared)

        for (name, make) in allControls() {
            let m = measure(make)
            XCTAssertGreaterThan(m.label, m.background + 0.5,
                                 "\(name): its label must be clearly brighter than the dark surface (label \(m.label), surface \(m.background))")
        }
    }

    /// The check above would also pass for dark text on a bright bezel (the bezel is the brightest
    /// pixel). Inside the control's own text area the label must be lighter than the surface it is
    /// drawn on, and that surface must itself be dark.
    func testTheLabelIsLighterThanItsOwnBezelNotDarkTextOnABrightOne() {
        AppAppearance.apply(to: NSApplication.shared)

        for (name, make) in allControls() {
            let m = measure(make)
            XCTAssertLessThan(m.surface, 0.5,
                              "\(name): the surface under the label must be dark (surface \(m.surface))")
            XCTAssertGreaterThan(m.textAreaBrightest, m.surface + 0.3,
                                 "\(name): the label must be clearly brighter than the surface it sits on (label \(m.textAreaBrightest), surface \(m.surface))")
        }
    }

    func testWithoutThePinALightSystemMakesTheSameLabelsInvisible() throws {
        // Documents the failure this guards against. The test sets Aqua itself, so it does not
        // depend on the Mac's own appearance setting.
        NSApplication.shared.appearance = NSAppearance(named: .aqua)
        let m = measure(recessedTabButton)
        XCTAssertLessThan(m.label, m.background + 0.2, "in Aqua the label is dark on the dark surface (label \(m.label), surface \(m.background))")
    }

    // MARK: WCAG contrast (AC43)

    /// WCAG relative luminance: from LINEARISED sRGB components, unlike `measure` above.
    private func relativeLuminance(_ color: NSColor) -> Double {
        let c = color.usingColorSpace(.sRGB) ?? color
        func linear(_ v: CGFloat) -> Double {
            let s = Double(v)
            return s <= 0.04045 ? s / 12.92 : pow((s + 0.055) / 1.055, 2.4)
        }
        return 0.2126 * linear(c.redComponent) + 0.7152 * linear(c.greenComponent) + 0.0722 * linear(c.blueComponent)
    }

    private func contrastRatio(_ a: NSColor, _ b: NSColor) -> Double {
        let (la, lb) = (relativeLuminance(a), relativeLuminance(b))
        return (max(la, lb) + 0.05) / (min(la, lb) + 0.05)
    }

    func testTheContrastRatioHelperFollowsWCAG() {
        let white = NSColor(srgbRed: 1, green: 1, blue: 1, alpha: 1)
        let black = NSColor(srgbRed: 0, green: 0, blue: 0, alpha: 1)
        // #777777 on white is the textbook 4.48:1; on gamma-encoded values it would come out near 2.
        let grey = NSColor(srgbRed: 119 / 255, green: 119 / 255, blue: 119 / 255, alpha: 1)

        XCTAssertEqual(contrastRatio(white, black), 21, accuracy: 0.001)
        XCTAssertEqual(contrastRatio(black, white), 21, accuracy: 0.001)
        XCTAssertEqual(contrastRatio(white, white), 1, accuracy: 0.001)
        XCTAssertEqual(contrastRatio(grey, white), 4.48, accuracy: 0.01)
    }

    /// What was read back from one rendering of the archive notice.
    private struct NoticePixels {
        /// The median pixel of the bare stretch beside the action button.
        var fill: NSColor
        /// The brightest pixel inside the label's frame and inside the button's frame.
        var text: NSColor
        var action: NSColor
        /// Pixels in each frame that stand clearly off the fill: the glyphs were really drawn.
        var textInk: Int
        var actionInk: Int
    }

    private func descendant(of root: NSView, identifier: String) -> NSView? {
        if root.accessibilityIdentifier() == identifier { return root }
        for child in root.subviews {
            if let found = descendant(of: child, identifier: identifier) { return found }
        }
        return nil
    }

    /// `color` as a bitmap capture of a layer filled with it reads back.
    private func renderedSwatch(_ color: CGColor) throws -> NSColor {
        let host = NSView(frame: NSRect(x: 0, y: 0, width: 20, height: 20))
        host.wantsLayer = true
        host.layer?.backgroundColor = color
        let window = NSWindow(contentRect: host.frame, styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.contentView = host
        defer { window.contentView = nil }
        host.displayIfNeeded()
        let rep = try XCTUnwrap(host.bitmapImageRepForCachingDisplay(in: host.bounds))
        host.cacheDisplay(in: host.bounds, to: rep)
        return try XCTUnwrap(rep.colorAt(x: rep.pixelsWide / 2, y: rep.pixelsHigh / 2)?.usingColorSpace(.sRGB))
    }

    private func renderArchiveNotice(keyWindow: Bool, file: StaticString = #filePath,
                                     line: UInt = #line) throws -> NoticePixels {
        let width: CGFloat = 360
        let notice = FredArchiveNoticeView()
        notice.show(text: "Couldn\u{2019}t archive this message. The mail server did not respond.",
                    actionTitle: "Try Again")
        let size = NSSize(width: width, height: notice.height(forWidth: width))

        let window = KeyStateRigWindow(contentRect: NSRect(origin: .zero, size: size),
                                       styleMask: [.titled], backing: .buffered, defer: false)
        window.pretendsToBeKey = keyWindow
        window.isReleasedWhenClosed = false
        let host = NSView(frame: NSRect(origin: .zero, size: size))
        host.wantsLayer = true
        window.contentView = host
        defer { window.contentView = nil }
        notice.frame = host.bounds
        host.addSubview(notice)
        notice.needsLayout = true
        host.layoutSubtreeIfNeeded()
        host.displayIfNeeded()
        XCTAssertEqual(window.isKeyWindow, keyWindow, file: file, line: line)

        let label = try XCTUnwrap(descendant(of: notice, identifier: "fred.archive.notice.text") as? NSTextField,
                                  file: file, line: line)
        let button = try XCTUnwrap(descendant(of: notice, identifier: "fred.archive.notice.action") as? NSButton,
                                   file: file, line: line)
        XCTAssertFalse(label.isHiddenOrHasHiddenAncestor, "the text is showing", file: file, line: line)
        XCTAssertFalse(button.isHiddenOrHasHiddenAncestor, "the action button is showing", file: file, line: line)
        XCTAssertEqual(button.title, "Try Again", file: file, line: line)

        let labelRect = label.convert(label.bounds, to: notice)
        let buttonRect = button.convert(button.bounds, to: notice)
        for (name, r) in [("text", labelRect), ("action", buttonRect)] {
            XCTAssertGreaterThan(r.width, 0, "\(name) has a width", file: file, line: line)
            XCTAssertGreaterThan(r.height, 0, "\(name) has a height", file: file, line: line)
            XCTAssertTrue(notice.bounds.contains(r), "\(name) is inside the notice", file: file, line: line)
        }

        let rep = try XCTUnwrap(notice.bitmapImageRepForCachingDisplay(in: notice.bounds), file: file, line: line)
        notice.cacheDisplay(in: notice.bounds, to: rep)
        let scale = CGFloat(rep.pixelsWide) / notice.bounds.width

        func pixels(in r: NSRect) -> [NSColor] {
            let top = notice.isFlipped ? r.minY : notice.bounds.height - r.maxY
            let xs = Int((r.minX * scale).rounded(.up)) ..< Int((r.maxX * scale).rounded(.down))
            let ys = Int((top * scale).rounded(.up)) ..< Int(((top + r.height) * scale).rounded(.down))
            var out: [NSColor] = []
            for y in ys where y >= 0 && y < rep.pixelsHigh {
                for x in xs where x >= 0 && x < rep.pixelsWide {
                    if let c = rep.colorAt(x: x, y: y)?.usingColorSpace(.sRGB) { out.append(c) }
                }
            }
            return out
        }

        // Bare fill: the stretch of the button's row after the button. It has to be one flat colour.
        let bare = NSRect(x: buttonRect.maxX + 6, y: buttonRect.minY,
                          width: notice.bounds.width - buttonRect.maxX - 12, height: buttonRect.height)
        let barePixels = pixels(in: bare).sorted { relativeLuminance($0) < relativeLuminance($1) }
        let darkest = try XCTUnwrap(barePixels.first, "no bare fill to sample", file: file, line: line)
        let lightest = try XCTUnwrap(barePixels.last, file: file, line: line)
        XCTAssertEqual(contrastRatio(darkest, lightest), 1.0, accuracy: 0.02,
                       "the sampled fill is flat", file: file, line: line)
        let fill = barePixels[barePixels.count / 2]
        // A capture that missed the notice's own fill would come back clear (black once converted).
        XCTAssertEqual(fill.alphaComponent, 1, accuracy: 0.01, "the fill was captured, opaque", file: file, line: line)
        let declared = try XCTUnwrap(notice.layer?.backgroundColor, "the notice has its own fill",
                                     file: file, line: line)
        XCTAssertEqual(declared.alpha, 1, "the notice's fill is opaque", file: file, line: line)
        // Compare like with like: a bitmap capture shifts a dark colour, so capture the declared one too.
        XCTAssertEqual(contrastRatio(fill, try renderedSwatch(declared)), 1.0, accuracy: 0.05,
                       "the sampled pixels are the notice's fill", file: file, line: line)

        let textPixels = pixels(in: labelRect)
        let actionPixels = pixels(in: buttonRect)
        return NoticePixels(
            fill: fill,
            text: try XCTUnwrap(textPixels.max { relativeLuminance($0) < relativeLuminance($1) },
                                file: file, line: line),
            action: try XCTUnwrap(actionPixels.max { relativeLuminance($0) < relativeLuminance($1) },
                                  file: file, line: line),
            textInk: textPixels.filter { contrastRatio($0, fill) >= 3 }.count,
            actionInk: actionPixels.filter { contrastRatio($0, fill) >= 3 }.count)
    }

    func testTheArchiveNoticeTextAndActionLabelContrastWithItsFillInKeyAndNonKeyWindows() throws {
        AppAppearance.apply(to: NSApplication.shared)

        let key = try renderArchiveNotice(keyWindow: true)
        let nonKey = try renderArchiveNotice(keyWindow: false)

        for (state, m) in [("key", key), ("non-key", nonKey)] {
            let textRatio = contrastRatio(m.text, m.fill)
            let actionRatio = contrastRatio(m.action, m.fill)
            print("[AC43 \(state)] notice text \(textRatio):1 (\(m.textInk) px) action \(actionRatio):1 (\(m.actionInk) px)")
            XCTAssertGreaterThan(m.textInk, 20, "\(state): the notice text was not drawn")
            XCTAssertGreaterThan(m.actionInk, 10, "\(state): the action label was not drawn")
            XCTAssertGreaterThan(relativeLuminance(m.text), relativeLuminance(m.fill), "\(state): light text on the fill")
            XCTAssertGreaterThan(relativeLuminance(m.action), relativeLuminance(m.fill), "\(state): light action label on the fill")
            XCTAssertGreaterThanOrEqual(textRatio, 4.5, "\(state): notice text")
            XCTAssertGreaterThanOrEqual(actionRatio, 4.5, "\(state): action button label")
        }
    }

    private func resolvedInDarkAqua(_ color: NSColor) throws -> NSColor {
        var resolved: NSColor?
        try XCTUnwrap(NSAppearance(named: .darkAqua)).performAsCurrentDrawingAppearance {
            resolved = color.usingColorSpace(.sRGB)
        }
        return try XCTUnwrap(resolved)
    }

    /// Straight-line distance between two colours in sRGB (0 to about 1.73).
    private func distance(_ a: NSColor, _ b: NSColor) -> Double {
        let d = [a.redComponent - b.redComponent, a.greenComponent - b.greenComponent,
                 a.blueComponent - b.blueComponent]
        return d.reduce(0) { $0 + Double($1 * $1) }.squareRoot()
    }

    /// AppKit draws a row action's title in white. These are the constants the swipe draws with.
    func testTheSwipeFillsContrastWithWhite() throws {
        let white = NSColor(srgbRed: 1, green: 1, blue: 1, alpha: 1)
        for (name, fill) in [("Archive", FredSwipeFill.archive),
                             ("needs consent", FredSwipeFill.needsConsent)] {
            let resolved = try resolvedInDarkAqua(fill)
            XCTAssertEqual(resolved.alphaComponent, 1, "\(name): the fill is opaque")
            let ratio = contrastRatio(resolved, white)
            print("[AC43] \(name) fill against white \(ratio):1")
            XCTAssertGreaterThanOrEqual(ratio, 4.5, "\(name) fill")
        }
    }

    func testTheArchiveSwipeFillDiffersClearlyFromBothSelectionColours() throws {
        let fill = try resolvedInDarkAqua(FredSwipeFill.archive)
        for (name, selection) in [("emphasised", NSColor.selectedContentBackgroundColor),
                                  ("unemphasised", NSColor.unemphasizedSelectedContentBackgroundColor)] {
            let resolved = try resolvedInDarkAqua(selection)
            let d = distance(fill, resolved)
            print("[AC43] Archive fill distance from the \(name) selection \(d)")
            XCTAssertGreaterThan(d, 0.2, "\(name) selection")
        }
    }
}

/// A window that reports whichever key state a rendering test asks for.
private final class KeyStateRigWindow: NSWindow {
    var pretendsToBeKey = false
    override var isKeyWindow: Bool { pretendsToBeKey }
}
