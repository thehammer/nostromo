// NostromoKit — TvPinCaptureTests.swift
//
// Trust on first use for the Apple TV (docs/device-tv.md T2). The TV has no QR and no keyboard, so its
// first request (`pair/start`) takes the primary's key and reports its pin; a person compares the
// fingerprint. The rules, for ONE capture:
//   the first EC P-256 key        -> accepted, and its pin and fingerprint are reported
//   the same key again            -> accepted
//   a second, different key       -> refused (a server that changes key mid-capture)
//   a key that is not P-256       -> refused: not a Nostromo primary
//   another host / no trust       -> refused; another auth method -> default handling; nothing captured
// After capture only `PinnedSessionDelegate` decides (the one pinned implementation).
//
// The certificates are TLSTestSupport's (a bare key vector has no certificate to build a trust from).

import XCTest
import Security
@testable import NostromoKit

private final class CaptureProtectionSpace: URLProtectionSpace, @unchecked Sendable {
    private let trust: SecTrust?

    init(host: String, method: String, trust: SecTrust?) {
        self.trust = trust
        super.init(host: host, port: 47200, protocol: NSURLProtectionSpaceHTTPS, realm: nil, authenticationMethod: method)
    }

    required init?(coder: NSCoder) { fatalError("not used") }

    override var serverTrust: SecTrust? { trust }
}

private final class CaptureNullSender: NSObject, URLAuthenticationChallengeSender {
    func use(_ credential: URLCredential, for challenge: URLAuthenticationChallenge) {}
    func continueWithoutCredential(for challenge: URLAuthenticationChallenge) {}
    func cancel(_ challenge: URLAuthenticationChallenge) {}
}

final class TvPinCaptureTests: XCTestCase {

    private let serverTrust = NSURLAuthenticationMethodServerTrust
    private let host = "192.0.2.10"

    private func delegate(host: String? = nil) -> TvFirstUsePinDelegate { TvFirstUsePinDelegate(host: host ?? self.host) }

    private func decide(_ d: TvFirstUsePinDelegate, _ cert: String, host: String? = nil) throws -> PinnedSessionDelegate.Decision {
        d.decide(method: serverTrust, host: host ?? self.host, trust: try TLSFixtures.trust(cert))
    }

    // MARK: - First contact

    func testNothingIsCapturedBeforeAChallenge() {
        let d = delegate()
        XCTAssertNil(d.capturedPin)
        XCTAssertFalse(d.refusedNotP256)
        XCTAssertFalse(d.refusedSecondKey)
    }

    func testTheFirstP256KeyIsAcceptedAndItsPinAndFingerprintAreReported() throws {
        let d = delegate()

        XCTAssertEqual(try decide(d, TLSFixtures.p256Expired), .useCredential,
                       "the certificate's name and dates do not matter, only the key")

        XCTAssertEqual(d.capturedPin, try TLSFixtures.certPin(TLSFixtures.p256Expired))
        XCTAssertEqual(d.capturedPin?.fingerprint, try TLSFixtures.certFingerprint(TLSFixtures.p256Expired))
        XCTAssertFalse(d.refusedNotP256)
        XCTAssertFalse(d.refusedSecondKey)
    }

    func testTheSameKeyAgainIsAccepted() throws {
        let d = delegate()
        XCTAssertEqual(try decide(d, TLSFixtures.p256Expired), .useCredential)
        XCTAssertEqual(try decide(d, TLSFixtures.p256Expired), .useCredential, "a retried handshake on the same connection")
        XCTAssertFalse(d.refusedSecondKey)
        XCTAssertEqual(d.capturedPin, try TLSFixtures.certPin(TLSFixtures.p256Expired))
    }

    // MARK: - Refusals

    func testASecondDifferentKeyIsRefusedAndTheFirstStaysCaptured() throws {
        let d = delegate()
        XCTAssertEqual(try decide(d, TLSFixtures.p256Expired), .useCredential)

        XCTAssertEqual(try decide(d, TLSFixtures.p256Other), .cancel)

        XCTAssertTrue(d.refusedSecondKey)
        XCTAssertFalse(d.refusedNotP256)
        XCTAssertEqual(d.capturedPin, try TLSFixtures.certPin(TLSFixtures.p256Expired), "the second key never replaces the first")
    }

    func testAKeyThatIsNotP256IsRefusedAndNothingIsCaptured() throws {
        for name in [TLSFixtures.p384, TLSFixtures.rsa2048] {
            let d = delegate()
            XCTAssertEqual(try decide(d, name), .cancel, name)
            XCTAssertTrue(d.refusedNotP256, name)
            XCTAssertFalse(d.refusedSecondKey, name)
            XCTAssertNil(d.capturedPin, name)
        }
    }

    func testAChallengeForAnotherHostIsCancelledAndCapturesNothing() throws {
        let d = delegate()
        XCTAssertEqual(try decide(d, TLSFixtures.p256Expired, host: "192.0.2.99"), .cancel)
        XCTAssertNil(d.capturedPin)
        XCTAssertFalse(d.refusedNotP256)
        XCTAssertFalse(d.refusedSecondKey)
    }

