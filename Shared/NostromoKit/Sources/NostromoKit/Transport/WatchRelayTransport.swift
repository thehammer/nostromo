// NostromoKit — WatchRelayTransport.swift
//
// The Apple Watch's `DaemonTransport`: it reads `POST /v1/watch/snapshot` through the iPhone
// (`WatchRelaying`) and publishes the snapshot's frames. There is no live link: one request per refresh.
// A failure publishes nothing and keeps the last frames, so an unknown count is never shown as zero, and
// an unreachable iPhone is a different state from an unreachable primary. It can change nothing on the
// Mac (the Act jobs add a POST).

import Foundation
import Combine

@MainActor
public final class WatchRelayTransport: ObservableObject, DaemonTransport {

    public enum Status: Equatable, Sendable {
        case idle
        case loading
        case fresh
        case phoneUnreachable
        case cantReachNostromo
        case secureConnectionNeeded
        /// The primary answered, but with more than the phone can pass on.
        case snapshotTooLarge
        /// The primary no longer knows this watch. Final: nothing is asked again.
        case removed
    }

    @Published public private(set) var status: Status = .idle
    /// The `as_of_ms` of the snapshot shown (the primary's clock); nil until one.
    @Published public private(set) var lastSuccess: Date?
    /// The frames of that snapshot.
    public private(set) var frames: [HostedServerMsg] = []

    /// An "as of" older than this is worth saying.
    private static let staleAfter: TimeInterval = 60
    private static let queueInterval: TimeInterval = 60
    private static let defaultRetryAfter = 60

    private let relay: any WatchRelaying
    private let token: String
    private let now: () -> Date
    private let replyTimeout: Duration
    private let framesSubject = PassthroughSubject<HostedServerMsg, Never>()

    private var stopped = false
    private var inFlight = false
    private var lastQueued: Date?
    private var notBefore: Date?
    /// Bumped by `stop()`, so the answer to a request made before it is dropped.
    private var generation = 0

    public init(relay: any WatchRelaying, token: String,
                now: @escaping () -> Date = { Date() }, replyTimeout: Duration = .seconds(5)) {
        self.relay = relay
        self.token = token
        self.now = now
        self.replyTimeout = replyTimeout
    }

    public static func snapshotRequest(token: String) -> WatchRelayRequest {
        WatchRelayRequest(method: "POST", path: WatchRelay.snapshotPath,
                          headers: ["Authorization": "Bearer \(token)",
                                    "Content-Type": "application/json",
                                    "Accept": "application/json"],
                          body: Data("{}".utf8))
    }

    // MARK: - What the screen says

    /// The one thing wrong, if anything: the iPhone first, so the two causes are never both said.
    public static func problemLine(phoneReachable: Bool, status: Status) -> String? {
        if !phoneReachable || status == .phoneUnreachable { return WatchPairingCopy.phoneNotReachable }
        switch status {
        case .cantReachNostromo: return WatchPairingCopy.cantReachNostromo
        case .secureConnectionNeeded: return WatchPairingCopy.secureConnectionNeeded
        case .snapshotTooLarge: return WatchPairingCopy.snapshotTooLarge
        default: return nil
        }
    }

    /// The time to show as "as of", or nil while the snapshot is current.
    public static func asOf(lastSuccess: Date?, now: Date) -> Date? {
        guard let lastSuccess, now.timeIntervalSince(lastSuccess) > staleAfter else { return nil }
        return lastSuccess
    }

    // MARK: - DaemonTransport

    public var connected: Bool { status == .fresh }
    public var canMutate: Bool { false }

    public var connectedPublisher: AnyPublisher<Bool, Never> {
        $status.map { $0 == .fresh }.removeDuplicates().eraseToAnyPublisher()
    }

    public var framePublisher: AnyPublisher<HostedServerMsg, Never> { framesSubject.eraseToAnyPublisher() }

    public var connectionStatePublisher: AnyPublisher<ConnectionState, Never> {
        $status.map { status -> ConnectionState in
            switch status {
            case .idle, .loading: return .connecting
            case .fresh: return .connected
            // `ConnectionState` has no word for too large; the watch's screen reads `status`.
            case .phoneUnreachable, .cantReachNostromo, .snapshotTooLarge: return .unreachable
            case .secureConnectionNeeded: return .secureConnectionNeeded
            case .removed: return .notPaired(reason: "revoked")
            }
        }
        .removeDuplicates()
        .eraseToAnyPublisher()
    }

    public func start() {
        stopped = false
        refreshNow()
    }

    public func stop() {
        stopped = true
        generation += 1
        inFlight = false
        if status == .loading { status = .idle }
        relay.cancelQueued()
    }

    public func refreshNow() { Task { await refresh() } }
    public func retryNow() { refreshNow() }

    /// Nothing the watch says reaches the Mac yet.
    public func send(_ msg: some Encodable) {}

