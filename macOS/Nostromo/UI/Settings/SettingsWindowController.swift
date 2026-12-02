import AppKit

/// Settings is an auxiliary panel, not a `NostromoWindow` (whose close quits the app): it opens over a
/// full-screen main window on that display without switching Spaces, and never becomes main.
final class SettingsPanel: NSPanel {
    var keyboardRecorder: ShortcutRecorderView?

    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { false }

    /// Esc closes Settings; while recording it only cancels the recording.
    override func cancelOperation(_ sender: Any?) {
        if keyboardRecorder?.isRecording == true { keyboardRecorder?.cancelRecording() } else { close() }
    }

    override func keyDown(with event: NSEvent) {
        if event.keyCode == 53 { cancelOperation(nil) } else { super.keyDown(with: event) }
    }

    override func resignKey() {
        keyboardRecorder?.cancelRecording()
        super.resignKey()
    }

    override func close() {
        keyboardRecorder?.cancelRecording()
        super.close()
    }

    /// A click anywhere but the recorder ends a recording left open.
    override func sendEvent(_ event: NSEvent) {
        if event.type == .leftMouseDown, keyboardRecorder?.isRecording == true,
           !clickLandsOnRecorder(event) {
            keyboardRecorder?.cancelRecording()
        }
        super.sendEvent(event)
    }

    private func clickLandsOnRecorder(_ event: NSEvent) -> Bool {
        guard let recorder = keyboardRecorder, let content = contentView else { return false }
        let hit = content.hitTest(content.convert(event.locationInWindow, from: nil))
        return hit?.isDescendant(of: recorder) ?? false
    }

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
    /// the panel is `.fullScreenAuxiliary` (opens over a full-screen window) and `.moveToActiveSpace` (an existing
    /// panel comes to the Space the operator is in).
    func show(over keyWindow: NSWindow?) {
        show(in: (keyWindow?.screen ?? NSScreen.main)?.visibleFrame)
    }

    /// Where to put the panel's origin, or nil to leave it where it is: centred in `target` when the panel is
    /// hidden or on a different screen from it, nil when it is already visible there or there is no target.
    static func placement(isVisible: Bool, currentScreenFrame: NSRect?, target: NSRect?,
                          panelSize: NSSize) -> NSPoint? {
        guard let target, !isVisible || currentScreenFrame != target else { return nil }
        return NSPoint(x: target.midX - panelSize.width / 2, y: target.midY - panelSize.height / 2)
    }

    /// Centres in `target` (a screen's visible frame) only when the panel is hidden or sits on another
    /// screen; an already-visible panel on that screen keeps where the operator put it.
    func show(in target: NSRect?) {
        let panel = self.panel
        if let origin = Self.placement(isVisible: panel.isVisible, currentScreenFrame: panel.screen?.visibleFrame,
                                       target: target, panelSize: panel.frame.size) {
            var frame = panel.frame
            frame.origin = origin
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
        panel.collectionBehavior = [.fullScreenAuxiliary, .moveToActiveSpace]
        panel.appearance = NSAppearance(named: .darkAqua)
        panel.isRestorable = false
        panel.tabbingMode = .disallowed
        panel.title = "Settings"
        panel.contentViewController = tabs
        panel.keyboardRecorder = (tabs.tabViewItems.first?.viewController as? KeyboardSettingsViewController)?.recorder
        return panel
    }
}
