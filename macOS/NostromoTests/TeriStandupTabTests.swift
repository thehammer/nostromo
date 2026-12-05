import XCTest
import AppKit

// The Stand-up tab, from the user's side: the tab label, the folding tree with every headline showing,
// the states, live updates, remembered fold state, VoiceOver, and a keyboard-only path. Everything is
// headless (an offscreen window, real key events) and every report comes from the daemon's own goldens
// (`StandupFixtures`), mutated through JSON where a state has no golden. Nothing waits a fixed time:
// the run loop is pumped until a condition holds.

// MARK: - Helpers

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

private enum Key {
    case up, down, left, right, enter, six, seven, o, r, f

    var code: UInt16 {
        switch self {
        case .up: return 126
        case .down: return 125
        case .left: return 123
        case .right: return 124
        case .enter: return 36
        case .six: return 22
        case .seven: return 26
        case .o: return 31
        case .r: return 15
        case .f: return 3
        }
    }

    var characters: String {
        func fn(_ code: Int) -> String { String(UnicodeScalar(UInt32(code))!) }
        switch self {
        case .up: return fn(NSUpArrowFunctionKey)
        case .down: return fn(NSDownArrowFunctionKey)
        case .left: return fn(NSLeftArrowFunctionKey)
        case .right: return fn(NSRightArrowFunctionKey)
        case .enter: return "\r"
        case .six: return "6"
        case .seven: return "7"
        case .o: return "o"
        case .r: return "r"
        case .f: return "f"
        }
    }
}

private func keyEvent(_ key: Key, window: NSWindow?, flags: NSEvent.ModifierFlags = []) -> NSEvent {
    NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: flags, timestamp: 0,
                     windowNumber: window?.windowNumber ?? 0, context: nil,
                     characters: key.characters, charactersIgnoringModifiers: key.characters,
                     isARepeat: false, keyCode: key.code)!
}

private final class SentLog {
    var frames: [StandupDayRequestFrame] = []
}

private func allSubviews(of view: NSView) -> [NSView] {
    view.subviews + view.subviews.flatMap(allSubviews(of:))
}

final class TeriStandupTabTests: XCTestCase {
    private typealias F = StandupFixtures

    private var suites: [String] = []

    override func tearDown() {
        for name in suites { UserDefaults(suiteName: name)?.removePersistentDomain(forName: name) }
        suites.removeAll()
        super.tearDown()
    }

    private func makeDefaults() -> UserDefaults {
        let name = "nostromo.tests.teriStandup.\(UUID().uuidString)"
        suites.append(name)
        return UserDefaults(suiteName: name)!
    }

    // MARK: Fixtures

    private func state(_ name: String) throws -> StandupState { try F.state(name) }

    private func todayFrame() throws -> F.JSON { try F.json("state-f1-today") }

    private func today() throws -> StandupState { try state("state-f1-today") }

    /// The golden's report as the latest day of any other state golden.
    private func withLatest(_ name: String) throws -> StandupState {
        let latest = try XCTUnwrap(try todayFrame()["state"] as? F.JSON)["latest"]
        let frame = try F.editState(try F.json(name)) { $0["latest"] = latest }
        return try F.decodeState(frame)
    }

    /// Every section and item of a report, depth first.
    private func allSections(_ sections: [StandupSection]) -> [StandupSection] {
        sections.flatMap { [$0] + allSections($0.sections) }
    }

    private func allItems(_ report: StandupReport) -> [StandupItem] {
        allSections(report.sections).flatMap(\.items)
    }

    // MARK: Rigs

    /// A bare report view in an offscreen window.
    private func makeView(width: CGFloat = 400, height: CGFloat = 700) -> (view: StandupReportView, window: NSWindow) {
        let window = makeRigWindow(self, size: NSSize(width: width, height: height))
        let view = StandupReportView()
        view.frame = window.contentView!.bounds
        view.autoresizingMask = [.width, .height]
        window.contentView!.addSubview(view)
        view.layoutSubtreeIfNeeded()
        return (view, window)
    }

    private func show(_ state: StandupState?, in view: StandupReportView, featureAvailable: Bool = true) {
        view.apply(state: state, featureAvailable: featureAvailable)
        view.layoutSubtreeIfNeeded()
        settle(0.05)
        view.layoutSubtreeIfNeeded()
    }

    private struct Rig {
        let standup: StandupStore
        let defaults: UserDefaults
        let window: NSWindow
        let surface: TeriSurfaceView
        let sent: SentLog
        var view: StandupReportView { surface.standupView }
    }

    private func makeRig(defaults: UserDefaults? = nil, state: StandupState? = nil, featureAvailable: Bool = true,
                         size: NSSize = NSSize(width: 1000, height: 700)) -> Rig {
        let standup = StandupStore()
        let sent = SentLog()
        standup.sendFrame = { sent.frames.append($0) }
        standup.featureAvailable = featureAvailable
        if let state { standup.apply(state: state) }
        let defaults = defaults ?? makeDefaults()
        let window = makeRigWindow(self, size: size)
        let surface = TeriSurfaceView(store: WorkStore(), standup: standup, defaults: defaults,
                                      center: NotificationCenter(), scheduler: .main)
        surface.frame = window.contentView!.bounds
        surface.autoresizingMask = [.width, .height]
        window.contentView!.addSubview(surface)
        surface.layoutSubtreeIfNeeded()
        return Rig(standup: standup, defaults: defaults, window: window, surface: surface, sent: sent)
    }

    /// Put the keyboard on the Todos tab (inside the surface) so ⌘6 is eligible.
    private func onTodos(_ rig: Rig) {
        rig.surface.select(.todos)
        _ = waitUntil(2) { (rig.window.firstResponder as? NSView)?.isDescendant(of: rig.surface) == true }
    }

    private func press(_ rig: Rig, _ key: Key, _ flags: NSEvent.ModifierFlags = []) {
        let event = keyEvent(key, window: rig.window, flags: flags)
        if !rig.surface.performKeyEquivalent(with: event) { rig.window.firstResponder?.keyDown(with: event) }
        rig.view.layoutSubtreeIfNeeded()
    }

    private func rows(_ view: StandupReportView) -> [StandupOutlineNode] {
        (0..<view.outline.numberOfRows).compactMap { view.nodeAt(row: $0) }
    }

    private func isAtTop(_ view: StandupReportView) -> Bool {
        abs(view.scrollView.contentView.bounds.origin.y + view.scrollView.contentInsets.top) < 1
            || abs(view.scrollView.contentView.bounds.origin.y) < 1
    }

    /// The item rows whose text does not fit the row it was given (empty: no truncation).
    private func truncatedRows(_ view: StandupReportView) -> [String] {
        view.layoutSubtreeIfNeeded()
        var problems: [String] = []
        for row in 0..<view.outline.numberOfRows {
            guard let node = view.nodeAt(row: row), node.isItem, let cell = view.rowCell(atRow: row) else { continue }
            cell.layoutSubtreeIfNeeded()
            let field = cell.field
            let available = field.alignmentRect(forFrame: field.frame)
            if available.width <= 0 { problems.append("row \(row) has no width") }
            if field.attributedStringValue.string != node.plainText { problems.append("row \(row) text differs") }
            if field.fittingSize.height > available.height + 0.5 {
                problems.append("row \(row) (\(node.plainText.prefix(30))…) needs \(field.fittingSize.height), has \(available.height)")
            }
        }
        return problems
    }

