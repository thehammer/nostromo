#if !os(tvOS)
// Not compiled for tvOS: the Apple TV is read-only (no Secure Enclave key, no push, no state-changing sender).
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
// NostromoKit — PerriAnswerStore.swift
//
// The operator's answers to Perri's decisions from this phone, and the drafted review they read first.
//
// An answer that posts is a GitHub review under the operator's name:
//
//   tap (→ confirm) → fresh Face ID (a new `LAContext`, never the Act session's)
//     → re-check (still open, the same digests, still answerable) → sign what the card DREW → send
//     → accepted | answered elsewhere | refused | expired
//
// Leave posts nothing, so it is signed in the Act session (Face ID only when none is open).
//
//   * Cancelling Face ID sends nothing and puts back what the card said before.
//   * A signed answer goes out within 60 s of its signature, the same bytes each time, or never. After that at
//     most a status read goes out, which is not an action.
//   * The review's text is held in `review` alone, while its sheet is open: never on disk, never logged. What
//     stays after the sheet closes is the digest of what was drawn and whether its end was reached.
//
// Nothing here logs.

import Foundation
import Combine

@MainActor
public final class PerriAnswerStore: ObservableObject {

    /// What `answer` did.
    public enum Start: Equatable {
        case started
        /// It goes against Perri's recommendation: ask, then call again with `confirmed`.
        case needsConfirmation
        /// The card does not allow this answer now.
        case unavailable
    }

    public enum ReviewState: Equatable {
        case loading
        case shown(PerriReviewRendering)
        case withheld(PerriDeviceReviewWithheld)
        /// The Mac did not answer.
        case unavailable
    }

    /// The review sheet that is open.
    public struct OpenReview: Equatable {
        public let host: String
        public let decisionId: String
        public internal(set) var state: ReviewState
    }

    /// The last haptic earned. `count` tells two equal ones apart.
    public struct Felt: Equatable {
        public let count: Int
        public let event: PerriFeedback.DecisionEvent
    }

    /// How long the Mac has to send the text.
    public static let reviewWindow: Duration = .seconds(15)
    /// How long a status read has to be answered before the answer is in doubt.
    static let statusWindow: Duration = .seconds(10)

    /// This phone's last answer per decision, by `key(host:decisionId:)`.
    @Published public private(set) var attempts: [String: PerriAnswerAttempt] = [:]
    /// The one open sheet, and the only place a review's text is held.
    @Published public private(set) var review: OpenReview?
    @Published public private(set) var felt: Felt?
    /// Published so that views redraw when time alone changes it (the second at the end of a review is up).
    @Published private var glance = Glance()

    /// Every decision of a host as it stands now, `reading` and `attempt` left nil. Asked again after Face ID:
    /// with none wired nothing is signed.
    public var inputsSource: (@MainActor (_ host: String) -> [PerriDecisionCardInput])?

    /// A signed answer, until its result is known.
    private struct Send {
        let key: String
        let attemptId: String
        let envelope: ActEnvelope
        let signedAt: ContinuousClock.Instant
        /// How often it went onto the wire.
        var copies = 0
        /// When the Mac was asked where it stands, once its minute was up.
        var askedAt: ContinuousClock.Instant?
    }

    /// What was drawn of a decision's text, for the review facts its card had then.
    private struct Reading {
        let host: String
        let event: PerriDeviceReviewEvent
        let digest: String
        var facts: PerriDeviceCardReview
        var gate: ReadToEndGate

        func isRead(at now: ContinuousClock.Instant) -> Bool { gate.isRead(digest: digest, at: now) }
    }

    /// What time alone changes in the open sheet.
    private struct Glance: Equatable {
        var mode: ReadToEndGate.Mode = .scroll
        var isRead = false
    }

    /// The offer the open sheet's text was asked for.
    private struct Asked: Equatable {
        let nonce: String
        let facts: PerriDeviceCardReview
    }

