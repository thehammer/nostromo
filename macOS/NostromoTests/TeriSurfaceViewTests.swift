import XCTest
import OSLog
import AppKit

// Slice T0: the Teri tabbed surface, its Todos tab, and the view state that
// survives a relaunch. Everything is headless: the real `TeriSurfaceView` goes
// into an offscreen window that is never shown, driven through its test-visible
// members and real key events. Nothing here asserts on pixels, and nothing
// waits a fixed time: state changes are polled for on the run loop.

// MARK: - Helpers

/// Pump the main run loop until `condition` holds (true) or `timeout` passes (false).
@discardableResult
private func waitUntil(_ timeout: TimeInterval = 5, _ condition: () -> Bool) -> Bool {
    let deadline = Date().addingTimeInterval(timeout)
    while !condition() {
        if Date() > deadline { return false }
        RunLoop.main.run(until: Date().addingTimeInterval(0.01))
    }
    return true
}

private func settle(_ seconds: TimeInterval = 0.1) {
    RunLoop.main.run(until: Date().addingTimeInterval(seconds))
}

private final class FrameLog {
    var frames: [WorkClientMessage] = []
    var detailRequests: [(requestId: String, itemId: String)] {
        frames.compactMap {
            if case .detailRequest(let r, let i) = $0 { return (r, i) }
            return nil
        }
    }
}

private final class FocusableView: NSView {
    override var acceptsFirstResponder: Bool { true }
}

private func keyEvent(_ chars: String, code: UInt16, window: NSWindow?,
                      flags: NSEvent.ModifierFlags = .command) -> NSEvent {
    NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: flags, timestamp: 0,
                     windowNumber: window?.windowNumber ?? 0, context: nil,
                     characters: chars, charactersIgnoringModifiers: chars,
                     isARepeat: false, keyCode: code)!
}

/// Two todos: a P1 that is long overdue and a P3 due far in the future, deliberately
/// seeded in the "wrong" order (the surface must sort).
private func seedTodos(_ store: WorkStore, state: SourceState = .fresh) {
    store.apply(snapshot: .todos, group: nil, items: [
        WorkTestSupport.todo(1, "Write the quarterly report", status: "open", priority: 3, due: "2099-12-31",
                             createdAt: "2026-10-01T08:00:00Z"),
        WorkTestSupport.todo(2, "Fix payment webhook", status: "in_progress", priority: 1, due: "2000-01-01",
                             createdAt: "2026-10-01T08:00:00Z", linked: ["CORE-1"],
                             searchText: "Fix payment webhook\nCheck the retry backoff."),
    ])
    store.apply(status: SourceStatus(source: .todos, state: state, count: 2))
}

private func comingSoon(_ source: WorkSource) -> SourceStatus {
    SourceStatus(source: source, state: .notConfigured, reason: "Coming soon")
}

// MARK: - Todos row content (pure)

final class TeriTodosRowContentTests: XCTestCase {
    private var calendar: Calendar = {
        var c = Calendar(identifier: .gregorian)
        c.timeZone = TimeZone(identifier: "UTC")!
        c.locale = Locale(identifier: "en_US_POSIX")
        return c
    }()
    /// Friday 9 October 2026, mid-afternoon UTC.
    private let now = ISO8601DateFormatter().date(from: "2026-10-09T15:00:00Z")!

    private func content(_ item: WorkItem) -> WorkRowContent {
        TeriTodosTab.rowContent(for: item, now: now, calendar: calendar)
    }

    func testPriorityIsShownAsTextNotColourAlone() {
        for p in 1...5 {
            XCTAssertEqual(content(WorkTestSupport.todo(p, "t", priority: p)).priorityText, "P\(p)")
        }
        XCTAssertNil(content(WorkTestSupport.todo(9, "t", priority: nil)).priorityText)
    }

    func testTheTitleIsShownVerbatim() {
        XCTAssertEqual(content(WorkTestSupport.todo(1, "Reply to Dana about café budget")).title,
                       "Reply to Dana about café budget")
    }

    func testAnOverdueTodoSaysHowManyDaysOverdue() {
        XCTAssertEqual(content(WorkTestSupport.todo(1, "t", due: "2026-10-07")).dueText, "Overdue by 2 days")
        XCTAssertTrue(content(WorkTestSupport.todo(1, "t", due: "2026-10-08")).dueText?.hasPrefix("Overdue by 1 day") ?? false)
    }

    func testATodoDueTodayIsDueToday() {
        XCTAssertEqual(content(WorkTestSupport.todo(1, "t", due: "2026-10-09")).dueText, "Due today")
    }

    func testATodoDueLaterThisWeekNamesTheWeekday() {
        XCTAssertEqual(content(WorkTestSupport.todo(1, "t", due: "2026-10-12")).dueText, "Due Mon")   // +3 days
        XCTAssertEqual(content(WorkTestSupport.todo(1, "t", due: "2026-10-13")).dueText, "Due Tue")   // +4 days
    }

    func testATodoDueFurtherOutShowsTheDate() {
        XCTAssertEqual(content(WorkTestSupport.todo(1, "t", due: "2026-10-29")).dueText, "Due Oct 29")
    }

    func testATodoWithNoDueDateHasNoDueText() {
        XCTAssertNil(content(WorkTestSupport.todo(1, "t", due: nil)).dueText)
    }

    func testStatusIsSpelledOutForBlockedAndInProgressTodos() {
        XCTAssertTrue(content(WorkTestSupport.todo(1, "t", status: "blocked")).statusText?.lowercased().contains("blocked") ?? false)
        XCTAssertTrue(content(WorkTestSupport.todo(1, "t", status: "in_progress")).statusText?.lowercased().contains("progress") ?? false)
    }

    func testTheAccessibilityLabelNamesTheSourceTypeTitlePriorityAndAge() {
        let item = WorkTestSupport.todo(1, "Fix payment webhook", priority: 1, due: "2026-10-12",
                                        createdAt: "2026-10-06T15:00:00Z")   // 3 days before `now`
        let label = content(item).accessibilityLabel

        XCTAssertTrue(label.contains("Todo"), label)
        XCTAssertTrue(label.contains("Fix payment webhook"), label)
        XCTAssertTrue(label.contains("P1") || label.lowercased().contains("priority 1"), label)
        XCTAssertTrue(label.contains("3 days"), "age comes from created_at: \(label)")
    }

    func testTheAgeFallsBackToUpdatedAtWhenThereIsNoCreatedAt() {
        let item = WorkTestSupport.todo(1, "Call the plumber", priority: 2, updatedAt: "2026-10-04T15:00:00Z")
        XCTAssertTrue(content(item).accessibilityLabel.contains("5 days"), content(item).accessibilityLabel)
    }

    func testAnItemWithNoDatesAndNoPriorityStillGetsAUsefulLabel() {
        let label = content(WorkTestSupport.todo(1, "Bare todo", priority: nil)).accessibilityLabel
        XCTAssertTrue(label.contains("Todo"))
        XCTAssertTrue(label.contains("Bare todo"))
    }
}

// MARK: - Tabs and persisted view state

final class TeriViewStateTests: XCTestCase {
    private var suites: [String] = []

    private func makeDefaults() -> UserDefaults {
        let name = "nostromo.tests.teriViewState.\(UUID().uuidString)"
        suites.append(name)
        return UserDefaults(suiteName: name)!
    }

    override func tearDown() {
        for name in suites { UserDefaults(suiteName: name)?.removePersistentDomain(forName: name) }
        suites.removeAll()
        super.tearDown()
    }

    // MARK: Tabs

    func testTabsAreInSurfaceOrderWithTheirTitlesAndSources() {
        XCTAssertEqual(TeriTab.allCases, [.picks, .todos, .jira, .sentry, .repoDocs, .standup])
        XCTAssertEqual(TeriTab.allCases.map(\.title), ["Picks", "Todos", "Jira", "Sentry", "Repo docs", "Stand-up"])
        XCTAssertNil(TeriTab.picks.source)
        XCTAssertEqual(TeriTab.todos.source, .todos)
        XCTAssertEqual(TeriTab.jira.source, .jira)
        XCTAssertEqual(TeriTab.sentry.source, .sentry)
        XCTAssertEqual(TeriTab.repoDocs.source, .repoDocs)
    }

    func testTabIdsAreTheDeepLinkIds() {
        XCTAssertEqual(TeriTab.allCases.map(\.rawValue), ["picks", "todos", "jira", "sentry", "repo_docs", "standup"])
    }

    // MARK: Round trip

    func testStateRoundTripsThroughAUserDefaultsSuite() {
        let defaults = makeDefaults()
        var state = TeriViewState()
        state.selectedTab = .jira
        state[.todos].filter.query = "café"
        state[.todos].filter.statuses = ["open", "blocked"]
        state[.todos].sort = .title
        state[.todos].selectedItemId = "todo:2"
        state[.repoDocs].collapsedGroups = ["alpha", "beta"]
        state[.repoDocs].filter.hasSeverity = true

        state.save(to: defaults)
        let loaded = TeriViewState.load(from: defaults)

        XCTAssertEqual(loaded, state)
        XCTAssertEqual(loaded.selectedTab, .jira)
        XCTAssertEqual(loaded[.todos].filter.query, "café")
        XCTAssertEqual(loaded[.todos].sort, .title)
        XCTAssertEqual(loaded[.todos].selectedItemId, "todo:2")
        XCTAssertEqual(loaded[.repoDocs].collapsedGroups, ["alpha", "beta"])
        XCTAssertEqual(loaded[.repoDocs].filter.hasSeverity, true)
    }

