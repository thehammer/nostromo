import AppKit

// The Stand-up tab: the latest stand-up report as a folding tree. The daemon has already validated and cleaned
// the report; this file only renders it. Every string is plain text (fonts and colours are the only attributes,
// never markup, never links).

// MARK: - Tab entry, label and wording

enum TeriStandupTab {
    static let config = TeriTabConfig(
        tab: .standup,
        sourceName: "Stand-up",
        list: nil,
        emptyMessage: "No stand-up report yet.")

    /// The headline's point size: not smaller than the Todos/Jira row title (`WorkListView` draws it at 13).
    static let headlineFontSize: CGFloat = 13

    /// The text after "Stand-up" in the tab strip: a count, or a marker such as "○ Skipped".
    static func tabLabel(state: StandupState?, featureAvailable: Bool) -> String {
        guard featureAvailable else { return "○ Not set up" }
        guard let state else { return "◌ Loading" }
        switch state.folder {
        case .loading, .unknown: return "◌ Loading"
        case .notSetUp:          return "○ Not set up"
        case .error:             return "⚠ Error"
        case .ready:             break
        }
        switch state.todayState.kind {
        case .ok:                return "\(state.todayState.count ?? 0)"
        case .failed, .unreadable: return "⚠ Failed"
        case .skipped:           return "○ Skipped"
        case .unknown:           return "○ None today"
        case .none:
            switch state.todayState.derived ?? .unknown {
            case .unknown:   return "○ None today"
            case .noMeeting: return "○ No meeting"
            case .cancelled: return "○ Cancelled"
            case .declined:  return "○ Declined"
            case .missed:    return "○ Missed"
            case .upcoming:
                guard let line = state.todayState.meetingStartLine, !line.isEmpty else { return "○ None today" }
                var time = line
                if time.hasSuffix(" CT") { time.removeLast(3) }
                return "○ At \(time)"
            }
        }
    }

    /// The report text sizes ⌘+ and ⌘− step through; 1.0 is the default.
    static let textScaleSteps: [Double] = [0.85, 1.0, 1.15, 1.3, 1.5, 1.75, 2.0]

    /// The step nearest `value` (the default for nil), so a stored value from elsewhere is always a real step.
    static func snappedTextScale(_ value: Double?) -> Double {
        guard let value, value.isFinite else { return 1.0 }
        return textScaleSteps.min { abs($0 - value) < abs($1 - value) } ?? 1.0
    }

    /// The step `delta` places from `current` (clamped at both ends).
    static func steppedTextScale(from current: Double, by delta: Int) -> Double {
        let index = textScaleSteps.firstIndex(of: snappedTextScale(current)) ?? 1
        return textScaleSteps[min(textScaleSteps.count - 1, max(0, index + delta))]
    }

    /// "Wed 12-02" for `2026-12-02` (the raw text when it is not a date).
    static func shortDate(_ date: String) -> String {
        let parts = date.split(separator: "-").compactMap { Int($0) }
        guard parts.count == 3, date.count == 10 else { return date }
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(identifier: "UTC") ?? .current
        guard let day = calendar.date(from: DateComponents(year: parts[0], month: parts[1], day: parts[2])) else { return date }
        let names = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"]
        return String(format: "%@ %02d-%02d", names[calendar.component(.weekday, from: day) - 1], parts[1], parts[2])
    }

    /// One date menu entry: `Wed 12-02 · 23 items`, `… · Skipped`, `… · Failed`, `… · Markdown only`,
    /// `… · Could not be read`.
    static func dateMenuTitle(_ entry: StandupDayEntry) -> String {
        let marker: String
        switch entry.outcome {
        case .ok:
            if let count = entry.itemCount { marker = "\(count) \(count == 1 ? "item" : "items")" } else { marker = "Report" }
        case .skipped:      marker = "Skipped"
        case .failed:       marker = "Failed"
        case .markdownOnly: marker = "Markdown only"
        case .malformed, .tooLarge, .newerVersion, .unknown: marker = "Could not be read"
        }
        return "\(shortDate(entry.date)) · \(marker)"
    }

    /// At most this many dates are listed (and requested).
    static let maxListedDays = 365

    static func reasonSentence(failed reason: String?) -> String? {
        switch reason {
        case "calendar_unavailable": return "the calendar could not be read"
        case "source_unavailable":   return "a source could not be read"
        case "timeout":              return "it timed out"
        case "budget_exceeded":      return "it ran out of budget"
        case "phi_check_failed":     return "the PHI check failed"
        case "internal":             return "an internal error occurred"
        default:                     return nil
        }
    }
}

/// What the tree's selection is.
enum StandupSelection: Equatable {
    case section(StandupSection)
    case item(StandupItem)

    /// The key remembered in the view state: the section path, or `item:<id>`.
    var key: String {
        switch self {
        case .section(let s): return s.path
        case .item(let i):    return "item:\(i.id)"
        }
    }
}

// MARK: - What the body shows

/// A button in the state area or the banner.
enum StandupAction: Equatable {
    case showLastGood
    case openMarkdown(path: String)
    case backToToday
    case showToday
    case tryAgain
}

/// What the report view shows for one state: pure, so it is easy to test.
struct StandupPresentation: Equatable {
    struct Banner: Equatable {
        var message: String
        var action: StandupAction?
        var actionTitle: String?
    }

    /// The day whose report is drawn as a tree (nil: no tree).
    var treeDay: StandupDay?
    var banner: Banner?
    /// Lines shown instead of (or, with a banner, under) the tree.
    var messages: [String] = []
    var actions: [StandupAction] = []
    /// The top line (date, window, generated) is shown.
    var showsTopLine = false

    static func actionTitle(_ action: StandupAction) -> String {
        switch action {
        case .showLastGood:  return "Show the last good report"
        case .openMarkdown:  return "Open the Markdown file"
        case .backToToday:   return "Back to today"
        case .showToday:     return "Show"
        case .tryAgain:      return "Try again"
        }
    }

