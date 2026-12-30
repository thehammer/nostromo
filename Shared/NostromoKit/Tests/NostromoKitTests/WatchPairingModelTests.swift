// NostromoKit — WatchPairingModelTests.swift
//
// The watch's side of pairing through the iPhone. What these guard:
//   * a good answer stores exactly {device id, token, primary name} and the watch is paired; the
//     primary's addresses and port are not kept (the watch never connects);
//   * the request is exactly `pairRequest` (the allowed headers, `{code, name}`, no Authorization);
//   * every refusal is said in words, and nothing is stored;
//   * an unreachable iPhone is said so and nothing is sent;
//   * the typed path shows the primary's key first and sends NO code until the person confirms;
//   * a code the phone sent that has already expired is dropped unsent;
//   * "removed" deletes the credential;
//   * a watch with no passcode cannot keep a credential: it says so, sends nothing and stores nothing;
//   * a watch that is already paired ignores a code the phone sends;
//   * a typed code is trimmed before it is sent;
//   * the credential lives only in a this-device-only Keychain item and never prints its token;
//   * "cannot read the credential now" (a locked watch) is not "not paired": nothing is sent, stored or
//     cleared until a later read answers.

import XCTest
import Security
@testable import NostromoKit

private final class FakeWatchRelay: WatchRelaying {
    var isReachable = true
    var sendResult: Result<WatchRelayResponse, WatchRelayFailure> = .failure(.unreachable)
    var probeResult: Result<String, WatchRelayFailure> = .success("4F2A 91C3 7B10 E5D2")
    private(set) var sent: [WatchRelayRequest] = []
    private(set) var probes = 0

    func send(_ request: WatchRelayRequest) async -> Result<WatchRelayResponse, WatchRelayFailure> {
        sent.append(request)
        return sendResult
    }

    func probeServerKey() async -> Result<String, WatchRelayFailure> {
        probes += 1
        return probeResult
    }

    // Pairing never queues anything.
    func queue(_ request: WatchRelayRequest) {}
    func cancelQueued() {}
}

private final class MemoryWatchStore: WatchCredentialStoring {
    var credential: WatchCredential?
    private(set) var saves: [WatchCredential] = []
    private(set) var clears = 0
    /// Whether the watch can keep a credential at all (a passcode is set).
    var canStore = true
    /// The watch is locked: the item is there or not, but cannot be read now.
    var locked = false

    init(_ credential: WatchCredential? = nil) { self.credential = credential }

    func read() -> WatchCredentialRead {
        if locked { return .unavailable }
        return credential.map { .found($0) } ?? .notFound
    }
    func save(_ credential: WatchCredential) throws { saves.append(credential); self.credential = credential }
    func clear() { clears += 1; credential = nil }
}

@MainActor
final class WatchPairingModelTests: XCTestCase {

    private let nowMs: UInt64 = 1_733_400_000_000

    private struct Rig {
        let relay: FakeWatchRelay
        let store: MemoryWatchStore
        let model: WatchPairingModel
    }

    private func makeRig(stored: WatchCredential? = nil, locked: Bool = false) -> Rig {
        let relay = FakeWatchRelay()
        let store = MemoryWatchStore(stored)
        store.locked = locked
        let now = nowMs
        let model = WatchPairingModel(relay: relay, store: store, nowMs: { now })
        return Rig(relay: relay, store: store, model: model)
    }

    private func goldenPairBody(from filePath: String = #filePath) throws -> Data {
        var url = URL(fileURLWithPath: filePath)
        for _ in 0..<5 { url.deleteLastPathComponent() }
        url = url.appendingPathComponent("tests/fixtures/watch/http-pair-response.json")
        guard FileManager.default.fileExists(atPath: url.path) else {
            XCTFail("fixture not found at \(url.path)")
            throw ActFixtureError.missing
        }
        return try Data(contentsOf: url)
    }

    private func answer(_ rig: Rig, status: Int, body: Data = Data()) {
        rig.relay.sendResult = .success(WatchRelayResponse(status: status, body: body))
    }

    private func assertNothingStored(_ rig: Rig, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertTrue(rig.store.saves.isEmpty, "nothing is stored", file: file, line: line)
        XCTAssertNil(rig.store.load(), file: file, line: line)
    }

