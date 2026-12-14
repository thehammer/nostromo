// NostromoKit — PushModel.swift
//
// The phone's side of push notifications (W13), over the same WebSocket transport as everything else:
//
//   - registers the Apple push token with the primary whenever the link is up (`register_push`);
//   - holds this device's settings, the read-only host classes and work owners, and whether
//     notifications are getting through (`push_status`);
//   - reconciles on every foreground connect: asks what waits (`push_waiting`), so the app can remove
//     delivered notifications whose item is no longer waiting and set the badge (S1: replace in place,
//     and removal when the app runs);
//   - lists the notifications sent to this device (`push_sent_log`);
//   - remembers which notification the operator tapped.
//
// It sends only the four paired-device push verbs, none of which changes anything on a Mac, and
// answers nothing: a tapped decision opens a read-only screen ("Answer it on your Mac").

import Foundation
import Combine

@MainActor
public final class PushModel: ObservableObject {

    // MARK: - State

    @Published public private(set) var prefs = PushPrefsWire.default
    @Published public private(set) var status: PushStatusWire?
    @Published public private(set) var waiting: [PushWaitingItemWire] = []
    @Published public private(set) var badge = 0
    /// True once a `push_waiting` has arrived on this link: `waiting` is then the primary's own answer, and
    /// a notification naming an item not in it is stale.
    @Published public private(set) var hasWaiting = false
    /// Items that left `push_waiting` in the last 10 minutes, and how they ended when known: the
    /// "Just answered" entries of the Waiting on you list.
    @Published public private(set) var departed: [PushDepartedItem] = []
    /// The item a tap on a stale notification asked the list to highlight.
    @Published public var highlighted: String?
    /// A decision notification tapped while the decision still waits, until the app has opened its card.
    @Published public var decisionTapped: DecisionTap?
    /// The Waiting on you list asked for (a Summary, or a stale or withdrawn notification), until the app
    /// has shown it.
    @Published public var listRequested = false
    /// A stale or withdrawn notification tapped, until the app has asked the primary how its item ended.
    @Published public var staleTapped: PushPayload?
    @Published public private(set) var sentLog: [PushSentEntryWire] = []
    /// Set once the first `push_waiting` answer after a (re)connect arrived or the wait gave up.
    @Published public private(set) var reconciled = false
    /// The notification the operator tapped, until the screen for it is dismissed.
    @Published public var tapped: PushPayload?
    /// An Approval notification the operator tapped, until the app has routed it. It never opens the
    /// item sheet (`tapped`): the app asks the primary where it waits and opens that chat.
    @Published public var approvalTapped: PushPayload?
    /// Whether the last settings edit reached the primary. An edit made while the link is down (or
    /// one the primary did not keep) stays on screen as typed, marked `pending` or `failed`, and is
    /// sent again on the next connect; it never silently reverts.
    @Published public private(set) var prefsSave = PrefsSave.saved

    /// Where a decision notification opens: its card.
    public struct DecisionTap: Equatable, Sendable {
        public let host: String
        public let requestId: String
    }

    /// Where a tapped notification goes.
    public enum TapRoute: Equatable, Sendable {
        /// The decision's card.
        case decision(host: String, requestId: String)
        /// The session's approval card, through the app's approval route.
        case approval
        /// The Waiting on you list, with `highlight` (an `item_ref`) marked in "Just answered".
        case list(highlight: String?)
        /// The item's own screen (a Mother job, a review, or any item while the primary is unreachable).
        case itemSheet
    }

    public enum PrefsSave: Equatable, Sendable {
        /// The primary has what the screen shows.
        case saved
        /// Not sent yet (the link is down) or sent and not answered.
        case pending
        /// The primary answered with something else (it refused or has no record of this device).
        case failed
    }

    /// The hex APNs token iOS issued, once it has. Setting it registers it if the link is up.
    public var apnsToken: String? {
        didSet { registerIfPossible() }
    }

    /// `sandbox` in a development build, `production` otherwise.
    public var environment: PushEnvironmentWire

    /// What this build can do, sent with every registration (`nse` once the extension is embedded).
    public var capabilities: PushCapabilitiesWire

    /// The operator's per-host "Show full details" switches (W16); only a host switched off is stored.
    @Published public private(set) var enrichment: EnrichmentPrefs

    /// How long the first screen waits for the reconcile before it accepts input anyway.
    public let reconcileTimeout: TimeInterval

    // MARK: - Wiring

    private let transport: DaemonTransport
    private let now: () -> Date
    /// What the extension reads (W16): the host classes and the switches. Never a token.
    private let shared: SharedPushState?
    private var bag = Set<AnyCancellable>()
    private var reconcileDeadline: Task<Void, Never>?
    /// The settings the primary has not acknowledged yet.
    private var pendingPrefs: PushPrefsWire?
    /// True once a connect has held the first screen and that hold has ended (answered, timed out, or
    /// the link dropped). Later reconnects reconcile again but never hold the screen back.
    private var firstScreenReleased = false
    private var gateArmed = false

