import AppKit

/// A rounded field that records a key combination. While recording it takes every key event, in both
/// `performKeyEquivalent` and `keyDown`, so a combination already bound in the menus is captured, not fired.
final class ShortcutRecorderView: NSView {
    private(set) var isRecording = false
    var shortcut: KeyShortcut? { didSet { refresh() } }
    var onCapture: ((KeyShortcut) -> Void)?

    private let label = NSTextField(labelWithString: "")
    private var heldModifiers: NSEvent.ModifierFlags = []

    override init(frame: NSRect) {
        super.init(frame: frame)
        wantsLayer = true
        layer?.cornerRadius = 6
        layer?.borderWidth = 1
        label.alignment = .center
        label.translatesAutoresizingMaskIntoConstraints = false
        addSubview(label)
        NSLayoutConstraint.activate([
            label.centerXAnchor.constraint(equalTo: centerXAnchor),
            label.centerYAnchor.constraint(equalTo: centerYAnchor),
            label.leadingAnchor.constraint(greaterThanOrEqualTo: leadingAnchor, constant: 8),
            widthAnchor.constraint(equalToConstant: 160),
            heightAnchor.constraint(equalToConstant: 26),
        ])
        setAccessibilityRole(.button)
        setAccessibilityLabel("Show Sidebar shortcut")
        refresh()
    }

    required init?(coder: NSCoder) { fatalError("init(coder:) is not supported") }

    override var acceptsFirstResponder: Bool { true }

    func beginRecording() {
        isRecording = true
        heldModifiers = []
        window?.makeFirstResponder(self)
        refresh()
    }

    func cancelRecording() {
        isRecording = false
        heldModifiers = []
        refresh()
    }

    override func mouseDown(with event: NSEvent) { beginRecording() }
    override func accessibilityPerformPress() -> Bool { beginRecording(); return true }

    override func resignFirstResponder() -> Bool {
        if isRecording { cancelRecording() }
        return super.resignFirstResponder()
    }

    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        guard isRecording else { return super.performKeyEquivalent(with: event) }
        handle(event)
        return true
    }

    override func keyDown(with event: NSEvent) {
        guard isRecording else { super.keyDown(with: event); return }
        handle(event)
    }

    override func flagsChanged(with event: NSEvent) {
        guard isRecording else { super.flagsChanged(with: event); return }
        heldModifiers = event.modifierFlags.intersection(KeyShortcut.relevantModifiers)
        refresh()
    }

    private func handle(_ event: NSEvent) {
        if event.keyCode == 53, event.modifierFlags.intersection(KeyShortcut.relevantModifiers).isEmpty {
            cancelRecording()
            return
        }
        guard let candidate = KeyShortcut(event: event) else { return }
        isRecording = false
        heldModifiers = []
        refresh()
        onCapture?(candidate)
    }

    private func refresh() {
        let text: String
        if isRecording {
            text = heldModifiers.isEmpty ? "Type shortcut…" : KeyShortcut.modifierGlyphs(heldModifiers)
        } else {
            text = shortcut?.displayString ?? "None"
        }
        label.stringValue = text
        setAccessibilityValue(shortcut?.displayString ?? "None")
        layer?.borderColor = (isRecording ? NSColor.controlAccentColor : NSColor.separatorColor).cgColor
        layer?.backgroundColor = NSColor.controlBackgroundColor.cgColor
    }
}
