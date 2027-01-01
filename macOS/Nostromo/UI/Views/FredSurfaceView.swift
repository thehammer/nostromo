import AppKit
import Combine
import NostromoKit

// MARK: - Model

/// Everything Fred's surface renders. The surface never reads `AppStore`; the
/// bindings (`FredBindings`) copy the store's snapshots into this.
struct FredSurfaceModel {
    var mailbox: MailboxSnapshot?
    var calendar: CalendarSnapshot?
    /// False while the app is disconnected from nostromd: the panes keep their
    /// last data, dimmed, under a banner.
    var isConnected: Bool
    /// The daemon's Needs you list and per-source states. An older daemon sends neither: the surface then
    /// keeps its Inbox + Today layout.
    var needsYou: FredNeedsYouSnapshot?
    var sources: [FredSourceStatus]
    /// False from a disconnect until the next `fred_state` frame: `needsYou` is then the last read, not a
    /// current one, and is never worded as "clear".
    var needsYouIsCurrent: Bool
    /// The daemon's Slack state and conversation list (nil from an older daemon, or before the first frame).
    var slackState: SlackState?
    /// Whether the daemon can archive mail, and may.
    var archiveCapability: FredArchiveCapability
    /// The device-code prompt of an archive grant in progress. Shown in the consent sheet only, never in a pane.
    var archivePrompt: DeviceFlowPrompt?
    /// Why the archive grant failed, in the daemon's words. Shown in the consent sheet only.
    var archiveMessage: String?
    /// The daemon's per-message archive states.
    var archiveRows: [FredArchiveRow]

    init(mailbox: MailboxSnapshot? = nil, calendar: CalendarSnapshot? = nil, isConnected: Bool = true,
         needsYou: FredNeedsYouSnapshot? = nil, sources: [FredSourceStatus] = [],
         needsYouIsCurrent: Bool = true, slackState: SlackState? = nil,
         archiveCapability: FredArchiveCapability = .unsupported, archivePrompt: DeviceFlowPrompt? = nil,
         archiveMessage: String? = nil, archiveRows: [FredArchiveRow] = []) {
        self.archiveMessage = archiveMessage
        self.archiveRows = archiveRows
        self.archiveCapability = archiveCapability
        self.archivePrompt = archivePrompt
        self.slackState = slackState
        self.mailbox = mailbox
        self.calendar = calendar
        self.isConnected = isConnected
        self.needsYou = needsYou
        self.sources = sources
        self.needsYouIsCurrent = needsYouIsCurrent
    }

    /// Whether the daemon speaks the Needs you wire (summary, selector and Today strip), or this is an older one.
    var usesNeedsYouLayout: Bool { needsYou != nil || !sources.isEmpty }

    /// Ids of the messages whose undo the daemon has not yet confirmed.
    var movingBackIds: Set<String> { Set(archiveRows.filter { $0.state == .movingBack }.map(\.messageId)) }

    func status(of kind: FredSourceKind) -> FredSourceStatus? { sources.first { $0.source == kind } }
}

/// What the archive consent sheet asks the daemon to do.
struct FredArchiveConsentActions {
    var grant: () -> Void
    var turnOff: () -> Void
}

/// The views Fred's selector offers.
enum FredTab: Int, CaseIterable {
    case needsYou, mail, slack, calendar

    var title: String {
        switch self {
        case .needsYou: return "Needs you"
        case .mail: return "Mail"
        case .slack: return "Slack"
        case .calendar: return "Calendar"
        }
    }
}

// MARK: - Pure presentation

/// Text and ordering rules for the Inbox and Today panes. Pure: every function
/// takes the clock and zone it needs, so the rules are testable without a view.
enum FredPresentation {

    /// Whether the snapshot's data (and counts) can be trusted enough to show.
    /// `stale` and `rateLimited` keep the last good data under a banner, but
    /// only when there is some: a throttled fetch that never read anything has
    /// no zero to show ("0 unread", "No meetings today").
    static func showsData(_ mailbox: MailboxSnapshot) -> Bool {
        showsData(mailbox.state, hasData: mailbox.updatedAt != nil || mailbox.unreadCount > 0 || !mailbox.items.isEmpty)
    }

    static func showsData(_ calendar: CalendarSnapshot) -> Bool {
        showsData(calendar.state, hasData: calendar.updatedAt != nil || !calendar.events.isEmpty)
    }

    private static func showsData(_ state: SourceState, hasData: Bool) -> Bool {
        switch state {
        case .fresh, .empty: return true
        case .stale, .rateLimited: return hasData
        default: return false
        }
    }

    // MARK: Inbox

    /// Unread first, then newest first. The daemon already sorts this way; the
    /// view does not rely on it.
    static func inboxItems(_ mailbox: MailboxSnapshot?) -> [MailboxItem] {
        guard let mailbox, showsData(mailbox) else { return [] }
        return mailbox.items.sorted { a, b in
            if a.isRead != b.isRead { return !a.isRead }
            return (a.receivedAt ?? .distantPast) > (b.receivedAt ?? .distantPast)
        }
    }

    /// "Inbox · N unread", never with a count the mail source can't vouch for: when the daemon's mail state
    /// (`mailStatus`) is not live or checked, the header is just "Inbox".
    static func inboxHeader(_ mailbox: MailboxSnapshot?, mailStatus: FredSourceStatus? = nil) -> String {
        if let mailStatus, !mailStatus.state.isHealthy { return "Inbox" }
        guard let mailbox, showsData(mailbox) else { return "Inbox" }
        return "Inbox · \(mailbox.unreadCount) unread"
    }

    /// "Alice Smith <alice@x.com>" → "Alice Smith"; anything else as is.
    static func senderName(_ from: String) -> String {
        guard let open = from.firstIndex(of: "<"), from.hasSuffix(">") else { return from }
        let name = from[..<open].trimmingCharacters(in: .whitespaces)
        return name.isEmpty ? from : name
    }

    static func relativeTime(_ date: Date?, now: Date) -> String {
        guard let date else { return "" }
        let secs = Int(now.timeIntervalSince(date))
        if secs < 60 { return "just now" }
        if secs < 3600 { return "\(secs / 60) min ago" }
        if secs < 86_400 { return "\(secs / 3600) h ago" }
        if secs < 172_800 { return "yesterday" }
        return "\(secs / 86_400) d ago"
    }

    static func inboxSpokenLabel(_ item: MailboxItem, now: Date, movingBack: Bool = false) -> String {
        var parts: [String] = []
        if !item.isRead { parts.append("Unread") }
        if item.vip { parts.append("VIP") }
        if item.isInvite { parts.append("Invite") }
        if movingBack { parts.append(FredArchiveWording.movingBack) }
        parts.append(senderName(item.from))
        parts.append(item.subject)
        let when = relativeTime(item.receivedAt, now: now)
        if !when.isEmpty { parts.append(when) }
        return parts.joined(separator: ", ")
    }

    // MARK: Today

    static func isCancelled(_ event: CalendarEvent) -> Bool {
        event.isCancelled || event.status.lowercased() == "cancelled"
    }

    private static func response(_ event: CalendarEvent) -> String {
        (event.status.isEmpty ? event.responseStatus : event.status).lowercased()
    }

    static func isDeclined(_ event: CalendarEvent) -> Bool { response(event) == "declined" }

    /// Today's events in time order (cancelled and declined ones included).
    static func todayEvents(_ calendar: CalendarSnapshot?) -> [CalendarEvent] {
        guard let calendar, showsData(calendar) else { return [] }
        return calendar.events.sorted {
            ($0.start ?? .distantPast, $0.end ?? .distantPast) < ($1.start ?? .distantPast, $1.end ?? .distantPast)
        }
    }

    /// Cancelled, declined and all-day events are never "now" or "next".
    private static func isLive(_ event: CalendarEvent) -> Bool {
        !isCancelled(event) && !isDeclined(event) && !event.isAllDay
    }

    static func isNow(_ event: CalendarEvent, at now: Date) -> Bool {
        guard isLive(event), let start = event.start, let end = event.end else { return false }
        return start <= now && now < end
    }

    static func todayHeader(_ calendar: CalendarSnapshot?) -> String {
        let events = todayEvents(calendar)
        guard !events.isEmpty else { return "Today" }
        let count = events.filter { !isCancelled($0) }.count
        return "Today · \(count) \(count == 1 ? "meeting" : "meetings")"
    }

    /// "Next: Eng sync in 12 min" / "No more meetings today" / "No meetings
    /// today"; `nil` when there is no trustworthy data to count down from.
    static func countdown(_ calendar: CalendarSnapshot?, now: Date) -> String? {
        guard let calendar, showsData(calendar) else { return nil }
        let events = todayEvents(calendar)
        if events.isEmpty { return "No meetings today" }
        let upcoming = events.filter { isLive($0) && ($0.start ?? .distantPast) > now }
        guard let next = upcoming.min(by: { ($0.start ?? .distantFuture) < ($1.start ?? .distantFuture) }),
              let start = next.start else { return "No more meetings today" }
        let minutes = max(1, Int((start.timeIntervalSince(now) / 60).rounded(.up)))
        return "Next: \(next.title) in \(duration(minutes))"
    }

    private static func duration(_ minutes: Int) -> String {
        guard minutes >= 60 else { return "\(minutes) min" }
        let (h, m) = (minutes / 60, minutes % 60)
        return m == 0 ? "\(h) h" : "\(h) h \(m) min"
    }

    /// The word for an event's status. Never colour alone.
    static func statusWord(_ event: CalendarEvent) -> String {
        if isCancelled(event) { return "Cancelled" }
        switch response(event) {
        case "accepted": return "Accepted"
        case "tentativelyaccepted", "tentative": return "Tentative"
        case "declined": return "Declined"
        case "organizer": return "Organizer"
        default: return "No response"
        }
    }

    /// "9:30–10:00 am", "11:30 am–12:30 pm", "All day".
    static func timeRange(_ event: CalendarEvent, in zone: TimeZone) -> String {
        if event.isAllDay { return "All day" }
        guard let start = event.start else { return "" }
        let s = clockParts(start, in: zone)
        guard let end = event.end else { return "\(s.time) \(s.meridiem)" }
        let e = clockParts(end, in: zone)
        if s.meridiem == e.meridiem { return "\(s.time)–\(e.time) \(e.meridiem)" }
        return "\(s.time) \(s.meridiem)–\(e.time) \(e.meridiem)"
    }

    /// "9:42 am".
    static func clockText(_ date: Date, in zone: TimeZone) -> String {
        let p = clockParts(date, in: zone)
        return "\(p.time) \(p.meridiem)"
    }

    private static func clockParts(_ date: Date, in zone: TimeZone) -> (time: String, meridiem: String) {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = zone
        let c = calendar.dateComponents([.hour, .minute], from: date)
        let hour = c.hour ?? 0
        let hour12 = hour % 12 == 0 ? 12 : hour % 12
        return (String(format: "%d:%02d", hour12, c.minute ?? 0), hour < 12 ? "am" : "pm")
    }

    static func todaySpokenLabel(_ event: CalendarEvent, now: Date, in zone: TimeZone) -> String {
        var parts: [String] = []
        if isNow(event, at: now) { parts.append("Now") }
        parts.append(event.title)
        parts.append(timeRange(event, in: zone))
        parts.append(statusWord(event))
        return parts.joined(separator: ", ")
    }
}

// MARK: - Scheduler

/// Timers the surface uses, injectable so tests fire them by hand instead of
/// waiting on the wall clock. Cancelling (or releasing) the token stops a job.
struct FredScheduler {
    var every: (_ interval: TimeInterval, _ action: @escaping () -> Void) -> AnyCancellable
    var after: (_ delay: TimeInterval, _ action: @escaping () -> Void) -> AnyCancellable

    static let live = FredScheduler(
        every: { interval, action in
            let timer = Timer(timeInterval: interval, repeats: true) { _ in action() }
            RunLoop.main.add(timer, forMode: .common)
            return AnyCancellable { timer.invalidate() }
        },
        after: { delay, action in
            let item = DispatchWorkItem(block: action)
            DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: item)
            return AnyCancellable { item.cancel() }
        })
}

// MARK: - Key monitor

/// The local key-down monitor, injectable so tests deliver events by hand. Releasing the token removes it.
struct FredKeyMonitor {
    var install: (_ handler: @escaping (NSEvent) -> NSEvent?) -> AnyCancellable

    static let live = FredKeyMonitor { handler in
        let monitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown, handler: handler)
        return AnyCancellable {
            if let monitor { NSEvent.removeMonitor(monitor) }
        }
    }
}

// MARK: - Surface

/// Fred's information surface: Inbox and Today side by side, rendered from the
/// daemon's snapshots without an agent turn. "Now", the next-meeting countdown
/// and relative times are recomputed from the injected clock every 30 s.
final class FredSurfaceView: NSView {

    /// Re-renders on assignment.
    var model: FredSurfaceModel {
        didSet {
            render()
            updateArchiveNotice()   // the sign-in button depends on the mailbox
        }
    }

    /// Subscriptions that feed `model`; owned here so they live exactly as long
    /// as the view (set by `FredBindings`).
    var subscriptions = Set<AnyCancellable>()

    /// Detail of the selected message or event, shown below the two lists
    /// (full width, so Inbox and Today both stay visible). Nil until a row is
    /// selected.
    private(set) var detailView: FredDetailView?

    /// Retry on a stale or failed pane: ask the daemon to fetch Fred's mail and
    /// calendar now. The app sends the existing `refresh(fred: true)` frame.
    private let onRetry: (() -> Void)?

    /// Retry on one source's header (Needs you layout): wake that source only.
    private let onRetrySource: ((FredSourceKind) -> Void)?

    /// Fred came on screen: ask the daemon for a calendar refresh (at most once per `openedInterval`).
    private let onOpened: (() -> Void)?
    private var lastOpenedAt: Date?
    private var retryCooldown = Set<FredSourceKind>()
    private var cooldownJobs: [FredSourceKind: AnyCancellable] = [:]

    /// The view the selector shows on the left (Needs you layout only).
    private(set) var selectedTab: FredTab = .needsYou

