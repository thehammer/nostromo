// NostromoKit — WatchRelay.swift
//
// What crosses WatchConnectivity between the Apple Watch app and the iPhone app. The watch makes no
// network request of its own (`docs/device-watch.md`; no direct watch HTTPS until a hardware spike says
// it works): it hands the phone an HTTP request as an envelope, the phone checks it against the
// allow-list below, sends it to the primary with ITS OWN pinned session, and hands back the exact status
// and body. The phone is a pipe: it adds nothing, changes nothing and never signs. It logs nothing and
// keeps nothing, with one exception: the latest snapshot body goes into the WatchConnectivity
// application context (`contextUpdate`), replaced by the next one and cleared when the watch is revoked.
//
// The allow-list: `POST /v1/watch/pair` (headers `Content-Type` and `Accept`; never `Authorization`: the
// pair request has no token, and the phone never lends its own) and `POST /v1/watch/snapshot` (those and
// the watch's own `Authorization`). Request body at most 64 KiB, answer at most 1 MiB, and of the
// answer's headers only `Retry-After` and `Content-Type`. Anything else is refused before a byte reaches
// the primary.
//
// Two more messages ride the same link (`WatchLinkMessage`): the phone's `{code, expires_at_ms}` after
// "Add Apple Watch", and the watch's server-key probe for the typed-code fallback.

import Foundation

/// An HTTP request the watch asks the phone to make.
public struct WatchRelayRequest: Codable, Equatable, Sendable {
    public let method: String
    public let path: String
    public let headers: [String: String]
    public let body: Data

    public init(method: String, path: String, headers: [String: String], body: Data) {
        self.method = method
        self.path = path
        self.headers = headers
        self.body = body
    }
}

/// The primary's answer, as the phone passes it back.
public struct WatchRelayResponse: Codable, Equatable, Sendable {
    public let status: Int
    public let headers: [String: String]
    public let body: Data

    public init(status: Int, headers: [String: String] = [:], body: Data) {
        self.status = status
        self.headers = headers
        self.body = body
    }
}

/// Why an envelope is not on the allow-list.
public enum WatchRelayRefusal: Error, Equatable, Sendable {
    case method
    case path
    /// A header the path does not allow (`Authorization` included), named as sent.
    case header(String)
    case bodyTooLarge
    case responseTooLarge
    /// The WatchConnectivity dictionary is not an envelope.
    case malformed
}

/// Why the watch got no HTTP answer.
public enum WatchRelayFailure: String, Codable, Error, Equatable, Sendable {
    /// The phone refused the envelope, or the answer was too large to pass on.
    case refused
    /// The phone has no pinned pairing to send it with.
    case notPaired
    /// The primary showed another key than the phone's pin.
    case keyChanged
    /// The phone could not reach the primary.
    case unreachable
    /// The watch got no reply from the phone.
    case phoneUnreachable
}

public enum WatchRelay {
    public static let pairPath = "/v1/watch/pair"
    public static let snapshotPath = "/v1/watch/snapshot"
    public static let maxRequestBody = 64 * 1024
    public static let maxResponseBody = 1024 * 1024

    public static let requestKey = "relay"
    public static let responseKey = "relay_response"
    public static let failureKey = "relay_failure"
    public static let snapshotContextKey = "watch_snapshot"

    /// Path -> the headers it may carry (lower case).
    private static let allowList: [String: Set<String>] = [
        pairPath: ["content-type", "accept"],
        snapshotPath: ["content-type", "accept", "authorization"],
    ]

    // MARK: - The allow-list

    public static func validate(_ request: WatchRelayRequest) throws {
        guard request.method == "POST" else { throw WatchRelayRefusal.method }
        guard let headers = allowList[request.path] else { throw WatchRelayRefusal.path }
        var seen = Set<String>()
        for name in request.headers.keys.sorted() {
            // The same header twice in two casings would leave which one is sent to chance.
            guard headers.contains(name.lowercased()), seen.insert(name.lowercased()).inserted else {
                throw WatchRelayRefusal.header(name)
            }
        }
        guard request.body.count <= maxRequestBody else { throw WatchRelayRefusal.bodyTooLarge }
    }

    public static func validate(_ response: WatchRelayResponse) throws {
        guard response.body.count <= maxResponseBody else { throw WatchRelayRefusal.responseTooLarge }
    }

    // MARK: - WatchConnectivity dictionaries

    public static func message(for request: WatchRelayRequest) throws -> [String: Any] {
        try validate(request)
        return [requestKey: try JSONEncoder().encode(request)]
    }

    public static func request(from message: [String: Any]) throws -> WatchRelayRequest {
        guard let data = message[requestKey] as? Data,
              let request = try? JSONDecoder().decode(WatchRelayRequest.self, from: data) else {
            throw WatchRelayRefusal.malformed
        }
        try validate(request)
        return request
    }