    func testAnUntouchedTabHasTheDefaultViewState() {
        let state = TeriViewState()
        XCTAssertNil(state.selectedTab)
        XCTAssertEqual(state[.todos], TeriTabViewState())
        XCTAssertEqual(state[.sentry].sort, .newest)
        XCTAssertEqual(state[.sentry].filter.assignees, ["me"], "Sentry starts on Mine")
        XCTAssertEqual(state[.sentry].filter.environments, [], "and on every environment")
        var mineOnly = WorkFilter(); mineOnly.assignees = ["me"]
        XCTAssertEqual(state[.sentry].filter, mineOnly, "nothing else is filtered; every other tab starts unfiltered")
        XCTAssertEqual(state[.jira].filter, WorkFilter())
        XCTAssertEqual(state[.repoDocs].filter, WorkFilter())
        XCTAssertTrue(state[.sentry].collapsedGroups.isEmpty)
        XCTAssertNil(state[.sentry].selectedItemId)
    }

    func testStateIsStoredUnderTheVersionedKeyAsJSONKeyedByTabName() throws {
        XCTAssertEqual(TeriViewState.defaultsKey, "nostromo.teri.viewState.v1")
        let defaults = makeDefaults()
        var state = TeriViewState()
        state.selectedTab = .repoDocs
        state[.repoDocs].sort = .oldest
        state.save(to: defaults)

        let data = try XCTUnwrap(defaults.data(forKey: TeriViewState.defaultsKey))
        let obj = try XCTUnwrap(try JSONSerialization.jsonObject(with: data) as? [String: Any])
        let tabs = try XCTUnwrap(obj["tabs"] as? [String: Any], "tabs is an object keyed by the tab's name")
        XCTAssertNotNil(tabs["repo_docs"])
    }

