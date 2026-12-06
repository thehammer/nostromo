import Foundation

/// The plain text Copy puts on the pasteboard, as nested `- ` bullets. Built from the decoded model with its raw
/// strings (never the display-cleaned ones). The item format is the daemon's `item_plain_text`, byte for byte
/// (`tests/fixtures/standup/copy/item-*.txt`); a section and a report nest that two more spaces per level.
enum StandupCopyText {
    /// One item: the headline and its flags, the ticket line, related tickets, PRs, then the details.
    static func item(_ item: StandupItem) -> String {
        itemLines(item).joined(separator: "\n")
    }

    /// A section: its title line, then its sub-sections and items nested two spaces deeper.
    static func section(_ section: StandupSection) -> String {
        sectionLines(section, indent: 0).joined(separator: "\n")
    }

    /// A report: the window line, then each top-level section.
    static func report(_ report: StandupReport) -> String {
        var lines: [String] = []
        if let window = report.windowLine, !window.isEmpty { lines.append(window) }
        for section in report.sections { lines += sectionLines(section, indent: 0) }
        return lines.joined(separator: "\n")
    }

    // MARK: Lines

    private static func itemLines(_ item: StandupItem) -> [String] {
        var lines = [item.headline + bracketed(item.flags)]
        if let line = item.ticketLine, !line.isEmpty { lines.append(line) }
        if !item.related.isEmpty { lines.append("Related: " + item.related.map(\.key).joined(separator: ", ")) }
        if item.ticket != nil, !item.prs.isEmpty { lines.append("PRs: " + item.prs.map(\.label).joined(separator: ", ")) }
        detailLines(item.details, depth: 0, into: &lines)
        return lines
    }

    private static func sectionLines(_ section: StandupSection, indent: Int) -> [String] {
        var title = section.title
        if let summary = section.summary, !summary.isEmpty { title += " · " + summary }
        let pad = String(repeating: " ", count: indent)
        var lines = [pad + title + bracketed(section.flags)]
        for sub in section.sections { lines += sectionLines(sub, indent: indent + 2) }
        for item in section.items { lines += itemLines(item).map { pad + "  " + $0 } }
        return lines
    }

    private static func detailLines(_ nodes: [StandupNode], depth: Int, into lines: inout [String]) {
        let indent = String(repeating: "  ", count: depth)
        for node in nodes {
            var text = node.text
            if let label = node.label, let prefix = label.prefix { text = prefix + " " + text }
            var parts = text.components(separatedBy: "\n")   // not split(): "\r\n" is one Character
            lines.append(indent + "- " + parts.removeFirst())
            for part in parts { lines.append(indent + "  " + part) }
            detailLines(node.children, depth: depth + 1, into: &lines)
        }
    }

    private static func bracketed(_ flags: [StandupFlag]) -> String {
        flags.compactMap(\.words).map { " [\($0)]" }.joined()
    }
}

/// The id a stand-up item is sent under: `standup:<YYYY-MM-DD>:<item id, percent-escaped>`. The kept characters
/// are the daemon's (`untrusted::escape_id`); every other byte becomes `%XX` (uppercase hex).
enum StandupItemID {
    static func wire(date: String, itemId: String) -> String {
        "standup:\(date):\(escape(itemId))"
    }

    static func escape(_ id: String) -> String {
        let kept = Set("ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789._-:/@+=,~".utf8)
        var out = ""
        for byte in id.utf8 {
            out += kept.contains(byte) ? String(UnicodeScalar(byte)) : String(format: "%%%02X", byte)
        }
        return out
    }
}
