import XCTest
import AppKit
import Combine
import NostromoKit

// Behavioural spec for Fred's "Needs you" surface (slice F0B): a summary line, a selector (Needs you / Mail /
// Slack / Calendar), the chosen view on the left and a Today strip on the right, plus per-source Retry and the
// "opened" calendar refresh.
//
// Driven through the view's public API and observed through accessibility identifiers, visible text and
// accessibility labels, like FredSurfaceViewTests. The model is built by decoding the daemon's golden frame
// (`tests/fixtures/fred/fred-state-needs-you.json`, synthetic data only), with small edits per test. Time is
// injected (the clock below), timers are fired by hand and nothing touches the wall clock, the general
// pasteboard or `~/.mother`.
//
// "Now" is 2026-12-10T15:00:00Z = 9:00 am in America/Chicago (CST). The fixture's sources were checked at
// 14:59:50Z (8:59 am); the Team standup starts 15:05Z (9:05 am).

final class FredNeedsYouSurfaceTests: XCTestCase {

    // MARK: - Identifiers

    private let needsTable = "fred.needs.table"
    private let todayTable = "fred.today.table"
    private let calendarTable = "fred.calendar.table"

    // MARK: - Clock, scheduler, lifecycle

    private final class Clock { var now: Date; init(_ now: Date) { self.now = now } }

    private static let chicago = TimeZone(identifier: "America/Chicago")!
    private static let t0 = ISO8601DateFormatter().date(from: "2026-12-10T15:00:00Z")!
    private let clock = Clock(FredNeedsYouSurfaceTests.t0)

    private final class FakeScheduler {
        final class Job {
            let interval: TimeInterval
            let repeats: Bool
            let action: () -> Void
            var cancelled = false
            var consumed = false
            init(interval: TimeInterval, repeats: Bool, action: @escaping () -> Void) {
                self.interval = interval; self.repeats = repeats; self.action = action
            }
        }
        private(set) var jobs: [Job] = []

        var scheduler: FredScheduler {
            FredScheduler(
                every: { [unowned self] interval, action in self.register(interval, repeats: true, action) },
                after: { [unowned self] interval, action in self.register(interval, repeats: false, action) })
        }

        private func register(_ interval: TimeInterval, repeats: Bool, _ action: @escaping () -> Void) -> AnyCancellable {
            let job = Job(interval: interval, repeats: repeats, action: action)
            jobs.append(job)
            return AnyCancellable { job.cancelled = true }
        }

        var activeAfter: [Job] { jobs.filter { !$0.repeats && !$0.cancelled && !$0.consumed } }

        /// Run every live one-shot job.
        func fireAfter() {
            for job in activeAfter { job.consumed = true; job.action() }
        }
    }

    private let fakeScheduler = FakeScheduler()

    private final class DetailFake {
        var requested: [String] = []
        var opened: [URL] = []
        var actions: FredDetailActions {
            FredDetailActions(
                requestDetail: { id, done in
                    self.requested.append(id)
                    done(.failure(WorkError(code: "not_found", message: "no detail for \(id)")))
                },
                seedFred: { _, done in done(nil) },
                open: { self.opened.append($0) },
                join: { self.opened.append($0) })
        }
    }

    private let detailFake = DetailFake()
    private var retried: [FredSourceKind] = []
    private var openedCount = 0

    private var pasteboard: NSPasteboard!
    private var window: NSWindow?
    private var sut: FredSurfaceView!

    override func setUp() {
        super.setUp()
        pasteboard = NSPasteboard(name: NSPasteboard.Name("fred-needs-test-\(UUID().uuidString)"))
    }

    override func tearDown() {
        window?.contentView = nil
        window = nil
        sut = nil
        pasteboard.releaseGlobally()
        pasteboard = nil
        super.tearDown()
    }

