import AppKit

/// One keyboard shortcut that is NOT a main-menu item (menu items are read live from the menu).
struct CatalogShortcut {
    /// Where it works: "In the composer", "On an approval card", …
    let context: String
    let keys: KeyShortcut
    /// A short plain description of what the keys do.
    let detail: String
    /// File names (under `macOS/Nostromo`) that handle these keys. The source scan checks every
    /// key-handling file is named here or in `ShortcutCatalog.allowlist`.
    let sources: [String]
    /// The menu item this deliberately shadows while its context holds the keyboard (title), if any.
    let shadows: String?
}

/// The registry of keyboard shortcuts handled in code rather than by a menu item. The Keyboard
/// Shortcuts sheet lists these next to the live menu. Add an entry when you add a key handler;
/// `ShortcutSourceScanTests` fails when a key-handling file is in neither `entries` nor `allowlist`.
/// See docs/keyboard-shortcuts.md.
enum ShortcutCatalog {

    private static func arrow(_ code: Int) -> String { String(UnicodeScalar(code)!) }
    private static let up = arrow(NSUpArrowFunctionKey)
    private static let down = arrow(NSDownArrowFunctionKey)
    private static let left = arrow(NSLeftArrowFunctionKey)
    private static let right = arrow(NSRightArrowFunctionKey)
    private static let ret = "\r", esc = "\u{1b}", tab = "\t", space = " ", delete = "\u{7f}"
    private static let cmd = NSEvent.ModifierFlags.command
    private static let shift = NSEvent.ModifierFlags.shift
    private static let option = NSEvent.ModifierFlags.option

    private static func entry(_ context: String, _ key: String, _ mods: NSEvent.ModifierFlags = [], _ detail: String,
                              _ sources: String..., shadows: String? = nil) -> CatalogShortcut {
        CatalogShortcut(context: context, keys: KeyShortcut(key: key, modifiers: mods.rawValue), detail: detail,
                        sources: sources, shadows: shadows)
    }

