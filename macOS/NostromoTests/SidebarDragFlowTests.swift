import XCTest
import AppKit
import ObjectiveC
import NostromoKit

// Mouse drag-to-reorder in the sidebar, through the real views. Most tests drive `TabBarView.drag` (the seam the
// gesture recognizer forwards to, in window coordinates); the ones about clicks send real mouse events through
// `window.sendEvent`. `SidebarDragFlowTests` is a `TabBarView` in an off-screen window (`FocusListSidebarRig`);
// `SidebarDragLayoutTests` is a whole `MainLayout`, for the panel, the keyboard and approval cards.

// MARK: - Shared helpers

/// A point in window coordinates, `fraction` of the way down a row or header, clear of its text. The list is
/// flipped: below 0.5 is the upper half.
private func sidebarDragPoint(_ view: NSView, _ fraction: CGFloat = 0.5) -> NSPoint {
    view.superview!.convert(NSPoint(x: view.frame.maxX - 30, y: view.frame.minY + view.frame.height * fraction), to: nil)
}

private func sidebarDragViews(in root: NSView) -> [NSView] {
    root.subviews.flatMap { [$0] + sidebarDragViews(in: $0) }
}

private func sidebarDragScrollView(_ tabBar: TabBarView) -> NSScrollView {
    sidebarDragViews(in: tabBar).compactMap { $0 as? NSScrollView }.first!
}

private var sidebarDragRebuilds: Int { RebuildCounters.snapshot["sidebarRebuilt"] ?? 0 }

/// Presses on `source`, moves past the threshold and on to `destination`. Does not release.
private func sidebarDragLift(_ tabBar: TabBarView, _ source: NSView, to destination: NSPoint,
                             file: StaticString = #filePath, line: UInt = #line) {
    let start = sidebarDragPoint(source)
    XCTAssertTrue(tabBar.drag.press(at: start), "something to drag", file: file, line: line)
    tabBar.drag.drag(to: NSPoint(x: start.x, y: start.y - 6))
    tabBar.drag.drag(to: destination)
    XCTAssertTrue(tabBar.drag.isDragging, "the drag is live", file: file, line: line)
}

/// Stands in for the app's key monitor, so a test can hand the drag's handler an event.
private final class SidebarDragMonitorSpy {
    private(set) var handler: ((NSEvent) -> NSEvent?)?
    private(set) var installed = 0
    private(set) var removed = 0

    func attach(to drag: SidebarDragController) {
        drag.installKeyMonitor = { handler in
            self.handler = handler
            self.installed += 1
            return self.installed
        }
        drag.removeKeyMonitor = { _ in
            self.removed += 1
            self.handler = nil
        }
    }
}

private extension XCTestCase {
    /// A test process that is never activated drops `sendEvent(mouseDown)` for a view that does not accept the
    /// first mouse, which a row does not. Lifted for the test's duration.
    func sidebarDragAcceptsFirstMouse() {
        let method = class_getInstanceMethod(NSView.self, #selector(NSView.acceptsFirstMouse(for:)))!
        let yes: @convention(block) (NSView, NSEvent?) -> Bool = { _, _ in true }
        let original = method_setImplementation(method, imp_implementationWithBlock(yes))
        addTeardownBlock { _ = method_setImplementation(method, original) }
    }

    func sidebarDragMouse(_ type: NSEvent.EventType, at point: NSPoint, in window: NSWindow) {
        window.sendEvent(GestureFixtures.mouse(type, in: window, at: point))
    }

    /// A drag made of real events.
    func sidebarDragRealGesture(from start: NSPoint, to end: NSPoint, in window: NSWindow) {
        sidebarDragMouse(.leftMouseDown, at: start, in: window)
        sidebarDragMouse(.leftMouseDragged, at: NSPoint(x: start.x, y: start.y - 6), in: window)
        sidebarDragMouse(.leftMouseDragged, at: end, in: window)
        sidebarDragMouse(.leftMouseUp, at: end, in: window)
    }
}

// MARK: - The list

final class SidebarDragFlowTests: MouseQueueTestCase {

    private typealias V = FocusListViewFixtures

    private var defaults: UserDefaults!

    private let nostromoScope = DropScope.focuses(sectionKey: FocusListOrder.sectionKey(org: "Carefeed", repo: "Nostromo"))

    override func setUp() {
        super.setUp()
        defaults = focusListDefaults().defaults
    }

    private func makeRig(_ focuses: [Focus] = V.all, store: FocusListOrganizationStore? = nil) -> FocusListSidebarRig {
        makeFocusListRig(store: store ?? FocusListOrganizationStore(defaults: defaults), focuses: focuses)
    }

    private func window(_ rig: FocusListSidebarRig) -> NSWindow { rig.tabBar.window! }

    private func drop(_ source: NSView, on destination: NSPoint, in rig: FocusListSidebarRig,
                      file: StaticString = #filePath, line: UInt = #line) {
        sidebarDragLift(rig.tabBar, source, to: destination, file: file, line: line)
        rig.tabBar.drag.release(at: destination)
        XCTAssertFalse(rig.tabBar.drag.isDragging, file: file, line: line)
    }

    private func assertShows(_ order: [String], in rig: FocusListSidebarRig,
                             file: StaticString = #filePath, line: UInt = #line) {
        waitUntil("expected \(order), shows \(rig.order)", file: file, line: line) { rig.order == order }
        flushMain(file: file, line: line)
        XCTAssertEqual(rig.order, order, file: file, line: line)
    }

