// NostromoKit — VoiceAnswer.swift
//
// What Siri says to "does anything need me?", from the primary's `POST /v1/voice/summary`
// (`docs/device-voice.md`). Siri speaks to whoever is in earshot, on a locked phone, so the sentence
// holds counts and nothing else: only numbers and flags are decoded from the response, so no name,
// host, repository or title can reach it.
//
// It never says nothing needs the operator unless the Mac said it can tell (`complete`, with a badge,
// and both `jobs_current` and `reviews_current`; an older Mac says neither, so it cannot tell).
// A disconnected Mac (`stale_hosts`) may hold something the counts miss, so then every count is
// qualified: it speaks only for the Macs that are connected.

import Foundation

public enum VoiceAnswer: Equatable, Sendable, VoiceReply {
    case counts(needsYou: Int, motherRunning: Int, macsNotConnected: Int)
    /// The Mac's view is partial, or it answered with something this app cannot use.
    case cantTell
    /// No HTTP answer in time.
    case unreachable
    case notPaired
    /// A pairing from before TLS: its token is not sent from here.
    case needsSecuring
    /// A primary without the route.
    case tooOld

    /// The primary's HTTP answer.
    public init(status: Int, body: Data) {
        if let failure = Self.failure(status: status) {
            self = failure
            return
        }
        guard let summary = try? JSONDecoder().decode(Summary.self, from: body),
              summary.complete, summary.badge != nil,
              summary.jobsCurrent == true, summary.reviewsCurrent == true else {
            self = .cantTell
            return
        }
        self = .counts(needsYou: summary.now.count + summary.waiting.count + summary.decisions.count,
                       motherRunning: summary.mother.running,
                       macsNotConnected: summary.staleHosts.count)
    }

    public var spoken: String {
        switch self {
        case .counts(let needsYou, let motherRunning, let macsNotConnected):
            let needs = Self.needs(needsYou), mother = Self.mother(motherRunning)
            guard macsNotConnected > 0 else { return "\(needs). \(mother)." }
            return "\(needs) on the Macs that are connected. \(mother) on them. \(VoiceWords.notConnected(macsNotConnected))"
        case .cantTell: return "Your Mac can't tell what needs you right now."
        case .unreachable: return VoiceWords.unreachable
        case .notPaired: return VoiceWords.notPaired
        case .needsSecuring: return VoiceWords.needsSecuring
        case .tooOld: return VoiceWords.tooOld
        }
    }

    private static func needs(_ count: Int) -> String {
        switch count {
        case 0: return "Nothing needs you"
        case 1: return "One thing needs you"
        default: return "\(VoiceWords.sentenceCased(VoiceWords.number(count))) things need you"
        }
    }

    private static func mother(_ running: Int) -> String {
        switch running {
        case 0: return "Mother isn't running any jobs"
        case 1: return "Mother is running one job"
        default: return "Mother is running \(VoiceWords.number(running)) jobs"
        }
    }

    private struct Summary: Decodable {
        struct Group: Decodable { let count: Int }
        struct Mother: Decodable { let running: Int }
        let now, waiting, decisions: Group
        let mother: Mother
        let complete: Bool
        let badge: Int?
        let staleHosts: [VoiceWords.Unread]
        let jobsCurrent, reviewsCurrent: Bool?

        enum CodingKeys: String, CodingKey {
            case now, waiting, decisions, mother, complete, badge
            case staleHosts = "stale_hosts"
            case jobsCurrent = "jobs_current"
            case reviewsCurrent = "reviews_current"
        }
    }
}
