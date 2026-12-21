#if !os(tvOS)
// Not compiled for tvOS: the Apple TV is read-only (no Secure Enclave key, no push, no state-changing sender).
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
// NostromoKit — DenyAllModel.swift
//
// The state behind the Deny-only confirm (N1) that an approval notification's "Deny" action opens.
//
// The action itself signs NOTHING: `PushModel.tap(_:action:)` only presents this screen. The model
// waits for the approval cards THIS device was offered (the store's waiting cards: only a device that
// holds Act is sent any), lists them read-only, and signs only when the operator presses the one
// button, through `HostedChatActions.denyAll` (one Face ID, one signed `deny` per card). There is no
// Allow here: the backend has no such method.
//
// Outcomes:
//   - all denied: "Denied from <device>", and the original notification is replaced by the same words;
//   - answered by someone else first: "Answered on <host>" or "Answered from <device>"; nothing changes
//     and nothing is posted (nothing went wrong);
//   - some denied, some not: "Denied N of M" with the first failure in card order, and the original is replaced;
//   - anything that stops a deny (no connection, nothing waiting, timed out, refused): one line on the
//     screen and, at once, one local notification saying which. Nothing is retried in the background.
//     "Nothing was sent" is said ONLY for a failure before anything was transmitted; an answer that may have
//     reached the Mac (or was transmitted and then ran out of time) says "may have reached" and to check there;
//   - the denies stay in flight past the signed answer's own expiry: the screen says "may have reached" and Close works;
//   - Face ID cancelled: nothing is sent, the screen stays.

import Foundation
import Combine

/// A local notification this model asks for: no actions, no payload.
public struct DenyNotice: Equatable, Sendable {
    public let title: String
    public let body: String

    public init(title: String, body: String) {
        self.title = title
        self.body = body
    }
}

/// Posts local notifications. The app's is the notification centre; tests inject a recorder.
@MainActor
public protocol DenyNoticePoster: AnyObject {
    /// A delivered local notification now, with no actions.
    func post(_ notice: DenyNotice)
    /// Removes the delivered notification of `item`, then posts `notice` in its thread.
    func replaceDelivered(item: String, with notice: DenyNotice)
}

/// What the model needs of the chat's actions: Deny for a batch of cards, and where each one stands.
@MainActor
public protocol DenyAllBackend: AnyObject {
    var approvalProgressPublisher: AnyPublisher<[String: ApprovalChoiceState], Never> { get }
    func denyAll(cards: [ApprovalCardModel]) -> HostedChatActions.ApprovalStart
}

extension HostedChatActions: DenyAllBackend {
    public var approvalProgressPublisher: AnyPublisher<[String: ApprovalChoiceState], Never> {
        $approvalProgress.eraseToAnyPublisher()
    }
}

public enum DenyCopy {
    public static func denied(device: String) -> String { "Denied from \(device)" }
    public static func partlyDenied(_ denied: Int, of total: Int) -> String { "Denied \(denied) of \(total)" }

    /// The one line for a failure. Fixed phrases and the host's name only: never a word of a request.
    public static func notDenied(_ failure: DenyAllModel.Failure, host: String) -> String {
        switch failure {
        case .unreachable:      return "Not denied: \(host) could not be reached"
        case .nothingWaiting:   return "Not denied: nothing is waiting on \(host) for this device"
        case .timedOut:         return "Not denied: the request on \(host) timed out"
        case .refused:          return "Not denied: \(host) refused it"
        case .cannotSend:       return "Not denied: this device cannot answer for \(host) right now"
        case .unresolved:       return "Not denied: could not tell which session on \(host) is asking"
        case .notLoaded:        return "Not denied: the request on \(host) did not load in time"
        case .couldNotDeliver:  return "Not denied: \(host) could not deliver it"
        case .mayHaveReached:   return "The deny may have reached \(host)"
        }
    }

    /// What the notification's body says under that line.
    public static func notDeniedDetail(_ failure: DenyAllModel.Failure) -> String {
        switch failure {
        case .unreachable, .notLoaded:                      return "Nothing was sent. The request is still waiting."
        case .nothingWaiting, .unresolved, .cannotSend:     return "Nothing was sent."
        case .timedOut, .refused:                           return "The request was not denied."
        case .couldNotDeliver:                              return "The request may still be waiting. Check on your Mac."
        case .mayHaveReached:                               return "It may have been denied, or may still be waiting. Check on your Mac."
        }
    }

    /// The body under a notice for a request that had already ended.
    public static let endedDetail = "Nothing was denied."
    /// The body of the notice that replaces the original after only some cards were denied.
    public static func partlyDeniedDetail(_ failure: DenyAllModel.Failure) -> String {
        "Some requests are still waiting. " + notDeniedDetail(failure)
    }
    /// The body of the notice that replaces the original after a full deny.
    public static func deniedDetail(host: String) -> String { host }
}

@MainActor
public final class DenyAllModel: ObservableObject {

    public enum Phase: Equatable {
        /// Resolving the session and waiting for the cards this device was offered.
        case looking
        /// The cards are on screen; the button is live.
        case ready
        /// Face ID is up or the denies are out.
        case denying
        case finished
    }

