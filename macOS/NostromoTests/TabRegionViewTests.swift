import XCTest
import AppKit

// TabRegionView.swift is compiled into this target directly (logic test —
// no host app, no @testable import), same convention as TurnInteractionTests.
//
// The serious defect these guard: `stripStack` (an NSStackView) defaults to
// `.centerY` cross-axis alignment, so each `TabButtonView` is sized to its
// own fitting height rather than stretched to fill the strip. With no height
// constraint on `TabButtonView` and nothing anchored to its own bottom, that
// fitting height is 0 — which makes its `clickButton` (pinned top+bottom to
// the button) 0pt tall too. A 0pt-tall button can never be hit by `hitTest`,
// so a click on a visible, correctly-labeled tab silently does nothing.
// Meanwhile the label/caption text fields still draw (AppKit doesn't clip by
// default), bleeding out past the 0pt button into the content pane below.
//
// `TabButtonView` is `private` to TabRegionView.swift, so nothing here can
// name it or cast to it — every assertion below is expressed purely against
// `NSView`/`NSButton`/`NSTextField`/`NSStackView`, found generically by
// walking the real view hierarchy. That is the membrane these tests enforce:
// what an operator's click and AppKit's own geometry say, not TabButtonView's
// private layout.

// MARK: - Shared view-hierarchy helpers

/// Depth-first search for the first descendant of `type` under `view`,
/// including `view`'s own subviews but not `view` itself.
private func firstDescendant<T>(of type: T.Type, in view: NSView) -> T? {
    for sub in view.subviews {
        if let match = sub as? T { return match }
        if let found = firstDescendant(of: type, in: sub) { return found }
    }
    return nil
}

/// Every descendant of `type` under `view`, depth-first, `view` itself excluded.
private func allDescendants<T>(of type: T.Type, in view: NSView) -> [T] {
    var results: [T] = []
    for sub in view.subviews {
        if let match = sub as? T { results.append(match) }
        results.append(contentsOf: allDescendants(of: type, in: sub))
    }
    return results
}

/// Is `view` equal to, or nested somewhere under, `ancestor`?
private func isView(_ view: NSView, containedIn ancestor: NSView) -> Bool {
    var current: NSView? = view
    while let c = current {
        if c === ancestor { return true }
        current = c.superview
    }
    return false
}

/// `TabRegionView` builds exactly one `NSStackView` for its tab strip
/// (`stripStack`, private to the file). Found generically since the field
/// itself isn't visible here.
private func stripStack(in region: TabRegionView) throws -> NSStackView {
    try XCTUnwrap(firstDescendant(of: NSStackView.self, in: region),
                 "TabRegionView must lay out its tab strip via an NSStackView")
}

/// Build a `TabRegionView` with two tabs and a realistic detail-region frame
/// (mirrors the geometry in the bug report), then force a real Auto Layout
/// pass. `TabRegionView` does not require an `NSWindow` to run Auto Layout,
/// and — because it's given no superview here — its own bounds coordinate
/// system is what `hitTest` calls below are made in.
private func makeTabRegion(
    frame: NSRect = NSRect(x: 0, y: 0, width: 880, height: 481),
    activePaneId: String = "conversation"
) -> TabRegionView {
    let tabs = [
        TabRegionView.Tab(paneId: "conversation", label: "Conversation", view: NSView()),
        TabRegionView.Tab(paneId: "diff", label: "Diff", view: NSView()),
    ]
    let region = TabRegionView(tabs: tabs, activePaneId: activePaneId)
    region.frame = frame
    region.layoutSubtreeIfNeeded()
    return region
}

// MARK: - TabRegionViewHitAreaTests

/// The core regression: a tab's click target must actually occupy real,
/// hittable screen space. Before the fix, `stripStack`'s default `.centerY`
/// alignment plus no height constraint on `TabButtonView` collapses every
/// tab button — and its `clickButton` — to zero height, so a click at a
/// tab's visible center hits nothing.
final class TabRegionViewHitAreaTests: XCTestCase {

