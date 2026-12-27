// NostromoKit — TvHttpClient.swift
//
// The Apple TV's only way to talk to the primary (T1, `docs/device-tv.md`): HTTPS `POST` with a JSON body,
// one request per connection (`Connection: close`), pinned to the primary's key, `Authorization: Bearer`
// only once paired, and NEVER an `Origin` header (`403 origin`). The TV sends nothing as a `ClientMsg`.
//
//   TvTransport            one request in, one response out; throws `TvTransportError` for the connection
//   TvURLSessionTransport  the real one (URLSession, first-use capture or `PinnedSessionDelegate`)
//   TvHttpClient           JSON in and out over a transport; maps T1's errors to `TvApiError`

import Foundation

/// The primary's device listener, as the TV reaches it.
public struct TvServer: Equatable, Sendable {
    public let host: String
    public let port: UInt16
    public init(host: String, port: UInt16) { self.host = host; self.port = port }
}

/// Which key a request accepts.
public enum TvPinMode: Equatable, Sendable {
    /// First contact: take an EC P-256 key and report its pin (`pair/start`).
    case captureFirstUse
    /// Every later request: only this key.
    case pinned(ServerPin)
}

public struct TvRequest: Equatable, Sendable {
    public let server: TvServer
    public let path: String
    public let body: Data
    /// nil on the two pairing routes.
    public let bearer: String?
    public let pin: TvPinMode
    /// Extra headers, set as given (the watch's relayed request; empty for the TV's own).
    public let headers: [String: String]
    public init(server: TvServer, path: String, body: Data, bearer: String?, pin: TvPinMode,
                headers: [String: String] = [:]) {
        self.server = server; self.path = path; self.body = body; self.bearer = bearer; self.pin = pin
        self.headers = headers
    }
}

public struct TvResponse: Equatable, Sendable {
    public let status: Int
    public let body: Data
    /// `Retry-After`, in seconds.
    public let retryAfter: Int?
    /// `Content-Type`, as sent.
    public let contentType: String?
    /// The key taken on first contact (`.captureFirstUse` only).
    public let capturedPin: ServerPin?
    public init(status: Int, body: Data, retryAfter: Int? = nil, contentType: String? = nil,
                capturedPin: ServerPin? = nil) {
        self.status = status; self.body = body; self.retryAfter = retryAfter
        self.contentType = contentType; self.capturedPin = capturedPin
    }
}

/// The connection failed before an HTTP answer.
public enum TvTransportError: Error, Equatable, Sendable {
    /// A pinned request met another key.
    case keyChanged
    /// The server's key is not an EC P-256 key: not a Nostromo primary.
    case notP256
    /// Nothing answered, or the TLS handshake failed.
    case unreachable
}

public protocol TvTransport: Sendable {
    func send(_ request: TvRequest) async throws -> TvResponse
}

/// What the primary can answer (T1), plus the connection failures.
public enum TvApiError: Error, Equatable, Sendable {
    case malformed, invalid
    case unknown, revoked
    case origin, notATv
    case notFound, methodNotAllowed
    case expired
    case tlsRequired
    case rateLimited(retryAfter: Int)
    case keyChanged, notP256, unreachable
    /// Any other status, or an answer that is not what the route returns.
    case unexpected(status: Int)

    /// The `error` field T1 names; `status` decides when it is absent.
    static func from(status: Int, body: Data, retryAfter: Int?) -> TvApiError {
        let code = (try? JSONDecoder().decode(ErrorBody.self, from: body))?.error
        switch (status, code) {
        case (400, "invalid"): return .invalid
        case (400, _): return .malformed
        case (401, "revoked"): return .revoked
        case (401, _): return .unknown
        case (403, "not_a_tv"): return .notATv
        case (403, _): return .origin
        case (404, _): return .notFound
        case (405, _): return .methodNotAllowed
        case (410, _): return .expired
        case (426, _): return .tlsRequired
        case (429, _): return .rateLimited(retryAfter: max(retryAfter ?? 1, 1))
        default: return .unexpected(status: status)
        }
    }

    private struct ErrorBody: Decodable { let error: String? }
}

public struct TvHttpClient: Sendable {
    private let transport: TvTransport

    public init(transport: TvTransport = TvURLSessionTransport()) { self.transport = transport }