    /// Nothing of a drag is left on screen.
    private func assertAtRest(_ rig: FocusListSidebarRig, file: StaticString = #filePath, line: UInt = #line) {
        let drag = rig.tabBar.drag
        XCTAssertFalse(drag.isDragging, file: file, line: line)
        XCTAssertNil(drag.currentTarget, file: file, line: line)
        XCTAssertNil(drag.insertionLine, file: file, line: line)
        XCTAssertNil(drag.overlay, file: file, line: line)
        XCTAssertTrue(rig.rows.allSatisfy { $0.alphaValue == 1 }, "every row is solid again", file: file, line: line)
    }

    private func actionNames(_ view: NSView) -> [String] {
        (view.accessibilityCustomActions() ?? []).map(\.name)
    }

    // MARK: Moving

    func testFL1b_1_draggingAFocusWithinItsRepoMovesItAndTheOrderLasts() throws {
        let rig = makeRig()

        drop(try rig.row("n-1"), on: sidebarDragPoint(try rig.row("n-3"), 0.75), in: rig)

        let moved = ["np-a", "np-b", "n-2", "n-3", "n-1", "solo", "z-1", "z-2"]
        assertShows(moved, in: rig)
        assertAtRest(rig)
        XCTAssertEqual(makeRig(store: FocusListOrganizationStore(defaults: defaults)).order, moved, "after a relaunch")

        rig.tabBar.setFocuses([])
        rig.tabBar.setFocuses(V.all)
        XCTAssertEqual(rig.order, moved, "after a rebuild")

        var renamed = V.all
        let index = try XCTUnwrap(renamed.firstIndex { $0.id == "n-1" })
        renamed[index].label = "Hotfix"
        rig.tabBar.setFocuses(renamed)
        XCTAssertEqual(try rig.row("n-1").displayOverride, "Hotfix", "precondition: rebuilt")
        XCTAssertEqual(rig.order, moved, "after a rename")

        drop(try rig.row("n-1"), on: sidebarDragPoint(try rig.row("n-2"), 0.25), in: rig)
        assertShows(V.todaysOrder, in: rig)
    }

    func testFL1b_1_draggingInTheNoRepoBlockMovesTheFocus() throws {
        let rig = makeRig()

        drop(try rig.row("np-b"), on: sidebarDragPoint(try rig.row("np-a"), 0.25), in: rig)

        assertShows(["np-b", "np-a", "n-1", "n-2", "n-3", "solo", "z-1", "z-2"], in: rig)
    }

    func testFL1b_2_draggingARepoHeaderMovesTheWholeGroupAndItLasts() throws {
        let rig = makeRig()

        drop(try rig.header("Nostromo"), on: sidebarDragPoint(try rig.row("z-2"), 0.75), in: rig)

        let moved = ["np-a", "np-b", "solo", "z-1", "z-2", "n-1", "n-2", "n-3"]
        assertShows(moved, in: rig)
        assertAtRest(rig)
        XCTAssertEqual(makeRig(store: FocusListOrganizationStore(defaults: defaults)).order, moved, "after a relaunch")
    }

    func testFL1b_2_draggingALoneRepoRowMovesItsGroupAndItLasts() throws {
        let rig = makeRig()

        drop(try rig.row("solo"), on: sidebarDragPoint(try rig.header("Nostromo"), 0.25), in: rig)

        let moved = ["np-a", "np-b", "solo", "n-1", "n-2", "n-3", "z-1", "z-2"]
        assertShows(moved, in: rig)
        XCTAssertEqual(makeRig(store: FocusListOrganizationStore(defaults: defaults)).order, moved, "after a relaunch")
    }

    // MARK: Refusals

    func testFL1b_3_overAnotherGroupOrOrgThereIsNoLineAndReleasingChangesNothing() throws {
        let rig = makeRig()
        let source = try rig.row("n-1")
        let home = source.frame
        let elsewhere = [sidebarDragPoint(try rig.row("z-1")), sidebarDragPoint(try rig.header("Zed")),
                         sidebarDragPoint(try rig.row("solo")), sidebarDragPoint(try rig.row("huey"))]

        sidebarDragLift(rig.tabBar, source, to: sidebarDragPoint(try rig.row("n-3"), 0.75))
        XCTAssertNotNil(rig.tabBar.drag.insertionLine, "precondition: a legal place shows the line")
        XCTAssertLessThan(source.alphaValue, 1, "precondition: the dragged row is dimmed")

        for point in elsewhere {
            rig.tabBar.drag.drag(to: point)
            XCTAssertNil(rig.tabBar.drag.currentTarget, "\(point)")
            XCTAssertNil(rig.tabBar.drag.insertionLine, "\(point)")
        }
        rig.tabBar.drag.release(at: elsewhere[0])
        flushMain()

        assertAtRest(rig)
        XCTAssertEqual(rig.order, V.todaysOrder)
        XCTAssertEqual(try rig.row("n-1").frame, home, "back in place")
        XCTAssertTrue(rig.announcements.isEmpty, "\(rig.announcements)")
    }

    func testFL1b_4_pressingAndMovingOnABuiltInOrAnOrgHeaderStartsNoDrag() throws {
        let rig = makeRig()
        let orgHeader = sidebarDragScrollView(rig.tabBar).documentView!.convert(NSPoint(x: 60, y: 8), to: nil)
        let builtIns: [NSPoint] = try ["fred", "mother", "perri", "teri", "huey"].map { sidebarDragPoint(try rig.row($0)) }
        let places = builtIns + [orgHeader]
        let destination = sidebarDragPoint(try rig.row("np-b"), 0.75)

        for place in places {
            XCTAssertFalse(rig.tabBar.drag.press(at: place), "\(place)")
            rig.tabBar.drag.drag(to: destination)
            assertAtRest(rig)
            rig.tabBar.drag.release(at: destination)
        }
        flushMain()
        XCTAssertEqual(rig.order, V.todaysOrder)
        XCTAssertTrue(rig.announcements.isEmpty)
    }

