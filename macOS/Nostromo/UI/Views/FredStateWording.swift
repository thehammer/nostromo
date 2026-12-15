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
                      elsewhereHost: String? = nil, now: Date = Date()) -> String {
        var text: String
        if let special = slackReasonWords(status, includesRetry: includesRetry, elsewhereHost: elsewhereHost) {
            text = special
            if !status.failingAccounts.isEmpty { text += " · \(status.failingAccounts.joined(separator: ", ")) not updated" }
            return text
        }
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
            text = status.source == .slack ? "Slack isn't connected" : "\(sourceName(status.source)) isn't set up on this Mac"
        case .unknown:
            text = "Status unknown"
        }
        if !status.failingAccounts.isEmpty {
            text += " · \(status.failingAccounts.joined(separator: ", ")) not updated"
        }
        return text
    }

    /// Which action a Slack state's words come with, drawn as a real button by the Slack tab's header.
    enum SlackAction: Equatable {
        case connect          // "Connect Slack…"
        case signIn           // "Sign in…" (the sheet)
        case retry            // Retry
        case tryAgain         // "Try again" (= Retry)
    }

    /// The action a Slack status offers, or nil for none (live, elsewhere, unsupported, ...).
    static func slackAction(_ status: FredSourceStatus) -> SlackAction? {
        guard status.source == .slack else { return nil }
        switch (status.state, status.reason) {
        case (.notSetUp, .some(.elsewhere)), (.notSetUp, .some(.unsupported)): return nil
        case (.notSetUp, _): return .connect
        case (.signedOut, .some(.keychainDenied)): return .tryAgain
        case (.signedOut, _): return .signIn
        case (.liveOff, .some(.appTokenInvalid)): return .signIn
        case (.liveOff, _), (.stale, _): return .retry
        default: return nil
        }
    }

    /// Slack's reason-specific words (the plan's table); nil where F0b's words apply. With `includesRetry`
    /// the action's own word ("Sign in", "Try again") closes the line, as it does for a stale source's Retry.
    private static func slackReasonWords(_ status: FredSourceStatus, includesRetry: Bool, elsewhereHost: String?) -> String? {
        guard status.source == .slack, let reason = status.reason else { return nil }
        func closing(_ action: String) -> String { includesRetry ? " · \(action)" : "" }
        switch (status.state, reason) {
        case (.notSetUp, .elsewhere): return "Slack is on \(elsewhereHost ?? "another Mac")"
        case (.notSetUp, .unsupported): return "Slack isn't available on this Mac"
        case (.signedOut, .signInEnded): return "Slack sign-in ended" + closing("Sign in")
        case (.signedOut, .keychainDenied):
            return "Nostromo can't read the Slack sign-in from the Keychain" + closing("Try again")
        case (.liveOff, .socketModeOff):
            return "Live updates off · Socket Mode is off in the Slack app's settings · checking every minute"
        case (.liveOff, .appTokenInvalid): return "Live updates off · the app-level token was revoked" + closing("Sign in again")
        default: return nil
        }
    }

    /// The one-line summary at the top of Fred. All sources live or checked: the count (or "Nothing needs
    /// you"); otherwise the worst source's words prefixed by its name. "Nothing needs you" only when the
    /// daemon says `clear`; an unknown summary with no rows says "Checking…".
    ///
    /// Disconnected: "Not connected". Connected but the list is from before the connection dropped
    /// (`isCurrent` false): "Checking…", until a fresh frame arrives. "Nothing needs you" is only ever a
    /// current, successful read.
    static func summary(needsYou: FredNeedsYouSnapshot?, sources: [FredSourceStatus], in zone: TimeZone,
                        isConnected: Bool = true, isCurrent: Bool = true, elsewhereHost: String? = nil,
                        now: Date = Date()) -> String {
        if !isConnected { return disconnectedWords }
        if !isCurrent { return "Checking…" }
        let unhealthy = sources.filter { !$0.state.isHealthy }
        if let worst = needsYou?.worst ?? unhealthy.first, !worst.state.isHealthy {
            return "\(sourceName(worst.source)) · \(words(worst, in: zone, elsewhereHost: elsewhereHost, now: now))"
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
