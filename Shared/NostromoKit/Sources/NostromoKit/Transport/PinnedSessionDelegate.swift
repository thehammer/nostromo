// NostromoKit — PinnedSessionDelegate.swift
//
// The one place a device decides whether a TLS server is the primary: the server-trust challenge of a
// `URLSession` (session and task level). The rule:
//
//   method is server trust, the challenge's host is the URL's host, and the leaf key's pin equals
//   the pin this device saved          -> `.useCredential` with `URLCredential(trust:)`
//   the key is another key             -> cancel, `lastOutcome = .mismatch(seen: fingerprint)`
//   the key is not P-256 (or no leaf)  -> cancel, `lastOutcome = .notP256`
//   server trust for another host      -> cancel (never the system's own check: a pinned session
//                                         trusts one key, at one host)
//   another method                     -> `.performDefaultHandling` (it can only come after the
//                                         pinned handshake succeeded)
//
// It never calls `SecTrustEvaluateWithError`: the certificate's names and dates are not the identity
// (the primary has no DNS name, and reissues with the same key). Only the key is.
//
// **Probe mode** (`expected == nil`): records the key it saw (`.probed(pin)`) and cancels, so a
// fingerprint can be shown to a person before anything is sent. A probe never accepts a server.
//
// Public so the watch's HTTP transport can adopt it.

import Foundation
import Security

public final class PinnedSessionDelegate: NSObject, URLSessionDelegate, URLSessionTaskDelegate, @unchecked Sendable {

    /// What the last server-trust challenge showed.
    public enum Outcome: Equatable, Sendable {
        /// The pinned key: accepted.
        case matched
        /// Another P-256 key: refused. `seen` is its fingerprint.
        case mismatch(seen: String)
        /// No leaf certificate, or a key that is not EC P-256: refused.
        case notP256
        /// Probe mode: this key was seen; the connection was cancelled.
        case probed(ServerPin)
    }

    /// What to answer a challenge with.
    public enum Decision: Equatable {
        case useCredential
        case cancel
        case performDefaultHandling
    }

    /// The pin to accept; nil is probe mode.
    public let expected: ServerPin?
    /// The host the request was made to (brackets and case ignored).
    public let host: String

    private let lock = NSLock()
    private var outcome: Outcome?

    public init(host: String, expected: ServerPin?) {
        self.host = host
        self.expected = expected
    }

    /// What the last server-trust challenge for this host showed; nil before one.
    public var lastOutcome: Outcome? {
        lock.lock(); defer { lock.unlock() }
        return outcome
    }

    /// The decision for a challenge. Pure apart from recording the outcome.
    public func decide(method: String, host challengeHost: String, trust: SecTrust?) -> Decision {
        guard method == NSURLAuthenticationMethodServerTrust else { return .performDefaultHandling }
        guard Self.normalized(challengeHost) == Self.normalized(host), let trust else { return .cancel }
        guard let seen = ServerPin.pin(from: trust) else {
            record(.notP256)
            return .cancel
        }
        guard let expected else {
            record(.probed(seen))
            return .cancel
        }
        if seen.matches(expected) {
            record(.matched)
            return .useCredential
        }
        record(.mismatch(seen: seen.fingerprint))
        return .cancel
    }

    // MARK: - URLSessionDelegate / URLSessionTaskDelegate

    public func urlSession(_ session: URLSession, didReceive challenge: URLAuthenticationChallenge,
                           completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void) {
        answer(challenge, completionHandler)
    }

    public func urlSession(_ session: URLSession, task: URLSessionTask, didReceive challenge: URLAuthenticationChallenge,
                           completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void) {
        answer(challenge, completionHandler)
    }

    /// Answers one challenge by `decide`.
    func answer(_ challenge: URLAuthenticationChallenge,
                _ completionHandler: (URLSession.AuthChallengeDisposition, URLCredential?) -> Void) {
        let space = challenge.protectionSpace
        let trust = space.serverTrust
        switch decide(method: space.authenticationMethod, host: space.host, trust: trust) {
        case .useCredential:
            if let trust { completionHandler(.useCredential, URLCredential(trust: trust)) }
            else { completionHandler(.cancelAuthenticationChallenge, nil) }
        case .cancel:
            completionHandler(.cancelAuthenticationChallenge, nil)
        case .performDefaultHandling:
            completionHandler(.performDefaultHandling, nil)
        }
    }

    private func record(_ new: Outcome) {
        lock.lock(); outcome = new; lock.unlock()
    }

    /// `[::1]` and `::1` are the same host; host names are case-insensitive.
    static func normalized(_ host: String) -> String {
        var text = host.trimmingCharacters(in: .whitespaces).lowercased()
        if text.hasPrefix("["), text.hasSuffix("]") { text = String(text.dropFirst().dropLast()) }
        return text
    }
}
