import XCTest
import AppKit
import Combine
import NostromoKit

// Where the operator's order is kept (FocusListOrganizationStore.swift), and what the sidebar does with it.
// Every store is backed by a throwaway defaults suite. The view tests use `FocusListSidebarRig`
// (FocusListAccessibilityTests.swift): a real `TabBarView` in an off-screen window.

final class FocusListOrganizationStoreTests: XCTestCase {

    private typealias F = FocusListFixtures

    /// Counts writes, so "nothing changed" can be told from "wrote the same bytes again".
    private final class CountingDefaults: UserDefaults {
        var writes = 0
        override func set(_ value: Any?, forKey defaultName: String) {
            writes += 1
            super.set(value, forKey: defaultName)
        }
    }

    private func countingDefaults() throws -> CountingDefaults {
        let suite = "FocusListOrganizationStoreTests-\(UUID().uuidString)"
        let defaults = try XCTUnwrap(CountingDefaults(suiteName: suite))
        addTeardownBlock { defaults.removePersistentDomain(forName: suite) }
        return defaults
    }

    private func saved(in defaults: UserDefaults) throws -> FocusListOrder {
        let data = try XCTUnwrap(defaults.data(forKey: FocusListOrganizationStore.byRepoKey), "JSON data under the key")
        return try JSONDecoder().decode(FocusListOrder.self, from: data)
    }

    func testReconcilingSeedsTheOrderAndSavesItAsJSONUnderItsKey() throws {
        XCTAssertEqual(FocusListOrganizationStore.byRepoKey, "nostromo.sidebar.organization.byRepo.v1")
        let defaults = try countingDefaults()
        let store = FocusListOrganizationStore(defaults: defaults)
        XCTAssertEqual(store.byRepo, .empty)

        let order = store.reconciled(with: F.all)

        XCTAssertEqual(order, F.seeded)
        XCTAssertEqual(store.byRepo, F.seeded)
        XCTAssertEqual(try saved(in: defaults), F.seeded)
    }

    func testReconcilingAnUnchangedListWritesAndPublishesNothing() throws {
        let defaults = try countingDefaults()
        let store = FocusListOrganizationStore(defaults: defaults)
        store.reconciled(with: F.all)
        XCTAssertGreaterThan(defaults.writes, 0, "precondition: the counter sees the store's writes")
        defaults.writes = 0
        var published = 0
        let subscription = store.$byRepo.dropFirst().sink { _ in published += 1 }
        defer { subscription.cancel() }

        for _ in 0 ..< 5 { store.reconciled(with: F.all) }

        XCTAssertEqual(defaults.writes, 0)
        XCTAssertEqual(published, 0, "a publish rebuilds every window's sidebar, which reconciles again")
    }

    func testAnEmptyFocusListNeverWipesTheSavedOrder() throws {
        let defaults = try countingDefaults()
        let store = FocusListOrganizationStore(defaults: defaults)
        store.reconciled(with: F.all)
        store.moveFocus(id: "ap-3", by: 1)
        let before = store.byRepo

        store.reconciled(with: [])

        XCTAssertEqual(store.byRepo, before)
        XCTAssertEqual(try saved(in: defaults), before)
    }

    // FL1a-2, FL1a-3
    func testMovedFocusesAndRepoGroupsSurviveARelaunch() throws {
        let defaults = try countingDefaults()
        let store = FocusListOrganizationStore(defaults: defaults)
        store.reconciled(with: F.all)

        XCTAssertEqual(store.moveFocus(id: "ap-3", by: 1), .moved(position: 2, of: 3, in: "Admin Portal"))
        XCTAssertEqual(store.moveRepoGroup(org: F.carefeed, repo: "Zed", toIndex: 0),
                       .moved(position: 1, of: 3, in: F.carefeed))
        XCTAssertEqual(store.moveFocus(id: "np-a", toIndex: 1), .moved(position: 2, of: 2, in: F.carefeed))
        XCTAssertEqual(store.moveRepoGroup(org: F.personal, repo: "Blog", by: 1),
                       .moved(position: 2, of: 2, in: F.personal))

        let relaunched = FocusListOrganizationStore(defaults: defaults)
        XCTAssertEqual(relaunched.byRepo, store.byRepo)
        let order = relaunched.reconciled(with: F.all)
        XCTAssertEqual(order.members[F.adminPortal], ["ap-1", "ap-3", "ap-2"])
        XCTAssertEqual(order.members[F.carefeedNoRepo], ["np-b", "np-a"])
        XCTAssertEqual(order.repoGroups[F.carefeed], ["Zed", "Admin Portal", "Nostromo"])
        XCTAssertEqual(order.repoGroups[F.personal], ["Side Project", "Blog"])
    }

