import AppKit
import Combine
import NostromoKit
import UserNotifications
import os

private let appLog = Logger(subsystem: "dev.nostromo.mac", category: "AppDelegate")

class AppDelegate: NSObject, NSApplicationDelegate, NSMenuItemValidation, MainMenuActions {

    func applicationWillFinishLaunching(_ notification: Notification) {
        // First: copy preferences from the pre-rename defaults domain before anything reads them.
        LegacyDefaultsMigration.runForRealApp()
        // Before any connection to the daemon: its `Hello` names this build (`scripts/build-identity.sh`).
        BuildIdentity.report(BuildIdentity(infoDictionary: Bundle.main.infoDictionary))
        AppAppearance.apply(to: NSApplication.shared)
    }

    private(set) var windows: [NostromoWindow] = []
    /// Publishes pending approvals into the app-wide "needs you" source.
    private var approvalBadges: ApprovalBadges?
    private var trackerNeedsYou: TrackerNeedsYouBadges?

    /// Every window is bound to ONE display, keyed by its stable display UUID
    /// (not `NSScreenNumber`, which can change across reconnects; not the window
    /// index). A display that reappears gets a window with the same UUID, and so
    /// the same remembered focus (`DisplayFocusKeys`).
    private var windowsByDisplayUUID: [String: NostromoWindow] = [:]
    private var placementControllers: [String: WindowPlacementController] = [:]

    private let screens: ScreenProviding = SystemScreenProvider.shared
    private let placementLog = WindowPlacementLog.shared
    /// Monotonic; reporting identity for the daemon (`window_id`), never a memory key.
    private var nextWindowIndex = 0
    /// False while the launch is waiting for slow displays: `screensDidChange`
    /// feeds the waiter instead of opening windows.
    private var launchWindowsOpened = false
    private var displayWaiter: DisplayAvailabilityWaiter?
    /// Records `LastKnownDisplayCount` only once the topology has been stable for a few seconds.
    private lazy var stableCountRecorder = StableDisplayCountRecorder(
        scheduler: MainQueueScheduler.shared,
        screenCount: { [screens] in screens.displays.count }
    )
    /// Turns raw `didChangeScreenParameters` into: nothing (unchanged topology), one
    /// debounced pass, and a close only after a vanished display stays gone for a grace.
    private lazy var topologyCoordinator = DisplayTopologyCoordinator(
        scheduler: MainQueueScheduler.shared,
        host: DisplayTopologyCoordinator.Host(
            attachedDisplays: { [screens] in screens.displays },
            boundUUIDs: { [weak self] in Set(self?.windowsByDisplayUUID.keys.map { $0 } ?? []) },
            topologyChanged: { [weak self] in
                self?.logTopology(scope: "screensDidChange")
                self?.stableCountRecorder.topologyChanged()
            },
            rehome: { [weak self] uuid in self?.placementControllers[uuid]?.displaysReconfigured() },
            openWindows: { [weak self] displays in self?.openWindowsForNewDisplays(displays) },
            closeWindow: { [weak self] uuid in self?.closeWindowForVanishedDisplay(uuid) },
            passFinished: { [weak self] in self?.closeUntrackedWindows() },
            log: { [weak self] message in self?.placementLog.log("screensDidChange", message) },
            driftedUUIDs: { [weak self] in self?.driftedWindowUUIDs() ?? [] },
            setPendingRemoval: { [weak self] uuid, pending in
                self?.windowsByDisplayUUID[uuid]?.isPendingScreenRemoval = pending
            },
            isWindowTransitioning: { [weak self] uuid in self?.windowsByDisplayUUID[uuid]?.isInTransition ?? false }
        )
    )
    /// Set when screen loss closed the last window (lid closed, no externals).
    /// The app must survive that and re-open windows when a display returns.
    private var lastWindowClosedByScreenLoss = false
    /// Set once this launch has written its run marker; removed again in `applicationWillTerminate`.
    private var runMarker: RunMarker?
    private var didShowSeparateSpacesBanner = false

    private static let displayWaitTimeout: TimeInterval = 5
    private static let staggerInterval: TimeInterval = 0.7

