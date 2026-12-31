#if !os(tvOS)
// Not compiled for tvOS: the Apple TV is read-only (no Secure Enclave key, no push, no state-changing sender).
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
// NostromoKit — PerriAutoStore.swift
//
// Perri's auto mode on every Mac, as each last said (`perri_auto_status`), and this phone's own taps on it.
//
// Turning it on lets a Mac post reviews as the operator with nobody asked, so it takes the most care here:
//
//   the sheet's button → fresh Face ID, always (a new `LAContext`, never the Act session's)
//     → re-check (the same rules, still on offer) → sign the digest of the rules the sheet DREW → send
//
//   * `confirm` is the only way to turn it on or keep it on, and only a sheet's button calls it. Nothing here
//     does so by itself: not at launch, not in the background, not after a failure.
//   * Cancelling Face ID sends nothing. A signed frame goes out within 60 s of its signature or never.
//
// Turning it off is the kill switch: one tap, no Face ID, any paired phone, any Mac.
//
// Nothing here logs, and nothing is written to disk.

import Foundation
import Combine

@MainActor
public final class PerriAutoStore: ObservableObject {

    /// The last haptic earned. `count` tells two equal ones apart.
    public struct Felt: Equatable {
        public let count: Int
        public let event: PerriFeedback.AutoEvent
    }

    /// How long a Turn off may wait for a link, and for its answer.
    static let offWindow: Duration = .seconds(15)
    /// How long a status read has to be answered before a sent arm is in doubt.
    static let statusWindow: Duration = .seconds(10)

    /// The last card of each Mac, by its name; the primary's own is among them.
    @Published public private(set) var cards: [String: PerriDeviceAutoCard] = [:]
    /// This phone's last tap per Mac.
    @Published public private(set) var attempts: [String: PerriAutoAttempt] = [:]
    @Published public private(set) var felt: Felt?

    /// A signed arm or keep-on, until its result is known.
    private struct Arm {
        let attemptId: String
        let envelope: ActEnvelope
        let signedAt: ContinuousClock.Instant
        /// How often it went onto the wire.
        var copies = 0
        /// When the Mac was asked where it stands, once its minute was up.
        var askedAt: ContinuousClock.Instant?
    }

    /// A Turn off, until its result is known. The daemon tells the same action id its first result again.
    private struct Off {
        let host: String
        let attemptId: String
        let tappedAt: ContinuousClock.Instant
    }

    private var arms: [String: Arm] = [:]
    private var offs: [String: Off] = [:]
    /// What a Mac's line said of this phone's last tap before the one whose Face ID is up.
    private var previous: [String: PerriAutoAttempt] = [:]
    private var turnedOffHere: [String: Int64] = [:]
    private var feedback = PerriFeedback.AutoMemory()
    /// Set by `wipe()`: a card already on its way must not come back. Cleared by the next connection.
    private var isWiped = false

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

    /// Whether this device can sign what the primary will take.
    var holdsAct: Bool { actStore.canAct && actClient.primaryServesAct }

    /// When this phone's own Turn off was taken on `host`, by the Mac's clock.
    public func turnedOffHereAtMs(host: String) -> Int64? { turnedOffHere[host] }

    /// A tap is at Face ID, or was sent and has no answer yet. Each ends by itself (`checkTimeouts`).
    var awaitsHost: Bool { attempts.values.contains { $0.phase == .authenticating || $0.phase == .sending } }

    // MARK: - Off

    /// Turns it off on `host`. No Face ID, no Act: any paired phone may.
    public func turnOff(host: String) {
        if let attempt = attempts[host], attempt.kind == .turnOff, attempt.phase == .sending { return }
        // An arm still travelling must not go out after this.
        forgetSends(to: host)
        let tap = PerriAutoAttempt(id: UUID().uuidString, kind: .turnOff, phase: .sending)
        attempts[host] = tap
        let actionId = ActionID.new()
        offs[actionId] = Off(host: host, attemptId: tap.id, tappedAt: clock.now())
        transmitOff(actionId)
        feel(host)
        scheduleChecks()
    }

    /// Goes out only within its window: after that this phone has said that it was not turned off.
    private func transmitOff(_ actionId: String) {
        guard let off = offs[actionId], clock.now() - off.tappedAt < Self.offWindow else { return }
        actClient.sendPerriAutoOff(host: off.host, actionId: actionId)
    }

    // MARK: - On, and kept on

