// NostromoKit — PairingFlowModelTests.swift
//
// The pairing flow as a state machine (W11-17/18/19; PRD D1, D4, D6). A scripted fake server and a
// fake set of side effects write into ONE ordered log, so the tests can assert not only what was
// called but in what order (content is wiped before Pair; the old server is told to forget us after).
//
// What is guarded:
//   D4  the code is checked before the confirmation, and a failed check never shows a confirmation
//       and never reaches `Pair`;
//   D6  with a stored credential the second check carries an HMAC proof (never the token or its
//       hash), on the same socket the Pair later uses; "same server" replaces, anything else wipes
//       first and then asks the old server to forget the device;
//   a failed Pair leaves the old credential in place and brings the old client back.

import XCTest
import Combine
import CryptoKit
@testable import NostromoKit

// MARK: - Fakes

@MainActor
private final class EventLog {
    private(set) var events: [String] = []
    func add(_ event: String) { events.append(event) }
    func count(_ prefix: String) -> Int { events.filter { $0.hasPrefix(prefix) }.count }
}

@MainActor
private final class FakePairingServer: PairingServer {
    struct CheckCall: Equatable { let code: String; let proof: String? }
    struct PairCall: Equatable { let code: String; let name: String; let kind: DeviceKindWire; let replace: Bool }

    private let log: EventLog
    var isOpen = true
    /// One entry per `check`, consumed in order; the last one repeats.
    var checkScript: [Result<PairOffer, Error>]
    var pairResult: Result<PairedResult, Error>
    private(set) var checkCalls: [CheckCall] = []
    private(set) var pairCalls: [PairCall] = []
    private(set) var closeCount = 0

    init(log: EventLog, checks: [Result<PairOffer, Error>], pair: Result<PairedResult, Error>) {
        self.log = log
        self.checkScript = checks
        self.pairResult = pair
    }

    func check(code: String, proof: String?) async throws -> PairOffer {
        log.add("server.check(proof: \(proof == nil ? "no" : "yes"))")
        checkCalls.append(CheckCall(code: code, proof: proof))
        let index = min(checkCalls.count - 1, checkScript.count - 1)
        return try checkScript[index].get()
    }

    func pair(code: String, name: String, kind: DeviceKindWire, replace: Bool) async throws -> PairedResult {
        log.add("server.pair(replace: \(replace))")
        pairCalls.append(PairCall(code: code, name: name, kind: kind, replace: replace))
        return try pairResult.get()
    }

    func close() {
        closeCount += 1
        log.add("server.close")
    }
}

@MainActor
private final class FakePairingEffects: PairingSideEffects {
    private let log: EventLog
    var currentServer: (address: String, port: UInt16)?
    private(set) var unpaired: [(address: String, port: UInt16, credential: DeviceCredential)] = []
    private(set) var didPairCalls: [(credential: DeviceCredential, address: String, port: UInt16)] = []
    var rotationSigner: RotationSigner?
    private(set) var didSecureCalls: [(address: String, port: UInt16)] = []

    init(log: EventLog, currentServer: (address: String, port: UInt16)? = nil) {
        self.log = log
        self.currentServer = currentServer
    }

    func didSecure(address: String, port: UInt16) {
        log.add("effects.didSecure(\(address):\(port))")
        didSecureCalls.append((address, port))
    }

    func stopCurrentClient() { log.add("effects.stopCurrentClient") }
    func restartCurrentClient() { log.add("effects.restartCurrentClient") }
    func wipeContent() { log.add("effects.wipeContent") }
    func unpairFromOldServer(address: String, port: UInt16, credential: DeviceCredential) async {
        log.add("effects.unpairFromOldServer(\(address):\(port))")
        unpaired.append((address, port, credential))
    }
    func didPair(_ credential: DeviceCredential, address: String, port: UInt16) {
        log.add("effects.didPair")
        didPairCalls.append((credential, address, port))
    }
}

/// Reads a "server key": answers what the test set and records who it was asked about.
private final class FakeKeyProbe: ServerKeyProbing, @unchecked Sendable {
    private let lock = NSLock()
    private let answer: Result<ServerPin, ProbeFailure>
    private var _calls: [(host: String, port: UInt16)] = []

    init(_ answer: Result<ServerPin, ProbeFailure>) { self.answer = answer }

    var calls: [(host: String, port: UInt16)] { lock.lock(); defer { lock.unlock() }; return _calls }

    func probe(host: String, port: UInt16) async -> Result<ServerPin, ProbeFailure> {
        lock.withLock { _calls.append((host, port)) }
        return answer
    }
}

/// Secures (or not) with a scripted outcome; records where it was made and what it was asked.
@MainActor
private final class FakeSecurer: DeviceSecuring {
    struct Call { let pin: ServerPin; let code: String; let act: RotationSigner? }
    private let log: EventLog
    var outcome: SecureOutcome
    private(set) var made: [(address: String, port: UInt16)] = []
    private(set) var calls: [Call] = []

    init(log: EventLog, outcome: SecureOutcome) {
        self.log = log
        self.outcome = outcome
    }

    func make(_ address: String, _ port: UInt16) -> DeviceSecuring {
        made.append((address, port))
        return self
    }

    func secure(pin: ServerPin, code: String, act: RotationSigner?) async -> SecureOutcome {
        log.add("securer.secure")
        calls.append(Call(pin: pin, code: code, act: act))
        return outcome
    }
}

@MainActor
private final class FlowSigner: RotationSigner {
    func sign(_ bytes: Data) async -> Data? { Data([1]) }
}

/// A store whose Keychain refuses to save.
private final class FailingCredentialStore: DeviceCredentialStore {
    private var credential: DeviceCredential?
    init(_ credential: DeviceCredential? = nil) { self.credential = credential }
    func load() -> DeviceCredential? { credential }
    func save(_ credential: DeviceCredential) throws { throw DeviceCredentialError(status: -25299) }
    func clear() throws { credential = nil }
    func retire(token: String) throws { throw DeviceCredentialError(status: -25299) }
    func isRetired(token: String) -> Bool { false }
}

/// A scripted pairing socket that records every frame the client really sends (the real
/// `PairingClient` runs over it): a hostile server that claims to know every device.
private final class RecordingChannel: DeviceChannel, @unchecked Sendable {
    private let lock = NSLock()
    private var queue: [Data] = []
    private var _sent: [String] = []
    let host: String
    let pin: ServerPin?
    let bearer: String?

    init(host: String, pin: ServerPin?, bearer: String?) { self.host = host; self.pin = pin; self.bearer = bearer }

    var sent: [String] { lock.withLock { _sent } }

    func resume() {}
    func send(_ data: Data) async throws {
        let text = String(decoding: data, as: UTF8.self)
        let reply: String
        if text.contains("\"pair_check\"") {
            reply = #"{"type":"pair_offer","name_hint":"Hostile Mac","server_id":"srv-evil","challenge":"chal-evil","knows_device":true}"#
        } else {
            reply = #"{"type":"paired","device_id":"dev-new","token":"new-token-VmVyeU5ldw","name":"Paired Name","server_id":"srv-evil","replaced":false}"#
        }
        lock.withLock { _sent.append(text); queue.append(Data(reply.utf8)) }
    }
    func receive() async throws -> Data {
        try lock.withLock { () -> Data in
            guard !queue.isEmpty else { throw URLError(.timedOut) }
            return queue.removeFirst()
        }
    }
    func sendPing() async throws {}
    func cancel() {}
    func failure(for error: Error) -> ConnectionFailure { .transport(.timedOut) }
}

private final class WireRecorder: @unchecked Sendable {
    private let lock = NSLock()
    private var _channels: [RecordingChannel] = []
    var channels: [RecordingChannel] { lock.withLock { _channels } }
    var frames: [String] { channels.flatMap(\.sent) }
    func make(_ host: String, _ port: UInt16, _ bearer: String?, _ pin: ServerPin?) throws -> DeviceChannel {
        let channel = RecordingChannel(host: host, pin: pin, bearer: bearer)
        lock.withLock { _channels.append(channel) }
        return channel
    }
}

// MARK: - Real requests under the connections

/// A request as it would leave the phone: its URL and every header field.
private struct RecordedRequest {
    let url: String
    let headers: [String: String]
    /// `request.value(forHTTPHeaderField: "Authorization")`.
    let authorization: String?

    init(_ request: URLRequest) {
        url = request.url?.absoluteString ?? ""
        headers = request.allHTTPHeaderFields ?? [:]
        authorization = request.value(forHTTPHeaderField: "Authorization")
    }

    /// Whether any header field is an Authorization header, however it is spelled.
    var hasAuthorization: Bool {
        authorization != nil || headers.keys.contains { $0.lowercased() == "authorization" }
    }

    /// Everywhere a secret could ride except the Authorization header's value: the URL, every header name
    /// and every other header's value.
    var textsExceptAuthorizationValue: [String] {
        [url] + headers.filter { $0.key.lowercased() != "authorization" }.flatMap { [$0.key, $0.value] }
    }

    /// Everywhere a secret could ride.
    var allTexts: [String] { [url] + headers.flatMap { [$0.key, $0.value] } }
}

/// The securer's connection: a REAL `WebSocketChannel` is built (never resumed, so nothing touches the
/// network) and its upgrade request recorded; the frames are answered like a primary would: Hello with
/// a Welcome, `device_rotate_token` with `device_token_rotated`.
private final class RealRequestChannel: DeviceChannel, @unchecked Sendable {
    private let lock = NSLock()
    private var queue: [Data] = []
    private var _sent: [String] = []
    private let real: WebSocketChannel
    let host: String
    let port: UInt16
    let bearer: String?
    let pin: ServerPin?
    /// The upgrade request the real channel would send.
    let request: RecordedRequest?

    init(host: String, port: UInt16, bearer: String?, pin: ServerPin?) throws {
        let real = try WebSocketChannel(host: host, port: port, bearer: bearer, pin: pin)
        self.real = real
        self.host = host
        self.port = port
        self.bearer = bearer
        self.pin = pin
        self.request = real.request.map { RecordedRequest($0) }
    }

    var sent: [String] { lock.withLock { _sent } }

    func resume() {}

    func send(_ data: Data) async throws {
        let text = String(decoding: data, as: UTF8.self)
        var replies: [String] = []
        switch wireType(text) {
        case "hello":
            replies = [tlsWelcomeFrame]
        case "device_rotate_token":
            let requestId = parseWireJSON(text)["request_id"] as? String ?? ""
            replies = [#"{"type":"device_token_rotated","request_id":"\#(requestId)","token":"TOKEN-PLACEHOLDER-0123456789abcdefghijklmno"}"#]
        default:
            break
        }
        lock.withLock {
            _sent.append(text)
            queue.append(contentsOf: replies.map { Data($0.utf8) })
        }
    }

    func receive() async throws -> Data {
        try lock.withLock { () -> Data in
            guard !queue.isEmpty else { throw URLError(.timedOut) }
            return queue.removeFirst()
        }
    }

    func sendPing() async throws {}
    func cancel() { real.cancel() }
    func failure(for error: Error) -> ConnectionFailure { .transport(.timedOut) }
}

private final class SecurerWire: @unchecked Sendable {
    private let lock = NSLock()
    private var _channels: [RealRequestChannel] = []
    var channels: [RealRequestChannel] { lock.withLock { _channels } }
    var frames: [String] { channels.flatMap(\.sent) }
    func make(_ host: String, _ port: UInt16, _ bearer: String?, _ pin: ServerPin?) throws -> DeviceChannel {
        let channel = try RealRequestChannel(host: host, port: port, bearer: bearer, pin: pin)
        lock.withLock { _channels.append(channel) }
        return channel
    }
}

/// What the key probe's real session sent (the requests its URLProtocol saw) and what its
/// configuration carried (`httpAdditionalHeaders`).
private final class ProbeRequests: @unchecked Sendable {
    private let lock = NSLock()
    private var _requests: [RecordedRequest] = []
    private var _configurationHeaders: [[String: String]] = []

    var requests: [RecordedRequest] { lock.withLock { _requests } }
    var configurationHeaders: [[String: String]] { lock.withLock { _configurationHeaders } }

    func record(_ request: URLRequest) { lock.withLock { _requests.append(RecordedRequest(request)) } }

    func record(configurationHeaders headers: [AnyHashable: Any]?) {
        var flat: [String: String] = [:]
        for (key, value) in headers ?? [:] { flat["\(key)"] = "\(value)" }
        lock.withLock { _configurationHeaders.append(flat) }
    }

    func reset() {
        lock.withLock {
            _requests = []
            _configurationHeaders = []
        }
    }
}

/// Answers every request the probe's session makes by failing it, so nothing reaches a socket.
private final class RecordingProbeProtocol: URLProtocol {
    static let store = ProbeRequests()

    override class func canInit(with request: URLRequest) -> Bool { true }
    override class func canonicalRequest(for request: URLRequest) -> URLRequest { request }
    override func startLoading() {
        RecordingProbeProtocol.store.record(request)
        client?.urlProtocol(self, didFailWithError: URLError(.secureConnectionFailed))
    }
    override func stopLoading() {}
}

/// Runs the REAL `ServerKeyProbe` (its request goes to `RecordingProbeProtocol`, not the network), then
/// answers with the scripted key so the typed flow can go on.
private struct RealProbeThenScriptedKey: ServerKeyProbing {
    let real: ServerKeyProbe
    let answer: ServerPin

