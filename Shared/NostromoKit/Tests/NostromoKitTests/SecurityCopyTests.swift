// NostromoKit — SecurityCopyTests.swift
//
// Every sentence about the secure connection (T3), pinned verbatim to the operator-approved copy:
// pairing over TLS, the server-key check, "Secure this iPhone", the Settings ▸ Connection row, the
// banners, and one sentence per rotation refusal reason, read from T1's fixture so a reason added to
// the wire without a sentence fails here.

import XCTest
@testable import NostromoKit

final class SecurityCopyTests: XCTestCase {

    private let fp = "4F2A 91C3 7B10 E5D2"

    // MARK: - Pairing over TLS

    func testLinkNotSecure() {
        XCTAssertEqual(SecurityCopy.linkNotSecure,
                       "This code can't set up a secure connection. Use the code from a Mac whose link is secure, "
                       + "or from `nostromo device pair` on your server.")
    }

    func testNoTLSPairing() {
        XCTAssertEqual(SecurityCopy.noTLSPairing,
                       "This Nostromo server doesn't offer a secure connection yet. Update it, then pair again.")
    }

    func testKeyCheckNamesTheFingerprint() {
        XCTAssertEqual(SecurityCopy.keyCheck(fingerprint: fp),
                       "Check that your Mac's pairing screen shows this server key: 4F2A 91C3 7B10 E5D2")
        XCTAssertEqual(SecurityCopy.keyCheck(fingerprint: "AE18 911D FE76 FBC9"),
                       "Check that your Mac's pairing screen shows this server key: AE18 911D FE76 FBC9")
    }

    func testTheMatchButtons() {
        XCTAssertEqual(SecurityCopy.itMatches, "It matches")
        XCTAssertEqual(SecurityCopy.itDoesNotMatch, "It doesn't match")
    }

    func testKeyRejectedNamesTheKind() {
        XCTAssertEqual(SecurityCopy.keyRejected(kind: "iPad"), "Don't pair. Someone may be between this iPad and your server.")
        XCTAssertEqual(SecurityCopy.keyRejected(kind: "iPhone"),
                       "Don't pair. Someone may be between this iPhone and your server.")
    }

    func testTheCodeTriesHintSaysAWrongCodeCountsAgainstEveryOpenCodeAndFiveTries() {
        let hint = SecurityCopy.codeTriesHint
        XCTAssertTrue(hint.contains("every open code"), hint)
        XCTAssertTrue(hint.contains("5"), hint)
        XCTAssertTrue(hint.lowercased().contains("wrong code"), hint)
    }

    // MARK: - Refusals, one per reason in the fixture

    private func expectedRefusal(_ reason: String, kind: String) -> String? {
        switch reason {
        case "code_invalid", "code_expired":
            return "That code didn't work. Choose Pair a Device… on your Mac again and scan the new code."
        case "issuer_not_secure":
            return "That Mac's link to your server isn't secure yet. Use a Mac whose Devices screen shows a server key, "
                + "or `nostromo device pair` on your server."
        case "proof_required", "bad_proof":
            return "Face ID is needed to secure this \(kind). Try again."
        case "token_not_current":
            return "Try again."
        case "tls_required", "not_permitted":
            return "Couldn't secure this \(kind). Try again."
        default:
            return nil   // rate_limited is checked by its parts below; anything else must still have a sentence
        }
    }

    func testEveryRefusalReasonInTheFixtureHasItsSentence() throws {
        for reason in try TLSFixtures.refusalReasons() {
            let refusal = try XCTUnwrap(DeviceAdminRefusal(rawValue: reason), "\(reason) has no case")
            for kind in ["iPhone", "iPad"] {
                let sentence = SecurityCopy.refusal(refusal, kind: kind)
                XCTAssertFalse(sentence.trimmingCharacters(in: .whitespaces).isEmpty, "\(reason) has no sentence")
                if let expected = expectedRefusal(reason, kind: kind) {
                    XCTAssertEqual(sentence, expected, "\(reason) (\(kind))")
                } else if reason == "rate_limited" {
                    XCTAssertTrue(sentence.hasPrefix("Too many tries. Wait an hour, then try again."), sentence)
                    XCTAssertTrue(sentence.contains("remove this \(kind)"), sentence)
                    XCTAssertTrue(sentence.contains("pair it again"), sentence)
                } else {
                    XCTFail("\(reason) is in the fixture but has no approved sentence in this test: \(sentence)")
                }
            }
        }
    }

    func testFaceIDWordingForTheIPhone() {
        XCTAssertEqual(SecurityCopy.refusal(.proofRequired, kind: "iPhone"), "Face ID is needed to secure this iPhone. Try again.")
        XCTAssertEqual(SecurityCopy.refusal(.badProof, kind: "iPhone"), "Face ID is needed to secure this iPhone. Try again.")
    }

    // MARK: - Settings ▸ Connection

    func testTheConnectionRow() {
        XCTAssertEqual(SecurityCopy.secureRow(fingerprint: fp), "Secure · 4F2A 91C3 7B10 E5D2")
        XCTAssertEqual(SecurityCopy.notSecureRow, "Not secure")
        XCTAssertEqual(SecurityCopy.secureAction(kind: "iPad"), "Secure this iPad")
        XCTAssertEqual(SecurityCopy.secureAction(kind: "iPhone"), "Secure this iPhone")
    }

