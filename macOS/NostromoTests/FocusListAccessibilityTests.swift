import XCTest
import AppKit
import NostromoKit

// Reordering the sidebar without a mouse drag: the Move Up / Move Down VoiceOver actions on focus rows and
// repo headers, the header's context menu, and what is announced. A real `TabBarView` in an off-screen window,
// with a defaults-backed organisation store.

/// Carefeed only (plus the built-ins): two no-repo focuses, then the repos Nostromo (three focuses),
/// Solo Tool (one) and Zed (two).
enum FocusListViewFixtures {
    static var all: [Focus] {
        let focus = { (id: String, agent: String, repo: String?) in FocusListFixtures.focus(id, agent, repo) }
        return Focus.builtIns + [
            focus("np-a", "alpha", nil),
            focus("np-b", "beta", nil),
            focus("n-1", "claudia", "nostromo"),
            focus("n-2", "cody", "nostromo"),
            focus("n-3", "redd", "nostromo"),
            focus("solo", "cody", "solo-tool"),
            focus("z-1", "cody", "zed"),
            focus("z-2", "dora", "zed"),
        ]
    }

    static let todaysOrder = ["np-a", "np-b", "n-1", "n-2", "n-3", "solo", "z-1", "z-2"]
}

final class FocusListSidebarRig {

    private final class FixedWindow: NSWindow {
        override func constrainFrameRect(_ frameRect: NSRect, to screen: NSScreen?) -> NSRect { frameRect }
    }

    private final class Heard { var lines: [String] = [] }

    let tabBar: TabBarView
    private let window: NSWindow
    private let heard = Heard()

    /// Every move announcement this sidebar made, oldest first.
    var announcements: [String] { heard.lines }

    init(store: FocusListOrganizationStore, focuses: [Focus]) {
        _ = NSApplication.shared
        let size = NSSize(width: 240, height: 900)
        let bar = TabBarView(frame: NSRect(origin: .zero, size: size))
        bar.autoresizingMask = [.width, .height]
        let offscreen = FixedWindow(contentRect: NSRect(origin: NSPoint(x: 60, y: 60), size: size),
                                    styleMask: [.titled], backing: .buffered, defer: false)
        offscreen.isReleasedWhenClosed = false
        offscreen.appearance = NSAppearance(named: .darkAqua)
        offscreen.contentView = bar
        offscreen.alphaValue = 0
        offscreen.orderFront(nil)
        tabBar = bar
        window = offscreen
        tabBar.organizationStore = store
        tabBar.announce = { [heard] in heard.lines.append($0) }
        tabBar.setFocuses(focuses)
        layout()
    }

    func close() {
        window.orderOut(nil)
        window.contentView = nil
    }

    func layout() { window.contentView?.layoutSubtreeIfNeeded() }

    private func allViews(in root: NSView) -> [NSView] {
        root.subviews.flatMap { [$0] + allViews(in: $0) }
    }

    /// The focus rows, top to bottom as drawn.
    var rows: [NavTabItem] {
        layout()
        return allViews(in: tabBar).compactMap { $0 as? NavTabItem }.sorted { $0.frame.minY < $1.frame.minY }
    }

    /// Every view of the list: org headers, repo headers and rows.
    var rowViews: [NSView] {
        allViews(in: tabBar).compactMap { $0 as? NSScrollView }.first?.documentView?.subviews ?? []
    }

    /// The ids of the rows that can move, top to bottom.
    var order: [String] { rows.filter { !$0.focus.isBuiltIn }.map(\.focus.id) }

    func row(_ id: String, file: StaticString = #filePath, line: UInt = #line) throws -> NavTabItem {
        try XCTUnwrap(rows.first { $0.focus.id == id }, "row for \(id)", file: file, line: line)
    }

    /// The repo header, found the way VoiceOver would: by what it says.
    func header(_ repo: String, file: StaticString = #filePath, line: UInt = #line) throws -> NSView {
        layout()
        return try XCTUnwrap(allViews(in: tabBar).first { $0.accessibilityLabel()?.hasPrefix("\(repo), repository, ") == true },
                             "repo header for \(repo)", file: file, line: line)
    }
}