    /// The operator tapped the button of `sheet`, which is on screen. Asks for Face ID every time.
    public func confirm(_ sheet: PerriAutoSheetModel) {
        guard sheet.canConfirm, let rules = sheet.rules, attempts[sheet.host]?.isArming != true else { return }
        let offer = recheck(sheet, rules)
        guard offer != .gone else { return }
        let tap = PerriAutoAttempt(id: UUID().uuidString, kind: sheet.op.attemptKind, phase: .authenticating)
        previous[sheet.host] = attempts[sheet.host]
        attempts[sheet.host] = tap
        feel(sheet.host)
        guard offer == .same else { return set(.refused(.scopeChanged), attemptId: tap.id, host: sheet.host) }
        Task { @MainActor [weak self] in await self?.arm(tap, sheet: sheet, rules: rules) }
    }

    /// One fresh authentication, one signature with a signer of that context alone, then both are dropped.
    private func arm(_ tap: PerriAutoAttempt, sheet: PerriAutoSheetModel, rules: PerriAutoRules) async {
        let host = sheet.host
        guard let context = await session.authenticateForAllow(reason: sheet.promptReason) else {
            return putBack(tap, host: host)
        }
        defer { context.invalidate() }
        // The Face ID sheet leaves the app inactive until it is gone.
        let active = await session.waitUntilActive()
        // Wiped, or turned off, while the sheet was up.
        guard attempts[host] == tap else { return }
        guard active else { return putBack(tap, host: host) }
        switch recheck(sheet, rules) {
        case .gone:         return putBack(tap, host: host)
        case .rulesChanged: return set(.refused(.scopeChanged), attemptId: tap.id, host: host)
        case .same:         break
        }
        guard let signer = session.signer(with: context),
              let envelope = try? actClient.signPerriAuto(host: host, op: sheet.op, rules: rules, signer: signer)
        else { return putBack(tap, host: host) }
        forgetSends(to: host)
        // The 60 s run from the signature, which is made after Face ID.
        arms[envelope.actionId] = Arm(attemptId: tap.id, envelope: envelope, signedAt: clock.now())
        set(.sending, attemptId: tap.id, host: host)
        transmitArm(envelope.actionId)
        scheduleChecks()
    }

    private enum Recheck {
        case same
        /// The Mac's rules are not the ones the sheet showed.
        case rulesChanged
        /// It is not on offer from here any more, and the line says why.
        case gone
    }

    private func recheck(_ sheet: PerriAutoSheetModel, _ rules: PerriAutoRules) -> Recheck {
        guard let card = cards[sheet.host],
              PerriAutoLineModel.canArm(card, holdsAct: holdsAct,
                                        isAccepted: actStore.hostsAccepted.contains(sheet.host))
        else { return .gone }
        switch (sheet.op, card.state) {
        case (.arm, .off), (.arm, .tripped), (.arm, .lapsed), (.reconfirm, .reconfirmDue): break
        default: return .gone
        }
        return rules.scopeDigest == card.scopeDigest ? .same : .rulesChanged
    }

    private func putBack(_ tap: PerriAutoAttempt, host: String) {
        guard attempts[host] == tap else { return }
        attempts[host] = previous.removeValue(forKey: host)
    }

    /// Puts a signed frame on the wire, only within its minute. With no link it waits for one.
    private func transmitArm(_ actionId: String) {
        guard let arm = arms[actionId], clock.isWithinApproveWindow(since: arm.signedAt) else { return }
        if actClient.transmit(arm.envelope) == nil { arms[actionId]?.copies += 1 }
    }

    // MARK: - What the Macs say

    func handle(_ frame: HostedServerMsg) {
        switch frame.msg {
        case .deviceActResult(let result):
            clock.sync(serverTimeMs: result.serverTimeMs)
            apply(result)
        case .perriAutoStatus(let card):
            if let host = frame.host, !isWiped { receive(card, host: host) }
        default:
            break
        }
    }

    private func receive(_ card: PerriDeviceAutoCard, host: String) {
        let last = cards[host]
        cards[host] = card
        // The Mac's own word is newer than what its answer, or its refusal, implied.
        switch attempts[host]?.phase {
        case .accepted where card != last: attempts[host] = nil
        case .refused where card.state != last?.state, .expired where card.state != last?.state,
             .noAnswer where card.state != last?.state: attempts[host] = nil
        default: break
        }
        feel(host, card: card)
    }