    public init(transport: DaemonTransport, environment: PushEnvironmentWire = .production,
                reconcileTimeout: TimeInterval = 2,
                capabilities: PushCapabilitiesWire = PushCapabilitiesWire(),
                shared: SharedPushState? = nil,
                now: @escaping () -> Date = Date.init) {
        self.transport = transport
        self.now = now
        self.environment = environment
        self.reconcileTimeout = reconcileTimeout
        self.capabilities = capabilities
        self.shared = shared
        self.enrichment = shared?.enrichment ?? EnrichmentPrefs()
        transport.framePublisher
            .receive(on: DispatchQueue.main)
            .sink { [weak self] in self?.handle($0) }
            .store(in: &bag)
        transport.connectedPublisher
            .removeDuplicates()
            .receive(on: DispatchQueue.main)
            .sink { [weak self] up in
                if up { self?.connected() } else { self?.disconnected() }
            }
            .store(in: &bag)
    }

    // MARK: - Verbs

    /// Tell the primary about this device's token, if the link is up and iOS issued one.
    public func registerIfPossible() {
        guard transport.connected, let token = apnsToken, !token.isEmpty else { return }
        transport.send(ClientRegisterPush(apnsToken: token, environment: environment, capabilities: capabilities))
    }

    /// Turn "Show full details" on or off for one personal host. Kept on the phone: the extension
    /// enforces it, and the primary never hears of it.
    public func setDetails(_ enabled: Bool, host: String) {
        var next = enrichment
        next.set(host: host, enabled: enabled)
        enrichment = next
        shared?.enrichment = next
    }

    /// The operator tapped a notification. A decision opens its card, an Approval its session's card, a
    /// Summary or a stale or withdrawn item the Waiting on you list; Mother and review open their screens.
    public func tap(_ payload: PushPayload) {
        switch Self.route(for: payload, waiting: waiting, hasWaiting: hasWaiting) {
        case .decision(let host, let requestId):
            decisionTapped = DecisionTap(host: host, requestId: requestId)
        case .approval:
            approvalTapped = payload
        case .list(let highlight):
            if let highlight { noteEnded(payload: payload, detail: nil) ; highlighted = highlight }
            listRequested = true
        case .itemSheet:
            tapped = payload
        }
    }

    /// A stale item the operator tapped is shown under "Just answered" even if this phone never saw it
    /// wait, with `detail.ended` (from `push_detail`) saying how it ended when the primary still knows.
    public func noteEnded(payload: PushPayload, detail: PushDetailWire?) {
        guard !waiting.contains(where: { $0.itemRef == payload.item }),
              let kind = PushKindWire(rawValue: payload.kind.rawValue) else { return }
        let ended = detail?.ended.flatMap { now().timeIntervalSince($0.at) < WaitingList.endedRetention ? $0 : nil }
        let item = PushWaitingItemWire(itemRef: payload.item, kind: kind, host: payload.host, ref: payload.ref,
                                       requestId: detail?.requestId, tag: detail?.tag)
        let kept = departed.first { $0.item.itemRef == payload.item }
        // Keep what the list already knew of it (its text lookups key on `requestId` and `tag`).
        let known = kept?.item ?? item
        departed.removeAll { $0.item.itemRef == payload.item }
        departed.append(PushDepartedItem(item: known, at: kept?.at ?? now(), ended: ended ?? kept?.ended))
        prune()
    }

    /// Ask what waits on the operator now.
    public func requestWaiting() {
        guard transport.connected else { return }
        transport.send(ClientPushWaiting())
    }

    public func requestSentLog() {
        guard transport.connected else { return }
        transport.send(ClientPushSentLog())
    }

    /// Change this device's settings. The screen shows the new value at once and keeps it until the
    /// primary's `push_status` answer says it has the same (`prefsSave`). Offline, the edit waits
    /// and goes out on the next connect.
    public func update(_ change: (inout PushPrefsWire) -> Void) {
        var next = prefs
        change(&next)
        prefs = next
        pendingPrefs = next
        prefsSave = .pending
        sendPendingPrefs()
    }

    private func sendPendingPrefs() {
        guard transport.connected, let pending = pendingPrefs else { return }
        transport.send(ClientSetPushPrefs(prefs: pending))
    }

    // MARK: - Link