    func applicationDidFinishLaunching(_ notification: Notification) {
        DynamicFocusView.terminalPaneFactory = { tag, paneId, windowId in
            TerminalPaneHostView(tag: tag, paneId: paneId, windowId: windowId)
        }
        appLog.info("applicationDidFinishLaunching — pid=\(ProcessInfo.processInfo.processIdentifier, privacy: .public) screens=\(NSScreen.screens.count, privacy: .public)")

        // Enforce single instance: if another Nostromo process is already running,
        // signal it to come forward and exit self.
        let others = NSRunningApplication.runningApplications(
            withBundleIdentifier: Bundle.main.bundleIdentifier ?? ""
        ).filter { $0.processIdentifier != ProcessInfo.processInfo.processIdentifier }

        if !others.isEmpty {
            appLog.warning("Another Nostromo already running (pid=\(others.first?.processIdentifier ?? -1, privacy: .public)) — activating it and quitting self")
            ActivationAudit.note("single-instance:activate-other")
            others.first?.activate()
            NSApp.terminate(nil)
            return
        }

        // After the single-instance check, so a duplicate launch never touches the running app's marker.
        beginRunMarker()

        // Set at launch, before anything can post: a notification delivered with no delegate
        // is shown by the system and its click goes nowhere (see `NeedsYouRouting`).
        UNUserNotificationCenter.current().delegate = self

        ActivationAudit.installObservers()
        setupMenu()
        // The approval store listens from before the daemon connects: a permission request
        // is an event, and one that arrives with no listener is gone until the next snapshot.
        _ = ApprovalStore.shared
        // Pending approvals feed the one app-wide "needs you" source: Dock badge, sidebar pill, notification.
        approvalBadges = ApprovalBadges(store: .shared) { items, baseline in
            AppStore.shared.needsYouCoordinator.setProducer(ApprovalsNeedsYouProducer.name, items: items,
                                                            baseline: baseline)
        }
        // The tracker's waiting items (needs-you, un-run commands) are one more producer into that source.
        trackerNeedsYou = TrackerNeedsYouBadges(store: .shared) { items in
            AppStore.shared.needsYouCoordinator.setProducer(TrackerNeedsYouProducer.name, items: items)
        }
        TrackerNeedsYouBadges.live = trackerNeedsYou
        AppStore.shared.start()
        AppStore.shared.startMemoryWatchdog()
        // The single app-wide owner of decision-modal presentation — started
        // once, here, so it's the ONLY subscriber to decision-request
        // broadcasts no matter how many windows this launch ends up opening
        // (see DecisionPresenter's header comment for why that matters).
        DecisionPresenter.shared.start()
        RemoteShellPresenter.shared.start()
        TunnelConfirmPresenter.shared.start()
        // Opt-in QA control socket (NOSTROMO_APP_CONTROL=1 or the AppControlEnabled default).
        AppControlServer.shared.startIfEnabled(appDelegate: self)
        TranscriptDiagnostics.startStreamingIfRequested()

        // Registered BEFORE any window opens: while the launch waits for slow
        // displays, `screensDidChange` is what feeds the waiter.
        NotificationCenter.default.addObserver(
            self,
            selector: #selector(screensDidChange(_:)),
            name: NSApplication.didChangeScreenParametersNotification,
            object: nil
        )

        logTopology(scope: "launch")

        // `NOSTROMO_WINDOW_MODE=smoke` (W1 — launch-smoke-test): open exactly
        // one window, for the main screen only, instead of one per attached
        // display. Unset (the default) is byte-identical to today's
        // behaviour — every other launch path is untouched.
        if ProcessInfo.processInfo.environment["NOSTROMO_WINDOW_MODE"] == "smoke" {
            appLog.info("NOSTROMO_WINDOW_MODE=smoke — opening a single non-key window")
            launchWindowsOpened = true
            if let screen = NSScreen.main, let display = DisplayInfo(screen: screen) {
                openWindow(for: display, staggerDelay: 0, smoke: true)
            } else {
                appLog.error("NOSTROMO_WINDOW_MODE=smoke but NSScreen.main is nil — no window opened")
            }
        } else {
            let displays = screens.displays
            // NOTE: the legacy focus-key migration runs in `openLaunchWindows`, AFTER any
            // display wait, so it never sees a partial display set first.
            let expected = LastKnownDisplayCount.load()
            if displays.count < expected {
                // Externals still enumerating: wait (bounded) instead of piling
                // every window onto the laptop. `screensDidChange` feeds the waiter.
                placementLog.log("launch", "only \(displays.count) of last-known \(expected) display(s) attached — waiting up to \(Int(Self.displayWaitTimeout)) s", warning: true)
                displayWaiter = DisplayAvailabilityWaiter(
                    expected: expected,
                    timeout: Self.displayWaitTimeout,
                    scheduler: MainQueueScheduler.shared,
                    screenCount: { NSScreen.screens.count }
                ) { [weak self] reached in
                    self?.displayWaiter = nil
                    self?.placementLog.log("launch", reached ? "expected displays attached" : "display wait timed out", warning: !reached)
                    self?.openLaunchWindows(topologyKnown: reached)
                }
            } else {
                openLaunchWindows()
            }
        }

        NotificationCenter.default.addObserver(
            self,
            selector: #selector(windowWillClose(_:)),
            name: NSWindow.willCloseNotification,
            object: nil
        )

        // Quiesce all window animations before sleep so AppKit's internal
        // scene/transition cleanup (NSScrubberChangeTransition et al.) doesn't
        // race with in-flight CALayer animations and produce a use-after-free.
        NSWorkspace.shared.notificationCenter.addObserver(
            self,
            selector: #selector(systemWillSleep(_:)),
            name: NSWorkspace.willSleepNotification,
            object: nil
        )
    }

    @objc private func systemWillSleep(_ note: Notification) {
        // Set animationBehavior = .none so no new animations start during sleep.
        // Do NOT call removeAllAnimations() — forcibly removing in-flight animations
        // leaves NSAnimationManager's KVO observers dangling, which causes a
        // SIGABRT in the display link callback on wake.
        appLog.info("systemWillSleep — disabling window animation behavior")
        for win in windows {
            win.animationBehavior = .none
        }
    }

    /// Log (once, to the unified log only) when the previous run left its marker behind, then mark this run.
    private func beginRunMarker() {
        let marker = RunMarker.live()
        runMarker = marker
        if let previous = marker.begin(now: Date(), pid: ProcessInfo.processInfo.processIdentifier,
                                       version: RunMarker.currentVersion()) {
            appLog.error("\(RunMarker.logLine(for: previous), privacy: .public)")
        }
        RunMarker.installSignalHandlers()
    }

