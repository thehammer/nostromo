// NostromoKit — TLSTestSupport.swift
//
// Test support for the pinned-TLS tests (T3): the wire fixtures T1 wrote (`tests/fixtures/tls/` at the
// repo root) and the test certificates (`Fixtures/tls/` next to this file), both read by path; a
// scripted `DeviceChannel` and the factory that records every channel a client opens (host, port,
// bearer, pin); a credential store that records every save; and a raw TCP listener that records the
// bytes a client sends (to prove a TLS client never sends plaintext).
//
// Nothing here asserts a behaviour of its own. Nothing leaves the loopback interface.

import Foundation
import Network
import Security
import XCTest
@testable import NostromoKit

// MARK: - Fixtures

enum TLSFixtures {
    /// `tests/fixtures/tls/` at the repo root (T1's wire fixtures).
    static let wireDir: URL = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()   // NostromoKitTests
        .deletingLastPathComponent()   // Tests
        .deletingLastPathComponent()   // NostromoKit
        .deletingLastPathComponent()   // Shared
        .deletingLastPathComponent()   // repo root
        .appendingPathComponent("tests/fixtures/tls")

    /// `Fixtures/tls/` next to this file (test certificates).
    static let certDir: URL = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent()
        .appendingPathComponent("Fixtures/tls")

    static func wireData(_ name: String) throws -> Data {
        try Data(contentsOf: wireDir.appendingPathComponent(name))
    }

    static func wireJSON(_ name: String) throws -> [String: Any] {
        let object = try JSONSerialization.jsonObject(with: wireData(name))
        return try XCTUnwrap(object as? [String: Any], "\(name) is not a JSON object")
    }

    static func string(_ object: [String: Any], _ key: String) throws -> String {
        try XCTUnwrap(object[key] as? String, "missing string \(key)")
    }

    /// `pin-vector.json`'s pin (also the pin `pair-link-with-fp.json` and `rotate-proof-vector.json` use).
    static func vectorPin() throws -> ServerPin {
        try XCTUnwrap(ServerPin(try string(wireJSON("pin-vector.json"), "pin")))
    }

    /// The refusal reasons the primary may send (`rotate-refusal-reasons.json`).
    static func refusalReasons() throws -> [String] {
        try XCTUnwrap(wireJSON("rotate-refusal-reasons.json")["reasons"] as? [String])
    }

    /// `certs.json`'s entry for `name`.
    static func certInfo(_ name: String) throws -> [String: Any] {
        let data = try Data(contentsOf: certDir.appendingPathComponent("certs.json"))
        let root = try XCTUnwrap(try JSONSerialization.jsonObject(with: data) as? [String: Any])
        let certs = try XCTUnwrap(root["certs"] as? [String: Any])
        return try XCTUnwrap(certs[name] as? [String: Any], "certs.json has no \(name)")
    }

    static func certificate(_ name: String) throws -> SecCertificate {
        let der = try Data(contentsOf: certDir.appendingPathComponent(name))
        return try XCTUnwrap(SecCertificateCreateWithData(nil, der as CFData), "\(name) is not a DER certificate")
    }

    /// A trust over one certificate with the basic X.509 policy, never evaluated.
    static func trust(_ name: String) throws -> SecTrust {
        let cert = try certificate(name)
        var trust: SecTrust?
        let status = SecTrustCreateWithCertificates(cert, SecPolicyCreateBasicX509(), &trust)
        XCTAssertEqual(status, errSecSuccess)
        return try XCTUnwrap(trust)
    }

    static let p256Expired = "p256-expired-nostromo.der"
    static let p256Other = "p256-other.der"
    static let p384 = "p384.der"
    static let rsa2048 = "rsa2048.der"
    static let allCerts = [p256Expired, p256Other, p384, rsa2048]

    static func certPin(_ name: String) throws -> ServerPin {
        try XCTUnwrap(ServerPin(try string(certInfo(name), "pin")))
    }

    static func certFingerprint(_ name: String) throws -> String {
        try string(certInfo(name), "fingerprint")
    }
}