    func probe(host: String, port: UInt16) async -> Result<ServerPin, ProbeFailure> {
        _ = await real.probe(host: host, port: port)
        return .success(answer)
    }
}

private func recordingProbe(answering pin: ServerPin) -> ServerKeyProbing {
    var real = ServerKeyProbe(timeout: 2, localNetwork: FakeLocalNetworkProbe())
    let store = RecordingProbeProtocol.store
    real.configure = { configuration in
        configuration.protocolClasses = [RecordingProbeProtocol.self]
        store.record(configurationHeaders: configuration.httpAdditionalHeaders)
    }
    return RealProbeThenScriptedKey(real: real, answer: pin)
}

/// The token, then its SHA-256 as hex, base64 and base64url.
private func tokenForms(_ token: String) -> [String] {
    let digest = SHA256.hash(data: Data(token.utf8))
    let hex = digest.map { String(format: "%02x", $0) }.joined()
    let base64 = Data(digest).base64EncodedString()
    let base64URL = base64.replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_")
        .replacingOccurrences(of: "=", with: "")
    return [token, hex, base64, base64URL]
}

private func isSettled(_ step: PairingStep) -> Bool {
    switch step {
    case .secured, .succeeded, .failed: return true
    default: return false
    }
}

// MARK: - Tests

@MainActor
final class PairingFlowModelTests: XCTestCase {

    private let address = "10.0.0.5"
    private let port: UInt16 = 47101
    private let code = "123456"
    /// The QR's `fp` (T1's vector).
    private let serverPin = ServerPin("sha256/rhiRHf52-8ly7bTSm8h2Ybx-R5K3wjN8fy8IVWSSWAM")!
    /// What a key probe read (another key).
    private let probedPin = ServerPin("sha256/_FO9-tvHZze9UcF5b9sTQzBTNFOA6SewH84suzQQhgQ")!

    private let oldCredential = DeviceCredential(token: "old-token-R2VnZW5kYXJ5LU9sZA", deviceId: "dev-old",
                                                 serverId: "srv-old", name: "Hammer's iPhone")

    private func offer(hint: String? = "Hammer's Mac", challenge: String = "chal-1",
                       knows: Bool? = nil) -> PairOffer {
        PairOffer(nameHint: hint, serverId: "srv-new", challenge: challenge, knowsDevice: knows)
    }

    private func paired(name: String = "Paired Name") -> PairedResult {
        PairedResult(deviceId: "dev-new", token: SecretToken("new-token-VmVyeU5ldw"), name: name,
                     serverId: "srv-new", replaced: false)
    }

    private struct Harness {
        let log: EventLog
        let server: FakePairingServer
        let effects: FakePairingEffects
        let model: PairingFlowModel
        var makeServerCalls: MakeServerCounter
        let probe: FakeKeyProbe
        let securer: FakeSecurer
    }

    private final class MakeServerCounter {
        var calls: [(String, UInt16, ServerPin)] = []
    }

    private func harness(kind: DeviceKindWire = .iphone,
                         store: DeviceCredentialStore = InMemoryDeviceCredentialStore(),
                         checks: [Result<PairOffer, Error>]? = nil,
                         pair: Result<PairedResult, Error>? = nil,
                         currentServer: (address: String, port: UInt16)? = nil,
                         probe: Result<ServerPin, ProbeFailure> = .failure(.unreachable),
                         secureOutcome: SecureOutcome = .rotated,
                         signer: RotationSigner? = nil) -> Harness {
        let log = EventLog()
        let server = FakePairingServer(log: log, checks: checks ?? [.success(offer())],
                                       pair: pair ?? .success(paired()))
        let effects = FakePairingEffects(log: log, currentServer: currentServer)
        effects.rotationSigner = signer
        let counter = MakeServerCounter()
        let keyProbe = FakeKeyProbe(probe)
        let securer = FakeSecurer(log: log, outcome: secureOutcome)
        let model = PairingFlowModel(kind: kind, credentials: store, effects: effects, probe: keyProbe,
                                     makeSecurer: { securer.make($0, $1) }) { address, port, pin in
            counter.calls.append((address, port, pin))
            log.add("makeServer")
            return server
        }
        return Harness(log: log, server: server, effects: effects, model: model, makeServerCalls: counter,
                       probe: keyProbe, securer: securer)
    }

    /// Records every step the model publishes.
    private func recordSteps(_ model: PairingFlowModel) -> StepRecorder { StepRecorder(model) }

    @MainActor
    private final class StepRecorder {
        private(set) var steps: [PairingStep] = []
        private var token: Any?
        init(_ model: PairingFlowModel) {
            token = model.$step.sink { [weak self] in self?.steps.append($0) }
        }
        var confirmingSeen: Bool { steps.contains { if case .confirming = $0 { return true }; return false } }
    }

    private struct NotConfirming: Error {}

    private func confirmation(of model: PairingFlowModel) throws -> PairingConfirmation {
        guard case .confirming(let confirmation) = model.step else {
            XCTFail("expected the confirmation step, got \(model.step)")
            throw NotConfirming()
        }
        return confirmation
    }

    // MARK: - (a) A fresh pairing

    func testAFreshPairingChecksOnceWithoutAProofThenConfirmsWithNoExistingPairing() async throws {
        let h = harness()

        await h.model.begin(address: address, port: port, code: code, pin: serverPin)

        XCTAssertEqual(h.server.checkCalls, [.init(code: code, proof: nil)], "Exactly one check, and no proof")
        XCTAssertEqual(h.makeServerCalls.calls.count, 1)
        XCTAssertEqual(h.model.step, .confirming(PairingConfirmation(
            address: address, port: port, code: code, offer: offer(), existing: .none, pin: serverPin, entry: .typed)))
    }

    func testTheNameIsPrefilledFromTheOffersHintElseFromTheKind() async throws {
        let hinted = harness(checks: [.success(offer(hint: "Sendai"))])
        await hinted.model.begin(address: address, port: port, code: code, pin: serverPin)
        XCTAssertEqual(hinted.model.name, "Sendai")

        let phone = harness(checks: [.success(offer(hint: nil))])
        await phone.model.begin(address: address, port: port, code: code, pin: serverPin)
        XCTAssertEqual(phone.model.name, "iPhone")

        let pad = harness(kind: .ipad, checks: [.success(offer(hint: nil))])
        await pad.model.begin(address: address, port: port, code: code, pin: serverPin)
        XCTAssertEqual(pad.model.name, "iPad")
    }

    func testConfirmingPairsWithoutReplaceSavesTheCredentialAndSucceedsWithThePairedName() async throws {
        let store = InMemoryDeviceCredentialStore()
        let h = harness(store: store)
        await h.model.begin(address: address, port: port, code: code, pin: serverPin)
        h.model.name = "My Phone"

        await h.model.confirm()

        XCTAssertEqual(h.server.pairCalls, [.init(code: code, name: "My Phone", kind: .iphone, replace: false)])
        XCTAssertEqual(store.load(), DeviceCredential(token: "new-token-VmVyeU5ldw", deviceId: "dev-new",
                                                      serverId: "srv-new", name: "Paired Name",
                                                      serverPin: serverPin, tokenSecured: true),
                       "minted over TLS on a socket pinned to the code's key: secure from the start")
        XCTAssertEqual(h.effects.didPairCalls.count, 1)
        XCTAssertEqual(h.effects.didPairCalls.first?.credential, store.load())
        XCTAssertEqual(h.effects.didPairCalls.first?.address, address)
        XCTAssertEqual(h.effects.didPairCalls.first?.port, port)
        XCTAssertEqual(h.model.step, .succeeded(name: "Paired Name"),
                       "The success screen shows the name the server finally gave")
        XCTAssertEqual(h.log.count("effects.wipeContent"), 0)
        XCTAssertEqual(h.log.count("effects.unpairFromOldServer"), 0)
    }

    func testABlankNameFallsBackToTheKindAndNamesAreTrimmed() async throws {
        let blank = harness(checks: [.success(offer(hint: nil))])
        await blank.model.begin(address: address, port: port, code: code, pin: serverPin)
        blank.model.name = "   "
        await blank.model.confirm()
        XCTAssertEqual(blank.server.pairCalls.first?.name, "iPhone")

        let padded = harness(kind: .ipad)
        await padded.model.begin(address: address, port: port, code: code, pin: serverPin)
        padded.model.name = "  Studio iPad \n"
        await padded.model.confirm()
        XCTAssertEqual(padded.server.pairCalls.first?.name, "Studio iPad")
        XCTAssertEqual(padded.server.pairCalls.first?.kind, .ipad)
    }

    // MARK: - (b) D4: a failed check never reaches the confirmation or Pair

    func testAFailedCheckIsAFailureWithNoConfirmationAndNoPair() async throws {
        let cases: [(PairingError, PairingFailure)] = [
            (.expired, .expired), (.invalid, .invalid),
            (.unreachable, .unreachable), (.localNetworkDenied, .localNetworkDenied),
        ]
        for (error, failure) in cases {
            let h = harness(checks: [.failure(error)])
            let steps = recordSteps(h.model)

            await h.model.begin(address: address, port: port, code: code, pin: serverPin)

            XCTAssertEqual(h.model.step, .failed(failure, address: address, confirmation: nil), "\(error)")
            XCTAssertFalse(steps.confirmingSeen, "\(error): a confirmation must never be published")
            XCTAssertTrue(h.server.pairCalls.isEmpty, "\(error): the code must not be used up")
            XCTAssertGreaterThanOrEqual(h.server.closeCount, 1, "\(error): the socket is closed")

            await h.model.confirm()
            XCTAssertTrue(h.server.pairCalls.isEmpty, "\(error): confirm after a failure does nothing")
        }
    }

    func testTheModelShowsCheckingWhileTheCheckRuns() async throws {
        let h = harness()
        let steps = recordSteps(h.model)
        await h.model.begin(address: address, port: port, code: code, pin: serverPin)
        XCTAssertEqual(steps.steps.first, .idle)
        XCTAssertTrue(steps.steps.contains(.checking))
    }

    // MARK: - (c) A refusal on Pair after a good check

    func testARefusalOnPairKeepsTheConfirmationTheEditedNameAndTheOldCredential() async throws {
        for (error, failure) in [(PairingError.expired, PairingFailure.expired), (.invalid, .invalid)] {
            let store = InMemoryDeviceCredentialStore(oldCredential)
            let h = harness(store: store, checks: [.success(offer()), .success(offer(knows: nil))],
                            pair: .failure(error), currentServer: ("192.168.1.9", 47101))
            await h.model.begin(address: address, port: port, code: code, pin: serverPin)
            let shown = try confirmation(of: h.model)
            h.model.name = "Edited name"

            await h.model.confirm()

            XCTAssertEqual(h.model.step, .failed(failure, address: address, confirmation: shown), "\(error)")
            XCTAssertEqual(h.model.name, "Edited name", "\(error): the operator's name is kept")
            XCTAssertEqual(store.load(), oldCredential, "\(error): the old credential is untouched")
            XCTAssertEqual(h.effects.didPairCalls.count, 0)
        }
    }

    func testARefusalOnAFreshPairKeepsTheConfirmationAndTheEditedName() async throws {
        let h = harness(pair: .failure(PairingError.expired))
        await h.model.begin(address: address, port: port, code: code, pin: serverPin)
        let shown = try confirmation(of: h.model)
        h.model.name = "Edited name"

        await h.model.confirm()

        XCTAssertEqual(h.model.step, .failed(.expired, address: address, confirmation: shown))
        XCTAssertEqual(h.model.name, "Edited name")
        XCTAssertEqual(h.log.count("effects.restartCurrentClient"), 0, "Nothing was stopped, so nothing is restarted")
    }

    // MARK: - (d) D6 with a stored credential

    func testWithAStoredCredentialTheSecondCheckCarriesAProofAndNeverTheTokenOrItsHash() async throws {
        let store = InMemoryDeviceCredentialStore(oldCredential)
        let h = harness(store: store,
                        checks: [.success(offer(challenge: "chal-1")), .success(offer(challenge: "chal-2", knows: true))],
                        currentServer: ("10.0.0.5", 47101))   // a pairing exists only with a saved address

        await h.model.begin(address: address, port: port, code: code, pin: serverPin)

        XCTAssertEqual(h.server.checkCalls.count, 2)
        XCTAssertNil(h.server.checkCalls[0].proof, "The first check asks for the challenge")
        let expectedProof = PairingClient.proof(token: oldCredential.token, challenge: "chal-1", code: code)
        XCTAssertEqual(h.server.checkCalls[1].proof, expectedProof,
                       "The proof is over the FIRST offer's challenge")
        XCTAssertEqual(h.makeServerCalls.calls.count, 1, "Both checks use the one socket")

        // Nothing the fake server was handed may be the token or anything derived from it by hashing.
        let digest = SHA256.hash(data: Data(oldCredential.token.utf8))
        let hex = digest.map { String(format: "%02x", $0) }.joined()
        let base64 = Data(digest).base64EncodedString()
        let base64URL = base64.replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
        let forbidden = [oldCredential.token, hex, base64, base64URL]
        let handedOver = h.server.checkCalls.flatMap { [$0.code, $0.proof ?? ""] }
        for secret in forbidden {
            XCTAssertFalse(handedOver.contains { $0.contains(secret) }, "The server was handed \(secret)")
        }
    }

