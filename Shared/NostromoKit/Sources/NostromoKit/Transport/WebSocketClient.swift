// NostromoKit — WebSocketClient.swift
//
// The phone's transport to a primary `nostromd` (W9/W11): one JSON message per WebSocket text frame
// over `URLSessionWebSocketTask`, authenticated by the device token in an `Authorization: Bearer`
// header. It has the same surface as `NetworkClient` (`connected`, `messages`, `send`, `start`,
// `stop`) and adds `state`, which says why it is not connected.
//
// Lifecycle:
//   start() → connect → send Hello + Subscribe → read frames → publish
//   reconnect: when the client has seen numbered frames it sends `resume` (the last `seq` per topic)
//   in Subscribe, but only once the Welcome lists `"seq"`: a daemon without it is subscribed to
//   exactly as before (W12).
//   any failure → classify (`ConnectionFailure.state`) → back off 1 s → 30 s → connect again
//   `Unauthorized` frame or close code 4001 → `.notPaired`, and stop: a revoked token will not come
//   back, so reconnecting would only hammer the daemon.
//
// TLS (T3): every attempt reads the credential afresh (from `credentialStore` when given). A pinned
// credential connects `wss://` with that pin and nothing else; a pinless one keeps `ws://`.
//   pin mismatch → `.serverKeyChanged`, retried at the longest backoff ("Try now" still works)
//   HTTP 426     → `.secureConnectionNeeded`, and stop until the device is secured
//   close 4002   → `token replaced`: reconnect at once with the credential's current token
//   after a rotation (`previousToken` set): the first Welcome with the new token marks it secured and
//   forgets the old one for good (a Keychain marker written first, then the credential; a failed
//   write is retried on the next successful connect); an `Unauthorized` for the new token before it ever worked is retried
//   once, pinned, with the old one, which is then restored (`securingDidNotFinish`).
//
// The phone answers and changes nothing over this transport except through the signed Act verbs
// (`OutboundPolicy.actDeviceTypes`, only for a device the Mac's human granted Act); `OutboundPolicy`
// drops every other such verb before it is encoded onto the socket (B10, Q4, Q7).

import Foundation
import Combine
import os

private let log = Logger(subsystem: "com.hammer.nostromo.ios", category: "WebSocketClient")

/// The only verbs the phone sends over the WebSocket transport. A network peer is read-only: this
/// is the daemon's `NETWORK_ALLOWED` list (`src/ipc/peer.rs`) in wire form, and
/// `tests/ios_policy/test_ios_backplane_policy.py` fails when the two differ. Everything else
/// (approve, answer, Mother actions, the message queue, Perri actions, session send/interrupt,
/// close pane, model set, ...) is dropped before it is encoded onto the socket (B10, Q4, Q7); the
/// daemon would refuse it anyway, so the views hide the controls that would send it (`canMutate`).
/// The one exception is the signed Act verbs below, which are not network verbs.
public enum OutboundPolicy {
    /// Wire `type` values the WebSocket transport may send (snake_case of the Rust variant names).
    public static let allowedTypes: Set<String> = [
        "activity_snapshot_request",
        "focus_list",
        "hello",
        "model_catalog_request",
        "model_defaults_request",
        "ping",
        "pty_detach",
        "pty_list",
        "session_attach",
        "session_detach",
        "session_list",
        "session_model_get",
        "subscribe",
    ]

    /// The push verbs (W13): a paired phone's, scoped to its own device record. They are not in the
    /// daemon's `NETWORK_ALLOWED`: the daemon handles them at its pre-dispatch site, only for a
    /// paired device, and refuses them for every other network peer. So they are listed apart from
    /// `allowedTypes`; they change nothing on the Mac and answer nothing. `changes_watch` only
    /// says the Changes tab is being looked at. `tests/ios_policy` pins the set.
    public static let pairedDeviceTypes: Set<String> = [
        "register_push",
        "set_push_prefs",
        "push_sent_log",
        "push_waiting",
        "push_detail",
        "described_interface_drawn",
        "client_diagnostics_report",
        "changes_watch",
    ]