    /// Every item headline's row is drawn tall enough for its whole text. AppKit coalesces the re-measure that
    /// follows a width change into the next layout pass, so the run loop is given a moment to finish it.
    private func assertNoTruncation(_ view: StandupReportView, file: StaticString = #filePath, line: UInt = #line) {
        _ = waitUntil(2) { self.truncatedRows(view).isEmpty }
        XCTAssertEqual(truncatedRows(view), [], file: file, line: line)
        XCTAssertGreaterThan(rows(view).filter(\.isItem).count, 0, "no item rows were measured", file: file, line: line)
    }

    // MARK: - SM-1 / SM-2: the tab and its label

    func testTheStandupTabIsTheSixthButtonAndCommandSixSelectsIt() throws {
        let rig = makeRig(state: try today())
        XCTAssertEqual(TeriTab.allCases.map(\.title), ["Picks", "Todos", "Jira", "Sentry", "Repo docs", "Stand-up"])
        let buttons = allSubviews(of: rig.surface).compactMap { $0 as? NSButton }
        let xs = TeriTab.allCases.compactMap { tab in buttons.first { $0.title.hasPrefix(tab.title) }?.frame.minX }
        XCTAssertEqual(xs.count, 6, "a button per tab")
        XCTAssertEqual(xs, xs.sorted(), "in order, Stand-up last")
        onTodos(rig)

        XCTAssertTrue(rig.surface.performKeyEquivalent(with: keyEvent(.six, window: rig.window, flags: .command)))
        XCTAssertEqual(rig.surface.selectedTab, .standup)
        XCTAssertFalse(rig.surface.performKeyEquivalent(with: keyEvent(.seven, window: rig.window, flags: .command)))
    }

    func testTheLabelReadsAsSpecifiedForEveryStateGolden() throws {
        let expected: [(String, String)] = [
            ("state-f1-today", "Stand-up 14 •"),   // today's report, not yet shown: the new-report dot
            ("state-today-skipped", "Stand-up ○ Skipped"),
            ("state-today-failed", "Stand-up ⚠ Failed"),
            ("state-today-malformed", "Stand-up ⚠ Failed"),
            ("state-none-unknown", "Stand-up ○ None today"),
            ("state-derived-no_meeting", "Stand-up ○ No meeting"),
            ("state-derived-cancelled", "Stand-up ○ Cancelled"),
            ("state-derived-declined", "Stand-up ○ Declined"),
            ("state-derived-upcoming", "Stand-up ○ At 10:00 am"),
            ("state-derived-missed", "Stand-up ○ Missed"),
            ("state-not-set-up", "Stand-up ○ Not set up"),
            ("state-loading", "Stand-up ◌ Loading"),
        ]
        for (name, label) in expected {
            let rig = makeRig(state: try state(name))
            XCTAssertTrue(waitUntil { rig.surface.tabButtonTitle(.standup) == label },
                          "\(name): \(rig.surface.tabButtonTitle(.standup)) != \(label)")
        }
    }

    func testTheLabelIsLoadingBeforeAnyFrameAndNotSetUpWithoutTheFeature() throws {
        XCTAssertEqual(makeRig().surface.tabButtonTitle(.standup), "Stand-up ◌ Loading")
        XCTAssertEqual(makeRig(state: try today(), featureAvailable: false).surface.tabButtonTitle(.standup),
                       "Stand-up ○ Not set up")
        let error = try F.decodeState(try F.editState(try todayFrame()) { $0["folder"] = "error" })
        XCTAssertEqual(makeRig(state: error).surface.tabButtonTitle(.standup), "Stand-up ⚠ Error")
    }

    func testTheLabelUpdatesWhileAnotherTabIsShowing() throws {
        let rig = makeRig()
        rig.surface.select(.todos)
        XCTAssertEqual(rig.surface.tabButtonTitle(.standup), "Stand-up ◌ Loading")

        rig.standup.apply(state: try today())

        XCTAssertTrue(waitUntil { rig.surface.tabButtonTitle(.standup) == "Stand-up 14 •" })
        XCTAssertEqual(rig.surface.selectedTab, .todos)
    }

    // MARK: - SM-3: headers and the default fold

    func testEverySectionHeaderShowsItsCountAndEveryHeadlineIsARowWithNoDetailVisible() throws {
        let state = try today()
        let (view, _) = makeView(width: 420)
        show(state, in: view)
        let report = try XCTUnwrap(state.latest?.report)

        let visible = rows(view)
        let sections = allSections(report.sections)
        let items = allItems(report)
        XCTAssertEqual(visible.count, sections.count + items.count, "sections and items only: details are folded")
        XCTAssertEqual(Set(sections.map(\.level)), [1, 2, 3], "all three header levels are present")
        for node in visible where node.isSection {
            guard case .section(let s) = node.kind else { continue }
            XCTAssertTrue(node.plainText.contains("· \(s.count)"), "\(s.title) shows its count")
        }
        let reviews = try XCTUnwrap(sections.first { $0.path == "carefeed/reviews" })
        let reviewsRow = try XCTUnwrap(visible.first { $0.key == "carefeed/reviews" })
        XCTAssertTrue(reviewsRow.plainText.contains(try XCTUnwrap(reviews.summary)))
        let noTicket = try XCTUnwrap(visible.first { $0.key == "item:nt-1" })
        XCTAssertTrue(noTicket.plainText.contains("Needs a ticket"))
        for item in items { XCTAssertNotNil(view.row(forKey: "item:\(item.id)"), "\(item.id) has a row") }
        XCTAssertFalse(visible.contains { if case .detail = $0.kind { return true } else { return false } })
        XCTAssertFalse(visible.contains { if case .ticketLine = $0.kind { return true } else { return false } })
    }

    // MARK: - SM-4: no truncation

    private func longHeadlineRow(_ view: StandupReportView, _ state: StandupState) throws -> Int {
        let longest = try XCTUnwrap(try allItems(try XCTUnwrap(state.latest?.report)).max { $0.headline.count < $1.headline.count })
        XCTAssertGreaterThanOrEqual(longest.headline.count, 280)
        return try XCTUnwrap(view.row(forKey: "item:\(longest.id)"))
    }

    func testTheLongestHeadlineIsFullyShownAtTheDefaultSplitAndAtTheMinimumListWidth() throws {
        let state = try today()
        let rig = makeRig(state: state, size: NSSize(width: 1000, height: 700))
        rig.surface.select(.standup)
        XCTAssertTrue(waitUntil { rig.view.isTreeVisible })
        settle(0.2)
        rig.surface.layoutSubtreeIfNeeded()
        XCTAssertGreaterThan(rig.view.bounds.width, 300)
        let row = try longHeadlineRow(rig.view, state)
        let longest = try XCTUnwrap(rig.view.nodeAt(row: row))
        let cell = try XCTUnwrap(rig.view.rowCell(atRow: row))
        XCTAssertTrue(cell.field.attributedStringValue.string.hasPrefix(longest.plainText.prefix(280)))
        assertNoTruncation(rig.view)

        rig.window.setContentSize(NSSize(width: 700, height: 700))   // 0.4 of this is below the 280 pt minimum
        rig.surface.layoutSubtreeIfNeeded()
        settle(0.2)
        rig.surface.layoutSubtreeIfNeeded()
        XCTAssertLessThanOrEqual(rig.view.bounds.width, 300, "the list is at its minimum width")
        assertNoTruncation(rig.view)
    }

