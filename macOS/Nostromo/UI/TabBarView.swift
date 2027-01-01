import AppKit
import Combine
import NostromoKit

/// Vertical navigation sidebar — Org → Repo → Agent hierarchy, scrollable.
///
/// Built-in and dynamic focuses are grouped by org ("Carefeed" / "Personal"),
/// then by repo within each org, then by agent within each repo.  The grouped
/// layout lives inside an NSScrollView so the list can grow beyond the window
/// height without clipping or pushing the "+" button off-screen.
///
/// Active focus: 3px cornflower left-accent + subtle bg highlight + bold label.
/// Sweater indicator: small colored dot to the right of the Mother label.
/// Right border separates sidebar from content area.
class TabBarView: NSView {

    // MARK: - State

    private var cancellables = Set<AnyCancellable>()
    private var items: [String: NavTabItem] = [:]   // keyed by focus.id

    /// How focus rows draw their fill and bars. Applied in place to every row (never a rebuild) and to rows
    /// created later.
    var rowStyle: SidebarRowStyle = .flat {
        didSet {
            guard rowStyle != oldValue else { return }
            for item in items.values { item.rowStyle = rowStyle }
        }
    }

    /// The focuses last passed to `setFocuses` — remembered so a
    /// `perriDetailByTag` change (a PR loading/clearing in some focus) can
    /// rebuild the same rows with fresh labels, without waiting for
    /// `FocusStore` to also publish. Deliberately NOT sourced from the
    /// single per-window "which focus is active" global `AppStore` exposes
    /// elsewhere (see `MainLayout.swift`'s `setActiveFocusAgentTag` calls) —
    /// this is a plain, per-window-agnostic list rebuild keyed by
    /// `AppStore.shared.perriDetailByTag`, which is app-wide and therefore
    /// reads identically in every window by construction.
    private var currentFocuses: [Focus] = []

    /// The rows last built, so an attention change can re-flag them without a rebuild.
    private var currentRows: [NavRow] = []
    /// Their views, in the same order.
    private var currentRowViews: [NSView] = []

    /// The mouse drag that reorders the list.
    private(set) lazy var drag = SidebarDragController(host: self)
    /// A drag started (true) or ended (false).
    var onDragStateChanged: ((Bool) -> Void)?
    /// `setFocuses` was called while a drag held the rows still.
    private var rebuildDeferred = false

    /// The operator's saved order, shared by every window; tests assign their own.
    var organizationStore: FocusListOrganizationStore = .forNewSidebar() {
        didSet {
            observeOrganization()
            setFocuses(currentFocuses)
        }
    }
    private var orderSubscription: AnyCancellable?
    /// The order `currentRows` were built with, so a change this view already shows is ignored.
    private var builtOrder = FocusListOrder.empty
    /// Says a move's result to VoiceOver; tests replace it.
    var announce: (String) -> Void = { _ in }
    /// Called after the rows were torn down and built again.
    var onRebuild: (() -> Void)?
    private var badges = SidebarBadgeModel()

    /// What each focus's quiet activity bar says (a half-height bar, a full-height bar, or the red bar for a
    /// problem: something happened since the operator last looked). Read when the rows are built and whenever
    /// the app's activity changes; a test replaces it. Never an input to `buildNavRows`: it is applied in place
    /// and moves nothing.
    var activityStateProvider: (String) -> FocusActivityState = { AppStore.shared.focusActivity.state(for: $0) }

    /// Set by MainLayout when the active focus changes. Drives highlight state.
    var activeFocus: Focus? {
        didSet {
            updateStates()
            // Switching focus is a cheap moment to re-check that checkout's branch.
            if activeFocus?.projectPath != nil {
                BranchProvider.shared.refresh(FocusStore.shared.focuses.compactMap { $0.projectPath })
            }
        }
    }

    /// Called when the user taps a focus item.
    var onSwitch: ((Focus) -> Void)?

    /// Called when the user taps the "+" button.
    var onAdd: (() -> Void)?

    /// Called when the user selects "Remove Focus" from a dynamic item's context menu.
    var onRemove: ((Focus) -> Void)?

    /// Called when the user selects "Rename…" from a dynamic item's context menu.
    var onRename: ((Focus) -> Void)?

    /// Called when the user selects "Show My Jobs" from a dynamic item's context menu: open the
    /// Mother focus filtered to this focus's jobs. A view action, not gesture-gated.
    var onShowJobs: ((Focus) -> Void)?

    /// Called when the user selects "Force Start" from a dynamic item's context menu.
    var onForceStart: ((Focus) -> Void)?

    /// Mother Notices ▸ Wake · Quiet · Off. Gated by `HumanGesture.permit`; tests replace it.
    var noticeSwitches = MotherNoticeSwitches()
    /// The mode the daemon reports for a focus tag (Wake when it has no entry). Read when the menu opens.
    var noticeMode: (String) -> MotherNoticeMode = { AppStore.shared.motherNoticeState?.mode(forTag: $0) ?? .wake }

    static let noticeModes: [(mode: MotherNoticeMode, title: String, tip: String)] = [
        (.wake,  "Wake",  "Wake: a job update wakes an idle session right away."),
        (.quiet, "Quiet", "Quiet: no wakes; updates arrive after the session's next turn."),
        (.off,   "Off",   "Off: this session is not told about its jobs."),
    ]
    static let noticeMenuId = NSUserInterfaceItemIdentifier("mother-notices")
    static let deviceSendMenuId = NSUserInterfaceItemIdentifier("device-send-gate")
    static let keepRunningMenuId = NSUserInterfaceItemIdentifier("keep-session-running")