    func testWhenTheServerKnowsTheDeviceConfirmReplacesOnTheSameSocket() async throws {
        let store = InMemoryDeviceCredentialStore(oldCredential)
        let h = harness(store: store, checks: [.success(offer()), .success(offer(knows: true))],
                        currentServer: ("10.0.0.5", 47101))
        await h.model.begin(address: address, port: port, code: code, pin: serverPin)
        XCTAssertEqual(try confirmation(of: h.model).existing, .sameServer)
        let beforeConfirm = h.log.events.count

        await h.model.confirm()

        XCTAssertEqual(Array(h.log.events.dropFirst(beforeConfirm)),
                       ["effects.stopCurrentClient", "server.pair(replace: true)", "effects.didPair"],
                       "Stop the old client, Pair with replace on the proof socket, then build the new client")
        XCTAssertEqual(h.makeServerCalls.calls.count, 1, "Replace needs the very socket the proof was sent on")
        XCTAssertEqual(h.log.count("effects.wipeContent"), 0, "The same server's content is kept")
        XCTAssertEqual(h.log.count("effects.unpairFromOldServer"), 0, "The pair itself replaced the old record")
        XCTAssertEqual(h.model.step, .succeeded(name: "Paired Name"))
    }

    func testWhenTheServerDoesNotKnowTheDeviceTheOldContentIsWipedBeforePairAndTheOldServerIsToldAfter() async throws {
        for knows in [false, nil] as [Bool?] {
            let store = InMemoryDeviceCredentialStore(oldCredential)
            let h = harness(store: store, checks: [.success(offer()), .success(offer(knows: knows))],
                            currentServer: ("192.168.1.9", 47100))
            await h.model.begin(address: address, port: port, code: code, pin: serverPin)
            XCTAssertEqual(try confirmation(of: h.model).existing,
                           .differentServer(oldAddress: "192.168.1.9", oldPort: 47100),
                           "knowsDevice == \(String(describing: knows))")
            let beforeConfirm = h.log.events.count

            await h.model.confirm()

            XCTAssertEqual(Array(h.log.events.dropFirst(beforeConfirm)), [
                "effects.wipeContent",
                "effects.stopCurrentClient",
                "server.pair(replace: false)",
                "effects.unpairFromOldServer(192.168.1.9:47100)",
                "effects.didPair",
            ], "knowsDevice == \(String(describing: knows))")
            XCTAssertEqual(h.effects.unpaired.first?.credential, oldCredential,
                           "The old server is asked to forget us with the OLD credential")
            XCTAssertEqual(store.load()?.deviceId, "dev-new", "The new credential replaced the old one")
            XCTAssertEqual(h.model.step, .succeeded(name: "Paired Name"))
        }
    }

    func testTheOldServerIsToldAboutWhicheverAddressTheOldClientWasUsing() async throws {
        let store = InMemoryDeviceCredentialStore(oldCredential)
        let h = harness(store: store, checks: [.success(offer()), .success(offer(knows: false))],
                        currentServer: ("old.example", 9000))
        await h.model.begin(address: address, port: port, code: code, pin: serverPin)
        await h.model.confirm()
        XCTAssertEqual(h.effects.unpaired.first?.address, "old.example")
        XCTAssertEqual(h.effects.unpaired.first?.port, 9000)
    }

    // MARK: - (e) A failed Pair on a D6 path

    func testAFailedPairOnTheSameServerRestartsTheOldClientAndKeepsTheOldCredential() async throws {
        let store = InMemoryDeviceCredentialStore(oldCredential)
        let h = harness(store: store, checks: [.success(offer()), .success(offer(knows: true))],
                        pair: .failure(PairingError.unreachable), currentServer: ("10.0.0.5", 47101))
        await h.model.begin(address: address, port: port, code: code, pin: serverPin)
        let shown = try confirmation(of: h.model)

        await h.model.confirm()

        XCTAssertGreaterThanOrEqual(h.log.count("effects.restartCurrentClient"), 1)
        XCTAssertEqual(store.load(), oldCredential)
        XCTAssertEqual(h.effects.didPairCalls.count, 0)
        XCTAssertEqual(h.model.step, .failed(.unreachable, address: address, confirmation: shown))
    }

    func testAFailedPairOnADifferentServerLeavesTheOldContentWipedBeforeTheOldClientComesBack() async throws {
        let store = InMemoryDeviceCredentialStore(oldCredential)
        let h = harness(store: store, checks: [.success(offer()), .success(offer(knows: false))],
                        pair: .failure(PairingError.invalid), currentServer: ("192.168.1.9", 47100))
        await h.model.begin(address: address, port: port, code: code, pin: serverPin)
        let beforeConfirm = h.log.events.count

        await h.model.confirm()

        let events = Array(h.log.events.dropFirst(beforeConfirm))
        XCTAssertEqual(h.log.count("effects.wipeContent"), 1, "the other server's content is gone either way")
        let wiped = try XCTUnwrap(events.firstIndex(of: "effects.wipeContent"))
        let restarted = try XCTUnwrap(events.firstIndex(of: "effects.restartCurrentClient"))
        XCTAssertLessThan(wiped, restarted, "the old client comes back after the wipe, never before it")
    }

    func testAFailedPairOnTheSameServerNeverWipesTheContent() async throws {
        let store = InMemoryDeviceCredentialStore(oldCredential)
        let h = harness(store: store, checks: [.success(offer()), .success(offer(knows: true))],
                        pair: .failure(PairingError.unreachable), currentServer: ("10.0.0.5", 47101))
        await h.model.begin(address: address, port: port, code: code, pin: serverPin)

        await h.model.confirm()

        XCTAssertEqual(h.log.count("effects.wipeContent"), 0)
        XCTAssertGreaterThanOrEqual(h.log.count("effects.restartCurrentClient"), 1)
    }

    func testAFailedPairOnADifferentServerRestartsTheOldClientAndDoesNotTouchTheOldServer() async throws {
        let store = InMemoryDeviceCredentialStore(oldCredential)
        let h = harness(store: store, checks: [.success(offer()), .success(offer(knows: false))],
                        pair: .failure(PairingError.invalid), currentServer: ("192.168.1.9", 47100))
        await h.model.begin(address: address, port: port, code: code, pin: serverPin)
        let shown = try confirmation(of: h.model)

        await h.model.confirm()

        XCTAssertGreaterThanOrEqual(h.log.count("effects.restartCurrentClient"), 1)
        XCTAssertEqual(h.log.count("effects.unpairFromOldServer"), 0, "The old pairing was not given up")
        XCTAssertEqual(store.load(), oldCredential)
        XCTAssertEqual(h.effects.didPairCalls.count, 0)
        XCTAssertEqual(h.model.step, .failed(.invalid, address: address, confirmation: shown))
    }

    // MARK: - (f) The proof socket went away

    func testASameServerConfirmOnADeadSocketFailsAsUnreachableWithoutPairing() async throws {
        let store = InMemoryDeviceCredentialStore(oldCredential)
        let h = harness(store: store, checks: [.success(offer()), .success(offer(knows: true))],
                        currentServer: ("10.0.0.5", 47101))
        await h.model.begin(address: address, port: port, code: code, pin: serverPin)
        let shown = try confirmation(of: h.model)
        h.server.isOpen = false

        await h.model.confirm()

        XCTAssertTrue(h.server.pairCalls.isEmpty, "A replace without its proof socket must not be sent")
        XCTAssertEqual(h.model.step, .failed(.unreachable, address: address, confirmation: shown))
        XCTAssertEqual(h.log.count("effects.stopCurrentClient"), 0, "The working pairing is left running")
        XCTAssertEqual(h.log.count("effects.wipeContent"), 0)
        XCTAssertEqual(store.load(), oldCredential)
    }

    // MARK: - (g) The Keychain refuses

    func testAnUnsavableCredentialIsNotSavedAndDoesNotBuildAClient() async throws {
        let h = harness(store: FailingCredentialStore())
        await h.model.begin(address: address, port: port, code: code, pin: serverPin)
        let shown = try confirmation(of: h.model)

        await h.model.confirm()

        XCTAssertEqual(h.model.step, .failed(.notSaved, address: address, confirmation: shown))
        XCTAssertEqual(h.effects.didPairCalls.count, 0)
    }

    // MARK: - (h) reset

    func testResetClosesTheServerAndReturnsToIdle() async throws {
        let h = harness()
        await h.model.begin(address: address, port: port, code: code, pin: serverPin)
        let closesBefore = h.server.closeCount

        h.model.reset()

        XCTAssertEqual(h.model.step, .idle)
        XCTAssertEqual(h.server.closeCount, closesBefore + 1)
    }

    func testResetAfterAFailureReturnsToIdle() async throws {
        let h = harness(checks: [.failure(PairingError.invalid)])
        await h.model.begin(address: address, port: port, code: code, pin: serverPin)
        h.model.reset()
        XCTAssertEqual(h.model.step, .idle)
    }

    // MARK: - (i) The old token never goes to an address it was not issued for

    /// The reinstall case: the Keychain outlived the app, the saved address did not, and a pairing link
    /// (anyone can send one) names a server. With no saved address there is no old pairing, so the
    /// link's server must not be handed a proof over the old token, told "you are replaced", or asked
    /// to forget the device.
    func testALinkedAddressWithNoSavedServerNeverGetsAProofOrTheOldCredential() async throws {
        let store = InMemoryDeviceCredentialStore(oldCredential)
        let h = harness(store: store,
                        checks: [.success(offer(challenge: "hostile-challenge")), .success(offer(knows: true))],
                        currentServer: nil)

        await h.model.begin(address: "hostile.local", port: 4444, code: code, pin: serverPin)

        XCTAssertEqual(h.server.checkCalls, [.init(code: code, proof: nil)],
                       "Only the proof-less check: a proof over the old token must never be computed for a link")
        XCTAssertEqual(h.makeServerCalls.calls.count, 1)
        XCTAssertEqual(h.makeServerCalls.calls.first?.0, "hostile.local")
        let shown = try confirmation(of: h.model)
        XCTAssertEqual(shown.existing, .none, "No saved address means no existing pairing to replace or warn about")
        XCTAssertEqual(shown.address, "hostile.local")

        let beforeConfirm = h.log.events.count
        await h.model.confirm()

        XCTAssertEqual(Array(h.log.events.dropFirst(beforeConfirm)), ["server.pair(replace: false)", "effects.didPair"],
                       "Nothing is stopped, wiped or sent to an old server")
        XCTAssertEqual(h.server.pairCalls.map(\.replace), [false])
        XCTAssertTrue(h.effects.unpaired.isEmpty, "No unpair call to any address, least of all the link's")
        XCTAssertEqual(h.log.count("effects.unpairFromOldServer"), 0)
        XCTAssertEqual(h.log.count("effects.wipeContent"), 0)
        XCTAssertEqual(h.log.count("effects.stopCurrentClient"), 0)
        XCTAssertEqual(h.model.step, .succeeded(name: "Paired Name"))
    }

    func testWithNoSavedServerNoCallCarriesTheOldTokenOrAnythingDerivedFromIt() async throws {
        let store = InMemoryDeviceCredentialStore(oldCredential)
        let h = harness(store: store, currentServer: nil)

        await h.model.begin(address: "hostile.local", port: 4444, code: code, pin: serverPin)
        await h.model.confirm()

        let handedOver = h.server.checkCalls.flatMap { [$0.code, $0.proof ?? ""] }
            + h.server.pairCalls.flatMap { [$0.code, $0.name] }
        XCTAssertFalse(handedOver.contains { $0.contains(oldCredential.token) })
        XCTAssertTrue(h.server.checkCalls.allSatisfy { $0.proof == nil })
    }

    func testWithASavedPinlessServerAPairingAtAnotherAddressSendsNoProofAndWarnsAboutTheSavedServerNotTheLink() async throws {
        let store = InMemoryDeviceCredentialStore(oldCredential)
        let h = harness(store: store, checks: [.success(offer()), .success(offer(knows: false))],
                        currentServer: ("192.168.1.9", 47100))

        await h.model.begin(address: "link.local", port: 4444, code: code, pin: serverPin)

        XCTAssertEqual(h.server.checkCalls, [.init(code: code, proof: nil)],
                       "a pinless phone proves itself (a token-derived value) only at its saved address")
        XCTAssertEqual(try confirmation(of: h.model).existing,
                       .differentServer(oldAddress: "192.168.1.9", oldPort: 47100),
                       "The old pairing is the saved address, never the link's")

        await h.model.confirm()

        XCTAssertEqual(h.effects.unpaired.count, 1)
        XCTAssertEqual(h.effects.unpaired.first?.address, "192.168.1.9")
        XCTAssertEqual(h.effects.unpaired.first?.port, 47100)
        XCTAssertEqual(h.effects.unpaired.first?.credential, oldCredential)
        XCTAssertEqual(h.effects.didPairCalls.first?.address, "link.local", "The new pairing is the link's")
    }

    func testASavedServerWithNoStoredCredentialIsAFreshPairingWithNoProof() async throws {
        let h = harness(store: InMemoryDeviceCredentialStore(), currentServer: ("192.168.1.9", 47100))

        await h.model.begin(address: address, port: port, code: code, pin: serverPin)

        XCTAssertEqual(h.server.checkCalls, [.init(code: code, proof: nil)])
        XCTAssertEqual(try confirmation(of: h.model).existing, .none)
    }