    private let clock: () -> Date
    private let pasteboard: NSPasteboard
    private let timeZone: TimeZone
    private let detailActions: FredDetailActions?
    private let scheduler: FredScheduler
    private let keyMonitor: FredKeyMonitor
    private var keyMonitorToken: AnyCancellable?
    /// The pending look for the end of a revealed row action, while the Inbox is held.
    private var heldInboxJob: AnyCancellable?
    private var selectedItemId: String?
    private var isReloading = false
    private var clockJob: AnyCancellable?
    private var bannerJob: AnyCancellable?
    private var bannerGeneration = 0

    /// The result of the last "send to Fred", kept here (not in the detail view,
    /// which is replaced when the selection moves) so it is always shown. It
    /// clears itself after a few seconds.
    private(set) var seedBannerText: String?

    var selectedInboxRow: Int? { inboxPane.table.selectedRow >= 0 ? inboxPane.table.selectedRow : nil }
    var selectedTodayRow: Int? { todayPane.table.selectedRow >= 0 ? todayPane.table.selectedRow : nil }

    private let summaryLabel = NSTextField(labelWithString: "")
    private let selector = NSSegmentedControl(labels: FredTab.allCases.map(\.title), trackingMode: .selectOne,
                                              target: nil, action: nil)
    private let needsYouPane: FredPane
    private let calendarPane: FredPane
    private let slackTab: FredSlackTabView
    private let needsYouRows = FredNeedsYouRows()
    private let calendarRows = FredCalendarRows()
    private weak var selectedTable: NSTableView?
    private let disconnectedBanner = SourceStateBanner()
    private let seedBanner = NSTextField(wrappingLabelWithString: "")
    private let inboxPane: FredPane
    private let todayPane: FredPane
    private let inboxRows = FredInboxRows()
    private let todayRows = FredTodayRows()

    /// This window's identity in the shared `FredArchiveStore` (one surface per window).
    let archiveWindowId = UUID().uuidString
    private let archive: FredArchiveStore?
    /// Asks for permission to change the mailbox (the Microsoft sign-in for the write grant).
    var onArchiveNeedsConsent: (() -> Void)? {
        didSet { updateArchiveNotice() }
    }
    private var archiveSubscriptions = Set<AnyCancellable>()
    /// Read by the default `archivePermit`. Replaced by tests.
    var voiceOverEnabled: () -> Bool = { NSWorkspace.shared.isVoiceOverEnabled }
    /// Whether a person asked for this archive. Replaced by tests.
    lazy var archivePermit: (NSEvent?, NSView, FredArchiveOrigin) -> HumanGestureVerdict = { [unowned self] event, control, origin in
        // A VoiceOver action has no event of its own, and AppKit may still hold an old one that would be
        // refused as stale. A synthetic one is passed on so app-control input is refused.
        let ignoresEvent = origin == .accessibility && !SyntheticInputGate.isSynthetic(event)
        return HumanGesture.permit(ignoresEvent ? nil : event, control: control, menuSelection: origin == .menu,
                                   contextMenuPick: origin == .menu, rowSwipe: origin == .swipe,
                                   voiceOverEnabled: voiceOverEnabled)
    }
    /// Says an archive announcement to VoiceOver. Replaced by tests. The text holds the subject: never log it.
    lazy var announce: (String) -> Void = { [unowned self] text in
        NSAccessibility.post(element: self, notification: .announcementRequested,
                             userInfo: [.announcement: text, .priority: NSAccessibilityPriorityLevel.high.rawValue])
    }
    private let noticeView = FredArchiveNoticeView()
    private let noticeHost = FredArchiveNoticeHost()
    private let undoToastView = FredUndoToastView()
    private let undoPermit: (NSEvent?, NSView) -> HumanGestureVerdict
    /// The notice whose row has already been scrolled into view.
    private var scrolledNotice: FredArchiveNotice?

    private let archiveConsent: FredArchiveConsentActions?
    private let archiveGate: PersonGate
    /// The Inbox header's pull-down. Built once and updated in place, so a render never closes an open menu.
    private let inboxMenuButton = NSPopUpButton(frame: .zero, pullsDown: true)
    private let archiveMenuItem = NSMenuItem()
    /// The open consent sheet, nil when there is none.
    private(set) var archiveConsentController: FredArchiveConsentController?

    private static let refreshInterval: TimeInterval = 30
    private static let bannerLifetime: TimeInterval = 8
    /// A pressed Retry stays disabled this long (the daemon also debounces per source).
    static let retryCooldownInterval: TimeInterval = 2
    /// The "opened" calendar refresh goes out at most this often.
    static let openedInterval: TimeInterval = 30
    private static let heldInboxInterval: TimeInterval = 0.25

    init(model: FredSurfaceModel,
         clock: @escaping () -> Date = { Date() },
         pasteboard: NSPasteboard = .general,
         timeZone: TimeZone = .current,
         scheduler: FredScheduler = .live,
         keyMonitor: FredKeyMonitor = .live,
         detail: FredDetailActions? = nil,
         slack: FredSlackActions? = nil,
         onRetry: (() -> Void)? = nil,
         onRetrySource: ((FredSourceKind) -> Void)? = nil,
         onOpened: (() -> Void)? = nil,
         archive: FredArchiveStore? = nil,
         archiveConsent: FredArchiveConsentActions? = nil,
         archiveGate: PersonGate = PersonGate(),
         undoPermit: ((NSEvent?, NSView) -> HumanGestureVerdict)? = nil) {
        self.model = model
        self.archive = archive
        self.archiveConsent = archiveConsent
        self.archiveGate = archiveGate
        self.undoPermit = undoPermit ?? { HumanGesture.permit($0, control: $1) }
        self.detailActions = detail
        self.onRetry = onRetry
        self.onRetrySource = onRetrySource
        self.onOpened = onOpened
        self.scheduler = scheduler
        self.keyMonitor = keyMonitor
        self.clock = clock
        self.pasteboard = pasteboard
        self.timeZone = timeZone
        self.inboxPane = FredPane(idPrefix: "fred.inbox", title: "Inbox", sourceName: "Mail",
                                  emptyText: "No messages in your Inbox", showsCountdown: false)
        self.todayPane = FredPane(idPrefix: "fred.today", title: "Today", sourceName: "Calendar",
                                  emptyText: "No meetings today", showsCountdown: true)
        self.needsYouPane = FredPane(idPrefix: "fred.needs", title: "Needs you", sourceName: "Fred",
                                     emptyText: "", showsCountdown: false)
        self.calendarPane = FredPane(idPrefix: "fred.calendar", title: "Calendar", sourceName: "Calendar",
                                     emptyText: "No meetings today", showsCountdown: false)
        self.slackTab = FredSlackTabView(actions: slack)
        super.init(frame: NSRect(x: 0, y: 0, width: 900, height: 300))
        if onRetry != nil {
            for pane in [inboxPane, todayPane] {
                pane.setRetry { [weak self] in self?.onRetry?() }
            }
        }
        for (pane, kind) in [(inboxPane, FredSourceKind.mail), (todayPane, .calendar), (calendarPane, .calendar)] {
            pane.onStatusRetry = { [weak self] in self?.pressRetry(kind) }
        }
        slackTab.onRetry = { [weak self] in self?.pressRetry(.slack) }
        slackTab.onSeedResult = { [weak self] failure in self?.showSeedResult(failure) }
        buildHierarchy()
        buildInboxMenu()
        inboxRows.offersArchive = { [weak self] item in
            guard let self, item.canArchive else { return false }
            let availability = archiveAvailability(for: item)
            return availability == .available || availability == .needsConsent
        }
        inboxRows.onArchive = { [weak self] messageId, control in
            self?.requestArchive(messageId: messageId, origin: .accessibility,
                                 event: NSApp.currentEvent, control: control)
        }
        noticeView.onAction = { [weak self] in self?.performNoticeAction() }
        observeArchive()
        render()
    }

    required init?(coder: NSCoder) { fatalError("FredSurfaceView is built in code") }

    /// Re-evaluate "Now", the countdown and relative times against `clock()`.
    /// The view calls this itself every 30 s.
    func refreshClock() {
        render()
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        clockJob = nil
        keyMonitorToken = nil
        if let sheet = archiveConsentController, sheet.window.sheetParent !== window { endArchiveConsent() }
        if window != nil {
            keyMonitorToken = keyMonitor.install { [weak self] event in
                guard let self else { return event }
                return self.handleEscape(event)
            }
            startClock()
            noteOpened()
        }
    }

    /// Esc closes a revealed Inbox row action. A swipe doesn't move keyboard focus, so the table alone
    /// would not hear it. Every other event passes through.
    private func handleEscape(_ event: NSEvent) -> NSEvent? {
        guard event.keyCode == 53, let window, event.window === window,
              inboxPane.table.showsRowActions else { return event }
        inboxPane.table.closeRowActions()
        return nil
    }

    /// Fred came back on screen (shown again after another focus).
    override func viewDidUnhide() {
        super.viewDidUnhide()
        if window != nil { noteOpened() }
    }

    /// Send the "opened" calendar refresh, at most once per `openedInterval`.
    func noteOpened() {
        guard let onOpened else { return }
        let now = clock()
        if let last = lastOpenedAt, now.timeIntervalSince(last) < Self.openedInterval { return }
        lastOpenedAt = now
        onOpened()
    }

    /// Press Retry for `kind` as the user would: sends that source's refresh, then stays disabled for
    /// `retryCooldownInterval`.
    func pressRetry(_ kind: FredSourceKind) {
        guard let onRetrySource, !retryCooldown.contains(kind) else { return }
        onRetrySource(kind)
        retryCooldown.insert(kind)
        cooldownJobs[kind] = scheduler.after(Self.retryCooldownInterval) { [weak self] in
            self?.retryCooldown.remove(kind)
            self?.cooldownJobs[kind] = nil
            self?.render()
        }
        render()
    }

    /// Whether `kind`'s Retry is currently disabled by a recent press.
    func isRetryCoolingDown(_ kind: FredSourceKind) -> Bool { retryCooldown.contains(kind) }

    /// Choose a selector view as the user would.
    func selectTab(_ tab: FredTab) {
        guard selectedTab != tab else { return }
        selectedTab = tab
        render()
    }

    /// Start the 30 s repeating refresh (replacing any running one).
    func startClock() {
        clockJob = scheduler.every(Self.refreshInterval) { [weak self] in self?.refreshClock() }
    }

    // MARK: - Archive consent

    var fredArchiveAvailability: NostromoKit.FredArchiveAvailability {
        .derive(capability: model.archiveCapability, isConnected: model.isConnected)
    }

    /// Open the sheet that asks for permission to archive. Does nothing unless permission is what is missing, or
    /// when a sheet is already open. Never archives anything.
    func presentArchiveConsent() {
        guard fredArchiveAvailability == .needsPermission, let actions = archiveConsent,
              archiveConsentController == nil, let window else { return }
        let sheet = FredArchiveConsentController(capability: model.archiveCapability, actions: actions,
                                                 gate: archiveGate, timeZone: timeZone)
        sheet.onCopy = { [weak self] code in self?.copy(code) }
        sheet.onClose = { [weak self] in self?.endArchiveConsent() }
        archiveConsentController = sheet
        updateArchiveConsent()
        window.beginSheet(sheet.window)
    }

    // MARK: - Inbox menu

    private func buildInboxMenu() {
        inboxMenuButton.isBordered = false
        (inboxMenuButton.cell as? NSPopUpButtonCell)?.arrowPosition = .noArrow
        inboxMenuButton.autoenablesItems = false   // or AppKit re-enables the item while disconnected
        inboxMenuButton.setAccessibilityIdentifier("fred.inbox.menu")
        inboxMenuButton.setAccessibilityLabel("Inbox options")
        inboxMenuButton.addItem(withTitle: "⋯")
        // A fixed colour: the system's own dims in a window that isn't key.
        inboxMenuButton.item(at: 0)?.attributedTitle = NSAttributedString(string: "⋯", attributes: [
            .font: NSFont.systemFont(ofSize: 14, weight: .bold),
            .foregroundColor: Theme.fg,
        ])
        archiveMenuItem.target = self
        archiveMenuItem.action = #selector(archiveMenuItemChosen)
        inboxMenuButton.menu?.addItem(archiveMenuItem)
        inboxPane.setHeaderAccessory(inboxMenuButton)
    }

    /// The item follows the daemon's reported capability only: nothing flips it ahead of the next state.
    private func updateInboxMenu() {
        inboxMenuButton.isHidden = archiveConsent == nil || model.archiveCapability == .unsupported
        archiveMenuItem.title = model.archiveCapability == .on
            ? FredArchiveWording.turnOffArchive : FredArchiveWording.enableArchive
        let availability = fredArchiveAvailability
        archiveMenuItem.isEnabled = availability != .disconnected
        archiveMenuItem.toolTip = availability == .disconnected ? availability.tooltip : nil
    }

    @objc private func archiveMenuItemChosen() {
        switch fredArchiveAvailability {
        case .available: archiveConsent?.turnOff()   // only reduces access, so it isn't confirmed
        case .needsPermission: presentArchiveConsent()
        case .disconnected, .unsupported: break
        }
    }

    private func updateArchiveConsent() {
        archiveConsentController?.update(capability: model.archiveCapability, isConnected: model.isConnected,
                                         prompt: model.archivePrompt, message: model.archiveMessage,
                                         now: clock())
    }

    private func endArchiveConsent() {
        guard let sheet = archiveConsentController else { return }
        archiveConsentController = nil
        sheet.window.sheetParent?.endSheet(sheet.window)
    }

    // MARK: - Layout

    /// Hidden banners stay in the hierarchy (they just take no height), so the
    /// layout is explicit rather than an `NSStackView` that would detach them.
    override var isFlipped: Bool { true }

