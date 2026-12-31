#if !os(tvOS)
// Not compiled for tvOS: the Apple TV is read-only (no Secure Enclave key, no push, no state-changing sender).
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
// NostromoKit — PerriStartStore.swift
//
// Start review: the operator starts Perri's review on a personal Mac from this phone, and where that tap
// stands per Mac (`PerriStartAttempt`). A start spends money on that Mac, so the rules are Send's:
//
//   tap → Face ID if no Act session is open → sign → send → started | refused | no answer in 30 s
//
//   * A start goes onto the wire only as the consequence of a tap, with the app in the foreground. The
//     timer, a reconnect, a launch and a projection send none: at most they ask the Mac where a sent
//     start stands (a status read, not an action).
//   * A tap after "no answer" sends the identical signed envelope again while its window lasts (the Mac
//     runs an action id once). After a refusal, or past the window, a tap signs a new one.
//   * A cancelled Face ID sends nothing and puts back what the card said before.
//
// Nothing here logs.

import Foundation
import Combine

@MainActor
public final class PerriStartStore: ObservableObject {

    /// How long a sent start may go unanswered before the card says so.
    public static let answerWindow: Duration = .seconds(30)
    static let checkInterval: Duration = .seconds(1)

    /// This phone's last tap on Start per Mac. No entry: none, or it was cancelled.
    @Published public private(set) var attempts: [String: PerriStartAttempt] = [:]

    /// The last signed start of a Mac, kept so a tap can send the same bytes again.
    private struct Signed {
        let envelope: ActEnvelope
        let signedAt: ContinuousClock.Instant
        /// When it last went onto the wire. nil: it never did, or the Mac said it never got it.
        var sentAt: ContinuousClock.Instant?
        /// It went onto the wire more than once: what refuses the later copy says nothing of the first.
        var wasSentAgain = false
    }
    /// By Mac, until the Mac's own answer about it is known.
    private var signed: [String: Signed] = [:]
    /// What the card said before the tap whose Face ID is up: a cancel puts it back.
    private var previous: [String: PerriStartAttempt] = [:]

    private let transport: any DaemonTransport
    private let actClient: DeviceActClient
    private let actStore: DeviceActStore
    private let session: ActSession
    private let clock: ActClock
    private var cancellables = Set<AnyCancellable>()
    private var checkTask: Task<Void, Never>?

    public init(transport: any DaemonTransport, client: DeviceActClient, store: DeviceActStore,
                session: ActSession, clock: ActClock) {
        self.transport = transport
        self.actClient = client
        self.actStore = store
        self.session = session
        self.clock = clock
        transport.framePublisher
            .receive(on: RunLoop.main)
            .sink { [weak self] frame in MainActor.assumeIsolated { self?.handle(frame) } }
            .store(in: &cancellables)
        transport.connectedPublisher
            .removeDuplicates()
            .receive(on: RunLoop.main)
            .sink { [weak self] up in MainActor.assumeIsolated { self?.connectionChanged(up) } }
            .store(in: &cancellables)
    }

    /// A start is being signed, or was sent and has no answer yet.
    var awaitsHost: Bool { attempts.values.contains { $0.isInFlight } }

    // MARK: - Start

    /// The operator tapped Start review on `host`'s card.
    public func start(host: String) {
        guard maySend(to: host), attempts[host]?.isInFlight != true else { return }
        previous[host] = attempts[host]
        let tap = PerriStartAttempt(id: UUID().uuidString, phase: .authenticating)
        let tappedAt = clock.now()
        attempts[host] = tap
        session.perform(reason: ActCopy.perriStartReason(host: host), { [weak self] signer in
            await self?.send(tap, host: host, tappedAt: tappedAt, signer: signer)
        }, onDrop: { [weak self] in
            self?.putBack(tap, host: host)
        })
    }

    private func maySend(to host: String) -> Bool {
        transport.connected && holdsAct && actStore.hostsAccepted.contains(host)
    }

    /// Whether this device can sign an action the primary will take.
    var holdsAct: Bool { actStore.canAct && actClient.primaryServesAct }

    private func send(_ tap: PerriStartAttempt, host: String, tappedAt: ContinuousClock.Instant,
                      signer: any ActSigner) async {
        // The Face ID sheet leaves the app inactive until it is gone.
        let active = await session.waitUntilActive()
        // Wiped, or the start sent before answered, while the sheet was up: there is nothing left to send.
        guard isWaiting(tap, host: host) else { return }
        guard active, session.isUnlocked else { return putBack(tap, host: host) }
        guard clock.isWithinWindow(since: tappedAt) else { return set(.refused(.expired), host: host) }
        // A link that went meanwhile is found by `transmit`, after signing: the next tap sends this same action.
        guard !transport.connected || maySend(to: host) else { return putBack(tap, host: host) }

        guard let envelope = envelope(for: host, signer: signer) else { return putBack(tap, host: host) }
        let wentBefore = signed[host]?.sentAt != nil
        if actClient.transmit(envelope) == nil {
            signed[host]?.sentAt = clock.now()
            signed[host]?.wasSentAgain = wentBefore
            set(.sending, host: host)
        } else {
            // The copy sent earlier may still be answered: "No connection" would deny it.
            set(wentBefore ? .noAnswer : .notSent, host: host)
        }
        scheduleChecks()
    }