    func testFL1b_4_draggingOverTheBuiltInsShowsNoLine() throws {
        let rig = makeRig()
        sidebarDragLift(rig.tabBar, try rig.row("np-b"), to: sidebarDragPoint(try rig.row("np-a"), 0.25))
        XCTAssertNotNil(rig.tabBar.drag.insertionLine, "precondition")

        for id in ["teri", "fred"] {
            rig.tabBar.drag.drag(to: sidebarDragPoint(try rig.row(id)))
            XCTAssertNil(rig.tabBar.drag.insertionLine, id)
        }
        rig.tabBar.drag.cancel()
    }

    // MARK: Clicks

    func testFL1b_5_aPressThatMovesUnderFourPointsSelectsLikeAClick() throws {
        sidebarDragAcceptsFirstMouse()
        let rig = makeRig()
        var switched: [String] = []
        rig.tabBar.onSwitch = { switched.append($0.id) }
        window(rig).makeKey()
        let point = sidebarDragPoint(try rig.row("n-2"))

        sidebarDragMouse(.leftMouseDown, at: point, in: window(rig))
        sidebarDragMouse(.leftMouseUp, at: point, in: window(rig))
        waitUntil("precondition: this harness can click a row") { switched == ["n-2"] }
        switched = []

        let nudged = NSPoint(x: point.x + 2, y: point.y - 2)
        sidebarDragMouse(.leftMouseDown, at: point, in: window(rig))
        sidebarDragMouse(.leftMouseDragged, at: nudged, in: window(rig))
        XCTAssertFalse(rig.tabBar.drag.isDragging)
        sidebarDragMouse(.leftMouseUp, at: nudged, in: window(rig))

        waitUntil("the nudged click never selected") { !switched.isEmpty }
        drainMain()
        XCTAssertEqual(switched, ["n-2"], "once")
        XCTAssertEqual(rig.order, V.todaysOrder)
        XCTAssertTrue(rig.announcements.isEmpty)
    }

    func testFL1b_5_releasingBelowTheThresholdMovesAndSaysNothing() throws {
        let rig = makeRig()
        let point = sidebarDragPoint(try rig.row("n-1"))
        let nudged = NSPoint(x: point.x, y: point.y - 3)

        XCTAssertTrue(rig.tabBar.drag.press(at: point))
        rig.tabBar.drag.drag(to: nudged)
        assertAtRest(rig)
        rig.tabBar.drag.release(at: nudged)
        flushMain()

        XCTAssertEqual(rig.order, V.todaysOrder)
        XCTAssertTrue(rig.announcements.isEmpty)
    }

    // MARK: Every way out removes the key monitor

    private enum Exit: CaseIterable {
        case drop, cancel, escape, releaseBesideTheList, releaseBelowTheList, windowResignsKey, menuOpens, listLeavesItsWindow
    }

    func testFL1b_6_everyWayOutEndsTheDragAndRemovesTheKeyMonitor() throws {
        for exit in Exit.allCases {
            let rig = makeRig(store: FocusListOrganizationStore(defaults: focusListDefaults().defaults))
            let host = window(rig)
            let drag = rig.tabBar.drag
            let spy = SidebarDragMonitorSpy()
            spy.attach(to: drag)
            let source = try rig.row("n-1")
            let destination = sidebarDragPoint(try rig.row("n-3"), 0.75)

            XCTAssertTrue(drag.press(at: sidebarDragPoint(source)), "\(exit)")
            XCTAssertFalse(drag.isKeyMonitorInstalled, "\(exit): a press is not yet a drag")
            drag.cancel()
            sidebarDragLift(rig.tabBar, source, to: destination)
            XCTAssertTrue(drag.isKeyMonitorInstalled, "\(exit)")
            XCTAssertEqual(spy.installed, 1, "\(exit)")

            switch exit {
            case .drop: drag.release(at: destination)
            case .cancel: drag.cancel()
            case .escape: XCTAssertNil(spy.handler?(GestureFixtures.key(in: host)), "Esc is consumed")
            // The last thing under the pointer was a legal place: releasing outside must still cancel.
            case .releaseBesideTheList: drag.release(at: NSPoint(x: destination.x + 600, y: destination.y))
            case .releaseBelowTheList: drag.release(at: NSPoint(x: destination.x, y: 10))   // on the "+" button
            case .windowResignsKey:
                NotificationCenter.default.post(name: NSWindow.didResignKeyNotification, object: host)
            case .menuOpens:
                NotificationCenter.default.post(name: NSMenu.didBeginTrackingNotification, object: NSMenu())
            case .listLeavesItsWindow: host.contentView = NSView()
            }

            waitUntil("\(exit): the monitor was never removed") { spy.removed == 1 }
            XCTAssertFalse(drag.isKeyMonitorInstalled, "\(exit)")
            XCTAssertEqual(spy.installed, 1, "\(exit)")
            let expected = exit == .drop ? ["np-a", "np-b", "n-2", "n-3", "n-1", "solo", "z-1", "z-2"] : V.todaysOrder
            assertShows(expected, in: rig)
            assertAtRest(rig)
        }
    }

    // MARK: Auto-scroll

