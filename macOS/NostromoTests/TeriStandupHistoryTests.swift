import XCTest
import AppKit

// Stand-up tab, part 2, from the user's side: picking an earlier day (the date pop-up, ⌘[ ⌘]), the "today's
// report is ready" banner, Copy (menu, button, ⌘C), the new-report dot on the tab, Send to agent, and the
// report text size. Headless, like `TeriStandupTabTests`: an offscreen window, real key events, the daemon's
// golden frames (`StandupFixtures`) mutated through JSON where a state has no golden, a private pasteboard per
// test, and nothing waits a fixed time (the run loop is pumped until a condition holds).
//
// The F1 golden has 14 items, so the tab reads "Stand-up 14".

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

private func allSubviews(of view: NSView) -> [NSView] {
    view.subviews + view.subviews.flatMap(allSubviews(of:))
}

/// A key-down for a character with modifiers (⌘ by default).
private func keyEvent(_ characters: String, flags: NSEvent.ModifierFlags = .command, window: NSWindow? = nil,
                      keyCode: UInt16 = 0) -> NSEvent {
    NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: flags, timestamp: 0,
                     windowNumber: window?.windowNumber ?? 0, context: nil,
                     characters: characters, charactersIgnoringModifiers: characters,
                     isARepeat: false, keyCode: keyCode)!
}

private final class SentLog {
    var frames: [StandupDayRequestFrame] = []
}

private final class IDLog {
    var ids: [String] = []
}

/// Records preview requests and never answers (so nothing can be sent).
private final class RecordingPreviewer: SendPreviewing {
    private(set) var requested: [String] = []
    func requestSendPreview(_ itemId: String, completion: @escaping (WorkResponse) -> Void) {
        requested.append(itemId)
    }
}

final class TeriStandupHistoryTests: XCTestCase {

    /// The pasteboard holds the string and nothing else (macOS adds its legacy alias for a string by itself).
    private func onlyPlainText(_ board: NSPasteboard) -> Bool {
        let allowed: Set<String> = ["public.utf8-plain-text", "NSStringPboardType"]
        let types = Set((board.types ?? []).map(\.rawValue))
        return types.contains("public.utf8-plain-text") && types.isSubset(of: allowed)
    }
    private typealias F = StandupFixtures

    private var suites: [String] = []
    private var pasteboards: [NSPasteboard] = []

    override func tearDown() {
        for name in suites { UserDefaults(suiteName: name)?.removePersistentDomain(forName: name) }
        suites.removeAll()
        for board in pasteboards { board.releaseGlobally() }
        pasteboards.removeAll()
        super.tearDown()
    }

    private func makeDefaults() -> UserDefaults {
        let name = "nostromo.tests.standupHistory.\(UUID().uuidString)"
        suites.append(name)
        return UserDefaults(suiteName: name)!
    }

    private func makePasteboard() -> NSPasteboard {
        let board = NSPasteboard(name: NSPasteboard.Name("nostromo.tests.standupHistory.\(UUID().uuidString)"))
        pasteboards.append(board)
        return board
    }

    // MARK: Fixtures

