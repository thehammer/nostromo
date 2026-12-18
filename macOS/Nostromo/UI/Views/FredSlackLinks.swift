import Foundation
import NostromoKit

/// Links the Slack tab builds or opens. Pure: no network, nothing is opened here.
///
/// Open in Slack deep links, built from ids and the workspace domain the daemon reported (every part is checked
/// before it goes into a URL). A link inside a message comes from another person and is never opened: it is
/// shown as inert text (`safeMessageURL` only decides whether its host is worth showing).
enum FredSlackLinks {
    /// The only schemes a link inside a message is read as (to show its host).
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

    /// `text` as a link a message may show a host for, or nil: only `http`, `https` and `mailto`, no whitespace or control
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

    /// Whether `url` is an Open in Slack link for exactly `workspace`: the generic shape (`isSlackDeepLink`) and
    /// the daemon-supplied team id (a `slack:` link) or domain (an `https` link). The check made at open time.
    /// Enterprise Grid domains (`x.enterprise.slack.com`) are not accepted: `isDomain` takes one label only, so
    /// Open in Slack stays disabled there rather than widening the allow-list.
    static func isSlackDeepLink(_ url: URL, workspace: SlackWorkspace?) -> Bool {
        guard let workspace, isSlackDeepLink(url) else { return false }
        if url.scheme?.lowercased() == "slack" {
            let team = URLComponents(url: url, resolvingAgainstBaseURL: false)?.queryItems?
                .first(where: { $0.name == "team" })?.value
            return team == workspace.teamId
        }
        return url.host?.lowercased() == "\(workspace.domain).slack.com"
    }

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
