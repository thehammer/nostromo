import AppKit

/// Settings is an auxiliary panel, not a `NostromoWindow` (whose close quits the app): it opens over a
/// full-screen main window on that display without switching Spaces, and never becomes main.
final class SettingsPanel: NSPanel {
    var keyboardRecorder: ShortcutRecorderView?

    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { false }

    /// ⌘W closes the panel (the app has no File ▸ Close), except while the recorder is capturing keys.
    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        let mods = event.modifierFlags.intersection(KeyShortcut.relevantModifiers)
        if mods == .command, event.charactersIgnoringModifiers == "w", keyboardRecorder?.isRecording != true {
            close()
            return true
        }
        return super.performKeyEquivalent(with: event)
    }
}

final class SettingsWindowController {
    static let shared = SettingsWindowController()

    private(set) lazy var panel: SettingsPanel = makePanel()

    /// The Settings sections, in order. Slice 2 appends Appearance here.
    static func makeSections() -> [NSTabViewItem] {
        let keyboard = NSTabViewItem(viewController: KeyboardSettingsViewController())
        keyboard.label = "Keyboard"
        keyboard.image = NSImage(systemSymbolName: "keyboard", accessibilityDescription: "Keyboard")
        return [keyboard]
    }

    /// Centres the panel on the display the operator is on and brings it forward. No app activation:
    /// the panel is `.fullScreenAuxiliary`, so it opens over a full-screen window without a Space switch.
    func show(over keyWindow: NSWindow?) {
        let panel = self.panel
        if let visible = (keyWindow?.screen ?? NSScreen.main)?.visibleFrame {
            var frame = panel.frame
            frame.origin = NSPoint(x: visible.midX - frame.width / 2, y: visible.midY - frame.height / 2)
            panel.setFrame(frame, display: false)
        }
        ActivationAudit.note("settings:open")
        panel.makeKeyAndOrderFront(nil)
    }

    private func makePanel() -> SettingsPanel {
        let tabs = NSTabViewController()
        tabs.tabStyle = .toolbar
        for item in Self.makeSections() { tabs.addTabViewItem(item) }
        let panel = SettingsPanel(contentRect: NSRect(x: 0, y: 0, width: 520, height: 220),
                                  styleMask: [.titled, .closable], backing: .buffered, defer: true)
        panel.toolbarStyle = .preference
        panel.isFloatingPanel = false
        panel.hidesOnDeactivate = false
        panel.isReleasedWhenClosed = false
        panel.animationBehavior = .none
        panel.collectionBehavior = [.fullScreenAuxiliary]
        panel.appearance = NSAppearance(named: .darkAqua)
        panel.isRestorable = false
        panel.tabbingMode = .disallowed
        panel.title = "Settings"
        panel.contentViewController = tabs
        panel.keyboardRecorder = (tabs.tabViewItems.first?.viewController as? KeyboardSettingsViewController)?.recorder
        return panel
    }
}
