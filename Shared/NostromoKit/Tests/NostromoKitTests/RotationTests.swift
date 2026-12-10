// NostromoKit — RotationTests.swift
//
// "Secure this iPhone" (T3, TL3-4/TL3-5), end to end on the device side with a scripted socket
// (`ScriptedChannelFactory`, which records every channel opened: host, port, bearer, pin):
//
// DeviceSecurer
//   * no code, no rotation; a cancelled Face ID sends nothing; the proof is there exactly when the
//     device holds Act, and it signs `nostromo-rotate/1\n{device}\n{request}\n{pin}`;
//   * the code goes only in `device_rotate_token`, after Welcome and Subscribe, on a channel pinned to
//     the operator's pin carrying the credential's current token;
//   * `device_token_rotated` is ONE Keychain write {new token, previous = old, pin, not yet secured};
//     a Keychain that refuses keeps the old token; every refusal leaves the token alone;
//     `token_not_current` is retried once; a changed key sends nothing.
// WebSocketClient after a rotation
//   * the first Welcome with the new token secures it and retires the old token for good;
//   * a new token refused before it ever worked gets exactly one retry, pinned, with the old one
//     ("Securing didn't finish"); never more;
//   * close 4002 reconnects at once with whatever token the Keychain now holds, never "not paired";
//   * a changed key keeps retrying at the longest backoff (Try now still works); plaintext refused
//     (`secureConnectionNeeded`) stops the loop.

import XCTest
import Combine
@testable import NostromoKit

private let rotOldToken = "tok_T2xkVG9rZW4tcGxhaW50ZXh0LXZhbHVl"
private let rotNewToken = "TOKEN-PLACEHOLDER-0123456789abcdefghijklmno"
private let rotCode = "123456"
private let rotHost = "192.168.1.20"
private let rotPort: UInt16 = 47101

private func rotRotated(_ requestId: String, token: String = rotNewToken) -> String {
    #"{"type":"device_token_rotated","request_id":"\#(requestId)","token":"\#(token)"}"#
}

private func rotRefused(_ requestId: String, _ reason: String) -> String {
    #"{"type":"device_admin_error","request_id":"\#(requestId)","reason":"\#(reason)"}"#
}

/// Signs with a fixed answer and records what it was asked to sign.
@MainActor
private final class FakeRotationSigner: RotationSigner {
    private(set) var signed: [Data] = []
    let answer: Data?
    init(answer: Data?) { self.answer = answer }
    func sign(_ bytes: Data) async -> Data? {
        signed.append(bytes)
        return answer
    }
}

// MARK: - DeviceSecurer

@MainActor
final class RotationSecurerTests: XCTestCase {

    private func unsecured() -> DeviceCredential {
        DeviceCredential(token: rotOldToken, deviceId: "dev_1", serverId: "srv-1", name: "Hammer's iPhone")
    }

    /// A primary that welcomes a Hello and answers the rotate request on channel `n` with
    /// `reply(n, requestId)` (nil: no answer).
    private func primary(_ reply: @escaping @Sendable (Int, String) -> String?) -> ScriptedChannelFactory {
        ScriptedChannelFactory { index, channel in
            channel.onSend = { ch, text in
                switch wireType(text) {
                case "hello":
                    ch.push(tlsWelcomeFrame)
                case "device_rotate_token":
                    let id = parseWireJSON(text)["request_id"] as? String ?? ""
                    if let answer = reply(index, id) { ch.push(answer) }
                default:
                    break
                }
            }
        }
    }

    private func makeSecurer(_ store: DeviceCredentialStore, _ factory: ScriptedChannelFactory,
                         timeout: TimeInterval = 5) -> DeviceSecurer {
        let securer = DeviceSecurer(host: rotHost, port: rotPort, credentials: store, timeout: timeout)
        securer.makeChannel = factory.make
        securer.makeRequestId = { "r1" }
        return securer
    }

    private func pin() throws -> ServerPin { try TLSFixtures.vectorPin() }

    private func rotateFrames(_ factory: ScriptedChannelFactory) -> [[String: Any]] {
        factory.allSent.filter { wireType($0) == "device_rotate_token" }.map(parseWireJSON)
    }

