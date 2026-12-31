#if !os(tvOS)
// Not compiled for tvOS: the Apple TV is read-only (no Secure Enclave key, no push, no state-changing sender).
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
// NostromoKit — HostedChatStore.swift
//
// A read-only view of one Claude conversation hosted on a personal satellite: the phone attaches to
// `(host, tag)` through the primary, shows the snapshot and live deltas, and never sends anything
// into the session. The only messages this file sends are `ClientSessionAttach` and
// `ClientSessionDetach` (a read), both naming the host; `tests/ios_policy/test_ios_hosted_chat_policy.py`
// holds it to that.
//
// The store does not branch on host name or egress: whether a focus may be read is the primary's
// decision (a `stays_on_host` refusal), and which hosts offer chat at all is the view's.
//
// Routed frames are not sequenced and the primary keeps none of them, so the store re-attaches
// itself when the link or the host comes back (one attach per transition), and never sits on a
// spinner past `answerDeadline`.
//
// A busy session sends many deltas a second. Each is applied at once to `liveTurns`, but `turns` and
// `lastUpdated` (what the view draws) are published at most once per `publishInterval`, through the
// injected scheduler: every publish redraws the conversation. Such a publish builds its layout off the
// main actor (the injected `HostedChatLayoutExecutor`) and publishes the layout and the turns together
// when the build is back. A snapshot, the cache, a retire and a refusal publish at once, with the layout
// built in place, and a build still in flight then is thrown away.

import Foundation
import Combine

/// Where a deferred publish builds its layout. `run` is handed the build (pure: it reads only the values
/// copied at publish time) and a `deliver` to call on the main actor with the result.
public struct HostedChatLayoutExecutor: Sendable {
    public let run: @MainActor @Sendable (_ build: @escaping @Sendable () -> HostedChatLayout,
                                          _ deliver: @escaping @MainActor @Sendable (HostedChatLayout) -> Void) -> Void

    public init(_ run: @escaping @MainActor @Sendable (_ build: @escaping @Sendable () -> HostedChatLayout,
                                                       _ deliver: @escaping @MainActor @Sendable (HostedChatLayout) -> Void) -> Void) {
        self.run = run
    }

    /// The app's: the build runs on a detached task and the result comes back on the main actor.
    public static let background = HostedChatLayoutExecutor { build, deliver in
        Task.detached(priority: .userInitiated) {
            let layout = build()
            await deliver(layout)
        }
    }

    /// Builds and delivers at once, before `run` returns (tests).
    public static let inline = HostedChatLayoutExecutor { build, deliver in deliver(build()) }
}

/// What a background build reads: values copied at publish time, nothing of the store.
///
/// `@unchecked Sendable`: `DaemonTurn` is not declared `Sendable`, but it is an immutable value (strings,
/// numbers, arrays and enums of them) with no reference to shared state.
private struct HostedChatLayoutJob: @unchecked Sendable {
    let turns: [DaemonTurn]
    let host: String
    let previous: HostedChatLayout

    func build() -> HostedChatLayout { HostedChatLayout(turns: turns, host: host, reusing: previous) }
}

@MainActor
public final class HostedChatStore: ObservableObject {

    public enum Phase: Equatable {
        case loading
        case live
        case notCurrent(NotCurrentReason)
        case staysOnHost(AttachKept?)
    }

    public enum NotCurrentReason: Equatable {
        case noConnection, hostUnreachable, noAnswer, busy
    }

    /// Runs `action` after `delay`; cancelling the result cancels it. Injected so tests drive time.
    public typealias Scheduler = (TimeInterval, @escaping @MainActor () -> Void) -> AnyCancellable

    public static let answerDeadline: TimeInterval = 10
    public static let maxTurns = 20
    public static let maxBlocksPerTurn = 400
    public static let maxResyncsPerMinute = 3
    public static let retryInterval: TimeInterval = 2
    /// How long the last approved or denied prompt stays in `stalls`.
    public static let stallOutcomeLifetime: TimeInterval = 30
    /// The longest a delta waits before it is published: deltas inside one interval publish once.
    public static let publishInterval: TimeInterval = 0.1