    override func layout() {
        super.layout()
        let bannerHeight: CGFloat = disconnectedBanner.isHidden ? 0 : Self.bannerHeight
        disconnectedBanner.frame = NSRect(x: 0, y: 0, width: bounds.width, height: bannerHeight)
        var top = bannerHeight
        if !seedBanner.isHidden {
            let h = seedBanner.sizeThatFits(NSSize(width: bounds.width - 20, height: .greatestFiniteMagnitude)).height + 8
            seedBanner.frame = NSRect(x: 0, y: top, width: bounds.width, height: h)
            top += h
        }
        if model.usesNeedsYouLayout {
            summaryLabel.frame = NSRect(x: 10, y: top + 6, width: max(0, bounds.width - 20), height: 20)
            selector.frame = NSRect(x: 10, y: top + 32, width: min(max(0, bounds.width - 20), 360), height: 24)
            top += 62
        }
        let half = (bounds.width / 2).rounded(.down)
        let available = max(0, bounds.height - top)
        // With a selection the lists keep the top ~40% and the detail takes the rest.
        let listsHeight = detailView == nil ? available : max(Self.minListsHeight, (available * 0.4).rounded(.down))
        let height = min(available, listsHeight)
        let leftWidth: CGFloat
        if model.usesNeedsYouLayout {
            let strip = min(max(240, (bounds.width * 0.34).rounded(.down)), bounds.width)
            leftWidth = max(0, bounds.width - strip - 1)
        } else {
            leftWidth = half
        }
        // A notice with no row takes the bottom of the left pane area, so it covers no row or composer.
        let bottomNotice = archiveNotice != nil && archiveNoticeRow == nil
            ? min(height, noticeView.height(forWidth: leftWidth)) : 0
        let toastHeight = undoToastView.isHidden ? 0 : min(height, FredUndoToastView.height)
        let leftHeight = height - bottomNotice - toastHeight
        if model.usesNeedsYouLayout {
            for pane in [needsYouPane, inboxPane, calendarPane, slackTab] as [NSView] {
                pane.frame = NSRect(x: 0, y: top, width: leftWidth, height: leftHeight)
            }
            todayPane.frame = NSRect(x: leftWidth + 1, y: top,
                                     width: min(max(240, (bounds.width * 0.34).rounded(.down)), bounds.width),
                                     height: height)
        } else {
            inboxPane.frame = NSRect(x: 0, y: top, width: leftWidth, height: leftHeight)
            todayPane.frame = NSRect(x: half + 1, y: top, width: max(0, bounds.width - half - 1), height: height)
        }
        if let detailView {
            let y = top + height + 1
            detailView.frame = NSRect(x: 0, y: y, width: bounds.width, height: max(0, bounds.height - y))
        }
        undoToastView.frame = NSRect(x: 0, y: top + leftHeight, width: leftWidth, height: toastHeight)
        inboxPane.layoutSubtreeIfNeeded()
        placeArchiveNotice()
    }

    private static let minListsHeight: CGFloat = 140

    // MARK: - Archive notice

    private var archiveNotice: FredArchiveNotice? { archive?.notice(for: archiveWindowId) }

    /// Whether a notice is on screen. A notice takes precedence over the undo toast.
    var isArchiveNoticeShown: Bool { archiveNotice != nil }

    /// The Inbox row the notice belongs under: its message is listed and the Inbox pane is showing.
    private var archiveNoticeRow: Int? {
        guard let notice = archiveNotice, !inboxPane.isHidden else { return nil }
        return inboxRows.items.firstIndex { $0.id == notice.messageId }
    }