    // MARK: No code, no rotation

    func testWithoutAValidCodeNothingIsSignedOrOpened() async throws {
        for code in ["", "12345", "abcdef", "1234567", "12 456", "١٢٣٤٥٦"] {
            let store = RecordingCredentialStore(unsecured())
            let factory = primary { _, id in rotRotated(id) }
            let signer = FakeRotationSigner(answer: Data([1]))

            let outcome = await makeSecurer(store, factory).secure(pin: try pin(), code: code, act: signer)

            XCTAssertEqual(outcome, .nothingToSecure, "\"\(code)\"")
            XCTAssertTrue(factory.opens.isEmpty, "\"\(code)\": no channel")
            XCTAssertTrue(signer.signed.isEmpty, "\"\(code)\": no Face ID prompt")
            XCTAssertTrue(store.saves.isEmpty)
        }
    }

    func testWithoutAPairingThereIsNothingToSecure() async throws {
        let factory = primary { _, id in rotRotated(id) }
        let outcome = await makeSecurer(RecordingCredentialStore(nil), factory).secure(pin: try pin(), code: rotCode, act: nil)
        XCTAssertEqual(outcome, .nothingToSecure)
        XCTAssertTrue(factory.opens.isEmpty)
    }

    // MARK: The proof

    func testAViewOnlyDeviceSendsNoProofKey() async throws {
        let factory = primary { _, id in rotRotated(id) }
        let outcome = await makeSecurer(RecordingCredentialStore(unsecured()), factory).secure(pin: try pin(), code: rotCode, act: nil)

        XCTAssertEqual(outcome, .rotated)
        let frames = factory.allSent.filter { wireType($0) == "device_rotate_token" }
        XCTAssertEqual(frames.count, 1)
        XCTAssertNil(parseWireJSON(frames[0])["proof"], "no proof key at all")
        XCTAssertEqual(try tlsJSONObject(Data(frames[0].utf8)),
                       try tlsJSONObject(TLSFixtures.wireData("client-device-rotate-token.json")))
    }

    func testWithAnActGrantTheKeySignsExactlyTheRotateBytesAndTheProofIsItsSignature() async throws {
        let vector = try TLSFixtures.wireJSON("rotate-proof-vector.json")
        let der = try XCTUnwrap(tlsBase64URLDecoded(try TLSFixtures.string(vector, "signature_der_b64url")))
        let signer = FakeRotationSigner(answer: der)
        let factory = primary { _, id in rotRotated(id) }

        let outcome = await makeSecurer(RecordingCredentialStore(unsecured()), factory)
            .secure(pin: try pin(), code: rotCode, act: signer)

        XCTAssertEqual(outcome, .rotated)
        XCTAssertEqual(signer.signed, [tlsHexData(try TLSFixtures.string(vector, "rotate_bytes_hex"))],
                       "one prompt, over nostromo-rotate/1, the device id, the request id and the pin")
        let frame = try XCTUnwrap(factory.allSent.first { wireType($0) == "device_rotate_token" })
        XCTAssertEqual(parseWireJSON(frame)["proof"] as? String, try TLSFixtures.string(vector, "signature_der_b64url"),
                       "base64url without padding of the signer's DER")
        XCTAssertEqual(try tlsJSONObject(Data(frame.utf8)),
                       try tlsJSONObject(TLSFixtures.wireData("client-device-rotate-token-with-proof.json")))
    }

    func testTheSignedBytesNameTheRequestIdThatGoesOnTheWire() async throws {
        let signer = FakeRotationSigner(answer: Data([0x30, 0x01, 0x02]))
        let factory = primary { _, id in rotRotated(id) }
        let securer = makeSecurer(RecordingCredentialStore(unsecured()), factory)
        securer.makeRequestId = { "req-7f3a" }

        _ = await securer.secure(pin: try pin(), code: rotCode, act: signer)

        let frame = try XCTUnwrap(rotateFrames(factory).first)
        XCTAssertEqual(frame["request_id"] as? String, "req-7f3a")
        XCTAssertEqual(signer.signed, [try ActProof.rotateBytes(deviceId: "dev_1", requestId: "req-7f3a", serverPin: try pin())])
        XCTAssertEqual(frame["proof"] as? String, "MAEC", "base64url-no-pad of 30 01 02")
    }

