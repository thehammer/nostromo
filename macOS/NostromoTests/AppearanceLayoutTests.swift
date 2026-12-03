import XCTest
import AppKit

// Appearance inside real MainLayouts in off-screen windows (docs/prds/sidebar-appearance.md, "B. Appearance"
// and slice 2): what is behind the panes (the backdrop), what each pane and tab strip carries (one wash),
// that every main window follows the one app-wide store, that a window that is not a main window stays
// opaque, and that the audit helper can find a fill that would hide a wash.
//
// Every layout gets its own `AppearanceStore` over a throwaway defaults suite and an injected accessibility
// environment, so nothing reads the real preferences, the real Reduce Transparency switch or a real display.
// Windows are off-screen (alpha 0, never made key).

final class AppearanceLayoutTests: XCTestCase {

    private typealias S = AppearanceTestSupport

    private final class FixedWindow: NSWindow {
        override func constrainFrameRect(_ frameRect: NSRect, to screen: NSScreen?) -> NSRect { frameRect }
    }

    private final class Flags {
        var reduceTransparency = false
        var increaseContrast = false
    }

    private var focusStore: FocusStore!
    private var windows: [NSWindow] = []

    override func setUpWithError() throws {
        try super.setUpWithError()
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("AppearanceLayoutTests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }
        focusStore = FocusStore(storageURL: dir.appendingPathComponent("focuses.json"))
        focusStore.add(Focus(id: UUID().uuidString, agentTag: "cody", projectPath: "/Users/hammer/Code/nostromo-appearance-test",
                             isBuiltIn: false, label: "Appearance test focus"))
    }

    override func tearDown() {
        for w in windows { w.orderOut(nil); w.contentView = nil }
        windows = []
        super.tearDown()
    }

    // MARK: Harness

    private func makeStore(flags: Flags = Flags()) -> AppearanceStore {
        AppearanceStore(defaults: appearanceThrowawayDefaults(),
                        environment: .init(reduceTransparency: { flags.reduceTransparency },
                                           increaseContrast: { flags.increaseContrast }))
    }

    private func makeLayout(store: AppearanceStore? = nil, size: NSSize = NSSize(width: 1440, height: 900)) -> MainLayout {
        var environment = SidebarController.Environment(defaults: appearanceThrowawayDefaults(),
                                                        reduceMotion: { true },
                                                        reduceTransparency: { false },
                                                        increaseContrast: { false })
        environment.approvals = ApprovalRecorder().makeStore()
        let layout = MainLayout(windowIndex: 0, displayUUID: "appearance-\(UUID().uuidString)", focusStore: focusStore,
                                sidebarEnvironment: environment, appearance: store ?? makeStore())
        let window = FixedWindow(contentRect: NSRect(origin: NSPoint(x: 40, y: 40), size: size),
                                 styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.appearance = NSAppearance(named: .darkAqua)
        window.contentView = layout
        window.setContentSize(size)
        window.alphaValue = 0
        window.orderFront(nil)
        windows.append(window)
        settle(layout)
        return layout
    }

    private func settle(_ view: NSView) {
        view.needsLayout = true
        view.layoutSubtreeIfNeeded()
    }

    private func waitUntil(_ condition: @escaping () -> Bool, timeout: TimeInterval = 5) {
        let expectation = XCTNSPredicateExpectation(predicate: NSPredicate { _, _ in condition() }, object: nil)
        wait(for: [expectation], timeout: timeout)
    }

    /// The plain `NSView` that holds the panes: a direct subview of exactly class `NSView`, not the sidebar.
    private func contentContainer(_ layout: MainLayout) -> NSView {
        let candidates = layout.subviews.filter { type(of: $0) == NSView.self && $0 !== layout.sidebar.container }
        XCTAssertFalse(candidates.isEmpty, "found no plain NSView content container")
        return candidates.max { $0.frame.width * $0.frame.height < $1.frame.width * $1.frame.height }!
    }

    private func backdrop(_ layout: MainLayout) -> AppearanceBackdropView {
        layout.subviews.compactMap { $0 as? AppearanceBackdropView }.first!
    }

    private func first<T: NSView>(_ type: T.Type, in layout: MainLayout) -> T {
        layout.subviews.compactMap { $0 as? T }.first!
    }

    private func firstDescendant<T>(of type: T.Type, in view: NSView) -> T? {
        for sub in view.subviews {
            if let match = sub as? T { return match }
            if let found = firstDescendant(of: type, in: sub) { return found }
        }
        return nil
    }

    private func alpha(_ c: CGColor?) -> Double { c.map { S.rgb($0).3 } ?? 0 }

    // MARK: The window itself draws nothing

    func testTheLayoutAndItsContentContainerAreClearSoTheBackdropShowsBehindThePanes() {
        let layout = makeLayout()
        XCTAssertTrue(S.isClear(layout.layer?.backgroundColor), "the layout's own layer is clear")
        XCTAssertTrue(S.isClear(contentContainer(layout).layer?.backgroundColor), "the content container's layer is clear")
    }

    func testTheBackdropIsTheBackMostSubviewAndCoversTheWholeLayoutAtAnySize() {
        let layout = makeLayout()
        let back = layout.subviews.first
        XCTAssertTrue(back is AppearanceBackdropView, "back-most subview is \(String(describing: back))")
        XCTAssertEqual(backdrop(layout).frame, layout.bounds)

        layout.window!.setContentSize(NSSize(width: 1000, height: 640))
        settle(layout)
        XCTAssertEqual(backdrop(layout).frame, layout.bounds, "pinned to all four edges, not sized once")
    }

    func testTheBackdropNeverTakesAClick() {
        let layout = makeLayout()
        let point = NSPoint(x: layout.bounds.midX, y: layout.bounds.midY)
        XCTAssertNil(backdrop(layout).hitTest(point))
    }

    // MARK: Which backdrop shows

    func testTheSystemMaterialShowsAndTheCustomFillIsHiddenByDefault() {
        let layout = makeLayout()
        let b = backdrop(layout)
        XCTAssertFalse(b.material.isHidden)
        XCTAssertTrue(b.customFill.isHidden)
    }

    func testChoosingACustomColourShowsItsFillInTheColoursOwnComponentsAndHidesTheMaterial() {
        let store = makeStore()
        let layout = makeLayout(store: store)
        store.setBackdrop(.customColor)
        store.setCustomColor(NSColor(srgbRed: 0.2, green: 0.4, blue: 0.6, alpha: 1))

        let b = backdrop(layout)
        XCTAssertTrue(b.material.isHidden)
        XCTAssertFalse(b.customFill.isHidden)
        let fill = S.rgb(b.customFill.layer!.backgroundColor!)
        XCTAssertEqual(fill.0, 0.2, accuracy: 1e-3)
        XCTAssertEqual(fill.1, 0.4, accuracy: 1e-3)
        XCTAssertEqual(fill.2, 0.6, accuracy: 1e-3)
        XCTAssertEqual(fill.3, 1, accuracy: 1e-3, "the fill itself is opaque; the dim is a separate layer")

        store.setBackdrop(.systemMaterial)
        XCTAssertFalse(b.material.isHidden)
        XCTAssertTrue(b.customFill.isHidden)
    }

    func testTheDimLayersAlphaIsWhatIsDrawnNotWhatWasAskedFor() {
        let store = makeStore()
        let layout = makeLayout(store: store)
        let dim = backdrop(layout).dim

        XCTAssertEqual(alpha(dim.layer?.backgroundColor), store.resolved.drawnDim, accuracy: 1e-6, "defaults")
        XCTAssertEqual(alpha(dim.layer?.backgroundColor), 0.70, accuracy: 1e-3)
        let darkness = S.rgb(dim.layer!.backgroundColor!)
        XCTAssertEqual(darkness.0 + darkness.1 + darkness.2, 0, accuracy: 1e-6, "the dim is black")

        // A pale custom colour with no dim and half-opaque panes: the floor draws it darker than asked.
        store.setBackdrop(.customColor)
        store.setCustomColor(S.white)
        store.setPaneOpacity(0.5)
        store.setBackdropDim(0)
        XCTAssertTrue(store.resolved.dimmedFurther, "precondition")
        XCTAssertGreaterThan(store.resolved.drawnDim, 0)
        XCTAssertEqual(alpha(dim.layer?.backgroundColor), store.resolved.drawnDim, accuracy: 1e-6)
    }

    func testReduceTransparencyDrawsTheBackdropAsAnOpaqueWindowAndBringsItBack() {
        let flags = Flags()
        let store = makeStore(flags: flags)
        let layout = makeLayout(store: store)
        let b = backdrop(layout)
        XCTAssertFalse(b.material.isHidden)

        flags.reduceTransparency = true
        NSWorkspace.shared.notificationCenter.post(name: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification, object: nil)
        waitUntil { b.material.isHidden }
        XCTAssertTrue(b.material.isHidden, "with every pane opaque there is nothing for the material to show behind")

        flags.reduceTransparency = false
        NSWorkspace.shared.notificationCenter.post(name: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification, object: nil)
        waitUntil { !b.material.isHidden }
        XCTAssertFalse(b.material.isHidden, "turning it off restores the look live")
    }

    // MARK: Every main window follows the one store

    func testTwoMainWindowsSharingOneStoreBothChangeOnOneChange() {
        let store = makeStore()
        let a = makeLayout(store: store)
        let b = makeLayout(store: store)
        let washA = PaneWashView.install(in: contentContainer(a), kind: .list)
        let washB = PaneWashView.install(in: contentContainer(b), kind: .list)
        XCTAssertEqual(alpha(washA.layer?.backgroundColor), 0.70, accuracy: 1e-3, "precondition")
        XCTAssertEqual(alpha(washB.layer?.backgroundColor), 0.70, accuracy: 1e-3, "precondition")

        store.setBackdropDim(0.95)
        store.setPaneOpacity(0.55)

        for (name, layout, wash) in [("first", a, washA), ("second", b, washB)] {
            XCTAssertEqual(alpha(backdrop(layout).dim.layer?.backgroundColor), store.resolved.drawnDim, accuracy: 1e-6, "\(name) window's dim")
            XCTAssertGreaterThanOrEqual(alpha(backdrop(layout).dim.layer?.backgroundColor), 0.95 - 1e-6, "\(name) window's dim")
            XCTAssertEqual(alpha(wash.layer?.backgroundColor), 0.55, accuracy: 1e-3, "\(name) window's pane wash")
            XCTAssertEqual(alpha(first(PaceBarsView.self, in: layout).fill.cgColor), 0.55, accuracy: 1e-3, "\(name) window's usage bars")
        }
    }

    func testTwoWindowsWithTheirOwnStoresDoNotFollowEachOther() {
        let a = makeLayout(store: makeStore())
        let storeB = makeStore()
        let b = makeLayout(store: storeB)
        let washA = PaneWashView.install(in: contentContainer(a), kind: .list)
        let washB = PaneWashView.install(in: contentContainer(b), kind: .list)

        storeB.setPaneOpacity(0.6)

        XCTAssertEqual(alpha(washA.layer?.backgroundColor), 0.70, accuracy: 1e-3)
        XCTAssertEqual(alpha(washB.layer?.backgroundColor), 0.60, accuracy: 1e-3)
    }

    // MARK: The wash

    func testAWashInAMainWindowIsItsKindsBaseAtPaneOpacity() {
        let store = makeStore()
        let layout = makeLayout(store: store)
        let container = contentContainer(layout)
        for kind in PaneKind.allCases {
            let host = NSView(frame: container.bounds)
            container.addSubview(host)
            let wash = PaneWashView.install(in: host, kind: kind)
            XCTAssertTrue(S.sameComponents(wash.layer?.backgroundColor, store.resolved.washColor(for: kind).cgColor, accuracy: 1e-3),
                          "\(kind)")
            XCTAssertEqual(alpha(wash.layer?.backgroundColor), 0.70, accuracy: 1e-3, "\(kind)")
        }
    }

    func testAWashBuiltBeforeItsWindowFollowsTheStoreOnceItIsAddedToAMainWindow() {
        let store = makeStore()
        let layout = makeLayout(store: store)
        let host = NSView(frame: NSRect(x: 0, y: 0, width: 300, height: 200))
        let wash = PaneWashView.install(in: host, kind: .transcript)
        XCTAssertEqual(alpha(wash.layer?.backgroundColor), 1, accuracy: 1e-6, "outside any main window: opaque")

        contentContainer(layout).addSubview(host)

        XCTAssertEqual(alpha(wash.layer?.backgroundColor), 0.70, accuracy: 1e-3)
        store.setPaneOpacity(0.9)
        XCTAssertEqual(alpha(wash.layer?.backgroundColor), 0.90, accuracy: 1e-3)
    }

    func testAWashReportsEachChangeToItsHost() {
        let store = makeStore()
        let layout = makeLayout(store: store)
        let wash = PaneWashView.install(in: contentContainer(layout), kind: .terminal)
        var seen: [ResolvedAppearance] = []
        wash.onWashChange = { seen.append($0) }

        store.setPaneOpacity(0.9)

        XCTAssertEqual(seen.last?.settings.paneOpacity ?? 0, 0.9, accuracy: 1e-9)
        XCTAssertEqual(seen.last, store.resolved)
    }

    func testAWashInAWindowThatIsNotAMainWindowIsTheOpaqueBase() {
        let window = FixedWindow(contentRect: NSRect(x: 40, y: 40, width: 300, height: 200), styleMask: [.titled],
                                 backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.alphaValue = 0
        let host = NSView(frame: NSRect(x: 0, y: 0, width: 300, height: 200))
        window.contentView = host
        windows.append(window)

        for kind in PaneKind.allCases {
            let hostForKind = NSView(frame: host.bounds)
            host.addSubview(hostForKind)
            let wash = PaneWashView.install(in: hostForKind, kind: kind)
            XCTAssertTrue(S.sameComponents(wash.layer?.backgroundColor, kind.base.cgColor, accuracy: 1e-6), "\(kind)")
            XCTAssertEqual(alpha(wash.layer?.backgroundColor), 1, accuracy: 1e-9, "\(kind) is opaque outside a main window")
        }
    }

    func testAWashWithNoWindowAtAllIsTheOpaqueBase() {
        let host = NSView(frame: NSRect(x: 0, y: 0, width: 300, height: 200))
        let wash = PaneWashView.install(in: host, kind: .document)
        XCTAssertTrue(S.sameComponents(wash.layer?.backgroundColor, NSColor.black.cgColor, accuracy: 1e-6))
        XCTAssertEqual(alpha(wash.layer?.backgroundColor), 1, accuracy: 1e-9)
    }

    func testInstallingAWashIsIdempotentSitsBehindEverythingFillsTheHostAndTakesNoClicks() {
        let host = NSView(frame: NSRect(x: 0, y: 0, width: 300, height: 200))
        let content = NSView(frame: NSRect(x: 10, y: 10, width: 50, height: 50))
        host.addSubview(content)

        let wash = PaneWashView.install(in: host, kind: .list)
        let again = PaneWashView.install(in: host, kind: .list)

        XCTAssertTrue(wash === again)
        XCTAssertEqual(host.subviews.compactMap { $0 as? PaneWashView }.count, 1)
        XCTAssertTrue(host.subviews.first === wash, "behind the content")
        XCTAssertEqual(wash.frame, host.bounds)
        XCTAssertTrue(wash.autoresizingMask.contains(.width))
        XCTAssertTrue(wash.autoresizingMask.contains(.height))
        XCTAssertEqual(PaneWashView.kind(in: host), .list)
        XCTAssertNil(wash.hitTest(NSPoint(x: 150, y: 100)), "a click goes through to what is behind or above")

        host.frame = NSRect(x: 0, y: 0, width: 500, height: 400)
        XCTAssertEqual(wash.frame, host.bounds, "still fills the host after it is resized")
    }

    func testAViewWithNoWashHasNoKind() {
        XCTAssertNil(PaneWashView.kind(in: NSView()))
    }

    // MARK: The usage bars, ticker line and status bar take the pane treatment

    private func chromeFills(_ layout: MainLayout) -> [(String, CGColor?)] {
        let ticker = first(ActivityTickerView.self, in: layout)
        let line = ticker.subviews.compactMap { $0 as? NSTextField }.first
        return [("usage bars", first(PaceBarsView.self, in: layout).fill.cgColor),
                ("status bar", first(StatusBarView.self, in: layout).layer?.backgroundColor),
                ("ticker line", line?.layer?.backgroundColor)]
    }

    func testTheBarsTakeTheChromeWashAtTheDefaultAndFollowTheStore() {
        let store = makeStore()
        let layout = makeLayout(store: store)

        for (name, fill) in chromeFills(layout) {
            XCTAssertTrue(S.sameComponents(fill, store.resolved.washColor(for: .chrome).cgColor, accuracy: 1e-3), name)
            XCTAssertEqual(alpha(fill), 0.70, accuracy: 1e-3, name)
        }

        store.setPaneOpacity(0.5)
        for (name, fill) in chromeFills(layout) {
            XCTAssertEqual(alpha(fill), 0.50, accuracy: 1e-3, "\(name) follows the slider")
        }
        store.setPaneOpacity(1)
        for (name, fill) in chromeFills(layout) {
            XCTAssertTrue(S.sameComponents(fill, Theme.bg.cgColor, accuracy: 1e-3), "\(name) at 100% is Theme.bg")
        }
    }

    func testTheBarsAreOpaqueUnderReduceTransparency() {
        let flags = Flags()
        flags.reduceTransparency = true
        let layout = makeLayout(store: makeStore(flags: flags))
        for (name, fill) in chromeFills(layout) {
            XCTAssertEqual(alpha(fill), 1, accuracy: 1e-6, name)
        }
    }

    // MARK: Tab strips

    private func makeRegion(in layout: MainLayout, activePaneId: String = "term",
                            documentHasWash: Bool = true) -> (region: TabRegionView, terminalBody: NSView, documentBody: NSView) {
        let terminalBody = NSView()
        PaneWashView.install(in: terminalBody, kind: .terminal)
        let documentBody = NSView()
        if documentHasWash { PaneWashView.install(in: documentBody, kind: .document) }
        let region = TabRegionView(tabs: [TabRegionView.Tab(paneId: "term", label: "Terminal", view: terminalBody),
                                          TabRegionView.Tab(paneId: "doc", label: "Document", view: documentBody)],
                                   activePaneId: activePaneId)
        let container = contentContainer(layout)
        region.frame = NSRect(x: 0, y: 0, width: 800, height: 500)
        container.addSubview(region)
        settle(region)
        return (region, terminalBody, documentBody)
    }

    private func washes(directlyIn region: TabRegionView) -> [PaneWashView] {
        region.subviews.compactMap { $0 as? PaneWashView }
    }

    private func stripButtons(_ region: TabRegionView) -> [NSView] {
        firstDescendant(of: NSStackView.self, in: region)?.arrangedSubviews ?? []
    }

    func testATabRegionHasExactlyOneWashUnderItsStripAndNoneOfItsOwnUnderTheContent() {
        let layout = makeLayout()
        let (region, terminalBody, _) = makeRegion(in: layout)

        let strip = washes(directlyIn: region)
        XCTAssertEqual(strip.count, 1, "the strip's wash is the region's only: each pane body carries its own")
        XCTAssertTrue(region.subviews.first === strip.first, "behind the strip")
        XCTAssertEqual(PaneWashView.kind(in: terminalBody), .terminal, "the body keeps its own wash")

        let stack = firstDescendant(of: NSStackView.self, in: region)!
        XCTAssertEqual(strip[0].frame.height, stack.frame.height, accuracy: 0.5, "the wash covers the strip, not the body")
        XCTAssertEqual(strip[0].frame.width, region.bounds.width, accuracy: 0.5, "the whole width of the strip")
        XCTAssertEqual(strip[0].frame.maxY, region.bounds.maxY, accuracy: 0.5, "from the top of the region")
        XCTAssertTrue(S.isClear(region.layer?.backgroundColor), "the region itself draws no second fill")
    }

    func testTheStripHasExactlyItsBodysTreatmentWithNoSeam() {
        let store = makeStore()
        let layout = makeLayout(store: store)
        let (region, terminalBody, documentBody) = makeRegion(in: layout)

        func fill(of body: NSView) -> CGColor? { body.subviews.compactMap { $0 as? PaneWashView }.first?.layer?.backgroundColor }
        let strip = washes(directlyIn: region)[0]

        XCTAssertEqual(strip.kind, .terminal)
        XCTAssertTrue(S.sameComponents(strip.layer?.backgroundColor, fill(of: terminalBody), accuracy: 1e-9),
                      "terminal tab: strip and body are one colour")

        region.selectTab("doc")
        XCTAssertEqual(strip.kind, .document)
        XCTAssertTrue(S.sameComponents(strip.layer?.backgroundColor, fill(of: documentBody), accuracy: 1e-9),
                      "document tab: strip and body are one colour")
        XCTAssertFalse(S.sameComponents(fill(of: terminalBody), fill(of: documentBody), accuracy: 1e-6),
                       "precondition: the two kinds are different colours, so the strip following the tab is observable")

        store.setPaneOpacity(0.5)
        XCTAssertTrue(S.sameComponents(strip.layer?.backgroundColor, fill(of: documentBody), accuracy: 1e-9),
                      "and they stay one colour as the setting changes")
    }

    func testSwitchingTheActiveTabChangesTheStripsKindToTheNewTabs() {
        let layout = makeLayout()
        let (region, _, _) = makeRegion(in: layout, activePaneId: "term")
        XCTAssertEqual(PaneWashView.kind(in: region), .terminal)

        region.selectTab("doc")
        XCTAssertEqual(PaneWashView.kind(in: region), .document)

        region.selectTab("term")
        XCTAssertEqual(PaneWashView.kind(in: region), .terminal)
    }

    func testATabWhoseBodyHasNoWashGetsADocumentStrip() {
        let layout = makeLayout()
        let (region, _, _) = makeRegion(in: layout, activePaneId: "doc", documentHasWash: false)
        XCTAssertEqual(PaneWashView.kind(in: region), .document)
        region.selectTab("term")
        XCTAssertEqual(PaneWashView.kind(in: region), .terminal)
    }

    func testUnselectedTabsAreClearAndTheSelectedTabKeepsItsFill() {
        let layout = makeLayout()
        let (region, _, _) = makeRegion(in: layout, activePaneId: "term")

        var buttons = stripButtons(region)
        XCTAssertEqual(buttons.count, 2)
        XCTAssertTrue(S.sameComponents(buttons[0].layer?.backgroundColor, Theme.bgBarActive.cgColor), "selected: Theme.bgBarActive")
        XCTAssertTrue(S.isClear(buttons[1].layer?.backgroundColor), "unselected: the strip's wash shows through")

        region.selectTab("doc")
        buttons = stripButtons(region)
        XCTAssertTrue(S.isClear(buttons[0].layer?.backgroundColor))
        XCTAssertTrue(S.sameComponents(buttons[1].layer?.backgroundColor, Theme.bgBarActive.cgColor))
    }

    // MARK: PaneWashAudit

    private final class Card: NSView {}

    private func root() -> NSView { NSView(frame: NSRect(x: 0, y: 0, width: 400, height: 300)) }

    private func opaqueLayerView(frame: NSRect, view: NSView? = nil) -> NSView {
        let v = view ?? NSView()
        v.frame = frame
        v.wantsLayer = true
        v.layer?.backgroundColor = NSColor(srgbRed: 0.1, green: 0.1, blue: 0.1, alpha: 1).cgColor
        return v
    }

    func testTheAuditFlagsAScrollViewThatDrawsItsBackground() {
        let root = root()
        let scroll = NSScrollView(frame: root.bounds)
        scroll.drawsBackground = true
        root.addSubview(scroll)

        XCTAssertTrue(PaneWashAudit.opaqueFills(in: root, ignoring: []).contains { $0 === scroll })
    }

    func testTheAuditDoesNotFlagAScrollViewThatDrawsNothing() {
        let root = root()
        let scroll = NSScrollView(frame: root.bounds)
        scroll.drawsBackground = false
        scroll.contentView.drawsBackground = false
        root.addSubview(scroll)

        XCTAssertEqual(PaneWashAudit.opaqueFills(in: root, ignoring: []).count, 0)
    }

    func testTheAuditFlagsATextViewThatDrawsItsBackground() {
        let root = root()
        let text = NSTextView(frame: root.bounds)
        text.drawsBackground = true
        root.addSubview(text)
        XCTAssertTrue(PaneWashAudit.opaqueFills(in: root, ignoring: []).contains { $0 === text })

        text.drawsBackground = false
        XCTAssertFalse(PaneWashAudit.opaqueFills(in: root, ignoring: []).contains { $0 === text })
    }

    func testTheAuditFlagsATableWithABackgroundColourAndNotOneWithNone() {
        let root = root()
        let table = NSTableView(frame: root.bounds)
        table.backgroundColor = NSColor(srgbRed: 0.1, green: 0.1, blue: 0.1, alpha: 1)
        root.addSubview(table)
        XCTAssertTrue(PaneWashAudit.opaqueFills(in: root, ignoring: []).contains { $0 === table })

        table.backgroundColor = .clear
        XCTAssertFalse(PaneWashAudit.opaqueFills(in: root, ignoring: []).contains { $0 === table })
    }

    func testTheAuditFlagsALargeOpaqueLayerFill() {
        let root = root()
        let big = opaqueLayerView(frame: root.bounds)
        root.addSubview(big)
        XCTAssertTrue(PaneWashAudit.opaqueFills(in: root, ignoring: []).contains { $0 === big })
    }

    func testTheAuditDoesNotFlagASmallFillATranslucentFillOrAClearView() {
        let root = root()
        let small = opaqueLayerView(frame: NSRect(x: 10, y: 10, width: 40, height: 20))
        let translucent = NSView(frame: root.bounds)
        translucent.wantsLayer = true
        translucent.layer?.backgroundColor = NSColor(srgbRed: 0.1, green: 0.1, blue: 0.1, alpha: 0.7).cgColor
        let clear = NSView(frame: root.bounds)
        clear.wantsLayer = true
        [small, translucent, clear].forEach(root.addSubview)

        XCTAssertEqual(PaneWashAudit.opaqueFills(in: root, ignoring: []).count, 0)
    }

    func testTheAuditHonoursTheMinimumAreaFraction() {
        let root = root()
        let quarter = opaqueLayerView(frame: NSRect(x: 0, y: 0, width: 200, height: 150))   // 25% of the root
        root.addSubview(quarter)

        XCTAssertFalse(PaneWashAudit.opaqueFills(in: root, ignoring: []).contains { $0 === quarter }, "under the default half")
        XCTAssertTrue(PaneWashAudit.opaqueFills(in: root, ignoring: [], minimumAreaFraction: 0.2).contains { $0 === quarter })
    }

    func testTheAuditSkipsAllowedClassesAndTheWashesThemselves() {
        let root = root()
        let card = opaqueLayerView(frame: root.bounds, view: Card())
        root.addSubview(card)
        XCTAssertTrue(PaneWashAudit.opaqueFills(in: root, ignoring: []).contains { $0 === card }, "precondition: flagged when not allowed")
        XCTAssertFalse(PaneWashAudit.opaqueFills(in: root, ignoring: [Card.self]).contains { $0 === card }, "cards keep their own fills")

        let washHost = NSView(frame: root.bounds)
        root.addSubview(washHost)
        let wash = PaneWashView.install(in: washHost, kind: .terminal)   // opaque outside a main window
        XCTAssertFalse(PaneWashAudit.opaqueFills(in: root, ignoring: [Card.self]).contains { $0 === wash })
    }
}