    private func observeArchive() {
        guard let archive else { return }
        // The store has one callback for all windows: pass each announcement on to the surfaces before this one.
        let others = archive.onAnnouncement
        archive.onAnnouncement = { [weak self] text, windowId in
            others?(text, windowId)
            if let self, windowId == archiveWindowId { announce(text) }
        }
        // `objectWillChange` fires before the change, so read the store on the next turn.
        archive.objectWillChange
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in
                self?.updateArchiveNotice()
                self?.updateDetailArchiveAvailability()
            }
            .store(in: &archiveSubscriptions)
        let clip = inboxPane.scroll.contentView
        clip.postsBoundsChangedNotifications = true
        NotificationCenter.default.publisher(for: NSView.boundsDidChangeNotification, object: clip)
            .sink { [weak self] _ in self?.placeArchiveNotice() }
            .store(in: &archiveSubscriptions)
    }

    private func updateArchiveNotice() {
        if let notice = archiveNotice {
            noticeView.show(text: notice.text, actionTitle: noticeActionTitle(for: notice))
        } else {
            scrolledNotice = nil
        }
        noticeHost.isHidden = archiveNotice == nil
        updateUndoToast()
        needsLayout = true
    }

    /// Whether the Inbox pane (on the Mail tab) is showing the sign-in prompt.
    private var inboxShowsSignIn: Bool {
        guard model.mailbox?.state == .unauthenticated, let prompt = model.mailbox?.authPrompt else { return false }
        return prompt.isBrowserSignIn || prompt.isDeviceCodeSignIn
    }

    /// The notice's button title, or nil when there is nothing for a button to do.
    private func noticeActionTitle(for notice: FredArchiveNotice) -> String? {
        switch notice.action {
        case .grantPermission:
            return onArchiveNeedsConsent == nil ? nil : FredArchiveWording.grantPermissionButton
        case .signIn:
            return inboxShowsSignIn || onArchiveNeedsConsent != nil ? FredArchiveWording.signInButton : nil
        case .openInOutlook:
            guard detailActions != nil, FredWebLink.url(from: notice.webLink) != nil else { return nil }
            return FredArchiveWording.openInOutlookButton
        case nil:
            return nil
        }
    }

    private func performNoticeAction() {
        guard let notice = archiveNotice else { return }
        switch notice.action {
        case .grantPermission:
            onArchiveNeedsConsent?()
        case .signIn:
            if !inboxShowsSignIn {
                onArchiveNeedsConsent?()
            } else if model.usesNeedsYouLayout {
                selectTab(.mail)
            }
        case .openInOutlook:
            if let url = FredWebLink.url(from: notice.webLink) { detailActions?.open(url) }
        case nil:
            break
        }
    }

    // MARK: - Undo toast

    /// The store's live toast, when this window archived it.
    private var undoToast: FredArchiveToast? {
        guard let toast = archive?.toast, toast.windowId == archiveWindowId else { return nil }
        return toast
    }

    private func updateUndoToast() {
        let toast = undoToast
        if let toast { undoToastView.show(toast) }
        let hides = toast == nil || isArchiveNoticeShown
        // Read first: AppKit may move the focus itself when the button is hidden.
        let movesFocus = hides && window?.firstResponder === undoToastView.button
        undoToastView.isHidden = hides
        if movesFocus { window?.makeFirstResponder(leftTable) }
    }

    /// The table of the left pane the selected tab shows (the Slack tab has none).
    private var leftTable: FredTable? {
        [inboxPane, needsYouPane, calendarPane].first { !$0.isHidden }?.table
    }

    /// Tab from a left pane's table: to Undo while the toast is up. False leaves Tab to the table.
    private func focusUndo() -> Bool {
        guard !undoToastView.isHidden, let window else { return false }
        return window.makeFirstResponder(undoToastView.button)
    }

    /// Shift-Tab on Undo: back to the left table, or the normal order where there is none.
    private func leaveUndoBackwards() {
        if let leftTable {
            window?.makeFirstResponder(leftTable)
        } else {
            window?.selectKeyView(preceding: undoToastView.button)
        }
    }

    /// Undo this window's archive, for a person's gesture only. True when the undo was asked for.
    @discardableResult
    func requestUndo(_ event: NSEvent?) -> Bool {
        guard undoToast != nil, case .human = undoPermit(event, undoToastView.button) else { return false }
        archive?.undo()
        return true
    }

    /// Put the notice under its row, or at the bottom of the left pane area, and size that row to match.
    private func placeArchiveNotice() {
        let table = inboxPane.table
        guard let notice = archiveNotice else {
            setNoticeRowHeight(nil)
            return
        }
        guard let row = archiveNoticeRow else {
            setNoticeRowHeight(nil)
            noticeHost.scrollTarget = nil
            // layout() shortened the left panes to leave this gap.
            let height = noticeView.height(forWidth: inboxPane.frame.width)
            noticeHost.frame = NSRect(x: inboxPane.frame.minX, y: inboxPane.frame.maxY,
                                      width: inboxPane.frame.width, height: height)
            noticeView.frame = noticeHost.bounds
            return
        }
        let height = noticeView.height(forWidth: table.rect(ofRow: row).width)
        setNoticeRowHeight((notice.messageId, height))
        let clip = inboxPane.scroll.contentView
        if scrolledNotice != notice, clip.bounds.height > 0 {
            scrolledNotice = notice   // first: scrolling re-enters through the bounds observer
            table.scrollRowToVisible(row)
        }
        noticeHost.scrollTarget = inboxPane.scroll
        noticeHost.frame = convert(clip.bounds, from: clip)
        let rowRect = table.rect(ofRow: row)
        noticeView.frame = noticeHost.convert(
            NSRect(x: rowRect.minX, y: rowRect.minY + FredInboxRows.rowHeight, width: rowRect.width, height: height),
            from: table)
    }

    private func setNoticeRowHeight(_ new: (messageId: String, height: CGFloat)?) {
        let old = inboxRows.notice
        guard old?.messageId != new?.messageId || old?.height != new?.height else { return }
        inboxRows.notice = new
        let changed = IndexSet(inboxRows.items.indices.filter {
            let id = inboxRows.items[$0].id
            return id == old?.messageId || id == new?.messageId
        })
        NSAnimationContext.runAnimationGroup { context in
            context.duration = 0
            inboxPane.table.noteHeightOfRows(withIndexesChanged: changed)
        }
    }

    // MARK: - Archive

    /// Whether `item` can be archived now. Only Microsoft mail is offered: the item carries no provider,
    /// so it is told by its Outlook link. The daemon makes the final check.
    func archiveAvailability(for item: MailboxItem) -> FredArchiveAvailability {
        guard let archive, let url = FredWebLink.url(from: item.webLink),
              FredWebLink.buttonTitle(for: url) == "Open in Outlook" else { return .notOffered }
        if !model.isConnected || archive.availability == .disconnected { return .disconnected }
        return archive.availability == .needsConsent ? .needsConsent : .available
    }

    /// Updates the open detail's Archive button in place, for the message it shows (not the Inbox selection).
    private func updateDetailArchiveAvailability() {
        guard let detailView, case .mail(let message) = detailView.subject else { return }
        detailView.archiveAvailability = archiveAvailability(for: message)
    }

    /// The one way any gesture archives a message, or asks for the permission to.
    func requestArchive(messageId: String, origin: FredArchiveOrigin, event: NSEvent?, control: NSView) {
        guard let archive, let item = model.mailbox?.items.first(where: { $0.id == messageId }) else { return }
        let availability = archiveAvailability(for: item)
        guard availability == .available || availability == .needsConsent,
              case .human = archivePermit(event, control, origin) else { return }
        if availability == .needsConsent {
            if let onArchiveNeedsConsent { onArchiveNeedsConsent() } else { presentArchiveConsent() }
        } else {
            _ = archive.commit(FredArchiveMessage(id: item.id, subject: item.subject, webLink: item.webLink),
                               origin: origin, windowId: archiveWindowId)
        }
    }

    /// Fills the Inbox row menu for the right-clicked row. An empty menu is not shown.
    private func fillInboxMenu(_ menu: NSMenu) {
        menu.removeAllItems()
        let row = inboxPane.table.menuRow
        guard inboxRows.items.indices.contains(row) else { return }
        let message = inboxRows.items[row]
        let availability = archiveAvailability(for: message)
        guard availability != .notOffered else { return }
        let item = NSMenuItem(title: "Archive", action: #selector(archiveFromMenu(_:)), keyEquivalent: "a")
        item.keyEquivalentModifierMask = [.control, .command]   // shown only: a context menu has no shortcuts
        item.target = self
        item.representedObject = message.id   // the table can reload while the menu is up
        if availability == .disconnected {
            item.isEnabled = false
            item.toolTip = "Not connected to nostromd"
        }
        menu.addItem(item)
    }

    /// A click on the revealed Archive button, and a full swipe.
    private func archiveFromSwipe(messageId: String, table: NSTableView) {
        requestArchive(messageId: messageId, origin: .swipe, event: NSApp.currentEvent, control: table)
        inboxPane.table.closeRowActions()
    }

    @objc private func archiveFromMenu(_ sender: NSMenuItem) {
        guard let messageId = sender.representedObject as? String else { return }
        requestArchive(messageId: messageId, origin: .menu, event: NSApp.currentEvent, control: inboxPane.table)
    }

    /// The message ⌃⌘A means, from where the keyboard focus is, with the view holding that focus.
    private func shortcutArchiveTarget() -> (messageId: String, control: NSView)? {
        guard let focus = window?.firstResponder as? NSView, !focus.isHiddenOrHasHiddenAncestor else { return nil }
        if focus.isDescendant(of: inboxPane.table) {
            guard let row = selectedInboxRow, inboxRows.items.indices.contains(row) else { return nil }
            return (inboxRows.items[row].id, focus)
        }
        if let detailView, focus.isDescendant(of: detailView),
           let itemId = selectedItemId, itemId.hasPrefix("mail:") {
            return (String(itemId.dropFirst("mail:".count)), focus)
        }
        return nil
    }

    // MARK: - Selection

    /// Select Inbox row `row` as the user would (shows its detail).
    func selectInboxRow(_ row: Int) {
        select(row: row, in: inboxPane.table)
    }

    /// Select Today row `row` as the user would (shows its detail).
    func selectTodayRow(_ row: Int) {
        select(row: row, in: todayPane.table)
    }

    /// Select Needs you row `row` as the user would (opens its detail, or Mail for "and N more").
    func selectNeedsYouRow(_ row: Int) {
        guard row >= 0, row < needsYouPane.table.numberOfRows else { return }
        isReloading = true
        needsYouPane.table.selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
        isReloading = false
        showDetail(for: needsYouPane.table)
    }

    /// Select Calendar-tab row `row` as the user would (shows its detail).
    func selectCalendarRow(_ row: Int) {
        select(row: row, in: calendarPane.table)
    }

    private func select(row: Int, in table: NSTableView) {
        guard row >= 0, row < table.numberOfRows else { return }
        isReloading = true   // the delegate callback would show the detail a second time
        table.selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
        isReloading = false
        showDetail(for: table)
    }

    private func showDetail(for table: NSTableView) {
        let row = table.selectedRow
        let subject: FredDetailSubject?
        if table === inboxPane.table {
            subject = inboxRows.items.indices.contains(row) ? .mail(inboxRows.items[row]) : nil
        } else if table === calendarPane.table {
            subject = calendarRows.event(at: row).map { .event($0) }
        } else if table === needsYouPane.table {
            guard let item = needsYouRows.item(at: row) else { return }
            if case .more = item {
                selectTab(.mail)   // "and N more"
                return
            }
            if case .row(let row) = item, row.source == .slack {
                openSlackConversation(for: row)
                return
            }
            subject = needsYouSubject(item)
        } else {
            subject = todayRows.events.indices.contains(row) ? .event(todayRows.events[row]) : nil
        }
        guard let subject, let actions = detailActions else { return }
        for other in [inboxPane, todayPane, calendarPane, needsYouPane].map(\.table) where other !== table {
            other.deselectAll(nil)
        }
        selectedTable = table
        // Same item again (a click on the selected row, Return): keep the view,
        // its loaded detail and any prompt the user is editing.
        if detailView != nil, selectedItemId == subject.itemId { return }
        detailView?.removeFromSuperview()
        let view = FredDetailView(subject: subject, actions: wiredToSurface(actions))
        addSubview(view)
        detailView = view
        updateDetailArchiveAvailability()
        selectedItemId = subject.itemId
        needsLayout = true
    }

    /// Enter (or a click) on a Slack row in Needs you: the Slack tab, with that conversation selected.
    private func openSlackConversation(for row: NeedsYouRow) {
        selectTab(.slack)
        guard let target = FredNeedsYouPresentation.slackTarget(row) else { return }
        // A mention scrolls to and marks its message; a thread row opens that thread beside the conversation.
        if target.isThread {
            slackTab.select(conversationId: target.conversation, thread: target.ts)
        } else {
            slackTab.select(conversationId: target.conversation, highlight: target.ts)
        }
    }

    /// ⌘⇧M in the Slack tab marks the conversation (or thread) on screen read; ⌘Z undoes the archive while
    /// its toast is on screen; ⌃⌘A archives the message in focus. All act for a person's key press only.
    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        let flags = event.modifierFlags.intersection(.deviceIndependentFlagsMask).subtracting([.capsLock, .numericPad, .function])
        if event.type == .keyDown, flags == [.command, .shift], event.charactersIgnoringModifiers?.lowercased() == "m",
           selectedTab == .slack, !slackTab.isHiddenOrHasHiddenAncestor, window?.isKeyWindow == true,
           event.window === window, slackTab.handleMarkReadKey(event) {
            return true
        }
        // Otherwise ⌘Z stays the Edit menu's Undo.
        if event.type == .keyDown, flags == .command, event.charactersIgnoringModifiers?.lowercased() == "z",
           !undoToastView.isHiddenOrHasHiddenAncestor, window?.isKeyWindow == true,
           event.window === window, requestUndo(event) {
            return true
        }
        // A held key must not archive message after message.
        if event.type == .keyDown, flags == [.control, .command], event.charactersIgnoringModifiers?.lowercased() == "a",
           !event.isARepeat, window?.isKeyWindow == true, event.window === window,
           let target = shortcutArchiveTarget() {
            requestArchive(messageId: target.messageId, origin: .keyboard, event: event, control: target.control)
            return true
        }
        return super.performKeyEquivalent(with: event)
    }

    /// The Slack tab, for tests and bindings.
    var slackTabView: FredSlackTabView { slackTab }

    /// The message or event a Needs you row stands for, found in the snapshots the surface holds.
    private func needsYouSubject(_ item: FredNeedsYouItem) -> FredDetailSubject? {
        guard case .row(let row) = item else { return nil }
        switch row.kind {
        case .unreadMail, .vipMail:
            return model.mailbox?.items.first { "mail:\($0.id)" == row.id }.map { .mail($0) }
        case .meetingSoon:
            return model.calendar?.events.first { "meeting:\($0.id)" == row.id }.map { .event($0) }
        case .invite:
            return model.calendar?.pendingInvites.first { "invite:\($0.id)" == row.id }.map { .event($0) }
        case .slackDm, .slackMention, .slackThread, .unknown:
            return nil
        }
    }

    /// `actions` joined to the surface: Archive goes through `requestArchive`, and every seed result is also
    /// reported here, since the surface outlives the detail view the user may have moved away from.
    private func wiredToSurface(_ actions: FredDetailActions) -> FredDetailActions {
        var wrapped = actions
        wrapped.archive = { [weak self] messageId, control in
            self?.requestArchive(messageId: messageId, origin: .detail, event: NSApp.currentEvent, control: control)
        }
        wrapped.seedFred = { [weak self] text, completion in
            actions.seedFred(text) { failure in
                completion(failure)
                self?.showSeedResult(failure)
            }
        }
        return wrapped
    }

    private func showSeedResult(_ failure: WorkError?) {
        let text: String
        if let failure {
            text = failure.code == "fred_not_running"
                ? FredDetailView.couldNotSeedNotRunning
                : "Couldn't send to Fred: \(failure.message)"
        } else {
            text = FredDetailView.sentToFred
        }
        seedBannerText = text
        seedBanner.stringValue = text
        seedBanner.textColor = failure == nil ? Theme.fgMuted : Theme.redSweater
        seedBanner.isHidden = false
        needsLayout = true
        bannerGeneration += 1
        let generation = bannerGeneration
        bannerJob = scheduler.after(Self.bannerLifetime) { [weak self] in
            guard let self, self.bannerGeneration == generation else { return }
            self.seedBannerText = nil
            self.seedBanner.isHidden = true
            self.needsLayout = true
        }
    }

    private func restoreSelection() {
        guard let id = selectedItemId else { return }
        isReloading = true
        defer { isReloading = false }
        func restore(in table: FredTable, _ row: Int?) {
            if let row { table.selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false) }
        }
        if selectedTable === calendarPane.table {
            restore(in: calendarPane.table, calendarRows.row(forItemId: id))
        } else if selectedTable === needsYouPane.table {
            restore(in: needsYouPane.table, needsYouRows.row(where: { needsYouSubject($0)?.itemId == id }))
        } else if let row = inboxRows.items.firstIndex(where: { "mail:\($0.id)" == id }) {
            inboxPane.table.selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
        } else if let row = todayRows.events.firstIndex(where: { "event:\($0.id)" == id }) {
            todayPane.table.selectRowIndexes(IndexSet(integer: row), byExtendingSelection: false)
        }
    }

    static let bannerHeight: CGFloat = 26

    private func buildHierarchy() {
        wantsLayer = true
        layer?.backgroundColor = nil   // the pane's wash (PaneWashView) is the background

        disconnectedBanner.setAccessibilityIdentifier("fred.disconnected.banner")
        disconnectedBanner.allowsRetry = false
        addSubview(disconnectedBanner)
        seedBanner.font = .systemFont(ofSize: 11)
        seedBanner.isHidden = true
        seedBanner.setAccessibilityIdentifier("fred.seed.banner")
        addSubview(seedBanner)
        summaryLabel.font = .systemFont(ofSize: 14, weight: .semibold)
        summaryLabel.textColor = Theme.fg
        summaryLabel.lineBreakMode = .byTruncatingTail
        summaryLabel.setAccessibilityIdentifier("fred.summary")
        addSubview(summaryLabel)
        selector.segmentStyle = .rounded
        selector.target = self
        selector.action = #selector(selectorChanged)
        selector.selectedSegment = selectedTab.rawValue
        selector.setAccessibilityIdentifier("fred.selector")
        selector.setAccessibilityLabel("Fred view")
        addSubview(selector)
        addSubview(needsYouPane)
        addSubview(inboxPane)
        addSubview(calendarPane)
        addSubview(slackTab)
        addSubview(todayPane)
        // A sibling of the panes, so a dimmed (disconnected) pane doesn't dim the notice.
        noticeHost.isHidden = true
        noticeHost.addSubview(noticeView)
        addSubview(noticeHost)
        undoToastView.isHidden = true
        undoToastView.onUndo = { [weak self] in self?.requestUndo(NSApp.currentEvent) }
        undoToastView.button.onPress = { [weak self] event in self?.requestUndo(event) }
        undoToastView.button.onBackTab = { [weak self] in self?.leaveUndoBackwards() }
        for pane in [inboxPane, needsYouPane, calendarPane] {
            pane.table.onTab = { [weak self] in self?.focusUndo() ?? false }
        }
        addSubview(undoToastView)

        needsYouPane.table.dataSource = needsYouRows
        needsYouPane.table.delegate = needsYouRows
        needsYouRows.onJoin = { [weak self] url in self?.detailActions?.join(url) }
        calendarPane.table.dataSource = calendarRows
        calendarPane.table.delegate = calendarRows

        inboxPane.table.dataSource = inboxRows
        inboxPane.table.delegate = inboxRows
        inboxRows.availability = { [weak self] item in self?.archiveAvailability(for: item) ?? .notOffered }
        inboxRows.onSwipeArchive = { [weak self] messageId, table in
            self?.archiveFromSwipe(messageId: messageId, table: table)
        }
        let inboxMenu = NSMenu()
        inboxMenu.autoenablesItems = false   // or AppKit re-enables Archive while disconnected
        inboxMenu.delegate = self
        inboxPane.table.menu = inboxMenu
        todayPane.table.dataSource = todayRows
        todayPane.table.delegate = todayRows
        for pane in [inboxPane, todayPane, calendarPane, needsYouPane] {
            pane.table.onSelectionChange = { [weak self] table in
                guard let self, !self.isReloading else { return }
                self.showDetail(for: table)
            }
        }
        for pane in [inboxPane, todayPane, calendarPane] {
            pane.onCopy = { [weak self] code in self?.copy(code) }
        }
    }

    @objc private func selectorChanged() {
        guard let tab = FredTab(rawValue: selector.selectedSegment) else { return }
        selectTab(tab)
    }

    private func copy(_ code: String) {
        pasteboard.clearContents()
        pasteboard.setString(code, forType: .string)
    }

    // MARK: - Render

    private func render() {
        // Reloading a table clears its selection and reports that as a change;
        // none of it is the user selecting something.
        isReloading = true
        defer { isReloading = false }
        let now = clock()
        let mailbox = model.mailbox
        let calendar = model.calendar
        let newLayout = model.usesNeedsYouLayout

        if model.isConnected {
            disconnectedBanner.clear()
        } else {
            disconnectedBanner.showDisconnected()
        }
        let alpha: CGFloat = model.isConnected ? 1 : 0.5
        for pane in [inboxPane, calendarPane, slackTab, todayPane] as [NSView] { pane.alphaValue = alpha }
        needsYouPane.alphaValue = model.isConnected && model.needsYouIsCurrent ? 1 : 0.5
        summaryLabel.isHidden = !newLayout
        selector.isHidden = !newLayout
        selector.selectedSegment = selectedTab.rawValue
        needsYouPane.isHidden = !(newLayout && selectedTab == .needsYou)
        inboxPane.isHidden = newLayout && selectedTab != .mail
        calendarPane.isHidden = !(newLayout && selectedTab == .calendar)
        slackTab.isHidden = !(newLayout && selectedTab == .slack)
        needsLayout = true

        if newLayout {
            let summary = FredStateWording.summary(needsYou: model.needsYou, sources: model.sources, in: timeZone,
                                                   isConnected: model.isConnected, isCurrent: model.needsYouIsCurrent,
                                                   elsewhereHost: model.slackState?.elsewhereHost, now: now)
            summaryLabel.stringValue = summary
            summaryLabel.setAccessibilityLabel(summary)
            renderNeedsYou(now: now)
            renderSlack()
        }

        // Inbox. Reloading would close a revealed row action, so the data and the table both wait for it.
        if !model.isConnected { inboxPane.table.closeRowActions() }
        var inbox: (archivedAway: IndexSet, previousIds: [String])?
        if inboxPane.table.showsRowActions {
            waitForRowActionToClose()
        } else {
            heldInboxJob = nil
            inbox = renderInbox(now: now)
        }

        // Today
        let calendarStatus = newLayout ? model.status(of: .calendar) : nil
        let events = FredPresentation.todayEvents(calendar)
        todayRows.set(events, now: now, zone: timeZone)
        let todayPrompt = calendar?.state == .unauthenticated ? (calendar?.authPrompt ?? mailbox?.authPrompt) : nil
        todayPane.render(
            header: FredPresentation.todayHeader(calendar),
            trailing: FredPresentation.countdown(calendar, now: now),
            state: calendar?.state,
            updatedAt: calendar?.updatedAt,
            reason: calendar?.error,
            retryAt: calendar?.retryAt,
            prompt: todayPrompt,
            hasRows: !events.isEmpty,
            showsEmptyMessage: calendar.map { FredPresentation.showsData($0) && events.isEmpty } ?? false,
            status: paneStatus(calendarStatus),
            now: now, zone: timeZone)

        // Calendar tab: today's events, then the invites waiting for an answer.
        if newLayout {
            let invites = calendar.map { FredPresentation.showsData($0) ? $0.pendingInvites : [] } ?? []
            calendarRows.set(events: events, invites: invites, now: now, zone: timeZone)
            calendarPane.render(
                header: FredPresentation.todayHeader(calendar),
                trailing: nil,
                state: calendar?.state,
                updatedAt: calendar?.updatedAt,
                reason: calendar?.error,
                retryAt: calendar?.retryAt,
                prompt: todayPrompt,
                hasRows: !events.isEmpty || !invites.isEmpty,
                showsEmptyMessage: calendar.map { FredPresentation.showsData($0) && events.isEmpty && invites.isEmpty } ?? false,
                status: paneStatus(calendarStatus),
                now: now, zone: timeZone)
        }
        restoreSelection()
        if let inbox, !inbox.archivedAway.isEmpty { advanceSelection(past: inbox.archivedAway, from: inbox.previousIds) }
        updateArchiveNotice()
        updateDetailArchiveAvailability()
        updateArchiveConsent()
        updateInboxMenu()
    }

    /// Renders the Inbox, returning the rows that were archived away and the ids they index into.
    private func renderInbox(now: Date) -> (archivedAway: IndexSet, previousIds: [String]) {
        let mailbox = model.mailbox
        let mailStatus = model.usesNeedsYouLayout ? model.status(of: .mail) : nil
        let items = FredPresentation.inboxItems(mailbox)
        let previousIds = inboxRows.items.map(\.id)
        inboxRows.set(items, now: now, movingBack: model.movingBackIds)
        let (animatable, archivedAway) = archivedRemoval(from: previousIds)
        inboxPane.render(
            header: FredPresentation.inboxHeader(mailbox, mailStatus: mailStatus),
            trailing: nil,
            state: mailbox?.state,
            updatedAt: mailbox?.updatedAt,
            reason: mailbox?.error,
            retryAt: mailbox?.retryAt,
            prompt: mailbox?.state == .unauthenticated ? mailbox?.authPrompt : nil,
            hasRows: !items.isEmpty,
            showsEmptyMessage: mailbox.map { FredPresentation.showsData($0) && items.isEmpty } ?? false,
            status: paneStatus(mailStatus),
            now: now, zone: timeZone,
            updateRows: animatable.map { removal in { [inboxRows] table in inboxRows.apply(removal, to: table) } })
        return (archivedAway, previousIds)
    }

    /// Look again shortly, one look pending at a time, and render once the action has closed.
    private func waitForRowActionToClose() {
        guard heldInboxJob == nil else { return }
        heldInboxJob = scheduler.after(Self.heldInboxInterval) { [weak self] in
            guard let self else { return }
            self.heldInboxJob = nil
            if self.inboxPane.table.showsRowActions {
                self.waitForRowActionToClose()
            } else {
                self.render()
            }
        }
    }

    /// What this update did to the rows listed as `previousIds`, both as indexes into it.
    /// - `animatable`: the rows to take out of the Inbox table without reloading it. Nil when the list changed in
    ///   any way but archived rows leaving, empty when it didn't change at all.
    /// - `archivedAway`: the archived rows that left, whatever else changed. In a mixed change a message moving
    ///   back is not one: an undo can list it under its new id before it is answered.
    ///
    /// Without an archive store, or data to show, nil and empty.
    private func archivedRemoval(from previousIds: [String]) -> (animatable: IndexSet?, archivedAway: IndexSet) {
        guard let archive, model.mailbox.map(FredPresentation.showsData) == true else { return (nil, []) }
        let ids = inboxRows.items.map(\.id)
        let remaining = Set(ids)
        let removed = IndexSet(previousIds.indices.filter { !remaining.contains(previousIds[$0]) })
        let archived = removed.filteredIndexSet { archive.wasArchived(previousIds[$0]) }
        if archived == removed, previousIds.filter(remaining.contains) == ids { return (removed, removed) }
        return (nil, archived.filteredIndexSet { !archive.isMovingBack(previousIds[$0]) })
    }

    /// Move on from an archived row and show the detail of the one selected: the first row after it in the old
    /// order that is still listed, else the nearest before it, else the first row. The window that archived it
    /// always moves; another only if it had that message selected.
    private func advanceSelection(past removed: IndexSet, from previousIds: [String]) {
        let selected = removed.first { "mail:\(previousIds[$0])" == selectedItemId }
        let archivedHere = removed.first { archive?.archivingWindow(of: previousIds[$0]) == archiveWindowId }
        guard let gone = selected ?? archivedHere else { return }
        guard !inboxRows.items.isEmpty else {
            detailView?.removeFromSuperview()
            detailView = nil
            selectedItemId = nil
            needsLayout = true
            return
        }
        let ids = inboxRows.items.map(\.id)
        let nearestFirst = previousIds[gone...] + previousIds[..<gone].reversed()
        selectInboxRow(nearestFirst.lazy.compactMap { ids.firstIndex(of: $0) }.first ?? 0)
    }

    private func renderNeedsYou(now: Date) {
        let rows = model.needsYou?.rows ?? []
        let more = max(0, (model.needsYou?.count ?? 0) - rows.count)
        needsYouRows.set(rows, more: more, now: now, zone: timeZone,
                         slackConversations: model.slackState?.conversations ?? [])
        let hasRows = !rows.isEmpty || more > 0
        let isClear = model.isConnected && model.needsYouIsCurrent && model.needsYou?.summary == .clear
        needsYouPane.setEmptyText(isClear ? "Nothing needs you" : "Checking…")
        needsYouPane.render(
            header: "Needs you", trailing: nil, state: nil, updatedAt: nil, reason: nil, retryAt: nil,
            prompt: nil, hasRows: hasRows, showsEmptyMessage: !hasRows, usesBanner: false,
            status: nil, now: now, zone: timeZone)
    }

    /// The Slack tab: its words come from the one formatter; its list is the daemon's, replaced whole.
    private func renderSlack() {
        slackTab.render(state: model.slackState, source: model.status(of: .slack), in: timeZone, now: clock())
    }

    /// The header line for a source's state: the one wording, plus a Retry (disabled for a moment after a press)
    /// where the state offers one. `nil` (older daemon, or a source the daemon doesn't report): the pane keeps
    /// its legacy banner.
    private func paneStatus(_ status: FredSourceStatus?) -> FredPaneStatus? {
        guard let status else { return nil }
        // Between a Retry press and the end of its cooldown the source says it is checking.
        let checking = retryCooldown.contains(status.source)
        return FredPaneStatus(
            text: checking ? "Checking…" : FredStateWording.words(status, in: timeZone, includesRetry: false, now: clock()),
            showsRetry: FredStateWording.offersRetry(status.state) && onRetrySource != nil,
            retryEnabled: !retryCooldown.contains(status.source))
    }
}