    static func make(state: StandupState?, featureAvailable: Bool, olderDay: StandupDay?, olderDate: String?,
                     latestDigestWhenOpened: String?, olderFailed: Bool = false) -> StandupPresentation {
        var p = StandupPresentation()
        guard featureAvailable else {
            p.messages = ["This Nostromo daemon does not provide stand-up reports yet; update it."]
            return p
        }
        guard let state else {
            p.messages = ["Loading stand-up reports…"]
            return p
        }
        switch state.folder {
        case .loading, .unknown:
            p.messages = ["Loading stand-up reports…"]
            return p
        case .notSetUp:
            p.messages = ["Stand-up reports appear here when Teri writes them to ~/.claude/standup-reports."]
            return p
        case .error:
            p.messages = ["Stand-up reports could not be read." + (state.errorClass.map { " (\($0))" } ?? "")]
            return p
        case .ready:
            break
        }

        if let olderDate {
            let ready = state.latest != nil && state.latest?.digest != latestDigestWhenOpened
            func banner(_ showing: String) -> Banner {
                ready ? Banner(message: "Today's report is ready.", action: .showToday, actionTitle: "Show")
                      : Banner(message: "Showing \(showing).", action: .backToToday, actionTitle: actionTitle(.backToToday))
            }
            if let day = olderDay, day.outcome == .ok, day.report != nil {
                p.treeDay = day
                p.showsTopLine = true
                p.banner = banner(day.report?.dateLine ?? olderDate)
            } else {
                p.banner = banner(olderDate)
                switch olderDay?.outcome {
                case nil where olderFailed:
                    p.messages = ["That day's report could not be loaded."]
                    p.actions = [.backToToday, .tryAgain]
                case nil:           p.messages = ["Loading \(olderDate)…"]
                case .skipped?:     p.messages = ["No report that day (skipped)."]
                case .failed?:      p.messages = ["That day's report failed."]
                case .markdownOnly?: p.messages = ["Markdown only."]
                case .ok?, .malformed?, .tooLarge?, .newerVersion?, .unknown?:
                    p.messages = olderDay?.outcome == .ok ? ["That report could not be shown."] : [unreadableMessage(olderDay)]
                }
                if let path = olderDay?.mdPath, olderDay?.outcome != .ok, StandupLinkPolicy.isInsideReportsFolder(path) {
                    p.actions.append(.openMarkdown(path: path))
                }
            }
            return p
        }

        let latest = state.latest
        let lastGood: [StandupAction] = state.lastGood == nil ? [] : [.showLastGood]
        switch state.todayState.kind {
        case .skipped:
            p.messages = ["No report today." + (latest?.report?.reason == "manual"
                ? " The report was skipped on request." : "")]
            p.actions = lastGood
        case .failed:
            let report = latest?.report
            if let sentence = TeriStandupTab.reasonSentence(failed: report?.reason) {
                p.messages = ["Today's report failed: \(sentence)."]
            } else {
                p.messages = ["Today's report failed."]
            }
            if let text = report?.reasonText, !text.isEmpty { p.messages.append(StandupDisplay.clean(text)) }
            if let line = report?.generatedLine, !line.isEmpty { p.messages.append(line) }
            p.actions = lastGood
        case .unreadable:
            p.messages = [unreadableMessage(latest)]
            if let path = latest?.mdPath, StandupLinkPolicy.isInsideReportsFolder(path) { p.actions.append(.openMarkdown(path: path)) }
            p.actions += lastGood
        case .ok, .none, .unknown:
            if let latest, latest.outcome == .ok, latest.report != nil {
                p.treeDay = latest
                p.showsTopLine = true
            } else if let latest, state.todayState.kind != .none {
                p.messages = [unreadableMessage(latest)]
                if let path = latest.mdPath, StandupLinkPolicy.isInsideReportsFolder(path) { p.actions.append(.openMarkdown(path: path)) }
                p.actions += lastGood
            }
            if state.todayState.kind == .none {
                p.banner = Banner(message: noneBanner(state, latest: p.treeDay))
                if p.treeDay == nil { p.messages = ["No stand-up report to show yet."] }
            }
        }
        if p.treeDay == nil, p.messages.isEmpty, p.banner == nil { p.messages = ["No stand-up report to show yet."] }
        return p
    }

    private static func unreadableMessage(_ day: StandupDay?) -> String {
        switch day?.outcome {
        case .tooLarge:     return "Too large to show."
        case .newerVersion: return "Made by a newer generator; update Nostromo."
        case .markdownOnly: return "Only the Markdown file exists for this day."
        case .malformed:    return "This report could not be read (\(day?.malformedCode ?? "unreadable"))."
        default:            return "This report could not be read."
        }
    }

    private static func noneBanner(_ state: StandupState, latest: StandupDay?) -> String {
        let showing = latest?.report.map { " Showing \($0.dateLine)." } ?? ""
        switch state.todayState.derived ?? .unknown {
        case .unknown:   return "No report for today yet.\(showing)"
        case .noMeeting: return "No stand-up meeting today.\(showing)"
        case .cancelled: return "Today's stand-up was cancelled.\(showing)"
        case .declined:  return "You declined today's stand-up.\(showing)"
        case .upcoming:
            let when = state.todayState.meetingStartLine.map { " (meeting at \($0))" } ?? ""
            return "Today's report has not been written yet\(when).\(showing)"
        case .missed:    return "No report was written before today's meeting.\(showing)"
        }
    }
}

// MARK: - Outline nodes

/// One row of the outline: a section, an item, an item's ticket line or one of its detail lines.
final class StandupOutlineNode: NSObject {
    enum Kind {
        case section(StandupSection)
        case item(StandupItem)
        case ticketLine(String)
        case detail(StandupNode)
    }

    let kind: Kind
    /// Stable across reports: the section path, `item:<id>`, or the item's key plus a position.
    let key: String
    private(set) weak var parent: StandupOutlineNode?
    private(set) var children: [StandupOutlineNode] = []

    init(kind: Kind, key: String) {
        self.kind = kind
        self.key = key
    }

    var isExpandable: Bool { !children.isEmpty }

    /// How many rows are above this one in the tree (0 for a top-level section). Known before the outline has
    /// drawn the row, unlike `NSOutlineView.level(forItem:)`, which answers -1 until then.
    var depth: Int {
        var count = 0
        var ancestor = parent
        while let current = ancestor { count += 1; ancestor = current.parent }
        return count
    }

    /// The section or item this row stands for (a ticket or detail row stands for its item).
    var selection: StandupSelection? {
        switch kind {
        case .section(let s): return .section(s)
        case .item(let i):    return .item(i)
        case .ticketLine, .detail: return parent?.selection
        }
    }

    var isSection: Bool { if case .section = kind { return true } else { return false } }
    var isItem: Bool { if case .item = kind { return true } else { return false } }

    func add(_ child: StandupOutlineNode) {
        child.parent = self
        children.append(child)
    }

    // MARK: Building

    static func build(_ sections: [StandupSection]) -> [StandupOutlineNode] {
        sections.map(section)
    }

    private static func section(_ s: StandupSection) -> StandupOutlineNode {
        let node = StandupOutlineNode(kind: .section(s), key: s.path)
        for sub in s.sections { node.add(section(sub)) }
        for item in s.items { node.add(self.item(item)) }
        return node
    }

    private static func item(_ i: StandupItem) -> StandupOutlineNode {
        let key = "item:\(i.id)"
        let node = StandupOutlineNode(kind: .item(i), key: key)
        if let line = i.ticketLine, !line.isEmpty {
            node.add(StandupOutlineNode(kind: .ticketLine(line), key: key + "/ticket"))
        }
        func details(_ nodes: [StandupNode], under parent: StandupOutlineNode, path: String) {
            for (index, d) in nodes.enumerated() {
                let child = StandupOutlineNode(kind: .detail(d), key: "\(path)/\(index)")
                parent.add(child)
                details(d.children, under: child, path: child.key)
            }
        }
        details(i.details, under: node, path: key + "/d")
        return node
    }

    /// Every node below this one, depth first.
    var descendants: [StandupOutlineNode] { children.flatMap { [$0] + $0.descendants } }

    // MARK: Text

    /// The row's plain text.
    var plainText: String {
        switch kind {
        case .section(let s):
            var text = "\(StandupDisplay.clean(s.title)) · \(s.count)"
            if let summary = s.summary, !summary.isEmpty { text += " · \(StandupDisplay.clean(summary))" }
            for word in s.flags.compactMap(\.words) { text += " · \(word)" }
            return text
        case .item(let i):
            return ([StandupDisplay.clean(i.headline)] + i.flagWords).joined(separator: " · ")
        case .ticketLine(let line):
            return StandupDisplay.clean(line)
        case .detail(let d):
            return [d.label?.prefix, StandupDisplay.clean(d.text)].compactMap { $0 }.joined(separator: " ")
        }
    }

    /// What VoiceOver reads for the row (the level and expanded state come from the outline).
    var accessibilityText: String {
        switch kind {
        case .section(let s):
            var parts = ["\(StandupDisplay.clean(s.title)), section, \(s.count) \(s.count == 1 ? "item" : "items")"]
            if let summary = s.summary, !summary.isEmpty { parts.append(StandupDisplay.clean(summary)) }
            parts += s.flags.compactMap(\.words)
            return parts.joined(separator: ", ")
        case .item(let i):
            var parts = [StandupDisplay.clean(i.headline)] + i.flagWords
            if let ticket = i.ticket {
                parts.append(StandupDisplay.clean(ticket))
                if let status = i.status, !status.isEmpty { parts.append(StandupDisplay.clean(status)) }
            } else {
                parts += i.prs.map { StandupDisplay.clean($0.label) }
                if let status = i.status, !status.isEmpty { parts.append(StandupDisplay.clean(status)) }
            }
            return parts.joined(separator: ", ")
        case .ticketLine(let line):
            return StandupDisplay.clean(line)
        case .detail(let d):
            if let prefix = d.label?.prefix { return "\(prefix) \(StandupDisplay.clean(d.text))" }
            return StandupDisplay.clean(d.text)
        }
    }