    func testACancelledFaceIDSendsNothingAndOpensNothing() async throws {
        let store = RecordingCredentialStore(unsecured())
        let factory = primary { _, id in rotRotated(id) }
        let signer = FakeRotationSigner(answer: nil)

        let outcome = await makeSecurer(store, factory).secure(pin: try pin(), code: rotCode, act: signer)

        XCTAssertEqual(outcome, .signingCancelled)
        XCTAssertEqual(signer.signed.count, 1)
        XCTAssertTrue(factory.opens.isEmpty, "no channel before the proof exists")
        XCTAssertTrue(store.saves.isEmpty)
        XCTAssertEqual(store.load(), unsecured())
    }

    // MARK: Where the code goes

    func testTheRotateGoesAfterWelcomeAndSubscribeOnAChannelPinnedToThePinWithTheCurrentToken() async throws {
        let factory = primary { _, id in rotRotated(id) }

        let outcome = await makeSecurer(RecordingCredentialStore(unsecured()), factory).secure(pin: try pin(), code: rotCode, act: nil)

        XCTAssertEqual(outcome, .rotated)
        XCTAssertEqual(factory.opens, [.init(host: rotHost, port: rotPort, bearer: rotOldToken, pin: try pin())],
                       "one pinned channel (never pin nil), with the token the device holds now")
        XCTAssertEqual(factory.channel(0)?.sentTypes, ["hello", "subscribe", "device_rotate_token"])
    }

    func testTheCodeGoesInNoOtherFrameAndNeverWithPairOrPairCheck() async throws {
        let code = "907531"
        let factory = primary { _, id in rotRotated(id) }

        _ = await makeSecurer(RecordingCredentialStore(unsecured()), factory).secure(pin: try pin(), code: code, act: nil)

        for frame in factory.allSent where wireType(frame) != "device_rotate_token" {
            XCTAssertFalse(frame.contains(code), "the code leaked into \(frame)")
        }
        XCTAssertFalse(factory.allSent.contains { ["pair", "pair_check"].contains(wireType($0) ?? "") })
        XCTAssertFalse(factory.opens.contains { $0.bearer?.contains(code) ?? false })
        XCTAssertEqual(rotateFrames(factory).first?["code"] as? String, code)
    }

    func testWithoutAWelcomeNothingButHelloIsSent() async throws {
        let factory = ScriptedChannelFactory()   // never answers
        let outcome = await makeSecurer(RecordingCredentialStore(unsecured()), factory, timeout: 0.5)
            .secure(pin: try pin(), code: rotCode, act: nil)

        XCTAssertEqual(outcome, .unreachable)
        XCTAssertEqual(factory.allSent.map { wireType($0) }, ["hello"], "no Subscribe and no code before a Welcome")
    }

    // MARK: Saving the new token

    func testTheRotatedTokenIsSavedInOneWriteWithThePreviousTokenAndThePin() async throws {
        let store = RecordingCredentialStore(unsecured())
        let factory = primary { _, id in rotRotated(id) }

        let outcome = await makeSecurer(store, factory).secure(pin: try pin(), code: rotCode, act: nil)

        XCTAssertEqual(outcome, .rotated)
        let expected = DeviceCredential(token: rotNewToken, deviceId: "dev_1", serverId: "srv-1", name: "Hammer's iPhone",
                                        serverPin: try pin(), tokenSecured: false, previousToken: rotOldToken)
        XCTAssertEqual(store.saves.filter { $0.token == rotNewToken }.count, 1,
                       "the new token, the old one and the pin land in ONE write")
        XCTAssertEqual(store.saves.last, expected, "the last write is the rotation")
        XCTAssertEqual(store.load(), expected)
    }

    func testAKeychainThatRefusesKeepsTheOldToken() async throws {
        let store = RecordingCredentialStore(unsecured(), failSaves: true)
        let factory = primary { _, id in rotRotated(id) }

        let outcome = await makeSecurer(store, factory).secure(pin: try pin(), code: rotCode, act: nil)

        XCTAssertEqual(outcome, .notSaved)
        XCTAssertEqual(store.load()?.token, rotOldToken)
        XCTAssertNil(store.load()?.previousToken)
    }