extension XCTestCase {
    /// A defaults suite that is removed when the test ends.
    func focusListDefaults() -> (defaults: UserDefaults, suite: String) {
        let suite = "FocusListTests-\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        addTeardownBlock { defaults.removePersistentDomain(forName: suite) }
        return (defaults, suite)
    }

    func makeFocusListRig(store: FocusListOrganizationStore, focuses: [Focus]) -> FocusListSidebarRig {
        let rig = FocusListSidebarRig(store: store, focuses: focuses)
        addTeardownBlock { rig.close() }
        return rig
    }
}

final class FocusListAccessibilityTests: XCTestCase {

    private typealias V = FocusListViewFixtures

    private var defaults: UserDefaults!

    override func setUp() {
        super.setUp()
        defaults = focusListDefaults().defaults
    }

    private func makeRig() -> FocusListSidebarRig {
        let rig = makeFocusListRig(store: FocusListOrganizationStore(defaults: defaults), focuses: V.all)
        XCTAssertEqual(rig.order, V.todaysOrder, "precondition: nothing saved yet looks like today")
        return rig
    }

    private func actionNames(_ view: NSView) -> [String] {
        (view.accessibilityCustomActions() ?? []).map(\.name)
    }

    private func perform(_ name: String, on view: NSView, file: StaticString = #filePath, line: UInt = #line) throws {
        let action = try XCTUnwrap((view.accessibilityCustomActions() ?? []).first { $0.name == name },
                                   "a \(name) action", file: file, line: line)
        if let handler = action.handler {
            _ = handler()
        } else {
            let target = try XCTUnwrap(action.target as? NSObject, file: file, line: line)
            _ = target.perform(try XCTUnwrap(action.selector, file: file, line: line))
        }
    }

    /// The header's context menu item, as it would be when the menu opens.
    private func menuItem(_ title: String, of view: NSView, file: StaticString = #filePath,
                          line: UInt = #line) throws -> NSMenuItem {
        let menu = try XCTUnwrap(view.menu, "a context menu", file: file, line: line)
        menu.delegate?.menuNeedsUpdate?(menu)
        menu.update()
        return try XCTUnwrap(menu.items.first { $0.title == title }, title, file: file, line: line)
    }

    private func choose(_ item: NSMenuItem) throws {
        let target = try XCTUnwrap(item.target as? NSObject)
        _ = target.perform(try XCTUnwrap(item.action), with: item)
    }

    /// Waits for the move to show, then lets any stray second announcement arrive.
    private func assertShows(_ order: [String], in rig: FocusListSidebarRig,
                             file: StaticString = #filePath, line: UInt = #line) {
        waitUntil("expected \(order), shows \(rig.order)", file: file, line: line) { rig.order == order }
        flushMain(file: file, line: line)
    }

    /// A new window over the same defaults, as after a relaunch.
    private func assertSaved(_ order: [String], file: StaticString = #filePath, line: UInt = #line) {
        let relaunched = makeFocusListRig(store: FocusListOrganizationStore(defaults: defaults), focuses: V.all)
        XCTAssertEqual(relaunched.order, order, "after a relaunch", file: file, line: line)
    }

    // MARK: Rows

    // FL1a-4, FL1a-10
    func testEveryRowButABuiltInOffersMoveUpAndMoveDown() throws {
        let rig = makeRig()
        let rows = rig.rows
        XCTAssertEqual(rows.filter(\.focus.isBuiltIn).count, Focus.builtIns.count, "precondition")

        for row in rows {
            if row.focus.isBuiltIn {
                XCTAssertFalse(actionNames(row).contains { $0.hasPrefix("Move") }, "\(row.focus.id) cannot move")
            } else {
                XCTAssertEqual(actionNames(row), ["Move Up", "Move Down"], row.focus.id)
            }
        }
    }

    // FL1a-2, FL1a-10
    func testARowsMoveDownActionMovesItAnnouncesItsNewPlaceAndPersists() throws {
        let rig = makeRig()

        try perform("Move Down", on: rig.row("n-1"))

        let once = ["np-a", "np-b", "n-2", "n-1", "n-3", "solo", "z-1", "z-2"]
        assertShows(once, in: rig)
        XCTAssertEqual(rig.announcements, ["Moved to 2 of 3 in Nostromo"])
        assertSaved(once)

        try perform("Move Down", on: rig.row("n-1"))

        assertShows(["np-a", "np-b", "n-2", "n-3", "n-1", "solo", "z-1", "z-2"], in: rig)
        XCTAssertEqual(rig.announcements, ["Moved to 2 of 3 in Nostromo", "Moved to 3 of 3 in Nostromo"])
    }