    /// The turns as last published. Deltas reach it at most once per `publishInterval`.
    @Published public private(set) var turns: [DaemonTurn] = [] {
        didSet {
            turnsVersion &+= 1
            diag.recordRender(.chatTurnsChanged)
        }
    }
    @Published public private(set) var phase: Phase = .loading
    @Published public private(set) var lastUpdated: Date?
    @Published public private(set) var sessionState: SessionState?
    /// True once `DaemonStore` replaced or wiped this store. A view holding it must ask for the current one.
    @Published public private(set) var isRetired = false
    /// Where each of the focus's questions stands (Open and answerable, Answered by whom, Closed). Read
    /// only: the answer itself goes through `HostedChatActions`.
    @Published public private(set) var questionStates: [QuestionKey: QuestionState] = [:]
    /// Tool-permission prompts waiting on the host, newest first, and the last outcome for 30 s. Read
    /// only: no device can answer one.
    @Published public private(set) var stalls: [ApprovalStall] = []
    /// Whether the focus takes device messages right now. Open until the host says otherwise.
    @Published public private(set) var deviceGateOpen = true
    /// Whether this device may answer a prompt of the focus. Unknown (an older daemon says nothing)
    /// is closed.
    @Published public private(set) var approvalsGate: ApprovalsGate = .unknown
    /// What pictures the focus's host takes (the gate's `images`); nil when it takes none or says nothing.
    @Published public private(set) var deviceImageLimits: ImageLimitsWire?
    /// Waiting prompts as cards, oldest first (then by arrival). A re-sent card replaces its old one;
    /// a card ends with its stall's approval or denial. Empty unless this device asked for cards.
    @Published public private(set) var approvalCards: [ApprovalCardWire] = []

    /// The card to show now: the oldest one, a single card at a time.
    public var currentApprovalCard: ApprovalCardWire? {
        approvalCards.first { !endedStalls.contains($0.stallId) }
    }

    /// How the stall behind the card ended, nil while it waits (or when there is no such card).
    public func stallEnd(forCard cardId: String) -> StallState? {
        guard let card = approvalCards.first(where: { $0.cardId == cardId }) else { return nil }
        return stallEnds[card.stallId]
    }

    /// The cards whose stall is still waiting: the only ones that are current.
    public var waitingApprovalCards: [ApprovalCardWire] {
        approvalCards.filter { !endedStalls.contains($0.stallId) }
    }

    /// A view has this chat open and a permission request is waiting on it.
    var showsWaitingApprovalCard: Bool { openCount > 0 && !waitingApprovalCards.isEmpty }

    /// The card kept for a stall that is no longer waiting (this phone's answer is out or accepted).
    public func keptApprovalCard(forStall stallId: String) -> ApprovalCardWire? {
        guard endedStalls.contains(stallId) else { return nil }
        return approvalCards.first { $0.stallId == stallId }
    }

    /// Says whether this phone has an answer to a card (by card id) in flight or accepted. A card
    /// whose stall has ended is kept, read-only with its outcome, while it does; removed otherwise.
    public var keepsCard: (@MainActor (String) -> Bool)?
    /// Stalls that are no longer waiting, whose cards go as soon as this phone's answer is not held.
    private var endedStalls: Set<String> = []
    /// How each ended stall ended (`approved` or `denied`; the host tells nothing finer).
    private var stallEnds: [String: StallState] = [:]

    public let host: String

    /// The turns as drawn (a background subagent's blocks under their Agent call): `turns`' layout,
    /// published with them (set just before them), so reading it builds nothing. Each build makes only
    /// the turns whose inputs changed; the rest are the previous layout's own values.
    public private(set) var layout: HostedChatLayout
    /// How many layouts were built (one per publish of `turns`), for tests.
    public private(set) var layoutBuildCount = 0
    /// How many turns those layouts built rather than reused, for tests.
    public private(set) var turnLayoutBuildCount = 0
    /// Goes up by one with every publish of `turns`: the scroll's key.
    public private(set) var turnsVersion = 0
    public let tag: String

    private let client: any DaemonTransport
    private let cache: HostedChatCache?
    private let now: () -> Date
    private let schedule: Scheduler
    /// Whether this device holds Act now, asked at each attach: only such a device asks for cards.
    private let wantsApprovalCards: () -> Bool
    /// Where `chatTurnsChanged` and `chatDeltas` are counted (off unless the operator measures performance).
    private let diag: DiagRecorder
    /// Where a deferred publish builds its layout (off the main actor in the app).
    private let layoutExecutor: HostedChatLayoutExecutor