    func testEveryTabsClickButtonHasNonZeroHeightAfterLayout() throws {
        let region = makeTabRegion()
        let stack = try stripStack(in: region)
        XCTAssertEqual(stack.arrangedSubviews.count, 2, "one arranged subview per tab")

        for (index, tabView) in stack.arrangedSubviews.enumerated() {
            let clickButton = try XCTUnwrap(
                firstDescendant(of: NSButton.self, in: tabView),
                "tab \(index) must contain a clickable NSButton"
            )
            XCTAssertGreaterThan(
                clickButton.frame.height, 0,
                "tab \(index)'s click target has zero height after layout — it can never " +
                "receive a click, because hitTest at its visual center will always return nil"
            )
        }
    }

    func testClickingEachTabsVisualCenterHitsThatTabAndNoOtherTab() throws {
        let region = makeTabRegion()
        let stack = try stripStack(in: region)

        for (index, tabView) in stack.arrangedSubviews.enumerated() {
            let center = NSPoint(x: tabView.bounds.midX, y: tabView.bounds.midY)
            let pointInRegion = tabView.convert(center, to: region)

            let hit = try XCTUnwrap(
                region.hitTest(pointInRegion),
                "hitTest at tab \(index)'s visual center (\(pointInRegion)) returned nil — " +
                "an operator clicking dead-center on a visible tab hits nothing"
            )
            XCTAssertTrue(
                isView(hit, containedIn: tabView),
                "hitTest at tab \(index)'s visual center landed on a view outside that tab's " +
                "own button (got \(hit)) — the wrong tab (or nothing useful) would receive the click"
            )
        }
    }

    /// Belt-and-suspenders: the *programmatic* selection path is expected to
    /// already work on unfixed code (it doesn't go through hitTest at all).
    /// This is not, by itself, proof that a real click on the strip works —
    /// the two tests above are what must fail pre-fix.
    func testClickingATabsButtonMakesItTheActivePane() throws {
        let region = makeTabRegion(activePaneId: "conversation")
        let stack = try stripStack(in: region)
        let diffTabView = stack.arrangedSubviews[1]
        let clickButton = try XCTUnwrap(firstDescendant(of: NSButton.self, in: diffTabView))

        clickButton.performClick(nil)

        XCTAssertEqual(
            region.activePaneId, "diff",
            "performClick on tab 1's button must select that tab"
        )
    }
}

// MARK: - TabRegionViewCaptionGeometryTests

/// The second half of the regression: with no height on `TabButtonView`,
/// `labelField`/`captionField` still draw (AppKit doesn't clip by default)
/// below/outside the 0pt-tall button, overlapping the content pane beneath
/// the strip. Separately, the strip's overall height must not depend on
/// whether any tab happens to be showing a caption.
final class TabRegionViewCaptionGeometryTests: XCTestCase {

    func testCaptionRendersFullyWithinItsOwningTabButtonsBounds() throws {
        let region = makeTabRegion()
        region.setCaption("waiting on you", for: "conversation")
        region.layoutSubtreeIfNeeded()

        let stack = try stripStack(in: region)
        let conversationTabView = stack.arrangedSubviews[0]

        let captionField = try XCTUnwrap(
            allDescendants(of: NSTextField.self, in: conversationTabView)
                .first { $0.stringValue == "waiting on you" },
            "expected a caption NSTextField carrying the text passed to setCaption(_:for:)"
        )

        XCTAssertGreaterThanOrEqual(
            captionField.frame.minY, 0,
            "the caption draws below its own tab button's bottom edge — it overlaps the " +
            "content pane beneath the strip, the exact defect this guards against"
        )
        XCTAssertLessThanOrEqual(
            captionField.frame.maxY, conversationTabView.bounds.height,
            "the caption draws above its own tab button's top edge"
        )
    }

    func testTabStripHeightIsUnaffectedByWhetherACaptionIsShowing() throws {
        let withoutCaption = makeTabRegion()

        let withCaption = makeTabRegion()
        withCaption.setCaption("some reason", for: "conversation")
        withCaption.layoutSubtreeIfNeeded()

        let stackWithout = try stripStack(in: withoutCaption)
        let stackWith = try stripStack(in: withCaption)

        XCTAssertEqual(
            stackWithout.frame.height, stackWith.frame.height,
            "the tab strip must not grow or shrink depending on whether a caption is " +
            "showing, or the whole detail region reflows underneath it when one appears/clears"
        )
    }

    // MARK: - Which tabs get a close button

    func testTheQueueAndTheReplAreNeverClosable() {
        XCTAssertFalse(TabRegionView.isClosable(paneId: "queue"),
                       "the queue belongs to no PR and must always be reachable")
        XCTAssertFalse(TabRegionView.isClosable(paneId: "repl"))
    }