    // MARK: - (j) A malformed address

    func testABadAddressFailsTheCheckAsBadAddressWithNoConfirmationAndNoPair() async throws {
        let h = harness(checks: [.failure(PairingError.badAddress)])
        let steps = recordSteps(h.model)

        await h.model.begin(address: "bad host", port: port, code: code, pin: serverPin)

        XCTAssertEqual(h.model.step, .failed(.badAddress, address: "bad host", confirmation: nil))
        XCTAssertFalse(steps.confirmingSeen)
        XCTAssertTrue(h.server.pairCalls.isEmpty)
        XCTAssertGreaterThanOrEqual(h.server.closeCount, 1)
    }

    // MARK: - (k) TLS: a scanned code pairs only pinned to its fp (T-D5)

    private func link(host: String? = nil, port: UInt16? = nil, pin: ServerPin?) -> PairLink {
        PairLink(host: host ?? address, port: port ?? self.port, code: code, serverPin: pin)
    }

    private var unsecuredCredential: DeviceCredential { oldCredential }
    private var securedCredential: DeviceCredential {
        DeviceCredential(token: oldCredential.token, deviceId: oldCredential.deviceId, serverId: oldCredential.serverId,
                         name: oldCredential.name, serverPin: serverPin, tokenSecured: true)
    }

    private func assertMadeServers(_ h: Harness, _ expected: [(String, UInt16, ServerPin)],
                                   file: StaticString = #filePath, line: UInt = #line) {
        let calls = h.makeServerCalls.calls
        XCTAssertEqual(calls.count, expected.count, "makeServer calls", file: file, line: line)
        for (call, want) in zip(calls, expected) {
            XCTAssertEqual(call.0, want.0, file: file, line: line)
            XCTAssertEqual(call.1, want.1, file: file, line: line)
            XCTAssertEqual(call.2, want.2, "the pairing socket is pinned to this key", file: file, line: line)
        }
    }

    private func assertNothingSent(_ h: Harness, _ label: String, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertTrue(h.makeServerCalls.calls.isEmpty, "\(label): no pairing socket", file: file, line: line)
        XCTAssertTrue(h.server.checkCalls.isEmpty && h.server.pairCalls.isEmpty, "\(label): no PairCheck or Pair",
                      file: file, line: line)
        XCTAssertTrue(h.securer.made.isEmpty && h.securer.calls.isEmpty, "\(label): no securing", file: file, line: line)
    }

    func testAScannedCodeWithFpPairsPinnedToItAndTheCredentialIsSecure() async throws {
        let store = InMemoryDeviceCredentialStore()
        let h = harness(store: store)

        await h.model.begin(link: link(pin: serverPin))

        assertMadeServers(h, [(address, port, serverPin)])
        XCTAssertEqual(h.server.checkCalls, [.init(code: code, proof: nil)])
        XCTAssertEqual(try confirmation(of: h.model).pin, serverPin)

        await h.model.confirm()

        XCTAssertEqual(h.model.step, .succeeded(name: "Paired Name"))
        let saved = try XCTUnwrap(store.load())
        XCTAssertEqual(saved.serverPin, serverPin)
        XCTAssertTrue(saved.tokenSecured)
        XCTAssertTrue(saved.isSecure)
        XCTAssertTrue(h.probe.calls.isEmpty, "a QR's fp needs no probe")
        XCTAssertTrue(h.securer.made.isEmpty)
    }

    func testAScannedCodeWithoutFpIsRefusedAndNothingIsSent() async throws {
        let situations: [(String, DeviceCredentialStore, (address: String, port: UInt16)?)] = [
            ("no pairing", InMemoryDeviceCredentialStore(), nil),
            ("an unsecured pairing", InMemoryDeviceCredentialStore(oldCredential), ("10.0.0.5", 47101)),
            ("a secured pairing", InMemoryDeviceCredentialStore(securedCredential), ("10.0.0.5", 47101)),
        ]
        for (label, store, current) in situations {
            let h = harness(store: store, currentServer: current)

            await h.model.begin(link: link(pin: nil))

            XCTAssertEqual(h.model.step, .failed(.linkNotSecure, address: address, confirmation: nil), label)
            assertNothingSent(h, label)
            XCTAssertTrue(h.probe.calls.isEmpty, "\(label): no probe either")
            XCTAssertEqual(h.log.count("effects."), 0, "\(label): nothing stopped, wiped or restarted")
        }
    }

    // MARK: - (l) TLS: a typed code compares the key first (T-D4)

    func testTypedPairingReadsTheKeyFirstAndSendsNothingElse() async throws {
        let h = harness(probe: .success(probedPin))

        await h.model.checkKey(address: address, port: port, purpose: .pair)

        XCTAssertEqual(h.probe.calls.count, 1)
        XCTAssertEqual(h.probe.calls.first?.host, address)
        XCTAssertEqual(h.probe.calls.first?.port, port)
        guard case .checkingKey(let check) = h.model.step else { return XCTFail("expected checkingKey, got \(h.model.step)") }
        XCTAssertEqual(check.address, address)
        XCTAssertEqual(check.port, port)
        XCTAssertEqual(check.pin, probedPin)
        XCTAssertEqual(check.purpose, .pair)
        XCTAssertEqual(check.fingerprint, probedPin.fingerprint, "what the person compares")
        assertNothingSent(h, "before It matches")
    }

    func testItDoesNotMatchSendsNothingEver() async throws {
        let h = harness(probe: .success(probedPin))
        await h.model.checkKey(address: address, port: port, purpose: .pair)

        h.model.keyDoesNotMatch()

        XCTAssertEqual(h.model.step, .keyRejected)
        await h.model.submitCode(code)
        h.model.keyMatches()
        await h.model.submitCode(code)
        XCTAssertEqual(h.model.step, .keyRejected)
        assertNothingSent(h, "It doesn't match")
    }

    func testItMatchesAsksForTheCodeThenPairsPinnedToTheComparedKey() async throws {
        let h = harness(probe: .success(probedPin))
        await h.model.checkKey(address: address, port: port, purpose: .pair)

        h.model.keyMatches()
        guard case .enteringCode(let check) = h.model.step else { return XCTFail("expected enteringCode, got \(h.model.step)") }
        XCTAssertEqual(check.pin, probedPin)
        assertNothingSent(h, "before the code")

        await h.model.submitCode(code)

        assertMadeServers(h, [(address, port, probedPin)])
        XCTAssertEqual(h.server.checkCalls, [.init(code: code, proof: nil)])
        XCTAssertEqual(try confirmation(of: h.model).pin, probedPin)
        XCTAssertTrue(h.securer.made.isEmpty)
    }

    func testAProbeFailureIsAFailureAndNothingIsSent() async throws {
        let rows: [(ProbeFailure, PairingFailure)] = [
            (.noTLS, .noTLS), (.unreachable, .unreachable), (.localNetworkDenied, .localNetworkDenied),
        ]
        for (probeFailure, failure) in rows {
            let h = harness(probe: .failure(probeFailure))

            await h.model.checkKey(address: address, port: port, purpose: .pair)

            XCTAssertEqual(h.model.step, .failed(failure, address: address, confirmation: nil), "\(probeFailure)")
            assertNothingSent(h, "\(probeFailure)")
        }
    }

    // MARK: - (m) TLS: securing an existing pairing instead of re-pairing

    func testAScannedCodeOnAnUnsecuredPairingOffersToSecureItAndSendsNothingYet() async throws {
        let h = harness(store: InMemoryDeviceCredentialStore(oldCredential), currentServer: (address, port))

        await h.model.begin(link: link(pin: serverPin))

        XCTAssertEqual(h.model.step, .offeringSecure(SecureOffer(address: address, port: port, pin: serverPin,
                                                                 code: code)))
        assertNothingSent(h, "the offer")
        XCTAssertEqual(h.log.count("effects."), 0, "the running client is left alone until he confirms")
    }

    func testConfirmingSecureStopsTheClientFirstThenSecuresWithTheLinksPinCodeAndTheActSigner() async throws {
        let signer = FlowSigner()
        let h = harness(store: InMemoryDeviceCredentialStore(oldCredential), currentServer: (address, port), signer: signer)
        await h.model.begin(link: link(pin: serverPin))

        await h.model.confirmSecure()

        let events = h.log.events
        let stopped = try XCTUnwrap(events.firstIndex(of: "effects.stopCurrentClient"))
        let secured = try XCTUnwrap(events.firstIndex(of: "securer.secure"))
        XCTAssertLessThan(stopped, secured, "nothing stays on plaintext while the pairing is secured")
        XCTAssertEqual(h.securer.made.count, 1)
        XCTAssertEqual(h.securer.made.first?.address, address)
        XCTAssertEqual(h.securer.made.first?.port, port)
        let call = try XCTUnwrap(h.securer.calls.first)
        XCTAssertEqual(h.securer.calls.count, 1)
        XCTAssertEqual(call.pin, serverPin)
        XCTAssertEqual(call.code, code)
        XCTAssertTrue((call.act as AnyObject?) === signer, "the device's Act signer, so the proof can be made")
        XCTAssertTrue(h.makeServerCalls.calls.isEmpty, "the code never goes on a pairing socket")
        XCTAssertTrue(h.server.checkCalls.isEmpty && h.server.pairCalls.isEmpty, "no PairCheck, no Pair")
        XCTAssertEqual(h.effects.didSecureCalls.count, 1)
        XCTAssertEqual(h.effects.didSecureCalls.first?.address, address)
        XCTAssertEqual(h.model.step, .secured)
        XCTAssertEqual(h.log.count("effects.restartCurrentClient"), 0)
        XCTAssertEqual(h.log.count("effects.wipeContent"), 0, "securing keeps the device's content")
    }

    func testAViewOnlyDeviceSecuresWithNoSigner() async throws {
        let h = harness(store: InMemoryDeviceCredentialStore(oldCredential), currentServer: (address, port), signer: nil)
        await h.model.begin(link: link(pin: serverPin))
        await h.model.confirmSecure()
        XCTAssertEqual(h.securer.calls.count, 1)
        XCTAssertNil(h.securer.calls.first?.act)
    }

    func testEverySecuringFailureIsAFailureAndTheOldClientComesBack() async throws {
        let rows: [(SecureOutcome, PairingFailure?)] = [
            (.refused(.codeExpired), .securingRefused(.codeExpired)),
            (.refused(.rateLimited), .securingRefused(.rateLimited)),
            (.refused(.issuerNotSecure), .securingRefused(.issuerNotSecure)),
            (.serverKeyChanged(seen: "FC53 BDFA DBC7 6737"), .serverKeyChanged(seen: "FC53 BDFA DBC7 6737")),
            (.unreachable, .unreachable),
            (.notSaved, .notSaved),
            (.signingCancelled, .signingCancelled),
            (.unauthorized, nil),
            (.nothingToSecure, nil),
        ]
        for (outcome, expected) in rows {
            let h = harness(store: InMemoryDeviceCredentialStore(oldCredential), currentServer: (address, port),
                            secureOutcome: outcome)
            await h.model.begin(link: link(pin: serverPin))

            await h.model.confirmSecure()

            guard case .failed(let failure, let failedAddress, let confirmation) = h.model.step else {
                XCTFail("\(outcome): expected a failure, got \(h.model.step)"); continue
            }
            if let expected { XCTAssertEqual(failure, expected, "\(outcome)") }
            XCTAssertEqual(failedAddress, address, "\(outcome)")
            XCTAssertNil(confirmation, "\(outcome)")
            XCTAssertEqual(h.log.count("effects.restartCurrentClient"), 1, "\(outcome): the old client comes back")
            XCTAssertTrue(h.effects.didSecureCalls.isEmpty, "\(outcome)")
            XCTAssertTrue(h.makeServerCalls.calls.isEmpty, "\(outcome): never falls back to pairing")
        }
    }

    func testAPinlessPairingIsNeverOfferedToSecureAtAnotherAddressItIsADifferentServerPairing() async throws {
        for entry in [KeyEntry.scan, .link] {
            let store = InMemoryDeviceCredentialStore(oldCredential)
            let h = harness(store: store, checks: [.success(offer()), .success(offer(knows: true))],
                            currentServer: ("10.0.0.9", 47101), signer: FlowSigner())

            await h.model.begin(link: link(pin: serverPin), entry: entry)

            if case .offeringSecure = h.model.step { XCTFail("\(entry): a token never goes to another address") }
            XCTAssertTrue(h.securer.made.isEmpty && h.securer.calls.isEmpty, "\(entry)")
            let confirming = try confirmation(of: h.model)
            XCTAssertEqual(confirming.existing, .differentServer(oldAddress: "10.0.0.9", oldPort: 47101), "\(entry)")
            XCTAssertEqual(h.server.checkCalls, [.init(code: code, proof: nil)], "\(entry): one PairCheck, no proof")
            XCTAssertEqual(store.load(), oldCredential, "\(entry): unchanged until confirm")
        }
    }

    func testABracketedAndABareIPv6AddressAreTheSameAddressForTheOffer() async throws {
        let h = harness(store: InMemoryDeviceCredentialStore(oldCredential), currentServer: ("[fd00::1]", 47101))

        await h.model.begin(link: link(host: "fd00::1", pin: serverPin))

        guard case .offeringSecure = h.model.step else { return XCTFail("expected offeringSecure, got \(h.model.step)") }
    }

