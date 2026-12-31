#if !os(tvOS)
// Not compiled for tvOS: the Apple TV is read-only (no Secure Enclave key, no push, no state-changing sender).
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
// NostromoKit — DecisionActions.swift
//
// What the operator answers a decision with from this device, and where each answer stands: the
// decision-shaped twin of the approval half of `HostedChatActions` (`answerApproval`, `allow`,
// `recheckAfterFaceID`, `signAndSend`, the 60 s resend window, `applyApproval`).
//
// One answer goes through:
//
//   tap + confirm → fresh Face ID (a new `LAContext`, never reused, never the Act session's)
//     → re-check (still open, the same digest, still answerable, not past its deadline)
//     → sign what the card DREW → send → Sent → Answered | Answered elsewhere | Refused | Expired
//
// Cancelling Face ID sends nothing and the card stays as it was. An answer signed and not delivered is
// sent again, byte for byte, while its minute lasts (`ActClock.approveWindow`) and is Expired after.
// A refusal is final for that answer. Nothing here logs: no prompt, label, detail or choice id.

import Foundation
import Combine

@MainActor
public final class DecisionActions: ObservableObject {

    /// What `answer` and `dismiss` did.
    public enum Start: Equatable {
        case started
        /// An answer to this decision is already authenticating or waiting for its result.
        case busy
        /// This card cannot be answered here (read-only, a choice it did not offer, no way to sign).
        case unavailable
    }

    /// Where this phone's answer to each decision stands, by `key(host:requestId:)`. No entry: not answered.
    @Published public private(set) var progress: [String: DecisionProgress] = [:]

    /// The store's decision as it is now, asked again after Face ID returns and before anything is signed.
    /// With none wired nothing is signed. nil: the decision is not open any more.
    public var cardSource: (@MainActor (_ host: String?, _ requestId: String) -> DecisionCard?)?
    /// How the host said the decision ended, if it did (the re-check reads it before anything else).
    public var endingSource: (@MainActor (_ host: String?, _ requestId: String) -> DecisionEndingRecord?)?

    private struct Send {
        let key: String
        let answer: DeviceDecideAnswer
        let envelope: ActEnvelope
        let host: String
        let signedAt: ContinuousClock.Instant
        var transmitted: Bool
        var asked = false
    }

    private let transport: any DaemonTransport
    private let actClient: DeviceActClient
    private let actStore: DeviceActStore
    private let session: ActSession
    private let clock: ActClock
    private var sends: [String: Send] = [:]
    private var connected: Bool
    private var cancellables = Set<AnyCancellable>()
    private var expiryTask: Task<Void, Never>?
    private var retired = false
    static let expiryCheckInterval: Duration = .seconds(5)

    public init(transport: any DaemonTransport, client: DeviceActClient, store: DeviceActStore,
                session: ActSession, clock: ActClock) {
        self.transport = transport
        self.actClient = client
        self.actStore = store
        self.session = session
        self.clock = clock
        self.connected = transport.connected
        transport.framePublisher
            .receive(on: RunLoop.main)
            .sink { [weak self] frame in MainActor.assumeIsolated { self?.handle(frame) } }
            .store(in: &cancellables)
        transport.connectedPublisher
            .removeDuplicates()
            .receive(on: RunLoop.main)
            .sink { [weak self] up in MainActor.assumeIsolated { self?.connectionChanged(up) } }
            .store(in: &cancellables)
        // The card follows the grant and the Face ID prompt.
        store.objectWillChange
            .sink { [weak self] _ in self?.objectWillChange.send() }
            .store(in: &cancellables)
    }

    /// An answer is being signed, or was signed, has no result and can still be sent.
    var awaitsHost: Bool {
        progress.values.contains(.authenticating)
            || sends.values.contains { clock.isWithinApproveWindow(since: $0.signedAt) }
    }

    // MARK: - What the card needs to know

    public nonisolated static func key(host: String?, requestId: String) -> String { DecisionRef.key(host: host, requestId: requestId) }

    /// The primary's time now, in ms (what a decision's deadline is measured on).
    public var primaryNowMs: UInt64 { clock.createdAtMs() }

