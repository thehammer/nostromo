// NostromoKit — ServerKeyProbe.swift
//
// Reads the primary's TLS key without trusting it, so a person can compare its fingerprint before this
// device sends anything (typed pairing, Settings ▸ Compare server key). One `URLSession` data task to
// `https://host:port/v1/tls-probe` with a `PinnedSessionDelegate` in probe mode: the server-trust
// challenge comes first, the delegate records the key and cancels it. So:
//
//   * no token, no code, no body is ever sent (the request has no `Authorization` header, and the
//     handshake is cancelled before a request could be written);
//   * the response is never read or classified: the path would land on the primary's WebSocket
//     handshake and get an HTTP error, which says nothing. Only the key the delegate saw counts.
//
// A TLS handshake that ends before a certificate is seen (a primary with no TLS identity closes
// silently, an old one answers in plaintext) is `.noTLS`: "doesn't offer a secure connection yet".

import Foundation

public enum ProbeFailure: Error, Equatable {
    /// The server answered, but not with TLS: no key was seen.
    case noTLS
    /// The key is not an EC P-256 key: not a Nostromo primary.
    case notP256
    /// Nothing answered (refused, timed out, DNS, network down).
    case unreachable
    /// iOS's Local Network permission blocks the address.
    case localNetworkDenied
    /// The address has no URL.
    case badAddress
}

/// Reads a server's key. `ServerKeyProbe` is the real one.
public protocol ServerKeyProbing: Sendable {
    func probe(host: String, port: UInt16) async -> Result<ServerPin, ProbeFailure>
}

public struct ServerKeyProbe: ServerKeyProbing {
    private let timeout: TimeInterval
    private let localNetwork: LocalNetworkProbing

    public init(timeout: TimeInterval = 10, localNetwork: LocalNetworkProbing = NWLocalNetworkProbe()) {
        self.timeout = timeout
        self.localNetwork = localNetwork
    }

    /// `https://host:port/v1/tls-probe`, or nil for an unusable host.
    static func url(host: String, port: UInt16) -> URL? {
        let bare = host.trimmingCharacters(in: .whitespaces)
        guard !bare.isEmpty else { return nil }
        var components = URLComponents()
        components.scheme = "https"
        components.host = bare.contains(":") && !bare.hasPrefix("[") ? "[\(bare)]" : bare
        components.port = Int(port)
        components.path = "/v1/tls-probe"
        guard let url = components.url, url.scheme == "https", url.host != nil else { return nil }
        return url
    }

    public func probe(host: String, port: UInt16) async -> Result<ServerPin, ProbeFailure> {
        guard let url = Self.url(host: host, port: port) else { return .failure(.badAddress) }
        let delegate = PinnedSessionDelegate(host: host, expected: nil)
        let configuration = URLSessionConfiguration.ephemeral
        configuration.waitsForConnectivity = false
        configuration.httpShouldSetCookies = false
        configuration.urlCache = nil
        configuration.timeoutIntervalForRequest = timeout
        configuration.timeoutIntervalForResource = timeout
        let session = URLSession(configuration: configuration, delegate: delegate, delegateQueue: nil)
        defer { session.invalidateAndCancel() }
        var request = URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData, timeoutInterval: timeout)
        request.httpMethod = "GET"

        // The response and its body are thrown away unread: only the delegate's outcome counts.
        let error: Error? = await withCheckedContinuation { continuation in
            let task = session.dataTask(with: request) { _, _, error in continuation.resume(returning: error) }
            task.resume()
        }
        let result = Self.result(outcome: delegate.lastOutcome, error: error)
        guard case .failure(.unreachable) = result, let code = (error as? URLError)?.code else { return result }
        let refined = await localNetwork.refine(.transport(code), host: host, port: port)
        return refined == .localNetworkDenied ? .failure(.localNetworkDenied) : result
    }

    /// The probe's answer from what the delegate saw and how the task ended. Takes no response: the
    /// probe never reads one.
    static func result(outcome: PinnedSessionDelegate.Outcome?, error: Error?) -> Result<ServerPin, ProbeFailure> {
        if let outcome {
            switch outcome {
            case .probed(let pin): return .success(pin)
            case .notP256:         return .failure(.notP256)
            case .matched, .mismatch:
                // Not reachable in probe mode (no expected pin); never treated as a key.
                return .failure(.noTLS)
            }
        }
        guard let code = (error as? URLError)?.code else { return .failure(.noTLS) }
        switch code {
        case .cannotConnectToHost, .timedOut, .cannotFindHost, .dnsLookupFailed, .notConnectedToInternet,
             .internationalRoamingOff, .dataNotAllowed, .callIsActive:
            return .failure(.unreachable)
        default:
            // The connection was made and closed (or answered in plaintext) before a key was seen:
            // `.secureConnectionFailed`, `.networkConnectionLost`, `.cannotParseResponse`, ...
            return .failure(.noTLS)
        }
    }
}