    func testFL1b_7_holdingNearTheBottomScrollsAndADropAtTheEndLandsLast() throws {
        let long = (1 ... 20).map { i -> Focus in
            let n = String(format: "%02d", i)
            return FocusListFixtures.focus("l-\(n)", "a\(n)", "long")
        }
        let ids = long.map(\.id)
        let rig = makeRig(Focus.builtIns + long)
        window(rig).setContentSize(NSSize(width: 240, height: 500))
        rig.layout()
        let clip = sidebarDragScrollView(rig.tabBar).contentView
        let last = try rig.row("l-20")
        XCTAssertGreaterThan(last.frame.maxY, clip.bounds.maxY, "precondition: the end of the section is out of sight")
        let start = clip.bounds.origin.y
        let visible = clip.convert(clip.bounds, to: nil)
        let nearBottom = NSPoint(x: visible.midX, y: visible.minY + 8)

        sidebarDragLift(rig.tabBar, try rig.row("l-01"), to: nearBottom)
        waitUntil("holding near the bottom never scrolled") { clip.bounds.origin.y > start }
        for _ in 0 ..< 2000 where clip.bounds.maxY < last.frame.maxY {
            rig.tabBar.drag.autoScrollTick()
        }
        XCTAssertGreaterThanOrEqual(clip.bounds.maxY, last.frame.maxY, "the end of the section came into view")

        let end = sidebarDragPoint(last, 0.75)
        rig.tabBar.drag.drag(to: end)
        rig.tabBar.drag.release(at: end)

        assertShows(Array(ids.dropFirst()) + ["l-01"], in: rig)
    }

    // MARK: Other windows

    func testFL1b_9_aDropInOneWindowShowsInTheOther() throws {
        let store = FocusListOrganizationStore(defaults: defaults)
        let first = makeRig(store: store)
        let second = makeRig(store: store)
        XCTAssertEqual(second.order, V.todaysOrder, "precondition")

        drop(try first.row("n-1"), on: sidebarDragPoint(try first.row("n-3"), 0.75), in: first)

        let moved = ["np-a", "np-b", "n-2", "n-3", "n-1", "solo", "z-1", "z-2"]
        waitUntil("the other window never followed: \(second.order)") { second.order == moved }
        flushMain()
        XCTAssertTrue(second.announcements.isEmpty, "only the window that moved speaks")
    }

    // MARK: Changes while dragging

    /// Nostromo with a fourth focus, so one can leave from above both neighbours aimed at.
    private var fourInNostromo: [Focus] { V.all + [FocusListFixtures.focus("n-4", "zoe", "nostromo")] }

    /// Drags n-4 to between n-2 and n-3, applies `change`, checks the drag did not notice, then drops.
    private func assertTheDragRidesOut(_ change: (FocusListSidebarRig) throws -> Void,
                                       countsRebuildsDuring: Bool = true, landsAs expected: [String],
                                       rig provided: FocusListSidebarRig? = nil,
                                       file: StaticString = #filePath, line: UInt = #line) throws {
        let rig = provided ?? makeRig(fourInNostromo)
        let source = try rig.row("n-4")
        let destination = sidebarDragPoint(try rig.row("n-3"), 0.25)
        let views = rig.rowViews
        let frames = views.map(\.frame)

        sidebarDragLift(rig.tabBar, source, to: destination, file: file, line: line)
        let aimed = DropTarget(scope: nostromoScope, index: 2)
        XCTAssertEqual(rig.tabBar.drag.currentTarget, aimed, "precondition", file: file, line: line)
        let insertion = try XCTUnwrap(rig.tabBar.drag.insertionLine, file: file, line: line)
        let insertionFrame = insertion.frame
        let before = sidebarDragRebuilds

        try change(rig)
        flushMain()
        flushMain()
        rig.layout()

        if countsRebuildsDuring {
            XCTAssertEqual(sidebarDragRebuilds, before, "no rebuild mid-drag", file: file, line: line)
        }
        XCTAssertTrue(views.allSatisfy { $0.superview != nil }, "the same row views", file: file, line: line)
        XCTAssertEqual(views.map(\.frame), frames, "where they were", file: file, line: line)
        XCTAssertTrue(rig.tabBar.drag.isDragging, "still live", file: file, line: line)
        XCTAssertEqual(rig.tabBar.drag.currentTarget, aimed, file: file, line: line)
        XCTAssertEqual(rig.tabBar.drag.insertionLine?.frame, insertionFrame, "the line has not moved", file: file, line: line)

        let beforeDrop = sidebarDragRebuilds
        rig.tabBar.drag.release(at: destination)
        assertShows(expected, in: rig, file: file, line: line)
        XCTAssertEqual(sidebarDragRebuilds - beforeDrop, 1, "exactly one rebuild after the drop", file: file, line: line)
    }

    func testFL1b_10_aFocusAddedMidDragWaitsForTheDropAndEndsUpLast() throws {
        let added = fourInNostromo + [FocusListFixtures.focus("n-0", "aaa", "nostromo")]
        try assertTheDragRidesOut({ $0.tabBar.setFocuses(added) },
                                  landsAs: ["np-a", "np-b", "n-1", "n-2", "n-4", "n-3", "n-0", "solo", "z-1", "z-2"])
    }

    func testFL1b_10_aLabelOrSummaryChangeMidDragWaitsForTheDrop() throws {
        var changed = fourInNostromo
        let second = try XCTUnwrap(changed.firstIndex { $0.id == "n-2" })
        let third = try XCTUnwrap(changed.firstIndex { $0.id == "n-3" })
        changed[second].label = "Renamed"
        changed[third].sessionSummary = "Looking at the logs"
        let rig = makeRig(fourInNostromo)

        try assertTheDragRidesOut({ $0.tabBar.setFocuses(changed) },
                                  landsAs: ["np-a", "np-b", "n-1", "n-2", "n-4", "n-3", "solo", "z-1", "z-2"], rig: rig)

        XCTAssertEqual(try rig.row("n-2").displayOverride, "Renamed", "the change shows after the drop")
    }