    func testMissingOrCorruptStoredStateGivesAnEmptyStateNotACrash() {
        let defaults = makeDefaults()
        XCTAssertEqual(TeriViewState.load(from: defaults), TeriViewState(), "nothing stored")

        defaults.set(Data([0xFF, 0x00, 0x13, 0x37]), forKey: TeriViewState.defaultsKey)
        XCTAssertEqual(TeriViewState.load(from: defaults), TeriViewState(), "garbage bytes")

        defaults.set("not even data", forKey: TeriViewState.defaultsKey)
        XCTAssertEqual(TeriViewState.load(from: defaults), TeriViewState(), "wrong type")

        defaults.set(Data(#"{"selectedTab": 12, "tabs": []}"#.utf8), forKey: TeriViewState.defaultsKey)
        XCTAssertEqual(TeriViewState.load(from: defaults), TeriViewState(), "valid JSON, wrong shape")
    }

    func testTabsFromANewerVersionAreIgnoredWithoutLosingTheKnownOnes() throws {
        let defaults = makeDefaults()
        var state = TeriViewState()
        state[.todos].selectedItemId = "todo:1"
        state.save(to: defaults)
        var obj = try XCTUnwrap(try JSONSerialization.jsonObject(
            with: try XCTUnwrap(defaults.data(forKey: TeriViewState.defaultsKey))) as? [String: Any])
        var tabs = try XCTUnwrap(obj["tabs"] as? [String: Any])
        tabs["a_tab_from_the_future"] = tabs["todos"]
        obj["tabs"] = tabs
        defaults.set(try JSONSerialization.data(withJSONObject: obj), forKey: TeriViewState.defaultsKey)

        XCTAssertEqual(TeriViewState.load(from: defaults)[.todos].selectedItemId, "todo:1")
    }

    // MARK: Store

    func testTheStoreStartsFromWhatWasPersisted() {
        let defaults = makeDefaults()
        var seeded = TeriViewState()
        seeded.selectedTab = .sentry
        seeded.save(to: defaults)

        XCTAssertEqual(TeriViewStateStore(defaults: defaults).state.selectedTab, .sentry)
    }

    func testAnUpdateIsVisibleAtOnceButPersistedOnlyOnFlushWhenTheDebounceIsLong() {
        let defaults = makeDefaults()
        let store = TeriViewStateStore(defaults: defaults, debounce: 60)

        store.update { $0.selectedTab = .jira; $0[.jira].filter.query = "crash" }

        XCTAssertEqual(store.state.selectedTab, .jira, "in memory immediately")
        XCTAssertEqual(store.state[.jira].filter.query, "crash")
        XCTAssertEqual(TeriViewState.load(from: defaults), TeriViewState(), "not written yet")

        store.flush()

        XCTAssertEqual(TeriViewState.load(from: defaults), store.state, "flush persists right now")
    }

    func testADebouncedUpdateEventuallyLandsInDefaults() {
        let defaults = makeDefaults()
        let store = TeriViewStateStore(defaults: defaults, debounce: 0.05)

        store.update { $0.selectedTab = .todos }
        store.update { $0[.todos].selectedItemId = "todo:9" }

        XCTAssertTrue(waitUntil { TeriViewState.load(from: defaults)[.todos].selectedItemId == "todo:9" },
                      "the debounced save never landed")
        XCTAssertEqual(TeriViewState.load(from: defaults).selectedTab, .todos, "both updates are in the saved state")
    }
}

// MARK: - The surface

final class TeriSurfaceViewTests: XCTestCase {
    private var suites: [String] = []

    override func tearDown() {
        for name in suites { UserDefaults(suiteName: name)?.removePersistentDomain(forName: name) }
        suites.removeAll()
        super.tearDown()
    }

    private struct Rig {
        let store: WorkStore
        let defaults: UserDefaults
        let center: NotificationCenter
        let window: RigWindow
        let surface: TeriSurfaceView
        let log: FrameLog
    }

    private func makeDefaults() -> UserDefaults {
        let name = "nostromo.tests.teriSurface.\(UUID().uuidString)"
        suites.append(name)
        return UserDefaults(suiteName: name)!
    }

    /// Name of the suite `makeDefaults()` handed out last.
    private var lastSuiteName: String { suites.last! }

    /// A real surface in an offscreen window. `seed` runs before the surface exists
    /// (the app-relaunch case: data already in the store when the view appears).
    private func makeRig(defaults: UserDefaults? = nil,
                         scheduler: WorkScheduler = .main,
                         size: NSSize = NSSize(width: 900, height: 700),
                         seed: (WorkStore) -> Void = { _ in }) -> Rig {
        let store = WorkStore()
        let log = FrameLog()
        store.sendFrame = { log.frames.append($0) }
        seed(store)
        let defaults = defaults ?? makeDefaults()
        let center = NotificationCenter()
        let window = makeRigWindow(self, size: size)
        let surface = TeriSurfaceView(store: store, defaults: defaults, center: center, scheduler: scheduler)
        surface.frame = window.contentView!.bounds
        surface.autoresizingMask = [.width, .height]
        window.contentView!.addSubview(surface)
        surface.layoutSubtreeIfNeeded()
        return Rig(store: store, defaults: defaults, center: center, window: window, surface: surface, log: log)
    }

    private func titles(_ rows: [WorkRowContent]) -> [String] { rows.map(\.title) }

    // MARK: Todos tab

    func testTheTodosTabShowsItsCountAndListsTheP1First() {
        let rig = makeRig(seed: { seedTodos($0) })
        rig.surface.select(.todos)

        XCTAssertEqual(rig.surface.selectedTab, .todos)
        XCTAssertEqual(rig.surface.tabButtonTitle(.todos), "Todos 2")
        XCTAssertTrue(waitUntil { rig.surface.rowTexts.count == 2 })
        let first = rig.surface.rowTexts[0]
        XCTAssertEqual(first.title, "Fix payment webhook", "P1 sorts above P3 even though it was seeded second")
        XCTAssertEqual(first.priorityText, "P1")
        XCTAssertNotNil(first.dueText)
        XCTAssertTrue(first.dueText?.hasPrefix("Overdue") ?? false, "due in 2000: \(String(describing: first.dueText))")
        XCTAssertTrue(first.accessibilityLabel.contains("Todo"))
        XCTAssertTrue(first.accessibilityLabel.contains("Fix payment webhook"))
        XCTAssertTrue(first.accessibilityLabel.contains("P1") || first.accessibilityLabel.lowercased().contains("priority 1"))
        XCTAssertEqual(rig.surface.rowTexts[1].priorityText, "P3")
        XCTAssertEqual(titles(rig.surface.rowTexts), ["Fix payment webhook", "Write the quarterly report"])
    }

    func testTodosArrivingAfterTheViewExistsAreShown() {
        let rig = makeRig()
        rig.surface.select(.todos)
        XCTAssertTrue(rig.surface.rowTexts.isEmpty)

        seedTodos(rig.store)

        XCTAssertTrue(waitUntil { rig.surface.rowTexts.count == 2 }, "the list follows the store")
        XCTAssertTrue(waitUntil { rig.surface.tabButtonTitle(.todos) == "Todos 2" })
    }

    // MARK: Source states

    private func rigWithTodosState(_ state: SourceState, reason: String? = nil, withItems: Bool = false) -> Rig {
        let rig = makeRig(seed: { store in
            if withItems { seedTodos(store) }
            store.apply(status: SourceStatus(source: .todos, state: state, reason: reason,
                                             count: withItems ? 2 : 0))
        })
        rig.surface.select(.todos)
        rig.surface.layoutSubtreeIfNeeded()
        return rig
    }

    private let failingStates: [SourceState] = [.loading, .notConfigured, .unauthenticated, .rateLimited, .error]

    func testEveryNonDataStateGivesTheTodosTabItsOwnDistinctTitleWord() {
        let words = failingStates.map { rigWithTodosState($0).surface.tabButtonTitle(.todos) }

        XCTAssertEqual(Set(words).count, failingStates.count, "each state needs its own word, got \(words)")
        for title in words {
            XCTAssertTrue(title.hasPrefix("Todos "), title)
            XCTAssertNotEqual(title, "Todos 0", "a broken source must not look like an empty list")
        }
    }

    func testEveryStateThatNeedsExplainingShowsItsOwnDistinctBanner() {
        let states: [SourceState] = [.loading, .stale, .notConfigured, .unauthenticated, .rateLimited, .error]
        let messages: [String] = states.map { state in
            let rig = rigWithTodosState(state, withItems: state == .stale)
            return rig.surface.visibleBannerMessage ?? "<no banner for \(state)>"
        }

        for (state, message) in zip(states, messages) {
            XCTAssertFalse(message.hasPrefix("<no banner"), message)
            XCTAssertFalse(message.isEmpty, "\(state)")
        }
        XCTAssertEqual(Set(messages).count, states.count, "banners must differ per state: \(messages)")
    }

    func testTheBannerRepeatsTheDaemonsPlainEnglishReason() {
        let rig = rigWithTodosState(.notConfigured, reason: "Teri's todo store ~/.teri/teri.db not found")
        XCTAssertTrue(rig.surface.visibleBannerMessage?.contains("teri.db") ?? false,
                      String(describing: rig.surface.visibleBannerMessage))
        let unauth = rigWithTodosState(.unauthenticated, reason: "Jira rejected the token (401)")
        XCTAssertTrue(unauth.surface.visibleBannerMessage?.contains("Jira rejected the token (401)") ?? false)
    }

    func testAnUnconfiguredOrFailedSourceNeverLooksLikeAnEmptyList() {
        for state in failingStates {
            let rig = rigWithTodosState(state)
            XCTAssertTrue(rig.surface.rowTexts.isEmpty, "\(state)")
            XCTAssertNotNil(rig.surface.visibleBannerMessage, "\(state) must explain itself")
            XCTAssertNil(rig.surface.emptyMessage, "\(state) must not claim there is simply nothing to do")
        }
    }

    func testAStaleSourceKeepsItsItemsAndSaysTheyAreStale() {
        let rig = rigWithTodosState(.stale, reason: "database is locked", withItems: true)

        XCTAssertTrue(waitUntil { rig.surface.rowTexts.count == 2 })
        XCTAssertNotNil(rig.surface.visibleBannerMessage)
        XCTAssertEqual(rig.surface.tabButtonTitle(.todos), "Todos 2")
    }

    func testAnEmptySourceHidesTheBannerAndSaysThereIsNothingToDo() {
        let rig = rigWithTodosState(.empty)

        XCTAssertNil(rig.surface.visibleBannerMessage)
        XCTAssertFalse(rig.surface.emptyMessage?.isEmpty ?? true, "a positive empty message")
        XCTAssertTrue(rig.surface.rowTexts.isEmpty)
        XCTAssertEqual(rig.surface.tabButtonTitle(.todos), "Todos 0")
    }

    func testAFreshSourceShowsNeitherBannerNorEmptyMessage() {
        let rig = rigWithTodosState(.fresh, withItems: true)

        XCTAssertTrue(waitUntil { rig.surface.rowTexts.count == 2 })
        XCTAssertNil(rig.surface.visibleBannerMessage)
        XCTAssertNil(rig.surface.emptyMessage)
    }

    func testBeforeTheDaemonHasReportedAnythingTheTabIsLoadingNotEmpty() {
        let rig = makeRig()
        rig.surface.select(.todos)

        XCTAssertNotNil(rig.surface.visibleBannerMessage)
        XCTAssertNil(rig.surface.emptyMessage)
    }

    func testSourcesNotBuiltYetSayComingSoonInTheirTabAndShowNoCount() {
        let rig = makeRig(seed: { store in
            store.apply(status: comingSoon(.jira))
            store.apply(status: comingSoon(.sentry))
            store.apply(status: comingSoon(.repoDocs))
        })

        for tab in [TeriTab.jira, .sentry, .repoDocs] {
            let title = rig.surface.tabButtonTitle(tab)
            XCTAssertTrue(title.hasPrefix(tab.title), title)
            XCTAssertTrue(title.contains("Coming soon"), title)
            XCTAssertNil(title.rangeOfCharacter(from: .decimalDigits), "no count on a source that does not exist yet: \(title)")
        }
        rig.surface.select(.jira)
        XCTAssertTrue(rig.surface.visibleBannerMessage?.contains("Coming soon") ?? false,
                      String(describing: rig.surface.visibleBannerMessage))
    }

    func testPicksIsComingSoonUntilPicksExist() {
        let rig = makeRig()
        XCTAssertNil(rig.store.picks)
        let title = rig.surface.tabButtonTitle(.picks)
        XCTAssertTrue(title.hasPrefix("Picks"), title)
        XCTAssertTrue(title.contains("Coming soon"), title)
        XCTAssertNil(title.rangeOfCharacter(from: .decimalDigits), title)
    }

    // MARK: Detail

    func testSelectingATodoAsksTheDaemonForItsDetailAndShowsTheAnswer() {
        let rig = makeRig(seed: { seedTodos($0) })
        rig.surface.select(.todos)
        XCTAssertTrue(waitUntil { rig.surface.rowTexts.count == 2 })
        rig.log.frames.removeAll()

        rig.surface.selectItem(id: "todo:2")

        XCTAssertEqual(rig.surface.selectedItemId, "todo:2")
        let requests = rig.log.detailRequests
        XCTAssertEqual(requests.map { $0.itemId }, ["todo:2"])
        XCTAssertNotEqual(rig.surface.detailTitle, "Fix payment webhook (detail)", "not shown before the daemon answers")

        rig.store.resolve(requestId: requests[0].requestId,
                          with: .detail(.ok(WorkTestSupport.makeDetail(itemId: "todo:2", title: "Fix payment webhook (detail)",
                                                                       markdown: "Check the retry backoff."))))

        XCTAssertTrue(waitUntil { rig.surface.detailTitle == "Fix payment webhook (detail)" },
                      "detailTitle: \(String(describing: rig.surface.detailTitle))")
    }

    func testALateAnswerForAnItemYouNavigatedAwayFromDoesNotReplaceTheCurrentDetail() throws {
        let rig = makeRig(seed: { seedTodos($0) })
        rig.surface.select(.todos)
        XCTAssertTrue(waitUntil { rig.surface.rowTexts.count == 2 })
        rig.log.frames.removeAll()

        rig.surface.selectItem(id: "todo:2")
        rig.surface.selectItem(id: "todo:1")
        let requests = rig.log.detailRequests
        let first = try XCTUnwrap(requests.first { $0.itemId == "todo:2" })
        let second = try XCTUnwrap(requests.last { $0.itemId == "todo:1" })

        rig.store.resolve(requestId: first.requestId,
                          with: .detail(.ok(WorkTestSupport.makeDetail(itemId: "todo:2", title: "Detail of two"))))
        settle()
        XCTAssertNotEqual(rig.surface.detailTitle, "Detail of two", "the user has moved on to todo:1")

        rig.store.resolve(requestId: second.requestId,
                          with: .detail(.ok(WorkTestSupport.makeDetail(itemId: "todo:1", title: "Detail of one"))))
        XCTAssertTrue(waitUntil { rig.surface.detailTitle == "Detail of one" })
        XCTAssertEqual(rig.surface.selectedItemId, "todo:1")
    }

    // MARK: View state

    func testSelectedTabSearchAndSelectionAreRestoredFromDefaults() {
        let defaults = makeDefaults()
        var saved = TeriViewState()
        saved.selectedTab = .todos
        saved[.todos].filter.query = "payment"
        saved[.todos].selectedItemId = "todo:2"
        saved.save(to: defaults)

        let rig = makeRig(defaults: defaults, seed: { seedTodos($0) })

        XCTAssertEqual(rig.surface.selectedTab, .todos)
        XCTAssertEqual(rig.surface.selectedItemId, "todo:2")
        XCTAssertTrue(waitUntil { rig.surface.rowTexts.count == 1 },
                      "the restored search narrows the list: \(titles(rig.surface.rowTexts))")
        XCTAssertEqual(titles(rig.surface.rowTexts), ["Fix payment webhook"])
    }

    func testAnotherTabCanBeTheRestoredOne() {
        let defaults = makeDefaults()
        var saved = TeriViewState()
        saved.selectedTab = .sentry
        saved.save(to: defaults)

        XCTAssertEqual(makeRig(defaults: defaults).surface.selectedTab, .sentry)
    }

    func testChangingTabAndSelectionIsPersistedAndRestoredByTheNextSurface() {
        let defaults = makeDefaults()
        let rig = makeRig(defaults: defaults, seed: { seedTodos($0) })

        rig.surface.select(.todos)
        XCTAssertTrue(waitUntil { rig.surface.rowTexts.count == 2 })
        rig.surface.selectItem(id: "todo:1")
        rig.surface.select(.jira)

        XCTAssertTrue(waitUntil(8) {
            let s = TeriViewState.load(from: defaults)
            return s.selectedTab == .jira && s[.todos].selectedItemId == "todo:1"
        }, "view state never reached UserDefaults: \(TeriViewState.load(from: defaults))")

        let next = makeRig(defaults: defaults, seed: { seedTodos($0) })
        XCTAssertEqual(next.surface.selectedTab, .jira)
        next.surface.select(.todos)
        XCTAssertEqual(next.surface.selectedItemId, "todo:1", "each tab remembers its own selection")
    }

    // MARK: Deep links

    func testADeepLinkSelectsTheNamedTab() {
        let rig = makeRig()
        rig.surface.select(.todos)

        FocusDeepLink.post(.teriTab("jira"), center: rig.center)
        XCTAssertTrue(waitUntil { rig.surface.selectedTab == .jira })

        FocusDeepLink.post(.teriTab("repo_docs"), center: rig.center)
        XCTAssertTrue(waitUntil { rig.surface.selectedTab == .repoDocs })
    }

    func testDeepLinksForOtherSurfacesOrUnknownTabsAreIgnored() {
        let rig = makeRig()
        rig.surface.select(.sentry)

        FocusDeepLink.post(.teriTab("no_such_tab"), center: rig.center)
        FocusDeepLink.post(.fredInbox, center: rig.center)
        settle()

        XCTAssertEqual(rig.surface.selectedTab, .sentry)
    }

    func testADeepLinkOnAnotherCenterDoesNotReachThisSurface() {
        let rig = makeRig()
        rig.surface.select(.sentry)
        FocusDeepLink.post(.teriTab("jira"), center: NotificationCenter())
        settle()
        XCTAssertEqual(rig.surface.selectedTab, .sentry)
    }

    // MARK: Disconnected

    func testLosingTheDaemonDimsEveryTabKeepsTheDataAndShowsOneBanner() {
        let rig = makeRig(seed: { seedTodos($0) })
        rig.surface.select(.todos)
        XCTAssertTrue(waitUntil { rig.surface.rowTexts.count == 2 })
        XCTAssertFalse(rig.surface.isDisconnectedBannerVisible)
        XCTAssertFalse(rig.surface.allTabsDimmed)

        rig.store.setConnected(false)

        XCTAssertTrue(waitUntil { rig.surface.isDisconnectedBannerVisible })
        XCTAssertTrue(rig.surface.allTabsDimmed)
        XCTAssertEqual(rig.surface.rowTexts.count, 2, "what was on screen stays on screen")
        XCTAssertEqual(rig.surface.tabButtonTitle(.todos), "Todos 2")

        rig.store.setConnected(true)

        XCTAssertTrue(waitUntil { !rig.surface.isDisconnectedBannerVisible })
        XCTAssertFalse(rig.surface.allTabsDimmed)
    }

    // MARK: Keyboard

    private func focusInside(_ rig: Rig) {
        let child = FocusableView()
        rig.surface.addSubview(child)
        XCTAssertTrue(rig.window.makeFirstResponder(child), "precondition: focus is inside the surface")
    }

    private let digitKeys: [(chars: String, code: UInt16, tab: TeriTab)] = [
        ("1", 18, .picks), ("2", 19, .todos), ("3", 20, .jira), ("4", 21, .sentry), ("5", 23, .repoDocs),
    ]

    func testCommandOneThroughFiveSwitchTabsWhileTheSurfaceHasFocus() {
        let rig = makeRig()
        focusInside(rig)
        rig.surface.select(.repoDocs)
        rig.surface.select(.sentry)   // so the first key changes the tab

        for key in digitKeys {
            let handled = rig.surface.performKeyEquivalent(with: keyEvent(key.chars, code: key.code, window: rig.window))
            XCTAssertTrue(handled, "cmd-\(key.chars) should be handled")
            XCTAssertEqual(rig.surface.selectedTab, key.tab, "cmd-\(key.chars)")
        }
    }

    func testCommandTwoSwitchesToTodosFromARestoredOtherTab() {
        let defaults = makeDefaults()
        var saved = TeriViewState()
        saved.selectedTab = .sentry
        saved.save(to: defaults)
        let rig = makeRig(defaults: defaults)
        focusInside(rig)
        XCTAssertEqual(rig.surface.selectedTab, .sentry)

        XCTAssertTrue(rig.surface.performKeyEquivalent(with: keyEvent("2", code: 19, window: rig.window)))

        XCTAssertEqual(rig.surface.selectedTab, .todos)
    }

    func testOtherKeysAreNotSwallowed() {
        let rig = makeRig()
        focusInside(rig)
        rig.surface.select(.sentry)

        XCTAssertFalse(rig.surface.performKeyEquivalent(with: keyEvent("2", code: 19, window: rig.window, flags: [])),
                       "a bare digit is typing, not a shortcut")
        XCTAssertFalse(rig.surface.performKeyEquivalent(with: keyEvent("7", code: 26, window: rig.window)),
                       "there is no seventh tab")
        XCTAssertFalse(rig.surface.performKeyEquivalent(with: keyEvent("2", code: 19, window: rig.window, flags: [.command, .shift])),
                       "cmd-shift-2 belongs to someone else")
        XCTAssertEqual(rig.surface.selectedTab, .sentry)
    }

    func testTheShortcutsAreIgnoredWhenFocusIsElsewhereInTheWindow() {
        let rig = makeRig()
        let elsewhere = FocusableView()
        rig.window.contentView!.addSubview(elsewhere)   // sibling of the surface, not inside it
        XCTAssertTrue(rig.window.makeFirstResponder(elsewhere))
        rig.surface.select(.sentry)

        XCTAssertFalse(rig.surface.performKeyEquivalent(with: keyEvent("2", code: 19, window: rig.window)))
        XCTAssertEqual(rig.surface.selectedTab, .sentry, "cmd-2 must not steal the key from another focus")
    }

    func testTheShortcutsAreIgnoredInAWindowThatIsNotKey() {
        let store = WorkStore()
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 600, height: 400),
                              styleMask: .borderless, backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        addTeardownBlock { window.close() }
        let surface = TeriSurfaceView(store: store, defaults: makeDefaults(), center: NotificationCenter())
        surface.frame = window.contentView!.bounds
        window.contentView!.addSubview(surface)
        let child = FocusableView()
        surface.addSubview(child)
        XCTAssertTrue(window.makeFirstResponder(child))
        XCTAssertFalse(window.isKeyWindow, "precondition: this window was never made key")
        surface.select(.sentry)

        XCTAssertFalse(surface.performKeyEquivalent(with: keyEvent("2", code: 19, window: window)))
        XCTAssertEqual(surface.selectedTab, .sentry)
    }

    func testCommandRRefreshesTheSelectedTabsSource() {
        let rig = makeRig()
        focusInside(rig)
        rig.surface.select(.jira)
        rig.log.frames.removeAll()

        XCTAssertTrue(rig.surface.performKeyEquivalent(with: keyEvent("r", code: 15, window: rig.window)))

        XCTAssertEqual(rig.log.frames, [.refresh(source: .jira, fred: false)])

        rig.surface.select(.todos)
        rig.log.frames.removeAll()
        XCTAssertTrue(rig.surface.performKeyEquivalent(with: keyEvent("r", code: 15, window: rig.window)))
        XCTAssertEqual(rig.log.frames, [.refresh(source: .todos, fred: false)])
    }

    // MARK: View state is never lost

    func testTheSurfaceSavesItsViewStateThroughTheInjectedScheduler() {
        let manual = ManualScheduler()
        let defaults = makeDefaults()
        let rig = makeRig(defaults: defaults, scheduler: manual.scheduler)

        rig.surface.select(.jira)

        XCTAssertNil(defaults.data(forKey: TeriViewState.defaultsKey), "nothing is written before the debounce runs")
        manual.fireAll()
        XCTAssertEqual(TeriViewState.load(from: defaults).selectedTab, .jira)
    }

    func testClosingTheSurfaceWithAChangeStillPendingDoesNotLoseIt() {
        let manual = ManualScheduler()
        let defaults = makeDefaults()
        let window = makeRigWindow(self)
        weak var weakSurface: TeriSurfaceView?

        autoreleasepool {
            let surface = TeriSurfaceView(store: WorkStore(), defaults: defaults, center: NotificationCenter(),
                                          scheduler: manual.scheduler)
            weakSurface = surface
            surface.frame = window.contentView!.bounds
            window.contentView!.addSubview(surface)
            surface.layoutSubtreeIfNeeded()
            surface.select(.jira)
            surface.selectItem(id: "jira:CORE-1")
            surface.removeFromSuperview()
        }
        // The scheduler never ran: only tearing the surface down can have saved it.

        XCTAssertNil(weakSurface, "precondition: the surface is gone")
        let loaded = TeriViewState.load(from: defaults)
        XCTAssertEqual(loaded.selectedTab, .jira, "the tab chosen just before closing was lost")
        XCTAssertEqual(loaded[.jira].selectedItemId, "jira:CORE-1", "the selection made just before closing was lost")
    }

    // MARK: Keyboard right after opening (no click)

    private func isInside(_ responder: NSResponder?, _ view: NSView) -> Bool {
        if let v = responder as? NSView, v.isDescendant(of: view) { return true }
        if let editor = responder as? NSTextView, editor.isFieldEditor, let owner = editor.delegate as? NSView {
            return owner.isDescendant(of: view)
        }
        return false
    }

    private func activeList(_ rig: Rig) -> WorkListView? {
        rigAllSubviews(of: rig.surface).compactMap { $0 as? WorkListView }.first
    }

    private func searchField(_ rig: Rig) -> NSSearchField? {
        rigAllSubviews(of: rig.surface).compactMap { $0 as? NSSearchField }.first
    }

    /// The list (its outline) is what has the keyboard.
    private func listHasFocus(_ rig: Rig) -> Bool {
        guard let list = activeList(rig), let outline = rig.window.firstResponder as? NSOutlineView else { return false }
        return outline.isDescendant(of: list)
    }

    private func searchHasFocus(_ rig: Rig) -> Bool {
        guard let field = searchField(rig) else { return false }
        let responder = rig.window.firstResponder
        return responder === field || (responder as? NSView)?.isDescendant(of: field) == true
            || (responder as? NSTextView)?.delegate === field
    }

    func testEveryTabLabelCarriesAnExplicitLegibleColour() {
        let rig = makeRig()

        for tab in TeriTab.allCases {
            guard let button = tabButton(rig, tab) else { return XCTFail("no button for \(tab.title)") }
            let colour = button.attributedTitle.attribute(.foregroundColor, at: 0, effectiveRange: nil) as? NSColor
            XCTAssertNotNil(colour, "\(tab.title): an unset label colour is what made unselected tabs vanish on a dark surface")
            rig.surface.select(tab)
            let selected = button.attributedTitle.attribute(.foregroundColor, at: 0, effectiveRange: nil) as? NSColor
            XCTAssertEqual(selected, NSColor.white, "\(tab.title): the selected tab is white on the accent fill")
        }
        rig.surface.select(.todos)
        for tab in TeriTab.allCases where tab != .todos {
            guard let button = tabButton(rig, tab) else { return XCTFail("no button for \(tab.title)") }
            let colour = button.attributedTitle.attribute(.foregroundColor, at: 0, effectiveRange: nil) as? NSColor
            XCTAssertEqual(colour, NSColor.labelColor, "\(tab.title): an unselected tab uses the adaptive label colour")
        }
    }

    private func tabButton(_ rig: Rig, _ tab: TeriTab) -> NSButton? {
        rigAllSubviews(of: rig.surface).compactMap { $0 as? NSButton }.first { $0.title.hasPrefix(tab.title) }
    }

    private func click(_ button: NSButton) {
        button.sendAction(button.action, to: button.target)
    }

    /// A rig whose surface has just been added to a key window; nothing clicked.
    private func openedRig(defaults: UserDefaults? = nil, seed: (WorkStore) -> Void = { _ in },
                           file: StaticString = #filePath, line: UInt = #line) -> Rig {
        let rig = makeRig(defaults: defaults, seed: seed)
        XCTAssertTrue(waitUntil(2) { self.listHasFocus(rig) },
                      "the list never took the keyboard; first responder is \(String(describing: rig.window.firstResponder))",
                      file: file, line: line)
        return rig
    }

    func testOpeningTheSurfaceGivesTheKeyboardToTheTabsListWithoutAClick() {
        let rig = makeRig(seed: { seedTodos($0) })

        XCTAssertTrue(waitUntil(2) { self.listHasFocus(rig) },
                      "first responder is \(String(describing: rig.window.firstResponder))")
        XCTAssertTrue(isInside(rig.window.firstResponder, rig.surface))
    }

    func testCommandTwoAndThreeSwitchTabsRightAfterOpening() {
        let defaults = makeDefaults()
        var saved = TeriViewState()
        saved.selectedTab = .sentry
        saved.save(to: defaults)
        let rig = openedRig(defaults: defaults)

        XCTAssertTrue(rig.surface.performKeyEquivalent(with: keyEvent("2", code: 19, window: rig.window)))
        XCTAssertEqual(rig.surface.selectedTab, .todos)

        XCTAssertTrue(rig.window.performKeyEquivalent(with: keyEvent("3", code: 20, window: rig.window)),
                      "the window routes the shortcut to the surface")
        XCTAssertEqual(rig.surface.selectedTab, .jira)
    }

    func testCommandFFocusesTheSearchFieldRightAfterOpening() {
        let rig = openedRig(seed: { seedTodos($0) })

        XCTAssertTrue(rig.surface.performKeyEquivalent(with: keyEvent("f", code: 3, window: rig.window)))

        XCTAssertTrue(searchHasFocus(rig), "first responder is \(String(describing: rig.window.firstResponder))")
        XCTAssertTrue(isInside(rig.window.firstResponder, rig.surface))
    }

    func testCommandRRefreshesTheVisibleSourceRightAfterOpening() {
        let rig = openedRig()
        rig.log.frames.removeAll()

        XCTAssertTrue(rig.surface.performKeyEquivalent(with: keyEvent("r", code: 15, window: rig.window)))

        XCTAssertEqual(rig.log.frames, [.refresh(source: rig.surface.selectedTab.source!, fred: false)])
    }

    func testCommandOOpensTheSelectedItemsLinkRightAfterOpening() throws {
        let rig = makeRig(seed: { store in
            store.apply(snapshot: .todos, group: nil, items: [
                WorkTestSupport.makeItem(["id": "todo:5", "source": "todos", "kind": "todo", "title": "Link me",
                                          "status": "open", "search_text": "Link me", "url": "https://example.com/x"]),
            ])
            store.apply(status: SourceStatus(source: .todos, state: .fresh, count: 1))
        })
        XCTAssertTrue(waitUntil(2) { self.listHasFocus(rig) }, "the list never took the keyboard")
        XCTAssertTrue(waitUntil { rig.surface.rowTexts.count == 1 })
        let detail = try XCTUnwrap(rigAllSubviews(of: rig.surface).compactMap { $0 as? WorkDetailView }.first)
        var opened: [URL] = []
        detail.opener = { if case .url(_, let url) = $0 { opened.append(url) } }
        rig.log.frames.removeAll()
        rig.surface.selectItem(id: "todo:5")
        let request = try XCTUnwrap(rig.log.detailRequests.first)
        rig.store.resolve(requestId: request.requestId,
                          with: .detail(.ok(WorkTestSupport.makeDetail(itemId: "todo:5", title: "Link me (detail)"))))
        XCTAssertTrue(waitUntil { rig.surface.detailTitle == "Link me (detail)" })

        XCTAssertTrue(rig.surface.performKeyEquivalent(with: keyEvent("o", code: 31, window: rig.window)))

        XCTAssertEqual(opened, [URL(string: "https://example.com/x")!])
    }

    /// Puts the keyboard in the current list the way a user's click would, independent of
    /// what the surface does by itself on opening.
    private func focusList(_ rig: Rig) throws {
        let outline = try XCTUnwrap(rigAllSubviews(of: rig.surface).compactMap { $0 as? NSOutlineView }.first)
        XCTAssertTrue(rig.window.makeFirstResponder(outline))
        XCTAssertTrue(listHasFocus(rig), "precondition: the list has the keyboard")
    }

    private func focusSearch(_ rig: Rig) throws {
        let field = try XCTUnwrap(searchField(rig))
        XCTAssertTrue(rig.window.makeFirstResponder(field))
        XCTAssertTrue(searchHasFocus(rig), "precondition: typing in the search field")
    }

    func testSwitchingTabsMovesTheKeyboardIntoTheNewTabsList() throws {
        let rig = makeRig()
        try focusList(rig)
        let todosList = activeList(rig)

        rig.surface.select(.jira)

        XCTAssertFalse(activeList(rig) === todosList, "precondition: Jira has its own list")
        XCTAssertTrue(waitUntil(2) { self.listHasFocus(rig) },
                      "first responder is \(String(describing: rig.window.firstResponder))")
    }

    func testClickingTheCurrentTabBringsTheKeyboardBackToItsList() throws {
        let rig = makeRig(seed: { seedTodos($0) })
        try focusSearch(rig)

        click(try XCTUnwrap(tabButton(rig, rig.surface.selectedTab)))

        XCTAssertTrue(waitUntil(2) { self.listHasFocus(rig) },
                      "first responder is \(String(describing: rig.window.firstResponder))")
    }

    func testClickingAnotherTabWhileTypingInTheSearchFieldMovesTheKeyboardToThatTabsList() throws {
        let rig = makeRig()
        try focusSearch(rig)
        let before = activeList(rig)

        click(try XCTUnwrap(tabButton(rig, .sentry)))

        XCTAssertEqual(rig.surface.selectedTab, .sentry)
        XCTAssertFalse(activeList(rig) === before)
        XCTAssertTrue(waitUntil(2) { self.listHasFocus(rig) },
                      "first responder is \(String(describing: rig.window.firstResponder))")
    }

    func testClickingAnotherTabFromTheListMovesTheKeyboardToThatTabsList() throws {
        let rig = makeRig()
        try focusList(rig)

        click(try XCTUnwrap(tabButton(rig, .jira)))

        XCTAssertEqual(rig.surface.selectedTab, .jira)
        XCTAssertTrue(waitUntil(2) { self.listHasFocus(rig) },
                      "first responder is \(String(describing: rig.window.firstResponder))")
    }

    func testOpeningTheSurfaceDoesNotStealFocusFromATextFieldElsewhereInTheWindow() {
        let window = makeRigWindow(self)
        let field = NSTextField(string: "half-typed reply")
        field.frame = NSRect(x: 0, y: 0, width: 300, height: 24)
        window.contentView!.addSubview(field)
        XCTAssertTrue(window.makeFirstResponder(field))
        XCTAssertNotNil(field.currentEditor(), "precondition: the field is being edited")

        let surface = TeriSurfaceView(store: WorkStore(), defaults: makeDefaults(), center: NotificationCenter())
        surface.frame = NSRect(x: 0, y: 30, width: 900, height: 600)
        window.contentView!.addSubview(surface)
        surface.layoutSubtreeIfNeeded()
        settle()

        XCTAssertTrue((window.firstResponder as? NSTextView)?.delegate === field,
                      "the surface took focus from the field: \(String(describing: window.firstResponder))")
    }

    func testOpeningTheSurfaceDoesNotStealFocusFromATextViewWithASelection() {
        let window = makeRigWindow(self)
        let textView = NSTextView(frame: NSRect(x: 0, y: 0, width: 300, height: 100))
        textView.string = "some notes worth keeping"
        textView.isEditable = true
        window.contentView!.addSubview(textView)
        XCTAssertTrue(window.makeFirstResponder(textView))
        textView.setSelectedRange(NSRange(location: 5, length: 5))

        let surface = TeriSurfaceView(store: WorkStore(), defaults: makeDefaults(), center: NotificationCenter())
        surface.frame = NSRect(x: 0, y: 110, width: 900, height: 500)
        window.contentView!.addSubview(surface)
        surface.layoutSubtreeIfNeeded()
        settle()

        XCTAssertTrue(window.firstResponder === textView, "first responder is \(String(describing: window.firstResponder))")
        XCTAssertEqual(textView.selectedRange(), NSRange(location: 5, length: 5))
    }

    // MARK: Split ratio

    private func splitView(_ rig: Rig) -> NSSplitView? {
        rigAllSubviews(of: rig.surface).compactMap { $0 as? NSSplitView }.first { $0.isVertical }
    }

    private func seedSplit(_ fraction: Double) -> UserDefaults {
        let defaults = makeDefaults()
        var saved = TeriViewState()
        saved.splitFraction = fraction
        saved.save(to: defaults)
        return defaults
    }

    func testTheListPaneComesBackAtTheSavedWidth() {
        let rig = makeRig(defaults: seedSplit(0.4), size: NSSize(width: 1000, height: 600))
        rig.surface.layoutSubtreeIfNeeded()

        _ = waitUntil { abs(rig.surface.listPaneFraction - 0.4) < 0.02 }

        XCTAssertEqual(Double(rig.surface.listPaneFraction), 0.4, accuracy: 0.02)
    }

    func testWithNothingRememberedAWideSurfaceGivesTheListTheDefaultFraction() {
        // The surface now spans the window above the chat: a wide, short area.
        let rig = makeRig(size: NSSize(width: 1400, height: 400))
        rig.surface.layoutSubtreeIfNeeded()

        _ = waitUntil { abs(rig.surface.listPaneFraction - TeriSurfaceView.defaultListFraction) < 0.02 }

        XCTAssertEqual(rig.surface.listPaneFraction, TeriSurfaceView.defaultListFraction, accuracy: 0.02)
    }

    func testAShortSurfaceKeepsItsTabStripAndAUsableListHeight() throws {
        let rig = makeRig(size: NSSize(width: 1200, height: 260))
        rig.surface.layoutSubtreeIfNeeded()
        let split = try XCTUnwrap(splitView(rig))
        split.layoutSubtreeIfNeeded()

        XCTAssertGreaterThanOrEqual(split.frame.height, TeriSurfaceView.minSplitHeight,
                                    "the list and detail keep a usable height")
        let tabTitles = Set(TeriTab.allCases.map(\.title))
        let buttons = rigAllSubviews(of: rig.surface).compactMap { $0 as? NSButton }
            .filter { button in tabTitles.contains { button.title.hasPrefix($0) } }
        XCTAssertEqual(buttons.count, TeriTab.allCases.count)
        for button in buttons {
            let frame = rig.surface.convert(button.bounds, from: button)
            XCTAssertTrue(rig.surface.bounds.contains(frame), "\(button.title) is clipped: \(frame)")
        }
    }

    // MARK: A surface shorter than its own minimum (a small window, or a big chat)

    private final class ConflictProbeView: NSView {}

    /// What AppKit logged, since `start`, about constraints it could not all satisfy that name `typeName`
    /// (the log is process-wide, so conflicts other tests caused are not this test's).
    private func unsatisfiableConstraintLogs(since start: Date, mentioning typeName: String) -> [String] {
        guard let store = try? OSLogStore(scope: .currentProcessIdentifier) else { return [] }
        let entries = (try? store.getEntries(at: store.position(date: start))) ?? AnySequence<OSLogEntry>([])
        return entries.compactMap { ($0 as? OSLogEntryLog)?.composedMessage }
            .filter { $0.contains("Unable to simultaneously satisfy constraints") && $0.contains(typeName) }
    }

    private func tabButtons(in surface: NSView) -> [NSButton] {
        let tabTitles = Set(TeriTab.allCases.map(\.title))
        return rigAllSubviews(of: surface).compactMap { $0 as? NSButton }
            .filter { button in tabTitles.contains { button.title.hasPrefix($0) } }
    }

    /// The probe above must be able to see a conflict, or "no conflict" below proves nothing.
    func testTheConflictProbeSeesAnUnsatisfiableRequiredConstraint() {
        let window = makeRigWindow(self, size: NSSize(width: 300, height: 100))
        let host = NSView(frame: window.contentView!.bounds)
        let child = ConflictProbeView()
        child.translatesAutoresizingMaskIntoConstraints = false
        host.addSubview(child)
        window.contentView!.addSubview(host)
        let start = Date()
        NSLayoutConstraint.activate([
            child.heightAnchor.constraint(equalToConstant: 40),
            child.heightAnchor.constraint(equalToConstant: 60),
            child.widthAnchor.constraint(equalToConstant: 10),
        ])
        host.layoutSubtreeIfNeeded()
        rigSettle(0.05)

        XCTAssertFalse(unsatisfiableConstraintLogs(since: start, mentioning: "ConflictProbeView").isEmpty,
                       "AppKit logs a required-constraint conflict")
    }

    func testASurfaceShorterThanTheStripPlusTheMinimumListHeightKeepsItsStripAndLetsTheMinimumYield() throws {
        let height: CGFloat = 120
        XCTAssertLessThan(height, 30 + TeriSurfaceView.minSplitHeight, "the surface is genuinely shorter than strip + minimum")
        // A host of exactly that height inside a roomy window: nothing lets the window grow to fit the surface.
        let window = makeRigWindow(self, size: NSSize(width: 1200, height: 600))
        let host = NSView(frame: NSRect(x: 0, y: 0, width: 1200, height: height))
        window.contentView!.addSubview(host)
        let start = Date()
        let surface = TeriSurfaceView(store: WorkStore(), defaults: makeDefaults(), center: NotificationCenter(), scheduler: .main)
        surface.frame = host.bounds
        surface.autoresizingMask = [.width, .height]
        host.addSubview(surface)
        surface.layoutSubtreeIfNeeded()
        rigSettle(0.05)
        let split = try XCTUnwrap(rigAllSubviews(of: surface).compactMap { $0 as? NSSplitView }.first { $0.isVertical })

        XCTAssertEqual(unsatisfiableConstraintLogs(since: start, mentioning: "TeriSurfaceView"), [],
                       "no constraint conflict at a short height")
        XCTAssertEqual(surface.frame.height, height, accuracy: 0.5)
        let splitFrame = surface.convert(split.bounds, from: split)
        XCTAssertLessThanOrEqual(splitFrame.maxY, surface.bounds.maxY + 0.5, "the list and detail do not spill out of the surface")
        XCTAssertGreaterThanOrEqual(splitFrame.minY, surface.bounds.minY - 0.5)
        XCTAssertGreaterThan(split.frame.height, 0, "the list and detail keep some height")
        let buttons = tabButtons(in: surface)
        XCTAssertEqual(buttons.count, TeriTab.allCases.count)
        for button in buttons {
            let frame = surface.convert(button.bounds, from: button)
            XCTAssertTrue(surface.bounds.contains(frame), "\(button.title) is clipped: \(frame) in \(surface.bounds)")
            XCTAssertFalse(frame.intersects(splitFrame), "\(button.title) is covered by the list: \(frame) vs \(splitFrame)")
        }
    }

    /// The surface as the Mac app hosts it: a Auto Layout-driven arranged subview of a split, above a chat
    /// that has a minimum height of its own, in a window shorter than both minimums together.
    func testInASmallWindowAboveAChatTheSurfaceKeepsItsStripAndNothingConflicts() throws {
        let window = makeRigWindow(self, size: NSSize(width: 900, height: 200))
        let outer = NSSplitView(frame: window.contentView!.bounds)
        outer.isVertical = false
        outer.dividerStyle = .thin
        outer.autoresizingMask = [.width, .height]
        let surface = TeriSurfaceView(store: WorkStore(), defaults: makeDefaults(), center: NotificationCenter(), scheduler: .main)
        surface.translatesAutoresizingMaskIntoConstraints = false
        let chat = NSView()
        chat.translatesAutoresizingMaskIntoConstraints = false
        chat.heightAnchor.constraint(greaterThanOrEqualToConstant: 60).isActive = true
        let start = Date()
        outer.addArrangedSubview(surface)
        outer.addArrangedSubview(chat)
        window.contentView!.addSubview(outer)
        outer.layoutSubtreeIfNeeded()
        outer.setPosition(outer.bounds.height * 0.68, ofDividerAt: 0)
        outer.layoutSubtreeIfNeeded()
        rigSettle(0.05)

        XCTAssertEqual(unsatisfiableConstraintLogs(since: start, mentioning: "TeriSurfaceView"), [],
                       "no constraint conflict in a small window")
        XCTAssertGreaterThan(surface.frame.height, 0)
        XCTAssertGreaterThan(chat.frame.height, 0)
        let buttons = tabButtons(in: surface)
        XCTAssertEqual(buttons.count, TeriTab.allCases.count)
        for button in buttons {
            let frame = surface.convert(button.bounds, from: button)
            XCTAssertTrue(surface.bounds.contains(frame), "\(button.title) is clipped: \(frame) in \(surface.bounds)")
        }
    }

    func testTheSplitIsRememberedInTheViewStateAndNotInAGlobalDefaultsKey() throws {
        func splitKeys() -> Set<String> {
            Set(UserDefaults.standard.dictionaryRepresentation().keys.filter { $0.hasPrefix("NSSplitView") })
        }
        let before = splitKeys()
        let manual = ManualScheduler()
        let defaults = seedSplit(0.4)
        let rig = makeRig(defaults: defaults, scheduler: manual.scheduler, size: NSSize(width: 1000, height: 600))
        rig.surface.layoutSubtreeIfNeeded()
        let split = try XCTUnwrap(splitView(rig))

        split.setPosition(600, ofDividerAt: 0)
        split.layoutSubtreeIfNeeded()
        rig.surface.dividerDragEnded()   // what the split view calls when the mouse is released
        manual.fireAll()

        XCTAssertEqual(splitKeys().subtracting(before), [], "AppKit's own split autosave is global; the fraction belongs in the view state")
        let domain = try XCTUnwrap(defaults.persistentDomain(forName: lastSuiteName))
        XCTAssertTrue(domain.keys.allSatisfy { $0.hasPrefix("nostromo.") }, "keys written: \(domain.keys)")
        let data = try XCTUnwrap(defaults.data(forKey: TeriViewState.defaultsKey))
        let obj = try XCTUnwrap(try JSONSerialization.jsonObject(with: data) as? [String: Any])
        XCTAssertEqual(obj["splitFraction"] as? Double ?? -1, 0.6, accuracy: 0.02,
                       "the dragged-to fraction is stored inside the view-state JSON")
    }

    func testDraggingTheDividerStoresTheNewFraction() throws {
        let manual = ManualScheduler()
        let defaults = seedSplit(0.4)
        let rig = makeRig(defaults: defaults, scheduler: manual.scheduler, size: NSSize(width: 1000, height: 600))
        rig.surface.layoutSubtreeIfNeeded()
        let split = try XCTUnwrap(splitView(rig))

        split.setPosition(600, ofDividerAt: 0)
        split.layoutSubtreeIfNeeded()
        let actual = split.arrangedSubviews[0].frame.width / split.bounds.width
        XCTAssertEqual(Double(actual), 0.6, accuracy: 0.02, "precondition: the divider really moved")
        rig.surface.dividerDragEnded()   // what the split view calls when the mouse is released
        manual.fireAll()

        let stored = try XCTUnwrap(TeriViewState.load(from: defaults).splitFraction)
        XCTAssertEqual(stored, 0.6, accuracy: 0.02)
    }

    func testResizingTheWindowDoesNotChangeTheRememberedFraction() throws {
        let manual = ManualScheduler()
        let defaults = seedSplit(0.4)
        let rig = makeRig(defaults: defaults, scheduler: manual.scheduler, size: NSSize(width: 1000, height: 600))
        rig.surface.layoutSubtreeIfNeeded()

        rig.window.setContentSize(NSSize(width: 1400, height: 600))
        rig.surface.layoutSubtreeIfNeeded()
        manual.fireAll()
        XCTAssertTrue(waitUntil { abs(rig.surface.listPaneFraction - 0.4) < 0.02 },
                      "the list keeps its proportion when the window grows: \(rig.surface.listPaneFraction)")

        let stored = try XCTUnwrap(TeriViewState.load(from: defaults).splitFraction)
        XCTAssertEqual(stored, 0.4, accuracy: 0.0001, "only dragging the divider changes the remembered width")
    }
}

// MARK: - Detail links (security edge cases)

/// Work item text is untrusted (a Jira description, a doc in a repo). Only web
/// links may ever be launched from the detail pane.
final class WorkDetailViewLinkSafetyTests: XCTestCase {
    private func detail(links: [(String, String)]) throws -> WorkItemDetail {
        let json: [String: Any] = [
            "item_id": "jira:X-1", "title": "T", "markdown": "[a](file:///Applications/Calculator.app)",
            "links": links.map { ["label": $0.0, "url": $0.1] },
        ]
        return try JSONDecoder().decode(WorkItemDetail.self, from: try JSONSerialization.data(withJSONObject: json))
    }