    func testTheHeadlineFontIsNoSmallerThanTheWorkListRowTitle() throws {
        XCTAssertGreaterThanOrEqual(TeriStandupTab.headlineFontSize, 13, "WorkListView draws its row title at 13 pt")
        let (view, _) = makeView()
        show(try today(), in: view)
        let row = try XCTUnwrap(view.row(forKey: "item:rm-1230"))
        let font = try XCTUnwrap(view.rowCell(atRow: row)?.field.attributedStringValue
            .attribute(.font, at: 0, effectiveRange: nil) as? NSFont)
        XCTAssertGreaterThanOrEqual(font.pointSize, 13)
    }

    // MARK: - SM-5 / SM-6: folding

    func testExpandingAnItemShowsItsTicketLineThenItsDetailsAndEachLevelIndentsOneStep() throws {
        let (view, _) = makeView(width: 500)
        show(try today(), in: view)
        let itemRow = try XCTUnwrap(view.row(forKey: "item:rm-1244"))
        let before = view.outline.numberOfRows
        let item = try XCTUnwrap(view.nodeAt(row: itemRow))

        view.outline.expandItem(item)
        view.layoutSubtreeIfNeeded()

        let first = try XCTUnwrap(view.nodeAt(row: itemRow + 1))
        guard case .ticketLine(let line) = first.kind else { return XCTFail("the first child is the ticket line") }
        XCTAssertEqual(line, "RM-1244 · In Review")
        XCTAssertEqual(view.outline.numberOfRows, before + item.children.count)
        let cause = try XCTUnwrap(view.row(forKey: "item:rm-1244/d/0"))
        XCTAssertEqual(view.outline.level(forRow: cause), view.outline.level(forRow: itemRow) + 1)

        // Open the cause → evidence → fix chain: "fix" is three steps below the item.
        for key in ["item:rm-1244/d/0", "item:rm-1244/d/0/0"] {
            view.outline.expandItem(try XCTUnwrap(view.nodeAt(row: try XCTUnwrap(view.row(forKey: key)))))
        }
        view.layoutSubtreeIfNeeded()
        let fix = try XCTUnwrap(view.row(forKey: "item:rm-1244/d/0/0/0"))
        XCTAssertEqual(view.outline.level(forRow: fix) - view.outline.level(forRow: itemRow), 3)
        let step = view.outline.indentationPerLevel
        let itemX = view.outline.frameOfCell(atColumn: 0, row: itemRow).minX
        let fixX = view.outline.frameOfCell(atColumn: 0, row: fix).minX
        XCTAssertEqual(fixX - itemX, 3 * step, accuracy: 1, "three indent steps deeper")
        let cell = try XCTUnwrap(view.rowCell(atRow: fix))
        XCTAssertEqual(cell.field.attributedStringValue.string, view.nodeAt(row: fix)?.plainText)

        view.outline.collapseItem(item, collapseChildren: true)
        view.layoutSubtreeIfNeeded()
        XCTAssertEqual(view.outline.numberOfRows, before)
    }

    func testCollapsingASectionHidesEverythingBelowItAndItsHeaderKeepsCountSummaryAndFlags() throws {
        let (view, _) = makeView()
        show(try today(), in: view)
        let before = view.outline.numberOfRows
        let reviews = try XCTUnwrap(view.nodeAt(row: try XCTUnwrap(view.row(forKey: "carefeed/reviews"))))

        view.outline.collapseItem(reviews)
        view.layoutSubtreeIfNeeded()

        XCTAssertEqual(view.outline.numberOfRows, before - reviews.children.count)
        XCTAssertNil(view.row(forKey: "item:rv-1"))
        let header = try XCTUnwrap(view.rowCell(atRow: try XCTUnwrap(view.row(forKey: "carefeed/reviews"))))
        XCTAssertEqual(header.field.attributedStringValue.string, reviews.plainText)
        XCTAssertTrue(header.field.attributedStringValue.string.contains("Reviewed 14 PRs from 6 people"))
        XCTAssertTrue(header.field.attributedStringValue.string.contains("· 2"))
    }

    func testExpandAllAndCollapseAllButtonsShowEveryDetailAndReturnToTheDefaultFold() throws {
        let state = try today()
        let (view, _) = makeView()
        show(state, in: view)
        let defaultRows = view.outline.numberOfRows
        let personal = try XCTUnwrap(view.nodeAt(row: try XCTUnwrap(view.row(forKey: "personal"))))
        view.outline.collapseItem(personal)

        view.expandAllControl.performClick(nil)
        view.layoutSubtreeIfNeeded()
        let expanded = rows(view)
        XCTAssertNotNil(view.row(forKey: "item:rm-1244/d/0/0/0/0"), "the deepest detail is visible")
        XCTAssertNotNil(view.row(forKey: "item:p-1"), "Expand all reopens a collapsed section")
        let expandable = expanded.filter { $0.isItem && $0.isExpandable }
        XCTAssertFalse(expandable.isEmpty)
        for item in expandable { XCTAssertTrue(view.outline.isItemExpanded(item), "\(item.key) is open") }

        view.collapseAllControl.performClick(nil)
        view.layoutSubtreeIfNeeded()
        XCTAssertEqual(view.outline.numberOfRows, defaultRows, "sections open, items closed, collapses forgotten")
        XCTAssertNotNil(view.row(forKey: "item:p-1"))
    }

    // MARK: - SM-7: opening links

    private func detailRig(_ state: StandupState, select: StandupSelection?) -> (StandupDetailView, () -> [WorkOpenTarget]) {
        let detail = StandupDetailView()
        var opened: [WorkOpenTarget] = []
        detail.opener = { opened.append($0) }
        detail.show(select, day: state.latest, jiraHost: state.jiraHost)
        return (detail, { opened })
    }

    private func item(_ id: String, in state: StandupState) throws -> StandupItem {
        try XCTUnwrap(allItems(try XCTUnwrap(state.latest?.report)).first { $0.id == id })
    }

    func testOpenInOffersTheTicketTheRelatedTicketsTheCommitsAndOpensThroughTheInjectedOpener() throws {
        let state = try today()
        let (detail, opened) = detailRig(state, select: .item(try item("rm-1221", in: state)))

        XCTAssertEqual(detail.menuTitles.first, "Open RM-1221 in Jira")
        XCTAssertTrue(detail.menuTitles.contains("Open referral-monitor#911"))
        let prIndex = try XCTUnwrap(detail.openTargets.firstIndex { $0.label == "Open referral-monitor#911" })
        XCTAssertTrue(detail.openPrimary())
        XCTAssertEqual(opened(), [.url(label: "Open RM-1221 in Jira",
                                       url: URL(string: "https://example.atlassian.net/browse/RM-1221")!)])
        detail.open(at: prIndex)
        XCTAssertEqual(opened().last?.label, "Open referral-monitor#911")
        guard case .url(_, let url)? = opened().last else { return XCTFail("a PR opens as a URL") }
        XCTAssertEqual(url.scheme, "https")
        XCTAssertEqual(url.host, "github.com")
    }

