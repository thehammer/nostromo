import AppKit
import Combine
import NostromoKit
import os
import SwiftUI

private let layoutLog = Logger(subsystem: "com.hammer.nostromo", category: "layout")

/// Root content view — vertical nav sidebar (left), content area (right of sidebar),
/// pace bars (just above status bar), status bar (bottom of content area).
///
/// Content area swaps between per-focus views as they're built.
class MainLayout: NSView {

    // MARK: - Chrome

    private let tabBar    = TabBarView()
    /// The 36 pt column and the panel that grows from it; holds `tabBar`.
    private(set) var sidebar: SidebarController!
    private let sidebarEnvironment: SidebarController.Environment
    /// The app-wide appearance. Read by every `PaneWashView` in this window.
    let appearanceStore: AppearanceStore
    /// Where panes, usage bars and the status bar start (driven by `sidebar`).
    private let contentGuide = NSLayoutGuide()
    private let paceBars  = PaceBarsView()
    private let statusBar = StatusBarView()
    /// Toast overlay — renders above all content, passes through non-toast clicks.
    private let toastView = ToastBannerView()
    /// Ambient-activity ticker overlay — always visible, pinned to the bottom
    /// edge of the content area; passes through non-ticker clicks (D6).
    private let activityTicker = ActivityTickerView()

    // MARK: - Content

    /// Behind everything: the system material or the custom colour, dimmed (see `AppearanceStore`).
    private let backdrop = AppearanceBackdropView()
    private let contentContainer = NSView()
    private var currentContentView: NSView?
    private var viewCache: [String: NSView] = [:]  // keyed by focus.id
    /// Where the keyboard was in each focus when it was left, so a row click or Return can put it back.
    private var savedResponderByFocusId: [String: WeakResponder] = [:]

    // MARK: - Per-window focus state

    /// Reporting identity only (daemon `window_id`) — NOT used to remember anything.
    private let windowIndex: Int
    /// The display this window is bound to. Focus memory is keyed by this UUID
    /// (see `DisplayFocusKeys`), so it follows the display across reconnects.
    private let displayUUID: String
    private var activeFocus: Focus
    private let focusStore: FocusStore
    private var udKey: String { DisplayFocusKeys.activeTabKey(displayUUID: displayUUID) }

    private var cancellables = Set<AnyCancellable>()
    /// Notification observers that report this window's sighting (see `observeWindowForSightings`).
    private var windowObservers: [NSObjectProtocol] = []
    private var presentedSheet: CreateFocusSheet?  // retained for sheet lifetime
    private var presentedRunSheet: RunCommandSheet?  // retained for sheet lifetime
    private var presentedRenameSheet: RenameFocusSheet?

    // MARK: - Content overflow (tripwire)

    /// How far this layout's frame exceeds the content rect of the window it is the content
    /// view of, in points (zero on an axis that fits, within `overflowTolerance`). Read by
    /// `nostromo-app windows` as `contentOverflow`.
    ///
    /// A full-screen window's frame is fixed by the system, but Auto Layout lets any
    /// constraint above the window's "stay put" priority (500) make the content view bigger
    /// than it (2026-10-21: 2714 pt of content in a 1920 pt window, the right side and the
    /// top cut off). This is how that shows up without a screenshot.
    var contentOverflow: CGSize {
        guard let window else { return .zero }
        return Self.overflow(layoutSize: frame.size,
                             contentSize: window.contentRect(forFrameRect: window.frame).size)
    }

    /// Slack for rounding and the half-point frames of scaled displays.
    static let overflowTolerance: CGFloat = 2

    /// The part of `layoutSize` beyond `contentSize`, per axis, ignoring anything within
    /// `overflowTolerance`. Never negative.
    static func overflow(layoutSize: CGSize, contentSize: CGSize) -> CGSize {
        func excess(_ layout: CGFloat, _ content: CGFloat) -> CGFloat {
            layout - content > overflowTolerance ? layout - content : 0
        }
        return CGSize(width: excess(layoutSize.width, contentSize.width),
                      height: excess(layoutSize.height, contentSize.height))
    }

    /// At most one log line per window per minute.
    private static let overflowLogInterval: TimeInterval = 60
    private var lastOverflowLogAt: Date?

    override func layout() {
        super.layout()
        reportOverflowIfNeeded()
        scheduleOverflowCaptureIfNeeded()
    }

    // MARK: - Content overflow (capture)

    /// Where `OverflowCapture` files go. nil means `~/.nostromo/logs`, except under XCTest, where
    /// nil means no capture at all (a test that overflows must not write into the user's home).
    var overflowCaptureDirectory: URL?
    /// How long after the tripwire fires the state is re-checked and captured. A transient
    /// overflow inside a resize or a full-screen transition is gone by then and costs no capture.
    var overflowCaptureDelay: TimeInterval = 1
    private var lastOverflowCaptureAt: Date?
    private var overflowCapturePending = false

    private var effectiveCaptureDirectory: URL? {
        overflowCaptureDirectory ?? (NostromoHome.isRunningUnderTests ? nil : OverflowCapture.defaultDirectory)
    }

    /// The newest capture file of this window, for `nostromo-app windows` (`overflowCapture`).
    var latestOverflowCapturePath: String? {
        effectiveCaptureDirectory.flatMap { OverflowCapture.latestPath(windowIndex: windowIndex, in: $0) }
    }