    func testOnlyWebLinksBecomeOpenTargets() throws {
        let d = try detail(links: [
            ("file", "file:///Applications/Calculator.app"), ("ssh", "ssh://host"), ("js", "javascript:alert(1)"),
            ("mail", "mailto:a@b.c"), ("ok", "https://example.com/browse/X-1"), ("plain http", "HTTP://example.com"),
        ])
        let targets = WorkDetailView.targets(for: .detail(d), item: nil)
        XCTAssertEqual(targets.map(\.label), ["ok", "plain http"])
    }

    func testAnItemUrlThatIsNotWebIsNotAnOpenTarget() {
        let item = WorkTestSupport.makeItem(["id": "jira:X-1", "source": "jira", "kind": "task", "title": "t",
                                             "url": "file:///etc/passwd"])
        XCTAssertTrue(WorkDetailView.targets(for: .none, item: item).isEmpty)
    }

    func testClickingALinkInTheBodyOpensWebLinksOnlyAndNeverFallsThrough() {
        let view = WorkDetailView(frame: NSRect(x: 0, y: 0, width: 400, height: 300))
        var opened: [URL] = []
        view.opener = { if case .url(_, let url) = $0 { opened.append(url) } }
        let text = NSTextView()

        XCTAssertTrue(view.textView(text, clickedOnLink: URL(string: "file:///Applications/Calculator.app")!, at: 0))
        XCTAssertTrue(view.textView(text, clickedOnLink: "x-apple.systempreferences:", at: 0))
        XCTAssertTrue(view.textView(text, clickedOnLink: URL(string: "https://example.com/a")!, at: 0))

        XCTAssertEqual(opened, [URL(string: "https://example.com/a")!], "only the web link was opened")
    }
}


// MARK: - "Open in…" says why it is disabled

final class WorkDetailOpenInTests: XCTestCase {
    private func makeView() -> WorkDetailView {
        WorkDetailView(frame: NSRect(x: 0, y: 0, width: 400, height: 300))
    }