    private func connected() {
        registerIfPossible()
        sendPendingPrefs()
        requestWaiting()
        // Only the first screen is held back; a reconnect reconciles in the background.
        guard !firstScreenReleased else { return }
        gateArmed = true
        reconciled = false
        reconcileDeadline?.cancel()
        let timeout = reconcileTimeout
        reconcileDeadline = Task { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(timeout * 1_000_000_000))
            guard !Task.isCancelled else { return }
            self?.releaseFirstScreen()
        }
    }

    private func disconnected() {
        // Nothing to wait for while the primary is out of reach: do not hold the first screen.
        reconcileDeadline?.cancel()
        releaseFirstScreen()
    }

    /// Open the screen. Only a hold that a connect actually started counts as spent: the link's first
    /// report is "down", and that must not use up the hold the first real connect owes.
    private func releaseFirstScreen() {
        if gateArmed { firstScreenReleased = true }
        reconciled = true
    }

    // MARK: - Frames

    private func handle(_ hosted: HostedServerMsg) {
        guard hosted.host == nil else { return }
        switch hosted.msg {
        case .pushStatus(let status):
            self.status = status
            shared?.hostClasses = status.hostClasses
            acknowledge(status.prefs)
        case .pushWaiting(let items, let badge):
            noteDeparted(from: waiting, to: items)
            waiting = items
            hasWaiting = true
            self.badge = badge
            reconcileDeadline?.cancel()
            releaseFirstScreen()
        case .pushSentLog(let entries):
            sentLog = entries
        default:
            break
        }
    }

    /// Items in `old` that `new` no longer holds are "Just answered" for 10 minutes. The first frame on a
    /// link has nothing to compare with, so it records nothing.
    private func noteDeparted(from old: [PushWaitingItemWire], to new: [PushWaitingItemWire]) {
        let live = Set(new.map(\.id))
        let at = now()
        for item in old where !live.contains(item.id) && !departed.contains(where: { $0.item.id == item.id }) {
            departed.append(PushDepartedItem(item: item, at: at))
        }
        departed.removeAll { live.contains($0.item.id) }
        prune()
    }

    private func prune() {
        let cutoff = now()
        departed.removeAll { cutoff.timeIntervalSince($0.ended?.at ?? $0.at) >= WaitingList.endedRetention }
    }

    /// The primary's current settings arrived. They replace the screen's only when nothing of ours is
    /// waiting; an edit the primary did not keep stays as typed and is marked failed.
    private func acknowledge(_ kept: PushPrefsWire) {
        guard let pending = pendingPrefs else {
            prefs = kept
            return
        }
        if kept == pending {
            pendingPrefs = nil
            prefsSave = .saved
            prefs = kept
        } else if transport.connected {
            prefsSave = .failed
        }
    }

    // MARK: - Pure helpers

    /// Where a tap goes. A payload is stale when it says it withdraws its item, or when the primary has
    /// answered `push_waiting` and the item is not in it. Before that answer (the primary is out of reach)
    /// nothing is known to be stale: an approval keeps its own route and the rest open their screens.
    nonisolated public static func route(for payload: PushPayload, waiting: [PushWaitingItemWire],
                                         hasWaiting: Bool) -> TapRoute {
        let item = waiting.first { $0.itemRef == payload.item }
        let stale = payload.resolved || (hasWaiting && item == nil)
        switch payload.kind {
        case .summary:
            return .list(highlight: nil)
        case .mother, .review:
            return .itemSheet
        case .approval:
            return stale && (payload.resolved || hasWaiting) ? .list(highlight: payload.item) : .approval
        case .decision:
            if stale { return .list(highlight: payload.item) }
            if let item, let requestId = item.requestId { return .decision(host: item.host, requestId: requestId) }
            return item == nil ? .itemSheet : .list(highlight: nil)
        }
    }

    /// The delivered notifications to remove: those naming an item that is no longer waiting. A
    /// summary stays (it is not one item). `delivered` is each delivered notification's payload.
    nonisolated public static func staleItems(delivered: [PushPayload], waiting: [PushWaitingItemWire]) -> [String] {
        let live = Set(waiting.map(\.itemRef))
        return delivered
            .filter { $0.kind != .summary && !live.contains($0.item) }
            .map(\.item)
    }

    /// The banner for notifications that are not getting through: shown when the failure is older than
    /// 15 minutes. `Notifications haven't been delivered since 2:14 pm`.
    nonisolated public static func bannerText(failingSince: Date?, now: Date, timeZone: TimeZone = .current) -> String? {
        guard let since = failingSince, now.timeIntervalSince(since) > 15 * 60 else { return nil }
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US_POSIX")
        f.timeZone = timeZone
        f.dateFormat = "h:mm a"
        f.amSymbol = "am"
        f.pmSymbol = "pm"
        return "Notifications haven't been delivered since \(f.string(from: since))"
    }

    /// `Details stay on kobe`: how the settings screen lists a work host (no toggle, operator Q3).
    nonisolated public static func workHosts(in classes: [String: HostClassWire], seen: [String]) -> [String] {
        Set(seen + classes.keys).filter { classes[$0] != .personal }.sorted()
    }
}