    /// "Keep Session Running" persists through this store; tests replace it.
    var focusStore: FocusStore = .shared
    /// Whether the daemon advertised `session_autostart_v1`. Read when the menu opens.
    var daemonAdvertisesAutostart: () -> Bool = { AppStore.shared.client.daemonAdvertisesSessionAutostart }
    /// The clock for the status line's times; tests replace it.
    var now: () -> Date = { Date() }

    /// When false the owner (the sidebar container) draws the background and trailing border.
    var drawsChrome: Bool = true {
        didSet {
            layer?.backgroundColor = drawsChrome ? Theme.bgBar.cgColor : nil
            borderView?.isHidden = !drawsChrome
        }
    }

    /// Gap between the top edge and the list; the sidebar container sets 0 (its header supplies the space).
    var listTopInset: CGFloat = 8 {
        didSet { listTopConstraint?.constant = listTopInset }
    }

    // Layout sub-views managed across reloads
    private var borderView: NSView?
    private var listTopConstraint: NSLayoutConstraint?
    private var addButton: NSView?
    private let autostartFooter = NSTextField(labelWithString: "")
    private var autostartFooterHeight: NSLayoutConstraint?
    private var documentView: FlippedView!

    // MARK: - Init

    override init(frame: NSRect) {
        super.init(frame: frame)
        setup()
    }

    required init?(coder: NSCoder) {
        super.init(coder: coder)
        setup()
    }

    // MARK: - Setup

    private func setup() {
        wantsLayer = true
        layer?.backgroundColor = Theme.bgBar.cgColor

        announce = { [weak self] message in
            let element: NSObject = self?.window ?? NSApplication.shared
            NSAccessibility.post(element: element, notification: .announcementRequested, userInfo: [
                .announcement: message,
                .priority: NSAccessibilityPriorityLevel.high.rawValue,
            ])
        }
        observeOrganization()

        // Right border — 1px, full height, always on top
        let border = NSView()
        border.wantsLayer = true
        border.layer?.backgroundColor = Theme.borderInactive.cgColor
        border.translatesAutoresizingMaskIntoConstraints = false
        addSubview(border)
        borderView = border
        NSLayoutConstraint.activate([
            border.topAnchor.constraint(equalTo: topAnchor),
            border.bottomAnchor.constraint(equalTo: bottomAnchor),
            border.trailingAnchor.constraint(equalTo: trailingAnchor),
            border.widthAnchor.constraint(equalToConstant: 1),
        ])

        // Add-focus button pinned to bottom (set up first so scrollView can pin to it)
        let btn = makeAddButton()
        addSubview(btn)
        NSLayoutConstraint.activate([
            btn.leadingAnchor.constraint(equalTo: leadingAnchor),
            btn.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -1),
            btn.bottomAnchor.constraint(equalTo: bottomAnchor),
            btn.heightAnchor.constraint(equalToConstant: 32),
        ])
        addButton = btn