    /// The Act verbs (phase 2): a paired device's, handled by the daemon's act pre-dispatch hook
    /// for a paired device only (like `pairedDeviceTypes`), never for a network peer in general. They
    /// are not network verbs, so they stay out of `allowedTypes` (which must equal `NETWORK_ALLOWED`).
    /// Twelve are signed with the device's Secure Enclave key and refused by the daemon unless the
    /// Mac's human granted Act; `device_act_status`, `perri_review_read` and `new_session_options_get` are reads, and
    /// `device_perri_auto_off` is the kill switch any paired iPhone or iPad may use.
    /// `device_act_pair_watch` asks for a code to pair this phone's Apple Watch
    /// (`CompanionPairingModel`). Exactly these sixteen;
    /// `tests/ios_policy` pins the set against the daemon's `ACT_DEVICE_VERBS` (and, until the daemon's
    /// table moves it, `ACT_DEVICE_VERBS_AHEAD_OF_THE_PHONE`).
    public static let actDeviceTypes: Set<String> = [
        "device_act_confirm",
        "device_act_send",
        "device_act_answer",
        "device_act_approve",
        "device_act_decide",
        "device_act_perri_queue",
        "device_act_perri_start",
        "device_act_perri_decide",
        "device_act_perri_auto",
        "device_perri_auto_off",
        "device_act_pair_watch",
        "device_act_stop",
        "device_act_status",
        "perri_review_read",
        "device_act_session_create",
        "new_session_options_get",
    ]

    public static func allows(type: String) -> Bool {
        allowedTypes.contains(type) || pairedDeviceTypes.contains(type) || actDeviceTypes.contains(type)
    }
}

/// One frame, decoded off the main actor: the message, what `SeqTracker` reads of it and, for a
/// `Welcome`, its features and host. The bytes are parsed there and nowhere else.
///
/// `@unchecked Sendable`: `ServerMsg` is not declared `Sendable`, but this value is built once, never
/// mutated, and handed from the decoding task to the main actor and never shared after that.
public struct DecodedFrame: @unchecked Sendable {
    public let hosted: HostedServerMsg
    public let seq: SeqFrame
    /// `ServerMsg.welcomeFeatures(from:)` of the frame: empty unless it is a `Welcome`.
    public let welcomeFeatures: [String]
    /// `ServerMsg.welcomeHost(from:)` of the frame.
    public let welcomeHost: String?

    public init(hosted: HostedServerMsg, seq: SeqFrame, welcomeFeatures: [String], welcomeHost: String?) {
        self.hosted = hosted
        self.seq = seq
        self.welcomeFeatures = welcomeFeatures
        self.welcomeHost = welcomeHost
    }
}

/// Where the receive loop decodes a frame. The loop awaits each frame's decode before it reads the
/// next one, so frames are published in the order they arrived whichever executor runs it.
public struct FrameDecodeExecutor: Sendable {
    public let run: @Sendable (Data) async -> DecodedFrame

    public init(_ run: @escaping @Sendable (Data) async -> DecodedFrame) {
        self.run = run
    }

    /// The app's: the JSON is parsed on a detached task, never on the main actor.
    public static let detached = FrameDecodeExecutor { data in
        await Task.detached(priority: .userInitiated) { WebSocketClient.decodeFrame(data) }.value
    }

    /// Decodes where it is awaited, with no task of its own (tests).
    public static let inline = FrameDecodeExecutor { data in WebSocketClient.decodeFrame(data) }
}

@MainActor
public final class WebSocketClient: ObservableObject {

    // MARK: - Public state

    @Published public private(set) var connected: Bool = false
    /// Why the client is (not) connected. Only `.notPaired` means the pairing is gone.
    @Published public private(set) var state: ConnectionState = .connecting
    /// The app ended the link on purpose and is remaking it inside the `ReconnectGrace` window: the
    /// screen should not look disconnected (no dimming, no banner).
    @Published public private(set) var isReconnectingQuietly: Bool = false
    /// `Welcome.features` from the server: `"ws"`, `"pair"`, `"hosts"`, ...
    @Published public private(set) var serverFeatures: Set<String> = []
    /// `Welcome.host` from the server: the name it answers to in a signed decision. nil when it sends none.
    @Published public private(set) var welcomeHost: String?
    /// A rotation's new token was refused before it ever worked and the old one was restored: "Securing
    /// didn't finish." Cleared by `acknowledgeSecuringNotice()`.
    @Published public private(set) var securingDidNotFinish = false
    /// Bumped whenever this client wrote the credential (a rotation settled or rolled back).
    @Published public private(set) var credentialRevision = 0
    /// The last `seq` seen per topic: what the next Subscribe asks to resume from.
    public var resumePoints: [String: UInt64] { seqTracker.resume }