    /// Writes the structured capture if the window overflows right now and none was written for
    /// this window in the last `OverflowCapture.minInterval`. Returns the file, if one was written.
    /// Never alters layout.
    @discardableResult
    func captureOverflowIfNeeded(now: Date = Date()) -> URL? {
        guard let directory = effectiveCaptureDirectory, contentOverflow != .zero else { return nil }
        if let last = lastOverflowCaptureAt, now.timeIntervalSince(last) < OverflowCapture.minInterval { return nil }
        // Stamped before the write: a directory that cannot be written must not be retried on every pass.
        lastOverflowCaptureAt = now
        let focusKind = activeFocus.isBuiltIn ? activeFocus.id : "custom"
        return OverflowCapture.write(for: self, windowIndex: windowIndex, focusKind: focusKind,
                                     directory: directory, now: now)
    }

    /// Measuring (`fittingSize`) inside a layout pass would re-enter layout, so the capture
    /// runs on a later run-loop turn.
    private func scheduleOverflowCaptureIfNeeded(now: Date = Date()) {
        guard !overflowCapturePending, effectiveCaptureDirectory != nil, contentOverflow != .zero else { return }
        if let last = lastOverflowCaptureAt, now.timeIntervalSince(last) < OverflowCapture.minInterval { return }
        overflowCapturePending = true
        DispatchQueue.main.asyncAfter(deadline: .now() + overflowCaptureDelay) { [weak self] in
            guard let self else { return }
            self.overflowCapturePending = false
            self.captureOverflowIfNeeded()
        }
    }

    /// Never crashes, never alters layout: it only reports. Content-free: the window index,
    /// the two sizes, the focus kind (built-in id, or "custom") and the class of the widest
    /// visible descendant, which names the view demanding the extra room.
    private func reportOverflowIfNeeded(now: Date = Date()) {
        let over = contentOverflow
        guard over != .zero else { return }
        if let last = lastOverflowLogAt, now.timeIntervalSince(last) < Self.overflowLogInterval { return }
        lastOverflowLogAt = now
        let content = window.map { $0.contentRect(forFrameRect: $0.frame).size } ?? .zero
        let widest = widestVisibleDescendant().map { String(describing: type(of: $0)) } ?? "none"
        let focusKind = activeFocus.isBuiltIn ? activeFocus.id : "custom"
        layoutLog.info("""
            content overflow window=\(self.windowIndex, privacy: .public) \
            layout=\(Int(self.frame.width), privacy: .public)x\(Int(self.frame.height), privacy: .public) \
            content=\(Int(content.width), privacy: .public)x\(Int(content.height), privacy: .public) \
            focus=\(focusKind, privacy: .public) widest=\(widest, privacy: .public)
            """)
    }

    /// The widest visible view below this one, ignoring scrolled document content (which
    /// is meant to be wider than what shows).
    private func widestVisibleDescendant() -> NSView? {
        var widest: NSView?
        func walk(_ view: NSView) {
            for sub in view.subviews where !sub.isHidden {
                if sub.enclosingScrollView == nil || sub is NSScrollView {
                    if sub.frame.width > (widest?.frame.width ?? 0) { widest = sub }
                    walk(sub)
                }
            }
        }
        walk(self)
        return widest
    }

    // MARK: - Init

    /// `focusStore` is the app's (`FocusStore.shared`) except in tests, which pass one backed by a temp file.
    /// `sidebarEnvironment` carries the defaults the sidebar's open/pinned state is kept in and the
    /// accessibility settings it reads; tests replace it. `appearance` is the app's (`AppearanceStore.shared`)
    /// except in tests.
    init(windowIndex: Int, displayUUID: String, focusStore: FocusStore = .shared,
         sidebarEnvironment: SidebarController.Environment = .init(),
         appearance: AppearanceStore = .shared) {
        self.windowIndex = windowIndex
        self.appearanceStore = appearance
        self.displayUUID = displayUUID
        self.focusStore = focusStore
        self.sidebarEnvironment = sidebarEnvironment
        // Restore active focus by ID from UserDefaults; fall back to mother
        let savedId = UserDefaults.standard.string(forKey: DisplayFocusKeys.activeTabKey(displayUUID: displayUUID))
        let allFocuses = focusStore.focuses
        self.activeFocus = allFocuses.first { $0.id == savedId } ?? allFocuses.first { $0.id == "mother" } ?? Focus.mother
        super.init(frame: .zero)
        setup()
    }

    required init?(coder: NSCoder) { fatalError() }

    // MARK: - Sidebar (for the View menu)

    var sidebarIsPinned: Bool { sidebar.isPinned }
    func showSidebarFromMenu() { sidebar.showSidebarMenuAction() }
    func toggleSidebarPin() { sidebar.togglePin() }

    /// A transient, non-modal banner (e.g. the one-time "separate Spaces is off" warning).
    func showBanner(message: String, severity: ToastSeverity) {
        toastView.showToast(message: message, severity: severity)
    }

    // MARK: - Setup

