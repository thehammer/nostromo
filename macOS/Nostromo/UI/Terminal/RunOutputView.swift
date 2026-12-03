import AppKit

/// Plain, monospaced, read-only text for a command's output (the sheet and the result cards).
///
/// - The text is the daemon's already-sanitised output: shown as plain text and nothing more (no colour,
///   no links, no Markdown).
/// - It is a `TerminalPixelSource` and a withheld root (`AppControlAX.isWithheldRoot`): in the real app
///   app-control reads "command output hidden from app-control" instead and a screenshot paints over it.
/// - It never holds more than `characterCeiling` characters: appending past it drops the oldest lines, so
///   a flood cannot build a huge text view.
final class RunOutputView: NSView, TerminalPixelSource {

    static let hiddenText = "command output hidden from app-control"
    static let font = NSFont.monospacedSystemFont(ofSize: 11, weight: .regular)
    /// The most characters shown; the sheet and cards keep to the store's live bound.
    static let characterCeiling = RunCommandStore.liveCeiling
    static let lineHeight: CGFloat = 14

    var pixelAreaLabel: String { Self.hiddenText }
    /// A QA build exposes the output to Accessibility clients; the real app never does (the terminals' rule).
    var allowsSynthetic: () -> Bool = { SyntheticInputGate.allowsSynthetic } {
        didSet { textView.allowsSynthetic = allowsSynthetic }
    }

    // One accessibility element with no children: the walks app-control makes stop here (the text view inside
    // is never met). The output is its value in a QA build only: the real app withholds it from every
    // Accessibility client, app-control and VoiceOver alike (`TerminalScreenAccess`).
    override func isAccessibilityElement() -> Bool { true }
    override func accessibilityRole() -> NSAccessibility.Role? { .group }
    override func accessibilityLabel() -> String? { "Command output" }
    override func accessibilityValue() -> Any? {
        TerminalScreenAccess.accessibilityValue(screenText: { self.text }, allowsSynthetic: allowsSynthetic)
    }
    override func accessibilityChildren() -> [Any]? { [] }

    /// The read-only text inside. Not an accessibility element in the real app, so a click that gives it the
    /// keyboard does not make the output the system's focused element.
    final class TextView: NSTextView {
        var allowsSynthetic: () -> Bool = { SyntheticInputGate.allowsSynthetic }
        override func isAccessibilityElement() -> Bool { allowsSynthetic() }
        override func accessibilityValue() -> String? {
            TerminalScreenAccess.accessibilityValue(screenText: { self.string }, allowsSynthetic: allowsSynthetic)
        }
    }

    let textView = TextView(frame: .zero)
    private let scroll = NSScrollView(frame: .zero)
    private var heightConstraint: NSLayoutConstraint!

    var text: String { flush(); return textView.string }
    /// Characters in the view (tests bound this).
    var textLength: Int { flush(); return textView.textStorage?.length ?? 0 }

    init(maxHeight: CGFloat = 220) {
        self.maxHeight = maxHeight
        super.init(frame: .zero)
        translatesAutoresizingMaskIntoConstraints = false
        textView.isEditable = false
        textView.isSelectable = true
        textView.isRichText = false
        textView.drawsBackground = true
        textView.backgroundColor = NSColor(white: 1, alpha: 0.06)
        textView.textColor = Theme.fg
        textView.font = Self.font
        textView.textContainerInset = NSSize(width: 6, height: 6)
        // Plain text and nothing more: output is never turned into a link, a quote or a correction. No text
        // checking at all, set first so each flag below is a setting of its own (a flag turned on later would
        // show: `enabledTextCheckingTypes` follows them).
        textView.enabledTextCheckingTypes = 0
        textView.isAutomaticLinkDetectionEnabled = false
        textView.isAutomaticDataDetectionEnabled = false
        textView.isAutomaticQuoteSubstitutionEnabled = false
        textView.isAutomaticDashSubstitutionEnabled = false
        textView.isAutomaticTextReplacementEnabled = false
        textView.isAutomaticSpellingCorrectionEnabled = false
        textView.isContinuousSpellCheckingEnabled = false
        textView.isGrammarCheckingEnabled = false
        textView.isVerticallyResizable = true
        textView.isHorizontallyResizable = false
        textView.autoresizingMask = [.width]
        textView.textContainer?.widthTracksTextView = true
        textView.setAccessibilityLabel("Command output")
        textView.setAccessibilityIdentifier("run-output")
        scroll.documentView = textView
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        scroll.drawsBackground = false
        scroll.borderType = .noBorder
        scroll.translatesAutoresizingMaskIntoConstraints = false
        addSubview(scroll)
        heightConstraint = heightAnchor.constraint(equalToConstant: Self.lineHeight + 12)
        NSLayoutConstraint.activate([
            scroll.topAnchor.constraint(equalTo: topAnchor),
            scroll.bottomAnchor.constraint(equalTo: bottomAnchor),
            scroll.leadingAnchor.constraint(equalTo: leadingAnchor),
            scroll.trailingAnchor.constraint(equalTo: trailingAnchor),
            heightConstraint,
        ])
    }

