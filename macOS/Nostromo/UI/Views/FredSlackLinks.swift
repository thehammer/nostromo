import Foundation

/// Links the Slack tab builds or opens. Pure: no network, nothing is opened here.
///
/// Two kinds: Open in Slack deep links, built from ids and the workspace domain the daemon reported (every part is
/// checked before it goes into a URL), and links inside a message, which come from other people and open only
/// for a person's click, only with a scheme in `messageSchemes`.
enum FredSlackLinks {
    /// The only schemes a link inside a message may open.
    static let messageSchemes: Set<String> = ["http", "https", "mailto"]
    static let maxMessageLinkLength = 2048

    /// `slack://channel?team=<team_id>&id=<conversation>`: the Slack app opens the conversation.
    static func conversationURL(teamId: String, conversation: String) -> URL? {
        guard isId(teamId), isId(conversation) else { return nil }
        return URL(string: "slack://channel?team=\(teamId)&id=\(conversation)")
    }

    /// `https://<domain>.slack.com/archives/<conversation>/p<ts without the dot>`; for a reply (`threadTs` set and
    /// not the message's own `ts`) with `?thread_ts=<thread_ts>&cid=<conversation>` so Slack opens the thread.
    static func messageURL(domain: String, conversation: String, ts: String, threadTs: String? = nil) -> URL? {
        guard isDomain(domain), isId(conversation), isTs(ts), threadTs.map(isTs) ?? true else { return nil }
        var text = "https://\(domain).slack.com/archives/\(conversation)/p\(ts.replacingOccurrences(of: ".", with: ""))"
        if let threadTs, threadTs != ts { text += "?thread_ts=\(threadTs)&cid=\(conversation)" }
        return URL(string: text)
    }

    /// A thread's own link: its parent message, which Slack opens as the thread.
    static func threadURL(domain: String, conversation: String, threadTs: String) -> URL? {
        messageURL(domain: domain, conversation: conversation, ts: threadTs)
    }

    /// Whether `url` is one of the shapes above: what the Open in Slack buttons may hand to `NSWorkspace`.
    static func isSlackDeepLink(_ url: URL) -> Bool {
        switch url.scheme?.lowercased() {
        case "slack":
            return url.host?.lowercased() == "channel" && url.user == nil
        case "https":
            guard let host = url.host?.lowercased(), host.hasSuffix(".slack.com"),
                  isDomain(String(host.dropLast(".slack.com".count))),
                  url.user == nil, url.password == nil, url.port == nil else { return false }
            return url.path.hasPrefix("/archives/")
        default:
            return false
        }
    }

    /// `text` as a link a message may open, or nil: only `http`, `https` and `mailto`, no whitespace or control
    /// characters, an authority for the web schemes, not absurdly long.
    static func safeMessageURL(_ text: String) -> URL? {
        guard text.count <= maxMessageLinkLength,
              text.rangeOfCharacter(from: .whitespacesAndNewlines.union(.controlCharacters)) == nil,
              let url = URL(string: text), let scheme = url.scheme?.lowercased(),
              messageSchemes.contains(scheme) else { return nil }
        if scheme == "mailto" { return url.absoluteString.count > "mailto:".count ? url : nil }
        guard let host = url.host, !host.isEmpty, url.user == nil, url.password == nil else { return nil }
        return url
    }

    static func isSafeMessageLink(_ url: URL) -> Bool { safeMessageURL(url.absoluteString) != nil }

    // MARK: Parts

    private static func isId(_ s: String) -> Bool {
        !s.isEmpty && s.count <= 32 && s.allSatisfy { $0.isASCII && ($0.isLetter || $0.isNumber) }
    }

    private static func isDomain(_ s: String) -> Bool {
        !s.isEmpty && s.count <= 63 && s.allSatisfy { $0.isASCII && ($0.isLowercase || $0.isNumber || $0 == "-") }
            && !s.hasPrefix("-") && !s.hasSuffix("-")
    }

    /// Slack's `1796914500.000100`.
    private static func isTs(_ s: String) -> Bool {
        let parts = s.split(separator: ".", omittingEmptySubsequences: false)
        return parts.count == 2 && parts.allSatisfy { !$0.isEmpty && $0.count <= 20 && $0.allSatisfy { $0.isASCII && $0.isNumber } }
    }
}