    private func openPopup(_ view: WorkDetailView) -> NSPopUpButton {
        rigAllSubviews(of: view).compactMap { $0 as? NSPopUpButton }.first!
    }

    private func detail(links: [(String, String)] = []) throws -> WorkItemDetail {
        let json: [String: Any] = ["item_id": "todo:1", "title": "Fix payment webhook", "markdown": "Check the retry backoff.",
                                   "links": links.map { ["label": $0.0, "url": $0.1] }]
        return try JSONDecoder().decode(WorkItemDetail.self, from: try JSONSerialization.data(withJSONObject: json))
    }

    private let linkedTodo = WorkTestSupport.todo(1, "Fix payment webhook", linked: ["CORE-1"])

    func testALinkedJiraKeyWithNoLinkExplainsThatItCannotBeOpened() throws {
        let view = makeView()
        view.show(.detail(try detail()), item: linkedTodo)

        XCTAssertFalse(view.openPrimary(), "there is nothing to open")
        let reason = try XCTUnwrap(view.openDisabledReason, "a disabled Open in… must say why")
        XCTAssertTrue(reason.contains("CORE-1"), reason)
        XCTAssertTrue(reason.contains("Jira"), "name the missing Jira site: \(reason)")
        let popup = openPopup(view)
        XCTAssertFalse(popup.isEnabled)
        XCTAssertEqual(popup.toolTip, reason, "the tooltip is the reason")
    }

