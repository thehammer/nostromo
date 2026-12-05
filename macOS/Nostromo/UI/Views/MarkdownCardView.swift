import AppKit
import NostromoKit

// MARK: - MarkdownRenderer

/// Stateless line-based markdown-to-AttributedString renderer.
/// Handles fenced code blocks (``` and ~~~), headers (H1–H3), bullet lists,
/// numbered lists, blank-line spacing, and inline spans (inline-code, bold,
/// italic). Not a CommonMark implementation.
///
/// The text is split into prose and fenced-code segments first
/// (`MarkdownFences`). Prose keeps the line logic below, with inline spans applied
/// to that segment only. A code block is rendered verbatim: no headings, lists or
/// inline spans, and the fence lines themselves never reach the attributed string.
enum MarkdownRenderer {

    /// A non-empty fenced code block: where its code sits in the rendered text, and
    /// the code exactly as written (no fences, no language tag, no added newline).
    struct CodeBlock: Equatable {
        let range: NSRange
        let code: String
    }

    /// An inline code span (`like this`): where it sits in the rendered text and its
    /// exact text (no backticks).
    struct InlineCodeSpan: Equatable {
        let range: NSRange
        let text: String
    }

    /// Longest inline span that gets a copy button; longer ones are not commands.
    static let maxCopyableInlineSpan = 400

    /// Whitespace, or a zero-width / bidi / format character that draws nothing.
    private static func isBlankOrInvisible(_ scalar: Unicode.Scalar) -> Bool {
        switch scalar.value {
        case 0x200B, 0x200E, 0x200F, 0x202A...0x202E, 0x2066...0x2069, 0xFEFF: return true
        default: return CharacterSet.whitespacesAndNewlines.contains(scalar)
        }
    }

    struct Rendered {
        let text: NSAttributedString
        /// One entry per non-empty fenced block, in order. Empty blocks have nothing to copy.
        let codeBlocks: [CodeBlock]
        /// Copyable inline code spans, in order. Empty, oversize and in-link spans are left out.
        let inlineCodeSpans: [InlineCodeSpan]
    }

    /// Marks a copyable inline span's run. The value is unique per span so adjacent
    /// spans never coalesce into one run when read back.
    private static let inlineSpanKey = NSAttributedString.Key("nostromo.inlineCodeSpan")

    /// Marks every inline code span, copyable or not: code never carries a link.
    private static let codeSpanKey = NSAttributedString.Key("nostromo.codeSpan")

    /// A run that is to become a link: the raw target. Turned into `.link` (a URL) once the inline
    /// spans are done, so the span pass can carry it across bold and italic.
    private static let linkTargetKey = NSAttributedString.Key("nostromo.linkTarget")

    /// `textColor`: every run's text colour, code included (code keeps its block background).
    /// `Theme.fg` is the conversation; a folded message in an activity lane passes
    /// `Theme.foldedProse`. Colour never changes the height, so measuring ignores it.
    static func render(_ markdown: String, baseFont: NSFont, textColor: NSColor = Theme.fg) -> NSAttributedString {
        renderBlocks(markdown, baseFont: baseFont, textColor: textColor).text
    }

    /// `render`, plus the code blocks' ranges and raw code (what the copy button needs).
    static func renderBlocks(_ markdown: String, baseFont: NSFont, textColor: NSColor = Theme.fg) -> Rendered {
        let result = NSMutableAttributedString()
        var codeBlocks: [CodeBlock] = []
        // Token colours of the code blocks, applied after the tone in `finish`.
        var tokenRuns: [(range: NSRange, kind: SyntaxTokenKind)] = []
        // Attributes of the code block just appended: the "\n" that ends its last
        // line carries them, so the block's box includes that line break.
        var previousCode: [NSAttributedString.Key: Any]?
        var appended = false
        var endsWithEmptyCode = false

        for segment in MarkdownFences.segments(of: markdown) {
            let part: NSAttributedString
            let code: [NSAttributedString.Key: Any]?
            switch segment {
            case .prose(let text):
                part = renderProse(text, baseFont: baseFont)
                code = nil
                // Blank-only prose (e.g. between two blocks) adds nothing.
                if part.length == 0 { continue }
            case .code(let block):
                let attrs = codeAttributes()
                part = NSAttributedString(string: block.code, attributes: attrs)
                code = attrs
            }
            // Newline between segments (not after the last)
            if appended {
                result.append(NSAttributedString(string: "\n", attributes: previousCode))
            }
            let start = result.length
            result.append(part)
            if case .code(let block) = segment {
                if part.length > 0 {
                    codeBlocks.append(CodeBlock(range: NSRange(location: start, length: part.length),
                                                code: block.code))
                }
                for token in SyntaxHighlighter.tokens(in: block.code, language: block.language) {
                    tokenRuns.append((NSRange(location: start + token.utf16Range.lowerBound,
                                              length: token.utf16Range.count), token.kind))
                }
            }
            previousCode = code
            appended = true
            endsWithEmptyCode = code != nil && part.length == 0
        }

        // An empty code block at the very end still shows as one empty line. A
        // newline would do it but also adds a trailing extra line fragment outside
        // the block, so a single space stands in for the line.
        if endsWithEmptyCode {
            result.append(NSAttributedString(string: " ", attributes: previousCode))
        }
        var inlineSpans: [InlineCodeSpan] = []
        result.enumerateAttribute(inlineSpanKey, in: NSRange(location: 0, length: result.length)) { value, range, _ in
            guard value != nil else { return }
            inlineSpans.append(InlineCodeSpan(range: range, text: (result.string as NSString).substring(with: range)))
        }
        finish(result, textColor: textColor, tokenRuns: tokenRuns)
        return Rendered(text: result, codeBlocks: codeBlocks, inlineCodeSpans: inlineSpans)
    }

    // MARK: - Private helpers

    /// The one place text colour is decided, for both tones. Tone first (a folded
    /// message repaints every run, code included), then token colours on top so the
    /// tone doesn't erase them; in a folded message the tokens are dimmed.
    private static func finish(_ result: NSMutableAttributedString, textColor: NSColor,
                               tokenRuns: [(range: NSRange, kind: SyntaxTokenKind)]) {
        let dimmed = textColor != Theme.fg
        if dimmed {
            result.addAttribute(.foregroundColor, value: textColor,
                                range: NSRange(location: 0, length: result.length))
        }
        for run in tokenRuns {
            result.addAttribute(.foregroundColor, value: Theme.syntaxColor(run.kind, dimmed: dimmed),
                                range: run.range)
        }
    }

    /// One code block: every line shares one `NSTextBlock`, which is what draws the
    /// lines as a single box. Each block gets its own instance, or adjacent blocks
    /// would merge.
    private static func codeAttributes() -> [NSAttributedString.Key: Any] {
        let block = NSTextBlock()
        block.backgroundColor = Theme.codeBlockBackground
        block.setContentWidth(100, type: .percentageValueType)
        block.setWidth(8, type: .absoluteValueType, for: .padding)
        block.setWidth(4, type: .absoluteValueType, for: .margin, edge: .minY)
        block.setWidth(4, type: .absoluteValueType, for: .margin, edge: .maxY)

        let style = NSMutableParagraphStyle()
        style.textBlocks       = [block]
        style.paragraphSpacing = 0
        return [
            .font: Theme.codeFont(size: 12),
            .foregroundColor: Theme.fg,
            // `!=`, `->`, `=>` render verbatim (as in `ToolCallView`); `codeFont` also
            // turns off Fira Code's `calt` arrows, which `.ligature` doesn't control.
            .ligature: 0,
            .paragraphStyle: style,
        ]
    }

