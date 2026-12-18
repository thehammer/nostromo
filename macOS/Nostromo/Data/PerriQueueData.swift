import Foundation
import NostromoKit

// The Mac's side of the curated Perri queue's wire: the `curation` block a frame carries, the two
// verbs (`perri_queue_act`, `perri_queue_history`) and the router that hands each reply to the
// request that asked. Kit decodes the counts, the rows and the replies (`PerriQueueCuration.swift`);
// what is here is what Kit does not know yet (`curation.store`) and what only the Mac does (send).

/// Where this Mac keeps the queue's hidden states. Mirrors `curation.store` (`home | replica | off`).
/// A frame without the field is `home` (a daemon that has no sharing), and a word this build does
/// not know is `home` too: it is only ever read to hide write actions, and a refused write is
/// worded, so the safe reading of an unknown word is the one that still tells the person why.
enum PerriQueueStore: String, Equatable {
    case home, replica, off
}

/// A frame's `curation` and the store it names, as the app keeps them. Decodes from the `curation`
/// object itself.
struct PerriCurationInfo: Decodable, Equatable {
    let curation: PerriQueueCuration
    let store: PerriQueueStore

    private enum CodingKeys: String, CodingKey { case store }

    init(curation: PerriQueueCuration, store: PerriQueueStore = .home) {
        self.curation = curation
        self.store = store
    }

    init(from decoder: Decoder) throws {
        curation = try PerriQueueCuration(from: decoder)
        let raw = try? decoder.container(keyedBy: CodingKeys.self).decode(String.self, forKey: .store)
        store = raw.flatMap(PerriQueueStore.init(rawValue:)) ?? .home
    }
}

/// A `pr_list` pane's rows with the queue's counts: every row the queue holds, each carrying its group.
struct PerriQueueContent: Equatable {
    let items: [PrListItemModel]
    let info: PerriCurationInfo
}

// MARK: - The verbs

/// `perri_queue_act`: defer, ignore, hold or unhide one PR. An argument the verb does not take is
/// left out, which the daemon would refuse.
struct ClientPerriQueueAct: Encodable, Equatable {
    let requestId: String
    let op: PerriQueueVerb
    let repo: String
    let number: Int
    var reason: String?
    var deferredTo: String?
    /// `YYYY-MM-DD`: midnight of that day, in the daemon's zone.
    var until: String?
    var resurfaceOnNewHead: Bool?
    var untilHeadChanges: Bool?

    enum CodingKeys: String, CodingKey {
        case type, op, repo, number, reason, until
        case requestId = "request_id"
        case deferredTo = "deferred_to"
        case resurfaceOnNewHead = "resurface_on_new_head"
        case untilHeadChanges = "until_head_changes"
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode("perri_queue_act", forKey: .type)
        try c.encode(requestId, forKey: .requestId)
        try c.encode(op, forKey: .op)
        try c.encode(repo, forKey: .repo)
        try c.encode(number, forKey: .number)
        try c.encodeIfPresent(reason, forKey: .reason)
        try c.encodeIfPresent(deferredTo, forKey: .deferredTo)
        try c.encodeIfPresent(until, forKey: .until)
        try c.encodeIfPresent(resurfaceOnNewHead, forKey: .resurfaceOnNewHead)
        try c.encodeIfPresent(untilHeadChanges, forKey: .untilHeadChanges)
    }
}

/// `perri_queue_history`: one PR's manual-state history.
struct ClientPerriQueueHistory: Encodable, Equatable {
    let requestId: String
    let repo: String
    let number: Int

    enum CodingKeys: String, CodingKey {
        case type, repo, number
        case requestId = "request_id"
    }

    func encode(to encoder: Encoder) throws {
        var c = encoder.container(keyedBy: CodingKeys.self)
        try c.encode("perri_queue_history", forKey: .type)
        try c.encode(requestId, forKey: .requestId)
        try c.encode(repo, forKey: .repo)
        try c.encode(number, forKey: .number)
    }
}

// MARK: - Answers

/// What an act came back as: done, or a closed refusal word (never shown raw; see
/// `PerriQueueErrorWording`). `notSent` and `noAnswer` are the app's own: the frame never left, or
/// the daemon never answered.
enum PerriQueueActOutcome: Equatable {
    case ok
    case refused(String)

    static let notSent = PerriQueueActOutcome.refused("not_sent")
    static let noAnswer = PerriQueueActOutcome.refused("no_answer")