    func testAnItemWithAWebLinkCanBeOpenedAndNeedsNoExplanation() throws {
        let view = makeView()
        view.show(.detail(try detail(links: [("Runbook", "https://example.com/runbook")])), item: linkedTodo)

        XCTAssertNil(view.openDisabledReason)
        let popup = openPopup(view)
        XCTAssertTrue(popup.isEnabled)
        XCTAssertTrue(popup.toolTip?.isEmpty ?? true, "no tooltip while it works: \(String(describing: popup.toolTip))")
    }

    func testAnItemWithNothingToOpenAtAllSaysSo() throws {
        let view = makeView()
        view.show(.detail(try detail()), item: WorkTestSupport.todo(2, "Call the plumber"))

        XCTAssertFalse(view.openPrimary())
        let reason = try XCTUnwrap(view.openDisabledReason)
        XCTAssertFalse(reason.isEmpty)
        let popup = openPopup(view)
        XCTAssertFalse(popup.isEnabled)
        XCTAssertEqual(popup.toolTip, reason)
    }

    func testWhileTheDetailIsLoadingOpenInIsDisabledAndSaysWhy() throws {
        let view = makeView()
        view.show(.loading(title: "Fix payment webhook"), item: linkedTodo)

        XCTAssertFalse(view.openPrimary())
        let reason = try XCTUnwrap(view.openDisabledReason)
        XCTAssertFalse(reason.isEmpty)
        let popup = openPopup(view)
        XCTAssertFalse(popup.isEnabled)
        XCTAssertEqual(popup.toolTip, reason)
    }
}

// MARK: - Send to agent wiring (T5)

extension TeriSurfaceViewTests {
    private func sentTodo(kind: String, label: String, target: String) -> WorkItem {
        WorkTestSupport.makeItem([
            "id": "todo:9", "source": "todos", "kind": "todo", "title": "Ship the thing", "search_text": "Ship the thing",
            "status": "open", "priority": ["label": "P2", "rank": 2],
            "sent": [["kind": kind, "target_id": target, "label": label, "created_at": "2026-10-09T15:00:00Z"]],
        ])
    }