    /// Decoded server messages, delivered on the main actor.
    public let messages = PassthroughSubject<ServerMsg, Never>()
    /// The same frames with the satellite host each names (W10).
    public let hostedMessages = PassthroughSubject<HostedServerMsg, Never>()

    // MARK: - Configuration

    public var host: String { didSet { if host != oldValue { seqTracker.reset(); restartIfRunning() } } }
    public var port: UInt16 { didSet { if port != oldValue { seqTracker.reset(); restartIfRunning() } } }

    // MARK: - Private state

    /// The credential at start; `credentialStore`, when given, is read again for every attempt.
    private let credential: DeviceCredential
    private let credentialStore: DeviceCredentialStore?
    private let probe: LocalNetworkProbing
    private let initialBackoff: TimeInterval
    private let maxBackoff: TimeInterval
    private let pingInterval: TimeInterval
    private let handshakeTimeout: TimeInterval
    private let now: () -> Date
    private let sleep: @Sendable (TimeInterval) async -> Void
    private let deadlineSleep: @Sendable (TimeInterval) async -> Void

    private var grace = ReconnectGrace()
    /// The channel the app cancelled itself: the end of THAT connection is not a failure. Bound to
    /// the channel, so a drop that ended some other channel is never taken for a deliberate one.
    private var droppedOnPurposeChannel: DeviceChannel?
    /// A channel that ended on its own (a failed ping) and is waiting for `run()` to notice: the app
    /// must not claim its end as deliberate.
    private var endedChannel: DeviceChannel?
    /// The backoff wait, which `retryNow()` cancels to wake the loop.
    private var backoffWait: Task<Void, Never>?
    /// `retryNow()` arrived while an attempt was running: the next wait is skipped.
    private var retryPending = false
    /// Which `start()` the running loop belongs to: a loop that outlives its `stop()` touches nothing.
    private var generation = 0

    private var runTask: Task<Void, Never>?
    private var channel: DeviceChannel?
    /// Sorted keys, so a frame is byte-identical to the text the app shows for it
    /// (`ClientDiagnosticsReport.encodedJSON`).
    private let encoder: JSONEncoder = {
        let e = JSONEncoder()
        e.outputFormatting = [.sortedKeys]
        return e
    }()
    /// Survives reconnects (and is cleared when the address changes: another daemon's numbers mean
    /// nothing here).
    private var seqTracker = SeqTracker()
    /// Opens each attempt's channel. A test replaces it to script the socket.
    var makeChannel: DeviceChannelFactory = WebSocketChannel.make
    /// Decodes each received frame off the main actor. A test replaces it.
    var decodeExecutor: FrameDecodeExecutor = .detached
    /// The next attempt presents the rotation's previous token (once).
    private var tryPreviousToken = false
    /// The previous token was already tried once since the last rotation.
    private var triedPreviousToken = false
    /// The previous attempt ended with close 4002, so a second 4002 in a row is not retried at once.
    private var lastEndedByTokenReplaced = false
    /// A connection with a rotation's new token has succeeded: the old one is never presented again,
    /// even if the Keychain still held it.
    private var retiredTokens: Set<String> = []

    // MARK: - Init

    public init(host: String, port: UInt16 = 47101, credential: DeviceCredential,
                credentialStore: DeviceCredentialStore? = nil,
                probe: LocalNetworkProbing = NWLocalNetworkProbe(),
                initialBackoff: TimeInterval = 1, maxBackoff: TimeInterval = 30,
                pingInterval: TimeInterval = 20, handshakeTimeout: TimeInterval = 10,
                now: @escaping () -> Date = Date.init,
                sleep: @escaping @Sendable (TimeInterval) async -> Void = WebSocketClient.realSleep,
                deadlineSleep: @escaping @Sendable (TimeInterval) async -> Void = WebSocketClient.realSleep) {
        self.host = host
        self.port = port
        self.credential = credential
        self.credentialStore = credentialStore
        self.probe = probe
        self.initialBackoff = initialBackoff
        self.maxBackoff = maxBackoff
        self.pingInterval = pingInterval
        self.handshakeTimeout = handshakeTimeout
        self.now = now
        self.sleep = sleep
        self.deadlineSleep = deadlineSleep
    }

