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
/// - **Accessibility writes** (another process setting the field's value or selection) are refused in the real
///   app, VoiceOver or not: assistive technology types through the ordinary text path (`insertText`, which a
///   person's own keystrokes and dictation use), never by replacing the value, and any process with
///   Accessibility permission could claim to be assistive technology. A QA build accepts them.
/// - **Hidden characters** (bidirectional controls, zero-width and other format characters, unusual spaces,
///   line and paragraph separators, control characters; `RunVisibleText`) are drawn as a red `U+XXXX` badge
///   in place, in a gap the character is given with a `.kern` attribute. Only attributes change: the string,
///   and so the bytes that run, are exactly what was typed, pasted or set.
/// - **Accessibility reads**: in the real app the field is an element with a role and a label and no value
///   (`TerminalScreenAccess`, the terminals' rule): app-control and any other client with Accessibility
///   permission cannot read the command. A QA build returns it.
final class RunCommandTextView: NSTextView {

    var allowsSynthetic: () -> Bool = { SyntheticInputGate.allowsSynthetic }
    var isSynthetic: (NSEvent?) -> Bool = { SyntheticInputGate.isSynthetic($0) }
    var currentEvent: () -> NSEvent? = { NSApp.currentEvent }
    /// A refused input (no content): the sheet reports it.
    var onRefusal: () -> Void = {}
    /// The text changed (typed, pasted, or set with `setReviewedText`).
    var onTextChanged: () -> Void = {}

