// NostromoKit — TvPairing.swift
//
// How the Apple TV pairs (D3, `docs/device-tv.md` T2/T8): it shows a code and the server's key
// fingerprint, and a person approves the code on the primary. No QR, no typing on the TV.
//
//   TvPairStart…/TvPairPoll…  the wire models (goldens: tests/fixtures/tv/pair-*.json)
//   TvPairingFlow             the pairing state machine, driven by an injected `TvHttpClient`
//   TvPairedSession           what runs after pairing: a revoked or unknown token, and unpair
//   TvServerAddress           where the paired primary is (not a secret; the token is in the Keychain)
//
// The TV never rotates its token (the daemon's Apple TV list refuses it): nothing here calls
// `DeviceSecurer`.

import Foundation

// MARK: - Wire

public struct TvPairStartRequest: Encodable, Equatable, Sendable {
    public let name: String
    public init(name: String) { self.name = name }
}

public struct TvPairStartResponse: Decodable, Equatable, Sendable {
    public let requestId: String
    public let code: String
    public let pollSecret: String
    public let expiresAtMs: Int64

    enum CodingKeys: String, CodingKey {
        case requestId = "request_id", code, pollSecret = "poll_secret", expiresAtMs = "expires_at_ms"
    }

    public var expiresAt: Date { Date(timeIntervalSince1970: Double(expiresAtMs) / 1000) }
}

public struct TvPairPollRequest: Encodable, Equatable, Sendable {
    public let requestId: String
    public let pollSecret: String
    enum CodingKeys: String, CodingKey { case requestId = "request_id", pollSecret = "poll_secret" }
}

public struct TvPairedPrimary: Decodable, Equatable, Sendable {
    public let name: String
    public let port: UInt16
    public let addresses: [String]
}

public enum TvPairPollResponse: Decodable, Equatable, Sendable {
    case pending
    case denied
    /// `pin` is information only: the TV keeps the key it captured on first contact.
    case approved(deviceId: String, token: String, primary: TvPairedPrimary, pin: String?)

    enum CodingKeys: String, CodingKey { case state, deviceId = "device_id", token, primary, pin }

    public init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        switch try c.decode(String.self, forKey: .state) {
        case "pending": self = .pending
        case "denied": self = .denied
        case "approved":
            self = .approved(deviceId: try c.decode(String.self, forKey: .deviceId),
                             token: try c.decode(String.self, forKey: .token),
                             primary: try c.decode(TvPairedPrimary.self, forKey: .primary),
                             pin: try c.decodeIfPresent(String.self, forKey: .pin))
        default:
            throw DecodingError.dataCorrupted(.init(codingPath: c.codingPath, debugDescription: "unknown state"))
        }
    }
}

/// `{}` for `unpair`, and what it answers.
public struct TvEmpty: Codable, Equatable, Sendable {
    public init() {}
}

// MARK: - Finding the listener

/// The device listener's HTTPS port, as the TV finds it. The daemon advertises it in the Bonjour TXT key
/// `device_port` (only while that listener is up). An older daemon advertises nothing: 47101, the default.
public enum TvDevicePort {
    public static let txtKey = "device_port"
    public static let fallback: UInt16 = 47101

    public static func resolve(txt: [String: String]) -> UInt16 {
        guard let text = txt[txtKey], let port = UInt16(text.trimmingCharacters(in: .whitespaces)), port > 0 else {
            return fallback
        }
        return port
    }
}

// MARK: - Copy

public enum TvPairingCopy {
    /// "482913" → "482 913".
    public static func splitCode(_ code: String) -> String {
        guard code.count == 6 else { return code }
        return "\(code.prefix(3)) \(code.suffix(3))"
    }

    /// A Bonjour-supplied server name, safe to show: no control characters, at most 64 characters.
    public static func displayName(_ raw: String) -> String {
        // Control, line-separator and format (bidi) characters could reorder or hide the lines around it.
        let cleaned = String(String.UnicodeScalarView(raw.unicodeScalars.filter {
            !CharacterSet.controlCharacters.contains($0) && !CharacterSet.newlines.contains($0) && $0.properties.generalCategory != .format
        }))
        return String(cleaned.trimmingCharacters(in: .whitespaces).prefix(64))
    }