    private var sends: [String: Send] = [:]
    /// What a card said before the tap whose Face ID is up.
    private var previous: [String: PerriAnswerAttempt] = [:]
    private var readings: [String: Reading] = [:]
    private var asked: Asked?
    private var loadingSince: ContinuousClock.Instant?
    private var feedback = PerriFeedback.DecisionMemory()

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
        store.objectWillChange
            .receive(on: RunLoop.main)
            .sink { [weak self] _ in MainActor.assumeIsolated { self?.dropWithdrawnReviews() } }
            .store(in: &cancellables)
    }

    /// An answer is being signed, or was signed and has no result yet.
    var awaitsHost: Bool { attempts.values.contains { $0.phase == .authenticating || $0.phase == .sending } }

    // MARK: - The cards

    static func key(host: String, decisionId: String) -> String { "\(host)|\(decisionId)" }

    /// Whether this device can sign an answer the primary will take.
    var holdsAct: Bool { actStore.canAct && actClient.primaryServesAct }

    /// The card with what this phone read of its review and where its own answer stands.
    public func card(_ input: PerriDecisionCardInput) -> PerriDecisionCardModel {
        let key = Self.key(host: input.host, decisionId: input.card.id)
        var input = input
        input.reading = reading(key, facts: input.card.review)
        input.attempt = attempts[key]
        return PerriDecisionCardModel(input)
    }

    private func reading(_ key: String, facts: PerriDeviceCardReview) -> PerriReviewReading? {
        guard let reading = readings[key], reading.facts == facts else { return nil }
        return PerriReviewReading(event: reading.event, digest: reading.digest, isRead: reading.isRead(at: clock.now()))
    }

    private func currentInput(host: String, decisionId: String) -> PerriDecisionCardInput? {
        inputsSource?(host).first { $0.card.id == decisionId }
    }

    // MARK: - Answering

    /// The operator tapped `answer` on `card`.
    @discardableResult
    public func answer(_ answer: PerriDecideAnswer, on card: PerriDecisionCardModel, confirmed: Bool = false) -> Start {
        // Seen again: the card may have been drawn before an earlier tap, or before its text was dropped.
        let card = self.card(card.input)
        guard card.enabledAnswers.contains(answer) else { return .unavailable }
        guard confirmed || !card.needsConfirmation(answer) else { return .needsConfirmation }
        let key = Self.key(host: card.host, decisionId: card.card.id)
        let tap = PerriAnswerAttempt(id: UUID().uuidString, answer: answer, nonce: card.card.nonce,
                                     phase: .authenticating)
        previous[key] = attempts[key]
        attempts[key] = tap
        let reason = card.promptReason(for: answer)
        if answer == .leave {
            session.perform(reason: reason, { [weak self] signer in
                await self?.signAndSend(tap, card: card, key: key) { $0.session.isUnlocked ? signer : nil }
            }, onDrop: { [weak self] in
                self?.putBack(tap, key: key)
            })
        } else {
            Task { @MainActor [weak self] in await self?.post(tap, card: card, key: key, reason: reason) }
        }
        return .started
    }

    /// One fresh authentication, one signature with a signer of that context alone, then both are dropped.
    private func post(_ tap: PerriAnswerAttempt, card: PerriDecisionCardModel, key: String, reason: String) async {
        guard let context = await session.authenticateForAllow(reason: reason) else { return putBack(tap, key: key) }
        defer { context.invalidate() }
        await signAndSend(tap, card: card, key: key) { $0.session.signer(with: context) }
    }

    /// Face ID passed: checks the card again, signs and sends.
    private func signAndSend(_ tap: PerriAnswerAttempt, card: PerriDecisionCardModel, key: String,
                             signer: (PerriAnswerStore) -> (any ActSigner)?) async {
        // The Face ID sheet leaves the app inactive until it is gone.
        let active = await session.waitUntilActive()
        // Wiped, or the decision is gone from the Mac, while the sheet was up.
        guard attempts[key] == tap else { return }
        // The earlier answer turned out to be taken while the sheet was up: there is nothing left to answer.
        guard active, !isTaken(previous[key], nonce: tap.nonce) else { return putBack(tap, key: key) }
        switch recheck(card, tap.answer) {
        case .refused(let reason):
            previous[key] = nil
            attempts[key]?.phase = .refused(reason)
            feel(card.host)
        case .unanswerable:
            putBack(tap, key: key)
        case .same(let current):
            guard let signer = signer(self),
                  let envelope = try? actClient.signPerriDecide(card: current, answer: tap.answer, host: current.host,
                                                                signer: signer)
            else { return putBack(tap, key: key) }
            previous[key] = nil
            sends = sends.filter { $0.value.key != key }
            // The 60 s run from the signature, which is made after Face ID.
            sends[envelope.actionId] = Send(key: key, attemptId: tap.id, envelope: envelope, signedAt: clock.now())
            attempts[key]?.phase = .sending
            transmit(envelope.actionId)
            feel(card.host)
            scheduleChecks()
        }
    }

    private func isTaken(_ attempt: PerriAnswerAttempt?, nonce: String) -> Bool {
        guard let attempt, attempt.nonce == nonce else { return false }
        switch attempt.phase {
        case .accepted, .answeredElsewhere: return true
        case .authenticating, .sending, .refused, .expired: return false
        }
    }

    private enum Recheck {
        case same(PerriDecisionCardModel)
        case refused(ActRefusalReason)
        /// It cannot be answered from here any more, and the card says why.
        case unanswerable
    }

    /// Face ID takes seconds: whether what was tapped is still what the Mac offers.
    private func recheck(_ tapped: PerriDecisionCardModel, _ answer: PerriDecideAnswer) -> Recheck {
        guard var input = currentInput(host: tapped.host, decisionId: tapped.card.id) else { return .refused(.notOpen) }
        switch input.card.state {
        case .open:  break
        case .stale: return .refused(.decisionStale)
        default:     return .refused(.notOpen)
        }
        // A link that went meanwhile does not stop the signature: the answer has its minute to go out.
        input.canSend = true
        input.isAway = false
        input.reading = reading(Self.key(host: tapped.host, decisionId: tapped.card.id), facts: input.card.review)
        let current = PerriDecisionCardModel(input)
        guard current.localDigest == tapped.localDigest,
              current.reviewDigest(for: answer) == tapped.reviewDigest(for: answer)
        else { return .refused(.decisionChanged) }
        return current.enabledAnswers.contains(answer) ? .same(current) : .unanswerable
    }

    private func putBack(_ tap: PerriAnswerAttempt, key: String) {
        guard attempts[key] == tap else { return }
        attempts[key] = previous.removeValue(forKey: key)
    }

    // MARK: - Sending

    /// Puts a signed answer on the wire, only within its minute. With no link it waits for one.
    private func transmit(_ actionId: String) {
        guard let send = sends[actionId], clock.isWithinApproveWindow(since: send.signedAt) else { return }
        if actClient.transmit(send.envelope) == nil { sends[actionId]?.copies += 1 }
    }

    private func phase(of send: Send) -> PerriAnswerAttempt.Phase? {
        [attempts[send.key], previous[send.key]].compactMap { $0 }.first { $0.id == send.attemptId }?.phase
    }

    /// A later tap may be showing Face ID: then this is what a cancel puts back.
    private func set(_ phase: PerriAnswerAttempt.Phase, for send: Send) {
        if attempts[send.key]?.id == send.attemptId {
            attempts[send.key]?.phase = phase
        } else if previous[send.key]?.id == send.attemptId {
            previous[send.key]?.phase = phase
        }
        feel(send.envelope.host)
    }

    /// The link is up or the app is back: what never went out goes, and what went is asked about.
    private func resume() {
        checkTimeouts()
        for (id, send) in sends {
            if send.copies > 0 {
                ask(about: id)
            } else if phase(of: send) == .sending {
                transmit(id)
            }
        }
    }

    /// A read: where a sent answer stands. It answers nothing.
    private func ask(about actionId: String) {
        guard let send = sends[actionId] else { return }
        actClient.requestStatus(host: send.envelope.host, actionIds: [actionId])
    }

    // MARK: - What the Mac says

    func handle(_ frame: HostedServerMsg) {
        switch frame.msg {
        case .deviceActResult(let result):
            clock.sync(serverTimeMs: result.serverTimeMs)
            apply(result)
        case .perriReviewText(let text):
            guard let host = frame.host else { return }
            receive(text, host: host)
        case .hostUnavailable(let host, _):
            if review?.host == host, review?.state == .loading { setReview(.unavailable) }
        default:
            break
        }
    }

    private func apply(_ result: DeviceActResultWire) {
        guard let send = sends[result.actionId] else { return }
        switch result.state {
        case .answered:
            end(result.actionId, .accepted)
        case .answeredElsewhere:
            let answer = result.choice.flatMap(PerriDeviceAnswer.init(rawValue:)) ?? .unknown
            end(result.actionId, .answeredElsewhere(by: result.by ?? send.envelope.host, answer: answer))
        case .refused:
            // The primary turned a second copy away before it reached the Mac, which may hold the first.
            let isAboutTheLaterCopy = send.copies > 1
                && (result.reason == .hostUnreachable || result.reason == .rateLimited)
            if result.reason == .decisionChanged { forgetReading(send.key) }
            end(result.actionId, .refused(isAboutTheLaterCopy ? .mayHaveReached : result.reason))
        case .lost:
            end(result.actionId, .refused(.mayHaveReached))
        case .neverReceived:
            // Status only: the Mac never got it.
            if clock.isWithinApproveWindow(since: send.signedAt) {
                transmit(result.actionId)
            } else {
                end(result.actionId, .expired)
            }
        default:
            break
        }
    }

    private func end(_ actionId: String, _ phase: PerriAnswerAttempt.Phase) {
        guard let send = sends.removeValue(forKey: actionId) else { return }
        set(phase, for: send)
    }

    /// `host` sent a `perri_device_state`, and `inputsSource` already answers with it.
    public func noteProjection(host: String) {
        let inputs = inputsSource?(host) ?? []
        let listed = Set(inputs.map { Self.key(host: host, decisionId: $0.card.id) })
        func isGone(_ key: String) -> Bool { key.hasPrefix("\(host)|") && !listed.contains(key) }
        for key in attempts.keys where isGone(key) { attempts[key] = nil }
        previous = previous.filter { !isGone($0.key) }
        sends = sends.filter { !isGone($0.value.key) }
        readings = readings.filter { !isGone($0.key) }
        if let review, review.host == host { refreshReview(review, inputs.first { $0.card.id == review.decisionId }) }
        feel(host)
    }

    /// The haptic for what changed on `host`'s decisions, if anything earned one.
    private func feel(_ host: String) {
        let cards = (inputsSource?(host) ?? []).map(card)
        guard let event = feedback.event(host: host, cards: cards, appActive: session.scenePhase == .active)
        else { return }
        felt = Felt(count: (felt?.count ?? 0) + 1, event: event)
    }

    // MARK: - The review sheet

    /// Opens the sheet on a decision's drafted review and asks the Mac for its text.
    public func openReview(host: String, decisionId: String) {
        // Replaced in one step: `review` going nil tells the views to take the sheet down, and on the way
        // up that closed the one just asked for.
        reviewInterrupted()
        asked = nil
        loadingSince = nil
        review = OpenReview(host: host, decisionId: decisionId, state: .loading)
        askForText()
    }

    /// Asks again after the Mac did not answer.
    public func retryReview() {
        guard review?.state == .unavailable else { return }
        askForText()
    }

    /// The text goes. What was drawn of it stays known, by its digest.
    public func closeReview() {
        reviewInterrupted()
        review = nil
        asked = nil
        loadingSince = nil
    }

    private func askForText() {
        guard let review else { return }
        guard let card = currentInput(host: review.host, decisionId: review.decisionId)?.card else {
            return setReview(.withheld(.notOpen))
        }
        asked = Asked(nonce: card.nonce, facts: card.review)
        guard actClient.requestPerriReview(host: review.host, decisionId: review.decisionId) == nil else {
            return setReview(.unavailable)
        }
        setReview(.loading)
        loadingSince = clock.now()
        scheduleChecks()
    }

    private func setReview(_ state: ReviewState) {
        // A text that leaves the screen is not being read, however long the next one takes.
        if case .shown = state {} else { reviewInterrupted() }
        loadingSince = nil
        review?.state = state
    }

    private func receive(_ frame: PerriDeviceReviewTextFrame, host: String) {
        guard let review, review.host == host, review.decisionId == frame.decisionId,
              let facts = currentInput(host: host, decisionId: frame.decisionId)?.card.review else { return }
        guard let text = frame.review, let drawn = PerriReviewRendering(text) else {
            return setReview(.withheld(frame.withheld ?? .unknown))
        }
        let key = Self.key(host: host, decisionId: frame.decisionId)
        // The same text stays read; another starts unread.
        var gate = readings[key]?.gate ?? ReadToEndGate()
        gate.cardAppeared(digest: drawn.digest, at: clock.now())
        gate.cardReappeared(digest: drawn.digest, at: clock.now())
        readings[key] = Reading(host: host, event: drawn.event, digest: drawn.digest, facts: facts, gate: gate)
        setReview(.shown(drawn))
        scheduleChecks()
    }

    /// The Mac's list moved while the sheet is open: another offer, or other facts of the review, is read again.
    private func refreshReview(_ review: OpenReview, _ input: PerriDecisionCardInput?) {
        guard let card = input?.card, card.state != .left else { return setReview(.withheld(.notOpen)) }
        guard card.state == .open, asked != Asked(nonce: card.nonce, facts: card.review) else { return }
        askForText()
    }

    private func forgetReading(_ key: String) {
        readings[key] = nil
        if let review, Self.key(host: review.host, decisionId: review.decisionId) == key { askForText() }
    }

    /// Act was withdrawn, or a Mac no longer accepts this phone: what it showed is not this phone's to keep.
    private func dropWithdrawnReviews() {
        func isAllowed(_ host: String) -> Bool { actStore.tier == .act && actStore.hostsAccepted.contains(host) }
        readings = readings.filter { isAllowed($0.value.host) }
        if let review, !isAllowed(review.host) { closeReview() }
    }

    // MARK: - Reading to the end

    /// Which way the end of the text can be reached now.
    public var reviewMode: ReadToEndGate.Mode {
        guard let reading = shownReading else { return .scroll }
        return reading.gate.mode(digest: reading.digest, at: clock.now())
    }

    /// The end of the text came on screen, or left it.
    public func reviewEndMoved(visible: Bool) {
        updateGate { gate, digest, now in
            if visible {
                gate.endBecameVisible(digest: digest, at: now)
            } else {
                gate.endLeftScreen(digest: digest, at: now)
            }
        }
    }

    /// The sheet's scroll view reported its geometry: the end can be observed.
    public func reviewGeometryReported() {
        updateGate { gate, digest, _ in gate.geometryReported(digest: digest) }
    }

    /// The text cannot be seen for now (the app left the foreground, something covers it).
    public func reviewInterrupted() {
        updateGate { gate, _, now in gate.visibilityInterrupted(at: now) }
    }

    /// The paged reader shows its last page.
    public func reviewLastPageShown() {
        updateGate { gate, digest, now in gate.lastPageShown(digest: digest, at: now) }
    }

    private var shownKey: String? {
        guard let review, case .shown = review.state else { return nil }
        return Self.key(host: review.host, decisionId: review.decisionId)
    }

    private var shownReading: Reading? { shownKey.flatMap { readings[$0] } }

    private func updateGate(_ change: (inout ReadToEndGate, _ digest: String, _ now: ContinuousClock.Instant) -> Void) {
        guard let key = shownKey, var reading = readings[key] else { return }
        change(&reading.gate, reading.digest, clock.now())
        readings[key] = reading
        scheduleChecks()
    }

    // MARK: - Time

    func connectionChanged(_ up: Bool) {
        if up { resume() }
    }

    /// The app is in the foreground again.
    public func didBecomeActive() { resume() }

    /// Ends what ran out of time. Runs by itself while something waits; public so it can be driven by hand.
    public func checkTimeouts() {
        for (id, send) in sends where phase(of: send) == .sending && !clock.isWithinApproveWindow(since: send.signedAt) {
            if send.copies == 0 {
                end(id, .expired)
            } else if let askedAt = send.askedAt {
                // It stays known: a result that comes later still corrects this.
                if clock.now() - askedAt >= Self.statusWindow { set(.refused(.mayHaveReached), for: send) }
            } else if !transport.connected {
                // It left this device: "not sent" would be a claim nobody can make.
                set(.refused(.mayHaveReached), for: send)
            } else {
                sends[id]?.askedAt = clock.now()
                ask(about: id)
            }
        }
        if let loadingSince, clock.now() - loadingSince >= Self.reviewWindow { setReview(.unavailable) }
        let current = Glance(mode: reviewMode, isRead: isShownRead)
        if current != glance { glance = current }
    }

    private var isShownRead: Bool { shownReading?.isRead(at: clock.now()) ?? false }

    /// Whether the open sheet may change within seconds by time alone, so it is checked several times a second.
    private var isReading: Bool {
        loadingSince != nil || (shownKey != nil && !isShownRead) || isShownRead != glance.isRead
    }

    private func scheduleChecks() {
        guard checkTask == nil else { return }
        checkTask = Task { @MainActor [weak self] in
            while let self, !Task.isCancelled,
                  self.isReading || self.sends.values.contains(where: { self.phase(of: $0) == .sending }) {
                try? await Task.sleep(for: self.isReading ? .milliseconds(200) : .seconds(1))
                self.checkTimeouts()
            }
            self?.checkTask = nil
        }
    }

    // MARK: - End

    /// Forgets every answer, every reading and the text (revoke, un-pair).
    func wipe() {
        closeReview()
        attempts = [:]
        previous = [:]
        sends = [:]
        readings = [:]
        felt = nil
        feedback = PerriFeedback.DecisionMemory()
    }
}
#endif