    func testReviewAndFileAndTicketTabsAreClosable() {
        for id in ["detail.0", "detail.1", "detail.7"] {
            XCTAssertTrue(TabRegionView.isClosable(paneId: id), "\(id)")
        }
    }

    // MARK: - Contrast (live QA 2026-10-06: the selected tab's caption was 1.15:1)

    private func relativeLuminance(_ color: NSColor) -> Double {
        let c = color.usingColorSpace(.sRGB) ?? color
        func lin(_ v: CGFloat) -> Double {
            let d = Double(v)
            return d <= 0.03928 ? d / 12.92 : pow((d + 0.055) / 1.055, 2.4)
        }
        return 0.2126 * lin(c.redComponent) + 0.7152 * lin(c.greenComponent) + 0.0722 * lin(c.blueComponent)
    }

    private func contrastRatio(_ a: NSColor, _ b: NSColor) -> Double {
        let (x, y) = (relativeLuminance(a), relativeLuminance(b))
        return (max(x, y) + 0.05) / (min(x, y) + 0.05)
    }

    func testSelectedTabLabelMeetsWCAGAA() {
        XCTAssertGreaterThanOrEqual(contrastRatio(Theme.fg, Theme.bgBarActive), 4.5,
            "the selected tab's label must be readable on its fill (was 2.48:1 on cornflower)")
    }

    func testSelectedTabCaptionMeetsWCAGAA() {
        XCTAssertGreaterThanOrEqual(contrastRatio(Theme.tabCaptionOnActive, Theme.bgBarActive), 4.5,
            "the `reason` caption on the selected tab must be readable (was 1.15:1: gray on cornflower)")
    }

    // An unselected tab no longer has a fill of its own: the strip is the pane's wash (`PaneWashView`), so its
    // label and caption sit on the wash, over the dimmed backdrop. Raw components throughout, no colour-space
    // conversion (see `SidebarGlassContrastTests`).

    private func rawComponents(_ c: NSColor) -> (Double, Double, Double, Double) {
        let comps = (c.cgColor.components ?? []).map(Double.init)
        if comps.count >= 4 { return (comps[0], comps[1], comps[2], comps[3]) }
        if comps.count == 2 { return (comps[0], comps[0], comps[0], comps[1]) }
        return (0, 0, 0, 1)
    }

    private func rawContrast(_ a: NSColor, _ b: NSColor) -> Double {
        func luminance(_ c: NSColor) -> Double {
            func lin(_ v: Double) -> Double { v <= 0.03928 ? v / 12.92 : pow((v + 0.055) / 1.055, 2.4) }
            let v = rawComponents(c)
            return 0.2126 * lin(v.0) + 0.7152 * lin(v.1) + 0.0722 * lin(v.2)
        }
        let (hi, lo) = (max(luminance(a), luminance(b)), min(luminance(a), luminance(b)))
        return (hi + 0.05) / (lo + 0.05)
    }

    /// What the strip of a terminal tab shows behind its labels at `opacity`: `Theme.bg` at that opacity over
    /// the system material's assumed colour, dimmed as far as the legibility floor draws it.
    private func stripBehindTheLabels(atOpacity opacity: Double) -> NSColor {
        var settings = AppearanceSettings.defaults
        settings.paneOpacity = opacity
        let resolved = ResolvedAppearance.resolve(settings, reduceTransparency: false, increaseContrast: false, opaqueForSpeed: [])
        let backdrop = LegibilityFloor.systemMaterialAssumed
        let drawn = NSColor(srgbRed: backdrop.r * (1 - resolved.drawnDim), green: backdrop.g * (1 - resolved.drawnDim),
                            blue: backdrop.b * (1 - resolved.drawnDim), alpha: 1)
        let wash = rawComponents(resolved.washColor(for: .terminal)), under = rawComponents(drawn)
        let a = wash.3
        return NSColor(srgbRed: wash.0 * a + under.0 * (1 - a), green: wash.1 * a + under.1 * (1 - a),
                       blue: wash.2 * a + under.2 * (1 - a), alpha: 1)
    }