    /// The command takes the code as ONE argument, so it is shown unsplit (the big on-screen code is split).
    public static func approveInstruction(code: String, server: String) -> String {
        "Approve this on your Nostromo server: `nostromo device approve \(code)`, or in \(server)'s Devices list"
    }

    public static func serverKey(_ fingerprint: String) -> String { "Server key \(fingerprint)" }

    public static let paired = "Paired"
    public static let declined = "Pairing was declined."
    public static let tryAgain = "Try again"
    public static let expired = "This code expired."
    public static let newCode = "New code"
    public static let keyChanged = "The server's key changed. Start again."
    public static let startAgain = "Start again"
    public static let unreachable = "Couldn't reach the server."
    public static let notNostromo = "That isn't a Nostromo server."
    public static let noLongerPaired = "This Apple TV is no longer paired"
    public static let pairAgain = "Pair again"
    public static let unpair = "Unpair this Apple TV"

    public static func rateLimited(seconds: Int) -> String {
        "Too many Apple TVs are waiting. Try again in \(seconds) s."
    }
}

// MARK: - Where the paired primary is

/// Not a secret (the token is in the Keychain): kept beside it so a launch resumes without Bonjour.
public struct TvServerAddress: Codable, Equatable, Sendable {
    /// The host the TV paired at.
    public let host: String
    /// The device listener's port, as the primary reported it.
    public let port: UInt16
    public let addresses: [String]
    public let primaryName: String
}

public protocol TvServerAddressStore: AnyObject {
    func load() -> TvServerAddress?
    func save(_ address: TvServerAddress)
    func clear()
}

public final class UserDefaultsTvServerAddressStore: TvServerAddressStore {
    private let defaults: UserDefaults
    private let key: String

    public init(defaults: UserDefaults = .standard, key: String = "tv.server-address") {
        self.defaults = defaults; self.key = key
    }

    public func load() -> TvServerAddress? {
        defaults.data(forKey: key).flatMap { try? JSONDecoder().decode(TvServerAddress.self, from: $0) }
    }
    public func save(_ address: TvServerAddress) {
        if let data = try? JSONEncoder().encode(address) { defaults.set(data, forKey: key) }
    }
    public func clear() { defaults.removeObject(forKey: key) }
}

public final class InMemoryTvServerAddressStore: TvServerAddressStore {
    private var address: TvServerAddress?
    public init(_ address: TvServerAddress? = nil) { self.address = address }
    public func load() -> TvServerAddress? { address }
    public func save(_ address: TvServerAddress) { self.address = address }
    public func clear() { address = nil }
}

// MARK: - The pairing flow

public enum TvPairingFailure: Equatable, Sendable {
    case unreachable
    /// The server's key is not EC P-256: not a Nostromo primary.
    case notNostromo
    /// Saving the credential failed: nothing is paired.
    case notSaved
}

public enum TvPairingState: Equatable, Sendable {
    case browsing
    case requesting
    case showingCode(code: String, fingerprint: String, expiresAt: Date)
    case approved
    case denied
    case expired
    case keyChanged
    case rateLimited(seconds: Int)
    case failed(TvPairingFailure)
}

@MainActor
public final class TvPairingFlow: ObservableObject {
    @Published public private(set) var state: TvPairingState = .browsing

    private let client: TvHttpClient
    private let credentials: DeviceCredentialStore
    private let addresses: TvServerAddressStore
    private let deviceName: String
    private let pollInterval: Duration
    private let now: () -> Date
    private let retryDelays: [Duration]
    private let maxMissedPolls: Int

    private var server: TvServer?
    private var open: (request: TvPairStartResponse, pin: ServerPin)?
    private var pollTask: Task<Void, Never>?
    /// Polls in a row that failed in a way that is not a verdict (unreachable, 5xx, 403, 400, 426, unexpected).
    private var missedPolls = 0