// MARK: - Inbox row menu

extension FredSurfaceView: NSMenuDelegate {
    func menuNeedsUpdate(_ menu: NSMenu) {
        fillInboxMenu(menu)
    }
}

// MARK: - Selectable table

/// Reports selection changes and treats Return as "open this row's detail".
final class FredTable: NSTableView {
    var onSelectionChange: ((FredTable) -> Void)?
    /// A plain Tab. True when it was used.
    var onTab: (() -> Bool)?
    /// Stands in for `clickedRow`, which is read-only, in tests.
    var clickedRowOverride: Int?
    /// The row a context menu is for, or -1.
    var menuRow: Int { clickedRowOverride ?? clickedRow }
    /// Stands in for `rowActionsVisible`, which only a trackpad swipe can make true, in tests.
    var rowActionsVisibleOverride: Bool?
    /// Whether a swiped row's action is revealed.
    var showsRowActions: Bool { rowActionsVisibleOverride ?? rowActionsVisible }

    func closeRowActions() {
        rowActionsVisible = false
        if rowActionsVisibleOverride != nil { rowActionsVisibleOverride = false }
    }

    override func keyDown(with event: NSEvent) {
        if event.keyCode == 48, event.modifierFlags.isDisjoint(with: [.shift, .control, .option, .command]),
           onTab?() == true {
            return
        }
        if event.keyCode == 36 || event.keyCode == 76, selectedRow >= 0 {
            onSelectionChange?(self)
        } else {
            super.keyDown(with: event)
        }
    }
}

// MARK: - One pane (header, banner / sign-in, rows)

/// The one-line source state under a pane's header: the words, and a Retry where the state offers one.
struct FredPaneStatus: Equatable {
    var text: String
    var showsRetry: Bool
    var retryEnabled: Bool
}

private final class FredPane: NSView {

    let table = FredTable()
    var onCopy: ((String) -> Void)?
    /// Pressing the status line's Retry.
    var onStatusRetry: (() -> Void)?

    private let statusBar = NSView()
    private let statusLabel = NSTextField(labelWithString: "")
    private let statusRetry = NSButton(title: "Retry", target: nil, action: nil)

    private let sourceName: String
    private let showsCountdown: Bool
    private let headerLabel = NSTextField(labelWithString: "")
    private let trailingLabel = NSTextField(labelWithString: "")
    private let headerBar = NSView()
    private var headerAccessory: NSView?
    private let banner = SourceStateBanner()
    private let signIn = FredSignInView()
    private let emptyLabel = NSTextField(labelWithString: "")
    let scroll = NSScrollView()

    private static let headerHeight: CGFloat = 26
    private static let signInHeight: CGFloat = 104
    private static let emptyHeight: CGFloat = 36

    init(idPrefix: String, title: String, sourceName: String, emptyText: String, showsCountdown: Bool) {
        self.sourceName = sourceName
        self.showsCountdown = showsCountdown
        super.init(frame: .zero)
        setAccessibilityIdentifier("\(idPrefix).pane")
        wantsLayer = true
        layer?.backgroundColor = nil   // the pane's wash (PaneWashView) is the background

        headerBar.wantsLayer = true
        headerBar.layer?.backgroundColor = nil   // a full-width header of the pane: the wash shows

        headerLabel.font = .systemFont(ofSize: 11, weight: .semibold)
        headerLabel.textColor = Theme.fg
        headerLabel.lineBreakMode = .byTruncatingTail
        headerLabel.setAccessibilityIdentifier("\(idPrefix).header")

        trailingLabel.font = .systemFont(ofSize: 11)
        trailingLabel.textColor = Theme.fgMuted
        trailingLabel.alignment = .right
        trailingLabel.lineBreakMode = .byTruncatingTail
        trailingLabel.setAccessibilityIdentifier("\(idPrefix).countdown")

        headerBar.addSubview(headerLabel)
        headerBar.addSubview(trailingLabel)

        banner.setAccessibilityIdentifier("\(idPrefix).banner")
        banner.allowsRetry = false   // until `setRetry`: never a button that does nothing

        signIn.setIdentifierPrefix("\(idPrefix).signin")
        signIn.onCopy = { [weak self] code in self?.onCopy?(code) }
        signIn.isHidden = true

        emptyLabel.stringValue = emptyText
        emptyLabel.font = .systemFont(ofSize: 11)
        emptyLabel.textColor = Theme.fgMuted
        emptyLabel.setAccessibilityIdentifier("\(idPrefix).empty")
        emptyLabel.isHidden = true

        let column = NSTableColumn(identifier: NSUserInterfaceItemIdentifier("fred.col"))
        column.resizingMask = .autoresizingMask
        table.addTableColumn(column)
        table.headerView = nil
        table.rowHeight = 44
        table.intercellSpacing = .zero
        table.selectionHighlightStyle = .regular
        table.allowsEmptySelection = true
        table.allowsMultipleSelection = false
        table.backgroundColor = .clear
        table.columnAutoresizingStyle = .uniformColumnAutoresizingStyle
        table.setAccessibilityIdentifier("\(idPrefix).table")
        table.setAccessibilityLabel("\(title) list")

        scroll.documentView = table
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        scroll.drawsBackground = false

        statusLabel.font = .systemFont(ofSize: 11)
        statusLabel.textColor = Theme.fgMuted
        statusLabel.lineBreakMode = .byTruncatingTail
        statusLabel.setAccessibilityIdentifier("\(idPrefix).status")
        statusRetry.bezelStyle = .rounded
        statusRetry.controlSize = .small
        statusRetry.target = self
        statusRetry.action = #selector(statusRetryPressed)
        statusRetry.setAccessibilityIdentifier("\(idPrefix).status.retry")
        statusRetry.setAccessibilityLabel("Retry \(sourceName)")
        statusBar.addSubview(statusLabel)
        statusBar.addSubview(statusRetry)
        statusBar.isHidden = true

        for v in [headerBar, statusBar, banner, signIn, emptyLabel, scroll] { addSubview(v) }
    }

    @objc private func statusRetryPressed() {
        guard statusRetry.isEnabled, !statusRetry.isHidden else { return }
        onStatusRetry?()
    }

    /// A control at the trailing edge of the header; the header's text truncates before it.
    func setHeaderAccessory(_ view: NSView) {
        headerAccessory = view
        headerBar.addSubview(view)
        needsLayout = true
    }

    func setEmptyText(_ text: String) { emptyLabel.stringValue = text }

    required init?(coder: NSCoder) { fatalError("FredPane is built in code") }

    /// Offer Retry on a stale or failed banner; pressing it calls `handler`.
    func setRetry(_ handler: @escaping () -> Void) {
        banner.allowsRetry = true
        banner.onRetry = handler
    }

    override var isFlipped: Bool { true }

    override func layout() {
        super.layout()
        let w = bounds.width
        var y: CGFloat = 0
        func place(_ view: NSView, height: CGFloat) {
            view.frame = NSRect(x: 0, y: y, width: w, height: view.isHidden ? 0 : height)
            y += view.isHidden ? 0 : height
        }
        place(headerBar, height: Self.headerHeight)
        headerBar.layoutSubtreeIfNeeded()
        let trailingWidth: CGFloat = trailingLabel.isHidden ? 0 : min(w * 0.6, max(0, w - 120))
        let accessoryWidth: CGFloat = headerAccessory?.isHidden == false ? 28 : 0
        let trailingEdge = w - 10 - (accessoryWidth > 0 ? accessoryWidth + 6 : 0)
        headerAccessory?.frame = NSRect(x: w - 10 - accessoryWidth, y: 2, width: accessoryWidth, height: 22)
        headerLabel.frame = NSRect(x: 10, y: 4, width: max(0, trailingEdge - 10 - trailingWidth - 8), height: 18)
        trailingLabel.frame = NSRect(x: trailingEdge - trailingWidth, y: 4, width: trailingWidth, height: 18)
        place(statusBar, height: FredSurfaceView.bannerHeight)
        let retryWidth: CGFloat = statusRetry.isHidden ? 0 : 60
        statusRetry.frame = NSRect(x: max(10, w - retryWidth - 10), y: 2, width: retryWidth, height: 22)
        statusLabel.frame = NSRect(x: 10, y: 5, width: max(0, w - 20 - retryWidth - (retryWidth > 0 ? 6 : 0)), height: 16)
        place(banner, height: FredSurfaceView.bannerHeight)
        place(signIn, height: signIn.height(forWidth: w, base: Self.signInHeight))
        // The empty message sits where the rows would.
        emptyLabel.frame = NSRect(x: 10, y: y + 10, width: max(0, w - 20), height: 16)
        if !emptyLabel.isHidden { y += Self.emptyHeight }
        scroll.frame = NSRect(x: 0, y: y, width: w, height: scroll.isHidden ? 0 : max(0, bounds.height - y))
    }