    // MARK: - One request

    /// `refresh()`, returning only when no request is left in flight, including one started elsewhere: a
    /// background task must not end before its answer.
    public func refreshToCompletion() async {
        await refresh()
        await settled()
    }

    /// Returns when no request is left in flight; starts none.
    public func settled() async {
        while inFlight, !Task.isCancelled {
            try? await Task.sleep(for: .milliseconds(50))
        }
    }

    public func refresh() async {
        guard !stopped, status != .removed, !inFlight else { return }
        if let notBefore, now() < notBefore { return }
        guard relay.isReachable else {
            phoneUnreachable()
            return
        }
        inFlight = true
        let before = status
        // A shown snapshot stays "connected" while the next one is on its way.
        if status != .fresh { status = .loading }
        let asked = generation
        let outcome = await reply(to: Self.snapshotRequest(token: token))
        guard asked == generation else { return }
        inFlight = false
        switch outcome {
        case .success(let response): handle(response, statusBefore: before)
        case .failure(.phoneUnreachable): phoneUnreachable()
        case .failure(.tooLarge): status = .snapshotTooLarge
        case .failure: status = .cantReachNostromo
        }
    }

    /// The phone's answer, or `.phoneUnreachable` after `replyTimeout`; a later reply is ignored.
    private func reply(to request: WatchRelayRequest) async -> Result<WatchRelayResponse, WatchRelayFailure> {
        await withCheckedContinuation { continuation in
            var waiting: CheckedContinuation<Result<WatchRelayResponse, WatchRelayFailure>, Never>? = continuation
            let finish: @MainActor (Result<WatchRelayResponse, WatchRelayFailure>) -> Void = { result in
                waiting?.resume(returning: result)
                waiting = nil
            }
            let timeout = Task { @MainActor [replyTimeout] in
                do { try await Task.sleep(for: replyTimeout) } catch { return }
                finish(.failure(.phoneUnreachable))
            }
            Task { @MainActor [relay] in
                let result = await relay.send(request)
                timeout.cancel()
                finish(result)
            }
        }
    }

    private func handle(_ response: WatchRelayResponse, statusBefore: Status) {
        switch response.status {
        case 200:
            guard let snapshot = Snapshot(body: response.body) else {
                status = .cantReachNostromo
                return
            }
            apply(snapshot)
            status = .fresh
        case 401 where WatchRelay.saysWatchIsGone(response):
            frames = []
            lastSuccess = nil
            relay.cancelQueued()
            status = .removed
        case 426:
            status = .secureConnectionNeeded
        case 429:
            let wait = response.headers["Retry-After"].flatMap { Int($0) } ?? Self.defaultRetryAfter
            notBefore = now().addingTimeInterval(TimeInterval(wait))
            // The phone just answered, so it is no longer unreachable.
            status = statusBefore == .phoneUnreachable ? .idle : statusBefore
        default:
            status = .cantReachNostromo
        }
    }

    /// Keeps the last frames, and asks the phone to fetch a snapshot when it next wakes: at most one a
    /// minute, and never more than one copy of the token waiting.
    private func phoneUnreachable() {
        status = .phoneUnreachable
        if let lastQueued, now().timeIntervalSince(lastQueued) < Self.queueInterval { return }
        lastQueued = now()
        relay.cancelQueued()
        relay.queue(Self.snapshotRequest(token: token))
    }

    // MARK: - Snapshots

    /// The phone's latest snapshot, pushed unasked: taken only when newer than what is shown.
    public func receivedApplicationContext(_ context: [String: Any]) {
        guard !stopped, status != .removed else { return }
        if context[WatchRelay.failureKey] as? String == WatchRelayFailure.tooLarge.rawValue {
            status = .snapshotTooLarge
            return
        }
        guard let body = context[WatchRelay.snapshotContextKey] as? Data,
              let snapshot = Snapshot(body: body) else { return }
        if let lastSuccess, snapshot.asOf <= lastSuccess { return }
        apply(snapshot)
    }

    private func apply(_ snapshot: Snapshot) {
        frames = snapshot.frames
        lastSuccess = snapshot.asOf
        for frame in snapshot.frames { framesSubject.send(frame) }
    }

    private struct Snapshot {
        let asOf: Date
        let frames: [HostedServerMsg]

        init?(body: Data) {
            guard let object = try? JSONSerialization.jsonObject(with: body) as? [String: Any],
                  let asOfMs = object["as_of_ms"] as? NSNumber,
                  let wire = object["frames"] as? [[String: Any]] else { return nil }
            asOf = Date(timeIntervalSince1970: asOfMs.doubleValue / 1000)
            frames = wire.compactMap { frame in
                guard let data = try? JSONSerialization.data(withJSONObject: frame) else { return nil }
                return ServerMsg.decodeHosted(from: data)
            }
        }
    }
}
