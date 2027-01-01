import XCTest
import AppKit
import Combine
import NostromoKit

// Behavioural spec for Fred's native surface (slice F0): an Inbox pane and a Today pane
// rendered from `MailboxSnapshot` / `CalendarSnapshot`.
//
// The view is driven only through its public API (`model`, `refreshClock()`) and observed
// only through accessibility identifiers, visible text, and accessibility labels. Time is
// injected (a captured clock the tests advance), the pasteboard is a private named one,
// and the time zone is injected, so nothing here reads the wall clock, the general
// pasteboard, or the machine's display setup. No test depends on the view's 30 s timer.
//
// Fixtures: "today" is 2026-10-10 in America/Chicago (CDT, UTC-5). The default clock is
// 09:18, i.e. 12 minutes before the 09:30 "Eng sync".

final class FredSurfaceViewTests: XCTestCase {

    // MARK: - Identifiers

    private let inboxTable = "fred.inbox.table"
    private let todayTable = "fred.today.table"

    // MARK: - Clock, time zone, lifecycle

    private final class Clock { var now: Date; init(_ now: Date) { self.now = now } }

    private static let chicago = TimeZone(identifier: "America/Chicago")!

    /// A moment on 2026-10-10 in Chicago. "HH:mm" or "HH:mm:ss".
    private static func at(_ hms: String, day: Int = 10) -> Date {
        let p = hms.split(separator: ":").compactMap { Int($0) }
        var cal = Calendar(identifier: .gregorian)
        cal.timeZone = chicago
        var c = DateComponents()
        c.year = 2026; c.month = 10; c.day = day
        c.hour = p[0]; c.minute = p[1]; c.second = p.count > 2 ? p[2] : 0
        return cal.date(from: c)!
    }
    private func at(_ hms: String) -> Date { Self.at(hms) }

    private let clock = Clock(FredSurfaceViewTests.at("09:18"))
    private var now: Date {
        get { clock.now }
        set { clock.now = newValue }
    }

    private var pasteboard: NSPasteboard!
    private var window: NSWindow?
    private var sut: FredSurfaceView!

    /// Stands in for the surface's repeating and one-shot timers. Nothing here waits on a
    /// wall clock: tests fire jobs by hand.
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

        var activeEvery: [Job] { jobs.filter { $0.repeats && !$0.cancelled } }
        var activeAfter: [Job] { jobs.filter { !$0.repeats && !$0.cancelled && !$0.consumed } }
        var allAfter: [Job] { jobs.filter { !$0.repeats } }

        /// One 30 s period elapses for every live repeating job.
        func tickAll() { activeEvery.forEach { $0.action() } }

        /// Run `job` even if it was cancelled: a timer that was already dispatched when it was
        /// cancelled can still deliver its callback.
        func fire(_ job: Job) {
            job.consumed = true
            job.action()
        }

        /// Run every live one-shot job.
        func fireAfter() { activeAfter.forEach(fire) }
    }

    private let fakeScheduler = FakeScheduler()

    /// Stands in for the local key-down monitor: keeps each handler and whether its token was cancelled.
    private final class FakeKeyMonitor {
        final class Install {
            let handler: (NSEvent) -> NSEvent?
            var cancelled = false
            init(_ handler: @escaping (NSEvent) -> NSEvent?) { self.handler = handler }
        }

        private(set) var installs: [Install] = []
        var active: [Install] { installs.filter { !$0.cancelled } }

        var monitor: FredKeyMonitor {
            FredKeyMonitor(install: { [unowned self] handler in
                let install = Install(handler)
                self.installs.append(install)
                return AnyCancellable { install.cancelled = true }
            })
        }
    }

    private let fakeKeys = FakeKeyMonitor()

    override func setUp() {
        super.setUp()
        pasteboard = NSPasteboard(name: NSPasteboard.Name("fred-test-\(UUID().uuidString)"))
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
    private func makeView(mailbox: MailboxSnapshot? = nil,
                          calendar: CalendarSnapshot? = nil,
                          isConnected: Bool = true,
                          timeZone: TimeZone = FredSurfaceViewTests.chicago,
                          detail: FredDetailActions? = nil,
                          onRetry: (() -> Void)? = nil,
                          archive: FredArchiveStore? = nil,
                          undoPermit: ((NSEvent?, NSView) -> HumanGestureVerdict)? = nil) -> FredSurfaceView {
        let clock = self.clock
        let view = FredSurfaceView(
            model: FredSurfaceModel(mailbox: mailbox, calendar: calendar, isConnected: isConnected),
            clock: { clock.now },
            pasteboard: pasteboard,
            timeZone: timeZone,
            scheduler: fakeScheduler.scheduler,
            keyMonitor: fakeKeys.monitor,
            detail: detail,
            onRetry: onRetry,
            archive: archive,
            undoPermit: undoPermit)
        let w = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 900, height: 420),
                         styleMask: [.titled], backing: .buffered, defer: false)
        w.isReleasedWhenClosed = false
        w.contentView = view
        view.layoutSubtreeIfNeeded()
        window = w
        sut = view
        return view
    }

    private func render(mailbox: MailboxSnapshot? = nil, calendar: CalendarSnapshot? = nil, isConnected: Bool = true) {
        sut.model = FredSurfaceModel(mailbox: mailbox, calendar: calendar, isConnected: isConnected)
        sut.layoutSubtreeIfNeeded()
    }

    private func advance(to date: Date) {
        now = date
        sut.refreshClock()
        sut.layoutSubtreeIfNeeded()
    }

    // MARK: - Snapshot builders (decode JSON, as the app does)

    private let isoOut: ISO8601DateFormatter = {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime]
        return f
    }()

    private func decode<T: Decodable>(_ type: T.Type, _ object: [String: Any]) throws -> T {
        let data = try JSONSerialization.data(withJSONObject: object)
        let d = JSONDecoder()
        d.dateDecodingStrategy = .iso8601
        return try d.decode(T.self, from: data)
    }

    private func decode<T: Decodable>(_ type: T.Type, json: String) throws -> T {
        let d = JSONDecoder()
        d.dateDecodingStrategy = .iso8601
        return try d.decode(T.self, from: Data(json.utf8))
    }

    private struct Prompt {
        var uri = "https://microsoft.com/devicelogin"
        var code = "ABCD-EFGH"
        var expires: Date
        /// Emitted only when set: current calls model an older daemon that sends none of these.
        var kind: String?
        var account: String?
        var provider: String?
        var notice: String?
    }

    private func promptJSON(_ p: Prompt) -> [String: Any] {
        var o: [String: Any] = ["verification_uri": p.uri, "user_code": p.code, "expires_at": isoOut.string(from: p.expires)]
        if let kind = p.kind { o["kind"] = kind }
        if let account = p.account { o["account"] = account }
        if let provider = p.provider { o["provider"] = provider }
        if let notice = p.notice { o["notice"] = notice }
        return o
    }

    /// The Outlook link a list item carries.
    private enum Link {
        /// `https://outlook.office.com/m/<index>` (mail) or `/e/<index>` (events).
        case standard
        case absent
        case custom(String)
    }

    private struct Mail {
        var from: String
        var subject: String
        /// Seconds before the clock at build time.
        var ago: TimeInterval = 600
        var vip = false
        var invite = false
        var read = false
        /// Defaults to `m-<index>`.
        var id: String?
        var link: Link = .standard
        /// The config label of the account the item came from. Omitted from the wire when nil.
        var account: String?
    }

    private func mailbox(state: String? = "fresh",
                         unread: Int? = nil,
                         items: [Mail] = [],
                         stale: Bool = false,
                         error: String? = nil,
                         updatedAt: Date? = nil,
                         retryAt: Date? = nil,
                         prompt: Prompt? = nil) throws -> MailboxSnapshot {
        var obj: [String: Any] = [
            "generated_at": isoOut.string(from: now),
            "unread_count": unread ?? items.filter { !$0.read }.count,
            "stale": stale,
            "items": items.enumerated().map { i, m -> [String: Any] in
                var o: [String: Any] = [
                    "id": m.id ?? "m-\(i)",
                    "from": m.from,
                    "subject": m.subject,
                    "received_at": isoOut.string(from: now.addingTimeInterval(-m.ago)),
                    "vip": m.vip,
                    "is_invite": m.invite,
                    "is_read": m.read]
                switch m.link {
                case .standard: o["web_link"] = "https://outlook.office.com/m/\(i)"
                case .absent: break
                case .custom(let url): o["web_link"] = url
                }
                if let account = m.account { o["account"] = account }
                return o
            },
        ]
        if let state { obj["state"] = state }
        if let error { obj["error"] = error }
        if let updatedAt { obj["updated_at"] = isoOut.string(from: updatedAt) }
        if let retryAt { obj["retry_at"] = isoOut.string(from: retryAt) }
        if let prompt { obj["auth_prompt"] = promptJSON(prompt) }
        return try decode(MailboxSnapshot.self, obj)
    }

    private struct Ev {
        var title: String
        var start: Date
        var end: Date
        /// Written to both `status` and `response_status` (the wire carries the response there).
        var status = "accepted"
        var isAllDay: Bool?
        var isCancelled: Bool?
        /// Defaults to `e-<index>`.
        var id: String?
        var link: Link = .standard
        /// The config label of the account the event came from. Omitted from the wire when nil.
        var account: String?
    }

    private func calendar(state: String? = "fresh",
                          events: [Ev] = [],
                          stale: Bool = false,
                          error: String? = nil,
                          updatedAt: Date? = nil,
                          retryAt: Date? = nil,
                          prompt: Prompt? = nil) throws -> CalendarSnapshot {
        var obj: [String: Any] = [
            "sweater": "",
            "stale": stale,
            "events": events.enumerated().map { i, e -> [String: Any] in
                var o: [String: Any] = [
                    "id": e.id ?? "e-\(i)",
                    "start": isoOut.string(from: e.start),
                    "end": isoOut.string(from: e.end),
                    "title": e.title,
                    "status": e.status,
                    "response_status": e.status,
                    // The daemon's own flag is deliberately wrong: the view must use the clock.
                    "is_now": false,
                ]
                if let a = e.isAllDay { o["is_all_day"] = a }
                if let c = e.isCancelled { o["is_cancelled"] = c }
                switch e.link {
                case .standard: o["web_link"] = "https://outlook.office.com/e/\(i)"
                case .absent: break
                case .custom(let url): o["web_link"] = url
                }
                if let account = e.account { o["account"] = account }
                return o
            },
        ]
        if let state { obj["state"] = state }
        if let error { obj["error"] = error }
        if let updatedAt { obj["updated_at"] = isoOut.string(from: updatedAt) }
        if let retryAt { obj["retry_at"] = isoOut.string(from: retryAt) }
        if let prompt { obj["auth_prompt"] = promptJSON(prompt) }
        return try decode(CalendarSnapshot.self, obj)
    }

    private func ev(_ title: String, _ start: String, _ end: String, status: String = "accepted") -> Ev {
        Ev(title: title, start: at(start), end: at(end), status: status)
    }

    private var engSync: Ev { ev("Eng sync", "09:30", "10:00") }
    private var designReview: Ev { ev("Design review", "11:30", "12:30") }

    /// Three items, but 12 unread overall (the mailbox holds more than the daemon lists).
    private func inboxSample() throws -> MailboxSnapshot {
        try mailbox(unread: 12, items: [
            Mail(from: "Alice Smith <alice@x.com>", subject: "Q3 budget", ago: 5 * 60, vip: true),
            Mail(from: "Bob Jones <bob@x.com>", subject: "Lunch plans", ago: 2 * 3600),
            Mail(from: "carol@x.com", subject: "Weekly digest", ago: 30 * 3600, read: true),
        ])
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

    private func field(_ id: String, file: StaticString = #filePath, line: UInt = #line) throws -> NSTextField {
        try requireView(id, file: file, line: line)
    }

    private func banner(_ id: String, file: StaticString = #filePath, line: UInt = #line) throws -> SourceStateBanner {
        try requireView(id, file: file, line: line)
    }

    private func visible(_ v: NSView) -> Bool { !v.isHiddenOrHasHiddenAncestor }

    /// The banner's message when it is showing, `nil` when hidden.
    private func bannerMessage(_ id: String, file: StaticString = #filePath, line: UInt = #line) throws -> String? {
        let b = try banner(id, file: file, line: line)
        return b.isHidden ? nil : b.content?.message
    }

    /// A header/label's text.
    private func text(_ id: String, file: StaticString = #filePath, line: UInt = #line) throws -> String {
        try field(id, file: file, line: line).stringValue
    }

    /// A label's text, or "" when it is not on screen.
    private func shownText(_ id: String, file: StaticString = #filePath, line: UInt = #line) throws -> String {
        let f = try field(id, file: file, line: line)
        return visible(f) ? f.stringValue : ""
    }

    private func isShown(_ id: String) -> Bool {
        guard let v = find(id, in: sut) else { return false }
        return visible(v)
    }

    private func rowCount(_ tableID: String, file: StaticString = #filePath, line: UInt = #line) throws -> Int {
        let table: NSTableView = try requireView(tableID, file: file, line: line)
        return table.numberOfRows
    }

    private func rowView(_ tableID: String, _ row: Int, file: StaticString = #filePath, line: UInt = #line) throws -> NSView {
        let table: NSTableView = try requireView(tableID, file: file, line: line)
        return try XCTUnwrap(table.view(atColumn: 0, row: row, makeIfNecessary: true),
                             "\(tableID) has no cell at row \(row)", file: file, line: line)
    }

    private func rowField(_ tableID: String, _ row: Int, _ id: String,
                          file: StaticString = #filePath, line: UInt = #line) throws -> NSTextField {
        let cell = try rowView(tableID, row, file: file, line: line)
        return try requireView(id, in: cell, file: file, line: line)
    }

    private func rowLabel(_ tableID: String, _ row: Int, file: StaticString = #filePath, line: UInt = #line) throws -> String {
        try rowView(tableID, row, file: file, line: line).accessibilityLabel() ?? ""
    }

    /// One string per row for the given cell identifier.
    private func column(_ tableID: String, _ id: String, file: StaticString = #filePath, line: UInt = #line) throws -> [String] {
        let n = try rowCount(tableID, file: file, line: line)
        return try (0..<n).map { try rowField(tableID, $0, id, file: file, line: line).stringValue }
    }

    private func todayRow(_ title: String, file: StaticString = #filePath, line: UInt = #line) throws -> Int {
        let titles = try column(todayTable, "fred.row.title", file: file, line: line)
        return try XCTUnwrap(titles.firstIndex(of: title), "no Today row titled \(title); rows: \(titles)", file: file, line: line)
    }

    /// Titles of the Today rows currently marked "Now".
    private func nowRows(file: StaticString = #filePath, line: UInt = #line) throws -> [String] {
        let n = try rowCount(todayTable, file: file, line: line)
        var out: [String] = []
        for r in 0..<n {
            let marker = try rowField(todayTable, r, "fred.row.now", file: file, line: line)
            if !marker.isHidden {
                XCTAssertEqual(marker.stringValue, "Now", file: file, line: line)
                out.append(try rowField(todayTable, r, "fred.row.title", file: file, line: line).stringValue)
            }
        }
        return out
    }

    /// Every string visible to a user (or, with `visibleOnly: false`, present at all) anywhere in the view.
    private func allText(visibleOnly: Bool = true) -> [String] {
        var out: [String] = []
        func walk(_ v: NSView) {
            if visibleOnly && v.isHidden { return }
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

    private func stringOf(_ v: NSView) -> String? {
        if let t = v as? NSTextField { return t.stringValue }
        if let b = v as? NSButton { return b.title }
        return nil
    }

    private func attributedOf(_ v: NSView) -> NSAttributedString? {
        if let t = v as? NSTextField { return t.attributedStringValue }
        if let b = v as? NSButton { return b.attributedTitle }
        return nil
    }

    private func hasLink(_ s: NSAttributedString) -> Bool {
        var found = false
        s.enumerateAttribute(.link, in: NSRange(location: 0, length: s.length)) { value, _, _ in
            if value != nil { found = true }
        }
        return found
    }

    private func isBold(_ f: NSTextField) -> Bool {
        let attr = f.attributedStringValue
        let font = (attr.length > 0 ? attr.attribute(.font, at: 0, effectiveRange: nil) as? NSFont : nil) ?? f.font
        guard let font else { return false }
        if font.fontDescriptor.symbolicTraits.contains(.bold) { return true }
        let traits = font.fontDescriptor.object(forKey: .traits) as? [NSFontDescriptor.TraitKey: Any]
        let weight = (traits?[.weight] as? NSNumber)?.doubleValue ?? 0
        return weight >= Double(NSFont.Weight.semibold.rawValue)
    }

    private func contains(_ haystack: String, _ needle: String, caseInsensitive: Bool = false) -> Bool {
        haystack.range(of: needle, options: caseInsensitive ? [.caseInsensitive] : []) != nil
    }

    // MARK: - Inbox: ordering and header

    func testInboxListsUnreadFirstThenNewestFirstWithReadRowsAfter() throws {
        makeView(mailbox: try mailbox(items: [
            Mail(from: "Read Newest <a@x.com>", subject: "s1", ago: 5 * 60, read: true),
            Mail(from: "Unread Older <b@x.com>", subject: "s2", ago: 3600),
            Mail(from: "Unread Newest <c@x.com>", subject: "s3", ago: 20 * 60),
            Mail(from: "Read Older <d@x.com>", subject: "s4", ago: 7200, read: true),
        ]))
        XCTAssertEqual(try column(inboxTable, "fred.row.sender"),
                       ["Unread Newest", "Unread Older", "Read Newest", "Read Older"],
                       "unread rows come first (newest first), then read rows (newest first)")
        XCTAssertEqual(try column(inboxTable, "fred.row.subject"), ["s3", "s2", "s1", "s4"])
    }

    func testInboxHeaderShowsTheUnreadCountEvenWhenFewerItemsAreListed() throws {
        makeView(mailbox: try inboxSample())
        XCTAssertEqual(try text("fred.inbox.header"), "Inbox · 12 unread")
        XCTAssertEqual(try rowCount(inboxTable), 3)
    }

    func testInboxHeaderNeverShowsACountWhenTheCountCannotBeTrusted() throws {
        makeView()
        for state in ["loading", "unauthenticated", "error", "not_configured"] {
            render(mailbox: try mailbox(state: state, unread: 12, items: [], error: state == "error" ? "boom" : nil))
            XCTAssertEqual(try text("fred.inbox.header"), "Inbox", "state \(state) must not show a count")
        }
        render(mailbox: nil)
        XCTAssertEqual(try text("fred.inbox.header"), "Inbox", "no snapshot yet must not show a count")
    }

    func testInboxHeaderKeepsTheCountWhileStaleOrRateLimited() throws {
        let items = [Mail(from: "Alice <a@x.com>", subject: "Hi")]
        makeView(mailbox: try mailbox(state: "stale", unread: 12, items: items, stale: true,
                                      error: "timeout", updatedAt: now.addingTimeInterval(-600)))
        XCTAssertEqual(try text("fred.inbox.header"), "Inbox · 12 unread")
        render(mailbox: try mailbox(state: "rate_limited", unread: 12, items: items))
        XCTAssertEqual(try text("fred.inbox.header"), "Inbox · 12 unread")
    }

    // MARK: - Inbox: row content

    func testInboxSenderShowsTheDisplayNameOnlyOrTheRawStringWithoutAngleBrackets() throws {
        makeView(mailbox: try inboxSample())
        let senders = try column(inboxTable, "fred.row.sender")
        XCTAssertEqual(Set(senders), ["Alice Smith", "Bob Jones", "carol@x.com"])
    }

    func testInboxRowMarksUnreadVipAndInviteAsVisibleViewsAndInTheSpokenLabel() throws {
        makeView(mailbox: try mailbox(items: [
            Mail(from: "Alice Smith <alice@x.com>", subject: "Quarterly numbers", ago: 5 * 60, vip: true, invite: true),
        ]))
        XCTAssertEqual(try rowCount(inboxTable), 1)
        let dot: NSView = try requireView("fred.row.unread", in: try rowView(inboxTable, 0))
        XCTAssertFalse(dot.isHidden, "unread row shows the unread dot")
        let vip = try rowField(inboxTable, 0, "fred.row.vip")
        XCTAssertFalse(vip.isHidden)
        XCTAssertEqual(vip.stringValue, "VIP")
        let invite = try rowField(inboxTable, 0, "fred.row.invite")
        XCTAssertFalse(invite.isHidden)
        XCTAssertEqual(invite.stringValue, "Invite")

        let label = try rowLabel(inboxTable, 0)
        for word in ["Unread", "VIP", "Invite", "Alice Smith", "Quarterly numbers", "5 min ago"] {
            XCTAssertTrue(contains(label, word), "spoken label \"\(label)\" should contain \"\(word)\"")
        }
    }

    func testInboxReadRowWithNoFlagsShowsNoMarksAndNoMarkWordsInItsLabel() throws {
        makeView(mailbox: try mailbox(items: [
            Mail(from: "Carol Diaz <carol@x.com>", subject: "Weekly digest", ago: 3 * 3600, read: true),
        ]))
        let dot: NSView = try requireView("fred.row.unread", in: try rowView(inboxTable, 0))
        XCTAssertTrue(dot.isHidden, "read row hides the unread dot")
        XCTAssertTrue(try rowField(inboxTable, 0, "fred.row.vip").isHidden)
        XCTAssertTrue(try rowField(inboxTable, 0, "fred.row.invite").isHidden)

        let label = try rowLabel(inboxTable, 0)
        for word in ["Unread", "VIP", "Invite"] {
            XCTAssertFalse(contains(label, word, caseInsensitive: true), "read row label \"\(label)\" must not contain \"\(word)\"")
        }
        for word in ["Carol Diaz", "Weekly digest", "3 h ago"] {
            XCTAssertTrue(contains(label, word), "spoken label \"\(label)\" should contain \"\(word)\"")
        }
    }

    func testInboxMarksAreIndependentVipWithoutInviteAndInviteWithoutVip() throws {
        makeView(mailbox: try mailbox(items: [
            Mail(from: "Vera <v@x.com>", subject: "only vip", ago: 60, vip: true),
            Mail(from: "Ian <i@x.com>", subject: "only invite", ago: 120, invite: true),
        ]))
        let subjects = try column(inboxTable, "fred.row.subject")
        let v = try XCTUnwrap(subjects.firstIndex(of: "only vip"))
        let i = try XCTUnwrap(subjects.firstIndex(of: "only invite"))
        XCTAssertFalse(try rowField(inboxTable, v, "fred.row.vip").isHidden)
        XCTAssertTrue(try rowField(inboxTable, v, "fred.row.invite").isHidden)
        XCTAssertTrue(try rowField(inboxTable, i, "fred.row.vip").isHidden)
        XCTAssertFalse(try rowField(inboxTable, i, "fred.row.invite").isHidden)
        XCTAssertFalse(contains(try rowLabel(inboxTable, v), "Invite"))
        XCTAssertFalse(contains(try rowLabel(inboxTable, i), "VIP"))
    }

    func testInboxSenderIsBoldForUnreadRowsAndRegularForReadRows() throws {
        makeView(mailbox: try mailbox(items: [
            Mail(from: "Una Unread <u@x.com>", subject: "a", ago: 60),
            Mail(from: "Rita Read <r@x.com>", subject: "b", ago: 120, read: true),
        ]))
        let senders = try column(inboxTable, "fred.row.sender")
        let u = try XCTUnwrap(senders.firstIndex(of: "Una Unread"))
        let r = try XCTUnwrap(senders.firstIndex(of: "Rita Read"))
        XCTAssertTrue(isBold(try rowField(inboxTable, u, "fred.row.sender")), "unread sender is bold/semibold")
        XCTAssertFalse(isBold(try rowField(inboxTable, r, "fred.row.sender")), "read sender is regular weight")
    }

    // MARK: - Inbox: relative time

    func testInboxRelativeTimesFollowTheBoundaries() throws {
        // Newest first == ascending age, since every row is unread.
        let cases: [(ago: TimeInterval, text: String)] = [
            (30, "just now"), (59, "just now"), (60, "1 min ago"), (5 * 60, "5 min ago"),
            (59 * 60 + 59, "59 min ago"), (3600, "1 h ago"), (3 * 3600, "3 h ago"),
            (24 * 3600 - 1, "23 h ago"), (24 * 3600, "yesterday"), (48 * 3600 - 1, "yesterday"),
            (48 * 3600, "2 d ago"), (3 * 86400, "3 d ago"),
        ]
        makeView(mailbox: try mailbox(items: cases.reversed().enumerated().map { i, c in
            Mail(from: "Sender <s@x.com>", subject: "s\(i)", ago: c.ago)
        }))
        XCTAssertEqual(try column(inboxTable, "fred.row.time"), cases.map(\.text))
    }

    func testInboxRelativeTimesMoveForwardWhenTheClockAdvancesWithoutANewModel() throws {
        makeView(mailbox: try mailbox(items: [Mail(from: "Alice <a@x.com>", subject: "Hi", ago: 5 * 60)]))
        XCTAssertEqual(try column(inboxTable, "fred.row.time"), ["5 min ago"])
        advance(to: now.addingTimeInterval(10 * 60))
        XCTAssertEqual(try column(inboxTable, "fred.row.time"), ["15 min ago"])
        XCTAssertTrue(contains(try rowLabel(inboxTable, 0), "15 min ago"), "spoken label follows the refreshed time")
    }

    // MARK: - Inbox: empty

    func testInboxShowsAPositiveEmptyMessageForFreshOrEmptyWithNoItems() throws {
        makeView()
        for state in ["empty", "fresh"] {
            render(mailbox: try mailbox(state: state, unread: 0, items: []))
            XCTAssertTrue(isShown("fred.inbox.empty"), "state \(state) with no items shows the empty message")
            XCTAssertEqual(try text("fred.inbox.empty"), "No messages in your Inbox")
            XCTAssertEqual(try rowCount(inboxTable), 0)
            XCTAssertNil(try bannerMessage("fred.inbox.banner"), "an empty inbox is not a problem state")
        }
    }

    func testInboxEmptyMessageIsHiddenWhenThereAreMessages() throws {
        makeView(mailbox: try inboxSample())
        XCTAssertFalse(isShown("fred.inbox.empty"))
    }

    // MARK: - Today: ordering, time ranges, header

    func testTodayRowsAreInStartOrderWithExactTimeRanges() throws {
        let allDay = Ev(title: "Offsite", start: at("00:00"), end: Self.at("00:00", day: 11), isAllDay: true)
        makeView(calendar: try calendar(events: [
            ev("Retro", "15:00", "15:45"),
            engSync,
            designReview,
            allDay,
        ]))
        XCTAssertEqual(try column(todayTable, "fred.row.title"), ["Offsite", "Eng sync", "Design review", "Retro"])
        XCTAssertEqual(try column(todayTable, "fred.row.timerange"),
                       ["All day", "9:30–10:00 am", "11:30 am–12:30 pm", "3:00–3:45 pm"])
        XCTAssertEqual(try text("fred.today.header"), "Today · 4 meetings",
                       "all-day events count; only cancelled ones are excluded")
    }

    func testTodayTimeRangesAreFormattedInTheInjectedTimeZone() throws {
        makeView(calendar: try calendar(events: [engSync]),
                 timeZone: TimeZone(identifier: "America/New_York")!)
        XCTAssertEqual(try column(todayTable, "fred.row.timerange"), ["10:30–11:00 am"])
    }

    func testTodayHeaderCountsMeetingsAndSingularises() throws {
        makeView(calendar: try calendar(events: [engSync, designReview, ev("Retro", "15:00", "15:45")]))
        XCTAssertEqual(try text("fred.today.header"), "Today · 3 meetings")
        render(calendar: try calendar(events: [engSync]))
        XCTAssertEqual(try text("fred.today.header"), "Today · 1 meeting")
    }

    func testTodayHeaderIsJustTodayWhenThereIsNoDataToCount() throws {
        makeView()
        for state in ["loading", "unauthenticated", "error", "not_configured"] {
            render(calendar: try calendar(state: state, events: [engSync, designReview],
                                          error: state == "error" ? "boom" : nil))
            XCTAssertEqual(try text("fred.today.header"), "Today", "state \(state) must not show a meeting count")
        }
        render(calendar: nil)
        XCTAssertEqual(try text("fred.today.header"), "Today")
    }

    // MARK: - Today: status words

    func testTodayShowsAStatusWordForEveryResponseValue() throws {
        let cases: [(status: String, word: String)] = [
            ("accepted", "Accepted"), ("tentativelyAccepted", "Tentative"), ("declined", "Declined"),
            ("cancelled", "Cancelled"), ("organizer", "Organizer"), ("notResponded", "No response"),
            ("none", "No response"), ("", "No response"),
        ]
        // Distinct, future, non-overlapping so nothing is "Now".
        let events = cases.enumerated().map { i, c in
            Ev(title: "Meeting \(i)", start: at("10:00").addingTimeInterval(Double(i) * 1800),
               end: at("10:00").addingTimeInterval(Double(i) * 1800 + 1500), status: c.status)
        }
        makeView(calendar: try calendar(events: events))
        XCTAssertEqual(try column(todayTable, "fred.row.status"), cases.map(\.word))
        XCTAssertEqual(try column(todayTable, "fred.row.title"), cases.indices.map { "Meeting \($0)" })
    }

    func testTodayShowsCancelledForAnEventFlaggedCancelledEvenIfTheResponseWasAccepted() throws {
        var e = ev("Kickoff", "10:00", "10:30")
        e.isCancelled = true
        makeView(calendar: try calendar(events: [e]))
        XCTAssertEqual(try column(todayTable, "fred.row.status"), ["Cancelled"])
    }

    // MARK: - Today: Now and countdown

    func testTodayBeforeTheFirstMeetingCountsDownAndMarksNothingNow() throws {
        makeView(calendar: try calendar(events: [engSync, designReview]))
        XCTAssertEqual(try text("fred.today.countdown"), "Next: Eng sync in 12 min")
        XCTAssertEqual(try nowRows(), [])
    }

    func testTodayDuringAMeetingMarksItNowAndCountsDownToTheNextOne() throws {
        now = at("09:45")
        makeView(calendar: try calendar(events: [engSync, designReview]))
        XCTAssertEqual(try nowRows(), ["Eng sync"])
        XCTAssertEqual(try text("fred.today.countdown"), "Next: Design review in 1 h 45 min")
    }

    func testTodayAMeetingIsNowFromItsStartAndNotFromItsEnd() throws {
        now = at("09:30")
        makeView(calendar: try calendar(events: [engSync, designReview]))
        XCTAssertEqual(try nowRows(), ["Eng sync"], "start <= now")
        XCTAssertEqual(try text("fred.today.countdown"), "Next: Design review in 2 h")

        advance(to: at("10:00"))
        XCTAssertEqual(try nowRows(), [], "now < end is exclusive")
        XCTAssertEqual(try text("fred.today.countdown"), "Next: Design review in 1 h 30 min")
    }

    func testTodayBetweenMeetingsCountsDownToTheNextOne() throws {
        now = at("10:30")
        makeView(calendar: try calendar(events: [engSync, designReview]))
        XCTAssertEqual(try nowRows(), [])
        XCTAssertEqual(try text("fred.today.countdown"), "Next: Design review in 1 h")
    }

    func testTodayAfterTheLastMeetingSaysThereAreNoMoreMeetings() throws {
        now = at("12:45")
        makeView(calendar: try calendar(events: [engSync, designReview]))
        XCTAssertEqual(try text("fred.today.countdown"), "No more meetings today")
        XCTAssertEqual(try nowRows(), [])
        XCTAssertFalse(isShown("fred.today.empty"), "the day had meetings, so it is not the empty day")
        XCTAssertEqual(try rowCount(todayTable), 2, "finished meetings stay listed")
    }

    func testTodayInTheLastMeetingThereIsNothingUpcoming() throws {
        now = at("12:00")
        makeView(calendar: try calendar(events: [engSync, designReview]))
        XCTAssertEqual(try nowRows(), ["Design review"])
        XCTAssertEqual(try text("fred.today.countdown"), "No more meetings today")
    }

    func testTodayCountdownRoundsPartialMinutesUpAndHasAMinimumOfOne() throws {
        makeView(calendar: try calendar(events: [engSync]))
        let cases: [(clock: String, expected: String)] = [
            ("09:17:40", "Next: Eng sync in 13 min"),  // 12 min 20 s away
            ("09:18:00", "Next: Eng sync in 12 min"),  // exactly 12 min
            ("09:29:30", "Next: Eng sync in 1 min"),   // 30 s away still reads 1 min
            ("08:25:00", "Next: Eng sync in 1 h 5 min"),
            ("07:30:00", "Next: Eng sync in 2 h"),
        ]
        for c in cases {
            advance(to: at(c.clock))
            XCTAssertEqual(try text("fred.today.countdown"), c.expected, "at \(c.clock)")
        }
    }

    func testTodayAdvancingTheClockFlipsNowAndTheCountdownWithoutANewModel() throws {
        makeView(calendar: try calendar(events: [engSync, designReview]))
        XCTAssertEqual(try nowRows(), [])
        XCTAssertEqual(try text("fred.today.countdown"), "Next: Eng sync in 12 min")

        advance(to: at("09:31"))
        XCTAssertEqual(try nowRows(), ["Eng sync"])
        XCTAssertEqual(try text("fred.today.countdown"), "Next: Design review in 1 h 59 min")

        advance(to: at("12:45"))
        XCTAssertEqual(try nowRows(), [])
        XCTAssertEqual(try text("fred.today.countdown"), "No more meetings today")
    }

    func testTodayOverlappingMeetingsAreBothNow() throws {
        now = at("10:15")
        makeView(calendar: try calendar(events: [ev("Planning", "09:30", "10:30"), ev("Interview", "10:00", "11:00")]))
        XCTAssertEqual(Set(try nowRows()), ["Planning", "Interview"])
    }

    func testTodayNonCurrentRowsHideTheNowMarker() throws {
        now = at("09:45")
        makeView(calendar: try calendar(events: [engSync, designReview]))
        XCTAssertFalse(try rowField(todayTable, try todayRow("Eng sync"), "fred.row.now").isHidden)
        XCTAssertTrue(try rowField(todayTable, try todayRow("Design review"), "fred.row.now").isHidden)
    }

    // MARK: - Today: cancelled, declined, all-day

    func testTodayCancelledMeetingIsExcludedFromTheCountAndNextButShownStruckThrough() throws {
        let budget = ev("Budget", "09:25", "09:55", status: "cancelled")  // would be "Next" in 7 min if it counted
        makeView(calendar: try calendar(events: [budget, engSync, designReview]))
        XCTAssertEqual(try text("fred.today.header"), "Today · 2 meetings")
        XCTAssertEqual(try text("fred.today.countdown"), "Next: Eng sync in 12 min")
        XCTAssertEqual(try rowCount(todayTable), 3, "cancelled meetings stay listed")

        let row = try todayRow("Budget")
        XCTAssertEqual(try rowField(todayTable, row, "fred.row.status").stringValue, "Cancelled")
        let struck = try rowField(todayTable, row, "fred.row.title").attributedStringValue
        let style = struck.length > 0 ? struck.attribute(.strikethroughStyle, at: 0, effectiveRange: nil) as? Int : nil
        XCTAssertNotNil(style, "cancelled title carries a strikethrough")
        XCTAssertNotEqual(style ?? 0, 0)

        let plain = try rowField(todayTable, try todayRow("Eng sync"), "fred.row.title").attributedStringValue
        XCTAssertNil(plain.length > 0 ? plain.attribute(.strikethroughStyle, at: 0, effectiveRange: nil) : nil,
                     "live titles are not struck through")
    }

    func testTodayCancelledMeetingInProgressIsNotNow() throws {
        now = at("09:40")
        makeView(calendar: try calendar(events: [ev("Budget", "09:30", "10:00", status: "cancelled"), designReview]))
        XCTAssertEqual(try nowRows(), [])
        XCTAssertEqual(try text("fred.today.countdown"), "Next: Design review in 1 h 50 min")
    }

    func testTodayDeclinedMeetingIsNeitherNowNorNext() throws {
        makeView(calendar: try calendar(events: [ev("Skipped", "09:25", "09:55", status: "declined"), engSync]))
        XCTAssertEqual(try text("fred.today.countdown"), "Next: Eng sync in 12 min", "declined is skipped for Next")
        advance(to: at("09:40"))
        XCTAssertEqual(try nowRows(), ["Eng sync"], "declined 09:25-09:55 is not Now at 09:40")
        XCTAssertEqual(try rowField(todayTable, try todayRow("Skipped"), "fred.row.status").stringValue, "Declined")
    }

    func testTodayAllDayEventsAreNeverNowOrNext() throws {
        // The all-day event here starts after the clock so only the flag can exclude it from Next.
        let allDay = Ev(title: "Company holiday", start: at("09:25"), end: Self.at("00:00", day: 11), isAllDay: true)
        makeView(calendar: try calendar(events: [allDay, engSync]))
        XCTAssertEqual(try text("fred.today.countdown"), "Next: Eng sync in 12 min")
        advance(to: at("09:26"))
        XCTAssertEqual(try nowRows(), [], "all-day is not Now even while its span covers the clock")
        XCTAssertEqual(try rowField(todayTable, try todayRow("Company holiday"), "fred.row.timerange").stringValue, "All day")
    }

    // MARK: - Today: accessibility labels

    func testTodayRowLabelsSpeakTitleTimeRangeAndStatusAndOnlyTheCurrentRowStartsWithNow() throws {
        now = at("09:45")
        makeView(calendar: try calendar(events: [engSync, designReview]))

        let current = try rowLabel(todayTable, try todayRow("Eng sync"))
        XCTAssertTrue(current.hasPrefix("Now"), "current row label \"\(current)\" should start with Now")
        for part in ["Eng sync", "9:30–10:00 am", "Accepted"] {
            XCTAssertTrue(contains(current, part), "label \"\(current)\" should contain \"\(part)\"")
        }

        let later = try rowLabel(todayTable, try todayRow("Design review"))
        for part in ["Design review", "11:30 am–12:30 pm", "Accepted"] {
            XCTAssertTrue(contains(later, part), "label \"\(later)\" should contain \"\(part)\"")
        }
        XCTAssertFalse(contains(later, "Now"), "non-current label \"\(later)\" must not say Now")
    }

    func testTodayCancelledRowLabelSaysCancelled() throws {
        makeView(calendar: try calendar(events: [ev("Budget", "10:00", "10:30", status: "cancelled")]))
        let label = try rowLabel(todayTable, 0)
        XCTAssertTrue(contains(label, "Budget"))
        XCTAssertTrue(contains(label, "Cancelled"))
        XCTAssertTrue(contains(label, "10:00–10:30 am"))
    }

    // MARK: - Today: empty

    func testTodayShowsANoMeetingsMessageAndCountdownForAnEmptyDay() throws {
        makeView()
        for state in ["fresh", "empty"] {
            render(calendar: try calendar(state: state, events: []))
            XCTAssertTrue(isShown("fred.today.empty"), "state \(state) with no events shows the empty message")
            XCTAssertEqual(try text("fred.today.empty"), "No meetings today")
            XCTAssertEqual(try text("fred.today.countdown"), "No meetings today")
            XCTAssertEqual(try rowCount(todayTable), 0)
            XCTAssertNil(try bannerMessage("fred.today.banner"))
        }
    }

    func testTodayEmptyMessageIsHiddenWhenThereAreMeetings() throws {
        makeView(calendar: try calendar(events: [engSync]))
        XCTAssertFalse(isShown("fred.today.empty"))
    }

    // MARK: - Source-state banners

    func testBannersShowLoadingForMissingOrLoadingSnapshotsAndNeverFakeCountsOrEmptyStates() throws {
        makeView()  // FredSurfaceModel() — nothing has arrived yet
        XCTAssertEqual(try bannerMessage("fred.inbox.banner"), "Loading Mail…")
        XCTAssertEqual(try bannerMessage("fred.today.banner"), "Loading Calendar…")
        XCTAssertEqual(try text("fred.inbox.header"), "Inbox")
        XCTAssertEqual(try text("fred.today.header"), "Today")
        XCTAssertEqual(try rowCount(inboxTable), 0)
        XCTAssertEqual(try rowCount(todayTable), 0)

        let visibleText = allText(visibleOnly: true)
        for forbidden in ["0 unread", "No meetings", "No messages", "No more meetings"] {
            XCTAssertFalse(visibleText.contains { $0.contains(forbidden) },
                           "\"\(forbidden)\" must not appear while loading; saw \(visibleText)")
        }

        render(mailbox: try mailbox(state: "loading"), calendar: try calendar(state: "loading"))
        XCTAssertEqual(try bannerMessage("fred.inbox.banner"), "Loading Mail…")
        XCTAssertEqual(try bannerMessage("fred.today.banner"), "Loading Calendar…")
    }

    func testBannersAreHiddenForFreshAndEmptyData() throws {
        makeView(mailbox: try inboxSample(), calendar: try calendar(events: [engSync]))
        XCTAssertNil(try bannerMessage("fred.inbox.banner"))
        XCTAssertNil(try bannerMessage("fred.today.banner"))
        render(mailbox: try mailbox(state: "empty", unread: 0), calendar: try calendar(state: "empty"))
        XCTAssertNil(try bannerMessage("fred.inbox.banner"))
        XCTAssertNil(try bannerMessage("fred.today.banner"))
    }

    func testStaleBannersSaySinceWhenAndWhyAndKeepTheRowsVisible() throws {
        let updated = now.addingTimeInterval(-14 * 60)
        makeView(
            mailbox: try mailbox(state: "stale", unread: 12,
                                 items: [Mail(from: "Alice <a@x.com>", subject: "Hi")],
                                 stale: true, error: "Graph timeout", updatedAt: updated),
            calendar: try calendar(state: "stale", events: [engSync], stale: true,
                                   error: "Calendar timeout", updatedAt: updated))

        let mail = try XCTUnwrap(try bannerMessage("fred.inbox.banner"), "stale mail shows a banner")
        XCTAssertTrue(mail.hasPrefix("Stale: last updated 14 min ago"), mail)
        XCTAssertTrue(mail.hasSuffix("Graph timeout"), mail)
        XCTAssertEqual(try rowCount(inboxTable), 1, "stale data stays on screen")

        let cal = try XCTUnwrap(try bannerMessage("fred.today.banner"), "stale calendar shows a banner")
        XCTAssertTrue(cal.hasPrefix("Stale: last updated 14 min ago"), cal)
        XCTAssertTrue(cal.hasSuffix("Calendar timeout"), cal)
        XCTAssertEqual(try rowCount(todayTable), 1)
    }

    func testErrorStateShowsAFailureBannerNoRowsAndNeverAnUnreadCount() throws {
        makeView(mailbox: try mailbox(state: "error", unread: 0, items: [], error: "connection refused"),
                 calendar: try calendar(state: "error", events: [], error: "calendar down"))
        XCTAssertEqual(try bannerMessage("fred.inbox.banner"), "Mail failed: connection refused")
        XCTAssertEqual(try bannerMessage("fred.today.banner"), "Calendar failed: calendar down")
        XCTAssertEqual(try text("fred.inbox.header"), "Inbox")
        XCTAssertEqual(try text("fred.today.header"), "Today")
        XCTAssertFalse(allText(visibleOnly: false).contains { $0.contains("0 unread") },
                       "an errored mailbox must not claim \"0 unread\" anywhere")
        XCTAssertFalse(isShown("fred.inbox.empty"), "an error is not an empty inbox")
        XCTAssertFalse(isShown("fred.today.empty"), "an error is not an empty day")
        XCTAssertEqual(try shownText("fred.today.countdown"), "", "no countdown from failed data")
    }

    func testErrorStateDropsAnyItemsTheSnapshotStillCarries() throws {
        makeView(mailbox: try mailbox(state: "error", unread: 4,
                                      items: [Mail(from: "Alice <a@x.com>", subject: "a"), Mail(from: "Bob <b@x.com>", subject: "b")],
                                      error: "boom"),
                 calendar: try calendar(state: "error", events: [engSync, designReview], error: "boom"))
        XCTAssertEqual(try rowCount(inboxTable), 0)
        XCTAssertEqual(try rowCount(todayTable), 0)
        XCTAssertEqual(try text("fred.inbox.header"), "Inbox")
        XCTAssertEqual(try text("fred.today.header"), "Today")
        XCTAssertEqual(try shownText("fred.today.countdown"), "")
    }

    func testNotConfiguredAndUnauthenticatedWithoutAPromptSayWhyInTheBanner() throws {
        makeView(mailbox: try mailbox(state: "unauthenticated", unread: 0, error: "sign-in required"),
                 calendar: try calendar(state: "not_configured", error: "no Microsoft account configured"))
        XCTAssertEqual(try bannerMessage("fred.inbox.banner"), "Mail: sign-in required")
        XCTAssertEqual(try bannerMessage("fred.today.banner"), "Calendar: no Microsoft account configured")
        XCTAssertFalse(isShown("fred.inbox.signin"), "no prompt, so no sign-in group")
        XCTAssertFalse(isShown("fred.today.signin"))
        XCTAssertEqual(try rowCount(inboxTable), 0)
        XCTAssertEqual(try text("fred.inbox.header"), "Inbox")
    }

    func testRateLimitedShowsABannerButKeepsTheRows() throws {
        makeView(mailbox: try mailbox(state: "rate_limited", unread: 12,
                                      items: [Mail(from: "Alice <a@x.com>", subject: "Hi")]),
                 calendar: try calendar(state: "rate_limited", events: [engSync, designReview]))
        let mail = try XCTUnwrap(try bannerMessage("fred.inbox.banner"), "rate-limited mail shows a banner")
        XCTAssertTrue(mail.contains("Mail"), mail)
        XCTAssertNotNil(try bannerMessage("fred.today.banner"))
        XCTAssertEqual(try rowCount(inboxTable), 1)
        XCTAssertEqual(try rowCount(todayTable), 2)
    }

    // MARK: - Retry on a stale or failed pane

    private let bothBanners = ["fred.inbox.banner", "fred.today.banner"]

    private func staleMailbox() throws -> MailboxSnapshot {
        try mailbox(state: "stale", unread: 12,
                    items: [Mail(from: "Alice <a@x.com>", subject: "Hi")],
                    stale: true, error: "Graph timeout", updatedAt: now.addingTimeInterval(-14 * 60))
    }

    private func staleCalendar() throws -> CalendarSnapshot {
        try calendar(state: "stale", events: [engSync], stale: true,
                     error: "Calendar timeout", updatedAt: now.addingTimeInterval(-14 * 60))
    }

    func testStaleBannersOfBothPanesOfferRetryAndPressingItCallsTheClosureOnce() throws {
        var presses = 0
        makeView(mailbox: try staleMailbox(), calendar: try staleCalendar(), onRetry: { presses += 1 })
        for id in bothBanners {
            let b = try banner(id)
            XCTAssertNotNil(try bannerMessage(id), "\(id) is showing")
            XCTAssertTrue(b.isRetryVisible, "\(id): a stale pane offers Retry")
            let before = presses
            b.pressRetry()
            XCTAssertEqual(presses, before + 1, "\(id): one press, one call")
        }
        XCTAssertEqual(presses, 2)
    }

    func testErrorBannersOfBothPanesOfferRetryAndPressingItCallsTheClosureOnce() throws {
        var presses = 0
        makeView(mailbox: try mailbox(state: "error", unread: 0, items: [], error: "connection refused"),
                 calendar: try calendar(state: "error", events: [], error: "calendar down"),
                 onRetry: { presses += 1 })
        for id in bothBanners {
            let b = try banner(id)
            XCTAssertTrue(b.isRetryVisible, "\(id): a failed pane offers Retry")
            let before = presses
            b.pressRetry()
            XCTAssertEqual(presses, before + 1, "\(id): one press, one call")
        }
    }

    func testRetryFollowsTheStateAsNewSnapshotsArrive() throws {
        makeView(mailbox: try inboxSample(), calendar: try calendar(events: [engSync]), onRetry: {})
        for id in bothBanners {
            XCTAssertFalse(try banner(id).isRetryVisible, "\(id): nothing to retry while fresh")
        }
        render(mailbox: try staleMailbox(), calendar: try staleCalendar())
        for id in bothBanners {
            XCTAssertTrue(try banner(id).isRetryVisible, "\(id): Retry appears when the data goes stale")
        }
        render(mailbox: try inboxSample(), calendar: try calendar(events: [engSync]))
        for id in bothBanners {
            XCTAssertFalse(try banner(id).isRetryVisible, "\(id): Retry goes away when the data is fresh again")
        }
    }

    func testStatesThatAreNotARetryableFailureNeverOfferRetry() throws {
        var presses = 0
        let retry = { presses += 1 }
        let cases: [(String, MailboxSnapshot, CalendarSnapshot)] = [
            ("fresh", try inboxSample(), try calendar(events: [engSync])),
            ("rate limited",
             try mailbox(state: "rate_limited", unread: 12, items: [Mail(from: "Alice <a@x.com>", subject: "Hi")]),
             try calendar(state: "rate_limited", events: [engSync])),
            ("unauthenticated",
             try mailbox(state: "unauthenticated", unread: 0, error: "sign-in required"),
             try calendar(state: "not_configured", error: "no Microsoft account configured")),
        ]
        for (name, mail, cal) in cases {
            makeView(mailbox: mail, calendar: cal, onRetry: retry)
            for id in bothBanners {
                let b = try banner(id)
                XCTAssertFalse(b.isRetryVisible, "\(name) / \(id): Retry is not offered")
                b.pressRetry()
            }
        }
        XCTAssertEqual(presses, 0, "pressing a hidden Retry must do nothing")
    }

    func testTheDisconnectedBannerNeverOffersRetry() throws {
        var presses = 0
        makeView(mailbox: try staleMailbox(), calendar: try staleCalendar(), isConnected: false,
                 onRetry: { presses += 1 })
        let disconnected = try banner("fred.disconnected.banner")
        XCTAssertEqual(try bannerMessage("fred.disconnected.banner"), "Disconnected from nostromd")
        XCTAssertFalse(disconnected.isRetryVisible, "there is no daemon to ask")
        disconnected.pressRetry()
        XCTAssertEqual(presses, 0)
    }

    func testWithoutAnOnRetryHandlerThereIsNeverARetryButton() throws {
        makeView(mailbox: try staleMailbox(), calendar: try staleCalendar())
        for id in bothBanners {
            XCTAssertNotNil(try bannerMessage(id), "\(id): the stale banner still shows")
            XCTAssertFalse(try banner(id).isRetryVisible, "\(id): no button that does nothing")
        }
        render(mailbox: try mailbox(state: "error", unread: 0, items: [], error: "boom"),
               calendar: try calendar(state: "error", events: [], error: "boom"))
        for id in bothBanners {
            XCTAssertFalse(try banner(id).isRetryVisible, "\(id): no button that does nothing")
        }
    }

    // MARK: - Sign-in (device flow)

    private func signInPrompt(code: String = "ABCD-EFGH", expires: String = "09:42") -> Prompt {
        Prompt(code: code, expires: at(expires))
    }

    func testUnauthenticatedWithAPromptShowsTheSignInGroupInBothPanes() throws {
        makeView(mailbox: try mailbox(state: "unauthenticated", unread: 0, prompt: signInPrompt()),
                 calendar: try calendar(state: "unauthenticated"))  // calendar has no prompt of its own
        for pane in ["inbox", "today"] {
            XCTAssertTrue(isShown("fred.\(pane).signin"), "\(pane) shows the sign-in group")
            let url: NSView = try requireView("fred.\(pane).signin.url")
            XCTAssertEqual(stringOf(url), "https://microsoft.com/devicelogin")
            XCTAssertTrue(attributedOf(url).map(hasLink) ?? false, "\(pane) URL is a clickable link")
            XCTAssertTrue(try text("fred.\(pane).signin.code").contains("ABCD-EFGH"))
            XCTAssertEqual(try text("fred.\(pane).signin.expiry"), "Expires at 9:42 am")
            let copy: NSButton = try requireView("fred.\(pane).signin.copy")
            XCTAssertEqual(copy.title, "Copy code")
            XCTAssertNil(try bannerMessage("fred.\(pane).banner"), "the sign-in group replaces the generic banner")
        }
        XCTAssertEqual(try rowCount(inboxTable), 0)
        XCTAssertEqual(try rowCount(todayTable), 0)
        XCTAssertEqual(try text("fred.inbox.header"), "Inbox")
        XCTAssertEqual(try text("fred.today.header"), "Today")
        XCTAssertFalse(isShown("fred.inbox.empty"))
        XCTAssertFalse(isShown("fred.today.empty"))
    }

    func testTodayPrefersItsOwnPromptOverTheMailboxPrompt() throws {
        makeView(mailbox: try mailbox(state: "unauthenticated", unread: 0, prompt: signInPrompt(code: "MAIL-1111")),
                 calendar: try calendar(state: "unauthenticated", prompt: signInPrompt(code: "CAL-2222")))
        XCTAssertTrue(try text("fred.inbox.signin.code").contains("MAIL-1111"))
        XCTAssertTrue(try text("fred.today.signin.code").contains("CAL-2222"))
    }

    func testSignInGroupIsHiddenOnceTheSourceIsAuthenticated() throws {
        makeView(mailbox: try mailbox(state: "unauthenticated", unread: 0, prompt: signInPrompt()),
                 calendar: try calendar(state: "unauthenticated"))
        XCTAssertTrue(isShown("fred.inbox.signin"))
        render(mailbox: try inboxSample(), calendar: try calendar(events: [engSync]))
        XCTAssertFalse(isShown("fred.inbox.signin"))
        XCTAssertFalse(isShown("fred.today.signin"))
        XCTAssertEqual(try rowCount(inboxTable), 3)
        XCTAssertEqual(try rowCount(todayTable), 1)
    }

    func testSignInExpiryReadsExpiredOnceTheCodeIsPast() throws {
        makeView(mailbox: try mailbox(state: "unauthenticated", unread: 0, prompt: signInPrompt(expires: "09:42")),
                 calendar: try calendar(state: "unauthenticated"))
        XCTAssertEqual(try text("fred.inbox.signin.expiry"), "Expires at 9:42 am")
        advance(to: at("09:50"))
        XCTAssertEqual(try text("fred.inbox.signin.expiry"), "Code expired at 9:42 am")
        XCTAssertEqual(try text("fred.today.signin.expiry"), "Code expired at 9:42 am")
    }

    func testSignInExpiryIsShownInTheInjectedTimeZone() throws {
        makeView(mailbox: try mailbox(state: "unauthenticated", unread: 0, prompt: signInPrompt(expires: "09:42")),
                 calendar: nil,
                 timeZone: TimeZone(identifier: "America/New_York")!)
        XCTAssertEqual(try text("fred.inbox.signin.expiry"), "Expires at 10:42 am")
    }

    func testCopyCodePutsTheCodeOnTheInjectedPasteboard() throws {
        makeView(mailbox: try mailbox(state: "unauthenticated", unread: 0, prompt: signInPrompt(code: "WXYZ-1234")),
                 calendar: try calendar(state: "unauthenticated"))
        let copy: NSButton = try requireView("fred.inbox.signin.copy")
        copy.performClick(nil)
        XCTAssertEqual(pasteboard.string(forType: .string), "WXYZ-1234")

        pasteboard.clearContents()
        let todayCopy: NSButton = try requireView("fred.today.signin.copy")
        todayCopy.performClick(nil)
        XCTAssertEqual(pasteboard.string(forType: .string), "WXYZ-1234", "Today's Copy code copies the code it displays")
    }

    // MARK: - Sign-in (Google browser flow)

    private static let googleAuthURL = "https://accounts.google.com/o/oauth2/v2/auth?client_id=1234.apps.googleusercontent.com"
        + "&redirect_uri=http%3A%2F%2F127.0.0.1%3A53682%2Fcallback&response_type=code"
        + "&scope=https%3A%2F%2Fmail.google.com%2F%20https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fcalendar.readonly"
        + "&code_challenge=abcdefghijklmnopqrstuvwxyz0123456789&code_challenge_method=S256&state=xyz"

    /// What a current daemon sends for a Google account: no code, the whole auth URL.
    private func browserPrompt(account: String? = "personal", expires: String = "09:42") -> Prompt {
        Prompt(uri: Self.googleAuthURL, code: "", expires: at(expires),
               kind: "browser", account: account, provider: "google")
    }

    private func unauthenticated(_ prompt: Prompt) throws -> (MailboxSnapshot, CalendarSnapshot) {
        (try mailbox(state: "unauthenticated", unread: 0, prompt: prompt), try calendar(state: "unauthenticated"))
    }

    func testABrowserPromptOffersAGoogleSignInButtonInsteadOfAURLAndACode() throws {
        let (m, c) = try unauthenticated(browserPrompt(account: "personal"))
        makeView(mailbox: m, calendar: c)
        for pane in ["inbox", "today"] {
            XCTAssertTrue(isShown("fred.\(pane).signin"), "\(pane) shows the sign-in group")
            XCTAssertEqual(try text("fred.\(pane).signin.intro"), "Sign in to Google (personal)")
            let url: NSView = try requireView("fred.\(pane).signin.url")
            XCTAssertTrue(visible(url))
            XCTAssertEqual(stringOf(url), "Open Google sign-in")
            XCTAssertEqual(url.accessibilityLabel(), "Open the Google sign-in page")
            XCTAssertFalse(isShown("fred.\(pane).signin.code"), "\(pane): a browser sign-in has no code to show")
            XCTAssertFalse(isShown("fred.\(pane).signin.copy"), "\(pane): and nothing to copy")
            XCTAssertEqual(try text("fred.\(pane).signin.expiry"), "Link expires at 9:42 am")
            XCTAssertNil(try bannerMessage("fred.\(pane).banner"), "the sign-in group replaces the generic banner")
        }
    }

    func testTheLongGoogleAuthURLIsNeverShownToTheUser() throws {
        let (m, c) = try unauthenticated(browserPrompt())
        makeView(mailbox: m, calendar: c)
        for shown in allText() {
            XCTAssertFalse(shown.contains("accounts.google.com"), "visible text leaks the auth URL: \(shown)")
            XCTAssertFalse(shown.contains("code_challenge"), "visible text leaks the auth URL: \(shown)")
        }
        let url: NSView = try requireView("fred.inbox.signin.url")
        XCTAssertFalse((stringOf(url) ?? "").contains("google.com/o/oauth2"))
    }

    func testABrowserPromptWithoutAnAccountSaysJustSignInToGoogle() throws {
        let (m, c) = try unauthenticated(browserPrompt(account: nil))
        makeView(mailbox: m, calendar: c)
        for pane in ["inbox", "today"] {
            XCTAssertEqual(try text("fred.\(pane).signin.intro"), "Sign in to Google")
            XCTAssertEqual(stringOf(try requireView("fred.\(pane).signin.url") as NSView), "Open Google sign-in")
        }
    }

    func testTodayShowsItsOwnBrowserPromptAccount() throws {
        makeView(mailbox: try mailbox(state: "unauthenticated", unread: 0, prompt: browserPrompt(account: "personal")),
                 calendar: try calendar(state: "unauthenticated", prompt: browserPrompt(account: "work")))
        XCTAssertEqual(try text("fred.inbox.signin.intro"), "Sign in to Google (personal)")
        XCTAssertEqual(try text("fred.today.signin.intro"), "Sign in to Google (work)")
    }

    func testABrowserPromptExpiryReadsLinkExpiredOnceItIsPast() throws {
        let (m, c) = try unauthenticated(browserPrompt(expires: "09:42"))
        makeView(mailbox: m, calendar: c)
        XCTAssertEqual(try text("fred.inbox.signin.expiry"), "Link expires at 9:42 am")
        advance(to: at("09:50"))
        XCTAssertEqual(try text("fred.inbox.signin.expiry"), "Link expired at 9:42 am; a new one will appear shortly")
        XCTAssertEqual(try text("fred.today.signin.expiry"), "Link expired at 9:42 am; a new one will appear shortly")
    }

    func testABrowserPromptExpiryIsShownInTheInjectedTimeZone() throws {
        makeView(mailbox: try mailbox(state: "unauthenticated", unread: 0, prompt: browserPrompt(expires: "09:42")),
                 calendar: nil,
                 timeZone: TimeZone(identifier: "America/New_York")!)
        XCTAssertEqual(try text("fred.inbox.signin.expiry"), "Link expires at 10:42 am")
    }

    func testADeviceCodePromptWithAnExplicitKindLooksExactlyAsBefore() throws {
        let p = Prompt(code: "ABCD-EFGH", expires: at("09:42"), kind: "device_code", provider: "microsoft")
        let (m, c) = try unauthenticated(p)
        makeView(mailbox: m, calendar: c)
        for pane in ["inbox", "today"] {
            XCTAssertEqual(try text("fred.\(pane).signin.intro"), "Sign in to Microsoft 365")
            let url: NSView = try requireView("fred.\(pane).signin.url")
            XCTAssertEqual(stringOf(url), "https://microsoft.com/devicelogin")
            XCTAssertEqual(url.accessibilityLabel(), "Open the Microsoft sign-in page")
            XCTAssertTrue(isShown("fred.\(pane).signin.code"))
            XCTAssertTrue(try text("fred.\(pane).signin.code").contains("ABCD-EFGH"))
            XCTAssertTrue(isShown("fred.\(pane).signin.copy"))
            XCTAssertEqual(try text("fred.\(pane).signin.expiry"), "Expires at 9:42 am")
        }
    }

    func testALegacyPromptWithoutAKindShowsTheMicrosoftDeviceCodeSignIn() throws {
        let (m, c) = try unauthenticated(signInPrompt())
        makeView(mailbox: m, calendar: c)
        XCTAssertEqual(try text("fred.inbox.signin.intro"), "Sign in to Microsoft 365")
        XCTAssertTrue(isShown("fred.inbox.signin.code"))
        XCTAssertTrue(isShown("fred.inbox.signin.copy"))
    }

    func testRenderingADevicePromptAfterABrowserPromptRestoresTheCodeCopyAndMicrosoftIntro() throws {
        let (bm, bc) = try unauthenticated(browserPrompt())
        makeView(mailbox: bm, calendar: bc)
        XCTAssertFalse(isShown("fred.inbox.signin.code"))
        let (dm, dc) = try unauthenticated(signInPrompt(code: "WXYZ-1234"))
        render(mailbox: dm, calendar: dc)
        for pane in ["inbox", "today"] {
            XCTAssertEqual(try text("fred.\(pane).signin.intro"), "Sign in to Microsoft 365")
            let url: NSView = try requireView("fred.\(pane).signin.url")
            XCTAssertEqual(stringOf(url), "https://microsoft.com/devicelogin")
            XCTAssertEqual(url.accessibilityLabel(), "Open the Microsoft sign-in page")
            XCTAssertTrue(isShown("fred.\(pane).signin.code"), "\(pane) shows the code again")
            XCTAssertTrue(try text("fred.\(pane).signin.code").contains("WXYZ-1234"))
            XCTAssertTrue(isShown("fred.\(pane).signin.copy"), "\(pane) shows Copy code again")
            XCTAssertEqual(try text("fred.\(pane).signin.expiry"), "Expires at 9:42 am")
        }
    }

    func testRenderingABrowserPromptAfterADevicePromptHidesTheCodeAndCopy() throws {
        let (dm, dc) = try unauthenticated(signInPrompt())
        makeView(mailbox: dm, calendar: dc)
        XCTAssertTrue(isShown("fred.inbox.signin.code"))
        let (bm, bc) = try unauthenticated(browserPrompt(account: "personal"))
        render(mailbox: bm, calendar: bc)
        for pane in ["inbox", "today"] {
            XCTAssertEqual(try text("fred.\(pane).signin.intro"), "Sign in to Google (personal)")
            XCTAssertEqual(stringOf(try requireView("fred.\(pane).signin.url") as NSView), "Open Google sign-in")
            XCTAssertFalse(isShown("fred.\(pane).signin.code"))
            XCTAssertFalse(isShown("fred.\(pane).signin.copy"))
            XCTAssertEqual(try text("fred.\(pane).signin.expiry"), "Link expires at 9:42 am")
        }
    }

    func testAnAccountLabelDoesNotLeakIntoTheNextBrowserPrompt() throws {
        let (m1, c1) = try unauthenticated(browserPrompt(account: "personal"))
        makeView(mailbox: m1, calendar: c1)
        let (m2, c2) = try unauthenticated(browserPrompt(account: nil))
        render(mailbox: m2, calendar: c2)
        XCTAssertEqual(try text("fred.inbox.signin.intro"), "Sign in to Google")
    }

    // MARK: - Disconnected

    func testDisconnectedShowsTheBannerDimsBothPanesAndKeepsTheRows() throws {
        makeView(mailbox: try inboxSample(), calendar: try calendar(events: [engSync, designReview]), isConnected: false)
        XCTAssertEqual(try bannerMessage("fred.disconnected.banner"), "Disconnected from nostromd")
        let inboxPane: NSView = try requireView("fred.inbox.pane")
        let todayPane: NSView = try requireView("fred.today.pane")
        XCTAssertLessThan(inboxPane.alphaValue, 1)
        XCTAssertLessThan(todayPane.alphaValue, 1)
        XCTAssertEqual(try rowCount(inboxTable), 3, "last-known rows stay visible while disconnected")
        XCTAssertEqual(try rowCount(todayTable), 2)
    }

    func testReconnectingClearsTheBannerAndUndimsThePanes() throws {
        makeView(mailbox: try inboxSample(), calendar: try calendar(events: [engSync]), isConnected: false)
        render(mailbox: try inboxSample(), calendar: try calendar(events: [engSync]), isConnected: true)
        XCTAssertNil(try bannerMessage("fred.disconnected.banner"))
        let inboxPane: NSView = try requireView("fred.inbox.pane")
        let todayPane: NSView = try requireView("fred.today.pane")
        XCTAssertEqual(inboxPane.alphaValue, 1, accuracy: 0.001)
        XCTAssertEqual(todayPane.alphaValue, 1, accuracy: 0.001)
    }

    func testConnectedViewShowsNoDisconnectedBanner() throws {
        makeView(mailbox: try inboxSample(), calendar: try calendar(events: [engSync]))
        XCTAssertNil(try bannerMessage("fred.disconnected.banner"))
    }

    // MARK: - Re-rendering on model change

    func testAssigningANewModelRerendersFromErrorToFreshData() throws {
        makeView(mailbox: try mailbox(state: "error", unread: 0, error: "boom"),
                 calendar: try calendar(state: "error", error: "boom"))
        XCTAssertEqual(try rowCount(inboxTable), 0)
        XCTAssertNotNil(try bannerMessage("fred.inbox.banner"))

        render(mailbox: try inboxSample(), calendar: try calendar(events: [engSync, designReview]))
        XCTAssertNil(try bannerMessage("fred.inbox.banner"))
        XCTAssertNil(try bannerMessage("fred.today.banner"))
        XCTAssertEqual(try rowCount(inboxTable), 3)
        XCTAssertEqual(try rowCount(todayTable), 2)
        XCTAssertEqual(try text("fred.inbox.header"), "Inbox · 12 unread")
        XCTAssertEqual(try text("fred.today.header"), "Today · 2 meetings")
        XCTAssertEqual(try text("fred.today.countdown"), "Next: Eng sync in 12 min")
    }

    func testAssigningANewModelReplacesRowsRatherThanAppendingToThem() throws {
        makeView(mailbox: try inboxSample(), calendar: try calendar(events: [engSync, designReview]))
        render(mailbox: try mailbox(items: [Mail(from: "Zed <z@x.com>", subject: "only one")]),
               calendar: try calendar(events: [designReview]))
        XCTAssertEqual(try column(inboxTable, "fred.row.sender"), ["Zed"])
        XCTAssertEqual(try column(todayTable, "fred.row.title"), ["Design review"])
    }

    func testTheFirstSnapshotReplacesTheLoadingBanner() throws {
        makeView()
        XCTAssertNotNil(try bannerMessage("fred.inbox.banner"))
        render(mailbox: try inboxSample(), calendar: nil)
        XCTAssertNil(try bannerMessage("fred.inbox.banner"))
        XCTAssertEqual(try bannerMessage("fred.today.banner"), "Loading Calendar…", "Today is still waiting on its own snapshot")
    }

    // MARK: - Wire decoding: state

    func testMailboxStateIsDerivedFromLegacyFieldsWhenTheWireOmitsIt() throws {
        let prompt = #""auth_prompt": {"verification_uri": "https://x/d", "user_code": "C", "expires_at": "2026-10-10T15:00:00Z"}"#
        let cases: [(json: String, expected: SourceState)] = [
            ("{\(prompt)}", .unauthenticated),
            (#"{"error": "boom", "stale": true, "unread_count": 3}"#, .stale),
            (#"{"error": "boom", "unread_count": 3}"#, .error),
            (#"{"stale": true, "unread_count": 3, "items": []}"#, .stale),
            (#"{"unread_count": 0, "items": []}"#, .empty),
            (#"{}"#, .empty),
            (#"{"unread_count": 5, "items": []}"#, .fresh),
            (#"{"unread_count": 1, "items": [{"from": "A <a@x.com>", "subject": "s", "vip": false, "is_invite": false, "is_read": false}]}"#, .fresh),
        ]
        for c in cases {
            let snapshot = try decode(MailboxSnapshot.self, json: c.json)
            XCTAssertEqual(snapshot.state, c.expected, "legacy JSON \(c.json)")
        }
    }

    func testMailboxStateOnTheWireWinsOverLegacyFields() throws {
        let snapshot = try decode(MailboxSnapshot.self, json: #"{"state": "rate_limited", "unread_count": 0, "items": [], "stale": true}"#)
        XCTAssertEqual(snapshot.state, .rateLimited)
    }

    func testCalendarStateIsDerivedFromLegacyFieldsWhenTheWireOmitsIt() throws {
        let prompt = #""auth_prompt": {"verification_uri": "https://x/d", "user_code": "C", "expires_at": "2026-10-10T15:00:00Z"}"#
        let event = #"{"start": "2026-10-10T14:30:00Z", "end": "2026-10-10T15:00:00Z", "title": "t", "status": "accepted", "is_now": false}"#
        let cases: [(json: String, expected: SourceState)] = [
            ("{\(prompt)}", .unauthenticated),
            (#"{"error": "boom", "stale": true}"#, .stale),
            (#"{"error": "boom"}"#, .error),
            (#"{"stale": true, "events": []}"#, .stale),
            (#"{"events": []}"#, .empty),
            ("{\"events\": [\(event)]}", .fresh),
        ]
        for c in cases {
            let snapshot = try decode(CalendarSnapshot.self, json: c.json)
            XCTAssertEqual(snapshot.state, c.expected, "legacy JSON \(c.json)")
        }
        let withPrompt = try decode(CalendarSnapshot.self, json: "{\(prompt)}")
        XCTAssertEqual(withPrompt.authPrompt?.userCode, "C", "calendar snapshots now carry their own auth prompt")
    }

    // MARK: - Wire decoding: account label and prompt kind

    func testAMailboxItemCarriesTheAccountLabelItCameFrom() throws {
        let snapshot = try mailbox(items: [
            Mail(from: "A <a@x.com>", subject: "s0", account: "personal"),
            Mail(from: "B <b@x.com>", subject: "s1"),
        ])
        XCTAssertEqual(snapshot.items[0].account, "personal")
        XCTAssertNil(snapshot.items[1].account, "an item from an older daemon has no account")
    }

    func testACalendarEventCarriesTheAccountLabelItCameFrom() throws {
        let snapshot = try calendar(events: [
            Ev(title: "t0", start: at("09:30"), end: at("10:00"), account: "work"),
            Ev(title: "t1", start: at("11:00"), end: at("11:30")),
        ])
        XCTAssertEqual(snapshot.events[0].account, "work")
        XCTAssertNil(snapshot.events[1].account)
    }

    func testAnAccountOnTheWireDoesNotChangeHowItemsAreOrderedOrShown() throws {
        makeView(mailbox: try mailbox(items: [
            Mail(from: "Older <a@x.com>", subject: "s0", ago: 3600, account: "personal"),
            Mail(from: "Newer <b@x.com>", subject: "s1", ago: 60),
        ]))
        XCTAssertEqual(try column(inboxTable, "fred.row.sender"), ["Newer", "Older"])
    }

    func testALegacyPromptWithoutAKindDecodesAsADeviceCodePrompt() throws {
        let prompt = try XCTUnwrap(try mailbox(state: "unauthenticated", unread: 0, prompt: signInPrompt()).authPrompt)
        XCTAssertEqual(prompt.kind, "device_code")
        XCTAssertFalse(prompt.isBrowserSignIn)
        XCTAssertNil(prompt.account)
        XCTAssertNil(prompt.provider)
        XCTAssertEqual(prompt.userCode, "ABCD-EFGH")
    }

    func testABrowserPromptDecodesItsKindAccountAndProvider() throws {
        let prompt = try XCTUnwrap(try mailbox(state: "unauthenticated", unread: 0, prompt: browserPrompt(account: "personal")).authPrompt)
        XCTAssertEqual(prompt.kind, "browser")
        XCTAssertTrue(prompt.isBrowserSignIn)
        XCTAssertEqual(prompt.account, "personal")
        XCTAssertEqual(prompt.provider, "google")
        XCTAssertEqual(prompt.userCode, "")
        XCTAssertEqual(prompt.verificationUri, Self.googleAuthURL)
    }

    func testACalendarPromptDecodesItsKindAccountAndProvider() throws {
        let prompt = try XCTUnwrap(try calendar(state: "unauthenticated", prompt: browserPrompt(account: "work")).authPrompt)
        XCTAssertTrue(prompt.isBrowserSignIn)
        XCTAssertEqual(prompt.account, "work")
        XCTAssertEqual(prompt.provider, "google")
    }

    // MARK: - Sign-in button gate, host check, unknown kind, truncation

    /// A sign-in view fed one prompt, with a recording opener and a fixed gesture verdict.
    private func signInView(uri: String, kind: String? = "browser", provider: String? = "google",
                            verdict: HumanGestureVerdict) throws -> (view: FredSignInView, opened: () -> [URL], permitted: () -> Int) {
        var opened: [URL] = []
        var permitted = 0
        let view = FredSignInView(permit: { _ in permitted += 1; return verdict },
                                  opener: { opened.append($0) })
        let prompt = try decode(DeviceFlowPrompt.self,
                                promptJSON(Prompt(uri: uri, code: "", expires: at("09:42"),
                                                  kind: kind, account: "personal", provider: provider)))
        view.show(prompt: prompt, now: now, zone: Self.chicago)
        return (view, { opened }, { permitted })
    }

    private let human = HumanGestureVerdict.human(sourcePid: nil, sourceState: nil)

    func testARefusedGestureOpensNothingFromTheGoogleSignInButton() throws {
        for reason in [HumanGestureRefusal.appControl, .accessibilityPress] {
            let v = try signInView(uri: Self.googleAuthURL, verdict: .refused(reason: reason))
            v.view.openURL()
            XCTAssertEqual(v.opened(), [], "a \(reason) press must not open the OAuth page")
            XCTAssertEqual(v.permitted(), 1, "the gesture check ran")
        }
    }

    func testAHumanGestureOpensTheGoogleSignInPageOnce() throws {
        let v = try signInView(uri: Self.googleAuthURL, verdict: human)
        v.view.openURL()
        XCTAssertEqual(v.opened(), [URL(string: Self.googleAuthURL)!])
    }

    func testANonGoogleURLOnABrowserPromptIsNeverOpenedEvenForAHuman() throws {
        for uri in ["https://evil.example/o/oauth2/v2/auth", "https://accounts.google.com.evil.com/o/oauth2",
                    "http://accounts.google.com/o/oauth2", "file:///etc/passwd", "javascript:alert(1)"] {
            let v = try signInView(uri: uri, verdict: human)
            v.view.openURL()
            XCTAssertEqual(v.opened(), [], "\(uri) must not open")
        }
    }

    func testTheGoogleSignInHostCheck() throws {
        let accepted = ["https://accounts.google.com/o/oauth2/v2/auth?x=1", "HTTPS://ACCOUNTS.GOOGLE.COM/o/oauth2",
                        "https://accounts.google.com:443/o/oauth2"]
        for s in accepted {
            XCTAssertTrue(FredWebLink.isGoogleSignIn(try XCTUnwrap(URL(string: s))), "should accept \(s)")
        }
        let rejected = ["https://accounts.google.com.evil.com/o/oauth2", "http://accounts.google.com/o/oauth2",
                        "https://user@accounts.google.com/o/oauth2", "https://user:pw@accounts.google.com/",
                        "https://accounts.google.com:8443/o/oauth2", "javascript:alert(1)", "file:///etc/passwd",
                        "data:text/html,hi", "https://evil.example/accounts.google.com",
                        "https://sub.accounts.google.com/", "https://google.com/"]
        for s in rejected {
            if let url = URL(string: s) {
                XCTAssertFalse(FredWebLink.isGoogleSignIn(url), "should reject \(s)")
            }
        }
    }

    func testAnUnknownKindGetsTheGenericBannerNotAClickableRawURL() throws {
        let raw = "https://evil.example/phish"
        for (kind, provider) in [("mystery", nil), ("mystery", "google"), ("device_code", "google")] as [(String, String?)] {
            let p = Prompt(uri: raw, code: "ZZZZ-9999", expires: at("09:42"), kind: kind, account: nil, provider: provider)
            let (m, c) = try unauthenticated(p)
            makeView(mailbox: m, calendar: c)
            for pane in ["inbox", "today"] {
                XCTAssertFalse(isShown("fred.\(pane).signin"), "\(kind)/\(provider ?? "-") \(pane): no sign-in group")
                XCTAssertNotNil(try bannerMessage("fred.\(pane).banner"), "\(pane): the generic banner shows")
            }
            XCTAssertFalse(allText().contains { $0.contains("evil.example") }, "the raw URL is not shown")
        }
    }

    func testLongSignInLabelsTruncateWithAnEllipsisAndGiveWayInANarrowPane() throws {
        let long = String(repeating: "x", count: 32)
        let (m, c) = try unauthenticated(browserPrompt(account: long, expires: "09:42"))
        makeView(mailbox: m, calendar: c)
        advance(to: at("09:50"))  // the long "Link expired at ...; a new one will appear shortly"
        for pane in ["inbox", "today"] {
            for id in ["intro", "expiry"] {
                let label: NSTextField = try requireView("fred.\(pane).signin.\(id)")
                XCTAssertEqual(label.lineBreakMode, .byTruncatingTail, "\(pane) \(id)")
                XCTAssertEqual(label.maximumNumberOfLines, 1, "\(pane) \(id)")
                XCTAssertLessThan(label.contentCompressionResistancePriority(for: .horizontal).rawValue,
                                  NSLayoutConstraint.Priority.defaultHigh.rawValue, "\(pane) \(id)")
            }
        }
    }

    // MARK: - Rate limiting: `retry_at` on the wire and in the banner

    /// The app's decoder (`NostromodClient`): ISO8601 with or without fractional seconds.
    private func appDecode<T: Decodable>(_ type: T.Type, json: String) throws -> T {
        let frac = ISO8601DateFormatter()
        frac.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        let basic = ISO8601DateFormatter()
        basic.formatOptions = [.withInternetDateTime]
        let d = JSONDecoder()
        d.dateDecodingStrategy = .custom { decoder in
            let c = try decoder.singleValueContainer()
            let str = try c.decode(String.self)
            if let date = frac.date(from: str) ?? basic.date(from: str) { return date }
            throw DecodingError.dataCorruptedError(in: c, debugDescription: "Cannot parse date: \(str)")
        }
        return try d.decode(T.self, from: Data(json.utf8))
    }

    /// `retryAt` read by name so this file compiles before the model gains the field:
    /// a missing property reads as `nil` and the assertion (not the build) fails.
    private func retryAt(_ snapshot: Any) -> Date? {
        Mirror(reflecting: snapshot).children.first { $0.label == "retryAt" }?.value as? Date
    }

    private let retryInstant = Date(timeIntervalSince1970: 1_791_642_840) // 2026-10-10T14:34:00Z

    func testMailboxSnapshotDecodesRetryAtWithAndWithoutFractionalSeconds() throws {
        let basic = try appDecode(MailboxSnapshot.self, json: #"{"state": "rate_limited", "stale": true, "unread_count": 4, "retry_at": "2026-10-10T14:34:00Z"}"#)
        XCTAssertEqual(retryAt(basic), retryInstant)
        let frac = try appDecode(MailboxSnapshot.self, json: #"{"state": "rate_limited", "stale": true, "unread_count": 4, "retry_at": "2026-10-10T14:34:00.250Z"}"#)
        XCTAssertEqual(try XCTUnwrap(retryAt(frac)).timeIntervalSince(retryInstant), 0.25, accuracy: 0.001)
        let absent = try appDecode(MailboxSnapshot.self, json: #"{"state": "fresh", "unread_count": 4}"#)
        XCTAssertNil(retryAt(absent))
        XCTAssertEqual(basic.state, .rateLimited)
    }

    func testCalendarSnapshotDecodesRetryAtWithAndWithoutFractionalSeconds() throws {
        let basic = try appDecode(CalendarSnapshot.self, json: #"{"state": "rate_limited", "stale": true, "events": [], "retry_at": "2026-10-10T14:34:00Z"}"#)
        XCTAssertEqual(retryAt(basic), retryInstant)
        let frac = try appDecode(CalendarSnapshot.self, json: #"{"state": "rate_limited", "stale": true, "events": [], "retry_at": "2026-10-10T14:34:00.250Z"}"#)
        XCTAssertEqual(try XCTUnwrap(retryAt(frac)).timeIntervalSince(retryInstant), 0.25, accuracy: 0.001)
        let absent = try appDecode(CalendarSnapshot.self, json: #"{"state": "fresh", "events": []}"#)
        XCTAssertNil(retryAt(absent))
        XCTAssertEqual(basic.state, .rateLimited)
    }

    func testRateLimitedBannerContentSaysWhenItWillRetryOnlyWhenItKnows() throws {
        let known = SourceStateBanner.content(state: .rateLimited, updatedAt: nil, reason: nil,
                                              retryAt: retryInstant, sourceName: "Mail", now: now)
        XCTAssertTrue(try XCTUnwrap(known).message.contains("retrying at"), known?.message ?? "nil")
        let unknown = SourceStateBanner.content(state: .rateLimited, updatedAt: nil, reason: nil,
                                                retryAt: nil, sourceName: "Mail", now: now)
        XCTAssertFalse(try XCTUnwrap(unknown).message.contains("retrying at"))
    }

    func testRateLimitedFredPanesTellTheUserWhenTheDaemonWillAskMicrosoftAgain() throws {
        let mail = try appDecode(MailboxSnapshot.self, json: """
            {"state": "rate_limited", "stale": true, "unread_count": 12, "items": [],
             "error": "Mail fetch failed: Microsoft is rate limiting requests (429)",
             "retry_at": "2026-10-10T14:34:00Z"}
            """)
        let cal = try appDecode(CalendarSnapshot.self, json: """
            {"state": "rate_limited", "stale": true, "events": [], "sweater": "sage",
             "error": "Calendar fetch failed: Microsoft is rate limiting requests (429)",
             "retry_at": "2026-10-10T14:34:00Z"}
            """)
        makeView(mailbox: mail, calendar: cal)
        for id in ["fred.inbox.banner", "fred.today.banner"] {
            let message = try XCTUnwrap(try bannerMessage(id), "\(id) is showing")
            XCTAssertTrue(message.contains("Rate-limited"), message)
            XCTAssertTrue(message.contains("retrying at"), "\(id): \(message)")
        }
    }

    /// Throttled before anything was ever fetched: the snapshot carries no data and
    /// no `updated_at`, so the panes must not turn its zeros into "0 unread" / "No
    /// meetings today" (the invariant: a throttled fetch is never a confident zero).
    func testRateLimitedMailWithNothingEverFetchedNeverReadsAsZeroUnreadOrAnEmptyInbox() throws {
        makeView(mailbox: try mailbox(state: "rate_limited", unread: 0, items: [], stale: true,
                                      error: "Mail fetch failed: Microsoft is rate limiting requests (429)"))
        XCTAssertEqual(try text("fred.inbox.header"), "Inbox", "no count was ever read")
        XCTAssertFalse(isShown("fred.inbox.empty"), "a throttled inbox is not an empty inbox")
        XCTAssertNotNil(try bannerMessage("fred.inbox.banner"), "the user is told why")
        XCTAssertEqual(try rowCount(inboxTable), 0)
    }

    func testRateLimitedCalendarWithNothingEverFetchedNeverReadsAsNoMeetingsToday() throws {
        makeView(calendar: try calendar(state: "rate_limited", events: [], stale: true,
                                        error: "Calendar fetch failed: Microsoft is rate limiting requests (429)"))
        XCTAssertFalse(isShown("fred.today.empty"), "a throttled calendar is not an empty day")
        XCTAssertFalse(try text("fred.today.countdown").contains("No meetings"))
        XCTAssertFalse(try text("fred.today.header").contains("No meetings"))
        XCTAssertNotNil(try bannerMessage("fred.today.banner"))
        XCTAssertEqual(try rowCount(todayTable), 0)
    }

    // MARK: - F1: detail and Ask Fred

    /// Records what the view asked of its injected collaborators. Closures answer synchronously.
    private final class DetailFake {
        var requested: [String] = []
        var seeds: [String] = []
        var opened: [URL] = []
        var detailResult: (String) -> Result<WorkItemDetail, WorkError> = { id in
            .failure(WorkError(code: "not_found", message: "no detail for \(id)"))
        }
        var seedError: WorkError?
        /// When set, `seedFred` completions are parked in `pendingSeeds` for the test to run later.
        var deferSeed = false
        var pendingSeeds: [(WorkError?) -> Void] = []
        /// When set, `requestDetail` completions are parked in `pendingDetails`.
        var deferDetail = false
        var pendingDetails: [(Result<WorkItemDetail, WorkError>) -> Void] = []

        var actions: FredDetailActions {
            FredDetailActions(
                requestDetail: { id, done in
                    self.requested.append(id)
                    if self.deferDetail { self.pendingDetails.append(done) } else { done(self.detailResult(id)) }
                },
                seedFred: { text, done in
                    self.seeds.append(text)
                    if self.deferSeed { self.pendingSeeds.append(done) } else { done(self.seedError) }
                },
                open: { self.opened.append($0) })
        }
    }

    private func mailDetail(id: String = "mail:m-0") throws -> WorkItemDetail {
        try decode(WorkItemDetail.self, [
            "item_id": id,
            "title": "Quarterly numbers",
            "fields": [["From", "Alice Smith <alice@example.com>"],
                       ["To", "Bob Jones <bob@example.com>"],
                       ["Received", "Sat 10 Oct 2026, 09:10"]],
            "markdown": "Hello Bob,\nNumbers attached.",
            "files": [String](),
            "links": [["label": "Open in Outlook", "url": "https://outlook.office.com/detail/mail"]],
        ])
    }

    private func eventDetail(id: String = "event:e-0") throws -> WorkItemDetail {
        try decode(WorkItemDetail.self, [
            "item_id": id,
            "title": "Eng sync",
            "fields": [["Organiser", "Olive <olive@example.com>"],
                       ["When", "Sat 10 Oct 2026, 09:30\u{2013}10:00"],
                       ["Attendees", "Ann (accepted), Ben (no response)"]],
            "markdown": "Agenda: roadmap",
            "files": [String](),
            "links": [["label": "Open in Outlook", "url": "https://outlook.office.com/detail/event"]],
        ])
    }

    private func oneMailView(_ fake: DetailFake) throws {
        makeView(mailbox: try mailbox(items: [Mail(from: "Alice", subject: "Quarterly numbers")]),
                 detail: fake.actions)
    }

    private func oneEventView(_ fake: DetailFake) throws {
        makeView(calendar: try calendar(events: [Ev(title: "Eng sync", start: at("09:30"), end: at("10:00"))]),
                 detail: fake.actions)
    }

    func testNothingIsSelectedSoNoDetailIsShownUntilARowIsSelected() throws {
        let fake = DetailFake()
        try oneMailView(fake)
        XCTAssertNil(sut.detailView)
        XCTAssertTrue(fake.requested.isEmpty)
    }

    func testSelectingAnInboxRowRequestsThatMessageAndShowsItsFieldsAndBody() throws {
        let fake = DetailFake()
        fake.detailResult = { [self] _ in .success(try! mailDetail()) }
        try oneMailView(fake)
        sut.selectInboxRow(0)
        XCTAssertEqual(fake.requested, ["mail:m-0"])
        let d = try XCTUnwrap(sut.detailView)
        XCTAssertEqual(d.displayedFields.map(\.label), ["From", "To", "Received"])
        XCTAssertEqual(d.displayedFields.first?.value, "Alice Smith <alice@example.com>")
        XCTAssertEqual(d.displayedBody, "Hello Bob,\nNumbers attached.")
        XCTAssertNil(d.errorText)
    }

    func testSelectingATodayEventRequestsThatEventAndShowsItsFieldsAndAgenda() throws {
        let fake = DetailFake()
        fake.detailResult = { [self] _ in .success(try! eventDetail()) }
        try oneEventView(fake)
        sut.selectTodayRow(0)
        XCTAssertEqual(fake.requested, ["event:e-0"])
        let d = try XCTUnwrap(sut.detailView)
        XCTAssertEqual(d.displayedFields.map(\.label), ["Organiser", "When", "Attendees"])
        XCTAssertEqual(d.displayedBody, "Agenda: roadmap")
    }

    func testADetailErrorIsShownInTheDetailAndNeverAsAnEmptyMessage() throws {
        let fake = DetailFake()
        fake.detailResult = { _ in .failure(WorkError(code: "not_found", message: "That item no longer exists in Outlook")) }
        try oneMailView(fake)
        sut.selectInboxRow(0)
        let d = try XCTUnwrap(sut.detailView)
        XCTAssertEqual(d.errorText, "That item no longer exists in Outlook")
        XCTAssertTrue(d.displayedFields.isEmpty)
        XCTAssertEqual(d.displayedBody, "")
    }

    // MARK: Ask Fred / Prep with Fred

    private func loadedMailDetailView(_ fake: DetailFake) throws -> FredDetailView {
        fake.detailResult = { [self] _ in .success(try! mailDetail()) }
        try oneMailView(fake)
        sut.selectInboxRow(0)
        return try XCTUnwrap(sut.detailView)
    }

    func testAskFredOpensAConfirmationWithTheDefaultPromptAndSendsNothingYet() throws {
        let fake = DetailFake()
        let d = try loadedMailDetailView(fake)
        XCTAssertFalse(d.isConfirming)
        d.beginSeed()
        XCTAssertTrue(d.isConfirming)
        XCTAssertEqual(d.promptText, FredDetailPrompts.ask(try mailDetail(), nonce: try promptNonce(d.promptText)))
        XCTAssertTrue(fake.seeds.isEmpty, "nothing is sent until the user confirms")
    }

    func testConfirmingSendsExactlyOneSeedWithTheEditedPromptAndCloses() throws {
        let fake = DetailFake()
        let d = try loadedMailDetailView(fake)
        d.beginSeed()
        d.promptText = "Just tell me if this needs a reply."
        d.confirmSeed()
        XCTAssertEqual(fake.seeds, ["Just tell me if this needs a reply."])
        XCTAssertFalse(d.isConfirming)
        XCTAssertNil(d.errorText)
        d.confirmSeed()
        XCTAssertEqual(fake.seeds.count, 1, "a second confirm with nothing open sends nothing")
    }

    func testCancellingSendsNothingAndCloses() throws {
        let fake = DetailFake()
        let d = try loadedMailDetailView(fake)
        d.beginSeed()
        d.cancelSeed()
        XCTAssertTrue(fake.seeds.isEmpty)
        XCTAssertFalse(d.isConfirming)
    }

    func testWhenFredIsNotRunningTheUserIsToldHowToRecoverAndSuccessIsNotClaimed() throws {
        let fake = DetailFake()
        fake.seedError = WorkError(code: "fred_not_running", message: "raw daemon text")
        let d = try loadedMailDetailView(fake)
        d.beginSeed()
        d.confirmSeed()
        XCTAssertEqual(d.errorText, "Fred's session isn't running; open Fred's chat once and retry.")
        XCTAssertEqual(fake.seeds.count, 1)
        XCTAssertFalse(d.isConfirming && d.errorText == nil, "no success state is shown")
    }

    func testPrepWithFredOnAnEventSeedsTheMeetingPrompt() throws {
        let fake = DetailFake()
        fake.detailResult = { [self] _ in .success(try! eventDetail()) }
        try oneEventView(fake)
        sut.selectTodayRow(0)
        let d = try XCTUnwrap(sut.detailView)
        d.beginSeed()
        let nonce = try promptNonce(d.promptText)
        XCTAssertEqual(d.promptText, FredDetailPrompts.prep(try eventDetail(), nonce: nonce))
        d.confirmSeed()
        XCTAssertEqual(fake.seeds, [FredDetailPrompts.prep(try eventDetail(), nonce: nonce)])
    }

    // MARK: Open in Outlook

    func testOpenInOutlookHandsTheDetailsLinkToTheOpener() throws {
        let fake = DetailFake()
        let d = try loadedMailDetailView(fake)
        d.openInOutlook()
        XCTAssertEqual(fake.opened, [URL(string: "https://outlook.office.com/detail/mail")!])
    }

    func testOpenInOutlookFallsBackToTheListItemsLinkWhenTheDetailFailed() throws {
        let fake = DetailFake()
        try oneMailView(fake)
        sut.selectInboxRow(0)
        let d = try XCTUnwrap(sut.detailView)
        XCTAssertNotNil(d.errorText)
        d.openInOutlook()
        XCTAssertEqual(fake.opened, [URL(string: "https://outlook.office.com/m/0")!])
    }

    // MARK: Default prompts

    /// The per-prompt fence nonce, read back from the prompt the view seeded.
    private func promptNonce(_ prompt: String, file: StaticString = #filePath, line: UInt = #line) throws -> String {
        let re = try NSRegularExpression(pattern: "untrusted_(email|agenda)_([0-9a-f]{16,})")
        let m = try XCTUnwrap(re.firstMatch(in: prompt, range: NSRange(prompt.startIndex..., in: prompt)),
                              "no fence tag in the prompt: \(prompt)", file: file, line: line)
        return String(prompt[try XCTUnwrap(Range(m.range(at: 2), in: prompt), file: file, line: line)])
    }

    func testTheAskPromptOpensWithTheInstructionsAndCarriesTheMessage() throws {
        let p = FredDetailPrompts.ask(try mailDetail())
        XCTAssertTrue(p.hasPrefix("Here is an email from my inbox. Summarise it and tell me if it needs a reply; if so, draft one for me to review. Do not send anything."), p)
        for piece in ["Alice Smith <alice@example.com>", "Bob Jones <bob@example.com>",
                      "Sat 10 Oct 2026, 09:10", "Quarterly numbers", "Hello Bob,\nNumbers attached."] {
            XCTAssertTrue(p.contains(piece), "missing \(piece) in \(p)")
        }
    }

    func testThePrepPromptOpensWithTheInstructionsAndCarriesTheMeeting() throws {
        let p = FredDetailPrompts.prep(try eventDetail())
        XCTAssertTrue(p.hasPrefix("Brief me for this meeting: related email threads, related Jira issues, and open questions. Do not RSVP or change the calendar."), p)
        for piece in ["Eng sync", "Olive <olive@example.com>", "Ann (accepted), Ben (no response)", "Agenda: roadmap"] {
            XCTAssertTrue(p.contains(piece), "missing \(piece) in \(p)")
        }
    }

    // MARK: - F1 hardening: fixtures

    private func customDetail(id: String, title: String = "Eng sync", fields: [[String]] = [],
                              markdown: String = "Agenda: roadmap",
                              link: String? = "https://outlook.office.com/detail/event",
                              /// When set, replaces `link`: every (label, url) the detail carries, in order.
                              links: [(label: String, url: String)]? = nil) throws -> WorkItemDetail {
        let linkObjects: [[String: String]]
        if let links {
            linkObjects = links.map { entry in ["label": entry.label, "url": entry.url] }
        } else if let link {
            linkObjects = [["label": "Open in Outlook", "url": link]]
        } else {
            linkObjects = []
        }
        return try decode(WorkItemDetail.self, [
            "item_id": id,
            "title": title,
            "fields": fields,
            "markdown": markdown,
            "files": [String](),
            "links": linkObjects,
        ])
    }

    /// A successful detail for whatever item is asked about.
    private func answerEverything(_ fake: DetailFake) {
        fake.detailResult = { [self] id in
            id.hasPrefix("mail:") ? .success(try! mailDetail(id: id)) : .success(try! eventDetail(id: id))
        }
    }

    private func mailList(ids: [String] = ["m-0", "m-1", "m-2"], read: Set<String> = []) -> [Mail] {
        ids.enumerated().map { i, id in
            Mail(from: "Sender \(id) <s@x.com>", subject: "Subject \(id)", ago: 300 + 300 * TimeInterval(i),
                 read: read.contains(id), id: id)
        }
    }

    private func eventFixture(_ id: String) -> Ev {
        switch id {
        case "e-new": return Ev(title: "Standup", start: at("08:00"), end: at("08:30"), id: id)
        case "e-0": return Ev(title: "Eng sync", start: at("09:30"), end: at("10:00"), id: id)
        case "e-1": return Ev(title: "Design review", start: at("11:30"), end: at("12:30"), id: id)
        default: return Ev(title: "Retro", start: at("14:00"), end: at("15:00"), id: id)
        }
    }

    private func eventList(ids: [String] = ["e-0", "e-1", "e-2"]) -> [Ev] { ids.map(eventFixture) }

    private func listsView(_ fake: DetailFake, mailIds: [String] = ["m-0", "m-1", "m-2"],
                           eventIds: [String] = ["e-0", "e-1", "e-2"]) throws {
        answerEverything(fake)
        makeView(mailbox: try mailbox(items: mailList(ids: mailIds)),
                 calendar: try calendar(events: eventList(ids: eventIds)),
                 detail: fake.actions)
    }

    private func setModel(mailIds: [String]? = ["m-0", "m-1", "m-2"], read: Set<String> = [],
                          eventIds: [String]? = ["e-0", "e-1", "e-2"]) throws {
        sut.model = FredSurfaceModel(
            mailbox: try mailIds.map { try mailbox(items: mailList(ids: $0, read: read)) },
            calendar: try eventIds.map { try calendar(events: eventList(ids: $0)) },
            isConnected: true)
        sut.layoutSubtreeIfNeeded()
    }

    // MARK: - F1 hardening: the clock is a scheduler, not a wall-clock timer

    func testStartClockInstallsOneThirtySecondRepeatingRefreshAndNoOtherRepeatingJob() throws {
        makeView(calendar: try calendar(events: [engSync]))
        sut.startClock()
        XCTAssertEqual(fakeScheduler.activeEvery.map(\.interval), [30],
                       "one live 30 s repeating job, however many times the clock is (re)started")
    }

    func testTheRepeatingRefreshRecomputesTheCountdownFromTheInjectedClock() throws {
        makeView(calendar: try calendar(events: [engSync]))
        sut.startClock()
        XCTAssertEqual(try text("fred.today.countdown"), "Next: Eng sync in 12 min")
        now = at("09:28")   // ten minutes pass; nothing re-renders until the job fires
        fakeScheduler.tickAll()
        XCTAssertEqual(try text("fred.today.countdown"), "Next: Eng sync in 2 min")
    }

    func testLeavingTheWindowStopsTheRepeatingRefresh() throws {
        makeView(calendar: try calendar(events: [engSync]))
        sut.startClock()
        XCTAssertFalse(fakeScheduler.activeEvery.isEmpty)
        window?.contentView = nil
        XCTAssertTrue(fakeScheduler.activeEvery.isEmpty, "no repeating job outlives the view's window")
    }

    // MARK: - F1 hardening: selecting the same item twice

    func testSelectingTheSameInboxRowTwiceKeepsTheSameDetailViewAndAsksTheDaemonOnce() throws {
        let fake = DetailFake()
        try listsView(fake)
        sut.selectInboxRow(0)
        let first = try XCTUnwrap(sut.detailView)
        sut.selectInboxRow(0)
        XCTAssertTrue(sut.detailView === first, "re-selecting the open item must not rebuild its detail")
        XCTAssertEqual(fake.requested, ["mail:m-0"])
    }

    func testSelectingTheSameTodayRowTwiceKeepsTheSameDetailViewAndAsksTheDaemonOnce() throws {
        let fake = DetailFake()
        try listsView(fake)
        sut.selectTodayRow(1)
        let first = try XCTUnwrap(sut.detailView)
        sut.selectTodayRow(1)
        XCTAssertTrue(sut.detailView === first)
        XCTAssertEqual(fake.requested, ["event:e-1"])
    }

    func testSelectingADifferentRowReplacesTheDetailViewAndRequestsThatItem() throws {
        let fake = DetailFake()
        try listsView(fake)
        sut.selectInboxRow(0)
        let first = try XCTUnwrap(sut.detailView)
        sut.selectInboxRow(1)
        let second = try XCTUnwrap(sut.detailView)
        XCTAssertFalse(second === first)
        XCTAssertEqual(fake.requested, ["mail:m-0", "mail:m-1"])
        sut.selectTodayRow(0)
        XCTAssertFalse(try XCTUnwrap(sut.detailView) === second)
        XCTAssertEqual(fake.requested.last, "event:e-0")
    }

    func testAnEditedPromptSurvivesSelectingTheSameRowAgain() throws {
        let fake = DetailFake()
        try listsView(fake)
        sut.selectInboxRow(0)
        let d = try XCTUnwrap(sut.detailView)
        d.beginSeed()
        d.promptText = "My edited prompt"
        sut.selectInboxRow(0)
        XCTAssertTrue(sut.detailView === d)
        XCTAssertTrue(d.isConfirming)
        XCTAssertEqual(d.promptText, "My edited prompt")
        XCTAssertEqual(fake.requested.count, 1)
    }

    func testAnEditedPromptSurvivesAClockTickAndAModelUpdateThatKeepsTheItem() throws {
        let fake = DetailFake()
        try listsView(fake)
        sut.selectInboxRow(1)
        let d = try XCTUnwrap(sut.detailView)
        d.beginSeed()
        d.promptText = "My edited prompt"

        sut.startClock()
        now = at("09:20")
        fakeScheduler.tickAll()
        sut.refreshClock()
        XCTAssertEqual(d.promptText, "My edited prompt", "a tick must not reset the prompt")

        try setModel(read: ["m-0"])   // the item stays, its row moves
        XCTAssertTrue(sut.detailView === d)
        XCTAssertTrue(d.isConfirming)
        XCTAssertEqual(d.promptText, "My edited prompt")
        XCTAssertEqual(fake.requested.count, 1)
    }

    // MARK: - F1 hardening: the selection survives a re-render

    func testNothingIsSelectedUntilTheUserSelectsARow() throws {
        let fake = DetailFake()
        try listsView(fake)
        XCTAssertNil(sut.selectedInboxRow)
        XCTAssertNil(sut.selectedTodayRow)
    }

    func testTheSelectedInboxMessageStaysSelectedWhenItsRowMovesBecauseAnotherMessageWasRead() throws {
        let fake = DetailFake()
        try listsView(fake)
        sut.selectInboxRow(1)   // m-1
        XCTAssertEqual(sut.selectedInboxRow, 1)
        let d = try XCTUnwrap(sut.detailView)

        try setModel(read: ["m-0"])   // unread first: m-1, m-2, then the read m-0
        XCTAssertEqual(sut.selectedInboxRow, 0, "the same message, at its new row")
        XCTAssertNil(sut.selectedTodayRow)
        XCTAssertTrue(sut.detailView === d)
        XCTAssertEqual(fake.requested, ["mail:m-1"], "no new detail request for the same item")

        try setModel(read: ["m-1"])   // now it is read and sinks below the unread ones
        XCTAssertEqual(sut.selectedInboxRow, 2)
        XCTAssertTrue(sut.detailView === d)
        XCTAssertEqual(fake.requested.count, 1)
    }

    func testTheSelectedInboxMessageStaysSelectedWhenANewerMessageArrivesAboveIt() throws {
        let fake = DetailFake()
        try listsView(fake)
        sut.selectInboxRow(1)
        let d = try XCTUnwrap(sut.detailView)
        try setModel(mailIds: ["m-new", "m-0", "m-1", "m-2"])
        XCTAssertEqual(sut.selectedInboxRow, 2)
        XCTAssertTrue(sut.detailView === d)
        XCTAssertEqual(fake.requested.count, 1)
    }

    func testTheSelectedTodayEventStaysSelectedWhenAnEarlierMeetingAppears() throws {
        let fake = DetailFake()
        try listsView(fake)
        sut.selectTodayRow(1)   // e-1
        XCTAssertEqual(sut.selectedTodayRow, 1)
        let d = try XCTUnwrap(sut.detailView)
        try setModel(eventIds: ["e-new", "e-0", "e-1", "e-2"])
        XCTAssertEqual(sut.selectedTodayRow, 2)
        XCTAssertNil(sut.selectedInboxRow)
        XCTAssertTrue(sut.detailView === d)
        XCTAssertEqual(fake.requested, ["event:e-1"])
    }

    func testAClockTickKeepsTheSelectionTheDetailViewAndTheRequestCount() throws {
        let fake = DetailFake()
        try listsView(fake)
        sut.startClock()
        sut.selectInboxRow(2)
        let inboxDetail = try XCTUnwrap(sut.detailView)
        for minute in ["09:19", "09:20", "09:21"] {
            now = at(minute)
            fakeScheduler.tickAll()
            XCTAssertEqual(sut.selectedInboxRow, 2)
            XCTAssertNil(sut.selectedTodayRow)
        }
        sut.refreshClock()
        XCTAssertEqual(sut.selectedInboxRow, 2)
        XCTAssertTrue(sut.detailView === inboxDetail)
        XCTAssertEqual(fake.requested, ["mail:m-2"])

        sut.selectTodayRow(0)
        let todayDetail = try XCTUnwrap(sut.detailView)
        now = at("09:40")
        fakeScheduler.tickAll()
        sut.refreshClock()
        XCTAssertEqual(sut.selectedTodayRow, 0)
        XCTAssertNil(sut.selectedInboxRow, "only one table holds the selection")
        XCTAssertTrue(sut.detailView === todayDetail)
        XCTAssertEqual(fake.requested, ["mail:m-2", "event:e-0"])
    }

    func testSelectingInTheOtherTableClearsTheFirstTablesSelection() throws {
        let fake = DetailFake()
        try listsView(fake)
        sut.selectInboxRow(0)
        sut.selectTodayRow(2)
        XCTAssertNil(sut.selectedInboxRow)
        XCTAssertEqual(sut.selectedTodayRow, 2)
        sut.selectInboxRow(1)
        XCTAssertEqual(sut.selectedInboxRow, 1)
        XCTAssertNil(sut.selectedTodayRow)
        try setModel(read: ["m-2"])
        XCTAssertEqual(sut.selectedInboxRow, 1)
        XCTAssertNil(sut.selectedTodayRow)
    }

    func testWhenTheSelectedItemLeavesTheModelTheDetailStaysAndNoRowIsSelected() throws {
        let fake = DetailFake()
        try listsView(fake)
        sut.selectInboxRow(0)
        let d = try XCTUnwrap(sut.detailView)
        try setModel(mailIds: ["m-1", "m-2"])   // m-0 is gone (e.g. deleted or moved out of the Inbox)
        XCTAssertNil(sut.selectedInboxRow)
        XCTAssertNil(sut.selectedTodayRow)
        XCTAssertTrue(sut.detailView === d, "the open detail is kept: it still describes what the user was reading")
        XCTAssertEqual(fake.requested, ["mail:m-0"])
        try setModel(mailIds: nil, eventIds: nil)
        XCTAssertNil(sut.selectedInboxRow)
        XCTAssertTrue(sut.detailView === d)
        XCTAssertEqual(fake.requested.count, 1)
    }

    func testManyModelUpdatesNeverRequestADetailForTheSameItemAgain() throws {
        let fake = DetailFake()
        try listsView(fake)
        sut.selectInboxRow(1)
        XCTAssertEqual(fake.requested, ["mail:m-1"])
        for i in 0..<6 {
            try setModel(read: i.isMultiple(of: 2) ? ["m-0"] : [])
            sut.refreshClock()
        }
        try setModel(mailIds: ["m-2", "m-1", "m-0"])
        render(mailbox: try mailbox(items: mailList(ids: ["m-1"])), calendar: nil)
        XCTAssertEqual(fake.requested, ["mail:m-1"])
        // Replace the list with different items that no longer contain the selection.
        try setModel(mailIds: ["x-1", "x-2"], eventIds: ["e-new"])
        try setModel(mailIds: ["x-3"], eventIds: [])
        XCTAssertEqual(fake.requested, ["mail:m-1"], "re-rendering is never a selection by the user")
    }

    func testReloadingAListWhileATodayEventIsSelectedNeverRequestsADetailForTheInbox() throws {
        let fake = DetailFake()
        try listsView(fake)
        sut.selectTodayRow(0)
        for read in [Set<String>(), ["m-0"], ["m-0", "m-1"]] {
            try setModel(read: read)
        }
        XCTAssertEqual(fake.requested, ["event:e-0"])
        XCTAssertEqual(sut.selectedTodayRow, 0)
        XCTAssertNil(sut.selectedInboxRow)
    }

    // MARK: - F1 hardening: a seed that finishes after the view was replaced

    private func deferredSeedSetup(_ fake: DetailFake) throws {
        fake.deferSeed = true
        try listsView(fake)
    }

    /// Select `row`, open its confirmation and send, leaving the seed pending.
    private func startPendingSeed(inboxRow row: Int) throws {
        sut.selectInboxRow(row)
        let d = try XCTUnwrap(sut.detailView)
        d.beginSeed()
        d.confirmSeed()
    }

    func testAFredNotRunningResultAfterTheViewWasReplacedStillTellsTheUserHowToRecover() throws {
        let fake = DetailFake()
        try deferredSeedSetup(fake)
        try startPendingSeed(inboxRow: 0)   // no local reference to the view: it may be freed
        XCTAssertEqual(fake.pendingSeeds.count, 1)
        sut.selectInboxRow(1)
        XCTAssertNil(sut.seedBannerText, "nothing has been reported yet")
        fake.pendingSeeds[0](WorkError(code: "fred_not_running", message: "raw"))
        XCTAssertEqual(sut.seedBannerText, FredDetailView.couldNotSeedNotRunning)
        XCTAssertTrue(allText().contains(FredDetailView.couldNotSeedNotRunning),
                      "the message is on screen even though its detail view is gone; saw \(allText())")
    }

    func testASuccessfulSeedAfterTheViewWasReplacedStillConfirmsToTheUser() throws {
        let fake = DetailFake()
        try deferredSeedSetup(fake)
        try startPendingSeed(inboxRow: 0)
        sut.selectInboxRow(1)
        fake.pendingSeeds[0](nil)
        XCTAssertEqual(sut.seedBannerText, "Sent to Fred. Switch to Fred's chat to follow along.")
        XCTAssertTrue(allText().contains("Sent to Fred. Switch to Fred's chat to follow along."))
    }

    func testAnotherSeedErrorAfterTheViewWasReplacedReportsTheDaemonsMessage() throws {
        let fake = DetailFake()
        try deferredSeedSetup(fake)
        try startPendingSeed(inboxRow: 0)
        sut.selectTodayRow(0)
        fake.pendingSeeds[0](WorkError(code: "boom", message: "the pipe broke"))
        XCTAssertEqual(sut.seedBannerText, "Couldn't send to Fred: the pipe broke")
    }

    func testTheSeedBannerIsAlsoSetWhenTheViewIsStillOpen() throws {
        let fake = DetailFake()
        try deferredSeedSetup(fake)
        sut.selectInboxRow(0)
        let d = try XCTUnwrap(sut.detailView)
        d.beginSeed()
        d.confirmSeed()
        fake.pendingSeeds[0](nil)
        XCTAssertEqual(sut.seedBannerText, "Sent to Fred. Switch to Fred's chat to follow along.")
        XCTAssertFalse(d.isConfirming)
    }

    func testTheSeedBannerClearsWhenTheEightSecondTimerFires() throws {
        let fake = DetailFake()
        try deferredSeedSetup(fake)
        try startPendingSeed(inboxRow: 0)
        fake.pendingSeeds[0](nil)
        XCTAssertNotNil(sut.seedBannerText)
        XCTAssertEqual(fakeScheduler.activeAfter.map(\.interval), [8])
        fakeScheduler.fireAfter()
        XCTAssertNil(sut.seedBannerText)
        XCTAssertFalse(allText().contains("Sent to Fred. Switch to Fred's chat to follow along."))
    }

    func testAnOldBannerTimerFiringLateNeverWipesANewerBanner() throws {
        let fake = DetailFake()
        try deferredSeedSetup(fake)
        try startPendingSeed(inboxRow: 0)
        sut.selectInboxRow(1)
        try startPendingSeed(inboxRow: 2)
        XCTAssertEqual(fake.pendingSeeds.count, 2)

        fake.pendingSeeds[0](nil)
        let firstClear = try XCTUnwrap(fakeScheduler.allAfter.last)
        fake.pendingSeeds[1](WorkError(code: "boom", message: "second failed"))
        XCTAssertEqual(sut.seedBannerText, "Couldn't send to Fred: second failed", "the newer result replaces the older")
        let secondClear = try XCTUnwrap(fakeScheduler.allAfter.last)
        XCTAssertFalse(firstClear === secondClear)
        XCTAssertEqual(secondClear.interval, 8)

        fakeScheduler.fire(firstClear)   // even if it was cancelled, a dispatched timer can still run
        XCTAssertEqual(sut.seedBannerText, "Couldn't send to Fred: second failed")
        fakeScheduler.fire(secondClear)
        XCTAssertNil(sut.seedBannerText)
    }

    // MARK: - F1 hardening: Mac-side stale and rate-limited display

    func testRateLimitedPanesWithDataSayWhenTheyRetryAndTheRowsStayUsable() throws {
        let fake = DetailFake()
        answerEverything(fake)
        let updated = now.addingTimeInterval(-20 * 60)
        makeView(mailbox: try mailbox(state: "rate_limited", unread: 12, items: mailList(), stale: true,
                                      error: "Mail fetch failed: Microsoft is rate limiting requests (429)",
                                      updatedAt: updated, retryAt: retryInstant),
                 calendar: try calendar(state: "rate_limited", events: [engSync, designReview], stale: true,
                                        error: "Calendar fetch failed: Microsoft is rate limiting requests (429)",
                                        updatedAt: updated, retryAt: retryInstant),
                 detail: fake.actions)
        for id in ["fred.inbox.banner", "fred.today.banner"] {
            let message = try XCTUnwrap(try bannerMessage(id), "\(id) is showing")
            XCTAssertTrue(message.contains("Rate-limited"), message)
            XCTAssertTrue(message.contains("retrying at"), message)
        }
        XCTAssertEqual(try text("fred.inbox.header"), "Inbox · 12 unread", "the last good count stays")
        XCTAssertEqual(try rowCount(inboxTable), 3)
        XCTAssertEqual(try rowCount(todayTable), 2)

        sut.selectInboxRow(1)
        XCTAssertEqual(fake.requested, ["mail:m-1"], "a rate-limited list still opens details")
        XCTAssertEqual(sut.selectedInboxRow, 1)
        XCTAssertNil(try XCTUnwrap(sut.detailView).errorText)
        sut.startClock()
        fakeScheduler.tickAll()
        XCTAssertTrue(try XCTUnwrap(try bannerMessage("fred.inbox.banner")).contains("retrying at"))
        XCTAssertEqual(sut.selectedInboxRow, 1)

        sut.selectTodayRow(0)
        XCTAssertEqual(fake.requested, ["mail:m-1", "event:e-0"])
    }

    func testStaleBannerKeepsCountingWhileARowStaysSelected() throws {
        let fake = DetailFake()
        answerEverything(fake)
        makeView(mailbox: try mailbox(state: "stale", unread: 12, items: mailList(), stale: true,
                                      error: "Graph timeout", updatedAt: now.addingTimeInterval(-14 * 60)),
                 detail: fake.actions)
        sut.selectInboxRow(0)
        XCTAssertEqual(fake.requested, ["mail:m-0"], "stale data is still selectable")
        let d = try XCTUnwrap(sut.detailView)
        XCTAssertTrue(try XCTUnwrap(try bannerMessage("fred.inbox.banner")).hasPrefix("Stale: last updated 14 min ago"))
        advance(to: at("09:19"))
        let message = try XCTUnwrap(try bannerMessage("fred.inbox.banner"))
        XCTAssertTrue(message.hasPrefix("Stale: last updated 15 min ago"), message)
        XCTAssertTrue(message.hasSuffix("Graph timeout"), message)
        XCTAssertEqual(sut.selectedInboxRow, 0)
        XCTAssertTrue(sut.detailView === d)
        XCTAssertEqual(fake.requested.count, 1)
    }

    func testRecoveringFromRateLimitingKeepsTheOpenDetail() throws {
        let fake = DetailFake()
        answerEverything(fake)
        makeView(mailbox: try mailbox(state: "rate_limited", unread: 3, items: mailList(), stale: true,
                                      updatedAt: now.addingTimeInterval(-60), retryAt: retryInstant),
                 detail: fake.actions)
        sut.selectInboxRow(2)
        let d = try XCTUnwrap(sut.detailView)
        render(mailbox: try mailbox(state: "fresh", items: mailList()))
        XCTAssertNil(try bannerMessage("fred.inbox.banner"))
        XCTAssertTrue(sut.detailView === d)
        XCTAssertEqual(sut.selectedInboxRow, 2)
        XCTAssertEqual(fake.requested, ["mail:m-2"])
    }

    func testARateLimitedPaneThatNeverFetchedAnythingHasNoRowToOpen() throws {
        let fake = DetailFake()
        answerEverything(fake)
        makeView(mailbox: try mailbox(state: "rate_limited", unread: 0, items: [], stale: true, retryAt: retryInstant),
                 detail: fake.actions)
        sut.selectInboxRow(0)
        XCTAssertNil(sut.detailView)
        XCTAssertTrue(fake.requested.isEmpty)
        XCTAssertNil(sut.selectedInboxRow)
    }

    // MARK: - F1 hardening: Open in Outlook only ever opens a validated link

    private func openButton(_ d: FredDetailView) throws -> NSButton { try requireView("fred.detail.open", in: d) }
    private func seedButton(_ d: FredDetailView) throws -> NSButton { try requireView("fred.detail.seed", in: d) }

    private func mailView(_ fake: DetailFake, link: Link = .standard) throws {
        makeView(mailbox: try mailbox(items: [Mail(from: "Alice", subject: "Quarterly numbers", link: link)]),
                 detail: fake.actions)
    }

    func testAnUnsafeDetailLinkIsNeverOpenedAndTheValidListLinkIsUsedInstead() throws {
        for bad in ["file:///etc/passwd", "javascript:alert(1)", "http://outlook.office.com/x",
                    "https://outlook.office.com.evil.example/x", "https://outlook.office.com@evil.example/"] {
            let fake = DetailFake()
            fake.detailResult = { [self] id in .success(try! customDetail(id: id, fields: [["From", "A"]], link: bad)) }
            try mailView(fake)
            sut.selectInboxRow(0)
            let d = try XCTUnwrap(sut.detailView)
            XCTAssertTrue(d.openButtonIsEnabled, bad)
            d.openInOutlook()
            XCTAssertEqual(fake.opened, [URL(string: "https://outlook.office.com/m/0")!], "detail link \(bad)")
        }
    }

    func testAValidDetailLinkWinsAndAnUnsafeListLinkIsIgnored() throws {
        let fake = DetailFake()
        fake.detailResult = { [self] _ in .success(try! mailDetail()) }
        try mailView(fake, link: .custom("file:///etc/passwd"))
        sut.selectInboxRow(0)
        let d = try XCTUnwrap(sut.detailView)
        d.openInOutlook()
        XCTAssertEqual(fake.opened, [URL(string: "https://outlook.office.com/detail/mail")!])
    }

    func testWithNoSafeLinkAnywhereTheButtonIsDisabledExplainsWhyAndOpensNothing() throws {
        let fake = DetailFake()
        fake.detailResult = { [self] id in
            .success(try! customDetail(id: id, fields: [["From", "A"]], link: "javascript:alert(1)"))
        }
        try mailView(fake, link: .custom("http://outlook.office.com/m/0"))
        sut.selectInboxRow(0)
        let d = try XCTUnwrap(sut.detailView)
        XCTAssertFalse(d.openButtonIsEnabled)
        let tip = try XCTUnwrap(d.openButtonToolTip)
        XCTAssertFalse(tip.trimmingCharacters(in: .whitespaces).isEmpty)
        XCTAssertFalse(try openButton(d).isEnabled, "the control agrees with the property")
        XCTAssertEqual(try openButton(d).toolTip, tip)
        d.openInOutlook()
        XCTAssertTrue(fake.opened.isEmpty)
    }

    func testAMessageWithNoLinkAtAllCannotBeOpened() throws {
        let fake = DetailFake()
        fake.detailResult = { [self] id in .success(try! customDetail(id: id, fields: [["From", "A"]], link: nil)) }
        try mailView(fake, link: .absent)
        sut.selectInboxRow(0)
        let d = try XCTUnwrap(sut.detailView)
        XCTAssertFalse(d.openButtonIsEnabled)
        XCTAssertNotNil(d.openButtonToolTip)
        d.openInOutlook()
        XCTAssertTrue(fake.opened.isEmpty)
    }

    func testAValidLinkEnablesTheButtonWithoutATooltipBeforeAndAfterTheDetailLoads() throws {
        let fake = DetailFake()
        fake.deferDetail = true
        try mailView(fake)
        sut.selectInboxRow(0)
        let d = try XCTUnwrap(sut.detailView)
        XCTAssertTrue(d.openButtonIsEnabled, "before the detail loads the list item's link is used")
        XCTAssertNil(d.openButtonToolTip)
        XCTAssertTrue(try openButton(d).isEnabled)
        d.openInOutlook()
        XCTAssertEqual(fake.opened, [URL(string: "https://outlook.office.com/m/0")!])

        fake.pendingDetails[0](.success(try mailDetail()))
        XCTAssertTrue(d.openButtonIsEnabled)
        XCTAssertNil(d.openButtonToolTip)
        XCTAssertTrue(try openButton(d).isEnabled)
    }

    func testBeforeTheDetailLoadsAnUnsafeListLinkLeavesTheButtonDisabled() throws {
        for link in [Link.custom("https://evil.example/m/0"), .custom("file:///etc/passwd"), .absent] {
            let fake = DetailFake()
            fake.deferDetail = true
            try mailView(fake, link: link)
            sut.selectInboxRow(0)
            let d = try XCTUnwrap(sut.detailView)
            XCTAssertFalse(d.openButtonIsEnabled)
            XCTAssertNotNil(d.openButtonToolTip)
            d.openInOutlook()
            XCTAssertTrue(fake.opened.isEmpty)
        }
    }

    func testTheDetailLinkEnablesTheButtonWhenTheListLinkIsUnsafe() throws {
        let fake = DetailFake()
        fake.deferDetail = true
        try mailView(fake, link: .custom("file:///etc/passwd"))
        sut.selectInboxRow(0)
        let d = try XCTUnwrap(sut.detailView)
        XCTAssertFalse(d.openButtonIsEnabled)
        fake.pendingDetails[0](.success(try mailDetail()))
        XCTAssertTrue(d.openButtonIsEnabled)
        XCTAssertNil(d.openButtonToolTip)
    }

    // MARK: - Google links: the same button, named for where it goes

    private static let gmailURL = "https://mail.google.com/mail/?authuser=a%40gmail.com#all/abc"
    private static let gcalURL = "https://calendar.google.com/calendar/event?eid=x"

    private func googleEventView(_ fake: DetailFake, link: Link) throws {
        makeView(calendar: try calendar(events: [Ev(title: "Eng sync", start: at("09:30"), end: at("10:00"),
                                                    link: link, account: "personal")]),
                 detail: fake.actions)
    }

    func testAGmailDetailLinkIsOpenedAndTheButtonSaysOpenInGmail() throws {
        let fake = DetailFake()
        fake.detailResult = { [self] id in
            .success(try! customDetail(id: id, fields: [["From", "A"]], link: nil,
                                       links: [(label: "Open in Gmail", url: Self.gmailURL)]))
        }
        try mailView(fake, link: .custom("https://mail.google.com/mail/#inbox/from-the-list"))
        sut.selectInboxRow(0)
        let d = try XCTUnwrap(sut.detailView)
        XCTAssertTrue(d.openButtonIsEnabled)
        XCTAssertNil(d.openButtonToolTip)
        XCTAssertEqual(d.openButtonTitle, "Open in Gmail")
        XCTAssertEqual(try openButton(d).title, "Open in Gmail", "the control shows what the property says")
        d.openInOutlook()
        XCTAssertEqual(fake.opened, [URL(string: Self.gmailURL)!])
    }

    func testAGoogleCalendarListLinkIsOpenedWhenTheDetailFailed() throws {
        let fake = DetailFake()   // default: every detail request fails
        try googleEventView(fake, link: .custom(Self.gcalURL))
        sut.selectTodayRow(0)
        let d = try XCTUnwrap(sut.detailView)
        XCTAssertNotNil(d.errorText)
        XCTAssertTrue(d.openButtonIsEnabled)
        XCTAssertEqual(d.openButtonTitle, "Open in Google Calendar")
        XCTAssertEqual(try openButton(d).title, "Open in Google Calendar")
        d.openInOutlook()
        XCTAssertEqual(fake.opened, [URL(string: Self.gcalURL)!])
    }

    func testAGoogleCalendarListLinkIsOpenedWhenTheDetailHasNoLinks() throws {
        let fake = DetailFake()
        fake.detailResult = { [self] id in .success(try! customDetail(id: id, link: nil)) }
        try googleEventView(fake, link: .custom(Self.gcalURL))
        sut.selectTodayRow(0)
        let d = try XCTUnwrap(sut.detailView)
        XCTAssertNil(d.errorText)
        XCTAssertEqual(d.openButtonTitle, "Open in Google Calendar")
        d.openInOutlook()
        XCTAssertEqual(fake.opened, [URL(string: Self.gcalURL)!])
    }

    func testTheButtonIsNamedForTheListLinkBeforeTheDetailLoads() throws {
        let fake = DetailFake()
        fake.deferDetail = true
        try mailView(fake, link: .custom(Self.gmailURL))
        sut.selectInboxRow(0)
        let d = try XCTUnwrap(sut.detailView)
        XCTAssertTrue(d.openButtonIsEnabled)
        XCTAssertEqual(d.openButtonTitle, "Open in Gmail")
        d.openInOutlook()
        XCTAssertEqual(fake.opened, [URL(string: Self.gmailURL)!])
    }

    func testAnOutlookItemKeepsTheOpenInOutlookTitle() throws {
        let fake = DetailFake()
        let d = try loadedMailDetailView(fake)
        XCTAssertEqual(d.openButtonTitle, "Open in Outlook")
        XCTAssertEqual(try openButton(d).title, "Open in Outlook")
    }

    func testTheFirstSafeLabelledDetailLinkIsUsedEvenWhenAnEarlierOneIsUnsafe() throws {
        let fake = DetailFake()
        fake.detailResult = { [self] id in
            .success(try! customDetail(id: id, fields: [["From", "A"]], link: nil, links: [
                (label: "Open in Outlook", url: "javascript:alert(1)"),
                (label: "Open in Gmail", url: "https://mail.google.com.evil.com/"),
                (label: "Open in Gmail", url: Self.gmailURL),
            ]))
        }
        try mailView(fake, link: .absent)
        sut.selectInboxRow(0)
        let d = try XCTUnwrap(sut.detailView)
        XCTAssertTrue(d.openButtonIsEnabled)
        XCTAssertEqual(d.openButtonTitle, "Open in Gmail")
        d.openInOutlook()
        XCTAssertEqual(fake.opened, [URL(string: Self.gmailURL)!])
    }

    func testADetailLinkWithSomeOtherLabelIsNotUsedEvenIfItsURLIsSafe() throws {
        let fake = DetailFake()
        fake.detailResult = { [self] id in
            .success(try! customDetail(id: id, fields: [["From", "A"]], link: nil,
                                       links: [(label: "Attachment", url: Self.gmailURL)]))
        }
        try mailView(fake, link: .absent)
        sut.selectInboxRow(0)
        let d = try XCTUnwrap(sut.detailView)
        XCTAssertFalse(d.openButtonIsEnabled)
        d.openInOutlook()
        XCTAssertTrue(fake.opened.isEmpty)
    }

    func testWithNoSafeLinkTheButtonIsDisabledNamedOpenInOutlookAndExplainsWhy() throws {
        let unsafe = ["https://www.google.com/search?q=x", "https://mail.google.com.evil.com/",
                      "http://mail.google.com/", "https://user@mail.google.com/", "https://mail.google.com:8443/"]
        for bad in unsafe {
            let fake = DetailFake()
            fake.detailResult = { [self] id in
                .success(try! customDetail(id: id, fields: [["From", "A"]], link: nil,
                                           links: [(label: "Open in Gmail", url: bad)]))
            }
            try mailView(fake, link: .custom(bad))
            sut.selectInboxRow(0)
            let d = try XCTUnwrap(sut.detailView)
            XCTAssertFalse(d.openButtonIsEnabled, bad)
            XCTAssertEqual(d.openButtonTitle, "Open in Outlook", "with no URL the title is the default: \(bad)")
            XCTAssertEqual(d.openButtonToolTip, "This item has no safe web link to open.", bad)
            XCTAssertFalse(try openButton(d).isEnabled)
            XCTAssertEqual(try openButton(d).toolTip, "This item has no safe web link to open.")
            d.openInOutlook()
            XCTAssertTrue(fake.opened.isEmpty, "nothing unsafe is opened: \(bad)")
        }
    }

    func testAnItemWithNoLinkAtAllIsDisabledWithTheNewTooltip() throws {
        let fake = DetailFake()
        try mailView(fake, link: .absent)
        sut.selectInboxRow(0)
        let d = try XCTUnwrap(sut.detailView)
        XCTAssertFalse(d.openButtonIsEnabled)
        XCTAssertEqual(d.openButtonTitle, "Open in Outlook")
        XCTAssertEqual(d.openButtonToolTip, "This item has no safe web link to open.")
    }

    // MARK: - F1 hardening: cancelled and all-day events

    private func eventView(_ fake: DetailFake, _ ev: Ev = Ev(title: "Eng sync", start: FredSurfaceViewTests.at("09:30"), end: FredSurfaceViewTests.at("10:00"))) throws {
        makeView(calendar: try calendar(events: [ev]), detail: fake.actions)
    }

    func testAMailsAskFredButtonIsEnabledOnceLoadedAndNeverCancelled() throws {
        let fake = DetailFake()
        fake.deferDetail = true
        try oneMailView(fake)
        sut.selectInboxRow(0)
        let d = try XCTUnwrap(sut.detailView)
        XCTAssertFalse(d.seedButtonIsEnabled, "nothing to seed until the detail has loaded")
        XCTAssertEqual(d.seedButtonTitle, "Ask Fred…")
        fake.pendingDetails[0](.success(try customDetail(id: "mail:m-0", title: "Cancelled: lunch",
                                                         fields: [["Status", "Cancelled"]])))
        XCTAssertFalse(d.isCancelled, "a message is never cancelled")
        XCTAssertTrue(d.seedButtonIsEnabled)
        XCTAssertEqual(d.seedButtonTitle, "Ask Fred…")
        XCTAssertTrue(try seedButton(d).isEnabled)
        XCTAssertEqual(try seedButton(d).title, "Ask Fred…")
        d.beginSeed()
        XCTAssertTrue(d.isConfirming)
    }

    func testPrepWithFredIsEnabledForALiveEventOnceItsDetailLoads() throws {
        let fake = DetailFake()
        fake.deferDetail = true
        try eventView(fake)
        sut.selectTodayRow(0)
        let d = try XCTUnwrap(sut.detailView)
        XCTAssertFalse(d.seedButtonIsEnabled)
        XCTAssertFalse(d.isCancelled)
        fake.pendingDetails[0](.success(try eventDetail()))
        XCTAssertTrue(d.seedButtonIsEnabled)
        XCTAssertFalse(d.isCancelled)
        XCTAssertEqual(d.seedButtonTitle, "Prep with Fred")
        XCTAssertTrue(try seedButton(d).isEnabled)
    }

    func testAnEventTheDetailSaysIsCancelledCannotBeSeededEvenThoughTheListDoesNotKnow() throws {
        let fake = DetailFake()
        fake.detailResult = { [self] id in
            .success(try! customDetail(id: id, fields: [["Status", "Cancelled"], ["When", "Sat 10 Oct 2026, 09:30\u{2013}10:00"]]))
        }
        try eventView(fake)   // the list event is not cancelled
        sut.selectTodayRow(0)
        let d = try XCTUnwrap(sut.detailView)
        XCTAssertEqual(d.displayedFields.first?.label, "Status")
        XCTAssertEqual(d.displayedFields.first?.value, "Cancelled")
        XCTAssertTrue(d.isCancelled)
        XCTAssertFalse(d.seedButtonIsEnabled)
        XCTAssertFalse(try seedButton(d).isEnabled)
        XCTAssertEqual(d.seedButtonTitle, "Prep with Fred", "the label does not change; the button is just off")

        d.beginSeed()
        XCTAssertFalse(d.isConfirming)
        XCTAssertEqual(d.promptText, "", "no prompt is prepared for a cancelled meeting")
        d.confirmSeed()
        XCTAssertTrue(fake.seeds.isEmpty)
    }

    func testACancelledEventInTheListIsNotSeedableBeforeAndAfterItsDetailLoads() throws {
        let fake = DetailFake()
        fake.deferDetail = true
        try eventView(fake, Ev(title: "Eng sync", start: at("09:30"), end: at("10:00"), isCancelled: true))
        sut.selectTodayRow(0)
        let d = try XCTUnwrap(sut.detailView)
        XCTAssertTrue(d.isCancelled, "known from the list row before the detail arrives")
        XCTAssertFalse(d.seedButtonIsEnabled)
        d.beginSeed()
        XCTAssertFalse(d.isConfirming)

        fake.pendingDetails[0](.success(try eventDetail()))   // the detail carries no Status field
        XCTAssertTrue(d.isCancelled)
        XCTAssertFalse(d.seedButtonIsEnabled)
        d.beginSeed()
        XCTAssertFalse(d.isConfirming)
        XCTAssertEqual(d.seedButtonTitle, "Prep with Fred")
        XCTAssertTrue(fake.seeds.isEmpty)
    }

    func testACancelledStatusInTheListIsEnoughEvenWhenTheDetailFails() throws {
        let fake = DetailFake()   // default: every detail request fails
        try eventView(fake, Ev(title: "Eng sync", start: at("09:30"), end: at("10:00"), status: "cancelled"))
        sut.selectTodayRow(0)
        let d = try XCTUnwrap(sut.detailView)
        XCTAssertNotNil(d.errorText)
        XCTAssertTrue(d.isCancelled)
        XCTAssertFalse(d.seedButtonIsEnabled)
        d.beginSeed()
        XCTAssertFalse(d.isConfirming)
    }

    func testAnEventWithAnotherStatusIsNotCancelled() throws {
        let fake = DetailFake()
        fake.detailResult = { [self] id in .success(try! customDetail(id: id, fields: [["Status", "Tentative"]])) }
        try eventView(fake)
        sut.selectTodayRow(0)
        let d = try XCTUnwrap(sut.detailView)
        XCTAssertFalse(d.isCancelled)
        XCTAssertTrue(d.seedButtonIsEnabled)
        d.beginSeed()
        XCTAssertTrue(d.isConfirming)
    }

    func testAnAllDayEventShowsItsWhenVerbatimAndCanBePrepped() throws {
        let fake = DetailFake()
        fake.detailResult = { [self] id in
            .success(try! customDetail(id: id, title: "Offsite", fields: [["When", "Fri 9 Oct 2026 (all day)"]]))
        }
        try eventView(fake, Ev(title: "Offsite", start: at("00:00"), end: at("23:59"), isAllDay: true))
        sut.selectTodayRow(0)
        let d = try XCTUnwrap(sut.detailView)
        XCTAssertEqual(d.displayedFields.map(\.label), ["When"])
        XCTAssertEqual(d.displayedFields.first?.value, "Fri 9 Oct 2026 (all day)", "shown as sent, never time-converted")
        XCTAssertFalse(d.isCancelled)
        XCTAssertTrue(d.seedButtonIsEnabled)
        d.beginSeed()
        XCTAssertTrue(d.isConfirming)
        XCTAssertTrue(d.promptText.contains("When: Fri 9 Oct 2026 (all day)"), d.promptText)
    }

    func testAMultiDayAllDayEventShowsItsWholeRangeVerbatim() throws {
        let fake = DetailFake()
        let when = "Fri 9 Oct 2026 \u{2013} Sun 11 Oct 2026 (all day)"
        fake.detailResult = { [self] id in .success(try! customDetail(id: id, title: "Offsite", fields: [["When", when]])) }
        try eventView(fake, Ev(title: "Offsite", start: at("00:00"), end: at("23:59"), isAllDay: true))
        sut.selectTodayRow(0)
        let d = try XCTUnwrap(sut.detailView)
        XCTAssertEqual(d.displayedFields.first?.value, when)
        XCTAssertTrue(d.seedButtonIsEnabled)
        XCTAssertEqual(try rowField(todayTable, 0, "fred.row.timerange").stringValue, "All day")
    }

    func testARecurringInstanceDetailBehavesLikeAnyOtherEvent() throws {
        let fake = DetailFake()
        let id = "AAMkAGI2TG93AAA=_20261010T143000Z"
        fake.detailResult = { [self] item in
            .success(try! customDetail(id: item, fields: [["Organiser", "Olive <olive@example.com>"],
                                                          ["Recurrence", "Weekly on Saturday"],
                                                          ["When", "Sat 10 Oct 2026, 09:30\u{2013}10:00"]]))
        }
        try eventView(fake, Ev(title: "Eng sync", start: at("09:30"), end: at("10:00"), id: id))
        sut.selectTodayRow(0)
        XCTAssertEqual(fake.requested, ["event:\(id)"])
        let d = try XCTUnwrap(sut.detailView)
        XCTAssertEqual(d.displayedFields.map(\.label), ["Organiser", "Recurrence", "When"])
        XCTAssertFalse(d.isCancelled)
        XCTAssertTrue(d.seedButtonIsEnabled)
        XCTAssertTrue(d.openButtonIsEnabled)
        d.beginSeed()
        XCTAssertTrue(d.isConfirming)
    }

    // MARK: Daylight-saving boundaries in the Mac list (already correct; these pin it)

    private func isoDate(_ s: String) -> Date { ISO8601DateFormatter().date(from: s)! }

    private func listEvent(_ start: String, _ end: String) throws -> CalendarEvent {
        let ev = Ev(title: "Boundary", start: isoDate(start), end: isoDate(end))
        return try XCTUnwrap(try calendar(events: [ev]).events.first)
    }

    func testTheListFormatsAnEventThatSpansTheFallBackHourInChicago() throws {
        // 2026-11-01: 02:00 CDT becomes 01:00 CST. 06:30Z is 1:30 am CDT, 08:00Z is 2:00 am CST.
        let e = try listEvent("2026-11-01T06:30:00Z", "2026-11-01T08:00:00Z")
        XCTAssertEqual(FredPresentation.timeRange(e, in: Self.chicago), "1:30–2:00 am")
    }

    func testTheListFormatsAnEventThatSpansTheSpringForwardGapInChicago() throws {
        // 2026-03-08: 02:00 CST becomes 03:00 CDT. 07:30Z is 1:30 am CST, 09:30Z is 4:30 am CDT.
        let e = try listEvent("2026-03-08T07:30:00Z", "2026-03-08T09:30:00Z")
        XCTAssertEqual(FredPresentation.timeRange(e, in: Self.chicago), "1:30–4:30 am")
    }
}

// MARK: - Archive failure notice
//
// The notice the shared `FredArchiveStore` holds for this surface's window: drawn under the message's Inbox
// row when that row is on screen, otherwise along the bottom of the left pane area. The store is real; only
// its timer and senders are stand-ins. The surface hears of store changes on the main queue, so every store
// call is followed by `settle()`.

@MainActor
extension FredSurfaceViewTests {

    private final class RequestLog {
        var ids: [String] = []
        /// One "requestId messageId" per undo the store sent.
        var undos: [String] = []
    }

    private var noticeID: String { "fred.archive.notice" }

    private func archiveStore(_ log: RequestLog) -> FredArchiveStore {
        let clock = self.clock
        let timers = fakeScheduler.scheduler
        let store = FredArchiveStore(
            clock: { clock.now },
            after: { interval, action in timers.after(interval) { MainActor.assumeIsolated { action() } } },
            sendArchive: { requestId, _, _, _ in log.ids.append(requestId); return true },
            sendUndo: { requestId, messageId in log.undos.append("\(requestId) \(messageId)"); return true })
        store.setAvailability(.ready)
        return store
    }

    private func settle() {
        flushMain()
        sut.layoutSubtreeIfNeeded()
    }

    /// Archive `id` from `windowId` (this surface's unless given) and return the request id.
    private func commit(_ id: String, _ store: FredArchiveStore, _ log: RequestLog,
                        windowId: String? = nil, subject: String = "s") -> String {
        XCTAssertEqual(store.commit(FredArchiveMessage(id: id, subject: subject), origin: .swipe,
                                    windowId: windowId ?? sut.archiveWindowId), .sent)
        return log.ids.last ?? ""
    }

    private func failArchive(_ id: String, _ store: FredArchiveStore, _ log: RequestLog,
                             _ outcome: FredArchiveOutcome = .network) {
        store.archiveOutcome(requestId: commit(id, store, log), outcome)
        settle()
    }

    /// `m-0`…`m-(n-1)`, all unread and newest first, so row i is `m-i`.
    private func numberedInbox(_ n: Int) throws -> MailboxSnapshot {
        try mailbox(items: (0..<n).map { Mail(from: "Sender \($0) <s@x.com>", subject: "subject \($0)",
                                              ago: TimeInterval(60 * ($0 + 1))) })
    }

    private func frameInSurface(_ v: NSView) -> NSRect { v.convert(v.bounds, to: sut) }

    private func shownNotice(file: StaticString = #filePath, line: UInt = #line) throws -> FredArchiveNoticeView {
        let notice: FredArchiveNoticeView = try requireView(noticeID, file: file, line: line)
        XCTAssertTrue(visible(notice), "the notice should be on screen", file: file, line: line)
        XCTAssertGreaterThan(notice.frame.height, 0, file: file, line: line)
        return notice
    }

    private func rowRect(_ row: Int) throws -> NSRect {
        let table: NSTableView = try requireView("fred.inbox.table")
        return table.convert(table.rect(ofRow: row), to: sut)
    }

    private func assertNotice(underRow row: Int, file: StaticString = #filePath, line: UInt = #line) throws {
        let notice = frameInSurface(try shownNotice(file: file, line: line))
        let rect = try rowRect(row)
        XCTAssertEqual(notice.minY, rect.minY + 44, accuracy: 0.5, "directly under the row", file: file, line: line)
        XCTAssertEqual(rect.height, 44 + notice.height, accuracy: 0.5, "the row makes room", file: file, line: line)
    }

    /// Along the bottom of the left pane area, covering no pane.
    private func assertNotice(atBottomOf paneID: String, originally: NSRect,
                              file: StaticString = #filePath, line: UInt = #line) throws {
        let notice = frameInSurface(try shownNotice(file: file, line: line))
        let pane: NSView = try requireView(paneID, file: file, line: line)
        XCTAssertEqual(notice.maxY, originally.maxY, accuracy: 0.5, "at the bottom", file: file, line: line)
        XCTAssertLessThanOrEqual(frameInSurface(pane).maxY, notice.minY + 0.5,
                                 "the pane is shortened so the notice covers nothing", file: file, line: line)
        XCTAssertGreaterThanOrEqual(notice.minX, originally.minX - 0.5, file: file, line: line)
        XCTAssertLessThanOrEqual(notice.maxX, originally.maxX + 0.5, "left pane area only", file: file, line: line)
        let today: NSView = try requireView("fred.today.pane", file: file, line: line)
        XCTAssertEqual(frameInSurface(today).maxY, originally.maxY, accuracy: 0.5,
                       "Today keeps its height", file: file, line: line)
    }

    private func count(identifier: String, in root: NSView) -> Int {
        (root.accessibilityIdentifier() == identifier ? 1 : 0)
            + root.subviews.reduce(0) { $0 + count(identifier: identifier, in: $1) }
    }

    private func fireNoticeExpiry() {
        fakeScheduler.activeAfter.filter { $0.interval == 8 }.forEach(fakeScheduler.fire)
        settle()
    }

    func testTheArchiveNoticeSitsDirectlyUnderItsInboxRowWithoutAddingARow() throws {
        let log = RequestLog(); let store = archiveStore(log)
        makeView(mailbox: try numberedInbox(4), archive: store)
        failArchive("m-1", store, log)

        try assertNotice(underRow: 1)
        XCTAssertEqual(try rowCount("fred.inbox.table"), 4)
        for row in [0, 2, 3] { XCTAssertEqual(try rowRect(row).height, 44, accuracy: 0.5, "row \(row)") }
        let top = try rowRect(1).minY
        for id in ["fred.row.sender", "fred.row.subject", "fred.row.time"] {
            let label = try rowField("fred.inbox.table", 1, id)
            XCTAssertLessThanOrEqual(frameInSurface(label).maxY, top + 44.5, "\(id) stays in the top 44 points")
        }
        XCTAssertEqual(try text("fred.archive.notice.text"), FredArchiveWording.network)
        let action: NSButton = try requireView("fred.archive.notice.action")
        XCTAssertTrue(action.isHidden)
    }

    func testTheArchiveNoticeLivesInAClippingContainerOnTheSurfaceOutsideThePanes() throws {
        let log = RequestLog(); let store = archiveStore(log)
        makeView(mailbox: try numberedInbox(3), archive: store)
        failArchive("m-0", store, log)

        var container: NSView = try shownNotice()
        while let parent = container.superview, parent !== sut {
            XCTAssertFalse(parent is NSTableView, "the notice is not inside a table")
            container = parent
        }
        XCTAssertTrue(container.superview === sut)
        for pane in ["fred.inbox.pane", "fred.today.pane", "fred.needs.pane", "fred.calendar.pane"] {
            XCTAssertNotEqual(container.accessibilityIdentifier(), pane)
        }
        XCTAssertTrue(container.clipsToBounds || container.layer?.masksToBounds == true)
    }

    func testTheArchiveNoticeForAMessageNoLongerListedSitsAtTheBottomOfTheInboxPane() throws {
        let log = RequestLog(); let store = archiveStore(log)
        makeView(mailbox: try numberedInbox(20), archive: store)
        let pane: NSView = try requireView("fred.inbox.pane")
        let original = frameInSurface(pane)
        failArchive("moved-elsewhere", store, log, .gone)

        try assertNotice(atBottomOf: "fred.inbox.pane", originally: original)
        XCTAssertEqual(try text("fred.archive.notice.text"), FredArchiveWording.gone)
        XCTAssertEqual(try rowCount("fred.inbox.table"), 20)
        for row in 0..<20 { XCTAssertEqual(try rowRect(row).height, 44, accuracy: 0.5, "row \(row)") }

        fireNoticeExpiry()
        XCTAssertFalse(isShown(noticeID))
        XCTAssertEqual(frameInSurface(pane).maxY, original.maxY, accuracy: 0.5, "the pane gets its height back")
    }

    func testTheArchiveNoticeSitsAtTheBottomWhileAnotherTabHidesTheInboxAndMovesUnderTheRowOnMail() throws {
        let log = RequestLog(); let store = archiveStore(log)
        makeView(archive: store)
        sut.model = FredSurfaceModel(
            mailbox: try numberedInbox(3),
            sources: try decode([FredSourceStatus].self, json: #"[{"source":"mail","state":"live","has_data":true}]"#))
        sut.layoutSubtreeIfNeeded()
        let pane: NSView = try requireView("fred.needs.pane")
        let original = frameInSurface(pane)
        failArchive("m-1", store, log)
        try assertNotice(atBottomOf: "fred.needs.pane", originally: original)

        sut.selectTab(.mail)
        sut.layoutSubtreeIfNeeded()
        try assertNotice(underRow: 1)
        XCTAssertEqual(count(identifier: noticeID, in: sut), 1)
    }

    func testAnOlderArchivesNoticeSitsUnderItsRowWhileANewerToastIsLive() throws {
        let log = RequestLog(); let store = archiveStore(log)
        makeView(mailbox: try numberedInbox(4), archive: store)
        let older = commit("m-2", store, log)
        _ = commit("m-0", store, log)
        store.archiveOutcome(requestId: older, .server)
        settle()

        XCTAssertNotNil(store.toast)
        try assertNotice(underRow: 2)
        XCTAssertEqual(try text("fred.archive.notice.text"), FredArchiveWording.server)
    }

    func testTheArchiveNoticeSurvivesARefreshAndGoesWhenTheStoreClearsIt() throws {
        let log = RequestLog(); let store = archiveStore(log)
        makeView(mailbox: try numberedInbox(4), archive: store)
        failArchive("m-1", store, log)
        let first = try shownNotice()

        sut.refreshClock()
        settle()
        try assertNotice(underRow: 1)
        XCTAssertTrue(try shownNotice() === first)
        XCTAssertEqual(count(identifier: noticeID, in: sut), 1)

        fireNoticeExpiry()
        XCTAssertFalse(isShown(noticeID))
        XCTAssertEqual(try rowRect(1).height, 44, accuracy: 0.5)
    }

    func testTheLostConnectionNoticeIsNotDimmedWithTheInboxPane() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let inbox = try numberedInbox(3)
        makeView(mailbox: inbox, archive: store)
        _ = commit("m-1", store, log)
        render(mailbox: inbox, isConnected: false)
        store.setAvailability(.disconnected)
        settle()

        XCTAssertEqual(try text("fred.archive.notice.text"), FredArchiveWording.lostConnection)
        try assertNotice(underRow: 1)
        let pane: NSView = try requireView("fred.inbox.pane")
        XCTAssertEqual(pane.alphaValue, 0.5, accuracy: 0.01)
        var view: NSView? = try shownNotice()
        while let v = view {
            XCTAssertEqual(v.alphaValue, 1, accuracy: 0.01, "\(type(of: v)) dims the notice")
            view = v === sut ? nil : v.superview
        }
    }

    func testTheArchiveNoticeScrollsItsRowIntoViewOnceOnly() throws {
        let log = RequestLog(); let store = archiveStore(log)
        makeView(mailbox: try numberedInbox(20), archive: store)
        let table: NSTableView = try requireView("fred.inbox.table")
        let clip = try XCTUnwrap(table.enclosingScrollView).contentView
        XCTAssertFalse(table.visibleRect.intersects(table.rect(ofRow: 15)), "precondition: row 15 is off screen")

        failArchive("m-15", store, log)
        XCTAssertTrue(table.visibleRect.insetBy(dx: -0.5, dy: -0.5).contains(table.rect(ofRow: 15)),
                      "row and notice are scrolled into view")
        try assertNotice(underRow: 15)

        clip.scroll(to: .zero)
        table.enclosingScrollView?.reflectScrolledClipView(clip)
        sut.refreshClock()
        settle()
        XCTAssertEqual(table.visibleRect.minY, 0, accuracy: 0.5, "a refresh does not scroll back")
    }

    func testTheArchiveNoticeFollowsItsRowWhenTheInboxScrolls() throws {
        let log = RequestLog(); let store = archiveStore(log)
        makeView(mailbox: try numberedInbox(20), archive: store)
        failArchive("m-3", store, log)
        let before = frameInSurface(try shownNotice()).minY
        let table: NSTableView = try requireView("fred.inbox.table")
        let scroll = try XCTUnwrap(table.enclosingScrollView)

        scroll.contentView.scroll(to: NSPoint(x: 0, y: 44))
        scroll.reflectScrolledClipView(scroll.contentView)
        settle()
        XCTAssertEqual(frameInSurface(try shownNotice()).minY, before - 44, accuracy: 0.5)
        try assertNotice(underRow: 3)
    }

    func testNoArchiveNoticeIsShownWithoutAStoreOrForAnotherWindowsFailure() throws {
        makeView(mailbox: try numberedInbox(3))
        XCTAssertFalse(isShown(noticeID))

        let log = RequestLog(); let store = archiveStore(log)
        makeView(mailbox: try numberedInbox(3), archive: store)
        store.archiveOutcome(requestId: commit("m-1", store, log, windowId: "another-window"), .network)
        settle()
        XCTAssertFalse(isShown(noticeID))
        XCTAssertEqual(try rowRect(1).height, 44, accuracy: 0.5)
    }

    // MARK: Notice action button

    private var actionID: String { "fred.archive.notice.action" }

    private func actionButton(file: StaticString = #filePath, line: UInt = #line) throws -> NSButton {
        let button: NSButton = try requireView(actionID, file: file, line: line)
        XCTAssertTrue(visible(button), "the notice should offer its button", file: file, line: line)
        return button
    }

    private func assertNoActionButton(_ why: String = "", file: StaticString = #filePath, line: UInt = #line) throws {
        _ = try shownNotice(file: file, line: line)
        XCTAssertFalse(isShown(actionID), "no button expected \(why)", file: file, line: line)
    }

    /// Archive `id` with a saved `link`, undo it, and have the daemon give up on moving it back.
    private func giveUpUndo(_ id: String, link: String?, _ store: FredArchiveStore, _ log: RequestLog) {
        XCTAssertEqual(store.commit(FredArchiveMessage(id: id, subject: "s", webLink: link), origin: .swipe,
                                    windowId: sut.archiveWindowId), .sent)
        XCTAssertTrue(store.undo())
        store.undoOutcome(requestId: log.ids.last ?? "", .gaveUp)
        settle()
    }

    private func signedOutInbox(_ prompt: Prompt?) throws -> MailboxSnapshot {
        try mailbox(state: "unauthenticated", unread: 0, prompt: prompt)
    }

    private func useNeedsYouLayout(mailbox: MailboxSnapshot) throws {
        sut.model = FredSurfaceModel(
            mailbox: mailbox,
            sources: try decode([FredSourceStatus].self, json: #"[{"source":"mail","state":"live","has_data":true}]"#))
        sut.layoutSubtreeIfNeeded()
    }

    func testThePermissionNoticeButtonAsksForConsent() throws {
        let log = RequestLog(); let store = archiveStore(log)
        makeView(mailbox: try numberedInbox(3), archive: store)
        var consents = 0
        sut.onArchiveNeedsConsent = { consents += 1 }
        failArchive("m-1", store, log, .permission)

        let button = try actionButton()
        XCTAssertEqual(button.attributedTitle.string, FredArchiveWording.grantPermissionButton)
        XCTAssertEqual(consents, 0, "nothing happens until it is pressed")
        button.performClick(nil)
        XCTAssertEqual(consents, 1)
    }

    func testThePermissionNoticeHasNoButtonUntilSomethingCanHandleIt() throws {
        let log = RequestLog(); let store = archiveStore(log)
        makeView(mailbox: try numberedInbox(3), archive: store)
        failArchive("m-1", store, log, .permission)
        try assertNoActionButton("with no consent handler")

        var consents = 0
        sut.onArchiveNeedsConsent = { consents += 1 }
        settle()
        try actionButton().performClick(nil)
        XCTAssertEqual(consents, 1)
        try assertNotice(underRow: 1)
    }

    func testTheNoticeButtonIsFullyInsideTheNotice() throws {
        let log = RequestLog(); let store = archiveStore(log)
        makeView(mailbox: try numberedInbox(3), archive: store)
        sut.onArchiveNeedsConsent = {}
        failArchive("m-1", store, log, .permission)

        let notice = try shownNotice()
        let button = try actionButton()
        XCTAssertGreaterThan(button.frame.height, 0)
        XCTAssertGreaterThan(button.frame.width, 0)
        XCTAssertTrue(notice.bounds.insetBy(dx: -0.5, dy: -0.5).contains(button.convert(button.bounds, to: notice)),
                      "the button is not clipped")
        try assertNotice(underRow: 1)
    }

    func testTheNoticeButtonIsReachableByKeyboardAndVoiceOverWithoutTakingFocus() throws {
        let log = RequestLog(); let store = archiveStore(log)
        makeView(mailbox: try numberedInbox(3), archive: store)
        sut.onArchiveNeedsConsent = {}
        let focused = window?.firstResponder
        failArchive("m-1", store, log, .permission)

        let button = try actionButton()
        XCTAssertTrue(window?.firstResponder === focused, "the notice never takes focus")
        XCTAssertTrue(button.canBecomeKeyView)
        XCTAssertTrue(button.isAccessibilityElement() || button.cell?.isAccessibilityElement() == true)
        XCTAssertTrue(button.accessibilityRole() == .button || button.cell?.accessibilityRole() == .button)
        XCTAssertEqual(button.accessibilityLabel(), FredArchiveWording.grantPermissionButton)
    }

    func testTheSignInNoticeButtonShowsTheInboxSignInWhenThereIsAPrompt() throws {
        for prompt in [signInPrompt(), browserPrompt()] {
            let log = RequestLog(); let store = archiveStore(log)
            makeView(archive: store)
            try useNeedsYouLayout(mailbox: try signedOutInbox(prompt))
            var consents = 0
            sut.onArchiveNeedsConsent = { consents += 1 }
            failArchive("m-1", store, log, .signInExpired)
            XCTAssertEqual(sut.selectedTab, .needsYou, "precondition")

            let button = try actionButton()
            XCTAssertEqual(button.attributedTitle.string, FredArchiveWording.signInButton)
            button.performClick(nil)
            settle()
            XCTAssertEqual(sut.selectedTab, .mail)
            XCTAssertTrue(isShown("fred.inbox.signin"))
            XCTAssertEqual(consents, 0)
        }
    }

    func testTheSignInNoticeButtonNeedsNoConsentHandlerWhenThereIsAPrompt() throws {
        let log = RequestLog(); let store = archiveStore(log)
        makeView(archive: store)
        try useNeedsYouLayout(mailbox: try signedOutInbox(signInPrompt()))
        failArchive("m-1", store, log, .signInExpired)

        try actionButton().performClick(nil)
        settle()
        XCTAssertEqual(sut.selectedTab, .mail)
    }

    func testTheSignInNoticeButtonDoesNotAskForConsentWhileTheSignInIsAlreadyOnScreen() throws {
        let log = RequestLog(); let store = archiveStore(log)
        makeView(mailbox: try signedOutInbox(signInPrompt()), archive: store)
        var consents = 0
        sut.onArchiveNeedsConsent = { consents += 1 }
        failArchive("m-1", store, log, .signInExpired)

        try actionButton().performClick(nil)
        XCTAssertEqual(consents, 0)
    }

    func testTheSignInNoticeButtonFallsBackToConsentWhenTheInboxCannotShowASignIn() throws {
        let inboxes: [(String, MailboxSnapshot)] = [
            ("signed out, no prompt", try signedOutInbox(nil)),
            ("signed in, leftover prompt", try mailbox(prompt: signInPrompt())),
        ]
        for (name, inbox) in inboxes {
            let log = RequestLog(); let store = archiveStore(log)
            makeView(archive: store)
            try useNeedsYouLayout(mailbox: inbox)
            failArchive("m-1", store, log, .signInExpired)
            try assertNoActionButton("(\(name), no handler)")

            var consents = 0
            sut.onArchiveNeedsConsent = { consents += 1 }
            settle()
            let button = try actionButton()
            XCTAssertEqual(button.attributedTitle.string, FredArchiveWording.signInButton, name)
            button.performClick(nil)
            XCTAssertEqual(consents, 1, name)
        }
    }

    func testTheGaveUpUndoNoticeOpensTheLinkSavedWithTheMessage() throws {
        // m-1 is still listed, with a different link; "moved-away" is not listed at all.
        for id in ["m-1", "moved-away"] {
            let log = RequestLog(); let store = archiveStore(log)
            let fake = DetailFake()
            makeView(mailbox: try numberedInbox(3), detail: fake.actions, archive: store)
            giveUpUndo(id, link: "https://outlook.office.com/saved/1", store, log)

            let button = try actionButton()
            XCTAssertEqual(button.attributedTitle.string, FredArchiveWording.openInOutlookButton)
            XCTAssertTrue(fake.opened.isEmpty)
            button.performClick(nil)
            XCTAssertEqual(fake.opened.map(\.absoluteString), ["https://outlook.office.com/saved/1"], id)
        }
    }

    func testTheGaveUpUndoNoticeHasNoButtonWithoutASafeSavedLink() throws {
        let links: [String?] = [
            nil,
            "http://outlook.office.com/m/1",
            "https://evil.example.com/m/1",
            "https://outlook.office.com.evil.example.com/m/1",
            "https://user:pw@outlook.office.com/m/1",
        ]
        for link in links {
            let log = RequestLog(); let store = archiveStore(log)
            let fake = DetailFake()
            // The listed row has a good link; it must not be borrowed.
            makeView(mailbox: try numberedInbox(3), detail: fake.actions, archive: store)
            giveUpUndo("m-1", link: link, store, log)

            XCTAssertEqual(try text("fred.archive.notice.text"), FredArchiveWording.undoGaveUp)
            try assertNoActionButton("for link \(link ?? "nil")")
            XCTAssertTrue(fake.opened.isEmpty)
        }
    }

    func testNoticesWithNothingToDoHaveNoButton() throws {
        let log = RequestLog(); let store = archiveStore(log)
        makeView(mailbox: try signedOutInbox(signInPrompt()), detail: DetailFake().actions, archive: store)
        sut.onArchiveNeedsConsent = {}
        failArchive("m-0", store, log, .permission)
        _ = try actionButton()

        for (i, outcome) in [FredArchiveOutcome.network, .gone, .throttled, .server].enumerated() {
            failArchive("m-\(i + 1)", store, log, outcome)
            try assertNoActionButton("for \(outcome)")
        }

        XCTAssertEqual(store.commit(FredArchiveMessage(id: "m-9", subject: "s",
                                                       webLink: "https://outlook.office.com/m/9"),
                                    origin: .swipe, windowId: sut.archiveWindowId), .sent)
        XCTAssertTrue(store.undo())
        store.undoOutcome(requestId: log.ids.last ?? "", .gone)
        settle()
        try assertNoActionButton("when the message is gone")
    }
}


// MARK: - Archived row removal
//
// The app publishes a mailbox without the archived message; the surface, asking the shared store whether this
// app archived it, takes the row out and moves the selection. Any other disappearance is left as before.

/// Watches what the Inbox table is told to do: whole reloads, and row removals with the animation duration in
/// force at the time. AppKit offers no observable difference between the two once they have finished.
@MainActor
private final class InboxTableSpy {
    struct Removal { let rows: IndexSet; let duration: TimeInterval }
    private(set) var reloads = 0
    private(set) var removals: [Removal] = []
    private var originals: [(Method, IMP)] = []

    init() {
        let reload = NSSelectorFromString("reloadData")
        if let method = class_getInstanceMethod(NSTableView.self, reload) {
            typealias Original = @convention(c) (AnyObject, Selector) -> Void
            let imp = method_getImplementation(method)
            let original = unsafeBitCast(imp, to: Original.self)
            let block: @convention(block) (AnyObject) -> Void = { [weak self] table in
                if (table as? NSTableView)?.accessibilityIdentifier() == "fred.inbox.table" { self?.reloads += 1 }
                original(table, reload)
            }
            originals.append((method, imp))
            method_setImplementation(method, imp_implementationWithBlock(block))
        }
        let remove = NSSelectorFromString("removeRowsAtIndexes:withAnimation:")
        if let method = class_getInstanceMethod(NSTableView.self, remove) {
            typealias Original = @convention(c) (AnyObject, Selector, NSIndexSet, UInt) -> Void
            let imp = method_getImplementation(method)
            let original = unsafeBitCast(imp, to: Original.self)
            let block: @convention(block) (AnyObject, NSIndexSet, UInt) -> Void = { [weak self] table, rows, options in
                if (table as? NSTableView)?.accessibilityIdentifier() == "fred.inbox.table" {
                    self?.removals.append(Removal(rows: rows as IndexSet, duration: NSAnimationContext.current.duration))
                }
                original(table, remove, rows, options)
            }
            originals.append((method, imp))
            method_setImplementation(method, imp_implementationWithBlock(block))
        }
    }

    func restore() {
        for (method, imp) in originals { method_setImplementation(method, imp) }
        originals = []
    }
}

@MainActor
extension FredSurfaceViewTests {

    /// Like `numberedInbox`, minus `gone`. Every message keeps its own id, age and link whatever else is listed.
    private func inbox(_ n: Int, without gone: Set<Int> = []) throws -> MailboxSnapshot {
        try mailbox(items: (0..<n).filter { !gone.contains($0) }.map {
            Mail(from: "Sender \($0) <s@x.com>", subject: "subject \($0)", ago: TimeInterval(60 * ($0 + 1)),
                 id: "m-\($0)", link: .custom("https://outlook.office.com/m/id\($0)"))
        })
    }

    private func subjects() throws -> [String] { try column("fred.inbox.table", "fred.row.subject") }

    private func publish(_ mailbox: MailboxSnapshot, to view: FredSurfaceView? = nil) {
        let target: FredSurfaceView = view ?? sut
        target.model = FredSurfaceModel(mailbox: mailbox)
        target.layoutSubtreeIfNeeded()
    }

    private func detailSurface(_ n: Int, _ fake: DetailFake, _ store: FredArchiveStore?) throws -> FredSurfaceView {
        answerEverything(fake)
        return makeView(mailbox: try inbox(n), detail: fake.actions, archive: store)
    }

    func testAnArchivedRowLeavesByAnAnimatedRemovalNotATableReload() throws {
        let log = RequestLog(); let store = archiveStore(log)
        makeView(mailbox: try inbox(4), archive: store)
        _ = commit("m-1", store, log)
        settle()
        let spy = InboxTableSpy()
        defer { spy.restore() }

        publish(try inbox(4, without: [1]))

        XCTAssertEqual(spy.removals.map(\.rows), [IndexSet(integer: 1)])
        XCTAssertEqual(spy.removals.first?.duration ?? 0, 0.2, accuracy: 0.04, "about 200 ms")
        XCTAssertEqual(spy.reloads, 0, "a reload would replace the removal animation")
        XCTAssertEqual(try subjects(), ["subject 0", "subject 2", "subject 3"])
    }

    func testARenderThatChangesNothingInTheInboxDoesNotReloadItButTimesStillMove() throws {
        let log = RequestLog(); let store = archiveStore(log)
        makeView(mailbox: try inbox(4), archive: store)
        _ = commit("m-1", store, log)
        settle()
        publish(try inbox(4, without: [1]))
        let unchanged = sut.model
        let spy = InboxTableSpy()
        defer { spy.restore() }

        sut.refreshClock()
        sut.model = unchanged
        advance(to: now.addingTimeInterval(10 * 60))

        XCTAssertEqual(spy.reloads, 0, "a reload would cut the removal animation short")
        XCTAssertTrue(spy.removals.isEmpty)
        XCTAssertEqual(try column("fred.inbox.table", "fred.row.time"), ["11 min ago", "13 min ago", "14 min ago"])
        XCTAssertTrue(contains(try rowLabel("fred.inbox.table", 0), "11 min ago"))

        let table: NSTableView = try requireView("fred.inbox.table")
        table.reloadData()
        XCTAssertEqual(spy.reloads, 1, "control: the spy does see reloads")
    }

    func testArchivingTheSelectedMessageSelectsTheRowNowInItsPlaceAndShowsItsDetail() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let fake = DetailFake()
        _ = try detailSurface(4, fake, store)
        sut.selectInboxRow(1)
        let old = try XCTUnwrap(sut.detailView)

        _ = commit("m-1", store, log)
        settle()
        publish(try inbox(4, without: [1]))

        XCTAssertEqual(sut.selectedInboxRow, 1)
        XCTAssertEqual(fake.requested, ["mail:m-1", "mail:m-2"])
        let new = try XCTUnwrap(sut.detailView)
        XCTAssertFalse(new === old)
        XCTAssertNil(old.superview, "the archived message's detail is gone")

        sut.refreshClock()
        settle()
        XCTAssertEqual(sut.selectedInboxRow, 1)
        XCTAssertTrue(sut.detailView === new)
        XCTAssertEqual(fake.requested.count, 2)
    }

    // The update that drops an archived message may change other things too. The selection still moves on: to the
    // first message after the archived one (in the old order) still listed, else the nearest before it, else the
    // first row of the new list.

    /// `m-<archived>`'s detail `old` is gone, and `m-<next>` is selected at `row` with its detail shown.
    private func assertMovedOn(from archived: Int, _ old: NSView, to next: Int, atRow row: Int, _ fake: DetailFake,
                               file: StaticString = #filePath, line: UInt = #line) throws {
        XCTAssertEqual(sut.selectedInboxRow, row, "selected row", file: file, line: line)
        XCTAssertEqual(try subjects()[row], "subject \(next)", file: file, line: line)
        XCTAssertEqual(fake.requested, ["mail:m-\(archived)", "mail:m-\(next)"], file: file, line: line)
        XCTAssertNil(old.superview, "the archived message's detail is gone", file: file, line: line)
        let new = try XCTUnwrap(sut.detailView, file: file, line: line)
        XCTAssertFalse(new === old, file: file, line: line)
        XCTAssertNotNil(new.superview, file: file, line: line)
    }

    func testTheSelectionMovesOnWhenANewMessageArrivesInTheSameUpdateAsTheArchive() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let fake = DetailFake()
        answerEverything(fake)
        makeView(mailbox: try inbox(5, without: [0]), detail: fake.actions, archive: store)
        sut.selectInboxRow(0)   // m-1
        let old = try XCTUnwrap(sut.detailView)
        _ = commit("m-1", store, log)
        settle()
        let spy = InboxTableSpy()
        defer { spy.restore() }

        publish(try inbox(5, without: [1]))

        XCTAssertTrue(spy.removals.isEmpty, "the list changed in other ways too: no animated removal")
        XCTAssertGreaterThan(spy.reloads, 0, "the table is reloaded instead")
        try assertMovedOn(from: 1, old, to: 2, atRow: 1, fake)
    }

    func testTheSelectionMovesPastANextMessageThatLeftInTheSameUpdateWithoutBeingArchived() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let fake = DetailFake()
        _ = try detailSurface(4, fake, store)
        sut.selectInboxRow(1)
        let old = try XCTUnwrap(sut.detailView)
        _ = commit("m-1", store, log)
        settle()

        publish(try inbox(4, without: [1, 2]))

        try assertMovedOn(from: 1, old, to: 3, atRow: 1, fake)
    }

    func testArchivingTheSelectedLastRowWhileAMessageArrivesAboveSelectsTheOneBeforeIt() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let fake = DetailFake()
        answerEverything(fake)
        makeView(mailbox: try inbox(4, without: [0]), detail: fake.actions, archive: store)
        sut.selectInboxRow(2)   // m-3
        let old = try XCTUnwrap(sut.detailView)
        _ = commit("m-3", store, log)
        settle()

        publish(try inbox(4, without: [3]))

        try assertMovedOn(from: 3, old, to: 2, atRow: 2, fake)
    }

    func testTheSelectionMovesToTheFirstRowWhenNoMessageFromTheOldListRemains() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let fake = DetailFake()
        answerEverything(fake)
        makeView(mailbox: try inbox(2, without: [0]), detail: fake.actions, archive: store)
        sut.selectInboxRow(0)   // m-1
        let old = try XCTUnwrap(sut.detailView)
        _ = commit("m-1", store, log)
        settle()

        publish(try inbox(2, without: [1]))

        try assertMovedOn(from: 1, old, to: 0, atRow: 0, fake)
    }

    func testAnArrivalAlongsideAnotherWindowsArchiveLeavesThisWindowsSelectionAlone() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let fake = DetailFake()
        answerEverything(fake)
        makeView(mailbox: try inbox(5, without: [0]), detail: fake.actions, archive: store)
        sut.selectInboxRow(2)   // m-3
        let kept = try XCTUnwrap(sut.detailView)
        _ = commit("m-1", store, log, windowId: "another-window")
        settle()

        publish(try inbox(5, without: [1]))

        XCTAssertEqual(sut.selectedInboxRow, 2)
        XCTAssertEqual(try subjects()[2], "subject 3")
        XCTAssertTrue(sut.detailView === kept)
        XCTAssertEqual(fake.requested, ["mail:m-3"])
    }

    func testAMessageReturningUnderANewIdBeforeTheUndoIsAnsweredDoesNotMoveTheSelection() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let fake = DetailFake()
        _ = try detailSurface(4, fake, store)
        _ = commit("m-1", store, log)
        settle()
        publish(try inbox(4, without: [1]))
        XCTAssertTrue(store.undo())
        settle()
        publish(try inbox(4))
        sut.selectInboxRow(3)   // m-3
        let kept = try XCTUnwrap(sut.detailView)
        let asked = fake.requested
        XCTAssertEqual(asked.last, "mail:m-3", "precondition")

        publish(try inbox(5, without: [1]))   // m-1 is now listed as m-4; no undo outcome yet

        XCTAssertEqual(sut.selectedInboxRow, 2)
        XCTAssertEqual(try subjects()[2], "subject 3")
        XCTAssertTrue(sut.detailView === kept)
        XCTAssertEqual(fake.requested, asked)
    }

    func testArchivingTheSelectedLastRowSelectsTheOneAboveIt() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let fake = DetailFake()
        _ = try detailSurface(3, fake, store)
        sut.selectInboxRow(2)

        _ = commit("m-2", store, log)
        settle()
        publish(try inbox(3, without: [2]))

        XCTAssertEqual(sut.selectedInboxRow, 1)
        XCTAssertEqual(fake.requested, ["mail:m-2", "mail:m-1"])
    }

    func testArchivingTheOnlyMessageRemovesTheDetailAndShowsTheEmptyInbox() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let fake = DetailFake()
        _ = try detailSurface(1, fake, store)
        sut.selectInboxRow(0)
        let old = try XCTUnwrap(sut.detailView)

        _ = commit("m-0", store, log)
        settle()
        publish(try inbox(1, without: [0]))

        XCTAssertNil(sut.selectedInboxRow)
        XCTAssertNil(sut.detailView)
        XCTAssertNil(old.superview)
        XCTAssertEqual(try rowCount("fred.inbox.table"), 0)
        XCTAssertTrue(isShown("fred.inbox.empty"))
        XCTAssertEqual(try text("fred.inbox.empty"), "No messages in your Inbox")
        XCTAssertEqual(fake.requested, ["mail:m-0"])
    }

    func testTheArchivingWindowSelectsTheNextRowWhateverWasSelectedBefore() throws {
        for before in [nil, 3] as [Int?] {
            let log = RequestLog(); let store = archiveStore(log)
            let fake = DetailFake()
            _ = try detailSurface(4, fake, store)
            if let before { sut.selectInboxRow(before) }

            _ = commit("m-1", store, log)   // e.g. swiped, not selected
            settle()
            publish(try inbox(4, without: [1]))

            XCTAssertEqual(sut.selectedInboxRow, 1, "selected before: \(String(describing: before))")
            XCTAssertEqual(fake.requested.last, "mail:m-2", "selected before: \(String(describing: before))")
            XCTAssertNotNil(sut.detailView)
            window?.contentView = nil
        }
    }

    func testReplacingTheDetailAfterAnArchiveClosesAnOpenAskFredConfirmation() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let fake = DetailFake()
        _ = try detailSurface(3, fake, store)
        sut.selectInboxRow(0)
        let old = try XCTUnwrap(sut.detailView)
        old.beginSeed()
        XCTAssertTrue(old.isConfirming, "precondition")

        _ = commit("m-0", store, log)
        settle()
        publish(try inbox(3, without: [0]))

        let new = try XCTUnwrap(sut.detailView)
        XCTAssertFalse(new === old)
        XCTAssertNil(old.superview, "the open confirmation left the screen with its detail")
        XCTAssertFalse(new.isConfirming)
        XCTAssertTrue(fake.seeds.isEmpty)
    }

    func testArchivingAMessageOpenedFromNeedsYouMovesOnInInboxOrder() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let fake = DetailFake()
        answerEverything(fake)
        // Needs you lists m-1 then m-3; the Inbox has m-2 between them.
        func model(without gone: Set<Int>) throws -> FredSurfaceModel {
            let rows: [[String: Any]] = [1, 3].filter { !gone.contains($0) }.map {
                ["id": "mail:m-\($0)", "source": "mail", "kind": "unread_mail", "title": "subject \($0)",
                 "from": "Sender \($0)", "at": isoOut.string(from: now), "dimmed": false]
            }
            return FredSurfaceModel(
                mailbox: try inbox(4, without: gone),
                needsYou: try decode(FredNeedsYouSnapshot.self,
                                     ["rows": rows, "count": rows.count, "summary": "has_items"]),
                sources: try decode([FredSourceStatus].self,
                                    json: #"[{"source":"mail","state":"live","has_data":true}]"#))
        }
        makeView(detail: fake.actions, archive: store)
        sut.model = try model(without: [])
        sut.layoutSubtreeIfNeeded()
        sut.selectNeedsYouRow(0)
        let old = try XCTUnwrap(sut.detailView)
        XCTAssertEqual(fake.requested, ["mail:m-1"], "precondition")

        _ = commit("m-1", store, log)
        settle()
        sut.model = try model(without: [1])
        sut.layoutSubtreeIfNeeded()

        XCTAssertEqual(fake.requested, ["mail:m-1", "mail:m-2"])
        let new = try XCTUnwrap(sut.detailView)
        XCTAssertFalse(new === old)
        XCTAssertNil(old.superview)
    }

    func testAnotherWindowShowingTheArchivedMessageMovesToTheNextRowToo() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let firstFake = DetailFake(); let secondFake = DetailFake()
        let first = try detailSurface(4, firstFake, store)
        let firstWindow = window
        defer { firstWindow?.contentView = nil }
        let second = try detailSurface(4, secondFake, store)
        second.selectInboxRow(1)

        _ = commit("m-1", store, log, windowId: first.archiveWindowId)
        settle()
        let after = try inbox(4, without: [1])
        publish(after, to: first)
        publish(after, to: second)

        XCTAssertEqual(second.selectedInboxRow, 1)
        XCTAssertEqual(secondFake.requested, ["mail:m-1", "mail:m-2"])
        XCTAssertEqual(first.selectedInboxRow, 1, "the archiving window moves on even with nothing selected")
        XCTAssertEqual(firstFake.requested, ["mail:m-2"])
    }

    func testAnotherWindowNotShowingTheArchivedMessageIsNotDisturbed() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let selectedFake = DetailFake(); let idleFake = DetailFake()
        let selected = try detailSurface(4, selectedFake, store)
        let selectedWindow = window
        defer { selectedWindow?.contentView = nil }
        selected.selectInboxRow(3)
        let kept = try XCTUnwrap(selected.detailView)
        let idle = try detailSurface(4, idleFake, store)

        _ = commit("m-1", store, log, windowId: "the-archiving-window")
        settle()
        let after = try inbox(4, without: [1])
        publish(after, to: selected)
        publish(after, to: idle)

        XCTAssertEqual(selected.selectedInboxRow, 2, "still m-3, now one row higher")
        XCTAssertTrue(selected.detailView === kept)
        XCTAssertEqual(selectedFake.requested, ["mail:m-3"])
        XCTAssertNil(idle.selectedInboxRow)
        XCTAssertNil(idle.detailView)
        XCTAssertTrue(idleFake.requested.isEmpty)
    }

    func testAMessageThatLeavesForAnyOtherReasonKeepsItsDetailWithNoRowSelected() throws {
        for withStore in [true, false] {
            let log = RequestLog()
            let fake = DetailFake()
            _ = try detailSurface(3, fake, withStore ? archiveStore(log) : nil)
            sut.selectInboxRow(1)
            let kept = try XCTUnwrap(sut.detailView)

            publish(try inbox(3, without: [1]))   // moved in another app
            settle()

            XCTAssertEqual(try subjects(), ["subject 0", "subject 2"], "with store: \(withStore)")
            XCTAssertNil(sut.selectedInboxRow, "with store: \(withStore)")
            XCTAssertTrue(sut.detailView === kept, "with store: \(withStore)")
            XCTAssertEqual(fake.requested, ["mail:m-1"], "with store: \(withStore)")
            window?.contentView = nil
        }
    }

    func testAMessageReturningAfterAFailedArchiveOrAnUndoReappearsAtItsSortedPosition() throws {
        let log = RequestLog(); let store = archiveStore(log)
        makeView(mailbox: try inbox(4), archive: store)
        let all = ["subject 0", "subject 1", "subject 2", "subject 3"]

        let failed = commit("m-1", store, log)
        settle()
        publish(try inbox(4, without: [1]))
        store.archiveOutcome(requestId: failed, .server)
        settle()
        publish(try inbox(4))
        XCTAssertEqual(try subjects(), all, "after a failure")

        let undone = commit("m-2", store, log)
        settle()
        publish(try inbox(4, without: [2]))
        XCTAssertTrue(store.undo())
        store.undoOutcome(requestId: undone, .ok)
        settle()
        publish(try inbox(4))
        XCTAssertEqual(try subjects(), all, "after an undo")
    }
}

// MARK: - Undo toast
//
// The store's one live toast, shown only by the surface of the window that archived, along the bottom of the
// left pane area. Undo is a human-only action: the gate is injected here except where the default is under test.

@MainActor
extension FredSurfaceViewTests {

    private var toastID: String { "fred.undo.toast" }

    private var leftPanes: [NSView] {
        ["fred.needs.pane", "fred.inbox.pane", "fred.calendar.pane"].compactMap { find($0, in: sut) }
            + [sut.slackTabView]
    }

    private func toastView(file: StaticString = #filePath, line: UInt = #line) throws -> FredUndoToastView {
        let toast: FredUndoToastView = try requireView(toastID, file: file, line: line)
        XCTAssertTrue(visible(toast), "the toast should be on screen", file: file, line: line)
        XCTAssertGreaterThan(toast.frame.height, 0, file: file, line: line)
        return toast
    }

    private func undoButton() throws -> NSButton { try requireView("fred.undo.toast.button") }

    /// The toast ends where `pane` ended without it, `pane` stops where the toast starts, and Today is as it was.
    private func assertToast(below pane: NSView, originally: NSRect, today: NSRect,
                             file: StaticString = #filePath, line: UInt = #line) throws {
        let toast = frameInSurface(try toastView(file: file, line: line))
        XCTAssertEqual(toast.maxY, originally.maxY, accuracy: 0.5, "at the bottom", file: file, line: line)
        XCTAssertEqual(frameInSurface(pane).maxY, toast.minY, accuracy: 0.5,
                       "the pane is shortened by the toast's height", file: file, line: line)
        XCTAssertGreaterThanOrEqual(toast.minX, originally.minX - 0.5, file: file, line: line)
        XCTAssertLessThanOrEqual(toast.maxX, originally.maxX + 0.5, "left pane area only", file: file, line: line)
        let todayPane: NSView = try requireView("fred.today.pane", file: file, line: line)
        XCTAssertEqual(frameInSurface(todayPane), today, "Today keeps its height", file: file, line: line)
    }

    private func fireToastExpiry() {
        now = now.addingTimeInterval(5)
        fakeScheduler.activeAfter.filter { $0.interval == 5 }.forEach(fakeScheduler.fire)
        settle()
    }

    func testArchivingShowsAnUndoToastAtTheBottomOfTheInboxUntilTheStoreEndsIt() throws {
        let log = RequestLog(); let store = archiveStore(log)
        makeView(mailbox: try numberedInbox(20), archive: store)
        XCTAssertFalse(isShown(toastID), "nothing archived yet")
        let pane: NSView = try requireView("fred.inbox.pane")
        let original = frameInSurface(pane)
        let today = frameInSurface(try requireView("fred.today.pane"))

        _ = commit("m-1", store, log, subject: "Budget")
        settle()

        XCTAssertEqual(try shownText("fred.undo.toast.text"), "Archived \"Budget\" ·")
        XCTAssertEqual(try undoButton().title, "Undo")
        XCTAssertTrue(visible(try undoButton()))
        XCTAssertTrue(try toastView().superview === sut)
        try assertToast(below: pane, originally: original, today: today)

        _ = commit("m-2", store, log, subject: "Lunch")
        settle()
        XCTAssertEqual(try shownText("fred.undo.toast.text"), "Archived \"Lunch\" ·", "the newer archive replaces it")
        XCTAssertEqual(count(identifier: toastID, in: sut), 1)

        fireToastExpiry()
        XCTAssertFalse(isShown(toastID))
        XCTAssertEqual(frameInSurface(pane), original, "the pane gets its height back")
    }

    func testTheUndoToastShortensEveryLeftPaneAndSurvivesARefreshAndTabChanges() throws {
        let log = RequestLog(); let store = archiveStore(log)
        makeView(archive: store)
        sut.model = FredSurfaceModel(
            mailbox: try numberedInbox(3),
            sources: try decode([FredSourceStatus].self, json: #"[{"source":"mail","state":"live","has_data":true}]"#))
        sut.layoutSubtreeIfNeeded()
        let originals = leftPanes.map(frameInSurface)
        XCTAssertEqual(originals.count, 4, "precondition: needs, inbox, calendar, slack")
        let today = frameInSurface(try requireView("fred.today.pane"))

        _ = commit("m-1", store, log)
        settle()
        let first = try toastView()
        for (pane, original) in zip(leftPanes, originals) {
            try assertToast(below: pane, originally: original, today: today)
        }

        sut.refreshClock()
        sut.selectTab(.mail)
        sut.selectTab(.slack)
        settle()
        XCTAssertTrue(try toastView() === first)
        XCTAssertEqual(count(identifier: toastID, in: sut), 1)
        try assertToast(below: sut.slackTabView, originally: originals[3], today: today)
    }

    func testTheUndoToastIsShownOnlyByTheWindowThatArchived() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let inbox = try numberedInbox(3)
        let archiving = makeView(mailbox: inbox, archive: store)
        let archivingWindow = window
        let other = makeView(mailbox: inbox, archive: store)

        _ = commit("m-1", store, log, windowId: archiving.archiveWindowId)
        settle()
        archiving.layoutSubtreeIfNeeded()

        let shown = try XCTUnwrap(find(toastID, in: archiving))
        XCTAssertFalse(shown.isHidden)
        XCTAssertFalse(isShown(toastID), "the second window shows no toast")
        XCTAssertTrue(sut === other)
        withExtendedLifetime(archivingWindow) {}
    }

    func testAnArchiveNoticeTakesTheToastsPlaceOnlyInItsOwnWindow() throws {
        let log = RequestLog(); let store = archiveStore(log)
        makeView(mailbox: try numberedInbox(4), archive: store)
        let elsewhere = commit("m-3", store, log, windowId: "another-window")
        let older = commit("m-2", store, log)
        _ = commit("m-0", store, log)

        store.archiveOutcome(requestId: elsewhere, .server)
        settle()
        _ = try toastView()

        store.archiveOutcome(requestId: older, .server)
        settle()
        XCTAssertNotNil(store.toast)
        XCTAssertFalse(isShown(toastID), "the notice takes precedence")
        _ = try shownNotice()

        fireNoticeExpiry()
        _ = try toastView()
    }

    func testClickingUndoUndoesTheNewestArchiveExactlyOnce() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let verdict = human
        makeView(mailbox: try numberedInbox(4), archive: store, undoPermit: { _, _ in verdict })
        _ = commit("m-2", store, log)
        let newest = commit("m-1", store, log)
        settle()
        let button = try undoButton()

        button.performClick(nil)
        settle()
        XCTAssertEqual(log.undos, ["\(newest) m-1"])
        XCTAssertFalse(isShown(toastID))

        button.performClick(nil)
        settle()
        XCTAssertEqual(log.undos.count, 1)
    }

    func testARefusedGestureUndoesNothingAndLeavesTheToast() throws {
        let log = RequestLog(); let store = archiveStore(log)
        var asked: [NSEvent?] = []
        makeView(mailbox: try numberedInbox(3), archive: store, undoPermit: { event, _ in
            asked.append(event)
            return .refused(reason: .appControl)
        })
        _ = commit("m-1", store, log)
        settle()

        let event = GestureFixtures.key(in: try XCTUnwrap(window))
        sut.requestUndo(event)
        XCTAssertEqual(asked.count, 1)
        XCTAssertTrue(asked.first.flatMap { $0 } === event, "the gate judges the event that triggered the undo")

        try undoButton().performClick(nil)
        settle()
        XCTAssertEqual(asked.count, 2, "the button goes through the same gate")
        XCTAssertTrue(log.undos.isEmpty)
        _ = try toastView()
    }

    func testWithoutAnInjectedGateOnlyAFreshUserEventUndoes() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let view = makeView(mailbox: try numberedInbox(3), archive: store)
        let gestureWindow = GestureFixtures.offscreenWindow(size: NSSize(width: 900, height: 420))
        addTeardownBlock { @MainActor in gestureWindow.close() }
        gestureWindow.contentView = view
        _ = commit("m-1", store, log)
        settle()

        let stale = ProcessInfo.processInfo.systemUptime - 60
        sut.requestUndo(GestureFixtures.key(in: gestureWindow, timestamp: stale))
        settle()
        XCTAssertTrue(log.undos.isEmpty)
        _ = try toastView()

        sut.requestUndo(GestureFixtures.key(in: gestureWindow))
        settle()
        XCTAssertEqual(log.undos.count, 1)
    }

    func testThereIsNoUndoToastWithoutAStore() throws {
        makeView(mailbox: try numberedInbox(3))
        XCTAssertFalse(isShown(toastID))
    }

    // MARK: ⌘Z

    /// A surface in a key window, its gate replaced by `verdict`.
    private func commandZRig(_ store: FredArchiveStore,
                             verdict: HumanGestureVerdict = .human(sourcePid: nil, sourceState: nil),
                             asked: @escaping (NSEvent?) -> Void = { _ in }) throws -> ArchiveKeyWindow {
        makeView(mailbox: try numberedInbox(4), archive: store, undoPermit: { event, _ in
            asked(event)
            return verdict
        })
        return hostInKeyWindow()
    }

    private func commandZ(in w: NSWindow, _ modifiers: NSEvent.ModifierFlags = .command) -> NSEvent {
        NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: modifiers,
                         timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: w.windowNumber,
                         context: nil, characters: "z", charactersIgnoringModifiers: "z",
                         isARepeat: false, keyCode: 6)!
    }

    func testCommandZUndoesTheArchiveOnceEvenWithATextFieldFocused() throws {
        let log = RequestLog(); let store = archiveStore(log)
        var asked: [NSEvent?] = []
        let w = try commandZRig(store, asked: { asked.append($0) })
        let field = NSTextField(frame: NSRect(x: 0, y: 0, width: 100, height: 22))
        sut.addSubview(field)
        XCTAssertTrue(w.makeFirstResponder(field))
        let request = commit("m-1", store, log)
        settle()

        let event = commandZ(in: w)
        XCTAssertTrue(sut.performKeyEquivalent(with: event))
        settle()
        XCTAssertEqual(log.undos, ["\(request) m-1"])
        XCTAssertEqual(asked.count, 1)
        XCTAssertTrue(asked.first.flatMap { $0 } === event, "the gate judges the key press itself")

        XCTAssertFalse(sut.performKeyEquivalent(with: commandZ(in: w)), "the Edit menu gets the next one")
        settle()
        XCTAssertEqual(log.undos.count, 1)
    }

    func testCommandZIsLeftAloneWithoutALiveToastOfThisWindow() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let w = try commandZRig(store)
        func assertIgnored(_ why: String, line: UInt = #line) {
            XCTAssertFalse(sut.performKeyEquivalent(with: commandZ(in: w)), why, line: line)
            settle()
            XCTAssertEqual(log.undos, [], why, line: line)
        }

        assertIgnored("nothing archived")
        _ = commit("m-0", store, log, windowId: "another-window")
        settle()
        assertIgnored("another window's toast")
        _ = commit("m-1", store, log)
        settle()
        fireToastExpiry()
        assertIgnored("expired toast")

        _ = commit("m-2", store, log)
        settle()
        XCTAssertTrue(sut.performKeyEquivalent(with: commandZ(in: w)), "control: a live toast takes it")
    }

    func testCommandZIsLeftAloneUnlessItIsThisKeyWindowsPlainCommandZOnAVisibleToast() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let w = try commandZRig(store)
        let elsewhere = GestureFixtures.offscreenWindow()
        addTeardownBlock { @MainActor in elsewhere.close() }
        _ = commit("m-1", store, log)
        settle()
        func assertIgnored(_ event: NSEvent, _ why: String, line: UInt = #line) {
            XCTAssertFalse(sut.performKeyEquivalent(with: event), why, line: line)
            settle()
            XCTAssertEqual(log.undos, [], why, line: line)
        }

        assertIgnored(commandZ(in: w, [.command, .shift]), "⇧⌘Z is Redo")
        assertIgnored(commandZ(in: elsewhere), "a key press from another window")
        w.reportsKey = false
        assertIgnored(commandZ(in: w), "not the key window")
        w.reportsKey = true
        sut.isHidden = true
        assertIgnored(commandZ(in: w), "hidden surface")
        sut.isHidden = false
        sut.layoutSubtreeIfNeeded()

        XCTAssertTrue(sut.performKeyEquivalent(with: commandZ(in: w)), "control: the same toast takes plain ⌘Z")
    }

    func testARefusedCommandZUndoesNothingAndIsNotClaimed() throws {
        let log = RequestLog(); let store = archiveStore(log)
        var asked = 0
        let w = try commandZRig(store, verdict: .refused(reason: .appControl), asked: { _ in asked += 1 })
        _ = commit("m-1", store, log)
        settle()

        XCTAssertFalse(sut.performKeyEquivalent(with: commandZ(in: w)))
        settle()
        XCTAssertEqual(asked, 1, "the key goes through the undo gate")
        XCTAssertEqual(log.undos, [])
        _ = try toastView()
    }

    // MARK: Contrast (AC43)

    /// What was read back from one rendering of the surface with the toast up.
    private struct ToastPixels {
        var fill: NSColor
        /// The brightest pixel inside the text's frame and inside Undo's frame.
        var text: NSColor
        var undo: NSColor
        /// Pixels in each frame that stand clearly off the fill: the glyphs were really drawn.
        var textInk: Int
        var undoInk: Int
    }

    private func toastLuminance(_ color: NSColor) -> Double {
        let c = color.usingColorSpace(.sRGB) ?? color
        func linear(_ v: CGFloat) -> Double {
            let s = Double(v)
            return s <= 0.04045 ? s / 12.92 : pow((s + 0.055) / 1.055, 2.4)
        }
        return 0.2126 * linear(c.redComponent) + 0.7152 * linear(c.greenComponent) + 0.0722 * linear(c.blueComponent)
    }

    private func toastContrast(_ a: NSColor, _ b: NSColor) -> Double {
        let (la, lb) = (toastLuminance(a), toastLuminance(b))
        return (max(la, lb) + 0.05) / (min(la, lb) + 0.05)
    }

    /// `color` as this render path draws it: a layer-backed swatch, read back.
    private func renderedToastSwatch(_ color: CGColor) throws -> NSColor {
        let host = NSView(frame: NSRect(x: 0, y: 0, width: 20, height: 20))
        host.wantsLayer = true
        host.layer?.backgroundColor = color
        let rigWindow = NSWindow(contentRect: host.frame, styleMask: [.titled], backing: .buffered, defer: false)
        rigWindow.isReleasedWhenClosed = false
        rigWindow.contentView = host
        defer { rigWindow.contentView = nil }
        host.displayIfNeeded()
        let rep = try XCTUnwrap(host.bitmapImageRepForCachingDisplay(in: host.bounds))
        host.cacheDisplay(in: host.bounds, to: rep)
        return try XCTUnwrap(rep.colorAt(x: rep.pixelsWide / 2, y: rep.pixelsHigh / 2)?.usingColorSpace(.sRGB))
    }

    private func renderToast(keyWindow: Bool, file: StaticString = #filePath, line: UInt = #line) throws -> ToastPixels {
        let log = RequestLog(); let store = archiveStore(log)
        let view = makeView(mailbox: try numberedInbox(3), archive: store)
        let rigWindow = FredToastRigWindow(contentRect: NSRect(x: 0, y: 0, width: 900, height: 420),
                                           styleMask: [.titled], backing: .buffered, defer: false)
        rigWindow.pretendsToBeKey = keyWindow
        rigWindow.isReleasedWhenClosed = false
        window?.contentView = nil
        rigWindow.contentView = view
        window = rigWindow
        XCTAssertEqual(rigWindow.isKeyWindow, keyWindow, file: file, line: line)

        _ = commit("m-1", store, log, subject: "Budget")
        settle()
        view.layoutSubtreeIfNeeded()
        view.displayIfNeeded()

        let toast = try toastView(file: file, line: line)
        let text: NSTextField = try requireView("fred.undo.toast.text", file: file, line: line)
        let button = try undoButton()

        let rep = try XCTUnwrap(view.bitmapImageRepForCachingDisplay(in: view.bounds))
        view.cacheDisplay(in: view.bounds, to: rep)
        let scale = CGFloat(rep.pixelsWide) / view.bounds.width

        func pixels(in r: NSRect) -> [NSColor] {
            let top = view.isFlipped ? r.minY : view.bounds.height - r.maxY
            let xs = Int((r.minX * scale).rounded(.up)) ..< Int((r.maxX * scale).rounded(.down))
            let ys = Int((top * scale).rounded(.up)) ..< Int(((top + r.height) * scale).rounded(.down))
            var out: [NSColor] = []
            for y in ys where y >= 0 && y < rep.pixelsHigh {
                for x in xs where x >= 0 && x < rep.pixelsWide {
                    if let c = rep.colorAt(x: x, y: y)?.usingColorSpace(.sRGB) { out.append(c) }
                }
            }
            return out
        }

        let toastRect = toast.convert(toast.bounds, to: view)
        let textRect = text.convert(text.bounds, to: view)
        let undoRect = button.convert(button.bounds, to: view)
        XCTAssertTrue(toastRect.contains(textRect), "the text is inside the toast", file: file, line: line)
        XCTAssertTrue(toastRect.contains(undoRect), "Undo is inside the toast", file: file, line: line)
        XCTAssertLessThanOrEqual(textRect.maxX, undoRect.minX, "the two are measured apart", file: file, line: line)

        // Bare fill: the stretch of the toast after Undo. It has to be one flat colour.
        let bare = NSRect(x: undoRect.maxX + 6, y: toastRect.minY + 4,
                          width: toastRect.maxX - undoRect.maxX - 12, height: toastRect.height - 8)
        let barePixels = pixels(in: bare).sorted { toastLuminance($0) < toastLuminance($1) }
        let darkest = try XCTUnwrap(barePixels.first, "no bare fill to sample", file: file, line: line)
        let lightest = try XCTUnwrap(barePixels.last, file: file, line: line)
        XCTAssertEqual(toastContrast(darkest, lightest), 1.0, accuracy: 0.02,
                       "the sampled fill is flat", file: file, line: line)
        let fill = barePixels[barePixels.count / 2]

        // The fill is opaque, and what is on screen is that colour: nothing washes over or shows through it.
        let declared = try XCTUnwrap(toast.layer?.backgroundColor, "the toast has its own fill", file: file, line: line)
        XCTAssertEqual(declared.alpha, 1, "the toast's fill is opaque", file: file, line: line)
        XCTAssertEqual(toastContrast(fill, try renderedToastSwatch(declared)), 1.0, accuracy: 0.05,
                       "the sampled pixels are the toast's fill", file: file, line: line)

        let textPixels = pixels(in: textRect)
        let undoPixels = pixels(in: undoRect)
        return ToastPixels(
            fill: fill,
            text: try XCTUnwrap(textPixels.max { toastLuminance($0) < toastLuminance($1) }, file: file, line: line),
            undo: try XCTUnwrap(undoPixels.max { toastLuminance($0) < toastLuminance($1) }, file: file, line: line),
            textInk: textPixels.filter { toastContrast($0, fill) >= 3 }.count,
            undoInk: undoPixels.filter { toastContrast($0, fill) >= 3 }.count)
    }

    func testTheUndoToastTextAndUndoLabelContrastWithItsFillInKeyAndNonKeyWindows() throws {
        let previousAppearance = NSApplication.shared.appearance
        defer { NSApplication.shared.appearance = previousAppearance }
        AppAppearance.apply(to: NSApplication.shared)

        let key = try renderToast(keyWindow: true)
        let nonKey = try renderToast(keyWindow: false)

        for (state, m) in [("key", key), ("non-key", nonKey)] {
            let textRatio = toastContrast(m.text, m.fill)
            let undoRatio = toastContrast(m.undo, m.fill)
            print("[AC43 \(state)] text \(textRatio):1 (\(m.textInk) px) undo \(undoRatio):1 (\(m.undoInk) px)")
            XCTAssertGreaterThan(m.textInk, 20, "\(state): the text was not drawn")
            XCTAssertGreaterThan(m.undoInk, 10, "\(state): the Undo label was not drawn")
            XCTAssertGreaterThan(toastLuminance(m.text), toastLuminance(m.fill), "\(state): light text on the fill")
            XCTAssertGreaterThan(toastLuminance(m.undo), toastLuminance(m.fill), "\(state): light Undo on the fill")
            XCTAssertGreaterThanOrEqual(textRatio, 4.5, "\(state): toast text")
            XCTAssertGreaterThanOrEqual(undoRatio, 4.5, "\(state): Undo label")
        }

        XCTAssertEqual(toastContrast(key.fill, nonKey.fill), 1.0, accuracy: 0.05, "the fill does not change")
        XCTAssertEqual(toastContrast(key.text, nonKey.text), 1.0, accuracy: 0.05, "the text does not dim")
        XCTAssertEqual(toastContrast(key.undo, nonKey.undo), 1.0, accuracy: 0.05, "Undo does not dim")
    }
}

/// A window that reports whichever key state a rendering test asks for.
private final class FredToastRigWindow: NSWindow {
    var pretendsToBeKey = false
    override var isKeyWindow: Bool { pretendsToBeKey }
}

// MARK: - Archive request and ⌃⌘A
//
// What a person's archive request does: `requestArchive` (every surface's path) and the ⌃⌘A shortcut. The store
// is real and only its senders are stand-ins, so "nothing sent" means nothing reached the daemon. Most tests
// replace `archivePermit`; the ones that say "real gate" leave the default `HumanGesture` check in place.

@MainActor
extension FredSurfaceViewTests {

    private final class ArchiveLog {
        var sent: [(messageId: String, origin: FredArchiveOrigin)] = []
        var ids: [String] { sent.map(\.messageId) }
        var origins: [FredArchiveOrigin] { sent.map(\.origin) }
        var consents = 0
    }

    /// A window whose key state the test chooses, so the shortcut's key-window check can pass or fail.
    fileprivate final class ArchiveKeyWindow: NSWindow {
        var reportsKey = true
        override var isKeyWindow: Bool { reportsKey }
    }

    private func recordingStore(_ log: ArchiveLog,
                                _ availability: FredArchiveStoreAvailability = .ready) -> FredArchiveStore {
        let clock = self.clock
        let timers = fakeScheduler.scheduler
        let store = FredArchiveStore(
            clock: { clock.now },
            after: { interval, action in timers.after(interval) { MainActor.assumeIsolated { action() } } },
            sendArchive: { _, messageId, origin, _ in log.sent.append((messageId, origin)); return true },
            sendUndo: { _, _ in true })
        store.setAvailability(availability)
        return store
    }

    /// Move `sut` into an off-screen window with a window number that reports being key.
    private func hostInKeyWindow() -> ArchiveKeyWindow {
        let w = ArchiveKeyWindow(contentRect: NSRect(x: 0, y: 0, width: 900, height: 420),
                                 styleMask: .borderless, backing: .buffered, defer: false)
        w.isReleasedWhenClosed = false
        w.animationBehavior = .none
        w.setFrameOrigin(NSPoint(x: -30000, y: -30000))
        window?.contentView = nil
        w.contentView = sut
        w.orderFrontRegardless()
        RunLoop.current.run(until: Date().addingTimeInterval(0.05))
        sut.layoutSubtreeIfNeeded()
        window = w
        addTeardownBlock { @MainActor in w.close() }
        return w
    }

    private func allowEveryGesture() {
        sut.archivePermit = { _, _, _ in .human(sourcePid: nil, sourceState: nil) }
    }

    /// Two Outlook messages (`m-0`, `m-1`) and one event, with a loaded store, in a key window.
    private func archiveRig(_ log: ArchiveLog, availability: FredArchiveStoreAvailability = .ready,
                            link: Link = .standard, isConnected: Bool = true,
                            realGate: Bool = false) throws -> ArchiveKeyWindow {
        let fake = DetailFake()
        fake.detailResult = { [self] id in .success(try! (id.hasPrefix("mail:") ? mailDetail(id: id) : eventDetail(id: id))) }
        makeView(mailbox: try mailbox(items: [Mail(from: "Alice", subject: "first", ago: 60, link: link),
                                              Mail(from: "Bob", subject: "second", ago: 120, link: link)]),
                 calendar: try calendar(events: [engSync]),
                 isConnected: isConnected,
                 detail: fake.actions,
                 archive: recordingStore(log, availability))
        let w = hostInKeyWindow()
        sut.onArchiveNeedsConsent = { log.consents += 1 }
        if !realGate { allowEveryGesture() }
        return w
    }

    private func focus(_ identifier: String, in root: NSView? = nil,
                       file: StaticString = #filePath, line: UInt = #line) throws {
        let view: NSView = try requireView(identifier, in: root, file: file, line: line)
        XCTAssertTrue(try XCTUnwrap(view.window).makeFirstResponder(view), "could not focus \(identifier)",
                      file: file, line: line)
    }

    /// ⌃⌘A as AppKit delivers it.
    private func archiveKey(in w: NSWindow, type: NSEvent.EventType = .keyDown,
                            modifiers: NSEvent.ModifierFlags = [.control, .command],
                            character: String = "a", isARepeat: Bool = false,
                            timestamp: TimeInterval = ProcessInfo.processInfo.systemUptime) -> NSEvent {
        NSEvent.keyEvent(with: type, location: .zero, modifierFlags: modifiers, timestamp: timestamp,
                         windowNumber: w.windowNumber, context: nil,
                         characters: "\u{1}", charactersIgnoringModifiers: character,
                         isARepeat: isARepeat, keyCode: 0)!
    }

    private func press(_ event: NSEvent) {
        _ = sut.performKeyEquivalent(with: event)
    }

    // MARK: Shortcut targets

    func testControlCommandAInTheInboxTableArchivesTheSelectedMessageAsAKeyboardArchive() throws {
        let log = ArchiveLog()
        let w = try archiveRig(log)
        var judged: [(NSEvent?, FredArchiveOrigin)] = []
        sut.archivePermit = { event, _, origin in
            judged.append((event, origin))
            return .human(sourcePid: nil, sourceState: nil)
        }
        sut.selectInboxRow(1)
        try focus(inboxTable)

        let event = archiveKey(in: w)
        press(event)

        XCTAssertEqual(log.ids, ["m-1"])
        XCTAssertEqual(log.origins, [.keyboard])
        XCTAssertEqual(judged.count, 1)
        XCTAssertTrue(judged.first?.0 === event, "the key press itself is what gets judged")
        XCTAssertEqual(judged.first?.1, .keyboard)
    }

    func testAPersonsControlCommandAPassesTheRealGate() throws {
        let log = ArchiveLog()
        let w = try archiveRig(log, realGate: true)
        sut.selectInboxRow(0)
        try focus(inboxTable)
        press(archiveKey(in: w))
        XCTAssertEqual(log.ids, ["m-0"])
    }

    func testControlCommandAFromTheDetailArchivesTheOpenMessage() throws {
        let log = ArchiveLog()
        let w = try archiveRig(log)
        sut.selectInboxRow(1)
        try focus("fred.detail.body", in: try XCTUnwrap(sut.detailView))
        press(archiveKey(in: w))
        XCTAssertEqual(log.ids, ["m-1"])
        XCTAssertEqual(log.origins, [.keyboard])
    }

    func testControlCommandAWhileEditingTheAskFredPromptArchivesTheOpenMessage() throws {
        let log = ArchiveLog()
        let w = try archiveRig(log)
        sut.selectInboxRow(0)
        let detail = try XCTUnwrap(sut.detailView)
        detail.beginSeed()
        try focus("fred.detail.prompt", in: detail)
        press(archiveKey(in: w))
        XCTAssertEqual(log.ids, ["m-0"])
    }

    func testControlCommandAInTheDetailOpenedFromANeedsYouRowArchivesThatMessage() throws {
        let log = ArchiveLog()
        let w = try archiveRig(log)
        sut.model = FredSurfaceModel(
            mailbox: sut.model.mailbox,
            needsYou: FredNeedsYouSnapshot(rows: [NeedsYouRow(id: "mail:m-1", source: .mail, kind: .unreadMail,
                                                              title: "second")],
                                           count: 1, summary: .hasItems))
        sut.layoutSubtreeIfNeeded()
        sut.selectNeedsYouRow(0)
        try focus("fred.detail.body", in: try XCTUnwrap(sut.detailView, "precondition: the message is open"))
        press(archiveKey(in: w))
        XCTAssertEqual(log.ids, ["m-1"])
    }

    func testControlCommandAWithNoInboxSelectionDoesNothing() throws {
        let log = ArchiveLog()
        let w = try archiveRig(log)
        try focus(inboxTable)
        press(archiveKey(in: w))
        XCTAssertEqual(log.ids, [])
    }

    func testControlCommandAWithFocusInTodayDoesNothingEvenThoughAMessageIsOpen() throws {
        let log = ArchiveLog()
        let w = try archiveRig(log)
        sut.selectInboxRow(0)
        try focus(todayTable)
        press(archiveKey(in: w))
        XCTAssertEqual(log.ids, [])
    }

    func testControlCommandAWithFocusOnTheWindowItselfDoesNothing() throws {
        let log = ArchiveLog()
        let w = try archiveRig(log)
        sut.selectInboxRow(0)
        w.makeFirstResponder(nil)
        press(archiveKey(in: w))
        XCTAssertEqual(log.ids, [])
    }

    func testControlCommandADoesNothingWhileAnotherTabHidesTheInbox() throws {
        let log = ArchiveLog()
        let w = try archiveRig(log)
        sut.model = FredSurfaceModel(
            mailbox: sut.model.mailbox,
            sources: try decode([FredSourceStatus].self, json: #"[{"source":"mail","state":"live","has_data":true}]"#))
        sut.selectTab(.mail)
        sut.layoutSubtreeIfNeeded()
        sut.selectInboxRow(0)
        try focus(inboxTable)
        sut.selectTab(.calendar)
        sut.layoutSubtreeIfNeeded()
        press(archiveKey(in: w))
        XCTAssertEqual(log.ids, [])
    }

    func testControlCommandAInAnEventDetailDoesNothing() throws {
        let log = ArchiveLog()
        let w = try archiveRig(log)
        sut.selectTodayRow(0)
        try focus("fred.detail.body", in: try XCTUnwrap(sut.detailView))
        press(archiveKey(in: w))
        XCTAssertEqual(log.ids, [])
        XCTAssertEqual(log.consents, 0)
    }

    // MARK: Which key presses count

    func testOnlyAFreshPressOfExactlyControlCommandAArchives() throws {
        let log = ArchiveLog()
        let w = try archiveRig(log)
        sut.selectInboxRow(0)
        try focus(inboxTable)

        let ignored: [(String, NSEvent)] = [
            ("command only", archiveKey(in: w, modifiers: [.command])),
            ("control only", archiveKey(in: w, modifiers: [.control])),
            ("plus shift", archiveKey(in: w, modifiers: [.control, .command, .shift])),
            ("plus option", archiveKey(in: w, modifiers: [.control, .command, .option])),
            ("another letter", archiveKey(in: w, character: "b")),
            ("key repeat", archiveKey(in: w, isARepeat: true)),
            ("key up", archiveKey(in: w, type: .keyUp)),
        ]
        for (name, event) in ignored {
            press(event)
            XCTAssertEqual(log.ids, [], name)
        }
    }

    func testCapsLockFunctionAndKeypadFlagsDoNotStopControlCommandA() throws {
        let log = ArchiveLog()
        let w = try archiveRig(log)
        sut.selectInboxRow(0)
        try focus(inboxTable)
        press(archiveKey(in: w, modifiers: [.control, .command, .capsLock, .function, .numericPad]))
        XCTAssertEqual(log.ids, ["m-0"])
    }

    func testControlCommandADoesNothingUnlessItsOwnWindowIsKeyAndReceivedIt() throws {
        let log = ArchiveLog()
        let w = try archiveRig(log)
        sut.selectInboxRow(0)
        try focus(inboxTable)

        w.reportsKey = false
        press(archiveKey(in: w))
        XCTAssertEqual(log.ids, [], "window not key")

        w.reportsKey = true
        let other = GestureFixtures.offscreenWindow()
        addTeardownBlock { @MainActor in other.close() }
        press(archiveKey(in: other))
        XCTAssertEqual(log.ids, [], "another window's key press")
    }

    // MARK: Availability

    func testArchiveIsOfferedOnlyForOutlookMailWithAStoreAndAConnection() throws {
        func availability() throws -> FredArchiveAvailability {
            sut.archiveAvailability(for: try XCTUnwrap(sut.model.mailbox?.items.first))
        }
        makeView(mailbox: try numberedInbox(1))
        XCTAssertEqual(try availability(), .notOffered, "no store")

        for (name, link) in [("Gmail", Link.custom("https://mail.google.com/mail/u/0/#inbox/1")), ("no link", .absent)] {
            makeView(mailbox: try mailbox(items: [Mail(from: "a", subject: "s", link: link)]),
                     isConnected: false, archive: recordingStore(ArchiveLog(), .needsConsent))
            XCTAssertEqual(try availability(), .notOffered, "\(name): not offered comes first")
        }

        let cases: [(Bool, FredArchiveStoreAvailability, FredArchiveAvailability)] = [
            (true, .ready, .available),
            (true, .needsConsent, .needsConsent),
            (true, .disconnected, .disconnected),
            (false, .ready, .disconnected),
            (false, .needsConsent, .disconnected),
        ]
        for (connected, state, expected) in cases {
            makeView(mailbox: try numberedInbox(1), isConnected: connected,
                     archive: recordingStore(ArchiveLog(), state))
            XCTAssertEqual(try availability(), expected, "connected \(connected), store \(state)")
        }
    }

    func testAGmailMessageCannotBeArchived() throws {
        let log = ArchiveLog()
        let w = try archiveRig(log, availability: .needsConsent,
                               link: .custom("https://mail.google.com/mail/u/0/#inbox/1"))
        sut.selectInboxRow(0)
        try focus(inboxTable)
        press(archiveKey(in: w))
        sut.requestArchive(messageId: "m-0", origin: .menu, event: nil, control: sut)
        XCTAssertEqual(log.ids, [])
        XCTAssertEqual(log.consents, 0)
    }

    func testNothingIsSentOrAskedWhileDisconnected() throws {
        let setups: [(String, Bool, FredArchiveStoreAvailability)] = [
            ("app disconnected", false, .ready),
            ("store disconnected", true, .disconnected),
        ]
        for (name, connected, state) in setups {
            let log = ArchiveLog()
            let w = try archiveRig(log, availability: state, isConnected: connected)
            sut.selectInboxRow(0)
            try focus(inboxTable)
            press(archiveKey(in: w))
            sut.requestArchive(messageId: "m-0", origin: .swipe, event: nil, control: sut)
            XCTAssertEqual(log.ids, [], name)
            XCTAssertEqual(log.consents, 0, name)
        }
    }

    func testWithoutAStoreControlCommandADoesNothing() throws {
        makeView(mailbox: try numberedInbox(2))
        let w = hostInKeyWindow()
        var consents = 0
        sut.onArchiveNeedsConsent = { consents += 1 }
        allowEveryGesture()
        sut.selectInboxRow(0)
        try focus(inboxTable)
        press(archiveKey(in: w))
        sut.requestArchive(messageId: "m-0", origin: .detail, event: nil, control: sut)
        XCTAssertEqual(consents, 0)
    }

    func testWithoutPermissionAPersonIsAskedForItOnceAndNothingIsSentNowOrLater() throws {
        let log = ArchiveLog()
        let store = recordingStore(log, .needsConsent)
        makeView(mailbox: try numberedInbox(2), archive: store)
        let w = hostInKeyWindow()
        sut.onArchiveNeedsConsent = { log.consents += 1 }
        allowEveryGesture()
        sut.selectInboxRow(0)
        try focus(inboxTable)

        press(archiveKey(in: w))
        XCTAssertEqual(log.consents, 1)
        XCTAssertEqual(log.ids, [])

        store.setAvailability(.ready)
        flushMain()
        XCTAssertEqual(log.ids, [], "the request is not queued")
    }

    func testARefusedGestureNeitherArchivesNorAsksForPermission() throws {
        for state in [FredArchiveStoreAvailability.ready, .needsConsent] {
            let log = ArchiveLog()
            let w = try archiveRig(log, availability: state)
            sut.archivePermit = { _, _, _ in .refused(reason: .appControl) }
            sut.selectInboxRow(0)
            try focus(inboxTable)
            press(archiveKey(in: w))
            sut.requestArchive(messageId: "m-0", origin: .swipe, event: nil, control: sut)
            XCTAssertEqual(log.ids, [], "\(state)")
            XCTAssertEqual(log.consents, 0, "\(state)")
        }
    }

    // MARK: requestArchive

    func testRequestArchiveSendsTheNamedMessageWithItsOrigin() throws {
        for origin in [FredArchiveOrigin.swipe, .menu, .detail, .accessibility] {
            let log = ArchiveLog()
            _ = try archiveRig(log)
            sut.requestArchive(messageId: "m-1", origin: origin, event: nil, control: sut)
            XCTAssertEqual(log.ids, ["m-1"], "\(origin)")
            XCTAssertEqual(log.origins, [origin])
        }
    }

    func testRequestArchiveForAMessageThatIsNotListedDoesNothing() throws {
        let log = ArchiveLog()
        _ = try archiveRig(log, availability: .needsConsent)
        sut.requestArchive(messageId: "gone", origin: .swipe, event: nil, control: sut)
        XCTAssertEqual(log.ids, [])
        XCTAssertEqual(log.consents, 0)
    }

    // MARK: The real gate

    func testTheRealGateRefusesAppControlAndStaleInput() throws {
        for state in [FredArchiveStoreAvailability.ready, .needsConsent] {
            let log = ArchiveLog()
            let w = try archiveRig(log, availability: state, realGate: true)
            sut.selectInboxRow(0)
            try focus(inboxTable)
            let button = GestureFixtures.control(in: w)

            let stamped = SyntheticInputGate.stamped(archiveKey(in: w))
            XCTAssertTrue(SyntheticInputGate.isSynthetic(stamped), "harness: app-control stamped it")
            let stale = archiveKey(in: w, timestamp: ProcessInfo.processInfo.systemUptime - 10)
            press(stamped)
            press(stale)
            for event in [stamped, stale, try RunEvents.appControl(in: w), RunEvents.stale(in: w)] {
                sut.requestArchive(messageId: "m-0", origin: .detail, event: event, control: button)
            }

            XCTAssertEqual(log.ids, [], "\(state)")
            XCTAssertEqual(log.consents, 0, "\(state)")
        }
    }

    func testTheRealGateAcceptsARightButtonReleaseOnlyAsAContextMenuPick() throws {
        let log = ArchiveLog()
        let w = try archiveRig(log, realGate: true)
        let button = GestureFixtures.control(in: w)

        for origin in [FredArchiveOrigin.detail, .swipe, .keyboard] {
            sut.requestArchive(messageId: "m-0", origin: origin,
                               event: GestureFixtures.mouse(.rightMouseUp, in: w), control: button)
            XCTAssertEqual(log.ids, [], "\(origin)")
        }
        sut.requestArchive(messageId: "m-0", origin: .menu,
                           event: GestureFixtures.mouse(.rightMouseUp, in: w), control: button)
        XCTAssertEqual(log.ids, ["m-0"])
    }

    // MARK: The detail's Archive button

    /// An Outlook message (`m-0`), a Gmail message (`m-1`) and one event, nothing selected, every gesture allowed.
    private func detailButtonRig(_ log: ArchiveLog,
                                 _ availability: FredArchiveStoreAvailability = .ready)
        throws -> (store: FredArchiveStore, fake: DetailFake) {
        let fake = DetailFake()
        fake.detailResult = { [self] id in .success(try! (id.hasPrefix("mail:") ? mailDetail(id: id) : eventDetail(id: id))) }
        let store = recordingStore(log, availability)
        let gmail = Link.custom("https://mail.google.com/mail/u/0/#inbox/1")
        makeView(mailbox: try mailbox(items: [Mail(from: "Alice", subject: "first", ago: 60),
                                              Mail(from: "Bob", subject: "second", ago: 120, link: gmail)]),
                 calendar: try calendar(events: [engSync]),
                 detail: fake.actions,
                 archive: store)
        sut.onArchiveNeedsConsent = { log.consents += 1 }
        allowEveryGesture()
        settle()
        return (store, fake)
    }

    private func detailArchiveButton(file: StaticString = #filePath, line: UInt = #line) throws -> NSButton {
        let detail = try XCTUnwrap(sut.detailView, "no detail is open", file: file, line: line)
        return try requireView("fred.detail.archive", in: detail, file: file, line: line)
    }

    private func assertArchiveButtonOffered(enabled: Bool, _ why: String = "",
                                            file: StaticString = #filePath, line: UInt = #line) throws {
        let button = try detailArchiveButton(file: file, line: line)
        XCTAssertFalse(button.isHidden, "shown \(why)", file: file, line: line)
        XCTAssertEqual(button.isEnabled, enabled, "enabled \(why)", file: file, line: line)
    }

    private func setConnected(_ isConnected: Bool) {
        sut.model = FredSurfaceModel(mailbox: sut.model.mailbox, calendar: sut.model.calendar, isConnected: isConnected)
        settle()
    }

    func testPressingTheDetailsArchiveButtonArchivesTheShownMessageAsADetailArchive() throws {
        let log = ArchiveLog()
        _ = try detailButtonRig(log)
        var judged: [(event: NSEvent?, control: NSView, origin: FredArchiveOrigin)] = []
        sut.archivePermit = { event, control, origin in
            judged.append((event, control, origin))
            return .human(sourcePid: nil, sourceState: nil)
        }
        sut.selectInboxRow(0)
        try assertArchiveButtonOffered(enabled: true, "as soon as the message is opened")
        let button = try detailArchiveButton()

        // Give the app a current event, as a real click would.
        let app = NSApplication.shared
        app.postEvent(GestureFixtures.mouse(.leftMouseUp, in: try XCTUnwrap(window)), atStart: true)
        XCTAssertNotNil(app.nextEvent(matching: .leftMouseUp, until: Date().addingTimeInterval(1),
                                        inMode: .default, dequeue: true))
        let current = try XCTUnwrap(app.currentEvent)
        button.performClick(nil)

        XCTAssertEqual(log.ids, ["m-0"])
        XCTAssertEqual(log.origins, [.detail])
        XCTAssertEqual(judged.count, 1)
        XCTAssertTrue(judged.first?.event === current, "the app's current event is what gets judged")
        XCTAssertTrue(judged.first?.control === button, "the button is the control that gets judged")
        XCTAssertEqual(judged.first?.origin, .detail)
    }

    func testPressingTheDetailsArchiveButtonWithoutPermissionAsksForItAndArchivesNothing() throws {
        let log = ArchiveLog()
        _ = try detailButtonRig(log, .needsConsent)
        sut.selectInboxRow(0)
        try assertArchiveButtonOffered(enabled: true)
        try detailArchiveButton().performClick(nil)
        XCTAssertEqual(log.consents, 1)
        XCTAssertEqual(log.ids, [])
    }

    func testTheArchiveButtonIsDisabledWhileTheAppIsDisconnected() throws {
        let log = ArchiveLog()
        _ = try detailButtonRig(log)
        sut.selectInboxRow(0)

        setConnected(false)
        try assertArchiveButtonOffered(enabled: false, "after the connection is lost")
        try detailArchiveButton().performClick(nil)
        XCTAssertEqual(log.ids, [])

        setConnected(true)
        try assertArchiveButtonOffered(enabled: true, "after reconnecting")

        setConnected(false)
        sut.selectTodayRow(0)
        sut.selectInboxRow(0)
        try assertArchiveButtonOffered(enabled: false, "for a message opened while disconnected")
    }

    func testTheArchiveButtonFollowsTheStoresAvailabilityWhileTheSameMessageStaysOpen() throws {
        let log = ArchiveLog()
        let (store, _) = try detailButtonRig(log)
        sut.selectInboxRow(0)

        store.setAvailability(.disconnected)
        settle()
        try assertArchiveButtonOffered(enabled: false, "store disconnected")

        store.setAvailability(.needsConsent)
        settle()
        try assertArchiveButtonOffered(enabled: true, "needs consent")
        XCTAssertEqual(try detailArchiveButton().toolTip, "Needs permission to change your mailbox")

        store.setAvailability(.ready)
        settle()
        try assertArchiveButtonOffered(enabled: true, "ready again")
        XCTAssertEqual(try detailArchiveButton().toolTip, "Archive (\u{2303}\u{2318}A)")
    }

    func testAnAvailabilityChangeKeepsTheOpenDetailAndThePromptBeingEdited() throws {
        let log = ArchiveLog()
        let (store, fake) = try detailButtonRig(log)
        sut.selectInboxRow(0)
        let detail = try XCTUnwrap(sut.detailView)
        detail.beginSeed()
        detail.promptText = "my edited prompt"

        setConnected(false)
        try assertArchiveButtonOffered(enabled: false)
        setConnected(true)
        store.setAvailability(.disconnected)
        settle()
        try assertArchiveButtonOffered(enabled: false)

        XCTAssertTrue(sut.detailView === detail)
        XCTAssertTrue(detail.isConfirming)
        XCTAssertEqual(detail.promptText, "my edited prompt")
        XCTAssertEqual(detail.displayedBody, "Hello Bob,\nNumbers attached.")
        XCTAssertEqual(fake.requested, ["mail:m-0"])
    }

    func testOnlyAnOutlookMessagesDetailShowsTheArchiveButton() throws {
        let log = ArchiveLog()
        let (store, _) = try detailButtonRig(log)
        sut.selectInboxRow(0)
        try assertArchiveButtonOffered(enabled: true, "Outlook mail")

        for (name, open) in [("Gmail", { self.sut.selectInboxRow(1) }), ("event", { self.sut.selectTodayRow(0) })] {
            open()
            XCTAssertTrue(try detailArchiveButton().isHidden, name)
            store.setAvailability(.needsConsent)
            settle()
            XCTAssertTrue(try detailArchiveButton().isHidden, "\(name), after the permission changed")
            setConnected(false)
            XCTAssertTrue(try detailArchiveButton().isHidden, "\(name), disconnected")
            setConnected(true)
            store.setAvailability(.ready)
            settle()
        }
    }

    func testAMessageOpenedFromANeedsYouRowOffersTheArchiveButton() throws {
        let log = ArchiveLog()
        _ = try detailButtonRig(log)
        sut.model = FredSurfaceModel(
            mailbox: sut.model.mailbox,
            needsYou: FredNeedsYouSnapshot(rows: [NeedsYouRow(id: "mail:m-0", source: .mail, kind: .unreadMail,
                                                              title: "first")],
                                           count: 1, summary: .hasItems))
        settle()
        sut.selectNeedsYouRow(0)

        try assertArchiveButtonOffered(enabled: true, "with no Inbox row selected")
        try detailArchiveButton().performClick(nil)
        XCTAssertEqual(log.ids, ["m-0"])
    }
}

// MARK: - Inbox context menu
//
// Right-clicking an Inbox row offers "Archive" for that row. Tests stand in for the right click with
// `clickedRowOverride`, open the menu through its delegate and choose from it as AppKit would.

@MainActor
extension FredSurfaceViewTests {

    /// Right-click `row` of the Inbox (-1 is empty space) and return the menu as it would be shown.
    @discardableResult
    private func openInboxMenu(onRow row: Int, file: StaticString = #filePath, line: UInt = #line) throws -> NSMenu {
        let table: FredTable = try requireView(inboxTable, file: file, line: line)
        let menu = try XCTUnwrap(table.menu, "the Inbox table has no context menu", file: file, line: line)
        table.clickedRowOverride = row
        menu.delegate?.menuNeedsUpdate?(menu)
        return menu
    }

    private func onlyItem(_ menu: NSMenu, file: StaticString = #filePath, line: UInt = #line) throws -> NSMenuItem {
        XCTAssertEqual(menu.items.map(\.title), ["Archive"], file: file, line: line)
        return try XCTUnwrap(menu.items.first, file: file, line: line)
    }

    func testRightClickingAnInboxRowOffersArchiveWithItsShortcut() throws {
        _ = try archiveRig(ArchiveLog())

        let menu = try openInboxMenu(onRow: 0)

        let item = try onlyItem(menu)
        XCTAssertTrue(item.isEnabled)
        XCTAssertFalse(menu.autoenablesItems)
        XCTAssertEqual(item.keyEquivalent, "a")
        XCTAssertEqual(item.keyEquivalentModifierMask, [.control, .command])
    }

    func testArchiveFromTheMenuArchivesTheClickedRowNotTheSelectedOneAndLeavesSelectionAndDetailAlone() throws {
        let log = ArchiveLog()
        _ = try archiveRig(log)
        sut.selectInboxRow(0)
        let detail = try XCTUnwrap(sut.detailView)
        let table: NSTableView = try requireView(inboxTable)

        let menu = try openInboxMenu(onRow: 1)
        XCTAssertEqual(table.selectedRow, 0, "opening the menu does not move the selection")
        XCTAssertTrue(sut.detailView === detail, "opening the menu does not change the detail")
        XCTAssertEqual(log.ids, [], "opening the menu archives nothing")

        menu.performActionForItem(at: 0)

        XCTAssertEqual(log.ids, ["m-1"])
        XCTAssertEqual(log.origins, [.menu])
    }

    func testRightClickingARowWithNothingSelectedOpensNoDetail() throws {
        let log = ArchiveLog()
        _ = try archiveRig(log)
        let table: NSTableView = try requireView(inboxTable)

        let menu = try openInboxMenu(onRow: 1)

        XCTAssertEqual(table.selectedRow, -1)
        XCTAssertNil(sut.detailView)
        menu.performActionForItem(at: 0)
        XCTAssertEqual(log.ids, ["m-1"])
    }

    func testTheMenuArchivesTheMessageThatWasClickedEvenIfTheListChangesBeforeTheChoice() throws {
        let log = ArchiveLog()
        _ = try archiveRig(log)
        let menu = try openInboxMenu(onRow: 1)

        sut.model = FredSurfaceModel(
            mailbox: try mailbox(items: [Mail(from: "Carol", subject: "newest", ago: 10, id: "m-new"),
                                         Mail(from: "Alice", subject: "first", ago: 60, id: "m-0"),
                                         Mail(from: "Bob", subject: "second", ago: 120, id: "m-1")]),
            calendar: sut.model.calendar)
        settle()
        menu.performActionForItem(at: 0)

        XCTAssertEqual(log.ids, ["m-1"])
    }

    func testChoosingArchiveIsJudgedAsAMenuPickOfTheAppsCurrentEventOnTheInboxTable() throws {
        let log = ArchiveLog()
        let w = try archiveRig(log)
        var judged: [(event: NSEvent?, control: NSView, origin: FredArchiveOrigin)] = []
        sut.archivePermit = { event, control, origin in
            judged.append((event, control, origin))
            return .human(sourcePid: nil, sourceState: nil)
        }
        let table: NSTableView = try requireView(inboxTable)
        let menu = try openInboxMenu(onRow: 1)

        // Give the app a current event, as releasing the mouse over the item would.
        let app = NSApplication.shared
        app.postEvent(GestureFixtures.mouse(.rightMouseUp, in: w), atStart: true)
        XCTAssertNotNil(app.nextEvent(matching: .rightMouseUp, until: Date().addingTimeInterval(1),
                                      inMode: .default, dequeue: true))
        let current = try XCTUnwrap(app.currentEvent)
        menu.performActionForItem(at: 0)

        XCTAssertEqual(judged.count, 1)
        XCTAssertTrue(judged.first?.event === current)
        XCTAssertTrue(judged.first?.control === table)
        XCTAssertEqual(judged.first?.origin, .menu)
    }

    func testARefusedMenuChoiceArchivesNothing() throws {
        let log = ArchiveLog()
        _ = try archiveRig(log)
        sut.archivePermit = { _, _, _ in .refused(reason: .appControl) }

        try openInboxMenu(onRow: 0).performActionForItem(at: 0)

        XCTAssertEqual(log.ids, [])
        XCTAssertEqual(log.consents, 0)
    }

    func testChoosingArchiveWithoutPermissionAsksForItAndSendsNothing() throws {
        let log = ArchiveLog()
        _ = try archiveRig(log, availability: .needsConsent)

        let menu = try openInboxMenu(onRow: 0)
        XCTAssertTrue(try onlyItem(menu).isEnabled)
        XCTAssertEqual(log.consents, 0, "opening the menu asks for nothing")
        menu.performActionForItem(at: 0)

        XCTAssertEqual(log.consents, 1)
        XCTAssertEqual(log.ids, [])
    }

    func testArchiveIsShownDisabledAndSaysWhyWhileDisconnected() throws {
        let setups: [(String, Bool, FredArchiveStoreAvailability)] = [
            ("app disconnected", false, .ready),
            ("store disconnected", true, .disconnected),
        ]
        for (name, connected, state) in setups {
            let log = ArchiveLog()
            _ = try archiveRig(log, availability: state, isConnected: connected)

            let menu = try openInboxMenu(onRow: 0)

            let item = try onlyItem(menu)
            XCTAssertFalse(item.isEnabled, name)
            XCTAssertEqual(item.toolTip, "Not connected to nostromd", name)
            menu.performActionForItem(at: 0)
            XCTAssertEqual(log.ids, [], name)
        }
    }

    func testTheMenuIsEmptiedForAGmailRowAndForAClickBelowTheRows() throws {
        let log = ArchiveLog()
        _ = try detailButtonRig(log, .needsConsent) // row 0 is Outlook, row 1 is Gmail

        for (name, row) in [("Gmail row", 1), ("no row", -1)] {
            XCTAssertEqual(try openInboxMenu(onRow: 0).items.count, 1, "precondition: filled, before \(name)")
            XCTAssertEqual(try openInboxMenu(onRow: row).items.map(\.title), [], name)
        }
    }

    func testTheMenuIsEmptyForAMessageWithNoLinkOrWithoutAStore() throws {
        _ = try archiveRig(ArchiveLog(), link: .absent)
        XCTAssertEqual(try openInboxMenu(onRow: 0).items.map(\.title), [], "no link")

        makeView(mailbox: try numberedInbox(1))
        XCTAssertEqual(try openInboxMenu(onRow: 0).items.map(\.title), [], "no store")
    }

    func testOnlyTheInboxTableHasAContextMenu() throws {
        _ = try archiveRig(ArchiveLog())
        for id in [todayTable, "fred.calendar.table", "fred.needs.table", "fred.slack.table"] {
            let table: NSTableView = try requireView(id)
            XCTAssertNil(table.menu, id)
        }
    }

    func testAFilledInboxMenuDoesNotMakeControlCommandAWorkFromToday() throws {
        let log = ArchiveLog()
        let w = try archiveRig(log)
        sut.selectInboxRow(0)
        try openInboxMenu(onRow: 1)
        try focus(todayTable)

        _ = w.performKeyEquivalent(with: archiveKey(in: w))

        XCTAssertEqual(log.ids, [])
    }
}

// MARK: - VoiceOver Archive action
//
// Each Inbox row offers VoiceOver a custom action named "Archive". These leave the real gesture check in place and
// only choose what it believes about VoiceOver (`voiceOverEnabled`), so none depends on this machine's setting.
// Absence tests also check a row that does have the action, so they cannot pass with no action at all.

@MainActor
extension FredSurfaceViewTests {

    private func archiveActions(_ cell: NSView) -> [NSAccessibilityCustomAction] {
        (cell.accessibilityCustomActions() ?? []).filter { $0.name == "Archive" }
    }

    private func archiveAction(_ row: Int, file: StaticString = #filePath,
                               line: UInt = #line) throws -> NSAccessibilityCustomAction {
        let cell = try rowView(inboxTable, row, file: file, line: line)
        return try XCTUnwrap(archiveActions(cell).first, "Inbox row \(row) has no Archive action",
                             file: file, line: line)
    }

    private func invoke(_ action: NSAccessibilityCustomAction, file: StaticString = #filePath,
                        line: UInt = #line) throws {
        let handler = try XCTUnwrap(action.handler, "the action has no handler", file: file, line: line)
        _ = handler()
    }

    /// `archiveRig` with the real gesture check and VoiceOver as chosen.
    @discardableResult
    private func voiceOverRig(_ log: ArchiveLog, voiceOver: Bool = true,
                              availability: FredArchiveStoreAvailability = .ready) throws -> NSWindow {
        let w = try archiveRig(log, availability: availability, realGate: true)
        sut.voiceOverEnabled = { voiceOver }
        return w
    }

    func testEachInboxRowsArchiveActionArchivesThatRowsMessageAsAnAccessibilityArchive() throws {
        for row in 0..<2 {
            let log = ArchiveLog()
            try voiceOverRig(log)
            let cell = try rowView(inboxTable, row)
            XCTAssertEqual(archiveActions(cell).count, 1, "row \(row)")

            try invoke(try archiveAction(row))

            XCTAssertEqual(log.ids, ["m-\(row)"])
            XCTAssertEqual(log.origins, [.accessibility])
        }
    }

    /// Hands the Inbox delegate `recycled` as its reusable cell, so reuse does not depend on AppKit's queue.
    private final class RecyclingTable: NSTableView {
        var recycled: NSView?
        override func makeView(withIdentifier identifier: NSUserInterfaceItemIdentifier, owner: Any?) -> NSView? {
            recycled?.identifier == identifier ? recycled : nil
        }
    }

    func testAReusedRowsArchiveActionArchivesTheMessageItShowsNow() throws {
        let log = ArchiveLog()
        try voiceOverRig(log)
        let cells = [try rowView(inboxTable, 0), try rowView(inboxTable, 1)]
        let heldActions = [try archiveAction(0), try archiveAction(1)]

        // New mail arrives on top. The old messages stay below, so archiving one of them would go through.
        render(mailbox: try mailbox(items: [Mail(from: "Carol", subject: "third", id: "n-0"),
                                            Mail(from: "Dan", subject: "fourth", id: "n-1"),
                                            Mail(from: "Alice", subject: "first", id: "m-0"),
                                            Mail(from: "Bob", subject: "second", id: "m-1")]))
        let table: NSTableView = try requireView(inboxTable)
        let recycling = RecyclingTable()
        for row in 0..<2 {
            recycling.recycled = cells[row]
            let reused = table.delegate?.tableView?(recycling, viewFor: nil, row: row)
            XCTAssertTrue(reused === cells[row], "harness: the delegate must reconfigure the same cell")

            try invoke(heldActions[row])
        }

        XCTAssertEqual(log.ids, ["n-0", "n-1"])
    }

    func testOnlyOutlookRowsOfferTheArchiveAction() throws {
        makeView(mailbox: try mailbox(items: [
            Mail(from: "a", subject: "outlook"),
            Mail(from: "b", subject: "gmail", link: .custom("https://mail.google.com/mail/u/0/#inbox/1")),
            Mail(from: "c", subject: "no link", link: .absent),
        ]), archive: recordingStore(ArchiveLog()))

        XCTAssertEqual(try (0..<3).map { archiveActions(try rowView(inboxTable, $0)).count }, [1, 0, 0])
    }

    func testRowsHaveNoArchiveActionWithoutAStore() throws {
        makeView(mailbox: try numberedInbox(2))
        XCTAssertTrue(archiveActions(try rowView(inboxTable, 0)).isEmpty)
    }

    func testDisconnectingAfterARowWasMadeRemovesItsArchiveAction() throws {
        let store = recordingStore(ArchiveLog())
        makeView(mailbox: try numberedInbox(2), archive: store)
        let cell = try rowView(inboxTable, 0)
        XCTAssertEqual(archiveActions(cell).count, 1)

        store.setAvailability(.disconnected)
        XCTAssertTrue(archiveActions(cell).isEmpty, "the archive service is disconnected")

        store.setAvailability(.ready)
        XCTAssertEqual(archiveActions(cell).count, 1, "asked again each time")

        render(mailbox: sut.model.mailbox, isConnected: false)
        XCTAssertTrue(archiveActions(cell).isEmpty, "the app is disconnected")
        XCTAssertTrue(archiveActions(try rowView(inboxTable, 0)).isEmpty, "the app is disconnected")
    }

    func testTodayCalendarAndNeedsYouRowsHaveNoArchiveAction() throws {
        try voiceOverRig(ArchiveLog())
        XCTAssertEqual(archiveActions(try rowView(inboxTable, 0)).count, 1, "precondition: Inbox rows offer it")
        XCTAssertTrue(archiveActions(try rowView(todayTable, 0)).isEmpty, "Today")

        sut.model = FredSurfaceModel(
            mailbox: sut.model.mailbox,
            calendar: sut.model.calendar,
            needsYou: FredNeedsYouSnapshot(rows: [NeedsYouRow(id: "mail:m-1", source: .mail, kind: .unreadMail,
                                                              title: "second")],
                                           count: 1, summary: .hasItems))
        sut.layoutSubtreeIfNeeded()
        XCTAssertTrue(archiveActions(try rowView("fred.needs.table", 0)).isEmpty, "Needs you, even for mail")

        sut.selectTab(.calendar)
        sut.layoutSubtreeIfNeeded()
        XCTAssertTrue(archiveActions(try rowView("fred.calendar.table", 0)).isEmpty, "Calendar")
    }

    func testWithoutPermissionTheArchiveActionAsksForItAndSendsNothing() throws {
        let log = ArchiveLog()
        try voiceOverRig(log, availability: .needsConsent)

        try invoke(try archiveAction(0))

        XCTAssertEqual(log.consents, 1)
        XCTAssertEqual(log.ids, [])
    }

    func testTheArchiveActionDoesNothingWithVoiceOverOff() throws {
        for state in [FredArchiveStoreAvailability.ready, .needsConsent] {
            let log = ArchiveLog()
            try voiceOverRig(log, voiceOver: false, availability: state)

            try invoke(try archiveAction(0))

            XCTAssertEqual(log.ids, [], "\(state)")
            XCTAssertEqual(log.consents, 0, "\(state)")
        }
    }

    func testTheArchiveActionIsRefusedDuringAnAppControlRequestEvenWithVoiceOverOn() throws {
        for state in [FredArchiveStoreAvailability.ready, .needsConsent] {
            let log = ArchiveLog()
            try voiceOverRig(log, availability: state)
            let action = try archiveAction(0)

            SyntheticInputGate.begin()
            defer { SyntheticInputGate.end() }
            try invoke(action)

            XCTAssertEqual(log.ids, [], "\(state)")
            XCTAssertEqual(log.consents, 0, "\(state)")
        }
    }

    func testAStaleCurrentEventDoesNotStopAVoiceOverArchive() throws {
        let w = try voiceOverRig(ArchiveLog())
        let control = GestureFixtures.control(in: w)
        let stale = GestureFixtures.key(in: w, timestamp: ProcessInfo.processInfo.systemUptime - 10)

        XCTAssertEqual(sut.archivePermit(stale, control, .accessibility), .human(sourcePid: nil, sourceState: nil))
    }

    func testAnAccessibilityArchiveNeedsVoiceOverEvenWithAFreshEventCurrent() throws {
        let w = try voiceOverRig(ArchiveLog(), voiceOver: false)
        let control = GestureFixtures.control(in: w)

        XCTAssertEqual(sut.archivePermit(GestureFixtures.mouse(.leftMouseUp, in: w), control, .accessibility),
                       .refused(reason: .accessibilityPress))
    }

    func testAnAccessibilityArchiveRefusesSyntheticInputEvenWithVoiceOverOn() throws {
        let w = try voiceOverRig(ArchiveLog())
        let control = GestureFixtures.control(in: w)
        let stamped = SyntheticInputGate.stamped(GestureFixtures.key(in: w))
        XCTAssertTrue(SyntheticInputGate.isSynthetic(stamped), "harness: app-control stamped it")

        XCTAssertEqual(sut.archivePermit(stamped, control, .accessibility), .refused(reason: .appControl))
    }
}

// MARK: - VoiceOver announcements
//
// The shared store says what happened and in which window; each surface posts what is meant for its own window,
// once, word for word. `announce` is replaced to record what would have been said.

@MainActor
extension FredSurfaceViewTests {

    private final class Spoken { var texts: [String] = [] }

    private func listen(to view: FredSurfaceView) -> Spoken {
        let spoken = Spoken()
        view.announce = { spoken.texts.append($0) }
        return spoken
    }

    func testAnArchiveIsAnnouncedWithTheWholeSubjectAndHowToUndo() throws {
        let log = RequestLog(); let store = archiveStore(log)
        makeView(mailbox: try numberedInbox(3), archive: store)
        let spoken = listen(to: sut)
        let subject = "Quarterly census reconciliation and staffing plan for Q1"
        XCTAssertGreaterThan(subject.count, 40, "precondition: longer than the toast shows")

        _ = commit("m-0", store, log, subject: subject)
        settle()

        XCTAssertEqual(spoken.texts, [FredArchiveWording.archivedAnnouncement(subject: subject)])
        XCTAssertEqual(spoken.texts, ["Archived Quarterly census reconciliation and staffing plan for Q1. "
            + "Press Command Z within 5 seconds to undo."])
    }

    func testAMessageMovedBackByUndoIsAnnounced() throws {
        let log = RequestLog(); let store = archiveStore(log)
        makeView(mailbox: try numberedInbox(3), archive: store)
        let spoken = listen(to: sut)

        let request = commit("m-0", store, log, subject: "Budget")
        XCTAssertTrue(store.undo())
        store.undoOutcome(requestId: request, .ok)
        settle()

        XCTAssertEqual(spoken.texts, [FredArchiveWording.archivedAnnouncement(subject: "Budget"),
                                      FredArchiveWording.movedBackAnnouncement])
    }

    func testAFailedArchiveAnnouncesItsNotice() throws {
        let log = RequestLog(); let store = archiveStore(log)
        makeView(mailbox: try numberedInbox(3), archive: store)
        let spoken = listen(to: sut)

        failArchive("m-0", store, log)

        XCTAssertEqual(spoken.texts, [FredArchiveWording.archivedAnnouncement(subject: "s"),
                                      FredArchiveWording.network])
    }

    func testRenderingAgainDoesNotRepeatAnAnnouncement() throws {
        let log = RequestLog(); let store = archiveStore(log)
        makeView(mailbox: try numberedInbox(3), archive: store)
        let spoken = listen(to: sut)

        failArchive("m-0", store, log)
        let said = [FredArchiveWording.archivedAnnouncement(subject: "s"), FredArchiveWording.network]
        for count in [3, 4, 2] {
            sut.refreshClock()
            render(mailbox: try numberedInbox(count))
            settle()
        }

        XCTAssertTrue(isShown(noticeID), "precondition: the notice is still on screen")
        XCTAssertEqual(spoken.texts, said, "each said once, however often it is drawn")
    }

    func testOnlyTheWindowThatArchivedAnnouncesIt() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let first = makeView(mailbox: try numberedInbox(3), archive: store)
        let firstWindow = window   // `makeView` replaces `window` and `sut`
        let firstSpoken = listen(to: first)
        let second = makeView(mailbox: try numberedInbox(3), archive: store)
        let secondSpoken = listen(to: second)

        let request = commit("m-0", store, log, windowId: first.archiveWindowId, subject: "one")
        settle()
        XCTAssertEqual(firstSpoken.texts, [FredArchiveWording.archivedAnnouncement(subject: "one")])
        XCTAssertEqual(secondSpoken.texts, [])

        _ = commit("m-1", store, log, windowId: second.archiveWindowId, subject: "two")
        settle()
        XCTAssertEqual(firstSpoken.texts, [FredArchiveWording.archivedAnnouncement(subject: "one")])
        XCTAssertEqual(secondSpoken.texts, [FredArchiveWording.archivedAnnouncement(subject: "two")])

        // A later answer still belongs to the window that asked.
        store.archiveOutcome(requestId: request, .network)
        settle()
        XCTAssertEqual(firstSpoken.texts, [FredArchiveWording.archivedAnnouncement(subject: "one"),
                                           FredArchiveWording.network])
        XCTAssertEqual(secondSpoken.texts, [FredArchiveWording.archivedAnnouncement(subject: "two")])
        withExtendedLifetime(firstWindow) {}
    }
}

// MARK: - Inbox trailing swipe
//
// A trailing swipe on an Inbox row reveals "Archive". Tests ask the table's delegate for the row actions as AppKit
// would, run the action's handler, and say an action is revealed with `rowActionsVisibleOverride`.

@MainActor
extension FredSurfaceViewTests {

    private func inbox() throws -> FredTable { try requireView(inboxTable) }

    private func swipeActions(_ row: Int, edge: NSTableView.RowActionEdge = .trailing,
                              file: StaticString = #filePath, line: UInt = #line) throws -> [NSTableViewRowAction] {
        let table = try inbox()
        let delegate = try XCTUnwrap(table.delegate, file: file, line: line)
        return delegate.tableView?(table, rowActionsForRow: row, edge: edge) ?? []
    }

    private func swipeArchive(_ row: Int, file: StaticString = #filePath, line: UInt = #line) throws -> NSTableViewRowAction {
        let actions = try swipeActions(row, file: file, line: line)
        XCTAssertEqual(actions.map(\.title), ["Archive"], file: file, line: line)
        return try XCTUnwrap(actions.first, file: file, line: line)
    }

    /// Run the action's handler as AppKit would when it is clicked (there is no public getter).
    private func choose(_ action: NSTableViewRowAction, row: Int) throws {
        typealias Handler = @convention(block) (NSTableViewRowAction, Int) -> Void
        let block = try XCTUnwrap(action.value(forKey: "handler")) as AnyObject
        unsafeBitCast(block, to: Handler.self)(action, row)
    }

    private func reveal() throws { try inbox().rowActionsVisibleOverride = true }

    private func newerList() throws -> MailboxSnapshot {
        try mailbox(items: [Mail(from: "Carol", subject: "newest", ago: 10, id: "m-new"),
                            Mail(from: "Alice", subject: "first", ago: 60, id: "m-0"),
                            Mail(from: "Bob", subject: "second", ago: 120, id: "m-1")])
    }

    private func twoEvents() throws -> CalendarSnapshot {
        try calendar(events: [engSync, ev("Design review", "14:00", "15:00")])
    }

    private var holdChecks: [FakeScheduler.Job] { fakeScheduler.activeAfter.filter { $0.interval == 0.25 } }

    private func srgb(_ color: NSColor, file: StaticString = #filePath,
                      line: UInt = #line) throws -> (r: Double, g: Double, b: Double) {
        let c = try XCTUnwrap(color.usingColorSpace(.sRGB), file: file, line: line)
        return (Double(c.redComponent), Double(c.greenComponent), Double(c.blueComponent))
    }

    private func contrastWithWhite(_ c: (r: Double, g: Double, b: Double)) -> Double {
        func linear(_ v: Double) -> Double { v <= 0.04045 ? v / 12.92 : pow((v + 0.055) / 1.055, 2.4) }
        return 1.05 / (0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b) + 0.05)
    }

    // MARK: What is offered

    func testATrailingSwipeOffersArchiveAndALeadingSwipeOffersNothing() throws {
        for state in [FredArchiveStoreAvailability.ready, .needsConsent] {
            _ = try archiveRig(ArchiveLog(), availability: state)
            _ = try swipeArchive(1)
            XCTAssertEqual(try swipeActions(1, edge: .leading).count, 0, "\(state)")
        }
    }

    func testNoSwipeActionWhileDisconnectedForGmailOrWithoutAStore() throws {
        _ = try archiveRig(ArchiveLog(), isConnected: false)
        XCTAssertEqual(try swipeActions(0).count, 0, "app disconnected")
        _ = try archiveRig(ArchiveLog(), availability: .disconnected)
        XCTAssertEqual(try swipeActions(0).count, 0, "store disconnected")
        _ = try archiveRig(ArchiveLog(), link: .custom("https://mail.google.com/mail/u/0/#inbox/1"))
        XCTAssertEqual(try swipeActions(0).count, 0, "Gmail")
        makeView(mailbox: try numberedInbox(1))
        XCTAssertEqual(try swipeActions(0).count, 0, "no store")
    }

    func testTheArchiveFillIsAFixedDarkGreenReadableUnderWhiteAndUnlikeTheSelection() throws {
        _ = try archiveRig(ArchiveLog())
        let fill: NSColor = try swipeArchive(0).backgroundColor
        var selection: [(r: Double, g: Double, b: Double)] = []
        var fills: [(r: Double, g: Double, b: Double)] = []
        for name in [NSAppearance.Name.aqua, .darkAqua] {
            try XCTUnwrap(NSAppearance(named: name)).performAsCurrentDrawingAppearance {
                if let f = try? srgb(fill), let s = try? srgb(.selectedContentBackgroundColor) {
                    fills.append(f); selection.append(s)
                }
            }
        }
        XCTAssertEqual(fills.count, 2)
        for (f, s) in zip(fills, selection) {
            XCTAssertGreaterThanOrEqual(contrastWithWhite(f), 4.5)
            XCTAssertTrue(f.g > f.r && f.g > f.b, "green: \(f)")
            let distance = (pow(f.r - s.r, 2) + pow(f.g - s.g, 2) + pow(f.b - s.b, 2)).squareRoot()
            XCTAssertGreaterThan(distance, 0.25, "distinct from the selection fill")
        }
        XCTAssertTrue(fills.first.map { a in fills.allSatisfy { $0 == a } } ?? false, "same in light and dark")
    }

    func testTheFillWithoutPermissionIsANeutralGreyReadableUnderWhite() throws {
        _ = try archiveRig(ArchiveLog(), availability: .needsConsent)
        let c = try srgb(try swipeArchive(0).backgroundColor)
        XCTAssertGreaterThanOrEqual(contrastWithWhite(c), 4.5)
        XCTAssertLessThan(max(c.r, c.g, c.b) - min(c.r, c.g, c.b), 0.05, "neutral: \(c)")
    }

    // MARK: Choosing it

    func testChoosingTheSwipeActionArchivesThatMessageClosesTheRowAndKeepsItListed() throws {
        let log = ArchiveLog()
        _ = try archiveRig(log)
        let action = try swipeArchive(1)
        try reveal()
        XCTAssertEqual(log.ids, [], "revealing archives nothing")

        try choose(action, row: 1)

        XCTAssertEqual(log.ids, ["m-1"])
        XCTAssertEqual(log.origins, [.swipe])
        XCTAssertFalse(try inbox().showsRowActions)
        settle()
        XCTAssertEqual(try rowCount(inboxTable), 2, "the row is not removed locally")
    }

    func testTheSwipeActionArchivesItsOwnMessageEvenIfTheListChangesFirst() throws {
        let log = ArchiveLog()
        _ = try archiveRig(log)
        let action = try swipeArchive(1)

        sut.model = FredSurfaceModel(mailbox: try newerList(), calendar: sut.model.calendar)
        settle()
        try choose(action, row: 1)

        XCTAssertEqual(log.ids, ["m-1"])
    }

    func testTheSwipeIsJudgedAsASwipeOfTheAppsCurrentEventOnTheInboxTable() throws {
        let log = ArchiveLog()
        let w = try archiveRig(log)
        var judged: [(event: NSEvent?, control: NSView, origin: FredArchiveOrigin)] = []
        sut.archivePermit = { event, control, origin in
            judged.append((event, control, origin))
            return .refused(reason: .appControl)
        }
        let action = try swipeArchive(0)
        let app = NSApplication.shared
        app.postEvent(GestureFixtures.mouse(.leftMouseUp, in: w), atStart: true)
        XCTAssertNotNil(app.nextEvent(matching: .leftMouseUp, until: Date().addingTimeInterval(1),
                                      inMode: .default, dequeue: true))
        let current = try XCTUnwrap(app.currentEvent)

        try choose(action, row: 0)

        XCTAssertEqual(judged.count, 1)
        XCTAssertTrue(judged.first?.event === current)
        let table = try inbox()
        XCTAssertTrue(judged.first?.control === table)
        XCTAssertEqual(judged.first?.origin, .swipe)
        XCTAssertEqual(log.ids, [], "a refused gesture archives nothing")
    }

    func testChoosingTheSwipeActionWithoutPermissionAsksForItAndSendsNothing() throws {
        let log = ArchiveLog()
        _ = try archiveRig(log, availability: .needsConsent)
        let action = try swipeArchive(0)
        try reveal()

        try choose(action, row: 0)

        XCTAssertEqual(log.consents, 1)
        XCTAssertEqual(log.ids, [])
        XCTAssertFalse(try inbox().showsRowActions)
    }

    // MARK: Holding the Inbox while an action is revealed

    func testTheInboxHoldsStillWhileAnActionIsRevealedAndOtherPanesStillRender() throws {
        _ = try archiveRig(ArchiveLog())
        let times = try column(inboxTable, "fred.row.time")
        let label = try rowLabel(inboxTable, 0)
        let header = try text("fred.inbox.header")
        try reveal()

        now = now.addingTimeInterval(3600)
        fakeScheduler.tickAll()
        sut.model = FredSurfaceModel(mailbox: try newerList(), calendar: try twoEvents())
        settle()

        let table = try inbox()
        XCTAssertEqual(table.numberOfRows, 2)
        XCTAssertEqual(table.dataSource?.numberOfRows?(in: table), 2, "data and rows never disagree")
        XCTAssertEqual(try column(inboxTable, "fred.row.time"), times)
        XCTAssertEqual(try rowLabel(inboxTable, 0), label)
        XCTAssertEqual(try text("fred.inbox.header"), header)
        XCTAssertEqual(try rowCount(todayTable), 2, "Today still renders")
    }

    func testAHeldInboxIsRecheckedOneTimerAtATimeAndCatchesUpOnceTheActionCloses() throws {
        _ = try archiveRig(ArchiveLog())
        try reveal()
        sut.model = FredSurfaceModel(mailbox: try newerList(), calendar: sut.model.calendar)
        sut.refreshClock()
        fakeScheduler.tickAll()
        XCTAssertEqual(holdChecks.count, 1)

        holdChecks.forEach(fakeScheduler.fire)
        XCTAssertEqual(holdChecks.count, 1, "still revealed, so checked again")
        XCTAssertEqual(try rowCount(inboxTable), 2)

        try inbox().closeRowActions()
        holdChecks.forEach(fakeScheduler.fire)
        settle()

        XCTAssertEqual(try rowCount(inboxTable), 3)
        XCTAssertEqual(holdChecks.count, 0)
    }

    func testDisconnectingWhileHeldClosesTheActionAndRendersAtOnce() throws {
        _ = try archiveRig(ArchiveLog())
        try reveal()

        sut.model = FredSurfaceModel(mailbox: try newerList(), calendar: sut.model.calendar, isConnected: false)
        settle()

        XCTAssertFalse(try inbox().showsRowActions)
        XCTAssertEqual(try rowCount(inboxTable), 3)
    }

    func testARowArchivedWhileAnActionIsRevealedLeavesAndSelectionMovesOnOnlyOnceItCloses() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let fake = DetailFake()
        _ = try detailSurface(4, fake, store)
        sut.selectInboxRow(1)
        let old = try XCTUnwrap(sut.detailView)
        try reveal()

        _ = commit("m-1", store, log)
        settle()
        publish(try inbox(4, without: [1]))

        XCTAssertEqual(try subjects(), ["subject 0", "subject 1", "subject 2", "subject 3"])
        XCTAssertEqual(sut.selectedInboxRow, 1)
        XCTAssertTrue(sut.detailView === old)
        XCTAssertEqual(fake.requested, ["mail:m-1"])

        try inbox().closeRowActions()
        holdChecks.forEach(fakeScheduler.fire)
        settle()

        XCTAssertEqual(try subjects(), ["subject 0", "subject 2", "subject 3"])
        XCTAssertEqual(sut.selectedInboxRow, 1)
        XCTAssertFalse(sut.detailView === old)
        XCTAssertEqual(fake.requested, ["mail:m-1", "mail:m-2"])
    }

    // MARK: Esc

    private func keyDown(_ keyCode: UInt16, in w: NSWindow) -> NSEvent {
        NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime,
                         windowNumber: w.windowNumber, context: nil, characters: "\u{1b}",
                         charactersIgnoringModifiers: "\u{1b}", isARepeat: false, keyCode: keyCode)!
    }

    func testEscClosesARevealedActionIsConsumedAndArchivesNothing() throws {
        let log = ArchiveLog()
        let w = try archiveRig(log)
        try reveal()
        let monitor = try XCTUnwrap(fakeKeys.active.last)

        XCTAssertNil(monitor.handler(keyDown(53, in: w)))

        XCTAssertFalse(try inbox().showsRowActions)
        XCTAssertEqual(log.ids, [])
        XCTAssertEqual(log.consents, 0)
    }

    func testOtherKeysOtherWindowsAndEscWithNothingRevealedPassThrough() throws {
        let w = try archiveRig(ArchiveLog())
        let other = ArchiveKeyWindow(contentRect: NSRect(x: 0, y: 0, width: 100, height: 100),
                                     styleMask: .borderless, backing: .buffered, defer: false)
        other.isReleasedWhenClosed = false
        other.setFrameOrigin(NSPoint(x: -30000, y: -30000))
        other.orderFrontRegardless()
        addTeardownBlock { @MainActor in other.close() }
        let monitor = try XCTUnwrap(fakeKeys.active.last)

        let idle = keyDown(53, in: w)
        XCTAssertTrue(monitor.handler(idle) === idle, "nothing revealed")

        try reveal()
        for (name, event) in [("Return", keyDown(36, in: w)), ("another window", keyDown(53, in: other))] {
            XCTAssertTrue(monitor.handler(event) === event, name)
            XCTAssertTrue(try inbox().showsRowActions, name)
        }
    }

    func testTheKeyMonitorLivesOnlyWhileTheSurfaceIsInAWindow() throws {
        makeView(mailbox: try numberedInbox(1))
        XCTAssertEqual(fakeKeys.active.count, 1)

        window?.contentView = nil
        XCTAssertEqual(fakeKeys.active.count, 0)

        window?.contentView = sut
        XCTAssertEqual(fakeKeys.active.count, 1)
    }
}


// MARK: - Archive consent sheet
//
// Asking for permission to archive is a sheet on Fred's window. The surface is driven through its model and
// `presentArchiveConsent()`; a person's press is stood in for with a real event behind `PersonPressButton`.

@MainActor
extension FredSurfaceViewTests {

    private final class ConsentLog { var grants = 0; var turnOffs = 0 }

    /// A surface in a window parked offscreen but ordered in, so a sheet can hang on it.
    @discardableResult
    private func consentSurface(_ capability: FredArchiveCapability = .off, isConnected: Bool = true,
                                mailbox: MailboxSnapshot? = nil, prompt: DeviceFlowPrompt? = nil,
                                log: ConsentLog? = nil,
                                archive: FredArchiveStore? = nil) -> FredSurfaceView {
        let clock = self.clock
        let actions = log.map { log in
            FredArchiveConsentActions(grant: { log.grants += 1 }, turnOff: { log.turnOffs += 1 })
        }
        let view = FredSurfaceView(
            model: FredSurfaceModel(mailbox: mailbox, isConnected: isConnected,
                                    archiveCapability: capability, archivePrompt: prompt),
            clock: { clock.now },
            pasteboard: pasteboard,
            timeZone: TimeZone(identifier: "America/Chicago")!,
            scheduler: fakeScheduler.scheduler,
            archive: archive,
            archiveConsent: actions,
            archiveGate: PersonGate(voiceOverEnabled: { false }, allowsSynthetic: { false }))
        _ = NSApplication.shared
        let w = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 900, height: 420),
                         styleMask: [.titled], backing: .buffered, defer: false)
        w.isReleasedWhenClosed = false
        w.animationBehavior = .none
        w.contentView = view
        w.setFrameOrigin(NSPoint(x: -30000, y: -30000))
        w.orderFrontRegardless()
        view.layoutSubtreeIfNeeded()
        window = w
        sut = view
        addTeardownBlock {
            MainActor.assumeIsolated {
                if let sheet = w.attachedSheet { w.endSheet(sheet) }
                w.orderOut(nil)
            }
        }
        consentPump()
        return view
    }

    private func consentPump() {
        RunLoop.current.run(until: Date().addingTimeInterval(0.05))
    }

    private func openConsent(file: StaticString = #filePath, line: UInt = #line) throws -> FredArchiveConsentController {
        sut.presentArchiveConsent()
        consentPump()
        return try XCTUnwrap(sut.archiveConsentController, "the sheet should be open", file: file, line: line)
    }

    private func consentUpdate(_ capability: FredArchiveCapability, prompt: DeviceFlowPrompt? = nil,
                               message: String? = nil) {
        var model = sut.model
        model.archiveCapability = capability
        model.archivePrompt = prompt
        model.archiveMessage = message
        sut.model = model
        consentPump()
    }

    private func devicePrompt() throws -> DeviceFlowPrompt {
        try decode(DeviceFlowPrompt.self, promptJSON(Prompt(expires: Self.at("09:33"), kind: "device_code")))
    }

    private func personPresses(_ button: PersonPressButton, in c: FredArchiveConsentController) {
        let event = GestureFixtures.mouse(.leftMouseUp, in: c.window)
        button.whileHandling(event) { button.performClick(nil) }
        consentPump()
    }

    private func press(_ button: NSButton) {
        button.performClick(nil)
        consentPump()
    }

    private func sheetView<V: NSView>(_ suffix: String, in c: FredArchiveConsentController,
                                      file: StaticString = #filePath, line: UInt = #line) throws -> V {
        let content = try XCTUnwrap(c.window.contentView, file: file, line: line)
        return try requireView("fred.archive.sheet.\(suffix)", in: content, file: file, line: line)
    }

    private func sheetShows(_ suffix: String, in c: FredArchiveConsentController) -> Bool {
        guard let content = c.window.contentView,
              let v = find("fred.archive.sheet.\(suffix)", in: content) else { return false }
        return visible(v)
    }

    private func assertButtons(_ expected: Set<String>, in c: FredArchiveConsentController,
                               file: StaticString = #filePath, line: UInt = #line) {
        let all: [(String, NSButton)] = [("grant", c.grantButton), ("not-now", c.notNowButton),
                                         ("cancel", c.cancelButton), ("close", c.closeButton)]
        XCTAssertEqual(Set(all.filter { visible($0.1) }.map(\.0)), expected, "buttons showing", file: file, line: line)
    }

    private func assertMessage(_ words: String, in c: FredArchiveConsentController,
                               file: StaticString = #filePath, line: UInt = #line) throws {
        let message: NSTextField = try sheetView("message", in: c, file: file, line: line)
        XCTAssertTrue(visible(message), "the message should be showing", file: file, line: line)
        XCTAssertEqual(message.stringValue, words, file: file, line: line)
    }

    private func assertSheetGone(_ sheet: NSWindow, file: StaticString = #filePath, line: UInt = #line) {
        consentPump()
        XCTAssertNil(sut.archiveConsentController, file: file, line: line)
        XCTAssertNil(sheet.sheetParent, "the sheet is off its window", file: file, line: line)
    }

    // MARK: Availability and presenting

    func testArchiveAvailabilityFollowsTheCapabilityAndTheConnection() {
        consentSurface(.unsupported)
        let expected: [(FredArchiveCapability, NostromoKit.FredArchiveAvailability)] = [
            (.unsupported, .unsupported), (.off, .needsPermission), (.signingIn, .needsPermission),
            (.on, .available), (.failed, .needsPermission), (.adminApprovalRequired, .needsPermission),
        ]
        for (capability, availability) in expected {
            consentUpdate(capability)
            XCTAssertEqual(sut.fredArchiveAvailability, availability, "\(capability)")
        }
        sut.model.isConnected = false
        XCTAssertEqual(sut.fredArchiveAvailability, .disconnected)
    }

    func testPresentingWhenPermissionIsNeededOpensASheetThatSaysWhatChanges() throws {
        consentSurface(log: ConsentLog())
        let c = try openConsent()

        XCTAssertTrue(c.window.sheetParent === window)
        let text: NSTextField = try sheetView("text", in: c)
        XCTAssertEqual(text.stringValue, FredArchiveWording.whatChanges)
        XCTAssertTrue(visible(text))
        let help: NSTextField = try sheetView("revoke-help", in: c)
        XCTAssertEqual(help.stringValue, FredArchiveWording.revokeHelp)
        XCTAssertTrue(visible(help))
        assertButtons(["grant", "not-now"], in: c)
        XCTAssertTrue(c.grantButton.isEnabled)
        XCTAssertEqual(c.grantButton.attributedTitle.string, FredArchiveWording.grantPermission)
        XCTAssertEqual(c.notNowButton.attributedTitle.string, FredArchiveWording.notNow)
        XCTAssertTrue(try sheetView("grant", in: c) as NSButton === c.grantButton)
        XCTAssertTrue(try sheetView("not-now", in: c) as NSButton === c.notNowButton)
        XCTAssertTrue(try sheetView("cancel", in: c) as NSButton === c.cancelButton)
        XCTAssertTrue(try sheetView("close", in: c) as NSButton === c.closeButton)
        XCTAssertFalse(sheetShows("message", in: c))
        XCTAssertFalse(sheetShows("disconnected", in: c))
        XCTAssertFalse(sheetShows("spinner", in: c))
        XCTAssertFalse(sheetShows("signin", in: c))
    }

    func testPresentingDoesNothingUnlessPermissionIsNeeded() {
        let cases: [(FredArchiveCapability, Bool)] = [(.on, true), (.unsupported, true), (.off, false)]
        for (capability, isConnected) in cases {
            consentSurface(capability, isConnected: isConnected, log: ConsentLog())
            sut.presentArchiveConsent()
            consentPump()
            XCTAssertNil(sut.archiveConsentController, "\(capability), connected: \(isConnected)")
            XCTAssertNil(window?.attachedSheet, "\(capability), connected: \(isConnected)")
        }
    }

    func testPresentingDoesNothingWithoutActions() {
        consentSurface(log: nil)
        sut.presentArchiveConsent()
        consentPump()
        XCTAssertNil(sut.archiveConsentController)
        XCTAssertNil(window?.attachedSheet)
    }

    func testPresentingDoesNothingWithoutAWindow() {
        consentSurface(log: ConsentLog())
        window?.contentView = NSView()
        sut.presentArchiveConsent()
        XCTAssertNil(sut.archiveConsentController)
    }

    func testPresentingAgainKeepsTheOpenSheet() throws {
        consentSurface(log: ConsentLog())
        let first = try openConsent()
        let second = try openConsent()
        XCTAssertTrue(first === second)
    }

    // MARK: Granting

    func testAPersonsGrantAsksOnceAndWaitsForTheSignInCodeWhichCanBeCopied() throws {
        let log = ConsentLog()
        consentSurface(log: log)
        let c = try openConsent()

        personPresses(c.grantButton, in: c)
        personPresses(c.grantButton, in: c)

        XCTAssertEqual(log.grants, 1)
        XCTAssertEqual(log.turnOffs, 0)
        assertButtons(["cancel"], in: c)
        XCTAssertTrue(sheetShows("spinner", in: c))
        XCTAssertFalse(sheetShows("signin", in: c))

        consentUpdate(.signingIn, prompt: try devicePrompt())

        XCTAssertTrue(sheetShows("signin", in: c))
        XCTAssertFalse(sheetShows("spinner", in: c))
        for part in ["code", "copy", "url", "intro", "expiry"] {
            XCTAssertTrue(sheetShows("signin.\(part)", in: c), part)
        }
        let code: NSTextField = try sheetView("signin.code", in: c)
        XCTAssertEqual(code.stringValue, "ABCD-EFGH")
        press(try sheetView("signin.copy", in: c))
        XCTAssertEqual(pasteboard.string(forType: .string), "ABCD-EFGH")
    }

    func testOnlyAPersonCanGrant() throws {
        let log = ConsentLog()
        consentSurface(log: log)
        let c = try openConsent()

        press(c.grantButton)
        let marked = try GestureFixtures.marked(GestureFixtures.mouse(.leftMouseUp, in: c.window))
        c.grantButton.whileHandling(marked) { c.grantButton.performClick(nil) }

        XCTAssertEqual(log.grants, 0)
        assertButtons(["grant", "not-now"], in: c)
        XCTAssertFalse(sheetShows("spinner", in: c))
    }

    func testPresentingDuringASignInShowsTheCodeWithoutAskingAgain() throws {
        let log = ConsentLog()
        consentSurface(.signingIn, prompt: try devicePrompt(), log: log)
        let c = try openConsent()

        assertButtons(["cancel"], in: c)
        XCTAssertTrue(sheetShows("signin.code", in: c))
        XCTAssertEqual(log.grants, 0)
    }

    // MARK: How the wait ends

    /// Opens the sheet, grants as a person, and lets the daemon report the sign-in.
    private func grantAndSignIn(_ log: ConsentLog) throws -> FredArchiveConsentController {
        consentSurface(log: log)
        let c = try openConsent()
        personPresses(c.grantButton, in: c)
        consentUpdate(.signingIn, prompt: try devicePrompt())
        return c
    }

    func testAFailedOrDeclinedSignInSaysArchiveStaysOff() throws {
        for outcome in [FredArchiveCapability.failed, .off] {
            let c = try grantAndSignIn(ConsentLog())
            consentUpdate(outcome)

            try assertMessage(FredArchiveWording.staysOff, in: c)
            assertButtons(["close"], in: c)
            XCTAssertFalse(sheetShows("signin", in: c), "\(outcome)")
            XCTAssertFalse(sheetShows("spinner", in: c), "\(outcome)")
        }
    }

    func testASignInThatNeedsAnAdminSaysSo() throws {
        let c = try grantAndSignIn(ConsentLog())
        consentUpdate(.adminApprovalRequired)

        try assertMessage(FredArchiveWording.needsAdmin, in: c)
        assertButtons(["close"], in: c)
        XCTAssertFalse(sheetShows("signin", in: c))
    }

    func testTheSheetClosesByItselfOncePermissionIsGrantedAndArchivesNothing() throws {
        let log = ConsentLog()
        let c = try grantAndSignIn(log)
        let sheet = c.window

        consentUpdate(.on)

        assertSheetGone(sheet)
        XCTAssertEqual(log.grants, 1)
        XCTAssertEqual(log.turnOffs, 0)
    }

    // MARK: Declining

    func testNotNowSaysArchiveStaysOffAndAsksForNothing() throws {
        let log = ConsentLog()
        consentSurface(log: log)
        let c = try openConsent()

        press(c.notNowButton)

        try assertMessage(FredArchiveWording.staysOff, in: c)
        assertButtons(["close"], in: c)
        XCTAssertEqual(log.grants, 0)
        XCTAssertEqual(log.turnOffs, 0)
    }

    func testCancelWhileWaitingTurnsArchiveOffAndSaysSo() throws {
        let log = ConsentLog()
        let c = try grantAndSignIn(log)

        press(c.cancelButton)

        XCTAssertEqual(log.turnOffs, 1)
        try assertMessage(FredArchiveWording.staysOff, in: c)
        assertButtons(["close"], in: c)
        XCTAssertFalse(sheetShows("signin", in: c))
    }

    func testCloseEndsTheSheetAndItCanBeOpenedAgain() throws {
        consentSurface(log: ConsentLog())
        let first = try openConsent()
        press(first.notNowButton)
        let sheet = first.window

        press(first.closeButton)
        assertSheetGone(sheet)

        let second = try openConsent()
        XCTAssertFalse(first === second)
        assertButtons(["grant", "not-now"], in: second)
    }

    func testEscapeBelongsToWhicheverWayOutIsShowing() throws {
        consentSurface(log: ConsentLog())
        let c = try openConsent()
        XCTAssertEqual(c.notNowButton.keyEquivalent, "\u{1b}")

        personPresses(c.grantButton, in: c)
        XCTAssertEqual(c.cancelButton.keyEquivalent, "\u{1b}")

        press(c.cancelButton)
        XCTAssertEqual(c.closeButton.keyEquivalent, "\u{1b}")
    }

    func testLosingTheDaemonDisablesGrantAndSaysWhy() throws {
        let log = ConsentLog()
        consentSurface(log: log)
        let c = try openConsent()

        sut.model.isConnected = false
        consentPump()

        XCTAssertFalse(c.grantButton.isEnabled)
        let label: NSTextField = try sheetView("disconnected", in: c)
        XCTAssertTrue(visible(label))
        XCTAssertEqual(label.stringValue, NostromoKit.FredArchiveAvailability.disconnected.tooltip)
        personPresses(c.grantButton, in: c)
        XCTAssertEqual(log.grants, 0)

        sut.model.isConnected = true
        consentPump()
        XCTAssertTrue(c.grantButton.isEnabled)
        XCTAssertFalse(sheetShows("disconnected", in: c))
    }

    func testTakingTheSurfaceOffItsWindowEndsTheSheet() throws {
        consentSurface(log: ConsentLog())
        let sheet = try openConsent().window

        window?.contentView = NSView()

        assertSheetGone(sheet)
    }

    func testDecliningLeavesTheInboxAndTodayPanesAsTheyWere() throws {
        let inbox = try mailbox(items: [Mail(from: "Ann <a@x.com>", subject: "hello")])
        consentSurface(mailbox: inbox, prompt: try devicePrompt(), log: ConsentLog())
        let before = allText()
        XCTAssertFalse(before.contains("ABCD-EFGH"), "the archive sign-in never shows in the panes")

        let declined = try openConsent()
        press(declined.notNowButton)
        press(declined.closeButton)
        XCTAssertEqual(allText(), before)

        let cancelled = try openConsent()
        personPresses(cancelled.grantButton, in: cancelled)
        consentUpdate(.signingIn, prompt: try devicePrompt())
        XCTAssertEqual(allText(), before, "waiting shows only in the sheet")
        press(cancelled.cancelButton)
        press(cancelled.closeButton)
        XCTAssertEqual(allText(), before)
    }

    // MARK: Legibility

    /// Every label and button title in the sheet reads at 4.5:1 or better against the fill behind it, with
    /// colours that do not change with the appearance.
    private func assertLegible(_ c: FredArchiveConsentController, _ state: String,
                               file: StaticString = #filePath, line: UInt = #line) throws {
        let content = try XCTUnwrap(c.window.contentView, file: file, line: line)
        XCTAssertNotNil(content.layer?.backgroundColor, "the sheet has its own fill", file: file, line: line)

        func fill(behind view: NSView) -> NSColor? {
            var next: NSView? = view
            while let v = next {
                if let cg = v.layer?.backgroundColor, cg.alpha > 0.99 { return NSColor(cgColor: cg) }
                next = v.superview
            }
            return nil
        }
        func resolved(_ color: NSColor, _ name: NSAppearance.Name) -> NSColor? {
            var out: NSColor?
            NSAppearance(named: name)?.performAsCurrentDrawingAppearance { out = color.usingColorSpace(.sRGB) }
            return out
        }
        var checked = 0
        func check(_ color: NSColor?, on view: NSView, _ what: String) {
            guard let color, let background = fill(behind: view) else {
                XCTFail("\(state): no colour or no fill for \(what)", file: file, line: line)
                return
            }
            XCTAssertEqual(resolved(color, .aqua), resolved(color, .darkAqua),
                           "\(state): \(what) uses a dynamic colour", file: file, line: line)
            XCTAssertGreaterThanOrEqual(TerminalChromeModel.contrastRatio(color, background), 4.5,
                                        "\(state): \(what)", file: file, line: line)
            checked += 1
        }
        func walk(_ v: NSView) {
            if v.isHidden { return }
            if let label = v as? NSTextField {
                if !label.stringValue.isEmpty { check(label.textColor, on: label, label.stringValue) }
                return
            }
            if let button = v as? NSButton {
                let title = button.attributedTitle
                let buttons: [NSButton] = [c.grantButton, c.notNowButton, c.cancelButton, c.closeButton]
                let ours = buttons.contains { $0 === button }
                if ours { XCTAssertFalse(button.isBordered, "\(state): \(button.title)", file: file, line: line) }
                // A system bezel (the sign-in group's Copy code) draws its own fill; disabled controls are exempt.
                if button.isEnabled, !button.isBordered, title.length > 0 {
                    check(title.attribute(.foregroundColor, at: 0, effectiveRange: nil) as? NSColor,
                          on: button, title.string)
                }
                return
            }
            v.subviews.forEach(walk)
        }
        walk(content)
        XCTAssertGreaterThan(checked, 0, "\(state): nothing was checked", file: file, line: line)
    }

    private func assertLegibleKeyAndResigned(_ c: FredArchiveConsentController, _ state: String,
                                             file: StaticString = #filePath, line: UInt = #line) throws {
        c.window.makeKey()
        consentPump()
        try assertLegible(c, "\(state), key", file: file, line: line)
        c.window.resignKey()
        consentPump()
        try assertLegible(c, "\(state), resigned", file: file, line: line)
    }

    func testEveryStateOfTheSheetIsLegibleWhetherOrNotItsWindowIsKey() throws {
        consentSurface(log: ConsentLog())
        var c = try openConsent()
        try assertLegibleKeyAndResigned(c, "asking")
        sut.model.isConnected = false
        consentPump()
        try assertLegibleKeyAndResigned(c, "disconnected")
        sut.model.isConnected = true
        consentPump()

        personPresses(c.grantButton, in: c)
        try assertLegibleKeyAndResigned(c, "waiting")
        consentUpdate(.signingIn, prompt: try devicePrompt())
        try assertLegibleKeyAndResigned(c, "signing in")
        consentUpdate(.failed)
        try assertLegibleKeyAndResigned(c, "stays off")

        c = try grantAndSignIn(ConsentLog())
        consentUpdate(.adminApprovalRequired)
        try assertLegibleKeyAndResigned(c, "needs admin")
    }
}

// MARK: - Undo button keyboard
//
// The toast's Undo is reachable and usable from the keyboard with Full Keyboard Access off. Keys go through the
// window to whatever has focus; only `window.firstResponder` says where focus is.

@MainActor
extension FredSurfaceViewTests {

    private enum UndoKey {
        static let tab: (UInt16, String) = (48, "\t")
        static let backTab: (UInt16, String) = (48, "\u{19}")
        static let space: (UInt16, String) = (49, " ")
        static let returnKey: (UInt16, String) = (36, "\r")
        static let enter: (UInt16, String) = (76, "\u{3}")
    }

    private func typeKey(_ key: (UInt16, String), in w: NSWindow, _ modifiers: NSEvent.ModifierFlags = [],
                         isARepeat: Bool = false) {
        w.sendEvent(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: modifiers,
                                     timestamp: ProcessInfo.processInfo.systemUptime,
                                     windowNumber: w.windowNumber, context: nil, characters: key.1,
                                     charactersIgnoringModifiers: key.1, isARepeat: isARepeat, keyCode: key.0)!)
        settle()
    }

    /// Needs you, Inbox and Calendar all have rows, in a key window, showing `tab`.
    private func tabbedRig(_ store: FredArchiveStore, tab: FredTab) throws -> ArchiveKeyWindow {
        let w = try commandZRig(store)
        let rows: [[String: Any]] = [["id": "mail:m-3", "source": "mail", "kind": "unread_mail", "title": "subject 3",
                                      "from": "Sender 3", "at": isoOut.string(from: now), "dimmed": false]]
        sut.model = FredSurfaceModel(
            mailbox: try numberedInbox(4),
            calendar: try calendar(events: [engSync]),
            needsYou: try decode(FredNeedsYouSnapshot.self, ["rows": rows, "count": 1, "summary": "has_items"]),
            sources: try decode([FredSourceStatus].self, json: #"[{"source":"mail","state":"live","has_data":true}]"#))
        sut.selectTab(tab)
        settle()
        return w
    }

    private func assertFocus(_ identifier: String, in w: NSWindow, _ why: String = "",
                             file: StaticString = #filePath, line: UInt = #line) throws {
        let view: NSView = try requireView(identifier, file: file, line: line)
        XCTAssertTrue(w.firstResponder === view,
                      "focus should be on \(identifier), is on \(describeFocus(w)). \(why)", file: file, line: line)
    }

    private func describeFocus(_ w: NSWindow) -> String {
        guard let responder = w.firstResponder else { return "nothing" }
        return (responder as? NSView).map { "\(type(of: $0)) \($0.accessibilityIdentifier())" }
            ?? "\(type(of: responder))"
    }

    /// Tab from `table` to the toast's Undo.
    private func tabToUndo(from table: String, in w: NSWindow,
                           file: StaticString = #filePath, line: UInt = #line) throws {
        try focus(table)
        typeKey(UndoKey.tab, in: w)
        try assertFocus("fred.undo.toast.button", in: w, "Tab from \(table)", file: file, line: line)
    }

    private var leftTables: [(tab: FredTab, table: String)] {
        [(.mail, "fred.inbox.table"), (.needsYou, "fred.needs.table"), (.calendar, "fred.calendar.table")]
    }

    func testTabFromEachLeftPaneListReachesUndoAndShiftTabReturnsToThatList() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let w = try tabbedRig(store, tab: .mail)
        _ = commit("m-1", store, log)
        settle()

        for (tab, table) in leftTables {
            sut.selectTab(tab)
            settle()
            try tabToUndo(from: table, in: w)
            typeKey(UndoKey.backTab, in: w, .shift)
            try assertFocus(table, in: w, "Shift-Tab from Undo")
        }
        XCTAssertEqual(log.undos, [], "moving focus undoes nothing")
    }

    func testTabDoesNotReachUndoWhenThereIsNoToast() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let w = try tabbedRig(store, tab: .mail)
        func assertTabAvoidsUndo(_ why: String, line: UInt = #line) throws {
            for (tab, table) in leftTables {
                sut.selectTab(tab)
                settle()
                try focus(table)
                typeKey(UndoKey.tab, in: w)
                XCTAssertFalse(try undoButton() === w.firstResponder, "\(why): \(table)", line: line)
            }
        }

        try assertTabAvoidsUndo("nothing archived")
        _ = commit("m-1", store, log)
        settle()
        fireToastExpiry()
        try assertTabAvoidsUndo("toast expired")
    }

    func testSpaceReturnAndKeypadEnterOnUndoEachUndoExactlyOnce() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let w = try commandZRig(store)

        for (i, key) in [UndoKey.space, UndoKey.returnKey, UndoKey.enter].enumerated() {
            let request = commit("m-\(i)", store, log)
            settle()
            try tabToUndo(from: "fred.inbox.table", in: w)
            typeKey(key, in: w)
            XCTAssertEqual(log.undos.count, i + 1, "keyCode \(key.0)")
            XCTAssertEqual(log.undos.last, "\(request) m-\(i)", "keyCode \(key.0)")
        }
    }

    func testAHeldKeyOnUndoUndoesNothing() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let w = try commandZRig(store)
        _ = commit("m-1", store, log)
        settle()
        try tabToUndo(from: "fred.inbox.table", in: w)

        for key in [UndoKey.space, UndoKey.returnKey, UndoKey.enter] {
            typeKey(key, in: w, isARepeat: true)
            XCTAssertEqual(log.undos, [], "keyCode \(key.0)")
        }
        _ = try toastView()
    }

    func testShowingTheUndoToastNeverMovesFocus() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let w = try tabbedRig(store, tab: .mail)
        XCTAssertTrue(w.makeFirstResponder(nil))
        _ = commit("m-0", store, log)
        settle()
        XCTAssertTrue(w.firstResponder === w, "focus is on \(describeFocus(w))")

        fireToastExpiry()
        try focus("fred.today.table")
        _ = commit("m-1", store, log)
        settle()
        try assertFocus("fred.today.table", in: w)
    }

    func testWhenTheToastExpiresOrIsUndoneUnderFocusFocusMovesToTheInboxList() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let w = try commandZRig(store)

        _ = commit("m-1", store, log)
        settle()
        try tabToUndo(from: "fred.inbox.table", in: w)
        fireToastExpiry()
        try assertFocus("fred.inbox.table", in: w, "after expiry")

        _ = commit("m-2", store, log)
        settle()
        try tabToUndo(from: "fred.inbox.table", in: w)
        typeKey(UndoKey.space, in: w)
        try assertFocus("fred.inbox.table", in: w, "after Undo")
    }

    func testWhenAnErrorNoticeReplacesTheToastUnderFocusFocusMovesToTheInboxList() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let w = try commandZRig(store)
        let request = commit("m-1", store, log)
        settle()
        try tabToUndo(from: "fred.inbox.table", in: w)

        store.archiveOutcome(requestId: request, .network)
        settle()

        XCTAssertFalse(isShown(toastID), "precondition: the notice took the toast's place")
        try assertFocus("fred.inbox.table", in: w)
    }

    func testWhenTheToastGoesWithTheInboxHiddenFocusMovesToTheVisibleList() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let w = try tabbedRig(store, tab: .mail)

        for (i, (tab, table)) in leftTables.filter({ $0.tab != .mail }).enumerated() {
            sut.selectTab(.mail)
            _ = commit("m-\(i)", store, log)
            settle()
            try tabToUndo(from: "fred.inbox.table", in: w)
            sut.selectTab(tab)
            settle()
            fireToastExpiry()
            try assertFocus(table, in: w)
        }
    }

    func testWhenTheToastGoesInTheSlackTabNothingKeepsFocus() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let w = try tabbedRig(store, tab: .mail)
        _ = commit("m-1", store, log)
        settle()
        try tabToUndo(from: "fred.inbox.table", in: w)
        sut.selectTab(.slack)
        settle()

        fireToastExpiry()

        XCTAssertTrue(w.firstResponder === w, "focus is on \(describeFocus(w))")
    }

    func testTheToastGoingAwayLeavesFocusElsewhereAlone() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let w = try tabbedRig(store, tab: .mail)
        _ = commit("m-1", store, log)
        settle()
        try focus("fred.today.table")

        fireToastExpiry()

        try assertFocus("fred.today.table", in: w)
    }

    func testANewerArchiveKeepsFocusOnUndo() throws {
        let log = RequestLog(); let store = archiveStore(log)
        let w = try commandZRig(store)
        _ = commit("m-1", store, log, subject: "Budget")
        settle()
        try tabToUndo(from: "fred.inbox.table", in: w)

        let newer = commit("m-2", store, log, subject: "Lunch")
        settle()

        try assertFocus("fred.undo.toast.button", in: w)
        typeKey(UndoKey.returnKey, in: w)
        XCTAssertEqual(log.undos, ["\(newer) m-2"])
    }
}

// MARK: - "Moving back…" (AC20)
//
// The daemon says in `fred_state.archive` where each message being archived has got to. An Inbox row whose
// message is `moving_back` says so, on screen and aloud. No other state, and no other row, does.

@MainActor
extension FredSurfaceViewTests {

    private var movingBackID: String { "fred.row.movingBack" }

    private func publishArchive(_ mailbox: MailboxSnapshot, _ rows: [FredArchiveRow]) {
        sut.model = FredSurfaceModel(mailbox: mailbox, calendar: nil, isConnected: true, archiveRows: rows)
        sut.layoutSubtreeIfNeeded()
    }

    private func movingBack(_ id: String) -> FredArchiveRow { FredArchiveRow(messageId: id, state: .movingBack) }

    /// `m-0`, `m-1`, `m-2`, newest first, so row i is `m-i`.
    private func threeMessages(without gone: Set<Int> = []) throws -> MailboxSnapshot {
        try mailbox(items: (0..<3).filter { !gone.contains($0) }.map {
            Mail(from: "Sender \($0) <s@x.com>", subject: "subject \($0)", ago: TimeInterval(60 * ($0 + 1)),
                 id: "m-\($0)")
        })
    }

    /// The subjects of the rows that show the marker. Also checks that each row's spoken label agrees.
    private func markedSubjects(file: StaticString = #filePath, line: UInt = #line) throws -> [String] {
        var out: [String] = []
        for row in 0..<(try rowCount("fred.inbox.table", file: file, line: line)) {
            let marker = try rowField("fred.inbox.table", row, movingBackID, file: file, line: line)
            let spoken = try rowLabel("fred.inbox.table", row, file: file, line: line)
            XCTAssertEqual(spoken.contains("Moving back…"), !marker.isHidden,
                           "row \(row) says one thing and shows another: \(spoken)", file: file, line: line)
            if !marker.isHidden {
                XCTAssertEqual(marker.stringValue, "Moving back…", file: file, line: line)
                out.append(try rowField("fred.inbox.table", row, "fred.row.subject", file: file, line: line).stringValue)
            }
        }
        return out
    }

    func testARowBeingMovedBackShowsAndSpeaksMovingBackAndOtherRowsDoNot() throws {
        let mail = try threeMessages()
        makeView(mailbox: mail)
        publishArchive(mail, [movingBack("m-1")])

        XCTAssertEqual(try markedSubjects(), ["subject 1"])
        XCTAssertTrue(visible(try rowField("fred.inbox.table", 1, movingBackID)))
    }

    func testPendingArchivedAndUnrecognisedStatesShowNoMarker() throws {
        let mail = try threeMessages()
        makeView(mailbox: mail)
        publishArchive(mail, [FredArchiveRow(messageId: "m-0", state: .pending),
                              FredArchiveRow(messageId: "m-1", state: .archived),
                              FredArchiveRow(messageId: "m-2", state: .unknown)])

        XCTAssertEqual(try markedSubjects(), [])
    }

    func testARowForAMessageThatIsNotListedMarksNothing() throws {
        let mail = try threeMessages()
        makeView(mailbox: mail)
        publishArchive(mail, [movingBack("m-99"), movingBack("")])

        XCTAssertEqual(try markedSubjects(), [])
        XCTAssertEqual(try rowCount("fred.inbox.table"), 3, "no row is invented for it")
    }

    func testTheMarkerMatchesTheWholeIdIncludingTheAccountPrefix() throws {
        let mail = try mailbox(items: [
            Mail(from: "A <a@x.com>", subject: "work", ago: 60, id: "work:abc", account: "work"),
            Mail(from: "B <b@x.com>", subject: "personal", ago: 120, id: "personal:abc", account: "personal"),
        ])
        makeView(mailbox: mail)

        publishArchive(mail, [movingBack("personal:abc")])
        XCTAssertEqual(try markedSubjects(), ["personal"], "the same native id in another account is another message")

        publishArchive(mail, [movingBack("abc")])
        XCTAssertEqual(try markedSubjects(), [], "the id without its account prefix names neither")
    }

    func testTheMarkerSurvivesAClockRefresh() throws {
        let mail = try threeMessages()
        makeView(mailbox: mail)
        publishArchive(mail, [movingBack("m-1")])

        sut.refreshClock()
        advance(to: now.addingTimeInterval(10 * 60))

        XCTAssertEqual(try markedSubjects(), ["subject 1"])
        XCTAssertEqual(try rowField("fred.inbox.table", 1, "fred.row.time").stringValue, "12 min ago")
    }

    func testTheMarkerGoesWhenTheNextModelNoLongerSaysMovingBack() throws {
        let mail = try threeMessages()
        makeView(mailbox: mail)
        let nextRows: [[FredArchiveRow]] = [[], [FredArchiveRow(messageId: "m-1", state: .archived)]]

        for next in nextRows {
            publishArchive(mail, [movingBack("m-1")])
            XCTAssertEqual(try markedSubjects(), ["subject 1"])
            publishArchive(mail, next)
            XCTAssertEqual(try markedSubjects(), [], "after \(next)")
        }
    }

    func testAModelThatSaysNothingAboutArchivingShowsNoMarker() throws {
        let mail = try threeMessages()
        makeView(mailbox: mail)
        XCTAssertEqual(try markedSubjects(), [])

        publishArchive(mail, [movingBack("m-1")])
        render(mailbox: mail)
        XCTAssertEqual(try markedSubjects(), [], "a model built without archive rows carries none over")
    }

    func testTheMarkerStaysWithItsMessageWhenTheRowsMove() throws {
        makeView(mailbox: try threeMessages())
        publishArchive(try threeMessages(), [movingBack("m-1")])
        XCTAssertEqual(try markedSubjects(), ["subject 1"])

        publishArchive(try threeMessages(without: [0]), [movingBack("m-1")])
        XCTAssertEqual(try markedSubjects(), ["subject 1"], "it moved up a row")

        publishArchive(try threeMessages(without: [1]), [movingBack("m-1")])
        XCTAssertEqual(try markedSubjects(), [], "no other message inherits it")
    }

    func testTheSpokenLabelSaysMovingBackOnlyWhenAsked() throws {
        let item = try XCTUnwrap(try threeMessages().items.first)

        XCTAssertTrue(FredPresentation.inboxSpokenLabel(item, now: now, movingBack: true).contains("Moving back…"))
        XCTAssertFalse(FredPresentation.inboxSpokenLabel(item, now: now, movingBack: false).contains("Moving back…"))
        XCTAssertFalse(FredPresentation.inboxSpokenLabel(item, now: now).contains("Moving back…"))
    }

    // MARK: The frame and the store

    /// A `fred_state` frame as the Mac client decodes it, with `archive` set to the given JSON value.
    private func archiveRows(inFrameWith archive: Any?,
                             file: StaticString = #filePath, line: UInt = #line) throws -> [FredArchiveRow] {
        var object: [String: Any] = [
            "type": "fred_state",
            "mailbox": ["unread_count": 0, "items": [Any](), "stale": false] as [String: Any],
            "calendar": ["events": [Any](), "sweater": "sage", "stale": false] as [String: Any],
        ]
        if let archive { object["archive"] = archive }
        guard case .fredState(_, _, _, _, let rows) = try SlackTestFixtures.decode(object) else {
            XCTFail("the whole frame should still decode as .fredState", file: file, line: line)
            throw CocoaError(.coderReadCorrupt)
        }
        return rows
    }

    func testTheFramesArchiveListIsDecoded() throws {
        let rows = try archiveRows(inFrameWith: [
            ["message_id": "work:abc", "state": "moving_back"],
            ["message_id": "m-1", "state": "pending"],
            ["message_id": "m-2", "state": "archived"],
        ])

        XCTAssertEqual(rows, [movingBack("work:abc"), FredArchiveRow(messageId: "m-1", state: .pending),
                              FredArchiveRow(messageId: "m-2", state: .archived)])
    }

    func testAMissingOrWrongTypedArchiveFieldGivesNoRowsAndTheFrameStillDecodes() throws {
        XCTAssertEqual(try archiveRows(inFrameWith: nil), [], "an older daemon")
        XCTAssertEqual(try archiveRows(inFrameWith: NSNull()), [], "null")
        XCTAssertEqual(try archiveRows(inFrameWith: "moving_back"), [], "a string")
        XCTAssertEqual(try archiveRows(inFrameWith: 3), [], "a number")
        XCTAssertEqual(try archiveRows(inFrameWith: ["message_id": "m-1", "state": "moving_back"]), [],
                       "an object, not a list")
    }

    func testABadArchiveRowIsSkippedAndTheRestAreKept() throws {
        let archive: [Any] = [
            "nonsense",
            ["state": "moving_back"],
            ["message_id": 7, "state": "moving_back"] as [String: Any],
            ["message_id": "m-1", "state": "moving_back"],
        ]

        XCTAssertEqual(try archiveRows(inFrameWith: archive), [movingBack("m-1")])
    }

    func testTheStorePublishesTheFramesArchiveRowsAndReplacesThemWithTheNextFrames() throws {
        let store = AppStore.shared
        defer {
            store.resetFredArchiveForTesting()
            store.daemonDisconnectedForTesting()
        }
        let mail = try threeMessages()
        let cal = try calendar()

        store.applyForTesting(.fredState(mailbox: mail, calendar: cal, needsYou: nil, sources: nil,
                                         archive: [movingBack("m-1")]))
        XCTAssertEqual(store.fredArchiveRows, [movingBack("m-1")])

        store.applyForTesting(.fredState(mailbox: mail, calendar: cal, needsYou: nil, sources: nil))
        XCTAssertEqual(store.fredArchiveRows, [], "each frame carries the whole list")
    }
}


// MARK: - Inbox options menu
//
// The pull-down on the Inbox pane header that turns archive on and off. Item 0 is the button's own title,
// item 1 the one archive item; an item is chosen the way AppKit sends it.

@MainActor
extension FredSurfaceViewTests {

    private var offCapabilities: [FredArchiveCapability] { [.off, .signingIn, .failed, .adminApprovalRequired] }

    private func inboxMenuButton(file: StaticString = #filePath, line: UInt = #line) throws -> NSPopUpButton {
        try requireView("fred.inbox.menu", file: file, line: line)
    }

    private func archiveItem(file: StaticString = #filePath, line: UInt = #line) throws -> NSMenuItem {
        let button = try inboxMenuButton(file: file, line: line)
        XCTAssertEqual(button.numberOfItems, 2, "the title and one archive item", file: file, line: line)
        return try XCTUnwrap(button.item(at: 1), file: file, line: line)
    }

    private func chooseArchiveItem(file: StaticString = #filePath, line: UInt = #line) throws {
        let menu = try XCTUnwrap(try inboxMenuButton(file: file, line: line).menu, file: file, line: line)
        menu.update()
        menu.performActionForItem(at: 1)
        consentPump()
    }

    func testTheInboxHasAPullDownOptionsButton() throws {
        consentSurface(log: ConsentLog())
        let button = try inboxMenuButton()

        XCTAssertTrue(visible(button))
        XCTAssertGreaterThan(button.frame.width, 0)
        XCTAssertGreaterThan(button.frame.height, 0)
        XCTAssertTrue(button.pullsDown)
        XCTAssertEqual(button.accessibilityLabel(), "Inbox options")
        XCTAssertEqual(button.item(at: 0)?.attributedTitle?.string, "\u{22EF}")
    }

    func testTheMenuOffersEnableArchiveUntilArchiveIsOnAndThenTurnOffArchive() throws {
        consentSurface(log: ConsentLog())
        for capability in offCapabilities + [.on] {
            consentUpdate(capability)
            let item = try archiveItem()
            XCTAssertTrue(visible(try inboxMenuButton()), "\(capability)")
            XCTAssertEqual(item.title,
                           capability == .on ? FredArchiveWording.turnOffArchive : FredArchiveWording.enableArchive,
                           "\(capability)")
            try inboxMenuButton().menu?.update()
            XCTAssertTrue(item.isEnabled, "\(capability)")
        }
    }

    func testChoosingEnableArchiveOpensTheConsentSheetWithoutGrantingAnything() throws {
        for capability in offCapabilities {
            let log = ConsentLog()
            consentSurface(capability, log: log)

            try chooseArchiveItem()

            let sheet = try XCTUnwrap(sut.archiveConsentController, "\(capability)")
            XCTAssertTrue(sheet.window.sheetParent === window, "\(capability)")
            XCTAssertEqual(log.grants, 0, "\(capability)")
            XCTAssertEqual(log.turnOffs, 0, "\(capability)")
        }
    }

    func testChoosingTurnOffArchiveTurnsItOffAtOnceWithNoSheetOrConfirmation() throws {
        let log = ConsentLog()
        consentSurface(.on, log: log)

        try chooseArchiveItem()

        XCTAssertEqual(log.turnOffs, 1)
        XCTAssertEqual(log.grants, 0)
        XCTAssertNil(sut.archiveConsentController)
        XCTAssertNil(window?.attachedSheet)
    }

    func testTheTitleStaysTurnOffArchiveUntilTheDaemonReportsTheChange() throws {
        consentSurface(.on, log: ConsentLog())

        try chooseArchiveItem()
        sut.refreshClock()
        XCTAssertEqual(try archiveItem().title, FredArchiveWording.turnOffArchive)

        consentUpdate(.off)
        XCTAssertEqual(try archiveItem().title, FredArchiveWording.enableArchive)
    }

    func testThereIsNoOptionsButtonWhenTheDaemonCannotArchive() throws {
        consentSurface(.on, log: ConsentLog())
        consentUpdate(.unsupported)
        XCTAssertFalse(visible(try inboxMenuButton()))

        consentUpdate(.off)
        XCTAssertTrue(visible(try inboxMenuButton()), "it comes back")
    }

    func testThereIsNoOptionsButtonWithoutConsentActions() throws {
        for capability in offCapabilities + [.on, .unsupported] {
            consentSurface(capability, log: nil)
            XCTAssertFalse(visible(try inboxMenuButton()), "\(capability)")
        }
    }

    func testWhileDisconnectedTheItemIsDisabledSaysWhyAndDoesNothing() throws {
        for capability in offCapabilities + [.on] {
            let log = ConsentLog()
            consentSurface(capability, isConnected: false, log: log)
            try inboxMenuButton().menu?.update()
            let item = try archiveItem()

            XCTAssertFalse(item.isEnabled, "\(capability)")
            XCTAssertEqual(item.toolTip, "Not connected to nostromd", "\(capability)")
            try chooseArchiveItem()
            XCTAssertNil(sut.archiveConsentController, "\(capability)")
            XCTAssertNil(window?.attachedSheet, "\(capability)")
            XCTAssertEqual(log.turnOffs, 0, "\(capability)")
            XCTAssertEqual(log.grants, 0, "\(capability)")

            sut.model.isConnected = true
            consentPump()
            try inboxMenuButton().menu?.update()
            XCTAssertTrue(try archiveItem().isEnabled, "\(capability), reconnected")
        }
    }

    func testRerenderingUpdatesTheSameButtonAndItemSoAnOpenMenuStaysOpen() throws {
        consentSurface(log: ConsentLog())
        let button = try inboxMenuButton()
        let menu = try XCTUnwrap(button.menu)
        let item = try archiveItem()

        func assertSame(_ step: String) throws {
            XCTAssertTrue(try inboxMenuButton() === button, step)
            XCTAssertTrue(button.menu === menu, step)
            XCTAssertTrue(try archiveItem() === item, step)
        }
        for capability in [FredArchiveCapability.signingIn, .on, .failed, .unsupported, .adminApprovalRequired] {
            consentUpdate(capability)
            try assertSame("\(capability)")
        }
        sut.model.isConnected = false
        consentPump()
        try assertSame("disconnected")
        sut.refreshClock()
        try assertSame("30 s refresh")
    }

    func testTheHeaderTextNeverRunsUnderTheButtonAndGetsTheWidthBackWithoutIt() throws {
        let many = try mailbox(unread: 1_234_567_890, items: [Mail(from: "Ann <a@x.com>", subject: "hello")])
        consentSurface(mailbox: many, log: ConsentLog())

        for width in [CGFloat(900), 320] {
            window?.setContentSize(NSSize(width: width, height: 420))
            consentUpdate(.off)
            sut.layoutSubtreeIfNeeded()
            let button = try inboxMenuButton()
            let header: NSTextField = try requireView("fred.inbox.header")
            let pane: NSView = try requireView("fred.inbox.pane")
            let buttonFrame = frameInSurface(button)
            let withButton = header.frame.width

            XCTAssertTrue(visible(button), "width \(width)")
            XCTAssertGreaterThan(buttonFrame.width, 0, "width \(width)")
            XCTAssertTrue(frameInSurface(pane).insetBy(dx: -0.5, dy: -0.5).contains(buttonFrame), "width \(width)")
            XCTAssertFalse(frameInSurface(header).intersects(buttonFrame), "width \(width)")

            consentUpdate(.unsupported)
            sut.layoutSubtreeIfNeeded()
            XCTAssertGreaterThan(header.frame.width, withButton, "width \(width)")
        }
    }

    func testTheButtonTitleIsLegibleOnTheDarkPaneInAnyAppearance() throws {
        consentSurface(log: ConsentLog())
        let title = try XCTUnwrap(try inboxMenuButton().item(at: 0)?.attributedTitle)
        XCTAssertGreaterThan(title.length, 0)
        guard title.length > 0 else { return }
        let color = try XCTUnwrap(title.attribute(.foregroundColor, at: 0, effectiveRange: nil) as? NSColor)

        func resolved(_ name: NSAppearance.Name) -> NSColor? {
            var out: NSColor?
            NSAppearance(named: name)?.performAsCurrentDrawingAppearance { out = color.usingColorSpace(.sRGB) }
            return out
        }
        XCTAssertEqual(resolved(.aqua), resolved(.darkAqua), "not a dynamic colour")
        for background in [Theme.bg, Theme.bgBar] {
            XCTAssertGreaterThanOrEqual(TerminalChromeModel.contrastRatio(color, background), 4.5)
        }
    }

    func testTheMenuHasNoKeyEquivalentsAndNoArchiveCommand() throws {
        consentSurface(log: ConsentLog())
        for capability in offCapabilities + [.on] {
            consentUpdate(capability)
            let items = try XCTUnwrap(try inboxMenuButton().menu).items
            for item in items {
                XCTAssertEqual(item.keyEquivalent, "", "\(capability): \(item.title)")
                XCTAssertNotEqual(item.title, "Archive", "\(capability)")
            }
        }
    }

    func testOnlyTheInboxPaneHasTheOptionsButton() throws {
        consentSurface(.on, log: ConsentLog())
        func buttons(in view: NSView) -> [NSPopUpButton] {
            let own = (view as? NSPopUpButton).map { [$0] } ?? []
            return own + view.subviews.flatMap { buttons(in: $0) }
        }
        let inboxPane: NSView = try requireView("fred.inbox.pane")

        let found = buttons(in: sut).filter { $0.accessibilityIdentifier() == "fred.inbox.menu" }
        XCTAssertEqual(found.count, 1)
        XCTAssertTrue(found.first?.isDescendant(of: inboxPane) ?? false)
        for id in ["fred.today.menu", "fred.calendar.menu", "fred.needs.menu"] {
            XCTAssertNil(find(id, in: sut), id)
        }
    }

    func testAfterPermissionIsWithdrawnTheNextArchiveAttemptOpensTheConsentSheet() throws {
        let sent = ArchiveLog()
        let consent = ConsentLog()
        let store = recordingStore(sent)
        consentSurface(.on, mailbox: try inbox(2), log: consent, archive: store)
        sut.archivePermit = { _, _, _ in .human(sourcePid: nil, sourceState: nil) }

        store.setAvailability(.needsConsent)
        consentUpdate(.off)
        sut.requestArchive(messageId: "m-0", origin: .menu, event: nil, control: sut)
        consentPump()

        let sheet = try XCTUnwrap(sut.archiveConsentController)
        XCTAssertTrue(sheet.window.sheetParent === window)
        XCTAssertEqual(sent.ids, [], "nothing is archived")
        XCTAssertEqual(consent.grants, 0)
    }
}

// MARK: - Sign-in (Microsoft browser flow)

@MainActor
extension FredSurfaceViewTests {

    private static let microsoftAuthURL = "https://login.microsoftonline.com/common/oauth2/v2.0/authorize"
        + "?client_id=abc&response_type=code&redirect_uri=http%3A%2F%2Flocalhost%3A53682&state=xyz"

    private func microsoftPrompt(account: String? = nil, notice: String? = nil) -> Prompt {
        Prompt(uri: Self.microsoftAuthURL, code: "", expires: at("09:42"),
               kind: "browser", account: account, provider: "microsoft", notice: notice)
    }

    func testAMicrosoftBrowserPromptOffersASignInButtonAndNoCode() throws {
        for (account, intro) in [(nil, "Sign in to Microsoft 365"),
                                 ("work", "Sign in to Microsoft 365 (work)")] as [(String?, String)] {
            let (m, c) = try unauthenticated(microsoftPrompt(account: account))
            makeView(mailbox: m, calendar: c)

            for pane in ["inbox", "today"] {
                let id = "fred.\(pane).signin"
                XCTAssertTrue(isShown(id), pane)
                XCTAssertEqual(try text("\(id).intro"), intro)
                let button: NSButton = try requireView("\(id).url")
                XCTAssertEqual(button.attributedTitle.string, "Open Microsoft sign-in")
                XCTAssertEqual(try text("\(id).expiry"), "Link expires at 9:42 am")
                XCTAssertTrue(isShown("\(id).hint"))
                XCTAssertEqual(try text("\(id).hint"), "Finish signing in with the browser on this Mac.")
                XCTAssertFalse(isShown("\(id).code"))
                XCTAssertFalse(isShown("\(id).copy"))
                XCTAssertFalse(isShown("\(id).notice"))
            }
            XCTAssertFalse(allText().contains { $0.contains("login.microsoftonline.com") }, "the URL is not shown")
        }
    }

    func testTheSignInHintIsForMicrosoftBrowserPromptsOnly() throws {
        for prompt in [browserPrompt(), signInPrompt()] {
            let (m, c) = try unauthenticated(prompt)
            makeView(mailbox: m, calendar: c)
            XCTAssertFalse(isShown("fred.inbox.signin.hint"), prompt.kind ?? "device code")
        }
    }

    func testThePaneShowsWhyTheLastSignInFailed() throws {
        let why = "Microsoft refused the sign-in (AADSTS700016)"
        let (m, c) = try unauthenticated(microsoftPrompt(notice: why))
        makeView(mailbox: m, calendar: c)

        for pane in ["inbox", "today"] {
            XCTAssertTrue(isShown("fred.\(pane).signin.notice"), pane)
            XCTAssertEqual(try text("fred.\(pane).signin.notice"), why)
        }

        let (m2, c2) = try unauthenticated(microsoftPrompt())
        render(mailbox: m2, calendar: c2)
        XCTAssertFalse(isShown("fred.inbox.signin.notice"), "gone once the daemon stops sending it")
    }

    func testAPromptDecodesItsNoticeAndAnOlderOneHasNone() throws {
        let with = try decode(DeviceFlowPrompt.self, promptJSON(microsoftPrompt(notice: "why")))
        let without = try decode(DeviceFlowPrompt.self, promptJSON(microsoftPrompt()))
        XCTAssertEqual(with.notice, "why")
        XCTAssertNil(without.notice)
    }

    func testAHumanGestureOpensTheMicrosoftSignInPageOnce() throws {
        let v = try signInView(uri: Self.microsoftAuthURL, provider: "microsoft", verdict: human)
        v.view.openURL()
        XCTAssertEqual(v.opened(), [URL(string: Self.microsoftAuthURL)!])
    }

    func testARefusedGestureOpensNothingFromTheMicrosoftSignInButton() throws {
        for reason in [HumanGestureRefusal.appControl, .accessibilityPress] {
            let v = try signInView(uri: Self.microsoftAuthURL, provider: "microsoft",
                                   verdict: .refused(reason: reason))
            v.view.openURL()
            XCTAssertEqual(v.opened(), [], "\(reason)")
            XCTAssertEqual(v.permitted(), 1, "the gesture check ran")
        }
    }

    func testEachProvidersPromptOpensOnlyThatProvidersSignInPage() throws {
        let cases: [(provider: String, uri: String)] = [
            ("google", Self.microsoftAuthURL),
            ("microsoft", Self.googleAuthURL),
            ("microsoft", "https://login.microsoftonline.com.evil.example/common"),
        ]
        for c in cases {
            let v = try signInView(uri: c.uri, provider: c.provider, verdict: human)
            v.view.openURL()
            XCTAssertEqual(v.opened(), [], "\(c.provider): \(c.uri)")
        }
    }

    func testTheMicrosoftSignInHostCheck() throws {
        let accepted = [Self.microsoftAuthURL, "HTTPS://LOGIN.MICROSOFTONLINE.COM/common",
                        "https://login.microsoftonline.com:443/common"]
        for s in accepted {
            XCTAssertTrue(FredWebLink.isMicrosoftSignIn(try XCTUnwrap(URL(string: s))), "should accept \(s)")
        }
        let rejected = ["http://login.microsoftonline.com/common",
                        "https://login.microsoftonline.com.evil.example/common",
                        "https://login-microsoftonline.com/common",
                        "https://sub.login.microsoftonline.com/",
                        "https://microsoftonline.com/",
                        "https://user@login.microsoftonline.com/",
                        "https://user:pw@login.microsoftonline.com/",
                        "https://login.microsoftonline.com:8443/",
                        "https://evil.example/login.microsoftonline.com",
                        "file:///etc/passwd", "javascript:alert(1)"]
        for s in rejected {
            if let url = URL(string: s) {
                XCTAssertFalse(FredWebLink.isMicrosoftSignIn(url), "should reject \(s)")
            }
        }
    }

    // MARK: Consent sheet

    private func microsoftDecoded() throws -> DeviceFlowPrompt {
        try decode(DeviceFlowPrompt.self, promptJSON(microsoftPrompt()))
    }

    func testTheConsentSheetOffersTheMicrosoftSignInButtonWithoutACode() throws {
        consentSurface(.signingIn, prompt: try microsoftDecoded(), log: ConsentLog())
        let c = try openConsent()

        let button: NSButton = try sheetView("signin.url", in: c)
        XCTAssertEqual(button.attributedTitle.string, "Open Microsoft sign-in")
        XCTAssertTrue(sheetShows("signin.hint", in: c))
        XCTAssertFalse(sheetShows("signin.code", in: c))
    }

    func testTheConsentSheetSaysWhyTheSignInFailedAndThatArchiveStaysOff() throws {
        let why = "Could not reach Microsoft. Please try again."
        let c = try grantAndSignIn(ConsentLog())

        consentUpdate(.failed, message: why)

        let message: NSTextField = try sheetView("message", in: c)
        XCTAssertTrue(visible(message))
        XCTAssertTrue(message.stringValue.hasPrefix(why), message.stringValue)
        XCTAssertTrue(message.stringValue.hasSuffix(FredArchiveWording.staysOff), message.stringValue)
    }

    func testNotNowAndCancelShowOnlyThatArchiveStaysOff() throws {
        consentSurface(log: ConsentLog())
        let notNow = try openConsent()
        consentUpdate(.off, message: "an earlier failure")
        press(notNow.notNowButton)
        try assertMessage(FredArchiveWording.staysOff, in: notNow)
        press(notNow.closeButton)
        consentPump()

        let cancelled = try grantAndSignIn(ConsentLog())
        consentUpdate(.signingIn, prompt: try microsoftDecoded(), message: "an earlier failure")
        press(cancelled.cancelButton)
        try assertMessage(FredArchiveWording.staysOff, in: cancelled)
    }
}
