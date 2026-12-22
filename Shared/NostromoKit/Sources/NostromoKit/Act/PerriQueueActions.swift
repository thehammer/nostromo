#if !os(tvOS)
// Not compiled for tvOS: the Apple TV is read-only (no Secure Enclave key, no push, no state-changing sender).
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
// NostromoKit — PerriQueueActions.swift
//
// A change to the operator's Perri queue (defer, ignore, hold or unhide a PR) signed on this device:
//
//   tap + sheet → fresh Face ID (a new `LAContext`, never reused, never the Act session's)
//     → sign what the sheet holds → send to the primary → Applied | Refused (in words)
//
// One Face ID per action. Cancelling Face ID sends nothing. A signed action not yet answered is sent
// again, byte for byte, while its minute lasts (`ActClock.approveWindow`) and is given up on after.
// Nothing here logs: no repo, number, reason or person. The outcome is words, never a wire code.

import Foundation
import Combine

/// How one change ended, for the sheet or the swipe that asked.
public enum PerriQueueActOutcome: Equatable {
    /// The primary applied it.
    case applied
    /// Face ID was cancelled or failed: nothing was signed and nothing was sent.
    case cancelled
    /// It did not happen, or may not have; the words say which.
    case failed(String)
}

/// The words of a change's refusals. No code reaches the screen: a reason this build does not know
/// gets the general line.
public enum PerriQueueActWording {
    public static func message(for reason: ActRefusalReason?, primary: String, device: String) -> String {
        switch reason {
        case .notAccepted?, .notAct?, .revoked?:
            return "This \(device) isn't allowed to change the queue on \(primary)."
        case .badProof?:         return "That change couldn't be verified. Try again."
        case .expired?, .clockSkew?:
            return "That took too long to send. Try again."
        case .rateLimited?:      return "Too many changes at once. Wait a moment and try again."
        case .hostUnreachable?:  return "Couldn't reach \(primary). Try again."
        case .tooLong?:          return "That note is too long. Keep it to \(PerriQueueActionDraft.reasonLimit) characters."
        case .malformed?:        return "That wasn't accepted. Check the note and try again."
        case .perriOff?:         return "Perri is turned off on \(primary)."
        case .notFound?:         return "That pull request is no longer in the queue."
        case .noEffectOnChecks?: return "Its checks aren't ready, so this changes nothing."
        default:                 return "Something went wrong. Try again."
        }
    }

    public static let notConnected = "Not connected to Nostromo. Try again."
    public static let notAvailable = "Changing the queue isn't available from this device."
    public static let busy = "Another change is still being sent."
    public static let noAnswer = "Nostromo didn't answer. Check the list before trying again."
    public static let mayHaveReached = "It may not have gone through. Check the list before trying again."

    /// What Face ID says it is for: "Defer a pull request in Perri's queue".
    public static func faceIDReason(op: PerriQueueVerb) -> String {
        switch op {
        case .deferPR:          return "Defer a pull request in Perri's queue"
        case .ignore:           return "Ignore a pull request in Perri's queue"
        case .hold:             return "Hold a pull request in Perri's queue"
        case .unhide, .unknown: return "Show a pull request in Needs you"
        }
    }
}

@MainActor
public final class PerriQueueActions: ObservableObject {

    /// True from the tap until the answer: one change at a time.
    @Published public private(set) var inFlight = false

    private struct Waiting {
        let envelope: ActEnvelope
        let signedAt: ContinuousClock.Instant
        let continuation: CheckedContinuation<PerriQueueActOutcome, Never>
    }

    private let transport: any DaemonTransport
    private let actClient: DeviceActClient
    private let actStore: DeviceActStore
    private let session: ActSession
    private let clock: ActClock
    private var waiting: [String: Waiting] = [:]
    private var asked = Set<String>()
    private var cancellables = Set<AnyCancellable>()
    private var expiryTask: Task<Void, Never>?
    static let expiryCheckInterval: Duration = .seconds(5)

    public init(transport: any DaemonTransport, client: DeviceActClient, store: DeviceActStore,
                session: ActSession, clock: ActClock) {
        self.transport = transport
        self.actClient = client
        self.actStore = store
        self.session = session
        self.clock = clock
        transport.framePublisher
            .receive(on: RunLoop.main)
            .sink { [weak self] frame in MainActor.assumeIsolated { self?.handle(frame) } }
            .store(in: &cancellables)
        transport.connectedPublisher
            .removeDuplicates()
            .receive(on: RunLoop.main)
            .sink { [weak self] up in MainActor.assumeIsolated { self?.connectionChanged(up) } }
            .store(in: &cancellables)
    }

    // MARK: - Availability