    public enum Failure: Equatable, Sendable {
        /// No connection, and nothing had been sent.
        case unreachable
        case nothingWaiting, timedOut, refused, cannotSend, unresolved
        /// The item still waits (the primary said so) but its cards were not on screen in time.
        case notLoaded
        /// The host said it could not deliver the answer.
        case couldNotDeliver
        /// The answer was transmitted and the host may have recorded it (the link dropped, or the answer's
        /// own time ran out after it was sent, or no result came back).
        case mayHaveReached
    }

    public enum Result: Equatable {
        case denied
        case answeredElsewhere(by: String)
        case failed(Failure)
    }

    @Published public private(set) var phase = Phase.looking
    /// The cards drawn, read-only. What Deny signs is each one's `localDigest`.
    @Published public private(set) var cards: [ApprovalCardModel] = []
    @Published public private(set) var results: [String: Result] = [:]
    /// The one line the screen shows once it has finished.
    @Published public private(set) var statusLine: String?

    public let payload: PushPayload
    public let host: String
    public let deviceName: String

    private let poster: DenyNoticePoster
    private let isConnected: () -> Bool
    private let waitTimeout: TimeInterval
    private let answerBound: TimeInterval
    private let sleep: (TimeInterval) async -> Void
    private var backend: DenyAllBackend?
    private var progress: AnyCancellable?
    private var waitTask: Task<Void, Never>?
    private var boundTask: Task<Void, Never>?
    private var batch: [ApprovalCardModel] = []
    private var latestStates: [String: ApprovalChoiceState] = [:]

    /// How long the cards of an item the primary says still waits may take to load on a cold start (a cellular
    /// VPN included), before the screen says they did not load. An item that ended never waits: it is refused
    /// at once with how it ended (`DenyTarget`).
    public nonisolated static let cardWait: TimeInterval = 20
    /// How long a signed deny may stay without a result before the screen gives up waiting: the signed answer's
    /// own expiry (60 s, `ActClock.approveWindow`) plus 5 s, so the actions' own expiry reports first.
    public nonisolated static let answerWait: TimeInterval = 65

    public init(payload: PushPayload, deviceName: String, poster: DenyNoticePoster,
                isConnected: @escaping () -> Bool, waitTimeout: TimeInterval = DenyAllModel.cardWait,
                answerBound: TimeInterval = DenyAllModel.answerWait,
                sleep: @escaping (TimeInterval) async -> Void = { try? await Task.sleep(nanoseconds: UInt64($0 * 1_000_000_000)) }) {
        self.payload = payload
        self.host = payload.host
        self.deviceName = deviceName
        self.poster = poster
        self.isConnected = isConnected
        self.waitTimeout = waitTimeout
        self.answerBound = answerBound
        self.sleep = sleep
    }

    /// Stops every timer: the screen is gone.
    public func stop() {
        waitTask?.cancel()
        boundTask?.cancel()
    }

    // MARK: - Looking

    /// The session resolved: its actions are the backend, and the wait for the cards starts. Signs nothing.
    public func use(backend: DenyAllBackend) {
        guard phase == .looking, self.backend == nil else { return }
        self.backend = backend
        progress = backend.approvalProgressPublisher.sink { [weak self] value in
            MainActor.assumeIsolated { self?.progressChanged(value) }
        }
        waitTask = Task { [weak self, waitTimeout, sleep] in
            await sleep(waitTimeout)
            guard !Task.isCancelled else { return }
            self?.waitEnded()
        }
    }

    /// The Deny cannot be aimed at a session (see `DenyTarget`): nothing is looked for and nothing is signed.
    public func refuse(_ failure: Failure) {
        guard phase == .looking else { return }
        finish(failure: failure)
    }

    /// The item had already ended: the screen says how, as the Waiting on you list does. A request that
    /// someone answered (or dismissed) is not a failure and posts nothing; one that timed out, was cancelled
    /// or just ended posts one notice, saying nothing was denied.
    public func refuse(ended: PushEndedWire) {
        guard phase == .looking else { return }
        phase = .finished
        waitTask?.cancel()
        let line = WaitingList.endingLine(for: ended, host: host)
        statusLine = line
        switch ended.how {
        case .answered, .dismissed: break
        case .timedOut, .cancelled, .ended:
            poster.post(DenyNotice(title: line, body: DenyCopy.endedDetail))
        }
    }

    /// The cards this device was offered, as the store holds them now. Only while looking or ready.
    public func offer(cards offered: [ApprovalCardModel]) {
        switch phase {
        case .looking:
            guard !offered.isEmpty else { return }
            waitTask?.cancel()
            cards = offered
            phase = .ready
        case .ready:
            if offered.isEmpty { finish(failure: .nothingWaiting) } else { cards = offered }
        case .denying, .finished:
            break
        }
    }

    /// What the screen says under a card once the denies are settled, nil before.
    public func resultLine(forCard cardId: String) -> String? {
        switch results[cardId] {
        case .denied?:                    return DenyCopy.denied(device: deviceName)
        case .answeredElsewhere(let by)?: return ActCopy.answeredOn(by.isEmpty ? host : by)
        case .failed(let failure)?:       return DenyCopy.notDenied(failure, host: host)
        case nil:                         return nil
        }
    }

