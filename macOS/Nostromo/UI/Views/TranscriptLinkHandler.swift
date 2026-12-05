import AppKit

/// What a click (or Return) on a link in the conversation does: the scheme allowlist, the
/// human-gesture gate, the deceptive-text sheet, then the open. One handler per text view; the
/// opener is injectable so tests never open a browser.
final class TranscriptLinkHandler {

    typealias Presenter = (_ prompt: LinkMismatchSheet.Prompt, _ window: NSWindow,
                           _ decide: @escaping (_ open: Bool, _ event: NSEvent?, _ control: NSView?) -> Void) -> Void

    /// Opens the link in the default browser or mail program.
    var opener: (URL) -> Void = { url in
        ActivationAudit.note("open-external-url:transcript-link")
        NSWorkspace.shared.open(url)
    }
    var presenter: Presenter = { prompt, window, decide in
        LinkMismatchSheet.present(prompt, on: window, decide: decide)
    }
    // Seams for `HumanGesture.permit`.
    var voiceOverEnabled: () -> Bool = { NSWorkspace.shared.isVoiceOverEnabled }
    var allowsSynthetic: () -> Bool = { SyntheticInputGate.allowsSynthetic }
    var now: () -> TimeInterval = { ProcessInfo.processInfo.systemUptime }

    /// Act on a link in `view`. `visibleText` is the link's own text and `readAs` that text with the
    /// characters touching it (nil when unknown); a link whose text is itself the address never mismatches. Always reports the click as
    /// handled so the text view never opens anything itself.
    ///
    /// `fromContextMenu`: the link was chosen from a context menu (Open Link), whose event is the menu's
    /// and not the card's window's: the gate takes it as a menu pick. Every other check stands, and the
    /// sheet still applies.
    @discardableResult
    func activate(link: Any, visibleText: String?, readAs: String? = nil, in view: NSView,
                  event: NSEvent? = NSApp.currentEvent, fromContextMenu: Bool = false) -> Bool {
        guard case .open(let url) = TranscriptLinkPolicy.disposition(forLink: link),
              isPerson(event, control: view, contextMenu: fromContextMenu) else { return true }
        // Asked first: a user name before the host; the link's own text, then the text read around it,
        // naming another place; a local or numeric address.
        let target = url.absoluteString
        let said = [visibleText, readAs].compactMap { $0 }.first {
            TranscriptLinkPolicy.mismatch(visibleText: $0, target: target)
        }
        let reason: LinkMismatchSheet.Prompt.Reason?
        if let realHost = TranscriptLinkPolicy.userinfoHost(inTarget: target) {
            reason = .userinfo(realHost: realHost)
        } else if said != nil {
            reason = .textDiffers
        } else if TranscriptLinkPolicy.isLocalOrIPLiteral(target: target) {
            reason = .localAddress
        } else {
            reason = nil
        }
        if let reason {
            // No window to hang the sheet on: nothing opens.
            guard let window = view.window else { return true }
            let prompt = LinkMismatchSheet.Prompt(visibleText: said ?? visibleText ?? target, target: target, reason: reason)
            presenter(prompt, window) { [weak self, weak view] open, decidingEvent, control in
                guard open, let self, let gateControl = control ?? view,
                      self.isPerson(decidingEvent, control: gateControl) else { return }
                self.opener(url)
            }
            return true
        }
        opener(url)
        return true
    }

    /// The link under `index` in `storage`, its own text, and the text read around it: the `.link` run
    /// plus any non-space characters touching it, so a URL written across two adjacent links, or a link
    /// followed directly by more of an address, is read whole.
    static func link(in storage: NSAttributedString, at index: Int) -> (value: Any, text: String, readAs: String)? {
        guard index >= 0, index < storage.length else { return nil }
        var range = NSRange(location: 0, length: 0)
        guard let value = storage.attribute(.link, at: index, longestEffectiveRange: &range,
                                            in: NSRange(location: 0, length: storage.length)) else { return nil }
        let text = storage.string as NSString
        func isSpace(_ unit: unichar) -> Bool {
            Unicode.Scalar(unit).map { CharacterSet.whitespacesAndNewlines.contains($0) } ?? false
        }
        // Read no further than a label can be (`maxClaimTextLength`) each way: a longer read-around is already
        // "not a label" to the policy, and a click walks a bounded stretch, not a whole wall of characters.
        let reach = TranscriptLinkPolicy.maxClaimTextLength + 1
        var start = range.location
        var end = NSMaxRange(range)
        while start > 0, range.location - start < reach, !isSpace(text.character(at: start - 1)) { start -= 1 }
        while end < text.length, end - NSMaxRange(range) < reach, !isSpace(text.character(at: end)) { end += 1 }
        return (value, text.substring(with: range), text.substring(with: NSRange(location: start, length: end - start)))
    }

    /// The event behind a link activation AppKit reported at `charIndex` of `textView`. An Accessibility press on
    /// a link reaches the same delegate call as a click, with `NSApp.currentEvent` being the last real event of
    /// the app (a person's click elsewhere in the window a moment ago). A mouse event counts only when it is on
    /// that link; one that is not is nil, which the gate allows only while VoiceOver is on. A key event counts only
    /// when it is Return, Enter or Space and the text view has the keyboard.
    static func clickEvent(_ event: NSEvent?, atCharacter charIndex: Int, in textView: NSTextView) -> NSEvent? {
        guard let event else { return nil }
        guard event.isMouse else {
            let activates = event.type == .keyDown && [36, 76, 49].contains(event.keyCode)
            return activates && textView.window?.firstResponder === textView ? event : nil
        }
        guard let storage = textView.textStorage, charIndex >= 0, charIndex < storage.length else { return nil }
        var range = NSRange(location: 0, length: 0)
        guard storage.attribute(.link, at: charIndex, longestEffectiveRange: &range,
                                in: NSRange(location: 0, length: storage.length)) != nil else { return nil }
        let point = textView.convert(event.locationInWindow, from: nil)
        // An insertion point on a link's far edge belongs to the link's last character.
        let index = textView.characterIndexForInsertion(at: point)
        return index >= range.location && index <= NSMaxRange(range) ? event : nil
    }

    private func isPerson(_ event: NSEvent?, control: NSView, contextMenu: Bool = false) -> Bool {
        if case .human = HumanGesture.permit(event, control: control, menuSelection: contextMenu,
                                             contextMenuPick: contextMenu, voiceOverEnabled: voiceOverEnabled,
                                             allowsSynthetic: allowsSynthetic, now: now) { return true }
        return false
    }
}