/// Bytes from a hex string (`"0a1b"`).
func tlsHexData(_ hex: String) -> Data {
    var data = Data()
    var index = hex.startIndex
    while index < hex.endIndex {
        let next = hex.index(index, offsetBy: 2)
        data.append(UInt8(hex[index..<next], radix: 16)!)
        index = next
    }
    return data
}

/// Bytes from base64url without padding.
func tlsBase64URLDecoded(_ text: String) -> Data? {
    var standard = text.replacingOccurrences(of: "-", with: "+").replacingOccurrences(of: "_", with: "/")
    while standard.count % 4 != 0 { standard += "=" }
    return Data(base64Encoded: standard)
}

/// A JSON text as an `NSDictionary`, so two objects can be compared regardless of key order.
func tlsJSONObject(_ data: Data) throws -> NSDictionary {
    try XCTUnwrap(try JSONSerialization.jsonObject(with: data) as? NSDictionary)
}

let tlsWelcomeFrame = #"{"type":"welcome","protocol_version":4,"daemon_pid":1,"features":["ws","tls_v1"]}"#
let tlsUnauthorizedFrame = #"{"type":"unauthorized","reason":"unknown"}"#

// MARK: - A scripted channel

/// A `DeviceChannel` a test drives: frames and failures are queued (or pushed while a read waits),
/// every frame the client managed to send is recorded, and `failure(for:)` answers what the test set.
final class FakeDeviceChannel: DeviceChannel, @unchecked Sendable {
    enum Event {
        case frame(String)
        case fail(Error)
    }

    private let lock = NSLock()
    private var queue: [Event] = []
    private var waiter: CheckedContinuation<Data, Error>?
    private var _sent: [String] = []
    private var _cancelled = false
    private var _resumed = false
    private var _failure: ConnectionFailure = .transport(.networkConnectionLost)
    private var _sendError: Error?
    private var _onSend: (@Sendable (FakeDeviceChannel, String) -> Void)?

    /// The frames the client sent (and the channel accepted), in order.
    var sent: [String] { locked { _sent } }
    var sentTypes: [String] { sent.map { wireType($0) ?? "?" } }
    var isCancelled: Bool { locked { _cancelled } }
    var wasResumed: Bool { locked { _resumed } }

    /// What `failure(for:)` reports.
    var failureToReport: ConnectionFailure {
        get { locked { _failure } }
        set { locked { _failure = newValue } }
    }
    /// Set: every `send` throws this and nothing is recorded (a socket that never opened).
    var sendError: Error? {
        get { locked { _sendError } }
        set { locked { _sendError = newValue } }
    }
    /// Called after each accepted send with the frame's text: the "server" side of a script.
    var onSend: (@Sendable (FakeDeviceChannel, String) -> Void)? {
        get { locked { _onSend } }
        set { locked { _onSend = newValue } }
    }

    /// Queue (or deliver) a frame from the server.
    func push(_ text: String) { deliver(.frame(text)) }

    /// End the socket: the next (or pending) read throws and `failure(for:)` reports `failure`.
    func end(with failure: ConnectionFailure) {
        failureToReport = failure
        deliver(.fail(URLError(.networkConnectionLost)))
    }

    // MARK: DeviceChannel

    func resume() { locked { _resumed = true } }

    func send(_ data: Data) async throws {
        let text = String(decoding: data, as: UTF8.self)
        let hook: (@Sendable (FakeDeviceChannel, String) -> Void)? = try locked {
            if _cancelled { throw URLError(.cancelled) }
            if let error = _sendError { throw error }
            _sent.append(text)
            return _onSend
        }
        hook?(self, text)
    }

