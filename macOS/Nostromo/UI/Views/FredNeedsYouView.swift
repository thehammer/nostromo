import AppKit
import NostromoKit

// MARK: - Presentation (pure)

/// One line of the Needs you list: a daemon row, or the closing "and N more in Mail".
enum FredNeedsYouItem: Equatable {
    case row(NeedsYouRow)
    case more(Int)
}

enum FredNeedsYouPresentation {

    static func sourceWord(_ source: FredSourceKind) -> String { FredStateWording.sourceName(source) }

    /// SF Symbol for the source; `number` is reserved for Slack.
    static func glyphName(_ source: FredSourceKind) -> String {
        switch source {
        case .mail: return "envelope"
        case .calendar: return "calendar"
        case .slack: return "number"
        case .unknown: return "questionmark.circle"
        }
    }

    /// "4 min ago" for something that happened; "at 3:05 pm" for a meeting or invite still ahead.
    static func timeText(_ date: Date?, now: Date, zone: TimeZone) -> String {
        guard let date else { return "" }
        if date > now { return "at \(FredPresentation.clockText(date, in: zone))" }
        return FredPresentation.relativeTime(date, now: now)
    }

    /// The one rule for Join: a meeting-soon row whose link the app will actually open (the same rule
    /// (`FredWebLink.isJoinable`) the click re-checks). Anything else shows no button and says nothing about joining.
    static func joinURL(for row: NeedsYouRow) -> URL? {
        row.kind == .meetingSoon ? FredWebLink.joinURL(from: row.joinUrl) : nil
    }

    /// "Mail, VIP, Contract for review, from Pat Lee, 4 min ago", plus "(not current)" for a dimmed row.
    static func spokenLabel(_ row: NeedsYouRow, now: Date, zone: TimeZone,
                            slackConversations: [SlackConversationRow] = []) -> String {
        var parts = [sourceWord(row.source)]
        if row.kind == .vipMail { parts.append("VIP") }
        if row.kind == .invite { parts.append("Invite") }
        let isSlack = row.source == .slack
        parts.append(isSlack ? slackTitle(row, conversations: slackConversations) : row.title)
        if !isSlack, let from = row.from, !from.isEmpty { parts.append("from \(from)") }
        let when = timeText(row.at, now: now, zone: zone)
        if !when.isEmpty { parts.append(when) }
        if joinURL(for: row) != nil { parts.append("Join available") }
        if row.dimmed { parts.append("(not current)") }
        return parts.joined(separator: ", ")
    }

    /// The conversation id inside a Slack row's id: "slack:<conversation>" or "slack:<conversation>:<ts>[:thread]".
    static func slackConversationId(_ row: NeedsYouRow) -> String? {
        guard row.source == .slack else { return nil }
        let parts = row.id.split(separator: ":", omittingEmptySubsequences: false)
        guard parts.count >= 2, parts[0] == "slack", !parts[1].isEmpty else { return nil }
        return String(parts[1])
    }

    /// Where a Slack row points: its conversation, the message (a mention's) and whether it stands for a thread
    /// ("slack:<conversation>:<ts>:thread"). The ts is dropped unless it looks like Slack's own.
    static func slackTarget(_ row: NeedsYouRow) -> (conversation: String, ts: String?, isThread: Bool)? {
        guard let conversation = slackConversationId(row) else { return nil }
        let parts = row.id.split(separator: ":", omittingEmptySubsequences: false).map(String.init)
        let ts = parts.count >= 3 && parts[2].range(of: "^[0-9]+\\.[0-9]+$", options: .regularExpression) != nil ? parts[2] : nil
        return (conversation, ts, row.kind == .slackThread || parts.last == "thread")
    }

    /// The line a Slack row shows: a DM "<from>: <title>", a mention "<from> in #<conversation>: <title>"
    /// (the conversation named only when `slack_state` has it), a thread "Reply in thread: <title>".
    /// Other kinds show their title as is.
    static func slackTitle(_ row: NeedsYouRow, conversations: [SlackConversationRow]) -> String {
        // Names and titles come from other people: cleaned of control and bidi characters and capped.
        let from = row.from.flatMap { FredSlackText.clean($0, limit: FredSlackText.nameLimit) }
        let title = FredSlackText.clean(row.title, limit: FredSlackText.titleLimit) ?? ""
        switch row.kind {
        case .slackDm:
            return from.map { "\($0): \(title)" } ?? title
        case .slackMention:
            let channel = slackConversationId(row).flatMap { id in
                conversations.first { $0.id == id }.flatMap { FredSlackText.clean($0.name, limit: FredSlackText.nameLimit) }
            }
            switch (from, channel) {
            case let (from?, channel?): return "\(from) in #\(channel): \(title)"
            case let (from?, nil): return "\(from): \(title)"
            default: return title
            }
        case .slackThread:
            return "Reply in thread: \(title)"
        case .meetingSoon, .invite, .unreadMail, .vipMail, .unknown:
            return title
        }
    }