    private func waitEnded() {
        guard phase == .looking else { return }
        finish(failure: isConnected() ? .notLoaded : .unreachable)
    }

    // MARK: - Confirm

    /// The operator pressed the button. The only place anything is signed.
    public func confirm() {
        guard phase == .ready, let backend else { return }
        batch = cards
        phase = .denying
        switch backend.denyAll(cards: batch) {
        case .started: break
        case .busy: phase = .ready
        case .unavailable: finish(failure: .cannotSend)
        }
    }

    private func progressChanged(_ states: [String: ApprovalChoiceState]) {
        latestStates = states
        guard phase == .denying else { return }
        let mine = batch.map { states[$0.card.cardId] }
        if mine.contains(where: { $0?.isInFlight == true }) {
            // A deny is out and nothing has come back: it does not wait for ever.
            if boundTask == nil, mine.contains(where: { if case .sent? = $0 { return true } else { return false } }) {
                startAnswerBound()
            }
            return
        }
        // Face ID cancelled (or nothing signed at all): nothing was sent, the screen stays.
        if mine.allSatisfy({ $0 == nil }) {
            phase = .ready
            return
        }
        var settled: [String: Result] = [:]
        for card in batch {
            settled[card.card.cardId] = Self.result(for: states[card.card.cardId])
        }
        finish(results: settled)
    }

    private func startAnswerBound() {
        boundTask = Task { [weak self, answerBound, sleep] in
            await sleep(answerBound)
            guard !Task.isCancelled else { return }
            self?.answerBoundEnded()
        }
    }

    /// The signed answers' time is up and the host never said how they ended: they may have reached it.
    private func answerBoundEnded() {
        guard phase == .denying else { return }
        var settled: [String: Result] = [:]
        for card in batch {
            let state = latestStates[card.card.cardId]
            if state?.isInFlight == true {
                settled[card.card.cardId] = .failed(.mayHaveReached)
            } else {
                settled[card.card.cardId] = Self.result(for: state)
            }
        }
        finish(results: settled)
    }

    private static func result(for state: ApprovalChoiceState?) -> Result {
        switch state {
        case .answered(let choice)?:
            return choice == .deny ? .denied : .answeredElsewhere(by: "")
        case .answeredElsewhere(let by)?:
            return .answeredElsewhere(by: by)
        case .refused(let reason)?:
            switch reason {
            case .notPending?: return .answeredElsewhere(by: "")
            case .timedOut?, .expired?: return .failed(.timedOut)
            default: return .failed(.refused)
            }
        case .expired?:
            // Only a transmitted answer expires (a send with no link is `notSent(.noConnection)`): it may have arrived.
            return .failed(.mayHaveReached)
        case .notSent(let reason)?:
            switch reason {
            case .noConnection:     return .failed(.unreachable)
            case .couldNotDeliver:  return .failed(.couldNotDeliver)
            case .mayHaveReached:   return .failed(.mayHaveReached)
            default:                return .failed(.couldNotDeliver)
            }
        case .authenticating?, .sent?, nil:
            return .failed(.cannotSend)
        }
    }

    // MARK: - Finish

    private func finish(failure: Failure) {
        phase = .finished
        waitTask?.cancel()
        boundTask?.cancel()
        statusLine = DenyCopy.notDenied(failure, host: host)
        poster.post(DenyNotice(title: statusLine ?? "", body: DenyCopy.notDeniedDetail(failure)))
    }

    private func finish(results settled: [String: Result]) {
        phase = .finished
        waitTask?.cancel()
        boundTask?.cancel()
        results = settled
        // Card order, never the dictionary's: the same outcome always reports the same failure.
        let ordered = batch.compactMap { settled[$0.card.cardId] }
        let deniedCount = ordered.filter { $0 == .denied }.count
        let failure = ordered.compactMap { result -> Failure? in
            if case .failed(let failure) = result { return failure }
            return nil
        }.first
        if let failure, deniedCount == 0 {
            statusLine = DenyCopy.notDenied(failure, host: host)
            poster.post(DenyNotice(title: statusLine ?? "", body: DenyCopy.notDeniedDetail(failure)))
        } else if let failure {
            let title = DenyCopy.partlyDenied(deniedCount, of: ordered.count)
            statusLine = title + ". " + DenyCopy.notDenied(failure, host: host)
            poster.replaceDelivered(item: payload.item, with: DenyNotice(title: title, body: DenyCopy.partlyDeniedDetail(failure)))
        } else if deniedCount > 0 {
            let line = DenyCopy.denied(device: deviceName)
            statusLine = line
            poster.replaceDelivered(item: payload.item, with: DenyNotice(title: line, body: DenyCopy.deniedDetail(host: host)))
        } else {
            // Someone else answered first: who, and nothing changes.
            let by = ordered.compactMap { result -> String? in
                if case .answeredElsewhere(let by) = result, !by.isEmpty { return by }
                return nil
            }.first
            statusLine = ActCopy.answeredOn(by ?? host)
        }
    }
}
#endif