    func testAMovePublishesTheNewOrderAndAMoveThatGoesNowhereDoesNot() throws {
        let defaults = try countingDefaults()
        let store = FocusListOrganizationStore(defaults: defaults)
        store.reconciled(with: F.all)
        var published: [FocusListOrder] = []
        let subscription = store.$byRepo.dropFirst().sink { published.append($0) }
        defer { subscription.cancel() }
        defaults.writes = 0

        XCTAssertEqual(store.moveFocus(id: "ap-3", by: -1), .atEdge)
        XCTAssertEqual(store.moveFocus(id: "mother", by: 1), .notMovable)
        XCTAssertEqual(published.count, 0)
        XCTAssertEqual(defaults.writes, 0)

        store.moveFocus(id: "ap-3", by: 1)
        XCTAssertEqual(published.count, 1)
        XCTAssertEqual(published.last, store.byRepo)
    }

    func testUnreadableSavedDataStartsFromNothing() throws {
        let defaults = try countingDefaults()
        defaults.set(Data("not json".utf8), forKey: FocusListOrganizationStore.byRepoKey)

        let store = FocusListOrganizationStore(defaults: defaults)

        XCTAssertEqual(store.byRepo, .empty)
        XCTAssertEqual(store.reconciled(with: F.all), F.seeded)
        XCTAssertEqual(try saved(in: defaults), F.seeded)
    }
}

// MARK: - The sidebar

final class FocusListSidebarUpdateTests: XCTestCase {

    private typealias V = FocusListViewFixtures

    // FL1a-7
    func testAMoveInOneWindowRebuildsTheOthers() throws {
        let store = FocusListOrganizationStore(defaults: focusListDefaults().defaults)
        let first = makeFocusListRig(store: store, focuses: V.all)
        let second = makeFocusListRig(store: store, focuses: V.all)
        XCTAssertEqual(second.order, V.todaysOrder, "precondition")

        XCTAssertTrue(first.tabBar.moveFocusRow(id: "n-1", by: 1))

        let expected = ["np-a", "np-b", "n-2", "n-1", "n-3", "solo", "z-1", "z-2"]
        waitUntil("the other window never rebuilt: \(second.order)") { second.order == expected }
        waitUntil("the acting window never rebuilt: \(first.order)") { first.order == expected }
        flushMain()
        XCTAssertTrue(second.announcements.isEmpty, "only the window that moved speaks")
    }

    // FL1a-5: the group was never moved, and "aaa" would sort first if it were sorted again.
    func testANewFocusLandsAtTheBottomOfItsGroupAndANewRepoBelowTheOthers() {
        let store = FocusListOrganizationStore(defaults: focusListDefaults().defaults)
        let rig = makeFocusListRig(store: store, focuses: V.all)

        rig.tabBar.setFocuses(V.all + [FocusListFixtures.focus("n-0", "aaa", "nostromo"),
                                       FocusListFixtures.focus("ap-0", "cody", "apples")])

        XCTAssertEqual(rig.order, ["np-a", "np-b", "n-1", "n-2", "n-3", "n-0", "solo", "z-1", "z-2", "ap-0"])
    }

