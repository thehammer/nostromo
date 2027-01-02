// NostromoKit — VoiceReviewsAnswer.swift
//
// What Siri says to "any reviews waiting on me?", from the same response as `VoiceAnswer`. Of a
// waiting item only its `kind` is decoded. The primary sends at most 12 items across the three groups,
// so the number of reviews is exact only when every waiting item was sent; a cut list never gives an
// exact number or zero. The primary also leaves reviews out when this phone's review notifications
// are off, which must not sound like none. Nor must a queue the Mac has not fetched or could not
// refresh: unless it says its reviews are current (`reviews_current`) there is no count to speak.

import Foundation

public enum VoiceReviewsAnswer: Equatable, Sendable, VoiceReply {
    case reviews(count: Int, macsNotConnected: Int)
    /// The waiting list was cut: there may be more than `count`.
    case atLeast(count: Int, macsNotConnected: Int)
    /// The list was cut and none of what was sent is a review.
    case cutNoneSeen
    /// This phone's review notifications are off and no review was sent.
    case switchedOff
    case cantTell
    case unreachable
    case notPaired
    case needsSecuring
    case tooOld

    /// The primary's HTTP answer. `reviewsOff` is the primary's last word on this phone's switch,
    /// `nil` when this phone never heard it.
    public init(status: Int, body: Data, reviewsOff: Bool?) {
        if let failure = Self.failure(status: status) {
            self = failure
            return
        }
        guard let summary = try? JSONDecoder().decode(Summary.self, from: body),
              summary.complete, summary.badge != nil, summary.reviewsCurrent == true,
              summary.waiting.items.count <= summary.waiting.count else {
            self = .cantTell
            return
        }
        let seen = summary.waiting.items.filter { $0.kind == "review" }.count
        let macs = summary.staleHosts.count
        if seen == 0 && reviewsOff == true {
            self = .switchedOff
        } else if summary.waiting.items.count == summary.waiting.count {
            // None seen may only mean the switch is off, if the phone never heard it.
            self = seen == 0 && reviewsOff == nil ? .cantTell : .reviews(count: seen, macsNotConnected: macs)
        } else if seen == 0 {
            self = .cutNoneSeen
        } else {
            self = .atLeast(count: seen, macsNotConnected: macs)
        }
    }

    public var spoken: String {
        switch self {
        case .reviews(let count, let macs):
            return Self.qualified(VoiceWords.sentenceCased(Self.waiting(count)), macsNotConnected: macs)
        case .atLeast(let count, let macs):
            return Self.qualified("At least \(Self.waiting(count))", macsNotConnected: macs)
        case .cutNoneSeen: return "I can't tell how many reviews are waiting. Open Nostromo to see."
        case .switchedOff:
            return "Review notifications are off on this iPhone, so I can't count reviews. Open Nostromo to see them."
        case .cantTell: return "Your Mac can't tell how many reviews are waiting right now."
        case .unreachable: return VoiceWords.unreachable
        case .notPaired: return VoiceWords.notPaired
        case .needsSecuring: return VoiceWords.needsSecuring
        case .tooOld: return VoiceWords.tooOld
        }
    }

    private static func waiting(_ count: Int) -> String {
        switch count {
        case 0: return "no reviews are waiting on you"
        case 1: return "one review is waiting on you"
        default: return "\(VoiceWords.number(count)) reviews are waiting on you"
        }
    }

    private static func qualified(_ clause: String, macsNotConnected: Int) -> String {
        guard macsNotConnected > 0 else { return "\(clause)." }
        return "\(clause) on the Macs that are connected. \(VoiceWords.notConnected(macsNotConnected))"
    }

    private struct Summary: Decodable {
        struct Waiting: Decodable {
            struct Item: Decodable { let kind: String }
            let count: Int
            let items: [Item]
        }
        let waiting: Waiting
        let complete: Bool
        let badge: Int?
        let staleHosts: [VoiceWords.Unread]
        let reviewsCurrent: Bool?

        enum CodingKeys: String, CodingKey {
            case waiting, complete, badge
            case staleHosts = "stale_hosts"
            case reviewsCurrent = "reviews_current"
        }
    }
}