    /// POSTs `body` as JSON and decodes a 200 answer. A pin is returned only for `.captureFirstUse`.
    public func post<Body: Encodable, Answer: Decodable>(
        _ path: String, _ body: Body, to server: TvServer, bearer: String? = nil, pin: TvPinMode, as: Answer.Type
    ) async throws -> (answer: Answer, capturedPin: ServerPin?) {
        let data = try JSONEncoder().encode(body)
        let response: TvResponse
        do {
            response = try await transport.send(TvRequest(server: server, path: path, body: data, bearer: bearer, pin: pin))
        } catch let error as TvTransportError {
            switch error {
            case .keyChanged: throw TvApiError.keyChanged
            case .notP256: throw TvApiError.notP256
            case .unreachable: throw TvApiError.unreachable
            }
        }
        guard response.status == 200 else {
            throw TvApiError.from(status: response.status, body: response.body, retryAfter: response.retryAfter)
        }
        guard let answer = try? JSONDecoder().decode(Answer.self, from: response.body) else {
            throw TvApiError.unexpected(status: 200)
        }
        return (answer, response.capturedPin)
    }
}

/// The real transport: one ephemeral session per request.
public struct TvURLSessionTransport: TvTransport {
    private let timeout: TimeInterval

    public init(timeout: TimeInterval = 10) { self.timeout = timeout }

    /// `https://host:port<path>`, a JSON POST, `Connection: close`, a bearer only when given. No `Origin`.
    static func makeRequest(_ request: TvRequest, timeout: TimeInterval = 10) -> URLRequest? {
        guard let url = WebSocketChannel.url(scheme: "https", host: request.server.host,
                                             port: request.server.port, path: request.path) else { return nil }
        var urlRequest = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: timeout)
        urlRequest.httpMethod = "POST"
        urlRequest.httpBody = request.body
        urlRequest.httpShouldHandleCookies = false
        urlRequest.setValue("application/json", forHTTPHeaderField: "Content-Type")
        urlRequest.setValue("close", forHTTPHeaderField: "Connection")
        if let bearer = request.bearer { urlRequest.setValue("Bearer \(bearer)", forHTTPHeaderField: "Authorization") }
        for (name, value) in request.headers { urlRequest.setValue(value, forHTTPHeaderField: name) }
        return urlRequest
    }

    public func send(_ request: TvRequest) async throws -> TvResponse {
        guard let urlRequest = Self.makeRequest(request, timeout: timeout) else { throw TvTransportError.unreachable }
        let capture: TvFirstUsePinDelegate?
        let pinned: PinnedSessionDelegate?
        let delegate: URLSessionDelegate
        switch request.pin {
        case .captureFirstUse:
            let d = TvFirstUsePinDelegate(host: request.server.host)
            capture = d; pinned = nil; delegate = d
        case .pinned(let pin):
            let d = PinnedSessionDelegate(host: request.server.host, expected: pin)
            capture = nil; pinned = d; delegate = d
        }
        let configuration = URLSessionConfiguration.ephemeral
        configuration.waitsForConnectivity = false
        configuration.httpShouldSetCookies = false
        configuration.httpCookieStorage = nil
        configuration.urlCache = nil
        configuration.timeoutIntervalForRequest = timeout
        configuration.timeoutIntervalForResource = timeout
        let session = URLSession(configuration: configuration, delegate: delegate, delegateQueue: nil)
        defer { session.invalidateAndCancel() }

        let result: (Data?, URLResponse?, Error?) = await withCheckedContinuation { continuation in
            session.dataTask(with: urlRequest) { data, response, error in
                continuation.resume(returning: (data, response, error))
            }.resume()
        }
        // The delegate saw the key before any request was written: its verdict beats the URL error.
        if let pinned {
            switch pinned.lastOutcome {
            case .mismatch: throw TvTransportError.keyChanged
            case .notP256: throw TvTransportError.notP256
            default: break
            }
        }
        if let capture {
            if capture.refusedNotP256 { throw TvTransportError.notP256 }
            if capture.refusedSecondKey { throw TvTransportError.keyChanged }
        }
        guard let http = result.1 as? HTTPURLResponse, result.2 == nil else { throw TvTransportError.unreachable }
        let retryAfter = http.value(forHTTPHeaderField: "Retry-After").flatMap { Int($0.trimmingCharacters(in: .whitespaces)) }
        return TvResponse(status: http.statusCode, body: result.0 ?? Data(), retryAfter: retryAfter,
                          contentType: http.value(forHTTPHeaderField: "Content-Type"),
                          capturedPin: capture?.capturedPin)
    }
}