    // MARK: Refusals

    func testEveryRefusalIsReportedAndLeavesTheTokenAlone() async throws {
        for reason in try TLSFixtures.refusalReasons() {
            let store = RecordingCredentialStore(unsecured())
            let factory = primary { _, id in rotRefused(id, reason) }

            let outcome = await makeSecurer(store, factory).secure(pin: try pin(), code: rotCode, act: nil)

            XCTAssertEqual(outcome, .refused(try XCTUnwrap(DeviceAdminRefusal(rawValue: reason))), reason)
            let after = try XCTUnwrap(store.load())
            XCTAssertEqual(after.token, rotOldToken, "\(reason): the token is unchanged")
            XCTAssertNil(after.previousToken, reason)
            XCTAssertFalse(after.tokenSecured, reason)
            XCTAssertFalse(store.saves.contains { $0.token != rotOldToken }, "\(reason): no other token was ever written")
            XCTAssertEqual(factory.opens.count, reason == "token_not_current" ? 2 : 1,
                           "\(reason): only token_not_current is tried again, once")
        }
    }

    func testTokenNotCurrentIsRetriedOnceOnAFreshChannel() async throws {
        let store = RecordingCredentialStore(unsecured())
        let factory = primary { index, id in index == 0 ? rotRefused(id, "token_not_current") : rotRotated(id) }

        let outcome = await makeSecurer(store, factory).secure(pin: try pin(), code: rotCode, act: nil)

        XCTAssertEqual(outcome, .rotated)
        XCTAssertEqual(factory.opens.count, 2)
        XCTAssertTrue(factory.channel(0)?.isCancelled ?? false, "the first channel is closed, not reused")
        XCTAssertEqual(factory.opens.map(\.pin), [try pin(), try pin()])
        XCTAssertEqual(factory.channel(1)?.sentTypes, ["hello", "subscribe", "device_rotate_token"])
    }

    // MARK: A changed key

    func testAChangedKeyIsReportedAndNothingIsSent() async throws {
        let seen = try TLSFixtures.certFingerprint(TLSFixtures.p256Other)
        let store = RecordingCredentialStore(unsecured())
        let factory = ScriptedChannelFactory { _, channel in
            // The handshake was refused: the socket never accepts a frame.
            channel.sendError = URLError(.cancelled)
            channel.failureToReport = .serverKeyChanged(seen: seen)
        }

        let outcome = await makeSecurer(store, factory).secure(pin: try pin(), code: rotCode, act: nil)

        XCTAssertEqual(outcome, .serverKeyChanged(seen: seen))
        XCTAssertTrue(factory.allSent.isEmpty, "nothing went to a server with another key")
        XCTAssertTrue(store.saves.isEmpty, "the wrong server's key is never saved")
        XCTAssertEqual(store.load(), unsecured())
    }
}

// MARK: - WebSocketClient after a rotation

@MainActor
final class RotationClientTests: XCTestCase {

    private var clients: [WebSocketClient] = []
    private var bag: [AnyCancellable] = []
    private var backoff = ControlledSleep()
    private let deadline = ControlledSleep()
    private var states: [ConnectionState] = []

    override func tearDown() async throws {
        for client in clients { client.stop() }
        backoff.releaseAll()
        deadline.releaseAll()
        clients = []; bag = []; states = []
        try await super.tearDown()
    }

    private func pin() throws -> ServerPin { try TLSFixtures.vectorPin() }

    private func credential(token: String, previous: String? = nil, pinned: Bool = true,
                            secured: Bool = false) throws -> DeviceCredential {
        let serverPin: ServerPin? = try pinned ? pin() : nil
        return DeviceCredential(token: token, deviceId: "dev_1", serverId: "srv-1", name: "Hammer's iPhone",
                                serverPin: serverPin, tokenSecured: secured, previousToken: previous)
    }

    /// Just rotated: the Keychain holds the new token and, until it works, the old one.
    private func justRotated() throws -> DeviceCredential { try credential(token: rotNewToken, previous: rotOldToken) }

