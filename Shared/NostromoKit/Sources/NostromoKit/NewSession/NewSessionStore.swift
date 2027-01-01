#if !os(tvOS)
// Only an iPhone or iPad starts a session: not the Apple TV (read-only) and not the watch.
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
#if !os(watchOS)
// NostromoKit — NewSessionStore.swift
//
// The New session form of a phone or iPad and where its Create stands (`docs/new-session-from-devices.md`).
//
//   open → pick a Mac → read its choices → Create → Face ID if no Act session is open → sign → send
//        → started | refused | not sent | no answer
//
//   * A started session is opened only once its Mac's focus list has it. The result can overtake that
//     frame, and a chat opened early is refused for good ("This focus stays on <Mac>").
//
//   * One tap signs at most one action. While nothing is known of it, what goes again (a status that says
//     the Mac never got it, a later tap within its minute) is the identical signed envelope. A reconnect
//     only reads where it stands.
//   * A sent Create with no outcome is not forgotten by closing the form or picking another Mac: the
//     form says there was no answer. Only the form that sent it follows its outcome.
//   * A cancelled Face ID sends nothing and keeps the form.
//   * Choices count only for the Mac now picked and the read now waiting.
//
// Nothing here logs: agent, project and label text stay out of logs and diagnostics.

import Foundation
import Combine

@MainActor
public final class NewSessionStore: ObservableObject {

    public enum OptionsPhase: Equatable {
        case idle
        case loading
        case loaded
        case timedOut
        case noConnection
        case refused(String)
    }

    /// The session that was started, and the name to show it by until the focus list has it.
    public struct Started: Equatable {
        public let host: String
        public let tag: String
        public let name: String

        public init(host: String, tag: String, name: String) {
            self.host = host
            self.tag = tag
            self.name = name
        }
    }

    public enum CreatePhase: Equatable {
        case idle
        case authenticating
        case sending
        case notSent
        case noAnswer
        case refused(ActRefusalReason?)
        /// Started, but the Mac's focus list does not have it yet.
        case waitingForFocus(Started)
        /// Started, and the focus list did not get it in time.
        case startedNotListed
        case started(Started)
    }

    /// How long a read of a Mac's choices may go unanswered.
    public static let optionsWindow: Duration = .seconds(20)
    /// How long a sent Create may go unanswered before the form says so.
    public static let answerWindow: Duration = .seconds(30)
    /// When a sent Create with no answer is first asked about.
    public static let statusAfter: Duration = .seconds(8)
    /// How long a started session may take to appear in its Mac's focus list.
    public static let focusWindow: Duration = .seconds(15)
    static let checkInterval: Duration = .seconds(1)
    static let lastHostKey = "newSessionLastHost"

    @Published public private(set) var hosts: [NewSessionHost] = []
    @Published public private(set) var host: String?
    @Published public private(set) var options: OptionsPhase = .idle
    @Published public private(set) var form = NewSessionForm()
    @Published public private(set) var create: CreatePhase = .idle

    /// The signed Create, kept while its outcome is unknown so the same bytes can go again.
    private struct Signed {
        let envelope: ActEnvelope
        let request: NewSessionRequest
        let name: String
        let signedAt: ContinuousClock.Instant
        /// When it last went onto the wire. nil: it never did, or the Mac said it never got it.
        var sentAt: ContinuousClock.Instant?
        /// It went onto the wire more than once: what refuses the later copy says nothing of the first.
        var wasSentAgain = false
        var askedStatus = false
        var resentAsUnknown = false
    }

    private struct PendingRead {
        let requestId: String
        let host: String
        let askedAt: ContinuousClock.Instant
    }

    private var signed: Signed?
    private var waitingSince: ContinuousClock.Instant?
    private var pendingRead: PendingRead?
    /// The action whose outcome this form follows: nil once it was closed or moved to another Mac.
    private var shown: String?
    /// The tap whose Face ID or signature is under way.
    private var tap: UUID?
    private var cards: [String: DeviceSessionsCardWire] = [:]
    private var isOpen = false

    private let transport: any DaemonTransport
    private let actClient: DeviceActClient
    private let actStore: DeviceActStore
    private let session: ActSession
    private let clock: ActClock
    private let defaults: UserDefaults
    private let hostEntries: () -> [HostEntry]
    private let hasFocus: (_ host: String, _ tag: String) -> Bool
    private var cancellables = Set<AnyCancellable>()
    private var checkTask: Task<Void, Never>?