    private static var copyDirectory: URL {
        URL(fileURLWithPath: #filePath)
            .deletingLastPathComponent()   // NostromoTests
            .deletingLastPathComponent()   // macOS
            .deletingLastPathComponent()   // repo root
            .appendingPathComponent("tests/fixtures/standup/copy")
    }

    private func expectedText(_ name: String) throws -> String {
        String(decoding: try Data(contentsOf: Self.copyDirectory.appendingPathComponent(name)), as: UTF8.self)
    }

    private func todayFrame() throws -> F.JSON { try F.json("state-f1-today") }

    private func today() throws -> StandupState { try F.state("state-f1-today") }

    private func entry(_ date: String, _ outcome: String, items: Int? = nil) -> F.JSON {
        var entry: F.JSON = ["date": date, "outcome": outcome,
                             "has_json": outcome != "markdown_only", "has_md": outcome == "markdown_only"]
        if let items { entry["item_count"] = items }
        return entry
    }

    /// Wed 12-02 (the latest, 14 items), Tue 12-01 and Mon 11-30.
    private var standardDays: [F.JSON] {
        [entry("2026-12-02", "ok", items: 14), entry("2026-12-01", "ok", items: 9), entry("2026-11-30", "ok", items: 5)]
    }

    private func frame(days: [F.JSON]) throws -> F.JSON {
        try F.editState(try todayFrame()) { $0["days"] = days }
    }

    private func state(days: [F.JSON]) throws -> StandupState { try F.decodeState(try frame(days: days)) }

    /// The same latest day with a new digest (the report was rewritten).
    private func rewritten(_ frame: F.JSON) throws -> StandupState {
        try F.decodeState(try F.editLatest(frame) { $0["digest"] = "rewritten-\(UUID().uuidString)" })
    }

    /// The golden's report, dated `date`, as an older day.
    private func olderDay(_ date: String, dateLine: String? = nil, windowLine: String? = nil) throws -> StandupDay {
        var latest = try XCTUnwrap(try XCTUnwrap(todayFrame()["state"] as? F.JSON)["latest"] as? F.JSON)
        latest["date"] = date
        latest["digest"] = "older-\(date)"
        var report = try XCTUnwrap(latest["report"] as? F.JSON)
        report["date_line"] = dateLine ?? date
        if let windowLine { report["window_line"] = windowLine }
        latest["report"] = report
        return try decodeDay(latest)
    }

    private func decodeDay(_ json: F.JSON) throws -> StandupDay {
        try JSONDecoder().decode(StandupDay.self, from: try JSONSerialization.data(withJSONObject: json))
    }

    private func dayWithoutReport(_ date: String, outcome: String, mdPath: String? = nil) throws -> StandupDay {
        var json: F.JSON = ["date": date, "outcome": outcome, "digest": "x-\(date)", "has_md": mdPath != nil]
        if let mdPath { json["md_path"] = mdPath }
        return try decodeDay(json)
    }

    private func dates(back count: Int, from start: String = "2026-12-02") -> [String] {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(identifier: "UTC")!
        let formatter = DateFormatter()
        formatter.calendar = calendar
        formatter.timeZone = calendar.timeZone
        formatter.locale = Locale(identifier: "en_US_POSIX")
        formatter.dateFormat = "yyyy-MM-dd"
        let first = formatter.date(from: start)!
        return (0..<count).map { formatter.string(from: calendar.date(byAdding: .day, value: -$0, to: first)!) }
    }

    private func manyDays(_ count: Int) -> (state: StandupState, dates: [String]) {
        let list = dates(back: count)
        let entries = list.enumerated().map { $0.offset == 0 ? entry($0.element, "ok", items: 14) : entry($0.element, "skipped") }
        return ((try? state(days: entries)) ?? StandupState(), list)
    }

    private func allSections(_ sections: [StandupSection]) -> [StandupSection] {
        sections.flatMap { [$0] + allSections($0.sections) }
    }

    private func item(_ id: String, in state: StandupState) throws -> StandupItem {
        try XCTUnwrap(allSections(try XCTUnwrap(state.latest?.report).sections).flatMap(\.items).first { $0.id == id })
    }

    private static var insideMd: String { StandupLinkPolicy.reportsFolder + "/2026-11-28.md" }

    // MARK: Rigs

    /// A bare report view in an offscreen window, copying to a private pasteboard.
    private func makeView(width: CGFloat = 420, height: CGFloat = 700) -> (view: StandupReportView, pasteboard: NSPasteboard) {
        let window = makeRigWindow(self, size: NSSize(width: width, height: height))
        let view = StandupReportView()
        let board = makePasteboard()
        view.pasteboard = board
        view.frame = window.contentView!.bounds
        view.autoresizingMask = [.width, .height]
        window.contentView!.addSubview(view)
        view.layoutSubtreeIfNeeded()
        return (view, board)
    }

    private func show(_ state: StandupState?, in view: StandupReportView) {
        view.apply(state: state, featureAvailable: true)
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
        let pasteboard: NSPasteboard
        let sends: IDLog
        var view: StandupReportView { surface.standupView }
    }

    private func makeRig(defaults: UserDefaults? = nil, state: StandupState? = nil, sendAvailable: Bool = false,
                         size: NSSize = NSSize(width: 1000, height: 700)) -> Rig {
        let standup = StandupStore()
        let sent = SentLog()
        standup.sendFrame = { sent.frames.append($0) }
        standup.sendAvailable = sendAvailable
        if let state { standup.apply(state: state) }
        let defaults = defaults ?? makeDefaults()
        let window = makeRigWindow(self, size: size)
        let surface = TeriSurfaceView(store: WorkStore(), standup: standup, defaults: defaults,
                                      center: NotificationCenter(), scheduler: .main)
        let board = makePasteboard()
        surface.standupView.pasteboard = board
        let sends = IDLog()
        surface.onSendToAgent = { sends.ids.append($0) }
        surface.frame = window.contentView!.bounds
        surface.autoresizingMask = [.width, .height]
        window.contentView!.addSubview(surface)
        surface.layoutSubtreeIfNeeded()
        return Rig(standup: standup, defaults: defaults, window: window, surface: surface, sent: sent,
                   pasteboard: board, sends: sends)
    }

    /// The rig on the Stand-up tab with the report drawn.
    private func makeShownRig(state: StandupState? = nil, sendAvailable: Bool = false,
                              defaults: UserDefaults? = nil) throws -> Rig {
        let rig = makeRig(defaults: defaults, state: try state ?? today(), sendAvailable: sendAvailable)
        rig.surface.select(.standup)
        XCTAssertTrue(waitUntil { rig.view.isTreeVisible }, "the report never appeared")
        return rig
    }

    private func onTodos(_ rig: Rig) {
        rig.surface.select(.todos)
        _ = waitUntil(2) { (rig.window.firstResponder as? NSView)?.isDescendant(of: rig.surface) == true }
    }

    /// Answer the request the view made for `day` (the daemon's reply), then wait for it to be drawn.
    private func deliver(_ day: StandupDay, to rig: Rig, file: StaticString = #filePath, line: UInt = #line) throws {
        let request = try XCTUnwrap(rig.sent.frames.last { $0.date == day.date }, "\(day.date) was never requested",
                                    file: file, line: line)
        rig.standup.resolve(day: day, requestId: request.requestId)
    }

    /// Pick `date` in the view and deliver its report.
    @discardableResult
    private func openDay(_ date: String, in rig: Rig, dateLine: String? = nil, file: StaticString = #filePath,
                      line: UInt = #line) throws -> StandupDay {
        rig.view.chooseDate(date)
        let day = try olderDay(date, dateLine: dateLine)
        try deliver(day, to: rig, file: file, line: line)
        XCTAssertTrue(waitUntil { rig.view.shownDay?.date == date }, "\(date) was never drawn", file: file, line: line)
        return day
    }

    private func rows(_ view: StandupReportView) -> [StandupOutlineNode] {
        (0..<view.outline.numberOfRows).compactMap { view.nodeAt(row: $0) }
    }

    private func standupButton(_ rig: Rig) throws -> NSButton {
        try XCTUnwrap(allSubviews(of: rig.surface).compactMap { $0 as? NSButton }.first { $0.title.hasPrefix("Stand-up") })
    }

    // MARK: - SH-1: the date pop-up

    func testTheDatePopUpListsExactlyTheListedDatesNewestFirstWithAMarkerForEachOutcome() throws {
        let days = [
            entry("2026-12-02", "ok", items: 23),
            entry("2026-12-01", "skipped"),
            entry("2026-11-30", "failed"),
            entry("2026-11-29", "malformed"),
            entry("2026-11-28", "markdown_only"),
            entry("2026-11-27", "ok", items: 7),
        ]
        let (view, _) = makeView()
        show(try state(days: days), in: view)

        XCTAssertTrue(view.isDateControlVisible)
        XCTAssertEqual(view.dateMenuTitles, [
            "Wed 12-02 · 23 items",
            "Tue 12-01 · Skipped",
            "Mon 11-30 · Failed",
            "Sun 11-29 · Could not be read",
            "Sat 11-28 · Markdown only",
            "Fri 11-27 · 7 items",
        ])
        XCTAssertFalse(view.dateMenuTitles.contains { $0.hasPrefix("Thu 11-26") }, "a date the daemon did not list is not offered")
        XCTAssertEqual(view.selectedDateMenuTitle, "Wed 12-02 · 23 items", "the shown date is selected")
    }

    func testAnUnreadableLargeOrNewerVersionDayIsListedAsCouldNotBeRead() throws {
        let days = [entry("2026-12-02", "ok", items: 14), entry("2026-12-01", "too_large"), entry("2026-11-30", "newer_version")]
        let (view, _) = makeView()
        show(try state(days: days), in: view)
        XCTAssertEqual(view.dateMenuTitles.dropFirst(), ["Tue 12-01 · Could not be read", "Mon 11-30 · Could not be read"])
    }

    func testThreeHundredSixtyFiveListedDatesAllRenderAndAreAllReachable() throws {
        let (state, list) = manyDays(365)
        XCTAssertEqual(state.days.count, 365)
        let rig = try makeShownRig(state: state)
        XCTAssertTrue(waitUntil { rig.view.isDateControlVisible })

        XCTAssertEqual(rig.view.dateMenuTitles.count, 365)
        XCTAssertEqual(rig.view.listedDates, list)

        rig.view.chooseDate(list[364])
        XCTAssertEqual(rig.sent.frames.map(\.date), [list[364]], "the oldest listed date can be opened")
        XCTAssertEqual(rig.view.shownDate, list[364])
    }

    func testOnlyThreeHundredSixtyFiveOfThreeHundredSixtySixDatesRenderAndTheLastIsNeverRequested() throws {
        let (state, list) = manyDays(366)
        XCTAssertEqual(state.days.count, 366)
        let rig = try makeShownRig(state: state)
        XCTAssertTrue(waitUntil { rig.view.isDateControlVisible })

        XCTAssertEqual(rig.view.dateMenuTitles.count, 365)
        XCTAssertEqual(rig.view.listedDates, Array(list.prefix(365)))

        rig.view.chooseDate(list[365])
        rig.view.chooseDateMenuItem(at: 365)
        XCTAssertTrue(rig.sent.frames.isEmpty, "the 366th date is never requested: \(rig.sent.frames.map(\.date))")
        XCTAssertEqual(rig.view.shownDate, "2026-12-02", "and nothing changes on screen")

        rig.view.chooseDate(list[364])
        XCTAssertEqual(rig.sent.frames.map(\.date), [list[364]], "the 365th still works")
    }

    func testChoosingADateInThePopUpRequestsItOnceAndShowsItWhenItArrives() throws {
        let rig = try makeShownRig(state: try state(days: standardDays))
        XCTAssertTrue(waitUntil { rig.view.isDateControlVisible })

        rig.view.chooseDateMenuItem(at: 1)
        rig.view.chooseDateMenuItem(at: 1)

        XCTAssertEqual(rig.sent.frames.map(\.date), ["2026-12-01"], "asked once")
        try deliver(try olderDay("2026-12-01", dateLine: "Tue 12-1"), to: rig)
        XCTAssertTrue(waitUntil { rig.view.shownDay?.date == "2026-12-01" })
        XCTAssertEqual(rig.view.selectedDateMenuTitle, "Tue 12-01 · 9 items")
    }

    // MARK: - SH-2: stepping with the keyboard

    func testCommandBracketsStepToTheOlderAndNewerListedDateRequestingEachDayOnce() throws {
        let rig = try makeShownRig(state: try state(days: standardDays))
        XCTAssertTrue(waitUntil { rig.view.isDateControlVisible })

        XCTAssertTrue(rig.view.handleShortcut(keyEvent("[")))
        XCTAssertEqual(rig.sent.frames.map(\.date), ["2026-12-01"])
        try deliver(try olderDay("2026-12-01"), to: rig)
        XCTAssertTrue(waitUntil { rig.view.shownDay?.date == "2026-12-01" })

        XCTAssertTrue(rig.view.handleShortcut(keyEvent("[")))
        XCTAssertEqual(rig.sent.frames.map(\.date), ["2026-12-01", "2026-11-30"])
        try deliver(try olderDay("2026-11-30"), to: rig)
        XCTAssertTrue(waitUntil { rig.view.shownDay?.date == "2026-11-30" })

        XCTAssertTrue(rig.view.handleShortcut(keyEvent("]")))
        XCTAssertTrue(waitUntil { rig.view.shownDay?.date == "2026-12-01" })
        XCTAssertTrue(rig.view.handleShortcut(keyEvent("]")))
        XCTAssertTrue(waitUntil { rig.view.shownDay?.date == "2026-12-02" })
        XCTAssertNil(rig.view.shownOlderDate, "the newest date is the latest report, not an older view")
        XCTAssertEqual(rig.sent.frames.map(\.date), ["2026-12-01", "2026-11-30"], "going back to a fetched day asks for nothing")
    }

    func testAtEitherEndOfTheListStepsChangeNothingAndRequestNothing() throws {
        let rig = try makeShownRig(state: try state(days: standardDays))
        XCTAssertTrue(waitUntil { rig.view.isDateControlVisible })

        rig.view.handleShortcut(keyEvent("]"))   // already on the newest
        XCTAssertEqual(rig.view.shownDate, "2026-12-02")
        XCTAssertTrue(rig.sent.frames.isEmpty)

        try openDay("2026-11-30", in: rig)
        let requests = rig.sent.frames.count
        rig.view.handleShortcut(keyEvent("["))   // already on the oldest
        settle(0.1)
        XCTAssertEqual(rig.view.shownDate, "2026-11-30")
        XCTAssertEqual(rig.view.shownDay?.date, "2026-11-30")
        XCTAssertEqual(rig.sent.frames.count, requests)
    }

    func testTheLatestButtonReturnsToTheNewestDate() throws {
        let rig = try makeShownRig(state: try state(days: standardDays))
        XCTAssertTrue(waitUntil { rig.view.isDateControlVisible })
        XCTAssertFalse(rig.view.latestControl.isEnabled, "nothing to go back to while the newest is shown")

        try openDay("2026-12-01", in: rig)
        XCTAssertTrue(rig.view.latestControl.isEnabled)
        rig.view.latestControl.performClick(nil)

        XCTAssertTrue(waitUntil { rig.view.shownDay?.date == "2026-12-02" })
        XCTAssertNil(rig.view.shownOlderDate)
        XCTAssertEqual(rig.view.selectedDateMenuTitle, "Wed 12-02 · 14 items")
    }

    // MARK: - SH-3: while an older day is shown

    func testANewReportWhileAnOlderDateIsShownOffersToShowTodayAndDoesNotMoveTheView() throws {
        let rig = try makeShownRig(state: try state(days: standardDays))
        try openDay("2026-12-01", in: rig, dateLine: "Tue 12-1")
        XCTAssertEqual(rig.view.bannerText, "Showing Tue 12-1.")
        XCTAssertEqual(rig.view.bannerButtonTitle, "Back to today")

        rig.standup.apply(state: try rewritten(try frame(days: standardDays)))

        XCTAssertTrue(waitUntil { rig.view.bannerText == "Today's report is ready." })
        XCTAssertEqual(rig.view.bannerButtonTitle, "Show")
        XCTAssertEqual(rig.view.shownDay?.date, "2026-12-01", "the shown date does not change by itself")
        let button = try XCTUnwrap(allSubviews(of: rig.view.bannerContainer).compactMap { $0 as? NSButton }.first)
        button.performClick(nil)
        XCTAssertTrue(waitUntil { rig.view.shownDay?.date == "2026-12-02" })
        XCTAssertNil(rig.view.shownOlderDate)
    }

    func testBackToTodayReturnsToTheLatestWhenNothingNewArrived() throws {
        let rig = try makeShownRig(state: try state(days: standardDays))
        try openDay("2026-12-01", in: rig, dateLine: "Tue 12-1")
        XCTAssertEqual(rig.view.bannerButtonTitle, "Back to today")

        let button = try XCTUnwrap(allSubviews(of: rig.view.bannerContainer).compactMap { $0 as? NSButton }.first)
        button.performClick(nil)

        XCTAssertTrue(waitUntil { rig.view.shownDay?.date == "2026-12-02" })
        XCTAssertNil(rig.view.shownOlderDate)
    }

    func testAMarkdownOnlyOlderDayShowsASentenceAndOpensTheFileThroughTheOpener() throws {
        let days = standardDays + [entry("2026-11-28", "markdown_only")]
        let rig = try makeShownRig(state: try state(days: days))
        var opened: [WorkOpenTarget] = []
        rig.view.opener = { opened.append($0) }

        rig.view.chooseDate("2026-11-28")
        try deliver(try dayWithoutReport("2026-11-28", outcome: "markdown_only", mdPath: Self.insideMd), to: rig)

        XCTAssertTrue(waitUntil { rig.view.stateTexts == ["Markdown only."] })
        XCTAssertFalse(rig.view.isTreeVisible)
        XCTAssertEqual(rig.view.stateButtonTitles, ["Open the Markdown file"])
        let button = try XCTUnwrap(allSubviews(of: rig.view).compactMap { $0 as? NSButton }
            .first { $0.title == "Open the Markdown file" })
        button.performClick(nil)
        XCTAssertEqual(opened, [.path(label: "Open the Markdown file", path: Self.insideMd)])
    }

    func testAMarkdownOnlyOlderDayWithAPathOutsideTheStandupFolderOffersNoButton() throws {
        let days = standardDays + [entry("2026-11-28", "markdown_only")]
        for path in ["/tmp/2026-11-28.md", StandupLinkPolicy.reportsFolder + "/../x.md", ""] {
            let rig = try makeShownRig(state: try state(days: days))
            rig.view.chooseDate("2026-11-28")
            try deliver(try dayWithoutReport("2026-11-28", outcome: "markdown_only", mdPath: path), to: rig)
            XCTAssertTrue(waitUntil { rig.view.stateTexts == ["Markdown only."] }, path)
            XCTAssertEqual(rig.view.stateButtonTitles, [], "no button for '\(path)'")
        }
    }

    // MARK: - SH-4: Copy

    func testTheContextMenuOffersCopyItemCopySectionAndCopyReportEachCopyingItsText() throws {
        let (view, board) = makeView()
        show(try today(), in: view)
        let itemRow = try XCTUnwrap(view.row(forKey: "item:rm-1244"))

        let menu = try XCTUnwrap(view.contextMenu(forRow: itemRow))
        XCTAssertEqual(menu.items.map(\.title), ["Copy Item", "Copy Section", "Copy Report"])

        func choose(_ title: String) throws {
            let entry = try XCTUnwrap(menu.items.first { $0.title == title })
            XCTAssertTrue(NSApp.sendAction(try XCTUnwrap(entry.action), to: entry.target, from: entry), title)
        }
        try choose("Copy Item")
        XCTAssertEqual(board.string(forType: .string), try expectedText("item-rm-1244.txt"))
        try choose("Copy Section")
        XCTAssertEqual(board.string(forType: .string), try inProgressSectionText())
        try choose("Copy Report")
        XCTAssertEqual(board.string(forType: .string), try expectedText("report-f01.txt"))
        XCTAssertTrue(onlyPlainText(board), "only plain text goes on the pasteboard")
    }

    /// The "In progress" section of the F1 report, read from the hand-written Carefeed file (indented four
    /// spaces there, because it sits two levels down).
    private func inProgressSectionText() throws -> String {
        let lines = try expectedText("section-carefeed.txt").components(separatedBy: "\n")
        let start = try XCTUnwrap(lines.firstIndex(of: "    In progress"))
        let end = try XCTUnwrap(lines.firstIndex(of: "    Open questions"))
        return lines[start..<end].map { String($0.dropFirst(4)) }.joined(separator: "\n")
    }

    func testCopyOnASectionRowCopiesTheSectionAndCopyItemDoesNothing() throws {
        let (view, board) = makeView()
        show(try today(), in: view)
        let menu = try XCTUnwrap(view.contextMenu(forRow: try XCTUnwrap(view.row(forKey: "carefeed/reviews"))))
        XCTAssertEqual(menu.items.map(\.title), ["Copy Item", "Copy Section", "Copy Report"])
        board.clearContents()
        board.setString("sentinel", forType: .string)

        let item = try XCTUnwrap(menu.items.first { $0.title == "Copy Item" })
        _ = NSApp.sendAction(try XCTUnwrap(item.action), to: item.target, from: item)
        XCTAssertEqual(board.string(forType: .string), "sentinel", "a section is not an item")

        let section = try XCTUnwrap(menu.items.first { $0.title == "Copy Section" })
        XCTAssertTrue(NSApp.sendAction(try XCTUnwrap(section.action), to: section.target, from: section))
        XCTAssertEqual(board.string(forType: .string), try expectedText("section-reviews.txt"))
    }

    func testCommandCOnASectionRowCopiesTheSection() throws {
        let (view, board) = makeView()
        show(try today(), in: view)
        view.select(key: "carefeed/reviews")

        XCTAssertTrue(view.handleShortcut(keyEvent("c")))

        XCTAssertEqual(board.string(forType: .string), try expectedText("section-reviews.txt"))
        XCTAssertTrue(onlyPlainText(board))
    }

    func testCommandCOnAnItemOrOneOfItsDetailRowsCopiesTheItem() throws {
        let (view, board) = makeView(width: 600)
        show(try today(), in: view)
        view.expandAll()
        view.layoutSubtreeIfNeeded()
        let expected = try expectedText("item-rm-1244.txt")

        for key in ["item:rm-1244", "item:rm-1244/d/0", "item:rm-1244/d/0/0/0/0"] {
            board.clearContents()
            view.select(key: key)
            XCTAssertNotNil(view.currentSelection, "\(key) is selected")
            XCTAssertTrue(view.handleShortcut(keyEvent("c")), key)
            XCTAssertEqual(board.string(forType: .string), expected, key)
            XCTAssertTrue(onlyPlainText(board), key)
        }
    }

    func testCommandCWithNothingSelectedIsNotHandledAndLeavesThePasteboardAlone() throws {
        let (view, board) = makeView()
        show(try today(), in: view)
        view.outline.deselectAll(nil)
        board.clearContents()
        board.setString("sentinel", forType: .string)

        XCTAssertFalse(view.handleShortcut(keyEvent("c")))

        XCTAssertEqual(board.string(forType: .string), "sentinel")
    }

    func testCopyReportButtonCopiesTheWholeReportOfTheShownDay() throws {
        let rig = try makeShownRig(state: try state(days: standardDays))
        XCTAssertTrue(waitUntil { rig.view.isDateControlVisible })
        rig.view.copyReportControl.performClick(nil)
        XCTAssertEqual(rig.pasteboard.string(forType: .string), try expectedText("report-f01.txt"))

        rig.view.chooseDate("2026-12-01")
        try deliver(try olderDay("2026-12-01", windowLine: "An older window line"), to: rig)
        XCTAssertTrue(waitUntil { rig.view.shownDay?.date == "2026-12-01" })
        rig.view.copyReportControl.performClick(nil)
        XCTAssertTrue(try XCTUnwrap(rig.pasteboard.string(forType: .string)).hasPrefix("An older window line\nCarefeed\n"),
                      "Copy Report copies the day on screen")
    }

    // MARK: - SH-5: the new-report dot

    func testTheDotAppearsWhenTodaysReportFirstArrivesAndTheAccessibilityLabelSaysNew() throws {
        let rig = makeRig()
        onTodos(rig)
        XCTAssertEqual(rig.surface.tabButtonTitle(.standup), "Stand-up ◌ Loading")

        rig.standup.apply(state: try today())

        XCTAssertTrue(waitUntil { rig.surface.tabButtonTitle(.standup) == "Stand-up 14 •" },
                      rig.surface.tabButtonTitle(.standup))
        let button = try standupButton(rig)
        XCTAssertTrue(waitUntil { button.accessibilityLabel()?.hasSuffix(", new") == true }, "\(String(describing: button.accessibilityLabel()))")
        XCTAssertEqual(button.accessibilityLabel(), "Stand-up 14, new")
    }

    func testShowingTodaysReportByClickingTheTabRemovesTheDot() throws {
        let rig = makeRig(state: try today())
        onTodos(rig)
        XCTAssertTrue(waitUntil { rig.surface.tabButtonTitle(.standup) == "Stand-up 14 •" })

        rig.surface.select(.standup)

        XCTAssertTrue(waitUntil { rig.surface.tabButtonTitle(.standup) == "Stand-up 14" }, rig.surface.tabButtonTitle(.standup))
        let button = try standupButton(rig)
        XCTAssertTrue(waitUntil { button.accessibilityLabel() == "Stand-up 14" }, "\(String(describing: button.accessibilityLabel()))")
    }

    func testShowingTodaysReportWithCommandSixRemovesTheDot() throws {
        let rig = makeRig(state: try today())
        onTodos(rig)
        XCTAssertTrue(waitUntil { rig.surface.tabButtonTitle(.standup) == "Stand-up 14 •" })

        XCTAssertTrue(rig.surface.performKeyEquivalent(with: keyEvent("6", window: rig.window, keyCode: 22)))

        XCTAssertTrue(waitUntil { rig.surface.tabButtonTitle(.standup) == "Stand-up 14" }, rig.surface.tabButtonTitle(.standup))
    }

    func testARewriteOfTodaysReportDoesNotBringTheDotBack() throws {
        let rig = try makeShownRig()
        XCTAssertTrue(waitUntil { rig.surface.tabButtonTitle(.standup) == "Stand-up 14" })
        onTodos(rig)

        rig.standup.apply(state: try rewritten(try todayFrame()))
        settle(0.2)

        XCTAssertEqual(rig.surface.tabButtonTitle(.standup), "Stand-up 14")
        XCTAssertEqual(try standupButton(rig).accessibilityLabel(), "Stand-up 14")
    }

    func testTheNextDaysFirstReportBringsTheDotBackAndShowingItRemovesItAgain() throws {
        let rig = try makeShownRig()
        XCTAssertTrue(waitUntil { rig.surface.tabButtonTitle(.standup) == "Stand-up 14" })
        onTodos(rig)

        var next = try F.editState(try todayFrame()) {
            $0["today"] = "2026-12-03"
            $0["days"] = [self.entry("2026-12-03", "ok", items: 14), self.entry("2026-12-02", "ok", items: 14)]
        }
        next = try F.editLatest(next) { $0["date"] = "2026-12-03"; $0["digest"] = "next-day" }
        rig.standup.apply(state: try F.decodeState(next))

        XCTAssertTrue(waitUntil { rig.surface.tabButtonTitle(.standup) == "Stand-up 14 •" }, rig.surface.tabButtonTitle(.standup))
        rig.surface.select(.standup)
        XCTAssertTrue(waitUntil { rig.surface.tabButtonTitle(.standup) == "Stand-up 14" }, rig.surface.tabButtonTitle(.standup))
    }

    func testThatTodaysReportWasSeenSurvivesARelaunchButADifferentInstallStillSeesTheDot() throws {
        let first = try makeShownRig()
        XCTAssertTrue(waitUntil { first.surface.tabButtonTitle(.standup) == "Stand-up 14" })
        first.surface.select(.todos)
        XCTAssertTrue(waitUntil(3) {
            let stored = TeriViewState.load(from: first.defaults)
            return stored.standupSeenDate == "2026-12-02" && stored.selectedTab == .todos
        }, "the seen date was never stored")

        let relaunched = makeRig(defaults: first.defaults, state: try today())
        XCTAssertEqual(relaunched.surface.selectedTab, .todos)
        XCTAssertEqual(relaunched.surface.tabButtonTitle(.standup), "Stand-up 14")
        settle(0.1)
        XCTAssertEqual(relaunched.surface.tabButtonTitle(.standup), "Stand-up 14")

        let fresh = makeRig(state: try today())
        XCTAssertEqual(fresh.surface.tabButtonTitle(.standup), "Stand-up 14 •", "another suite has seen nothing")
    }

    // MARK: - SH-6: Send to agent

    func testSendSelectedToAgentSendsTheItemsWireIdWhenTheDaemonOffersIt() throws {
        let rig = try makeShownRig(sendAvailable: true)
        XCTAssertTrue(waitUntil { rig.surface.standupDetail.isSendVisible })
        rig.view.select(key: "item:rm-1221")

        XCTAssertTrue(rig.surface.sendSelectedToAgent())

        XCTAssertEqual(rig.sends.ids, ["standup:2026-12-02:rm-1221"])
    }

    func testCommandShiftSSendsTheSelectedItemFromTheTab() throws {
        let rig = try makeShownRig(sendAvailable: true)
        XCTAssertTrue(waitUntil { rig.surface.standupDetail.isSendVisible })
        XCTAssertTrue(rig.window.makeFirstResponder(rig.view.outline))
        rig.view.select(key: "item:rm-1230")

        XCTAssertTrue(rig.surface.performKeyEquivalent(
            with: keyEvent("s", flags: [.command, .shift], window: rig.window, keyCode: 1)))

        XCTAssertEqual(rig.sends.ids, ["standup:2026-12-02:rm-1230"])
    }

    func testTheDetailSendButtonSendsTheSameIdAndAnIdWithOddCharactersIsEscaped() throws {
        let frame = try F.editItem(try todayFrame(), id: "rm-1260") { $0["id"] = "weird id/é%" }
        let rig = try makeShownRig(state: try F.decodeState(frame), sendAvailable: true)
        XCTAssertTrue(waitUntil { rig.surface.standupDetail.isSendVisible })
        rig.view.select(key: "item:weird id/é%")
        XCTAssertEqual(rig.view.currentSelection?.key, "item:weird id/é%")

        XCTAssertTrue(rig.surface.standupDetail.isSendEnabled)
        rig.surface.standupDetail.pressSend()

        XCTAssertEqual(rig.sends.ids, ["standup:2026-12-02:weird%20id/%C3%A9%25"])
    }

    func testWithoutTheDaemonFeatureThereIsNoSendButtonAndNothingIsSent() throws {
        let rig = try makeShownRig(sendAvailable: false)
        rig.view.select(key: "item:rm-1221")

        XCTAssertFalse(rig.surface.standupDetail.isSendVisible)
        XCTAssertFalse(rig.surface.sendSelectedToAgent())
        rig.surface.standupDetail.pressSend()
        XCTAssertTrue(rig.sends.ids.isEmpty)
    }

    func testTheSendButtonAppearsWhenTheDaemonAdvertisesTheFeatureAfterTheReportIsShown() throws {
        let rig = try makeShownRig(sendAvailable: false)
        rig.view.select(key: "item:rm-1221")
        XCTAssertFalse(rig.surface.standupDetail.isSendVisible)

        rig.standup.sendAvailable = true

        XCTAssertTrue(waitUntil { rig.surface.standupDetail.isSendVisible })
        XCTAssertTrue(rig.surface.standupDetail.isSendEnabled)
    }

    func testSendIsDisabledForASectionAndNothingIsSent() throws {
        let rig = try makeShownRig(sendAvailable: true)
        XCTAssertTrue(waitUntil { rig.surface.standupDetail.isSendVisible })
        rig.view.select(key: "carefeed/reviews")

        XCTAssertTrue(rig.surface.standupDetail.isSendVisible)
        XCTAssertFalse(rig.surface.standupDetail.isSendEnabled)
        XCTAssertFalse(rig.surface.sendSelectedToAgent())
        rig.surface.standupDetail.pressSend()
        XCTAssertTrue(rig.sends.ids.isEmpty)
    }

    func testTheDetailPaneOffersSendOnlyForAnItemOfAnOkDay() throws {
        let state = try today()
        let target = try item("rm-1221", in: state)
        let detail = StandupDetailView()
        let log = IDLog()
        detail.onSendToAgent = { log.ids.append($0) }

        detail.show(.item(target), day: state.latest, jiraHost: nil, canSend: true)
        XCTAssertTrue(detail.isSendVisible)
        XCTAssertTrue(detail.isSendEnabled)
        detail.pressSend()
        XCTAssertEqual(log.ids, ["standup:2026-12-02:rm-1221"])

        for outcome in ["skipped", "failed", "malformed", "markdown_only"] {
            log.ids = []
            detail.show(.item(target), day: try dayWithoutReport("2026-12-02", outcome: outcome), jiraHost: nil, canSend: true)
            XCTAssertTrue(detail.isSendVisible, outcome)
            XCTAssertFalse(detail.isSendEnabled, "a \(outcome) day cannot be sent from")
            detail.pressSend()
            XCTAssertTrue(log.ids.isEmpty, outcome)
        }

        detail.show(.item(target), day: state.latest, jiraHost: nil, canSend: false)
        XCTAssertFalse(detail.isSendVisible)
    }

    func testWhileASendIsBeingPreparedTheButtonIsDisabledAndSaysSo() throws {
        let state = try today()
        let detail = StandupDetailView()
        detail.show(.item(try item("rm-1221", in: state)), day: state.latest, jiraHost: nil, canSend: true)
        let idle = detail.sendButtonTitle

        detail.setSendPreparing(true)
        XCTAssertFalse(detail.isSendEnabled)
        XCTAssertNotEqual(detail.sendButtonTitle, idle)

        detail.setSendPreparing(false)
        XCTAssertTrue(detail.isSendEnabled)
        XCTAssertEqual(detail.sendButtonTitle, idle)
    }

    func testSendIsUnavailableOnceTheScreenShowsADayWithNoReport() throws {
        // An item was selected on today's report; the user then picks a day that has only a Markdown file.
        let days = standardDays + [entry("2026-11-28", "markdown_only")]
        let rig = try makeShownRig(state: try state(days: days), sendAvailable: true)
        XCTAssertTrue(waitUntil { rig.surface.standupDetail.isSendVisible })
        rig.view.select(key: "item:rm-1221")
        XCTAssertTrue(rig.surface.standupDetail.isSendEnabled)

        rig.view.chooseDate("2026-11-28")
        try deliver(try dayWithoutReport("2026-11-28", outcome: "markdown_only", mdPath: Self.insideMd), to: rig)
        XCTAssertTrue(waitUntil { rig.view.stateTexts == ["Markdown only."] })

        XCTAssertFalse(rig.surface.sendSelectedToAgent(), "no item of that day is on screen to send")
        XCTAssertTrue(rig.sends.ids.isEmpty)
    }

    func testSendingAnItemAsksTheDaemonForThatItemsPreviewAndNothingIsSentBeforeConfirming() throws {
        let rig = try makeShownRig(sendAvailable: true)
        XCTAssertTrue(waitUntil { rig.surface.standupDetail.isSendVisible })
        let flow = SendToAgentFlow()
        let previewer = RecordingPreviewer()
        var sheets = 0
        var errors: [String] = []
        rig.surface.onSendToAgent = { id in
            flow.begin(itemId: id, window: rig.window, previewer: previewer,
                       presentSheet: { _, _ in sheets += 1; return true },
                       showError: { message, _ in errors.append(message) })
        }
        rig.view.select(key: "item:rm-1244")

        XCTAssertTrue(rig.surface.sendSelectedToAgent())

        XCTAssertEqual(previewer.requested, ["standup:2026-12-02:rm-1244"])
        XCTAssertTrue(flow.isPreviewing, "the preview is awaited")
        XCTAssertEqual(sheets, 0, "no sheet until the daemon answers")
        XCTAssertTrue(errors.isEmpty)
        XCTAssertTrue(rig.sent.frames.isEmpty)
    }

    // MARK: - SH-7: text size

    func testCommandPlusTwiceThenCommandMinusOnceGivesOneStepUpAndTellsTheSurface() throws {
        let (view, _) = makeView()
        var changes: [Double] = []
        view.onTextScaleChange = { changes.append($0) }
        show(try today(), in: view)
        XCTAssertEqual(view.textScale, 1.0)

        XCTAssertTrue(view.handleShortcut(keyEvent("=")))
        XCTAssertTrue(view.handleShortcut(keyEvent("+", flags: [.command, .shift])))
        XCTAssertTrue(view.handleShortcut(keyEvent("-")))

        XCTAssertEqual(view.textScale, 1.15, accuracy: 0.0001)
        XCTAssertEqual(changes.count, 3)
        XCTAssertEqual(try XCTUnwrap(changes.last), 1.15, accuracy: 0.0001)
    }

    func testTheHeadlineOfAnItemRowIsDrawnAtThirteenPointsTimesTheScale() throws {
        let (view, _) = makeView()
        show(try today(), in: view)
        view.handleShortcut(keyEvent("="))
        view.handleShortcut(keyEvent("="))
        view.handleShortcut(keyEvent("-"))
        view.layoutSubtreeIfNeeded()
        settle(0.05)

        let row = try XCTUnwrap(view.row(forKey: "item:rm-1230"))
        let field = try XCTUnwrap(view.rowCell(atRow: row)?.field)
        let font = try XCTUnwrap(field.attributedStringValue.attribute(.font, at: 0, effectiveRange: nil) as? NSFont)
        XCTAssertEqual(font.pointSize, CGFloat(13 * 1.15), accuracy: 0.01)
    }

    func testTheSizeStopsAtTheSmallestAndLargestStepsAndTellsNobodyOnceThere() throws {
        let (view, _) = makeView()
        var changes: [Double] = []
        view.onTextScaleChange = { changes.append($0) }
        show(try today(), in: view)

        for _ in 0..<12 { view.handleShortcut(keyEvent("=")) }
        XCTAssertEqual(view.textScale, 2.0, accuracy: 0.0001)
        let upCalls = changes.count
        view.handleShortcut(keyEvent("="))
        XCTAssertEqual(changes.count, upCalls, "no change, no notification")
        XCTAssertEqual(changes, changes.sorted(), "each notification is a bigger size")

        changes = []
        for _ in 0..<12 { view.handleShortcut(keyEvent("-")) }
        XCTAssertEqual(view.textScale, 0.85, accuracy: 0.0001)
        let downCalls = changes.count
        view.handleShortcut(keyEvent("-"))
        XCTAssertEqual(changes.count, downCalls)
        XCTAssertEqual(changes, changes.sorted(by: >))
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
            if field.fittingSize.height > available.height + 0.5 {
                problems.append("row \(row) needs \(field.fittingSize.height), has \(available.height)")
            }
        }
        return problems
    }