    /// This device's own name.
    public var deviceName: String { actStore.deviceName }

    /// Whether this device may sign an answer at all: it holds Act, the primary serves Act and takes
    /// decisions from devices. Whether THIS decision may be answered is the card's own facts on top.
    public var canSendAnswers: Bool {
        actStore.tier == .act && actStore.canAct && actClient.primaryServesAct && actClient.primaryServesDecisions
    }

    /// The name the primary answers to for a decision of its own sessions, nil when it sent none.
    public var primaryHostName: String? { actClient.primaryHostName }

    public func progress(host: String?, requestId: String) -> DecisionProgress? {
        progress[Self.key(host: host, requestId: requestId)]
    }

    // MARK: - Answering

    /// The operator confirmed `choice` on `card`.
    @discardableResult
    public func answer(card: DecisionCardModel, choice: DecisionChoice) -> Start {
        guard card.card.choice(withId: choice.id) != nil else { return .unavailable }
        return begin(card: card, answer: .choice(choice.id))
    }

    /// The operator confirmed Dismiss on `card`.
    @discardableResult
    public func dismiss(card: DecisionCardModel) -> Start {
        begin(card: card, answer: .dismiss)
    }

    private func begin(card: DecisionCardModel, answer: DeviceDecideAnswer) -> Start {
        let host = card.card.host
        let key = Self.key(host: host, requestId: card.card.requestId)
        guard !retired, host != nil, card.canTap, canSendAnswers else { return .unavailable }
        guard progress[key]?.isInFlight != true else { return .busy }
        progress[key] = .authenticating
        Task { @MainActor [weak self] in await self?.run(card: card, answer: answer, key: key) }
        return .started
    }

    /// A fresh authentication, a signer for that context alone, one signature, then both are dropped.
    private func run(card: DecisionCardModel, answer: DeviceDecideAnswer, key: String) async {
        guard let reason = card.faceIDReason(for: answer.selection),
              let context = await session.authenticateForAllow(reason: reason) else {
            clearAuthenticating(key)
            return
        }
        defer { context.invalidate() }
        guard await session.waitUntilActive(), !retired else {
            clearAuthenticating(key)
            return
        }
        // Face ID takes seconds: what was tapped may be gone, replaced, closed or out of time by now.
        if let outcome = recheckAfterFaceID(card) {
            progress[key] = outcome
            return
        }
        guard canSendAnswers, let host = card.card.host, let signer = session.signer(with: context) else {
            clearAuthenticating(key)
            return
        }
        signAndSend(card: card, answer: answer, host: host, key: key, signer: signer)
    }

    /// Why the card captured at the tap may no longer be signed, nil when it still may: it is still open,
    /// still the same card (the digest of what is held now is the digest of what was drawn), still
    /// answerable, and not past its deadline on the primary's clock.
    func recheckAfterFaceID(_ tapped: DecisionCardModel) -> DecisionProgress? {
        let id = tapped.card.requestId
        let host = tapped.card.host
        if let end = endingSource?(host, id) {
            switch end.kind {
            case .timedOut:            return .refused(.timedOut)
            case .answered(let by?):   return .answeredElsewhere(by: by, atMs: nil)
            case .dismissed(let by?):  return .answeredElsewhere(by: by, atMs: nil, dismissed: true)
            case .answered:            return .answeredElsewhere(by: host ?? "", atMs: nil)
            case .dismissed:           return .answeredElsewhere(by: host ?? "", atMs: nil, dismissed: true)
            case .cancelled:           return .refused(.notPending)
            }
        }
        guard let current = cardSource?(host, id) else { return .refused(.notPending) }
        let now = DecisionCardModel(card: current, agent: tapped.agent, deviceName: tapped.deviceName,
                                    canSendAnswers: canSendAnswers, progress: nil, ending: nil,
                                    confirming: nil, nowMs: clock.createdAtMs())
        guard now.localDigest == tapped.localDigest else { return .refused(.requestChanged) }
        guard now.readOnlyReason == nil else { return .refused(.notAnswerable) }
        if let deadline = current.deadlineMs, clock.createdAtMs() >= deadline { return .refused(.timedOut) }
        return nil
    }

