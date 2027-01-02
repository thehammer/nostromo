// NostromoKit — VoiceSummaryClient.swift
//
// One pinned HTTPS `POST /v1/voice/summary` per spoken answer, the same path for all three questions: no socket, no store, and nothing
// saved or changed. It reads the credential it is given (the current token, never a rotation's
// previous one) and only ever sends it over TLS pinned to the primary's key.

import Foundation

public struct VoiceSummaryClient: Sendable {
    static let path = "/v1/voice/summary"

    private let transport: TvTransport
    private let deadline: Duration

    /// `deadline` is the longest `ask` waits; Siri's caller has to hear something within 5 seconds.
    public init(transport: TvTransport = TvURLSessionTransport(timeout: 4), deadline: Duration = .seconds(4)) {
        self.transport = transport
        self.deadline = deadline
    }

    /// "What needs me?"
    public func ask(credential: DeviceCredential?, host: String?, port: UInt16) async -> VoiceAnswer {
        await post(#"{"v":1}"#, credential: credential, host: host, port: port) {
            VoiceAnswer(status: $0, body: $1)
        }
    }

    /// "How are my jobs?" The primary does not know the phone's time zone, so "today" is sent: `now`'s
    /// midnight in `calendar`.
    public func askJobs(credential: DeviceCredential?, host: String?, port: UInt16,
                        now: Date, calendar: Calendar) async -> VoiceJobsAnswer {
        let dayStart = Int64(calendar.startOfDay(for: now).timeIntervalSince1970 * 1000)
        return await post(#"{"v":1,"day_start_ms":\#(dayStart)}"#, credential: credential, host: host, port: port) {
            VoiceJobsAnswer(status: $0, body: $1)
        }
    }

    /// "Any reviews waiting on me?"
    public func askReviews(credential: DeviceCredential?, host: String?, port: UInt16,
                           reviewsOff: Bool?) async -> VoiceReviewsAnswer {
        await post(#"{"v":1}"#, credential: credential, host: host, port: port) {
            VoiceReviewsAnswer(status: $0, body: $1, reviewsOff: reviewsOff)
        }
    }

    private func post<Answer: VoiceReply>(
        _ body: String, credential: DeviceCredential?, host: String?, port: UInt16,
        read: @escaping @Sendable (_ status: Int, _ body: Data) -> Answer
    ) async -> Answer {
        guard let credential, let host, !host.isEmpty else { return .notPaired }
        guard let pin = credential.serverPin else { return .needsSecuring }
        let request = TvRequest(server: TvServer(host: host, port: port), path: Self.path,
                                body: Data(body.utf8), bearer: credential.token, pin: .pinned(pin))

        // First answer wins. Not a task group: that would wait for a request that outlives the deadline.
        let (answers, continuation) = AsyncStream.makeStream(of: Answer.self)
        let asking = Task {
            do {
                let response = try await transport.send(request)
                continuation.yield(read(response.status, response.body))
            } catch {
                continuation.yield(.unreachable)
            }
        }
        let timer = Task {
            try await Task.sleep(for: deadline)
            continuation.yield(.unreachable)
        }
        defer {
            asking.cancel()
            timer.cancel()
        }
        var iterator = answers.makeAsyncIterator()
        return await iterator.next() ?? .unreachable
    }
}
