// NostromoKit — WebSocketChannel.swift
//
// One `URLSessionWebSocketTask` and what both the main client and the pairing client need from it:
// text frames in and out, a ping, and a way to turn whatever went wrong into a `ConnectionFailure`.
// It sets no `Origin` header (the daemon refuses an upgrade that has one) and puts the token only in
// the `Authorization` header, never in the URL.
//
// The scheme and the trust are decided together, here and only here (`Endpoint`): a pin means
// `wss://` and a session whose `PinnedSessionDelegate` accepts that key and nothing else; no pin means
// today's `ws://` (a pinless device credential that has not been secured yet). A pinned channel can
// never be built on `ws://`.

import Foundation

/// The surface the clients use, so a test can script a socket. `WebSocketChannel` is the real one.
protocol DeviceChannel: AnyObject, Sendable {
    func resume()
    func send(_ data: Data) async throws
    func receive() async throws -> Data
    func sendPing() async throws
    func cancel()
    func failure(for error: Error) -> ConnectionFailure
}

/// Opens a channel to `host:port`, `wss://` pinned to `pin` or `ws://` with none, carrying `bearer`.
typealias DeviceChannelFactory = (_ host: String, _ port: UInt16, _ bearer: String?, _ pin: ServerPin?) throws -> DeviceChannel

final class WebSocketChannel: DeviceChannel, @unchecked Sendable {
    private let session: URLSession
    private let task: URLSessionWebSocketTask
    /// Set for a pinned channel: what the server's key turned out to be.
    private let pinning: PinnedSessionDelegate?

    /// The address cannot be turned into a URL. Never replaced by a fallback address: a socket (and
    /// the token on it) goes only where the operator's address says.
    struct BadAddress: Error, Equatable {}

    /// Where a channel goes, and how: the one value that decides the scheme and the pin together.
    struct Endpoint: Equatable {
        let url: URL
        /// Non-nil exactly when `url` is `wss://`.
        let pin: ServerPin?

        /// `wss://` pinned to `pin`, or `ws://` when there is none. nil for an unusable host.
        init?(host: String, port: UInt16, pin: ServerPin?) {
            guard let url = WebSocketChannel.url(host: host, port: port, secure: pin != nil) else { return nil }
            self.url = url
            self.pin = pin
        }
    }

    /// The `ws://host:port/` (or `wss://`) URL for `host`, or `nil` when `host` is not usable.
    static func url(host: String, port: UInt16, secure: Bool = false) -> URL? {
        url(scheme: secure ? "wss" : "ws", host: host, port: port, path: "/")
    }

    /// `scheme://host:port/path`, or `nil` when `host` is not usable. An IPv6 literal keeps its
    /// brackets (`[::1]`); a bare one (`::1`) gets them. Shared with `ServerKeyProbe`'s `https://` URL.
    static func url(scheme: String, host: String, port: UInt16, path: String) -> URL? {
        let bare = host.trimmingCharacters(in: .whitespaces)
        guard !bare.isEmpty else { return nil }
        var components = URLComponents()
        components.scheme = scheme
        components.host = bare.contains(":") && !bare.hasPrefix("[") ? "[\(bare)]" : bare
        components.port = Int(port)
        components.path = path
        guard let url = components.url, url.scheme == scheme, url.host != nil else { return nil }
        return url
    }

    /// The real factory.
    static let make: DeviceChannelFactory = { host, port, bearer, pin in
        try WebSocketChannel(host: host, port: port, bearer: bearer, pin: pin)
    }

    /// `bearer == nil` opens a pairing-only socket. `pin` set: `wss://`, accepting only that key.
    /// Throws `BadAddress` for a host that has no URL.
    init(host: String, port: UInt16, bearer: String?, pin: ServerPin?, maximumMessageSize: Int? = nil) throws {
        guard let endpoint = Endpoint(host: host, port: port, pin: pin) else { throw BadAddress() }
        var request = URLRequest(url: endpoint.url)
        // Longer than the 20 s ping so an idle but healthy socket is never cut by the request timeout;
        // the clients run their own, shorter, handshake deadline.
        request.timeoutInterval = 30
        if let bearer { request.setValue("Bearer \(bearer)", forHTTPHeaderField: "Authorization") }

        let configuration = URLSessionConfiguration.ephemeral
        configuration.waitsForConnectivity = false
        configuration.httpShouldSetCookies = false
        if let pin = endpoint.pin {
            // TLS 1.3 only, as the primary serves.
            configuration.tlsMinimumSupportedProtocolVersion = .TLSv13
            let delegate = PinnedSessionDelegate(host: host, expected: pin)
            pinning = delegate
            session = URLSession(configuration: configuration, delegate: delegate, delegateQueue: nil)
        } else {
            pinning = nil
            session = URLSession(configuration: configuration)
        }
        task = session.webSocketTask(with: request)
        if let maximumMessageSize { task.maximumMessageSize = maximumMessageSize }
    }