    func testUnselectedTabLabelAndCaptionMeetWCAGAAOnTheOpaqueWash() {
        // At 100% the strip is exactly Theme.bg (it was Theme.bgBar, a slightly different grey: no seam now).
        XCTAssertGreaterThanOrEqual(rawContrast(Theme.fgMuted, Theme.bg), 4.5, "the caption")
        XCTAssertGreaterThanOrEqual(rawContrast(Theme.fg, Theme.bg), 4.5, "the label")
        XCTAssertGreaterThanOrEqual(rawContrast(Theme.fgMuted, stripBehindTheLabels(atOpacity: 1)), 4.5,
                                    "the same through the resolved appearance at 100%")
    }

    func testUnselectedTabLabelAndCaptionMeetWCAGAAOnTheWashAtHalfOpacityOverTheDrawnBackdrop() {
        let behind = stripBehindTheLabels(atOpacity: 0.5)
        XCTAssertGreaterThanOrEqual(rawContrast(Theme.fgMuted, behind), 4.5, "the caption")
        XCTAssertGreaterThanOrEqual(rawContrast(Theme.fg, behind), 4.5, "the label")
    }
}

// MARK: - Long titles must truncate, never widen the strip (or the window)

/// Mother opens one closable tab per job and job titles are long sentences. Two things made the strip
/// wider than its window: the label's own intrinsic width outranked the compact tab's preferred width
/// (each tab grew to 765-794 pt), and the preferred width itself (priority 740) was above
/// NSLayoutPriorityWindowSizeStayPut (500), so Auto Layout RESIZED THE WINDOW to fit the tabs: on a
/// 1920-pt display the window became 3697 pt wide and the input bar, model chip and Send button ended
/// up off the right edge. These tests embed the region the way the app does: pinned inside a real
/// window's content view.
final class TabRegionViewLongTitleTests: XCTestCase {

    private func windowWithCompactRegion(tabCount: Int, width: CGFloat) -> (window: NSWindow, region: TabRegionView) {
        let title = "Let coordinators close a `new` referral in one action from the referrals list (RM-976) and then some more words to make it long"
        let tabs = (0..<tabCount).map {
            TabRegionView.Tab(paneId: "job-\($0)", label: "\(title) \($0)", view: NSView())
        }
        let region = TabRegionView(tabs: tabs, activePaneId: "job-0", compactTabs: true)
        region.translatesAutoresizingMaskIntoConstraints = false
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: width, height: 480),
                              styleMask: [.titled, .resizable], backing: .buffered, defer: false)
        let content = NSView(frame: NSRect(x: 0, y: 0, width: width, height: 480))
        window.contentView = content
        content.addSubview(region)
        NSLayoutConstraint.activate([
            region.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            region.trailingAnchor.constraint(equalTo: content.trailingAnchor),
            region.topAnchor.constraint(equalTo: content.topAnchor),
            region.bottomAnchor.constraint(equalTo: content.bottomAnchor),
        ])
        content.layoutSubtreeIfNeeded()
        window.layoutIfNeeded()
        return (window, region)
    }

    func testLongTitledCompactTabsDoNotResizeTheWindow() {
        for count in [6, 14] {
            let (window, _) = windowWithCompactRegion(tabCount: count, width: 1200)
            XCTAssertEqual(window.contentLayoutRect.width, 1200, accuracy: 1,
                           "\(count) long-titled compact tabs resized the window to \(window.contentLayoutRect.width) pt")
        }
    }

    func testLongTitledCompactTabsAreNoWiderThanTheCompactWidth() throws {
        let (_, region) = windowWithCompactRegion(tabCount: 4, width: 1200)
        let stack = try stripStack(in: region)
        for (index, tab) in stack.arrangedSubviews.enumerated() {
            XCTAssertLessThanOrEqual(tab.frame.width, TabRegionView.compactTabWidth + 1,
                                     "tab \(index) is \(tab.frame.width) pt wide: its title widened it")
        }
    }

    func testManyLongTitledCompactTabsShrinkToFitTheStrip() throws {
        let (_, region) = windowWithCompactRegion(tabCount: 14, width: 1200)
        let stack = try stripStack(in: region)
        let total = stack.arrangedSubviews.reduce(0) { $0 + $1.frame.width }
        XCTAssertLessThanOrEqual(total, 1201, "14 tabs must shrink to fit 1200 pt (total \(total))")
        XCTAssertGreaterThanOrEqual(stack.arrangedSubviews.map(\.frame.width).min() ?? 0, 69, "tabs keep their 70 pt minimum")
    }
}