    func testAnItemWithNoTicketOpensItsFirstPullRequestAndAnItemWithNothingOffersOnlyTheMarkdownFile() throws {
        let state = try today()
        let (prOnly, opened) = detailRig(state, select: .item(try item("nt-1", in: state)))
        XCTAssertTrue(prOnly.openPrimary())
        XCTAssertEqual(opened().first?.label, "Open referral-monitor#923")

        var frame = try F.editItem(try todayFrame(), id: "nt-1") { $0["prs"] = [Any]() }
        let mdPath = NostromoHome.current.path + "/.claude/standup-reports/2026-12-02.md"   // the Markdown target is offered only inside the reports folder
        frame = try F.editLatest(frame) { $0["md_path"] = mdPath; $0["has_md"] = true }
        let bare = try F.decodeState(frame)
        let (detail, openedBare) = detailRig(bare, select: .item(try item("nt-1", in: bare)))
        XCTAssertNil(try item("nt-1", in: bare).ticket)
        XCTAssertEqual(detail.openTargets, [.path(label: "Open the Markdown file", path: mdPath)])
        XCTAssertTrue(detail.openPrimary())
        XCTAssertEqual(openedBare().count, 1)
    }

    func testALinkWithAnHttpSchemeOrAForeignHostYieldsNoTarget() throws {
        for bad in ["http://example.atlassian.net/browse/RM-1221", "https://evil.example/browse/RM-1221"] {
            let frame = try F.editItem(try todayFrame(), id: "rm-1221") {
                $0["ticket_url"] = bad
                $0["related"] = [Any]()
                $0["prs"] = [["repo": "x/y", "number": 1, "label": "y#1", "url": bad]]
            }
            let state = try F.decodeState(frame)
            let (detail, opened) = detailRig(state, select: .item(try item("rm-1221", in: state)))
            XCTAssertTrue(detail.openTargets.isEmpty, "\(bad): \(detail.openTargets)")
            XCTAssertFalse(detail.openPrimary())
            XCTAssertTrue(opened().isEmpty)
        }
    }

    func testTextThatContainsAUrlIsNotClickable() throws {
        let frame = try F.editItem(try todayFrame(), id: "rm-1221") {
            $0["headline"] = "See https://evil.example/x and <a href=\"https://evil.example\">this</a>"
            $0["details"] = [["label": "note", "text": "Also https://evil.example/y", "children": [Any]()]]
        }
        let state = try F.decodeState(frame)
        let (detail, _) = detailRig(state, select: .item(try item("rm-1221", in: state)))
        XCTAssertTrue(detail.shownText.contains("https://evil.example/x"))
        let storage = try XCTUnwrap(detail.textViewForTesting.textStorage)
        var links = 0
        storage.enumerateAttribute(.link, in: NSRange(location: 0, length: storage.length)) { value, _, _ in
            if value != nil { links += 1 }
        }
        XCTAssertEqual(links, 0)
        XCTAssertFalse(detail.textViewForTesting.isAutomaticLinkDetectionEnabled)

        let (view, _) = makeView()
        show(state, in: view)
        let cell = try XCTUnwrap(view.rowCell(atRow: try XCTUnwrap(view.row(forKey: "item:rm-1221"))))
        XCTAssertNil(cell.field.attributedStringValue.attribute(.link, at: 0, effectiveRange: nil))
    }

    // MARK: - SM-8 / SM-10: the top line and plain text

    func testTheTopLineShowsTheDaemonsLinesVerbatimIncludingAnEightDayWindow() throws {
        for golden in ["day-f18", "day-f11-spring"] {
            let frame = try F.installing(day: golden, into: try todayFrame())
            let state = try F.decodeState(frame)
            let report = try XCTUnwrap(state.latest?.report)
            let (view, _) = makeView()
            show(state, in: view)
            XCTAssertEqual(view.topLineText, [report.dateLine, report.windowLine ?? "", report.generatedLine]
                .joined(separator: " · "), golden)
            XCTAssertTrue(view.topLineText.contains(try XCTUnwrap(report.windowLine)))
            XCTAssertEqual(view.warningsText, "", "\(golden): no warning styling")
        }
    }

    func testALateReportsGeneratedLineIsShownAsTheDaemonSentIt() throws {
        let frame = try F.editReport(try todayFrame()) {
            $0["late"] = true
            $0["generated_line"] = "generated 10:12 am CT, after the meeting started"
        }
        let (view, _) = makeView()
        show(try F.decodeState(frame), in: view)
        XCTAssertTrue(view.topLineText.contains("after the meeting started"))
    }

    func testWarningsAreShownOnTheLineBelowTheTopLine() throws {
        let frame = try F.editReport(try todayFrame()) {
            $0["warnings"] = [["source": "jira", "code": "partial", "text": "Jira was slow; some tickets may be missing."]]
        }
        let (view, _) = makeView()
        show(try F.decodeState(frame), in: view)
        XCTAssertEqual(view.warningsText, "Jira was slow; some tickets may be missing.")
    }

    func testMarkupInTheReportIsShownLiterally() throws {
        let frame = try F.installing(day: "day-f13", into: try todayFrame())
        let state = try F.decodeState(frame)
        let (view, _) = makeView(width: 600)
        show(state, in: view)
        view.expandAll()
        view.layoutSubtreeIfNeeded()
        var sawBold = false, sawTag = false
        for (index, node) in rows(view).enumerated() {
            let field = try XCTUnwrap(view.rowCell(atRow: index)).field
            XCTAssertEqual(field.stringValue, node.plainText, "row \(index) is the golden's own string")
            let value = field.attributedStringValue
            value.enumerateAttribute(.link, in: NSRange(location: 0, length: value.length)) { link, _, _ in
                XCTAssertNil(link, "no row text is a link")
            }
            sawBold = sawBold || field.stringValue.contains("**bold**")
            sawTag = sawTag || field.stringValue.contains("<b>")
        }
        XCTAssertTrue(sawBold, "**bold** appears literally")
        XCTAssertTrue(sawTag, "<b> appears literally")
    }

    // MARK: - SM-9: states

    func testSkippedShowsNoReportTodayAndTheLastGoodButton() throws {
        let (view, _) = makeView()
        show(try state("state-today-skipped"), in: view)
        XCTAssertFalse(view.isTreeVisible)
        XCTAssertEqual(view.stateTexts.first, "No report today. The report was skipped on request.")
        XCTAssertTrue(view.stateButtonTitles.isEmpty, "no last good day, no button")

        let withLastGood = try F.decodeState(try F.editState(try F.json("state-today-skipped")) { $0["last_good"] = "2026-12-01" })
        show(withLastGood, in: view)
        XCTAssertEqual(view.stateButtonTitles, ["Show the last good report"])
    }

    func testFailedShowsTheReasonSentenceTheReasonTextTheGeneratedLineAndTheButton() throws {
        let state = try F.decodeState(try F.editState(try F.json("state-today-failed")) { $0["last_good"] = "2026-12-01" })
        let (view, _) = makeView()
        show(state, in: view)
        XCTAssertFalse(view.isTreeVisible)
        XCTAssertEqual(view.stateTexts, ["Today's report failed: the calendar could not be read.",
                                         "The calendar could not be read at 9:45.", "generated 9:45 am CT"])
        XCTAssertEqual(view.stateButtonTitles, ["Show the last good report"])
    }