    // swiftlint:disable:next function_parameter_count
    func render(header: String, trailing: String?, state: SourceState?, updatedAt: Date?, reason: String?, retryAt: Date?,
                prompt: DeviceFlowPrompt?, hasRows: Bool, showsEmptyMessage: Bool, usesBanner: Bool = true,
                status: FredPaneStatus? = nil, now: Date, zone: TimeZone,
                updateRows: ((NSTableView) -> Void)? = nil) {
        headerLabel.stringValue = header
        trailingLabel.stringValue = trailing ?? ""
        trailingLabel.isHidden = !showsCountdown
        trailingLabel.setAccessibilityLabel(trailing)

        statusBar.isHidden = status == nil
        statusLabel.stringValue = status?.text ?? ""
        statusRetry.isHidden = !(status?.showsRetry ?? false)
        statusRetry.isEnabled = status?.retryEnabled ?? false

        // An unknown kind gets the generic banner: no raw daemon URL is shown as a link.
        if let prompt, prompt.isBrowserSignIn || prompt.isDeviceCodeSignIn {
            banner.clear()
            signIn.show(prompt: prompt, now: now, zone: zone)
            signIn.isHidden = false
        } else if status != nil || !usesBanner {
            // The daemon's own words (the status line) replace the generic banner.
            signIn.isHidden = true
            banner.clear()
        } else {
            signIn.isHidden = true
            banner.show(state: state, updatedAt: updatedAt, reason: reason, retryAt: retryAt,
                        sourceName: sourceName, now: now)
        }

        emptyLabel.isHidden = !showsEmptyMessage
        scroll.isHidden = !hasRows
        if let updateRows { updateRows(table) } else { table.reloadData() }
        needsLayout = true
    }
}

// MARK: - Sign-in group

/// The sign-in prompt. Device code (Microsoft): verification URL (a link), the
/// one-time code, a Copy code button and the code's expiry. Browser (Microsoft
/// or Google loopback): an "Open ... sign-in" button and the link's expiry; the
/// long auth URL is never shown and there is no code. Either way, why the last
/// sign-in failed when the daemon says.
final class FredSignInView: NSView {

    typealias GesturePermit = (NSView) -> HumanGestureVerdict

    var onCopy: ((String) -> Void)?

    private let intro = NSTextField(labelWithString: "Sign in to Microsoft 365")
    private let urlButton = NSButton(title: "", target: nil, action: nil)
    private let codeLabel = NSTextField(labelWithString: "")
    private let copyButton = NSButton(title: "Copy code", target: nil, action: nil)
    private let expiryLabel = NSTextField(labelWithString: "")
    private let hintLabel = NSTextField(labelWithString: "Finish signing in with the browser on this Mac.")
    private let noticeLabel = NSTextField(wrappingLabelWithString: "")
    private let codeRow: NSStackView
    private var url: URL?
    private var code = ""
    private var isBrowser = false
    private var isMicrosoft = false
    private var usesFixedColors = false
    private let permit: GesturePermit
    private let opener: (URL) -> Void

    /// `permit` and `opener` are seams for tests; the app uses the human-gesture check and `NSWorkspace`.
    init(permit: GesturePermit? = nil, opener: ((URL) -> Void)? = nil) {
        self.permit = permit ?? { HumanGesture.permit(NSApp.currentEvent, control: $0) }
        self.opener = opener ?? { ActivationAudit.note("open-external-url"); NSWorkspace.shared.open($0) }
        codeRow = NSStackView(views: [codeLabel, copyButton])
        super.init(frame: .zero)
        wantsLayer = true
        layer?.backgroundColor = NSColor(white: 0.12, alpha: 1).cgColor

        intro.font = .systemFont(ofSize: 11)
        intro.textColor = Theme.fg
        intro.lineBreakMode = .byTruncatingTail
        intro.maximumNumberOfLines = 1
        intro.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        urlButton.isBordered = false
        urlButton.alignment = .left
        urlButton.target = self
        urlButton.action = #selector(openURL)
        urlButton.setAccessibilityLabel("Open the Microsoft sign-in page")

        codeLabel.font = .monospacedSystemFont(ofSize: 16, weight: .semibold)
        codeLabel.textColor = Theme.fg
        codeLabel.isSelectable = true
        codeLabel.setAccessibilityLabel("One-time code")

        copyButton.bezelStyle = .rounded
        copyButton.controlSize = .small
        copyButton.target = self
        copyButton.action = #selector(copyPressed)
        copyButton.setAccessibilityLabel("Copy code")

        expiryLabel.font = .systemFont(ofSize: 10)
        expiryLabel.textColor = Theme.fgMuted
        expiryLabel.lineBreakMode = .byTruncatingTail
        expiryLabel.maximumNumberOfLines = 1
        expiryLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        hintLabel.font = .systemFont(ofSize: 10)
        hintLabel.textColor = Theme.fgMuted
        hintLabel.lineBreakMode = .byTruncatingTail
        hintLabel.maximumNumberOfLines = 1
        hintLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        hintLabel.isHidden = true

        noticeLabel.font = .systemFont(ofSize: 11)
        noticeLabel.textColor = Theme.fg
        noticeLabel.isSelectable = false
        noticeLabel.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        noticeLabel.isHidden = true

        codeRow.orientation = .horizontal
        codeRow.spacing = 10
        codeRow.alignment = .centerY

        let stack = NSStackView(views: [intro, noticeLabel, urlButton, codeRow, expiryLabel, hintLabel])
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 4
        stack.edgeInsets = NSEdgeInsets(top: 8, left: 10, bottom: 8, right: 10)
        stack.translatesAutoresizingMaskIntoConstraints = false
        addSubview(stack)
        NSLayoutConstraint.activate([
            stack.topAnchor.constraint(equalTo: topAnchor),
            stack.leadingAnchor.constraint(equalTo: leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: trailingAnchor),
            stack.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])
    }

    required init?(coder: NSCoder) { fatalError("FredSignInView is built in code") }

    func setIdentifierPrefix(_ prefix: String) {
        setAccessibilityIdentifier(prefix)
        intro.setAccessibilityIdentifier("\(prefix).intro")
        urlButton.setAccessibilityIdentifier("\(prefix).url")
        codeLabel.setAccessibilityIdentifier("\(prefix).code")
        copyButton.setAccessibilityIdentifier("\(prefix).copy")
        expiryLabel.setAccessibilityIdentifier("\(prefix).expiry")
        hintLabel.setAccessibilityIdentifier("\(prefix).hint")
        noticeLabel.setAccessibilityIdentifier("\(prefix).notice")
    }

    /// The height to give this view at `width`: `base`, plus the wrapped notice when there is one.
    func height(forWidth width: CGFloat, base: CGFloat) -> CGFloat {
        guard !noticeLabel.isHidden else { return base }
        let textWidth = max(0, width - 20)   // the stack's side insets
        noticeLabel.preferredMaxLayoutWidth = textWidth
        let bounds = NSRect(x: 0, y: 0, width: textWidth, height: .greatestFiniteMagnitude)
        let textHeight = noticeLabel.cell?.cellSize(forBounds: bounds).height ?? 0
        return base + textHeight.rounded(.up) + 4
    }

    /// For a sheet: no system bezel (it dims in a window that isn't key) and no link styling (it takes the
    /// system's link colour). Call before `show`.
    func useFixedColors(buttonFill: NSColor, buttonInk: NSColor) {
        usesFixedColors = true
        copyButton.isBordered = false
        copyButton.wantsLayer = true
        copyButton.layer?.backgroundColor = buttonFill.cgColor
        copyButton.layer?.cornerRadius = 5
        copyButton.attributedTitle = NSAttributedString(string: "  Copy code  ", attributes: [
            .font: NSFont.systemFont(ofSize: 11, weight: .semibold),
            .foregroundColor: buttonInk,
        ])
    }

    /// Every field is set on each call, so switching between the two kinds leaves nothing behind.
    func show(prompt: DeviceFlowPrompt, now: Date, zone: TimeZone) {
        isBrowser = prompt.isBrowserSignIn
        isMicrosoft = prompt.provider == "microsoft"
        noticeLabel.stringValue = prompt.notice ?? ""
        noticeLabel.isHidden = (prompt.notice ?? "").isEmpty
        hintLabel.isHidden = !(isBrowser && isMicrosoft)
        url = URL(string: prompt.verificationUri)
        code = isBrowser ? "" : prompt.userCode
        var attributes: [NSAttributedString.Key: Any] = [
            .font: NSFont.systemFont(ofSize: 12),
            .foregroundColor: Theme.cornflower,
            .underlineStyle: NSUnderlineStyle.single.rawValue,
        ]
        if let url, !isBrowser, !usesFixedColors { attributes[.link] = url }
        let when = FredPresentation.clockText(prompt.expiresAt, in: zone)
        let live = prompt.expiresAt > now
        if isBrowser {
            let service = isMicrosoft ? "Microsoft 365" : "Google"
            let provider = isMicrosoft ? "Microsoft" : "Google"
            intro.stringValue = "Sign in to \(service)" + (prompt.account.map { " (\($0))" } ?? "")
            urlButton.attributedTitle = NSAttributedString(string: "Open \(provider) sign-in", attributes: attributes)
            urlButton.setAccessibilityLabel("Open the \(provider) sign-in page")
            codeLabel.stringValue = ""
            expiryLabel.stringValue = live
                ? "Link expires at \(when)"
                : "Link expired at \(when); a new one will appear shortly"
        } else {
            intro.stringValue = "Sign in to Microsoft 365"
            urlButton.attributedTitle = NSAttributedString(string: prompt.verificationUri, attributes: attributes)
            urlButton.setAccessibilityLabel("Open the Microsoft sign-in page")
            codeLabel.stringValue = prompt.userCode
            expiryLabel.stringValue = live ? "Expires at \(when)" : "Code expired at \(when)"
        }
        codeRow.isHidden = isBrowser
    }

    @objc func openURL() {
        guard let url else { return }
        // The browser sign-in URL comes from the daemon: only the named provider's own sign-in page may
        // open, and only for a person (an app-control or AXPress press is refused).
        if isBrowser {
            guard isMicrosoft ? FredWebLink.isMicrosoftSignIn(url) : FredWebLink.isGoogleSignIn(url) else { return }
            guard case .human = permit(urlButton) else { return }
        }
        opener(url)
    }

    @objc private func copyPressed() {
        onCopy?(code)
    }
}

// MARK: - Archive consent sheet

/// The sheet that asks for permission to archive. What it shows comes from `FredArchiveConsentModel`, its words
/// from `FredArchiveWording`. The colours are fixed, so it reads the same in a window that isn't key.
final class FredArchiveConsentController: NSObject {

    let window: NSWindow
    let grantButton = PersonPressButton(title: "", target: nil, action: nil)
    let notNowButton = NSButton(title: "", target: nil, action: nil)
    let cancelButton = NSButton(title: "", target: nil, action: nil)
    let closeButton = NSButton(title: "", target: nil, action: nil)

    var onCopy: ((String) -> Void)?
    /// Close was pressed, or permission was granted: the presenter ends the sheet.
    var onClose: (() -> Void)?

    private static let width: CGFloat = 480
    private static let inset: CGFloat = 20
    private static let spacing: CGFloat = 12
    private static let buttonHeight: CGFloat = 26
    private static let signInHeight: CGFloat = 104
    private static let ink = NSColor(srgbRed: 0.96, green: 0.95, blue: 0.93, alpha: 1)
    private static let muted = NSColor(srgbRed: 0.72, green: 0.72, blue: 0.74, alpha: 1)
    private static let fill = NSColor(srgbRed: 0.12, green: 0.12, blue: 0.13, alpha: 1)
    private static let primaryFill = NSColor(srgbRed: 0.14, green: 0.32, blue: 0.62, alpha: 1)
    private static let secondaryFill = NSColor(srgbRed: 0.26, green: 0.26, blue: 0.29, alpha: 1)

    private let content = FredArchiveConsentContentView(frame: .zero)
    private let textLabel = NSTextField(wrappingLabelWithString: FredArchiveWording.whatChanges)
    private let revokeLabel = NSTextField(wrappingLabelWithString: FredArchiveWording.revokeHelp)
    private let messageLabel = NSTextField(wrappingLabelWithString: "")
    private let disconnectedLabel = NSTextField(
        wrappingLabelWithString: NostromoKit.FredArchiveAvailability.disconnected.tooltip ?? "")
    private let spinner = NSProgressIndicator()
    private let signIn = FredSignInView()

    private var model: FredArchiveConsentModel
    private var isConnected = true
    private var prompt: DeviceFlowPrompt?
    /// The daemon ended the wait with a failure; "Not now" and Cancel are not one.
    private var signInFailed = false
    private var failureMessage: String?
    private var now = Date()
    private let actions: FredArchiveConsentActions
    private let gate: PersonGate
    private let timeZone: TimeZone