    private func apply(_ result: DeviceActResultWire) {
        if let off = offs[result.actionId] {
            switch result.state {
            case .answered:
                turnedOffHere[off.host] = Int64(result.atMs)
                endOff(result.actionId, .accepted(atMs: Int64(result.atMs)))
            case .refused:
                endOff(result.actionId, .refused(result.reason))
            default:
                break
            }
        } else if let arm = arms[result.actionId] {
            switch result.state {
            case .answered:
                endArm(result.actionId, .accepted(atMs: Int64(result.atMs)))
            case .refused:
                // The primary turned a second copy away before it reached the Mac, which may hold the first.
                let isAboutTheLaterCopy = arm.copies > 1
                    && (result.reason == .hostUnreachable || result.reason == .rateLimited)
                endArm(result.actionId, .refused(isAboutTheLaterCopy ? .mayHaveReached : result.reason))
            case .lost:
                endArm(result.actionId, .refused(.mayHaveReached))
            case .neverReceived:
                // Status only: the Mac never got it.
                if clock.isWithinApproveWindow(since: arm.signedAt) {
                    transmitArm(result.actionId)
                } else {
                    endArm(result.actionId, .expired)
                }
            default:
                break
            }
        }
    }

    private func endArm(_ actionId: String, _ phase: PerriAutoAttempt.Phase) {
        guard let arm = arms.removeValue(forKey: actionId) else { return }
        set(phase, attemptId: arm.attemptId, host: arm.envelope.host)
    }

    private func endOff(_ actionId: String, _ phase: PerriAutoAttempt.Phase) {
        guard let off = offs.removeValue(forKey: actionId) else { return }
        set(phase, attemptId: off.attemptId, host: off.host)
    }

    private func set(_ phase: PerriAutoAttempt.Phase, attemptId: String, host: String) {
        guard attempts[host]?.id == attemptId else { return }
        attempts[host]?.phase = phase
        previous[host] = nil
        feel(host)
    }

    private func forgetSends(to host: String) {
        arms = arms.filter { $0.value.envelope.host != host }
        offs = offs.filter { $0.value.host != host }
    }

    /// The haptic for what changed on `host`, if anything earned one. `card` is one that just came.
    private func feel(_ host: String, card: PerriDeviceAutoCard? = nil) {
        guard let event = feedback.event(host: host, card: card, attempt: attempts[host],
                                         appActive: session.scenePhase == .active) else { return }
        felt = Felt(count: (felt?.count ?? 0) + 1, event: event)
    }

    // MARK: - Time

    func connectionChanged(_ up: Bool) {
        guard up else { return }
        isWiped = false
        feedback.linkRestarted()
        resume()
    }

    /// The app is in the foreground again.
    public func didBecomeActive() { resume() }

    /// What was tapped and has not run out goes, or is asked about. It taps nothing.
    private func resume() {
        checkTimeouts()
        for id in offs.keys { transmitOff(id) }
        for (id, arm) in arms {
            if arm.copies > 0 {
                actClient.requestStatus(host: arm.envelope.host, actionIds: [id])
            } else {
                transmitArm(id)
            }
        }
    }

    private func isSending(_ attemptId: String, _ host: String) -> Bool {
        attempts[host]?.id == attemptId && attempts[host]?.phase == .sending
    }

    /// Ends what ran out of time. Runs by itself while something waits; public so it can be driven by hand.
    public func checkTimeouts() {
        for off in offs.values
        where isSending(off.attemptId, off.host) && clock.now() - off.tappedAt >= Self.offWindow {
            // It stays known: a result that comes later still corrects this.
            set(.noAnswer, attemptId: off.attemptId, host: off.host)
        }
        for (id, arm) in arms
        where isSending(arm.attemptId, arm.envelope.host) && !clock.isWithinApproveWindow(since: arm.signedAt) {
            let host = arm.envelope.host
            if arm.copies == 0 {
                endArm(id, .expired)
            } else if let askedAt = arm.askedAt {
                if clock.now() - askedAt >= Self.statusWindow {
                    set(.refused(.mayHaveReached), attemptId: arm.attemptId, host: host)
                }
            } else if !transport.connected {
                // It left this device: "not sent" would be a claim nobody can make.
                set(.refused(.mayHaveReached), attemptId: arm.attemptId, host: host)
            } else {
                arms[id]?.askedAt = clock.now()
                actClient.requestStatus(host: host, actionIds: [id])
            }
        }
    }

    private func scheduleChecks() {
        guard checkTask == nil else { return }
        checkTask = Task { @MainActor [weak self] in
            while let self, !Task.isCancelled, self.attempts.values.contains(where: { $0.phase == .sending }) {
                try? await Task.sleep(for: .seconds(1))
                self.checkTimeouts()
            }
            self?.checkTask = nil
        }
    }

    // MARK: - End

    /// Forgets every card and every tap (revoke, un-pair).
    func wipe() {
        isWiped = true
        cards = [:]
        attempts = [:]
        previous = [:]
        arms = [:]
        offs = [:]
        turnedOffHere = [:]
        felt = nil
        feedback = PerriFeedback.AutoMemory()
    }
}

private extension PerriAutoOp {
    var attemptKind: PerriAutoAttempt.Kind { self == .arm ? .turnOn : .keepOn }
}
#endif