    /// The wire carries only a count, so the hidden rows may not all be mail: no source is named.
    static func moreText(_ count: Int) -> String { "and \(count) more" }
}

// MARK: - Rows

final class FredNeedsYouRows: NSObject, NSTableViewDataSource, NSTableViewDelegate {
    private(set) var items: [FredNeedsYouItem] = []
    private var now = Date()
    private var zone = TimeZone.current
    private var slackConversations: [SlackConversationRow] = []
    /// The Join button was pressed for this URL.
    var onJoin: ((URL) -> Void)?

    func set(_ rows: [NeedsYouRow], more: Int, now: Date, zone: TimeZone, slackConversations: [SlackConversationRow] = []) {
        items = rows.map { .row($0) } + (more > 0 ? [.more(more)] : [])
        self.now = now
        self.zone = zone
        self.slackConversations = slackConversations
    }

    func item(at row: Int) -> FredNeedsYouItem? { items.indices.contains(row) ? items[row] : nil }

    /// Index of the first item satisfying `predicate`.
    func row(where predicate: (FredNeedsYouItem) -> Bool) -> Int? { items.firstIndex(where: predicate) }

    func numberOfRows(in tableView: NSTableView) -> Int { items.count }

    func tableViewSelectionDidChange(_ notification: Notification) {
        if let table = notification.object as? FredTable { table.onSelectionChange?(table) }
    }

    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        guard items.indices.contains(row) else { return nil }
        let cell = (tableView.makeView(withIdentifier: FredNeedsYouCell.reuseID, owner: nil) as? FredNeedsYouCell)
            ?? FredNeedsYouCell()
        cell.onJoin = { [weak self] url in self?.onJoin?(url) }
        cell.configure(items[row], now: now, zone: zone, slackConversations: slackConversations)
        return cell
    }
}

final class FredNeedsYouCell: NSTableCellView {
    static let reuseID = NSUserInterfaceItemIdentifier("fred.needs.cell")

    var onJoin: ((URL) -> Void)?

    private let glyph = NSImageView()
    private let title = NSTextField(labelWithString: "")
    private let detail = NSTextField(labelWithString: "")
    private let time = NSTextField(labelWithString: "")
    private let join = NSButton(title: "Join", target: nil, action: nil)
    private var joinURL: URL?

    init() {
        super.init(frame: .zero)
        identifier = Self.reuseID

        glyph.contentTintColor = Theme.fgMuted
        glyph.translatesAutoresizingMaskIntoConstraints = false
        glyph.widthAnchor.constraint(equalToConstant: 16).isActive = true
        glyph.setAccessibilityIdentifier("fred.needs.row.glyph")

        title.lineBreakMode = .byTruncatingTail
        title.textColor = Theme.fg
        title.setAccessibilityIdentifier("fred.needs.row.title")
        title.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        detail.font = .systemFont(ofSize: 11)
        detail.textColor = Theme.fgMuted
        detail.lineBreakMode = .byTruncatingTail
        detail.setAccessibilityIdentifier("fred.needs.row.from")
        detail.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        time.font = .systemFont(ofSize: 10)
        time.textColor = Theme.fgMuted
        time.setAccessibilityIdentifier("fred.needs.row.time")
        time.setContentHuggingPriority(.required, for: .horizontal)

        join.bezelStyle = .rounded
        join.controlSize = .small
        join.target = self
        join.action = #selector(joinPressed)
        join.setAccessibilityIdentifier("fred.needs.row.join")
        join.setAccessibilityLabel("Join meeting")

        let text = NSStackView(views: [title, detail])
        text.orientation = .vertical
        text.alignment = .leading
        text.spacing = 1

        let row = NSStackView(views: [glyph, text, time, join])
        row.orientation = .horizontal
        row.spacing = 8
        row.alignment = .centerY
        row.translatesAutoresizingMaskIntoConstraints = false
        addSubview(row)
        NSLayoutConstraint.activate([
            row.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 10),
            row.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -10),
            row.centerYAnchor.constraint(equalTo: centerYAnchor),
        ])
        setAccessibilityElement(true)
        setAccessibilityRole(.row)
    }

    required init?(coder: NSCoder) { fatalError("FredNeedsYouCell is built in code") }

    func configure(_ item: FredNeedsYouItem, now: Date, zone: TimeZone, slackConversations: [SlackConversationRow] = []) {
        switch item {
        case .row(let row):
            let source = FredNeedsYouPresentation.sourceWord(row.source)
            glyph.image = NSImage(systemSymbolName: FredNeedsYouPresentation.glyphName(row.source),
                                  accessibilityDescription: source)
            glyph.isHidden = false
            let isSlack = row.source == .slack
            title.stringValue = isSlack ? FredNeedsYouPresentation.slackTitle(row, conversations: slackConversations) : row.title
            title.font = .systemFont(ofSize: 12, weight: row.kind == .vipMail ? .semibold : .regular)
            // A Slack row says its source in words; the sender is already in its title.
            detail.stringValue = isSlack ? source : (row.from.map { FredPresentation.senderName($0) } ?? "")
            time.stringValue = FredNeedsYouPresentation.timeText(row.at, now: now, zone: zone)
            joinURL = FredNeedsYouPresentation.joinURL(for: row)
            join.isHidden = joinURL == nil
            alphaValue = row.dimmed ? 0.5 : 1
            setAccessibilityLabel(FredNeedsYouPresentation.spokenLabel(row, now: now, zone: zone,
                                                                       slackConversations: slackConversations))
        case .more(let count):
            glyph.image = NSImage(systemSymbolName: FredNeedsYouPresentation.glyphName(.mail),
                                  accessibilityDescription: "Mail")
            title.stringValue = FredNeedsYouPresentation.moreText(count)
            title.font = .systemFont(ofSize: 12)
            detail.stringValue = ""
            time.stringValue = ""
            joinURL = nil
            join.isHidden = true
            alphaValue = 1
            setAccessibilityLabel("\(FredNeedsYouPresentation.moreText(count)), opens Mail")
        }
    }

    @objc private func joinPressed() {
        if let joinURL { onJoin?(joinURL) }
    }
}