    private func makeClient(_ store: RecordingCredentialStore, _ factory: ScriptedChannelFactory,
                            startUp: DeviceCredential? = nil) throws -> WebSocketClient {
        let backoff = self.backoff, deadline = self.deadline
        let initial = try startUp ?? XCTUnwrap(store.load())
        let client = WebSocketClient(host: rotHost, port: rotPort, credential: initial,
                                     credentialStore: store, probe: FakeLocalNetworkProbe(),
                                     initialBackoff: 1, maxBackoff: 30, pingInterval: 3600, handshakeTimeout: 10,
                                     sleep: { await backoff.sleep($0) },
                                     deadlineSleep: { await deadline.sleep($0) })
        client.makeChannel = factory.make
        client.$state.sink { [weak self] in self?.states.append($0) }.store(in: &bag)
        clients.append(client)
        return client
    }

    /// Channel `n` is answered by `answer(n)`: a Welcome, an Unauthorized frame, or an ending.
    private enum Answer { case welcome, unauthorizedFrame, end(ConnectionFailure), silence }

    private func makeFactory(_ answer: @escaping @Sendable (Int) -> Answer) -> ScriptedChannelFactory {
        ScriptedChannelFactory { index, channel in
            switch answer(index) {
            case .welcome: channel.push(tlsWelcomeFrame)
            case .unauthorizedFrame: channel.push(tlsUnauthorizedFrame)
            case .end(let failure): channel.end(with: failure)
            case .silence: break
            }
        }
    }

    private var everNotPaired: Bool { states.contains { if case .notPaired = $0 { return true }; return false } }

    // MARK: The new token works

    func testTheFirstWelcomeWithTheNewTokenSecuresItAndForgetsTheOldOne() async throws {
        let store = RecordingCredentialStore(try justRotated())
        let factory = makeFactory { _ in .welcome }
        let client = try makeClient(store, factory)

        client.start()
        await assertEventually("connected", timeout: 5) { client.connected }

        let after = try XCTUnwrap(store.load())
        XCTAssertEqual(after.token, rotNewToken)
        XCTAssertTrue(after.tokenSecured, "the new token worked: the device is secure")
        XCTAssertNil(after.previousToken, "the old token is forgotten")
        XCTAssertEqual(after.serverPin, try pin())
        XCTAssertTrue(after.isSecure)
        XCTAssertEqual(factory.opens, [.init(host: rotHost, port: rotPort, bearer: rotNewToken, pin: try pin())])
        XCTAssertFalse(client.securingDidNotFinish)
    }

    func testOnceTheNewTokenWorkedTheOldOneIsNeverPresentedAgainEvenIfTheKeychainStillHoldsIt() async throws {
        let store = RecordingCredentialStore(try justRotated())
        let factory = makeFactory { index in index == 0 ? .welcome : .unauthorizedFrame }
        let client = try makeClient(store, factory)
        client.start()
        await assertEventually("connected", timeout: 5) { client.connected }

        // The Keychain write that forgot the old token is lost: it is back.
        store.put(try justRotated())
        factory.channel(0)?.end(with: .transport(.networkConnectionLost))
        await assertEventually("a backoff wait", timeout: 5) { self.backoff.calls >= 1 }
        backoff.release(0)

        await assertEventually("not paired", timeout: 5) { client.state == .notPaired(reason: "unknown") }
        await observationWindow(0.3)
        XCTAssertFalse(factory.bearers.contains(rotOldToken), "a retired token is never presented: \(factory.bearers)")
        XCTAssertEqual(factory.opens.count, 2)
    }

    // MARK: The new token is refused before it ever worked

