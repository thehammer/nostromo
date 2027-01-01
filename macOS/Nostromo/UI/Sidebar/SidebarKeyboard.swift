import AppKit

// The sidebar's keyboard rules with no views in them. (docs/prds/sidebar-appearance.md, "Keyboard".)

/// What a key does while the focus list holds the keyboard.
enum SidebarListKey: Equatable {
    case up, down, commit, escape
    /// ⌥⌘↑ / ⌥⌘↓: move the highlighted focus.
    case moveUp, moveDown
    /// Every other key: consumed, so it never reaches the pane behind the list.
    case swallow
}

enum SidebarShortcutAction: Equatable {
    case openAndEngage
    case engage
    case escape
}

/// Where the keyboard goes after the operator switches focus by a row click or Return.
enum KeyboardPlacement: Equatable {
    case saved, keepCurrent, replInput, firstTerminal, none
}

extension NSView {
    /// Whether the keyboard may be put back in this view: in a window, takes the keyboard, and on screen
    /// (a pane on a deselected tab is hidden and still accepts it).
    var canTakeRestoredKeyboard: Bool {
        window != nil && acceptsFirstResponder && !isHiddenOrHasHiddenAncestor
    }
}

/// A terminal pane that can take the keyboard. A protocol because the test bundle cannot link SwiftTerm
/// (`TerminalPaneHostView` conforms in its own file).
protocol TerminalKeyboardTarget: NSView {
    func focusTerminal()
}

enum SidebarKeyboard {
    /// ⌘, ⌥ or ⌃ held makes any key a swallowed one, except ⌥⌘↑ / ⌥⌘↓ (exactly those two of the four
    /// modifiers), which reorder. Shift alone does not change an arrow, but Shift-Return and Shift-Esc are
    /// not Return and Esc. Arrows may auto-repeat; a repeat of Return or Esc never acts.
    static func classify(keyCode: UInt16, modifiers: NSEvent.ModifierFlags, isRepeat: Bool = false) -> SidebarListKey {
        let relevant = modifiers.intersection(.deviceIndependentFlagsMask)
        if !relevant.isDisjoint(with: [.command, .option, .control]) {
            guard relevant.intersection([.command, .option, .control, .shift]) == [.command, .option] else { return .swallow }
            switch keyCode {
            case 126: return .moveUp
            case 125: return .moveDown
            default: return .swallow
            }
        }
        switch keyCode {
        case 126: return .up
        case 125: return .down
        case 36, 76: return isRepeat || relevant.contains(.shift) ? .swallow : .commit
        case 53: return isRepeat || relevant.contains(.shift) ? .swallow : .escape
        default: return .swallow
        }
    }

    /// Return and keypad Enter: the keys whose auto-repeat must not follow a commit into the new pane.
    static func isCommitKeyCode(_ keyCode: UInt16) -> Bool { keyCode == 36 || keyCode == 76 }

    /// The shortcut (⌘;): from collapsed it opens and takes the keyboard; open, it takes the keyboard;
    /// with the list holding the keyboard it is an Esc.
    static func onShortcut(state: SidebarState, listHasKeyboard: Bool) -> SidebarShortcutAction {
        if !state.isOpen { return .openAndEngage }
        return listHasKeyboard ? .escape : .engage
    }

    /// The first usable of: the focus's saved responder; what the new content already placed (Teri);
    /// the first message input; the first terminal; nothing.
    static func choose(savedIsUsable: Bool, currentIsInsideNewContent: Bool,
                       hasReplInput: Bool, hasTerminal: Bool) -> KeyboardPlacement {
        if savedIsUsable { return .saved }
        if currentIsInsideNewContent { return .keepCurrent }
        if hasReplInput { return .replInput }
        if hasTerminal { return .firstTerminal }
        return .none
    }
}

/// The focus rows' ids in display order (headers are not in it) and a clamped cursor over them.
struct SidebarListNavigator: Equatable {
    let ids: [String]

    init(ids: [String]) { self.ids = ids }

    func index(of id: String) -> Int? { ids.firstIndex(of: id) }

    /// The active focus's row, else the first row; nil for an empty list.
    func start(activeId: String?) -> Int? {
        guard !ids.isEmpty else { return nil }
        if let activeId, let index = ids.firstIndex(of: activeId) { return index }
        return 0
    }

    /// Moves by `delta`, stopping at the ends.
    func move(_ index: Int, by delta: Int) -> Int {
        guard !ids.isEmpty else { return index }
        return min(max(index + delta, 0), ids.count - 1)
    }
}