    public static func reply(_ response: WatchRelayResponse) throws -> [String: Any] {
        try validate(response)
        return [responseKey: try JSONEncoder().encode(response)]
    }

    public static func reply(failure: WatchRelayFailure) -> [String: Any] {
        [failureKey: failure.rawValue]
    }

    public static func outcome(fromReply reply: [String: Any]) -> Result<WatchRelayResponse, WatchRelayFailure> {
        if let data = reply[responseKey] as? Data,
           let response = try? JSONDecoder().decode(WatchRelayResponse.self, from: data),
           (try? validate(response)) != nil {
            return .success(response)
        }
        if let word = reply[failureKey] as? String, let failure = WatchRelayFailure(rawValue: word) {
            return .failure(failure)
        }
        return .failure(.refused)
    }

    // MARK: - The phone's forward

    /// The phone's one forward: the envelope is checked, then sent to `server` pinned to `pin` (never
    /// unpinned, never with the phone's own token) with the watch's headers and body as they came, and
    /// the exact status and body are handed back. Nothing is logged or kept.
    public static func forward(message: [String: Any], server: TvServer, pin: ServerPin?,
                               transport: any TvTransport) async -> [String: Any] {
        guard let request = try? request(from: message) else { return reply(failure: .refused) }
        guard let pin else { return reply(failure: .notPaired) }
        let answer: TvResponse
        do {
            answer = try await transport.send(TvRequest(server: server, path: request.path, body: request.body,
                                                        bearer: nil, pin: .pinned(pin),
                                                        headers: request.headers))
        } catch TvTransportError.keyChanged {
            return reply(failure: .keyChanged)
        } catch {
            return reply(failure: .unreachable)
        }
        var headers: [String: String] = [:]
        headers["Retry-After"] = answer.retryAfter.map { String($0) }
        headers["Content-Type"] = answer.contentType
        let response = WatchRelayResponse(status: answer.status, headers: headers, body: answer.body)
        return (try? reply(response)) ?? reply(failure: .refused)
    }

    /// How long the phone waits for the primary. A snapshot gets less than the watch's 5 s reply timeout,
    /// so an unreachable primary is reported as that, not as an unreachable iPhone.
    public static func forwardTimeout(message: [String: Any]) -> TimeInterval {
        isSnapshot(message) ? 4 : 10
    }

    public static func isSnapshot(_ message: [String: Any]) -> Bool {
        (try? request(from: message))?.path == snapshotPath
    }

    // MARK: - The phone's application context

    /// What one forward does to the application context: nil leaves it, an empty dictionary clears it (the
    /// watch is gone), else it is replaced by the snapshot body just fetched.
    public static func contextUpdate(message: [String: Any], reply: [String: Any]) -> [String: Any]? {
        guard isSnapshot(message), case .success(let response) = outcome(fromReply: reply) else { return nil }
        if response.status == 200 { return [snapshotContextKey: response.body] }
        return saysWatchIsGone(response) ? [:] : nil
    }

    /// The primary's `401 {"error": "revoked" | "unknown"}`. Any other 401 removes nothing.
    static func saysWatchIsGone(_ response: WatchRelayResponse) -> Bool {
        struct ErrorBody: Decodable { let error: String }
        guard response.status == 401,
              let word = (try? JSONDecoder().decode(ErrorBody.self, from: response.body))?.error else { return false }
        return word == "revoked" || word == "unknown"
    }
}

/// The two other WatchConnectivity messages: the phone's pairing code for its watch, and the watch's
/// request for the primary's key (the typed-code fallback shows it before the code is sent).
public enum WatchLinkMessage {
    public static let pairKey = "pair"
    public static let probeKey = "server_key_probe"
    public static let fingerprintKey = "fingerprint"

    private static let codeKey = "code"
    private static let expiresKey = "expires_at_ms"

    /// `{"pair": {"code", "expires_at_ms"}}`: all the watch is told. No address, pin or credential.
    public static func pair(code: String, expiresAtMs: UInt64) -> [String: Any] {
        [pairKey: [codeKey: code, expiresKey: NSNumber(value: expiresAtMs)] as [String: Any]]
    }

    public static func pairPayload(from message: [String: Any]) -> (code: String, expiresAtMs: UInt64)? {
        guard let inner = message[pairKey] as? [String: Any],
              let code = inner[codeKey] as? String, !code.isEmpty,
              let expires = inner[expiresKey] as? NSNumber else { return nil }
        return (code, expires.uint64Value)
    }

    public static func probeRequest() -> [String: Any] { [probeKey: true] }

    public static func isProbeRequest(_ message: [String: Any]) -> Bool { message[probeKey] as? Bool == true }

    public static func probeReply(fingerprint: String?) -> [String: Any] {
        fingerprint.map { [fingerprintKey: $0] } ?? [:]
    }

    public static func fingerprint(fromProbeReply reply: [String: Any]) -> String? {
        reply[fingerprintKey] as? String
    }
}