    @discardableResult
    private func makeView(_ model: FredSurfaceModel, withRetry: Bool = true, withOpened: Bool = true) -> FredSurfaceView {
        let clock = self.clock
        let view = FredSurfaceView(
            model: model,
            clock: { clock.now },
            pasteboard: pasteboard,
            timeZone: Self.chicago,
            scheduler: fakeScheduler.scheduler,
            detail: detailFake.actions,
            onRetrySource: withRetry ? { [unowned self] kind in self.retried.append(kind) } : nil,
            onOpened: withOpened ? { [unowned self] in self.openedCount += 1 } : nil)
        let w = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 900, height: 420),
                         styleMask: [.titled], backing: .buffered, defer: false)
        w.isReleasedWhenClosed = false
        w.contentView = view
        view.layoutSubtreeIfNeeded()
        window = w
        sut = view
        return view
    }

    private func relayout() { sut.layoutSubtreeIfNeeded() }

    private func show(_ tab: FredTab) {
        sut.selectTab(tab)
        relayout()
    }

    // MARK: - The golden frame, with edits

    private func fixtureObject() throws -> [String: Any] {
        let root = URL(fileURLWithPath: #filePath)   // …/macOS/NostromoTests/FredNeedsYouSurfaceTests.swift
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let url = root.appendingPathComponent("tests/fixtures/fred/fred-state-needs-you.json")
        let data = try Data(contentsOf: url)
        return try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
    }

    private func decode<T: Decodable>(_ type: T.Type, _ value: Any) throws -> T {
        let data = try JSONSerialization.data(withJSONObject: value)
        let d = JSONDecoder()
        d.dateDecodingStrategy = .iso8601
        return try d.decode(T.self, from: data)
    }

    private func model(isConnected: Bool = true, legacy: Bool = false,
                       edit: (inout [String: Any]) -> Void = { _ in }) throws -> FredSurfaceModel {
        var obj = try fixtureObject()
        edit(&obj)
        let needs: FredNeedsYouSnapshot? = legacy ? nil : try decode(FredNeedsYouSnapshot.self, obj["needs_you"] as Any)
        let sources: [FredSourceStatus] = legacy ? [] : try decode([FredSourceStatus].self, obj["sources"] ?? [])
        return FredSurfaceModel(
            mailbox: try decode(MailboxSnapshot.self, obj["mailbox"] as Any),
            calendar: try decode(CalendarSnapshot.self, obj["calendar"] as Any),
            isConnected: isConnected, needsYou: needs, sources: sources)
    }

    private func editNeeds(_ obj: inout [String: Any], _ f: (inout [String: Any]) -> Void) {
        var n = obj["needs_you"] as? [String: Any] ?? [:]
        f(&n)
        obj["needs_you"] = n
    }

    private func editRows(_ obj: inout [String: Any], _ f: (inout [[String: Any]]) -> Void) {
        editNeeds(&obj) { n in
            var rows = n["rows"] as? [[String: Any]] ?? []
            f(&rows)
            n["rows"] = rows
        }
    }

    private func source(_ kind: String, _ state: String, checked: String? = "2026-12-10T14:59:50Z",
                        failing: [String]? = nil) -> [String: Any] {
        var o: [String: Any] = ["source": kind, "state": state, "has_data": true]
        if let checked { o["checked_at"] = checked }
        if let failing { o["failing_accounts"] = failing }
        return o
    }

    private func nothingNeedsYou(_ obj: inout [String: Any], summary: String) {
        editNeeds(&obj) { n in n["rows"] = [[String: Any]](); n["count"] = 0; n["summary"] = summary }
    }

    private func status(_ kind: FredSourceKind) throws -> FredSourceStatus {
        try XCTUnwrap(sut.model.status(of: kind), "no \(kind) status in the model")
    }

    private func words(_ kind: FredSourceKind) throws -> String {
        FredStateWording.words(try status(kind), in: Self.chicago, includesRetry: false)
    }

    // MARK: - View lookup helpers

    private func find(_ id: String, in root: NSView) -> NSView? {
        if root.accessibilityIdentifier() == id { return root }
        for sub in root.subviews {
            if let hit = find(id, in: sub) { return hit }
        }
        return nil
    }

    private func requireView<V: NSView>(_ id: String, in root: NSView? = nil,
                                        file: StaticString = #filePath, line: UInt = #line) throws -> V {
        let base: NSView = root ?? sut
        let v = try XCTUnwrap(find(id, in: base), "no view with accessibility identifier \(id)", file: file, line: line)
        return try XCTUnwrap(v as? V, "\(id) is a \(type(of: v)), expected \(V.self)", file: file, line: line)
    }

    private func text(_ id: String, file: StaticString = #filePath, line: UInt = #line) throws -> String {
        let f: NSTextField = try requireView(id, file: file, line: line)
        return f.stringValue
    }

    private func isShown(_ id: String) -> Bool {
        guard let v = find(id, in: sut) else { return false }
        return !v.isHiddenOrHasHiddenAncestor
    }

    private func rowCount(_ tableID: String, file: StaticString = #filePath, line: UInt = #line) throws -> Int {
        let table: NSTableView = try requireView(tableID, file: file, line: line)
        return table.numberOfRows
    }

    private func cell(_ tableID: String, _ row: Int, file: StaticString = #filePath, line: UInt = #line) throws -> NSView {
        let table: NSTableView = try requireView(tableID, file: file, line: line)
        return try XCTUnwrap(table.view(atColumn: 0, row: row, makeIfNecessary: true),
                             "\(tableID) has no cell at row \(row)", file: file, line: line)
    }

    private func cellText(_ tableID: String, _ row: Int, _ id: String,
                          file: StaticString = #filePath, line: UInt = #line) throws -> String {
        let field: NSTextField = try requireView(id, in: try cell(tableID, row, file: file, line: line), file: file, line: line)
        return field.stringValue
    }

    private func needsTitles() throws -> [String] {
        try (0..<rowCount(needsTable)).map { try cellText(needsTable, $0, "fred.needs.row.title") }
    }

    private func button(_ id: String, file: StaticString = #filePath, line: UInt = #line) throws -> NSButton {
        try requireView(id, file: file, line: line)
    }

    private func visibleButtons(in root: NSView) -> [NSButton] {
        var out: [NSButton] = []
        func walk(_ v: NSView) {
            if let b = v as? NSButton, !b.isHiddenOrHasHiddenAncestor { out.append(b) }
            v.subviews.forEach(walk)
        }
        walk(root)
        return out
    }

    // MARK: - F0B-1: opens on Needs you, with a selector and the Today strip

    func testFredOpensOnNeedsYouWithASelectorAndTheTodayStrip() throws {
        makeView(try model())

        XCTAssertEqual(sut.selectedTab, .needsYou)
        XCTAssertTrue(isShown("fred.needs.pane"))
        XCTAssertTrue(isShown(needsTable))
        XCTAssertTrue(isShown(todayTable), "the Today strip stays on the right")
        XCTAssertFalse(isShown("fred.inbox.pane"))
        XCTAssertFalse(isShown("fred.calendar.pane"))
        XCTAssertFalse(isShown("fred.slack.pane"))

        XCTAssertTrue(isShown("fred.selector"))
        let selector: NSSegmentedControl = try requireView("fred.selector")
        XCTAssertEqual((0..<selector.segmentCount).compactMap { selector.label(forSegment: $0) },
                       ["Needs you", "Mail", "Slack", "Calendar"])
        XCTAssertEqual(selector.selectedSegment, 0)
        XCTAssertEqual(try text("fred.summary"), "Needs you · 4")
    }

    func testSelectingEachViewShowsOnlyThatViewOnTheLeftAndKeepsTheTodayStrip() throws {
        makeView(try model())
        let panes: [FredTab: String] = [.needsYou: "fred.needs.pane", .mail: "fred.inbox.pane",
                                        .slack: "fred.slack.pane", .calendar: "fred.calendar.pane"]
        for tab in FredTab.allCases {
            show(tab)
            XCTAssertEqual(sut.selectedTab, tab)
            for (other, id) in panes {
                XCTAssertEqual(isShown(id), other == tab, "\(id) while \(tab.title) is selected")
            }
            XCTAssertTrue(isShown("fred.today.pane"), "Today strip while \(tab.title) is selected")
            XCTAssertTrue(isShown(todayTable))
            let selector: NSSegmentedControl = try requireView("fred.selector")
            XCTAssertEqual(selector.selectedSegment, FredTab.allCases.firstIndex(of: tab))
        }
    }

    func testAnOlderDaemonKeepsTheInboxAndTodayLayoutWithNoSelector() throws {
        makeView(try model(legacy: true))

        XCTAssertFalse(isShown("fred.selector"))
        XCTAssertFalse(isShown("fred.summary"))
        XCTAssertFalse(isShown("fred.needs.pane"))
        XCTAssertTrue(isShown("fred.inbox.pane"))
        XCTAssertTrue(isShown("fred.today.pane"))
        XCTAssertEqual(try text("fred.inbox.header"), "Inbox · 2 unread")
    }

    // MARK: - F0B-2: the Needs you rows

    func testRowsAreShownInTheDaemonsOrderWithTheSourceNamedByGlyphAndSpeech() throws {
        makeView(try model())

        XCTAssertEqual(try needsTitles(), ["Team standup", "Contract for review", "Planning review", "Weekly digest"])
        let sourceWords = ["Calendar", "Mail", "Calendar", "Mail"]
        for (i, word) in sourceWords.enumerated() {
            let c = try cell(needsTable, i)
            let glyph: NSImageView = try requireView("fred.needs.row.glyph", in: c)
            XCTAssertEqual(glyph.image?.accessibilityDescription, word, "row \(i) glyph")
            let spoken = c.accessibilityLabel() ?? ""
            XCTAssertTrue(spoken.contains(word), "row \(i) spoken label \(spoken)")
            XCTAssertTrue(spoken.contains(try needsTitles()[i]), "row \(i) spoken label \(spoken)")
            XCTAssertFalse(spoken.contains("(not current)"))
            XCTAssertEqual(c.alphaValue, 1, "row \(i)")
        }
    }

    func testADimmedRowIsHalfFadedAndSaysItIsNotCurrent() throws {
        makeView(try model { obj in
            editRows(&obj) { rows in rows[1]["dimmed"] = true }
        })

        let dimmed = try cell(needsTable, 1)
        XCTAssertEqual(dimmed.alphaValue, 0.5)
        XCTAssertTrue((dimmed.accessibilityLabel() ?? "").contains("(not current)"))
        for i in [0, 2, 3] {
            let other = try cell(needsTable, i)
            XCTAssertEqual(other.alphaValue, 1)
            XCTAssertFalse((other.accessibilityLabel() ?? "").contains("(not current)"))
        }
    }

    func testOnlyASoonMeetingWithAJoinLinkOffersJoin() throws {
        makeView(try model { obj in
            editRows(&obj) { rows in rows[0]["join_url"] = "https://outlook.office.com/meet/abc" }
        })

        let joinShown = try (0..<4).map { i -> Bool in
            let join: NSButton = try requireView("fred.needs.row.join", in: try cell(needsTable, i))
            return !join.isHidden
        }
        XCTAssertEqual(joinShown, [true, false, false, false])

        makeView(try model { obj in
            editRows(&obj) { rows in rows[0].removeValue(forKey: "join_url") }
        })
        let join: NSButton = try requireView("fred.needs.row.join", in: try cell(needsTable, 0))
        XCTAssertTrue(join.isHidden, "a meeting with no join link has no Join button")
    }

    func testPressingJoinOpensTheMeetingsJoinLink() throws {
        makeView(try model { obj in
            editRows(&obj) { rows in rows[0]["join_url"] = "https://outlook.office.com/meet/abc" }
        })

        let join: NSButton = try requireView("fred.needs.row.join", in: try cell(needsTable, 0))
        join.performClick(nil)

        XCTAssertEqual(detailFake.opened, [URL(string: "https://outlook.office.com/meet/abc")!])
    }

    func testRowsBeyondTheListedOnesCollapseIntoAMoreInMailRowThatOpensMail() throws {
        makeView(try model { obj in
            editNeeds(&obj) { n in n["count"] = 6 }
        })

        XCTAssertEqual(try rowCount(needsTable), 5)
        XCTAssertEqual(try needsTitles().last, "and 2 more")

        sut.selectNeedsYouRow(4)
        relayout()

        XCTAssertEqual(sut.selectedTab, .mail)
        XCTAssertTrue(isShown("fred.inbox.pane"))
    }

    func testSelectingAMailRowOpensThatMessagesDetail() throws {
        makeView(try model())

        sut.selectNeedsYouRow(1)

        XCTAssertNotNil(sut.detailView)
        XCTAssertEqual(detailFake.requested, ["mail:m1"])
        XCTAssertEqual(sut.selectedTab, .needsYou, "a row opens its detail without leaving the list")
    }

    // MARK: - F0B-4: never "nothing" when it does not know

    func testSummaryClearShowsNothingNeedsYouInTheSummaryAndTheEmptyList() throws {
        makeView(try model { nothingNeedsYou(&$0, summary: "clear") })

        XCTAssertEqual(try text("fred.summary"), "Nothing needs you")
        XCTAssertEqual(try text("fred.needs.empty"), "Nothing needs you")
        XCTAssertTrue(isShown("fred.needs.empty"))
        XCTAssertEqual(try rowCount(needsTable), 0)
    }

    func testAnUnknownSummaryWithNoRowsSaysCheckingNeverNothingNeedsYou() throws {
        makeView(try model { nothingNeedsYou(&$0, summary: "unknown") })

        XCTAssertEqual(try text("fred.summary"), "Checking…")
        XCTAssertEqual(try text("fred.needs.empty"), "Checking…")
        XCTAssertFalse(allText().contains("Nothing needs you"))
    }

    func testWithRowsThereIsNoEmptyMessage() throws {
        makeView(try model())

        XCTAssertFalse(isShown("fred.needs.empty"))
    }

    func testTheMailHeaderNeverClaimsZeroUnreadWhenMailIsNotLiveOrChecked() throws {
        for state in ["stale", "signed_out", "rate_limited", "catching_up", "not_set_up"] {
            makeView(try model { obj in
                var mailbox = obj["mailbox"] as! [String: Any]
                mailbox["unread_count"] = 0
                mailbox["items"] = [[String: Any]]()
                obj["mailbox"] = mailbox
                obj["sources"] = [source("mail", state), source("calendar", "checked")]
            })
            show(.mail)
            let header = try text("fred.inbox.header")
            XCTAssertEqual(header, "Inbox", "mail \(state)")
            XCTAssertFalse(header.contains("0 unread"))
        }
    }

    func testTheMailHeaderShowsTheUnreadCountWhenMailIsChecked() throws {
        makeView(try model())
        show(.mail)

        XCTAssertEqual(try text("fred.inbox.header"), "Inbox · 2 unread")
    }

    // MARK: - F0B-3 / F0B-6: each view says its source's state in the one set of words

    func testEachViewShowsItsSourcesStateInTheOneSetOfWords() throws {
        makeView(try model { obj in
            obj["sources"] = [source("mail", "stale", checked: "2026-12-10T14:30:00Z"),
                              source("calendar", "live")]
        })
        XCTAssertEqual(try words(.mail), "Not updated since 8:30 am")
        XCTAssertEqual(try words(.calendar), "Live")

        show(.mail)
        XCTAssertEqual(try text("fred.inbox.status"), try words(.mail))
        XCTAssertEqual(try text("fred.today.status"), try words(.calendar))
        show(.calendar)
        XCTAssertEqual(try text("fred.calendar.status"), try words(.calendar))
        XCTAssertEqual(try text("fred.today.status"), try words(.calendar))
    }

    func testCheckedSourcesSayWhenTheyWereCheckedAndOfferNoRetry() throws {
        makeView(try model())
        show(.mail)

        XCTAssertEqual(try text("fred.inbox.status"), "Checked 8:59 am")
        XCTAssertEqual(try text("fred.today.status"), "Checked 8:59 am")
        XCTAssertTrue(try button("fred.inbox.status.retry").isHidden)
        XCTAssertTrue(try button("fred.today.status.retry").isHidden)
    }

    func testAStaleSourceOffersRetryAndALiveOneDoesNot() throws {
        makeView(try model { obj in
            obj["sources"] = [source("mail", "stale"), source("calendar", "live")]
        })
        show(.mail)

        XCTAssertFalse(try button("fred.inbox.status.retry").isHidden)
        XCTAssertTrue(try button("fred.today.status.retry").isHidden)
    }

    func testOneFailingMailAccountIsNamedInMailsStatusAndLeavesCalendarsWordsAlone() throws {
        makeView(try model { obj in
            obj["sources"] = [source("mail", "stale", failing: ["work"]), source("calendar", "checked")]
        })
        show(.mail)

        let mailStatus = try text("fred.inbox.status")
        XCTAssertTrue(mailStatus.contains("work not updated"), mailStatus)
        XCTAssertEqual(try text("fred.today.status"), "Checked 8:59 am")
        show(.calendar)
        XCTAssertEqual(try text("fred.calendar.status"), "Checked 8:59 am")
    }

    func testSlackWithNoSlackSourceSaysItIsNotSetUpOnThisMacAndOffersNothingToPress() throws {
        makeView(try model())
        show(.slack)

        XCTAssertEqual(try text("fred.slack.status"), "Slack isn't set up on this Mac")
        XCTAssertNil(find("fred.slack.empty", in: sut), "the placeholder line is gone")
        let pane: NSView = try requireView("fred.slack.pane")
        XCTAssertEqual(visibleButtons(in: pane).map(\.title), [], "no visible button in the Slack view")
    }

    func testTheCalendarViewListsTodaysEventsThenAGroupForInvitesWaitingForAnAnswer() throws {
        makeView(try model())
        show(.calendar)

        XCTAssertEqual(try rowCount(calendarTable), 3)
        XCTAssertEqual(try cellText(calendarTable, 0, "fred.row.title"), "Team standup")
        XCTAssertEqual(try cellText(calendarTable, 1, "fred.calendar.group"), "Waiting for your answer")
        XCTAssertEqual(try cellText(calendarTable, 2, "fred.row.title"), "Planning review")
    }

    func testTheCalendarViewHasNoInviteGroupWhenNothingIsWaiting() throws {
        makeView(try model { obj in
            var calendar = obj["calendar"] as! [String: Any]
            calendar["pending_invites"] = [[String: Any]]()
            obj["calendar"] = calendar
        })
        show(.calendar)

        XCTAssertEqual(try rowCount(calendarTable), 1)
        XCTAssertFalse(allText().contains("Waiting for your answer"))
    }

    // MARK: - F0B-5: Retry wakes just that source, once per press

    func testRetryOnMailSendsMailOnlyAndRetryOnCalendarSendsCalendarOnly() throws {
        makeView(try model { obj in
            obj["sources"] = [source("mail", "stale"), source("calendar", "stale")]
        })

        show(.mail)
        try button("fred.inbox.status.retry").performClick(nil)
        XCTAssertEqual(retried, [.mail])

        try button("fred.today.status.retry").performClick(nil)
        XCTAssertEqual(retried, [.mail, .calendar], "the Today strip's Retry is Calendar's")

        fakeScheduler.fireAfter()
        show(.calendar)
        try button("fred.calendar.status.retry").performClick(nil)
        XCTAssertEqual(retried, [.mail, .calendar, .calendar], "the Calendar view's Retry is Calendar's")
    }

    func testASecondRetryWithinTwoSecondsSendsNothingAndTheButtonIsDisabled() throws {
        makeView(try model { obj in
            obj["sources"] = [source("mail", "stale"), source("calendar", "checked")]
        })
        show(.mail)

        sut.pressRetry(.mail)
        XCTAssertEqual(retried, [.mail])
        XCTAssertTrue(sut.isRetryCoolingDown(.mail))
        XCTAssertFalse(sut.isRetryCoolingDown(.calendar), "the cool-down is per source")
        XCTAssertFalse(try button("fred.inbox.status.retry").isEnabled)
        XCTAssertEqual(fakeScheduler.activeAfter.map(\.interval), [2])

        sut.pressRetry(.mail)
        try button("fred.inbox.status.retry").performClick(nil)
        XCTAssertEqual(retried, [.mail], "a press during the cool-down sends nothing")
    }

    func testRetryWorksAgainOnceTheCooldownHasPassed() throws {
        makeView(try model { obj in
            obj["sources"] = [source("mail", "stale"), source("calendar", "checked")]
        })
        show(.mail)
        sut.pressRetry(.mail)

        fakeScheduler.fireAfter()
        relayout()

        XCTAssertFalse(sut.isRetryCoolingDown(.mail))
        XCTAssertTrue(try button("fred.inbox.status.retry").isEnabled)
        sut.pressRetry(.mail)
        XCTAssertEqual(retried, [.mail, .mail])
    }

    func testRetryIsNotOfferedWhenTheSurfaceHasNoSourceRetryHandler() throws {
        makeView(try model { obj in
            obj["sources"] = [source("mail", "stale"), source("calendar", "stale")]
        }, withRetry: false)
        show(.mail)

        XCTAssertTrue(try button("fred.inbox.status.retry").isHidden)
        XCTAssertTrue(try button("fred.today.status.retry").isHidden)
    }

    // MARK: - Join only for links the app will open

    private func joinHidden(forURL url: String) throws -> (hidden: Bool, label: String) {
        makeView(try model { obj in
            editRows(&obj) { rows in rows[0]["join_url"] = url }
        })
        let c = try cell(needsTable, 0)
        let join: NSButton = try requireView("fred.needs.row.join", in: c)
        return (join.isHidden, c.accessibilityLabel() ?? "")
    }

    func testTeamsMeetAndZoomLinksOfferJoinAndTheSpokenLabelSaysSo() throws {
        for url in ["https://teams.microsoft.com/l/meetup-join/abc", "https://meet.google.com/abc-defg-hij",
                    "https://us02web.zoom.us/j/123456789"] {
            let r = try joinHidden(forURL: url)
            XCTAssertFalse(r.hidden, "\(url) must show Join")
            XCTAssertTrue(r.label.contains("Join available"), "\(url) label: \(r.label)")
        }
    }

    func testAHostileMeetingLinkOffersNoJoinAndTheLabelDoesNotPromiseOne() throws {
        for url in ["http://zoom.us/j/1", "zoommtg://zoom.us/join?confno=1", "https://zoom.us.evil.com/j/1",
                    "https://zoom.us@evil.com/"] {
            let r = try joinHidden(forURL: url)
            XCTAssertTrue(r.hidden, "\(url) must not show Join")
            XCTAssertFalse(r.label.contains("Join available"), "\(url) label: \(r.label)")
        }
    }

    func testAnAllowedHostOffersJoinAndSaysSo() throws {
        let r = try joinHidden(forURL: "https://outlook.office.com/meet/abc")
        XCTAssertFalse(r.hidden)
        XCTAssertTrue(r.label.contains("Join available"))
    }

    func testAMalformedJoinLinkOffersNoJoin() throws {
        for url in ["not a url", "https://", "javascript:alert(1)", ""] {
            let r = try joinHidden(forURL: url)
            XCTAssertTrue(r.hidden, "\(url) must not show Join")
            XCTAssertFalse(r.label.contains("Join available"))
        }
    }

    // MARK: - Disconnected and not-current states

    func testWhileDisconnectedFredSaysNotConnectedAndNeverNothingNeedsYou() throws {
        makeView(try model(isConnected: false) { nothingNeedsYou(&$0, summary: "clear") })

        XCTAssertEqual(try text("fred.summary"), "Not connected")
        XCTAssertEqual(try text("fred.needs.empty"), "Checking…")
        XCTAssertFalse(allText().contains("Nothing needs you"))
        let pane: NSView = try requireView("fred.needs.pane")
        XCTAssertEqual(pane.alphaValue, 0.5)
    }

    func testAConnectedButNotCurrentListSaysCheckingAndIsDimmedUntilAFreshFrame() throws {
        var m = try model { nothingNeedsYou(&$0, summary: "clear") }
        m.needsYouIsCurrent = false
        makeView(m)

        XCTAssertEqual(try text("fred.summary"), "Checking…")
        XCTAssertEqual(try text("fred.needs.empty"), "Checking…")
        XCTAssertFalse(allText().contains("Nothing needs you"))
        let pane: NSView = try requireView("fred.needs.pane")
        XCTAssertEqual(pane.alphaValue, 0.5)

        m.needsYouIsCurrent = true
        sut.model = m
        relayout()
        XCTAssertEqual(try text("fred.summary"), "Nothing needs you")
    }

    // MARK: - The store: current only between a frame and the next disconnect

    func testTheStoreSaysTheNeedsYouListIsCurrentOnlyAfterAFreshFrameAndNotAfterADisconnect() throws {
        let store = AppStore.shared
        defer { store.daemonDisconnectedForTesting() }
        let obj = try fixtureObject()
        let mailbox = try decode(MailboxSnapshot.self, obj["mailbox"] as Any)
        let calendar = try decode(CalendarSnapshot.self, obj["calendar"] as Any)
        let needs = try decode(FredNeedsYouSnapshot.self, obj["needs_you"] as Any)
        let sources = try decode([FredSourceStatus].self, obj["sources"] ?? [])

        store.daemonDisconnectedForTesting()
        XCTAssertFalse(store.fredNeedsYouIsCurrent)

        store.applyForTesting(.fredState(mailbox: mailbox, calendar: calendar, needsYou: needs, sources: sources))
        XCTAssertTrue(store.fredNeedsYouIsCurrent)
        XCTAssertNotNil(store.fredNeedsYou)

        store.daemonDisconnectedForTesting()
        XCTAssertFalse(store.fredNeedsYouIsCurrent)
        XCTAssertNotNil(store.fredNeedsYou, "the last list is kept (dimmed), just not current")
    }

    // MARK: - Retry cooldown reads "Checking…"

    func testASourceSaysCheckingInItsPaneStatusWhileItsRetryCoolsDown() throws {
        makeView(try model { obj in
            obj["sources"] = [source("mail", "stale"), source("calendar", "checked")]
        })
        show(.mail)
        XCTAssertNotEqual(try text("fred.inbox.status"), "Checking…")

        sut.pressRetry(.mail)
        XCTAssertEqual(try text("fred.inbox.status"), "Checking…")

        fakeScheduler.fireAfter()
        relayout()
        XCTAssertNotEqual(try text("fred.inbox.status"), "Checking…")
    }

    // MARK: - F0B-5: the "opened" calendar refresh

    func testOpeningFredAsksForACalendarRefreshOnceWhenItComesOnScreen() throws {
        makeView(try model())

        XCTAssertEqual(openedCount, 1, "putting the view in a window counts as opening it")
    }

    func testOpenedIsSentAtMostOncePerThirtySeconds() throws {
        makeView(try model())
        XCTAssertEqual(openedCount, 1)

        sut.noteOpened()
        sut.noteOpened()
        XCTAssertEqual(openedCount, 1, "twice at the same moment sends once")

        clock.now = Self.t0.addingTimeInterval(29)
        sut.noteOpened()
        XCTAssertEqual(openedCount, 1, "29 s later is still too soon")

        clock.now = Self.t0.addingTimeInterval(31)
        sut.noteOpened()
        XCTAssertEqual(openedCount, 2, "31 s later goes out again")

        sut.noteOpened()
        XCTAssertEqual(openedCount, 2)
    }

    // MARK: - Helpers

    private func allText() -> [String] {
        var out: [String] = []
        func walk(_ v: NSView) {
            if v.isHidden { return }
            if let tf = v as? NSTextField { out.append(tf.stringValue) }
            if let b = v as? NSButton { out.append(b.title) }
            if let table = v as? NSTableView {
                for r in 0..<table.numberOfRows {
                    if let cell = table.view(atColumn: 0, row: r, makeIfNecessary: true) { walk(cell) }
                }
            }
            v.subviews.forEach(walk)
        }
        walk(sut)
        return out
    }
}