    /// The default for `sleep` (the backoff wait) and `deadlineSleep` (the handshake deadline).
    public nonisolated static let realSleep: @Sendable (TimeInterval) async -> Void = { seconds in
        try? await Task.sleep(nanoseconds: UInt64(seconds * 1_000_000_000))
    }

    // MARK: - Lifecycle

    public func start() {
        guard runTask == nil else { return }
        log.info("WebSocketClient starting: \(self.host, privacy: .public):\(self.port, privacy: .public)")
        setState(.connecting)
        generation += 1
        let mine = generation
        runTask = Task { [weak self] in await self?.run(generation: mine) }
    }

    public func stop() {
        runTask?.cancel()
        runTask = nil
        backoffWait?.cancel()
        backoffWait = nil
        channel?.cancel()
        channel = nil
        connected = false
        grace = ReconnectGrace()
        droppedOnPurposeChannel = nil
        endedChannel = nil
        retryPending = false
        setQuiet(false)
    }

    // MARK: - Foreground and refresh

    /// The app came back to the foreground after `backgroundedFor` seconds. A socket that sat in the
    /// background is usually dead without knowing it, so after a while the connection is dropped and
    /// made again at once: the new Subscribe carries `resume`, so what the topics published in the
    /// meantime is replayed (or a `gap` says it cannot be). A short absence changes nothing.
    public func foreground(backgroundedFor: TimeInterval, threshold: TimeInterval = 10) {
        guard runTask != nil, connected, backgroundedFor >= threshold else { return }
        dropOnPurpose()
    }

    /// Forget the numbers seen so far without touching the connection: the next Subscribe asks for
    /// nothing to resume. For when what the numbers stood for was wiped (`DaemonStore.wipeAll`): a
    /// resume then would be answered with "covered", and the wiped lists would stay empty until the
    /// next live frame.
    public func resetResume() {
        seqTracker.reset()
    }

    /// Start over without `resume`: the next connection is a fresh subscribe (retained snapshots,
    /// no replay). What the missed-updates banner's Refresh does.
    ///
    /// Only a live link is dropped on purpose (and opens the quiet window). When not connected, a
    /// window already open is left alone (never extended), and otherwise Refresh is one attempt now
    /// like Try now, except that a banner already showing stays until an attempt succeeds.
    public func refreshNow() {
        seqTracker.reset()
        guard runTask != nil else { return }
        if connected {
            dropOnPurpose()
        } else if !grace.isQuiet {
            attemptNow(showConnecting: false)
        }
    }

    /// Try now: attempt a connection at once instead of waiting out the backoff. The answer is
    /// published as classified (no grace). A stopped client (after `.notPaired`) does nothing: a
    /// revoked device must not hammer the daemon.
    public func retryNow() {
        attemptNow(showConnecting: true)
    }

    /// The "Securing didn't finish" notice was shown.
    public func acknowledgeSecuringNotice() {
        securingDidNotFinish = false
    }

    /// The credential this attempt uses: the store's when there is one, else the one given at start.
    /// nil when the store cannot be read now: the attempt is not made. Never the start-up copy in its
    /// place, which may be an older, pinless credential: that would send an old token over `ws://`.
    func currentCredential() -> DeviceCredential? {
        guard let credentialStore else { return credential }
        return credentialStore.load()
    }

    /// What a ping failure does: the channel ended on its own. Internal so a test can make a natural
    /// drop arrive at an exact moment.
    func failCurrentChannel() {
        if let channel { pingFailed(channel) }
    }

    private func attemptNow(showConnecting: Bool) {
        guard runTask != nil, !connected else { return }
        grace.userRetry(at: now())
        setQuiet(false)
        if showConnecting { setState(.connecting) }
        if let backoffWait { backoffWait.cancel() } else { retryPending = true }
    }

    /// End a live channel the app chose to end: published as connecting, remade at once. Only a
    /// channel that is still alive (not already ended by a failure) can be dropped on purpose.
    private func dropOnPurpose() {
        guard let channel, channel !== endedChannel else { return }
        grace.deliberateDrop(at: now())
        droppedOnPurposeChannel = channel
        setQuiet(true)
        setState(.connecting)
        channel.cancel()
    }