    private func setup() {
        wantsLayer = true
        // Clear: the backdrop is behind every pane, and each pane and tab strip carries its own wash
        // (`PaneWashView`), so no ancestor may add a second translucent fill.
        layer?.backgroundColor = nil

        // The backdrop is the back-most subview, pinned to every edge.
        backdrop.translatesAutoresizingMaskIntoConstraints = false
        addSubview(backdrop)
        NSLayoutConstraint.activate([
            backdrop.topAnchor.constraint(equalTo: topAnchor),
            backdrop.leadingAnchor.constraint(equalTo: leadingAnchor),
            backdrop.trailingAnchor.constraint(equalTo: trailingAnchor),
            backdrop.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])

        // Pin all chrome views explicitly. Back to front: the backdrop, content, usage bars, status bar, activity
        // ticker, the sidebar, then toasts. The ticker sits below the sidebar (its 22 pt line is where an
        // unpinned panel's "+" is, and the panel must win clicks there); toasts stay above it, so a toast
        // is never hidden. Both overlay the content area's top / bottom edges, so swapping them changes nothing visible.
        for v in [contentContainer, paceBars, statusBar] as [NSView] {
            v.translatesAutoresizingMaskIntoConstraints = false
            addSubview(v)
        }

        // Panes, usage bars and the status bar start at `contentGuide`; the sidebar moves it (160 pinned, else 36).
        addLayoutGuide(contentGuide)
        let contentLeading = contentGuide.leadingAnchor.constraint(equalTo: leadingAnchor)
        sidebar = SidebarController(displayUUID: displayUUID, tabBar: tabBar, contentLeading: contentLeading,
                                    environment: sidebarEnvironment, contentRoot: { [weak self] in self?.contentContainer })
        sidebar.switchToFocus = { [weak self] id, outgoing in
            guard let self, let focus = self.focusStore.focuses.first(where: { $0.id == id }) else { return }
            self.switchFocusPlacingKeyboard(focus, outgoingResponder: outgoing)
        }
        sidebar.placeKeyboard = { [weak self] in self?.placeKeyboardInActiveFocus() }
        sidebar.contentContains = { [weak self] in self?.isInsideContent($0) ?? false }
        let sidebarView = sidebar.container

        NSLayoutConstraint.activate([
            contentLeading,
            contentGuide.trailingAnchor.constraint(equalTo: trailingAnchor),

            // Status bar — bottom of right column
            statusBar.bottomAnchor.constraint(equalTo: bottomAnchor),
            statusBar.leadingAnchor.constraint(equalTo: contentGuide.leadingAnchor),
            statusBar.trailingAnchor.constraint(equalTo: trailingAnchor),
            statusBar.heightAnchor.constraint(equalToConstant: Theme.statusBarHeight),

            // Pace bars — above status bar, right column. Offset by the
            // ticker's own line height (not just statusBar.topAnchor) so the
            // always-visible activity ticker gets its own reserved strip
            // between pace bars and the status bar, instead of its 22pt line
            // drawing on top of the bottom of the pace bars (F1 / D1).
            paceBars.bottomAnchor.constraint(equalTo: statusBar.topAnchor, constant: -ActivityTickerView.lineHeight),
            paceBars.leadingAnchor.constraint(equalTo: contentGuide.leadingAnchor),
            paceBars.trailingAnchor.constraint(equalTo: trailingAnchor),
            paceBars.heightAnchor.constraint(equalToConstant: Theme.paceBarsHeight),

            // Content — right column, top to pace bars
            contentContainer.topAnchor.constraint(equalTo: topAnchor),
            contentContainer.leadingAnchor.constraint(equalTo: contentGuide.leadingAnchor),
            contentContainer.trailingAnchor.constraint(equalTo: trailingAnchor),
            contentContainer.bottomAnchor.constraint(equalTo: paceBars.topAnchor),
        ])

        // Ambient-activity ticker overlay — spans the content area (so it draws over content without
        // shrinking it); hitTest passthrough means clicks reach views below everywhere except the
        // ticker's own line (and its expanded panel when open).
        activityTicker.translatesAutoresizingMaskIntoConstraints = false
        addSubview(activityTicker)
        NSLayoutConstraint.activate([
            activityTicker.topAnchor.constraint(equalTo: topAnchor),
            activityTicker.leadingAnchor.constraint(equalTo: contentGuide.leadingAnchor),
            activityTicker.trailingAnchor.constraint(equalTo: trailingAnchor),
            activityTicker.bottomAnchor.constraint(equalTo: statusBar.topAnchor),
        ])

        // Sidebar — full height at the leading edge; width driven by the controller.
        addSubview(sidebarView)
        NSLayoutConstraint.activate([
            sidebarView.topAnchor.constraint(equalTo: topAnchor),
            sidebarView.leadingAnchor.constraint(equalTo: leadingAnchor),
            sidebarView.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])

        // Toast overlay — covers content + pace bars, above everything including the sidebar.
        // hitTest passthrough means clicks reach views below for non-toast areas.
        toastView.translatesAutoresizingMaskIntoConstraints = false
        addSubview(toastView)   // added last → draws on top
        NSLayoutConstraint.activate([
            toastView.topAnchor.constraint(equalTo: topAnchor),
            toastView.leadingAnchor.constraint(equalTo: contentGuide.leadingAnchor),
            toastView.trailingAnchor.constraint(equalTo: trailingAnchor),
            toastView.bottomAnchor.constraint(equalTo: statusBar.topAnchor),
        ])

        contentContainer.wantsLayer = true
        contentContainer.layer?.backgroundColor = nil

        // Appearance reaches views only through the store's publications: the backdrop and the bottom bars
        // here, each pane's and tab strip's `PaneWashView` on its own.
        appearanceStore.$resolved
            .sink { [weak self] resolved in self?.applyAppearance(resolved) }
            .store(in: &cancellables)

        // Wire TabBarView callbacks
        tabBar.onSwitch      = { [weak self] focus in
            guard let self else { return }
            self.switchFocusPlacingKeyboard(focus, outgoingResponder: self.sidebar.takeOutgoingResponderForSwitch())
            self.sidebar.rowWasClicked()
        }
        tabBar.onAdd         = { [weak self] in
            self?.sidebar.sidebarSheetWillOpen()
            self?.presentCreateFocusSheet()
        }
        tabBar.onRename      = { [weak self] focus in
            self?.sidebar.sidebarSheetWillOpen()
            self?.presentRenameSheet(for: focus)
        }
        tabBar.onRemove      = { [weak self] focus in self?.removeFocus(focus) }
        tabBar.onShowJobs    = { [weak self] focus in self?.showJobs(of: focus) }
        tabBar.onForceStart  = { [weak self] focus in self?.forceStart(focus) }

        // Subscribe to FocusStore so the tab bar rebuilds when focuses change.
        //
        // FocusStore is the one app-wide truth on which focuses exist; every
        // window's sink reacts uniformly to a removal here — not just the
        // window whose tab bar was clicked (`removeFocus` below no longer
        // does either of these itself). Before this, a focus closed from
        // Window A left its content and its `viewCache` entry alive forever
        // in Window B: the tab disappeared from B's tab bar (rebuilt below)
        // while B's content view, if it was showing that focus, stayed on
        // screen — and B's cached `NSView` kept its `ChatSession` reachable
        // no matter what `AppStore.evictPerFocusState` did.
        focusStore.$focuses
            .receive(on: DispatchQueue.main)
            .sink { [weak self] focuses in
                guard let self else { return }
                // A rename (or any edit) of this window's focus: take the current copy, so the window
                // title below names it.
                if let current = focuses.first(where: { $0.id == self.activeFocus.id }) { self.activeFocus = current }
                self.tabBar.setFocuses(focuses)
                self.tabBar.activeFocus = self.activeFocus
                self.updateWindowTitle()
                // This window's active focus was removed — fall back to
                // Mother, exactly like a click-to-close used to for the one
                // window that initiated it.
                if !focuses.contains(where: { $0.id == self.activeFocus.id }) {
                    let mother = focuses.first { $0.id == "mother" } ?? Focus.mother
                    self.switchFocus(mother)
                }
                // Evict this window's cached view for any focus that's gone —
                // the other half of what makes eviction in AppStore actually
                // free memory rather than just unlink a dictionary entry.
                let liveIds = Set(focuses.map { $0.id })
                for (id, view) in self.viewCache where !liveIds.contains(id) {
                    // A removed Perri focus takes its side pane's tabs and saved state with it.
                    if let container = view as? PerriFocusContainerView {
                        ReviewPaneRegistry.shared.remove(tag: container.model.tag)
                    }
                }
                self.viewCache = self.viewCache.filter { liveIds.contains($0.key) }
            }
            .store(in: &cancellables)

        // A focus this client asked the daemon to create (`select_for_client`)
        // is selected in the key window only, never in every window.
        AppStore.shared.focusSelectionRequests
            .receive(on: DispatchQueue.main)
            .sink { [weak self] focus in
                guard let self, self.window?.isKeyWindow == true else { return }
                self.switchFocus(focus)
            }
            .store(in: &cancellables)

        // Threshold events → toast banners.
        FileWatchers.shared.thresholdEvents
            .receive(on: DispatchQueue.main)
            .sink { [weak self] event in self?.toastView.showToast(event) }
            .store(in: &cancellables)

        // Memory warnings and shed notices → the same banner surface.
        AppStore.shared.onMemoryToast = { [weak self] message, severity in
            self?.toastView.showToast(message: message, severity: severity)
        }

        // Daemon-originated notifications (W5 — current-pr-collision) → the
        // same banner surface. No production trigger sends one yet.
        AppStore.shared.onNotification = { [weak self] message, severity in
            self?.toastView.showToast(message: message, severity: severity)
        }

        // Terminal toasts (a remote shell closed, a request timed out) go to every window that is
        // showing the focus they are about, so a second window on that focus sees it too.
        // `onNotification` above is a single closure the last-built window overwrites, which is why
        // terminal toasts do not use it.
        TerminalSessionStore.shared.toasts
            .receive(on: DispatchQueue.main)
            .sink { [weak self] toast in
                guard let self, self.activeFocusTag == toast.tag else { return }
                self.toastView.showToast(message: toast.message, severity: toast.severity, action: toast.action)
            }
            .store(in: &cancellables)

        // Environment-access banners (a database connection opened, denied or timed out; a session started
        // outside Nostromo) are about the app, not a focus: the window that is key shows them.
        AppStore.shared.envAccessBanners
            .receive(on: DispatchQueue.main)
            .sink { [weak self] banner in
                guard let self, let window = self.window, window === (NSApp.keyWindow ?? NSApp.mainWindow) else { return }
                self.toastView.showToast(message: banner.message, severity: banner.severity.toastSeverity)
            }
            .store(in: &cancellables)

        // The window title (Window menu, Mission Control) names the environment while this window's
        // focus has a remote shell open; the title bar itself is hidden.
        TerminalSessionStore.shared.changes
            .receive(on: DispatchQueue.main)
            .sink { [weak self] _ in self?.updateWindowTitle() }
            .store(in: &cancellables)

        // Publish the initial active focus so StatusBarView has a tag from the start.
        AppStore.shared.setActiveFocusAgentTag(activeFocus.agentTag)
        AppStore.shared.setActiveFocusSessionTag(activeFocus.sessionTag)

        showContent(for: activeFocus)
    }