    /// Whether a change may be asked for now: the primary advertises `act_perri_queue_v1`, this device holds
    /// Act on the primary, and the link is live. A row never offers a write when this is false.
    public var isAvailable: Bool {
        transport.connected
            && actStore.tier == .act && actStore.canAct
            && actClient.primaryServesAct && actClient.primaryServesPerriQueue
            && actClient.primaryHostName != nil
    }

    // MARK: - Acting

    /// Signs and sends one change, after one fresh Face ID. Returns when the primary answered, or when the
    /// minute ran out.
    public func act(_ request: PerriQueueActRequest) async -> PerriQueueActOutcome {
        guard isAvailable, let host = actClient.primaryHostName else {
            return .failed(PerriQueueActWording.notAvailable)
        }
        guard !inFlight else { return .failed(PerriQueueActWording.busy) }
        inFlight = true
        defer { inFlight = false }
        let reason = PerriQueueActWording.faceIDReason(op: request.op)
        guard let context = await session.authenticateForAllow(reason: reason) else { return .cancelled }
        defer { context.invalidate() }
        guard await session.waitUntilActive() else { return .cancelled }
        // Face ID takes seconds: the link or the grant may have gone meanwhile.
        guard isAvailable, let signer = session.signer(with: context) else {
            return .failed(PerriQueueActWording.notAvailable)
        }
        let envelope: ActEnvelope
        do {
            envelope = try actClient.signPerriQueue(
                host: host, op: request.op, repo: request.repo, number: request.number, reason: request.reason,
                deferredTo: request.deferredTo, until: request.until, flags: request.flags, signer: signer)
        } catch {
            return .failed(PerriQueueActWording.notAvailable)
        }
        let signedAt = clock.now()
        if actClient.transmit(envelope) != nil { return .failed(PerriQueueActWording.notConnected) }
        return await withCheckedContinuation { (continuation: CheckedContinuation<PerriQueueActOutcome, Never>) in
            waiting[envelope.actionId] = Waiting(envelope: envelope, signedAt: signedAt, continuation: continuation)
            scheduleExpiryCheck()
        }
    }

    // MARK: - Results

    func handle(_ frame: HostedServerMsg) {
        guard case .deviceActResult(let result) = frame.msg else { return }
        clock.sync(serverTimeMs: result.serverTimeMs)
        guard let entry = waiting[result.actionId] else { return }
        switch result.state {
        case .answered:
            finish(result.actionId, .applied)
        case .refused:
            finish(result.actionId, .failed(PerriQueueActWording.message(
                for: result.reason, primary: result.host, device: actStore.deviceName)))
        case .lost:
            finish(result.actionId, .failed(PerriQueueActWording.mayHaveReached))
        case .neverReceived:
            // Status only: the host never got it. Inside the minute it goes again; past it, it is given up on.
            if clock.isWithinApproveWindow(since: entry.signedAt) {
                _ = actClient.transmit(entry.envelope)
            } else {
                finish(result.actionId, .failed(PerriQueueActWording.noAnswer))
            }
        default:
            break
        }
    }

    /// The link went up: a change still inside its minute goes again, byte for byte; one past it is given up on.
    func connectionChanged(_ up: Bool) {
        guard up else { return }
        for (id, entry) in waiting {
            if clock.isWithinApproveWindow(since: entry.signedAt) {
                _ = actClient.transmit(entry.envelope)
            } else {
                finish(id, .failed(PerriQueueActWording.noAnswer))
            }
        }
    }

    /// At a minute from the signature a change with no answer is asked about once, then given up on.
    /// Runs every few seconds by itself while a change waits; public so it can be driven by hand.
    public func checkExpiry() {
        for (id, entry) in waiting where !clock.isWithinApproveWindow(since: entry.signedAt) {
            if transport.connected, !asked.contains(id) {
                asked.insert(id)
                actClient.requestStatus(host: entry.envelope.host, actionIds: [id])
            } else {
                finish(id, .failed(PerriQueueActWording.noAnswer))
            }
        }
    }

    private func finish(_ actionId: String, _ outcome: PerriQueueActOutcome) {
        guard let entry = waiting.removeValue(forKey: actionId) else { return }
        asked.remove(actionId)
        entry.continuation.resume(returning: outcome)
    }

    private func scheduleExpiryCheck() {
        guard expiryTask == nil else { return }
        expiryTask = Task { @MainActor [weak self] in
            while let self, !Task.isCancelled, !self.waiting.isEmpty {
                try? await Task.sleep(for: Self.expiryCheckInterval)
                self.checkExpiry()
            }
            self?.expiryTask = nil
        }
    }

    // MARK: - End

    /// Forgets every change in flight (revoke, un-pair): each waiting caller is told it did not happen.
    func wipe() {
        for id in Array(waiting.keys) { finish(id, .failed(PerriQueueActWording.notAvailable)) }
    }
}
#endif
