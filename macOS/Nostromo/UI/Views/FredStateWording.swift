import Foundation
import NostromoKit

/// The one set of words for a Fred source's state, used by every tab header, the summary line and the
/// sidebar badge. Pure: the zone is passed in. Switches over `FredSourceState` with no `default`, so a new
/// case fails to compile until it is worded (and `FredStateWordingTests` iterates `allCases`).
enum FredStateWording {

    /// The disconnected wording, shared with the banner.
    static let disconnectedWords = "Not connected"

    /// "Mail", "Calendar", "Slack".
    static func sourceName(_ kind: FredSourceKind) -> String {
        switch kind {
        case .mail: return "Mail"
        case .calendar: return "Calendar"
        case .slack: return "Slack"
        case .unknown: return "Source"
        }
    }

    /// Who throttles: Graph for mail and calendar, Slack for Slack.
    static func provider(_ kind: FredSourceKind) -> String {
        switch kind {
        case .mail, .calendar: return "Microsoft"
        case .slack: return "Slack"
        case .unknown: return "the provider"
        }
    }

    /// Whether the state's words come with a Retry.
    static func offersRetry(_ state: FredSourceState) -> Bool {
        switch state {
        case .liveOff, .stale: return true
        case .live, .checked, .catchingUp, .rateLimited, .signedOut, .notSetUp, .unknown: return false
        }
    }

    /// The state's words (the table in the plan), with " · Retry" appended where Retry is offered
    /// when `includesRetry`. A header draws a real Retry button, so it asks for `includesRetry: false`.
    /// `failing_accounts` adds " · <label> not updated".
    static func words(_ status: FredSourceStatus, in zone: TimeZone, includesRetry: Bool = true,
                      now: Date = Date()) -> String {
        var text: String
        switch status.state {
        case .live:
            text = "Live"
        case .checked:
            text = status.checkedAt.map { "Checked \(FredPresentation.clockText($0, in: zone))" } ?? "Checked"
        case .catchingUp:
            text = "Catching up…"
        case .liveOff:
            text = "Live updates off · checking every minute"
        case .stale:
            text = status.checkedAt.map { "Not updated since \(FredPresentation.clockText($0, in: zone))" }
                ?? "Couldn't check yet"
            if includesRetry { text += " · Retry" }
        case .rateLimited:
            let who = provider(status.source)
            // A retry time already behind us is not shown as a time.
            if let retryAt = status.retryAt, retryAt > now {
                text = "Paused by \(who) until \(FredPresentation.clockText(retryAt, in: zone))"
            } else if status.retryAt != nil {
                text = "Paused by \(who) · Checking again shortly"
            } else {
                text = "Paused by \(who)"
            }
        case .signedOut:
            text = "Sign in to \(sourceName(status.source))"
        case .notSetUp:
            text = "\(sourceName(status.source)) isn't set up on this Mac"
        case .unknown:
            text = "Status unknown"
        }
        if !status.failingAccounts.isEmpty {
            text += " · \(status.failingAccounts.joined(separator: ", ")) not updated"
        }
        return text
    }

    /// The one-line summary at the top of Fred. All sources live or checked: the count (or "Nothing needs
    /// you"); otherwise the worst source's words prefixed by its name. "Nothing needs you" only when the
    /// daemon says `clear`; an unknown summary with no rows says "Checking…".
    ///
    /// Disconnected: "Not connected". Connected but the list is from before the connection dropped
    /// (`isCurrent` false): "Checking…", until a fresh frame arrives. "Nothing needs you" is only ever a
    /// current, successful read.
    static func summary(needsYou: FredNeedsYouSnapshot?, sources: [FredSourceStatus], in zone: TimeZone,
                        isConnected: Bool = true, isCurrent: Bool = true, now: Date = Date()) -> String {
        if !isConnected { return disconnectedWords }
        if !isCurrent { return "Checking…" }
        let unhealthy = sources.filter { !$0.state.isHealthy }
        if let worst = needsYou?.worst ?? unhealthy.first, !worst.state.isHealthy {
            return "\(sourceName(worst.source)) · \(words(worst, in: zone, now: now))"
        }
        guard let needsYou else { return "Checking…" }
        if needsYou.count > 0 || !needsYou.rows.isEmpty { return "Needs you · \(needsYou.count)" }
        switch needsYou.summary {
        case .clear: return "Nothing needs you"
        case .hasItems: return "Needs you · \(needsYou.count)"
        case .unknown: return "Checking…"
        }
    }
}
