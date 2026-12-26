import Combine
import Foundation

/// What the store needs of the daemon connection. `NostromodClient` is the real one (it adds the operator nonce
/// and sends only to a daemon that advertised the feature); tests pass a fake. False: nothing was sent.
protocol PerriDecisionsTransport: AnyObject {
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
/// is `posting` only when the daemon says so.
///
/// Starting and answering need a person's gesture (the caller passes the `SharingGesture` `PersonGate` allowed;
/// nil sends nothing). Stopping is a tightening and needs none.
final class PerriDecisionsStore: ObservableObject {
    @Published private(set) var decisions: [PerriDecisionWire] = []
    @Published private(set) var run: PerriRunWire?
    @Published private(set) var startNotice: PerriRunCardModel.StartNotice?
    /// The last answer to a click on each decision (a lost race, a refusal), until the decision is no longer
    /// open or left.
    @Published private(set) var lastResults: [String: PerriAnswerResult] = [:]

    private(set) var decisionsSupported = false
    private(set) var runSupported = false

    private let transport: PerriDecisionsTransport?
    private let makeId: () -> String

    init(transport: PerriDecisionsTransport?, makeId: @escaping () -> String = { UUID().uuidString }) {
        self.transport = transport
        self.makeId = makeId
    }

    /// Whether the daemon offers anything for the Perri pane to show.
    var available: Bool { decisionsSupported || runSupported }

    func connectionChanged(connected: Bool, decisionsSupported: Bool, runSupported: Bool) {
        self.decisionsSupported = connected && decisionsSupported
        self.runSupported = connected && runSupported
        decisions = []
        run = nil
        startNotice = nil
        lastResults = [:]
        guard connected else { return }
        if self.decisionsSupported { transport?.perriDecisionsGet(requestId: makeId()) }
        if self.runSupported { transport?.perriRunGet(requestId: makeId()) }
    }

    func handle(_ msg: ServerMsg) {
        switch msg {
        case .perriDecisions(let frame):
            decisions = PerriDecisionsOrder.sorted(frame.decisions)
            dropResultsOfDecisionsNoLongerAnswerable()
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
        default:
            break
        }
    }

    /// Asks the daemon to start Perri's review of her queue. Only for a person's gesture.
    func startReview(gesture: SharingGesture?) {
        guard gesture != nil else { return }
        startNotice = nil
        transport?.perriRunStart(requestId: makeId())
    }

    /// A tightening: needs no gesture.
    func stopReview() {
        transport?.perriRunStop(requestId: makeId())
    }

    /// Asks the daemon to post the review `answer` implies. Only for a person's gesture, and never `leave`
    /// (that is the device's "answer it at the Mac") or an answer this app does not know.
    func answer(decisionId: String, answer: PerriAnswer, gesture: SharingGesture?) {
        guard gesture != nil, answer == .approve || answer == .requestChanges else { return }
        lastResults[decisionId] = nil
        transport?.perriDecisionAnswer(requestId: makeId(), decisionId: decisionId, answer: answer)
    }

    private func dropResultsOfDecisionsNoLongerAnswerable() {
        let answerable = Set(decisions.filter { $0.state == .open || $0.state == .left }.map(\.id))
        let kept = lastResults.filter { answerable.contains($0.key) }
        if kept.count != lastResults.count { lastResults = kept }
    }
}
