// NostromoKit — PinnedSessionDelegateTests.swift
//
// The one place a device decides whether a TLS server is the primary (TL3): the key, and only the key.
//   the pinned key                 -> accept (even an expired certificate named "nostromo" at an IP)
//   another P-256 key              -> refuse; what it was is recorded (its fingerprint)
//   a key that is not P-256        -> refuse
//   another auth method, or a challenge for another host -> default handling, nothing of ours accepted
//   probe mode (no pin)            -> record the key and refuse; a probe NEVER accepts a server
// Driven through `decide` and through the real `URLSessionDelegate` entry points with a hand-made
// challenge, so no socket is needed.

import XCTest
import Security
@testable import NostromoKit

/// A protection space that carries a server trust, as a real TLS challenge's does.
private final class TrustProtectionSpace: URLProtectionSpace, @unchecked Sendable {
    private let trust: SecTrust?

    init(host: String, port: Int, method: String, trust: SecTrust?) {
        self.trust = trust
        super.init(host: host, port: port, protocol: NSURLProtectionSpaceHTTPS, realm: nil,
                   authenticationMethod: method)
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    override var serverTrust: SecTrust? { trust }
}

private final class NullChallengeSender: NSObject, URLAuthenticationChallengeSender {
    func use(_ credential: URLCredential, for challenge: URLAuthenticationChallenge) {}
    func continueWithoutCredential(for challenge: URLAuthenticationChallenge) {}
    func cancel(_ challenge: URLAuthenticationChallenge) {}
}

final class PinnedSessionDelegateTests: XCTestCase {

    private let serverTrust = NSURLAuthenticationMethodServerTrust
    private let ipHost = "192.168.1.20"

    private func delegate(host: String = "192.168.1.20", expecting name: String?) throws -> PinnedSessionDelegate {
        PinnedSessionDelegate(host: host, expected: try name.map { try TLSFixtures.certPin($0) })
    }

    // MARK: - decide

    func testThePinnedKeyIsAcceptedThoughTheCertificateIsExpiredAndNamedForAnotherHost() throws {
        // The certificate is CN/SAN "nostromo", valid only in 2020, and the host is an IP address:
        // a name or date check would refuse it. Only the key counts.
        let d = try delegate(expecting: TLSFixtures.p256Expired)
        let decision = d.decide(method: serverTrust, host: ipHost, trust: try TLSFixtures.trust(TLSFixtures.p256Expired))
        XCTAssertEqual(decision, .useCredential)
        XCTAssertEqual(d.lastOutcome, .matched)
    }

    func testAnotherP256KeyIsRefusedAndItsFingerprintRecorded() throws {
        let d = try delegate(expecting: TLSFixtures.p256Expired)
        let decision = d.decide(method: serverTrust, host: ipHost, trust: try TLSFixtures.trust(TLSFixtures.p256Other))
        XCTAssertEqual(decision, .cancel)
        XCTAssertEqual(d.lastOutcome, .mismatch(seen: try TLSFixtures.certFingerprint(TLSFixtures.p256Other)))
    }

    func testAKeyThatIsNotP256IsRefused() throws {
        for name in [TLSFixtures.p384, TLSFixtures.rsa2048] {
            let d = try delegate(expecting: TLSFixtures.p256Expired)
            let decision = d.decide(method: serverTrust, host: ipHost, trust: try TLSFixtures.trust(name))
            XCTAssertEqual(decision, .cancel, name)
            XCTAssertEqual(d.lastOutcome, .notP256, name)
        }
    }

    /// Review (PR #713): a pinned session trusts one key at one host; a server-trust challenge for any
    /// other host is cancelled, never handed to the system's own certificate check (which would let a
    /// publicly trusted certificate carry the token past the pin).
    func testAServerTrustChallengeForAnotherHostIsCancelledAndRecordsNothing() throws {
        for expected in [TLSFixtures.p256Expired, nil] {
            let d = try delegate(expecting: expected)
            let decision = d.decide(method: serverTrust, host: "192.168.1.21",
                                    trust: try TLSFixtures.trust(TLSFixtures.p256Expired))
            XCTAssertEqual(decision, .cancel, "the pinned key is never accepted for another host, nor the system's check")
            XCTAssertNil(d.lastOutcome)
        }
    }

