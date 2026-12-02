import XCTest
import AppKit

// ⌘; (View > Show Sidebar) must work whatever holds the keyboard. AppKit offers a key-equivalent keyDown to
// the key window's views, first responder first, and only then to the main menu. So a view that
// claims ⌘; in `performKeyEquivalent` would swallow the shortcut: a text view being typed in, a read-only
// text view holding a selection, a terminal.
//
// The real terminal view (`NostromoTerminalView`) links SwiftTerm, which this test bundle does not, so it
// cannot be built here.
//
// Checked in SwiftTerm v1.18.0 (the version Package.resolved pins, revision 7691f85b), by searching the
// package's `Sources` for `performKeyEquivalent`: there are no matches anywhere, so neither
// `Sources/SwiftTerm/Mac/MacTerminalView.swift` (`TerminalView`) nor any other file overrides it. It handles
// keys in `keyDown`/`flagsChanged` only. No ⌘ combination is claimed there, ⌘; included. What is checked for it is the nearest seam: neither it nor its pane host overrides
// `performKeyEquivalent` (SwiftTerm's `TerminalView` does not either: see below), so a ⌘ key falls through to the menu.

final class ShowSidebarShortcutReachTests: XCTestCase {

    private var windows: [NSWindow] = []

    override func tearDown() {
        for w in windows { w.orderOut(nil); w.contentView = nil }
        windows = []
        super.tearDown()
    }

    private func commandSemicolon(windowNumber: Int = 0) throws -> NSEvent {
        try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [.command], timestamp: 0,
                                       windowNumber: windowNumber, context: nil, characters: ";",
                                       charactersIgnoringModifiers: ";", isARepeat: false, keyCode: 41))
    }

    /// A window with `view` in it as the first responder.
    private func hold(_ view: NSView) -> NSWindow {
        _ = NSApplication.shared
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 600, height: 400),
                              styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.alphaValue = 0
        view.frame = NSRect(x: 10, y: 10, width: 300, height: 100)
        window.contentView?.addSubview(view)
        window.orderFront(nil)
        windows.append(window)
        XCTAssertTrue(window.makeFirstResponder(view), "precondition: the view holds the keyboard")
        return window
    }

    // MARK: Views that hold the keyboard do not claim ⌘;

    func testAnEditableTextViewDoesNotClaimCommandSemicolon() throws {
        let textView = NSTextView()
        textView.isEditable = true
        textView.string = "half-typed message"
        let window = hold(textView)

        XCTAssertFalse(textView.performKeyEquivalent(with: try commandSemicolon(windowNumber: window.windowNumber)))
        XCTAssertEqual(textView.string, "half-typed message")
    }

    func testANonEditableTextViewDoesNotClaimCommandSemicolon() throws {
        let textView = NSTextView()
        textView.isEditable = false
        textView.isSelectable = true
        textView.string = "a transcript"
        let window = hold(textView)

        XCTAssertFalse(textView.performKeyEquivalent(with: try commandSemicolon(windowNumber: window.windowNumber)))
    }

    // MARK: The terminal (nearest seam: its source)

    private func code(ofRepoFile relativePath: String, file: StaticString = #filePath) throws -> String {
        let macOSDir = URL(fileURLWithPath: "\(file)").deletingLastPathComponent().deletingLastPathComponent()
        let url = macOSDir.appendingPathComponent(relativePath)
        let text = try String(contentsOf: url, encoding: .utf8)
        return text.split(separator: "\n", omittingEmptySubsequences: false)
            .filter { !$0.trimmingCharacters(in: .whitespaces).hasPrefix("//") }
            .joined(separator: "\n")
    }

    func testTheTerminalViewAndItsPaneHostNeverOverrideKeyEquivalentHandling() throws {
        for path in ["Nostromo/UI/Terminal/NostromoTerminalView.swift", "Nostromo/UI/Terminal/TerminalPaneHostView.swift"] {
            let source = try code(ofRepoFile: path)
            XCTAssertFalse(source.isEmpty, "\(path) was found")
            XCTAssertFalse(source.contains("performKeyEquivalent"),
                           "\(path) overrides performKeyEquivalent: it could claim ⌘; before the menu sees it")
        }
    }

    // MARK: The menu item

    private func allItems(_ menu: NSMenu) -> [NSMenuItem] {
        menu.items.flatMap { item -> [NSMenuItem] in [item] + (item.submenu.map(allItems) ?? []) }
    }

    func testShowSidebarIsCommandSemicolonInTheMainMenu() throws {
        let items = allItems(MainMenu.make(target: nil))
        let show = try XCTUnwrap(items.first { $0.identifier == SidebarMenu.showSidebarIdentifier })
        XCTAssertEqual(show.keyEquivalent, ";")
        XCTAssertEqual(show.keyEquivalentModifierMask.intersection(.deviceIndependentFlagsMask), [.command])
    }

    func testNoOtherMainMenuItemUsesCommandSemicolon() {
        let items = allItems(MainMenu.make(target: nil))
        let claimants = items.filter {
            $0.keyEquivalent == ";" && $0.keyEquivalentModifierMask.intersection(.deviceIndependentFlagsMask) == [.command]
        }
        XCTAssertEqual(claimants.map(\.title), [SidebarMenu.showSidebarTitle], "only Show Sidebar answers ⌘;")
    }

    func testTheMenuItemMatchesTheKeyEventTheseTestsSend() throws {
        let event = try commandSemicolon()
        XCTAssertEqual(event.charactersIgnoringModifiers, SidebarMenu.defaultKeyEquivalent)
        XCTAssertEqual(event.modifierFlags.intersection(.deviceIndependentFlagsMask), SidebarMenu.defaultModifiers)
    }
}
