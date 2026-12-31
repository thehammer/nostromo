import Foundation
import NostromoKit

extension PerriAutoStateWire {
    /// Posting now, whether or not it has to be kept on soon.
    var isOn: Bool { state == .on || state == .reconfirmDue }

    /// Why it turned itself off, in the phone's words; nil when this app does not know the reason.
    var tripWords: String? { PerriAutoCopy.trip(PerriAutoWords.trip(trip)) }
    var lapseWords: String? { PerriAutoCopy.lapse(PerriAutoWords.lapse(lapse)) }
}

/// The words of auto mode's closed vocabularies. The reasons are NostromoKit's, by wire word.
enum PerriAutoWords {
    static func trip(_ why: PerriAutoTrip?) -> PerriDeviceAutoTrip? {
        why.flatMap { PerriDeviceAutoTrip(rawValue: $0.rawValue) }
    }

    static func lapse(_ why: PerriAutoLapse?) -> PerriDeviceAutoLapse? {
        why.flatMap { PerriDeviceAutoLapse(rawValue: $0.rawValue) }
    }

    /// "on this Mac", "from Dave's iPhone", "from the command line"; nil when nobody did it.
    static func who(_ by: PerriAutoByWire?) -> String? {
        switch by?.kind {
        case .mac?: return "on this Mac"
        case .device?: return "from " + (by?.name.isEmpty == false ? by?.name ?? "" : "a device")
        case .local?: return "from the command line"
        case .trip?, .lapse?, .unknown?, nil: return nil
        }
    }
}

/// Auto mode's row on this Mac, as a pure value: what the daemon last said, turned into lines and buttons. The row
/// draws it and composes nothing. It shows no repository list and no limit: there is none.
struct PerriAutoModeModel: Equatable {
    enum Button: Equatable {
        case turnOn, keepOn, turnOff

        var title: String {
            switch self {
            case .turnOn: return ActCopy.perriAutoTurnOn
            case .keepOn: return ActCopy.perriAutoKeepOn
            case .turnOff: return ActCopy.perriAutoTurnOff
            }
        }
    }

    static let unavailableLine = "Auto mode is not available on this Mac"

    private(set) var headlineLead = ""
    private(set) var headlineRest = ""
    /// Posting without asking: the lead is drawn in the accent.
    private(set) var isOn = false
    private(set) var detailLine: String?
    private(set) var bannerLine: String?
    private(set) var buttons: [Button] = []
    let noticeLine: String?

    var headline: String { headlineLead + headlineRest }

    init(state: PerriAutoStateWire?, notice: PerriAutoNotice? = nil, supported: Bool = true, offline: Bool = false,
         now: Date, timeZone: TimeZone = .current) {
        noticeLine = notice?.text
        if offline {
            headlineLead = "Auto mode: not connected to the Nostromo daemon"
        } else if !supported {
            headlineLead = "Needs an updated Nostromo daemon"
        } else if let state {
            show(state) { PerriCardTime.text(ms: $0, now: now, in: timeZone) }
        } else {
            headlineLead = "Auto mode: checking\u{2026}"
        }
    }

