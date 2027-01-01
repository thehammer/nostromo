// NostromoKit — VoiceReply.swift
//
// What the three spoken answers share: the ways asking can fail, and the words for numbers. Each
// question's own "can't tell" sentence names what it could not tell.

import Foundation

/// An answer to one question asked of `POST /v1/voice/summary`.
protocol VoiceReply: Sendable {
    /// The Mac's view is partial, or it answered with something this app cannot use.
    static var cantTell: Self { get }
    /// No HTTP answer in time.
    static var unreachable: Self { get }
    static var notPaired: Self { get }
    /// A pairing from before TLS: its token is not sent from here.
    static var needsSecuring: Self { get }
    /// A primary without the route.
    static var tooOld: Self { get }
}

extension VoiceReply {
    /// The failure an HTTP status means, or `nil` at 200.
    static func failure(status: Int) -> Self? {
        switch status {
        case 200: return nil
        case 401: return .notPaired
        case 404: return .tooOld
        default: return .cantTell
        }
    }
}

enum VoiceWords {
    static let unreachable = "Nostromo can't reach your Macs. Check your VPN."
    static let notPaired = "This iPhone isn't paired with Nostromo."
    static let needsSecuring = "Open Nostromo and secure this iPhone first."
    static let tooOld = "Your Mac's Nostromo needs an update to answer by voice."

    /// Words up to ten, digits above.
    static func number(_ count: Int) -> String {
        let words = ["one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten"]
        return (1...words.count).contains(count) ? words[count - 1] : String(count)
    }

    static func sentenceCased(_ text: String) -> String {
        text.prefix(1).uppercased() + text.dropFirst()
    }

    static func notConnected(_ macs: Int) -> String {
        macs == 1 ? "One Mac isn't connected." : "\(sentenceCased(number(macs))) Macs aren't connected."
    }

    /// An entry of `stale_hosts`. Reads nothing of it, so no host name is ever decoded: only how many
    /// there are.
    struct Unread: Decodable {}
}
