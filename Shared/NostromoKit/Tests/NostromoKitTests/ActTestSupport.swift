// NostromoKit — ActTestSupport.swift
//
// The doubles and helpers the Act tier's tests share (slice 4): a transport that logs every frame
// the phone sends and reports the primary's `Welcome.features`, an authenticator that records its
// prompts and can be held mid-prompt, a context that counts `invalidate()`, a clock the test moves
// by hand (monotonic and wall apart, so a wall-clock jump can be told from elapsed time), and `ActRig`,
// which wires a software key, a session, a client and the grant store the way `DaemonStore` does.
//
// Nothing here asserts a behavior of its own, except that waiting helpers fail the test on timeout.
// No test uses the Secure Enclave: there is none in CI.

import XCTest
import Combine
import CryptoKit
import LocalAuthentication
import SwiftUI
@testable import NostromoKit

// MARK: - Transport

/// A transport that logs every message sent (the JSON it encodes to, with sorted keys so two sends of
/// one envelope can be compared byte for byte) and publishes the frames a paired phone receives.
@MainActor
final class ActFakeTransport: DaemonTransport {
    let connectedSubject = CurrentValueSubject<Bool, Never>(true)
    let stateSubject = CurrentValueSubject<ConnectionState, Never>(.connected)
    let frames = PassthroughSubject<HostedServerMsg, Never>()
    /// `Welcome.features` of the primary. Includes "act" unless a test takes it away.
    var features: Set<String> = ["act"]
    /// `Welcome.host` of the primary: what a decision of its own sessions is signed for.
    var primaryHostName: String?
    /// True while the transport remakes a link the app ended on purpose.
    let quietSubject = CurrentValueSubject<Bool, Never>(false)
    var quietReconnectPublisher: AnyPublisher<Bool, Never> { quietSubject.eraseToAnyPublisher() }

    private struct Logged {
        let type: String
        let data: Data
        let object: [String: Any]
    }
    private var log: [Logged] = []

    var connected: Bool { connectedSubject.value }
    var connectedPublisher: AnyPublisher<Bool, Never> { connectedSubject.eraseToAnyPublisher() }
    var framePublisher: AnyPublisher<HostedServerMsg, Never> { frames.eraseToAnyPublisher() }
    var connectionStatePublisher: AnyPublisher<ConnectionState, Never> { stateSubject.eraseToAnyPublisher() }

    func start() {}
    func stop() {}

    func send(_ msg: some Encodable) {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        guard let data = try? encoder.encode(msg),
              let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any] else { return }
        log.append(Logged(type: object["type"] as? String ?? "", data: data, object: object))
    }

    /// Everything sent, as JSON objects, in order.
    var sent: [[String: Any]] { log.map(\.object) }
    var sentTypes: [String] { log.map(\.type) }
    func sends(_ type: String) -> [[String: Any]] { log.filter { $0.type == type }.map(\.object) }
    /// The exact bytes of each frame of `type`.
    func sendData(_ type: String) -> [Data] { log.filter { $0.type == type }.map(\.data) }
    func clearSent() { log = [] }
}

// MARK: - Authentication

/// An `LAContext` that counts how often it was invalidated.
final class SpyContext: LAContext {
    private(set) var invalidateCount = 0

    override func invalidate() {
        invalidateCount += 1
        super.invalidate()
    }
}

/// Stands in for Face ID and the passcode. It records every prompt; a test scripts the answer, or
/// holds the prompt open (`.suspend`) and answers it later with `resumePending`.
final class FakeAuthenticator: ActAuthenticator {
    enum Mode {
        /// Passes with a fresh `SpyContext` (kept in `contexts`).
        case succeed
        /// The operator fails or cancels.
        case fail
        /// The prompt stays up until `resumePending`.
        case suspend
    }

    private let lock = NSLock()
    private var scriptedMode: Mode = .succeed
    private var recordedReasons: [String] = []
    private var issued: [SpyContext] = []
    private var pending: [CheckedContinuation<LAContext?, Never>] = []