    // MARK: - The request

    func testThePairRequestIsThePhonesOneAllowedRequestWithTheCodeAndTheWatchsName() throws {
        let request = WatchPairingModel.pairRequest(code: "483920")

        XCTAssertEqual(request.method, "POST")
        XCTAssertEqual(request.path, "/v1/watch/pair")
        XCTAssertEqual(request.headers, ["Content-Type": "application/json", "Accept": "application/json"])
        let body = try XCTUnwrap(JSONSerialization.jsonObject(with: request.body) as? [String: Any])
        XCTAssertEqual(Set(body.keys), ["code", "name"])
        XCTAssertEqual(body["code"] as? String, "483920")
        XCTAssertEqual(body["name"] as? String, "Apple Watch")
        XCTAssertNoThrow(try WatchRelay.validate(request), "the phone would relay it")
    }

    func testThePairRequestBodyIsByteIdenticalEveryTime() {
        let first = WatchPairingModel.pairRequest(code: "483920").body
        XCTAssertFalse(first.isEmpty)
        for _ in 0..<200 {
            XCTAssertEqual(WatchPairingModel.pairRequest(code: "483920").body, first)
        }
    }

    // MARK: - A good answer

    func testAGoodAnswerStoresTheDeviceIdTheTokenAndThePrimarysNameAndPairsTheWatch() async throws {
        let rig = makeRig()
        answer(rig, status: 200, body: try goldenPairBody())

        await rig.model.receivedPhonePairing(code: "483920", expiresAtMs: nowMs + 60_000)

        XCTAssertEqual(rig.model.state, .paired(primaryName: "Tokyo"))
        XCTAssertNil(rig.model.message)
        XCTAssertEqual(rig.store.saves, [WatchCredential(deviceId: "dev_0123456789ab",
                                                         token: "TOKEN-PLACEHOLDER-NOT-A-CREDENTIAL",
                                                         primaryName: "Tokyo")])
        XCTAssertEqual(rig.relay.sent, [WatchPairingModel.pairRequest(code: "483920")])
        XCTAssertNil(rig.relay.sent.first?.headers["Authorization"])
    }

    func testThePrimarysAddressesAreNotKeptBecauseTheWatchNeverConnects() async throws {
        let rig = makeRig()
        answer(rig, status: 200, body: try goldenPairBody())

        await rig.model.receivedPhonePairing(code: "483920", expiresAtMs: nowMs + 60_000)

        let stored = try XCTUnwrap(rig.store.saves.first)
        let text = String(decoding: try JSONEncoder().encode(stored), as: UTF8.self)
        XCTAssertFalse(text.contains("tokyo.example"))
        XCTAssertFalse(text.contains("192.168.1.20"))
        XCTAssertFalse(text.contains("47101"))
    }

    func testAWatchWithAStoredCredentialStartsPaired() {
        let rig = makeRig(stored: WatchCredential(deviceId: "d", token: "t", primaryName: "Tokyo"))

        XCTAssertEqual(rig.model.state, .paired(primaryName: "Tokyo"))
    }

    func testAWatchWithNoCredentialStartsNotPaired() {
        XCTAssertEqual(makeRig().model.state, .notPaired)
    }

    // MARK: - Refusals

    func testEachRefusalIsSaidInWordsAndNothingIsStored() async throws {
        let cases: [(Int, String)] = [
            (410, WatchPairingCopy.expired), (400, WatchPairingCopy.wrongCode),
            (429, WatchPairingCopy.tooManyTries), (500, WatchPairingCopy.cantReachNostromo),
            (404, WatchPairingCopy.cantReachNostromo),
        ]
        for (status, line) in cases {
            let rig = makeRig()
            answer(rig, status: status)

            await rig.model.receivedPhonePairing(code: "483920", expiresAtMs: nowMs + 60_000)

            XCTAssertEqual(rig.model.message, line, "status \(status)")
            XCTAssertEqual(rig.model.state, .notPaired, "status \(status)")
            assertNothingStored(rig)
        }
    }