    func testAnAlreadySecurePairingScanningACodeTakesTheReplacePathNotSecureMode() async throws {
        let h = harness(store: InMemoryDeviceCredentialStore(securedCredential),
                        checks: [.success(offer()), .success(offer(knows: true))],
                        currentServer: (address, port))

        await h.model.begin(link: link(pin: serverPin))

        assertMadeServers(h, [(address, port, serverPin)])
        XCTAssertEqual(h.server.checkCalls.count, 2, "D6: the proof check on the same pinned socket")
        XCTAssertNotNil(h.server.checkCalls.last?.proof)
        XCTAssertEqual(try confirmation(of: h.model).existing, .sameServer)
        XCTAssertTrue(h.securer.made.isEmpty)
    }

    func testSettingsReplaceAlwaysOffersToSecureAPairedDevice() async throws {
        let h = harness(store: InMemoryDeviceCredentialStore(securedCredential), currentServer: (address, port))

        await h.model.begin(link: link(pin: serverPin), entry: .settingsReplace)

        guard case .offeringSecure(let offer) = h.model.step else { return XCTFail("expected offeringSecure, got \(h.model.step)") }
        XCTAssertEqual(offer.pin, serverPin)
        XCTAssertEqual(offer.code, code)
        assertNothingSent(h, "settings replace")
    }

    // MARK: - (n) TLS: Compare server key (the typed form of securing)

    func testCompareServerKeyThenACodeSecuresWithTheComparedKeyAndTheTypedCode() async throws {
        let h = harness(store: InMemoryDeviceCredentialStore(oldCredential), currentServer: (address, port),
                        probe: .success(probedPin))

        await h.model.checkKey(address: address, port: port, purpose: .secure)
        guard case .checkingKey(let check) = h.model.step else { return XCTFail("expected checkingKey, got \(h.model.step)") }
        XCTAssertEqual(check.purpose, .secure)
        h.model.keyMatches()
        await h.model.submitCode("654321")

        XCTAssertEqual(h.securer.calls.count, 1)
        XCTAssertEqual(h.securer.calls.first?.pin, probedPin)
        XCTAssertEqual(h.securer.calls.first?.code, "654321")
        XCTAssertEqual(h.securer.made.first?.address, address)
        XCTAssertTrue(h.makeServerCalls.calls.isEmpty, "never a pairing socket")
        XCTAssertEqual(h.model.step, .secured)
    }

    /// An invalid code (not six ASCII digits) goes nowhere, whichever way the key was compared: not to a
    /// pairing socket (`.pair`), and not to the securer (`.secure`).
    func testAnInvalidTypedCodeSendsNothing() async throws {
        let invalid = ["", "12345", "abcdef", "1234567", "12 456", "١٢٣٤٥٦"]

        let pairing = harness(probe: .success(probedPin))
        await pairing.model.checkKey(address: address, port: port, purpose: .pair)
        pairing.model.keyMatches()
        for bad in invalid { await pairing.model.submitCode(bad) }
        assertNothingSent(pairing, "invalid codes, typed pairing")
        if case .enteringCode = pairing.model.step {} else {
            XCTFail("typed pairing: still asking for the code, got \(pairing.model.step)")
        }

        let securing = harness(store: InMemoryDeviceCredentialStore(oldCredential), currentServer: (address, port),
                               probe: .success(probedPin))
        await securing.model.checkKey(address: address, port: port, purpose: .secure)
        securing.model.keyMatches()
        for bad in invalid { await securing.model.submitCode(bad) }
        assertNothingSent(securing, "invalid codes, Compare server key")
        XCTAssertEqual(securing.log.count("effects."), 0, "the running client is left alone")
        if case .enteringCode = securing.model.step {} else {
            XCTFail("Compare server key: still asking for the code, got \(securing.model.step)")
        }

        // The control: a valid code does go through, so the checks above can bite.
        await securing.model.submitCode(code)
        XCTAssertEqual(securing.securer.calls.count, 1)
        XCTAssertEqual(securing.securer.calls.first?.code, code)
    }

    // MARK: - (o) Review fixes: a saved key is never silently replaced; a pinned token never moves address

    private func pinnedCredential(_ pin: ServerPin, secured: Bool) -> DeviceCredential {
        DeviceCredential(token: oldCredential.token, deviceId: oldCredential.deviceId, serverId: oldCredential.serverId,
                         name: oldCredential.name, serverPin: pin, tokenSecured: secured)
    }

    func testAPinnedPairingScanningACodeForAnotherAddressPairsInsteadOfSecuring() async throws {
        let rows: [(String, DeviceCredential, PairLink, KeyEntry)] = [
            ("pinned, not secured, another host", pinnedCredential(serverPin, secured: false),
             link(host: "10.0.0.9", pin: serverPin), .scan),
            ("pinned, not secured, another port", pinnedCredential(serverPin, secured: false),
             link(port: 47102, pin: serverPin), .scan),
            ("secured, Settings ▸ Secure, another host", pinnedCredential(serverPin, secured: true),
             link(host: "10.0.0.9", pin: serverPin), .settingsReplace),
        ]
        for (label, credential, scanned, entry) in rows {
            let h = harness(store: InMemoryDeviceCredentialStore(credential),
                            checks: [.success(offer()), .success(offer(knows: false))],
                            currentServer: (address, port))

            await h.model.begin(link: scanned, entry: entry)

            if case .offeringSecure = h.model.step { XCTFail("\(label): a pinned token never moves to another address") }
            assertMadeServers(h, [(scanned.host, scanned.port, serverPin)])
            XCTAssertNotNil(try? confirmation(of: h.model), label)
            XCTAssertTrue(h.securer.made.isEmpty && h.securer.calls.isEmpty, "\(label): never secured")
        }
    }

    func testAScannedCodeWithAnotherKeyThanTheSavedOneIsAChangedKeyAndNothingIsSent() async throws {
        // The device pinned `probedPin` (secured or not); the code carries another key.
        for secured in [false, true] {
            let h = harness(store: InMemoryDeviceCredentialStore(pinnedCredential(probedPin, secured: secured)),
                            currentServer: (address, port))

            await h.model.begin(link: link(pin: serverPin))

            XCTAssertEqual(h.model.step, .failed(.serverKeyChanged(seen: serverPin.fingerprint), address: address, confirmation: nil),
                           "secured \(secured)")
            assertNothingSent(h, "a changed key, secured \(secured)")
            XCTAssertTrue(h.probe.calls.isEmpty, "secured \(secured)")
            XCTAssertEqual(h.log.count("effects."), 0, "secured \(secured): the running client is left alone")
        }
    }

    func testSettingsReplaceWithAnotherKeyOffersToReplaceTheSavedKeyAndNamesIt() async throws {
        for secured in [false, true] {
            let h = harness(store: InMemoryDeviceCredentialStore(pinnedCredential(probedPin, secured: secured)),
                            currentServer: (address, port))

            await h.model.begin(link: link(pin: serverPin), entry: .settingsReplace)

            guard case .offeringSecure(let offer) = h.model.step else {
                XCTFail("secured \(secured): expected offeringSecure, got \(h.model.step)"); continue
            }
            XCTAssertEqual(offer.replacesKey, probedPin.fingerprint, "the key this device saved")
            XCTAssertEqual(offer.pin, serverPin)
            assertNothingSent(h, "the offer")

            await h.model.confirmSecure()
            XCTAssertEqual(h.securer.calls.first?.pin, serverPin, "secured with the code's key once he confirms")
        }
    }

    func testSettingsReplaceWithTheSameKeyReplacesNothing() async throws {
        let h = harness(store: InMemoryDeviceCredentialStore(pinnedCredential(serverPin, secured: true)),
                        currentServer: (address, port))

        await h.model.begin(link: link(pin: serverPin), entry: .settingsReplace)

        guard case .offeringSecure(let offer) = h.model.step else { return XCTFail("expected offeringSecure, got \(h.model.step)") }
        XCTAssertNil(offer.replacesKey)
    }

    func testCompareServerKeyWithAnotherKeyThanTheSavedOneNamesTheSavedKeyThenSecuresWithTheProbedOne() async throws {
        let h = harness(store: InMemoryDeviceCredentialStore(pinnedCredential(serverPin, secured: true)),
                        currentServer: (address, port), probe: .success(probedPin))

        await h.model.checkKey(address: address, port: port, purpose: .secure)

        guard case .checkingKey(let check) = h.model.step else { return XCTFail("expected checkingKey, got \(h.model.step)") }
        XCTAssertEqual(check.replacesKey, serverPin.fingerprint)
        XCTAssertEqual(check.pin, probedPin)
        h.model.keyMatches()
        guard case .enteringCode(let entering) = h.model.step else { return XCTFail("expected enteringCode, got \(h.model.step)") }
        XCTAssertEqual(entering.replacesKey, serverPin.fingerprint)
        await h.model.submitCode(code)

        XCTAssertEqual(h.securer.calls.count, 1)
        XCTAssertEqual(h.securer.calls.first?.pin, probedPin)
        XCTAssertEqual(h.securer.calls.first?.code, code)
        XCTAssertTrue(h.makeServerCalls.calls.isEmpty)
    }

    func testCompareServerKeyWithTheSavedKeyOrNoSavedKeyReplacesNothing() async throws {
        let rows: [(String, DeviceCredential)] = [
            ("the same key", pinnedCredential(probedPin, secured: true)),
            ("a pinless pairing", oldCredential),
        ]
        for (label, credential) in rows {
            let h = harness(store: InMemoryDeviceCredentialStore(credential), currentServer: (address, port),
                            probe: .success(probedPin))
            await h.model.checkKey(address: address, port: port, purpose: .secure)
            guard case .checkingKey(let check) = h.model.step else { XCTFail("\(label): \(h.model.step)"); continue }
            XCTAssertNil(check.replacesKey, label)
        }
    }

    func testTypedPairingNeverReplacesASavedKeyItIsAChangedKeyRightAfterTheProbe() async throws {
        for secured in [false, true] {
            let store = InMemoryDeviceCredentialStore(pinnedCredential(serverPin, secured: secured))
            let h = harness(store: store, currentServer: (address, port), probe: .success(probedPin))
            let steps = recordSteps(h.model)

            await h.model.checkKey(address: address, port: port, purpose: .pair)

            XCTAssertEqual(h.model.step, .failed(.serverKeyChanged(seen: probedPin.fingerprint), address: address,
                                                 confirmation: nil), "secured \(secured)")
            XCTAssertFalse(steps.steps.contains { if case .checkingKey = $0 { return true }; return false },
                           "secured \(secured): the person is never asked to compare a key that replaces the saved one")
            assertNothingSent(h, "typed, another key, secured \(secured)")
            XCTAssertEqual(store.load(), pinnedCredential(serverPin, secured: secured))
        }
    }

    // MARK: - (p) One rule for every way a key arrives (scan, link, typed)

    private enum SavedState: CaseIterable {
        case unpaired, pinless, pinnedNotSecured, secured
    }

    private enum OfferedKey: CaseIterable {
        case same, different, noKey
    }

    private enum Arrival: CaseIterable {
        case scan, link, linkByDefault, typed
    }

    private enum Expectation {
        case keyChanged, linkNotSecure, noTLS, offeringSecure, newPairing, samePairing, checkingKey
    }

    private func savedCredential(_ state: SavedState) -> DeviceCredential? {
        switch state {
        case .unpaired: return nil
        case .pinless: return oldCredential
        case .pinnedNotSecured: return pinnedCredential(serverPin, secured: false)
        case .secured: return pinnedCredential(serverPin, secured: true)
        }
    }

    /// The key that arrives: the saved one, another one, or none (a link without `fp`, a probe that saw no TLS).
    private func offeredPin(_ key: OfferedKey) -> ServerPin? {
        switch key {
        case .same: return serverPin
        case .different: return probedPin
        case .noKey: return nil
        }
    }

    private func expectation(_ state: SavedState, _ key: OfferedKey, _ arrival: Arrival) -> Expectation {
        if key == .noKey { return arrival == .typed ? .noTLS : .linkNotSecure }
        let pinSaved = state == .pinnedNotSecured || state == .secured
        if pinSaved && key == .different { return .keyChanged }
        if arrival == .typed { return .checkingKey }
        switch state {
        case .unpaired: return .newPairing
        case .pinless, .pinnedNotSecured: return .offeringSecure
        case .secured: return .samePairing
        }
    }

    /// The saved server (when there is a pairing) is at the link's address.
    private func arrive(_ arrival: Arrival, key: OfferedKey, state: SavedState)
        async -> (h: Harness, store: InMemoryDeviceCredentialStore) {
        let store = InMemoryDeviceCredentialStore(savedCredential(state))
        let pin = offeredPin(key)
        let probe: Result<ServerPin, ProbeFailure>
        if let pin { probe = .success(pin) } else { probe = .failure(.noTLS) }
        var current: (address: String, port: UInt16)?
        if state != .unpaired { current = (address, port) }
        let h = harness(store: store, checks: [.success(offer()), .success(offer(knows: true))],
                        currentServer: current, probe: probe)
        switch arrival {
        case .scan: await h.model.begin(link: link(pin: pin), entry: .scan)
        case .link: await h.model.begin(link: link(pin: pin), entry: .link)
        case .linkByDefault: await h.model.begin(link: link(pin: pin))
        case .typed: await h.model.checkKey(address: address, port: port, purpose: .pair)
        }
        return (h, store)
    }

