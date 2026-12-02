// NostromoKit — ActProofTests.swift
//
// The small pieces under the Act tier's signatures. What these guard:
//   * action ids are lowercase UUID v4 and never repeat; body hashes are base64url without padding;
//     the stop body is empty without a turn id; an answer body with no tool-use id starts with a newline;
//   * `ActClock`: before any sync an action is stamped with the device's wall clock; after a sync with
//     the primary's time it is that time carried forward by the MONOTONIC clock, so a wall-clock jump
//     changes nothing; a zero server time is ignored; the transmit window is 110 s of monotonic time;
//   * `ActKeyPolicy`: the two policies' access flags, the one-line switch that picks the build's
//     policy, and the Keychain service the production store uses (policy selection, not an enclave
//     test: there is no enclave in CI);
//   * `SoftwareActKeyStore`, the stand-in the rest of the tests sign with, behaves like a key store:
//     create, load, delete, and a signature that verifies under its public point.

import XCTest
import CryptoKit
import LocalAuthentication
import Security
@testable import NostromoKit

final class ActProofTests: XCTestCase {

    // MARK: - Action ids

    func testANewActionIdIsALowercaseUUIDv4() {
        for _ in 0..<50 {
            let id = ActionID.new()
            XCTAssertTrue(actIsLowercaseUUIDv4(id), id)
        }
    }

    func testActionIdsAreUnique() {
        let ids = Set((0..<500).map { _ in ActionID.new() })
        XCTAssertEqual(ids.count, 500)
    }

    // MARK: - Hashes and bodies

    func testTheBodyHashIsBase64urlWithoutPadding() {
        XCTAssertEqual(ActProof.bodyHash(Data()), "47DEQpj8HBSa-_TImW-5JCeuQeRkm5NMpJWZG3hSuFU",
                       "SHA-256 of nothing, in the url-safe alphabet")
        for text in ["a", "Run the tests again, please.", "\u{1F44D}", String(repeating: "x", count: 1000)] {
            let hash = ActProof.bodyHash(Data(text.utf8))
            XCTAssertEqual(hash.count, 43, "256 bits, no padding")
            XCTAssertFalse(hash.contains("="))
            XCTAssertFalse(hash.contains("+"))
            XCTAssertFalse(hash.contains("/"))
        }
    }

    func testTheSendBodyIsTheTextAsUTF8() {
        XCTAssertEqual(ActProof.sendBody(text: "héllo \u{1F44D}"), Data("héllo \u{1F44D}".utf8))
    }

    func testTheStopBodyIsTheTurnIdOrNothing() {
        XCTAssertEqual(ActProof.stopBody(turnId: nil), Data())
        XCTAssertEqual(ActProof.stopBody(turnId: "t7"), Data("t7".utf8))
    }

    func testTheAnswerBodyIsToolUseIdTurnBlockOptionIndexAndLabelOnSeparateLines() {
        XCTAssertEqual(
            ActProof.answerBody(toolUseId: "toolu_01AskDb", turnId: "t7", blockIndex: 1, optionIndex: 1,
                                optionLabel: "SQLite"),
            Data("toolu_01AskDb\nt7\n1\n1\nSQLite".utf8))
    }

    func testAnAnswerBodyWithNoToolUseIdStartsWithANewline() {
        let body = ActProof.answerBody(toolUseId: nil, turnId: "t7", blockIndex: 0, optionIndex: 2,
                                       optionLabel: "Postgres")
        XCTAssertEqual(body, Data("\nt7\n0\n2\nPostgres".utf8))
        XCTAssertEqual(body.first, UInt8(ascii: "\n"))
    }

    // MARK: - ActClock

    func testBeforeAnySyncAnActionIsStampedWithTheDevicesWallClock() {
        let time = ActTestTime()
        let clock = time.makeClock()

        XCTAssertEqual(clock.createdAtMs(), 1_700_000_000_000)
        time.wallMs = 1_700_000_123_456
        XCTAssertEqual(clock.createdAtMs(), 1_700_000_123_456)
    }

    func testAfterASyncAnActionIsStampedWithTheServerTimeCarriedForwardByTheMonotonicClock() {
        let time = ActTestTime()
        let clock = time.makeClock()

        clock.sync(serverTimeMs: 1_795_000_000_000)
        XCTAssertEqual(clock.createdAtMs(), 1_795_000_000_000)

        time.advance(seconds: 5)
        XCTAssertEqual(clock.createdAtMs(), 1_795_000_005_000)

        time.advance(milliseconds: 250)
        XCTAssertEqual(clock.createdAtMs(), 1_795_000_005_250)
    }

    func testAWallClockJumpAfterASyncChangesNothing() {
        let time = ActTestTime()
        let clock = time.makeClock()
        clock.sync(serverTimeMs: 1_795_000_000_000)
        time.advance(seconds: 2)

        time.wallMs += 3 * 3_600_000          // three hours forward
        XCTAssertEqual(clock.createdAtMs(), 1_795_000_002_000)
        time.wallMs = 1_000                   // and back to 1970
        XCTAssertEqual(clock.createdAtMs(), 1_795_000_002_000)
    }

    func testASyncWithAZeroServerTimeIsIgnored() {
        let time = ActTestTime()
        let clock = time.makeClock()

        clock.sync(serverTimeMs: 0)
        XCTAssertEqual(clock.createdAtMs(), time.wallMs, "no sync happened: still the wall clock")

        clock.sync(serverTimeMs: 1_795_000_000_000)
        time.advance(seconds: 2)
        clock.sync(serverTimeMs: 0)
        XCTAssertEqual(clock.createdAtMs(), 1_795_000_002_000, "a zero does not re-anchor an earlier sync")
    }

