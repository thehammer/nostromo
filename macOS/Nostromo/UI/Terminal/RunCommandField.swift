import AppKit

/// The Run Command sheet's command field: a plain text view that takes text only from a person.
///
/// What runs is what the operator sees and typed, so nothing but the operator may put text in it:
///
/// - **Typing, IME text, paste, drag-and-drop, services, cut, undo and key commands** are refused while the
///   app-control socket is running a request (or the event carries its marker) and this is not a QA build
///   (`SyntheticInputGate.isSynthetic(NSApp.currentEvent) && !allowsSynthetic`), the way a terminal refuses a
///   synthetic keystroke (`TerminalInputGuard.allowsKeystroke`). A refusal changes nothing and is reported
///   (`onRefusal`: the sheet tells the daemon, which audits it; the report carries no text).
/// - **Programmatic edits** (`string =`) are refused always. The one way to
///   set the text from code is `setReviewedText(_:)`. A review gesture that pre-fills an offered command
///   (slice 2b) calls that, and nothing else, after its own person-only gate. The hidden-character
///   display, warning and acknowledgement see the text exactly as they see typed text, because they read
///   the field's text, not where it came from.
/// - **Accessibility writes** (another process setting the field's value) are refused unless VoiceOver is on
///   or this is a QA build, the rule the gate uses for an Accessibility press.
/// - **Accessibility reads**: in the real app the field is an element with a role and a label and no value
///   (`TerminalScreenAccess`, the terminals' rule): app-control and any other client with Accessibility
///   permission cannot read the command. A QA build returns it.
final class RunCommandTextView: NSTextView {

    var allowsSynthetic: () -> Bool = { SyntheticInputGate.allowsSynthetic }
    var isSynthetic: (NSEvent?) -> Bool = { SyntheticInputGate.isSynthetic($0) }
    var currentEvent: () -> NSEvent? = { NSApp.currentEvent }
    var voiceOverEnabled: () -> Bool = { NSWorkspace.shared.isVoiceOverEnabled }
    /// A refused input (no content): the sheet reports it.
    var onRefusal: () -> Void = {}
    /// The text changed (typed, pasted, or set with `setReviewedText`).
    var onTextChanged: () -> Void = {}

    private var isLoadingReviewedText = false
    /// An Accessibility write that passed its own check is in progress (it ends in the `string` setter).
    private var isAllowedAccessibilityWrite = false

    /// Replace the whole text with `text`, exactly as given. The one programmatic way to set the field, for
    /// code that has already checked a person asked for it. Clears the undo stack, so undo cannot bring back
    /// text from before.
    func setReviewedText(_ text: String) {
        isLoadingReviewedText = true
        defer { isLoadingReviewedText = false }
        super.string = text
        undoManager?.removeAllActions()
        onTextChanged()
    }

    // MARK: - Who may edit

    /// Whether input judged by `event` (nil: the current event) may change the text. A refusal is reported.
    private func permit(_ event: NSEvent? = nil) -> Bool {
        if isLoadingReviewedText { return true }
        if !isSynthetic(event ?? currentEvent()) || allowsSynthetic() { return true }
        onRefusal()
        return false
    }

    /// Programmatic edits never pass, except through `setReviewedText`.
    private func permitProgrammatic() -> Bool {
        if isLoadingReviewedText || isAllowedAccessibilityWrite { return true }
        onRefusal()
        return false
    }

    override var string: String {
        get { super.string }
        set { if permitProgrammatic() { super.string = newValue } }
    }

    override func shouldChangeText(in affectedCharRange: NSRange, replacementString: String?) -> Bool {
        permit() && super.shouldChangeText(in: affectedCharRange, replacementString: replacementString)
    }

    override func shouldChangeText(inRanges affectedRanges: [NSValue], replacementStrings: [String]?) -> Bool {
        permit() && super.shouldChangeText(inRanges: affectedRanges, replacementStrings: replacementStrings)
    }