    func applicationWillTerminate(_ notification: Notification) {
        appLog.warning("applicationWillTerminate — saving state")
        ConversationHistoryStore.shared.appWillTerminate()
        ComposerHistoryStore.shared.flush()
        FocusStore.shared.save()
        TeriSentryTab.tracker.flush()
        // Last, so a hang or crash while saving still leaves the marker. Every clean, intended quit reaches here
        // (⌘Q, the menu, `windowShouldClose`). A launch that quit itself as a duplicate never began a marker, so
        // `runMarker` is nil and the running app's marker is untouched.
        runMarker?.end()
    }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows flag: Bool) -> Bool {
        appLog.info("applicationShouldHandleReopen — hasVisibleWindows=\(flag, privacy: .public) windowCount=\(self.windows.count, privacy: .public)")
        ActivationAudit.note("reopen:makeKeyAndOrderFront")
        windows.forEach { $0.makeKeyAndOrderFront(nil) }
        return false
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool {
        // Closing the last window by hand routes to terminate in `windowShouldClose`,
        // so the only close that reaches here without quitting is the orphan close
        // when every display vanished (lid closed, no externals). That must NOT quit:
        // the displays come back and `screensDidChange` re-opens the windows.
        let terminate = !lastWindowClosedByScreenLoss
        appLog.warning("applicationShouldTerminateAfterLastWindowClosed — returning \(terminate, privacy: .public), windowCount=\(self.windows.count, privacy: .public)")
        return terminate
    }

    // MARK: - Debug

    @objc func copyTranscriptDiagnostics() {
        TranscriptDiagnostics.copyReportToPasteboard()
    }

    /// Debug ▸ Copy GitHub usage: the daemon's charged-request counts for the open-PR list, counts only.
    @objc func copyGitHubUsage() {
        AuthoredPrsDiagnostics.copyReportToPasteboard()
    }

    /// View ▸ Show My PRs (⌘0): switch the key window to the Mother focus and show the Overview. Beeps
    /// with a daemon that predates `authored_prs_v1`: there is no Overview then.
    @objc func showMyPrs(_ sender: Any?) {
        guard AppStore.shared.authoredPrsSupported else { NSSound.beep(); return }
        let mother = FocusStore.shared.focuses.first { $0.id == Focus.mother.id } ?? Focus.mother
        MotherView.requestShowOverview { AppStore.shared.focusSelectionRequests.send(mother) }
    }

    @objc func showSidebar(_ sender: Any?) {
        (NSApp.keyWindow?.contentView as? MainLayout)?.showSidebarFromMenu()
    }

    @objc func toggleSidebarPin(_ sender: Any?) {
        (NSApp.keyWindow?.contentView as? MainLayout)?.toggleSidebarPin()
    }

    @objc func copyDaemonDiagnostics() {
        DaemonDiagnostics.copyReportToPasteboard()
    }

    @objc func copyCodePaneDiagnostics() {
        let pasteboard = NSPasteboard.general
        pasteboard.clearContents()
        pasteboard.setString(AppStore.shared.codePaneDiagnosticsReport(), forType: .string)
        appLog.info("code-pane diagnostics copied to pasteboard")
    }

    /// Debug ▸ Capture render state now: the same content-free capture the blank detector writes by
    /// itself, for every transcript pane on screen, right away (no rate limit). Press it the moment a
    /// pane blanks if nothing was captured: the recorder already holds the seconds before.
    @objc func captureRenderStateNow() {
        let files = PaneRenderWatch.captureAllVisible()
        appLog.info("render state captured for \(files.count, privacy: .public) pane(s)")
        guard !files.isEmpty else { NSSound.beep(); return }
        // The paths on the pasteboard, ready to send.
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(files.map(\.path).joined(separator: "\n"), forType: .string)
    }

    @objc func copyPaneDiagnostics() {
        let report = AppStore.shared.paneDiagnosticsReport()
        let pasteboard = NSPasteboard.general
        pasteboard.clearContents()
        pasteboard.setString(report, forType: .string)
        appLog.info("pane diagnostics copied to pasteboard")
    }

    // MARK: - Terminal

    /// The real app's bundle id: the one build that must never show QA-only controls.
    private static let realBundleIdentifier = "dev.nostromo.mac"

    private var isQAInstance: Bool { Bundle.main.bundleIdentifier != Self.realBundleIdentifier }

    /// Retained while the Environment Policy sheet is on screen.
    private var presentedEnvPolicySheet: EnvPolicySheet?

    /// Retained while the New Remote Shell picker is on screen.
    private var presentedNewRemoteShellSheet: NewRemoteShellSheet?

    /// Windows `openSecondWindowQA` opened. Not in `windows`: nothing in the display-topology code
    /// (placement, re-homing) knows about them.
    private var qaExtraWindows: [NostromoWindow] = []

    /// Debug > Open Second Window (QA): another window on the main display's focus (it reads the same
    /// remembered focus the display's own window does), so a terminal in that focus shows in two
    /// windows for the mirroring checks. QA instance only.
    @objc func openSecondWindowQA(_ sender: Any?) {
        guard isQAInstance, let screen = NSScreen.main, let display = DisplayInfo(screen: screen) else {
            NSSound.beep()
            return
        }
        let index = nextWindowIndex
        nextWindowIndex += 1
        let visible = display.placementFrame
        let frame = NSRect(x: visible.minX + visible.width / 2, y: visible.minY,
                           width: visible.width / 2, height: visible.height)
        let win = NostromoWindow(contentRect: frame, styleMask: [.titled, .resizable, .closable],
                                 backing: .buffered, defer: false)
        win.isRestorable = false
        win.backgroundColor = NSColor(calibratedWhite: 0.05, alpha: 1.0)
        // Shown alongside a full-screen window on the same display.
        win.collectionBehavior = [.fullScreenAuxiliary]
        win.contentView = MainLayout(windowIndex: index, displayUUID: display.uuid)
        win.delegate = win
        ActivationAudit.note("qa-second-window:orderFront")
        win.orderFront(nil)
        qaExtraWindows.append(win)
        appLog.info("QA second window opened (index \(index, privacy: .public))")
    }

    /// Debug > Copy terminal latency stats: key down to echo fed, p50 / p95 over the last 500 keys.
    @objc func copyTerminalLatencyStats() {
        let pasteboard = NSPasteboard.general
        pasteboard.clearContents()
        pasteboard.setString(TerminalLatencyStats.shared.report(), forType: .string)
    }

    /// Debug > Copy Mother Notice Stats: the notice switches, wakes per focus per day, held counts by reason and
    /// the share of jobs with a verified origin. A view action (it only copies text), so not gesture-gated.
    @objc func copyMotherNoticeStats() {
        let pasteboard = NSPasteboard.general
        pasteboard.clearContents()
        pasteboard.setString(MotherNoticeStats.text(state: AppStore.shared.motherNoticeState,
                                                    annotations: AppStore.shared.motherAnnotations), forType: .string)
    }

    /// Terminal > New Terminal (⌘T): a login shell in the key window's focus, in its project directory,
    /// split below the pane that holds the keyboard (the REPL by default). That window's terminal takes
    /// the keyboard when the daemon reports it; an agent-opened terminal never does.
    @objc func newTerminal(_ sender: Any?) {
        guard let window = NSApp.keyWindow, let layout = window.contentView as? MainLayout,
              AppStore.shared.client.hasConnection else {
            NSSound.beep()
            return
        }
        let requestId = UUID().uuidString
        let store = TerminalSessionStore.shared
        store.expectKeyboardFocus(clientRequestId: requestId, windowId: layout.terminalWindowId)
        store.transport(.openLocal(tag: layout.activeFocusTag,
                                   relativeTo: layout.activePaneId(containing: window.firstResponder) ?? "repl",
                                   position: "split_below",
                                   cwd: layout.activeFocusProjectPath,
                                   clientRequestId: requestId))
    }

    /// The main window ⌘N / ⇧⌘N act on (see `FileMenuShortcuts`).
    private func shortcutLayout() -> MainLayout? {
        FileMenuShortcuts.layout(keyWindow: NSApp.keyWindow)
    }

    /// File > New Focus… (⌘N).
    @objc func newFocus(_ sender: Any?) {
        guard let layout = shortcutLayout() else { NSSound.beep(); return }
        layout.presentCreateFocusSheet(tab: .new)
    }

    /// File > Resume Conversation… (⇧⌘N): the Resume tab, search focused.
    @objc func resumeConversation(_ sender: Any?) {
        guard let layout = shortcutLayout() else { NSSound.beep(); return }
        layout.presentCreateFocusSheet(tab: .resume)
    }

    /// Terminal > New Remote Shell… (⇧⌘T): pick a target for the key window's focus. Submit asks the
    /// daemon for the same "Connect to …" sheet an agent's request shows, minus the requester; nothing
    /// connects until Connect is clicked there, so the picker itself is not gated.
    @objc func newRemoteShell(_ sender: Any?) {
        guard let window = NSApp.keyWindow, let layout = window.contentView as? MainLayout else {
            NSSound.beep()
            return
        }
        let store = RemoteShellStore.shared
        // The picker shows what the daemon last sent. Ask again so the next open reflects an ECS
        // config fixed since (the daemon reads its files on every request).
        store.requestTargets()
        let sheet = NewRemoteShellSheet(targets: store.targets, tag: layout.activeFocusTag,
                                        projectPath: layout.activeFocusRepoPath)
        guard let sheetWindow = sheet.window else { return }
        presentedNewRemoteShellSheet = sheet
        window.beginSheet(sheetWindow) { [weak self] _ in self?.presentedNewRemoteShellSheet = nil }
    }

    /// Terminal > Run Command… (⌥⌘R): one short command in the key window's focus, without a terminal.
    /// Opens a sheet, and only for a person's gesture (`RunCommandMenu`): a synthetic key or click does
    /// nothing and is reported to the daemon.
    @objc func runCommand(_ sender: Any?) {
        let client = AppStore.shared.client
        RunCommandMenu.perform(keyWindow: NSApp.keyWindow, connected: client.connected.value,
                               advertised: client.daemonAdvertisesRunCommand,
                               operatorVerified: client.isOperatorVerified, event: NSApp.currentEvent)
    }

    /// `~/.nostromo/audit/terminal.jsonl` (the QA instance's own home under QA).
    private var terminalAuditLogURL: URL {
        NostromoHome.current.appendingPathComponent(".nostromo/audit/terminal.jsonl")
    }

    /// Terminal > Show Terminal Audit Log: opens the trail in whatever opens `.jsonl`, else reveals it.
    @objc func showTerminalAuditLog(_ sender: Any?) {
        let url = terminalAuditLogURL
        guard auditLogExists(url) else { return }
        ActivationAudit.note("open-external:audit-log")
        if NSWorkspace.shared.urlForApplication(toOpen: url) != nil, NSWorkspace.shared.open(url) { return }
        ActivationAudit.note("reveal-in-finder:audit-log")
        NSWorkspace.shared.activateFileViewerSelecting([url])
    }

    /// Terminal > Reveal Terminal Audit Log in Finder.
    @objc func revealTerminalAuditLog(_ sender: Any?) {
        let url = terminalAuditLogURL
        guard auditLogExists(url) else { return }
        ActivationAudit.note("reveal-in-finder:audit-log")
        NSWorkspace.shared.activateFileViewerSelecting([url])
    }

    /// True when the trail exists; otherwise says so in the key window's toast.
    private func auditLogExists(_ url: URL) -> Bool {
        if FileManager.default.fileExists(atPath: url.path) { return true }
        let tag = (NSApp.keyWindow?.contentView as? MainLayout)?.activeFocusTag ?? ""
        TerminalSessionStore.shared.toasts.send(TerminalToast(tag: tag, message: "No terminal activity recorded yet",
                                                              severity: .info, action: nil))
        return false
    }

    /// Terminal > Close Terminal Pane (⇧⌘W): the terminal pane that holds the keyboard. The pane asks
    /// `TerminalInputGuard` before it acts, so a synthetic key does nothing.
    @objc func closeTerminalPane(_ sender: Any?) {
        TerminalPaneHostView.containing(NSApp.keyWindow?.firstResponder)?.closeFromMenu()
    }

    /// Terminal > Send Selection to…: lists the focuses for the selected text of the terminal pane that holds
    /// the keyboard. Listing sends nothing; choosing a focus is what asks `TerminalInputGuard` and sends.
    @objc func terminalSendSelection(_ sender: Any?) {
        guard let host = TerminalPaneHostView.containing(NSApp.keyWindow?.firstResponder), host.hasSelection else {
            NSSound.beep()
            return
        }
        host.showSendSelectionMenu()
    }

    /// Terminal > Let Agents Stage Commands Here: the focused terminal pane's switch (gated, checkable).
    @objc func toggleStagingHere(_ sender: Any?) {
        guard let host = TerminalPaneHostView.containing(NSApp.keyWindow?.firstResponder) else {
            NSSound.beep()
            return
        }
        host.toggleStagingFromMenu()
    }

    /// Terminal > Let Agents Stage Commands in Terminals: the global switch (gated, checkable). Saved for
    /// the next launch; every drawer hides at once when it goes off.
    @objc func toggleStagingGlobal(_ sender: Any?) {
        guard let view = NSApp.keyWindow?.contentView else {
            NSSound.beep()
            return
        }
        StagingInsertController.setGlobalStaging(!TerminalStagingStore.shared.globalEnabled,
                                                 event: NSApp.currentEvent, control: view)
    }

    /// Terminal > Let Agents Offer Commands to Run: the offers switch (gated, checkable, saved). Off removes the run
    /// control from every command card and tells the daemon.
    @objc func toggleCommandOffers(_ sender: Any?) {
        // Any window will do: the gate judges the gesture, not the window (and turning offers off must not beep).
        guard let view = (NSApp.keyWindow ?? NSApp.mainWindow ?? NSApp.windows.first)?.contentView else {
            NSSound.beep()
            return
        }
        CommandOfferMenu.setEnabled(!CommandOfferStore.shared.isEnabled, event: NSApp.currentEvent, control: view)
    }

    /// Debug > Copy Terminal Staging Stats: counts from the terminal audit trail (read-only), never text.
    @objc func copyTerminalStagingStats() {
        // The audit files are read off the main thread; only the pasteboard is touched on it.
        let directory = terminalAuditLogURL.deletingLastPathComponent()
        DispatchQueue.global(qos: .userInitiated).async {
            let text = TerminalStagingStats.summary(auditDirectory: directory)
            DispatchQueue.main.async {
                let pasteboard = NSPasteboard.general
                pasteboard.clearContents()
                pasteboard.setString(text, forType: .string)
            }
        }
    }

    /// Terminal > Focus Staged Commands (⇧⌘J): the keyboard moves into the drawer of the terminal pane that
    /// holds it. Focus only: nothing is inserted here.
    @objc func focusStagedCommands(_ sender: Any?) {
        guard let host = TerminalPaneHostView.containing(NSApp.keyWindow?.firstResponder), host.focusStagedCommands() else {
            NSSound.beep()
            return
        }
    }

    /// Edit > Find… (⌘F) and Find Next (⌘G): the find bar of the terminal pane that holds the keyboard,
    /// or the find field of the Mother plan view that does. Nothing else answers them (see `MainMenu`),
    /// so a text view elsewhere behaves as it did before.
    @objc func terminalFind(_ sender: Any?) {
        if let plan = PlanDocumentView.containing(NSApp.keyWindow?.firstResponder) {
            plan.performFind(sender)
            return
        }
        guard let host = TerminalPaneHostView.containing(NSApp.keyWindow?.firstResponder) else {
            NSSound.beep()
            return
        }
        host.performFind(sender)
    }

    // MARK: - Private

    private func setupMenu() {
        let menu = MainMenu.make(target: self)
        NSApplication.shared.mainMenu = menu
        // The Show Sidebar shortcut is a user setting: apply it now and on every change.
        SidebarMenu.applyShortcut(ShortcutSettings.shared.showSidebar, to: menu)
        shortcutSubscription = ShortcutSettings.shared.$showSidebar.dropFirst().sink { shortcut in
            if let current = NSApplication.shared.mainMenu { SidebarMenu.applyShortcut(shortcut, to: current) }
        }
    }

    private var shortcutSubscription: AnyCancellable?

    /// ⌥⌘A: keyboard focus goes into the key window's visible approval card, on its initial key view
    /// (Deny for a default-to-no request). A person's act, so it may change first responder; nothing
    /// else does. Never answers.
    @objc func goToApprovalCard(_ sender: Any?) {
        if !ApprovalOverlayHost.focusCard(in: NSApp.keyWindow) { NSSound.beep() }
    }

    private lazy var pairDeviceWindow = PairDeviceWindowController(model: AppStore.shared.deviceAdmin)
    private lazy var devicesWindow = DevicesWindowController(model: AppStore.shared.deviceAdmin)

    /// App menu ▸ Settings… (⌘,). Opens over the key window's display; no app activation.
    @objc func showSettings(_ sender: Any?) {
        SettingsWindowController.shared.show(over: NSApp.keyWindow)
    }

    /// Help ▸ Keyboard Shortcuts… (⌘H): the generated list of every shortcut; again to close it.
    @objc func showKeyboardShortcuts(_ sender: Any?) {
        KeyboardShortcutsController.shared.toggle()
    }

    /// App menu ▸ Pair a Device…: no shortcut. The menu pick is the human gesture behind the code.
    @objc func showPairDevice(_ sender: Any?) { pairDeviceWindow.present() }

    /// App menu ▸ Uninstall Nostromo… (distributed builds only): confirm, stop the bundled daemon, say what to drag.
    @objc func uninstallNostromo(_ sender: Any?) { MainActor.assumeIsolated { UninstallCommand.run() } }

    private var firstRunWindow: FirstRunWindowController?

    /// A distributed build whose bundled daemon is not registered shows the first-run window. A from-source
    /// build (no `NostromoBuildFlavor` in its Info.plist) never does.
    private func showFirstRunIfNeeded() {
        guard firstRunWindow == nil else { return }
        MainActor.assumeIsolated {
            firstRunWindow = FirstRunWindowController.makeIfNeeded(pairAPhone: { [weak self] in
                self?.showPairDevice(nil)
            })
            firstRunWindow?.present()
        }
    }

    /// App menu ▸ Devices…: no shortcut.
    @objc func showDevices(_ sender: Any?) { devicesWindow.present() }

    /// App menu ▸ Environment Policy…: the policy state, the reload preview and Load, as a sheet. No shortcut.
    /// A new sheet each time: the state it shows is the store's, so nothing is lost by closing it.
    @objc func showEnvironmentPolicy(_ sender: Any?) {
        guard presentedEnvPolicySheet == nil else { return }
        let sheet = EnvPolicySheet()
        presentedEnvPolicySheet = sheet
        sheet.present { [weak self] in self?.presentedEnvPolicySheet = nil }
    }

    /// Window ▸ Approvals: open the read-only Approvals log (AP5). No shortcut.
    @objc func showApprovalsLog(_ sender: Any?) {
        ApprovalsWindowManager.shared.show()
    }

    /// Window ▸ Approval Rules: the persisted "Always allow…" rules, with Remove (AP6). No shortcut.
    @objc func showApprovalRules(_ sender: Any?) {
        PersistedRulesWindowManager.shared.show()
    }

    /// ⇧⌘M with focus outside every input bar (a list, the transcript): open the key
    /// window's bar. A bar that holds focus handles the action itself, before this.
    @objc func showModelPopover(_ sender: Any?) {
        ModelShortcut.bar(in: NSApp.keyWindow)?.showModelPopover(sender)
    }

    /// ⇧⌘B with focus outside every input bar: open the focused pane's Background activity popover.
    @objc func showBackgroundPopover(_ sender: Any?) {
        BackgroundShortcut.bar(in: NSApp.keyWindow)?.showBackgroundPopover(sender)
    }

    /// View ▸ Focus (⌥⌘←) with focus outside every transcript pane (a terminal pane, a list): act on
    /// the key window's single visible transcript pane. A pane that holds focus handles it itself.
    @objc func setTranscriptFocusMode(_ sender: Any?) {
        TranscriptViewMenu.target(in: NSApp.keyWindow)?.setTranscriptFocusMode(sender)
    }

    /// View ▸ Show All Activity (⌥⌘→): as `setTranscriptFocusMode`.
    @objc func setTranscriptAllActivityMode(_ sender: Any?) {
        TranscriptViewMenu.target(in: NSApp.keyWindow)?.setTranscriptAllActivityMode(sender)
    }

    func validateMenuItem(_ menuItem: NSMenuItem) -> Bool {
        if menuItem.action == #selector(showPairDevice(_:)) || menuItem.action == #selector(showDevices(_:)) {
            // At `off` the primary hides device management from this Mac: say so instead of opening a window.
            let isPair = menuItem.action == #selector(showPairDevice(_:))
            if AppStore.shared.deviceAdmin.adminAvailability == .off {
                menuItem.title = DeviceAdminCopy.off
                return false
            }
            menuItem.title = isPair ? "Pair a Device\u{2026}" : "Devices\u{2026}"
            return true
        }
        if menuItem.action == TranscriptViewMenu.focusAction || menuItem.action == TranscriptViewMenu.allActivityAction {
            return TranscriptViewMenu.validate(menuItem, target: TranscriptViewMenu.target(in: NSApp.keyWindow))
        }
        if menuItem.action == #selector(showSidebar(_:)) || menuItem.action == #selector(toggleSidebarPin(_:)) {
            return SidebarMenu.validate(menuItem, layout: NSApp.keyWindow?.contentView as? MainLayout)
        }
        if menuItem.action == #selector(terminalFind(_:)) {
            let responder = NSApp.keyWindow?.firstResponder
            return TerminalPaneHostView.containing(responder) != nil || PlanDocumentView.containing(responder) != nil
        }
        if menuItem.action == #selector(terminalSendSelection(_:)) {
            return TerminalPaneHostView.containing(NSApp.keyWindow?.firstResponder)?.hasSelection ?? false
        }
        if menuItem.action == #selector(focusStagedCommands(_:)) {
            return TerminalPaneHostView.containing(NSApp.keyWindow?.firstResponder)?.hasStagedCommands ?? false
        }
        if menuItem.action == #selector(toggleStagingHere(_:)) {
            let host = TerminalPaneHostView.containing(NSApp.keyWindow?.firstResponder)
            menuItem.state = (host?.stagingEnabledHere ?? true) ? .on : .off
            return host != nil
        }
        if menuItem.action == #selector(toggleStagingGlobal(_:)) {
            menuItem.state = TerminalStagingStore.shared.globalEnabled ? .on : .off
            return true
        }
        if menuItem.action == #selector(toggleCommandOffers(_:)) {
            menuItem.state = CommandOfferStore.shared.isEnabled ? .on : .off
            return true
        }
        if menuItem.action == #selector(closeTerminalPane(_:)) {
            return TerminalPaneHostView.containing(NSApp.keyWindow?.firstResponder) != nil
        }
        if menuItem.action == #selector(openSecondWindowQA(_:)) { return isQAInstance }
        if FileMenuShortcuts.handles(menuItem) {
            let client = AppStore.shared.client
            return FileMenuShortcuts.validate(menuItem, keyWindow: NSApp.keyWindow,
                                              daemonConnected: client.connected.value,
                                              daemonKeepsHistory: client.daemonAdvertisesConversationHistory)
        }
        if menuItem.action == #selector(newTerminal(_:)) { return NSApp.keyWindow?.contentView is MainLayout }
        if menuItem.action == #selector(newRemoteShell(_:)) { return NSApp.keyWindow?.contentView is MainLayout }
        if menuItem.action == #selector(runCommand(_:)) {
            let client = AppStore.shared.client
            let reason = RunCommandMenu.disabledReason(keyWindow: NSApp.keyWindow, connected: client.connected.value,
                                                       advertised: client.daemonAdvertisesRunCommand,
                                                       operatorVerified: client.isOperatorVerified)
            menuItem.toolTip = reason  // why it is disabled; nil when it is not
            return reason == nil
        }
        if menuItem.action == ModelShortcut.action { return !ModelShortcut.bars(in: NSApp.keyWindow).isEmpty }
        if menuItem.action == BackgroundShortcut.action { return !BackgroundShortcut.bars(in: NSApp.keyWindow).isEmpty }
        return true
    }

    /// Open one window per attached display, then activate ONCE at the end
    /// (windows are only ordered front while being placed, so activation can't
    /// drag them toward the key screen mid-placement).
    private func openLaunchWindows(topologyKnown: Bool = true) {
        launchWindowsOpened = true
        let displays = screens.displays
        placementLog.log("launch", "opening windows for \(displays.count) display(s)")
        migrateLegacyFocusKeys(onto: displays)
        // The topology the launch windows are opened for: the first notification
        // after launch is only a change if it differs from this.
        topologyCoordinator.recordHandled(displays)
        stableCountRecorder.launchWindowsOpened(topologyKnown: topologyKnown)
        for (slot, display) in displays.enumerated() {
            openWindow(for: display, staggerDelay: Self.staggerInterval * Double(slot))
        }
        ActivationAudit.note("launch:activate")
        NSApp.activate(ignoringOtherApps: true)
        // Key window: the menu-bar display's (`NSScreen.screens.first`, which `isMain` now means).
        if let keyUUID = (displays.first { $0.isMain } ?? displays.first)?.uuid {
            ActivationAudit.note("launch:makeKeyAndOrderFront")
            windowsByDisplayUUID[keyUUID]?.makeKeyAndOrderFront(nil)
        }
        for (uuid, win) in windowsByDisplayUUID {
            placementLog.log(windowScope(uuid), "after activate: \(win.placementSnapshot)")
        }
        warnIfScreensShareSpaces()
        showFirstRunIfNeeded()
    }

    private func windowScope(_ uuid: String) -> String {
        "win → \(uuid)"
    }

    /// Idempotent (per-index consumed flags): safe to run whenever displays are
    /// (re)enumerated, and must run BEFORE the windows that read the keys are created.
    private func migrateLegacyFocusKeys(onto displays: [DisplayInfo]) {
        let migrated = DisplayFocusKeys.migrateLegacyKeys(onto: displays)
        if migrated > 0 {
            placementLog.log("launch", "migrated \(migrated) legacy window-index focus key(s) onto displays (index order = NSScreen.screens order)")
        }
    }

    /// Close a window that has no live placement controller. Such a window would stay
    /// `alphaValue = 0` and windowed forever; closing is safe (it is not full-screen, and
    /// a full-screen one is closed like screen removal, with the same transition rule: see
    /// `closeAfterDisplayRemoval`).
    private func closeUntrackedWindow(_ win: NostromoWindow, reason: String) {
        placementLog.log("windows", "closing untracked window '\(win.title)': \(reason)", warning: true)
        let index = windows.firstIndex { $0 === win }
        win.prepareForDisplayRemovalClose()
        windows.removeAll { $0 === win }
        win.closeAfterDisplayRemoval(logContext: "untracked window \(index.map(String.init) ?? "?")")
    }

    private func logTopology(scope: String) {
        let displays = screens.displays
        placementLog.log(scope, "\(displays.count) display(s); NSScreen.screensHaveSeparateSpaces=\(screens.screensHaveSeparateSpaces)")
        for display in displays { placementLog.log(scope, display.logDescription) }
    }

    /// Per-display full-screen Spaces cannot work when "Displays have separate
    /// Spaces" is off: log loudly and tell the user once, non-modally.
    private func warnIfScreensShareSpaces() {
        guard !screens.screensHaveSeparateSpaces, !didShowSeparateSpacesBanner else { return }
        didShowSeparateSpacesBanner = true
        placementLog.log("launch", "WARNING: 'Displays have separate Spaces' is OFF — each display cannot get its own full-screen Space. Enable it in System Settings > Desktop & Dock, then log out and back in.", warning: true)
        // Let the first window finish its layout/transition before the toast appears.
        DispatchQueue.main.asyncAfter(deadline: .now() + 3) { [weak self] in
            guard let layout = self?.windows.first?.contentView as? MainLayout else { return }
            layout.showBanner(
                message: "Displays don't have separate Spaces — enable it in System Settings > Desktop & Dock, then log out/in.",
                severity: .warning
            )
        }
    }

    private func openWindow(for display: DisplayInfo, staggerDelay: TimeInterval, smoke: Bool = false) {
        // One window per key. A bound key must never be overwritten: the displaced window
        // would lose its controller and sit invisible (alpha 0) and windowed forever.
        guard windowsByDisplayUUID[display.uuid] == nil else {
            placementLog.log("launch", "display key \(display.uuid) already has a window — not opening a second", warning: true)
            return
        }
        let index = nextWindowIndex
        nextWindowIndex += 1
        lastWindowClosedByScreenLoss = false
        let scope = "win#\(index) → \(display.uuid)"

        // Smoke mode uses a fixed 1440x900 content frame rather than the
        // screen's frame — a real, on-screen size a `NSSplitView` can lay
        // out at, without taking over the whole display.
        // Otherwise the frame is the display's `visibleFrame` (inside the
        // menu-bar band), so AppKit has no reason to constrain it elsewhere.
        let contentRect = smoke
            ? NSRect(x: display.frame.origin.x, y: display.frame.origin.y, width: 1440, height: 900)
            : display.placementFrame
        let win = NostromoWindow(
            contentRect: contentRect,
            styleMask: [.titled, .resizable, .fullSizeContentView],
            backing: .buffered,
            defer: false
        )

        win.titlebarAppearsTransparent = true
        win.titleVisibility = .hidden
        win.standardWindowButton(.closeButton)?.isHidden = true
        win.standardWindowButton(.miniaturizeButton)?.isHidden = true
        win.standardWindowButton(.zoomButton)?.isHidden = true

        win.collectionBehavior = [.fullScreenPrimary, .managed]
        win.backgroundColor = NSColor(calibratedWhite: 0.05, alpha: 1.0)
        win.isMovable = false
        // Window restoration must never override the origin we place at.
        win.isRestorable = false
        // Smoke keeps AppKit's normal frame constraining (small/headless displays).
        win.allowsUnconstrainedFrame = !smoke
        win.contentView = MainLayout(windowIndex: index, displayUUID: display.uuid)
        win.delegate = win

        placementLog.log(scope, "created: target=\(display.logDescription) requested=\(DisplayInfo.fmt(contentRect)) → \(win.placementSnapshot)")

        // Position on the target screen before entering full-screen so the
        // Space is created on the right display.
        if smoke {
            win.setFrameOrigin(contentRect.origin)
        } else {
            win.setFrame(display.placementFrame, display: false)
        }
        placementLog.log(scope, "after setFrame: \(win.placementSnapshot)")

        win.alphaValue = 0.0

        if smoke {
            // Ordered in, never made key — focus is not stolen from
            // whatever the operator is doing — and never full-screened.
            // `windowWillEnterFullScreen`'s fade to alpha 1.0
            // (NostromoWindow.swift) is never reached, so the window stays
            // fully transparent: laid out and on screen, invisible to the
            // operator. See docs/diagnostics.md for the residual this
            // accepts (no full-screen transition is exercised) and the
            // empirical check the plan required before landing this.
            ActivationAudit.note("open-window:orderFront(smoke)")
            win.orderFront(nil)
        } else {
            // Ordered front WITHOUT activating: activation is done once, after
            // every window is placed, so it can't pull a window toward the key screen.
            ActivationAudit.note("open-window:orderFront")
            win.orderFront(nil)
            placementLog.log(scope, "after orderFront: \(win.placementSnapshot)")

            let controller = WindowPlacementController(
                window: win, targetUUID: display.uuid, screens: screens
            ) { [placementLog] message, warning in
                placementLog.log(scope, message, warning: warning)
            }
            placementControllers[display.uuid] = controller
            win.lifecycleHandler = { [weak controller] event in controller?.windowEvent(event) }
            // Stagger: entering full-screen on every display in the same instant
            // is what makes a window fail (and its retry crash AppKit). One
            // window per 0.7 s keeps transitions from overlapping. `begin()`
            // verifies the placement, then toggles full-screen.
            MainQueueScheduler.shared.schedule(after: staggerDelay) { [weak self, weak controller, weak win] in
                guard let win else { return }
                guard let controller, self?.placementControllers[display.uuid] === controller else {
                    self?.closeUntrackedWindow(win, reason: "no live placement controller for \(display.uuid)")
                    return
                }
                controller.begin()
            }
        }

        windows.append(win)
        windowsByDisplayUUID[display.uuid] = win
    }

    // MARK: - Screen change handling

    @objc private func screensDidChange(_ notification: Notification) {
        guard launchWindowsOpened else {
            logTopology(scope: "screensDidChange")
            displayWaiter?.screensChanged()
            return
        }
        // Does no work here: the coordinator debounces the burst, then handles the
        // settled topology once (and not at all if it equals the last handled one).
        topologyCoordinator.displaysChanged()
    }

    /// Open windows for newly connected or REconnected displays, bound to the same
    /// UUID (so they recover their remembered focus), through the same
    /// verified-placement path as launch. A base delay lets the topology settle.
    private func openWindowsForNewDisplays(_ displays: [DisplayInfo]) {
        migrateLegacyFocusKeys(onto: screens.displays)
        for (slot, display) in displays.enumerated() {
            placementLog.log("screensDidChange", "display \(display.uuid) attached — opening window")
            openWindow(for: display, staggerDelay: Self.staggerInterval * Double(slot + 1))
        }
    }

    /// Keys whose window is on a different display than its own (macOS moved it).
    private func driftedWindowUUIDs() -> Set<String> {
        Set(windowsByDisplayUUID.compactMap { uuid, win in
            guard let current = win.currentDisplayUUID, current != uuid else { return nil }
            return uuid
        })
    }

    /// Close the window of a display that stayed gone for the whole grace period (the
    /// coordinator has already waited out the window's own transition and checked the
    /// display is still gone). Marks it orphaned first so windowShouldClose allows the
    /// close without terminating the app, and disables animations. A settled full-screen window
    /// is closed as-is (clearing `.fullScreen` outside a transition throws on macOS 27); one
    /// still mid-transition gets the bit cleared first (see `NostromoWindow.closeAfterDisplayRemoval`).
    /// The order of the steps is `VanishedWindowTeardown`'s contract (unbind before any AppKit call).
    private func closeWindowForVanishedDisplay(_ uuid: String) {
        guard let win = windowsByDisplayUUID[uuid] else { return }
        let logContext = "window \(windows.firstIndex { $0 === win }.map(String.init) ?? "?"), display \(uuid.prefix(8))"
        VanishedWindowTeardown.run(.init(
            unbindKey: { [self] in windowsByDisplayUUID.removeValue(forKey: uuid) },
            dropController: { [self] in placementControllers.removeValue(forKey: uuid) },
            removeFromWindows: { [self] in windows.removeAll { $0 === win } },
            afterUnbind: { [self] in
                // A momentarily empty topology (lid closed, no externals) closes every
                // window but must not quit the app — see applicationShouldTerminateAfterLastWindowClosed.
                if windowsByDisplayUUID.isEmpty { lastWindowClosedByScreenLoss = true }
                appLog.info("screensDidChange — display \(uuid, privacy: .public) removed, closing orphaned window '\(win.title, privacy: .private)'")
                placementLog.log("screensDidChange", "display \(uuid) removed — closing its window")
            },
            prepareWindow: { win.prepareForDisplayRemovalClose() },
            close: { win.closeAfterDisplayRemoval(logContext: logContext) }
        ))
    }

    /// Safety net: any window without a bound controller is invisible and useless.
    private func closeUntrackedWindows() {
        for win in windows where !placementControllers.keys.contains(where: { windowsByDisplayUUID[$0] === win }) {
            if win.allowsUnconstrainedFrame { closeUntrackedWindow(win, reason: "not bound to a controller") }
        }
    }

    private static func terminalPanes(in view: NSView?) -> [TerminalPaneHostView] {
        guard let view else { return [] }
        if let pane = view as? TerminalPaneHostView { return [pane] }
        return view.subviews.flatMap { terminalPanes(in: $0) }
    }

    @objc private func windowWillClose(_ notification: Notification) {
        guard let win = notification.object as? NostromoWindow else { return }
        windows.removeAll { $0 === win }
        if qaExtraWindows.contains(where: { $0 === win }) {
            qaExtraWindows.removeAll { $0 === win }
            // Closing does not detach the content view, so its terminal views never see
            // `viewDidMoveToWindow(nil)`: unregister them so the driver is re-elected.
            Self.terminalPanes(in: win.contentView).forEach { TerminalSessionStore.shared.unregister($0) }
        }
        TeriSentryTab.tracker.flush()
        let closedUUIDs = windowsByDisplayUUID.filter { $0.value === win }.map(\.key)
        for uuid in closedUUIDs {
            windowsByDisplayUUID.removeValue(forKey: uuid)
            placementControllers.removeValue(forKey: uuid)
        }
        appLog.warning("windowWillClose — remaining windows=\(self.windows.count, privacy: .public)")
    }
}