    func testAMoveInTheNoRepoBlockAnnouncesTheOrg() throws {
        let rig = makeRig()

        try perform("Move Down", on: rig.row("np-a"))

        assertShows(["np-b", "np-a", "n-1", "n-2", "n-3", "solo", "z-1", "z-2"], in: rig)
        XCTAssertEqual(rig.announcements, ["Moved to 2 of 2 in Carefeed"])
    }

    // FL1a-4, FL1a-9
    func testAtTheEndOfASectionOrOnABuiltInNothingMovesAndNothingIsSaid() throws {
        let rig = makeRig()

        try perform("Move Up", on: rig.row("np-a"))
        try perform("Move Up", on: rig.row("n-1"))
        try perform("Move Down", on: rig.row("n-3"))
        XCTAssertFalse(rig.tabBar.moveFocusRow(id: "z-2", by: 1))
        XCTAssertFalse(rig.tabBar.moveFocusRow(id: "mother", by: 1))
        flushMain()

        XCTAssertEqual(rig.order, V.todaysOrder)
        XCTAssertTrue(rig.announcements.isEmpty, "\(rig.announcements)")
    }

    // FL1a-3
    func testTheOnlyFocusOfARepoMovesItsWholeRepoGroup() throws {
        let rig = makeRig()

        try perform("Move Up", on: rig.row("solo"))

        let expected = ["np-a", "np-b", "solo", "n-1", "n-2", "n-3", "z-1", "z-2"]
        assertShows(expected, in: rig)
        XCTAssertEqual(rig.announcements, ["Moved to 1 of 3 in Carefeed"])
        assertSaved(expected)
    }

    // MARK: Repo headers

    // FL1a-10
    func testARepoHeaderIsAnElementThatNamesItsGroupAndOffersTheSameActions() throws {
        let rig = makeRig()

        for (repo, label) in [("Nostromo", "Nostromo, repository, 3 focuses"), ("Zed", "Zed, repository, 2 focuses")] {
            let header = try rig.header(repo)
            XCTAssertEqual(header.accessibilityLabel(), label)
            XCTAssertTrue(header.isAccessibilityElement(), repo)
            XCTAssertEqual(actionNames(header), ["Move Up", "Move Down"], repo)
        }
    }

    // FL1a-3
    func testAHeadersMoveDownActionMovesTheWholeGroupAndPersists() throws {
        let rig = makeRig()

        try perform("Move Down", on: rig.header("Nostromo"))

        let expected = ["np-a", "np-b", "solo", "n-1", "n-2", "n-3", "z-1", "z-2"]
        assertShows(expected, in: rig)
        XCTAssertEqual(rig.announcements, ["Moved to 2 of 3 in Carefeed"])
        assertSaved(expected)
    }

    // FL1a-3
    func testAHeadersContextMenuMovesTheGroupAndDisablesWhatCannotMove() throws {
        let rig = makeRig()
        XCTAssertFalse(try menuItem("Move Up", of: rig.header("Nostromo")).isEnabled, "already first")
        XCTAssertTrue(try menuItem("Move Down", of: rig.header("Nostromo")).isEnabled)
        XCTAssertTrue(try menuItem("Move Up", of: rig.header("Zed")).isEnabled)
        XCTAssertFalse(try menuItem("Move Down", of: rig.header("Zed")).isEnabled, "already last")

        try choose(menuItem("Move Down", of: rig.header("Nostromo")))

        let expected = ["np-a", "np-b", "solo", "n-1", "n-2", "n-3", "z-1", "z-2"]
        assertShows(expected, in: rig)
        XCTAssertEqual(rig.announcements, ["Moved to 2 of 3 in Carefeed"])
        XCTAssertTrue(try menuItem("Move Up", of: rig.header("Nostromo")).isEnabled, "in the middle now")
        XCTAssertTrue(try menuItem("Move Down", of: rig.header("Nostromo")).isEnabled)
        assertSaved(expected)
    }
}
