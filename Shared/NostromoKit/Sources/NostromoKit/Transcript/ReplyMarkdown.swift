import Foundation

// An agent's reply as a flat list of display blocks, for the phone's hosted chat.
//
// Built from `PlanMarkdown` (the Kit's hardened markdown reader): it sanitises the text and every
// span, drops image URLs and bounds nesting. This file adds the flattening a phone view wants (one
// `ForEach`, no recursion), the caps with a literal fallback, and a rule that nothing here can open
// or fetch anything: a run has no URL, a link's destination is only ever shown as text.
// Pure Foundation. No UI types.

// MARK: - Model

public enum ReplyRendering: Equatable, Sendable {
    case rich([ReplyBlock])
    /// The text as it is, sanitised (`FoldTextSanitizer.sanitizeMultiline`), no markdown applied.
    case literal(String, reason: LiteralReason)

    public enum LiteralReason: Equatable, Sendable { case blank, tooLong, tooManyBlocks }
}

public struct ReplyBlock: Equatable, Sendable, Identifiable {
    /// Document order, 0-based, the same for the same text.
    public let id: Int
    /// List nesting, at most `ReplyMarkdown.maxIndent`.
    public let indent: Int
    /// Enclosing block quotes, at most `ReplyMarkdown.maxIndent`.
    public let quoteDepth: Int
    public let kind: Kind

    public enum Kind: Equatable, Sendable {
        case heading(level: Int, runs: [ReplyRun])
        case paragraph([ReplyRun])
        case listItem(marker: String, spoken: String, runs: [ReplyRun])
        case code(lang: String?, text: String)
        /// One data row. `position` is 1-based; `count` is the number of data rows.
        case tableRow(cells: [ReplyTableCell], position: Int, count: Int)
        case rule
    }
}

public struct ReplyTableCell: Equatable, Sendable {
    /// The plain text of the header cell of this column; empty when the header has no such column.
    public let header: String
    public let runs: [ReplyRun]
}

public struct ReplyRun: Equatable, Sendable {
    public let text: String
    public let style: Style

    public struct Style: OptionSet, Equatable, Sendable {
        public let rawValue: Int
        public init(rawValue: Int) { self.rawValue = rawValue }

        public static let bold = Style(rawValue: 1 << 0)
        public static let italic = Style(rawValue: 1 << 1)
        public static let code = Style(rawValue: 1 << 2)
        public static let strike = Style(rawValue: 1 << 3)
        /// The " (url)" text that follows a link's own text. Text only; nothing opens it.
        public static let linkTarget = Style(rawValue: 1 << 4)
        public static let image = Style(rawValue: 1 << 5)

        /// Drawn in the secondary colour: a link's shown destination and an image's placeholder.
        public var isMuted: Bool { !isDisjoint(with: [.linkTarget, .image]) }
    }
}

/// Words the reply view speaks or shows.
public enum ReplyMarkdownCopy {
    public static let spokenBullet = "Bullet"
    public static let spokenUnchecked = "Unchecked"
    public static let spokenChecked = "Checked"
    public static let longReplyNotice = "Long reply, shown as plain text."

    public static func codeLabel(_ lang: String) -> String { "Code, \(lang)" }

    public static func tableRowLabel(position: Int, count: Int) -> String { "Row \(position) of \(count)." }
}

// MARK: - Rendering

public enum ReplyMarkdown {
    /// Bytes of UTF-8; a reply above this is shown literally.
    public static let maxRichUTF8 = 32_768
    /// Display blocks; a reply with more is shown literally.
    public static let maxBlocks = 400
    /// Deeper list nesting and quote nesting are drawn at this level.
    public static let maxIndent = 4

    public static func render(_ text: String) -> ReplyRendering {
        guard text.utf8.count <= maxRichUTF8 else {
            return .literal(FoldTextSanitizer.sanitizeMultiline(text), reason: .tooLong)
        }
        let clean = FoldTextSanitizer.sanitizeMultiline(text)
        guard !clean.allSatisfy(\.isWhitespace) else { return .literal(clean, reason: .blank) }
        let document = PlanMarkdown.parse(escapingHTMLBlocks(clean), softBreaks: .lineBreak)
        var flattener = Flattener()
        flattener.add(document.blocks, indent: 0, quote: 0)
        guard !flattener.overflowed else {
            return .literal(clean, reason: .tooManyBlocks)
        }
        return .rich(flattener.blocks)
    }