    init(capability: FredArchiveCapability, actions: FredArchiveConsentActions, gate: PersonGate,
         timeZone: TimeZone) {
        model = FredArchiveConsentModel(capability: capability)
        self.actions = actions
        self.gate = gate
        self.timeZone = timeZone
        window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: Self.width, height: 300),
                          styleMask: [.titled], backing: .buffered, defer: true)
        super.init()
        window.isReleasedWhenClosed = false
        window.isRestorable = false
        buildContent()
    }

    func update(capability: FredArchiveCapability, isConnected: Bool, prompt: DeviceFlowPrompt?, message: String?,
                now: Date) {
        self.isConnected = isConnected
        self.prompt = prompt
        self.now = now
        failureMessage = message
        let wasWaiting = model.phase == .waiting
        model.update(capability: capability)
        if wasWaiting, model.phase == .staysOff { signInFailed = true }
        if model.phase == .granted {
            onClose?()
        } else {
            refresh()
        }
    }

    // MARK: Actions

    @objc private func grantPressed() {
        // Only a person grants: app-control, synthetic and programmatic presses do nothing.
        guard gate.permit(button: grantButton) != nil, model.canGrant(isConnected: isConnected) else { return }
        model.grantPressed(isConnected: isConnected)
        refresh()
        actions.grant()
    }

    @objc private func notNowPressed() {
        model.notNowPressed()
        refresh()
    }

    @objc private func cancelPressed() {
        guard model.phase == .waiting else { return }
        model.cancelPressed()
        actions.turnOff()
        refresh()
    }

    @objc private func closePressed() { onClose?() }

    // MARK: View

    private func buildContent() {
        content.wantsLayer = true
        content.layer?.backgroundColor = Self.fill.cgColor

        let labels: [(NSTextField, String, CGFloat, NSColor)] = [
            (textLabel, "text", 12, Self.ink),
            (revokeLabel, "revoke-help", 11, Self.muted),
            (messageLabel, "message", 12, Self.ink),
            (disconnectedLabel, "disconnected", 12, Self.ink),
        ]
        for (label, id, size, color) in labels {
            label.font = .systemFont(ofSize: size)
            label.textColor = color
            label.isSelectable = false
            label.setAccessibilityIdentifier("fred.archive.sheet.\(id)")
            content.addSubview(label)
        }

        spinner.style = .spinning
        spinner.controlSize = .small
        spinner.isIndeterminate = true
        spinner.appearance = NSAppearance(named: .darkAqua)
        spinner.setAccessibilityIdentifier("fred.archive.sheet.spinner")
        content.addSubview(spinner)

        signIn.useFixedColors(buttonFill: Self.secondaryFill, buttonInk: Self.ink)
        signIn.setIdentifierPrefix("fred.archive.sheet.signin")
        signIn.onCopy = { [weak self] code in self?.onCopy?(code) }
        content.addSubview(signIn)

        let buttons: [(NSButton, String, String, NSColor, Selector)] = [
            (grantButton, FredArchiveWording.grantPermission, "grant", Self.primaryFill, #selector(grantPressed)),
            (notNowButton, FredArchiveWording.notNow, "not-now", Self.secondaryFill, #selector(notNowPressed)),
            (cancelButton, FredArchiveWording.cancel, "cancel", Self.secondaryFill, #selector(cancelPressed)),
            (closeButton, FredArchiveWording.close, "close", Self.secondaryFill, #selector(closePressed)),
        ]
        for (button, title, id, fill, action) in buttons {
            button.isBordered = false   // a system bezel follows the accent and dims in a window that isn't key
            button.wantsLayer = true
            button.layer?.backgroundColor = fill.cgColor
            button.layer?.cornerRadius = 5
            button.attributedTitle = NSAttributedString(string: title, attributes: [
                .font: NSFont.systemFont(ofSize: 12, weight: .semibold),
                .foregroundColor: Self.ink,
            ])
            button.target = self
            button.action = action
            button.setAccessibilityIdentifier("fred.archive.sheet.\(id)")
            content.addSubview(button)
        }
        window.contentView = content
    }

    private func refresh() {
        let phase = model.phase
        let asking = phase == .asking
        let waiting = phase == .waiting
        let words: String?
        switch phase {
        case .staysOff:
            words = [signInFailed ? failureMessage : nil, FredArchiveWording.staysOff]
                .compactMap { $0 }.joined(separator: "\n\n")
        case .needsAdmin: words = FredArchiveWording.needsAdmin
        case .asking, .waiting, .granted: words = nil
        }

        textLabel.isHidden = !asking
        revokeLabel.isHidden = !asking
        messageLabel.stringValue = words ?? ""
        messageLabel.isHidden = words == nil
        disconnectedLabel.isHidden = isConnected

        if waiting, let prompt {
            signIn.show(prompt: prompt, now: now, zone: timeZone)
            signIn.isHidden = false
        } else {
            signIn.isHidden = true
        }
        spinner.isHidden = !(waiting && prompt == nil)
        if spinner.isHidden { spinner.stopAnimation(nil) } else { spinner.startAnimation(nil) }

        grantButton.isHidden = !asking
        grantButton.isEnabled = model.canGrant(isConnected: isConnected)
        notNowButton.isHidden = !asking
        cancelButton.isHidden = !waiting
        closeButton.isHidden = words == nil
        // Esc presses whichever way out is showing.
        for button in [notNowButton, cancelButton, closeButton] {
            button.keyEquivalent = button.isHidden ? "" : "\u{1b}"
        }
        arrange()
    }

    /// Stack what is showing, top down, and size the sheet to it.
    private func arrange() {
        let width = Self.width - 2 * Self.inset
        var y = Self.inset
        func place(_ view: NSView, height: CGFloat) {
            guard !view.isHidden else { return }
            view.frame = NSRect(x: Self.inset, y: y, width: width, height: height)
            y += height + Self.spacing
        }
        func textHeight(_ label: NSTextField) -> CGFloat {
            let size = NSSize(width: width, height: .greatestFiniteMagnitude)
            return (label.cell?.cellSize(forBounds: NSRect(origin: .zero, size: size)).height ?? 0).rounded(.up)
        }
        for label in [textLabel, revokeLabel, messageLabel] { place(label, height: textHeight(label)) }
        if !spinner.isHidden {
            spinner.frame = NSRect(x: Self.inset, y: y, width: 16, height: 16)
            y += 16 + Self.spacing
        }
        place(signIn, height: signIn.height(forWidth: width, base: Self.signInHeight))
        place(disconnectedLabel, height: textHeight(disconnectedLabel))

        var right = Self.width - Self.inset
        let buttons: [NSButton] = [grantButton, notNowButton, cancelButton, closeButton]
        for button in buttons where !button.isHidden {
            let buttonWidth = button.attributedTitle.size().width.rounded(.up) + 24
            button.frame = NSRect(x: right - buttonWidth, y: y, width: buttonWidth, height: Self.buttonHeight)
            right -= buttonWidth + 8
        }
        window.setContentSize(NSSize(width: Self.width, height: y + Self.buttonHeight + Self.inset))
    }
}

/// The sheet's fill. A `TerminalPixelSource`: the one-time code must not leave the app as pixels.
private final class FredArchiveConsentContentView: NSView, TerminalPixelSource {
    var pixelAreaLabel: String { "Fred hidden from app-control" }
    override var isFlipped: Bool { true }
}

// MARK: - Archive notice

/// Why an archive or undo failed: wrapping text and room for one action button, on an opaque dark fill.
/// The colours are fixed, so they read the same in a window that isn't key.
final class FredArchiveNoticeView: NSView {

    private static let fill = NSColor(srgbRed: 0.16, green: 0.11, blue: 0.09, alpha: 1)
    private static let ink = NSColor(srgbRed: 0.96, green: 0.95, blue: 0.93, alpha: 1)
    private static let inset = NSSize(width: 10, height: 6)
    private static let buttonHeight: CGFloat = 20

    private let label = NSTextField(wrappingLabelWithString: "")
    private let button = FredNoticeButton(title: "", target: nil, action: nil)
    var onAction: (() -> Void)?

    init() {
        super.init(frame: .zero)
        wantsLayer = true
        layer?.backgroundColor = Self.fill.cgColor
        setAccessibilityIdentifier("fred.archive.notice")

        label.font = .systemFont(ofSize: 11)
        label.textColor = Self.ink
        label.isSelectable = false
        label.setAccessibilityIdentifier("fred.archive.notice.text")
        addSubview(label)

        button.isBordered = false   // a system bezel dims in a window that isn't key
        button.isHidden = true
        button.target = self
        button.action = #selector(pressed)
        button.setAccessibilityIdentifier("fred.archive.notice.action")
        addSubview(button)
    }

    required init?(coder: NSCoder) { fatalError("FredArchiveNoticeView is built in code") }

    @objc private func pressed() { onAction?() }

    /// `actionTitle` nil: no button.
    func show(text: String, actionTitle: String? = nil) {
        label.stringValue = text
        button.isHidden = actionTitle == nil
        button.attributedTitle = NSAttributedString(string: actionTitle ?? "", attributes: [
            .font: NSFont.systemFont(ofSize: 11, weight: .semibold),
            .foregroundColor: Self.ink,
            .underlineStyle: NSUnderlineStyle.single.rawValue,
        ])
        button.setAccessibilityLabel(actionTitle)
        needsLayout = true
    }

    /// The height the notice needs when `width` wide.
    func height(forWidth width: CGFloat) -> CGFloat {
        labelHeight(forWidth: width) + (button.isHidden ? 0 : Self.buttonHeight) + 2 * Self.inset.height
    }

    private func labelHeight(forWidth width: CGFloat) -> CGFloat {
        let size = NSSize(width: max(1, width - 2 * Self.inset.width), height: .greatestFiniteMagnitude)
        return (label.cell?.cellSize(forBounds: NSRect(origin: .zero, size: size)).height ?? 0).rounded(.up)
    }

    override var isFlipped: Bool { true }

    override func layout() {
        super.layout()
        let height = labelHeight(forWidth: bounds.width)
        label.frame = NSRect(x: Self.inset.width, y: Self.inset.height,
                             width: max(0, bounds.width - 2 * Self.inset.width), height: height)
        button.sizeToFit()
        button.frame = NSRect(x: Self.inset.width, y: label.frame.maxY,
                              width: button.frame.width, height: Self.buttonHeight)
    }
}

/// In the key view loop even when Full Keyboard Access is off. It never asks for focus itself.
private final class FredNoticeButton: NSButton {
    override var canBecomeKeyView: Bool { !isHiddenOrHasHiddenAncestor && isEnabled }
    override var acceptsFirstResponder: Bool { isEnabled }
}

/// Clips the notice to the area it is drawn in, and lets clicks outside the notice through.
private final class FredArchiveNoticeHost: NSView {
    /// The list under the notice, which still scrolls when the pointer is over the notice.
    weak var scrollTarget: NSScrollView?

    init() {
        super.init(frame: .zero)
        wantsLayer = true
        layer?.masksToBounds = true
        clipsToBounds = true
    }

    required init?(coder: NSCoder) { fatalError("FredArchiveNoticeHost is built in code") }

    override var isFlipped: Bool { true }

    override func hitTest(_ point: NSPoint) -> NSView? {
        let hit = super.hitTest(point)
        return hit === self ? nil : hit
    }

    override func scrollWheel(with event: NSEvent) {
        if let scrollTarget {
            scrollTarget.scrollWheel(with: event)
        } else {
            super.scrollWheel(with: event)
        }
    }
}

// MARK: - Undo toast

/// "Archived "<subject>" · Undo": one line on an opaque dark fill. The label truncates, never the button.
/// The colours are fixed, so they read the same in a window that isn't key.
final class FredUndoToastView: NSView {

    static let height: CGFloat = 30

    private static let fill = NSColor(srgbRed: 0.11, green: 0.12, blue: 0.15, alpha: 1)
    private static let undoInk = NSColor(srgbRed: 0.66, green: 0.78, blue: 1, alpha: 1)
    private static let inset: CGFloat = 10
    private static let spacing: CGFloat = 6

    var onUndo: (() -> Void)?

    private let label = NSTextField(labelWithString: "")
    let button = FredUndoButton(title: "", target: nil, action: nil)

    init() {
        super.init(frame: .zero)
        wantsLayer = true
        layer?.backgroundColor = Self.fill.cgColor
        setAccessibilityIdentifier("fred.undo.toast")

        label.font = .systemFont(ofSize: 12)
        label.textColor = Theme.fg
        label.lineBreakMode = .byTruncatingMiddle   // cuts into the subject, keeping its closing quote
        label.maximumNumberOfLines = 1
        label.setAccessibilityIdentifier("fred.undo.toast.text")
        addSubview(label)

        button.isBordered = false   // a system bezel dims in a window that isn't key
        button.focusRingType = .exterior
        button.target = self
        button.action = #selector(undoPressed)
        button.setAccessibilityIdentifier("fred.undo.toast.button")
        addSubview(button)
    }

    required init?(coder: NSCoder) { fatalError("FredUndoToastView is built in code") }

    func show(_ toast: FredArchiveToast) {
        label.stringValue = "\(toast.text) ·"
        button.attributedTitle = NSAttributedString(string: toast.buttonTitle, attributes: [
            .font: NSFont.systemFont(ofSize: 12, weight: .semibold),
            .foregroundColor: Self.undoInk,
        ])
        needsLayout = true
    }

    override var isFlipped: Bool { true }

    /// A narrower pane re-truncates the label.
    override func setFrameSize(_ newSize: NSSize) {
        super.setFrameSize(newSize)
        needsLayout = true
    }

    override func layout() {
        super.layout()
        button.sizeToFit()
        let buttonWidth = button.frame.width
        let available = max(0, bounds.width - 2 * Self.inset - Self.spacing - buttonWidth)
        let labelSize = label.intrinsicContentSize
        let labelWidth = min(labelSize.width.rounded(.up), available)
        label.frame = NSRect(x: Self.inset, y: ((bounds.height - labelSize.height) / 2).rounded(.down),
                             width: labelWidth, height: labelSize.height)
        button.frame = NSRect(x: label.frame.maxX + Self.spacing,
                              y: ((bounds.height - button.frame.height) / 2).rounded(.down),
                              width: buttonWidth, height: button.frame.height)
    }

    @objc private func undoPressed() { onUndo?() }
}

/// The toast's Undo. Takes the keyboard whenever it is shown, with or without the system's full keyboard
/// access: Space or Return presses it, Tab moves on, Shift-Tab goes back.
final class FredUndoButton: NSButton {
    /// Space, Return or keypad Enter, with the key press for the gesture check (a key-up would be refused).
    var onPress: ((NSEvent) -> Void)?
    var onBackTab: (() -> Void)?

    override var acceptsFirstResponder: Bool { !isHiddenOrHasHiddenAncestor }
    override var canBecomeKeyView: Bool { !isHiddenOrHasHiddenAncestor }

    override var focusRingMaskBounds: NSRect { bounds }
    override func drawFocusRingMask() { bounds.fill() }

    override func keyDown(with event: NSEvent) {
        guard event.modifierFlags.isDisjoint(with: [.control, .option, .command]) else {
            return super.keyDown(with: event)
        }
        switch event.keyCode {
        case 36, 49, 76:   // Return, Space, keypad Enter
            if !event.isARepeat { onPress?(event) }
        case 48:   // Tab
            if event.modifierFlags.contains(.shift) {
                onBackTab?()
            } else {
                window?.selectKeyView(following: self)
            }
        default:
            super.keyDown(with: event)
        }
    }
}

// MARK: - Inbox rows

/// The Inbox swipe action's fills. Fixed sRGB, at least 4.5:1 against the white title AppKit draws.
enum FredSwipeFill {
    static let archive = NSColor(srgbRed: 0.11, green: 0.45, blue: 0.25, alpha: 1)
    static let needsConsent = NSColor(srgbRed: 0.40, green: 0.40, blue: 0.40, alpha: 1)
}

private final class FredInboxRows: NSObject, NSTableViewDataSource, NSTableViewDelegate {
    static let rowHeight: CGFloat = 44

    private(set) var items: [MailboxItem] = []
    private var now = Date()
    private var movingBack: Set<String> = []
    /// The one row made taller to leave room for the archive notice under it.
    var notice: (messageId: String, height: CGFloat)?
    /// Whether a row offers the VoiceOver Archive action, and what that action does.
    var offersArchive: (MailboxItem) -> Bool = { _ in false }
    var onArchive: (String, NSView) -> Void = { _, _ in }

    var availability: ((MailboxItem) -> FredArchiveAvailability)?
    var onSwipeArchive: ((String, NSTableView) -> Void)?

    func tableView(_ tableView: NSTableView, rowActionsForRow row: Int,
                   edge: NSTableView.RowActionEdge) -> [NSTableViewRowAction] {
        guard edge == .trailing, items.indices.contains(row) else { return [] }
        let item = items[row]
        let fill: NSColor
        switch availability?(item) ?? .notOffered {
        case .available: fill = FredSwipeFill.archive
        case .needsConsent: fill = FredSwipeFill.needsConsent
        case .disconnected, .notOffered: return []
        }
        let messageId = item.id   // not the row: the list can change under a revealed action
        let action = NSTableViewRowAction(style: .regular, title: "Archive") { [weak self, weak tableView] _, _ in
            guard let tableView else { return }
            self?.onSwipeArchive?(messageId, tableView)
        }
        action.backgroundColor = fill
        return [action]
    }

    func tableView(_ tableView: NSTableView, heightOfRow row: Int) -> CGFloat {
        guard let notice, items.indices.contains(row), items[row].id == notice.messageId else { return Self.rowHeight }
        return Self.rowHeight + notice.height
    }

    func set(_ items: [MailboxItem], now: Date, movingBack: Set<String>) {
        self.items = items
        self.movingBack = movingBack
        self.now = now
    }

    func numberOfRows(in tableView: NSTableView) -> Int { items.count }

    private static let removalDuration: TimeInterval = 0.2

    /// Bring `table` up to date after `set` without reloading it: slide out the `removed` rows (indexes into the
    /// previous items) and refresh the rest in place, so a removal still animating isn't cut short.
    func apply(_ removed: IndexSet, to table: NSTableView) {
        if !removed.isEmpty {
            NSAnimationContext.runAnimationGroup { context in
                context.duration = Self.removalDuration
                table.removeRows(at: removed, withAnimation: [.slideLeft, .effectFade])
            }
        }
        table.enumerateAvailableRowViews { rowView, row in
            guard self.items.indices.contains(row),
                  let cell = rowView.view(atColumn: 0) as? FredInboxCell else { return }
            self.configure(cell, row: row)
        }
    }

    func tableViewSelectionDidChange(_ notification: Notification) {
        if let table = notification.object as? FredTable { table.onSelectionChange?(table) }
    }

    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        guard items.indices.contains(row) else { return nil }
        let cell = (tableView.makeView(withIdentifier: FredInboxCell.reuseID, owner: nil) as? FredInboxCell)
            ?? FredInboxCell()
        cell.offersArchive = offersArchive
        cell.onArchive = onArchive
        configure(cell, row: row)
        return cell
    }

    private func configure(_ cell: FredInboxCell, row: Int) {
        let item = items[row]
        cell.configure(item, now: now, movingBack: movingBack.contains(item.id))
    }
}

private final class FredInboxCell: NSTableCellView {
    static let reuseID = NSUserInterfaceItemIdentifier("fred.inbox.cell")

    private let dot = NSView()
    private let sender = NSTextField(labelWithString: "")
    private let subject = NSTextField(labelWithString: "")
    private let time = NSTextField(labelWithString: "")
    private let vip = NSTextField(labelWithString: "VIP")
    private let invite = NSTextField(labelWithString: "Invite")
    private let movingBackMarker = NSTextField(labelWithString: FredArchiveWording.movingBack)
    /// The message the cell shows now; cells are reused.
    private var item: MailboxItem?
    var offersArchive: (MailboxItem) -> Bool = { _ in false }
    var onArchive: (String, NSView) -> Void = { _, _ in }

    init() {
        super.init(frame: .zero)
        identifier = Self.reuseID
        dot.wantsLayer = true
        dot.layer?.cornerRadius = 4
        dot.layer?.backgroundColor = NSColor.controlAccentColor.cgColor
        dot.translatesAutoresizingMaskIntoConstraints = false
        dot.widthAnchor.constraint(equalToConstant: 8).isActive = true
        dot.heightAnchor.constraint(equalToConstant: 8).isActive = true
        dot.setAccessibilityIdentifier("fred.row.unread")

        sender.lineBreakMode = .byTruncatingTail
        sender.textColor = Theme.fg
        sender.setAccessibilityIdentifier("fred.row.sender")
        sender.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        for (tag, id) in [(vip, "fred.row.vip"), (invite, "fred.row.invite")] {
            tag.font = .systemFont(ofSize: 9, weight: .bold)
            tag.textColor = Theme.amber
            tag.setAccessibilityIdentifier(id)
            tag.setContentHuggingPriority(.required, for: .horizontal)
        }

        movingBackMarker.font = .systemFont(ofSize: 10)
        movingBackMarker.textColor = Theme.fg
        movingBackMarker.setAccessibilityIdentifier("fred.row.movingBack")
        movingBackMarker.setContentHuggingPriority(.required, for: .horizontal)

        let senderRow = NSStackView(views: [sender, vip, invite, movingBackMarker])
        senderRow.orientation = .horizontal
        senderRow.spacing = 6
        senderRow.alignment = .firstBaseline

        subject.font = .systemFont(ofSize: 11)
        subject.textColor = Theme.fgMuted
        subject.lineBreakMode = .byTruncatingTail
        subject.setAccessibilityIdentifier("fred.row.subject")
        subject.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        let text = NSStackView(views: [senderRow, subject])
        text.orientation = .vertical
        text.alignment = .leading
        text.spacing = 1

        time.font = .systemFont(ofSize: 10)
        time.textColor = Theme.fgMuted
        time.setAccessibilityIdentifier("fred.row.time")
        time.setContentHuggingPriority(.required, for: .horizontal)

        let row = NSStackView(views: [dot, text, time])
        row.orientation = .horizontal
        row.spacing = 8
        row.alignment = .centerY
        row.translatesAutoresizingMaskIntoConstraints = false
        addSubview(row)
        NSLayoutConstraint.activate([
            row.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 10),
            row.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -10),
            // Pinned to the top 44 pt: a row with a notice under it is taller.
            row.centerYAnchor.constraint(equalTo: topAnchor, constant: FredInboxRows.rowHeight / 2),
        ])
        setAccessibilityElement(true)
        setAccessibilityRole(.row)
    }

    required init?(coder: NSCoder) { fatalError("FredInboxCell is built in code") }

    override func accessibilityCustomActions() -> [NSAccessibilityCustomAction]? {
        guard let item, offersArchive(item) else { return nil }
        return [NSAccessibilityCustomAction(name: "Archive") { [weak self] in
            guard let self, let current = self.item else { return false }
            onArchive(current.id, self)
            return true
        }]
    }

    func configure(_ item: MailboxItem, now: Date, movingBack: Bool) {
        self.item = item
        dot.isHidden = item.isRead
        sender.stringValue = FredPresentation.senderName(item.from)
        sender.font = item.isRead ? .systemFont(ofSize: 12) : .systemFont(ofSize: 12, weight: .semibold)
        subject.stringValue = item.subject
        time.stringValue = FredPresentation.relativeTime(item.receivedAt, now: now)
        vip.isHidden = !item.vip
        invite.isHidden = !item.isInvite
        movingBackMarker.isHidden = !movingBack
        setAccessibilityLabel(FredPresentation.inboxSpokenLabel(item, now: now, movingBack: movingBack))
    }
}