    func testAChallengeWithNoTrustIsCancelledAndCapturesNothing() {
        let d = delegate()
        XCTAssertEqual(d.decide(method: serverTrust, host: host, trust: nil), .cancel)
        XCTAssertNil(d.capturedPin)
    }

    func testAnotherAuthenticationMethodGetsDefaultHandlingAndCapturesNothing() throws {
        for method in [NSURLAuthenticationMethodHTTPBasic, NSURLAuthenticationMethodClientCertificate,
                       NSURLAuthenticationMethodDefault] {
            let d = delegate()
            let decision = d.decide(method: method, host: host, trust: try TLSFixtures.trust(TLSFixtures.p256Expired))
            XCTAssertEqual(decision, .performDefaultHandling, method)
            XCTAssertNil(d.capturedPin, method)
        }
    }

    func testBracketedIPv6AndCaseDifferencesAreTheSameHost() throws {
        for (configured, challenged) in [("[::1]", "::1"), ("Kobe.LOCAL", "kobe.local")] {
            let d = delegate(host: configured)
            XCTAssertEqual(try decide(d, TLSFixtures.p256Expired, host: challenged), .useCredential, "\(configured) vs \(challenged)")
        }
    }

    // MARK: - After capture, the one pinned implementation decides

    func testAfterCaptureThePinnedDelegateAcceptsThatKeyAndRefusesAnyOther() throws {
        let capture = delegate()
        XCTAssertEqual(try decide(capture, TLSFixtures.p256Expired), .useCredential)
        let captured = try XCTUnwrap(capture.capturedPin)

        let accepting = PinnedSessionDelegate(host: host, expected: captured)
        XCTAssertEqual(try decideAfter(accepting, TLSFixtures.p256Expired), .useCredential)
        XCTAssertEqual(accepting.lastOutcome, .matched)

        for other in [TLSFixtures.p256Other, TLSFixtures.p384, TLSFixtures.rsa2048] {
            let pinned = PinnedSessionDelegate(host: host, expected: captured)
            XCTAssertEqual(try decideAfter(pinned, other), .cancel, other)
        }
        let mismatching = PinnedSessionDelegate(host: host, expected: captured)
        _ = try decideAfter(mismatching, TLSFixtures.p256Other)
        XCTAssertEqual(mismatching.lastOutcome, .mismatch(seen: try TLSFixtures.certFingerprint(TLSFixtures.p256Other)))
    }

    private func decideAfter(_ d: PinnedSessionDelegate, _ cert: String) throws -> PinnedSessionDelegate.Decision {
        d.decide(method: serverTrust, host: host, trust: try TLSFixtures.trust(cert))
    }

    // MARK: - Through URLSessionDelegate

    private func challenge(cert: String, host: String? = nil) throws -> URLAuthenticationChallenge {
        let space = CaptureProtectionSpace(host: host ?? self.host, method: serverTrust, trust: try TLSFixtures.trust(cert))
        return URLAuthenticationChallenge(protectionSpace: space, proposedCredential: nil, previousFailureCount: 0,
                                          failureResponse: nil, error: nil, sender: CaptureNullSender())
    }

    /// Answers `challenge` through both the session-level and the task-level delegate method.
    private func answers(_ d: TvFirstUsePinDelegate, _ challenge: URLAuthenticationChallenge)
        -> [(disposition: URLSession.AuthChallengeDisposition, credential: URLCredential?)] {
        var out: [(disposition: URLSession.AuthChallengeDisposition, credential: URLCredential?)] = []
        d.urlSession(URLSession.shared, didReceive: challenge) { out.append(($0, $1)) }
        let task = URLSession.shared.dataTask(with: URL(string: "https://192.0.2.10:47200/")!)
        d.urlSession(URLSession.shared, task: task, didReceive: challenge) { out.append(($0, $1)) }
        return out
    }

    func testThroughTheSessionDelegateTheFirstKeyGetsACredentialAndASecondKeyDoesNot() throws {
        let d = delegate()
        let first = answers(d, try challenge(cert: TLSFixtures.p256Expired))
        XCTAssertEqual(first.count, 2, "both entry points answer exactly once")
        for answer in first {
            XCTAssertEqual(answer.disposition, .useCredential)
            XCTAssertNotNil(answer.credential)
        }
        XCTAssertEqual(d.capturedPin, try TLSFixtures.certPin(TLSFixtures.p256Expired))

        for answer in answers(d, try challenge(cert: TLSFixtures.p256Other)) {
            XCTAssertEqual(answer.disposition, .cancelAuthenticationChallenge)
            XCTAssertNil(answer.credential)
        }
    }

    func testThroughTheSessionDelegateANonP256KeyIsCancelledWithNoCredential() throws {
        for name in [TLSFixtures.p384, TLSFixtures.rsa2048] {
            let d = delegate()
            for answer in answers(d, try challenge(cert: name)) {
                XCTAssertEqual(answer.disposition, .cancelAuthenticationChallenge, name)
                XCTAssertNil(answer.credential, name)
            }
            XCTAssertTrue(d.refusedNotP256, name)
        }
    }
}
