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
//   - anything that stops a deny (no connection, nothing waiting, timed out, refused): one line on the
//     screen and, at once, one local notification saying which. Nothing is retried in the background;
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
    public static func notDenied(_ failure: DenyAllModel.Failure, host: String) -> String {
        switch failure {
        case .unreachable:     return "Not denied: \(host) could not be reached"
        case .nothingWaiting:  return "Not denied: nothing is waiting on \(host) for this device"
        case .timedOut:        return "Not denied: the request on \(host) timed out"
        case .refused:         return "Not denied: \(host) refused it"
        case .cannotSend:      return "Not denied: this device cannot answer for \(host) right now"
        case .unresolved:      return "Not denied: could not tell which session on \(host) is asking"
        }
    }
    public static func notDeniedDetail(_ failure: DenyAllModel.Failure) -> String {
        switch failure {
        case .unreachable:                          return "Nothing was sent. The request is still waiting."
        case .nothingWaiting, .unresolved, .cannotSend: return "Nothing was sent."
        case .timedOut, .refused:                   return "The request was not denied."
        }
    }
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
        case unreachable, nothingWaiting, timedOut, refused, cannotSend, unresolved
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
    private var backend: DenyAllBackend?
    private var progress: AnyCancellable?
    private var waitTask: Task<Void, Never>?
    private var batch: [ApprovalCardModel] = []

    public init(payload: PushPayload, deviceName: String, poster: DenyNoticePoster,
                isConnected: @escaping () -> Bool, waitTimeout: TimeInterval = 3) {
        self.payload = payload
        self.host = payload.host
        self.deviceName = deviceName
        self.poster = poster
        self.isConnected = isConnected
        self.waitTimeout = waitTimeout
    }

    // MARK: - Looking

    /// The session resolved: its actions are the backend, and the wait for the cards starts. Signs nothing.
    public func attach(backend: DenyAllBackend) {
        guard phase == .looking, self.backend == nil else { return }
        self.backend = backend
        progress = backend.approvalProgressPublisher.sink { [weak self] value in
            MainActor.assumeIsolated { self?.progressChanged(value) }
        }
        waitTask = Task { [weak self, waitTimeout] in
            try? await Task.sleep(nanoseconds: UInt64(waitTimeout * 1_000_000_000))
            guard !Task.isCancelled else { return }
            self?.waitEnded()
        }
    }

    /// The primary could not name the session to deny in (no link, or no single session).
    public func routeFailed(reachable: Bool) {
        guard phase == .looking else { return }
        finish(failure: reachable ? .unresolved : .unreachable)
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
        finish(failure: isConnected() ? .nothingWaiting : .unreachable)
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
        guard phase == .denying else { return }
        let mine = batch.map { states[$0.card.cardId] }
        if mine.contains(where: { $0?.isInFlight == true }) { return }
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
            return .failed(.timedOut)
        case .notSent?:
            return .failed(.unreachable)
        case .authenticating?, .sent?, nil:
            return .failed(.cannotSend)
        }
    }

    // MARK: - Finish

    private func finish(failure: Failure) {
        phase = .finished
        waitTask?.cancel()
        statusLine = DenyCopy.notDenied(failure, host: host)
        poster.post(DenyNotice(title: statusLine ?? "", body: DenyCopy.notDeniedDetail(failure)))
    }

    private func finish(results settled: [String: Result]) {
        phase = .finished
        results = settled
        let failures = settled.values.compactMap { result -> Failure? in
            if case .failed(let failure) = result { return failure }
            return nil
        }
        if let failure = failures.first {
            statusLine = DenyCopy.notDenied(failure, host: host)
            poster.post(DenyNotice(title: statusLine ?? "", body: DenyCopy.notDeniedDetail(failure)))
        } else if settled.values.contains(.denied) {
            let line = DenyCopy.denied(device: deviceName)
            statusLine = line
            poster.replaceDelivered(item: payload.item, with: DenyNotice(title: line, body: host))
        } else {
            // Someone else answered first: who, and nothing changes.
            let by = settled.values.compactMap { result -> String? in
                if case .answeredElsewhere(let by) = result, !by.isEmpty { return by }
                return nil
            }.first
            statusLine = ActCopy.answeredOn(by ?? host)
        }
    }
}