// MARK: - Permission to archive mail: the grant tracker

// The daemon sends no reply to a consent request; the outcome is a later `fred_state` frame, and ordinary polls
// send frames too. Synthetic data only.

private let archivePromptJSON = """
{"verification_uri":"https://microsoft.com/devicelogin","user_code":"WRITE-123",\
"expires_at":"2026-12-10T21:15:00Z","kind":"device_code","account":"work","provider":"microsoft"}
"""

private func archiveJSON(_ status: String, prompt: Bool = false, message: String? = nil) -> String {
    #"{"status":"\#(status)""# + (prompt ? #","prompt":\#(archivePromptJSON)"# : "")
        + (message.map { #","message":"\#($0)""# } ?? "") + "}"
}

final class FredArchiveGrantTrackerTests: XCTestCase {

    private var tracker = FredArchiveGrantTracker()

    private func wire(_ status: String, prompt: Bool = false, message: String? = nil) throws -> FredArchiveConsentState {
        let decoder = JSONDecoder()
        decoder.dateDecodingStrategy = .iso8601
        return try decoder.decode(FredArchiveConsentState.self,
                                  from: Data(archiveJSON(status, prompt: prompt, message: message).utf8))
    }

    private func frame(_ status: String, prompt: Bool = false) throws {
        tracker.frame(try wire(status, prompt: prompt))
    }

    /// A fresh tracker that has seen `status` and then had a grant sent.
    private func waiting(from status: String = "needs_consent") throws -> Int {
        tracker = FredArchiveGrantTracker()
        try frame(status)
        let attempt = tracker.grant(send: { true })
        return try XCTUnwrap(attempt, "a grant from \(status) waits for the prompt")
    }

    private func assertPublished(_ capability: FredArchiveCapability, code: String? = nil, _ message: String = "",
                                 file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertEqual(tracker.capability, capability, message, file: file, line: line)
        XCTAssertEqual(tracker.prompt?.userCode, code, message, file: file, line: line)
    }

    // MARK: No attempt running

    func testWithNoAttemptRunningTheLatestFrameIsPublished() throws {
        assertPublished(.unsupported, "before any frame")
        let cases: [(status: String, capability: FredArchiveCapability)] = [
            ("granted", .on), ("needs_consent", .off), ("declined", .failed),
            ("admin_approval_required", .adminApprovalRequired), ("off", .off), ("something_new", .unsupported),
        ]
        for c in cases {
            tracker = FredArchiveGrantTracker()
            try frame(c.status)
            assertPublished(c.capability, c.status)
        }
        try frame("granted")
        tracker.frame(nil)
        assertPublished(.unsupported, "the daemon stopped sending the state")
    }

    func testAPromptIsPublishedOnlyWhileSigningInEvenWhenThisAppDidNotAsk() throws {
        try frame("needs_consent", prompt: true)
        assertPublished(.signingIn, code: "WRITE-123")

        try frame("granted", prompt: true)
        assertPublished(.on, "a prompt beside another status is not published")
    }

    // MARK: Grant

    func testAGrantDoesNothingWhenArchiveIsOnOrUnsupported() throws {
        for (status, capability) in [("granted", FredArchiveCapability.on), ("something_new", .unsupported)] {
            tracker = FredArchiveGrantTracker()
            try frame(status)
            var sends = 0
            let attempt = tracker.grant(send: { sends += 1; return true })
            XCTAssertNil(attempt, status)
            XCTAssertEqual(sends, 0, status)
            assertPublished(capability, status)
        }
    }

    func testAGrantWhenTheDaemonSaysOffSendsNothingAndFails() throws {
        try frame("off")
        var sends = 0
        let attempt = tracker.grant(send: { sends += 1; return true })
        XCTAssertNil(attempt)
        XCTAssertEqual(sends, 0)
        assertPublished(.failed)
    }

    func testAGrantSendsEnableOnceAndSignsInWithNoPromptYet() throws {
        for status in ["needs_consent", "declined", "admin_approval_required"] {
            tracker = FredArchiveGrantTracker()
            try frame(status)
            var sends = 0
            let attempt = tracker.grant(send: { sends += 1; return true })
            XCTAssertNotNil(attempt, status)
            XCTAssertEqual(sends, 1, status)
            assertPublished(.signingIn, status)
        }
    }

    func testAGrantThatCannotBeSentFailsAtOnce() throws {
        try frame("needs_consent")
        let attempt = tracker.grant(send: { false })
        XCTAssertNil(attempt)
        assertPublished(.failed)
    }

    // MARK: Waiting for the prompt

    func testAPollThatRepeatsThePreviousStatusKeepsWaiting() throws {
        for status in ["needs_consent", "declined", "admin_approval_required"] {
            _ = try waiting(from: status)
            try frame(status)
            assertPublished(.signingIn, "repeated \(status) is not an answer")
        }
        _ = try waiting(from: "declined")
        try frame("needs_consent")
        assertPublished(.signingIn, "needs_consent without a prompt is not an answer")
    }

    func testThePromptArrivingEndsTheWaitAndTheTimerNoLongerApplies() throws {
        let attempt = try waiting()
        try frame("needs_consent", prompt: true)
        assertPublished(.signingIn, code: "WRITE-123")

        tracker.timedOut(attempt: attempt)
        assertPublished(.signingIn, code: "WRITE-123")
    }

    func testAnAnswerEndsTheWaitAndTheTimerNoLongerApplies() throws {
        let cases: [(status: String?, capability: FredArchiveCapability)] = [
            ("granted", .on), ("declined", .failed), ("admin_approval_required", .adminApprovalRequired),
            ("off", .off), ("something_new", .unsupported), (nil, .unsupported),
        ]
        for c in cases {
            let attempt = try waiting()
            tracker.frame(try c.status.map { try wire($0) })
            assertPublished(c.capability, c.status ?? "missing")
            tracker.timedOut(attempt: attempt)
            assertPublished(c.capability, "after the timer: \(c.status ?? "missing")")
        }
    }

    // MARK: Timeout

    func testThePromptTimeoutIsThirtySeconds() {
        XCTAssertEqual(FredArchiveGrantTracker.promptTimeout, 30)
    }

    func testTimingOutFailsUnlessTheLatestStatusIsAdminApprovalRequired() throws {
        var attempt = try waiting()
        tracker.timedOut(attempt: attempt)
        assertPublished(.failed)

        attempt = try waiting(from: "admin_approval_required")
        try frame("admin_approval_required")
        tracker.timedOut(attempt: attempt)
        assertPublished(.adminApprovalRequired)

        attempt = try waiting(from: "admin_approval_required")
        try frame("needs_consent")
        tracker.timedOut(attempt: attempt)
        assertPublished(.failed, "the latest status decides, not the one at the grant")
    }

    func testAnOldTimerCannotEndANewerAttempt() throws {
        let first = try waiting()
        tracker.turnedOff()
        let second = try XCTUnwrap(tracker.grant(send: { true }))
        XCTAssertNotEqual(first, second)

        tracker.timedOut(attempt: first)
        assertPublished(.signingIn)

        tracker.timedOut(attempt: second)
        assertPublished(.failed)
    }

    // MARK: After the prompt

    func testASignInThatEndsWithoutAGrantFails() throws {
        for askedHere in [true, false] {
            for status in ["needs_consent", "off"] {
                tracker = FredArchiveGrantTracker()
                if askedHere { _ = try waiting() }
                try frame("needs_consent", prompt: true)
                try frame(status)
                assertPublished(.failed, "\(status), asked here: \(askedHere)")
            }
        }
    }

    func testAnyOtherStatusAfterThePromptPublishesItsOwnValue() throws {
        let cases: [(status: String?, capability: FredArchiveCapability)] = [
            ("granted", .on), ("declined", .failed), ("admin_approval_required", .adminApprovalRequired),
            ("something_new", .unsupported), (nil, .unsupported),
        ]
        for c in cases {
            tracker = FredArchiveGrantTracker()
            try frame("needs_consent", prompt: true)
            tracker.frame(try c.status.map { try wire($0) })
            assertPublished(c.capability, c.status ?? "missing")
        }
    }

    // MARK: A failure is remembered

    func testAFailureSurvivesPollsThatSayNeedsConsentOrOff() throws {
        let attempt = try waiting()
        tracker.timedOut(attempt: attempt)
        for status in ["needs_consent", "off", "needs_consent"] {
            try frame(status)
            assertPublished(.failed, status)
        }
    }

    func testAFailureIsForgottenByANewGrantOrADifferentStatus() throws {
        try frame("needs_consent")
        _ = tracker.grant(send: { false })
        let retry = tracker.grant(send: { true })
        XCTAssertNotNil(retry)
        assertPublished(.signingIn, "a new grant")

        tracker = FredArchiveGrantTracker()
        try frame("needs_consent")
        _ = tracker.grant(send: { false })
        try frame("granted")
        assertPublished(.on, "a different status")
        try frame("needs_consent")
        assertPublished(.off, "the old failure does not come back")
    }

    // MARK: Why it failed

    func testAConsentStateDecodesItsMessageAndAnOlderOneHasNone() throws {
        XCTAssertEqual(try wire("needs_consent", message: "why").message, "why")
        XCTAssertNil(try wire("needs_consent").message)
    }

    func testTheDaemonsMessageIsPublishedOnlyWhileTheCapabilityIsFailed() throws {
        _ = try waiting()
        try frame("needs_consent", prompt: true)
        XCTAssertNil(tracker.message, "signing in")

        tracker.frame(try wire("needs_consent", message: "why"))
        assertPublished(.failed)
        XCTAssertEqual(tracker.message, "why")

        tracker.frame(try wire("granted", message: "saved nowhere"))
        XCTAssertNil(tracker.message, "on")

        tracker = FredArchiveGrantTracker()
        tracker.frame(try wire("needs_consent", message: "why"))
        XCTAssertNil(tracker.message, "off, with nothing failed")
    }

    // MARK: Turn off

    func testTurningOffNeverShowsOffBeforeTheDaemonSaysSo() throws {
        try frame("granted")
        tracker.turnedOff()
        assertPublished(.on)

        try frame("off")
        assertPublished(.off)
    }

    func testTurningOffForgetsARunningAttempt() throws {
        let attempt = try waiting()
        tracker.turnedOff()
        assertPublished(.off, "the last wire state is needs_consent")

        tracker.timedOut(attempt: attempt)
        assertPublished(.off)
    }

    func testTurningOffForgetsAFailure() throws {
        try frame("needs_consent")
        _ = tracker.grant(send: { false })
        tracker.turnedOff()
        assertPublished(.off)

        try frame("needs_consent")
        assertPublished(.off)
    }

    // MARK: Disconnect

    func testADisconnectFailsARunningAttemptOrSignIn() throws {
        let attempt = try waiting()
        tracker.disconnected()
        assertPublished(.failed, "waiting for the prompt")
        tracker.timedOut(attempt: attempt)
        assertPublished(.failed)

        tracker = FredArchiveGrantTracker()
        try frame("needs_consent", prompt: true)
        tracker.disconnected()
        assertPublished(.failed, "signing in")
        try frame("needs_consent")
        assertPublished(.failed, "the next poll does not clear it")
        try frame("granted")
        assertPublished(.on)
    }

    func testADisconnectKeepsEveryOtherValue() throws {
        tracker.disconnected()
        assertPublished(.unsupported)

        let cases: [(status: String, capability: FredArchiveCapability)] = [
            ("granted", .on), ("needs_consent", .off), ("admin_approval_required", .adminApprovalRequired),
        ]
        for c in cases {
            tracker = FredArchiveGrantTracker()
            try frame(c.status)
            tracker.disconnected()
            assertPublished(c.capability, c.status)
        }
    }
}

// MARK: - Permission to archive mail: the store

extension FredNeedsYouSurfaceTests {

    /// The golden frame's mailbox and calendar with `archive` set and no sign-in prompts of their own.
    private func applyArchiveFrame(_ status: String, prompt: Bool = false, message: String? = nil) throws {
        let obj = try fixtureObject()
        var mail = try XCTUnwrap(obj["mailbox"] as? [String: Any])
        mail["auth_prompt"] = nil
        let archive = archiveJSON(status, prompt: prompt, message: message)
        mail["archive"] = try JSONSerialization.jsonObject(with: Data(archive.utf8))
        var cal = try XCTUnwrap(obj["calendar"] as? [String: Any])
        cal["auth_prompt"] = nil
        AppStore.shared.applyForTesting(.fredState(
            mailbox: try decode(MailboxSnapshot.self, mail),
            calendar: try decode(CalendarSnapshot.self, cal),
            needsYou: try decode(FredNeedsYouSnapshot.self, obj["needs_you"] as Any),
            sources: try decode([FredSourceStatus].self, obj["sources"] ?? [])))
    }

    func testTheStorePublishesArchivePermissionAndKeepsItsPromptOutOfMailAndCalendar() throws {
        let store = AppStore.shared
        store.resetFredArchiveForTesting()
        defer { store.resetFredArchiveForTesting() }
        XCTAssertEqual(store.fredArchiveCapability, .unsupported)

        try applyArchiveFrame("needs_consent", prompt: true)
        XCTAssertEqual(store.fredArchiveCapability, .signingIn)
        XCTAssertEqual(store.fredArchivePrompt?.userCode, "WRITE-123")
        XCTAssertNil(store.fredMailbox?.authPrompt)
        XCTAssertNil(store.fredCalendar?.authPrompt)

        try applyArchiveFrame("granted")
        XCTAssertEqual(store.fredArchiveCapability, .on)
        XCTAssertNil(store.fredArchivePrompt)
    }

    func testTheStorePublishesTheFailureMessageBeforeTheFailedCapability() throws {
        let store = AppStore.shared
        store.resetFredArchiveForTesting()
        defer { store.resetFredArchiveForTesting() }
        try applyArchiveFrame("needs_consent", prompt: true)
        XCTAssertNil(store.fredArchiveMessage)

        var seenWhenFailed: [String?] = []
        let watching = store.$fredArchiveCapability.sink { capability in
            if capability == .failed { seenWhenFailed.append(store.fredArchiveMessage) }
        }
        defer { watching.cancel() }
        try applyArchiveFrame("needs_consent", message: "why")

        XCTAssertEqual(seenWhenFailed, ["why"])
        XCTAssertEqual(store.fredArchiveMessage, "why")

        try applyArchiveFrame("granted")
        XCTAssertNil(store.fredArchiveMessage)
    }

    func testAGrantWhileDisconnectedFails() throws {
        let store = AppStore.shared
        store.resetFredArchiveForTesting()
        defer { store.resetFredArchiveForTesting() }
        try applyArchiveFrame("needs_consent")

        store.requestFredArchiveConsent()

        XCTAssertEqual(store.fredArchiveCapability, .failed)
        XCTAssertNil(store.fredArchivePrompt)
    }

    func testTurningArchiveOffWhileDisconnectedDoesNotClaimItIsOff() throws {
        let store = AppStore.shared
        store.resetFredArchiveForTesting()
        defer { store.resetFredArchiveForTesting() }
        try applyArchiveFrame("granted")

        store.turnOffFredArchive()

        XCTAssertEqual(store.fredArchiveCapability, .on)
    }

    func testADaemonDisconnectFailsTheStoresSignInAndDropsThePrompt() throws {
        let store = AppStore.shared
        store.resetFredArchiveForTesting()
        defer { store.resetFredArchiveForTesting() }
        try applyArchiveFrame("needs_consent", prompt: true)

        store.daemonDisconnectedForTesting()

        XCTAssertEqual(store.fredArchiveCapability, .failed)
        XCTAssertNil(store.fredArchivePrompt)
    }
}