    func testALaterSyncReplacesTheEarlierOne() {
        let time = ActTestTime()
        let clock = time.makeClock()
        clock.sync(serverTimeMs: 1_795_000_000_000)
        time.advance(seconds: 10)

        clock.sync(serverTimeMs: 1_795_000_020_000)

        XCTAssertEqual(clock.createdAtMs(), 1_795_000_020_000)
        time.advance(seconds: 1)
        XCTAssertEqual(clock.createdAtMs(), 1_795_000_021_000)
    }

    func testTheTransmitWindowIsOpenAt109Point9SecondsAndClosedAt110() {
        let time = ActTestTime()
        let clock = time.makeClock()
        let tapped = clock.now()

        XCTAssertTrue(clock.isWithinWindow(since: tapped))
        time.advance(milliseconds: 109_900)
        XCTAssertTrue(clock.isWithinWindow(since: tapped), "109.9 s")
        time.advance(milliseconds: 100)
        XCTAssertFalse(clock.isWithinWindow(since: tapped), "110 s")
        time.advance(seconds: 60)
        XCTAssertFalse(clock.isWithinWindow(since: tapped))
    }

    func testTheTransmitWindowIgnoresTheWallClock() {
        let time = ActTestTime()
        let clock = time.makeClock()
        let tapped = clock.now()

        time.wallMs += 24 * 3_600_000
        time.advance(seconds: 60)
        XCTAssertTrue(clock.isWithinWindow(since: tapped), "a wall clock a day ahead does not kill it")

        time.wallMs = 0
        time.advance(seconds: 60)
        XCTAssertFalse(clock.isWithinWindow(since: tapped), "a wall clock at 1970 does not revive it")
    }

    func testTheTransmitWindowIsOneHundredAndTenSeconds() {
        XCTAssertEqual(ActClock.transmitWindow, .seconds(110))
    }

    // MARK: - ActKeyPolicy

    func testTheBiometryBoundPolicyAsksTheEnclaveForTheUsersPresence() {
        XCTAssertEqual(ActKeyPolicy.biometryBound.accessFlags, [.privateKeyUsage, .userPresence])
    }

    func testTheAppGatedPolicyLeavesTheGatingToTheActSession() {
        XCTAssertEqual(ActKeyPolicy.appGated.accessFlags, [.privateKeyUsage])
    }

    func testThisBuildMakesBiometryBoundKeys() {
        XCTAssertEqual(ActKeyPolicy.current, .biometryBound)
    }

    func testTheProductionKeyStoreKeepsItsBlobUnderTheActKeyService() {
        XCTAssertEqual(SecureEnclaveActKeyStore.service, "com.hammer.nostromo.act-key")
    }

    // MARK: - SoftwareActKeyStore

    func testACreatedKeyIsLoadableAndNamesItsPolicy() throws {
        let store = SoftwareActKeyStore()
        XCTAssertFalse(store.hasKey)
        XCTAssertNil(try store.load(context: LAContext()))

        let signer = try store.create(policy: .appGated, context: LAContext())

        XCTAssertTrue(store.hasKey)
        XCTAssertEqual(store.createdPolicy, .appGated)
        XCTAssertEqual(signer.publicKeyX963.count, 65)
        XCTAssertEqual(signer.publicKeyX963.first, 0x04)
        let loaded = try XCTUnwrap(try store.load(context: LAContext()))
        XCTAssertEqual(loaded.publicKeyX963, signer.publicKeyX963)
    }

    func testASignatureFromTheSignerVerifiesUnderItsPublicPointOverTheBytesSigned() throws {
        let store = SoftwareActKeyStore()
        let signer = try store.create(policy: .biometryBound, context: LAContext())
        let bytes = Data("nostromo-act/1\nsend\ndev\nstudio\ncody-1\nid\n1\nhash".utf8)

        let der = try signer.sign(bytes)

        let key = try P256.Signing.PublicKey(x963Representation: signer.publicKeyX963)
        let signature = try P256.Signing.ECDSASignature(derRepresentation: der)
        XCTAssertTrue(key.isValidSignature(signature, for: bytes))
        XCTAssertFalse(key.isValidSignature(signature, for: Data("other bytes".utf8)))
    }

    func testDeletingTheKeyRemovesItAndDeletingNothingIsNotAnError() throws {
        let store = SoftwareActKeyStore(key: P256.Signing.PrivateKey())
        XCTAssertTrue(store.hasKey)

        try store.delete()

        XCTAssertFalse(store.hasKey)
        XCTAssertNil(try store.load(context: LAContext()))
        XCTAssertNil(store.createdPolicy)
        XCTAssertNoThrow(try store.delete())
    }

    func testCreatingAKeyReplacesTheOldOne() throws {
        let store = SoftwareActKeyStore()
        let first = try store.create(policy: .biometryBound, context: LAContext())
        let second = try store.create(policy: .biometryBound, context: LAContext())

        XCTAssertNotEqual(first.publicKeyX963, second.publicKeyX963)
        let loaded = try XCTUnwrap(try store.load(context: LAContext()))
        XCTAssertEqual(loaded.publicKeyX963, second.publicKeyX963)
    }

    func testAKeyIdIsSixteenCharactersOfBase64urlOfTheKey() throws {
        let signer = try SoftwareActKeyStore().create(policy: .biometryBound, context: LAContext())
        let keyId = ActFingerprint.keyId(signer.publicKeyX963)

        XCTAssertEqual(keyId.count, 16)
        XCTAssertTrue(ActProof.bodyHash(signer.publicKeyX963).hasPrefix(keyId))
        let display = ActFingerprint.display(signer.publicKeyX963)
        XCTAssertEqual(display.split(separator: " ").count, 4)
        XCTAssertTrue(display.allSatisfy { $0 == " " || "0123456789ABCDEF".contains($0) })
    }
}
