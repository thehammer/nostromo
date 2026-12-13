import XCTest
import AppKit
import NostromoKit

// TabBarView is compiled into this target directly.
//
// "Keep Session Running" in a focus's context menu, and what the sidebar says about waiting starts:
//
//   - A dynamic focus's menu has the item, checked until the operator opts out, unchecked after. Built-in
//     rows have no menu at all.
//   - Against a daemon that never advertised `session_autostart_v1` the item is disabled and says why.
//   - Choosing it saves the opt-out to the focus store.
//   - One quiet footer line says how many starts wait and why; a row says when it is not kept running or
//     its start is deferred, in its tooltip.
//
// Every FocusStore is a throwaway file; the daemon's state is fed through `applyForTesting`; time is injected.

final class KeepSessionRunningMenuTests: XCTestCase {

    private var window: NSWindow!
    private var dir: URL!
    private var store: FocusStore!
    private var advertised = true

    private let fixedNow = Date(timeIntervalSince1970: 1_800_000_000)

    override func setUpWithError() throws {
        window = GestureFixtures.offscreenWindow(size: NSSize(width: 300, height: 500))
        dir = FileManager.default.temporaryDirectory.appendingPathComponent("keepmenu-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        store = FocusStore(storageURL: dir.appendingPathComponent("focuses.json"))
        advertised = true
    }

    override func tearDown() {
        AppStore.shared.daemonDisconnectedForTesting()   // clears the autostart state this file fed
        window.close()
        window = nil
        try? FileManager.default.removeItem(at: dir)
        super.tearDown()
    }

    // MARK: Rig

    private func dynamicFocus() -> Focus {
        Focus(id: "ABCDEF12-0000-4000-8000-000000000001", agentTag: "cody",
              projectPath: "/Users/hammer/Code/admin-portal", isBuiltIn: false, org: "Carefeed")
    }

    private func allViews(in v: NSView) -> [NSView] { [v] + v.subviews.flatMap(allViews(in:)) }
    private func rows(in v: NSView) -> [NavTabItem] { allViews(in: v).compactMap { $0 as? NavTabItem } }

    private func makeTabBar(_ focuses: [Focus]) -> TabBarView {
        let tabBar = TabBarView(frame: NSRect(x: 0, y: 0, width: 220, height: 400))
        tabBar.focusStore = store
        tabBar.daemonAdvertisesAutostart = { [unowned self] in self.advertised }
        tabBar.now = { [unowned self] in self.fixedNow }
        window.contentView!.addSubview(tabBar)
        tabBar.setFocuses(focuses)
        return tabBar
    }

    private func keepItem(in tabBar: TabBarView, of focus: Focus) throws -> NSMenuItem {
        let row = try XCTUnwrap(rows(in: tabBar).first { $0.focus.id == focus.id }, "the focus has a row")
        let menu = try XCTUnwrap(row.menu, "the focus has a context menu")
        return try XCTUnwrap(menu.items.first { $0.title == "Keep Session Running" }, "the menu has Keep Session Running")
    }

    /// The menu opening again, as AppKit does before showing it.
    private func reopen(_ tabBar: TabBarView, of focus: Focus) throws {
        let row = try XCTUnwrap(rows(in: tabBar).first { $0.focus.id == focus.id })
        let menu = try XCTUnwrap(row.menu)
        menu.delegate?.menuNeedsUpdate?(menu)
    }

    private func choose(_ item: NSMenuItem) throws {
        let target = try XCTUnwrap(item.target as? NSObject)
        _ = target.perform(try XCTUnwrap(item.action), with: item)
    }

    private func feed(waiting: AutostartWaiting?, entries: [AutostartEntry] = [], max: Int = 30) {
        AppStore.shared.applyForTesting(.sessionAutostartState(
            SessionAutostartState(max: max, staggerSecs: 3, waiting: waiting, entries: entries)))
        settle()
    }

    /// The tab bar follows `AppStore.autostart` on the next main-queue turn (a `@Published` sink fires before the value is set).
    private func settle() {
        // One `run(mode:before:)` can return after a single queued block, so pump until the deadline.
        let deadline = Date().addingTimeInterval(0.3)
        while Date() < deadline { RunLoop.main.run(mode: .default, before: Date(timeIntervalSinceNow: 0.02)) }
    }

    private func texts(in tabBar: TabBarView) -> [String] {
        allViews(in: tabBar).compactMap { ($0 as? NSTextField).flatMap { $0.isHidden ? nil : $0.stringValue } }
    }

    // MARK: The item

    func testADynamicFocusMenuOffersKeepSessionRunningCheckedByDefault() throws {
        let f = dynamicFocus(); store.add(f)
        let item = try keepItem(in: makeTabBar([f]), of: f)
        XCTAssertEqual(item.state, .on)
        XCTAssertTrue(item.isEnabled)
        XCTAssertNil(item.toolTip)
    }

    func testTheItemIsUncheckedOnceTheFocusIsOptedOut() throws {
        var f = dynamicFocus(); store.add(f)
        f.keepRunning = false
        store.setKeepRunning(false, for: f.id)
        let tabBar = makeTabBar([f])
        XCTAssertEqual(try keepItem(in: tabBar, of: f).state, .off)
    }

    func testTheCheckmarkFollowsTheStoreEachTimeTheMenuOpens() throws {
        let f = dynamicFocus(); store.add(f)
        let tabBar = makeTabBar([f])
        let item = try keepItem(in: tabBar, of: f)
        XCTAssertEqual(item.state, .on)

        store.setKeepRunning(false, for: f.id)
        try reopen(tabBar, of: f)
        XCTAssertEqual(item.state, .off)

        store.setKeepRunning(true, for: f.id)
        try reopen(tabBar, of: f)
        XCTAssertEqual(item.state, .on)
    }

    func testBuiltInRowsHaveNoMenu() throws {
        let builtIn = try XCTUnwrap(store.focuses.first { $0.isBuiltIn })
        let tabBar = makeTabBar([builtIn])
        let row = try XCTUnwrap(rows(in: tabBar).first { $0.focus.id == builtIn.id })
        XCTAssertNil(row.menu)
    }

    // MARK: Old daemon

    func testAgainstADaemonWithoutAutostartTheItemIsDisabledAndSaysWhy() throws {
        advertised = false
        let f = dynamicFocus(); store.add(f)
        let item = try keepItem(in: makeTabBar([f]), of: f)
        XCTAssertFalse(item.isEnabled)
        XCTAssertEqual(item.toolTip, "Needs a newer Nostromo daemon")
    }

    func testTheItemFollowsTheDaemonsAdvertisementEachTimeTheMenuOpens() throws {
        advertised = false
        let f = dynamicFocus(); store.add(f)
        let tabBar = makeTabBar([f])
        let item = try keepItem(in: tabBar, of: f)
        XCTAssertFalse(item.isEnabled)

        advertised = true
        try reopen(tabBar, of: f)
        XCTAssertTrue(item.isEnabled)
        XCTAssertNil(item.toolTip)
    }

    // MARK: Choosing it

    func testChoosingItOptsTheFocusOutAndChoosingItAgainKeepsItRunning() throws {
        let f = dynamicFocus(); store.add(f)
        let tabBar = makeTabBar([f])
        let item = try keepItem(in: tabBar, of: f)

        try choose(item)
        XCTAssertEqual(store.focuses.first { $0.id == f.id }?.keepRunning, false)
        try reopen(tabBar, of: f)
        XCTAssertEqual(item.state, .off)

        try choose(item)
        XCTAssertEqual(store.focuses.first { $0.id == f.id }?.keepRunning, true)
        try reopen(tabBar, of: f)
        XCTAssertEqual(item.state, .on)
    }

    func testTheOptOutIsOnDiskAfterChoosingIt() throws {
        let f = dynamicFocus(); store.add(f)
        try choose(try keepItem(in: makeTabBar([f]), of: f))
        let reloaded = FocusStore(storageURL: dir.appendingPathComponent("focuses.json"))
        XCTAssertEqual(reloaded.focuses.first { $0.id == f.id }?.keepRunning, false)
    }

    // MARK: Footer and row note

    func testTheFooterSaysHowManyStartsWaitAndWhy() {
        let f = dynamicFocus(); store.add(f)
        let tabBar = makeTabBar([f])
        XCTAssertFalse(texts(in: tabBar).contains { $0.contains("waiting to start") }, "nothing waits yet")

        feed(waiting: AutostartWaiting(count: 3, reason: .lowMemory))
        XCTAssertTrue(texts(in: tabBar).contains("3 focuses waiting to start: low memory"), "\(texts(in: tabBar))")

        feed(waiting: AutostartWaiting(count: 1, reason: .limit), max: 12)
        XCTAssertTrue(texts(in: tabBar).contains("1 focus waiting to start: limit of 12 reached"), "\(texts(in: tabBar))")
    }

    func testTheFooterGoesWhenNothingWaitsOrTheDaemonIsGone() {
        let f = dynamicFocus(); store.add(f)
        let tabBar = makeTabBar([f])
        feed(waiting: AutostartWaiting(count: 3, reason: .lowMemory))
        feed(waiting: nil)
        XCTAssertFalse(texts(in: tabBar).contains { $0.contains("waiting to start") })

        feed(waiting: AutostartWaiting(count: 3, reason: .lowMemory))
        AppStore.shared.daemonDisconnectedForTesting()
        settle()
        XCTAssertFalse(texts(in: tabBar).contains { $0.contains("waiting to start") })
    }

    func testADeferredFocusSaysSoInItsRowTooltip() throws {
        let f = dynamicFocus(); store.add(f)
        let tabBar = makeTabBar([f])
        feed(waiting: AutostartWaiting(count: 1, reason: .lowMemory), entries: [
            AutostartEntry(tag: f.sessionTag, eligible: true, lastOutcome: .deferredLowMemory)])
        let row = try XCTUnwrap(rows(in: tabBar).first { $0.focus.id == f.id })
        XCTAssertTrue(row.rowToolTip?.contains("Waiting to start: low memory") == true, "\(String(describing: row.rowToolTip))")
    }

    func testAnOptedOutFocusSaysSoInItsRowTooltipAndALaterKeepClearsIt() throws {
        let f = dynamicFocus(); store.add(f)
        let tabBar = makeTabBar([f])
        feed(waiting: nil)
        let item = try keepItem(in: tabBar, of: f)
        let row = try XCTUnwrap(rows(in: tabBar).first { $0.focus.id == f.id })
        XCTAssertFalse(row.rowToolTip?.contains("Not kept running") == true)

        try choose(item)
        XCTAssertTrue(row.rowToolTip?.contains("Not kept running") == true, "\(String(describing: row.rowToolTip))")

        try choose(item)
        XCTAssertFalse(row.rowToolTip?.contains("Not kept running") == true)
    }

    func testAHealthyFocusAddsNothingToItsRowTooltip() throws {
        let f = dynamicFocus(); store.add(f)
        let tabBar = makeTabBar([f])
        feed(waiting: nil, entries: [AutostartEntry(tag: f.sessionTag, eligible: true, lastOutcome: .started)])
        let row = try XCTUnwrap(rows(in: tabBar).first { $0.focus.id == f.id })
        for phrase in ["Not kept running", "Waiting to start", "Start failed", "keeps crashing", "Not started"] {
            XCTAssertFalse(row.rowToolTip?.contains(phrase) == true, phrase)
        }
    }
}