    var mode: Mode {
        get { lock.withLock { scriptedMode } }
        set { lock.withLock { scriptedMode = newValue } }
    }
    /// How many times the operator was asked.
    var callCount: Int { lock.withLock { recordedReasons.count } }
    var reasons: [String] { lock.withLock { recordedReasons } }
    /// The contexts handed out by `.succeed`, oldest first.
    var contexts: [SpyContext] { lock.withLock { issued } }
    /// Prompts that are up and unanswered.
    var pendingCount: Int { lock.withLock { pending.count } }

    func authenticate(reason: String) async -> LAContext? {
        let current = lock.withLock { () -> Mode in
            recordedReasons.append(reason)
            return scriptedMode
        }
        switch current {
        case .fail:
            return nil
        case .succeed:
            let context = SpyContext()
            lock.withLock { issued.append(context) }
            return context
        case .suspend:
            return await withCheckedContinuation { (continuation: CheckedContinuation<LAContext?, Never>) in
                lock.withLock { pending.append(continuation) }
            }
        }
    }

    /// Answers every open prompt with `context` (nil is a failure or a cancel).
    func resumePending(with context: LAContext?) {
        let open = lock.withLock { () -> [CheckedContinuation<LAContext?, Never>] in
            let all = pending
            pending = []
            return all
        }
        for continuation in open { continuation.resume(returning: context) }
    }
}

// MARK: - Time

/// The clocks of `ActClock`, moved by hand. `advance` moves the monotonic clock only; `wallMs` is the
/// device's wall clock, which a test may jump without moving the monotonic one. `date` is the
/// `Date` the grant store and the draft store read.
final class ActTestTime {
    let base = ContinuousClock.now
    var offset: Duration = .zero
    var wallMs: UInt64 = 1_700_000_000_000
    var date = Date(timeIntervalSince1970: 1_800_000_000)

    var instant: ContinuousClock.Instant { base + offset }

    func advance(seconds: Int) { offset += .seconds(seconds) }
    func advance(milliseconds: Int) { offset += .milliseconds(milliseconds) }

    func makeClock() -> ActClock {
        ActClock(wallMs: { [self] in self.wallMs }, monotonic: { [self] in self.instant })
    }
}

// MARK: - The rig

/// `UIApplication.isProtectedDataAvailable`, by hand: what the store is told when it asks.
@MainActor
final class ActProtectedDataFlag {
    var isAvailable: Bool
    init(isAvailable: Bool = true) { self.isAvailable = isAvailable }
}

/// Everything `DaemonStore` wires for Act, with the software pieces and the fakes above.
@MainActor
final class ActRig {
    /// The primary's time every rig is synced to by `putAtAct` / `feedState` (ms).
    static let serverTimeMs: UInt64 = 1_795_000_000_000

    let privateKey: P256.Signing.PrivateKey
    /// `UIApplication.protectedDataDidBecomeAvailableNotification`, by hand.
    let protectedData: PassthroughSubject<Void, Never>
    let transport: ActFakeTransport
    let keyStore: SoftwareActKeyStore
    let authenticator: FakeAuthenticator
    let time: ActTestTime
    let clock: ActClock
    let session: ActSession
    let client: DeviceActClient
    let store: DeviceActStore
    let credential: DeviceCredential
    private let protectedDataFlag: ActProtectedDataFlag

    /// Whether the phone says protected data is available now (the phone is unlocked). A test moves it
    /// by hand; to tell the store protected data has just become available, also send on `protectedData`.
    var protectedDataAvailableNow: Bool {
        get { protectedDataFlag.isAvailable }
        set { protectedDataFlag.isAvailable = newValue }
    }