// MARK: - Today rows

private final class FredTodayRows: NSObject, NSTableViewDataSource, NSTableViewDelegate {
    private(set) var events: [CalendarEvent] = []
    private var now = Date()
    private var zone = TimeZone.current

    func set(_ events: [CalendarEvent], now: Date, zone: TimeZone) {
        self.events = events
        self.now = now
        self.zone = zone
    }

    func numberOfRows(in tableView: NSTableView) -> Int { events.count }

    func tableViewSelectionDidChange(_ notification: Notification) {
        if let table = notification.object as? FredTable { table.onSelectionChange?(table) }
    }

    func tableView(_ tableView: NSTableView, viewFor tableColumn: NSTableColumn?, row: Int) -> NSView? {
        guard events.indices.contains(row) else { return nil }
        let cell = (tableView.makeView(withIdentifier: FredTodayCell.reuseID, owner: nil) as? FredTodayCell)
            ?? FredTodayCell()
        cell.configure(events[row], now: now, zone: zone)
        return cell
    }
}

final class FredTodayCell: NSTableCellView {
    static let reuseID = NSUserInterfaceItemIdentifier("fred.today.cell")

    private let timeRange = NSTextField(labelWithString: "")
    private let title = NSTextField(labelWithString: "")
    private let status = NSTextField(labelWithString: "")
    private let nowTag = NSTextField(labelWithString: "Now")

    init() {
        super.init(frame: .zero)
        identifier = Self.reuseID
        wantsLayer = true

        timeRange.font = .monospacedDigitSystemFont(ofSize: 11, weight: .regular)
        timeRange.textColor = Theme.fgMuted
        timeRange.setAccessibilityIdentifier("fred.row.timerange")
        timeRange.setContentHuggingPriority(.required, for: .horizontal)

        title.lineBreakMode = .byTruncatingTail
        title.textColor = Theme.fg
        title.setAccessibilityIdentifier("fred.row.title")
        title.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)

        status.font = .systemFont(ofSize: 10)
        status.textColor = Theme.fgMuted
        status.setAccessibilityIdentifier("fred.row.status")

        nowTag.font = .systemFont(ofSize: 9, weight: .bold)
        nowTag.textColor = .black
        nowTag.drawsBackground = true
        nowTag.backgroundColor = .systemOrange
        nowTag.alignment = .center
        nowTag.setAccessibilityIdentifier("fred.row.now")
        nowTag.setContentHuggingPriority(.required, for: .horizontal)

        let top = NSStackView(views: [title, nowTag])
        top.orientation = .horizontal
        top.spacing = 6
        top.alignment = .firstBaseline

        let text = NSStackView(views: [top, status])
        text.orientation = .vertical
        text.alignment = .leading
        text.spacing = 1

        let row = NSStackView(views: [timeRange, text])
        row.orientation = .horizontal
        row.spacing = 10
        row.alignment = .centerY
        row.translatesAutoresizingMaskIntoConstraints = false
        addSubview(row)
        NSLayoutConstraint.activate([
            row.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 10),
            row.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -10),
            row.centerYAnchor.constraint(equalTo: centerYAnchor),
            timeRange.widthAnchor.constraint(greaterThanOrEqualToConstant: 110),
        ])
        setAccessibilityElement(true)
        setAccessibilityRole(.row)
    }

    required init?(coder: NSCoder) { fatalError("FredTodayCell is built in code") }

    func configure(_ event: CalendarEvent, now: Date, zone: TimeZone) {
        let isNow = FredPresentation.isNow(event, at: now)
        let cancelled = FredPresentation.isCancelled(event)
        let declined = FredPresentation.isDeclined(event)
        let dimmed = cancelled || declined

        timeRange.stringValue = FredPresentation.timeRange(event, in: zone)
        status.stringValue = FredPresentation.statusWord(event)
        nowTag.isHidden = !isNow
        layer?.backgroundColor = isNow ? NSColor.systemOrange.withAlphaComponent(0.14).cgColor : NSColor.clear.cgColor

        let font = NSFont.systemFont(ofSize: 12, weight: isNow ? .semibold : .regular)
        var attributes: [NSAttributedString.Key: Any] = [
            .font: font,
            .foregroundColor: dimmed ? Theme.fgMuted : Theme.fg,
        ]
        if cancelled { attributes[.strikethroughStyle] = NSUnderlineStyle.single.rawValue }
        title.attributedStringValue = NSAttributedString(string: event.title, attributes: attributes)

        setAccessibilityLabel(FredPresentation.todaySpokenLabel(event, now: now, in: zone))
    }
}

// MARK: - Screenshots

/// A picture of the window (app-control `screenshot`) paints this focus over, like a terminal: Fred's mail,
/// calendar and Slack conversations must not leave the app as pixels.
extension FredSurfaceView: TerminalPixelSource {
    var pixelAreaLabel: String { "Fred hidden from app-control" }
}
