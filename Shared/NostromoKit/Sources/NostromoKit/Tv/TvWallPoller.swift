// NostromoKit — TvWallPoller.swift
//
// How the Apple TV asks for the wall (docs/device-tv.md T5): `POST /v1/tv/wall {"after": rev}` about once a
// second while the wall is in front, through `TvHttpClient` (pinned, bearer). Nothing is kept: the poller
// holds the last `rev` in memory and hands each answer to its listener.
//
//   TvWallRequest   the body: only `after`, never `privacy` (the TV's levels come from the primary)
//   TvWallPoller    the loop: 1 s after a success; 1, 2, 5, 10 s (capped) after failures in a row; `Retry-After`
//                   on a 429; a `401` ends it and says so; `stop()` (the app went to the background) ends it
//   TvWallStore     the poller feeding a `TvWallModel`; a `401` clears the wall first, then tells the session

import Combine
import Foundation

public struct TvWallRequest: Encodable, Equatable, Sendable {
    public let after: String?
    public init(after: String?) { self.after = after }
}

@MainActor
public final class TvWallPoller {
    private let client: TvHttpClient
    private let server: TvServer
    private let bearer: String
    private let pin: ServerPin
    private let interval: Duration
    private let backoff: [Duration]
    private let sleep: @Sendable (Duration) async -> Void
    private let now: () -> Date
    private let onReply: (TvWallReply, Date) -> Void
    private let onUnpaired: (TvApiError) -> Void

    private var rev: String?
    private var failuresInARow = 0
    private var finished = false
    private var loop: Task<Void, Never>?

    public init(client: TvHttpClient, server: TvServer, bearer: String, pin: ServerPin,
                interval: Duration = .seconds(1),
                backoff: [Duration] = [.seconds(1), .seconds(2), .seconds(5), .seconds(10)],
                sleep: @escaping @Sendable (Duration) async -> Void = { _ = try? await Task.sleep(for: $0) },
                now: @escaping () -> Date = Date.init,
                onReply: @escaping (TvWallReply, Date) -> Void,
                onUnpaired: @escaping (TvApiError) -> Void) {
        self.client = client
        self.server = server
        self.bearer = bearer
        self.pin = pin
        self.interval = interval
        self.backoff = backoff
        self.sleep = sleep
        self.now = now
        self.onReply = onReply
        self.onUnpaired = onUnpaired
    }

    /// Polls until `stop()` or a `401`. A second call while the loop runs does nothing.
    public func start() {
        guard loop == nil, !finished else { return }
        loop = Task { [weak self] in
            while !Task.isCancelled {
                guard let self else { return }
                let delay = await self.pollOnce()
                if self.finished || Task.isCancelled { break }
                await self.sleep(delay)
            }
        }
    }

    /// The app left the front: nothing is sent after this. `start()` resumes from the rev already held.
    public func stop() {
        loop?.cancel()
        loop = nil
    }

    /// One request. Returns how long to wait before the next.
    func pollOnce() async -> Duration {
        guard !finished else { return .zero }
        do {
            let (reply, _) = try await client.post(
                "/v1/tv/wall", TvWallRequest(after: rev), to: server, bearer: bearer, pin: .pinned(pin),
                as: TvWallReply.self)
            // Stopped while the answer was in flight: it is not ours to apply.
            if Task.isCancelled { return interval }
            switch reply {
            case .wall(let answer): rev = answer.rev
            case .unchanged(let unchangedRev, _): rev = unchangedRev
            }
            failuresInARow = 0
            onReply(reply, now())
            return interval
        } catch let error as TvApiError {
            switch error {
            case .revoked, .unknown:
                finished = true
                onUnpaired(error)
                return .zero
            case .rateLimited(let seconds):
                return .seconds(max(seconds, 1))
            default:
                return nextBackoff()
            }
        } catch {
            return nextBackoff()
        }
    }

    private func nextBackoff() -> Duration {
        failuresInARow += 1
        guard !backoff.isEmpty else { return interval }
        return backoff[min(failuresInARow - 1, backoff.count - 1)]
    }
}

/// The poller feeding the wall's model. `model` is what the views read.
@MainActor
public final class TvWallStore: ObservableObject {
    @Published public private(set) var model: TvWallModel

    private var poller: TvWallPoller?

    public init(primaryName: String, client: TvHttpClient, server: TvServer, bearer: String, pin: ServerPin,
                session: TvPairedSession, interval: Duration = .seconds(1),
                backoff: [Duration] = [.seconds(1), .seconds(2), .seconds(5), .seconds(10)],
                sleep: @escaping @Sendable (Duration) async -> Void = { _ = try? await Task.sleep(for: $0) },
                now: @escaping () -> Date = Date.init) {
        model = TvWallModel(primaryName: primaryName)
        poller = TvWallPoller(
            client: client, server: server, bearer: bearer, pin: pin, interval: interval, backoff: backoff,
            sleep: sleep, now: now,
            onReply: { [weak self] reply, receivedAt in self?.model.apply(reply, receivedAt: receivedAt) },
            onUnpaired: { [weak self] error in
                // The wall goes first, so no tile outlives the pairing it came from.
                self?.model.clear()
                session.report(error)
            })
    }

    /// The wall came to the front.
    public func start() { poller?.start() }

    /// The wall went to the background.
    public func stop() { poller?.stop() }
}