    /// `hasKey`: the key store holds this device's key (otherwise it is empty). `active`: the app's
    /// scene phase is `.active` (otherwise it is left at the session's `.inactive` default).
    /// `keyReadable: false`: every read fails as a locked phone's Keychain does. `loadError`: every read
    /// fails with this instead (from the first, the store's own at launch included).
    init(hasKey: Bool = true, connected: Bool = true, features: Set<String> = ["act"], active: Bool = true,
         deviceName: String = "Ada's iPhone", hasCredential: Bool = true, keyReadable: Bool = true,
         protectedDataAvailable: Bool = true, loadError: Error? = nil) {
        let key = P256.Signing.PrivateKey()
        let keys = SoftwareActKeyStore(key: hasKey ? key : nil)
        keys.failLoad = !keyReadable
        keys.loadError = loadError
        let protectedDataFlag = ActProtectedDataFlag(isAvailable: protectedDataAvailable)
        let transport = ActFakeTransport()
        transport.connectedSubject.send(connected)
        transport.features = features
        let authenticator = FakeAuthenticator()
        let time = ActTestTime()
        let clock = time.makeClock()
        let session = ActSession(authenticator: authenticator, keyStore: keys)
        let credential = DeviceCredential(token: "tok_test", deviceId: "dev_0000000000000000000000",
                                          serverId: "srv-1", name: deviceName)
        let client = DeviceActClient(transport: transport, session: session, clock: clock,
                                     deviceId: { hasCredential ? credential.deviceId : nil })
        let protectedData = PassthroughSubject<Void, Never>()
        let store = DeviceActStore(transport: transport, client: client, session: session, keyStore: keys,
                                   authenticator: authenticator, clock: clock,
                                   credential: { hasCredential ? credential : nil },
                                   protectedDataAvailable: protectedData.eraseToAnyPublisher(),
                                   isProtectedDataAvailable: { [protectedDataFlag] in protectedDataFlag.isAvailable },
                                   now: { [time] in time.date })
        if active { session.scenePhaseChanged(to: .active) }
        self.protectedData = protectedData
        self.protectedDataFlag = protectedDataFlag
        self.privateKey = key
        self.transport = transport
        self.keyStore = keys
        self.authenticator = authenticator
        self.time = time
        self.clock = clock
        self.session = session
        self.client = client
        self.store = store
        self.credential = credential
    }

    /// The key id of the key this rig was built with (held by the store only when `hasKey`).
    var keyId: String { ActFingerprint.keyId(privateKey.publicKey.x963Representation) }
    var publicKeyX963: Data { privateKey.publicKey.x963Representation }

    /// A signer on the key store's key, as the Act session hands one to an action.
    var ownSigner: any ActSigner {
        guard let signer = (try? keyStore.load(context: LAContext())) ?? nil else {
            preconditionFailure("this rig has no key")
        }
        return signer
    }

    /// A `device_act_state` from the primary.
    func feedState(tier: ActTier, keyId: String? = nil, hostsAccepted: [String] = [], alert: ActAlert? = nil,
                   serverTimeMs: UInt64 = ActRig.serverTimeMs) {
        store.handle(HostedServerMsg(host: nil, msg: .deviceActState(
            DeviceActStateWire(tier: tier, keyId: keyId, hostsAccepted: hostsAccepted,
                               serverTimeMs: serverTimeMs, alert: alert))))
    }

    /// Act held under this device's own key, accepted by `hostsAccepted`.
    func putAtAct(hostsAccepted: [String] = ["studio"]) {
        feedState(tier: .act, keyId: keyId, hostsAccepted: hostsAccepted)
    }

    /// A `device_act_offer` from the primary, open for ten minutes of the rig's `date`.
    func feedOffer(grantId: String = "grant-1", challenge: String = "challenge-1", expiresIn: TimeInterval = 600) {
        store.handle(HostedServerMsg(host: nil, msg: .deviceActOffer(
            DeviceActOfferWire(grantId: grantId, challenge: challenge,
                               expiresAt: time.date.addingTimeInterval(expiresIn)))))
    }

    /// Opens an Act session (the authenticator must be answering `.succeed`).
    func unlock() async {
        session.perform { _ in }
        await actEventually("the Act session unlocks") { self.session.isUnlocked }
    }

    /// The link goes up or down; the main run loop turns so every subscriber has heard.
    func setConnected(_ up: Bool) async {
        transport.connectedSubject.send(up)
        await actPump()
    }

    /// The token the rig's chat view registers under.
    let rigScreenToken = UUID()

    /// A `HostedChatActions` on this rig. Lets the run loop turn so the transport's first `connected`
    /// value (delivered one hop later) has arrived before the test acts.
    func makeActions(host: String = "studio", tag: String = "cody-1",
                     drafts: ActDraftStore? = nil) async -> HostedChatActions {
        let actions = HostedChatActions(host: host, tag: tag, transport: transport, client: client,
                                        store: store, session: session, clock: clock, drafts: drafts)
        actions.setScreenShown(true, token: rigScreenToken)
        await actPump()
        return actions
    }
}