    /// The turns with every delta applied, ahead of `turns` by at most `publishInterval`.
    private var liveTurns: [DaemonTurn] = []
    /// The time of the last delta not yet published as `lastUpdated`.
    private var pendingUpdated: Date?
    /// The one scheduled publish, while deltas wait for it.
    private var publishTimer: AnyCancellable?
    /// Set before asking the scheduler, so a scheduler that runs the publish at once cannot leave a
    /// stale `publishTimer` that blocks every later publish.
    private var publishScheduled = false
    /// A deferred publish's layout is being built. One at a time: a window that closes meanwhile waits
    /// for it (`publishAfterBuild`), so a build is never thrown away by the next one.
    private var layoutBuildInFlight = false
    /// A window closed while a build was in flight: publish again as soon as it is back.
    private var publishAfterBuild = false
    /// Goes up with every publish at once (snapshot, cache, retire, refusal): a build started before it
    /// is older than what is shown and is thrown away when it comes back.
    private var publishGeneration = 0

    private var connected: Bool
    private var hostPresent: Bool
    private var openCount = 0
    private var subscription: AnyCancellable?
    private var deadline: AnyCancellable?
    private var attached = false
    private var haveSnapshot = false
    /// Set once the primary says this focus stays on the host: nothing more is sent or shown.
    private var refused = false
    /// Set by `retire()`: this store was replaced or wiped; `open()` and `retry()` do nothing.
    private var retired = false
    private var resyncTimes: [Date] = []
    private var lastRetry: Date?
    /// Every stall seen this attach, in the order it first arrived, and when it last changed.
    private var stallLog: [(stall: ApprovalStall, since: Date)] = []
    private var stallExpiry: AnyCancellable?

    public init(host: String, tag: String, client: any DaemonTransport, cache: HostedChatCache?,
                connected: Bool = true, hostPresent: Bool = true,
                now: @escaping () -> Date = Date.init, schedule: Scheduler? = nil,
                wantsApprovalCards: @escaping () -> Bool = { false }, diag: DiagRecorder = .shared,
                layoutExecutor: HostedChatLayoutExecutor = .background) {
        self.wantsApprovalCards = wantsApprovalCards
        self.diag = diag
        self.layoutExecutor = layoutExecutor
        self.layout = HostedChatLayout(turns: [], host: host)
        self.host = host
        self.tag = tag
        self.client = client
        self.cache = cache
        self.connected = connected
        self.hostPresent = hostPresent
        self.now = now
        self.schedule = schedule ?? HostedChatStore.defaultScheduler
    }

    // MARK: - Open / close

    /// Shows what the cache holds at once, then attaches (when the link and host are up).
    /// Idempotent per live view: see `close()`.
    public func open() {
        guard !retired else { return }
        openCount += 1
        guard subscription == nil else { return }
        refused = false
        haveSnapshot = false
        if let cached = cache?.load(host: host, tag: tag) {
            publishTurnsNow(cached.turns)
            lastUpdated = cached.savedAt
            cache?.markOpened(host: host, tag: tag)
        }
        subscription = client.framePublisher
            .receive(on: RunLoop.main)
            .sink { [weak self] frame in
                MainActor.assumeIsolated { self?.handle(frame) }
            }
        if connected && hostPresent {
            phase = .loading
            sendAttach()
        } else {
            phase = .notCurrent(unavailableReason)
        }
    }

    /// Releases one view's interest. The teardown waits one main-actor hop, as
    /// `TranscriptStore.detach()` does, so an iPad width-class rebuild (whose `onDisappear` and
    /// `onAppear` can fire in either order) does not detach and re-attach.
    public func close() {
        openCount -= 1
        guard openCount <= 0 else { return }
        Task { @MainActor [weak self] in
            guard let self, self.openCount <= 0 else { return }
            self.shutDown()
        }
    }

    /// Tears down now. `DaemonStore` uses this when another chat replaces this one or on a wipe.
    func shutDown() {
        openCount = 0
        if attached { client.send(ClientSessionDetach(tag: tag, host: host)) }
        attached = false
        subscription?.cancel()
        subscription = nil
        cancelDeadline()
    }

    /// Ends this store for good: detaches, clears what it shows, and ignores later `open()`/`retry()`.
    /// `DaemonStore` calls it when another chat replaces this one and on a wipe.
    func retire() {
        retired = true
        shutDown()
        phase = .notCurrent(.noConnection)   // never a stale phase, never a spinner with no deadline
        publishTurnsNow([])
        lastUpdated = nil
        sessionState = nil
        resetAttachState()
        isRetired = true
    }

