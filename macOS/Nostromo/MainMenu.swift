import AppKit

/// What the main menu's Debug and Session items do; `AppDelegate` is the app's one implementation.
/// A protocol so the menu can be built (and its key equivalents read) without an app delegate.
@objc protocol MainMenuActions: AnyObject {
    func copyTranscriptDiagnostics()
    func copyDaemonDiagnostics()
    func copyCodePaneDiagnostics()
    func copyPaneDiagnostics()
    func captureRenderStateNow()
    func goToApprovalCard(_ sender: Any?)
    func newTerminal(_ sender: Any?)
    func newRemoteShell(_ sender: Any?)
    func runCommand(_ sender: Any?)
    func closeTerminalPane(_ sender: Any?)
    func terminalSendSelection(_ sender: Any?)
    func focusStagedCommands(_ sender: Any?)
    func toggleStagingHere(_ sender: Any?)
    func toggleStagingGlobal(_ sender: Any?)
    func toggleCommandOffers(_ sender: Any?)
    func showTerminalAuditLog(_ sender: Any?)
    func revealTerminalAuditLog(_ sender: Any?)
    func terminalFind(_ sender: Any?)
    func copyTerminalLatencyStats()
    func copyMotherNoticeStats()
    func copyGitHubUsage()
    func showMyPrs(_ sender: Any?)
    func showSidebar(_ sender: Any?)
    func toggleSidebarPin(_ sender: Any?)
    func copyTerminalStagingStats()
    func openSecondWindowQA(_ sender: Any?)
    func showApprovalsLog(_ sender: Any?)
    func showApprovalRules(_ sender: Any?)
    func newFocus(_ sender: Any?)
    func showSettings(_ sender: Any?)
    func showPairDevice(_ sender: Any?)
    func uninstallNostromo(_ sender: Any?)
    func showDevices(_ sender: Any?)
    func showEnvironmentPolicy(_ sender: Any?)
    func resumeConversation(_ sender: Any?)
    func showKeyboardShortcuts(_ sender: Any?)
}

enum MainMenu {