    init(_ result: PerriQueueActResult) {
        self = result.isOk ? .ok : .refused(result.outcome)
    }
}

/// A history's entries, or why there are none.
enum PerriQueueHistoryOutcome: Equatable {
    case entries([PerriQueueHistoryEntry])
    case refused(String)

    init(_ response: PerriQueueHistoryResponse) {
        self = response.outcome == "ok" ? .entries(response.entries) : .refused(response.outcome)
    }
}

/// Matches `perri_queue_act_result` and `perri_queue_history_resp` frames to the request that asked,
/// by `request_id`. Each handler runs once, on the main thread. Pure: nothing here touches the socket.
final class PerriQueueRequestRouter {
    private var acts: [String: (PerriQueueActOutcome) -> Void] = [:]
    private var histories: [String: (PerriQueueHistoryOutcome) -> Void] = [:]

    var pendingCount: Int { acts.count + histories.count }

    func registerAct(requestId: String, completion: @escaping (PerriQueueActOutcome) -> Void) {
        acts[requestId] = completion
    }

    func registerHistory(requestId: String, completion: @escaping (PerriQueueHistoryOutcome) -> Void) {
        histories[requestId] = completion
    }

    /// An answer nobody asked for (or one that already timed out) is dropped.
    func deliver(_ result: PerriQueueActResult) {
        acts.removeValue(forKey: result.requestId)?(PerriQueueActOutcome(result))
    }

    func deliver(_ response: PerriQueueHistoryResponse) {
        histories.removeValue(forKey: response.requestId)?(PerriQueueHistoryOutcome(response))
    }

    /// The request never left, or went unanswered: refuse it with `outcome`.
    func failAct(requestId: String, _ outcome: PerriQueueActOutcome) {
        acts.removeValue(forKey: requestId)?(outcome)
    }

    func failHistory(requestId: String, outcome: String) {
        histories.removeValue(forKey: requestId)?(.refused(outcome))
    }

    /// The connection dropped: nothing waiting for an answer gets one.
    func failAll() {
        let pendingActs = acts
        let pendingHistories = histories
        acts = [:]
        histories = [:]
        for (_, handler) in pendingActs { handler(.notSent) }
        for (_, handler) in pendingHistories { handler(.refused("not_sent")) }
    }
}

// MARK: - AppStore

extension AppStore {
    /// Rows that need the operator, from the last frame's `curation`: what the sidebar pill counts. Nil
    /// until a frame has carried it (not fetched yet, or an older daemon): never bumps, never hidden rows.
    var perriNeedsYouCount: Int? { perriCuration?.counts.needsYou }

    /// How long an act or a history waits for the daemon before the sheet says so.
    static let perriQueueAnswerTimeout: TimeInterval = 10

    /// Send one act; `completion` gets the daemon's answer, or a refusal when the frame never left or no
    /// answer came. The queue itself moves when the next frame arrives, not here.
    func perriQueueAct(_ msg: ClientPerriQueueAct, completion: @escaping (PerriQueueActOutcome) -> Void) {
        perriQueueRequests.registerAct(requestId: msg.requestId, completion: completion)
        let sent = perriQueueActSender?(msg) ?? client.sendPerriQueueAct(msg)
        if !sent { perriQueueRequests.failAct(requestId: msg.requestId, .notSent); return }
        DispatchQueue.main.asyncAfter(deadline: .now() + Self.perriQueueAnswerTimeout) { [weak self] in
            self?.perriQueueRequests.failAct(requestId: msg.requestId, .noAnswer)
        }
    }

    func perriQueueHistory(repo: String, number: Int, completion: @escaping (PerriQueueHistoryOutcome) -> Void) {
        let msg = ClientPerriQueueHistory(requestId: UUID().uuidString, repo: repo, number: number)
        perriQueueRequests.registerHistory(requestId: msg.requestId, completion: completion)
        let sent = perriQueueHistorySender?(msg) ?? client.sendPerriQueueHistory(msg)
        if !sent { perriQueueRequests.failHistory(requestId: msg.requestId, outcome: "not_sent"); return }
        DispatchQueue.main.asyncAfter(deadline: .now() + Self.perriQueueAnswerTimeout) { [weak self] in
            self?.perriQueueRequests.failHistory(requestId: msg.requestId, outcome: "no_answer")
        }
    }
}