    func testMalformedTooLargeAndNewerVersionEachShowTheirLineAndOfferTheMarkdownFileOnlyWhenItExists() throws {
        let cases: [(outcome: String, line: String)] = [
            ("malformed", "This report could not be read (duplicate_id)."),
            ("too_large", "Too large to show."),
            ("newer_version", "Made by a newer generator; update Nostromo."),
        ]
        for withMd in [false, true] {
            for c in cases {
                let frame = try F.editLatest(try F.json("state-today-malformed")) {
                    $0["outcome"] = c.outcome
                    $0["malformed_code"] = "duplicate_id"
                    if withMd { $0["md_path"] = Self.insideMd; $0["has_md"] = true }
                }
                let (view, _) = makeView()
                show(try F.decodeState(frame), in: view)
                XCTAssertEqual(view.stateTexts, [c.line], c.outcome)
                XCTAssertEqual(view.stateButtonTitles.contains("Open the Markdown file"), withMd, "\(c.outcome) md=\(withMd)")
            }
        }
    }

    private static var insideMd: String { NostromoHome.current.path + "/.claude/standup-reports/2026-12-02.md" }

    func testNoMarkdownButtonIsOfferedForAPathOutsideTheFolderWithDotDotOrEmptyInAnyState() throws {
        let bad = ["/tmp/standup-2026-12-02.md", NostromoHome.current.path + "/.claude/standup-reports/../x.md", ""]
        for outcome in ["malformed", "too_large", "newer_version"] {
            for path in bad + [Self.insideMd] {
                let frame = try F.editLatest(try F.json("state-today-malformed")) {
                    $0["outcome"] = outcome; $0["malformed_code"] = "duplicate_id"
                    $0["md_path"] = path; $0["has_md"] = true
                }
                let (view, _) = makeView()
                var opened: [WorkOpenTarget] = []
                view.opener = { opened.append($0) }
                show(try F.decodeState(frame), in: view)
                let offered = view.stateButtonTitles.contains("Open the Markdown file")
                XCTAssertEqual(offered, path == Self.insideMd, "\(outcome) \(path)")
                if offered {
                    allSubviews(of: view).compactMap { $0 as? NSButton }.first { $0.title == "Open the Markdown file" }?.performClick(nil)
                    XCTAssertEqual(opened, [.path(label: "Open the Markdown file", path: path)], outcome)
                }
            }
        }
    }

    func testNoMarkdownButtonIsOfferedForABadPathWhenTodayIsOkOrUnknownAndTheLatestDayIsNotRenderable() throws {
        let bad = ["/tmp/standup-2026-12-02.md", NostromoHome.current.path + "/.claude/standup-reports/../x.md", ""]
        for kind in ["ok", "a_kind_from_a_newer_daemon"] {
            for outcome in ["malformed", "too_large", "newer_version"] {
                for path in bad + [Self.insideMd] {
                    var frame = try F.editLatest(try F.json("state-today-malformed")) {
                        $0["outcome"] = outcome; $0["malformed_code"] = "duplicate_id"
                        $0["md_path"] = path; $0["has_md"] = true
                    }
                    frame = try F.editState(frame) { $0["today_state"] = ["kind": kind] }
                    let (view, _) = makeView()
                    show(try F.decodeState(frame), in: view)
                    XCTAssertFalse(view.stateTexts.isEmpty, "\(kind) \(outcome) shows its line")
                    XCTAssertEqual(view.stateButtonTitles.contains("Open the Markdown file"), path == Self.insideMd,
                                   "\(kind) \(outcome) \(path)")
                }
            }
        }
    }

    func testOpeningAMarkdownPathDirectlyRefusesAnythingOutsideTheFolder() {
        let (view, _) = makeView()
        var opened: [WorkOpenTarget] = []
        view.opener = { opened.append($0) }
        for path in ["/tmp/x.md", "", NostromoHome.current.path + "/.claude/standup-reports/../x.md", "relative.md"] {
            view.openMarkdown(path: path)
        }
        XCTAssertTrue(opened.isEmpty)
        view.openMarkdown(path: Self.insideMd)
        XCTAssertEqual(opened.count, 1)
    }

    func testTheMarkdownButtonOpensTheFileThroughTheInjectedOpener() throws {
        let frame = try F.editLatest(try F.json("state-today-malformed")) {
            $0["md_path"] = Self.insideMd; $0["has_md"] = true
        }
        let (view, _) = makeView()
        var opened: [WorkOpenTarget] = []
        view.opener = { opened.append($0) }
        show(try F.decodeState(frame), in: view)
        let button = try XCTUnwrap(allSubviews(of: view).compactMap { $0 as? NSButton }
            .first { $0.title == "Open the Markdown file" })
        button.performClick(nil)
        XCTAssertEqual(opened, [.path(label: "Open the Markdown file", path: Self.insideMd)])
    }

    func testAnOkReportWithNoSectionsSaysThereIsNothingToReport() throws {
        let frame = try F.editReport(try todayFrame()) { $0["sections"] = [Any]() }
        let (view, _) = makeView()
        show(try F.decodeState(frame), in: view)
        XCTAssertTrue(view.stateTexts.contains("Nothing to report in this window."))
        XCTAssertFalse(view.topLineText.isEmpty, "the top line stays")
        XCTAssertEqual(view.outline.numberOfRows, 0)
    }

    func testNotSetUpAndAMissingFeatureEachShowTheirLine() throws {
        let (view, _) = makeView()
        show(try state("state-not-set-up"), in: view)
        XCTAssertEqual(view.stateTexts, ["Stand-up reports appear here when Teri writes them to ~/.claude/standup-reports."])
        show(try today(), in: view, featureAvailable: false)
        XCTAssertEqual(view.stateTexts, ["This Nostromo daemon does not provide stand-up reports yet; update it."])
        XCTAssertFalse(view.isTreeVisible)
    }

    func testEachDerivedDayShowsItsBannerOverTheLastReport() throws {
        let cases: [(golden: String, banner: String)] = [
            ("state-none-unknown", "No report for today yet."),
            ("state-derived-no_meeting", "No stand-up meeting today."),
            ("state-derived-cancelled", "Today's stand-up was cancelled."),
            ("state-derived-declined", "You declined today's stand-up."),
            ("state-derived-upcoming", "Today's report has not been written yet (meeting at 10:00 am CT)."),
            ("state-derived-missed", "No report was written before today's meeting."),
        ]
        for c in cases {
            let state = c.golden == "state-none-unknown" ? try self.state(c.golden) : try withLatest(c.golden)
            let dateLine = try XCTUnwrap(state.latest?.report?.dateLine)
            let (view, _) = makeView()
            show(state, in: view)
            XCTAssertEqual(view.bannerText, "\(c.banner) Showing \(dateLine).", c.golden)
            XCTAssertTrue(view.isTreeVisible, "\(c.golden): the last report stays on screen")
            XCTAssertNil(view.bannerButtonTitle)
        }
    }

    // MARK: - SM-11: live update

    private func newDigest(_ frame: F.JSON, headline: String? = nil) throws -> StandupState {
        var frame = try F.editLatest(frame) { $0["digest"] = "ffff-\(UUID().uuidString)" }
        if let headline { frame = try F.editItem(frame, id: "rm-1230") { $0["headline"] = headline } }
        return try F.decodeState(frame)
    }