    private func pingFailed(_ channel: DeviceChannel) {
        if droppedOnPurposeChannel !== channel { endedChannel = channel }
        channel.cancel()
    }

    // MARK: - Send

    /// Sends `msg` as one text frame; drops it when not connected or when `OutboundPolicy` refuses it.
    public func send(_ msg: some Encodable) {
        guard let body = encodeForSend(msg), let channel else {
            log.debug("send dropped: not connected or refused")
            return
        }
        Task {
            // A failed send is seen again by the read loop, which reconnects; only log it here.
            do { try await channel.send(body) } catch {
                log.warning("send failed: \(error.localizedDescription, privacy: .public)")
            }
        }
    }

    /// The frame bytes for `msg`, or `nil` when the policy refuses to send that verb.
    func encodeForSend(_ msg: some Encodable) -> Data? {
        guard let body = try? encoder.encode(msg) else { return nil }
        let type = (try? JSONSerialization.jsonObject(with: body) as? [String: Any])?["type"] as? String
        guard let type, OutboundPolicy.allows(type: type) else { return nil }
        return body
    }

    // MARK: - Connection loop

    private func restartIfRunning() {
        guard runTask != nil else { return }
        stop()
        start()
    }

    private func run(generation mine: Int) async {
        var backoff = initialBackoff
        while !Task.isCancelled {
            let outcome = await connectOnce()
            if Task.isCancelled { return }
            let ended = channel
            connected = false
            channel = nil
            endedChannel = nil

            if let ended, droppedOnPurposeChannel === ended {
                // We cancelled that channel ourselves: not a failure, no probe, no wait.
                droppedOnPurposeChannel = nil
                backoff = initialBackoff
                continue
            }
            droppedOnPurposeChannel = nil
            if outcome.wasConnected { grace.connected(); setQuiet(false) }

            if outcome.failure == .tokenReplaced, !outcome.afterTokenReplaced {
                // Close 4002: this token was replaced by a rotated one. Reconnect at once with the
                // credential's current token; never a banner, never "not paired".
                backoff = initialBackoff
                lastEndedByTokenReplaced = true
                setState(.connecting)
                continue
            }
            lastEndedByTokenReplaced = false
            if outcome.retryWithPreviousToken {
                // A rotation's new token was refused before it ever worked: one try with the old one.
                tryPreviousToken = true
                triedPreviousToken = true
                continue
            }

            let failure = await probe.refine(outcome.failure, host: host, port: port)
            if Task.isCancelled { return }
            let next = failure.state
            if outcome.usedPreviousToken, !outcome.wasConnected {
                // The one try with the previous token did not reach an answer (a network failure):
                // keep presenting it until the server answers, so a blip never reads as unpaired.
                if case .notPaired = next {} else { tryPreviousToken = true }
            }
            var stayedQuiet = false
            switch grace.attemptFailed(state: next, at: now()) {
            case .publish(let published):
                setQuiet(false)
                setState(published)
            case .stayConnecting:
                stayedQuiet = true
                setState(.connecting)
            }
            if case .notPaired = next {
                // The server said this device is not paired. Do not reconnect.
                if generation == mine { runTask = nil }
                return
            }
            if next == .secureConnectionNeeded {
                // The server refuses plaintext and will keep refusing it: stop until the device is
                // secured (which starts a new client).
                if generation == mine { runTask = nil }
                return
            }
            if outcome.wasConnected { backoff = initialBackoff }
            if stayedQuiet { backoff = initialBackoff }
            // Another key at the pinned address: keep trying, slowly (a hostile network heals when he
            // is home); Try now still wakes the loop.
            if case .serverKeyChanged = next { backoff = maxBackoff }
            if retryPending {
                retryPending = false
                backoff = initialBackoff
                continue
            }
            let wait = Task { [sleep, backoff] in await sleep(backoff) }
            backoffWait = wait
            await wait.value
            if generation == mine { backoffWait = nil }
            if wait.isCancelled { backoff = initialBackoff } else { backoff = min(backoff * 2, maxBackoff) }
        }
    }

    private struct Outcome {
        let failure: ConnectionFailure
        let wasConnected: Bool
        /// The last attempt also ended with close 4002: do not loop on it.
        var afterTokenReplaced = false
        /// A rotation's new token was refused before it ever worked; try the previous one once.
        var retryWithPreviousToken = false
        /// This attempt presented the rotation's previous token.
        var usedPreviousToken = false
    }

