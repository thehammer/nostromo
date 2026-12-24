// NostromoKit — TvFirstUsePin.swift
//
// Trust on first use for the Apple TV (D3, `docs/device-tv.md` T2). The TV has no QR and no keyboard, so
// it cannot be told the primary's pin: it takes the key it sees on its first contact (`pair/start`),
// shows that key's fingerprint, and a person on the primary compares it. After that the TV uses only the
// recorded pin, through `PinnedSessionDelegate` (the one pinned implementation; this file adds none).
//
// This delegate accepts an EC P-256 leaf and reports its pin. It is for ONE request: a connection that
// shows a second, different key during the same capture is refused. Phone and watch pairing never use it.

import Foundation
import Security

public final class TvFirstUsePinDelegate: NSObject, URLSessionDelegate, URLSessionTaskDelegate, @unchecked Sendable {

    /// The host the request was made to (brackets and case ignored).
    public let host: String

    private let lock = NSLock()
    private var pin: ServerPin?
    private var sawNonP256 = false
    private var sawSecondKey = false

    public init(host: String) { self.host = host }

    /// The key taken on first contact; nil before one.
    public var capturedPin: ServerPin? {
        lock.lock(); defer { lock.unlock() }
        return pin
    }

    /// The server showed something that is not an EC P-256 key.
    public var refusedNotP256: Bool {
        lock.lock(); defer { lock.unlock() }
        return sawNonP256
    }

    /// The server showed a second key after the first one was taken.
    public var refusedSecondKey: Bool {
        lock.lock(); defer { lock.unlock() }
        return sawSecondKey
    }

    /// The decision for a challenge. Pure apart from recording what it saw.
    public func decide(method: String, host challengeHost: String, trust: SecTrust?) -> PinnedSessionDelegate.Decision {
        guard method == NSURLAuthenticationMethodServerTrust else { return .performDefaultHandling }
        guard PinnedSessionDelegate.normalized(challengeHost) == PinnedSessionDelegate.normalized(host),
              let trust else { return .cancel }
        guard let seen = ServerPin.pin(from: trust) else {
            lock.lock(); sawNonP256 = true; lock.unlock()
            return .cancel
        }
        lock.lock(); defer { lock.unlock() }
        guard let first = pin else {
            pin = seen
            return .useCredential
        }
        if first.matches(seen) { return .useCredential }
        sawSecondKey = true
        return .cancel
    }

    public func urlSession(_ session: URLSession, didReceive challenge: URLAuthenticationChallenge,
                           completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void) {
        answer(challenge, completionHandler)
    }

    public func urlSession(_ session: URLSession, task: URLSessionTask, didReceive challenge: URLAuthenticationChallenge,
                           completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void) {
        answer(challenge, completionHandler)
    }

    private func answer(_ challenge: URLAuthenticationChallenge,
                        _ completionHandler: (URLSession.AuthChallengeDisposition, URLCredential?) -> Void) {
        let space = challenge.protectionSpace
        switch decide(method: space.authenticationMethod, host: space.host, trust: space.serverTrust) {
        case .useCredential:
            if let trust = space.serverTrust { completionHandler(.useCredential, URLCredential(trust: trust)) }
            else { completionHandler(.cancelAuthenticationChallenge, nil) }
        case .cancel:
            completionHandler(.cancelAuthenticationChallenge, nil)
        case .performDefaultHandling:
            completionHandler(.performDefaultHandling, nil)
        }
    }
}
