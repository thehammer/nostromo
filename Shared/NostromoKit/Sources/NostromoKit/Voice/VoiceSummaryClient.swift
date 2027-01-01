// NostromoKit — VoiceSummaryClient.swift
//
// One pinned HTTPS `POST /v1/voice/summary` for a spoken answer: no socket, no store, and nothing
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

    public func ask(credential: DeviceCredential?, host: String?, port: UInt16) async -> VoiceAnswer {
        guard let credential, let host, !host.isEmpty else { return .notPaired }
        guard let pin = credential.serverPin else { return .needsSecuring }
        let request = TvRequest(server: TvServer(host: host, port: port), path: Self.path,
                                body: Data(#"{"v":1}"#.utf8), bearer: credential.token, pin: .pinned(pin))

        // First answer wins. Not a task group: that would wait for a request that outlives the deadline.
        let (answers, continuation) = AsyncStream.makeStream(of: VoiceAnswer.self)
        let asking = Task { continuation.yield(await send(request)) }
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

    private func send(_ request: TvRequest) async -> VoiceAnswer {
        do {
            let response = try await transport.send(request)
            return VoiceAnswer(status: response.status, body: response.body)
        } catch {
            return .unreachable
        }
    }
}
