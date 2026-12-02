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

    /// Act on a link in `view`. `visibleText` is the text the reader saw (nil when unknown); for a
    /// link whose text is itself the address it can never mismatch. Always reports the click as
    /// handled so the text view never opens anything itself.
    @discardableResult
    func activate(link: Any, visibleText: String?, in view: NSView, event: NSEvent? = NSApp.currentEvent) -> Bool {
        guard case .open(let url) = TranscriptLinkPolicy.disposition(forLink: link),
              isPerson(event, control: view) else { return true }
        if let visibleText,
           TranscriptLinkPolicy.mismatch(visibleText: visibleText, target: url.absoluteString) {
            // No window to hang the sheet on: nothing opens.
            guard let window = view.window else { return true }
            let prompt = LinkMismatchSheet.Prompt(visibleText: visibleText, target: url.absoluteString)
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

    /// The attribute-run text under `index` in `storage` that carries `.link`, and its value.
    static func link(in storage: NSAttributedString, at index: Int) -> (value: Any, text: String)? {
        guard index >= 0, index < storage.length else { return nil }
        var range = NSRange(location: 0, length: 0)
        guard let value = storage.attribute(.link, at: index, longestEffectiveRange: &range,
                                            in: NSRange(location: 0, length: storage.length)) else { return nil }
        return (value, (storage.string as NSString).substring(with: range))
    }

    private func isPerson(_ event: NSEvent?, control: NSView) -> Bool {
        if case .human = HumanGesture.permit(event, control: control, voiceOverEnabled: voiceOverEnabled,
                                             allowsSynthetic: allowsSynthetic, now: now) { return true }
        return false
    }
}