    // MARK: Raw HTML

    /// A line that opens an HTML block would have its text dropped or swallowed by the parser; a
    /// leading `<` outside a code fence is escaped so the line reads as the literal text it is.
    /// Autolinks (`<https://x>`, `<a@b.c>`) are left for the parser.
    static func escapingHTMLBlocks(_ text: String) -> String {
        guard text.contains("<") else { return text }
        var fence: (character: Character, length: Int)?
        var out: [String] = []
        for line in text.split(separator: "\n", omittingEmptySubsequences: false) {
            let indent = line.prefix(while: { $0 == " " }).count
            let rest = line.dropFirst(indent)
            if let open = fence {
                let run = rest.prefix(while: { $0 == open.character }).count
                if indent <= 3, run >= open.length, rest.dropFirst(run).allSatisfy({ $0 == " " || $0 == "\t" }) { fence = nil }
                out.append(String(line))
                continue
            }
            if indent <= 3, let first = rest.first, first == "`" || first == "~" {
                let run = rest.prefix(while: { $0 == first }).count
                if run >= 3 { fence = (first, run) }
            }
            if indent <= 3, rest.first == "<", opensHTML(rest) {
                out.append(String(line.prefix(indent)) + "\\" + String(rest))
            } else {
                out.append(String(line))
            }
        }
        return out.joined(separator: "\n")
    }

    private static func opensHTML(_ rest: Substring) -> Bool {
        guard let next = rest.dropFirst().first, next.isLetter || "/!?".contains(next) else { return false }
        let tail = String(rest)
        let autolink = tail.range(of: #"^<([A-Za-z][A-Za-z0-9+.-]{1,31}:[^\s<>]*|[^\s<>@]+@[^\s<>]+)>"#,
                                  options: .regularExpression)
        return autolink == nil
    }

    // MARK: Flattening

    private struct Flattener {
        var blocks: [ReplyBlock] = []
        var overflowed = false

        mutating func add(_ planBlocks: [PlanBlock], indent: Int, quote: Int) {
            for block in planBlocks where !overflowed { add(block, indent: indent, quote: quote) }
        }

        private mutating func emit(_ kind: ReplyBlock.Kind, indent: Int, quote: Int) {
            guard blocks.count < ReplyMarkdown.maxBlocks else { overflowed = true; return }
            blocks.append(ReplyBlock(id: blocks.count,
                                     indent: min(indent, ReplyMarkdown.maxIndent),
                                     quoteDepth: min(quote, ReplyMarkdown.maxIndent),
                                     kind: kind))
        }

        private mutating func add(_ block: PlanBlock, indent: Int, quote: Int) {
            switch block.kind {
            case .heading(let level, let spans):
                emit(.heading(level: level, runs: Runs.make(spans)), indent: indent, quote: quote)
            case .paragraph(let spans):
                emit(.paragraph(Runs.make(spans)), indent: indent, quote: quote)
            case .list(let ordered, let start, let items):
                for (offset, item) in items.enumerated() where !overflowed {
                    let (marker, spoken) = Self.marker(ordered: ordered, number: start + offset, task: item.task, depth: indent)
                    var rest = item.blocks[...]
                    var runs: [ReplyRun] = []
                    if let first = rest.first, case .paragraph(let spans) = first.kind {
                        runs = Runs.make(spans)
                        rest = rest.dropFirst()
                    }
                    emit(.listItem(marker: marker, spoken: spoken, runs: runs), indent: indent, quote: quote)
                    add(Array(rest), indent: indent + 1, quote: quote)
                }
            case .quote(let inner):
                add(inner, indent: indent, quote: quote + 1)
            case .codeBlock(let lang, let text):
                emit(.code(lang: lang, text: text), indent: indent, quote: quote)
            case .table(let header, let rows):
                addTable(header: header, rows: rows, indent: indent, quote: quote)
            case .rule:
                emit(.rule, indent: indent, quote: quote)
            }
        }