    // MARK: - Appearance

    /// The backdrop, and the usage bars, health line, ticker line and status bar, which take the same
    /// treatment as the panes (the chrome wash). The ticker's expanded panel, the status bar's top border,
    /// toasts and approval cards keep their opaque fills.
    private func applyAppearance(_ resolved: ResolvedAppearance) {
        backdrop.apply(resolved)
        tabBar.rowStyle = resolved.sidebarRowStyle
        let chrome = resolved.washColor(for: .chrome)
        paceBars.fill = chrome
        statusBar.setFill(chrome)
        activityTicker.setLineFill(chrome)
    }

    // MARK: - Focus switching

    /// "Show My Jobs": switch this window to the Mother focus, then ask its Mother view to filter
    /// to `focus`. The tag is set first so a Mother view created by the switch picks it up.
    private func showJobs(of focus: Focus) {
        let mother = FocusStore.shared.focuses.first { $0.id == Focus.mother.id } ?? Focus.mother
        MotherView.requestShowJobs(tag: focus.sessionTag) { switchFocus(mother) }
    }

    /// The sidebar's switch (a row click, or Return in the list): switches, then puts the keyboard in the
    /// new focus's pane that last had it, else its message input. `outgoingResponder` is where the keyboard
    /// was before the sidebar list took it. Programmatic switches use `switchFocus` and place nothing.
    func switchFocusPlacingKeyboard(_ focus: Focus, outgoingResponder: NSResponder? = nil) {
        switchFocus(focus, outgoingResponder: outgoingResponder)
        placeKeyboardInActiveFocus()
    }