    func receive() async throws -> Data {
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Data, Error>) in
            lock.lock()
            if let error = _sendError {
                lock.unlock()
                continuation.resume(throwing: error)
            } else if !queue.isEmpty {
                let event = queue.removeFirst()
                lock.unlock()
                Self.resolve(event, continuation)
            } else if _cancelled {
                lock.unlock()
                continuation.resume(throwing: URLError(.cancelled))
            } else {
                waiter = continuation
                lock.unlock()
            }
        }
    }

    func sendPing() async throws {
        if isCancelled { throw URLError(.cancelled) }
    }

    func cancel() {
        lock.lock()
        _cancelled = true
        let pending = waiter
        waiter = nil
        lock.unlock()
        pending?.resume(throwing: URLError(.cancelled))
    }

    func failure(for error: Error) -> ConnectionFailure { failureToReport }

    // MARK: Private

    private func deliver(_ event: Event) {
        lock.lock()
        if let pending = waiter {
            waiter = nil
            lock.unlock()
            Self.resolve(event, pending)
        } else {
            queue.append(event)
            lock.unlock()
        }
    }

    private static func resolve(_ event: Event, _ continuation: CheckedContinuation<Data, Error>) {
        switch event {
        case .frame(let text): continuation.resume(returning: Data(text.utf8))
        case .fail(let error): continuation.resume(throwing: error)
        }
    }

    private func locked<T>(_ body: () throws -> T) rethrows -> T {
        lock.lock(); defer { lock.unlock() }
        return try body()
    }
}

/// Records every channel a client opens and lets the test script each one as it is made.
final class ScriptedChannelFactory: @unchecked Sendable {
    struct Open: Equatable {
        let host: String
        let port: UInt16
        let bearer: String?
        let pin: ServerPin?
    }

    private let lock = NSLock()
    private var _opens: [Open] = []
    private var _channels: [FakeDeviceChannel] = []
    /// Configures channel `index` (0-based) as it is opened.
    private let script: @Sendable (Int, FakeDeviceChannel) -> Void

    init(script: @escaping @Sendable (Int, FakeDeviceChannel) -> Void = { _, _ in }) {
        self.script = script
    }

    var opens: [Open] { lock.lock(); defer { lock.unlock() }; return _opens }
    var channels: [FakeDeviceChannel] { lock.lock(); defer { lock.unlock() }; return _channels }
    var bearers: [String?] { opens.map(\.bearer) }
    func channel(_ index: Int) -> FakeDeviceChannel? {
        lock.lock(); defer { lock.unlock() }
        return index < _channels.count ? _channels[index] : nil
    }
    /// Every frame sent on every channel, in channel order.
    var allSent: [String] { channels.flatMap(\.sent) }

    var make: DeviceChannelFactory {
        { [self] host, port, bearer, pin in
            let channel = FakeDeviceChannel()
            lock.lock()
            let index = _opens.count
            _opens.append(Open(host: host, port: port, bearer: bearer, pin: pin))
            _channels.append(channel)
            lock.unlock()
            script(index, channel)
            return channel
        }
    }
}

// MARK: - A credential store that records saves

final class RecordingCredentialStore: DeviceCredentialStore, @unchecked Sendable {
    private let lock = NSLock()
    private var credential: DeviceCredential?
    private var _saves: [DeviceCredential] = []
    private var _operations: [String] = []
    private var retired: Set<String> = []
    private var savesToFail = 0
    private var retireFails = false
    private let failSaves: Bool

    init(_ credential: DeviceCredential?, failSaves: Bool = false) {
        self.credential = credential
        self.failSaves = failSaves
    }

    /// Every save that succeeded, in order.
    var saves: [DeviceCredential] { lock.lock(); defer { lock.unlock() }; return _saves }

    /// Every write the client attempted, in order: "save" (a successful one), "retire" (a successful
    /// marker write). A refused write is not listed.
    var operations: [String] { lock.lock(); defer { lock.unlock() }; return _operations }

    /// The next `count` saves are refused (the Keychain is locked, full, ...); later ones succeed.
    func failNextSaves(_ count: Int) { lock.withLock { savesToFail = count } }

    /// While set, `retire(token:)` is refused.
    func failRetire(_ fails: Bool) { lock.withLock { retireFails = fails } }

    func load() -> DeviceCredential? { lock.lock(); defer { lock.unlock() }; return credential }

    func save(_ credential: DeviceCredential) throws {
        if failSaves { throw DeviceCredentialError(status: -25299) }
        let refused: Bool = lock.withLock {
            guard savesToFail > 0 else { return false }
            savesToFail -= 1
            return true
        }
        if refused { throw DeviceCredentialError(status: -25299) }
        lock.lock(); defer { lock.unlock() }
        self.credential = credential
        _saves.append(credential)
        _operations.append("save")
    }