    public init(client: TvHttpClient = TvHttpClient(), credentials: DeviceCredentialStore,
                addresses: TvServerAddressStore, deviceName: String, pollInterval: Duration = .seconds(1),
                now: @escaping () -> Date = Date.init,
                retryDelays: [Duration] = [.seconds(1), .seconds(2), .seconds(5), .seconds(10)],
                maxMissedPolls: Int = 8) {
        self.client = client
        self.credentials = credentials
        self.addresses = addresses
        self.deviceName = deviceName
        self.pollInterval = pollInterval
        self.now = now
        self.retryDelays = retryDelays
        self.maxMissedPolls = maxMissedPolls
    }

    /// Asks `server` for a code, taking its key on first contact, then polls until a verdict.
    public func start(server: TvServer) async {
        cancel()
        self.server = server
        await begin(server)
        guard case .showingCode = state else { return }
        pollTask = Task { [weak self] in await self?.pollLoop() }
        await pollTask?.value
    }

    /// "Try again" and "New code": the same server, a new request.
    public func restart() async {
        guard let server else { state = .browsing; return }
        await start(server: server)
    }

    /// Back to the server list.
    public func reset() {
        cancel()
        server = nil
        state = .browsing
    }

    /// One `pair/start`: `.showingCode` or the reason there is no code.
    func begin(_ server: TvServer) async {
        self.server = server
        state = .requesting
        open = nil
        missedPolls = 0
        do {
            let (reply, captured) = try await client.post(
                "/v1/tv/pair/start", TvPairStartRequest(name: deviceName), to: server,
                pin: .captureFirstUse, as: TvPairStartResponse.self)
            // What the screen shows must be a real code: six ASCII digits, nothing a server could use to
            // push the key line off screen.
            guard let captured, reply.code.utf8.count == 6, reply.code.utf8.allSatisfy({ (48...57).contains($0) }) else {
                state = .failed(.notNostromo); return
            }
            open = (reply, captured)
            state = .showingCode(code: reply.code, fingerprint: captured.fingerprint, expiresAt: reply.expiresAt)
        } catch {
            state = Self.state(for: error)
        }
    }

    /// One `pair/poll`, pinned to the key captured at `begin`. Does nothing unless a code is showing.
    func pollOnce() async {
        guard case .showingCode(_, _, let expiresAt) = state, let server, let open else { return }
        if now() >= expiresAt { finish(.expired); return }
        let requestId = open.request.requestId
        do {
            let (reply, _) = try await client.post(
                "/v1/tv/pair/poll", TvPairPollRequest(requestId: requestId, pollSecret: open.request.pollSecret),
                to: server, pin: .pinned(open.pin), as: TvPairPollResponse.self)
            // A newer start or a reset while this was in flight: its answer is not ours to apply.
            guard isCurrent(requestId, server) else { return }
            missedPolls = 0
            switch reply {
            case .pending: break
            case .denied: finish(.denied)
            case .approved(let deviceId, let token, let primary, _):
                store(deviceId: deviceId, token: token, primary: primary, pin: open.pin, server: server)
            }
        } catch {
            guard isCurrent(requestId, server) else { return }
            switch error as? TvApiError {
            case .expired?, .notFound?, .rateLimited?, .keyChanged?, .notP256?:
                finish(Self.state(for: error))
            default:
                // A missed poll: back off, and give up with a way on (the screen offers "Try again").
                missedPolls += 1
                if missedPolls >= maxMissedPolls { finish(.failed(.unreachable)) }
            }
        }
    }

    /// True while `requestId` on `server` is still the request this flow is showing.
    private func isCurrent(_ requestId: String, _ server: TvServer) -> Bool {
        guard case .showingCode = state else { return false }
        return open?.request.requestId == requestId && self.server == server
    }

    private func pollLoop() async {
        while !Task.isCancelled, case .showingCode = state {
            await pollOnce()
            guard case .showingCode = state else { return }
            try? await Task.sleep(for: nextDelay())
        }
    }

    /// The normal interval, or the back-off step for the polls missed in a row (capped at the last step).
    private func nextDelay() -> Duration {
        guard missedPolls > 0, !retryDelays.isEmpty else { return pollInterval }
        return retryDelays[min(missedPolls - 1, retryDelays.count - 1)]
    }

