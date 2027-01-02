#if !os(tvOS)
// Not compiled for tvOS: the Apple TV is read-only (no Secure Enclave key, no push, no state-changing sender).
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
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
// It sends only the paired-device push verbs (`push_detail` among them), none of which changes anything on a Mac, and
// answers nothing itself: a tapped decision or approval opens its card, where the answer is made.

import Foundation
import Combine

/// The waiting list as the content cache kept it: what to show before the primary has answered.
public struct SavedWaiting: Equatable, Sendable {
    public let items: [PushWaitingItemWire]
    public let badge: Int

    public init(items: [PushWaitingItemWire], badge: Int) {
        self.items = items
        self.badge = badge
    }

    /// The same badge and the same items, whatever their order.
    func holdsSame(as other: SavedWaiting) -> Bool {
        badge == other.badge && items.sorted(by: { $0.id < $1.id }) == other.items.sorted(by: { $0.id < $1.id })
    }
}

@MainActor
public final class PushModel: ObservableObject {

    // MARK: - State

    @Published public private(set) var prefs = PushPrefsWire.default
    @Published public private(set) var status: PushStatusWire?
    @Published public private(set) var waiting: [PushWaitingItemWire] = []
    @Published public private(set) var badge = 0
    /// True once a `push_waiting` has arrived on the CURRENT link (reset when the link drops): `waiting` is
    /// then the primary's own answer. An item not in a known `waiting` is asked about (`push_detail`), never
    /// assumed stale: the phone's copy of the list is old after a stretch in the background.
    @Published public private(set) var hasWaiting = false
    /// Items that left `push_waiting` in the last 10 minutes, and how they ended when known: the
    /// "Just answered" entries of the Waiting on you list.
    @Published public private(set) var departed: [PushDepartedItem] = []
    /// The item (`item_ref`) a tap on a stale or withdrawn notification asked the list to highlight; it
    /// clears itself after `highlightDuration`, or at the next tap.
    @Published public var highlighted: String?
    /// A decision notification tapped while the decision still waits, until the app has opened its card.
    @Published public var decisionTapped: DecisionTap?
    /// The Waiting on you list asked for (a Summary, or a stale or withdrawn notification), until the app
    /// has shown it.
    @Published public var listRequested = false
    @Published public private(set) var sentLog: [PushSentEntryWire] = []
    /// Set once the first `push_waiting` answer after a (re)connect arrived or the wait gave up.
    @Published public private(set) var reconciled = false
    /// The notification the operator tapped, until the screen for it is dismissed.
    @Published public var tapped: PushPayload?
    /// An Approval notification the operator tapped, until the app has routed it. It never opens the
    /// item sheet (`tapped`): the app asks the primary where it waits and opens that chat.
    @Published public var approvalTapped: PushPayload?
    /// An Approval notification's Deny action was tapped, until the app has presented the Deny-only confirm.
    /// Setting it signs nothing: only the on-screen button and a fresh Face ID do.
    @Published public var denyRequested: PushPayload?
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
        /// The Waiting on you list, with `highlight` (an `item_ref`) marked.
        case list(highlight: String?)
        /// Not known to wait or to be stale: ask the primary (`push_detail`) and route on its answer.
        case ask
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

    /// How long a tap waits for the primary's `push_detail` before it opens the item's own screen.
    public let detailTimeout: TimeInterval

    /// How long a tap's highlight stays on its row.
    public let highlightDuration: TimeInterval

    /// Sends when a live `push_waiting` differs (items, in any order, or badge) from the live one before
    /// it, or for the first from the saved list. Never for saved data.
    public let waitingChanged = PassthroughSubject<Void, Never>()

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
    /// `waiting` is still the saved list: the primary has not answered since this model was made.
    private var showsSaved = false
    /// The last list the primary sent, or the saved one until it has: what the next answer is compared with.
    private var lastKnown: SavedWaiting?
    private var gateArmed = false
    /// Taps the primary has not answered yet, by `item_ref`.
    private var pendingTaps: [String: PendingTap] = [:]
    private var highlightClear: Task<Void, Never>?

    private struct PendingTap {
        let payload: PushPayload
        /// The list is already open (a withdrawn notification); the answer only says how it ended.
        let refineOnly: Bool
        let deadline: Task<Void, Never>
    }