    static let entries: [CatalogShortcut] = {
        let sidebar = "In the sidebar list"
        let sidebarDrag = "While dragging in the sidebar"
        let composer = "In the composer"
        let slash = "In the slash-command picker"
        let card = "On an approval card"
        let teri = "In the Teri focus"
        let standup = "In the Stand-up tab's report"
        let standupTab = "In the Stand-up tab"
        let standupScope = "Works while the Stand-up tab is selected and the keyboard is not in a text field."
        let prs = "In My PRs"
        let newFocus = "In the New Focus sheet"
        let staging = "In the staged-commands drawer"
        let model = "In the model picker"
        let background = "In the Background activity popover"
        var list: [CatalogShortcut] = [
            entry(sidebar, up, [], "Highlight the previous focus", "SidebarListKeyView.swift", "SidebarKeyboard.swift"),
            entry(sidebar, down, [], "Highlight the next focus", "SidebarListKeyView.swift", "SidebarKeyboard.swift"),
            entry(sidebar, ret, [], "Open the highlighted focus", "SidebarListKeyView.swift", "SidebarKeyboard.swift"),
            entry(sidebar, esc, [], "Give the keyboard back to where it was", "SidebarListKeyView.swift", "SidebarKeyboard.swift"),
            entry(sidebarDrag, esc, [], "Cancel the drag", "SidebarDragController.swift"),

            entry(composer, ret, [], "Send the message", "ReplInputBar.swift"),
            entry(composer, ret, shift, "Insert a new line", "ReplInputBar.swift"),
            entry(composer, up, [], "Recall an earlier message (at the first line)", "ReplInputBar.swift"),
            entry(composer, down, [], "Move forward through recalled messages (at the last line)", "ReplInputBar.swift"),
            entry(composer, ".", cmd, "Stop the running turn", "ReplInputBar.swift"),
            entry(slash, up, [], "Previous command", "ReplInputBar.swift"),
            entry(slash, down, [], "Next command", "ReplInputBar.swift"),
            entry(slash, tab, [], "Complete the selected command", "ReplInputBar.swift"),
            entry(slash, ret, [], "Complete the selected command (never sends)", "ReplInputBar.swift"),
            entry(slash, esc, [], "Close the picker", "ReplInputBar.swift"),

            entry(card, esc, [], "Return to the composer without answering", "ApprovalCardView.swift"),
            entry(card, up, [], "Previous option (← does too)", "ApprovalQuestionFormView.swift"),
            entry(card, down, [], "Next option (→ does too)", "ApprovalQuestionFormView.swift"),

            entry(teri, "r", cmd, "Refresh the current tab", "TeriSurfaceView.swift"),
            entry(teri, "f", cmd, "Search the current tab", "TeriSurfaceView.swift", shadows: "Find…"),
            entry(teri, "o", cmd, "Open the selected item", "TeriSurfaceView.swift"),
            entry(teri, "s", [cmd, shift], "Send the selected item to an agent", "TeriSurfaceView.swift"),
            entry(teri, ret, cmd, "Go to where the selected pick was sent", "TeriPicksTab.swift"),

            entry(standup, up, [], "Previous row", "TeriStandupTab.swift"),
            entry(standup, down, [], "Next row", "TeriStandupTab.swift"),
            entry(standup, right, [], "Expand the row (again: go to its first child)", "TeriStandupTab.swift"),
            entry(standup, left, [], "Collapse the row (again: go to its parent)", "TeriStandupTab.swift"),
            entry(standup, ret, [], "Expand or collapse the row", "TeriStandupTab.swift"),
            entry(standup, space, [], "Expand or collapse the row (Return does too)", "TeriStandupTab.swift"),
            entry(standup, right, cmd, "Expand the selected row", "TeriStandupTab.swift"),
            entry(standup, left, cmd, "Collapse the selected row", "TeriStandupTab.swift"),
            entry(standup, right, [cmd, option], "Expand all, including every item's details", "TeriStandupTab.swift",
                  shadows: TranscriptViewMenu.allActivityTitle),
            entry(standup, left, [cmd, option], "Collapse all (sections open, items closed)", "TeriStandupTab.swift",
                  shadows: TranscriptViewMenu.focusTitle),
            entry(standupTab, "[", cmd, "Show the previous (older) day's report. \(standupScope)", "TeriStandupTab.swift"),
            entry(standupTab, "]", cmd, "Show the next (newer) day's report. \(standupScope)", "TeriStandupTab.swift"),
            entry(standupTab, "+", cmd, "Larger text. \(standupScope)", "TeriStandupTab.swift"),
            entry(standupTab, "=", cmd, "Larger text (⌘+ does too). \(standupScope)", "TeriStandupTab.swift"),
            entry(standupTab, "-", cmd, "Smaller text. \(standupScope)", "TeriStandupTab.swift"),
            entry(standupTab, "c", cmd, "Copy Item / Section: the selected row, in the report's copy format. \(standupScope)",
                  "TeriStandupTab.swift",
                  shadows: "Copy"),

            entry(prs, "o", cmd, "Open the selected PR on GitHub", "AuthoredPrsOverviewView.swift"),
            entry(prs, "r", cmd, "Refresh now", "AuthoredPrsOverviewView.swift"),
            entry(prs, ret, [], "Open the selected row's preview, picker or sheet", "AuthoredPrsOverviewView.swift"),

            entry(newFocus, "1", cmd, "New tab", "CreateFocusSheet.swift"),
            entry(newFocus, "2", cmd, "Resume tab", "CreateFocusSheet.swift"),
            entry(newFocus, "r", cmd, "Rename the selected conversation (Resume tab)", "CreateFocusSheet.swift"),
            entry(newFocus, delete, cmd, "Remove the selected conversation (Resume tab)", "CreateFocusSheet.swift"),

            entry(staging, up, [], "Select the previous staged command", "StagingDrawerView.swift"),
            entry(staging, down, [], "Select the next staged command", "StagingDrawerView.swift"),
            entry(staging, tab, [], "Select the next staged command", "StagingDrawerView.swift"),
            entry(staging, tab, shift, "Select the previous staged command", "StagingDrawerView.swift"),
            entry(staging, space, [], "Insert the selected command into the terminal", "StagingDrawerView.swift"),
            entry(staging, esc, [], "Give the keyboard back to the terminal", "StagingDrawerView.swift"),

            entry(model, up, [], "Previous row", "ModelPopover.swift"),
            entry(model, down, [], "Next row", "ModelPopover.swift"),
            entry(model, tab, [], "Switch section", "ModelPopover.swift"),
            entry(model, ret, [], "Choose the focused row", "ModelPopover.swift"),
            entry(model, esc, [], "Close the picker", "ModelPopover.swift"),

            entry(background, up, [], "Previous task", "BackgroundPopover.swift"),
            entry(background, down, [], "Next task", "BackgroundPopover.swift"),
            entry(background, left, [], "Collapse housekeeping tasks", "BackgroundPopover.swift"),
            entry(background, right, [], "Expand housekeeping tasks", "BackgroundPopover.swift"),
            entry(background, ret, [], "Open the selected task", "BackgroundPopover.swift"),
            entry(background, ".", cmd, "Stop the selected task (two steps)", "BackgroundPopover.swift", "TaskStopButton.swift"),
            entry(background, esc, [], "Close the popover", "BackgroundPopover.swift"),

            entry("In a background task window", esc, [], "Close the window", "TaskWindowController.swift"),
            entry("In a background task window", ".", cmd, "Stop the task (two steps)", "TaskWindowController.swift"),
            entry("On a tool call", space, [], "Expand or collapse (Return does too)", "ToolGroupView.swift"),
            entry("On a tool call", right, [], "Expand", "ToolGroupView.swift"),
            entry("On a tool call", left, [], "Collapse", "ToolGroupView.swift"),
            entry("On a tool call", up, [], "Previous tool call", "ToolGroupView.swift"),
            entry("On a tool call", down, [], "Next tool call", "ToolGroupView.swift"),
            entry("On a command record", space, [], "Expand or collapse (Return does too)", "LocalCommandRecordView.swift"),
            entry("On a wake marker", space, [], "Open it (Return does too)", "WakeMarkerView.swift"),
            entry("On a queued message", delete, [], "Remove it (Forward Delete does too)", "QueuedMessagesView.swift"),
            entry("On a queued message", ret, [], "Edit it (Space does too)", "QueuedMessagesView.swift"),
            entry("On a review pane tab", space, [], "Select the tab (Return does too)", "ReviewSidePaneView.swift"),
            entry("On a review pane tab", left, [], "Focus the previous tab", "ReviewSidePaneView.swift"),
            entry("On a review pane tab", right, [], "Focus the next tab", "ReviewSidePaneView.swift"),
            entry("On a review pane tab", delete, [], "Close the tab (Forward Delete does too)", "ReviewSidePaneView.swift"),
            entry("In a tracker item editor", ret, cmd, "Save the item", "TrackerItemEditing.swift"),
            entry("In a tracker item editor", esc, [], "Cancel the edit", "TrackerItemEditing.swift"),
            entry("In the Send to Agent sheet", ret, cmd, "Start", "SendToAgentSheet.swift"),
            entry("In the Send to Agent sheet", esc, [], "Cancel", "SendToAgentSheet.swift"),
            entry("In the Run Command sheet", ret, cmd, "Run the command", "RunCommandSheet.swift"),
            entry("In the Run Command sheet", esc, [], "Cancel", "RunCommandSheet.swift"),
            entry("On an offered command", ret, [], "Review it in the Run Command sheet (Space does too)",
                  "CommandOfferCardView.swift"),
            entry("On an offered command", ret, .control, "Run it now (when it is shown in full)",
                  "CommandOfferCardView.swift"),
            entry("On an offered command", "c", cmd, "Copy the command", "CommandOfferCardView.swift", shadows: "Copy"),
            entry("In a Fred email or event", "o", cmd, "Open it in Outlook, Gmail or Google Calendar", "FredDetailView.swift"),
            entry("In a Fred prompt editor", ret, [], "Confirm the prompt (⇧Return inserts a new line)", "FredDetailView.swift"),
            entry("In a Fred prompt editor", esc, [], "Cancel", "FredDetailView.swift"),
            entry("In the Fred Inbox or an open email", "a", [.control, .command], "Archive the message",
                  "FredSurfaceView.swift"),
            entry("On a revealed Archive action", esc, [], "Close it without archiving", "FredSurfaceView.swift"),
            entry("While Fred's Undo message is showing", "z", cmd, "Move the archived email back to the Inbox",
                  "FredSurfaceView.swift", shadows: "Undo"),
            entry("In the Settings window", "w", cmd, "Close the window", "SettingsWindowController.swift"),
            entry("In the Settings window", esc, [], "Close the window", "SettingsWindowController.swift"),
            entry("In the Approvals and Approval Rules windows", esc, [], "Close the window",
                  "ApprovalsWindowController.swift", "PersistedRulesView.swift"),
            entry("In message text with links", tab, [], "Focus the next link", "MarkdownCardView.swift"),
            entry("In message text with links", tab, shift, "Focus the previous link", "MarkdownCardView.swift"),
            entry("In message text with links", ret, [], "Open the focused link", "MarkdownCardView.swift"),
            entry("In a list or table", ret, [], "Open or choose the selected row",
                  "WorkListView.swift", "FredSurfaceView.swift", "McpPanel.swift"),
        ]
        // ⌘1…⌘6 in the Teri focus: one entry per tab, named from the tab itself.
        for (i, tab) in TeriTab.allCases.enumerated() {
            list.append(entry(teri, String(i + 1), cmd, "Show the \(tab.title) tab", "TeriSurfaceView.swift"))
        }
        return list
    }()