    func testAnotherAuthenticationMethodGetsDefaultHandlingAndRecordsNothing() throws {
        for method in [NSURLAuthenticationMethodHTTPBasic, NSURLAuthenticationMethodClientCertificate,
                       NSURLAuthenticationMethodDefault] {
            let d = try delegate(expecting: TLSFixtures.p256Expired)
            let decision = d.decide(method: method, host: ipHost, trust: try TLSFixtures.trust(TLSFixtures.p256Expired))
            XCTAssertEqual(decision, .performDefaultHandling, method)
            XCTAssertNil(d.lastOutcome, method)
        }
    }

    func testAServerTrustChallengeWithNoTrustIsCancelled() throws {
        for expected in [TLSFixtures.p256Expired, nil] {
            let d = try delegate(expecting: expected)
            XCTAssertEqual(d.decide(method: serverTrust, host: ipHost, trust: nil), .cancel, String(describing: expected))
            XCTAssertNil(d.lastOutcome, String(describing: expected))
        }
    }

    func testAProbeGivesAnotherMethodDefaultHandling() throws {
        let d = try delegate(expecting: nil)
        XCTAssertEqual(d.decide(method: NSURLAuthenticationMethodHTTPBasic, host: ipHost,
                                trust: try TLSFixtures.trust(TLSFixtures.p256Expired)), .performDefaultHandling)
        XCTAssertNil(d.lastOutcome)
    }

    // MARK: - Probe mode

    func testAProbeRecordsTheKeyItSawAndRefusesTheConnection() throws {
        for name in [TLSFixtures.p256Expired, TLSFixtures.p256Other] {
            let d = try delegate(expecting: nil)
            let decision = d.decide(method: serverTrust, host: ipHost, trust: try TLSFixtures.trust(name))
            XCTAssertEqual(decision, .cancel, name)
            XCTAssertEqual(d.lastOutcome, .probed(try TLSFixtures.certPin(name)), name)
        }
    }

    func testAProbeNeverAcceptsAnyServer() throws {
        for name in TLSFixtures.allCerts {
            let d = try delegate(expecting: nil)
            let decision = d.decide(method: serverTrust, host: ipHost, trust: try TLSFixtures.trust(name))
            XCTAssertNotEqual(decision, .useCredential, name)
            XCTAssertNotEqual(d.lastOutcome, .matched, name)
        }
    }

    func testAProbeOfANonP256KeyRecordsNotP256() throws {
        let d = try delegate(expecting: nil)
        XCTAssertEqual(d.decide(method: serverTrust, host: ipHost, trust: try TLSFixtures.trust(TLSFixtures.rsa2048)), .cancel)
        XCTAssertEqual(d.lastOutcome, .notP256)
    }

    // MARK: - Host comparison

    func testABracketedAndABareIPv6LiteralAreTheSameHost() throws {
        for (configured, challenged) in [("[::1]", "::1"), ("::1", "[::1]"), ("[fe80::1]", "fe80::1"), ("::1", "::1")] {
            let d = try delegate(host: configured, expecting: TLSFixtures.p256Expired)
            let decision = d.decide(method: serverTrust, host: challenged, trust: try TLSFixtures.trust(TLSFixtures.p256Expired))
            XCTAssertEqual(decision, .useCredential, "\(configured) vs \(challenged)")
        }
    }

    func testHostNamesCompareWithoutCase() throws {
        let d = try delegate(host: "Kobe.LOCAL", expecting: TLSFixtures.p256Expired)
        XCTAssertEqual(d.decide(method: serverTrust, host: "kobe.local",
                                trust: try TLSFixtures.trust(TLSFixtures.p256Expired)), .useCredential)
    }