    // FL1a-2
    func testTheOperatorsOrderSurvivesARebuildARenameAndAnEmptyList() throws {
        let store = FocusListOrganizationStore(defaults: focusListDefaults().defaults)
        let rig = makeFocusListRig(store: store, focuses: V.all)
        XCTAssertTrue(rig.tabBar.moveFocusRow(id: "n-1", by: 1))
        let expected = ["np-a", "np-b", "n-2", "n-1", "n-3", "solo", "z-1", "z-2"]
        waitUntil("the move never showed: \(rig.order)") { rig.order == expected }

        var renamed = V.all
        let index = try XCTUnwrap(renamed.firstIndex { $0.id == "n-1" })
        renamed[index].label = "Hotfix"
        rig.tabBar.setFocuses(renamed)
        XCTAssertEqual(try rig.row("n-1").displayOverride, "Hotfix", "precondition: the rows were rebuilt")
        XCTAssertEqual(rig.order, expected, "a rename moves nothing")

        rig.tabBar.setFocuses([])
        rig.tabBar.setFocuses(V.all)
        XCTAssertEqual(rig.order, expected, "the list going away and coming back keeps the order")
    }

    // FL1a-8
    func testStateChangesNeverMoveOrRebuildARowInAReorderedList() throws {
        let store = FocusListOrganizationStore(defaults: focusListDefaults().defaults)
        let rig = makeFocusListRig(store: store, focuses: V.all)
        XCTAssertTrue(rig.tabBar.moveFocusRow(id: "n-1", by: 1))
        let expected = ["np-a", "np-b", "n-2", "n-1", "n-3", "solo", "z-1", "z-2"]
        waitUntil("the move never showed: \(rig.order)") { rig.order == expected }
        flushMain()
        rig.layout()
        let views = rig.rowViews.map { ObjectIdentifier($0) }
        let frames = rig.rowViews.map(\.frame)

        let producer = "redd-focus-list"
        let attentionKey = "redd-focus-list-\(UUID().uuidString)"
        addTeardownBlock {
            AppStore.shared.needsYouCoordinator.setProducer(producer, items: [])
            AppStore.shared.clearAttention(key: attentionKey)
        }
        // Needs-you and attention are keyed by session tag, not by focus id.
        let tag = { (id: String) in V.all.first { $0.id == id }!.sessionTag }
        var activity: FocusActivityState = .none
        rig.tabBar.activityStateProvider = { _ in activity }
        activity = .problem(nil)
        rig.tabBar.refreshActivity()
        rig.tabBar.activeFocus = V.all.first { $0.id == "z-2" }
        AppStore.shared.raiseAttention(tag: tag("n-3"), key: attentionKey)
        AppStore.shared.needsYouCoordinator.setProducer(producer, items: [
            NeedsYouItem(id: "\(producer):a", source: .focus(tag("z-1")), reason: .approvalPending(2)),
            NeedsYouItem(id: "\(producer):b", source: .focus(tag("n-2")), reason: .trackerWaiting),
        ])

        waitUntil("the state changes never reached the rows") {
            guard let blocked = try? rig.row("z-1"), let waiting = try? rig.row("n-2"),
                  let flagged = try? rig.row("n-3") else { return false }
            return blocked.blocking == 2 && waiting.waiting == 1 && flagged.needsAttention
        }
        XCTAssertEqual(try rig.row("z-2").isActive, true)
        XCTAssertEqual(try rig.row("n-1").activityState, .problem(nil))

        let rebuilds = RebuildCounters.snapshot["sidebarRebuilt"]
        rig.tabBar.setFocuses(V.all)
        XCTAssertEqual(RebuildCounters.snapshot["sidebarRebuilt"], rebuilds, "the same list again rebuilds nothing")
        rig.layout()
        XCTAssertEqual(rig.order, expected)
        XCTAssertEqual(rig.rowViews.map { ObjectIdentifier($0) }, views, "the very same row views")
        XCTAssertEqual(rig.rowViews.map(\.frame), frames, "where they were")
    }
}