    /// The URL this channel opens (tests: a pinned channel is `wss://`).
    var url: URL? { task.originalRequest?.url }
    /// The upgrade request this channel sends (tests: its headers).
    var request: URLRequest? { task.originalRequest }
    /// Whether the session pins a key.
    var isPinned: Bool { pinning != nil }

    func resume() { task.resume() }

    func send(_ data: Data) async throws {
        try await task.send(.string(String(decoding: data, as: UTF8.self)))
    }

    /// The next text (or binary) frame's bytes.
    func receive() async throws -> Data {
        switch try await task.receive() {
        case .string(let text): return Data(text.utf8)
        case .data(let data):   return data
        @unknown default:       return Data()
        }
    }

    func sendPing() async throws {
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
            task.sendPing { error in
                if let error { continuation.resume(throwing: error) } else { continuation.resume() }
            }
        }
    }

    func cancel() {
        task.cancel(with: .goingAway, reason: nil)
        session.invalidateAndCancel()
    }

    /// Explains why `error` (thrown by `send`, `receive` or `sendPing`) ended the socket.
    func failure(for error: Error) -> ConnectionFailure {
        let response = task.response as? HTTPURLResponse
        return Self.failure(for: error,
                            closeCode: task.closeCode.rawValue,
                            httpStatus: response?.statusCode,
                            refused: response?.value(forHTTPHeaderField: ConnectionFailure.refusedHeader),
                            pinOutcome: pinning?.lastOutcome)
    }

    /// Pure core of `failure(for:)`, so the table test can drive it without a socket.
    ///
    /// Order: what the pin check saw first (a refused key is never "can't reach"), then the server's
    /// own answers (close 4001, close 4002, HTTP 426 / `X-Nostromo-Refused: tls_required`, another
    /// HTTP status), then the transport. A TLS handshake that ended before a key was seen (a primary
    /// with no TLS identity closes silently) has no pin outcome and stays a transport failure.
    static func failure(for error: Error, closeCode: Int, httpStatus: Int?, refused: String? = nil,
                        pinOutcome: PinnedSessionDelegate.Outcome? = nil) -> ConnectionFailure {
        if error is BadAddress { return .badAddress }
        switch pinOutcome {
        case .mismatch(let seen): return .serverKeyChanged(seen: seen)
        case .notP256:            return .serverKeyChanged(seen: "")
        case .matched, .probed, nil: break
        }
        if closeCode == ConnectionFailure.unauthorizedCloseCode { return .closed(code: closeCode) }
        if closeCode == ConnectionFailure.tokenReplacedCloseCode { return .tokenReplaced }
        if refused == ConnectionFailure.tlsRequiredReason { return .tlsRequired }
        if httpStatus == 426 { return .tlsRequired }
        if let status = httpStatus, status != 101 { return .httpStatus(status) }
        if let urlError = error as? URLError { return .transport(urlError.code) }
        if closeCode != 0 { return .closed(code: closeCode) }
        return .other
    }
}

/// Thrown by `withDeadline` when the time is up.
struct TimeoutError: Error {}

/// Runs `body`, giving up with `TimeoutError` after `seconds`. Unlike a task group this returns as
/// soon as the deadline passes: a socket read does not end on task cancellation, so the caller closes
/// the channel to end the abandoned `body`.
func withDeadline<T: Sendable>(_ seconds: TimeInterval,
                               sleep: @escaping @Sendable (TimeInterval) async throws -> Void = { seconds in
                                   try await Task.sleep(nanoseconds: UInt64(seconds * 1_000_000_000))
                               },
                               _ body: @escaping @Sendable () async throws -> T) async throws -> T {
    try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<T, Error>) in
        let once = ResumeOnce(continuation)
        let work = Task {
            do { once.resume(.success(try await body())) } catch { once.resume(.failure(error)) }
        }
        Task {
            try? await sleep(seconds)
            if once.resume(.failure(TimeoutError())) { work.cancel() }
        }
    }
}

/// Resumes a continuation at most once; the first caller wins.
private final class ResumeOnce<T: Sendable>: @unchecked Sendable {
    private let lock = NSLock()
    private var continuation: CheckedContinuation<T, Error>?

    init(_ continuation: CheckedContinuation<T, Error>) { self.continuation = continuation }

    /// Returns whether this call was the one that resumed.
    @discardableResult
    func resume(_ result: Result<T, Error>) -> Bool {
        lock.lock()
        let pending = continuation
        continuation = nil
        lock.unlock()
        guard let pending else { return false }
        pending.resume(with: result)
        return true
    }
}