    public init(transport: DaemonTransport, environment: PushEnvironmentWire = .production,
                reconcileTimeout: TimeInterval = 2, detailTimeout: TimeInterval = 4,
                highlightDuration: TimeInterval = 6,
                capabilities: PushCapabilitiesWire = PushCapabilitiesWire(),
                shared: SharedPushState? = nil,
                saved: SavedWaiting? = nil,
                now: @escaping () -> Date = Date.init) {
        self.transport = transport
        self.now = now
        self.environment = environment
        self.reconcileTimeout = reconcileTimeout
        self.detailTimeout = detailTimeout
        self.highlightDuration = highlightDuration
        self.capabilities = capabilities
        self.shared = shared
        self.enrichment = shared?.enrichment ?? EnrichmentPrefs()
        // Before anything subscribes: a subscriber that drops the first value acts only on live answers.
        if let saved {
            waiting = saved.items
            badge = saved.badge
            showsSaved = true
            lastKnown = saved
        }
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

    /// The operator tapped an action button of a notification. `answer` is a tap on a decision; `deny` on an
    /// approval only asks the app to present the Deny-only confirm (`denyRequested`) and signs nothing, so a
    /// tap that came from a paired watch cannot send an answer. Any other action is the default tap.
    public func tap(_ payload: PushPayload, action: NotificationActions.Kind?) {
        if action == .deny, payload.kind == .approval, !payload.resolved {
            clearHighlight()
            cancelPending(payload.item)
            denyRequested = payload
            return
        }
        tap(payload)   // `answer`, a stale Deny and every other response take the same route as a tap
    }

    /// The operator tapped a notification. A decision opens its card, an Approval its session's card, a
    /// Summary or a stale or withdrawn item the Waiting on you list; Mother and review open their screens.
    /// An item the primary has not (yet, on this link) said waits is asked about first (`push_detail`).
    public func tap(_ payload: PushPayload) {
        clearHighlight()
        cancelPending(payload.item)
        switch Self.route(for: payload, waiting: waiting, hasWaiting: hasWaiting) {
        case .decision(let host, let requestId):
            decisionTapped = DecisionTap(host: host, requestId: requestId)
        case .approval:
            approvalTapped = payload
        case .list(let highlight):
            openList(highlighting: highlight)
            // A withdrawn notification for an item the primary no longer lists: also learn how it ended.
            if highlight != nil, !isListed(payload.item) {
                noteEnded(payload: payload, detail: nil)
                if payload.kind != .summary { ask(payload, refineOnly: true) }
            }
        case .itemSheet:
            tapped = payload
        case .ask:
            ask(payload, refineOnly: false)
        }
    }

    /// A stale item the operator tapped is shown under "Just answered" even if this phone never saw it
    /// wait, with `detail.ended` (from `push_detail`) saying how it ended when the primary still knows.
    public func noteEnded(payload: PushPayload, detail: PushDetailWire?) {
        guard !isListed(payload.item),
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
        for tap in pendingTaps.values { transport.send(ClientPushDetail(itemRef: tap.payload.item)) }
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
        // The list in hand is the last link's; it is not the primary's word any more.
        hasWaiting = false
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
            shared?.reviewNotificationsOff = !status.prefs.kinds.review
            acknowledge(status.prefs)
        case .pushWaiting(let items, let badge):
            // The phone did not see a saved row end, so it is not "Just answered".
            noteDeparted(from: showsSaved ? [] : waiting, to: items)
            showsSaved = false
            waiting = items
            hasWaiting = true
            self.badge = badge
            reconcileDeadline?.cancel()
            releaseFirstScreen()
            settlePendingTaps()
            let live = SavedWaiting(items: items, badge: badge)
            let changed = lastKnown.map { !$0.holdsSame(as: live) } ?? true
            lastKnown = live
            if changed { waitingChanged.send() }
        case .pushDetail(let detail):
            answer(detail)
        case .pushSentLog(let entries):
            sentLog = entries
        default:
            break
        }
    }

    // MARK: - Taps the primary has to answer

    /// The primary's current answer lists `item`.
    private func isListed(_ item: String) -> Bool { hasWaiting && waiting.contains { $0.itemRef == item } }

    private func openList(highlighting item: String?) {
        if let item { highlight(item) }
        listRequested = true
    }