    func testAtTwiceTheSizeRowsAreTallerAndNothingIsTruncated() throws {
        let (view, _) = makeView(width: 420)
        show(try today(), in: view)
        let row = try XCTUnwrap(view.row(forKey: "item:rm-1221"))   // the longest headline
        XCTAssertTrue(waitUntil(2) { self.truncatedRows(view).isEmpty })
        let normal = view.outline.rect(ofRow: row).height

        view.setTextScale(2.0)
        view.layoutSubtreeIfNeeded()
        settle(0.1)
        view.layoutSubtreeIfNeeded()

        XCTAssertEqual(view.textScale, 2.0)
        XCTAssertGreaterThan(view.outline.rect(ofRow: row).height, normal, "a bigger font needs a taller row")
        XCTAssertTrue(waitUntil(2) { self.truncatedRows(view).isEmpty }, "\(truncatedRows(view))")
        XCTAssertEqual(truncatedRows(view), [])
        XCTAssertGreaterThan(rows(view).filter(\.isItem).count, 0)
    }

    func testTheSizeIsRememberedAcrossARelaunchForTheTreeAndTheDetailPane() throws {
        let first = try makeShownRig()
        XCTAssertTrue(first.window.makeFirstResponder(first.view.outline))
        first.view.handleShortcut(keyEvent("="))
        first.view.handleShortcut(keyEvent("+", flags: [.command, .shift]))
        first.view.handleShortcut(keyEvent("-"))
        XCTAssertEqual(first.view.textScale, 1.15, accuracy: 0.0001)
        XCTAssertEqual(first.surface.standupDetail.textScale, 1.15, accuracy: 0.0001, "the detail pane follows")
        XCTAssertTrue(waitUntil(3) { TeriViewState.load(from: first.defaults).standupTextScale == 1.15 },
                      "\(String(describing: TeriViewState.load(from: first.defaults).standupTextScale))")

        let relaunched = makeRig(defaults: first.defaults, state: try today())

        XCTAssertEqual(relaunched.view.textScale, 1.15, accuracy: 0.0001)
        XCTAssertEqual(relaunched.surface.standupDetail.textScale, 1.15, accuracy: 0.0001)
        XCTAssertEqual(makeRig(state: try today()).view.textScale, 1.0, "another suite starts at the default")
    }