    /// The row's text with its fonts and colours. `level` is the outline depth (0-based).
    func attributedText(level: Int, scale: CGFloat = 1) -> NSAttributedString {
        let result = NSMutableAttributedString()
        func add(_ text: String, font: NSFont, color: NSColor) {
            result.append(NSAttributedString(string: text, attributes: [.font: font, .foregroundColor: color]))
        }
        switch kind {
        case .section(let s):
            switch s.level {
            case 1:  add(plainText, font: .systemFont(ofSize: 15 * scale, weight: .bold), color: Theme.fg)
            case 2:  add(plainText, font: .systemFont(ofSize: 13 * scale, weight: .semibold), color: Theme.fg)
            default: add(plainText, font: .systemFont(ofSize: 12 * scale, weight: .medium), color: Theme.fgMuted)
            }
        case .item:
            add(plainText, font: .systemFont(ofSize: TeriStandupTab.headlineFontSize * scale), color: Theme.fg)
        case .ticketLine(let line):
            add(StandupDisplay.clean(line), font: .systemFont(ofSize: 12 * scale), color: Theme.fgMuted)
        case .detail(let d):
            if let label = d.label, let prefix = label.prefix {
                let tint: NSColor = label == .decision ? Theme.amber : (label == .question ? Theme.attention : Theme.fg)
                add(prefix + " ", font: .systemFont(ofSize: 12 * scale, weight: .bold), color: tint)
            }
            add(StandupDisplay.clean(d.text), font: .systemFont(ofSize: 12 * scale), color: Theme.fg)
        }
        return result
    }
}

// MARK: - Row and cell views

/// A row that tells VoiceOver what it is, how deep it is and whether it is open.
final class StandupRowView: NSTableRowView {
    weak var node: StandupOutlineNode?
    weak var outline: NSOutlineView?

    override func accessibilityLabel() -> String? { node?.accessibilityText }

    override func accessibilityDisclosureLevel() -> Int {
        guard let node, let outline else { return 0 }
        return max(0, outline.level(forItem: node))
    }

    override func isAccessibilityExpanded() -> Bool {
        guard let node, let outline, node.isExpandable else { return false }
        return outline.isItemExpanded(node)
    }

    override func isAccessibilityDisclosed() -> Bool { isAccessibilityExpanded() }
}

/// One wrapping text field, laid out by hand so its width is exactly what the row height was measured for.
final class StandupRowCell: NSView {
    static let identifier = NSUserInterfaceItemIdentifier("standup.row")
    static let horizontalInset: CGFloat = 2
    static let verticalInset: CGFloat = 3

    let field = NSTextField(wrappingLabelWithString: "")
    /// The row is too short for its text at the width it was really given: the height that would fit.
    var onNeedsHeight: ((CGFloat) -> Void)?

    init() {
        super.init(frame: .zero)
        identifier = Self.identifier
        field.lineBreakMode = .byWordWrapping
        field.maximumNumberOfLines = 0
        field.cell?.truncatesLastVisibleLine = false
        field.cell?.usesSingleLineMode = false
        field.isSelectable = false
        field.isEditable = false
        field.allowsEditingTextAttributes = false
        field.drawsBackground = false
        field.setAccessibilityElement(false)   // the row reads for it
        field.translatesAutoresizingMaskIntoConstraints = true
        addSubview(field)
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    func configure(_ node: StandupOutlineNode, level: Int, scale: CGFloat = 1) {
        field.attributedStringValue = node.attributedText(level: level, scale: scale)
        needsLayout = true
    }

    override func layout() {
        super.layout()
        let width = max(0, bounds.width - 2 * Self.horizontalInset)
        field.preferredMaxLayoutWidth = width
        field.frame = NSRect(x: Self.horizontalInset, y: Self.verticalInset, width: width,
                             height: max(0, bounds.height - 2 * Self.verticalInset))
        // The estimate the row height came from can be a little off (the width it saw was not final yet): the
        // text laid out at the width it really has is the truth, so ask for more room if it needs it.
        if width > 0 {
            let needed = ceil(field.cell?.cellSize(forBounds: NSRect(x: 0, y: 0, width: width, height: 100_000)).height ?? 0)
            if needed > field.frame.height + 0.5 { onNeedsHeight?(needed + 2 * Self.verticalInset + 2) }
        }
    }

    override func isAccessibilityElement() -> Bool { false }
}

// MARK: - The outline

/// The report tree: one column, wrapped rows of explicit height, keyboard folding.
final class StandupOutlineView: NSOutlineView {
    var onExpandAll: (() -> Void)?
    var onCollapseAll: (() -> Void)?
    /// Called with the new text-measuring width whenever it changes (cached heights are stale).
    var onWidthChange: (() -> Void)?
    /// Tab-wide shortcuts (⌘[ ⌘] ⌘C ⌘+ ⌘−): asked first; true when it handled the event.
    var onShortcut: ((NSEvent) -> Bool)?
    /// The context menu for a row (-1: no row under the click).
    var menuProvider: ((Int) -> NSMenu?)?

    private var lastWidth: CGFloat = 0

    override var acceptsFirstResponder: Bool { true }

    override func setFrameSize(_ newSize: NSSize) {
        super.setFrameSize(newSize)
        checkWidth()
    }

    override func layout() {
        super.layout()
        checkWidth()
    }

    private func checkWidth() {
        let width = bounds.width
        if abs(width - lastWidth) > 0.5 {
            lastWidth = width
            onWidthChange?()
        }
    }

    private func node(atRow row: Int) -> StandupOutlineNode? {
        row >= 0 ? item(atRow: row) as? StandupOutlineNode : nil
    }

    override func menu(for event: NSEvent) -> NSMenu? {
        let row = self.row(at: convert(event.locationInWindow, from: nil))
        if row >= 0, !selectedRowIndexes.contains(row) { selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false) }
        return menuProvider?(row)
    }

    // MARK: Keyboard

    override func keyDown(with event: NSEvent) {
        if !handleKey(event) { super.keyDown(with: event) }
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        guard window?.firstResponder === self, event.type == .keyDown else { return false }
        return handleKey(event)
    }

    /// ↑ ↓ ← → Return, Space, ⌘← ⌘→ and ⌥⌘← ⌥⌘→. Handled here (not left to the input system) so the
    /// behaviour is the same for every row kind and testable.
    @discardableResult
    func handleKey(_ event: NSEvent) -> Bool {
        if onShortcut?(event) == true { return true }
        let mods = event.modifierFlags.intersection([.command, .option, .shift, .control])
        guard let key = Self.arrow(for: event) else { return false }
        switch (key, mods) {
        case (.down, []):  moveSelection(by: 1)
        case (.up, []):    moveSelection(by: -1)
        case (.right, []): moveRight()
        case (.left, []):  moveLeft()
        case (.enter, []), (.space, []): toggleSelected()
        case (.right, [.command]): expandSelected()
        case (.left, [.command]):  collapseSelected()
        case (.right, [.command, .option]): onExpandAll?()
        case (.left, [.command, .option]):  onCollapseAll?()
        default: return false
        }
        return true
    }

    private enum Key { case up, down, left, right, enter, space }

    private static func arrow(for event: NSEvent) -> Key? {
        switch event.keyCode {
        case 125: return .down
        case 126: return .up
        case 123: return .left
        case 124: return .right
        case 36, 76: return .enter
        case 49: return .space
        default: break
        }
        guard let scalar = event.charactersIgnoringModifiers?.unicodeScalars.first else { return nil }
        switch Int(scalar.value) {
        case NSDownArrowFunctionKey:  return .down
        case NSUpArrowFunctionKey:    return .up
        case NSLeftArrowFunctionKey:  return .left
        case NSRightArrowFunctionKey: return .right
        default: return nil
        }
    }

    private func select(row: Int) {
        guard row >= 0, row < numberOfRows else { return }
        selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
        scrollRowToVisible(row)
    }

