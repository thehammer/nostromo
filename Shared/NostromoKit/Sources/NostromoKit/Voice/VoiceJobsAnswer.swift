// NostromoKit — VoiceJobsAnswer.swift
//
// What Siri says to "how are my jobs?", from the same response as `VoiceAnswer`, and on the same
// terms: only numbers and a flag are decoded. `complete` and `badge` cover the needs-me groups and say
// nothing about jobs, so they are not read. Unless the Mac says its job counts are current
// (`jobs_current`; an older Mac says nothing) there is no count to speak, and no zero.

import Foundation

public enum VoiceJobsAnswer: Equatable, Sendable, VoiceReply {
    case jobs(running: Int, queued: Int, held: Int, failedToday: Int, macsNotConnected: Int)
    case cantTell
    case unreachable
    case notPaired
    case needsSecuring
    case tooOld

    /// The primary's HTTP answer.
    public init(status: Int, body: Data) {
        if let failure = Self.failure(status: status) {
            self = failure
        } else if let summary = try? JSONDecoder().decode(Summary.self, from: body),
                  summary.jobsCurrent == true {
            let mother = summary.mother
            self = .jobs(running: mother.running, queued: mother.queued, held: mother.held.count,
                         failedToday: mother.failedToday.count, macsNotConnected: summary.staleHosts.count)
        } else {
            self = .cantTell
        }
    }

    public var spoken: String {
        switch self {
        case .jobs(let running, let queued, let held, let failedToday, let macsNotConnected):
            let now = Self.runningAndQueued(running, queued)
            var sentences = [macsNotConnected > 0
                ? "On the Macs that are connected, \(now)."
                : "\(VoiceWords.sentenceCased(now))."]
            if held > 0 {
                let number = VoiceWords.sentenceCased(VoiceWords.number(held))
                sentences.append("\(number) \(held == 1 ? "needs" : "need") you.")
            }
            if failedToday > 0 {
                sentences.append("\(VoiceWords.sentenceCased(VoiceWords.number(failedToday))) failed today.")
            }
            if macsNotConnected > 0 { sentences.append(VoiceWords.notConnected(macsNotConnected)) }
            return sentences.joined(separator: " ")
        case .cantTell: return "Your Mac can't tell you about your jobs right now."
        case .unreachable: return VoiceWords.unreachable
        case .notPaired: return VoiceWords.notPaired
        case .needsSecuring: return VoiceWords.needsSecuring
        case .tooOld: return VoiceWords.tooOld
        }
    }

    /// Uncapitalised and without its full stop.
    private static func runningAndQueued(_ running: Int, _ queued: Int) -> String {
        guard running > 0 || queued > 0 else { return "no jobs are running or queued" }
        let first: String
        switch running {
        case 0: first = "no jobs are running"
        case 1: first = "one job is running"
        default: first = "\(VoiceWords.number(running)) jobs are running"
        }
        guard queued > 0 else { return first }
        return "\(first) and \(VoiceWords.number(queued)) \(queued == 1 ? "is" : "are") queued"
    }

    private struct Summary: Decodable {
        struct Group: Decodable { let count: Int }
        struct Mother: Decodable {
            let running, queued: Int
            let held, failedToday: Group

            enum CodingKeys: String, CodingKey {
                case running, queued, held
                case failedToday = "failed_today"
            }
        }
        let mother: Mother
        let staleHosts: [VoiceWords.Unread]
        let jobsCurrent: Bool?

        enum CodingKeys: String, CodingKey {
            case mother
            case staleHosts = "stale_hosts"
            case jobsCurrent = "jobs_current"
        }
    }
}