    /// Whether `responder` is a view inside the focus content this window shows.
    func isInsideContent(_ responder: NSResponder?) -> Bool {
        guard let content = currentContentView, let view = responder as? NSView else { return false }
        return view.isDescendant(of: content)
    }

    /// Puts the keyboard in the shown focus: its saved responder, what the content already placed (Teri),
    /// its first message input, its first terminal; otherwise nowhere.
    func placeKeyboardInActiveFocus() {
        guard let window, let content = currentContentView else { return }
        let saved = savedResponderByFocusId[activeFocus.id]?.value as? NSView
        let savedIsUsable = saved.map { $0.window === window && $0.isDescendant(of: content) && $0.canTakeRestoredKeyboard } ?? false
        let repl = Self.firstReplView(in: content)
        let terminal = Self.firstTerminalHost(in: content)
        switch SidebarKeyboard.choose(savedIsUsable: savedIsUsable,
                                      currentIsInsideNewContent: isInsideContent(window.firstResponder),
                                      hasReplInput: repl != nil, hasTerminal: terminal != nil) {
        case .saved: if let saved { window.makeFirstResponder(saved) }
        case .keepCurrent: break
        case .replInput: repl?.focusInput()
        case .firstTerminal: terminal?.focusTerminal()
        case .none: layoutLog.debug("No place for the keyboard in focus \(self.activeFocus.id, privacy: .public)")
        }
    }

    private func recordResponder(leaving outgoing: NSResponder?) {
        guard let responder = outgoing ?? window?.firstResponder, isInsideContent(responder) else { return }
        savedResponderByFocusId[activeFocus.id] = WeakResponder(responder)
    }