    func testANewDigestRebuildsInPlaceKeepingFoldSelectionAndScroll() throws {
        let (view, _) = makeView(width: 500)
        show(try today(), in: view)
        view.outline.expandItem(try XCTUnwrap(view.nodeAt(row: try XCTUnwrap(view.row(forKey: "item:rm-1244")))))
        view.outline.collapseItem(try XCTUnwrap(view.nodeAt(row: try XCTUnwrap(view.row(forKey: "personal")))))
        view.select(key: "item:rm-1244")
        view.layoutSubtreeIfNeeded()

        show(try newDigest(try todayFrame(), headline: "A changed headline for the second item."), in: view)

        let item = try XCTUnwrap(view.nodeAt(row: try XCTUnwrap(view.row(forKey: "item:rm-1244"))))
        XCTAssertTrue(view.outline.isItemExpanded(item), "an unchanged id stays expanded")
        XCTAssertNil(view.row(forKey: "item:p-1"), "a collapsed section stays collapsed")
        XCTAssertEqual(view.currentSelection?.key, "item:rm-1244", "the selection survives")
        let changed = try XCTUnwrap(view.row(forKey: "item:rm-1230"))
        XCTAssertTrue(try XCTUnwrap(view.nodeAt(row: changed)).plainText.hasPrefix("A changed headline"))
    }

    func testWhileAnOlderDayIsShownANewDigestOnlyOffersToShowToday() throws {
        let rig = makeRig(state: try F.decodeState(try F.editState(try todayFrame()) { $0["last_good"] = "2026-12-08" }))
        rig.surface.select(.standup)
        rig.standup.requestDay("2026-12-08")
        let requestId = try XCTUnwrap(rig.sent.frames.last?.requestId)
        rig.standup.resolve(day: try F.day("day-f18"), requestId: requestId)
        rig.view.showOlder(date: "2026-12-08")
        XCTAssertEqual(rig.view.shownDay?.date, "2026-12-08")
        XCTAssertEqual(rig.view.bannerButtonTitle, "Back to today")

        rig.standup.apply(state: try newDigest(try F.editState(try todayFrame()) { $0["last_good"] = "2026-12-08" }))
        XCTAssertTrue(waitUntil { rig.view.bannerText == "Today's report is ready." })

        XCTAssertEqual(rig.view.bannerButtonTitle, "Show")
        XCTAssertEqual(rig.view.shownDay?.date, "2026-12-08", "the shown day does not change")
        let button = try XCTUnwrap(allSubviews(of: rig.view.bannerContainer).compactMap { $0 as? NSButton }.first)
        button.performClick(nil)
        XCTAssertEqual(rig.view.shownDay?.date, "2026-12-02")
    }

    func testShowTheLastGoodReportRequestsThatDayOnce() throws {
        let skipped = try state("state-today-skipped")
        let state = try F.decodeState(try F.editState(try F.json("state-today-skipped")) { $0["last_good"] = "2026-12-01" })
        XCTAssertNil(skipped.lastGood)
        let rig = makeRig(state: state)
        rig.surface.select(.standup)
        XCTAssertTrue(waitUntil { rig.view.stateButtonTitles == ["Show the last good report"] })
        let button = try XCTUnwrap(allSubviews(of: rig.view).compactMap { $0 as? NSButton }
            .first { $0.title == "Show the last good report" })

        button.performClick(nil)
        button.performClick(nil)

        XCTAssertEqual(rig.sent.frames.map(\.date), ["2026-12-01"])
        XCTAssertEqual(rig.view.shownOlderDate, "2026-12-01")
    }

    // MARK: - SM-12: remembered fold state

    private func flushed(_ rig: Rig, until condition: @escaping (TeriViewState) -> Bool) -> Bool {
        waitUntil(3) { condition(TeriViewState.load(from: rig.defaults)) }
    }

    /// The remembered collapsed section paths, once they equal `expected` (the failure message shows what was stored).
    private func expectCollapsed(_ rig: Rig, _ expected: [String], line: UInt = #line) {
        _ = flushed(rig) { $0[.standup].collapsedSectionPaths == expected }
        XCTAssertEqual(TeriViewState.load(from: rig.defaults)[.standup].collapsedSectionPaths, expected, line: line)
    }

    /// The golden's report, dated another day.
    private func otherDay() throws -> StandupState {
        try F.decodeState(try F.editLatest(try todayFrame()) {
            $0["date"] = "2026-12-03"
            $0["digest"] = "other-day"
        })
    }

    func testCollapsedSectionsSurviveANewReportAndARelaunchButItemExpansionIsPerDay() throws {
        let rig = makeRig(state: try today())
        rig.surface.select(.standup)
        XCTAssertTrue(waitUntil { rig.view.isTreeVisible })
        rig.view.outline.collapseItem(try XCTUnwrap(rig.view.nodeAt(row: try XCTUnwrap(rig.view.row(forKey: "personal")))))
        rig.view.outline.expandItem(try XCTUnwrap(rig.view.nodeAt(row: try XCTUnwrap(rig.view.row(forKey: "item:rm-1244")))))
        expectCollapsed(rig, ["personal"])
        XCTAssertTrue(flushed(rig) { $0[.standup].expandedItems == StandupExpansion(date: "2026-12-02", ids: ["rm-1244"]) })

        // A report for another date: personal stays collapsed, item expansion starts empty.
        rig.standup.apply(state: try otherDay())
        XCTAssertTrue(waitUntil { rig.view.shownDay?.date == "2026-12-03" })
        XCTAssertNotNil(rig.view.row(forKey: "personal"))
        XCTAssertNil(rig.view.row(forKey: "item:p-1"), "personal is still collapsed")
        XCTAssertFalse(rows(rig.view).contains { if case .detail = $0.kind { return true } else { return false } })

        // Relaunch: a new surface on the same defaults, with another day's report.
        let relaunched = makeRig(defaults: rig.defaults, state: try otherDay())
        relaunched.surface.select(.standup)
        XCTAssertTrue(waitUntil { relaunched.view.isTreeVisible })
        XCTAssertNotNil(relaunched.view.row(forKey: "personal"))
        XCTAssertNil(relaunched.view.row(forKey: "item:p-1"), "the collapse survives a relaunch")
        XCTAssertFalse(relaunched.view.outline.isItemExpanded(
            try XCTUnwrap(relaunched.view.nodeAt(row: try XCTUnwrap(relaunched.view.row(forKey: "item:rm-1244"))))),
            "item expansion belongs to its own day")
    }

    func testItemExpansionOfTheSameDaySurvivesARelaunch() throws {
        let rig = makeRig(state: try today())
        rig.surface.select(.standup)
        XCTAssertTrue(waitUntil { rig.view.isTreeVisible })
        rig.view.outline.expandItem(try XCTUnwrap(rig.view.nodeAt(row: try XCTUnwrap(rig.view.row(forKey: "item:rm-1244")))))
        XCTAssertTrue(flushed(rig) { $0[.standup].expandedItems?.ids == ["rm-1244"] })

        let relaunched = makeRig(defaults: rig.defaults, state: try today())
        relaunched.surface.select(.standup)
        XCTAssertTrue(waitUntil { relaunched.view.isTreeVisible })
        XCTAssertTrue(relaunched.view.outline.isItemExpanded(
            try XCTUnwrap(relaunched.view.nodeAt(row: try XCTUnwrap(relaunched.view.row(forKey: "item:rm-1244"))))))
    }