    private func moveSelection(by delta: Int) {
        guard numberOfRows > 0 else { return }
        if selectedRow < 0 { select(row: delta > 0 ? 0 : numberOfRows - 1); return }
        select(row: min(numberOfRows - 1, max(0, selectedRow + delta)))
    }

    private func moveRight() {
        guard let node = node(atRow: selectedRow) else { moveSelection(by: 1); return }
        if node.isExpandable, !isItemExpanded(node) { expandItem(node) }
        else if node.isExpandable { moveSelection(by: 1) }
    }

    private func moveLeft() {
        guard let node = node(atRow: selectedRow) else { return }
        if node.isExpandable, isItemExpanded(node) { collapseItem(node); return }
        if let parent = node.parent { select(row: row(forItem: parent)) }
    }

    private func expandSelected() {
        guard let node = node(atRow: selectedRow), node.isExpandable, !isItemExpanded(node) else { return }
        expandItem(node)
    }

    /// Collapse the selected row; a detail or ticket row collapses the item it belongs to and selects it.
    private func collapseSelected() {
        guard var node = node(atRow: selectedRow) else { return }
        if !node.isExpandable || !isItemExpanded(node), let parent = node.parent { node = parent }
        guard node.isExpandable, isItemExpanded(node) else { return }
        collapseItem(node)
        select(row: row(forItem: node))
    }

    private func toggleSelected() {
        guard var node = node(atRow: selectedRow) else { return }
        if !node.isExpandable, let parent = node.parent { node = parent }
        guard node.isExpandable else { return }
        if isItemExpanded(node) {
            collapseItem(node)
            select(row: row(forItem: node))
        } else {
            expandItem(node)
        }
    }
}

// MARK: - The report view

/// The Stand-up tab's left pane: top line, banner, state line, and the report tree.
final class StandupReportView: NSView, NSOutlineViewDataSource, NSOutlineViewDelegate {
    /// The selection changed (user, or restored after a rebuild).
    var onSelect: ((StandupSelection?) -> Void)?
    /// "Show the last good report" was pressed.
    var onOpenLastGood: (() -> Void)?
    /// Collapsed section paths and expanded items changed (the surface remembers them).
    var onFoldChange: (([String], StandupExpansion) -> Void)?
    /// Looks up a fetched older day (the last-good view), nil until it has arrived.
    var dayProvider: (String) -> StandupDay? = { _ in nil }
    /// Performs an open. Replaceable so tests never launch anything.
    var opener: (WorkOpenTarget) -> Void = WorkDetailView.openWithWorkspace
    /// A date was chosen that is not the latest: the store should fetch it (it ignores repeats).
    var onRequestDay: ((String) -> Void)?
    /// Whether the fetch of a date failed (the store's `requestFailed`).
    var failureProvider: (String) -> Bool = { _ in false }
    /// ⌘+ or ⌘− changed the text size (the surface remembers it).
    var onTextScaleChange: ((Double) -> Void)?
    /// Where Copy writes. Replaceable so tests never touch the real pasteboard.
    var pasteboard: NSPasteboard = .general

    // MARK: State

    private(set) var state: StandupState?
    private(set) var featureAvailable = true
    /// The older (last-good) date being shown, nil when the latest report is.
    private(set) var shownOlderDate: String?
    private(set) var presentation = StandupPresentation()
    /// The report text size, one of `TeriStandupTab.textScaleSteps`.
    private(set) var textScale: Double = 1.0
    /// The day drawn as a tree, nil when the body is a message.
    private(set) var shownDay: StandupDay?
    private var latestDigestWhenOpened: String?
    /// An older day handed to `apply(state:day:)` directly (otherwise `dayProvider` supplies it).
    private var olderDayOverride: StandupDay?

    private var roots: [StandupOutlineNode] = []
    private var nodesByKey: [String: StandupOutlineNode] = [:]
    private var collapsedSections: Set<String> = []
    private var expandedItems: Set<String> = []
    private var foldDate: String?
    private var selectedKey: String?
    private var isApplying = false
    private var wantsTreeFocus = false
    private var heightCache: [ObjectIdentifier: (width: CGFloat, height: CGFloat)] = [:]
    /// Heights the drawn cells asked for (the real layout beat the estimate); dropped when the width changes.
    private var heightFloors: [ObjectIdentifier: CGFloat] = [:]
    private var shownSignature: String?
    private var columnResizeObserver: NSObjectProtocol?
    private let measurer: NSTextField = {
        let field = NSTextField(wrappingLabelWithString: "")
        field.lineBreakMode = .byWordWrapping
        field.maximumNumberOfLines = 0
        field.cell?.truncatesLastVisibleLine = false
        field.cell?.usesSingleLineMode = false
        return field
    }()

    // MARK: Views

    private let topLine = NSTextField(wrappingLabelWithString: "")
    private let warningsLine = NSTextField(wrappingLabelWithString: "")
    private let expandAllButton = NSButton(title: "Expand all", target: nil, action: nil)
    private let collapseAllButton = NSButton(title: "Collapse all", target: nil, action: nil)
    private let topBox = NSStackView()
    private let dateBox = NSStackView()
    private let datePopUp = NSPopUpButton(frame: .zero, pullsDown: false)
    private let latestButton = NSButton(title: "Latest", target: nil, action: nil)
    private let copyReportButton = NSButton(title: "Copy Report", target: nil, action: nil)
    private let bannerLabel = NSTextField(wrappingLabelWithString: "")
    private let bannerButton = NSButton(title: "", target: nil, action: nil)
    private let bannerBox = NSStackView()
    private let stateBox = NSStackView()
    private let scroll = NSScrollView()
    let outline = StandupOutlineView()
    private var wrappingLabels: [NSTextField] = []
    private var bannerAction: StandupAction?
    private var stateActions: [NSButton: StandupAction] = [:]

    static let indentationPerLevel: CGFloat = 16