    private func switchFocus(_ focus: Focus, outgoingResponder: NSResponder? = nil) {
        recordResponder(leaving: outgoingResponder)
        activeFocus          = focus
        tabBar.activeFocus   = focus
        UserDefaults.standard.set(focus.id, forKey: udKey)
        UserDefaults.standard.synchronize()
        AppStore.shared.setActiveFocusAgentTag(focus.agentTag)
        AppStore.shared.setActiveFocusSessionTag(focus.sessionTag)
        showContent(for: focus)
        updateWindowTitle()
        reportSighting()
    }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        updateWindowTitle()
        observeWindowForSightings()
    }

    deinit {
        windowObservers.forEach { NotificationCenter.default.removeObserver($0) }
        // A layout is released on the main thread with its window. Removed at once, not later: the id is an
        // address, and a later removal could take out a new layout that reused it.
        let id = sightingId
        if Thread.isMainThread {
            AppStore.shared.focusActivity.reportWindow(id: id, sighting: nil)
        } else {
            DispatchQueue.main.async { AppStore.shared.focusActivity.reportWindow(id: id, sighting: nil) }
        }
    }

    // MARK: - Focus activity: what this window is showing

    /// Identifies this window to `AppStore.shared.focusActivity`.
    private var sightingId: Int { ObjectIdentifier(self).hashValue }

    /// Re-report what this window shows whenever it could change whether the operator is looking: key,
    /// minimised, covered, closed, the app hidden. No polling.
    private func observeWindowForSightings() {
        windowObservers.forEach { NotificationCenter.default.removeObserver($0) }
        windowObservers = []
        guard let window else {
            AppStore.shared.focusActivity.reportWindow(id: sightingId, sighting: nil)
            return
        }
        let center = NotificationCenter.default
        let windowNames: [Notification.Name] = [
            NSWindow.didBecomeKeyNotification, NSWindow.didResignKeyNotification,
            NSWindow.didMiniaturizeNotification, NSWindow.didDeminiaturizeNotification,
            NSWindow.didChangeOcclusionStateNotification,
        ]
        for name in windowNames {
            windowObservers.append(center.addObserver(forName: name, object: window, queue: .main) { [weak self] _ in
                self?.reportSighting()
            })
        }
        for name in [NSApplication.didHideNotification, NSApplication.didUnhideNotification] {
            windowObservers.append(center.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                self?.reportSighting()
            })
        }
        windowObservers.append(center.addObserver(forName: NSWindow.willCloseNotification, object: window, queue: .main) {
            [weak self] _ in
            guard let self else { return }
            AppStore.shared.focusActivity.reportWindow(id: self.sightingId, sighting: nil)
        })
        reportSighting()
    }

    /// Tell the app's focus-activity marks which focus this window shows, and whether the operator can see
    /// it: a focus counts as looked at only while it is in a key window that is on screen.
    private func reportSighting() {
        guard let window else { return }
        let visible = FocusActivityCoordinator.isVisible(
            windowVisible: window.isVisible, miniaturized: window.isMiniaturized,
            occluded: !window.occlusionState.contains(.visible), appHidden: NSApp.isHidden)
        AppStore.shared.focusActivity.reportWindow(
            id: sightingId,
            sighting: FocusWindowSighting(tag: activeFocus.sessionTag, isKey: window.isKeyWindow, isVisible: visible))
    }

    /// "PRODUCTION — <focus label>" while the focus has a remote shell open, else the plain label. Runs on
    /// terminal changes, focus switches, focus renames and when the view gets its window.
    private func updateWindowTitle() {
        guard let window else { return }
        let environments = TerminalChromeModel.focusEnvironmentLabels(
            Array(TerminalSessionStore.shared.terminals.values), tag: activeFocus.sessionTag)
        let title = TerminalChromeModel.windowTitle(focusLabel: activeFocus.displayName, environments: environments)
        if window.title != title { window.title = title }
    }

    /// The `sessionTag` of the focus this window is showing right now. Read-only:
    /// `DecisionPresenter` targets popups by it but never changes it.
    var activeFocusTag: String { activeFocus.sessionTag }

    /// Switch this window to the open focus with `tag` (the PR Overview's hand-off). False when there is none.
    func showFocus(tag: String) -> Bool {
        guard let focus = focusStore.focuses.first(where: { $0.sessionTag == tag }) else { return false }
        if activeFocus.id != focus.id { switchFocus(focus) }
        return true
    }

    /// Put the keyboard in the input of the focus this window shows. False when its conversation is not on
    /// screen (yet).
    func focusInputBar() -> Bool {
        guard let content = currentContentView, let repl = Self.firstReplView(in: content) else { return false }
        return repl.focusInput()
    }

    private static func firstTerminalHost(in view: NSView) -> TerminalKeyboardTarget? {
        if let host = view as? TerminalKeyboardTarget { return host }
        for sub in view.subviews { if let found = firstTerminalHost(in: sub) { return found } }
        return nil
    }

    private static func firstReplView(in view: NSView) -> ReplView? {
        if let repl = view as? ReplView { return repl }
        for sub in view.subviews { if let found = firstReplView(in: sub) { return found } }
        return nil
    }

    /// The window id `DynamicFocusView` was built with (and a pending terminal-focus token names).
    var terminalWindowId: String { String(windowIndex) }

    /// The directory a new terminal opens in: the active focus's project, else the daemon's `$HOME`.
    var activeFocusProjectPath: String? { activeFocus.sessionWorkingDirectory }

    /// The active focus's repo, for the remote-shell picker's project preselection: nil for a no-codebase
    /// focus, whose folder is not a project.
    var activeFocusRepoPath: String? { activeFocus.projectPath }

    /// The pane of the active focus that holds `responder`, if any.
    func activePaneId(containing responder: NSResponder?) -> String? {
        ((currentContentView as? PerriFocusContainerView)?.focusView as? DynamicFocusView ?? currentContentView as? DynamicFocusView)?
            .paneId(containing: responder)
    }

    private func forceStart(_ focus: Focus) {
        AppStore.shared.session(for: focus).restart()
    }

    private func removeFocus(_ focus: Focus) {
        // The switch-away and the viewCache prune used to happen right here,
        // for this window only. They've moved into the `$focuses` sink above
        // so every window reacts uniformly — this window included, since it
        // also observes `$focuses` — rather than only the one whose tab bar
        // was clicked. `FocusStore.remove` is the one thing that has to
        // happen here: everything else follows from its `focusRemovals`/
        // `$focuses` announcements.
        focusStore.remove(focus)
    }

    // MARK: - Content switching

    private func makeView(for focus: Focus) -> NSView {
        if let cached = viewCache[focus.id] { return cached }
        // Every focus is now a DynamicFocusView: the daemon's pane tree drives
        // the layout, starting as a single REPL pane and growing as the agent
        // calls create_pane on its first turn.
        //
        // Mother, Teri and Fred get a daemon-seeded native pane (`mother_queue`,
        // `teri_surface`, `fred_hud`) that DynamicFocusView.makeLeafView maps to
        // the native view, so their surface shows with no agent turn. The old
        // dedicated TeriView is gone. MotherView is the native view behind
        // `mother_queue`; PerriView remains in the project, unused on macOS,
        // until its follow-up removal.
        let v = DynamicFocusView(focus: focus, windowId: String(windowIndex))
        guard focus.isPerriFocus else {
            viewCache[focus.id] = v
            return v
        }
        // A Perri focus gets the review side pane beside it: Mac-only, outside the daemon's pane tree,
        // so the focus's `DynamicFocusView` (and everything it reports) is unchanged.
        let model = ReviewPaneRegistry.shared.model(for: focus.sessionTag)
        model.follow(pins: AppStore.shared.$perriDetailByTag
            .map { details -> ReviewPR? in
                guard let d = details[focus.sessionTag], let number = d.prNumber else { return nil }
                return ReviewPR(repo: d.repo, number: number)
            }
            .removeDuplicates()
            .eraseToAnyPublisher())
        let container = PerriFocusContainerView(focusView: v, model: model)
        viewCache[focus.id] = container
        return container
    }

    private func showContent(for focus: Focus) {
        currentContentView?.removeFromSuperview()
        let view = makeView(for: focus)
        view.translatesAutoresizingMaskIntoConstraints = false
        contentContainer.addSubview(view)
        // Pinned so that nothing inside the focus can make the window taller (see `VerticalDemandGuard`).
        VerticalDemandGuard.pin(view, in: contentContainer)
        currentContentView = view
    }

    // MARK: - Sheet presentation

    private func presentRenameSheet(for focus: Focus) {
        guard let window else { return }
        let sheet = RenameFocusSheet(currentLabel: focus.label) { [weak self] label in
            guard let store = self?.focusStore else { return }
            if store.rename(id: focus.id, label: label),
               let renamed = store.focuses.first(where: { $0.id == focus.id }) {
                AppStore.shared.updateSessionLabel(tag: renamed.sessionTag, displayName: renamed.displayName)
            }
        }
        presentedRenameSheet = sheet  // retain for the sheet's lifetime
        window.beginSheet(sheet.window!) { [weak self] _ in
            self?.presentedRenameSheet = nil
        }
    }

    /// What the New Focus sheet does with the focus it hands over: a resumed one always flushes the
    /// registry before it is switched to (`FocusCreation.commitFromSheet`). The closures are test seams.
    func commitFocusFromSheet(_ focus: Focus,
                              flushRegistry: () -> Void = { AppStore.shared.pushFocusRegistry() },
                              switchTo: ((Focus) -> Void)? = nil) {
        FocusCreation.commitFromSheet(focus, store: focusStore, flushRegistry: flushRegistry) { [self] in
            if let switchTo { switchTo($0) } else { switchFocus($0) }
        }
        presentedSheet = nil
    }

    /// Open the Run Command sheet on this window's focus, in the directory ⌘T uses (the daemon's home
    /// directory when the focus has none). `initialText` and `source` are for offered commands: the text goes in
    /// through the field's one entry point, and `offer` makes Run send it as the offer (unedited) or as the
    /// operator's own edit of it. Not while another sheet is attached.
    func presentRunCommandSheet(initialText: String? = nil, source: RunSource = .you, offer: CommandOfferReview? = nil) {
        guard let window else { return }
        guard presentedRunSheet == nil, window.attachedSheet == nil else { NSSound.beep(); return }
        // An offered command runs where its card said it would: its own directory, in its own focus.
        let sheet = RunCommandSheet(tag: offer?.tag ?? activeFocusTag,
                                    focusName: offer.map { focusDisplayName(forTag: $0.tag) } ?? activeFocus.displayName,
                                    cwd: offer.map { $0.cwd.isEmpty ? nil : $0.cwd } ?? activeFocusProjectPath,
                                    initialText: initialText, source: source, offer: offer)
        presentedRunSheet = sheet  // retain for the sheet's lifetime
        window.beginSheet(sheet.window!) { [weak self] _ in
            self?.presentedRunSheet = nil
        }
        sheet.focusEditor()
    }

    /// Shift+click (and Return, Space, VoiceOver, the menu) on a command card: the sheet, pre-filled with exactly
    /// the offered text and labelled "Offered by <agent> in <focus>". Nothing runs until Run is pressed.
    func presentOfferReview(_ review: CommandOfferReview) {
        presentRunCommandSheet(initialText: review.command,
                               source: .offered(agent: review.agent, focus: focusDisplayName(forTag: review.tag)),
                               offer: review)
    }

    /// The name of the focus whose session tag is `tag`: the offer's own focus, which is not always the one this
    /// window shows (a second window, a split pane). With no such focus, the tag itself rather than a wrong name.
    private func focusDisplayName(forTag tag: String) -> String {
        focusStore.focuses.first(where: { $0.sessionTag == tag })?.displayName ?? tag
    }

    /// The Run Command sheet this window shows (tests).
    var runCommandSheet: RunCommandSheet? { presentedRunSheet }

    /// Open the New Focus / Resume sheet on `tab` (nil: the tab last used). With the sheet already open in
    /// this window, switch its tab instead of opening a second one (Resume puts the cursor in search).
    /// Not while another sheet is attached.
    func presentCreateFocusSheet(tab: CreateFocusSheet.Tab? = nil) {
        guard let window else { return }
        if let open = presentedSheet {
            if let tab { open.selectTab(tab) }
            return
        }
        // Some other sheet (a confirmation, a picker) is up: say so rather than do nothing.
        guard window.attachedSheet == nil else { NSSound.beep(); return }
        if let tab { CreateFocusSheet.rememberedTab = tab }
        let sheet = CreateFocusSheet(switchToTag: { [weak self] tag in
            guard let self, let focus = self.focusStore.focuses.first(where: { $0.sessionTag == tag }) else { return false }
            // A window that already shows it comes to the front; otherwise this window switches.
            let layouts = NSApp.windows.compactMap { $0.contentView as? MainLayout }
            if let shown = layouts.first(where: { $0.activeFocusTag == tag }), shown !== self {
                ActivationAudit.note("resume:switch-to-window-showing-focus")
                shown.window?.makeKeyAndOrderFront(nil)
                return true
            }
            self.switchFocus(focus)
            return true
        }) { [weak self] focus in
            self?.commitFocusFromSheet(focus)
        }
        presentedSheet = sheet  // retain for the sheet's lifetime
        window.beginSheet(sheet.window!) { [weak self] _ in
            self?.presentedSheet = nil
        }
    }
}