    private mutating func show(_ state: PerriAutoStateWire, time: (Int64) -> String) {
        switch state.state {
        case .on, .reconfirmDue:
            isOn = true
            headlineLead = PerriAutoCopy.on
            headlineRest = " · \(PerriAutoCopy.onRest) · \(state.postsSinceArmed) posted"
            let turnedOn = ["Turned on" + (PerriAutoWords.who(state.armedBy).map { " " + $0 } ?? ""),
                            state.armedAtMs.map(time)]
            detailLine = (turnedOn + ["last post " + (state.lastPostAtMs.map(time) ?? "none yet")])
                .compactMap { $0 }.joined(separator: " · ")
            buttons = [.turnOff]
            if state.state == .reconfirmDue {
                bannerLine = "Auto mode has been on for 7 days. It turns off"
                    + (state.lapsesAtMs.map { " at " + time($0) } ?? "") + " unless you keep it on."
                buttons = [.keepOn, .turnOff]
            }
        case .off:
            headlineLead = "Auto mode: off"
            if let who = PerriAutoWords.who(state.endedBy), let ended = state.endedAtMs {
                detailLine = "Turned off \(who) · \(time(ended))"
            }
            buttons = [.turnOn]
        case .tripped:
            headlineLead = PerriAutoCopy.trippedLine(PerriAutoWords.trip(state.trip))
            buttons = [.turnOn]
        case .lapsed:
            headlineLead = PerriAutoCopy.lapsedLine(PerriAutoWords.lapse(state.lapse))
            buttons = [.turnOn]
        case .unavailable:
            headlineLead = Self.unavailableLine
            switch state.whyUnavailable {
            case .perriDisabled?: detailLine = "Perri is not set up here"
            case .noLogin?: detailLine = "GitHub is not signed in"
            case .unknown?, nil: break
            }
        case .unknown:
            // It may be on: the kill switch stays.
            headlineLead = "Auto mode: update Nostromo to see it"
            buttons = [.turnOff]
        }
    }
}

/// One line of Settings' Recent list, from the audit.
struct PerriAutoLogLine: Equatable {
    let time: String
    let words: String
    /// The first characters of the commit.
    let head: String?
    /// The review on GitHub; only for one that was posted.
    let url: URL?

    init(_ row: PerriAutoLogRowWire, now: Date, timeZone: TimeZone = .current) {
        time = PerriWireDate.parse(row.at).map { PerriCardTime.text($0, now: now, in: timeZone) } ?? ""
        words = Self.words(row)
        head = row.head.map { String($0.prefix(7)) }
        url = row.event == "posted" ? Self.reviewURL(row) : nil
    }

    private static func words(_ row: PerriAutoLogRowWire) -> String {
        let who = PerriAutoWords.who(row.by).map { " " + $0 } ?? ""
        switch row.event {
        case "armed": return "Turned on" + who
        case "reconfirmed": return "Kept on" + who
        case "turned_off": return "Turned off" + who
        case "tripped": return joined("Turned itself off", PerriAutoCopy.trip(word(row.reason)))
        case "lapsed": return joined("Lapsed", PerriAutoCopy.lapse(word(row.reason)))
        case "posted": return posted(row)
        case "not_posted":
            let why: PerriNotPostedReason? = word(row.code)
            return joined("Not posted", why.map(PerriDecisionCardModel.notPostedWords))
        case "skipped":
            return "Not posted: " + PerriDecisionCardModel.autoSkipWords(word(row.reason) ?? .unknown)
        default: return "Update Nostromo to read this"
        }
    }

    private static func posted(_ row: PerriAutoLogRowWire) -> String {
        let pr = "\(row.repo ?? "a PR")" + (row.number.map { " #\($0)" } ?? "")
        switch row.reviewEvent {
        case .approve?: return "Approved " + pr
        case .requestChanges?: return "Requested changes on " + pr
        case .leave?, .unknown?, nil: return "Posted on " + pr
        }
    }

    /// `text` as a word of the vocabulary `W`; nil when it is none.
    private static func word<W: RawRepresentable>(_ text: String?) -> W? where W.RawValue == String {
        text.flatMap(W.init(rawValue:))
    }

    private static func joined(_ lead: String, _ words: String?) -> String { words.map { "\(lead): \($0)" } ?? lead }

    /// The only link built here. A repository that is not plainly `owner/name` (`..` is no name) gets none.
    private static func reviewURL(_ row: PerriAutoLogRowWire) -> URL? {
        guard let repo = row.repo, let number = row.number, number > 0, let review = row.reviewId, review > 0,
              repo.range(of: "^[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+$", options: .regularExpression) != nil,
              !repo.split(separator: "/").contains(where: { $0 == "." || $0 == ".." })
        else { return nil }
        return URL(string: "https://github.com/\(repo)/pull/\(number)#pullrequestreview-\(review)")
    }
}
