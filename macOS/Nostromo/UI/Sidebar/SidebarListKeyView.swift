import AppKit

/// An invisible view that is the window's first responder while the sidebar list "holds the keyboard".
/// It takes the keys the list uses and swallows the rest, so nothing reaches the pane behind it.
/// Tab and Keyboard navigation never land on it: it is only ever made first responder by the controller.
final class SidebarListKeyView: NSView {

    var isEngaged = false
    var onMove: ((Int) -> Void)?
    /// ⌥⌘↑ (-1) or ⌥⌘↓ (1): move the highlighted focus.
    var onReorder: ((Int) -> Void)?
    /// Return or Enter, with the key code (the controller silences that key's auto-repeat).
    var onCommit: ((UInt16) -> Void)?
    var onEscape: (() -> Void)?
    /// The keyboard left while engaged (a click in a pane, a sheet, the window resigning key).
    var onLostKeyboard: (() -> Void)?

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        focusRingType = .none
        setAccessibilityElement(false)
    }

    required init?(coder: NSCoder) { fatalError() }

    override var acceptsFirstResponder: Bool { isEngaged }
    override var canBecomeKeyView: Bool { false }

    override func keyDown(with event: NSEvent) {
        switch SidebarKeyboard.classify(keyCode: event.keyCode, modifiers: event.modifierFlags,
                                           isRepeat: event.isARepeat) {
        case .up: onMove?(-1)
        case .down: onMove?(1)
        case .moveUp: onReorder?(-1)
        case .moveDown: onReorder?(1)
        case .commit: onCommit?(event.keyCode)
        case .escape: onEscape?()
        case .swallow: break
        }
    }

    override func cancelOperation(_ sender: Any?) { onEscape?() }
    override func insertText(_ insertString: Any) {}
    override func doCommand(by selector: Selector) {}

    override func resignFirstResponder() -> Bool {
        if isEngaged { onLostKeyboard?() }
        return true
    }
}