// MARK: - Calendar tab rows

/// The Calendar tab's list: today's events, then a "Waiting for your answer" group of pending invites.
final class FredCalendarRows: NSObject, NSTableViewDataSource, NSTableViewDelegate {
    enum Item {
        case group(String)
        case event(CalendarEvent)
    }

    static let invitesGroupTitle = "Waiting for your answer"

    private(set) var items: [Item] = []
    private var now = Date()
    private var zone = TimeZone.current

    func set(events: [CalendarEvent], invites: [CalendarEvent], now: Date, zone: TimeZone) {
        items = events.map { .event($0) }
        if !invites.isEmpty { items += [.group(Self.invitesGroupTitle)] + invites.map { .event($0) } }
        self.now = now
        self.zone = zone
    }

    func event(at row: Int) -> CalendarEvent? {
        guard items.indices.contains(row), case .event(let e) = items[row] else { return nil }
        return e
    }

    func row(forItemId id: String) -> Int? {
        items.firstIndex { if case .event(let e) = $0 { return "event:\(e.id)" == id } else { return false } }
    }

    func numberOfRows(in tableView: NSTableView) -> Int { items.count }

    func tableView(_ tableView: NSTableView, shouldSelectRow row: Int) -> Bool { event(at: row) != nil }

    func tableViewSelectionDidChange(_ notification: Notification) {
        if let table = notification.object as? FredTable { table.onSelectionChange?(table) }
    }

    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        guard items.indices.contains(row) else { return nil }
        switch items[row] {
        case .group(let title):
            let id = NSUserInterfaceItemIdentifier("fred.calendar.group.cell")
            let cell = tableView.makeView(withIdentifier: id, owner: nil) as? NSTableCellView ?? {
                let c = NSTableCellView()
                c.identifier = id
                let label = NSTextField(labelWithString: "")
                label.font = .systemFont(ofSize: 11, weight: .semibold)
                label.textColor = Theme.fgMuted
                label.translatesAutoresizingMaskIntoConstraints = false
                label.setAccessibilityIdentifier("fred.calendar.group")
                c.addSubview(label)
                c.textField = label
                NSLayoutConstraint.activate([
                    label.leadingAnchor.constraint(equalTo: c.leadingAnchor, constant: 10),
                    label.trailingAnchor.constraint(equalTo: c.trailingAnchor, constant: -10),
                    label.centerYAnchor.constraint(equalTo: c.centerYAnchor),
                ])
                return c
            }()
            cell.textField?.stringValue = title
            return cell
        case .event(let event):
            let cell = (tableView.makeView(withIdentifier: FredTodayCell.reuseID, owner: nil) as? FredTodayCell)
                ?? FredTodayCell()
            cell.configure(event, now: now, zone: zone)
            return cell
        }
    }
}
