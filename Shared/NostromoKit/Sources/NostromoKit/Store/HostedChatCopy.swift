// NostromoKit — HostedChatCopy.swift
//
// Every user-facing sentence of the read-only hosted chat, in one place so a test can pin them and
// no view hand-types one (pattern: `Pairing/PairingCopy.swift`).

import Foundation

public enum HostedChatCopy {

    public static func staysOnHost(_ host: String) -> String { "This focus stays on \(host)." }

    /// `time` reads like "2:41 pm".
    public static func notCurrent(lastUpdated: Date) -> String {
        "Not current: last updated \(timeText(lastUpdated))"
    }

    public static func hostUnreachable(_ host: String) -> String { "\(host) is not reachable" }
    public static let noConnection = "No connection to Nostromo"
    public static func noAnswer(_ host: String) -> String { "\(host) did not answer" }
    public static func busy(_ host: String) -> String { "\(host) is busy. Try again in a moment." }
    public static func earlierOnHost(_ host: String) -> String { "Earlier messages stay on \(host)." }
    /// Shown under an expanded tool result whose text ends with the truncation marker.
    public static func fullOutputOnHost(_ host: String) -> String { "Full output on \(host)" }
    public static let showMore = "Show more"
    public static let showLess = "Show less"
    public static func answerOnHost(_ host: String) -> String { "Answer it on \(host)" }

    // MARK: Status

    public static let thinking = "Thinking"
    public static func runningTool(_ name: String) -> String { "Running \(name)" }
    public static let waitingForYou = "Waiting for you"
    public static let idle = "Idle"
    public static let stopped = "Stopped unexpectedly"
    public static func waitingForApproval(_ host: String) -> String { "Waiting for approval on \(host)" }

    // MARK: Approval stalls and answers (read-only)

    public static func stallBody(tool: String, target: String, host: String) -> String {
        "Claude wants to run \(tool): \(target). Approve it on \(host)."
    }
    public static func approvedOnHost(_ host: String) -> String { "Approved on \(host)" }
    public static func deniedOnHost(_ host: String) -> String { "Denied on \(host)" }
    /// `surface`: who or where answered (a device's name, or the host's own); `choice`: what was chosen.
    public static func answered(on surface: String, choice: String) -> String { "Answered on \(surface): \(choice)" }

    // MARK: Sending from this device

    public static let sendingUnlocked = ActCopy.sendingUnlocked
    public static let lock = ActCopy.lock
    /// `device`: this device's own name.
    public static func hostNotAccepted(_ host: String, device: String) -> String {
        "\(host) has not accepted this \(device)"
    }
    public static func stoppedFrom(_ device: String) -> String { "Stopped from \(device)" }

    // MARK: Private

    private static func timeText(_ date: Date) -> String {
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US_POSIX")
        f.dateFormat = "h:mm a"
        f.amSymbol = "am"
        f.pmSymbol = "pm"
        return f.string(from: date)
    }
}