// MARK: - "Needs you" notifications

/// Clicks on, and presentation of, the notifications `NeedsYouNotifier` posts. What a
/// notification says is decided in NostromoKit; where a click goes is `NeedsYouRouting`.
extension AppDelegate: UNUserNotificationCenterDelegate {

    /// A click on the notification (never an arrival) is the only thing that brings the app
    /// forward for a "needs you" item: it is a user act, so activating is allowed here.
    func userNotificationCenter(_ center: UNUserNotificationCenter,
                                didReceive response: UNNotificationResponse,
                                withCompletionHandler completionHandler: @escaping () -> Void) {
        defer { completionHandler() }
        guard response.actionIdentifier == UNNotificationDefaultActionIdentifier else { return }
        // An approval notification brings the app forward itself (`ApprovalNotifier`), selects its focus and
        // puts the card in view. It has no action: the person reads the card and answers there.
        if ApprovalNotifier.live.handleClick(userInfo: response.notification.request.content.userInfo) { return }
        ActivationAudit.note("notification-click:activate")
        NSApp.activate(ignoringOtherApps: true)
        // Another producer's items route to their focus once a router exists (AP3); for now the
        // app just comes forward.
        NeedsYouRouting.route(userInfo: response.notification.request.content.userInfo)
    }

    /// While the app is active, show a banner unless the item is already on screen in the key window:
    /// the Mother view for Mother's items, the card for an approval (`NeedsYouPresentation`).
    func userNotificationCenter(_ center: UNUserNotificationCenter,
                                willPresent notification: UNNotification,
                                withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void) {
        let showsBanner = NeedsYouPresentation.showsBanner(
            userInfo: notification.request.content.userInfo,
            cardIsVisible: { Self.approvalCardIsVisible(tag: $0) },
            motherViewIsVisible: { Self.motherViewIsVisible(in: NSApp.keyWindow?.contentView) })
        completionHandler(showsBanner ? [.banner] : [])
    }

    private static func approvalCardIsVisible(tag: String) -> Bool {
        guard let content = NSApp.keyWindow?.contentView else { return false }
        return ApprovalOverlayHost.visibleHosts(in: content).contains { $0.focusTag == tag && $0.card != nil }
    }

    private static func motherViewIsVisible(in view: NSView?) -> Bool {
        guard let view else { return false }
        if view is MotherView { return !view.isHiddenOrHasHiddenAncestor }
        return view.subviews.contains { motherViewIsVisible(in: $0) }
    }
}