    func testCommandShiftSSendsTheSelectedRowAndNothingWhenNoRowIsSelected() {
        let rig = makeRig(seed: { seedTodos($0) })
        var sent: [String] = []
        rig.surface.onSendToAgent = { sent.append($0) }
        rig.surface.select(.todos)
        XCTAssertTrue(waitUntil { rig.surface.rowTexts.count == 2 })
        let child = FocusableView()
        rig.surface.addSubview(child)
        XCTAssertTrue(rig.window.makeFirstResponder(child))

        let shiftS = keyEvent("S", code: 1, window: rig.window, flags: [.command, .shift])
        XCTAssertFalse(rig.surface.sendSelectedToAgent(), "nothing selected yet")
        XCTAssertTrue(sent.isEmpty)

        rig.surface.selectItem(id: "todo:2")
        XCTAssertTrue(rig.surface.performKeyEquivalent(with: shiftS))
        XCTAssertEqual(sent, ["todo:2"])
    }

    func testPlainCommandSDoesNotSend() {
        let rig = makeRig(seed: { seedTodos($0) })
        var sent: [String] = []
        rig.surface.onSendToAgent = { sent.append($0) }
        rig.surface.select(.todos)
        XCTAssertTrue(waitUntil { rig.surface.rowTexts.count == 2 })
        rig.surface.selectItem(id: "todo:2")
        let child = FocusableView()
        rig.surface.addSubview(child)
        XCTAssertTrue(rig.window.makeFirstResponder(child))

        XCTAssertFalse(rig.surface.performKeyEquivalent(with: keyEvent("s", code: 1, window: rig.window)))
        XCTAssertTrue(sent.isEmpty)
    }

    func testARowShowsItsSentMarkerAndClickingItOpensTheTarget() {
        let rig = makeRig(seed: { store in
            store.apply(snapshot: .todos, group: nil, items: [self.sentTodo(kind: "focus", label: "Fix webhook", target: "claudia-fix-webhook")])
            store.apply(status: SourceStatus(source: .todos, state: .fresh, count: 1))
        })
        var opened: [SentMarker] = []
        rig.surface.onOpenSent = { opened.append($0) }
        rig.surface.select(.todos)

        XCTAssertTrue(waitUntil { rig.surface.rowTexts.first?.sentText == "sent to Fix webhook" })
        XCTAssertTrue(rig.surface.clickSentMarker(itemId: "todo:9"))
        XCTAssertEqual(opened.map(\.targetId), ["claudia-fix-webhook"])
    }