    private func store(deviceId: String, token: String, primary: TvPairedPrimary, pin: ServerPin, server: TvServer) {
        let credential = DeviceCredential(token: token, deviceId: deviceId, serverId: primary.name, name: primary.name,
                                          serverPin: pin, tokenSecured: true)
        do {
            try credentials.save(credential)
        } catch {
            finish(.failed(.notSaved))
            return
        }
        addresses.save(TvServerAddress(host: server.host, port: primary.port, addresses: primary.addresses,
                                       primaryName: primary.name))
        finish(.approved)
    }

    private func finish(_ new: TvPairingState) {
        open = nil
        state = new
    }

    private func cancel() {
        pollTask?.cancel()
        pollTask = nil
        open = nil
    }

    static func state(for error: Error) -> TvPairingState {
        switch error as? TvApiError {
        case .expired?: return .expired
        case .rateLimited(let seconds)?: return .rateLimited(seconds: seconds)
        case .keyChanged?: return .keyChanged
        case .notP256?: return .failed(.notNostromo)
        case .notFound?: return .expired  // the request is gone (closed or expired)
        default: return .failed(.unreachable)
        }
    }
}

// MARK: - After pairing

public enum TvSessionState: Equatable, Sendable {
    case unpaired
    case paired(primaryName: String)
    /// The server revoked this TV, or no longer knows it.
    case noLongerPaired
}

/// The paired TV: what the root shows, and what a `401` or "Unpair" does. Later requests (the wall, TA3)
/// report their errors through `report(_:)`.
@MainActor
public final class TvPairedSession: ObservableObject {
    @Published public private(set) var state: TvSessionState
    /// Set when "Unpair this Apple TV" could not reach the server: the TV stays paired.
    @Published public private(set) var unpairFailed = false

    private let client: TvHttpClient
    private let credentials: DeviceCredentialStore
    private let addresses: TvServerAddressStore

    public init(client: TvHttpClient = TvHttpClient(), credentials: DeviceCredentialStore, addresses: TvServerAddressStore) {
        self.client = client
        self.credentials = credentials
        self.addresses = addresses
        state = .unpaired
        refresh()
    }

    /// The credential and address as stored now. A credential without an address is an orphan and is deleted.
    public func refresh() {
        guard let found = credentials.resumeOrDiscardOrphan(address: addresses.load()?.host) else {
            if state != .noLongerPaired { state = .unpaired }
            return
        }
        state = .paired(primaryName: found.credential.name)
    }

    /// Where and as whom the wall polls: the primary's address, the token and the key it was pinned to.
    /// nil when nothing usable is paired.
    public func wallConnection() -> (server: TvServer, bearer: String, pin: ServerPin)? {
        guard let credential = credentials.load(), let address = addresses.load(), let pin = credential.serverPin else {
            return nil
        }
        return (TvServer(host: address.host, port: address.port), credential.token, pin)
    }

    /// A request answered `401 revoked` or `401 unknown`: forget the pairing.
    public func report(_ error: TvApiError) {
        guard error == .revoked || error == .unknown else { return }
        forget()
        state = .noLongerPaired
    }

    /// "Pair again" or leaving the "no longer paired" screen.
    public func acknowledgeNoLongerPaired() {
        if state == .noLongerPaired { state = .unpaired }
    }

    /// Settings ▸ "Unpair this Apple TV": `/v1/tv/unpair`, then forget. Unreachable: stay paired and say so.
    public func unpair() async {
        guard let credential = credentials.load(), let address = addresses.load(), let pin = credential.serverPin else {
            forget(); state = .unpaired; return
        }
        unpairFailed = false
        do {
            _ = try await client.post("/v1/tv/unpair", TvEmpty(), to: TvServer(host: address.host, port: address.port),
                                      bearer: credential.token, pin: .pinned(pin), as: TvEmpty.self)
            forget(); state = .unpaired
        } catch TvApiError.revoked, TvApiError.unknown {
            forget(); state = .unpaired  // the server already forgot this TV
        } catch {
            unpairFailed = true
        }
    }

    private func forget() {
        try? credentials.clear()
        addresses.clear()
    }
}