    private static func renderProse(_ markdown: String, baseFont: NSFont) -> NSMutableAttributedString {
        let result = NSMutableAttributedString()
        let lines  = markdown.components(separatedBy: "\n")

        var i = 0
        while i < lines.count {
            let line = lines[i]
            let trimmed = line.trimmingCharacters(in: .whitespaces)

            // Blank line → paragraph spacing on previous paragraph rather than empty line
            if trimmed.isEmpty {
                if result.length > 0 {
                    let range = NSRange(location: result.length - 1, length: 1)
                    let style = paragraphStyle(spacing: 8, headIndent: 0, firstLineIndent: 0)
                    result.addAttribute(.paragraphStyle, value: style, range: range)
                }
                i += 1
                continue
            }

            let attrLine: NSAttributedString

            if trimmed.hasPrefix("### ") {
                let text = String(trimmed.dropFirst(4))
                attrLine = attributedLine(
                    text,
                    font: .systemFont(ofSize: 14, weight: .semibold),
                    paragraphSpacing: 2
                )
            } else if trimmed.hasPrefix("## ") {
                let text = String(trimmed.dropFirst(3))
                attrLine = attributedLine(
                    text,
                    font: .systemFont(ofSize: 16, weight: .semibold),
                    paragraphSpacing: 4
                )
            } else if trimmed.hasPrefix("# ") {
                let text = String(trimmed.dropFirst(2))
                attrLine = attributedLine(
                    text,
                    font: .systemFont(ofSize: 20, weight: .semibold),
                    paragraphSpacing: 6
                )
            } else if trimmed.hasPrefix("- ") || trimmed.hasPrefix("* ") {
                let text = "•  " + String(trimmed.dropFirst(2))
                attrLine = attributedLine(
                    text,
                    font: baseFont,
                    paragraphSpacing: 2,
                    headIndent: 14,
                    firstLineIndent: 0
                )
            } else if let m = trimmed.range(of: #"^\d+\.\s"#, options: .regularExpression) {
                let text = String(trimmed)
                _ = m
                attrLine = attributedLine(
                    text,
                    font: baseFont,
                    paragraphSpacing: 2,
                    headIndent: 14,
                    firstLineIndent: 0
                )
            } else {
                attrLine = attributedLine(trimmed, font: baseFont, paragraphSpacing: 0)
            }

            // Append newline between lines (not after the last)
            if result.length > 0 {
                result.append(NSAttributedString(string: "\n"))
            }
            result.append(attrLine)
            i += 1
        }

        // Apply inline span pass after all of this segment's lines are assembled
        applyInlineSpans(to: result, baseFont: baseFont)

        return result
    }

    private static func attributedLine(
        _ text: String,
        font: NSFont,
        paragraphSpacing: CGFloat,
        headIndent: CGFloat = 0,
        firstLineIndent: CGFloat = 0
    ) -> NSAttributedString {
        let style = paragraphStyle(
            spacing: paragraphSpacing,
            headIndent: headIndent,
            firstLineIndent: firstLineIndent
        )
        return NSAttributedString(string: text, attributes: [
            .font: font,
            .foregroundColor: Theme.fg,
            .paragraphStyle: style,
        ])
    }

    private static func paragraphStyle(
        spacing: CGFloat,
        headIndent: CGFloat,
        firstLineIndent: CGFloat
    ) -> NSParagraphStyle {
        let style = NSMutableParagraphStyle()
        style.paragraphSpacing     = spacing
        style.headIndent           = headIndent
        style.firstLineHeadIndent  = firstLineIndent
        return style
    }

    // MARK: - Inline spans