    /// Returns once this store is retired (or the awaiting task is cancelled).
    public func waitUntilRetired() async {
        for await retired in $isRetired.values where retired { return }
    }

    // MARK: - Connectivity

    /// `DaemonStore` feeds the link state and whether the roster lists the host.
    public func update(connected: Bool, hostPresent: Bool) {
        let wasUp = self.connected && self.hostPresent
        self.connected = connected
        self.hostPresent = hostPresent
        guard subscription != nil, !refused else { return }
        if !(connected && hostPresent) {
            attached = false
            cancelDeadline()
            phase = .notCurrent(unavailableReason)
        } else if !wasUp {
            phase = .loading
            sendAttach()
        }
    }

    /// Asks again (an attach is a read). At most one per `retryInterval`.
    public func retry() {
        guard !retired, subscription != nil, !refused, connected, hostPresent else { return }
        if let last = lastRetry, now().timeIntervalSince(last) < Self.retryInterval { return }
        lastRetry = now()
        phase = .loading
        sendAttach()
    }

    // MARK: - Frames

    private func handle(_ frame: HostedServerMsg) {
        guard subscription != nil, !refused else { return }
        switch frame.msg {
        case .hostUnavailable(let h, let reason) where h == host:
            guard phase == .loading || phase == .live else { return }
            hostUnavailable(reason)
        case .sessionTurns(let t, let snapshot) where frame.host == host && t == tag:
            // Replaces whatever deltas were waiting: they are older than the snapshot.
            publishTurnsNow(Array(snapshot.suffix(Self.maxTurns)))
            haveSnapshot = true
            phase = .live
            cancelDeadline()
            lastUpdated = now()
            cache?.store(host: host, tag: tag, turns: liveTurns)
        case .sessionTurnDelta(let t, let delta) where frame.host == host && t == tag:
            guard haveSnapshot else { return }
            diag.recordRender(.chatDeltas)
            apply(delta)
            pendingUpdated = now()
            cache?.store(host: host, tag: tag, turns: liveTurns)
            schedulePublish()
        case .sessionTurnOrigin(let t, let turnId, let origin) where frame.host == host && t == tag:
            guard haveSnapshot, let i = liveTurns.firstIndex(where: { $0.id == turnId }) else { return }
            let old = liveTurns[i]
            liveTurns[i] = DaemonTurn(id: old.id, userInput: old.userInput, timestamp: old.timestamp,
                                      blocks: old.blocks, isComplete: old.isComplete, origin: origin,
                                      userParts: old.userParts, sentFrom: old.sentFrom,
                                      imageCount: old.imageCount)
            schedulePublish()
        case .sessionState(let t, let state) where frame.host == host && t == tag:
            sessionState = state
        case .sessionQuestionState(let wire) where frame.host == host && wire.tag == tag:
            questionStates[wire.key] = wire.state
        case .sessionApprovalStall(let wire) where frame.host == host && wire.tag == tag:
            apply(wire)
        case .sessionDeviceGate(let t, let open, let approvals, let images) where frame.host == host && t == tag:
            deviceGateOpen = open
            approvalsGate = approvals
            deviceImageLimits = images
        case .sessionApprovalCard(let t, let card) where frame.host == host && t == tag:
            apply(card)
        case .sessionAttachRefused(let t, let reason, let kept) where frame.host == host && t == tag:
            attached = false
            cancelDeadline()
            switch reason {
            case .staysOnHost, .unknown: staysOnHost(kept)
            case .busy:                  phase = .notCurrent(.busy)
            case .resync:                resync()
            }
        default:
            break
        }
    }

    /// A stall is told as it happens, each time its state changes; the list keeps the waiting ones
    /// and the newest outcome for `stallOutcomeLifetime`.
    private func apply(_ card: ApprovalCardWire) {
        if let i = approvalCards.firstIndex(where: { $0.cardId == card.cardId }) {
            approvalCards[i] = card
        } else {
            approvalCards.append(card)
            // Oldest first; a stable sort keeps arrival order among equals.
            approvalCards = approvalCards.enumerated()
                .sorted { ($0.element.createdAtMs, $0.offset) < ($1.element.createdAtMs, $1.offset) }
                .map(\.element)
        }
    }

