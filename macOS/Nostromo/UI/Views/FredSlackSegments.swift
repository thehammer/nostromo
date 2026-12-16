import AppKit
import NostromoKit

/// A Slack message's segments as text. Pure: nothing is opened, fetched or detected here.
///
/// Everything in a message was written by someone else, so it is drawn as PLAIN text: no markdown, no link
/// detection, no `.link` attributes. A link a message carries is shown inert (its label, and its host when the
/// label says something else); when its scheme is one of `FredSlackLinks.messageSchemes` it also carries
/// `linkAttribute`, which the message view turns into a button-like click that needs a person.
enum FredSlackSegments {

    /// The attribute holding a safe link's URL string. Not `NSAttributedString.Key.link`: nothing here is
    /// opened by AppKit.
    static let linkAttribute = NSAttributedString.Key("nostromo.fred.slack.safeLink")
    /// Set on a mention of the operator.
    static let selfMentionAttribute = NSAttributedString.Key("nostromo.fred.slack.selfMention")

    static let nameLimit = 80
    static let codeLimit = 4_000
    /// Longest text drawn for one message.
    static let messageLimit = 8_000

    struct Style {
        var font: NSFont = .systemFont(ofSize: 12)
        var color: NSColor = Theme.fg
        var accent: NSColor = Theme.followBlue
        var mono: NSFont = .monospacedSystemFont(ofSize: 11, weight: .regular)
        /// The operator's own name: a mention of it is highlighted.
        var meName: String?
    }

    /// The segments as attributed plain text, capped at `messageLimit` characters.
    static func attributed(_ segments: [SlackSegment], style: Style = Style()) -> NSAttributedString {
        let out = NSMutableAttributedString()
        append(segments, to: out, style: style, bold: false, italic: false, strike: false)
        return capped(out)
    }

    /// The same text without styling: what Ask Fred and the spoken label use (links as shown, emoji as text).
    static func plainText(_ segments: [SlackSegment]) -> String {
        attributed(segments).string
    }

    /// One plain line from a name or title: no control, bidi or invisible characters, capped.
    static func cleanName(_ text: String) -> String {
        FredSlackText.clean(text, limit: nameLimit) ?? ""
    }

    /// `text` with invisible and bidi format characters dropped and controls turned into spaces, but its line
    /// breaks and spacing kept (a message's text is not one line).
    static func sanitize(_ text: String, limit: Int = messageLimit) -> String {
        var scalars = String.UnicodeScalarView()
        var count = 0
        for scalar in text.unicodeScalars {
            if AgentDisplayText.isInvisible(scalar) { continue }
            switch scalar {
            case "\n": scalars.append(scalar)
            case "\r": continue
            case "\u{2028}", "\u{2029}", "\u{85}": scalars.append("\n")
            case "\t": scalars.append(" ")
            default:
                if CharacterSet.controlCharacters.contains(scalar) { scalars.append(" ") } else { scalars.append(scalar) }
            }
            count += 1
            if count > limit * 2 { break }
        }
        let s = String(scalars)
        return s.count > limit ? String(s.prefix(limit - 1)) + "\u{2026}" : s
    }

    // MARK: Walk

    private static func append(_ segments: [SlackSegment], to out: NSMutableAttributedString, style: Style,
                               bold: Bool, italic: Bool, strike: Bool) {
        func add(_ text: String, mono: Bool = false, color: NSColor? = nil, background: NSColor? = nil,
                 extra: [NSAttributedString.Key: Any] = [:]) {
            guard !text.isEmpty else { return }
            var font = mono ? style.mono : style.font
            var traits: NSFontTraitMask = []
            if bold { traits.insert(.boldFontMask) }
            if italic { traits.insert(.italicFontMask) }
            if !traits.isEmpty { font = NSFontManager.shared.convert(font, toHaveTrait: traits) }
            var attrs: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: color ?? style.color]
            if let background { attrs[.backgroundColor] = background }
            if strike { attrs[.strikethroughStyle] = NSUnderlineStyle.single.rawValue }
            for (k, v) in extra { attrs[k] = v }
            out.append(NSAttributedString(string: text, attributes: attrs))
        }
        for segment in segments {
            switch segment {
            case .text(let s):
                add(sanitize(s))
            case .mention(let name):
                let clean = cleanName(name)
                guard !clean.isEmpty else { break }
                let isMe = style.meName.map { cleanName($0) == clean } ?? false
                add("@\(clean)", color: style.accent,
                    background: isMe ? style.accent.withAlphaComponent(0.25) : nil,
                    extra: isMe ? [selfMentionAttribute: true] : [:])
            case .group(let name):
                let clean = cleanName(name)
                if !clean.isEmpty { add("@\(clean)", color: style.accent) }
            case .channel(let name):
                let clean = cleanName(name)
                if !clean.isEmpty { add("#\(clean)", color: style.accent) }
            case .link(let url, let label):
                let shown = linkText(url: url, label: label)
                if let safe = FredSlackLinks.safeMessageURL(url) {
                    add(shown, color: style.accent, extra: [linkAttribute: safe.absoluteString,
                                                           .underlineStyle: NSUnderlineStyle.single.rawValue])
                } else {
                    add(shown)
                }
            case .emoji(let unicode, let name):
                if let unicode, let clean = FredSlackText.clean(unicode, limit: 16) { add(clean) }
                else { add(":\(cleanName(name)):") }
            case .code(let s):
                add(sanitize(s, limit: codeLimit), mono: true, background: Theme.codeBlockBackground)
            case .pre(let s):
                add("\n" + sanitize(s, limit: codeLimit) + "\n", mono: true, background: Theme.codeBlockBackground)
            case .bold(let kids):
                append(kids, to: out, style: style, bold: true, italic: italic, strike: strike)
            case .italic(let kids):
                append(kids, to: out, style: style, bold: bold, italic: true, strike: strike)
            case .strike(let kids):
                append(kids, to: out, style: style, bold: bold, italic: italic, strike: true)
            case .unknown:
                break
            }
        }
    }

    /// A link's label, plus its host in parentheses when the label differs from the address (a label may
    /// say one thing and point elsewhere).
    private static func linkText(url: String, label: String) -> String {
        let shownLabel = FredSlackText.clean(label, limit: 200) ?? ""
        // The whole address, not the cut one: a label equal to the first 200 characters of a longer address
        // must still show where the link goes.
        let cleanURL = FredSlackText.clean(url, limit: FredSlackLinks.maxMessageLinkLength) ?? ""
        guard let safe = FredSlackLinks.safeMessageURL(url) else { return shownLabel.isEmpty ? cleanURL : shownLabel }
        if shownLabel.isEmpty || shownLabel == cleanURL {
            return cleanURL.count > 200 ? String(cleanURL.prefix(199)) + "\u{2026}" : cleanURL
        }
        let host = safe.host.flatMap { FredSlackText.clean($0, limit: 100) } ?? safe.scheme ?? ""
        return host.isEmpty ? shownLabel : "\(shownLabel) (\(host))"
    }

    private static func capped(_ text: NSMutableAttributedString) -> NSAttributedString {
        guard text.length > messageLimit else { return text }
        let cut = NSMutableAttributedString(attributedString: text.attributedSubstring(from: NSRange(location: 0, length: messageLimit - 1)))
        cut.append(NSAttributedString(string: "\u{2026}"))
        return cut
    }
}