    init() {
        super.init(frame: .zero)
        build()
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    deinit {
        if let columnResizeObserver { NotificationCenter.default.removeObserver(columnResizeObserver) }
    }

    // MARK: Public

    /// Put back what was remembered before the first report arrives.
    func restore(collapsedPaths: [String], expansion: StandupExpansion?, selectedPath: String?) {
        collapsedSections = Set(collapsedPaths)
        foldDate = expansion?.date
        expandedItems = Set(expansion?.ids ?? [])
        selectedKey = selectedPath
    }

    /// Render `state`. `day` is an older day to show (the last-good view); nil keeps the current choice.
    func apply(state: StandupState?, day: StandupDay? = nil, featureAvailable: Bool = true) {
        self.state = state
        self.featureAvailable = featureAvailable
        if let day {
            olderDayOverride = day
            openOlder(date: day.date)
        }
        if let shown = shownOlderDate, state?.latest?.date == shown, state?.latest?.outcome == .ok {
            // The older day became the latest: nothing older to show any more.
            shownOlderDate = nil
        }
        render()
    }

    /// Start showing an older day. Its content comes from `dayProvider`.
    func showOlder(date: String) {
        openOlder(date: date)
        render()
    }

    /// Show the latest report (clears the last-good view).
    func showLatest() {
        guard shownOlderDate != nil else { return }
        shownOlderDate = nil
        render()
    }

    /// ⌘6: show the latest report, from the top, with the keyboard in the tree.
    func landOnLatest() {
        shownOlderDate = nil
        wantsTreeFocus = true
        render()
        scrollToTop()
        focusTreeIfPossible()
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        if window != nil { widthChanged() }
    }

    func tabDidShow() {
        widthChanged()   // rows were measured at whatever width the hidden view had
    }

    func tabDidLeave() {
        wantsTreeFocus = false
    }

    /// Put the keyboard in the tree. False when there is no tree to hold it.
    @discardableResult
    func focusTree() -> Bool {
        guard !scroll.isHidden, let window else { return false }
        return window.makeFirstResponder(outline)
    }

    // MARK: Dates

    /// The listed dates, newest first, at most `maxListedDays`.
    var listedDates: [String] {
        (state?.days ?? []).prefix(TeriStandupTab.maxListedDays).map(\.date)
    }

    /// The date being shown: the older pick, else the latest report's.
    var shownDate: String? { shownOlderDate ?? state?.latest?.date }

    /// Show `date` (a listed date): the latest at once, any other once the store has it.
    func chooseDate(_ date: String) {
        guard listedDates.contains(date) else { return }
        if let latest = state?.latest, latest.date == date {
            showLatest()
            return
        }
        guard date != shownOlderDate else { return }
        onRequestDay?(date)
        showOlder(date: date)
    }

    /// ⌘[ (older) and ⌘] (newer): one listed date. At either end nothing happens.
    func stepDate(older: Bool) {
        let dates = listedDates
        guard !dates.isEmpty else { return }
        let index = shownDate.flatMap { dates.firstIndex(of: $0) } ?? 0
        let next = index + (older ? 1 : -1)
        guard dates.indices.contains(next) else { return }
        chooseDate(dates[next])
    }

    var dateMenuTitles: [String] { datePopUp.itemTitles }
    var selectedDateMenuTitle: String? { datePopUp.titleOfSelectedItem }
    var isDateControlVisible: Bool { !dateBox.isHidden }
    var latestControl: NSButton { latestButton }
    var copyReportControl: NSButton { copyReportButton }

    /// Choose the pop-up entry at `index` (as if clicked).
    func chooseDateMenuItem(at index: Int) {
        guard datePopUp.numberOfItems > index else { return }
        datePopUp.selectItem(at: index)
        dateChosen(datePopUp)
    }

    // MARK: Shortcuts

    /// ⌘[ ⌘] ⌘C ⌘+ ⌘= ⌘−, for the Stand-up tab. True when handled.
    @discardableResult
    func handleShortcut(_ event: NSEvent) -> Bool {
        guard event.type == .keyDown, let key = event.charactersIgnoringModifiers else { return false }
        let mods = event.modifierFlags.intersection([.command, .option, .shift, .control])
        guard mods == [.command] || (mods == [.command, .shift] && (key == "+" || key == "=")) else { return false }
        switch key {
        case "[": stepDate(older: true)
        case "]": stepDate(older: false)
        case "c": return copySelection()
        case "+", "=": stepTextScale(by: 1)
        case "-": stepTextScale(by: -1)
        default: return false
        }
        return true
    }

    // MARK: Text size

    /// Use `scale` (snapped to a step) without telling anyone: restoring what was remembered.
    func setTextScale(_ scale: Double) {
        let snapped = TeriStandupTab.snappedTextScale(scale)
        guard snapped != textScale else { return }
        textScale = snapped
        applyTextScaleToChrome()
        heightCache = [:]
        heightFloors = [:]
        if outline.numberOfRows > 0 {
            let all = IndexSet(integersIn: 0..<outline.numberOfRows)
            outline.reloadData(forRowIndexes: all, columnIndexes: IndexSet(integer: 0))
            outline.noteHeightOfRows(withIndexesChanged: all)
        }
        render()
    }

    func stepTextScale(by delta: Int) {
        let next = TeriStandupTab.steppedTextScale(from: textScale, by: delta)
        guard next != textScale else { return }
        setTextScale(next)
        onTextScaleChange?(next)
    }

    private func applyTextScaleToChrome() {
        let k = CGFloat(textScale)
        topLine.font = .systemFont(ofSize: 12 * k, weight: .medium)
        warningsLine.font = .systemFont(ofSize: 12 * k)
        bannerLabel.font = .systemFont(ofSize: 12 * k)
        for button in [expandAllButton, collapseAllButton, latestButton, copyReportButton, bannerButton] {
            button.font = .systemFont(ofSize: 11 * k)
        }
        needsLayout = true
    }

    // MARK: Copy

    /// The enclosing item and section of a row.
    private func enclosing(_ node: StandupOutlineNode?) -> (item: StandupItem?, section: StandupSection?) {
        var item: StandupItem?
        var current = node
        while let n = current {
            switch n.kind {
            case .item(let i): if item == nil { item = i }
            case .section(let s): return (item, s)
            default: break
            }
            current = n.parent
        }
        return (item, nil)
    }

    private func write(_ text: String) {
        pasteboard.clearContents()
        pasteboard.setString(text, forType: .string)
    }

    /// Copy the item the selected row belongs to. False when the selection is a section or nothing.
    @discardableResult
    func copyItem() -> Bool {
        guard let item = enclosing(node(atRow: outline.selectedRow)).item else { return false }
        write(StandupCopyText.item(item))
        return true
    }

    /// Copy the section the selected row is in (itself, for a section row).
    @discardableResult
    func copySection() -> Bool {
        guard let section = enclosing(node(atRow: outline.selectedRow)).section else { return false }
        write(StandupCopyText.section(section))
        return true
    }

    @discardableResult
    func copyReport() -> Bool {
        guard let report = shownDay?.report else { return false }
        write(StandupCopyText.report(report))
        return true
    }

    /// ⌘C: a section row copies the section; an item, ticket or detail row copies its item.
    @discardableResult
    func copySelection() -> Bool {
        guard let node = node(atRow: outline.selectedRow) else { return false }
        return node.isSection ? copySection() : copyItem()
    }

    /// The row's context menu: Copy Item, Copy Section, Copy Report. Each entry carries its own text.
    func contextMenu(forRow row: Int) -> NSMenu? {
        guard shownDay?.report != nil else { return nil }
        let (item, section) = enclosing(node(atRow: row))
        let menu = NSMenu()
        func add(_ title: String, _ text: String?) {
            let entry = NSMenuItem(title: title, action: #selector(copyMenuChose(_:)), keyEquivalent: "")
            entry.target = self
            entry.representedObject = text
            entry.isEnabled = text != nil
            menu.addItem(entry)
        }
        add("Copy Item", item.map(StandupCopyText.item))
        add("Copy Section", section.map(StandupCopyText.section))
        add("Copy Report", shownDay?.report.map(StandupCopyText.report))
        return menu
    }

    @objc private func copyMenuChose(_ sender: NSMenuItem) {
        if let text = sender.representedObject as? String { write(text) }
    }

    @objc private func dateChosen(_ sender: NSPopUpButton) {
        if let date = sender.selectedItem?.representedObject as? String { chooseDate(date) }
    }

    @objc private func latestPressed() {
        if let date = state?.latest?.date { chooseDate(date) } else { showLatest() }
    }

    @objc private func copyReportPressed() { copyReport() }

    private func renderDateControl() {
        let entries = (state?.days ?? []).prefix(TeriStandupTab.maxListedDays)
        guard featureAvailable, state?.folder == .ready, !entries.isEmpty else { dateBox.isHidden = true; return }
        datePopUp.removeAllItems()
        for entry in entries {
            let item = NSMenuItem(title: TeriStandupTab.dateMenuTitle(entry), action: nil, keyEquivalent: "")
            item.representedObject = entry.date
            datePopUp.menu?.addItem(item)
        }
        if let date = shownDate, let index = entries.firstIndex(where: { $0.date == date }) {
            datePopUp.selectItem(at: index - entries.startIndex)
        } else {
            datePopUp.select(nil)
        }
        latestButton.isEnabled = shownOlderDate != nil
        copyReportButton.isEnabled = shownDay?.report != nil
        dateBox.isHidden = false
    }

    // MARK: Test-visible members

    var topLineText: String { topBox.isHidden ? "" : topLine.stringValue }
    var warningsText: String { warningsLine.isHidden ? "" : warningsLine.stringValue }
    var bannerText: String? { bannerBox.isHidden ? nil : bannerLabel.stringValue }
    var bannerButtonTitle: String? { bannerBox.isHidden || bannerButton.isHidden ? nil : bannerButton.title }
    var stateTexts: [String] {
        stateBox.isHidden ? [] : stateBox.arrangedSubviews.compactMap { ($0 as? NSTextField)?.stringValue }
    }
    var stateButtonTitles: [String] {
        stateBox.isHidden ? [] : stateBox.arrangedSubviews.compactMap { ($0 as? NSButton)?.title }
    }
    /// Press the state area's button titled `title` (tests). False when there is none.
    @discardableResult
    func pressStateButton(titled title: String) -> Bool {
        guard let button = stateActions.keys.first(where: { $0.title == title }) else { return false }
        perform(stateActions[button])
        return true
    }
    var isTreeVisible: Bool { !scroll.isHidden }
    var scrollView: NSScrollView { scroll }
    var expandAllControl: NSButton { expandAllButton }
    var collapseAllControl: NSButton { collapseAllButton }
    var bannerContainer: NSView { bannerBox }
    var topLineField: NSTextField { topLine }
    var currentSelection: StandupSelection? { (node(atRow: outline.selectedRow))?.selection }

    /// The text fields of the visible rows, in order (tests).
    func rowCell(atRow row: Int) -> StandupRowCell? {
        outline.view(atColumn: 0, row: row, makeIfNecessary: true) as? StandupRowCell
    }

    func rowView(atRow row: Int) -> StandupRowView? {
        outline.rowView(atRow: row, makeIfNecessary: true) as? StandupRowView
    }

    func nodeAt(row: Int) -> StandupOutlineNode? { node(atRow: row) }

    func row(forKey key: String) -> Int? {
        guard let node = nodesByKey[StandupDisplay.storedKey(key)] else { return nil }
        let row = outline.row(forItem: node)
        return row >= 0 ? row : nil
    }

    /// Select the row for `key` (as if clicked).
    func select(key: String) {
        guard let row = row(forKey: key) else { return }
        outline.selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
    }

    // MARK: Fold

    func expandAll() {
        collapsedSections = []
        expandedItems = Set(nodesByKey.values.filter(\.isItem).filter(\.isExpandable).compactMap(itemID))
        isApplying = true
        outline.expandItem(nil, expandChildren: true)
        isApplying = false
        foldChanged()
    }

    /// Back to the default fold: sections open, items closed, remembered collapses cleared.
    func collapseAll() {
        collapsedSections = []
        expandedItems = []
        applyFold()
        foldChanged()
    }

    // MARK: Build

    private func build() {
        wantsLayer = true
        for label in [topLine, warningsLine, bannerLabel] {
            label.textColor = Theme.fg
            label.isSelectable = false
            wrappingLabels.append(label)
        }
        warningsLine.textColor = Theme.amber

        expandAllButton.target = self
        expandAllButton.action = #selector(expandAllPressed)
        collapseAllButton.target = self
        collapseAllButton.action = #selector(collapseAllPressed)
        for button in [expandAllButton, collapseAllButton] {
            button.bezelStyle = .recessed
            button.controlSize = .small
            button.font = .systemFont(ofSize: 11)
            button.setAccessibilityLabel(button.title)
        }
        let buttons = NSStackView(views: [expandAllButton, collapseAllButton])
        buttons.orientation = .horizontal
        buttons.spacing = 6

        topBox.orientation = .vertical
        topBox.alignment = .leading
        topBox.spacing = 4
        topBox.edgeInsets = NSEdgeInsets(top: 8, left: 10, bottom: 6, right: 10)
        topBox.setViews([topLine, warningsLine, buttons], in: .top)
        topBox.setAccessibilityElement(true)
        topBox.setAccessibilityRole(.group)

        datePopUp.controlSize = .small
        datePopUp.target = self
        datePopUp.action = #selector(dateChosen(_:))
        datePopUp.setAccessibilityLabel("Report date")
        // The list can be narrow (280 pt): the date shortens before anything else does.
        datePopUp.setContentCompressionResistancePriority(NSLayoutConstraint.Priority(1), for: .horizontal)
        datePopUp.widthAnchor.constraint(greaterThanOrEqualToConstant: 90).isActive = true
        for button in [latestButton, copyReportButton] {
            button.bezelStyle = .recessed
            button.controlSize = .small
            button.target = self
            button.setAccessibilityLabel(button.title)
        }
        latestButton.action = #selector(latestPressed)
        latestButton.setAccessibilityHelp("Command ]")
        copyReportButton.action = #selector(copyReportPressed)
        dateBox.orientation = .horizontal
        dateBox.alignment = .centerY
        dateBox.spacing = 6
        dateBox.edgeInsets = NSEdgeInsets(top: 8, left: 10, bottom: 0, right: 10)
        dateBox.setViews([datePopUp, latestButton, copyReportButton], in: .leading)
        dateBox.setAccessibilityRole(.group)
        dateBox.setAccessibilityLabel("Report date")

        bannerButton.bezelStyle = .recessed
        bannerButton.controlSize = .small
        bannerButton.target = self
        bannerButton.action = #selector(bannerPressed)
        bannerButton.setContentHuggingPriority(.required, for: .horizontal)
        bannerBox.orientation = .horizontal
        bannerBox.alignment = .firstBaseline
        bannerBox.spacing = 8
        bannerBox.edgeInsets = NSEdgeInsets(top: 6, left: 10, bottom: 6, right: 10)
        bannerBox.setViews([bannerLabel, bannerButton], in: .leading)
        bannerBox.wantsLayer = true
        bannerBox.layer?.backgroundColor = Theme.bgBar.cgColor
        bannerBox.setAccessibilityElement(true)
        bannerBox.setAccessibilityRole(.group)

        stateBox.orientation = .vertical
        stateBox.alignment = .leading
        stateBox.spacing = 8
        stateBox.edgeInsets = NSEdgeInsets(top: 12, left: 10, bottom: 12, right: 10)

        let column = NSTableColumn(identifier: NSUserInterfaceItemIdentifier("standup"))
        column.resizingMask = .autoresizingMask
        column.minWidth = 100
        outline.addTableColumn(column)
        outline.outlineTableColumn = column
        outline.headerView = nil
        outline.indentationPerLevel = Self.indentationPerLevel
        outline.indentationMarkerFollowsCell = true
        outline.allowsMultipleSelection = false
        outline.allowsEmptySelection = true
        outline.usesAutomaticRowHeights = false
        outline.columnAutoresizingStyle = .uniformColumnAutoresizingStyle
        outline.backgroundColor = .clear
        outline.selectionHighlightStyle = .regular
        outline.intercellSpacing = NSSize(width: 0, height: 0)
        outline.focusRingType = .none
        outline.dataSource = self
        outline.delegate = self
        outline.setAccessibilityLabel("Stand-up report")
        outline.onExpandAll = { [weak self] in self?.expandAll() }
        outline.onCollapseAll = { [weak self] in self?.collapseAll() }
        outline.onWidthChange = { [weak self] in self?.widthChanged() }
        // The column takes its width from the outline in a later layout step: measure again when it has.
        columnResizeObserver = NotificationCenter.default.addObserver(
            forName: NSTableView.columnDidResizeNotification, object: outline, queue: .main) { [weak self] _ in
            self?.widthChanged()
        }

        scroll.documentView = outline
        scroll.hasVerticalScroller = true
        scroll.drawsBackground = false
        scroll.autohidesScrollers = true

        let rows = NSStackView(views: [dateBox, topBox, bannerBox, stateBox, scroll])
        rows.orientation = .vertical
        rows.alignment = .leading
        rows.spacing = 0
        rows.distribution = .fill
        rows.translatesAutoresizingMaskIntoConstraints = false
        addSubview(rows)
        NSLayoutConstraint.activate([
            rows.topAnchor.constraint(equalTo: topAnchor),
            rows.bottomAnchor.constraint(equalTo: bottomAnchor),
            rows.leadingAnchor.constraint(equalTo: leadingAnchor),
            rows.trailingAnchor.constraint(equalTo: trailingAnchor),
            dateBox.widthAnchor.constraint(equalTo: rows.widthAnchor),
            topBox.widthAnchor.constraint(equalTo: rows.widthAnchor),
            bannerBox.widthAnchor.constraint(equalTo: rows.widthAnchor),
            stateBox.widthAnchor.constraint(equalTo: rows.widthAnchor),
            scroll.widthAnchor.constraint(equalTo: rows.widthAnchor),
        ])
        scroll.setContentHuggingPriority(.defaultLow, for: .vertical)
        scroll.setContentCompressionResistancePriority(.defaultLow, for: .vertical)
        dateBox.isHidden = true
        topBox.isHidden = true
        bannerBox.isHidden = true
        stateBox.isHidden = true
        scroll.isHidden = true
        applyTextScaleToChrome()
        outline.onShortcut = { [weak self] event in self?.handleShortcut(event) ?? false }
        outline.menuProvider = { [weak self] row in self?.contextMenu(forRow: row) }
    }

    override func layout() {
        super.layout()
        let inner = max(0, bounds.width - 20)
        var changed = false
        for label in wrappingLabels {
            let width = label === bannerLabel ? max(0, inner - (bannerButton.isHidden ? 0 : bannerButton.fittingSize.width + 8)) : inner
            if abs(label.preferredMaxLayoutWidth - width) > 0.5 { label.preferredMaxLayoutWidth = width; changed = true }
        }
        for case let label as NSTextField in stateBox.arrangedSubviews where abs(label.preferredMaxLayoutWidth - inner) > 0.5 {
            label.preferredMaxLayoutWidth = inner
            changed = true
        }
        if changed { needsLayout = true }
    }

    // MARK: Render

    private func openOlder(date: String) {
        if shownOlderDate != date { latestDigestWhenOpened = state?.latest?.digest }
        shownOlderDate = date
    }

    private func render() {
        let older = shownOlderDate.flatMap { date in
            dayProvider(date) ?? (olderDayOverride?.date == date ? olderDayOverride : nil)
        }
        let p = StandupPresentation.make(state: state, featureAvailable: featureAvailable, olderDay: older,
                                         olderDate: shownOlderDate, latestDigestWhenOpened: latestDigestWhenOpened,
                                         olderFailed: shownOlderDate.map(failureProvider) ?? false)
        presentation = p

        renderBanner(p.banner)
        renderStateBox(p)
        if let day = p.treeDay, let report = day.report {
            renderTopLine(report)
            scroll.isHidden = report.sections.isEmpty
            if report.sections.isEmpty {
                // An ok report with nothing in it: say so, under the top line.
                presentNothingToReport()
            }
            showTree(day: day, report: report)
        } else {
            topBox.isHidden = true
            scroll.isHidden = true
            let hadTree = shownDay != nil
            shownDay = nil
            shownSignature = nil
            if hadTree {
                clearTree()
                onSelect?(nil)   // the detail pane must not keep offering an item that is no longer on screen
            }
        }
        renderDateControl()
        needsLayout = true
        if wantsTreeFocus, isTreeVisible { focusTreeIfPossible() }
    }

    private func presentNothingToReport() {
        let label = NSTextField(wrappingLabelWithString: "Nothing to report in this window.")
        label.textColor = Theme.fgMuted
        label.font = .systemFont(ofSize: 12 * CGFloat(textScale))
        label.setAccessibilityElement(true)
        label.setAccessibilityLabel(label.stringValue)
        stateBox.addArrangedSubview(label)
        stateBox.isHidden = false
    }

    private func renderTopLine(_ report: StandupReport) {
        topLine.stringValue = [report.dateLine, report.windowLine, report.generatedLine]
            .compactMap { $0 }.map(StandupDisplay.clean).filter { !$0.isEmpty }.joined(separator: " · ")
        topLine.setAccessibilityLabel(topLine.stringValue)
        let warnings = report.warnings.map { StandupDisplay.clean($0.text.isEmpty ? "\($0.source): \($0.code)" : $0.text) }
        warningsLine.stringValue = warnings.joined(separator: "  ")
        warningsLine.isHidden = warnings.isEmpty
        warningsLine.setAccessibilityLabel(warningsLine.stringValue)
        topBox.setAccessibilityLabel(([topLine.stringValue] + warnings).joined(separator: ". "))
        topBox.isHidden = false
    }

    private func renderBanner(_ banner: StandupPresentation.Banner?) {
        guard let banner else { bannerBox.isHidden = true; bannerAction = nil; return }
        bannerLabel.stringValue = banner.message
        bannerAction = banner.action
        bannerButton.isHidden = banner.actionTitle == nil
        bannerButton.title = banner.actionTitle ?? ""
        bannerButton.setAccessibilityLabel(banner.actionTitle)
        bannerBox.setAccessibilityLabel([banner.message, banner.actionTitle].compactMap { $0 }.joined(separator: " "))
        bannerBox.isHidden = false
    }

    private func renderStateBox(_ p: StandupPresentation) {
        for view in stateBox.arrangedSubviews { stateBox.removeArrangedSubview(view); view.removeFromSuperview() }
        stateActions = [:]
        guard !p.messages.isEmpty || !p.actions.isEmpty else { stateBox.isHidden = true; return }
        for message in p.messages {
            let label = NSTextField(wrappingLabelWithString: message)
            label.font = .systemFont(ofSize: 13 * CGFloat(textScale))
            label.textColor = Theme.fg
            label.isSelectable = false
            label.setAccessibilityElement(true)
            label.setAccessibilityLabel(message)
            stateBox.addArrangedSubview(label)
        }
        for action in p.actions {
            let button = NSButton(title: StandupPresentation.actionTitle(action), target: self,
                                  action: #selector(stateActionPressed(_:)))
            button.bezelStyle = .rounded
            button.setAccessibilityLabel(button.title)
            stateActions[button] = action
            stateBox.addArrangedSubview(button)
        }
        stateBox.isHidden = false
    }

    @objc private func expandAllPressed() { expandAll() }
    @objc private func collapseAllPressed() { collapseAll() }

    @objc private func bannerPressed() { perform(bannerAction) }

    @objc private func stateActionPressed(_ sender: NSButton) { perform(stateActions[sender]) }

    /// The one place a Markdown path is opened: refuses anything outside the reports folder.
    func openMarkdown(path: String) {
        guard StandupLinkPolicy.isInsideReportsFolder(path) else { return }
        opener(.path(label: "Open the Markdown file", path: path))
    }

    private func perform(_ action: StandupAction?) {
        switch action {
        case .showLastGood:
            onOpenLastGood?()
        case .openMarkdown(let path):
            openMarkdown(path: path)
        case .backToToday, .showToday:
            showLatest()
        case .tryAgain:
            if let date = shownOlderDate { onRequestDay?(date) }
            render()
        case nil:
            break
        }
    }

    // MARK: Tree

    private func itemID(_ node: StandupOutlineNode) -> String? {
        if case .item(let i) = node.kind { return i.id }
        return nil
    }

    private func clearTree() {
        isApplying = true
        roots = []
        nodesByKey = [:]
        heightCache = [:]
        heightFloors = [:]
        outline.reloadData()
        isApplying = false
    }

    private func showTree(day: StandupDay, report: StandupReport) {
        let signature = "\(day.date)|\(day.digest)"
        shownDay = day
        guard signature != shownSignature else { return }
        let sameDay = shownSignature?.hasPrefix(day.date + "|") == true
        let origin = scroll.contentView.bounds.origin
        let keptKey = outlineSelectionKey.map(StandupDisplay.storedKey) ?? selectedKey
        shownSignature = signature

        if foldDate != day.date {
            // Item expansion is per day: another date starts closed.
            foldDate = day.date
            expandedItems = []
        }
        isApplying = true
        roots = StandupOutlineNode.build(report.sections)
        nodesByKey = [:]
        for node in roots + roots.flatMap(\.descendants) { nodesByKey[StandupDisplay.storedKey(node.key)] = node }
        heightCache = [:]
        heightFloors = [:]
        outline.reloadData()
        applyFoldNow()
        var selectionSurvived = false
        if let keptKey, let node = nodesByKey[keptKey] {
            let row = outline.row(forItem: node)
            if row >= 0 {
                outline.selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
                selectionSurvived = true
            }
        }
        isApplying = false
        if sameDay && selectionSurvived {
            scroll.contentView.scroll(to: origin)
            scroll.reflectScrolledClipView(scroll.contentView)
        } else {
            scrollToTop()
        }
        onSelect?(currentSelection)
    }

    /// The remembered key of whatever is selected right now (the item, for a detail row).
    private var outlineSelectionKey: String? {
        node(atRow: outline.selectedRow)?.selection?.key
    }

    private func node(atRow row: Int) -> StandupOutlineNode? {
        row >= 0 && row < outline.numberOfRows ? outline.item(atRow: row) as? StandupOutlineNode : nil
    }

    private func applyFold() {
        isApplying = true
        applyFoldNow()
        isApplying = false
    }

    /// Make every expandable row open or closed as remembered (sections open and items closed by default).
    private func applyFoldNow() {
        func apply(_ nodes: [StandupOutlineNode]) {
            for node in nodes where node.isExpandable {
                let wantOpen: Bool
                switch node.kind {
                case .section: wantOpen = !collapsedSections.contains(StandupDisplay.storedKey(node.key))
                case .item(let i): wantOpen = expandedItems.contains(i.id)
                default: wantOpen = true
                }
                if wantOpen {
                    if !outline.isItemExpanded(node) { outline.expandItem(node) }
                    apply(node.children)
                } else if outline.isItemExpanded(node) {
                    outline.collapseItem(node)
                }
            }
        }
        apply(roots)
    }

    private func foldChanged() {
        guard let date = foldDate ?? shownDay?.date else { return }
        onFoldChange?(collapsedSections.sorted(), StandupExpansion(date: date, ids: expandedItems.sorted()))
    }

    private func scrollToTop() {
        scroll.contentView.scroll(to: .zero)
        scroll.reflectScrolledClipView(scroll.contentView)
    }

    private func focusTreeIfPossible() {
        guard let window, isTreeVisible,
              TeriFocusPolicy.mayTakeKeyboard(currentFirstResponder: window.firstResponder, surface: surfaceAncestor)
        else { return }
        if window.makeFirstResponder(outline) { wantsTreeFocus = false }
    }

    /// The view that owns the keyboard policy: the Teri surface this pane sits in, else the pane itself.
    private var surfaceAncestor: NSView {
        var view: NSView? = self
        while let current = view {
            if current is TeriSurfaceView { return current }
            view = current.superview
        }
        return self
    }

    // MARK: Row heights

    private func widthChanged() {
        heightCache = [:]
        heightFloors = [:]
        guard outline.numberOfRows > 0 else { return }
        outline.noteHeightOfRows(withIndexesChanged: IndexSet(integersIn: 0..<outline.numberOfRows))
    }

    /// The width a row's text gets: the column, less the indent for the row's depth and the cell's insets.
    private func textWidth(forLevel level: Int) -> CGFloat {
        // The column's width is what the cells get; it follows the outline after layout (see `columnResizeObserver`).
        // Either can lag the other for a moment (a scroller appearing narrows the outline first), so take the
        // narrower: a row is then never measured wider than it is drawn.
        let widths = [outline.tableColumns.first?.width ?? 0, outline.bounds.width].filter { $0 > 0 }
        let column = widths.min() ?? 0
        let width = column > 0 ? column : 400
        // Conservative: a few points more indent than the outline draws, so a row is never too short.
        let indent = CGFloat(level + 1) * Self.indentationPerLevel + 14
        return max(60, width - indent - 2 * StandupRowCell.horizontalInset)
    }

    func outlineView(_ outlineView: NSOutlineView, heightOfRowByItem item: Any) -> CGFloat {
        guard let node = item as? StandupOutlineNode else { return 24 }
        let level = node.depth
        let width = textWidth(forLevel: level)
        let id = ObjectIdentifier(node)
        if let cached = heightCache[id], cached.width == width { return cached.height }
        // Measured by the same kind of cell that draws the row, so its insets and wrapping are the real ones.
        measurer.attributedStringValue = node.attributedText(level: level, scale: CGFloat(textScale))
        let fitted = measurer.cell?.cellSize(forBounds: NSRect(x: 0, y: 0, width: width, height: 100_000)).height ?? 0
        let height = max(ceil(fitted) + 2 * StandupRowCell.verticalInset + 2, heightFloors[id] ?? 0)
        heightCache[id] = (width, height)
        return height
    }

    /// A drawn row needs `height`: remember it and re-ask the outline once the current layout pass is over.
    private func growRow(for node: StandupOutlineNode?, to height: CGFloat) {
        guard let node, height > (heightFloors[ObjectIdentifier(node)] ?? 0) else { return }
        heightFloors[ObjectIdentifier(node)] = height
        DispatchQueue.main.async { [weak self, weak node] in
            guard let self, let node else { return }
            let row = self.outline.row(forItem: node)
            guard row >= 0 else { return }
            self.heightCache[ObjectIdentifier(node)] = nil
            self.outline.noteHeightOfRows(withIndexesChanged: IndexSet(integer: row))
        }
    }

    // MARK: Data source

    func outlineView(_ outlineView: NSOutlineView, numberOfChildrenOfItem item: Any?) -> Int {
        guard let node = item as? StandupOutlineNode else { return roots.count }
        return node.children.count
    }

    func outlineView(_ outlineView: NSOutlineView, child index: Int, ofItem item: Any?) -> Any {
        guard let node = item as? StandupOutlineNode else { return roots[index] }
        return node.children[index]
    }

    func outlineView(_ outlineView: NSOutlineView, isItemExpandable item: Any) -> Bool {
        (item as? StandupOutlineNode)?.isExpandable ?? false
    }

    // MARK: Delegate

    func outlineView(_ outlineView: NSOutlineView, rowViewForItem item: Any) -> NSTableRowView? {
        let row = StandupRowView()
        row.node = item as? StandupOutlineNode
        row.outline = outlineView
        return row
    }

    func outlineView(_ outlineView: NSOutlineView, viewFor tableColumn: NSTableColumn?, item: Any) -> NSView? {
        guard let node = item as? StandupOutlineNode else { return nil }
        let cell = outlineView.makeView(withIdentifier: StandupRowCell.identifier, owner: self) as? StandupRowCell
            ?? StandupRowCell()
        cell.configure(node, level: node.depth, scale: CGFloat(textScale))
        cell.onNeedsHeight = { [weak self, weak node] height in self?.growRow(for: node, to: height) }
        return cell
    }

    func outlineViewSelectionDidChange(_ notification: Notification) {
        guard !isApplying else { return }
        let selection = currentSelection
        if let key = selection?.key { selectedKey = StandupDisplay.storedKey(key) }
        onSelect?(selection)
    }

    func outlineViewItemDidExpand(_ notification: Notification) {
        guard !isApplying, let node = notification.userInfo?["NSObject"] as? StandupOutlineNode else { return }
        switch node.kind {
        case .section:
            collapsedSections.remove(StandupDisplay.storedKey(node.key))
            // Items inside keep the openness they had before the section was closed.
            applyFold()
        case .item(let i):
            expandedItems.insert(i.id)
        default:
            return
        }
        foldChanged()
    }

    /// False when a row above `node` is closed: `node` was hidden by that, not collapsed by the user.
    private func ancestorsExpanded(_ node: StandupOutlineNode) -> Bool {
        var ancestor = node.parent
        while let current = ancestor {
            if !outline.isItemExpanded(current) { return false }
            ancestor = current.parent
        }
        return true
    }

    func outlineViewItemDidCollapse(_ notification: Notification) {
        guard !isApplying, let node = notification.userInfo?["NSObject"] as? StandupOutlineNode,
              ancestorsExpanded(node) else { return }
        switch node.kind {
        case .section: collapsedSections.insert(StandupDisplay.storedKey(node.key))
        case .item(let i): expandedItems.remove(i.id)
        default: return
        }
        foldChanged()
    }
}
