import AppKit

/// The sheet shown when a Markdown link's visible text names one place and its target another
/// (`[https://github.com/x](https://evil.example/x)`). Cancel is the default: Return and Escape both
/// cancel, so opening the target takes a deliberate click on Open.
enum LinkMismatchSheet {

    struct Prompt: Equatable {
        /// Why the operator is asked.
        enum Reason: Equatable {
            /// The text names a different place than the target.
            case textDiffers
            /// The target has a user name or password in front of its real host.
            case userinfo(realHost: String)
            /// The target is `localhost` or a numeric address.
            case localAddress
        }

        let visibleText: String
        let target: String
        var reason: Reason = .textDiffers

        /// Every string is shown through `TranscriptLinkPolicy.displayText`, so a bidi override, an
        /// invisible character or a line separator in the text cannot reorder the rest of the message or
        /// start a line of its own; the target has a line of its own and is the last thing said. The text the
        /// agent wrote is cut at `TranscriptLinkPolicy.maxShownTextLength` characters (`shownText`); the
        /// target and the host are never cut.
        var message: String {
            let text = TranscriptLinkPolicy.shownText(visibleText)
            let place = TranscriptLinkPolicy.displayText(target)
            switch reason {
            case .textDiffers:
                return "The link text says \(text)\nbut opens\n\(place)"
            case .userinfo(let realHost):
                return "The address starts with a name before the real site, \(TranscriptLinkPolicy.displayText(realHost)).\n"
                    + "The link text says \(text)\nbut opens\n\(place)"
            case .localAddress:
                return "This link goes to an address on this computer or a numeric address\n\(place)"
            }
        }

        /// The host in full (for a non-ASCII host, its `xn--` form beside it); nil when the target has none.
        var hostLine: String? {
            TranscriptLinkPolicy.hostNote(forTarget: target).map { "Host: " + TranscriptLinkPolicy.displayText($0) }
        }
    }

    static let cancelTitle = "Cancel"
    static let openTitle = "Open"

    /// Cancel first (the default button, Return), Open second. Escape cancels too (the button is
    /// titled Cancel, which AppKit binds Escape to).
    static func makeAlert(for prompt: Prompt) -> NSAlert {
        let alert = NSAlert()
        alert.alertStyle = .warning
        alert.messageText = prompt.message
        alert.informativeText = [prompt.hostLine, "Open it only if you trust the address it goes to."]
            .compactMap { $0 }.joined(separator: "\n")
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
            decide(opened, pressEvent(NSApp.currentEvent, on: openButton), openButton)
        }
    }

    /// The event behind a press of `button`, or nil when it is not one. The alert's buttons are AppKit's, so
    /// they cannot tell an Accessibility press from a click: `NSApp.currentEvent` is then the last real event of
    /// the app, which may be a person's click elsewhere in the sheet a moment ago. A mouse event counts only when
    /// it is on the button; a key event only when it is Space and the button has the keyboard. Anything else is nil: the
    /// gate allows that only while VoiceOver is on.
    static func pressEvent(_ event: NSEvent?, on button: NSButton?) -> NSEvent? {
        guard let event, let button, button.window != nil else { return nil }
        if event.isMouse {
            let point = button.convert(event.locationInWindow, from: nil)
            return button.bounds.contains(point) ? event : nil
        }
        let isSpace = event.type == .keyDown && !event.isARepeat && event.keyCode == 49
        return isSpace && button.window?.firstResponder === button ? event : nil
    }
}