    func testEveryWayAKeyArrivesFollowsTheSameRule() async throws {
        for state in SavedState.allCases {
            for key in OfferedKey.allCases {
                for arrival in Arrival.allCases {
                    let label = "\(state), \(key), \(arrival)"
                    let (h, store) = await arrive(arrival, key: key, state: state)
                    let pin = offeredPin(key)

                    XCTAssertEqual(store.load(), savedCredential(state), "\(label): nothing is saved before a confirmation")
                    XCTAssertEqual(h.probe.calls.count, arrival == .typed ? 1 : 0, "\(label): only a typed address is probed")

                    switch expectation(state, key, arrival) {
                    case .keyChanged:
                        XCTAssertEqual(h.model.step, .failed(.serverKeyChanged(seen: probedPin.fingerprint), address: address,
                                                             confirmation: nil), label)
                        assertNothingSent(h, label)
                        XCTAssertEqual(h.log.count("effects."), 0, "\(label): the running client is left alone")
                        // Nothing the person can tap continues from here.
                        await h.model.confirm()
                        await h.model.confirmSecure()
                        assertNothingSent(h, "\(label), after tapping through")
                        XCTAssertEqual(store.load(), savedCredential(state), "\(label): the saved key stays")
                    case .linkNotSecure:
                        XCTAssertEqual(h.model.step, .failed(.linkNotSecure, address: address, confirmation: nil), label)
                        assertNothingSent(h, label)
                    case .noTLS:
                        XCTAssertEqual(h.model.step, .failed(.noTLS, address: address, confirmation: nil), label)
                        assertNothingSent(h, label)
                    case .offeringSecure:
                        guard case .offeringSecure(let offer) = h.model.step else {
                            XCTFail("\(label): expected offeringSecure, got \(h.model.step)"); continue
                        }
                        XCTAssertEqual(offer.pin, pin, label)
                        XCTAssertNil(offer.replacesKey, "\(label): a scan or a link never replaces a key")
                        assertNothingSent(h, label)
                    case .newPairing:
                        let confirming = try confirmation(of: h.model)
                        XCTAssertEqual(confirming.existing, PairingReplacement.none, label)
                        XCTAssertEqual(confirming.pin, pin, label)
                        XCTAssertEqual(h.server.checkCalls, [.init(code: code, proof: nil)], "\(label): one check, no proof")
                        XCTAssertTrue(h.securer.made.isEmpty, label)
                    case .samePairing:
                        let confirming = try confirmation(of: h.model)
                        XCTAssertEqual(confirming.existing, .sameServer, label)
                        XCTAssertEqual(confirming.pin, pin, label)
                        XCTAssertEqual(h.server.checkCalls.count, 2, "\(label): D6, the proof check on the same socket")
                        XCTAssertNotNil(h.server.checkCalls.last?.proof, label)
                        XCTAssertTrue(h.securer.made.isEmpty, label)
                    case .checkingKey:
                        guard case .checkingKey(let check) = h.model.step else {
                            XCTFail("\(label): expected checkingKey, got \(h.model.step)"); continue
                        }
                        XCTAssertEqual(check.pin, pin, label)
                        XCTAssertEqual(check.purpose, .pair, label)
                        XCTAssertNil(check.replacesKey, "\(label): typing never replaces a key")
                        assertNothingSent(h, label)
                    }
                }
            }
        }
    }