    private func apply(_ wire: SessionApprovalStallWire) {
        guard wire.state != .unknown else { return }
        // A prompt that was approved, denied or withdrawn is no longer a card.
        if wire.state != .waiting {
            endedStalls.insert(wire.stallId)
            stallEnds[wire.stallId] = wire.state
            pruneEndedCards()
        } else {
            endedStalls.remove(wire.stallId)
            stallEnds[wire.stallId] = nil
        }
        let stall = ApprovalStall(stallId: wire.stallId, tool: wire.tool, target: wire.target, state: wire.state)
        if let i = stallLog.firstIndex(where: { $0.stall.stallId == stall.stallId }) {
            stallLog[i] = (stall, now())
        } else {
            stallLog.append((stall, now()))
        }
        refreshStalls()
    }

    /// Removes the cards of ended stalls that this phone is not answering. Called again whenever this
    /// phone's answer changes, so a card kept for "Allowed from this phone" goes once that is settled
    /// some other way (someone else answered first).
    public func pruneEndedCards() {
        approvalCards.removeAll { card in
            endedStalls.contains(card.stallId) && keepsCard?(card.cardId) != true
        }
    }

    private func refreshStalls() {
        stallExpiry?.cancel()
        stallExpiry = nil
        let cutoff = now().addingTimeInterval(-Self.stallOutcomeLifetime)
        let newestOutcome = stallLog
            .filter { $0.stall.state != .waiting && $0.since > cutoff }
            .max { $0.since < $1.since }
        // Only the waiting ones and the newest outcome are kept at all.
        stallLog.removeAll { $0.stall.state != .waiting && $0.stall.stallId != newestOutcome?.stall.stallId }
        // Newest change first.
        stalls = stallLog.enumerated()
            .sorted { ($0.element.since, $0.offset) > ($1.element.since, $1.offset) }
            .map { $0.element.stall }
        // A kept card goes with its stall's outcome row.
        let shown = Set(stalls.map(\.stallId))
        approvalCards.removeAll { endedStalls.contains($0.stallId) && !shown.contains($0.stallId) }
        if let newestOutcome {
            let remaining = Self.stallOutcomeLifetime - now().timeIntervalSince(newestOutcome.since)
            stallExpiry = schedule(max(remaining, 0)) { [weak self] in self?.refreshStalls() }
        }
    }

    private func resetAttachState() {
        questionStates = [:]
        stallLog = []
        stallExpiry?.cancel()
        stallExpiry = nil
        stalls = []
        deviceGateOpen = true
        approvalsGate = .unknown
        deviceImageLimits = nil
        approvalCards = []
        endedStalls = []
        stallEnds = [:]
    }

    private func hostUnavailable(_ reason: HostUnavailableReason) {
        attached = false
        cancelDeadline()
        switch reason {
        case .notConnected:   phase = .notCurrent(.hostUnreachable)
        case .busy:           phase = .notCurrent(.busy)
        case .egressMetadata: staysOnHost(nil)
        case .unavailable:    phase = .notCurrent(.hostUnreachable)
        }
    }

    /// Nothing of this focus stays on the phone: view state and cache entry go, and nothing re-attaches.
    private func staysOnHost(_ kept: AttachKept?) {
        refused = true
        publishTurnsNow([])
        lastUpdated = nil
        sessionState = nil
        resetAttachState()
        phase = .staysOnHost(kept)
        cache?.remove(host: host, tag: tag)
    }

    private func resync() {
        let cutoff = now().addingTimeInterval(-60)
        resyncTimes = resyncTimes.filter { $0 > cutoff }
        guard resyncTimes.count < Self.maxResyncsPerMinute else {
            phase = .notCurrent(.noAnswer)
            return
        }
        resyncTimes.append(now())
        guard connected, hostPresent else { return }
        phase = .loading
        sendAttach()
    }

    // MARK: - Sending (attach and detach only)

    private func sendAttach() {
        haveSnapshot = false
        resetAttachState()
        client.send(ClientSessionAttach(tag: tag, host: host, approvalCards: wantsApprovalCards() ? true : nil))
        attached = true
        cancelDeadline()
        deadline = schedule(Self.answerDeadline) { [weak self] in
            guard let self, self.phase == .loading else { return }
            self.phase = .notCurrent(.noAnswer)
        }
    }

    private func cancelDeadline() {
        deadline?.cancel()
        deadline = nil
    }

    private var unavailableReason: NotCurrentReason { connected ? .hostUnreachable : .noConnection }

    // MARK: - Publishing