    func testAnOkAnswerThatIsNotAPairingIsTreatedAsCantReach() async {
        let rig = makeRig()
        answer(rig, status: 200, body: Data(#"{"hello":"world"}"#.utf8))

        await rig.model.receivedPhonePairing(code: "483920", expiresAtMs: nowMs + 60_000)

        XCTAssertEqual(rig.model.message, WatchPairingCopy.cantReachNostromo)
        XCTAssertEqual(rig.model.state, .notPaired)
        assertNothingStored(rig)
    }

    func testAPhoneThatCouldNotReachThePrimaryIsSaidAsCantReachNostromo() async {
        for failure in [WatchRelayFailure.unreachable, .keyChanged, .notPaired, .refused] {
            let rig = makeRig()
            rig.relay.sendResult = .failure(failure)

            await rig.model.receivedPhonePairing(code: "483920", expiresAtMs: nowMs + 60_000)

            XCTAssertEqual(rig.model.message, WatchPairingCopy.cantReachNostromo, "\(failure)")
            XCTAssertEqual(rig.model.state, .notPaired)
            assertNothingStored(rig)
        }
    }

    func testAPhoneTheWatchCannotReachIsSaidSoAndNothingIsStored() async {
        let rig = makeRig()
        rig.relay.sendResult = .failure(.phoneUnreachable)

        await rig.model.receivedPhonePairing(code: "483920", expiresAtMs: nowMs + 60_000)

        XCTAssertEqual(rig.model.message, WatchPairingCopy.phoneNotReachable)
        XCTAssertEqual(rig.model.state, .notPaired)
        assertNothingStored(rig)
    }

    func testWhenTheIPhoneIsNotReachableNothingIsSentOrStored() async {
        let rig = makeRig()
        rig.relay.isReachable = false

        await rig.model.receivedPhonePairing(code: "483920", expiresAtMs: nowMs + 60_000)

        XCTAssertEqual(rig.model.message?.hasPrefix("iPhone not reachable"), true)
        XCTAssertTrue(rig.relay.sent.isEmpty)
        XCTAssertEqual(rig.model.state, .notPaired)
        assertNothingStored(rig)
    }

    func testACodeThePhoneSentThatHasExpiredIsDroppedUnsent() async {
        let rig = makeRig()

        await rig.model.receivedPhonePairing(code: "483920", expiresAtMs: nowMs)

        XCTAssertEqual(rig.model.message, WatchPairingCopy.expired)
        XCTAssertTrue(rig.relay.sent.isEmpty, "an expired code is never sent")
        XCTAssertEqual(rig.model.state, .notPaired)
        assertNothingStored(rig)
    }

    // MARK: - No passcode on the watch

    func testAWatchWithoutAPasscodeSaysSoAndSendsAndStoresNothingWhenThePhoneSendsACode() async throws {
        let rig = makeRig()
        rig.store.canStore = false
        answer(rig, status: 200, body: try goldenPairBody())

        await rig.model.receivedPhonePairing(code: "483920", expiresAtMs: nowMs + 60_000)

        XCTAssertEqual(rig.model.message, WatchPairingCopy.needsPasscode)
        XCTAssertEqual(rig.model.state, .notPaired)
        XCTAssertTrue(rig.relay.sent.isEmpty, "the code is not spent on a watch that cannot keep the credential")
        assertNothingStored(rig)
    }

    func testAWatchWithoutAPasscodeDoesNotEvenReadThePrimarysKeyForATypedCode() async {
        let rig = makeRig()
        rig.store.canStore = false

        await rig.model.checkServerKey()

        XCTAssertEqual(rig.relay.probes, 0)
        XCTAssertEqual(rig.model.state, .notPaired)
        XCTAssertEqual(rig.model.message, WatchPairingCopy.needsPasscode)
        XCTAssertTrue(rig.relay.sent.isEmpty)
        assertNothingStored(rig)
    }

    func testTheNeedsPasscodeLineIsWordsAndReadsDifferentlyFromTheOthers() {
        let others = [WatchPairingCopy.expired, WatchPairingCopy.wrongCode, WatchPairingCopy.tooManyTries,
                      WatchPairingCopy.cantReachNostromo, WatchPairingCopy.phoneNotReachable,
                      WatchPairingCopy.phoneNotReachableToPair, WatchPairingCopy.removed]
        XCTAssertFalse(WatchPairingCopy.needsPasscode.isEmpty)
        XCTAssertFalse(others.contains(WatchPairingCopy.needsPasscode))
    }

    // MARK: - Already paired

    func testAWatchThatIsAlreadyPairedIgnoresACodeThePhoneSends() async throws {
        let original = WatchCredential(deviceId: "dev_original", token: "ORIGINAL", primaryName: "Tokyo")
        let rig = makeRig(stored: original)
        answer(rig, status: 200, body: try goldenPairBody())

        await rig.model.receivedPhonePairing(code: "483920", expiresAtMs: nowMs + 60_000)

        XCTAssertTrue(rig.relay.sent.isEmpty, "a paired watch does not spend a second code")
        XCTAssertEqual(rig.store.load(), original)
        XCTAssertTrue(rig.store.saves.isEmpty)
        XCTAssertEqual(rig.model.state, .paired(primaryName: "Tokyo"))
    }

    // MARK: - The typed path

    func testTypingACodeShowsThePrimarysKeyAndSendsNoCodeUntilConfirmed() async throws {
        let rig = makeRig()

        await rig.model.checkServerKey()

        XCTAssertEqual(rig.model.state, .compareKey(fingerprint: "4F2A 91C3 7B10 E5D2"))
        XCTAssertEqual(rig.relay.probes, 1)
        XCTAssertTrue(rig.relay.sent.isEmpty, "no request, so no code, before the person has compared the key")

        answer(rig, status: 200, body: try goldenPairBody())
        await rig.model.confirmKeyAndPair(code: "483920")

        XCTAssertEqual(rig.relay.sent, [WatchPairingModel.pairRequest(code: "483920")])
        XCTAssertEqual(rig.model.state, .paired(primaryName: "Tokyo"))
        XCTAssertEqual(rig.store.saves.count, 1)
    }

    func testATypedCodeIsTrimmedOfSpacesAndNewlinesBeforeItIsSent() async throws {
        let rig = makeRig()
        await rig.model.checkServerKey()
        answer(rig, status: 200, body: try goldenPairBody())

        await rig.model.confirmKeyAndPair(code: "  ABCD-1234 \n")

        XCTAssertEqual(rig.relay.sent.count, 1)
        let request = try XCTUnwrap(rig.relay.sent.first)
        let body = try XCTUnwrap(JSONSerialization.jsonObject(with: request.body) as? [String: Any])
        XCTAssertEqual(body["code"] as? String, "ABCD-1234")
        XCTAssertEqual(rig.model.state, .paired(primaryName: "Tokyo"))
    }

    func testConfirmingWithoutHavingSeenTheKeyDoesNothing() async {
        let rig = makeRig()

        await rig.model.confirmKeyAndPair(code: "483920")

        XCTAssertTrue(rig.relay.sent.isEmpty)
        XCTAssertEqual(rig.model.state, .notPaired)
        assertNothingStored(rig)
    }

    func testCancellingTheKeyCheckSendsNothingAndGoesBack() async {
        let rig = makeRig()
        await rig.model.checkServerKey()

        rig.model.cancel()

        XCTAssertEqual(rig.model.state, .notPaired)
        XCTAssertTrue(rig.relay.sent.isEmpty)
        await rig.model.confirmKeyAndPair(code: "483920")
        XCTAssertTrue(rig.relay.sent.isEmpty, "a cancelled key check cannot be confirmed afterwards")
    }

    func testTheKeyCheckWithAnUnreachableIPhoneSaysSoAndSendsNothing() async {
        let rig = makeRig()
        rig.relay.isReachable = false

        await rig.model.checkServerKey()

        XCTAssertEqual(rig.model.state, .notPaired)
        XCTAssertEqual(rig.model.message?.hasPrefix("iPhone not reachable"), true)
        XCTAssertTrue(rig.relay.sent.isEmpty)
    }

    func testTheKeyCheckFailingSaysWhyAndNeverSendsACode() async {
        let rig = makeRig()
        rig.relay.probeResult = .failure(.phoneUnreachable)
        await rig.model.checkServerKey()
        XCTAssertEqual(rig.model.state, .notPaired)
        XCTAssertEqual(rig.model.message?.hasPrefix("iPhone not reachable"), true)

        rig.relay.probeResult = .failure(.notPaired)
        await rig.model.checkServerKey()
        XCTAssertEqual(rig.model.state, .notPaired)
        XCTAssertEqual(rig.model.message, WatchPairingCopy.cantReachNostromo)

        XCTAssertTrue(rig.relay.sent.isEmpty)
    }

    func testTheTypedPathSaysThePhoneIsUnreachableWhenItWentAwayAfterTheKeyWasShown() async {
        let rig = makeRig()
        await rig.model.checkServerKey()
        rig.relay.isReachable = false

        await rig.model.confirmKeyAndPair(code: "483920")

        XCTAssertEqual(rig.model.message?.hasPrefix("iPhone not reachable"), true)
        XCTAssertTrue(rig.relay.sent.isEmpty)
        assertNothingStored(rig)
    }

    // MARK: - Removed

    func testBeingRemovedDeletesTheCredentialAndSaysSo() {
        let rig = makeRig(stored: WatchCredential(deviceId: "d", token: "t", primaryName: "Tokyo"))

        rig.model.removed()

        XCTAssertEqual(rig.model.state, .removed)
        XCTAssertNil(rig.store.load())
        XCTAssertGreaterThanOrEqual(rig.store.clears, 1)
    }

    func testAcknowledgingBeingRemovedGoesBackToNotPaired() {
        let rig = makeRig(stored: WatchCredential(deviceId: "d", token: "t", primaryName: "Tokyo"))
        rig.model.removed()

        rig.model.acknowledgeRemoved()

        XCTAssertEqual(rig.model.state, .notPaired)
    }

    // MARK: - The credential

    func testTheCredentialDescriptionNeverContainsTheToken() {
        let credential = WatchCredential(deviceId: "dev_1", token: "SECRET-TOKEN-VALUE", primaryName: "Tokyo")

        XCTAssertFalse(credential.description.contains("SECRET-TOKEN-VALUE"))
        XCTAssertFalse("\(credential)".contains("SECRET-TOKEN-VALUE"))
        XCTAssertFalse(String(describing: credential).contains("SECRET-TOKEN-VALUE"))
    }

    func testTheKeychainItemIsThisDeviceOnlyAndNotSynchronizable() throws {
        let query = KeychainWatchCredentialStore(passcodeSet: { true }).addQuery(for: Data("x".utf8))

        XCTAssertEqual(query[kSecClass as String] as? String, kSecClassGenericPassword as String)
        XCTAssertEqual(query[kSecAttrAccessible as String] as? String,
                       kSecAttrAccessibleWhenPasscodeSetThisDeviceOnly as String)
        let sync = query[kSecAttrSynchronizable as String]
        XCTAssertTrue(sync == nil || (sync as? Bool) == false, "never synced to iCloud")
        XCTAssertEqual(query[kSecValueData as String] as? Data, Data("x".utf8))
    }

    // MARK: - A credential that cannot be read now

    private let kept = WatchCredential(deviceId: "dev_original", token: "ORIGINAL", primaryName: "Tokyo")

    private func assertUntouched(_ rig: Rig, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertTrue(rig.relay.sent.isEmpty, "nothing is sent", file: file, line: line)
        XCTAssertTrue(rig.store.saves.isEmpty, "nothing is stored", file: file, line: line)
        XCTAssertEqual(rig.store.clears, 0, "nothing is cleared", file: file, line: line)
    }

    func testAWatchThatCannotReadItsCredentialDoesNotSayItIsNotPaired() {
        XCTAssertEqual(makeRig(stored: kept, locked: true).model.state, .unknown)
        XCTAssertEqual(makeRig(locked: true).model.state, .unknown)
    }

    func testReadingAgainOnceUnlockedFindsThePairing() {
        let rig = makeRig(stored: kept, locked: true)

        rig.model.reread()
        XCTAssertEqual(rig.model.state, .unknown, "still locked")

        rig.store.locked = false
        rig.model.reread()

        XCTAssertEqual(rig.model.state, .paired(primaryName: "Tokyo"))
        assertUntouched(rig)
    }

    func testReadingAgainOnceUnlockedWithNothingStoredIsNotPaired() {
        let rig = makeRig(locked: true)
        rig.store.locked = false

        rig.model.reread()

        XCTAssertEqual(rig.model.state, .notPaired)
    }

    func testReadingAgainChangesNothingOnceTheAnswerIsKnown() {
        let paired = makeRig(stored: kept)
        paired.store.locked = true
        paired.model.reread()
        XCTAssertEqual(paired.model.state, .paired(primaryName: "Tokyo"), "a lock does not unpair")

        let removed = makeRig(stored: kept)
        removed.model.removed()
        removed.model.reread()
        XCTAssertEqual(removed.model.state, .removed, "the removed notice stays until acknowledged")
    }

    func testAPhoneCodeArrivingWhileLockedSendsAndStoresNothing() async throws {
        let rig = makeRig(stored: kept, locked: true)
        answer(rig, status: 200, body: try goldenPairBody())

        await rig.model.receivedPhonePairing(code: "483920", expiresAtMs: nowMs + 60_000)

        XCTAssertEqual(rig.model.state, .unknown)
        assertUntouched(rig)
    }

    func testAPhoneCodeArrivingAfterUnlockFindsThePairingBeforeSpendingTheCode() async throws {
        let rig = makeRig(stored: kept, locked: true)
        answer(rig, status: 200, body: try goldenPairBody())
        rig.store.locked = false

        await rig.model.receivedPhonePairing(code: "483920", expiresAtMs: nowMs + 60_000)

        XCTAssertEqual(rig.model.state, .paired(primaryName: "Tokyo"))
        XCTAssertEqual(rig.store.load(), kept, "no second device")
        assertUntouched(rig)
    }

    func testAPhoneCodeArrivingAfterUnlockPairsAWatchThatTurnsOutNotToBePaired() async throws {
        let rig = makeRig(locked: true)
        answer(rig, status: 200, body: try goldenPairBody())
        rig.store.locked = false

        await rig.model.receivedPhonePairing(code: "483920", expiresAtMs: nowMs + 60_000)

        XCTAssertEqual(rig.model.state, .paired(primaryName: "Tokyo"))
        XCTAssertEqual(rig.store.saves.count, 1)
    }

    func testAskingForThePrimarysKeyWhileTheCredentialCannotBeReadDoesNothing() async {
        let rig = makeRig(stored: kept, locked: true)

        await rig.model.checkServerKey()

        XCTAssertEqual(rig.relay.probes, 0)
        XCTAssertEqual(rig.model.state, .unknown)
        XCTAssertNil(rig.model.message)
        assertUntouched(rig)
    }

    // MARK: - What the Keychain's answer means

    func testAStoredItemThatReadsIsFound() throws {
        let data = try JSONEncoder().encode(kept)

        XCTAssertEqual(KeychainWatchCredentialStore.result(status: errSecSuccess, item: data), .found(kept))
    }

    func testOnlyAMissingItemOrACorruptOneIsNotFound() {
        XCTAssertEqual(KeychainWatchCredentialStore.result(status: errSecItemNotFound, item: nil), .notFound)
        XCTAssertEqual(KeychainWatchCredentialStore.result(status: errSecSuccess, item: Data("junk".utf8)),
                       .notFound, "a corrupt item never recovers")
    }

    func testEveryOtherKeychainAnswerMeansItCannotBeReadNow() {
        for status in [errSecInteractionNotAllowed, errSecAuthFailed, errSecNotAvailable, errSecParam,
                       errSecMissingEntitlement] {
            XCTAssertEqual(KeychainWatchCredentialStore.result(status: status, item: nil), .unavailable,
                           "status \(status)")
        }
    }

    // MARK: - Words

    func testTheWordsOnTheWatchAreWordsNotWireCodes() {
        let lines = [WatchPairingCopy.expired, WatchPairingCopy.wrongCode, WatchPairingCopy.tooManyTries,
                     WatchPairingCopy.cantReachNostromo, WatchPairingCopy.phoneNotReachable,
                     WatchPairingCopy.phoneNotReachableToPair, WatchPairingCopy.removed]
        XCTAssertEqual(WatchPairingCopy.expired, "That code has expired")
        XCTAssertEqual(WatchPairingCopy.wrongCode, "That code is not right")
        XCTAssertEqual(WatchPairingCopy.tooManyTries, "Too many tries: get a new code")
        XCTAssertEqual(WatchPairingCopy.cantReachNostromo, "Can't reach Nostromo")
        XCTAssertEqual(Set(lines).count, lines.count, "every refusal reads differently")
    }
}