    func testTheSecureOptions() {
        XCTAssertEqual(SecurityCopy.scanOption, "Scan the code on your Mac")
        XCTAssertEqual(SecurityCopy.scanCaption(kind: "iPhone"),
                       "On a Mac whose Devices screen shows a server key, choose Pair a Device… and point at the code. "
                       + "If the code is from the server this iPhone is paired with, it keeps its name and permissions "
                       + "and the Mac will say Secured. A code from another server pairs it there instead and removes its "
                       + "Nostromo content.")
        XCTAssertEqual(SecurityCopy.compareOption, "Compare server key")
        XCTAssertEqual(SecurityCopy.compareKey(fingerprint: fp),
                       "Check that your Mac's Devices screen, or `nostromo tls show` on your server, shows: 4F2A 91C3 7B10 E5D2")
        XCTAssertEqual(SecurityCopy.enterSecureCode, "Enter the code from Pair a Device… on your Mac")
    }

    // MARK: - Banners

    func testTheSecureConnectionNeededBanner() {
        XCTAssertEqual(SecurityCopy.secureConnectionNeededBanner(kind: "iPhone"),
                       "Nostromo now needs a secure connection. Secure this iPhone in Settings ▸ Connection.")
        XCTAssertEqual(SecurityCopy.secureConnectionNeededBanner(kind: "iPad"),
                       "Nostromo now needs a secure connection. Secure this iPad in Settings ▸ Connection.")
    }

    func testTheServerKeyChangedBanner() {
        XCTAssertEqual(SecurityCopy.serverKeyChangedBanner(seen: "7B10 E5D2 4F2A 91C3", kind: "iPhone"),
                       "Nostromo's server key changed (now 7B10 E5D2 4F2A 91C3). If you didn't change it, don't continue. "
                       + "Secure this iPhone again in Settings.")
    }

    func testReplacesKeyNamesTheKindAndTheSavedKey() {
        XCTAssertEqual(SecurityCopy.replacesKey(kind: "iPhone", old: "AE18 911D FE76 FBC9"),
                       "This isn't the server key this iPhone saved (AE18 911D FE76 FBC9). "
                       + "Continue only if your server's key was changed on purpose.")
        XCTAssertEqual(SecurityCopy.replacesKey(kind: "iPad", old: "4F2A 91C3 7B10 E5D2"),
                       "This isn't the server key this iPad saved (4F2A 91C3 7B10 E5D2). "
                       + "Continue only if your server's key was changed on purpose.")
    }

    func testSecuringDidNotFinish() {
        XCTAssertEqual(SecurityCopy.securingDidNotFinish, "Securing didn't finish. Scan a new code to try again.")
    }

    // MARK: - The address hint (PairingCopy)

    func testTheAddressHintSaysAFullDomainNameCanBeNeitherUsedNorSecured() {
        XCTAssertTrue(PairingCopy.addressHint.hasSuffix("can't be used or secured."), PairingCopy.addressHint)
    }

    // MARK: - Sanity: no secret-looking value in any sentence

    func testNoSentenceCarriesATokenOrACodeLookingValue() throws {
        var sentences = [
            SecurityCopy.linkNotSecure, SecurityCopy.noTLSPairing, SecurityCopy.keyCheck(fingerprint: fp),
            SecurityCopy.itMatches, SecurityCopy.itDoesNotMatch, SecurityCopy.keyRejected(kind: "iPhone"),
            SecurityCopy.codeTriesHint, SecurityCopy.secureRow(fingerprint: fp), SecurityCopy.notSecureRow,
            SecurityCopy.secureAction(kind: "iPhone"), SecurityCopy.scanOption, SecurityCopy.scanCaption(kind: "iPhone"),
            SecurityCopy.compareOption, SecurityCopy.compareKey(fingerprint: fp), SecurityCopy.enterSecureCode,
            SecurityCopy.secureConnectionNeededBanner(kind: "iPhone"),
            SecurityCopy.serverKeyChangedBanner(seen: fp, kind: "iPhone"), SecurityCopy.securingDidNotFinish,
            SecurityCopy.replacesKey(kind: "iPhone", old: fp),
            PairingCopy.addressHint,
        ]
        sentences += try TLSFixtures.refusalReasons().compactMap { DeviceAdminRefusal(rawValue: $0) }
            .map { SecurityCopy.refusal($0, kind: "iPhone") }

        let sixDigits = try NSRegularExpression(pattern: "\\d{6}")
        let tokenish = try NSRegularExpression(pattern: "[A-Za-z0-9_-]{24,}")
        for sentence in sentences {
            let range = NSRange(sentence.startIndex..., in: sentence)
            XCTAssertNil(sixDigits.firstMatch(in: sentence, range: range), "a code-looking value in: \(sentence)")
            XCTAssertNil(tokenish.firstMatch(in: sentence, range: range), "a token-looking value in: \(sentence)")
            XCTAssertFalse(sentence.contains("sha256/"), "a pin in: \(sentence)")
        }
    }
}