    override func didChangeText() {
        super.didChangeText()
        onTextChanged()
    }

    override func keyDown(with event: NSEvent) {
        guard permit(event) else { return }
        super.keyDown(with: event)
    }

    override func insertText(_ string: Any, replacementRange: NSRange) {
        guard permit() else { return }
        super.insertText(string, replacementRange: replacementRange)
    }

    override func setMarkedText(_ string: Any, selectedRange: NSRange, replacementRange: NSRange) {
        guard permit() else { return }
        super.setMarkedText(string, selectedRange: selectedRange, replacementRange: replacementRange)
    }

    override func doCommand(by selector: Selector) {
        guard permit() else { return }
        super.doCommand(by: selector)
    }

    override func paste(_ sender: Any?) {
        guard permit() else { return }
        super.paste(sender)
    }

    override func pasteAsPlainText(_ sender: Any?) {
        guard permit() else { return }
        super.pasteAsPlainText(sender)
    }

    override func pasteAsRichText(_ sender: Any?) {
        guard permit() else { return }
        super.pasteAsRichText(sender)
    }

    override func cut(_ sender: Any?) {
        guard permit() else { return }
        super.cut(sender)
    }

    override func delete(_ sender: Any?) {
        guard permit() else { return }
        super.delete(sender)
    }

    override func readSelection(from pboard: NSPasteboard) -> Bool {
        permit() && super.readSelection(from: pboard)
    }

    override func readSelection(from pboard: NSPasteboard, type: NSPasteboard.PasteboardType) -> Bool {
        permit() && super.readSelection(from: pboard, type: type)
    }

    override func draggingEntered(_ sender: NSDraggingInfo) -> NSDragOperation {
        permit() ? super.draggingEntered(sender) : []
    }

    override func performDragOperation(_ sender: NSDraggingInfo) -> Bool {
        permit() && super.performDragOperation(sender)
    }

    /// Undo and redo are edits: none for app-control (it could otherwise roll back a person's deletion).
    override var undoManager: UndoManager? {
        if isLoadingReviewedText || !isSynthetic(currentEvent()) || allowsSynthetic() { return super.undoManager }
        return nil
    }

    // MARK: - Accessibility

    /// A write from another process (an Accessibility client setting the value) is not typing: refused
    /// unless VoiceOver is on (assistive technology) or this is a QA build.
    override func accessibilitySetValue(_ value: Any?, forAttribute attribute: NSAccessibility.Attribute) {
        guard allowsSynthetic() || voiceOverEnabled() else { onRefusal(); return }
        isAllowedAccessibilityWrite = true
        defer { isAllowedAccessibilityWrite = false }
        super.accessibilitySetValue(value, forAttribute: attribute)
    }

    override func accessibilityIsAttributeSettable(_ attribute: NSAccessibility.Attribute) -> Bool {
        guard allowsSynthetic() || voiceOverEnabled() else { return false }
        return super.accessibilityIsAttributeSettable(attribute)
    }

    /// No command text for an Accessibility client in the real app (the terminals' rule).
    override func accessibilityValue() -> String? {
        TerminalScreenAccess.accessibilityValue(screenText: { super.string }, allowsSynthetic: allowsSynthetic)
    }

    override func accessibilitySelectedText() -> String? {
        TerminalScreenAccess.accessibilityValue(screenText: { super.accessibilitySelectedText() ?? "" },
                                                allowsSynthetic: allowsSynthetic)
    }

    override func accessibilityString(for range: NSRange) -> String? {
        TerminalScreenAccess.accessibilityValue(screenText: { super.accessibilityString(for: range) ?? "" },
                                                allowsSynthetic: allowsSynthetic)
    }

    override func accessibilityAttributedString(for range: NSRange) -> NSAttributedString? {
        allowsSynthetic() ? super.accessibilityAttributedString(for: range) : nil
    }
}