    func testCollapseAllClearsTheRememberedCollapses() throws {
        let rig = makeRig(state: try today())
        rig.surface.select(.standup)
        XCTAssertTrue(waitUntil { rig.view.isTreeVisible })
        rig.view.outline.collapseItem(try XCTUnwrap(rig.view.nodeAt(row: try XCTUnwrap(rig.view.row(forKey: "personal")))))
        expectCollapsed(rig, ["personal"])

        rig.view.collapseAllControl.performClick(nil)

        expectCollapsed(rig, [])
    }

    // MARK: - SM-13: VoiceOver

    func testSectionRowsReadTitleSectionAndCountWithTheirLevelAndExpandedState() throws {
        let (view, _) = makeView()
        show(try today(), in: view)

        let referrals = try XCTUnwrap(view.rowView(atRow: try XCTUnwrap(view.row(forKey: "carefeed/referrals"))))
        XCTAssertEqual(referrals.accessibilityLabel(), "Referrals (RM), section, 5 items")
        XCTAssertEqual(referrals.accessibilityDisclosureLevel(), 1, "0-based: Carefeed is 0")
        XCTAssertTrue(referrals.isAccessibilityExpanded())
        XCTAssertTrue(referrals.isAccessibilityDisclosed())
        let root = try XCTUnwrap(view.rowView(atRow: try XCTUnwrap(view.row(forKey: "carefeed"))))
        XCTAssertEqual(root.accessibilityDisclosureLevel(), 0)
        let reviews = try XCTUnwrap(view.rowView(atRow: try XCTUnwrap(view.row(forKey: "carefeed/reviews"))))
        XCTAssertEqual(reviews.accessibilityLabel(), "Reviews, section, 2 items, Reviewed 14 PRs from 6 people")
        let single = try XCTUnwrap(view.rowView(atRow: try XCTUnwrap(view.row(forKey: "carefeed/ops"))))
        XCTAssertEqual(single.accessibilityLabel(), "Ops and incidents, section, 1 item")
    }

    func testItemAndDetailRowsReadTheirContentAndTheirOpenState() throws {
        let state = try today()
        let (view, _) = makeView(width: 500)
        show(state, in: view)
        let headline = try item("rm-1221", in: state).headline

        let itemRow = try XCTUnwrap(view.rowView(atRow: try XCTUnwrap(view.row(forKey: "item:rm-1221"))))
        XCTAssertEqual(itemRow.accessibilityLabel(), "\(headline), Series, RM-1221, Done")
        XCTAssertFalse(itemRow.isAccessibilityExpanded())
        XCTAssertEqual(itemRow.accessibilityDisclosureLevel(), 3)
        let prOnly = try XCTUnwrap(view.rowView(atRow: try XCTUnwrap(view.row(forKey: "item:nt-1"))))
        XCTAssertTrue(try XCTUnwrap(prOnly.accessibilityLabel()).hasSuffix("Needs a ticket, referral-monitor#923"))

        view.outline.expandItem(try XCTUnwrap(view.nodeAt(row: try XCTUnwrap(view.row(forKey: "item:rm-1244")))))
        view.layoutSubtreeIfNeeded()
        let open = try XCTUnwrap(view.rowView(atRow: try XCTUnwrap(view.row(forKey: "item:rm-1244"))))
        XCTAssertTrue(open.isAccessibilityExpanded())
        let cause = try XCTUnwrap(view.rowView(atRow: try XCTUnwrap(view.row(forKey: "item:rm-1244/d/0"))))
        XCTAssertEqual(cause.accessibilityLabel(),
                       "Cause: The reconciliation treated a hospital-side drop as a lost referral.")
        XCTAssertEqual(cause.accessibilityDisclosureLevel(), open.accessibilityDisclosureLevel() + 1)
        let plain = try XCTUnwrap(view.rowView(atRow: try XCTUnwrap(view.row(forKey: "item:rm-1244/d/4"))))
        XCTAssertEqual(plain.accessibilityLabel(), "A plain string detail with no label.")
    }

    func testButtonsBannersStateLinesAndTheTopLineAreAccessibilityElementsWithText() throws {
        let (view, _) = makeView()
        show(try withLatest("state-derived-cancelled"), in: view)
        XCTAssertEqual(view.expandAllControl.accessibilityLabel() ?? view.expandAllControl.title, "Expand all")
        XCTAssertEqual(view.collapseAllControl.accessibilityLabel() ?? view.collapseAllControl.title, "Collapse all")
        XCTAssertTrue(view.bannerContainer.isAccessibilityElement())
        XCTAssertEqual(view.bannerContainer.accessibilityLabel(), view.bannerText)
        XCTAssertTrue(view.topLineField.isAccessibilityElement() || view.topLineField.accessibilityLabel() != nil)
        XCTAssertEqual(view.topLineField.accessibilityLabel(), view.topLineText)

        show(try state("state-today-skipped"), in: view)
        let line = try XCTUnwrap(allSubviews(of: view).compactMap { $0 as? NSTextField }
            .first { $0.stringValue.hasPrefix("No report today.") })
        XCTAssertTrue(line.isAccessibilityElement())
        XCTAssertEqual(line.accessibilityLabel(), line.stringValue)
    }

    // MARK: - SM-14: the keyboard-only path

    func testTheWholeTreeIsReachableFromTheKeyboardAlone() throws {
        let rig = makeRig(state: try today())
        onTodos(rig)
        var opened: [WorkOpenTarget] = []
        rig.surface.standupDetail.opener = { opened.append($0) }

        XCTAssertTrue(rig.surface.performKeyEquivalent(with: keyEvent(.six, window: rig.window, flags: .command)))
        XCTAssertTrue(waitUntil { rig.window.firstResponder === rig.view.outline })
        let defaultRows = rig.view.outline.numberOfRows

        for _ in 0..<4 { press(rig, .down) }   // carefeed, referrals, done, rm-1221
        XCTAssertEqual(rig.view.currentSelection?.key, "item:rm-1221")
        press(rig, .right)
        let itemRow = rig.view.outline.selectedRow
        XCTAssertTrue(rig.view.outline.isItemExpanded(try XCTUnwrap(rig.view.nodeAt(row: itemRow))), "→ expands")
        press(rig, .down)
        guard case .ticketLine? = rig.view.nodeAt(row: rig.view.outline.selectedRow).map(\.kind) else {
            return XCTFail("↓ moved into the item's first child")
        }
        press(rig, .left)
        XCTAssertEqual(rig.view.outline.selectedRow, itemRow, "← on a child moves to its parent")
        press(rig, .left, .command)
        XCTAssertFalse(rig.view.outline.isItemExpanded(try XCTUnwrap(rig.view.nodeAt(row: itemRow))), "⌘← collapses")

        press(rig, .right, [.command, .option])
        XCTAssertGreaterThan(rig.view.outline.numberOfRows, defaultRows, "⌥⌘→ shows every detail")
        XCTAssertNotNil(rig.view.row(forKey: "item:rm-1244/d/0/0/0/0"))
        press(rig, .left, [.command, .option])
        XCTAssertEqual(rig.view.outline.numberOfRows, defaultRows, "⌥⌘← is the default fold")

        rig.view.select(key: "item:rm-1221")
        XCTAssertTrue(rig.surface.performKeyEquivalent(with: keyEvent(.o, window: rig.window, flags: .command)))
        XCTAssertEqual(opened, [.url(label: "Open RM-1221 in Jira",
                                     url: URL(string: "https://example.atlassian.net/browse/RM-1221")!)])
    }