// MARK: - AgentView

/// Generic agent view — placeholder HUD (top) + REPL (bottom), draggable split.
/// Used for Fred, Teri, and all dynamic focuses until their HUDs are built.
private class AgentView: NSView, NSSplitViewDelegate {

    private let split    = DarkSplitView()
    private let agentTag: String
    private let agentName: String
    private var didSetInitialPosition = false
    private var isReadyToSave        = false

    init(tag: String, label: String, agentName: String? = nil, workingDirectory: String? = nil,
         quickActions: [QuickAction] = []) {
        self.agentTag  = tag
        self.agentName = agentName ?? tag
        super.init(frame: .zero)

        wantsLayer = true
        layer?.backgroundColor = Theme.bg.cgColor

        // Placeholder HUD
        let hud = NSView()
        hud.wantsLayer = true
        hud.layer?.backgroundColor = Theme.bg.cgColor
        let hintLabel = NSTextField(labelWithString: label)
        hintLabel.font      = NSFont.systemFont(ofSize: 18, weight: .thin)
        hintLabel.textColor = Theme.borderInactive
        hintLabel.translatesAutoresizingMaskIntoConstraints = false
        hud.addSubview(hintLabel)
        NSLayoutConstraint.activate([
            hintLabel.centerXAnchor.constraint(equalTo: hud.centerXAnchor),
            hintLabel.centerYAnchor.constraint(equalTo: hud.centerYAnchor),
        ])

        let repl = ReplView(tag: agentTag, agentName: agentName, displayName: label,
                            workingDirectory: workingDirectory, quickActions: quickActions)

        split.isVertical   = false     // horizontal divider (top / bottom)
        split.dividerStyle = .thin
        split.delegate     = self
        split.translatesAutoresizingMaskIntoConstraints = false

        split.addSubview(hud)
        split.addSubview(repl)
        addSubview(split)

        NSLayoutConstraint.activate([
            split.topAnchor.constraint(equalTo: topAnchor),
            split.leadingAnchor.constraint(equalTo: leadingAnchor),
            split.trailingAnchor.constraint(equalTo: trailingAnchor),
            split.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])
    }