    required init?(coder: NSCoder) { fatalError() }

    private let maxHeight: CGFloat
    /// Newlines in the view, kept as text comes and goes so a frame costs O(frame), not O(text).
    private var newlines = 0

    func setText(_ text: String) {
        pending = ""
        textView.string = ""
        newlines = 0
        append(text)
        flush()
        textView.scrollToBeginningOfDocument(nil)
    }

    /// Add `chunk` at the end, dropping the oldest lines past the ceiling. A frame costs O(frame): the text
    /// waits in `pending` and reaches the text view in one edit at the end of the run-loop turn (or when
    /// something reads the text), so a flood of frames is one layout, not one per frame. Follows the end when
    /// the view was already at it.
    func append(_ chunk: String) {
        guard !chunk.isEmpty else { return }
        pending += chunk
        if pending.utf8.count > Self.characterCeiling { pending = Self.tail(of: pending) }
        guard !flushScheduled else { return }
        flushScheduled = true
        DispatchQueue.main.async { [weak self] in self?.flush() }
    }

    private var pending = ""
    private var flushScheduled = false

    private func flush() {
        flushScheduled = false
        guard !pending.isEmpty, let storage = textView.textStorage else { return }
        let chunk = pending
        pending = ""
        let atEnd = isAtEnd
        storage.append(NSAttributedString(string: chunk, attributes: [.font: Self.font, .foregroundColor: Theme.fg]))
        newlines += Self.newlineCount(in: chunk)
        if storage.length > Self.characterCeiling { trim(storage) }
        resize()
        if atEnd { textView.scrollToEndOfDocument(nil) }
    }

    /// `text` cut to its last `liveLimit` bytes at a line boundary, for a pending buffer past the ceiling.
    private static func tail(of text: String) -> String {
        let drop = text.utf8.count - RunCommandStore.liveLimit
        guard drop > 0 else { return text }
        let start = text.utf8.index(text.utf8.startIndex, offsetBy: drop)
        let cut = String(decoding: text.utf8[start...], as: UTF8.self)
        if let newline = cut.firstIndex(of: "\n"), cut.distance(from: cut.startIndex, to: newline) < 4096 {
            return String(cut[cut.index(after: newline)...])
        }
        return cut
    }

    private var isAtEnd: Bool {
        guard let doc = scroll.documentView else { return true }
        let visible = scroll.contentView.bounds
        return visible.maxY >= doc.frame.height - 2
    }

    /// Drop from the start so about `liveLimit` characters remain, at a line boundary when there is one.
    private func trim(_ storage: NSTextStorage) {
        let drop = storage.length - RunCommandStore.liveLimit
        guard drop > 0 else { return }
        let ns = storage.string as NSString
        let nextNewline = ns.range(of: "\n", options: [], range: NSRange(location: drop, length: min(4096, ns.length - drop)))
        let cut = nextNewline.location == NSNotFound ? drop : nextNewline.location + 1
        let removed = ns.substring(to: cut)
        newlines -= Self.newlineCount(in: removed)
        storage.deleteCharacters(in: NSRange(location: 0, length: cut))
    }

    private static func newlineCount(in text: String) -> Int {
        text.utf8.reduce(0) { $1 == 10 ? $0 + 1 : $0 }
    }

    /// The view is as tall as its lines (counted without layout, a long wrapped line counts as one), up to
    /// the cap, then it scrolls.
    private func resize() {
        heightConstraint.constant = min(maxHeight, CGFloat(newlines + 1) * Self.lineHeight + 12)
    }
}