    private func clearAuthenticating(_ key: String) {
        if progress[key] == .authenticating { progress[key] = nil }
    }

    private func signAndSend(card: DecisionCardModel, answer: DeviceDecideAnswer, host: String, key: String,
                             signer: any ActSigner) {
        guard let envelope = try? actClient.signDecide(card: card, answer: answer, host: host, signer: signer) else {
            clearAuthenticating(key)
            return
        }
        // The 60 s run from the signature, which is made after Face ID.
        var send = Send(key: key, answer: answer, envelope: envelope, host: host, signedAt: clock.now(),
                        transmitted: false)
        if actClient.transmit(envelope) != nil {
            progress[key] = .notSent(.noConnection)
            return
        }
        send.transmitted = true
        sends[envelope.actionId] = send
        progress[key] = .sent(answer)
        scheduleExpiryCheck()
    }

    // MARK: - Results

    func handle(_ frame: HostedServerMsg) {
        guard !retired, case .deviceActResult(let result) = frame.msg else { return }
        clock.sync(serverTimeMs: result.serverTimeMs)
        guard let send = sends[result.actionId] else { return }
        apply(result, send: send)
    }

    private func apply(_ result: DeviceActResultWire, send: Send) {
        let state: DecisionProgress
        switch result.state {
        case .answered:           state = .answered(send.answer, atMs: result.atMs)
        case .answeredElsewhere:  state = .answeredElsewhere(by: result.by ?? send.host, atMs: result.atMs,
                                                              dismissed: result.choice == nil)
        case .refused:            state = .refused(result.reason)
        case .lost:               state = .notSent(result.reason == .mayHaveReached ? .mayHaveReached : .couldNotDeliver)
        case .neverReceived:
            // Status only: the host never received it. Inside the minute it is simply sent again; past
            // it, it is Expired and never sent.
            if clock.isWithinApproveWindow(since: send.signedAt) {
                _ = actClient.transmit(send.envelope)
            } else {
                expire(result.actionId)
            }
            return
        default:                  return
        }
        sends[result.actionId] = nil
        progress[send.key] = state
    }

    // MARK: - Link and time

    /// The link went up or down. Up: an answer still inside its minute goes again, byte for byte; one past
    /// it is Expired and is never sent.
    func connectionChanged(_ up: Bool) {
        guard !retired else { return }
        connected = up
        guard up else { return }
        for (id, send) in sends where progress[send.key]?.isInFlight == true {
            if clock.isWithinApproveWindow(since: send.signedAt) {
                _ = actClient.transmit(send.envelope)
            } else {
                expire(id)
            }
        }
    }

    /// At a minute from the signature: not sent is Expired; sent with no result is asked about once.
    /// Runs every few seconds by itself while an answer waits; public so it can be driven by hand.
    public func checkExpiry() {
        guard !retired else { return }
        for (id, send) in sends where !clock.isWithinApproveWindow(since: send.signedAt) {
            guard progress[send.key]?.isInFlight == true else { continue }
            if !send.transmitted || !connected {
                expire(id)
            } else if !send.asked {
                sends[id]?.asked = true
                actClient.requestStatus(host: send.host, actionIds: [id])
            }
        }
    }

    private func expire(_ actionId: String) {
        guard let send = sends[actionId] else { return }
        sends[actionId] = nil
        progress[send.key] = .expired
    }

    private func scheduleExpiryCheck() {
        guard expiryTask == nil else { return }
        expiryTask = Task { @MainActor [weak self] in
            while let self, !Task.isCancelled, !self.sends.isEmpty {
                try? await Task.sleep(for: Self.expiryCheckInterval)
                self.checkExpiry()
            }
            self?.expiryTask = nil
        }
    }

    // MARK: - End

    /// Ends this object: it hears nothing more and sends nothing more.
    func retire() {
        retired = true
        expiryTask?.cancel()
        cancellables.removeAll()
    }

    /// Forgets every answer (revoke, un-pair).
    func wipe() {
        progress = [:]
        sends = [:]
    }
}
#endif