    func testFL1b_10_aPRLoadingMidDragWaitsForTheDrop() throws {
        try XCTSkipUnless(FocusStore.shared.focuses.contains { $0.sessionTag == "perri" },
                          "the Perri built-in is disabled here, so the store would not record its PR")
        let queue = AppStore.shared.perriQueue
        let clear = { AppStore.shared.applyForTesting(.perriState(tag: "perri", queue: queue, current: nil)) }
        clear()
        addTeardownBlock { clear() }
        let json: [String: Any] = [
            "pr_number": 4242, "repo": "Carefeed/admin-portal", "title": "Fix the thing", "author": "someone",
            "url": "https://example.test/pr/4242", "diff": "", "diff_too_large": false, "ci_checks": [[String: Any]](),
            "additions": 1, "deletions": 1, "changed_files": 1, "head_sha": "abc123",
        ]
        let detail = try JSONDecoder().decode(PRDetail.self, from: JSONSerialization.data(withJSONObject: json))
        let rig = makeRig(fourInNostromo)
        flushMain()
        XCTAssertEqual(try rig.row("perri").secondaryText, FocusPRLabel.noPR, "precondition")

        // Other sidebars left over from earlier tests also hear this publish, so rebuilds are not counted
        // during it: this sidebar's own row views must be untouched.
        try assertTheDragRidesOut({ _ in
            AppStore.shared.applyForTesting(.perriState(tag: "perri", queue: queue, current: detail))
            waitUntil("the store never took the PR") { AppStore.shared.perriDetailByTag["perri"] != nil }
        }, countsRebuildsDuring: false,
           landsAs: ["np-a", "np-b", "n-1", "n-2", "n-4", "n-3", "solo", "z-1", "z-2"], rig: rig)

        XCTAssertEqual(try rig.row("perri").secondaryText,
                       FocusPRLabel.secondary(repo: "Carefeed/admin-portal", number: 4242, fallback: nil))
    }

    func testFL1b_10_aFocusAboveTheDropPointLeavingMidDragKeepsTheSameNeighbours() throws {
        let remaining = fourInNostromo.filter { $0.id != "n-1" }
        try assertTheDragRidesOut({ $0.tabBar.setFocuses(remaining) },
                                  landsAs: ["np-a", "np-b", "n-2", "n-4", "n-3", "solo", "z-1", "z-2"])
    }

    func testFL1b_10_ifTheDraggedFocusLeavesMidDragTheDropDoesNothingAndSaysNothing() throws {
        let rig = makeRig(fourInNostromo)
        let destination = sidebarDragPoint(try rig.row("n-3"), 0.25)
        sidebarDragLift(rig.tabBar, try rig.row("n-4"), to: destination)

        rig.tabBar.setFocuses(V.all)
        flushMain()
        rig.tabBar.drag.release(at: destination)

        assertShows(V.todaysOrder, in: rig)
        assertAtRest(rig)
        XCTAssertTrue(rig.announcements.isEmpty, "\(rig.announcements)")
    }

    func testFL1b_11_barsAndAttentionChangeInPlaceMidDragAndNoRowMoves() throws {
        let rig = makeRig()
        let tag = { (id: String) in V.all.first { $0.id == id }!.sessionTag }
        let producer = "redd-sidebar-drag"
        let attentionKey = "redd-sidebar-drag-\(UUID().uuidString)"
        addTeardownBlock {
            AppStore.shared.needsYouCoordinator.setProducer(producer, items: [])
            AppStore.shared.clearAttention(key: attentionKey)
        }
        var activity: FocusActivityState = .none
        rig.tabBar.activityStateProvider = { _ in activity }
        rig.tabBar.refreshActivity()
        let dragged = try rig.row("n-1")
        let blocked = try rig.row("z-1")
        let flagged = try rig.row("n-3")
        let views = rig.rowViews
        let frames = views.map(\.frame)
        sidebarDragLift(rig.tabBar, dragged, to: sidebarDragPoint(flagged, 0.75))

        activity = .unread(count: 1)
        rig.tabBar.refreshActivity()
        AppStore.shared.raiseAttention(tag: tag("n-3"), key: attentionKey)
        AppStore.shared.needsYouCoordinator.setProducer(producer, items: [
            NeedsYouItem(id: "\(producer):a", source: .focus(tag("z-1")), reason: .approvalPending(2)),
        ])
        waitUntil("the changes never reached the rows mid-drag") { blocked.blocking == 2 && flagged.needsAttention }
        rig.layout()

        XCTAssertEqual(dragged.activityState, .unread(count: 1))
        XCTAssertTrue(views.allSatisfy { $0.superview != nil }, "the same row objects")
        XCTAssertEqual(views.map(\.frame), frames, "no row moved")
        XCTAssertTrue(rig.tabBar.drag.isDragging)
        XCTAssertLessThan(dragged.alphaValue, 1)
        rig.tabBar.drag.cancel()
    }

    // MARK: The line

    private func assertLine(x: CGFloat, atY y: CGFloat, in rig: FocusListSidebarRig,
                            file: StaticString = #filePath, line: UInt = #line) throws {
        window(rig).contentView?.layoutSubtreeIfNeeded()
        let document = try XCTUnwrap(sidebarDragScrollView(rig.tabBar).documentView, file: file, line: line)
        let insertion = try XCTUnwrap(rig.tabBar.drag.insertionLine, "a line", file: file, line: line)
        XCTAssertTrue(insertion.superview === document, "in the list", file: file, line: line)
        XCTAssertFalse(insertion.isHidden, file: file, line: line)
        XCTAssertEqual(insertion.frame.height, 2, accuracy: 0.5, file: file, line: line)
        XCTAssertEqual(insertion.frame.minX, x, accuracy: 0.5, "clear of the bar slots", file: file, line: line)
        XCTAssertEqual(insertion.frame.maxX, document.bounds.width - SidebarDragController.lineTrailingInset,
                       accuracy: 0.5, file: file, line: line)
        XCTAssertEqual(insertion.frame.midY, y, accuracy: 2, "at the gap", file: file, line: line)
    }