    func testANewTokenRefusedBeforeItWorkedIsRetriedOncePinnedWithTheOldOneWhichIsRestored() async throws {
        let endings: [(String, @Sendable (Int) -> Answer)] = [
            ("Unauthorized frame", { $0 == 0 ? .unauthorizedFrame : .welcome }),
            ("close 4001", { $0 == 0 ? .end(.closed(code: 4001)) : .welcome }),
        ]
        for (label, script) in endings {
            states = []
            let store = RecordingCredentialStore(try justRotated())
            let factory = makeFactory(script)
            let client = try makeClient(store, factory)

            client.start()
            await assertEventually("\(label): connected with the old token", timeout: 5) { client.connected }

            XCTAssertEqual(factory.opens.count, 2, label)
            XCTAssertEqual(factory.opens.first, .init(host: rotHost, port: rotPort, bearer: rotNewToken, pin: try pin()), label)
            XCTAssertEqual(factory.opens.last, .init(host: rotHost, port: rotPort, bearer: rotOldToken, pin: try pin()),
                           "\(label): one retry, pinned, with the previous token")
            let after = try XCTUnwrap(store.load())
            XCTAssertEqual(after.token, rotOldToken, "\(label): the old token is restored")
            XCTAssertNil(after.previousToken, label)
            XCTAssertFalse(after.tokenSecured, label)
            XCTAssertTrue(client.securingDidNotFinish, "\(label): Securing didn't finish")
            XCTAssertFalse(everNotPaired, "\(label): never not paired: \(states)")
            client.stop()
        }
    }

    func testWhenThePreviousTokenIsRefusedTooTheDeviceIsNotPairedAfterOneRetryOnly() async throws {
        let store = RecordingCredentialStore(try justRotated())
        let factory = makeFactory { _ in .unauthorizedFrame }
        let client = try makeClient(store, factory)

        client.start()
        await assertEventually("not paired", timeout: 5) { client.state == .notPaired(reason: "unknown") }
        await observationWindow(0.3)

        XCTAssertEqual(factory.bearers, [rotNewToken, rotOldToken], "one retry with the previous token, then stop")
        XCTAssertEqual(factory.opens.map(\.pin), [try pin(), try pin()])
    }

    func testAPinlessCredentialConnectsWithoutAPin() async throws {
        let store = RecordingCredentialStore(try credential(token: rotOldToken, pinned: false))
        let factory = makeFactory { _ in .welcome }
        let client = try makeClient(store, factory)

        client.start()
        await assertEventually("connected", timeout: 5) { client.connected }

        XCTAssertEqual(factory.opens, [.init(host: rotHost, port: rotPort, bearer: rotOldToken, pin: nil)])
    }

    // MARK: Close 4002: the token was replaced

    func testClose4002ReconnectsAtOnceWithTheTokenTheKeychainNowHolds() async throws {
        let tokenA = "tok_QQ-first-token-value"
        let tokenB = "tok_Qg-second-token-value"
        let store = RecordingCredentialStore(try credential(token: tokenA, secured: true))
        let factory = makeFactory { _ in .welcome }
        let client = try makeClient(store, factory)
        client.start()
        await assertEventually("connected", timeout: 5) { client.connected }

        let replaced = try credential(token: tokenB, secured: true)
        store.put(replaced)
        factory.channel(0)?.end(with: .tokenReplaced)

        await assertEventually("a second channel", timeout: 5) { factory.opens.count >= 2 }
        XCTAssertEqual(backoff.calls, 0, "no backoff before reconnecting")
        XCTAssertEqual(factory.opens[1], .init(host: rotHost, port: rotPort, bearer: tokenB, pin: try pin()),
                       "the store is read again: the current token")
        await assertEventually("connected again", timeout: 5) { client.connected }
        XCTAssertFalse(everNotPaired, "\(states)")
        XCTAssertFalse(states.contains(.unreachable), "no banner for a replaced token: \(states)")
        XCTAssertEqual(store.load(), replaced, "the credential is untouched")
        XCTAssertTrue(store.saves.isEmpty)
    }

    // MARK: The server's key changed