// MARK: - Waiting

/// Lets the main run loop turn a few times (the stores' sinks hop to it).
@MainActor
func actPump() async {
    for _ in 0..<3 {
        await withCheckedContinuation { (continuation: CheckedContinuation<Void, Never>) in
            RunLoop.main.perform { continuation.resume() }
        }
    }
}

/// Waits (polling every 5 ms, at most `timeout`) until `condition` holds; fails the test if it never does.
@MainActor
func actEventually(_ message: String, timeout: TimeInterval = 3, file: StaticString = #filePath,
                   line: UInt = #line, _ condition: @MainActor () -> Bool) async {
    let deadline = Date().addingTimeInterval(timeout)
    while !condition() {
        if Date() > deadline {
            XCTFail("timed out waiting for: \(message)", file: file, line: line)
            return
        }
        try? await Task.sleep(nanoseconds: 5_000_000)
    }
}

/// For a "nothing more happened" check: gives every task already queued time to run. Only after a
/// positive barrier, never as the wait for something to happen.
@MainActor
func actSettle() async {
    for _ in 0..<20 {
        await Task.yield()
        try? await Task.sleep(nanoseconds: 1_000_000)
    }
    await actPump()
}

// MARK: - Fixtures and wire helpers

enum ActFixtureError: Error { case missing }

/// `tests/fixtures/hosts/act/`, found from this file's path (five levels up is the repository root).
func actFixtureDirectory(from filePath: String = #filePath) -> URL {
    var url = URL(fileURLWithPath: filePath)
    for _ in 0..<5 { url.deleteLastPathComponent() }
    return url.appendingPathComponent("tests/fixtures/hosts/act", isDirectory: true)
}

func actFixtureData(_ file: String, from filePath: String = #filePath) throws -> Data {
    let url = actFixtureDirectory(from: filePath).appendingPathComponent(file)
    guard FileManager.default.fileExists(atPath: url.path) else {
        XCTFail("fixture not found at \(url.path)")
        throw ActFixtureError.missing
    }
    return try Data(contentsOf: url)
}

func actJSONObject(_ data: Data) throws -> [String: Any] {
    try XCTUnwrap(JSONSerialization.jsonObject(with: data) as? [String: Any])
}

func actBase64urlDecode(_ text: String) -> Data? {
    var padded = text.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
    while padded.count % 4 != 0 { padded += "=" }
    return Data(base64Encoded: padded)
}

/// Whether `signature` (base64url DER) is a valid ECDSA P-256 / SHA-256 signature over `bytes` under
/// the X9.63 public key.
func actVerifies(signature: String, over bytes: Data, publicKeyX963: Data) -> Bool {
    guard let der = actBase64urlDecode(signature),
          let key = try? P256.Signing.PublicKey(x963Representation: publicKeyX963),
          let parsed = try? P256.Signing.ECDSASignature(derRepresentation: der) else { return false }
    return key.isValidSignature(parsed, for: bytes)
}

func actIsLowercaseUUIDv4(_ text: String) -> Bool {
    text.range(of: "^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$",
               options: .regularExpression) != nil
}

func actIsUnknown(_ msg: ServerMsg) -> Bool {
    if case .unknown = msg { return true }
    return false
}

/// A `device_act_result` frame for `HostedChatActions.handle` or the transport.
func actResultFrame(_ id: String, _ state: ActResultState, host: String = "studio",
                    reason: ActRefusalReason? = nil, by: String? = nil, choice: String? = nil,
                    serverTimeMs: UInt64 = 0) -> HostedServerMsg {
    HostedServerMsg(host: host, msg: .deviceActResult(
        DeviceActResultWire(actionId: id, host: host, state: state, reason: reason,
                            serverTimeMs: serverTimeMs, by: by, choice: choice)))
}

/// A temporary directory removed when the test ends.
@MainActor
func actTemporaryDirectory(for test: XCTestCase) throws -> URL {
    let url = FileManager.default.temporaryDirectory
        .appendingPathComponent("ActTests-\(UUID().uuidString)", isDirectory: true)
    try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
    test.addTeardownBlock { try? FileManager.default.removeItem(at: url) }
    return url
}