    func testADifferentIPv6AddressIsAnotherHost() throws {
        let d = try delegate(host: "[::1]", expecting: TLSFixtures.p256Expired)
        XCTAssertEqual(d.decide(method: serverTrust, host: "::2",
                                trust: try TLSFixtures.trust(TLSFixtures.p256Expired)), .cancel)
        XCTAssertNil(d.lastOutcome)
    }

    // MARK: - Through URLSessionDelegate

    private func challenge(host: String = "192.168.1.20", method: String = NSURLAuthenticationMethodServerTrust,
                           cert: String?) throws -> URLAuthenticationChallenge {
        let trust = try cert.map { try TLSFixtures.trust($0) }
        let space = TrustProtectionSpace(host: host, port: 47101, method: method, trust: trust)
        return URLAuthenticationChallenge(protectionSpace: space, proposedCredential: nil, previousFailureCount: 0,
                                          failureResponse: nil, error: nil, sender: NullChallengeSender())
    }

    private struct Answer {
        let disposition: URLSession.AuthChallengeDisposition
        let credential: URLCredential?
    }

    /// Answers `challenge` through both the session-level and the task-level delegate method.
    private func answers(_ d: PinnedSessionDelegate, _ challenge: URLAuthenticationChallenge) -> [Answer] {
        var out: [Answer] = []
        d.urlSession(URLSession.shared, didReceive: challenge) { out.append(Answer(disposition: $0, credential: $1)) }
        let task = URLSession.shared.dataTask(with: URL(string: "https://192.168.1.20:47101/")!)
        d.urlSession(URLSession.shared, task: task, didReceive: challenge) { out.append(Answer(disposition: $0, credential: $1)) }
        return out
    }

    func testThroughTheSessionDelegateOnlyTheMatchingKeyGetsACredential() throws {
        let d = try delegate(expecting: TLSFixtures.p256Expired)
        let matched = answers(d, try challenge(cert: TLSFixtures.p256Expired))
        XCTAssertEqual(matched.count, 2, "both entry points answer exactly once")
        for answer in matched {
            XCTAssertEqual(answer.disposition, .useCredential)
            XCTAssertNotNil(answer.credential)
        }
    }

    func testThroughTheSessionDelegateAnotherKeyIsCancelledWithNoCredential() throws {
        for name in [TLSFixtures.p256Other, TLSFixtures.p384, TLSFixtures.rsa2048] {
            let d = try delegate(expecting: TLSFixtures.p256Expired)
            for answer in answers(d, try challenge(cert: name)) {
                XCTAssertEqual(answer.disposition, .cancelAuthenticationChallenge, name)
                XCTAssertNil(answer.credential, name)
            }
        }
    }

    func testThroughTheSessionDelegateAnotherHostIsCancelledAndAnotherMethodIsDefaultHandling() throws {
        let d = try delegate(expecting: TLSFixtures.p256Expired)
        for answer in answers(d, try challenge(host: "10.0.0.9", cert: TLSFixtures.p256Expired)) {
            XCTAssertEqual(answer.disposition, .cancelAuthenticationChallenge)
            XCTAssertNil(answer.credential)
        }
        for answer in answers(d, try challenge(method: NSURLAuthenticationMethodHTTPBasic, cert: TLSFixtures.p256Expired)) {
            XCTAssertEqual(answer.disposition, .performDefaultHandling)
            XCTAssertNil(answer.credential)
        }
    }

    func testThroughTheSessionDelegateAProbeIsAlwaysCancelledWithNoCredential() throws {
        for name in TLSFixtures.allCerts {
            let d = try delegate(expecting: nil)
            for answer in answers(d, try challenge(cert: name)) {
                XCTAssertEqual(answer.disposition, .cancelAuthenticationChallenge, name)
                XCTAssertNil(answer.credential, name)
            }
        }
    }
}