        private mutating func addTable(header: [[PlanSpan]], rows: [[[PlanSpan]]], indent: Int, quote: Int) {
            guard !rows.isEmpty else {
                let cells = header.map { ReplyTableCell(header: "", runs: Runs.make($0, base: .bold)) }
                emit(.tableRow(cells: cells, position: 1, count: 1), indent: indent, quote: quote)
                return
            }
            for (offset, row) in rows.enumerated() where !overflowed {
                let cells = row.enumerated().map { column, spans in
                    ReplyTableCell(header: column < header.count ? header[column].plainText : "", runs: Runs.make(spans))
                }
                emit(.tableRow(cells: cells, position: offset + 1, count: rows.count), indent: indent, quote: quote)
            }
        }

        private static func marker(ordered: Bool, number: Int, task: Bool?, depth: Int) -> (String, String) {
            if let task {
                return task ? ("☑", ReplyMarkdownCopy.spokenChecked) : ("☐", ReplyMarkdownCopy.spokenUnchecked)
            }
            if ordered { return ("\(number).", "\(number).") }
            return (depth % 2 == 0 ? "•" : "◦", ReplyMarkdownCopy.spokenBullet)
        }
    }

    // MARK: Spans to runs

    private enum Runs {
        static func make(_ spans: [PlanSpan], base: ReplyRun.Style = []) -> [ReplyRun] {
            var out: [ReplyRun] = []
            append(spans, style: base, to: &out)
            return out
        }

        private static func append(_ spans: [PlanSpan], style: ReplyRun.Style, to out: inout [ReplyRun]) {
            for span in spans {
                switch span {
                case .text(let s): push(s, style, &out)
                case .code(let s): push(s, style.union(.code), &out)
                case .emph(let inner): append(inner, style: style.union(.italic), to: &out)
                case .strong(let inner): append(inner, style: style.union(.bold), to: &out)
                case .strike(let inner): append(inner, style: style.union(.strike), to: &out)
                case .link(let inner, let url):
                    append(inner, style: style, to: &out)
                    let label = inner.plainText
                    if label != url, "mailto:" + label != url {
                        push(" (" + FoldTextSanitizer.sanitize(url) + ")", style.union(.linkTarget), &out)
                    }
                case .image(let alt):
                    // Foundation gives an image with no alt text one U+FFFC (object replacement character).
                    let shown = alt.replacingOccurrences(of: "\u{FFFC}", with: "").trimmingCharacters(in: .whitespaces)
                    push(shown.isEmpty ? "[image]" : "[image: \(shown)]", style.union(.image), &out)
                }
            }
        }

        private static func push(_ text: String, _ style: ReplyRun.Style, _ out: inout [ReplyRun]) {
            guard !text.isEmpty else { return }
            if let last = out.last, last.style == style {
                out[out.count - 1] = ReplyRun(text: last.text + text, style: style)
            } else {
                out.append(ReplyRun(text: text, style: style))
            }
        }
    }
}

// MARK: - Cache

/// Renderings by reply text. A reply's text never changes once shown, so it is rendered once and drawn
/// at its final height on first layout; the cache keeps a scroll-back or a re-render from parsing again.
@MainActor
public final class ReplyRenderingCache {
    public static let shared = ReplyRenderingCache()

    /// Enough for every reply of the longest turn the hosted chat holds (400 blocks,
    /// `HostedChatStore.maxBlocksPerTurn`), so redrawing a streaming turn never parses its replies again.
    nonisolated public static let defaultCapacity = 512

    private let capacity: Int
    private let render: (String) -> ReplyRendering
    private var entries: [String: ReplyRendering] = [:]
    private var order: [String] = []

    public init(capacity: Int = ReplyRenderingCache.defaultCapacity,
                render: @escaping (String) -> ReplyRendering = ReplyMarkdown.render) {
        self.capacity = max(capacity, 1)
        self.render = render
    }

    public func rendering(for text: String) -> ReplyRendering {
        if let hit = entries[text] { return hit }
        let result = render(text)
        entries[text] = result
        order.append(text)
        if order.count > capacity { entries[order.removeFirst()] = nil }
        return result
    }
}