    /// The token for this attempt: the credential's current one, or (once, right after the new one was
    /// refused) a rotation's previous one, never a retired one.
    private func tokenForAttempt(_ credential: DeviceCredential) -> (token: String, isPrevious: Bool) {
        defer { tryPreviousToken = false }
        if tryPreviousToken, credential.serverPin != nil, let previous = credential.previousToken,
           !isRetired(previous) {
            return (previous, true)
        }
        return (credential.token, false)
    }

    /// The rotation's previous token may never be presented again: a connection with the new one
    /// succeeded in this run, or the Keychain marker says it did in an earlier one.
    private func isRetired(_ previous: String) -> Bool {
        retiredTokens.contains(previous) || credentialStore?.isRetired(token: previous) == true
    }

    /// One connection, from the upgrade to its end.
    private func connectOnce() async -> Outcome {
        // The Keychain cannot be read now (or the item is gone): nothing is sent; try again later.
        guard let credential = currentCredential() else {
            return Outcome(failure: .other, wasConnected: false)
        }
        let (token, isPrevious) = tokenForAttempt(credential)
        // A host that has no URL fails here, loudly: no token goes anywhere else instead. The pin, if
        // any, decides the scheme: a pinned credential is only ever used on `wss://` with that pin.
        guard let channel = try? makeChannel(host, port, token, credential.serverPin) else {
            return Outcome(failure: .badAddress, wasConnected: false)
        }
        self.channel = channel
        channel.resume()

        // Hello first, then Subscribe, as `NetworkClient` does: every topic, decisions rendered.
        // With numbered frames behind it the client waits for the Welcome before it subscribes, so
        // `resume` goes only to a daemon that lists "seq"; with none it subscribes at once as before.
        let resume = seqTracker.resume
        let hello = ClientHello(clientId: UUID().uuidString, protocolVersion: 4)
        let subscribe = ClientSubscribe(topics: [], rendersDecisions: true)
        guard let helloBody = try? encoder.encode(hello), let subscribeBody = try? encoder.encode(subscribe) else {
            channel.cancel()
            return Outcome(failure: .other, wasConnected: false)
        }
        let subscribeAtOnce = resume.isEmpty
        let sends = Task { [channel] in
            try await channel.send(helloBody)
            if subscribeAtOnce { try await channel.send(subscribeBody) }
        }
        var lateSubscribe: Task<Void, Never>?

        // Nothing answered Hello in time: give up on this socket.
        let deadline = Task { [channel, handshakeTimeout, deadlineSleep] in
            await deadlineSleep(handshakeTimeout)
            if !Task.isCancelled { channel.cancel() }
        }
        var pinger: Task<Void, Never>?
        var wasConnected = false
        defer {
            sends.cancel()
            lateSubscribe?.cancel()
            deadline.cancel()
            pinger?.cancel()
            channel.cancel()
        }

        let afterTokenReplaced = lastEndedByTokenReplaced
        func ended(_ failure: ConnectionFailure) -> Outcome {
            var outcome = Outcome(failure: failure, wasConnected: wasConnected, afterTokenReplaced: afterTokenReplaced,
                                  usedPreviousToken: isPrevious)
            if case .notPaired = failure.state, !wasConnected, !isPrevious, !triedPreviousToken,
               credential.serverPin != nil, let previous = credential.previousToken, !isRetired(previous) {
                outcome.retryWithPreviousToken = true
            }
            return outcome
        }

        while !Task.isCancelled {
            let data: Data
            do { data = try await channel.receive() } catch {
                return ended(channel.failure(for: error))
            }
            // Parsed off the main actor, one frame at a time (the next is not read until this one is
            // back), so the order is the order received.
            let frame = await decodeExecutor.run(data)
            // Stopped while the frame was being decoded: a stopped client publishes nothing more.
            if Task.isCancelled { break }
            let hosted = frame.hosted
            if case .unauthorized(let reason) = hosted.msg {
                return ended(.unauthorizedFrame(reason: reason))
            }
            if !wasConnected {
                wasConnected = true
                deadline.cancel()
                settleRotation(credential: credential, wasPrevious: isPrevious)
                serverFeatures = Set(frame.welcomeFeatures)
                welcomeHost = frame.welcomeHost
                if !subscribeAtOnce {
                    // A daemon run other than the one the numbers came from (it restarted) numbers
                    // from 1 again: the tracker drops them here, and the Subscribe asks for nothing
                    // to resume, so the snapshots come back as for a fresh client.
                    seqTracker.observe(frame.seq)
                    let sendResume = serverFeatures.contains(SeqWire.feature) ? seqTracker.resume : [:]
                    let body = try? encoder.encode(ClientSubscribe(topics: [], rendersDecisions: true,
                                                                   resume: sendResume,
                                                                   seqEpoch: seqTracker.epoch))
                    lateSubscribe = Task { [channel] in
                        if let body { try? await channel.send(body) }
                    }
                }
                connected = true
                retryPending = false
                grace.connected()
                setQuiet(false)
                setState(.connected)
                pinger = startPinging(channel)
            }
            // A number skipped where none can be withheld is a loss the daemon did not name.
            if case .jumped(let topic, let from, let to) = seqTracker.observe(frame.seq) {
                let skipped = ServerMsg.gap(topic: topic, host: nil, from: from, to: to, reason: .numberJump)
                messages.send(skipped)
                hostedMessages.send(HostedServerMsg(host: nil, msg: skipped))
            }
            messages.send(hosted.msg)
            hostedMessages.send(hosted)
        }
        return Outcome(failure: .other, wasConnected: wasConnected, afterTokenReplaced: afterTokenReplaced)
    }

