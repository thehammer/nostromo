import Combine
import Foundation

/// What the store needs of the daemon connection. `NostromodClient` is the real one (it adds the operator nonce
/// and sends only to a daemon that advertised the feature); tests pass a fake. False: nothing was sent.
protocol PerriDecisionsTransport: AnyObject {
    /// Without it the daemon has given this app no nonce and every request below is dropped.
    var isOperatorVerified: Bool { get }
    var supportsPerriDecisions: Bool { get }
    var supportsPerriRun: Bool { get }
    @discardableResult func perriDecisionsGet(requestId: String) -> Bool
    @discardableResult func perriDecisionAnswer(requestId: String, decisionId: String, answer: PerriAnswer) -> Bool
    @discardableResult func perriRunGet(requestId: String) -> Bool
    @discardableResult func perriRunStart(requestId: String) -> Bool
    @discardableResult func perriRunStop(requestId: String) -> Bool
}

extension NostromodClient: PerriDecisionsTransport {}

/// What the daemon last said about Perri's decisions and her run, and the three things the Mac may ask: start a
/// review, stop it, answer a decision. It shows the daemon's words and never its own click: a posting answer
/// is `posting` only when the daemon says so. Between the click and that word the decision is `sending`, and
/// takes no second answer.
///
/// Starting and answering need a person's gesture (the caller passes the `SharingGesture` `PersonGate` allowed;
/// nil sends nothing). Stopping is a tightening and needs none.
final class PerriDecisionsStore: ObservableObject {
    @Published private(set) var decisions: [PerriDecisionWire] = []
    @Published private(set) var run: PerriRunWire?
    @Published private(set) var startNotice: PerriRunCardModel.StartNotice?
    /// The last answer to a click on each decision (a lost race, a refusal, a send that failed), until the
    /// decision is no longer open or left.
    @Published private(set) var lastResults: [String: PerriAnswerResult] = [:]
    /// Whether the daemon verified this app as the operator on this connection.
    @Published private(set) var operatorVerified = false
    /// The connection dropped after a daemon had offered something: the pane says so rather than vanishing.
    @Published private(set) var offline = false
    /// The answers sent and not yet settled, by decision.
    @Published private var sending: [String: PendingAnswer] = [:]

    private struct PendingAnswer {
        let requestId: String
        /// The offer that was answered: a later one means the daemon took the answer and put the decision back.
        let offeredAtMs: Int64?
    }

    private(set) var decisionsSupported = false
    private(set) var runSupported = false

    private let transport: PerriDecisionsTransport?
    private let makeId: () -> String

    init(transport: PerriDecisionsTransport?, makeId: @escaping () -> String = { UUID().uuidString }) {
        self.transport = transport
        self.makeId = makeId
    }

    /// Whether the Perri pane has anything to show.
    var available: Bool { decisionsSupported || runSupported || offline }

    func isSending(_ decisionId: String) -> Bool { sending[decisionId] != nil }

    func connectionChanged(connected: Bool, decisionsSupported: Bool, runSupported: Bool) {
        offline = !connected && (offline || available)
        operatorVerified = connected && transport?.isOperatorVerified == true
        self.decisionsSupported = connected && decisionsSupported
        self.runSupported = connected && runSupported
        decisions = []
        run = nil
        startNotice = nil
        lastResults = [:]
        sending = [:]
        guard connected else { return }
        if self.decisionsSupported { transport?.perriDecisionsGet(requestId: makeId()) }
        if self.runSupported { transport?.perriRunGet(requestId: makeId()) }
    }

    func handle(_ msg: ServerMsg) {
        switch msg {
        case .perriDecisions(let frame):
            decisions = PerriDecisionsOrder.sorted(frame.decisions)
            dropResultsOfDecisionsNoLongerAnswerable()
            settleSendingAgainstTheList()
        case .perriRunState(let frame):
            run = frame.run
        case .perriRunStartResult(let wire):
            switch wire.result {
            case .started, .alreadyRunning: startNotice = nil
            case .notOperatorApp, .saveFailed, .unknown: startNotice = .tryAgain
            case .failed(let reason): startNotice = .failed(reason)
            }
        case .perriDecisionAnswerResult(let wire):
            lastResults[wire.decisionId] = wire.result
            // `accepted` can arrive before the list that says `posting`: keep `sending` until the list moves,
            // or the buttons would come back for a moment.
            if wire.result != .accepted, sending[wire.decisionId]?.requestId == wire.requestId {
                sending[wire.decisionId] = nil
            }
        default:
            break
        }
    }

    /// Asks the daemon to start Perri's review of her queue. Only for a person's gesture.
    func startReview(gesture: SharingGesture?) {
        guard gesture != nil else { return }
        startNotice = nil
        if transport?.perriRunStart(requestId: makeId()) != true { startNotice = .tryAgain }
    }

    /// A tightening: needs no gesture.
    func stopReview() {
        transport?.perriRunStop(requestId: makeId())
    }

    /// Asks the daemon to post the review `answer` implies. Only for a person's gesture, and never `leave`
    /// (that is the device's "answer it at the Mac") or an answer this app does not know. Nothing while an
    /// answer to this decision is still being sent.
    ///
    /// `shown` is the decision as the person saw it. The request names it by id only, and a new list can arrive
    /// before the pane has redrawn, so nothing is sent unless the store still holds exactly that value.
    func answer(_ shown: PerriDecisionWire, answer: PerriAnswer, gesture: SharingGesture?) {
        let decisionId = shown.id
        guard gesture != nil, answer == .approve || answer == .requestChanges, !isSending(decisionId) else { return }
        guard decisions.first(where: { $0.id == decisionId }) == shown else {
            lastResults[decisionId] = .changedSinceShown
            return
        }
        lastResults[decisionId] = nil
        let requestId = makeId()
        if transport?.perriDecisionAnswer(requestId: requestId, decisionId: decisionId, answer: answer) == true {
            sending[decisionId] = PendingAnswer(requestId: requestId, offeredAtMs: shown.offeredAtMs)
        } else {
            lastResults[decisionId] = .notSent
        }
    }

    private var answerableOffers: [String: Int64] {
        Dictionary(decisions.filter { $0.state == .open || $0.state == .left }.map { ($0.id, $0.offeredAtMs) },
                   uniquingKeysWith: { first, _ in first })
    }

    /// A send is over once the list shows the daemon moved the decision: gone, no longer answerable, or offered
    /// again.
    private func settleSendingAgainstTheList() {
        let offers = answerableOffers
        let kept = sending.filter { id, pending in offers[id] != nil && offers[id] == pending.offeredAtMs }
        if kept.count != sending.count { sending = kept }
    }

    private func dropResultsOfDecisionsNoLongerAnswerable() {
        let answerable = answerableOffers
        let kept = lastResults.filter { answerable[$0.key] != nil }
        if kept.count != lastResults.count { lastResults = kept }
    }
}