    public init(transport: any DaemonTransport, client: DeviceActClient, store: DeviceActStore,
                session: ActSession, clock: ActClock, defaults: UserDefaults,
                hostEntries: @escaping () -> [HostEntry],
                hasFocus: @escaping (_ host: String, _ tag: String) -> Bool) {
        self.transport = transport
        self.actClient = client
        self.actStore = store
        self.session = session
        self.clock = clock
        self.defaults = defaults
        self.hostEntries = hostEntries
        self.hasFocus = hasFocus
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

    // MARK: - What the views read

    /// Whether this device may start a session at all: it holds Act and the primary serves it.
    public var isAvailable: Bool { actStore.canAct && actClient.primaryServesAct }

    public var isInFlight: Bool { create == .authenticating || create == .sending }

    /// The Mac said it started the session: this form has nothing left to send.
    public var isStarted: Bool {
        switch create {
        case .waitingForFocus, .startedNotListed, .started: return true
        case .idle, .authenticating, .sending, .notSent, .noAnswer, .refused: return false
        }
    }

    public var canCreate: Bool {
        guard isOpen, isAvailable, options == .loaded, form.request != nil, !isInFlight, !isStarted else {
            return false
        }
        return maySend(to: host)
    }

    /// The Mac can be picked, and it still accepts this device.
    private func maySend(to name: String?) -> Bool {
        hosts.contains { $0.name == name && $0.isEligible && actStore.hostsAccepted.contains($0.name) }
    }

    /// The sentence under Create; nil while there is nothing to say.
    public var createMessage: String? {
        switch create {
        case .idle, .authenticating, .sending, .waitingForFocus, .started: return nil
        case .startedNotListed: return ActCopy.newSessionStartedNotListed(host: host ?? "the Mac")
        case .notSent:  return ActCopy.newSessionNotSent
        case .noAnswer: return ActCopy.newSessionNoAnswer
        case .refused(let reason):
            return ActCopy.newSessionRefusal(reason, host: host ?? "the Mac", device: actStore.deviceName)
        }
    }

    public var deviceName: String { actStore.deviceName }

    // MARK: - The form

    public func open() {
        isOpen = true
        refreshHosts()
        if host != nil, options != .loading { requestOptions() }
        if isUnresolved, !isInFlight, shown == nil {
            create = .noAnswer
            askAboutUnanswered()
        }
    }

    /// A Create went out and nothing has said how it ended.
    private var isUnresolved: Bool { signed?.sentAt != nil }

    /// The form was closed. A signed Create whose outcome is unknown is kept for its minute.
    public func close() {
        isOpen = false
        tap = nil
        shown = nil
        pendingRead = nil
        host = nil
        options = .idle
        form = NewSessionForm()
        create = .idle
        waitingSince = nil
    }

    public func selectHost(_ name: String) {
        guard !isInFlight, !isStarted, name != host, hosts.contains(where: { $0.name == name && $0.isEligible }) else { return }
        switchHost(to: name)
    }

    /// Try again, after a read that timed out, was refused or found no connection.
    public func retry() {
        guard host != nil, options != .loading else { return }
        requestOptions()
    }

    public func setLabel(_ text: String) { edit { $0.label = text } }
    public func pickAgent(_ name: String) { edit { $0.pickAgent(name) } }
    public func pickProject(_ name: String?) { edit { $0.pickProject(name) } }
    public func pickModel(_ value: String?) { edit { $0.pickModel(value) } }
    public func pickEffort(_ level: String?) { edit { $0.pickEffort(level) } }

    private func edit(_ change: (inout NewSessionForm) -> Void) {
        guard !isInFlight else { return }
        var next = form
        change(&next)
        if next != form { form = next }
    }

    private func switchHost(to name: String?) {
        host = name
        pendingRead = nil
        shown = nil
        form.clearChoices()
        create = isUnresolved ? .noAnswer : .idle
        options = .idle
        if name != nil { requestOptions() }
    }

    // MARK: - Hosts

    /// The Macs, their cards or who accepted this device changed.
    public func noteHostsChanged() {
        // What `isAvailable` reads may have changed too.
        objectWillChange.send()
        refreshHosts()
    }

    private func refreshHosts() {
        let list = NewSessionHosts.list(hosts: hostEntries(), cards: cards, accepted: actStore.hostsAccepted)
        if list != hosts { hosts = list }
        guard isOpen, host == nil,
              let first = NewSessionHosts.initialHost(list, last: defaults.string(forKey: Self.lastHostKey))
        else { return }
        switchHost(to: first)
    }

    // MARK: - Choices

    private func requestOptions() {
        guard isOpen, let host else { return }
        let requestId = UUID().uuidString.lowercased()
        guard actClient.requestNewSessionOptions(host: host, requestId: requestId) == nil else {
            pendingRead = nil
            options = .noConnection
            return
        }
        pendingRead = PendingRead(requestId: requestId, host: host, askedAt: clock.now())
        options = .loading
        scheduleChecks()
    }

    private func receive(_ offered: NewSessionOptionsWire, from frameHost: String?) {
        guard let read = pendingRead, offered.requestId == read.requestId, read.host == host,
              (offered.host ?? frameHost) == read.host else { return }
        pendingRead = nil
        let device = actStore.deviceName
        switch offered.gate {
        case .open where !offered.agents.isEmpty:
            form.reload(offered)
            options = .loaded
        case .open:
            options = .refused(ActCopy.newSessionNoAgents(host: read.host))
        case .switchedOff:
            options = .refused(ActCopy.newSessionsOff(host: read.host))
        case .notPersonal:
            options = .refused(ActCopy.newSessionNotFromDevices(host: read.host))
        case .notAccepted:
            options = .refused(ActCopy.notAccepted(host: read.host, device: device))
        case .unknown:
            options = .refused(ActCopy.newSessionNoChoices(host: read.host))
        }
    }

    // MARK: - Create

    /// The operator tapped Create.
    public func createTapped() {
        guard canCreate, let host, let request = form.request else { return }
        guard transport.connected else {
            create = .notSent
            return
        }
        let before = create
        let mine = UUID()
        let name = form.displayName
        let tappedAt = clock.now()
        tap = mine
        create = .authenticating
        session.perform(reason: ActCopy.newSessionReason(host: host), { [weak self] signer in
            await self?.send(mine, host: host, request: request, name: name, tappedAt: tappedAt,
                             before: before, signer: signer)
        }, onDrop: { [weak self] in
            self?.putBack(mine, to: before)
        })
    }

    private func putBack(_ mine: UUID, to before: CreatePhase) {
        guard tap == mine, create == .authenticating else { return }
        tap = nil
        create = before
    }

    private func send(_ mine: UUID, host: String, request: NewSessionRequest, name: String,
                      tappedAt: ContinuousClock.Instant, before: CreatePhase, signer: any ActSigner) async {
        // The Face ID sheet leaves the app inactive until it is gone.
        let active = await session.waitUntilActive()
        // Closed, wiped, or the Create sent before was answered while the sheet was up.
        guard tap == mine, create == .authenticating else { return }
        // Act withdrawn, or the Mac gone from what may be sent to, while the sheet was up.
        guard active, session.isUnlocked, isAvailable, maySend(to: host) else { return putBack(mine, to: before) }
        guard clock.isWithinApproveWindow(since: tappedAt) else {
            tap = nil
            create = .refused(.expired)
            return
        }
        guard let envelope = envelope(host: host, request: request, name: name, signer: signer) else {
            return putBack(mine, to: before)
        }
        tap = nil
        shown = envelope.actionId
        let wentBefore = signed?.sentAt != nil
        if actClient.transmit(envelope) == nil {
            signed?.sentAt = clock.now()
            signed?.wasSentAgain = wentBefore
            signed?.askedStatus = false
            signed?.resentAsUnknown = false
            defaults.set(host, forKey: Self.lastHostKey)
            create = .sending
            scheduleChecks()
        } else {
            // A copy sent earlier may still be answered: "not sent" would deny it.
            create = wentBefore ? .noAnswer : .notSent
        }
    }

    /// The kept envelope while it asks for the same thing and its minute lasts; else a newly signed one.
    private func envelope(host: String, request: NewSessionRequest, name: String,
                          signer: any ActSigner) -> ActEnvelope? {
        if let kept = signed, kept.envelope.host == host, kept.request == request,
           clock.isWithinApproveWindow(since: kept.signedAt) {
            return kept.envelope
        }
        guard let envelope = try? actClient.signSessionCreate(host: host, request: request, signer: signer) else {
            return nil
        }
        signed = Signed(envelope: envelope, request: request, name: name, signedAt: clock.now())
        return envelope
    }

    // MARK: - Answers

    func handle(_ frame: HostedServerMsg) {
        switch frame.msg {
        case .deviceSessionsCard(let card):
            guard let name = frame.host ?? card.host else { return }
            cards[name] = card
            refreshHosts()
        case .newSessionOptions(let offered):
            receive(offered, from: frame.host)
        case .hostUnavailable(let name, _):
            guard pendingRead?.host == name else { return }
            pendingRead = nil
            options = .refused(ActCopy.hostUnreachable(name))
        case .deviceActResult(let result):
            clock.sync(serverTimeMs: result.serverTimeMs)
            apply(result)
        default:
            break
        }
    }

    private func apply(_ result: DeviceActResultWire) {
        guard let kept = signed, kept.envelope.actionId == result.actionId else { return }
        let shows = shown == result.actionId
        switch result.state {
        case .sessionStarted:
            signed = nil
            guard shows else { return }
            tap = nil
            if let tag = result.tag, !tag.isEmpty {
                wait(for: Started(host: kept.envelope.host, tag: tag, name: kept.name))
            } else {
                create = .noAnswer
            }
        case .refused:
            // The primary turned a later copy away before it reached the Mac, which may hold the first.
            let aboutTheLaterCopy = kept.wasSentAgain
                && [ActRefusalReason.hostUnreachable, .rateLimited, .expired].contains(result.reason ?? .unknown)
            if !aboutTheLaterCopy { signed = nil }
            guard shows else { return }
            tap = nil
            create = aboutTheLaterCopy || result.reason == .mayHaveReached ? .noAnswer : .refused(result.reason)
            if result.reason == .choicesChanged { requestOptions() }
        case .lost:
            guard shows else { return }
            tap = nil
            create = .noAnswer
        case .neverReceived:
            // Status only: the Mac never got it.
            guard shows, create == .sending else {
                if create != .authenticating { signed?.sentAt = nil }
                return
            }
            if !kept.resentAsUnknown, clock.isWithinApproveWindow(since: kept.signedAt),
               actClient.transmit(kept.envelope) == nil {
                signed?.resentAsUnknown = true
                signed?.wasSentAgain = true
                signed?.sentAt = clock.now()
            } else {
                signed?.sentAt = nil
                create = .notSent
            }
        default:
            break
        }
    }

    // MARK: - The started session

    private func wait(for session: Started) {
        create = .waitingForFocus(session)
        waitingSince = clock.now()
        noteFocusesChanged()
        scheduleChecks()
    }

    /// A Mac's focus list changed.
    public func noteFocusesChanged() {
        guard case .waitingForFocus(let session) = create, hasFocus(session.host, session.tag) else { return }
        waitingSince = nil
        create = .started(session)
    }

    // MARK: - Waiting

    func connectionChanged(_ up: Bool) {
        guard up else { return }
        catchUp()
    }

    /// The app is in the foreground again.
    public func didBecomeActive() {
        checkTimeouts()
        catchUp()
    }

    /// Reads again what a gap may have lost.
    private func catchUp() {
        askAboutUnanswered()
        if isOpen, options == .noConnection { requestOptions() }
    }

    /// Ends the waits that ran out. Runs every second by itself while something waits; public so it can
    /// be driven by hand.
    public func checkTimeouts() {
        if let read = pendingRead, clock.now() - read.askedAt >= Self.optionsWindow {
            pendingRead = nil
            options = .timedOut
        }
        if let since = waitingSince, clock.now() - since >= Self.focusWindow {
            waitingSince = nil
            create = .startedNotListed
        }
        guard create == .sending, let kept = signed, let sentAt = kept.sentAt else { return }
        let waited = clock.now() - sentAt
        if waited >= Self.answerWindow {
            create = .noAnswer
            ask(about: kept)
        } else if waited >= Self.statusAfter, !kept.askedStatus {
            signed?.askedStatus = true
            ask(about: kept)
        }
    }

    /// A read: where a sent Create with no answer stands. It starts nothing.
    private func askAboutUnanswered() {
        guard let kept = signed, kept.sentAt != nil, create == .sending || create == .noAnswer else { return }
        ask(about: kept)
    }

    private func ask(about kept: Signed) {
        actClient.requestStatus(host: kept.envelope.host, actionIds: [kept.envelope.actionId])
    }

    private func scheduleChecks() {
        guard checkTask == nil else { return }
        checkTask = Task { @MainActor [weak self] in
            while let self, self.pendingRead != nil || self.create == .sending || self.waitingSince != nil,
                  !Task.isCancelled {
                try? await Task.sleep(for: Self.checkInterval)
                self.checkTimeouts()
            }
            self?.checkTask = nil
        }
    }

    // MARK: - End

    /// Forgets everything (revoke, un-pair), the last Mac used included.
    public func wipe() {
        close()
        signed = nil
        cards = [:]
        hosts = []
        defaults.removeObject(forKey: Self.lastHostKey)
    }
}
#endif
#endif
