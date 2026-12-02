import AppKit

/// The sheet shown when a Markdown link's visible text names one place and its target another
/// (`[https://github.com/x](https://evil.example/x)`). Cancel is the default: Return and Escape both
/// cancel, so opening the target takes a deliberate click on Open.
enum LinkMismatchSheet {

    struct Prompt: Equatable {
        let visibleText: String
        let target: String

        var message: String { "The link text says \(visibleText) but opens \(target)" }
    }

    static let cancelTitle = "Cancel"
    static let openTitle = "Open"

    /// Cancel first (the default button, Return), Open second. Escape cancels too (the button is
    /// titled Cancel, which AppKit binds Escape to).
    static func makeAlert(for prompt: Prompt) -> NSAlert {
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = prompt.message
        alert.informativeText = "Open it only if you trust the address it goes to."
        let cancel = alert.addButton(withTitle: cancelTitle)
        cancel.keyEquivalent = "\r"
        let open = alert.addButton(withTitle: openTitle)
        open.keyEquivalent = ""
        return alert
    }

    /// Show the sheet on `window`. `decide` runs once: `open` is true only for the Open button, with
    /// the event that pressed it and the button, for the caller's human-gesture check.
    static func present(_ prompt: Prompt, on window: NSWindow,
                        decide: @escaping (_ open: Bool, _ event: NSEvent?, _ control: NSView?) -> Void) {
        let alert = makeAlert(for: prompt)
        let openButton = alert.buttons.last
        alert.beginSheetModal(for: window) { response in
            // The Open button is the second one: `.alertSecondButtonReturn`.
            let opened = response == .alertSecondButtonReturn
            decide(opened, NSApp.currentEvent, openButton)
        }
    }
}