    private static let sheetButtons = "A sheet's default buttons: Return confirms and Esc cancels, the standard sheet keys"
    private static let activation = "Space or Return presses the focused button, as for any control; not a shortcut of its own"
    private static let menuReadLive = "Builds menu items; the Keyboard Shortcuts sheet reads them from the live menu"

    /// Key-handling files that are deliberately not catalogue entries, each with the reason.
    static let allowlist: [String: String] = [
        "MainMenu.swift": menuReadLive,
        "UI/Background/BackgroundShortcut.swift": menuReadLive,
        "UI/Model/ModelChip.swift": menuReadLive,
        "UI/Sidebar/SidebarMenu.swift": menuReadLive,
        "UI/TranscriptViewMenu.swift": menuReadLive,
        "AppControl/AppControlServer.swift": "Synthesises key events for app-control; binds no key",
        "NostromoWindow.swift": "Swallows Esc's full-screen exit and key repeats; binds no key",
        "Security/SyntheticInputGate.swift": "Compares synthetic events with real ones; binds no key",
        "UI/Settings/KeyShortcut.swift": "The key model and its display; binds no key",
        "UI/Settings/ShortcutRules.swift": "Judges which keys a user may bind; binds no key",
        "UI/Settings/ShortcutRecorderView.swift": "Records a key the person presses in Settings ▸ Keyboard; binds no key",
        "UI/Settings/KeyboardSettingsViewController.swift": sheetButtons,
        "UI/Views/FredSlackConnectSheet.swift": sheetButtons,
        "UI/Views/FredSlackTabView.swift": sheetButtons,
        "UI/Settings/ShortcutList.swift": "Reads menu key equivalents to list them and parses search text as keys; binds no key",
        "UI/Settings/KeyboardShortcutsSheet.swift": "This sheet: Esc and ⌘H close it, ↑/↓ move; listed under Help",
        "UI/Approvals/SessionRulesChip.swift": "Gesture bookkeeping for the chip's buttons: " + "Space and Return press them",
        "UI/Access/AccessChip.swift": activation,
        "UI/Background/TaskStopButton.swift": "Gesture bookkeeping for the stop button; ⌘. is catalogued with the popover",
        "UI/ReviewPane/ReviewWebViewFactory.swift": "Records the last key gesture for the web view; binds no key",
        "UI/ToolsOfflineBadge.swift": activation,
        "UI/Views/MotherQuotaStrip.swift": activation,
        "UI/DecisionSheet.swift": sheetButtons,
        "UI/RenameFocusSheet.swift": sheetButtons,
        "UI/NewFocus/ResumeTabView.swift": sheetButtons,
        "UI/Views/LinkMismatchSheet.swift": sheetButtons,
        "UI/Mother/AuthoredPrMergeViews.swift": sheetButtons,
        "UI/Mother/AuthoredPrHandoffViews.swift": sheetButtons + " (the pickers also take Return on a row)",
        "UI/Perri/PerriAutoModeSheet.swift": sheetButtons,
        "UI/Terminal/NewRemoteShellSheet.swift": sheetButtons,
        "UI/Terminal/PasteConfirmSheet.swift": sheetButtons,
        "UI/Terminal/RemoteShellConfirmSheet.swift": sheetButtons,
        "UI/Terminal/RemoteShellFailureSheet.swift": sheetButtons,
        "UI/EnvAccess/EnvTunnelConfirmSheet.swift": "Deny is the default button (Return) and Esc denies, the standard sheet keys; Open has no key equivalent and is mouse-only",
        "UI/EnvAccess/EnvPolicyView.swift": "Keep Current is the default button (Return) and Done the cancel button (Esc), the standard sheet keys; Load has no key equivalent",
        "UI/Terminal/StagingConfirmSheet.swift": sheetButtons,
        "UI/Views/MotherJobDetail.swift": "Esc presses Done on the Gates and review details sheet, the standard sheet key",
        "UI/Terminal/RunCommandGate.swift": "Gesture bookkeeping for the Run Command buttons (PersonPressButton): Space and Return press them; binds no key",
        "UI/Views/TranscriptLinkHandler.swift": "Decides whether a link activation was a person's (Return, Enter or Space on a focused link); binds no key",
        "UI/Terminal/RunCommandField.swift": "Runs the synthetic-input guard before typing; binds no key (Return inserts a newline)",
        "UI/DevicesWindow.swift": "The revoke confirmation's Cancel is the cancel button (Esc), the standard sheet key",
        "Setup/FirstRunWindow.swift": "The window's one prominent button (Start Nostromo, Try again, Pair a Phone) is the default button (Return), the standard window key",
        "UI/PairDeviceWindow.swift": "Done is the default button (Return) and Cancel the cancel button (Esc), the standard sheet keys",
        "UI/Tracker/TrackerPaneView.swift": "A key monitor that only counts a keystroke as pane activity (defers row updates); binds no key",
        "UI/Terminal/TerminalPaneHostView.swift": "A key monitor that only times keystrokes for latency stats; binds no key",
        "UI/Mother/PlanDocumentView.swift": "Esc closes a plan's find field, as in any find bar",
    ]
}