        // One quiet line above "+", shown only while the daemon has starts waiting.
        autostartFooter.font = Theme.navSubFont
        autostartFooter.textColor = Theme.fgMuted
        autostartFooter.lineBreakMode = .byTruncatingTail
        autostartFooter.maximumNumberOfLines = 1
        autostartFooter.isHidden = true
        autostartFooter.translatesAutoresizingMaskIntoConstraints = false
        addSubview(autostartFooter)
        let footerHeight = autostartFooter.heightAnchor.constraint(equalToConstant: 0)
        autostartFooterHeight = footerHeight
        NSLayoutConstraint.activate([
            autostartFooter.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 12),
            autostartFooter.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -12),
            autostartFooter.bottomAnchor.constraint(equalTo: btn.topAnchor),
            footerHeight,
        ])

        // Scroll view — occupies the space between the top edge and the "+" button
        let sv = NSScrollView()
        sv.drawsBackground    = false
        sv.hasVerticalScroller = true
        sv.autohidesScrollers  = true
        sv.verticalScrollElasticity   = .allowed
        sv.hasHorizontalScroller      = false
        sv.horizontalScrollElasticity = .none
        sv.translatesAutoresizingMaskIntoConstraints = false
        addSubview(sv)
        let listTop = sv.topAnchor.constraint(equalTo: topAnchor, constant: listTopInset)
        listTopConstraint = listTop
        NSLayoutConstraint.activate([
            listTop,
            sv.leadingAnchor.constraint(equalTo: leadingAnchor),
            sv.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -1),
            sv.bottomAnchor.constraint(equalTo: autostartFooter.topAnchor),
        ])

        // Document view — flipped so the top-anchor chain runs top-to-bottom
        let dv = FlippedView()
        dv.translatesAutoresizingMaskIntoConstraints = false
        sv.documentView = dv
        // Width tracks the scroll view's content area; height driven by item chain.
        dv.widthAnchor.constraint(equalTo: sv.contentView.widthAnchor).isActive = true
        documentView = dv
        _ = drag   // puts its recognizer on the list

        // Mother sweater dots — global state, same on all windows
        AppStore.shared.$motherJobs
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in self?.updateSweaters() }
            .store(in: &cancellables)

        // Waiting starts and each focus's start problems come from the daemon alone.
        AppStore.shared.$autostart
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in self?.refreshAutostart() }
            .store(in: &cancellables)

        // "<device> can send here": a device attached to a focus changes its badge.
        AppStore.shared.deviceAdmin.$presence
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in self?.updateBadges() }
            .store(in: &cancellables)
        AppStore.shared.deviceAdmin.$closedFocuses
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in self?.updateBadges() }
            .store(in: &cancellables)
        // A lock on a row whose session is kept on this Mac (`device_sharing_v1`).
        AppStore.shared.deviceSharing.objectWillChange
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in self?.updateBadges() }
            .store(in: &cancellables)

        // The daemon refused the per-focus switch, or could not save it: the menu cannot say so afterwards.
        AppStore.shared.deviceAdmin.$focusNotices
            .receive(on: DispatchQueue.main)
            .scan((old: [String: DeviceAdminModel.ActNotice](), new: [String: DeviceAdminModel.ActNotice]())) { ($0.new, $1) }
            .sink { change in
                for (_, notice) in change.new where change.old.values.contains(notice) == false {
                    AppStore.shared.onNotification?(notice.text, .warning)
                }
            }
            .store(in: &cancellables)

        // Session health badges — update dots when any session's health changes
        AppStore.shared.$sessionHealth
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in self?.updateSweaters() }
            .store(in: &cancellables)

        // Live git branch per checkout (second line of a row). Published only on
        // change, so this rebuilds the rows only when a branch actually moved.
        // `dropFirst`: `setFocuses` renders the current branches itself.
        BranchProvider.shared.$branches
            .dropFirst()
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in
                guard let self else { return }
                self.setFocuses(self.currentFocuses)
            }
            .store(in: &cancellables)
        BranchProvider.shared.startPolling {
            FocusStore.shared.focuses.compactMap { $0.projectPath }
        }

        // Focuses with an outstanding request for the operator (a pending
        // decision, today). Flags rows in place: no rebuild, no height change.
        AppStore.shared.$attentionTags
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in self?.updateAttention() }
            .store(in: &cancellables)

        // A red environment badge on a focus that has a remote shell open, applied in place.
        TerminalSessionStore.shared.changes
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in self?.updateEnvironmentBadges() }
            .store(in: &cancellables)

        // The red "blocking" pill (pending approvals) and the amber "waiting" pill (tracker items, Mother
        // holds): applied in place, immediately. A row's pills and its height never depend on whether
        // the focus is on screen.
        AppStore.shared.$needsYou
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in self?.updateBadges() }
            .store(in: &cancellables)

        // The quiet activity bars: applied in place, immediately, to the rows that exist.
        AppStore.shared.focusActivity.changes
            .receive(on: DispatchQueue.main)
            .sink { [weak self] in self?.refreshActivity() }
            .store(in: &cancellables)

        // Live counts / "needs you" signals on the built-in rows, computed from data the
        // app already holds. Debounced; applied in place (no rebuild, no height change).
        // The 30 s tick refreshes time-based text (meeting countdown, overdue).
        let store = AppStore.shared
        SidebarBadgeModel.debouncedRefresh(sources: [
            store.$fredMailbox.map { _ in () }.eraseToAnyPublisher(),
            store.$fredCalendar.map { _ in () }.eraseToAnyPublisher(),
            store.$fredNeedsYou.map { _ in () }.eraseToAnyPublisher(),
            store.$fredSources.map { _ in () }.eraseToAnyPublisher(),
            store.$fredNeedsYouIsCurrent.map { _ in () }.eraseToAnyPublisher(),
            store.$teriTodos.map { _ in () }.eraseToAnyPublisher(),
            store.$perriQueue.map { _ in () }.eraseToAnyPublisher(),
            store.$perriCuration.map { _ in () }.eraseToAnyPublisher(),
            store.$perriQueueStale.map { _ in () }.eraseToAnyPublisher(),
            store.$perriQueueError.map { _ in () }.eraseToAnyPublisher(),
            store.$perriQueueLoading.map { _ in () }.eraseToAnyPublisher(),
            store.$motherStatus.map { _ in () }.eraseToAnyPublisher(),
            store.$enabledAgents.map { _ in () }.eraseToAnyPublisher(),
            Timer.publish(every: 30, on: .main, in: .common).autoconnect().map { _ in () }.eraseToAnyPublisher(),
        ], interval: .milliseconds(250), scheduler: DispatchQueue.main)
        .sink { [weak self] in self?.updateBadges() }
        .store(in: &cancellables)

        // Per-focus PR under review (W8) — rebuild the rows with fresh
        // labels whenever any focus's pin loads or clears. `perriDetailByTag`
        // is app-wide (not per-window), so every window's sidebar reacts to
        // the same change and shows the same label — see `currentFocuses`'s
        // doc comment for why this deliberately does not route through the
        // single per-window active-focus global instead.
        AppStore.shared.$perriDetailByTag
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in
                guard let self else { return }
                self.setFocuses(self.currentFocuses)
            }
            .store(in: &cancellables)
    }

    // MARK: - Keyboard highlight

    /// Draws over a row without taking its clicks.
    private final class ClickThroughView: NSView {
        override func hitTest(_ point: NSPoint) -> NSView? { nil }
    }

    /// The focus rows' ids in display order (headers are not in it): what ↑/↓ move over.
    var focusRowIds: [String] {
        currentRows.compactMap { if case .focus(let focus, _, _, _) = $0 { return focus.id } else { return nil } }
    }

    private var keyboardHighlightId: String?
    private let keyboardHighlight: NSView = {
        let v = ClickThroughView()
        v.wantsLayer = true
        v.layer?.cornerRadius = 4
        v.layer?.borderWidth = 1.5
        v.layer?.borderColor = Theme.cornflower.cgColor
        v.layer?.backgroundColor = Theme.cornflower.withAlphaComponent(0.18).cgColor
        v.setAccessibilityElement(false)
        return v
    }()

    /// Draws the list's keyboard highlight over a focus row (nil: none) and scrolls it into view.
    /// The row itself is untouched; the highlight is one overlay in the document view.
    func setKeyboardHighlight(focusId: String?) {
        let moved = focusId != keyboardHighlightId
        keyboardHighlightId = focusId
        placeKeyboardHighlight()
        guard moved, let focusId, let item = items[focusId] else { return }
        if let label = item.rowAccessibilityLabel {
            NSAccessibility.post(element: item, notification: .announcementRequested, userInfo: [
                .announcement: label,
                .priority: NSAccessibilityPriorityLevel.medium.rawValue,
            ])
        }
    }

    private func placeKeyboardHighlight() {
        guard let id = keyboardHighlightId, let item = items[id] else {
            keyboardHighlight.removeFromSuperview()
            return
        }
        documentView.layoutSubtreeIfNeeded()
        // Starts after the bar slots, so neither the border nor the tint covers a bar.
        var frame = item.frame
        frame.origin.x += NavTabItem.barsWidth
        frame.size.width -= NavTabItem.barsWidth
        keyboardHighlight.frame = frame
        if keyboardHighlight.superview !== documentView { documentView.addSubview(keyboardHighlight) }
        documentView.scrollToVisible(item.frame)
    }

    // MARK: - Focus list management

    /// Tears down and rebuilds the grouped item list from a new focuses array.
    func setFocuses(_ focuses: [Focus]) {
        // A new/removed checkout needs its branch looked up now, not at the next tick.
        let paths = Set(focuses.compactMap { $0.projectPath })
        if paths != Set(currentFocuses.compactMap { $0.projectPath }) {
            BranchProvider.shared.refresh(Array(paths))
        }
        currentFocuses = focuses
        // The rows stay put under a drag: the latest focuses are kept, and one rebuild follows the drop.
        if drag.isDragging {
            rebuildDeferred = true
            return
        }

        let perriDetailByTag = AppStore.shared.perriDetailByTag
        let branches = BranchProvider.shared.branches
        let order = organizationStore.reconciled(with: focuses)
        builtOrder = order
        let rows = buildNavRows(
            focuses,
            prFor: { tag in
                let detail = perriDetailByTag[tag]
                return (detail?.repo, detail?.prNumber)
            },
            branchFor: { $0.projectPath.flatMap { branches[$0] } },
            badgeDetailFor: { [badges] in badges.badge(for: $0)?.detail },
            order: order
        )
        // The same rows again builds the same views again. That used to happen on every publish of
        // `perriDetailByTag` (the daemon sends a `perri_state` frame per focus every queue poll, and a
        // dictionary write publishes even when nothing changed), and every rebuild created new
        // `NSTextField`s, each of which leaves AppKit KVO records behind for good
        // (docs/diagnostics.md, "View-tree leak"). Badges, attention and the active highlight are
        // applied in place and do not depend on a rebuild.
        guard rows != currentRows else {
            RebuildCounters.note(.sidebarSkipped)
            return
        }
        RebuildCounters.note(.sidebarRebuilt)

        // Clear previous content
        documentView.subviews.forEach { $0.removeFromSuperview() }
        items = [:]

        currentRows = rows
        currentRowViews = []
        var prev: NSView? = nil
        var isFirstOrg = true

        for (rowIndex, row) in rows.enumerated() {
            let view: NSView

            switch row {
            case .orgHeader(let title):
                view = OrgHeaderView(title: title, showTopSeparator: !isFirstOrg)
                isFirstOrg = false

            case .repoHeader(let name):
                view = makeRepoHeader(name, following: rows[(rowIndex + 1)...])

            case .focus(let focus, let label, let secondary, let indented):
                let item = NavTabItem(focus: focus, label: label, secondary: secondary, indented: indented)
                item.rowStyle = rowStyle
                item.onTap = { [weak self] in self?.onSwitch?(focus) }
                item.onBadgeTap = { [weak self] in
                    self?.onSwitch?(focus)
                    if let target = SidebarBadgeModel.deepLink(for: focus) { FocusDeepLink.post(target) }
                }
                // The bars are not click targets: a click anywhere on the row selects the focus (a built-in with
                // something waiting also follows `onBadgeTap`'s deep link, as its waiting pill used to).

                if !focus.isBuiltIn {
                    let menu = NSMenu()

                    let renameItem = NSMenuItem(
                        title: "Rename…",
                        action: #selector(renameTapped(_:)),
                        keyEquivalent: ""
                    )
                    renameItem.target = self
                    renameItem.representedObject = focus
                    menu.addItem(renameItem)

                    let showJobsItem = NSMenuItem(
                        title: "Show My Jobs",
                        action: #selector(showJobsTapped(_:)),
                        keyEquivalent: ""
                    )
                    showJobsItem.target = self
                    showJobsItem.representedObject = focus
                    menu.addItem(showJobsItem)

                    menu.addItem(makeKeepRunningItem(for: focus))
                    menu.addItem(makeNoticeItem(for: focus))
                    menu.addItem(makeDeviceSendItem(for: focus))
                    menu.delegate = self

                    let forceStartItem = NSMenuItem(
                        title: "Force Start",
                        action: #selector(forceStartTapped(_:)),
                        keyEquivalent: ""
                    )
                    forceStartItem.target = self
                    forceStartItem.representedObject = focus
                    menu.addItem(forceStartItem)

                    let removeItem = NSMenuItem(
                        title: "Remove Focus",
                        action: #selector(removeFocusTapped(_:)),
                        keyEquivalent: ""
                    )
                    removeItem.target = self
                    removeItem.representedObject = focus
                    menu.addItem(removeItem)

                    item.menu = menu
                    item.setAccessibilityCustomActions(moveActions { [weak self] delta in
                        self?.moveFocusRow(id: focus.id, by: delta) ?? false
                    })
                }

                items[focus.id] = item
                view = item
            }

            view.translatesAutoresizingMaskIntoConstraints = false
            documentView.addSubview(view)
            currentRowViews.append(view)

            // Height for this row type
            let height: CGFloat
            switch row {
            case .orgHeader:  height = Theme.navOrgHeaderHeight
            case .repoHeader: height = Theme.navRepoHeaderHeight
            case .focus(let focus, _, _, _):
                // A built-in keeps its detail line; every other focus row is one line, whatever it says.
                height = focus.isBuiltIn ? Theme.navItemSubtitleHeight : Theme.navItemHeight
            }

            NSLayoutConstraint.activate([
                view.leadingAnchor.constraint(equalTo: documentView.leadingAnchor),
                view.trailingAnchor.constraint(equalTo: documentView.trailingAnchor),
                view.heightAnchor.constraint(equalToConstant: height),
            ])

            if let p = prev {
                view.topAnchor.constraint(equalTo: p.bottomAnchor).isActive = true
            } else {
                view.topAnchor.constraint(equalTo: documentView.topAnchor).isActive = true
            }
            prev = view
        }

        // Pin last row's bottom to documentView so the scroll view knows the content height
        if let last = prev {
            last.bottomAnchor.constraint(equalTo: documentView.bottomAnchor).isActive = true
        }

        updateStates()
        updateSweaters()
        refreshAutostart()
        updateBadges()
        updateEnvironmentBadges()
        refreshActivity()
        if keyboardHighlightId != nil { placeKeyboardHighlight() }
        onRebuild?()
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        drag.cancel()
    }

    // MARK: - Reordering

    private struct RepoGroupMove {
        let org: String
        let repo: String
        let delta: Int
    }

    private static let moveSteps: [(title: String, delta: Int)] = [("Move Up", -1), ("Move Down", 1)]

    private func observeOrganization() {
        orderSubscription = organizationStore.$byRepo
            .dropFirst()
            .receive(on: DispatchQueue.main)
            .sink { [weak self] order in
                guard let self, order != self.builtOrder else { return }
                self.setFocuses(self.currentFocuses)
            }
    }

    /// Moves a focus one place within its section (a repo's only focus moves the repo group).
    /// False when it could not move: nothing is announced.
    @discardableResult
    func moveFocusRow(id: String, by delta: Int) -> Bool {
        finishMove(organizationStore.moveFocus(id: id, by: delta))
    }

    @discardableResult
    func moveRepoGroup(org: String, repo: String, by delta: Int) -> Bool {
        finishMove(organizationStore.moveRepoGroup(org: org, repo: repo, by: delta))
    }

    /// Every move ends here: this window shows it at once (the others hear from the store) and says it.
    private func finishMove(_ result: FocusListOrder.MoveResult) -> Bool {
        guard case let .moved(position, count, name) = result else { return false }
        setFocuses(currentFocuses)
        announce("Moved to \(position) of \(count) in \(name)")
        return true
    }

    /// The VoiceOver equivalents of moving a row or a repo group.
    private func moveActions(_ move: @escaping (Int) -> Bool) -> [NSAccessibilityCustomAction] {
        Self.moveSteps.map { step in
            NSAccessibilityCustomAction(name: step.title) { move(step.delta) }
        }
    }

    /// A repo header is one VoiceOver element that can move its whole group, by action or context menu.
    /// `following` are the rows after it: its own are the indented ones, which also say its org.
    private func makeRepoHeader(_ name: String, following: ArraySlice<NavRow>) -> NSView {
        var org = ""
        var count = 0
        for row in following {
            guard case .focus(let focus, _, _, true) = row else { break }
            org = focus.effectiveOrg
            count += 1
        }

        let header = RepoGroupView(name: name)
        header.setAccessibilityElement(true)
        header.setAccessibilityRole(.group)
        header.setAccessibilityLabel("\(name), repository, \(count) focuses")
        header.setAccessibilityCustomActions(moveActions { [weak self] delta in
            self?.moveRepoGroup(org: org, repo: name, by: delta) ?? false
        })

        let repos = builtOrder.repoGroups[org] ?? []
        let place = repos.firstIndex(of: name)
        let menu = NSMenu()
        menu.autoenablesItems = false
        for step in Self.moveSteps {
            let item = NSMenuItem(title: step.title, action: #selector(moveRepoGroupTapped(_:)), keyEquivalent: "")
            item.target = self
            item.representedObject = RepoGroupMove(org: org, repo: name, delta: step.delta)
            item.isEnabled = place.map { repos.indices.contains($0 + step.delta) } ?? false
            menu.addItem(item)
        }
        header.menu = menu
        return header
    }

    @objc private func moveRepoGroupTapped(_ sender: NSMenuItem) {
        guard let move = sender.representedObject as? RepoGroupMove else { return }
        moveRepoGroup(org: move.org, repo: move.repo, by: move.delta)
    }

    @objc private func renameTapped(_ sender: NSMenuItem) {
        guard let focus = sender.representedObject as? Focus else { return }
        onRename?(focus)
    }

    @objc private func showJobsTapped(_ sender: NSMenuItem) {
        guard let focus = sender.representedObject as? Focus else { return }
        onShowJobs?(focus)
    }

    /// "Keep Session Running": checked unless the operator opted this focus out. Needs a daemon that knows the opt-out.
    private func makeKeepRunningItem(for focus: Focus) -> NSMenuItem {
        let item = NSMenuItem(title: SessionAutostartCopy.keepRunningTitle,
                              action: #selector(keepRunningTapped(_:)), keyEquivalent: "")
        item.identifier = Self.keepRunningMenuId
        item.target = self
        item.representedObject = focus
        configureKeepRunning(item, focus: focus)
        return item
    }

    private func configureKeepRunning(_ item: NSMenuItem, focus: Focus) {
        let current = focusStore.focuses.first { $0.id == focus.id } ?? focus
        item.state = current.keepRunning ? .on : .off
        let supported = daemonAdvertisesAutostart()
        item.isEnabled = supported
        item.toolTip = supported ? nil : SessionAutostartCopy.needsNewerDaemon
    }

    @objc private func keepRunningTapped(_ sender: NSMenuItem) {
        guard let focus = sender.representedObject as? Focus else { return }
        let current = focusStore.focuses.first { $0.id == focus.id } ?? focus
        focusStore.setKeepRunning(!current.keepRunning, for: focus.id)
        refreshAutostart()
    }

    /// The footer and every row's status line, from the daemon's latest state and each focus's own opt-out.
    func refreshAutostart() {
        let state = AppStore.shared.autostart
        if let state, let waiting = state.waiting, waiting.count > 0 {
            autostartFooter.stringValue = SessionAutostartCopy.footer(waiting, max: state.max, staggerSecs: state.staggerSecs)
            autostartFooter.toolTip = autostartFooter.stringValue
            autostartFooter.isHidden = false
            autostartFooterHeight?.constant = 20
        } else {
            autostartFooter.isHidden = true
            autostartFooterHeight?.constant = 0
        }
        let at = now()
        for row in currentRows {
            guard case .focus(let focus, _, _, _) = row, !focus.isBuiltIn else { continue }
            let keep = focusStore.focuses.first { $0.id == focus.id }?.keepRunning ?? focus.keepRunning
            let entry = state?.entry(tag: focus.sessionTag)
            let line = SessionAutostartCopy.line(keepRunning: keep, entry: entry, max: state?.max ?? 0, now: at)
            items[focus.id]?.autostartLine = line
            items[focus.id]?.autostartNote = line.map { line in
                [line, keep ? entry.flatMap { SessionAutostartCopy.detail($0, now: at) } : nil]
                    .compactMap { $0 }.joined(separator: "\n")
            }
        }
    }

    private func makeNoticeItem(for focus: Focus) -> NSMenuItem {
        let item = NSMenuItem(title: "Mother Notices", action: nil, keyEquivalent: "")
        item.identifier = Self.noticeMenuId
        item.representedObject = focus
        let sub = NSMenu(title: "Mother Notices")
        sub.autoenablesItems = false
        for (index, entry) in Self.noticeModes.enumerated() {
            let choice = NSMenuItem(title: entry.title, action: #selector(noticeModeTapped(_:)), keyEquivalent: "")
            choice.target = self
            choice.tag = index
            choice.toolTip = entry.tip
            choice.representedObject = focus
            sub.addItem(choice)
        }
        item.submenu = sub
        refreshNoticeChecks(sub, tag: focus.sessionTag)
        return item
    }

    /// "Stop accepting messages from devices": checked while this focus's device messages are switched off.
    /// The checkmark follows the daemon's `FocusDeviceGates`, refreshed each time the menu opens.
    private func makeDeviceSendItem(for focus: Focus) -> NSMenuItem {
        let item = NSMenuItem(title: "Stop accepting messages from devices",
                              action: #selector(deviceSendTapped(_:)), keyEquivalent: "")
        item.identifier = Self.deviceSendMenuId
        item.target = self
        item.representedObject = focus
        DeviceSendMenu.configure(item, tag: focus.sessionTag, model: AppStore.shared.deviceAdmin)
        return item
    }

    @objc private func deviceSendTapped(_ sender: NSMenuItem) {
        guard let focus = sender.representedObject as? Focus else { return }
        let model = AppStore.shared.deviceAdmin
        // Turning it back on needs a person's own input; turning it off never does.
        let gesture = HumanGesture.permit(NSApp.currentEvent, control: self, menuSelection: true)
        model.setFocusSend(tag: focus.sessionTag, open: !model.isFocusOpenToDevices(focus.sessionTag), gesture: gesture)
    }

    /// The checkmark follows the daemon's state, never the last click.
    private func refreshNoticeChecks(_ sub: NSMenu, tag: String) {
        let current = noticeMode(tag)
        for choice in sub.items where Self.noticeModes.indices.contains(choice.tag) {
            choice.state = Self.noticeModes[choice.tag].mode == current ? .on : .off
        }
    }

    @objc func noticeModeTapped(_ sender: NSMenuItem) {
        guard let focus = sender.representedObject as? Focus, Self.noticeModes.indices.contains(sender.tag)
        else { return }
        noticeSwitches.setFocusMode(tag: focus.sessionTag, mode: Self.noticeModes[sender.tag].mode,
                                    control: self, menuSelection: true)
    }

    @objc private func forceStartTapped(_ sender: NSMenuItem) {
        guard let focus = sender.representedObject as? Focus else { return }
        onForceStart?(focus)
    }

    @objc private func removeFocusTapped(_ sender: NSMenuItem) {
        guard let focus = sender.representedObject as? Focus else { return }
        onRemove?(focus)
    }

    // MARK: - Add button

    private func makeAddButton() -> NSView {
        let btn = NSView()
        btn.wantsLayer = true
        btn.translatesAutoresizingMaskIntoConstraints = false

        let label = NSTextField(labelWithString: "+")
        label.font      = NSFont.systemFont(ofSize: 18, weight: .thin)
        label.textColor = Theme.fgMuted
        label.alignment = .center
        label.translatesAutoresizingMaskIntoConstraints = false
        btn.addSubview(label)
        NSLayoutConstraint.activate([
            label.centerXAnchor.constraint(equalTo: btn.centerXAnchor),
            label.centerYAnchor.constraint(equalTo: btn.centerYAnchor),
        ])

        let click = NSClickGestureRecognizer(target: self, action: #selector(addTapped))
        btn.addGestureRecognizer(click)

        return btn
    }

    @objc private func addTapped() { onAdd?() }

    // MARK: - State updates

    /// Recompute the built-in rows' badges and apply them in place.
    private func updateBadges() {
        let store = AppStore.shared
        badges.setNeedsYou(SidebarBadgeModel.needsYouCounts(from: store.needsYou))
        badges.setDevicePresence(store.deviceAdmin.presence.keys.reduce(into: [:]) { out, tag in
            if let label = store.deviceAdmin.presenceLabel(for: tag) { out[tag] = label }
        })
        badges.update(BadgeInputs(
            fredMailbox: store.fredMailbox, fredCalendar: store.fredCalendar,
            fredNeedsYou: store.fredNeedsYou, fredSources: store.fredSources, fredNeedsYouIsCurrent: store.fredNeedsYouIsCurrent, teriTodos: store.teriTodos,
            motherStatus: store.motherStatus, perriQueueCount: store.perriNeedsYouCount ?? store.perriQueue.count,
            perriQueueStale: store.perriQueueStale, perriQueueError: store.perriQueueError,
            perriQueueLoading: store.perriQueueLoading), now: Date(),
            enabled: store.enabledAgents)
        for row in currentRows {
            guard case .focus(let focus, _, _, _) = row else { continue }
            items[focus.id]?.setBadge(badges.badge(for: focus.sessionTag))
            items[focus.id]?.keptOnThisMac = !focus.isBuiltIn && store.deviceSharing.isKeptOnThisMac(focus.sessionTag)
        }
        updateAttention()
    }

    /// Apply each focus's activity state to its row in place: no rebuild, and no change to any row's size or
    /// what is where (the bar has a reserved slot).
    func refreshActivity() {
        for row in currentRows {
            guard case .focus(let focus, _, _, _) = row else { continue }
            items[focus.id]?.setActivity(activityStateProvider(focus.sessionTag))
        }
    }

    private func updateEnvironmentBadges() {
        let terminals = Array(TerminalSessionStore.shared.terminals.values)
        for row in currentRows {
            guard case .focus(let focus, _, _, _) = row else { continue }
            items[focus.id]?.environments = TerminalChromeModel.focusEnvironmentLabels(terminals, tag: focus.sessionTag)
        }
    }

    private func updateAttention() {
        let tags = badges.combinedAttentionTags(storeTags: AppStore.shared.attentionTags)
        for row in currentRows {
            guard case .focus(let focus, _, _, _) = row else { continue }
            items[focus.id]?.needsAttention = row.needsAttention(in: tags)
        }
    }

    private func updateStates() {
        items.forEach { id, item in item.isActive = (id == activeFocus?.id) }
    }

    private func updateSweaters() {
        let jobs   = AppStore.shared.motherJobs
        let health = AppStore.shared.sessionHealth

        let threshold: TimeInterval = 15 * 60
        let now = Date()
        let anyLong = jobs.contains {
            $0.state == "running" && $0.startedAt.map { now.timeIntervalSince($0) > threshold } == true
        }

        for (focusId, item) in items {
            // Resolve the agent tag for this focus so we can look up health.
            let agentTag = FocusStore.shared.focuses.first { $0.id == focusId }?.agentTag
            let sessionH = agentTag.flatMap { health[$0] }

            // Health takes precedence over Mother sweater.
            switch sessionH {
            case .permanentlyDown:
                item.sweaterColor = Theme.redSweater
            case .recovering:
                item.sweaterColor = Theme.amber
            case .healthy, .none:
                // Fall back to Mother sweater for the Mother focus.
                if focusId == "mother" {
                    item.sweaterColor = anyLong ? Theme.amber : nil
                } else {
                    item.sweaterColor = nil
                }
            }
        }
    }
}

// MARK: - Mouse drag

extension TabBarView: SidebarDragHost {

    var dragDocumentView: NSView { documentView }

    func dragSnapshot() -> SidebarDragSnapshot {
        documentView.layoutSubtreeIfNeeded()
        return SidebarDragSnapshot(rows: currentRows, frames: currentRowViews.map(\.frame))
    }

    func dragViews(for subject: DragSubject) -> (grabbed: NSView, all: [NSView])? {
        switch subject {
        case .focus(let id):
            return items[id].map { ($0, [$0]) }
        case .repoGroup(let org, let repo):
            for (index, row) in currentRows.enumerated() {
                switch row {
                case .repoHeader(repo):
                    // A repo group's rows are the indented ones under its header, which also say its org.
                    var end = index + 1
                    while end < currentRows.count, case .focus(let focus, _, _, true) = currentRows[end],
                          focus.effectiveOrg == org {
                        end += 1
                    }
                    if end > index + 1 { return (currentRowViews[index], Array(currentRowViews[index ..< end])) }
                case .focus(let focus, _, _, false)
                    where focus.projectPath != nil && focus.repoName == repo && focus.effectiveOrg == org:
                    return (currentRowViews[index], [currentRowViews[index]])
                default:
                    break
                }
            }
            return nil
        }
    }

    func dragDidStart() {
        onDragStateChanged?(true)
    }

    func dragDidEnd(_ drop: SidebarDrop?) {
        let deferred = rebuildDeferred
        rebuildDeferred = false
        // A move rebuilds by itself; without one, what arrived during the drag is still to be shown.
        if !(drop.map(apply) ?? false), deferred { setFocuses(currentFocuses) }
        onDragStateChanged?(false)
    }

    /// Applies a drop to the order as it is now, placed by the neighbours the operator aimed at. False when
    /// nothing moved (the dragged entry may have gone).
    private func apply(_ drop: SidebarDrop) -> Bool {
        let order = organizationStore.reconciled(with: currentFocuses)
        func index(of subject: String, in current: [String]?) -> Int? {
            SidebarDrag.resolvedIndex(gap: drop.target.index, snapshot: drop.snapshotIds,
                                      subject: subject, current: current ?? [])
        }
        switch (drop.subject, drop.target.scope) {
        case let (.focus(id), .focuses(key)):
            guard let place = index(of: id, in: order.members[key]) else { return false }
            return finishMove(organizationStore.moveFocus(id: id, toIndex: place))
        case let (.repoGroup(org, repo), .repoGroups):
            guard let place = index(of: repo, in: order.repoGroups[org]) else { return false }
            return finishMove(organizationStore.moveRepoGroup(org: org, repo: repo, toIndex: place))
        default:
            return false
        }
    }
}

// MARK: - FlippedView

/// NSView subclass with a flipped coordinate system so Auto Layout top-anchor chains
/// read naturally top-to-bottom inside an NSScrollView's document view.
private class FlippedView: NSView {
    override var isFlipped: Bool { true }
}

// MARK: - OrgHeaderView

/// Non-interactive org-section header (e.g. "CAREFEED").
///
/// Shows an optional 1px top separator — used for all org sections except the first.
private class OrgHeaderView: NSView {

    init(title: String, showTopSeparator: Bool) {
        super.init(frame: .zero)
        wantsLayer = true

        if showTopSeparator {
            let sep = NSView()
            sep.wantsLayer = true
            sep.layer?.backgroundColor = Theme.borderInactive.cgColor
            sep.translatesAutoresizingMaskIntoConstraints = false
            addSubview(sep)
            NSLayoutConstraint.activate([
                sep.topAnchor.constraint(equalTo: topAnchor),
                sep.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 8),
                sep.trailingAnchor.constraint(equalTo: trailingAnchor, constant: -8),
                sep.heightAnchor.constraint(equalToConstant: 1),
            ])
        }

        let label = NSTextField(labelWithString: title)
        label.font          = Theme.navOrgFont
        label.textColor     = Theme.fgMuted
        label.alignment     = .left
        label.isEditable    = false
        label.isBordered    = false
        label.drawsBackground = false
        label.translatesAutoresizingMaskIntoConstraints = false
        addSubview(label)
        NSLayoutConstraint.activate([
            label.leadingAnchor.constraint(equalTo: leadingAnchor, constant: 10),
            label.centerYAnchor.constraint(equalTo: centerYAnchor),
            label.trailingAnchor.constraint(lessThanOrEqualTo: trailingAnchor, constant: -4),
        ])
    }

    required init?(coder: NSCoder) { fatalError() }
}

// MARK: - RepoGroupView

/// Repo-group header shown when a repo has ≥2 agent sessions. Not clickable; it can be moved.
private class RepoGroupView: NSView {

    init(name: String) {
        super.init(frame: .zero)
        wantsLayer = true

        let label = NSTextField(labelWithString: name)
        label.font          = Theme.navRepoFont
        label.textColor     = Theme.navRepoColor
        label.alignment     = .left
        label.isEditable    = false
        label.isBordered    = false
        label.drawsBackground = false
        label.translatesAutoresizingMaskIntoConstraints = false
        // The header as a whole is the VoiceOver element, and its label says this name.
        label.cell?.setAccessibilityElement(false)
        addSubview(label)
        NSLayoutConstraint.activate([
            label.leadingAnchor.constraint(equalTo: leadingAnchor, constant: Theme.navRepoHeaderLeading),
            label.centerYAnchor.constraint(equalTo: centerYAnchor),
            label.trailingAnchor.constraint(lessThanOrEqualTo: trailingAnchor, constant: -4),
        ])
    }

    required init?(coder: NSCoder) { fatalError() }
}


/// The focus menu's "Stop accepting messages from devices". Offered only once THIS connection's daemon has
/// sent its gates: a Mac with no acceptance store (Tokyo, a work Mac, an older daemon) never does, and the
/// item would do nothing there. The checkmark is the daemon's state, never the last click.
enum DeviceSendMenu {
    static func configure(_ item: NSMenuItem, tag: String, model: DeviceAdminModel) {
        item.isHidden = !model.canSwitchFocusSend
        item.state = model.isFocusOpenToDevices(tag) ? .off : .on
    }
}

extension TabBarView: NSMenuDelegate {
    /// Refresh the Mother Notices checkmarks from the daemon's state each time a focus menu opens.
    func menuNeedsUpdate(_ menu: NSMenu) {
        if let keepItem = menu.items.first(where: { $0.identifier == Self.keepRunningMenuId }),
           let focus = keepItem.representedObject as? Focus {
            configureKeepRunning(keepItem, focus: focus)
        }
        if let deviceItem = menu.items.first(where: { $0.identifier == Self.deviceSendMenuId }),
           let focus = deviceItem.representedObject as? Focus {
            DeviceSendMenu.configure(deviceItem, tag: focus.sessionTag, model: AppStore.shared.deviceAdmin)
        }
        guard let item = menu.items.first(where: { $0.identifier == Self.noticeMenuId }),
              let sub = item.submenu, let focus = item.representedObject as? Focus else { return }
        refreshNoticeChecks(sub, tag: focus.sessionTag)
    }
}