    func testAChangedKeyKeepsRetryingAtTheLongestBackoffAndTryNowStillWorks() async throws {
        let seen = try TLSFixtures.certFingerprint(TLSFixtures.p256Other)
        let store = RecordingCredentialStore(try credential(token: rotNewToken, secured: true))
        let factory = makeFactory { _ in .end(.serverKeyChanged(seen: seen)) }
        let client = try makeClient(store, factory)

        client.start()
        await assertEventually("serverKeyChanged", timeout: 5) { client.state == .serverKeyChanged(seen: seen) }
        await assertEventually("first wait", timeout: 5) { self.backoff.calls >= 1 }
        XCTAssertEqual(backoff.durations.first, 30, "the longest backoff, at once")

        backoff.release(0)
        await assertEventually("second attempt", timeout: 5) { factory.opens.count >= 2 }
        await assertEventually("second wait", timeout: 5) { self.backoff.calls >= 2 }
        XCTAssertEqual(backoff.durations[1], 30)

        client.retryNow()
        await assertEventually("Try now attempts at once", timeout: 5) { factory.opens.count >= 3 }

        XCTAssertTrue(factory.opens.allSatisfy { $0.pin == (try? self.pin()) }, "every attempt is pinned")
        XCTAssertFalse(everNotPaired, "\(states)")
        XCTAssertFalse(states.contains(.unreachable), "a changed key is never can't-reach: \(states)")
        XCTAssertEqual(store.load()?.token, rotNewToken, "nothing about the credential changes")
        XCTAssertEqual(store.load()?.serverPin, try pin(), "the pin is never replaced by what was seen")
    }

    // MARK: Plaintext refused

    func testPlaintextRefusedIsSecureConnectionNeededAndTheLoopStops() async throws {
        let store = RecordingCredentialStore(try credential(token: rotOldToken, pinned: false))
        let factory = makeFactory { _ in .end(.tlsRequired) }
        let client = try makeClient(store, factory)

        client.start()
        await assertEventually("secureConnectionNeeded", timeout: 5) { client.state == .secureConnectionNeeded }
        await observationWindow(0.3)

        XCTAssertEqual(factory.opens.count, 1, "no further attempts")
        XCTAssertEqual(backoff.calls, 0, "no backoff wait either: the loop stopped")
        XCTAssertFalse(everNotPaired)
        XCTAssertEqual(store.load()?.token, rotOldToken)
    }

    // MARK: With a store, only the store's credential is ever used

    /// An older, pinless copy the app had at start-up: never a stand-in for the store's credential.
    private let startUpToken = "tok_U3RhcnRVcC1wbGFpbnRleHQtY29weQ"
    private func startUpCopy() throws -> DeviceCredential { try credential(token: startUpToken, pinned: false) }

    func testAStoreThatHoldsNothingOpensNoChannelAndNeverFallsBackToTheStartUpCopy() async throws {
        let store = RecordingCredentialStore(nil)
        let factory = makeFactory { _ in .welcome }
        let client = try makeClient(store, factory, startUp: try startUpCopy())

        client.start()
        await assertEventually("the attempt failed and waits", timeout: 5) { self.backoff.calls >= 1 }
        backoff.release(0)
        await assertEventually("a second attempt failed and waits", timeout: 5) { self.backoff.calls >= 2 }

        XCTAssertTrue(factory.opens.isEmpty, "no channel without a credential from the store: \(factory.opens)")
        XCTAssertFalse(client.connected)
        XCTAssertFalse(everNotPaired, "an unreadable Keychain is not an unpairing: \(states)")
    }

    func testAStoreClearedAfterAPinnedConnectionNeverLeadsToAPinlessOpenOrTheStartUpToken() async throws {
        let pinned = try credential(token: rotNewToken, secured: true)
        let store = RecordingCredentialStore(pinned)
        let factory = makeFactory { _ in .welcome }
        let client = try makeClient(store, factory, startUp: try startUpCopy())
        client.start()
        await assertEventually("connected", timeout: 5) { client.connected }

        store.put(nil)
        factory.channel(0)?.end(with: .transport(.networkConnectionLost))
        await assertEventually("a backoff wait", timeout: 5) { self.backoff.calls >= 1 }
        backoff.release(0)
        await assertEventually("the store-less attempt failed and waits", timeout: 5) { self.backoff.calls >= 2 }
        XCTAssertEqual(factory.opens.count, 1, "nothing opened while the store held nothing")

        store.put(pinned)
        backoff.release(1)
        await assertEventually("reconnected with the store's credential", timeout: 5) { client.connected && factory.opens.count == 2 }

        XCTAssertFalse(factory.opens.contains { $0.pin == nil }, "never a pinless open: \(factory.opens)")
        XCTAssertFalse(factory.bearers.contains(startUpToken), "never the start-up token: \(factory.bearers)")
        XCTAssertEqual(factory.bearers, [rotNewToken, rotNewToken])
        XCTAssertFalse(everNotPaired, "\(states)")
    }
}