    /// Decodes one frame: the message and its host, what `SeqTracker` reads, and a `Welcome`'s features
    /// and host. The JSON object is parsed once for all but the message (which `ServerMsg.decode`
    /// parses as it always has). Pure, so the receive loop runs it off the main actor.
    public nonisolated static func decodeFrame(_ data: Data) -> DecodedFrame {
        let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any]
        let hosted = HostedServerMsg(host: json?["host"] as? String, msg: ServerMsg.decode(from: data), raw: data)
        return DecodedFrame(hosted: hosted, seq: json.map { SeqFrame(json: $0) } ?? SeqFrame.none,
                            welcomeFeatures: ServerMsg.welcomeFeatures(json: json),
                            welcomeHost: ServerMsg.welcomeHost(json: json))
    }

    /// A connection succeeded. After a rotation (`previousToken` set) this is where
    /// it ends: the new token worked (secured, the old one forgotten for good), or the old one worked
    /// after the new one was refused (restored; "Securing didn't finish").
    private func settleRotation(credential: DeviceCredential, wasPrevious: Bool) {
        triedPreviousToken = false
        guard let previous = credential.previousToken else { return }
        guard let store = credentialStore else { return }
        if wasPrevious {
            do { try store.save(credential.with(token: previous, tokenSecured: false, previousToken: .some(nil))) } catch {
                log.error("restoring the previous token was not saved: \(String(describing: error), privacy: .public)")
            }
            securingDidNotFinish = true
        } else {
            // From here on the old token is never presented again: in this run (memory), and in a
            // later one (the marker, written first in its own item, so a failed credential write
            // below cannot bring the old token back). While the credential still names the old
            // token, every successful connect lands here again and retries the write.
            retiredTokens.insert(previous)
            do { try store.retire(token: previous) } catch {
                log.error("retiring the previous token was not saved: \(String(describing: error), privacy: .public)")
            }
            do { try store.save(credential.with(tokenSecured: true, previousToken: .some(nil))) } catch {
                log.error("securing the new token was not saved: \(String(describing: error), privacy: .public)")
            }
        }
        credentialRevision += 1
    }

    /// A WebSocket ping every `pingInterval`; a failed ping ends the read loop through the channel.
    private func startPinging(_ channel: DeviceChannel) -> Task<Void, Never> {
        Task { [weak self, pingInterval] in
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: UInt64(pingInterval * 1_000_000_000))
                if Task.isCancelled { return }
                do { try await channel.sendPing() } catch {
                    if let self { self.pingFailed(channel) } else { channel.cancel() }
                    return
                }
            }
        }
    }

    private func setQuiet(_ quiet: Bool) {
        if isReconnectingQuietly != quiet { isReconnectingQuietly = quiet }
    }

    private func setState(_ new: ConnectionState) {
        if state != new { state = new }
        if case .connected = new {} else { connected = false }
    }
}