    func testFL1b_12_theLineIsTwoPointsClearOfTheBarsAndNoRowChangesHeight() throws {
        XCTAssertEqual(SidebarDragController.lineTrailingInset, 8)
        let rig = makeRig()
        let views = rig.rowViews
        let heights = views.map(\.frame.height)
        let n3 = try rig.row("n-3")

        sidebarDragLift(rig.tabBar, try rig.row("n-1"), to: sidebarDragPoint(n3, 0.25))
        try assertLine(x: NavTabItem.barsWidth + Theme.navChildIndent, atY: n3.frame.minY, in: rig)
        XCTAssertEqual(views.map(\.frame.height), heights)
        XCTAssertNotNil(rig.tabBar.drag.overlay, "something follows the pointer")
        rig.tabBar.drag.cancel()

        let z2 = try rig.row("z-2")
        sidebarDragLift(rig.tabBar, try rig.header("Nostromo"), to: sidebarDragPoint(z2, 0.75))
        try assertLine(x: NavTabItem.barsWidth, atY: z2.frame.maxY, in: rig)
        XCTAssertEqual(views.map(\.frame.height), heights)
        rig.tabBar.drag.cancel()
    }

    // MARK: VoiceOver

    func testFL1b_13_aMouseDropIsAnnouncedLikeAKeyboardMoveAndTheActionsRemain() throws {
        let rig = makeRig()

        drop(try rig.row("n-1"), on: sidebarDragPoint(try rig.row("n-3"), 0.75), in: rig)
        assertShows(["np-a", "np-b", "n-2", "n-3", "n-1", "solo", "z-1", "z-2"], in: rig)
        XCTAssertEqual(rig.announcements, ["Moved to 3 of 3 in Nostromo"])

        drop(try rig.header("Nostromo"), on: sidebarDragPoint(try rig.row("z-2"), 0.75), in: rig)
        assertShows(["np-a", "np-b", "solo", "z-1", "z-2", "n-2", "n-3", "n-1"], in: rig)
        XCTAssertEqual(rig.announcements, ["Moved to 3 of 3 in Nostromo", "Moved to 3 of 3 in Carefeed"])

        // Dropped where it already was: nothing to say.
        drop(try rig.row("np-a"), on: sidebarDragPoint(try rig.row("np-a"), 0.75), in: rig)
        flushMain()
        XCTAssertEqual(rig.announcements.count, 2, "\(rig.announcements)")

        for row in rig.rows where !row.focus.isBuiltIn {
            XCTAssertEqual(actionNames(row), ["Move Up", "Move Down"], row.focus.id)
        }
        for repo in ["Nostromo", "Zed"] {
            XCTAssertEqual(actionNames(try rig.header(repo)), ["Move Up", "Move Down"], repo)
        }
    }
}

// MARK: - In the window

final class SidebarDragLayoutTests: MouseQueueTestCase {

    private final class FixedWindow: NSWindow {
        override func constrainFrameRect(_ frameRect: NSRect, to screen: NSScreen?) -> NSRect { frameRect }
    }

    /// Plays the terminal: records the keys and cancels that reach it.
    private final class TerminalStandIn: NSTextView {
        private(set) var keyCodes: [UInt16] = []
        private(set) var cancels = 0
        override func keyDown(with event: NSEvent) { keyCodes.append(event.keyCode) }
        override func cancelOperation(_ sender: Any?) { cancels += 1 }
    }

    private final class ClickRecorder: NSView {
        var clicks: [NSEvent.EventType] = []
        override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
        override func mouseDown(with event: NSEvent) { clicks.append(event.type) }
        override func mouseUp(with event: NSEvent) { clicks.append(event.type) }
    }

    private struct Rig {
        let layout: MainLayout
        let window: NSWindow
        let tabBar: TabBarView
        let content: NSView
        let terminal: TerminalStandIn
        let approvals: ApprovalStore
    }

    // A and B share a repo; Z is alone in a repo that sorts after it.
    private let focusA = Focus(id: "drag-a", agentTag: "cody", projectPath: "/tmp/sidebar-drag-nonexistent/drag-test", isBuiltIn: false)
    private let focusB = Focus(id: "drag-b", agentTag: "dora", projectPath: "/tmp/sidebar-drag-nonexistent/drag-test", isBuiltIn: false)
    private let focusZ = Focus(id: "drag-z", agentTag: "cody", projectPath: "/tmp/sidebar-drag-nonexistent/zz-drag-other", isBuiltIn: false)

    private var focusStore: FocusStore!
    private var windows: [NSWindow] = []