    /// Shows `new` now (a snapshot, the cache, a wipe), its layout built in place: drops any publish that
    /// was waiting and any build in flight, since `new` replaces the deltas they would have shown.
    private func publishTurnsNow(_ new: [DaemonTurn]) {
        publishTimer?.cancel()
        publishTimer = nil
        publishScheduled = false
        publishAfterBuild = false
        publishGeneration &+= 1
        pendingUpdated = nil
        liveTurns = new
        publish(new, layout: HostedChatLayout(turns: new, host: host, reusing: layout))
    }

    /// The layout first, then the turns: whoever hears `turns` change reads the layout that goes with them.
    private func publish(_ new: [DaemonTurn], layout built: HostedChatLayout) {
        layout = built
        layoutBuildCount += 1
        turnLayoutBuildCount += built.builtTurnCount
        turns = new
    }

    /// The first change after a publish asks for one publish `publishInterval` later; the changes that
    /// follow inside that interval ride along with it.
    private func schedulePublish() {
        guard !publishScheduled else { return }
        publishScheduled = true
        publishTimer = schedule(Self.publishInterval) { [weak self] in self?.publishPending() }
    }

    /// The window closed: build the layout of `liveTurns` as they are now, off the main actor, and publish
    /// it with them when it is back (unless something was published at once meanwhile).
    private func publishPending() {
        publishScheduled = false
        publishTimer = nil
        guard !layoutBuildInFlight else {
            publishAfterBuild = true
            return
        }
        let updated = pendingUpdated
        pendingUpdated = nil
        guard liveTurns != turns else {
            if let updated { lastUpdated = updated }
            return
        }
        let job = HostedChatLayoutJob(turns: liveTurns, host: host, previous: layout)
        let generation = publishGeneration
        layoutBuildInFlight = true
        layoutExecutor.run({ job.build() }) { [weak self] built in
            self?.buildDelivered(built, of: job.turns, generation: generation, updated: updated)
        }
    }

    private func buildDelivered(_ built: HostedChatLayout, of new: [DaemonTurn], generation: Int, updated: Date?) {
        layoutBuildInFlight = false
        // Older than a snapshot, the cache, a retire or a refusal published since: never shown over it.
        if generation == publishGeneration {
            publish(new, layout: built)
            if let updated { lastUpdated = updated }
        }
        if publishAfterBuild {
            publishAfterBuild = false
            publishPending()
        }
    }

    // MARK: - Deltas

    /// As `TranscriptStore.apply` (no optimistic echoes here), bounded: 20 turns, 400 blocks a turn,
    /// oldest dropped. Applied to `liveTurns`; `publishPending` shows the result.
    private func apply(_ delta: DaemonTurnDelta) {
        switch delta {
        case .turnStarted(let turn):
            if !liveTurns.contains(where: { $0.id == turn.id }) {
                liveTurns.append(turn)
                if liveTurns.count > Self.maxTurns { liveTurns.removeFirst(liveTurns.count - Self.maxTurns) }
            }
        case .blockAppended(let turnId, let block):
            append(block, toTurn: turnId)
        case .turnCompleted(let turnId, _), .turnErrored(let turnId, _):
            if let i = liveTurns.firstIndex(where: { $0.id == turnId }) { liveTurns[i] = liveTurns[i].completed() }
        case .note(let turnId, let block):
            if let turnId { append(block, toTurn: turnId) }
        }
    }

    private func append(_ block: DaemonTurnBlock, toTurn turnId: String) {
        guard let i = liveTurns.firstIndex(where: { $0.id == turnId }) else { return }
        var turn = liveTurns[i].appending(block)
        if turn.blocks.count > Self.maxBlocksPerTurn {
            turn = DaemonTurn(id: turn.id, userInput: turn.userInput, timestamp: turn.timestamp,
                              blocks: Array(turn.blocks.suffix(Self.maxBlocksPerTurn)),
                              isComplete: turn.isComplete, origin: turn.origin, userParts: turn.userParts,
                              sentFrom: turn.sentFrom, imageCount: turn.imageCount)
        }
        liveTurns[i] = turn
    }

    // MARK: - Default scheduler

    private static let defaultScheduler: Scheduler = { delay, action in
        let task = Task { @MainActor in
            try? await Task.sleep(nanoseconds: UInt64(delay * 1_000_000_000))
            guard !Task.isCancelled else { return }
            action()
        }
        return AnyCancellable { task.cancel() }
    }
}
#endif