    /// The policy lives in Kit: whatever the app does, a link (or the default entry) cannot reach the
    /// replace path, whatever is saved and wherever the saved server is.
    func testALinkCanNeverOfferToReplaceAKeyNorSecureWithAKeyOtherThanTheSavedOne() async throws {
        let savedHosts: [String?] = [address, "10.0.0.9", nil]
        for state in SavedState.allCases {
            for savedHost in savedHosts {
                for key in [serverPin, probedPin] {
                    for arrival in [Arrival.scan, .link, .linkByDefault] {
                        let label = "\(state), saved at \(savedHost ?? "nowhere"), \(key.fingerprint), \(arrival)"
                        var current: (address: String, port: UInt16)?
                        if let savedHost { current = (savedHost, port) }
                        let h = harness(store: InMemoryDeviceCredentialStore(savedCredential(state)),
                                        checks: [.success(offer()), .success(offer(knows: false))],
                                        currentServer: current, signer: FlowSigner())

                        switch arrival {
                        case .scan: await h.model.begin(link: link(pin: key), entry: .scan)
                        case .link: await h.model.begin(link: link(pin: key), entry: .link)
                        default: await h.model.begin(link: link(pin: key))
                        }
                        if case .offeringSecure(let offer) = h.model.step {
                            XCTAssertNil(offer.replacesKey, "\(label): a link never offers to replace a key")
                            await h.model.confirmSecure()
                        }

                        if let saved = savedCredential(state)?.serverPin {
                            for call in h.securer.calls {
                                XCTAssertEqual(call.pin, saved, "\(label): secured only with the key already saved")
                            }
                            if savedHost == address {
                                for call in h.makeServerCalls.calls {
                                    XCTAssertEqual(call.2, saved, "\(label): paired only with the key already saved")
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    func testAPairingNeverReplacesTheKeySavedForThisHost() async throws {
        for secured in [false, true] {
            let credential = pinnedCredential(serverPin, secured: secured)
            let checks: [Result<PairOffer, Error>] = [.success(offer()), .success(offer(knows: true))]

            let other = harness(store: InMemoryDeviceCredentialStore(credential), checks: checks, currentServer: (address, port))
            await other.model.begin(address: address, port: port, code: code, pin: probedPin)
            XCTAssertEqual(other.model.step, .failed(.serverKeyChanged(seen: probedPin.fingerprint), address: address,
                                                     confirmation: nil), "secured \(secured)")
            assertNothingSent(other, "another key for the saved host, secured \(secured)")

            let same = harness(store: InMemoryDeviceCredentialStore(credential), checks: checks, currentServer: (address, port))
            await same.model.begin(address: address, port: port, code: code, pin: serverPin)
            XCTAssertNotNil(try? confirmation(of: same.model), "secured \(secured): the saved key is welcome")
            assertMadeServers(same, [(address, port, serverPin)])

            let elsewhere = harness(store: InMemoryDeviceCredentialStore(credential),
                                    checks: [.success(offer()), .success(offer(knows: false))], currentServer: (address, port))
            await elsewhere.model.begin(address: "10.0.0.9", port: port, code: code, pin: probedPin)
            assertMadeServers(elsewhere, [("10.0.0.9", port, probedPin)])
            XCTAssertNotNil(try? confirmation(of: elsewhere.model), "secured \(secured): another server has its own key")
        }
    }

    // MARK: - (q) Key-first: another key at another address is a different server, never a proof

    /// The saved address spelled the ways a hostile link might, with whether it is the SAME host to the key rule.
    private func spellings(of saved: String) -> [(host: String, port: UInt16, sameHost: Bool)] {
        let o = saved.split(separator: ".").compactMap { Int($0) }
        precondition(o.count == 4)
        let hex = String(format: "%x:%x", o[0] << 8 | o[1], o[2] << 8 | o[3])
        let zeroPadded = o.map { String(format: "%03d", $0) }.joined(separator: ".")
        return [
            (saved, port, true),
            (saved, port + 1, true),
            (saved + ".", port, true),
            ("::ffff:" + saved, port, true),
            ("[::ffff:\(hex)]", port, true),
            ("[::FFFF:\(hex.uppercased())]", port, true),
            (zeroPadded, port, false),
            ("mac.local", port, false),
        ]
    }

    func testAHostileLinkWithAnotherKeyAtASecuredDevicesAddressSendsNoProofCheck() async throws {
        for entry in [KeyEntry.scan, .link] {
            for row in spellings(of: address) {
                let label = "\(entry), \(row.host):\(row.port)"
                let store = InMemoryDeviceCredentialStore(securedCredential)
                let h = harness(store: store, checks: [.success(offer(knows: true)), .success(offer(knows: true))],
                                currentServer: (address, port), signer: FlowSigner())

                await h.model.begin(link: link(host: row.host, port: row.port, pin: probedPin), entry: entry)

                XCTAssertFalse(h.server.checkCalls.contains { $0.proof != nil }, "\(label): no proof for a key that is not the saved one")
                XCTAssertEqual(store.load(), securedCredential, "\(label): unchanged before any confirm")
                if case .confirming(let confirming) = h.model.step {
                    XCTAssertFalse(row.sameHost, "\(label): an alias of the saved host is a changed key, not a pairing")
                    XCTAssertEqual(confirming.existing, .differentServer(oldAddress: address, oldPort: port), label)
                    XCTAssertEqual(confirming.previousKey, serverPin.fingerprint, label)
                    XCTAssertEqual(h.server.checkCalls, [.init(code: code, proof: nil)], "\(label): one check, no second one")

                    await h.model.confirm()

                    let events = h.log.events
                    let wipe = events.firstIndex(of: "effects.wipeContent")
                    let pair = events.firstIndex(of: "server.pair(replace: false)")
                    XCTAssertNotNil(wipe, label)
                    XCTAssertNotNil(pair, label)
                    if let wipe, let pair { XCTAssertLessThan(wipe, pair, "\(label): content is wiped before Pair") }
                    XCTAssertEqual(h.server.pairCalls.map(\.replace), [false], label)
                } else {
                    XCTAssertTrue(row.sameHost, "\(label): another host is a pairing, got \(h.model.step)")
                    XCTAssertEqual(h.model.step,
                                   .failed(.serverKeyChanged(seen: probedPin.fingerprint), address: row.host, confirmation: nil), label)
                    assertNothingSent(h, label)
                }
                if case .confirming = h.model.step { XCTFail("\(label): still confirming after confirm") }
            }
        }
    }

    func testAnotherKeyAtAnotherHostFromAScanOrLinkOfAPinnedDeviceIsADifferentServerWithBothKeysShown() async throws {
        for secured in [false, true] {
            for entry in [KeyEntry.scan, .link] {
                let label = "secured \(secured), \(entry)"
                let credential = pinnedCredential(serverPin, secured: secured)
                let store = InMemoryDeviceCredentialStore(credential)
                let h = harness(store: store, checks: [.success(offer(knows: true)), .success(offer(knows: true))],
                                currentServer: (address, port), signer: FlowSigner())

                await h.model.begin(link: link(host: "10.0.0.9", pin: probedPin), entry: entry)

                let confirming = try confirmation(of: h.model)
                XCTAssertEqual(confirming.existing, .differentServer(oldAddress: address, oldPort: port), label)
                XCTAssertEqual(confirming.previousKey, serverPin.fingerprint, label)
                XCTAssertEqual(confirming.pin, probedPin, label)
                XCTAssertTrue(h.securer.made.isEmpty, "\(label): never offered to secure")
                XCTAssertEqual(store.load(), credential, "\(label): unchanged until confirm")

                await h.model.confirm()

                XCTAssertEqual(store.load()?.serverPin, probedPin, label)
                XCTAssertEqual(h.server.pairCalls.map(\.replace), [false], label)
            }
        }
    }

    func testThePreviousKeyIsOnlyShownWhenTheSavedKeyDiffers() async throws {
        let rows: [(String, DeviceCredential?, ServerPin)] = [
            ("pinless", oldCredential, probedPin),
            ("pinned, the same key at another host", pinnedCredential(serverPin, secured: true), serverPin),
        ]
        for (label, credential, pin) in rows {
            let h = harness(store: InMemoryDeviceCredentialStore(credential),
                            checks: [.success(offer()), .success(offer(knows: false))], currentServer: (address, port))
            await h.model.begin(address: "10.0.0.9", port: port, code: code, pin: pin)
            XCTAssertNil(try confirmation(of: h.model).previousKey, label)
        }
        let fresh = harness()
        await fresh.model.begin(address: "10.0.0.9", port: port, code: code, pin: probedPin)
        XCTAssertNil(try confirmation(of: fresh.model).previousKey, "no pairing")
    }

    /// The new column of the table: another key at another host, for every saved state and every entry.
    func testEveryWayAKeyArrivesAtAnotherHostFollowsTheSameRule() async throws {
        enum OtherHostArrival { case scan, link, typed, settingsReplace }
        let elsewhere = "10.0.0.9"
        for state in SavedState.allCases {
            for arrival in [OtherHostArrival.scan, .link, .typed, .settingsReplace] {
                let label = "\(state), \(arrival), another key at another host"
                let credential = savedCredential(state)
                let store = InMemoryDeviceCredentialStore(credential)
                var current: (address: String, port: UInt16)?
                if state != .unpaired { current = (address, port) }
                let h = harness(store: store, checks: [.success(offer(knows: true)), .success(offer(knows: true))],
                                currentServer: current, probe: .success(probedPin), signer: FlowSigner())
                switch arrival {
                case .scan: await h.model.begin(link: link(host: elsewhere, pin: probedPin), entry: .scan)
                case .link: await h.model.begin(link: link(host: elsewhere, pin: probedPin), entry: .link)
                case .settingsReplace: await h.model.begin(link: link(host: elsewhere, pin: probedPin), entry: .settingsReplace)
                default:
                    await h.model.checkKey(address: elsewhere, port: port, purpose: .pair)
                    h.model.keyMatches()
                    XCTAssertTrue(h.server.checkCalls.isEmpty, "\(label): comparing a key sends nothing")
                    if state == .unpaired { break }
                    await h.model.submitCode(code)
                }
                XCTAssertEqual(store.load(), credential, "\(label): nothing is saved before a confirmation")

                let pinSaved = state == .pinnedNotSecured || state == .secured
                if case .offeringSecure = h.model.step { XCTFail("\(label): a token never goes to another host") }
                if state == .unpaired && arrival == .typed { continue }
                let confirming = try confirmation(of: h.model)
                XCTAssertFalse(h.server.checkCalls.contains { $0.proof != nil }, "\(label): no proof frame")
                XCTAssertEqual(h.server.checkCalls.count, 1, "\(label)")
                XCTAssertNotEqual(confirming.existing, .sameServer, label)
                if state != .unpaired {
                    XCTAssertEqual(confirming.existing, .differentServer(oldAddress: address, oldPort: port), label)
                    XCTAssertEqual(confirming.previousKey, pinSaved ? serverPin.fingerprint : nil, label)
                    XCTAssertTrue(h.securer.made.isEmpty, "\(label): never offered to secure")
                } else {
                    XCTAssertEqual(confirming.existing, PairingReplacement.none, label)
                    XCTAssertNil(confirming.previousKey, label)
                }

                await h.model.confirm()

                XCTAssertEqual(store.load()?.serverPin, probedPin, "\(label): the pin changes only through the confirm")
                if state != .unpaired {
                    XCTAssertEqual(h.server.pairCalls.map(\.replace), [false], label)
                    let events = h.log.events
                    XCTAssertLessThan(try XCTUnwrap(events.firstIndex(of: "effects.wipeContent")),
                                      try XCTUnwrap(events.firstIndex(of: "server.pair(replace: false)")), label)
                }
            }
        }
    }

    // MARK: - (q2) A reinstall: a saved key, no saved address, another key arrives

    /// The Keychain outlived the app (a pin is saved) and UserDefaults did not (no saved address). A code
    /// with another key arrives by scan, by link, or typed after a key compare.
    private func reinstalled(secured: Bool, arrival: Arrival)
        async -> (h: Harness, store: InMemoryDeviceCredentialStore, credential: DeviceCredential) {
        let credential = pinnedCredential(serverPin, secured: secured)
        let store = InMemoryDeviceCredentialStore(credential)
        // A hostile server that would claim to know the device, if it were ever asked.
        let h = harness(store: store, checks: [.success(offer(knows: true)), .success(offer(knows: true))],
                        currentServer: nil, probe: .success(probedPin))
        switch arrival {
        case .scan:
            await h.model.begin(link: link(pin: probedPin), entry: .scan)
        case .link:
            await h.model.begin(link: link(pin: probedPin), entry: .link)
        default:
            await h.model.checkKey(address: address, port: port, purpose: .pair)
            h.model.keyMatches()
            await h.model.submitCode(code)
        }
        return (h, store, credential)
    }

    func testAReinstalledPhoneMeetingAnotherKeyIsADifferentServerPairingNamingTheOldKeyAndSendingNoProof() async throws {
        for secured in [false, true] {
            for arrival in [Arrival.scan, .link, .typed] {
                let label = "secured \(secured), \(arrival)"
                let (h, store, credential) = await reinstalled(secured: secured, arrival: arrival)

                let confirming = try confirmation(of: h.model)
                XCTAssertEqual(confirming.existing, .differentServerNoAddress, label)
                XCTAssertEqual(confirming.previousKey, serverPin.fingerprint, "\(label): the key this phone had pinned")
                XCTAssertEqual(confirming.pin, probedPin, label)
                XCTAssertEqual(confirming.address, address, label)
                XCTAssertEqual(confirming.port, port, label)
                XCTAssertEqual(h.server.checkCalls, [.init(code: code, proof: nil)], "\(label): one PairCheck, no proof")
                assertMadeServers(h, [(address, port, probedPin)])
                XCTAssertTrue(h.securer.made.isEmpty && h.securer.calls.isEmpty, "\(label): never secured")
                XCTAssertEqual(h.log.count("effects."), 0, "\(label): nothing stopped, wiped or restarted yet")
                XCTAssertEqual(store.load(), credential, "\(label): unchanged until confirm")
            }
        }
    }

    func testConfirmingAReinstalledPhonesDifferentServerPairingWipesBeforePairAndReplacesTheOldPairingLocally() async throws {
        for secured in [false, true] {
            for arrival in [Arrival.scan, .link, .typed] {
                let label = "secured \(secured), \(arrival)"
                let (h, store, credential) = await reinstalled(secured: secured, arrival: arrival)
                _ = try confirmation(of: h.model)
                let beforeConfirm = h.log.events.count

                await h.model.confirm()

                XCTAssertEqual(Array(h.log.events.dropFirst(beforeConfirm)), [
                    "effects.wipeContent",
                    "effects.stopCurrentClient",
                    "server.pair(replace: false)",
                    "effects.didPair",
                ], "\(label): the other server's content goes before Pair; there is no old server to tell")
                XCTAssertEqual(h.server.pairCalls.map(\.replace), [false], label)
                XCTAssertEqual(h.log.count("effects.unpairFromOldServer"), 0, label)
                XCTAssertTrue(h.effects.unpaired.isEmpty, "\(label): no address to tell, and the new address is never it")
                let saved = try XCTUnwrap(store.load(), label)
                XCTAssertEqual(saved.serverPin, probedPin, "\(label): the old pairing is gone locally")
                XCTAssertNotEqual(saved, credential, label)
                XCTAssertEqual(saved.deviceId, "dev-new", label)
                XCTAssertEqual(h.model.step, .succeeded(name: "Paired Name"), label)
            }
        }
    }

    func testCancellingAReinstalledPhonesDifferentServerPairingChangesNothing() async throws {
        for secured in [false, true] {
            for arrival in [Arrival.scan, .link, .typed] {
                let label = "secured \(secured), \(arrival)"
                let (h, store, credential) = await reinstalled(secured: secured, arrival: arrival)
                _ = try confirmation(of: h.model)

                h.model.reset()
                await h.model.confirm()

                XCTAssertEqual(h.model.step, .idle, label)
                XCTAssertEqual(store.load(), credential, "\(label): the saved pairing is byte for byte as it was")
                XCTAssertEqual(h.log.count("effects.wipeContent"), 0, "\(label): nothing is wiped")
                XCTAssertEqual(h.log.count("effects."), 0, "\(label): nothing stopped or restarted")
                XCTAssertTrue(h.server.pairCalls.isEmpty, "\(label): the code is not used up")
                XCTAssertTrue(h.effects.didPairCalls.isEmpty, label)
            }
        }
    }

    // MARK: - (r) A pinless pairing proves itself only to a key someone verified

    func testAPinlessPairingWithATypedAndComparedKeyStillSendsTheProof() async throws {
        let h = harness(store: InMemoryDeviceCredentialStore(oldCredential),
                        checks: [.success(offer()), .success(offer(knows: true))], currentServer: (address, port),
                        probe: .success(probedPin))
        await h.model.checkKey(address: address, port: port, purpose: .pair)
        h.model.keyMatches()

        await h.model.submitCode(code)

        XCTAssertNotNil(h.server.checkCalls.last?.proof)
        XCTAssertEqual(try confirmation(of: h.model).existing, .sameServer)
    }

    func testTheEntryDecidesWhetherAPinlessPairingProvesItselfWhenPairingDirectly() async throws {
        let rows: [(KeyEntry, Bool)] = [(.scan, true), (.typed, true), (.settingsReplace, true), (.link, false)]
        for (entry, proves) in rows {
            let h = harness(store: InMemoryDeviceCredentialStore(oldCredential),
                            checks: [.success(offer()), .success(offer(knows: true))], currentServer: (address, port))
            await h.model.begin(address: address, port: port, code: code, pin: probedPin, entry: entry)
            XCTAssertEqual(h.server.checkCalls.contains { $0.proof != nil }, proves, "\(entry)")
            XCTAssertEqual(try confirmation(of: h.model).existing,
                           proves ? .sameServer : .differentServer(oldAddress: address, oldPort: port), "\(entry)")
        }
    }

    // MARK: - (r2) A pinless pairing's token and proof go only to its saved host AND port

    /// A code meeting a pinless pairing: by scan, by link, or typed after a key compare, at `host:port`.
    /// `pin` is the key the code carries (scan, link) or the key the probe read (typed).
    private func meetPinless(_ arrival: Arrival, host: String, port meetingPort: UInt16, pin: ServerPin,
                             store: DeviceCredentialStore) async -> Harness {
        let h = harness(store: store, checks: [.success(offer()), .success(offer(knows: true))],
                        currentServer: (address, port), probe: .success(pin))
        switch arrival {
        case .scan:
            await h.model.begin(link: link(host: host, port: meetingPort, pin: pin), entry: .scan)
        case .link:
            await h.model.begin(link: link(host: host, port: meetingPort, pin: pin), entry: .link)
        default:
            await h.model.checkKey(address: host, port: meetingPort, purpose: .pair)
            h.model.keyMatches()
            await h.model.submitCode(code)
        }
        return h
    }

    func testAPinlessPairingMeetingACodeAtItsSavedHostAndPortIsOfferedSecureOrProvesItselfForATypedKey() async throws {
        for arrival in [Arrival.scan, .link, .typed] {
            let label = "\(arrival), saved host, saved port"
            let store = InMemoryDeviceCredentialStore(oldCredential)
            let pin = arrival == .typed ? probedPin : serverPin
            let h = await meetPinless(arrival, host: address, port: port, pin: pin, store: store)

            if arrival == .typed {
                let confirming = try confirmation(of: h.model)
                XCTAssertEqual(confirming.existing, .sameServer, "\(label): the compared key at the saved server")
                XCTAssertEqual(h.server.checkCalls.count, 2, "\(label): the proof check on the same socket")
                XCTAssertEqual(h.server.checkCalls.last?.proof,
                               PairingClient.proof(token: oldCredential.token, challenge: "chal-1", code: code), label)
                XCTAssertTrue(h.securer.made.isEmpty, label)
                continue
            }

            guard case .offeringSecure(let offered) = h.model.step else {
                XCTFail("\(label): expected offeringSecure, got \(h.model.step)"); continue
            }
            XCTAssertEqual(offered.address, address, label)
            XCTAssertEqual(offered.port, port, label)
            XCTAssertEqual(offered.pin, pin, label)
            assertNothingSent(h, label)

            await h.model.confirmSecure()

            XCTAssertEqual(h.securer.made.count, 1, label)
            XCTAssertEqual(h.securer.made.first?.address, address, label)
            XCTAssertEqual(h.securer.made.first?.port, port, label)
            XCTAssertEqual(h.securer.calls.first?.pin, pin, label)
            XCTAssertEqual(h.model.step, .secured, label)
        }
    }

    func testAPinlessPairingMeetingACodeAtAnotherPortOfItsSavedHostIsADifferentServerWithNoSecureAndNoProof() async throws {
        let otherPort = port + 1
        for arrival in [Arrival.scan, .link, .typed] {
            let label = "\(arrival), saved host, port \(otherPort)"
            let store = InMemoryDeviceCredentialStore(oldCredential)
            let pin = arrival == .typed ? probedPin : serverPin
            let h = await meetPinless(arrival, host: address, port: otherPort, pin: pin, store: store)

            if case .offeringSecure = h.model.step { XCTFail("\(label): a token never goes to another port") }
            let confirming = try confirmation(of: h.model)
            XCTAssertEqual(confirming.existing, .differentServer(oldAddress: address, oldPort: port), label)
            XCTAssertEqual(confirming.port, otherPort, label)
            XCTAssertEqual(h.server.checkCalls, [.init(code: code, proof: nil)], "\(label): one PairCheck, no proof")
            assertMadeServers(h, [(address, otherPort, pin)])
            XCTAssertTrue(h.securer.made.isEmpty && h.securer.calls.isEmpty, "\(label): never secured")
            XCTAssertEqual(store.load(), oldCredential, "\(label): unchanged until confirm")

            // Nothing the person can tap secures it either.
            await h.model.confirmSecure()
            XCTAssertNotNil(try? confirmation(of: h.model), "\(label): still waiting on the pairing confirmation")
            XCTAssertTrue(h.securer.made.isEmpty && h.securer.calls.isEmpty, "\(label): confirmSecure secured nothing")
            XCTAssertEqual(store.load(), oldCredential, "\(label): still unchanged")

            // Confirming is a pairing at the other port: the content goes first, and no proof was ever made.
            await h.model.confirm()
            XCTAssertEqual(h.server.pairCalls.map(\.replace), [false], label)
            let events = h.log.events
            XCTAssertLessThan(try XCTUnwrap(events.firstIndex(of: "effects.wipeContent"), label),
                              try XCTUnwrap(events.firstIndex(of: "server.pair(replace: false)"), label), label)
            XCTAssertTrue(h.server.checkCalls.allSatisfy { $0.proof == nil }, "\(label): no proof, even after Pair")
        }
    }

    // MARK: - (s) On the real wire, a key nobody verified collects nothing

    private func wireHarness(store: DeviceCredentialStore, current: (address: String, port: UInt16)?)
        -> (model: PairingFlowModel, wire: WireRecorder, log: EventLog) {
        let log = EventLog()
        let wire = WireRecorder()
        let effects = FakePairingEffects(log: log, currentServer: current)
        effects.rotationSigner = FlowSigner()
        let securer = FakeSecurer(log: log, outcome: .rotated)
        let model = PairingFlowModel(kind: .iphone, credentials: store, effects: effects,
                                     probe: FakeKeyProbe(.failure(.unreachable)),
                                     makeSecurer: { securer.make($0, $1) }) { address, port, pin in
            PairingClient(host: address, port: port, transportPin: pin, probe: FakeLocalNetworkProbe(),
                          responseTimeout: 3, makeChannel: wire.make)
        }
        return (model, wire, log)
    }

    /// The real `PairingClient` over a recording channel: every frame is scanned for the token, its
    /// SHA-256 in hex, base64 and base64url, and the D6 proof.
    func testNoFrameSentToAKeyThatIsNotTheSavedOneCarriesTheTokenItsHashOrTheProof() async throws {
        let token = securedCredential.token
        let digest = SHA256.hash(data: Data(token.utf8))
        let hex = digest.map { String(format: "%02x", $0) }.joined()
        let base64 = Data(digest).base64EncodedString()
        let base64URL = base64.replacingOccurrences(of: "+", with: "-").replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")
        let proof = PairingClient.proof(token: token, challenge: "chal-evil", code: code)
        let secrets = [token, hex, base64, base64URL, proof]

        for entry in [KeyEntry.scan, .link] {
            for row in spellings(of: address) {
                let label = "\(entry), \(row.host):\(row.port)"
                let (model, wire, _) = wireHarness(store: InMemoryDeviceCredentialStore(securedCredential),
                                                   current: (address, port))
                await model.begin(link: link(host: row.host, port: row.port, pin: probedPin), entry: entry)
                if case .confirming = model.step { await model.confirm() }

                for channel in wire.channels {
                    XCTAssertEqual(channel.pin, probedPin, "\(label): the socket is pinned to the offered key")
                    XCTAssertNil(channel.bearer, "\(label): no Authorization on a pairing socket")
                }
                for frame in wire.frames {
                    for secret in secrets {
                        XCTAssertFalse(frame.contains(secret), "\(label): a frame carries \(secret): \(frame)")
                    }
                    XCTAssertFalse(frame.contains("\"proof\""), "\(label): a proof field was sent: \(frame)")
                }
                if !row.sameHost {
                    XCTAssertEqual(wire.frames.filter { $0.contains("pair_check") }.count, 1, "\(label)")
                }
            }
        }
    }

    /// The control: the same wire does carry the proof to the saved key, so the scan above can bite.
    func testTheSameWireCarriesTheProofToTheSavedKey() async throws {
        let (model, wire, _) = wireHarness(store: InMemoryDeviceCredentialStore(securedCredential),
                                           current: (address, port))
        await model.begin(link: link(pin: serverPin), entry: .link)

        XCTAssertTrue(wire.frames.contains { $0.contains("\"proof\"") }, "frames: \(wire.frames)")
    }

    // MARK: - (t) On every real connection (securer, key probe, pairing), secrets go only where they may

    /// Where a code is met, relative to the saved server (the phone talks to `address:port`).
    private enum Meeting: CaseIterable {
        case savedHostAndPort, savedHostAnotherPort, anotherHost
    }

    private func place(_ meeting: Meeting) -> (host: String, port: UInt16) {
        switch meeting {
        case .savedHostAndPort: return (address, port)
        case .savedHostAnotherPort: return (address, port + 1)
        case .anotherHost: return ("10.0.0.9", port)
        }
    }

    private struct WireRow {
        let label: String
        let arrival: Arrival
        /// The token (and the D6 proof) may reach this row's key: the saved pin is the key, or a pinless
        /// pairing meets it at its saved host AND port.
        let allowed: Bool
        let key: ServerPin
        let token: String
        let step: PairingStep
        let pairing: WireRecorder
        let securer: SecurerWire
        let probe: [RecordedRequest]
        let probeConfigurationHeaders: [[String: String]]

        /// The D6 proof the hostile pairing server's challenge would get.
        func proof(code: String) -> String {
            PairingClient.proof(token: token, challenge: "chal-evil", code: code)
        }
    }

    /// Drives one row to its end over three REAL connection types, each with a recorder under it: the
    /// pairing client (`WireRecorder`, a server that claims to know every device), `DeviceSecurer` (a real
    /// `WebSocketChannel`'s upgrade request, never resumed) and `ServerKeyProbe` (a URLProtocol that
    /// records and fails the request). The phone is paired at `address:port`.
    private func runWireRow(_ state: SavedState, _ key: OfferedKey, _ arrival: Arrival, _ meeting: Meeting)
        async throws -> WireRow {
        let label = "\(state), \(key), \(arrival), \(meeting)"
        let credential = try XCTUnwrap(savedCredential(state), label)
        let pin = try XCTUnwrap(offeredPin(key), label)
        let target = place(meeting)
        let store = InMemoryDeviceCredentialStore(credential)
        RecordingProbeProtocol.store.reset()

        let pairing = WireRecorder()
        let securerWire = SecurerWire()
        let effects = FakePairingEffects(log: EventLog(), currentServer: (address, port))
        let model = PairingFlowModel(kind: .iphone, credentials: store, effects: effects,
                                     probe: recordingProbe(answering: pin),
                                     makeSecurer: { host, securerPort in
                                         let securer = DeviceSecurer(host: host, port: securerPort, credentials: store,
                                                                     timeout: 2)
                                         securer.makeChannel = securerWire.make
                                         return securer
                                     }) { host, serverPort, pinned in
            PairingClient(host: host, port: serverPort, transportPin: pinned, probe: FakeLocalNetworkProbe(),
                          responseTimeout: 3, makeChannel: pairing.make)
        }

        switch arrival {
        case .scan:
            await model.begin(link: link(host: target.host, port: target.port, pin: pin), entry: .scan)
        case .link:
            await model.begin(link: link(host: target.host, port: target.port, pin: pin), entry: .link)
        default:
            await model.checkKey(address: target.host, port: target.port, purpose: .pair)
            model.keyMatches()
            await model.submitCode(code)
        }
        switch model.step {
        case .offeringSecure: await model.confirmSecure()
        case .confirming: await model.confirm()
        default: break
        }

        let allowed: Bool
        if let saved = credential.serverPin { allowed = saved.matches(pin) } else { allowed = meeting == .savedHostAndPort }
        return WireRow(label: label, arrival: arrival, allowed: allowed, key: pin, token: credential.token,
                       step: model.step, pairing: pairing, securer: securerWire,
                       probe: RecordingProbeProtocol.store.requests,
                       probeConfigurationHeaders: RecordingProbeProtocol.store.configurationHeaders)
    }

    /// Every saved state with a pairing x both keys x scan, link and typed x every place a code can be met.
    private func forEachWireRow(_ body: (WireRow) throws -> Void) async throws {
        for state in [SavedState.pinless, .pinnedNotSecured, .secured] {
            for key in [OfferedKey.same, .different] {
                for arrival in [Arrival.scan, .link, .typed] {
                    for meeting in Meeting.allCases {
                        try body(try await runWireRow(state, key, arrival, meeting))
                    }
                }
            }
        }
    }

    /// The key probe reads a key and nothing else: no Authorization header, nothing derived from the
    /// token, on any request it makes and in its session configuration, whatever is saved.
    func testTheKeyProbeConnectionNeverCarriesAnAuthorizationHeaderOrAnySecret() async throws {
        var typedRows = 0
        try await forEachWireRow { row in
            let secrets = tokenForms(row.token) + [row.proof(code: code)]
            if row.arrival == .typed {
                typedRows += 1
                XCTAssertEqual(row.probe.count, 1, "\(row.label): exactly one probe request, and the recorder saw it")
                XCTAssertEqual(row.probeConfigurationHeaders.count, 1, "\(row.label): the session configuration was seen")
                if let request = row.probe.first {
                    XCTAssertTrue(request.url.hasSuffix("/v1/tls-probe"), "\(row.label): \(request.url)")
                    XCTAssertTrue(request.url.hasPrefix("https://"), "\(row.label): \(request.url)")
                }
            } else {
                XCTAssertTrue(row.probe.isEmpty, "\(row.label): only a typed address is probed")
                XCTAssertTrue(row.probeConfigurationHeaders.isEmpty, "\(row.label): no probe session was made")
            }
            for request in row.probe {
                XCTAssertNil(request.authorization, "\(row.label): the probe carries no Authorization: \(request.headers)")
                XCTAssertFalse(request.hasAuthorization, "\(row.label): \(request.headers)")
                for text in request.allTexts {
                    for secret in secrets {
                        XCTAssertFalse(text.contains(secret), "\(row.label): the probe request carries a secret: \(text)")
                    }
                }
            }
            for headers in row.probeConfigurationHeaders {
                XCTAssertFalse(headers.keys.contains { $0.lowercased() == "authorization" },
                               "\(row.label): the probe session sets default headers \(headers)")
                for text in headers.flatMap({ [$0.key, $0.value] }) {
                    for secret in secrets {
                        XCTAssertFalse(text.contains(secret), "\(row.label): a probe session header carries a secret")
                    }
                }
            }
        }
        XCTAssertEqual(typedRows, 18, "3 saved states x 2 keys x 3 places")
    }

    /// The token (securer's Authorization header) and the D6 proof (pairing socket) go only to a key this
    /// phone has verified: the saved pin that matches, or, for a pinless pairing, its saved host AND port.
    func testTheTokenAndTheProofReachOnlyTheSavedKeyOrAPinlessPairingsSavedHostAndPort() async throws {
        try await forEachWireRow { row in
            let forms = tokenForms(row.token)
            let proof = row.proof(code: code)
            XCTAssertTrue(isSettled(row.step), "\(row.label): driven to its end, got \(row.step)")

            // The securer's connection: a real upgrade request.
            if !row.allowed {
                XCTAssertTrue(row.securer.channels.isEmpty, "\(row.label): nothing was opened to secure this key")
            }
            for channel in row.securer.channels {
                guard let request = channel.request else { XCTFail("\(row.label): no upgrade request recorded"); continue }
                if row.allowed {
                    XCTAssertTrue(request.authorization == nil || request.authorization == "Bearer \(row.token)",
                                  "\(row.label): \(String(describing: request.authorization))")
                } else {
                    XCTAssertNil(request.authorization, "\(row.label): the token went to a key nobody verified")
                    XCTAssertFalse(request.hasAuthorization, "\(row.label): \(request.headers)")
                }
                for text in request.textsExceptAuthorizationValue {
                    for secret in forms + [proof] {
                        XCTAssertFalse(text.contains(secret), "\(row.label): the upgrade request carries a secret: \(text)")
                    }
                }
                let frameSecrets: [String] = row.allowed ? forms : forms + [proof]
                for frame in channel.sent {
                    for secret in frameSecrets {
                        XCTAssertFalse(frame.contains(secret), "\(row.label): a securing frame carries a secret: \(frame)")
                    }
                    if !row.allowed { XCTAssertFalse(frame.contains("\"proof\""), "\(row.label): \(frame)") }
                }
            }

            // The pairing connection: never an Authorization, the token never even hashed, the proof only
            // where allowed.
            for channel in row.pairing.channels {
                XCTAssertEqual(channel.pin, row.key, "\(row.label): the socket is pinned to the offered key")
                XCTAssertNil(channel.bearer, "\(row.label): no Authorization on a pairing socket")
            }
            for frame in row.pairing.frames {
                for secret in forms {
                    XCTAssertFalse(frame.contains(secret), "\(row.label): a pairing frame carries \(secret): \(frame)")
                }
                if !row.allowed {
                    XCTAssertFalse(frame.contains(proof), "\(row.label): the proof went to a key nobody verified: \(frame)")
                    XCTAssertFalse(frame.contains("\"proof\""), "\(row.label): a proof field was sent: \(frame)")
                }
            }
        }
    }

    /// The control: the same recorders do see `Bearer <token>` for a pinless pairing at its saved host and
    /// port, so the scans above can bite.
    func testTheSecurersConnectionCarriesTheBearerTokenForAPinlessPairingAtItsSavedHostAndPort() async throws {
        let row = try await runWireRow(.pinless, .same, .link, .savedHostAndPort)

        XCTAssertTrue(row.allowed)
        XCTAssertEqual(row.step, .secured)
        XCTAssertEqual(row.securer.channels.count, 1)
        let channel = try XCTUnwrap(row.securer.channels.first)
        let request = try XCTUnwrap(channel.request, "the real channel's upgrade request")
        XCTAssertEqual(request.authorization, "Bearer \(row.token)")
        XCTAssertEqual(channel.host, address)
        XCTAssertEqual(channel.port, port)
        XCTAssertEqual(channel.pin, serverPin, "the securing socket is pinned to the code's key")
        XCTAssertEqual(channel.bearer, row.token)
        XCTAssertTrue(request.url.contains("\(address):\(port)"), request.url)
        XCTAssertFalse(request.url.contains(row.token), "the token is in the header, never the URL")
        XCTAssertTrue(channel.sent.contains { wireType($0) == "device_rotate_token" && $0.contains(code) },
                      "the code goes in device_rotate_token: \(channel.sent)")
        XCTAssertFalse(channel.sent.contains { $0.contains(row.token) }, "the token is never in a frame")
        XCTAssertTrue(row.pairing.channels.isEmpty, "the code never goes on a pairing socket")
        XCTAssertTrue(row.probe.isEmpty)
    }
}