    func clear() throws { lock.lock(); defer { lock.unlock() }; credential = nil }

    /// The retired-token marker (its own Keychain item in the real store).
    func retire(token: String) throws {
        let refused: Bool = lock.withLock { retireFails }
        if refused { throw DeviceCredentialError(status: -25299) }
        lock.lock(); defer { lock.unlock() }
        retired.insert(token)
        _operations.append("retire")
    }

    func isRetired(token: String) -> Bool { lock.lock(); defer { lock.unlock() }; return retired.contains(token) }

    /// Replace what the "Keychain" holds without counting it as the client's save.
    func put(_ credential: DeviceCredential?) { lock.lock(); defer { lock.unlock() }; self.credential = credential }
}

// MARK: - A raw TCP listener that records bytes

/// A plain TCP listener on loopback. Each accepted connection reads what the client sends (up to
/// `readLimit` bytes or until `readWindow` passes), records it, then answers `reply` (if any) and
/// closes. A TLS client's first byte is 0x16 (a handshake record); a plaintext HTTP client's is "G".
final class RawTCPRecorder: @unchecked Sendable {
    private let listener: NWListener
    private let queue = DispatchQueue(label: "RawTCPRecorder")
    private let lock = NSLock()
    private var _received: [Data] = []
    private var _accepted = 0
    private let reply: Data?
    private let closeAtOnce: Bool
    private(set) var port: UInt16 = 0

    /// Bytes received per accepted connection, in order.
    var received: [Data] { lock.lock(); defer { lock.unlock() }; return _received }
    var allBytes: Data { received.reduce(Data(), +) }
    var acceptedCount: Int { lock.lock(); defer { lock.unlock() }; return _accepted }

    /// `closeAtOnce`: accept and close without reading. Otherwise read one chunk, answer `reply`, close.
    static func start(reply: Data? = nil, closeAtOnce: Bool = false) async throws -> RawTCPRecorder {
        let recorder = try RawTCPRecorder(reply: reply, closeAtOnce: closeAtOnce)
        try await recorder.listen()
        return recorder
    }

    func stop() { listener.cancel() }

    private init(reply: Data?, closeAtOnce: Bool) throws {
        self.reply = reply
        self.closeAtOnce = closeAtOnce
        let parameters = NWParameters.tcp
        parameters.requiredInterfaceType = .loopback
        listener = try NWListener(using: parameters, on: .any)
    }

    private func listen() async throws {
        try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
            let once = NSLock()
            var resumed = false
            func finish(_ error: Error?) {
                once.lock(); defer { once.unlock() }
                guard !resumed else { return }
                resumed = true
                if let error { continuation.resume(throwing: error) } else { continuation.resume() }
            }
            listener.newConnectionHandler = { [weak self] connection in
                guard let self else { return }
                self.lock.lock(); self._accepted += 1; let slot = self._received.count; self._received.append(Data())
                self.lock.unlock()
                connection.start(queue: self.queue)
                if self.closeAtOnce {
                    connection.cancel()
                } else {
                    self.read(connection, slot: slot)
                }
            }
            listener.stateUpdateHandler = { [weak self] state in
                switch state {
                case .ready:
                    self?.port = self?.listener.port?.rawValue ?? 0
                    finish(nil)
                case .failed(let error): finish(error)
                case .cancelled: finish(CancellationError())
                default: break
                }
            }
            listener.start(queue: queue)
        }
    }

    private func read(_ connection: NWConnection, slot: Int) {
        connection.receive(minimumIncompleteLength: 1, maximumLength: 16_384) { [weak self] data, _, _, _ in
            guard let self else { return }
            if let data {
                self.lock.lock(); self._received[slot].append(data); self.lock.unlock()
            }
            if let reply = self.reply {
                connection.send(content: reply, completion: .contentProcessed { _ in connection.cancel() })
            } else {
                connection.cancel()
            }
        }
    }
}