    /// The main menu `setupMenu()` installs. `target` is what the Debug and Approval Card items
    /// act on (the delegate); tests that only read the menu's key equivalents pass nil.
    static func make(target: AnyObject?) -> NSMenu {
        let mainMenu = NSMenu()

        // App menu
        let appMenuItem = NSMenuItem()
        mainMenu.addItem(appMenuItem)
        let appMenu = NSMenu()
        appMenuItem.submenu = appMenu
        // Settings… (⌘,): the Mac home of preferences.
        let settings = NSMenuItem(title: "Settings\u{2026}", action: #selector(MainMenuActions.showSettings(_:)), keyEquivalent: ",")
        settings.keyEquivalentModifierMask = [.command]
        settings.target = target
        appMenu.addItem(settings)
        appMenu.addItem(.separator())
        // Device administration and the environment policy. No key equivalents: pairing, revoking and loading a
        // policy are deliberate acts.
        for (title, action) in [("Pair a Device\u{2026}", #selector(MainMenuActions.showPairDevice(_:))),
                                ("Devices\u{2026}", #selector(MainMenuActions.showDevices(_:))),
                                ("Environment Policy\u{2026}", #selector(MainMenuActions.showEnvironmentPolicy(_:)))] {
            let item = NSMenuItem(title: title, action: action, keyEquivalent: "")
            item.target = target
            appMenu.addItem(item)
        }
        appMenu.addItem(.separator())
        // Only a distributed build owns a bundled daemon to uninstall; a from-source install uses `make uninstall-daemon`.
        if DaemonLoginItemConstants.isDistributedBuild() {
            let uninstall = NSMenuItem(title: "Uninstall Nostromo\u{2026}",
                                       action: #selector(MainMenuActions.uninstallNostromo(_:)), keyEquivalent: "")
            uninstall.target = target
            appMenu.addItem(uninstall)
            appMenu.addItem(.separator())
        }
        appMenu.addItem(NSMenuItem(
            title: "Quit Nostromo",
            action: #selector(NSApplication.terminate(_:)),
            keyEquivalent: "q"
        ))

        // File menu (the Mac home of "New"): ⌘N opens the New Focus sheet, ⇧⌘N the same sheet on its Resume
        // tab with the cursor in search. Both go through the menu, so a terminal pane holding the keyboard
        // does not swallow them (the terminal view does not claim ⌘ keys; ⌘T works the same way).
        let fileMenuItem = NSMenuItem()
        mainMenu.addItem(fileMenuItem)
        let fileMenu = NSMenu(title: "File")
        fileMenuItem.submenu = fileMenu
        let newFocusItem = NSMenuItem(title: "New Focus\u{2026}", action: #selector(MainMenuActions.newFocus(_:)),
                                      keyEquivalent: "n")
        // ⌘N exactly: a shifted event must not match it (⇧⌘N is the Resume item below). Shifted shortcuts here
        // are a lowercase key with [.command, .shift], the same form as ⇧⌘T.
        newFocusItem.keyEquivalentModifierMask = [.command]
        newFocusItem.target = target
        fileMenu.addItem(newFocusItem)
        let resumeItem = NSMenuItem(title: "Resume Conversation\u{2026}",
                                    action: #selector(MainMenuActions.resumeConversation(_:)), keyEquivalent: "n")
        resumeItem.keyEquivalentModifierMask = [.command, .shift]
        resumeItem.target = target
        fileMenu.addItem(resumeItem)

        // Edit menu — required for Cmd+C/V/A/X to route correctly to NSTextView
        let editMenuItem = NSMenuItem()
        mainMenu.addItem(editMenuItem)
        let editMenu = NSMenu(title: "Edit")
        editMenuItem.submenu = editMenu
        editMenu.addItem(NSMenuItem(title: "Cut",        action: #selector(NSText.cut(_:)),       keyEquivalent: "x"))
        editMenu.addItem(NSMenuItem(title: "Copy",       action: #selector(NSText.copy(_:)),      keyEquivalent: "c"))
        editMenu.addItem(NSMenuItem(title: "Paste",      action: #selector(NSText.paste(_:)),     keyEquivalent: "v"))
        editMenu.addItem(NSMenuItem(title: "Select All", action: #selector(NSText.selectAll(_:)), keyEquivalent: "a"))
        editMenu.addItem(.separator())
        editMenu.addItem(NSMenuItem(title: "Undo", action: Selector(("undo:")), keyEquivalent: "z"))
        editMenu.addItem(NSMenuItem(title: "Redo", action: Selector(("redo:")), keyEquivalent: "Z"))
        // Find acts on a terminal pane (or a Mother plan view) only: the items target the app delegate, which
        // enables them (and forwards the action to SwiftTerm's find bar, or to the plan view's find field) only
        // while one of those holds the keyboard.
        // They are not first-responder actions on purpose: an NSTextView (the REPL's input and
        // transcript) would otherwise answer `performFindPanelAction:` and open a find panel it never had.
        editMenu.addItem(.separator())
        let findItem = NSMenuItem(title: "Find\u{2026}", action: #selector(MainMenuActions.terminalFind(_:)), keyEquivalent: "f")
        findItem.tag = NSTextFinder.Action.showFindInterface.rawValue
        findItem.target = target
        editMenu.addItem(findItem)
        let findNextItem = NSMenuItem(title: "Find Next", action: #selector(MainMenuActions.terminalFind(_:)), keyEquivalent: "g")
        findNextItem.tag = NSTextFinder.Action.nextMatch.rawValue
        findNextItem.target = target
        editMenu.addItem(findNextItem)

        // View menu (between Edit and Terminal): Focus ⌥⌘← / Show All Activity ⌥⌘→ for the focused pane's
        // transcript, and the default mode for focuses with no choice of their own.
        TranscriptViewMenu.install(in: mainMenu)
        // ⌘0: the Mother pane's Overview of my open PRs, with the keyboard on the list.
        if let viewMenu = mainMenu.items.first(where: { $0.submenu?.title == TranscriptViewMenu.menuTitle })?.submenu {
            viewMenu.addItem(.separator())
            let showPrs = NSMenuItem(title: "Show My PRs", action: #selector(MainMenuActions.showMyPrs(_:)), keyEquivalent: "0")
            showPrs.target = target
            viewMenu.addItem(showPrs)
            SidebarMenu.install(in: viewMenu, target: target)
        }

        // Terminal menu: ⌘T opens a shell in the key window's focus; ⇧⌘W closes the terminal pane that
        // holds the keyboard (only for a person: the item does nothing for a synthetic key or click).
        let terminalMenuItem = NSMenuItem()
        mainMenu.addItem(terminalMenuItem)
        let terminalMenu = NSMenu(title: "Terminal")
        terminalMenuItem.submenu = terminalMenu
        let newTerminalItem = NSMenuItem(title: "New Terminal", action: #selector(MainMenuActions.newTerminal(_:)),
                                         keyEquivalent: "t")
        newTerminalItem.target = target
        terminalMenu.addItem(newTerminalItem)
        // ⇧⌘T asks the daemon for a remote shell; the "Connect to …" sheet that follows is what opens it.
        let newRemoteShellItem = NSMenuItem(title: "New Remote Shell\u{2026}",
                                            action: #selector(MainMenuActions.newRemoteShell(_:)), keyEquivalent: "t")
        newRemoteShellItem.keyEquivalentModifierMask = [.command, .shift]
        newRemoteShellItem.target = target
        terminalMenu.addItem(newRemoteShellItem)
        // ⌥⌘R runs one short command in the key window's focus without a terminal (a sheet). Only for a
        // person: the item does nothing for a synthetic key or click, and is disabled while the daemon is
        // not connected.
        let runCommandItem = NSMenuItem(title: "Run Command\u{2026}", action: #selector(MainMenuActions.runCommand(_:)),
                                        keyEquivalent: "r")
        runCommandItem.keyEquivalentModifierMask = [.command, .option]
        runCommandItem.target = target
        terminalMenu.addItem(runCommandItem)
        let closeTerminalItem = NSMenuItem(title: "Close Terminal Pane", action: #selector(MainMenuActions.closeTerminalPane(_:)),
                                           keyEquivalent: "w")
        closeTerminalItem.keyEquivalentModifierMask = [.command, .shift]
        closeTerminalItem.target = target
        terminalMenu.addItem(closeTerminalItem)
        // Lists the focuses; choosing one sends the selected text there once (a person's click or key
        // is required, and it never starts following). No shortcut.
        let sendSelectionItem = NSMenuItem(title: "Send Selection to\u{2026}",
                                           action: #selector(MainMenuActions.terminalSendSelection(_:)), keyEquivalent: "")
        sendSelectionItem.target = target
        terminalMenu.addItem(sendSelectionItem)
        // ⇧⌘J moves the keyboard into the pane's staged-commands drawer (focus only: it inserts nothing;
        // Space on a selected row does, and only for a person). There is no per-command shortcut, ever.
        let focusStagedItem = NSMenuItem(title: "Focus Staged Commands",
                                         action: #selector(MainMenuActions.focusStagedCommands(_:)), keyEquivalent: "j")
        focusStagedItem.keyEquivalentModifierMask = [.command, .shift]
        focusStagedItem.target = target
        terminalMenu.addItem(focusStagedItem)
        // The staging switches (checkable, gated like every control, no shortcut). Off clears the lists and tells agents.
        let stagingHereItem = NSMenuItem(title: "Let Agents Stage Commands Here",
                                         action: #selector(MainMenuActions.toggleStagingHere(_:)), keyEquivalent: "")
        stagingHereItem.target = target
        terminalMenu.addItem(stagingHereItem)
        let stagingGlobalItem = NSMenuItem(title: "Let Agents Stage Commands in Terminals",
                                           action: #selector(MainMenuActions.toggleStagingGlobal(_:)), keyEquivalent: "")
        stagingGlobalItem.target = target
        terminalMenu.addItem(stagingGlobalItem)
        // Whether agents may offer commands that one click runs (checkable, gated, no shortcut). Off: cards lose the run control.
        let commandOffersItem = NSMenuItem(title: CommandOfferMenu.itemTitle,
                                           action: #selector(MainMenuActions.toggleCommandOffers(_:)), keyEquivalent: "")
        commandOffersItem.target = target
        terminalMenu.addItem(commandOffersItem)
        // The daemon's trail of terminal events (no keystrokes, no output). No shortcuts.
        terminalMenu.addItem(.separator())
        let showAuditItem = NSMenuItem(title: "Show Terminal Audit Log",
                                       action: #selector(MainMenuActions.showTerminalAuditLog(_:)), keyEquivalent: "")
        showAuditItem.target = target
        terminalMenu.addItem(showAuditItem)
        let revealAuditItem = NSMenuItem(title: "Reveal Terminal Audit Log in Finder",
                                         action: #selector(MainMenuActions.revealTerminalAuditLog(_:)), keyEquivalent: "")
        revealAuditItem.target = target
        terminalMenu.addItem(revealAuditItem)

        // Debug menu — the app's answer to "is it holding more than it should?"
        // without attaching a debugger. Several acceptance criteria for the
        // bounded-transcript work are numeric, and a number nobody can read is
        // not a criterion.
        let debugMenuItem = NSMenuItem()
        mainMenu.addItem(debugMenuItem)
        let debugMenu = NSMenu(title: "Debug")
        debugMenuItem.submenu = debugMenu
        let diagItem = NSMenuItem(title: "Copy transcript diagnostics",
                                  action: #selector(MainMenuActions.copyTranscriptDiagnostics),
                                  keyEquivalent: "d")
        diagItem.keyEquivalentModifierMask = [.command, .shift]
        diagItem.target = target
        debugMenu.addItem(diagItem)
        let daemonDiagItem = NSMenuItem(title: "Copy daemon diagnostics",
                                        action: #selector(MainMenuActions.copyDaemonDiagnostics),
                                        keyEquivalent: "i")
        daemonDiagItem.keyEquivalentModifierMask = [.command, .shift]
        daemonDiagItem.target = target
        debugMenu.addItem(daemonDiagItem)
        let codePaneDiagItem = NSMenuItem(title: "Copy code-pane diagnostics",
                                          action: #selector(MainMenuActions.copyCodePaneDiagnostics),
                                          keyEquivalent: "k")
        codePaneDiagItem.keyEquivalentModifierMask = [.command, .shift]
        codePaneDiagItem.target = target
        debugMenu.addItem(codePaneDiagItem)
        let paneDiagItem = NSMenuItem(title: "Copy pane diagnostics",
                                      action: #selector(MainMenuActions.copyPaneDiagnostics),
                                      keyEquivalent: "p")
        paneDiagItem.keyEquivalentModifierMask = [.command, .shift]
        paneDiagItem.target = target
        debugMenu.addItem(paneDiagItem)
        let terminalLatencyItem = NSMenuItem(title: "Copy terminal latency stats",
                                             action: #selector(MainMenuActions.copyTerminalLatencyStats),
                                             keyEquivalent: "")
        terminalLatencyItem.target = target
        debugMenu.addItem(terminalLatencyItem)
        // Counts only, never a title or a focus name. No key equivalent.
        let noticeStatsItem = NSMenuItem(title: "Copy Mother Notice Stats",
                                         action: #selector(MainMenuActions.copyMotherNoticeStats),
                                         keyEquivalent: "")
        noticeStatsItem.target = target
        debugMenu.addItem(noticeStatsItem)
        // Counts only, never a title, repo or login. No key equivalent.
        let githubUsageItem = NSMenuItem(title: "Copy GitHub usage",
                                         action: #selector(MainMenuActions.copyGitHubUsage),
                                         keyEquivalent: "")
        githubUsageItem.target = target
        debugMenu.addItem(githubUsageItem)
        // Counts only, never a command or a note. No key equivalent.
        let stagingStatsItem = NSMenuItem(title: "Copy Terminal Staging Stats",
                                          action: #selector(MainMenuActions.copyTerminalStagingStats),
                                          keyEquivalent: "")
        stagingStatsItem.target = target
        debugMenu.addItem(stagingStatsItem)
        // QA only (enabled when the bundle id is not the real app's): a second window on the main
        // display's focus, so one terminal can be mirrored without a second display. ⌃⌥⌘N lets the
        // QA scripts press it through app-control.
        let secondWindowItem = NSMenuItem(title: "Open Second Window (QA)",
                                          action: #selector(MainMenuActions.openSecondWindowQA(_:)),
                                          keyEquivalent: "n")
        secondWindowItem.keyEquivalentModifierMask = [.control, .option, .command]
        secondWindowItem.target = target
        debugMenu.addItem(secondWindowItem)
        // ⌥⇧⌘B: ⇧⌘B is the Session menu's Background Activity (BA3).
        let captureItem = NSMenuItem(title: "Capture render state now",
                                     action: #selector(MainMenuActions.captureRenderStateNow),
                                     keyEquivalent: "b")
        captureItem.keyEquivalentModifierMask = [.command, .shift, .option]
        captureItem.target = target
        debugMenu.addItem(captureItem)

        // Session menu — ⇧⌘M opens the model popup. The item has no target, so the action
        // walks the responder chain from the key window's first responder to that window's
        // input bar; `showModelPopover` below catches it when focus sits outside any bar.
        let sessionMenuItem = NSMenuItem()
        mainMenu.addItem(sessionMenuItem)
        let sessionMenu = NSMenu(title: "Session")
        sessionMenuItem.submenu = sessionMenu
        sessionMenu.addItem(ModelShortcut.makeMenuItem())
        // ⇧⌘B: the focused pane's Background activity popover, keyboard in the list (BA3). Routed
        // like ⇧⌘M; `AppDelegate.showBackgroundPopover` catches it when focus sits outside any bar.
        sessionMenu.addItem(BackgroundShortcut.makeMenuItem())
        // ⌥⌘A: move keyboard focus into the visible approval card (AP3). No visible card: a beep.
        let approvalCardItem = NSMenuItem(title: "Go to Approval Card", action: #selector(MainMenuActions.goToApprovalCard(_:)),
                                          keyEquivalent: "a")
        approvalCardItem.keyEquivalentModifierMask = [.command, .option]
        approvalCardItem.target = target
        sessionMenu.addItem(approvalCardItem)

        // Window: macOS adds Minimize, Zoom and the window list to the menu set as `windowsMenu`. Approvals (AP5)
        // is its first item and has no key equivalent: it only opens the read-only log.
        let windowMenuItem = NSMenuItem()
        mainMenu.addItem(windowMenuItem)
        let windowMenu = NSMenu(title: "Window")
        windowMenuItem.submenu = windowMenu
        let approvalsItem = NSMenuItem(title: "Approvals", action: #selector(MainMenuActions.showApprovalsLog(_:)),
                                       keyEquivalent: "")
        approvalsItem.target = target
        windowMenu.addItem(approvalsItem)
        // Approval Rules (AP6): the persisted "Always allow…" rules and Remove. No key equivalent.
        let rulesItem = NSMenuItem(title: "Approval Rules", action: #selector(MainMenuActions.showApprovalRules(_:)),
                                   keyEquivalent: "")
        rulesItem.target = target
        windowMenu.addItem(rulesItem)
        NSApplication.shared.windowsMenu = windowMenu

        // ---- Help menu: Keyboard Shortcuts… (⌘H). Its own block; the list it opens is generated from this menu. ----
        // ⌘H is the system's Hide, which this app does not offer, so it is free here.
        let helpMenuItem = NSMenuItem()
        mainMenu.addItem(helpMenuItem)
        let helpMenu = NSMenu(title: KeyboardShortcutsController.helpMenuTitle)
        helpMenuItem.submenu = helpMenu
        let shortcutsItem = NSMenuItem(title: KeyboardShortcutsController.menuItemTitle,
                                       action: #selector(MainMenuActions.showKeyboardShortcuts(_:)), keyEquivalent: "h")
        shortcutsItem.keyEquivalentModifierMask = [.command]
        shortcutsItem.target = target
        helpMenu.addItem(shortcutsItem)
        NSApplication.shared.helpMenu = helpMenu
        // ---- end Help menu ----

        return mainMenu
    }
}


/// When File ▸ New Focus… (⌘N) and Resume Conversation… (⇧⌘N) are enabled, and which window they act on.
/// Separate from `AppDelegate` so the real `validate` runs in the tests (the delegate is not in the test target).
enum FileMenuShortcuts {
    static func handles(_ item: NSMenuItem) -> Bool {
        item.action == #selector(MainMenuActions.newFocus(_:)) || item.action == #selector(MainMenuActions.resumeConversation(_:))
    }

    /// The main window the shortcuts act on: the key window, or the window the key window is a sheet of
    /// (so ⇧⌘N works while the sheet is open).
    static func layout(keyWindow: NSWindow?) -> MainLayout? {
        (keyWindow?.contentView as? MainLayout) ?? (keyWindow?.sheetParent?.contentView as? MainLayout)
    }

    /// Both need a main window and a connected daemon; Resume also needs one that keeps the history
    /// (New Focus works with an older daemon).
    static func validate(_ item: NSMenuItem, keyWindow: NSWindow?, daemonConnected: Bool,
                         daemonKeepsHistory: Bool) -> Bool {
        guard layout(keyWindow: keyWindow) != nil, daemonConnected else { return false }
        return item.action == #selector(MainMenuActions.resumeConversation(_:)) ? daemonKeepsHistory : true
    }
}