    func testAMotherJobMarkerSaysQueuedAsMotherJob() {
        let rig = makeRig(seed: { store in
            store.apply(snapshot: .todos, group: nil, items: [self.sentTodo(kind: "mother_job", label: "Ship the thing", target: "job-7")])
            store.apply(status: SourceStatus(source: .todos, state: .fresh, count: 1))
        })
        rig.surface.select(.todos)

        XCTAssertTrue(waitUntil { rig.surface.rowTexts.first?.sentText == "queued as Mother job" })
    }

    func testSetSendPreparingReachesTheDetailPanesButton() {
        let rig = makeRig(seed: { seedTodos($0) })
        rig.surface.select(.todos)
        XCTAssertTrue(waitUntil { rig.surface.rowTexts.count == 2 })
        rig.surface.selectItem(id: "todo:2")
        let buttons = { rigAllSubviews(of: rig.surface).compactMap { $0 as? NSButton }.map(\.title) }
        XCTAssertTrue(buttons().contains("Send to agent…"), "\(buttons())")
        XCTAssertFalse(buttons().contains("Preparing…"))

        rig.surface.setSendPreparing(true)

        XCTAssertTrue(buttons().contains("Preparing…"), "\(buttons())")
        XCTAssertFalse(buttons().contains("Send to agent…"))
        let busy = rigAllSubviews(of: rig.surface).compactMap { $0 as? NSButton }.first { $0.title == "Preparing…" }
        XCTAssertEqual(busy?.isEnabled, false)

        rig.surface.setSendPreparing(false)

        XCTAssertTrue(buttons().contains("Send to agent…"), "\(buttons())")
        XCTAssertFalse(buttons().contains("Preparing…"))
    }
}

// MARK: - Filter bar layout of the other tabs

/// A real `WorkListView` in an offscreen window, pinned top-left at a width the test sets,
/// with a snapshot applied so every count-bearing control has its label.
private final class HostedTabList {
    let window: RigWindow
    let list: WorkListView

    init(_ testCase: XCTestCase, config: WorkListConfig, width: CGFloat, snapshot: WorkListSnapshot) {
        let window = makeRigWindow(testCase, size: NSSize(width: 900, height: 500))
        let container = NSView(frame: window.contentView!.bounds)
        container.autoresizingMask = [.width, .height]
        window.contentView!.addSubview(container)
        let list = WorkListView(config: config, scheduler: ManualScheduler().scheduler)
        container.addSubview(list)
        NSLayoutConstraint.activate([
            list.leadingAnchor.constraint(equalTo: container.leadingAnchor),
            list.topAnchor.constraint(equalTo: container.topAnchor),
            list.heightAnchor.constraint(equalToConstant: 400),
            list.widthAnchor.constraint(equalToConstant: width),
        ])
        self.window = window
        self.list = list
        list.apply(snapshot: snapshot, isLoading: false, placeholder: nil)
        window.contentView?.layoutSubtreeIfNeeded()
        list.layoutSubtreeIfNeeded()
        rigSettle(0.05)
        window.contentView?.layoutSubtreeIfNeeded()
        list.layoutSubtreeIfNeeded()
    }

    /// `view`'s frame in the list's coordinate space.
    func frame(of view: NSView) -> NSRect { list.convert(view.bounds, from: view) }

    private func all<T: NSView>(_ type: T.Type) -> [T] { rigAllSubviews(of: list).compactMap { $0 as? T } }

    func popup(_ label: String) -> NSPopUpButton? { all(NSPopUpButton.self).first { $0.accessibilityLabel() == label } }
    var searchField: NSSearchField? { all(NSSearchField.self).first }
    var segmentedControls: [NSSegmentedControl] { all(NSSegmentedControl.self) }

    /// The count chips, left to right: the buttons whose accessibility label ends in "items".
    var chips: [NSButton] {
        all(NSButton.self)
            .filter { ($0.accessibilityLabel() ?? "").hasSuffix(" items") }
            .sorted { frame(of: $0).minX < frame(of: $1).minX }
    }

    func button(titled title: String) -> NSButton? { all(NSButton.self).first { $0.title == title } }

    /// True when `a` lies wholly above `b` as the user sees it, whichever way the list's y axis points.
    func isAbove(_ a: NSRect, _ b: NSRect) -> Bool {
        list.isFlipped ? a.maxY <= b.minY + 0.5 : a.minY >= b.maxY - 0.5
    }
}

final class TeriTabFilterBarLayoutTests: XCTestCase {
    private let inset: CGFloat = 8

    private func snapshot(_ counts: [WorkFacet: [String: Int]]) -> WorkListSnapshot {
        WorkListSnapshot(groups: [], totalCount: 0, filteredCount: 0, facetCounts: counts)
    }

    private func makeHost(_ config: TeriTabConfig, counts: [WorkFacet: [String: Int]], width: CGFloat = 600) throws -> HostedTabList {
        let list = try XCTUnwrap(config.list)
        return HostedTabList(self, config: list, width: width, snapshot: snapshot(counts))
    }

    private func visibleFrame(_ view: NSView?, _ name: String, in host: HostedTabList,
                              file: StaticString = #filePath, line: UInt = #line) throws -> NSRect {
        let view = try XCTUnwrap(view, "no \(name)", file: file, line: line)
        XCTAssertFalse(view.isHidden, "\(name) is hidden", file: file, line: line)
        let frame = host.frame(of: view)
        XCTAssertGreaterThan(frame.width, 0, "\(name) has no width", file: file, line: line)
        return frame
    }

    /// The search field is on a row of its own, below every frame in `row`, starting at the inset.
    private func assertSearchFieldIsOnItsOwnRowBelow(_ row: [NSRect], in host: HostedTabList,
                                                     file: StaticString = #filePath, line: UInt = #line) throws {
        let search = try visibleFrame(host.searchField, "search field", in: host, file: file, line: line)
        XCTAssertFalse(row.isEmpty, "there is no first row to compare with", file: file, line: line)
        for (index, frame) in row.enumerated() {
            XCTAssertTrue(host.isAbove(frame, search),
                          "control \(index) (\(frame)) is not wholly above the search field (\(search))",
                          file: file, line: line)
        }
        XCTAssertEqual(search.minX, inset, accuracy: 1, "the search field starts at the inset", file: file, line: line)
    }

    func testTheTodosSearchFieldHasARowOfItsOwnBelowTheStatusChips() throws {
        let host = try makeHost(TeriTodosTab.config, counts: [.status: ["open": 2, "in_progress": 1, "blocked": 1]])

        let chips = host.chips
        XCTAssertFalse(chips.isEmpty, "the status chips are shown")
        try assertSearchFieldIsOnItsOwnRowBelow(chips.map { host.frame(of: $0) }, in: host)
        XCTAssertTrue(host.segmentedControls.isEmpty, "Todos has no segmented control")
    }

    func testJirasProjectAndStatusMenusKeepTheirOrderAndLeadAtTheInsetAboveTheSearchField() throws {
        let host = try makeHost(TeriJiraTab.config, counts: [
            .project: ["RM": 2, "CORE": 1],
            .status: ["In Progress": 1, "To Do": 2],
        ])

        let project = try visibleFrame(host.popup("Filter by project"), "Project menu", in: host)
        let status = try visibleFrame(host.popup("Filter by status"), "Status menu", in: host)
        XCTAssertEqual(project.minX, inset, accuracy: 1, "Project leads the row at the inset")
        XCTAssertGreaterThanOrEqual(status.minX, project.maxX - 0.5, "Status follows Project")
        XCTAssertEqual(status.midY, project.midY, accuracy: 2, "both menus share a line")
        try assertSearchFieldIsOnItsOwnRowBelow([project, status], in: host)
        XCTAssertTrue(host.segmentedControls.isEmpty, "Jira has no segmented control")
    }

    func testRepoDocsKeepsChipsThenSeverityToggleThenRepoMenuWithTheSortPopupTrailingMost() throws {
        // Wider than the other tabs: five kind chips, the severity toggle, the Repo menu and
        // the sort popup need about 650 pt, and this row has never shrunk to fit a narrower pane.
        let host = try makeHost(TeriRepoDocsTab.config, counts: [
            .kind: ["bug": 3, "feature": 1, "todo": 2],
            .repo: ["nostromo": 4, "callimachus": 2],
        ], width: 800)

        let chips = host.chips.map { host.frame(of: $0) }
        XCTAssertFalse(chips.isEmpty, "the kind chips are shown")
        let severity = try visibleFrame(host.button(titled: "Has severity"), "Has severity toggle", in: host)
        let repo = try visibleFrame(host.popup("Filter by repo"), "Repo menu", in: host)
        let sort = try visibleFrame(host.popup("Sort order"), "Sort popup", in: host)

        XCTAssertEqual(chips.first?.minX ?? .nan, inset, accuracy: 2, "the chips lead the row")
        XCTAssertLessThanOrEqual(chips.map(\.maxX).max() ?? .nan, severity.minX + 0.5, "chips come before the severity toggle")
        XCTAssertLessThanOrEqual(severity.maxX, repo.minX + 0.5, "the severity toggle comes before the Repo menu")
        XCTAssertLessThanOrEqual(repo.maxX, sort.minX + 0.5, "the Repo menu comes before the sort popup")
        for frame in chips + [severity, repo] {
            XCTAssertLessThanOrEqual(frame.maxX, sort.maxX, "the sort popup is the trailing-most control")
        }
        XCTAssertLessThanOrEqual(sort.maxX, host.list.bounds.maxX + 0.5, "the sort popup stays inside the list")
        XCTAssertGreaterThanOrEqual(sort.maxX, host.list.bounds.maxX - 16, "the sort popup sits at the trailing edge")

        try assertSearchFieldIsOnItsOwnRowBelow(chips + [severity, repo, sort], in: host)
        XCTAssertTrue(host.segmentedControls.isEmpty, "Repo docs has no segmented control")
    }
}