    private func highlight(_ item: String) {
        highlighted = item
        highlightClear?.cancel()
        let seconds = highlightDuration
        highlightClear = Task { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(seconds * 1_000_000_000))
            guard !Task.isCancelled else { return }
            self?.highlighted = nil
        }
    }

    private func clearHighlight() {
        highlightClear?.cancel()
        highlighted = nil
    }

    private func cancelPending(_ item: String) {
        pendingTaps.removeValue(forKey: item)?.deadline.cancel()
    }

    /// Hold `payload` until the primary's `push_detail` (or `detailTimeout`) and ask now if the link is up;
    /// if it is down the question goes out on the next connect.
    private func ask(_ payload: PushPayload, refineOnly: Bool) {
        let item = payload.item
        let seconds = detailTimeout
        let deadline = Task { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(seconds * 1_000_000_000))
            guard !Task.isCancelled else { return }
            self?.giveUpWaiting(for: item)
        }
        pendingTaps[item] = PendingTap(payload: payload, refineOnly: refineOnly, deadline: deadline)
        if transport.connected { transport.send(ClientPushDetail(itemRef: item)) }
    }

    /// No answer in time: open the item's own screen (a decision) or its approval route; a withdrawn item's
    /// list is already open.
    private func giveUpWaiting(for item: String) {
        guard let tap = pendingTaps.removeValue(forKey: item) else { return }
        guard !tap.refineOnly else { return }
        if hasWaiting, !isListed(item) {
            // The primary answered `push_waiting` and the item is not in it.
            openList(highlighting: item)
            noteEnded(payload: tap.payload, detail: nil)
        } else if tap.payload.kind == .approval {
            approvalTapped = tap.payload
        } else {
            tapped = tap.payload
        }
    }

    /// A `push_waiting` arrived: a held tap whose item it lists is live.
    private func settlePendingTaps() {
        for (item, tap) in pendingTaps where !tap.refineOnly {
            guard let live = waiting.first(where: { $0.itemRef == item }) else { continue }
            cancelPending(item)
            openLive(tap.payload, host: live.host, requestId: live.requestId)
        }
    }

    /// The primary answered a `push_detail` the phone asked.
    private func answer(_ detail: PushDetailWire) {
        guard let tap = pendingTaps.removeValue(forKey: detail.itemRef) else { return }
        tap.deadline.cancel()
        if detail.waiting && !tap.payload.resolved && !tap.refineOnly {
            openLive(tap.payload, host: detail.host ?? tap.payload.host, requestId: detail.requestId)
        } else {
            if !tap.refineOnly { openList(highlighting: detail.itemRef) }
            noteEnded(payload: tap.payload, detail: detail)
        }
    }

    private func openLive(_ payload: PushPayload, host: String, requestId: String?) {
        switch payload.kind {
        case .approval:
            approvalTapped = payload
        case .decision:
            if let requestId { decisionTapped = DecisionTap(host: host, requestId: requestId) }
            else { openList(highlighting: nil) }
        default:
            tapped = payload
        }
    }

    /// Items in `old` that `new` no longer holds are "Just answered" for 10 minutes. The first frame on a
    /// link has nothing to compare with, so it records nothing.
    private func noteDeparted(from old: [PushWaitingItemWire], to new: [PushWaitingItemWire]) {
        let live = Set(new.map(\.itemRef))
        let at = now()
        for item in old where !live.contains(item.itemRef) && !departed.contains(where: { $0.item.itemRef == item.itemRef }) {
            departed.append(PushDepartedItem(item: item, at: at))
        }
        departed.removeAll { live.contains($0.item.itemRef) }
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

    /// Where a tap goes. A payload is stale when it says it withdraws its item. Otherwise the item is
    /// live only if a `push_waiting` on the current link lists it; for any other Approval or decision the
    /// primary is asked (`.ask`): the phone's old list proves nothing about an item that is new.
    nonisolated public static func route(for payload: PushPayload, waiting: [PushWaitingItemWire],
                                         hasWaiting: Bool) -> TapRoute {
        let item = hasWaiting ? waiting.first { $0.itemRef == payload.item } : nil
        switch payload.kind {
        case .summary:
            return .list(highlight: nil)
        case .mother, .review:
            return .itemSheet
        case .approval, .decision:
            if payload.resolved { return .list(highlight: payload.item) }
            guard let item else { return .ask }
            if payload.kind == .approval { return .approval }
            if let requestId = item.requestId { return .decision(host: item.host, requestId: requestId) }
            return .list(highlight: nil)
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
#endif