    private static let inlineCodeRegex = try? NSRegularExpression(pattern: #"`(.+?)`"#)
    private static let boldRegex       = try? NSRegularExpression(pattern: #"\*\*(.+?)\*\*"#)
    private static let italicRegex     = try? NSRegularExpression(pattern: #"(?<![*])\*([^*]+?)\*(?![*])|_(.+?)_"#)

    /// Bold or italic markers wrapped directly around one code span (`**`make x`**`). The span pass
    /// skips a bold match that overlaps a code span, so the markers would print literally; code is
    /// already monospace, so drop the markers and keep the code.
    private static let emphasizedCodeRegex = try? NSRegularExpression(
        pattern: #"(\*\*|\*|__|_)(`[^`\n]+`)\1"#
    )

    /// A Markdown link, for keeping code inside one from being copyable. Bounded like `markdownLinkRegex`:
    /// untrusted text with a wall of `[` must not make the scan quadratic.
    private static let linkRegex = try? NSRegularExpression(pattern: #"\[[^\]\n]{0,512}\]\([^)\n]{0,\#(linkTargetReach)}\)"#)

    /// The most characters `linkRegex` reads for a target, up to its closing parenthesis.
    private static let linkTargetReach = 2064

    private static func applyInlineSpans(to str: NSMutableAttributedString, baseFont: NSFont) {
        if let rx = emphasizedCodeRegex {
            let matches = rx.matches(in: str.string, range: NSRange(location: 0, length: str.length))
            for m in matches.reversed() {
                let code = (str.string as NSString).substring(with: m.range(at: 2))
                str.replaceCharacters(in: m.range, with: code)
            }
        }
        applyMarkdownLinks(to: str)
        let full = NSRange(location: 0, length: str.length)
        let text = str.string

        // Collect all ranges to process, sorted highest-range-first to keep indices valid.
        struct Span {
            let range: NSRange
            let kind: Kind
            enum Kind { case code, bold, italic }
        }

        var spans: [Span] = []
        var linkRanges: [NSRange] = []
        if let rx = linkRegex {
            for m in linkMatches(rx, in: text, limit: 2000, closeWithin: linkTargetReach) { linkRanges.append(m.range) }
        }
        // Links already made from Markdown: code inside one is not copyable either.
        str.enumerateAttribute(linkTargetKey, in: full) { value, range, _ in
            if value != nil { linkRanges.append(range) }
        }
        // A `_` or `*` inside a bare URL is part of the URL, not emphasis.
        let bareRanges = TranscriptLinkPolicy.detect(in: text).map(\.range)
        func delimitedInsideBareURL(_ range: NSRange) -> Bool {
            bareRanges.contains { NSLocationInRange(range.location, $0) || NSLocationInRange(NSMaxRange(range) - 1, $0) }
        }
        var spanCounter = 0

        if let rx = inlineCodeRegex {
            rx.enumerateMatches(in: text, range: full) { m, _, _ in
                guard let m = m else { return }
                spans.append(Span(range: m.range, kind: .code))
            }
        }
        if let rx = boldRegex {
            rx.enumerateMatches(in: text, range: full) { m, _, _ in
                guard let m = m else { return }
                // Skip if already covered by a code span
                if !spans.contains(where: { NSIntersectionRange($0.range, m.range).length > 0 }),
                   !delimitedInsideBareURL(m.range) {
                    spans.append(Span(range: m.range, kind: .bold))
                }
            }
        }
        if let rx = italicRegex {
            rx.enumerateMatches(in: text, range: full) { m, _, _ in
                guard let m = m else { return }
                if !spans.contains(where: { NSIntersectionRange($0.range, m.range).length > 0 }),
                   !delimitedInsideBareURL(m.range) {
                    spans.append(Span(range: m.range, kind: .italic))
                }
            }
        }

        // Process highest start index first to preserve range validity
        spans.sort { $0.range.location > $1.range.location }

        for span in spans {
            let nsText = text as NSString
            guard span.range.location + span.range.length <= nsText.length else { continue }

            switch span.kind {
            case .code:
                guard let contentRange = inlineCodeRegex?
                    .firstMatch(in: text, range: span.range)?
                    .range(at: 1) else { continue }
                let inner = nsText.substring(with: contentRange)
                var codeAttrs: [NSAttributedString.Key: Any] = [
                    .font: Theme.codeFont(size: 12),
                    .foregroundColor: Theme.fg,
                    .ligature: 0,
                    .backgroundColor: NSColor.white.withAlphaComponent(0.12),
                    codeSpanKey: true,
                ]
                let copyable = !inner.unicodeScalars.allSatisfy({ Self.isBlankOrInvisible($0) })
                    && inner.count <= maxCopyableInlineSpan
                    && !linkRanges.contains { NSIntersectionRange($0, span.range).length > 0 }
                if copyable {
                    spanCounter += 1
                    codeAttrs[inlineSpanKey] = spanCounter
                }
                str.replaceCharacters(in: span.range, with: NSAttributedString(string: inner, attributes: codeAttrs))

            case .bold:
                guard let contentRange = boldRegex?
                    .firstMatch(in: text, range: span.range)?
                    .range(at: 1) else { continue }
                let boldFont = NSFontManager.shared.convert(baseFont, toHaveTrait: .boldFontMask)
                let attrs: [NSAttributedString.Key: Any] = [
                    .font: boldFont,
                    .foregroundColor: Theme.fg,
                ]
                str.replaceCharacters(in: span.range, with: styled(attrs, keepingLinkFrom: str, at: contentRange))

            case .italic:
                let match = italicRegex?.firstMatch(in: text, range: span.range)
                let contentRange = match?.range(at: 1).location != NSNotFound
                    ? match?.range(at: 1)
                    : match?.range(at: 2)
                guard let contentRange = contentRange, contentRange.location != NSNotFound else { continue }
                let italicFont = NSFontManager.shared.convert(baseFont, toHaveTrait: .italicFontMask)
                let attrs: [NSAttributedString.Key: Any] = [
                    .font: italicFont,
                    .foregroundColor: Theme.fg,
                ]
                str.replaceCharacters(in: span.range, with: styled(attrs, keepingLinkFrom: str, at: contentRange))
            }
        }
        linkBareAddresses(in: str)
        for (range, target) in linkTargets(in: str) {
            str.removeAttribute(linkTargetKey, range: range)
            if case .open(let url) = TranscriptLinkPolicy.disposition(for: target) {
                str.addAttribute(.link, value: url, range: range)
            }
        }
    }

    // MARK: - Links

    /// `[text](target)`, one level of balanced parentheses in the target, no spaces in it. Bounded
    /// (a label of at most 512 characters, a target of at most `TranscriptLinkPolicy.maxURLLength` plus
    /// its scheme), so a wall of `[` in untrusted text cannot make the scan quadratic.
    private static let markdownLinkRegex = try? NSRegularExpression(
        pattern: #"\[([^\]\n]{0,512})\]\(((?:[^()\s]|\([^()\s]*\)){0,\#(TranscriptLinkPolicy.maxURLLength + 16)})\)"#)

    /// The `[text](target)` matches of `rx` (a pattern that starts with `[` and has `](` after the label), in
    /// order, at most `limit`. Found from each `](`, looking back at most 512 characters for the leftmost `[`
    /// with no `]` or line break between: one pass over the text, never a scan from every `[` of a wall of
    /// them (which ICU takes seconds for at 50,000 characters).
    ///
    /// `closeWithin`: for a pattern whose target is read up to a `)` with no line break before it (`linkRegex`):
    /// a `](` with no such `)` within that many characters is skipped without running `rx`. The next `)` and the
    /// next line break are each looked for once, not once per `](`, so a wall of `](` with no `)` near is one
    /// pass (it was `closeWithin` characters of `rx` per `](`).
    private static func linkMatches(_ rx: NSRegularExpression, in text: String, limit: Int,
                                    closeWithin reach: Int? = nil) -> [NSTextCheckingResult] {
        let ns = text as NSString
        var results: [NSTextCheckingResult] = []
        var lastEnd = 0
        var search = NSRange(location: 0, length: ns.length)
        // The next ")" and the next line break at or after the last place looked from; -1: not looked yet.
        var nextClose = -1, nextBreak = -1
        func next(_ unit: String, _ known: inout Int, from: Int) -> Int {
            if known == NSNotFound || known >= from { return known }
            known = ns.range(of: unit, options: .literal, range: NSRange(location: from, length: ns.length - from)).location
            return known
        }
        while results.count < limit {
            let found = ns.range(of: "](", options: .literal, range: search)
            guard found.location != NSNotFound else { break }
            search = NSRange(location: found.location + 2, length: ns.length - found.location - 2)
            let floor = max(found.location - 513, lastEnd)
            var start = -1
            var i = found.location - 1
            while i >= floor {
                let unit = ns.character(at: i)
                if unit == 0x5D || unit == 0x0A { break }   // ] or newline
                if unit == 0x5B { start = i }                  // [
                i -= 1
            }
            guard start >= 0 else { continue }
            if let reach {
                let close = next(")", &nextClose, from: found.location + 2)
                let lineBreak = next("\n", &nextBreak, from: found.location + 2)
                guard close != NSNotFound, close - (found.location + 2) <= reach,
                      lineBreak == NSNotFound || lineBreak > close else { continue }
            }
            guard let match = rx.firstMatch(in: text, options: .anchored,
                                            range: NSRange(location: start, length: ns.length - start))
            else { continue }
            results.append(match)
            lastEnd = NSMaxRange(match.range)
            // The next `](` to look for is after this match's end.
            if search.location < lastEnd { search = NSRange(location: lastEnd, length: ns.length - lastEnd) }
        }
        return results
    }

    /// Replace each `[text](target)` whose target the policy allows with `text`, marked as a link.
    /// A disallowed target leaves the Markdown as literal text, and so does a link written inside
    /// inline code.
    private static func applyMarkdownLinks(to str: NSMutableAttributedString) {
        guard let rx = markdownLinkRegex else { return }
        let text = str.string
        let ns = text as NSString
        let full = NSRange(location: 0, length: ns.length)
        let codeRanges = inlineCodeRegex?.matches(in: text, range: full).map(\.range) ?? []
        for match in linkMatches(rx, in: text, limit: TranscriptLinkPolicy.maxLinksPerText).reversed() {
            let label = match.range(at: 1)
            let target = match.range(at: 2)
            guard label.length > 0, !isImage(match.range, in: ns) else { continue }
            if codeRanges.contains(where: { NSLocationInRange(match.range.location, $0)
                                            || NSIntersectionRange($0, target).length > 0 }) { continue }
            let targetText = ns.substring(with: target)
            guard case .open = TranscriptLinkPolicy.disposition(for: targetText) else { continue }
            let linked = NSMutableAttributedString(attributedString: str.attributedSubstring(from: label))
            linked.addAttribute(linkTargetKey, value: targetText, range: NSRange(location: 0, length: linked.length))
            str.replaceCharacters(in: match.range, with: linked)
        }
    }

    /// Whether `text` has a link the renderer would make clickable (outside the question of code,
    /// which the renderer settles itself): a bare URL or address, or a `[text](target)` with an allowed target.
    static func containsLink(_ text: String) -> Bool {
        if !TranscriptLinkPolicy.detect(in: text).isEmpty { return true }
        guard text.contains("]("), let rx = markdownLinkRegex else { return false }
        let ns = text as NSString
        return linkMatches(rx, in: text, limit: TranscriptLinkPolicy.maxLinksPerText).contains { match in
            if case .open = TranscriptLinkPolicy.disposition(for: ns.substring(with: match.range(at: 2))) { return true }
            return false
        }
    }

    private static func isImage(_ range: NSRange, in text: NSString) -> Bool {
        range.location > 0 && text.character(at: range.location - 1) == 0x21   // "!"
    }

    /// Mark bare URLs and email addresses, in the stretches that are neither code nor already a link.
    private static func linkBareAddresses(in str: NSMutableAttributedString) {
        var stretches: [NSRange] = []
        str.enumerateAttributes(in: NSRange(location: 0, length: str.length)) { attrs, range, _ in
            if attrs[codeSpanKey] != nil || attrs[linkTargetKey] != nil { return }
            if let last = stretches.last, NSMaxRange(last) == range.location {
                stretches[stretches.count - 1] = NSUnionRange(last, range)
            } else {
                stretches.append(range)
            }
        }
        for stretch in stretches {
            let piece = (str.string as NSString).substring(with: stretch)
            for found in TranscriptLinkPolicy.detect(in: piece) {
                let range = NSRange(location: stretch.location + found.range.location, length: found.range.length)
                str.addAttribute(linkTargetKey, value: found.target, range: range)
            }
        }
    }

    private static func linkTargets(in str: NSAttributedString) -> [(NSRange, String)] {
        var runs: [(NSRange, String)] = []
        str.enumerateAttribute(linkTargetKey, in: NSRange(location: 0, length: str.length)) { value, range, _ in
            if let target = value as? String { runs.append((range, target)) }
        }
        return runs
    }

    /// The text of `source` at `range` in exactly `attrs` (the span's own look, as before links existed),
    /// plus the link mark `source` carries over it.
    private static func styled(_ attrs: [NSAttributedString.Key: Any],
                               keepingLinkFrom source: NSAttributedString, at range: NSRange) -> NSAttributedString {
        let piece = source.attributedSubstring(from: range)
        let result = NSMutableAttributedString(string: piece.string, attributes: attrs)
        piece.enumerateAttribute(linkTargetKey, in: NSRange(location: 0, length: piece.length)) { value, run, _ in
            if let value { result.addAttribute(linkTargetKey, value: value, range: run) }
        }
        return result
    }
}

// MARK: - MarkdownCardView

/// A styled card view that renders markdown content using `MarkdownRenderer`.
/// Appears as a rounded rectangle with `controlBackgroundColor` fill, a 1px
/// `separatorColor` border, and 12pt inner padding on all sides.
///
/// Self-sizes to content through `intrinsicContentSize`, measured off to the
/// side by a single shared text-layout stack.
///
/// ## Why not `layout()`
///
/// This view used to compute its height inside `layout()` and write it into an
/// active height constraint. Mutating a constraint constant *during* a layout
/// pass re-dirties the constraint engine and schedules another pass. Every
/// card's height feeds its turn, which feeds the document view, so each of N
/// cards re-invalidated a system whose variable count was O(N). That is the
/// mechanism behind the incident's `sample`: 100 % CPU sustained for a full
/// five-second window, effectively all of it in `CoreAutoLayout` /
/// `NSISEngine` (`expression_merge`, `NSISLinExpIncrementConstant`) — a solver
/// that never reached a fixed point rather than a transient spike.
///
/// Frame-positioned turn views also need a height that is knowable *before*
/// insertion, which a height discovered during layout cannot provide.
///
/// So: measurement happens in `measuredHeight(markdown:width:)` against one
/// shared `NSTextStorage`/`NSLayoutManager`/`NSTextContainer` (one per app, not
/// one per card), memoised in an `NSCache`. `layout()` now only sizes the text
/// container; it touches no constraint.
final class MarkdownCardView: NSView, NSTextViewDelegate {

    // TextKit 1 on purpose: the card is measured by an `NSLayoutManager` stack and
    // `NSTextBlock` (code block background) is TextKit 1 only; render and measure
    // must use the same engine.
    private let textView = MarkdownCardTextView(usingTextLayoutManager: false)
    private let markdown: String
    private let padding: CGFloat = 12
    /// Width the current `intrinsicContentSize` was computed for.
    private var measuredWidth: CGFloat = -1

    // Copy buttons (see "Code copy buttons" below).
    private let pasteboard: NSPasteboard
    private let codeBlocks: [MarkdownRenderer.CodeBlock]
    /// Each block's box in card coordinates, or nil when it must be recomputed.
    private var blockRects: [NSRect]?
    private var activeButtons: [Int: CodeCopyButton] = [:]
    private var spareButtons: [CodeCopyButton] = []
    private var clipObserver: NSObjectProtocol?

    // Inline span hover button (see "Inline code copy" below).
    private let inlineSpans: [MarkdownRenderer.InlineCodeSpan]
    private var inlineButton: CodeCopyButton?
    private var hoveredSpan: Int?
    private var inlineTrackingArea: NSTrackingArea?

    // Links (see "Links" below).
    /// What a click on a link does; tests replace its opener and gate seams.
    let linkHandler = TranscriptLinkHandler()
    private var linkHoverLabel: NSTextField?
    private(set) var hoveredLinkText: String?

    /// `textColor`: see `MarkdownRenderer.render`. `pasteboard` is where the code
    /// blocks' copy buttons write; tests inject their own.
    init(markdown: String, textColor: NSColor = Theme.fg, pasteboard: NSPasteboard = .general) {
        self.markdown = markdown
        self.pasteboard = pasteboard
        let rendered = MarkdownRenderer.renderBlocks(markdown, baseFont: NSFont.systemFont(ofSize: 13),
                                                     textColor: textColor)
        self.codeBlocks = rendered.codeBlocks
        self.inlineSpans = rendered.inlineCodeSpans
        super.init(frame: .zero)
        setupLayer()
        setupTextView()
        textView.textStorage?.setAttributedString(rendered.text)
    }

    deinit {
        if let inlineTrackingArea { removeTrackingArea(inlineTrackingArea) }
        if let clipObserver { NotificationCenter.default.removeObserver(clipObserver) }
    }

    // MARK: - Measurement

    /// One measuring stack for the whole app. Main-thread only.
    private static let measurer: (storage: NSTextStorage,
                                  layout: NSLayoutManager,
                                  container: NSTextContainer) = {
        let storage   = NSTextStorage()
        let layout    = NSLayoutManager()
        let container = NSTextContainer(size: NSSize(width: 100,
                                                     height: CGFloat.greatestFiniteMagnitude))
        container.lineFragmentPadding = 0
        container.widthTracksTextView = false
        layout.addTextContainer(container)
        storage.addLayoutManager(layout)
        return (storage, layout, container)
    }()

    private static let heightCache: NSCache<NSString, NSNumber> = {
        let cache = NSCache<NSString, NSNumber>()
        cache.countLimit = 2_000
        return cache
    }()

    /// Rendered height of `markdown` laid out to `width` points of card width.
    static func measuredHeight(markdown: String, width: CGFloat) -> CGFloat {
        let padding: CGFloat = 12
        let textWidth = max(width - padding * 2, 1)
        // Exact width, not rounded: text wraps differently at 279.2 and 279.7, so a
        // height cached for one must not answer for the other.
        let key = "\(markdown.hashValue)|\(textWidth)" as NSString
        if let cached = heightCache.object(forKey: key) { return CGFloat(cached.doubleValue) }

        let m = measurer
        m.container.size = NSSize(width: textWidth, height: .greatestFiniteMagnitude)
        m.storage.setAttributedString(
            MarkdownRenderer.render(markdown, baseFont: NSFont.systemFont(ofSize: 13)))
        m.layout.ensureLayout(for: m.container)
        let height = m.layout.usedRect(for: m.container).height + padding * 2

        heightCache.setObject(NSNumber(value: Double(height)), forKey: key)
        return height
    }

    /// The width this card will be laid out at, when the caller already knows
    /// it. See `WidthPresettable`.
    ///
    /// Without it the first `intrinsicContentSize` falls back to 400 pt,
    /// `layout()` then notices the real `bounds.width` and invalidates, and the
    /// correct height only arrives on a *second* solve — so every measurement
    /// of every markdown block paid for two. The width was never actually
    /// unknown: it is the block width `ChatTurnView` computes arithmetically
    /// before anything is built.
    var presetWidth: CGFloat? {
        didSet {
            guard presetWidth != oldValue else { return }
            invalidateIntrinsicContentSize()
        }
    }

    override var intrinsicContentSize: NSSize {
        let width = presetWidth ?? (bounds.width > 0 ? bounds.width : 400)
        return NSSize(width: NSView.noIntrinsicMetric,
                      height: Self.measuredHeight(markdown: markdown, width: width))
    }

    required init?(coder: NSCoder) { fatalError() }

    // MARK: - Setup

    private func setupLayer() {
        wantsLayer = true
        updateLayerColors()
        layer?.cornerRadius = 8
        layer?.borderWidth  = 1
    }

    private func setupTextView() {
        textView.isEditable                 = false
        textView.isSelectable               = true  // copyable
        textView.applyTranscriptSelectionTheme()
        // Always-dark theme: keeps the unemphasised (inactive) selection grey dark too.
        textView.appearance                 = NSAppearance(named: .darkAqua)
        textView.drawsBackground            = false
        textView.isHorizontallyResizable    = false
        // The card sizes the text view by frame (see `layout()`), so the text view
        // must not resize itself to its text as well.
        textView.isVerticallyResizable      = false
        textView.textContainerInset         = NSSize(width: 0, height: 0)
        textView.textContainer?.widthTracksTextView = true
        textView.textContainer?.lineFragmentPadding = 0
        textView.translatesAutoresizingMaskIntoConstraints = true
        textView.delegate = self
        // Links come from our policy and nowhere else: no data detector, no automatic link detection.
        textView.isAutomaticLinkDetectionEnabled = false
        textView.isAutomaticDataDetectionEnabled = false
        textView.enabledTextCheckingTypes = 0
        // The context menu's Open Link goes through the same gate and sheet as a click.
        textView.onOpenLink = { [weak self] link, index in
            self?.activateLink(link, at: index, event: NSApp.currentEvent, fromContextMenu: true)
        }
        textView.linkTextAttributes = [
            .foregroundColor: Theme.cornflower,
            .underlineStyle: NSUnderlineStyle.single.rawValue,
            .cursor: NSCursor.pointingHand,
        ]
        addSubview(textView)
    }

    // MARK: - Layout

    override func layout() {
        super.layout()

        let textWidth = max(bounds.width - padding * 2, 1)
        // Fill the card's interior. The text view used to be pinned only at its
        // top and sides and left to find its own height, but an `NSTextView`
        // reports no intrinsic height, so until AppKit happened to resize it
        // it was a zero-height sliver: a mouse-down over the paragraph hit the
        // card instead of the text view and nothing could be selected.
        textView.frame = NSRect(x: padding, y: padding, width: textWidth,
                                height: max(bounds.height - padding * 2, 0))
        // Wrap at the width the card's height was measured at when the two agree
        // to within the re-measure tolerance below. Wrapping at the exact bounds
        // width instead let a half-point difference re-wrap onto one more line
        // than the height allowed for, and the text view (not vertically
        // resizable) clipped it.
        let measuredAt = presetWidth ?? (measuredWidth > 0 ? measuredWidth : bounds.width)
        let wrapWidth = abs(measuredAt - bounds.width) <= 0.5 ? measuredAt : bounds.width
        textView.textContainer?.containerSize = NSSize(
            width: max(wrapWidth - padding * 2, 1),
            height: CGFloat.greatestFiniteMagnitude
        )

        // Height follows width, and width is only known once laid out. Invalidating
        // the *intrinsic* size is the sanctioned way to say so — unlike writing a
        // constraint constant, it converges: the next pass sees an unchanged width
        // and invalidates nothing.
        if abs(bounds.width - measuredWidth) > 0.5 {
            measuredWidth = bounds.width
            invalidateIntrinsicContentSize()
        }

        blockRects = nil
        updateCopyButtons()
        positionInlineButton()
        reevaluateInlineHover()
    }

    // MARK: - Window attachment

    /// Forces a fresh layout ensure + redraw the moment this view has a real window.
    ///
    /// `ReplView.measure()` measures a brand-new turn's whole island — including
    /// every `MarkdownCardView` nested inside it — while it is completely
    /// detached: no superview, no window, ever (see that function's own doc
    /// comment). That's deliberate and necessary for the virtualizer, which
    /// needs each turn's exact height *before* it can be positioned. But it
    /// means this card's `textView` computes its glyph layout for the very
    /// first time while windowless, and a card carrying a large, real turn
    /// (the kind big enough to actually notice) has been observed rendering
    /// as an empty box at the right size once finally attached — correct
    /// geometry, nothing painted. `invalidateLayout` + `ensureLayout` here,
    /// at the one moment `window` actually becomes non-nil, forces AppKit to
    /// redo (not just reuse) the glyph generation with a real window/screen
    /// behind it, regardless of the precise reason the windowless pass left
    /// it unpainted.
    override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        observeEnclosingClipView()
        // After the forced layout below, whichever way this returns.
        defer {
            blockRects = nil
            updateCopyButtons()
            if window == nil {
                updateLinkHover(at: nil)
                setHoveredSpan(nil)
                removeInlineTrackingArea()
            }
        }
        guard window != nil,
              let layoutManager = textView.layoutManager,
              let textContainer = textView.textContainer,
              let storage = textView.textStorage
        else { return }
        layoutManager.invalidateLayout(forCharacterRange: NSRange(location: 0, length: storage.length),
                                        actualCharacterRange: nil)
        layoutManager.ensureLayout(for: textContainer)
        textView.needsDisplay = true
        needsDisplay = true
    }

    override func viewDidMoveToSuperview() {
        super.viewDidMoveToSuperview()
        observeEnclosingClipView()
    }

    // MARK: - Code copy buttons

    /// Live copy buttons, top to bottom. Exists for tests.
    var codeCopyButtons: [CodeCopyButton] {
        activeButtons.values.sorted { $0.frame.maxY > $1.frame.maxY }
    }

    /// Buttons are overlays: frame-positioned subviews that never take part in
    /// measuring or in the text layout. They exist only while the card is in a
    /// window and only for blocks near the visible region, taken from a pool, so a
    /// message with hundreds of blocks in an 18k-tall transcript holds a handful.
    private func updateCopyButtons() {
        guard window != nil, !codeBlocks.isEmpty else {
            releaseCopyButtons(where: { _ in true })
            return
        }
        let region = activeRegion
        guard !region.isEmpty else {
            releaseCopyButtons(where: { _ in true })
            return
        }
        let rects = blockRects ?? computeBlockRects()
        blockRects = rects

        let wanted = rects.indices.filter { rects[$0].intersects(region) }
        let wantedSet = Set(wanted)
        releaseCopyButtons(where: { !wantedSet.contains($0) })

        for index in wanted {
            let button = activeButtons[index] ?? dequeueButton()
            if activeButtons[index] == nil {
                button.configure(code: codeBlocks[index].code)
                activeButtons[index] = button
                addSubview(button)
            }
            let frame = CodeCopyButton.frame(inBlock: rects[index])
            if button.frame != frame { button.frame = frame }
        }
    }

    /// The part of the card worth giving buttons: what the enclosing scroll view
    /// shows, plus a margin so a button is already there when it scrolls in.
    private var activeRegion: NSRect {
        let margin: CGFloat = 200
        guard let clip = enclosingScrollView?.contentView else { return bounds }
        return convert(clip.bounds, from: clip).insetBy(dx: 0, dy: -margin).intersection(bounds)
    }

    private func releaseCopyButtons(where shouldRelease: (Int) -> Bool) {
        for index in activeButtons.keys.filter(shouldRelease) {
            guard let button = activeButtons.removeValue(forKey: index) else { continue }
            button.removeFromSuperview()
            button.reset()
            spareButtons.append(button)
        }
    }

    private func dequeueButton() -> CodeCopyButton {
        spareButtons.popLast() ?? CodeCopyButton(pasteboard: pasteboard)
    }

    /// Each code block's box (padding included, margin excluded), in card
    /// coordinates, spanning the text container's width.
    private func computeBlockRects() -> [NSRect] {
        guard let layoutManager = textView.layoutManager,
              let container = textView.textContainer,
              let storage = textView.textStorage
        else { return [] }
        let origin = textView.textContainerOrigin
        let width = container.size.width

        return codeBlocks.map { block in
            let glyphs = layoutManager.glyphRange(forCharacterRange: block.range, actualCharacterRange: nil)
            let textBlock = (storage.attribute(.paragraphStyle, at: block.range.location, effectiveRange: nil)
                as? NSParagraphStyle)?.textBlocks.first
            var rect = textBlock.map { layoutManager.boundsRect(for: $0, glyphRange: glyphs) } ?? .zero
            if rect.isEmpty || rect.isInfinite {
                rect = layoutManager.boundingRect(forGlyphRange: glyphs, in: container).insetBy(dx: -8, dy: -8)
            }
            // The block spans the container's full width (content width 100 %).
            rect = NSRect(x: 0, y: rect.minY, width: width, height: rect.height)
                .offsetBy(dx: origin.x, dy: origin.y)
            return convert(rect, from: textView)
        }
    }

    /// Scrolling moves the card inside its clip view without laying it out, so the
    /// clip view's bounds are what say which blocks are in view.
    private func observeEnclosingClipView() {
        if let clipObserver { NotificationCenter.default.removeObserver(clipObserver) }
        clipObserver = nil
        guard window != nil, let clip = enclosingScrollView?.contentView else { return }
        clip.postsBoundsChangedNotifications = true
        clipObserver = NotificationCenter.default.addObserver(
            forName: NSView.boundsDidChangeNotification, object: clip, queue: nil
        ) { [weak self] _ in
            self?.updateCopyButtons()
            self?.reevaluateInlineHover()
        }
    }

    // MARK: - Inline code copy

    /// The hover button, when one is showing. Exists for tests.
    var inlineCopyButton: CodeCopyButton? { hoveredSpan == nil ? nil : inlineButton }

    /// Which copyable span the pointer is over (`pointInCard`, nil when it left the card).
    /// The button itself counts as part of its span, so moving onto it keeps it.
    func updateInlineHover(at pointInCard: NSPoint?) {
        guard let point = pointInCard, !inlineSpans.isEmpty else { return setHoveredSpan(nil) }
        if hoveredSpan != nil, inlineButton?.frame.contains(point) == true { return }
        // Text under the pointer wins over the current span's slack, so a neighbour stays reachable.
        func overText(_ index: Int) -> Bool { inlineSpanRects(index).contains { $0.contains(point) } }
        if let current = hoveredSpan, overText(current) { return }
        if let other = inlineSpans.indices.first(where: overText) { return setHoveredSpan(other) }
        if let current = hoveredSpan, inlineHoverRect(for: current).contains(point) { return }
        setHoveredSpan(nil)
    }

    /// Where the pointer is, in card coordinates; tests replace it.
    var pointerLocationProvider: (() -> NSPoint?)?

    /// Content moved under a stationary pointer (scroll, relayout): no mouseMoved arrives, so ask again.
    private func reevaluateInlineHover() {
        guard !inlineSpans.isEmpty, window != nil else { return }
        let point: NSPoint?
        if let pointerLocationProvider {
            point = pointerLocationProvider()
        } else {
            point = window.map { convert($0.mouseLocationOutsideOfEventStream, from: nil) }
        }
        guard let point, bounds.contains(point) else { return setHoveredSpan(nil) }
        updateInlineHover(at: point)
    }

    private func removeInlineTrackingArea() {
        if let inlineTrackingArea { removeTrackingArea(inlineTrackingArea) }
        inlineTrackingArea = nil
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        removeInlineTrackingArea()
        guard window != nil, !inlineSpans.isEmpty || !linkRanges.isEmpty else { return }
        let area = NSTrackingArea(rect: .zero,
                                  options: [.mouseMoved, .mouseEnteredAndExited, .activeAlways, .inVisibleRect],
                                  owner: self, userInfo: nil)
        addTrackingArea(area)
        inlineTrackingArea = area
    }

    override func mouseMoved(with event: NSEvent) {
        let point = convert(event.locationInWindow, from: nil)
        updateInlineHover(at: point)
        updateLinkHover(at: point)
    }

    override func mouseExited(with event: NSEvent) {
        setHoveredSpan(nil)
        updateLinkHover(at: nil)
    }

    private func setHoveredSpan(_ index: Int?) {
        guard index != hoveredSpan else { return }
        hoveredSpan = index
        guard let index else {
            inlineButton?.removeFromSuperview()
            inlineButton?.reset()
            return
        }
        let button = inlineButton ?? CodeCopyButton(pasteboard: pasteboard)
        inlineButton = button
        button.configure(code: inlineSpans[index].text)
        addSubview(button)
        positionInlineButton()
    }

    private func positionInlineButton() {
        guard let index = hoveredSpan, let button = inlineButton,
              let rect = inlineSpanLastFragment(index) else { return }
        // Overlay at the end of the span's last line, kept inside the card so it can never widen it.
        let side = CodeCopyButton.side
        let x = min(rect.maxX + 2, max(bounds.width - side - 2, 0))
        let frame = NSRect(x: x, y: rect.midY - side / 2, width: side, height: side)
        if button.frame != frame { button.frame = frame }
    }

    /// The span's line fragments, in card coordinates.
    private func inlineSpanRects(_ index: Int) -> [NSRect] {
        guard let layoutManager = textView.layoutManager, let container = textView.textContainer,
              inlineSpans.indices.contains(index) else { return [] }
        var count = 0
        let none = NSRange(location: NSNotFound, length: 0)
        guard let rects = layoutManager.rectArray(forCharacterRange: inlineSpans[index].range,
                                                  withinSelectedCharacterRange: none,
                                                  in: container, rectCount: &count),
              count > 0 else { return [] }
        let origin = textView.textContainerOrigin
        return (0..<count).map { convert(rects[$0].offsetBy(dx: origin.x, dy: origin.y), from: textView) }
    }

    private func inlineSpanLastFragment(_ index: Int) -> NSRect? { inlineSpanRects(index).last }

    /// Where the pointer counts as "over" a span: any of its line fragments, its button, and the
    /// slack between the last fragment and the button (the button is taller than a line fragment).
    private func inlineHoverRect(for index: Int) -> InlineHoverArea {
        var rects = inlineSpanRects(index)
        if hoveredSpan == index, let button = inlineButton, let last = rects.last {
            rects.append(last.union(button.frame).insetBy(dx: -4, dy: -4))
        }
        return InlineHoverArea(rects: rects)
    }

    // MARK: - Links

    /// The rendered text, with its `.link` runs. Exists for tests.
    var renderedText: NSAttributedString { textView.attributedString() }

    /// The link runs' ranges, in order. Exists for tests.
    var linkRanges: [NSRange] {
        guard let storage = textView.textStorage else { return [] }
        var ranges: [NSRange] = []
        storage.enumerateAttribute(.link, in: NSRange(location: 0, length: storage.length)) { value, range, _ in
            if value != nil { ranges.append(range) }
        }
        return ranges
    }

    /// The text view. Exists for tests.
    var linkTextView: NSTextView { textView }

    /// The link in keyboard focus: the one the selection is exactly.
    var focusedLink: NSRange? { linkRanges.first { NSEqualRanges($0, textView.selectedRange()) } }

    /// Move the focus (the selection) to the next or previous link. False when there is none that
    /// way, so the Tab goes on to the next view.
    @discardableResult
    func focusLink(backwards: Bool) -> Bool {
        let links = linkRanges
        guard !links.isEmpty else { return false }
        let current = links.firstIndex { NSEqualRanges($0, textView.selectedRange()) }
        let next = backwards ? (current ?? links.count) - 1 : (current ?? -1) + 1
        guard links.indices.contains(next) else { return false }
        textView.setSelectedRange(links[next])
        textView.scrollRangeToVisible(links[next])
        return true
    }

    /// Return on the link in focus: the same path as a click (gate, sheet, open). False when no link is in focus.
    @discardableResult
    func activateFocusedLink(event: NSEvent?) -> Bool {
        guard let link = focusedLink,
              let value = textView.textStorage?.attribute(.link, at: link.location, effectiveRange: nil)
        else { return false }
        activateLink(value, at: link.location, event: event)
        return true
    }

    /// Tab and Shift-Tab step through the links, Return opens the one in focus; anything else is the text view's.
    func textView(_ textView: NSTextView, doCommandBy commandSelector: Selector) -> Bool {
        switch commandSelector {
        case #selector(NSResponder.insertTab(_:)): return focusLink(backwards: false)
        case #selector(NSResponder.insertBacktab(_:)): return focusLink(backwards: true)
        case #selector(NSResponder.insertNewline(_:)): return activateFocusedLink(event: NSApp.currentEvent)
        default: return false
        }
    }

    /// A point inside link `index`'s first line fragment, in card coordinates. Exists for tests.
    func pointInLink(_ index: Int) -> NSPoint? {
        guard linkRanges.indices.contains(index) else { return nil }
        return linkFragmentRect(linkRanges[index]).map { NSPoint(x: $0.minX + 2, y: $0.midY) }
    }

    // The one place a link click is claimed. A click on a link is the link's; a future ⌘+click on a
    // run icon (Run Command) is a different view's and must not pass through here.
    func textView(_ textView: NSTextView, clickedOnLink link: Any, at charIndex: Int) -> Bool {
        activateLink(link, at: charIndex,
                     event: TranscriptLinkHandler.clickEvent(NSApp.currentEvent, atCharacter: charIndex, in: textView))
    }

    /// A click (or Return) on the link at `index`: the handler gates it, checks the text against the
    /// target and opens it.
    @discardableResult
    func activateLink(_ link: Any, at index: Int, event: NSEvent?, fromContextMenu: Bool = false) -> Bool {
        let found = textView.textStorage.flatMap { TranscriptLinkHandler.link(in: $0, at: index) }
        return linkHandler.activate(link: link, visibleText: found?.text, readAs: found?.readAs, in: textView,
                                    event: event, fromContextMenu: fromContextMenu)
    }

    /// Show the real target under a hovered link, host emphasised (`nil` hides it).
    func updateLinkHover(at pointInCard: NSPoint?) {
        guard let point = pointInCard, let hit = linkHit(atCardPoint: point),
              let url = hit.value as? URL else {
            linkHoverLabel?.removeFromSuperview()
            hoveredLinkText = nil
            return
        }
        let target = TranscriptLinkPolicy.displayTarget(url)
        guard target.text != hoveredLinkText || linkHoverLabel?.superview == nil else { return }
        hoveredLinkText = target.text
        let label = linkHoverLabel ?? Self.makeLinkHoverLabel()
        linkHoverLabel = label
        label.attributedStringValue = Self.hoverText(target.text, hostRange: target.hostRange)
        // As wide as the text needs, at most the card; past that it wraps (by character, so even a host
        // wider than the card shows whole) and never truncates.
        let inset: CGFloat = 12
        let width = max(bounds.width, 1)
        let wanted = label.cell?.cellSize(forBounds: NSRect(x: 0, y: 0, width: width - inset, height: .greatestFiniteMagnitude))
            ?? label.intrinsicContentSize
        let size = NSSize(width: min(wanted.width + inset, width), height: wanted.height + 6)
        let x = min(max(hit.rect.minX, 0), max(bounds.width - size.width, 0))
        // Below the link's line; above it when that would leave the card.
        let below = hit.rect.minY - size.height - 2
        label.frame = NSRect(x: x, y: below >= 0 ? below : hit.rect.maxY + 2, width: size.width, height: size.height)
        if label.superview == nil { addSubview(label) }
    }

    /// The hover label while it shows. Exists for tests.
    var linkHoverLabelView: NSTextField? { linkHoverLabel?.superview == nil ? nil : linkHoverLabel }

    /// What the hover label says: the target in muted text, the host bold and bright.
    static func hoverText(_ text: String, hostRange: NSRange?) -> NSAttributedString {
        let result = NSMutableAttributedString(string: text, attributes: [
            .font: NSFont.systemFont(ofSize: 11),
            .foregroundColor: Theme.fgMuted,
        ])
        if let hostRange, NSMaxRange(hostRange) <= result.length {
            result.addAttributes([.font: NSFont.systemFont(ofSize: 11, weight: .bold),
                                  .foregroundColor: Theme.fg], range: hostRange)
        }
        return result
    }

    private static func makeLinkHoverLabel() -> NSTextField {
        let label = NSTextField(labelWithString: "")
        // Wraps by character and never truncates: the end of a long host is what the operator needs most.
        // (`wraps` resets the line break mode, so it comes first.)
        label.cell?.wraps = true
        label.cell?.isScrollable = false
        label.lineBreakMode = .byCharWrapping
        label.maximumNumberOfLines = 0
        label.alignment = .left
        label.wantsLayer = true
        label.layer?.backgroundColor = Theme.bgBar.cgColor
        label.layer?.borderColor = Theme.borderInactive.cgColor
        label.layer?.borderWidth = 1
        label.layer?.cornerRadius = 4
        // The link itself is what VoiceOver reads; the label only repeats it.
        label.setAccessibilityElement(false)
        return label
    }

    /// The link under `point` (card coordinates): its value and its line fragment's rect in card coordinates.
    private func linkHit(atCardPoint point: NSPoint) -> (value: Any, rect: NSRect)? {
        guard let hit = textView.linkHit(atViewPoint: textView.convert(point, from: self)) else { return nil }
        return (hit.value, convert(hit.rect, from: textView))
    }

    private func linkFragmentRect(_ range: NSRange) -> NSRect? {
        guard let layoutManager = textView.layoutManager, let container = textView.textContainer else { return nil }
        let glyphs = layoutManager.glyphRange(forCharacterRange: NSRange(location: range.location, length: 1),
                                              actualCharacterRange: nil)
        let origin = textView.textContainerOrigin
        let rect = layoutManager.boundingRect(forGlyphRange: glyphs, in: container)
        return convert(rect.offsetBy(dx: origin.x, dy: origin.y), from: textView)
    }

    // MARK: - Appearance

    /// Fixed dark-theme colors, not `NSColor.controlBackgroundColor`/`.separatorColor`.
    ///
    /// This card used to use those system-adaptive colors, which resolve against
    /// the Mac's actual System Settings ▸ Appearance — light or dark — rather
    /// than Nostromo's own always-dark theme (every sibling view in this file's
    /// pane, `ToolResultView`, `ToolCallChipView`, etc., hardcodes a literal
    /// `Theme`/`NSColor(white:...)` value for exactly this reason: these surfaces
    /// are drawn dark by construction. `AppAppearance` now pins `NSApp.appearance`
    /// to Dark Aqua, which is what makes system-drawn labels readable on them, but
    /// the fixed colours stay so a card never depends on that pin). Under a Light
    /// appearance, `.controlBackgroundColor` resolves to near-white with
    /// near-black text — a card that looks blank at a glance sitting incongruously
    /// in Nostromo's otherwise-dark UI. There is no longer an appearance-change
    /// override here because these colors no longer depend on it.
    private func updateLayerColors() {
        layer?.backgroundColor = Theme.bgBar.cgColor
        layer?.borderColor     = Theme.borderInactive.withAlphaComponent(0.6).cgColor
    }
}

private struct InlineHoverArea {
    let rects: [NSRect]
    func contains(_ point: NSPoint) -> Bool { rects.contains { $0.contains(point) } }
}

// MARK: - CodeCopyButton

/// The copy icon at a fenced code block's top-right corner. Muted at rest, bright
/// on hover, and `checkmark` for a moment after a copy. It never takes first
/// responder, so clicking it leaves the transcript's text selection and focus alone.
final class CodeCopyButton: NSButton {

    static let side: CGFloat = 18
    static let inset: CGFloat = 6
    static let restingAlpha: CGFloat = 0.5
    static let copyLabel = "Copy code"
    static let copiedLabel = "Copied"

    /// Where the button sits for a code block whose box is `blockRect`: its top-right
    /// corner inset by `inset`, kept inside the box.
    static func frame(inBlock blockRect: NSRect) -> NSRect {
        let x = max(blockRect.maxX - inset - side, blockRect.minX)
        let y = max(blockRect.maxY - inset - side, blockRect.minY)
        return NSRect(x: x, y: y, width: side, height: side)
    }

    private(set) var code = ""
    private(set) var isShowingCopied = false
    /// SF Symbol currently shown: `doc.on.doc`, or `checkmark` after a copy.
    private(set) var symbolName = "doc.on.doc"
    /// How long `checkmark` stays after a copy.
    var feedbackDuration: TimeInterval = 1.2
    /// How the feedback reset is scheduled; tests replace it to run the work by hand, on no clock.
    var scheduleReset: (TimeInterval, DispatchWorkItem) -> Void = { delay, work in
        DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: work)
    }

    private let pasteboard: NSPasteboard
    private var resetWork: DispatchWorkItem?
    private var hoverArea: NSTrackingArea?

    init(pasteboard: NSPasteboard) {
        self.pasteboard = pasteboard
        super.init(frame: NSRect(x: 0, y: 0, width: Self.side, height: Self.side))
        isBordered = false
        imagePosition = .imageOnly
        imageScaling = .scaleNone
        focusRingType = .none
        refusesFirstResponder = true
        contentTintColor = Theme.fgMuted
        target = self
        action = #selector(clicked)
        setAccessibilityRole(.button)
        reset()
    }

    required init?(coder: NSCoder) { fatalError() }

    override var acceptsFirstResponder: Bool { false }
    override func becomeFirstResponder() -> Bool { false }

    /// A click on a transcript in a background window copies straight away.
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    /// Points the button at another block (it comes from a pool).
    func configure(code: String) {
        self.code = code
        reset()
    }

    /// Back to the resting look: copy icon, dim, no pending feedback reset.
    func reset() {
        resetWork?.cancel()
        resetWork = nil
        isShowingCopied = false
        show(symbol: "doc.on.doc", tip: Self.copyLabel)
        setHovered(false)
    }

    func setHovered(_ hovered: Bool) {
        alphaValue = hovered ? 1 : Self.restingAlpha
    }

    /// What a click does: put `code` on the pasteboard as a string, show the check.
    func copyCode() {
        pasteboard.clearContents()
        pasteboard.setString(code, forType: .string)

        isShowingCopied = true
        show(symbol: "checkmark", tip: Self.copiedLabel)
        resetWork?.cancel()
        let work = DispatchWorkItem { [weak self] in
            guard let self else { return }
            self.isShowingCopied = false
            self.resetWork = nil
            self.show(symbol: "doc.on.doc", tip: Self.copyLabel)
        }
        resetWork = work
        scheduleReset(feedbackDuration, work)
    }

    override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let hoverArea { removeTrackingArea(hoverArea) }
        let area = NSTrackingArea(rect: .zero,
                                  options: [.mouseEnteredAndExited, .activeAlways, .inVisibleRect],
                                  owner: self, userInfo: nil)
        addTrackingArea(area)
        hoverArea = area
    }

    override func mouseEntered(with event: NSEvent) { setHovered(true) }
    override func mouseExited(with event: NSEvent) { setHovered(false) }

    override func accessibilityLabel() -> String? { Self.copyLabel }

    override func accessibilityPerformPress() -> Bool {
        copyCode()
        return true
    }

    @objc private func clicked() { copyCode() }

    private func show(symbol: String, tip: String) {
        symbolName = symbol
        image = NSImage(systemSymbolName: symbol, accessibilityDescription: Self.copyLabel)?
            .withSymbolConfiguration(NSImage.SymbolConfiguration(pointSize: 14, weight: .regular))
        toolTip = tip
    }
}


// MARK: - MarkdownCardTextView

/// The card's text view: an `NSTextView` that cannot be made to load a link.
///
/// - A force click or three-finger tap (`quickLook(with:)`) and Look Up (`showDefinition`) on a link
///   would preview the page: a load of the target with no gate and no sheet. Neither does anything here.
/// - AppKit's own "Open Link" menu item opens through `clicked(onLink:)` with the menu's event, which the
///   person-only gate refuses (silently). On a link, the menu gets one Open Link of ours instead, which
///   opens through the same gate with a context-menu pick (the mismatch sheet still applies). "Copy Link"
///   is left alone: it copies the real target.
///
/// App-control and the QA checks see this class by its own name (`MarkdownCardTextView`, in the `hittest`
/// chain and the tree), not as `NSTextView`: it is an `NSTextView`, and everything that asks `as? NSTextView`
/// still finds it.
final class MarkdownCardTextView: NSTextView {
    /// Open Link chosen from the context menu: the link's value and a character index in it.
    var onOpenLink: ((_ link: Any, _ index: Int) -> Void)?

    override func quickLook(with event: NSEvent) {}

    override func showDefinition(for attrString: NSAttributedString?, at textBaselineOrigin: NSPoint) {
        guard !hasLink(attrString), !selectionTouchesLink(selectedRange()) else { return }
        super.showDefinition(for: attrString, at: textBaselineOrigin)
    }

    override func menu(for event: NSEvent) -> NSMenu? {
        let menu = super.menu(for: event)
        guard let menu, let hit = linkHit(atViewPoint: convert(event.locationInWindow, from: nil)) else { return menu }
        // AppKit may or may not offer its own Open Link here; either way the menu gets exactly one, ours, first.
        for (position, item) in menu.items.enumerated().reversed() where item.isOpenLinkItem { menu.removeItem(at: position) }
        let own = NSMenuItem(title: "Open Link", action: #selector(openLinkFromMenu(_:)), keyEquivalent: "")
        own.target = self
        own.representedObject = LinkChoice(value: hit.value, index: hit.index)
        menu.insertItem(own, at: 0)
        return menu
    }

    private final class LinkChoice: NSObject {
        let value: Any
        let index: Int
        init(value: Any, index: Int) { self.value = value; self.index = index }
    }

    @objc private func openLinkFromMenu(_ sender: NSMenuItem) {
        guard let choice = sender.representedObject as? LinkChoice else { return }
        onOpenLink?(choice.value, choice.index)
    }

    private func hasLink(_ text: NSAttributedString?) -> Bool {
        guard let text, text.length > 0 else { return false }
        var found = false
        text.enumerateAttribute(.link, in: NSRange(location: 0, length: text.length)) { value, _, stop in
            if value != nil { found = true; stop.pointee = true }
        }
        return found
    }

    private func selectionTouchesLink(_ range: NSRange) -> Bool {
        guard let textStorage, range.location != NSNotFound, NSMaxRange(range) <= textStorage.length else { return false }
        return hasLink(textStorage.attributedSubstring(from: range))
    }
}

extension NSTextView {

    /// The link under `point` (this view's coordinates): its value, the index of the character hit and
    /// that glyph's rect, in this view's coordinates.
    func linkHit(atViewPoint point: NSPoint) -> (value: Any, index: Int, rect: NSRect)? {
        guard let layoutManager, let textContainer, let textStorage, textStorage.length > 0 else { return nil }
        let origin = textContainerOrigin
        let local = NSPoint(x: point.x - origin.x, y: point.y - origin.y)
        let glyph = layoutManager.glyphIndex(for: local, in: textContainer, fractionOfDistanceThroughGlyph: nil)
        guard glyph < layoutManager.numberOfGlyphs else { return nil }
        let glyphRect = layoutManager.boundingRect(forGlyphRange: NSRange(location: glyph, length: 1), in: textContainer)
        guard glyphRect.contains(local) else { return nil }
        let index = layoutManager.characterIndexForGlyph(at: glyph)
        guard index < textStorage.length, let value = textStorage.attribute(.link, at: index, effectiveRange: nil) else { return nil }
        return (value, index, glyphRect.offsetBy(dx: origin.x, dy: origin.y))
    }
}

extension NSMenuItem {

    /// AppKit's "Open Link" item (the title is localised; the action name is the steadier mark).
    var isOpenLinkItem: Bool {
        if let action, NSStringFromSelector(action).lowercased().contains("openlink") { return true }
        return title == "Open Link"
    }
}