    override func setUpWithError() throws {
        try super.setUpWithError()
        let dir = FileManager.default.temporaryDirectory
            .appendingPathComponent("SidebarDragLayoutTests-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: dir) }
        focusStore = FocusStore(storageURL: dir.appendingPathComponent("focuses.json"))
        for focus in [focusA, focusB, focusZ] { focusStore.add(focus) }
    }

    override func tearDown() {
        for w in windows { w.orderOut(nil); w.contentView = nil }
        windows = []
        super.tearDown()
    }

    /// The unpinned panel, open, with focus A shown and the keyboard in its stand-in terminal.
    private func makeRig() throws -> Rig {
        let uuid = "sidebar-drag-\(UUID().uuidString)"
        let activeKey = DisplayFocusKeys.activeTabKey(displayUUID: uuid)
        UserDefaults.standard.set(focusA.id, forKey: activeKey)
        addTeardownBlock { UserDefaults.standard.removeObject(forKey: activeKey) }

        let defaults = focusListDefaults().defaults
        SidebarPersistence.save(SidebarState(isOpen: false, isPinned: false), displayUUID: uuid, defaults: defaults)
        var env = SidebarController.Environment(defaults: defaults, reduceMotion: { true },
                                                reduceTransparency: { false }, increaseContrast: { false })
        let approvals = ApprovalRecorder().makeStore()
        env.approvals = approvals
        let layout = MainLayout(windowIndex: 0, displayUUID: uuid, focusStore: focusStore, sidebarEnvironment: env)
        let size = NSSize(width: 1440, height: 900)
        let window = FixedWindow(contentRect: NSRect(origin: NSPoint(x: 40, y: 40), size: size),
                                 styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.appearance = NSAppearance(named: .darkAqua)
        window.contentView = layout
        window.setContentSize(size)
        window.alphaValue = 0
        window.orderFront(nil)
        window.makeKey()
        windows.append(window)
        settle(layout)

        let tabBar = try XCTUnwrap(sidebarDragViews(in: layout).compactMap { $0 as? TabBarView }.first)
        waitUntil("the list never had its rows: \(tabBar.focusRowIds)") { tabBar.focusRowIds.contains("drag-z") }
        layout.sidebar.toggle()
        XCTAssertEqual(layout.sidebar.state.mode, .openUnpinned, "precondition")
        settle(layout)

        let container = try XCTUnwrap(layout.subviews.first { type(of: $0) == NSView.self && $0 !== layout.sidebar.container })
        let content = try XCTUnwrap(container.subviews.first { $0 is DynamicFocusView })
        let terminal = TerminalStandIn(frame: NSRect(x: 20, y: 20, width: 300, height: 40))
        content.addSubview(terminal)
        XCTAssertTrue(window.makeFirstResponder(terminal))
        XCTAssertEqual(shown(tabBar), ["drag-a", "drag-b", "drag-z"], "precondition")
        return Rig(layout: layout, window: window, tabBar: tabBar, content: content, terminal: terminal,
                   approvals: approvals)
    }

    private func settle(_ layout: MainLayout) {
        layout.needsLayout = true
        layout.layoutSubtreeIfNeeded()
    }

    /// The three dynamic focuses, in the order the list shows them.
    private func shown(_ tabBar: TabBarView) -> [String] {
        tabBar.focusRowIds.filter { $0.hasPrefix("drag-") }
    }

    private func item(_ focus: Focus, in rig: Rig) throws -> NavTabItem {
        settle(rig.layout)
        return try XCTUnwrap(sidebarDragViews(in: rig.tabBar).compactMap { $0 as? NavTabItem }
            .first { $0.focus.id == focus.id }, "row for \(focus.id)")
    }

    // MARK: Clicks and the keyboard

    func testFL1b_5_aCompletedDragWithRealEventsSelectsNothingAndLeavesTheKeyboardAlone() throws {
        sidebarDragAcceptsFirstMouse()
        let rig = try makeRig()
        let active = rig.tabBar.activeFocus?.id
        let responder = try XCTUnwrap(rig.window.firstResponder)

        sidebarDragRealGesture(from: sidebarDragPoint(try item(focusB, in: rig)),
                               to: sidebarDragPoint(try item(focusA, in: rig), 0.25), in: rig.window)

        waitUntil("real events never moved the row: \(shown(rig.tabBar))") {
            self.shown(rig.tabBar) == ["drag-b", "drag-a", "drag-z"]
        }
        drainMain()
        XCTAssertEqual(rig.layout.activeFocusTag, focusA.sessionTag, "the dragged row was not selected")
        XCTAssertEqual(rig.tabBar.activeFocus?.id, active)
        XCTAssertTrue(rig.window.firstResponder === responder, "the keyboard is where it was")
        XCTAssertTrue(rig.layout.sidebar.isOpen)
    }

    func testFL1b_6_escCancelsTheDragAndNeverReachesThePane() throws {
        let rig = try makeRig()
        let spy = SidebarDragMonitorSpy()
        spy.attach(to: rig.tabBar.drag)
        let escape = GestureFixtures.key(in: rig.window)
        rig.window.sendEvent(escape)
        XCTAssertEqual(rig.terminal.keyCodes, [53], "precondition: Esc would reach the pane")
        let destination = sidebarDragPoint(try item(focusB, in: rig), 0.75)
        sidebarDragLift(rig.tabBar, try item(focusA, in: rig), to: destination)
        let handler = try XCTUnwrap(spy.handler, "a key monitor while dragging")

        let letter = GestureFixtures.key(in: rig.window, characters: "a", keyCode: 0)
        XCTAssertTrue(handler(letter) === letter, "other keys pass through unchanged")
        XCTAssertTrue(rig.tabBar.drag.isDragging)

        let passed = handler(escape)
        if let passed { rig.window.sendEvent(passed) }   // what the app's event loop would do

        XCTAssertNil(passed, "consumed")
        XCTAssertEqual(rig.terminal.keyCodes, [53], "no second Esc")
        XCTAssertEqual(rig.terminal.cancels, 0)
        XCTAssertFalse(rig.tabBar.drag.isDragging)
        XCTAssertNil(rig.tabBar.drag.insertionLine)
        XCTAssertNil(rig.tabBar.drag.overlay)
        XCTAssertNil(spy.handler, "the monitor is gone")
        rig.tabBar.drag.release(at: destination)
        flushMain()
        XCTAssertEqual(shown(rig.tabBar), ["drag-a", "drag-b", "drag-z"], "nothing changed")
        XCTAssertTrue(rig.window.firstResponder === rig.terminal)
        XCTAssertTrue(rig.layout.sidebar.isOpen)
    }

    // MARK: The unpinned panel

    func testFL1b_8_aDropACancelAndAReleaseOutsideEachLeaveThePanelOpen() throws {
        let rig = try makeRig()
        let drag = rig.tabBar.drag
        XCTAssertFalse(rig.layout.sidebar.dragInProgress)

        var destination = sidebarDragPoint(try item(focusB, in: rig), 0.75)
        sidebarDragLift(rig.tabBar, try item(focusA, in: rig), to: destination)
        XCTAssertTrue(rig.layout.sidebar.dragInProgress)
        drag.release(at: destination)
        waitUntil("the drop never showed") { self.shown(rig.tabBar) == ["drag-b", "drag-a", "drag-z"] }
        flushMain()
        XCTAssertFalse(rig.layout.sidebar.dragInProgress)
        XCTAssertTrue(rig.layout.sidebar.isOpen, "after a drop")

        destination = sidebarDragPoint(try item(focusA, in: rig), 0.75)
        sidebarDragLift(rig.tabBar, try item(focusB, in: rig), to: destination)
        XCTAssertTrue(rig.layout.sidebar.dragInProgress)
        drag.cancel()
        flushMain()
        XCTAssertFalse(rig.layout.sidebar.dragInProgress)
        XCTAssertTrue(rig.layout.sidebar.isOpen, "after a cancel")

        sidebarDragLift(rig.tabBar, try item(focusB, in: rig), to: destination)
        drag.release(at: NSPoint(x: 900, y: 450))
        flushMain()
        XCTAssertFalse(rig.layout.sidebar.dragInProgress)
        XCTAssertTrue(rig.layout.sidebar.isOpen, "after a release outside")
        XCTAssertEqual(shown(rig.tabBar), ["drag-b", "drag-a", "drag-z"])
    }

    func testFL1b_8_aDragReleasedOverThePaneClicksNothingThere() throws {
        sidebarDragAcceptsFirstMouse()
        let rig = try makeRig()
        let recorder = ClickRecorder(frame: rig.content.bounds)
        recorder.autoresizingMask = [.width, .height]
        rig.content.addSubview(recorder)
        settle(rig.layout)
        let outside = recorder.convert(NSPoint(x: recorder.bounds.maxX - 100, y: recorder.bounds.midY), to: nil)
        sidebarDragMouse(.leftMouseDown, at: outside, in: rig.window)
        sidebarDragMouse(.leftMouseUp, at: outside, in: rig.window)
        XCTAssertEqual(recorder.clicks, [.leftMouseDown, .leftMouseUp], "precondition: a click there lands on it")
        recorder.clicks = []

        sidebarDragRealGesture(from: sidebarDragPoint(try item(focusA, in: rig)), to: outside, in: rig.window)
        drainMain()

        XCTAssertTrue(recorder.clicks.isEmpty, "event types \(recorder.clicks.map(\.rawValue))")
        XCTAssertFalse(rig.tabBar.drag.isDragging)
        XCTAssertTrue(rig.layout.sidebar.isOpen)
        XCTAssertEqual(shown(rig.tabBar), ["drag-a", "drag-b", "drag-z"])
        XCTAssertEqual(rig.layout.activeFocusTag, focusA.sessionTag)
    }

    // That a card arriving under the panel closes it when nothing is being dragged is
    // `SidebarLayoutTests.testACardThatAppearsUnderTheOpenPanelClosesItWithoutAnyLayoutFirst`.
    func testFL1b_8_anApprovalCardArrivingUnderThePanelMidDragDoesNotCloseIt() throws {
        let rig = try makeRig()
        let container = try XCTUnwrap(rig.content.superview)
        let host = ApprovalOverlayHost(tag: "cody-1", store: rig.approvals, windowID: { "w-test" },
                                       permit: ApprovalCardHarness.humanPermit, armDelay: 0,
                                       isOnScreen: { true }, reduceMotion: { true })
        host.frame = container.bounds
        host.autoresizingMask = [.width, .height]
        container.addSubview(host)
        let destination = sidebarDragPoint(try item(focusB, in: rig), 0.75)
        sidebarDragLift(rig.tabBar, try item(focusA, in: rig), to: destination)

        rig.approvals.handle(.request(try ApprovalTestRequests.simpleRm(id: "req-1", tag: "cody-1")))
        for _ in 0 ..< 3 { flushMain() }
        drainMain()
        settle(rig.layout)

        let card = try XCTUnwrap(host.card, "precondition: the card is showing")
        let cardRect = try XCTUnwrap(card.superview).convert(card.frame, to: rig.layout)
        XCTAssertTrue(SidebarOverlayPolicy.shouldYield(panelRect: rig.layout.sidebar.container.panelFrameInSuperview,
                                                       cards: [("req-1", cardRect)], seenAtOpen: []),
                      "precondition: it is under the panel")
        XCTAssertTrue(rig.layout.sidebar.isOpen, "the panel does not close under the pointer")
        XCTAssertTrue(rig.layout.sidebar.dragInProgress)
        XCTAssertTrue(rig.tabBar.drag.isDragging)

        rig.tabBar.drag.release(at: destination)
        XCTAssertFalse(rig.layout.sidebar.dragInProgress)
        waitUntil("the drop never showed") { self.shown(rig.tabBar) == ["drag-b", "drag-a", "drag-z"] }
        waitUntil("the card was never looked at after the drag") { !rig.layout.sidebar.isOpen }
    }
}
