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

    func testSlackIsAPlaceholderThatSaysItIsNotSetUpAndOffersNothingToPress() throws {
        makeView(try model())
        show(.slack)

        XCTAssertEqual(try text("fred.slack.status"), "Slack isn't set up on this Mac")
        XCTAssertEqual(try text("fred.slack.empty"), "Slack arrives in a later update.")
        XCTAssertTrue(isShown("fred.slack.empty"))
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