    required init?(coder: NSCoder) { fatalError() }

    private var udKey: String { "nostromo.agent.\(agentTag).hudHeight" }

    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        guard !didSetInitialPosition, window != nil else { return }
        didSetInitialPosition = true
        DispatchQueue.main.async { [weak self] in
            guard let self, self.bounds.height > 0 else { return }
            let saved = UserDefaults.standard.double(forKey: self.udKey)
            let pos   = saved > 10 ? saved : self.bounds.height * 0.55
            self.split.setPosition(pos, ofDividerAt: 0)
            self.isReadyToSave = true
        }
    }

    // MARK: NSSplitViewDelegate

    func splitView(_ sv: NSSplitView, constrainMinCoordinate pos: CGFloat, ofSubviewAt idx: Int) -> CGFloat {
        idx == 0 ? max(pos, 120) : pos
    }
    func splitView(_ sv: NSSplitView, constrainMaxCoordinate pos: CGFloat, ofSubviewAt idx: Int) -> CGFloat {
        idx == 0 ? min(pos, sv.bounds.height - 150) : pos
    }

    func splitViewDidResizeSubviews(_ notification: Notification) {
        guard isReadyToSave,
              let h = split.subviews.first?.frame.height, h > 10 else { return }
        UserDefaults.standard.set(h, forKey: udKey)
        UserDefaults.standard.synchronize()
    }
}

extension MainLayout {
    /// The sign-in card's "Open sign-in terminal": a local terminal pane in the window showing the focus
    /// `tag`, split below the active pane like Terminal > New Terminal (⌘T), in that focus's project
    /// directory, taking the keyboard when the daemon reports it. False when there is no such window or
    /// no daemon connection. Opens a login shell only: nothing is typed into it.
    static func openSignInTerminalPane(tag: String) -> Bool {
        let windows = ([NSApp.keyWindow] + NSApp.windows).compactMap { $0 }
        guard AppStore.shared.client.hasConnection,
              let window = windows.first(where: { ($0.contentView as? MainLayout)?.activeFocusTag == tag }),
              let layout = window.contentView as? MainLayout else { return false }
        let requestId = UUID().uuidString
        let store = TerminalSessionStore.shared
        store.expectKeyboardFocus(clientRequestId: requestId, windowId: layout.terminalWindowId)
        store.transport(.openLocal(tag: tag,
                                   relativeTo: layout.activePaneId(containing: window.firstResponder) ?? "repl",
                                   position: "split_below",
                                   cwd: layout.activeFocusProjectPath,
                                   clientRequestId: requestId))
        return true
    }
}

/// A responder remembered without keeping it (or its pane) alive.
private final class WeakResponder {
    weak var value: NSResponder?
    init(_ value: NSResponder) { self.value = value }
}