    func testTheDetailPaneTextGrowsInStepWithTheScale() throws {
        let state = try today()
        let detail = StandupDetailView()
        func headlineSize() throws -> CGFloat {
            let storage = try XCTUnwrap(detail.textViewForTesting.textStorage)
            let font = try XCTUnwrap(storage.attribute(.font, at: 0, effectiveRange: nil) as? NSFont)
            return font.pointSize
        }
        detail.show(.item(try item("rm-1221", in: state)), day: state.latest, jiraHost: nil)
        let normal = try headlineSize()

        detail.textScale = 1.5

        XCTAssertEqual(try headlineSize(), normal * 1.5, accuracy: 0.01)
    }

    // MARK: - SH-8: the tab button keeps an older date, ⌘6 lands on the latest

    func testClickingTheTabButtonKeepsTheOlderDateButCommandSixLandsOnTheLatest() throws {
        let rig = try makeShownRig(state: try state(days: standardDays))
        try openDay("2026-12-01", in: rig, dateLine: "Tue 12-1")
        onTodos(rig)

        try standupButton(rig).performClick(nil)

        XCTAssertEqual(rig.surface.selectedTab, .standup)
        XCTAssertTrue(waitUntil { rig.view.isTreeVisible })
        XCTAssertEqual(rig.view.shownOlderDate, "2026-12-01", "coming back by the tab button keeps the date you picked")
        XCTAssertEqual(rig.view.shownDay?.date, "2026-12-01")

        onTodos(rig)
        XCTAssertTrue(rig.surface.performKeyEquivalent(with: keyEvent("6", window: rig.window, keyCode: 22)))

        XCTAssertEqual(rig.surface.selectedTab, .standup)
        XCTAssertTrue(waitUntil { rig.view.shownDay?.date == "2026-12-02" })
        XCTAssertNil(rig.view.shownOlderDate, "⌘6 always lands on the latest report")
    }
}