    /// What this tap puts on the wire. After "no answer" or "not sent", and while its window lasts, the kept
    /// envelope: the Mac runs an action once however often it arrives. Otherwise a newly signed one, which is
    /// kept. nil when it could not be signed.
    private func envelope(for host: String, signer: any ActSigner) -> ActEnvelope? {
        let before = previous[host]?.phase
        if let kept = signed[host], before == .noAnswer || before == .notSent,
           clock.isWithinWindow(since: kept.signedAt) {
            return kept.envelope
        }
        guard let envelope = try? actClient.signPerriStart(host: host, signer: signer) else { return nil }
        signed[host] = Signed(envelope: envelope, signedAt: clock.now())
        return envelope
    }

    private func isWaiting(_ tap: PerriStartAttempt, host: String) -> Bool { attempts[host] == tap }

    private func putBack(_ tap: PerriStartAttempt, host: String) {
        if isWaiting(tap, host: host) { attempts[host] = previous[host] }
    }

    private func set(_ phase: PerriStartAttempt.Phase, host: String) {
        attempts[host]?.phase = phase
    }

    // MARK: - Answers

    func handle(_ frame: HostedServerMsg) {
        guard case .deviceActResult(let result) = frame.msg else { return }
        clock.sync(serverTimeMs: result.serverTimeMs)
        guard let host = signed.first(where: { $0.value.envelope.actionId == result.actionId })?.key else { return }
        switch result.state {
        case .runStarted, .runInProgress:
            // The daemon always stamps its answer; the primary's clock stands in if one ever does not.
            let atMs = result.atMs > 0 ? result.atMs : clock.createdAtMs()
            signed[host] = nil
            set(.started(runId: result.runId ?? "", atMs: Int64(clamping: atMs)), host: host)
        case .refused, .lost:
            let mayHaveReached = result.state == .lost || isAboutTheLaterCopyOnly(result.reason, host: host)
            // The Mac's own refusal is final for its action id: the next tap signs a new one.
            if !mayHaveReached || result.state == .lost { signed[host] = nil }
            let phase = PerriStartAttempt.Phase.refused(mayHaveReached ? .mayHaveReached : result.reason)
            if attempts[host]?.phase == .authenticating {
                // About the start before this tap: what a cancelled Face ID puts back.
                previous[host]?.phase = phase
            } else {
                set(phase, host: host)
            }
        case .neverReceived:
            // Status only: the Mac never got it. It goes again only if the operator taps again.
            signed[host]?.sentAt = nil
            if attempts[host]?.phase == .sending { set(.noAnswer, host: host) }
        default:
            break
        }
    }

    /// The primary turned a second copy away before it reached the Mac, which may hold the first.
    private func isAboutTheLaterCopyOnly(_ reason: ActRefusalReason?, host: String) -> Bool {
        signed[host]?.wasSentAgain == true && (reason == .hostUnreachable || reason == .rateLimited)
    }

    /// `host` sent a `perri_device_state`: once a review is under way there, why an earlier tap of this
    /// phone did not start one is old news.
    func noteProjection(host: String, state: PerriDeviceState) {
        guard state.run?.state == .queued || state.run?.state == .running else { return }
        switch attempts[host]?.phase {
        case .refused, .notSent, .noAnswer:
            attempts[host] = nil
            signed[host] = nil
        case .authenticating, .sending, .started, nil:
            break
        }
    }

    // MARK: - Waiting

    func connectionChanged(_ up: Bool) {
        if up { askAboutUnanswered() }
    }

    /// The app is in the foreground again.
    public func didBecomeActive() {
        endWaits(asking: false)
        askAboutUnanswered()
    }

    /// Ends the waits that ran out. Runs every second by itself while a start waits; public so it can be
    /// driven by hand.
    public func checkTimeouts() { endWaits(asking: true) }

    private func endWaits(asking: Bool) {
        for (host, start) in signed {
            switch attempts[host]?.phase {
            case .sending:
                guard let sentAt = start.sentAt, clock.now() - sentAt >= Self.answerWindow else { continue }
                set(.noAnswer, host: host)
                if asking { ask(about: start) }
            case .noAnswer, .notSent:
                if !clock.isWithinWindow(since: start.signedAt) { set(.refused(.expired), host: host) }
            default:
                continue
            }
        }
    }

    /// A read: where a sent start with no answer stands, an expired one too, for the Mac may have run it.
    /// It starts nothing.
    private func askAboutUnanswered() {
        for start in signed.values where start.sentAt != nil { ask(about: start) }
    }

    private func ask(about start: Signed) {
        actClient.requestStatus(host: start.envelope.host, actionIds: [start.envelope.actionId])
    }

    /// Whether a sent (or unsent) start can still change by time alone.
    private var isWaitingOnTime: Bool {
        signed.keys.contains { host in
            switch attempts[host]?.phase {
            case .authenticating, .sending, .noAnswer, .notSent: return true
            case .started, .refused, nil: return false
            }
        }
    }

    private func scheduleChecks() {
        guard checkTask == nil else { return }
        checkTask = Task { @MainActor [weak self] in
            while self?.isWaitingOnTime == true, !Task.isCancelled {
                try? await Task.sleep(for: Self.checkInterval)
                self?.checkTimeouts()
            }
            self?.checkTask = nil
        }
    }

    // MARK: - End

    /// Forgets every start (revoke, un-pair).
    func wipe() {
        attempts = [:]
        signed = [:]
        previous = [:]
    }
}
#endif