    func testReturnTogglesAnItemAndLeftOnACollapsedRowMovesToItsParent() throws {
        let rig = makeRig(state: try today())
        onTodos(rig)
        _ = rig.surface.performKeyEquivalent(with: keyEvent(.six, window: rig.window, flags: .command))
        XCTAssertTrue(waitUntil { rig.window.firstResponder === rig.view.outline })
        for _ in 0..<4 { press(rig, .down) }
        let itemRow = rig.view.outline.selectedRow
        let node = try XCTUnwrap(rig.view.nodeAt(row: itemRow))

        press(rig, .enter)
        XCTAssertTrue(rig.view.outline.isItemExpanded(node))
        press(rig, .enter)
        XCTAssertFalse(rig.view.outline.isItemExpanded(node))
        press(rig, .left)
        XCTAssertEqual(rig.view.currentSelection?.key, "carefeed/referrals/done", "← on a collapsed item goes to its section")
    }

    func testCommandOWithNothingSelectedAndCommandRAndCommandFAreNotHandledOnTheTab() throws {
        let rig = makeRig(state: try today())
        rig.surface.select(.standup)
        XCTAssertTrue(waitUntil { rig.view.isTreeVisible })
        XCTAssertTrue(rig.window.makeFirstResponder(rig.view.outline))
        rig.view.outline.deselectAll(nil)
        rig.view.layoutSubtreeIfNeeded()

        XCTAssertFalse(rig.surface.performKeyEquivalent(with: keyEvent(.o, window: rig.window, flags: .command)),
                       "nothing is selected, so there is nothing to open")
        XCTAssertFalse(rig.surface.performKeyEquivalent(with: keyEvent(.r, window: rig.window, flags: .command)),
                       "the daemon watches the folder: no refresh")
        XCTAssertFalse(rig.surface.performKeyEquivalent(with: keyEvent(.f, window: rig.window, flags: .command)),
                       "no search in this tab")
    }

    // MARK: - SM-15: the bet

    private func assertLandedOnLatest(_ rig: Rig, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertEqual(rig.surface.selectedTab, .standup, file: file, line: line)
        XCTAssertTrue(waitUntil { rig.view.isTreeVisible && rig.window.firstResponder === rig.view.outline },
                      "the outline never took the keyboard: \(String(describing: rig.window.firstResponder))",
                      file: file, line: line)
        rig.surface.layoutSubtreeIfNeeded()
        XCTAssertEqual(rig.view.shownDay?.date, "2026-12-02", "the latest day", file: file, line: line)
        XCTAssertNil(rig.view.shownOlderDate, file: file, line: line)
        XCTAssertTrue(isAtTop(rig.view), "scrolled to the top: \(rig.view.scrollView.contentView.bounds.origin)",
                      file: file, line: line)
        let headlines = rows(rig.view).filter(\.isItem).count
        XCTAssertEqual(headlines, 14, "every headline has a row in the default fold", file: file, line: line)
        assertNoTruncation(rig.view, file: file, line: line)
    }

    func testCommandSixFromAnotherTabLandsOnTodaysReportWithEveryHeadlineShowing() throws {
        let rig = makeRig(state: try today())
        onTodos(rig)

        XCTAssertTrue(rig.surface.performKeyEquivalent(with: keyEvent(.six, window: rig.window, flags: .command)))

        assertLandedOnLatest(rig)
    }

    func testCommandSixOnAFreshlyBuiltSurfaceWithRestoredDefaultsLandsOnTheReport() throws {
        let first = makeRig(state: try today())
        first.surface.select(.standup)
        XCTAssertTrue(waitUntil { first.view.isTreeVisible })
        first.view.outline.collapseItem(try XCTUnwrap(first.view.nodeAt(row: try XCTUnwrap(first.view.row(forKey: "personal")))))
        expectCollapsed(first, ["personal"])
        first.surface.select(.todos)
        _ = flushed(first) { $0.selectedTab == .todos }

        let relaunched = makeRig(defaults: first.defaults, state: try today())
        onTodos(relaunched)
        XCTAssertTrue(relaunched.surface.performKeyEquivalent(with: keyEvent(.six, window: relaunched.window, flags: .command)))

        XCTAssertEqual(relaunched.surface.selectedTab, .standup)
        XCTAssertTrue(waitUntil { relaunched.view.isTreeVisible && relaunched.window.firstResponder === relaunched.view.outline })
        XCTAssertTrue(isAtTop(relaunched.view))
        XCTAssertNil(relaunched.view.row(forKey: "item:p-1"), "the remembered collapse is applied")
        assertNoTruncation(relaunched.view)
    }

    func testCommandSixBeforeTheFrameShowsLoadingThenTheReportFromTheTopWithTheKeyboardInTheTree() throws {
        let rig = makeRig()
        onTodos(rig)

        XCTAssertTrue(rig.surface.performKeyEquivalent(with: keyEvent(.six, window: rig.window, flags: .command)))
        XCTAssertEqual(rig.surface.tabButtonTitle(.standup), "Stand-up ◌ Loading")
        XCTAssertFalse(rig.view.isTreeVisible)

        rig.standup.apply(state: try today())

        assertLandedOnLatest(rig)
    }

    func testCommandSixShowsTheLatestDayEvenWhenALastGoodDayWasOpenEarlier() throws {
        let state = try F.decodeState(try F.editState(try todayFrame()) { $0["last_good"] = "2026-12-08" })
        let rig = makeRig(state: state)
        rig.surface.select(.standup)
        rig.standup.requestDay("2026-12-08")
        rig.standup.resolve(day: try F.day("day-f18"), requestId: try XCTUnwrap(rig.sent.frames.last?.requestId))
        rig.view.showOlder(date: "2026-12-08")
        XCTAssertEqual(rig.view.shownDay?.date, "2026-12-08")
        onTodos(rig)

        XCTAssertTrue(rig.surface.performKeyEquivalent(with: keyEvent(.six, window: rig.window, flags: .command)))

        assertLandedOnLatest(rig)
    }

    func testCommandSixScrollsAPreviouslyScrolledTreeBackToTheTop() throws {
        let rig = makeRig(state: try today(), size: NSSize(width: 1000, height: 300))
        rig.surface.select(.standup)
        XCTAssertTrue(waitUntil { rig.view.isTreeVisible })
        rig.surface.layoutSubtreeIfNeeded()
        rig.view.scrollView.contentView.scroll(to: NSPoint(x: 0, y: 200))
        rig.view.scrollView.reflectScrolledClipView(rig.view.scrollView.contentView)
        XCTAssertFalse(isAtTop(rig.view), "precondition: the tree is scrolled")
        onTodos(rig)

        XCTAssertTrue(rig.surface.performKeyEquivalent(with: keyEvent(.six, window: rig.window, flags: .command)))

        XCTAssertTrue(waitUntil { self.isAtTop(rig.view) })
    }
}