    /// Where each hidden character sits (UTF-16 ranges), for the badges.
    private(set) var hiddenCharacters: [RunVisibleText.Occurrence] = []
    /// Room a hidden character is given for its badge.
    static let badgeWidth: CGFloat = 42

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
        refreshHiddenCharacters()
        onTextChanged()
    }

    /// Nothing the system could change under the person's hands: no completion, prediction, writing tools,
    /// spelling, grammar, text checking (which carries "add period with double-space" and automatic
    /// capitalisation) or substitution of quotes, dashes, links or text. What is typed is what runs.
    func configureAsPlainCommandField() {
        isRichText = false
        // No text checking at all, set first so each flag below is a setting of its own (`enabledTextCheckingTypes`
        // follows them: a flag turned on later shows).
        enabledTextCheckingTypes = 0
        isAutomaticQuoteSubstitutionEnabled = false
        isAutomaticDashSubstitutionEnabled = false
        isAutomaticTextReplacementEnabled = false
        isAutomaticSpellingCorrectionEnabled = false
        isAutomaticLinkDetectionEnabled = false
        isAutomaticDataDetectionEnabled = false
        isAutomaticTextCompletionEnabled = false
        isContinuousSpellCheckingEnabled = false
        isGrammarCheckingEnabled = false
        smartInsertDeleteEnabled = false
        if #available(macOS 14.0, *) { inlinePredictionType = .no }
        if #available(macOS 15.0, *) { writingToolsBehavior = .none }
    }

    // MARK: - Who may edit

    /// Whether input judged by `event` (nil: the current event) may change the text. A refusal is reported.
    private func permit(_ event: NSEvent? = nil) -> Bool {
        if isLoadingReviewedText { return true }
        if TerminalInputGuard.allowsKeystroke(event: event ?? currentEvent(), isSynthetic: isSynthetic,
                                              allowsSynthetic: allowsSynthetic) { return true }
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
        refreshHiddenCharacters()
        onTextChanged()
    }

    override func keyDown(with event: NSEvent) {
        guard permit(event) else { return }
        super.keyDown(with: event)
    }

    override func insertText(_ string: Any, replacementRange: NSRange) {
        guard isLoadingReviewedText || TerminalInputGuard.allowsKeystroke(
            event: currentEvent(), isSynthetic: isSynthetic, allowsSynthetic: allowsSynthetic) else {
            onRefusal()
            return
        }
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
        guard isLoadingReviewedText || TerminalInputGuard.allowsKeystroke(
            event: currentEvent(), isSynthetic: isSynthetic, allowsSynthetic: allowsSynthetic) else {
            onRefusal()
            return
        }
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

    // MARK: - Hidden characters

    /// Draw the text left to right whatever letters it holds (Hebrew or Arabic letters must not reorder a command
    /// line: what is drawn is what runs). Attributes only; the string is untouched. Typed text follows.
    private func forceLeftToRight() {
        baseWritingDirection = .leftToRight
        let override = NSNumber(value: NSWritingDirection.leftToRight.rawValue | (1 << 1))
        typingAttributes[.writingDirection] = [override]
        guard let storage = textStorage, storage.length > 0 else { return }
        storage.addAttribute(.writingDirection, value: [override], range: NSRange(location: 0, length: storage.length))
    }

    /// Give every hidden character room for its badge (`.kern` on its last UTF-16 unit; attributes only, the
    /// string is untouched) and remember where they are.
    private func refreshHiddenCharacters() {
        guard let storage = textStorage else { return }
        let found = RunVisibleText.occurrences(in: super.string)
        defer { needsDisplay = true }
        forceLeftToRight()
        let had = storage.length > 0 && storage.attribute(.kern, at: 0, effectiveRange: nil) != nil
        if found.isEmpty && !had && hiddenCharacters.isEmpty { return }
        storage.beginEditing()
        storage.removeAttribute(.kern, range: NSRange(location: 0, length: storage.length))
        for occurrence in found {
            let last = NSRange(location: occurrence.range.location + occurrence.range.length - 1, length: 1)
            storage.addAttribute(.kern, value: Self.badgeWidth, range: last)
        }
        storage.endEditing()
        typingAttributes.removeValue(forKey: .kern)
        hiddenCharacters = found
    }

    override func draw(_ dirtyRect: NSRect) {
        super.draw(dirtyRect)
        guard !hiddenCharacters.isEmpty, let layout = layoutManager, let container = textContainer else { return }
        let origin = textContainerOrigin
        let attributes: [NSAttributedString.Key: Any] = [
            .font: NSFont.monospacedSystemFont(ofSize: 8.5, weight: .bold), .foregroundColor: NSColor.white,
        ]
        for occurrence in hiddenCharacters {
            let glyphs = layout.glyphRange(forCharacterRange: occurrence.range, actualCharacterRange: nil)
            guard glyphs.length > 0 else { continue }
            let box = layout.boundingRect(forGlyphRange: glyphs, in: container)
            // A line break's box runs to the end of its line: the badge starts where the break does. Anything
            // else is followed by its gap.
            let x = Self.isLineBreak(occurrence.scalar) ? box.minX : box.maxX - Self.badgeWidth
            let badge = NSRect(x: origin.x + x + 1, y: origin.y + box.minY + 1,
                               width: Self.badgeWidth - 2, height: max(box.height - 2, 8))
            guard badge.intersects(dirtyRect) else { continue }
            NSColor.systemRed.withAlphaComponent(0.9).setFill()
            NSBezierPath(roundedRect: badge, xRadius: 3, yRadius: 3).fill()
            let label = NSAttributedString(string: String(format: "U+%04X", occurrence.scalar.value),
                                           attributes: attributes)
            let size = label.size()
            label.draw(at: NSPoint(x: badge.midX - size.width / 2, y: badge.midY - size.height / 2))
        }
    }

    private static func isLineBreak(_ scalar: Unicode.Scalar) -> Bool {
        [0x0A, 0x0B, 0x0C, 0x0D, 0x85, 0x2028, 0x2029].contains(scalar.value)
    }

    // MARK: - Accessibility

    // `accessibilitySetValue(_:forAttribute:)` and `accessibilityIsAttributeSettable(_:)` are deprecated, but
    // Accessibility clients still reach `NSTextView` through them, so both overrides must stay: they are part of
    // the guard. Each is marked deprecated only so that its `super` call does not warn.

    /// A write from another process (an Accessibility client setting the value) is not typing: refused unless
    /// this is a QA build.
    @available(macOS, deprecated: 10.10)
    override func accessibilitySetValue(_ value: Any?, forAttribute attribute: NSAccessibility.Attribute) {
        guard allowsSynthetic() else { onRefusal(); return }
        isAllowedAccessibilityWrite = true
        defer { isAllowedAccessibilityWrite = false }
        super.accessibilitySetValue(value, forAttribute: attribute)
    }

    override func setAccessibilityValue(_ accessibilityValue: Any?) {
        guard allowsSynthetic() else { onRefusal(); return }
        isAllowedAccessibilityWrite = true
        defer { isAllowedAccessibilityWrite = false }
        super.setAccessibilityValue(accessibilityValue)
    }

    override func setAccessibilitySelectedText(_ accessibilitySelectedText: String?) {
        guard allowsSynthetic() else { onRefusal(); return }
        isAllowedAccessibilityWrite = true
        defer { isAllowedAccessibilityWrite = false }
        super.setAccessibilitySelectedText(accessibilitySelectedText)
    }

    @available(macOS, deprecated: 10.10)
    override func accessibilityIsAttributeSettable(_ attribute: NSAccessibility.Attribute) -> Bool {
        guard allowsSynthetic() else { return false }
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
