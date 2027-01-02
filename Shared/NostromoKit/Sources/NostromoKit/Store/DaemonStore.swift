#if !os(tvOS)
// Not compiled for tvOS: the Apple TV is read-only (no Secure Enclave key, no push, no state-changing sender).
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
// NostromoKit — DaemonStore.swift
//
// @MainActor ObservableObject that owns a NetworkClient and routes ServerMsg
// into observable state consumed by SwiftUI views.
//
// DaemonStore is the single source of truth for the iOS app:
//   - sessions: [String: SessionInfo]  keyed by tag
//   - connected: Bool                  forwarded from NetworkClient
//
// When a SessionListResp arrives (reply to the implicit session_list request
// sent after subscribe), the sessions dict is fully replaced.
// SessionState messages update individual entries in place.
// SessionDown/SessionExited mark sessions as not-alive.

import Foundation
import Combine
import SwiftUI
import os

private let gapLog = Logger(subsystem: "com.hammer.nostromo.ios", category: "DaemonStore")

@MainActor
public final class DaemonStore: ObservableObject {

    // MARK: - Public state

    /// All known sessions, keyed by tag.  Updated by `session_list_resp` and
    /// `session_state` messages.
    @Published public private(set) var sessions: [String: SessionInfo] = [:]

    /// Sorted session list for list views (stable order by tag).
    public var sessionList: [SessionInfo] {
        sessions.values.sorted { $0.tag < $1.tag }
    }

    /// All known Mother jobs. Updated by `mother_jobs` broadcasts.
    @Published public private(set) var motherJobs: [MotherJob] = []

    /// Live peek snapshots keyed by job id.  Updated by `mother_peek` broadcasts.
    /// An entry is cleared when its todos array arrives empty (terminal transition).
    @Published public private(set) var motherPeeks: [String: MotherPeekSnapshot] = [:]

    /// Perri PR review queue. Updated by `perri_state` broadcasts.
    @Published public private(set) var perriQueue: [PrQueueItem] = []

    /// The rows the primary's queue keeps out of Needs you (`queue_hidden`): each carries its `group`.
    @Published public private(set) var perriQueueHidden: [PrQueueItem] = []

    /// The primary queue's counts, revision, store and mirror. `nil` from an older daemon.
    @Published public private(set) var perriCuration: PerriQueueCuration?

    /// Perri current-PR detail snapshot, per focus (W7/W8). Updated by
    /// `perri_state` broadcasts, keyed by the frame's `tag` — a frame for one
    /// focus never overwrites another's entry. An entry's lifetime matches
    /// its focus's: pruned to the live focus set whenever `focuses` changes
    /// (see `handle(_:)`'s `.focusListResp`/`.focusRegistryUpdated` arm).
    @Published public private(set) var perriCurrentPr: [String: PrSnapshot] = [:]

    /// The PR under review for `tag`, or `nil` when that focus has none.
    public func perriCurrentPr(for tag: String) -> PrSnapshot? {
        perriCurrentPr[tag]
    }

    /// The PR under review for a focus on `host` (`nil`: the paired machine) or `nil` when it has none.
    /// A satellite's tag can equal a primary tag, so the host decides which table is read.
    public func focusPR(host: String?, tag: String) -> PrSnapshot? {
        guard let host else { return perriCurrentPr(for: tag) }
        return hostedPerri[host]?.currents[tag]
    }

    /// Fred mailbox snapshot. Updated by `fred_state` broadcasts; nil until first broadcast.
    @Published public private(set) var fredMailbox: MailboxSnapshot? = nil

    /// Fred calendar snapshot. Updated by `fred_state` broadcasts; nil until first broadcast.
    @Published public private(set) var fredCalendar: CalendarSnapshot? = nil
    /// Fred's Needs you list and per-source states; nil / empty from an older daemon.
    @Published public private(set) var fredNeedsYou: FredNeedsYouSnapshot? = nil
    @Published public private(set) var fredSources: [FredSourceStatus] = []

    /// Latest Teri todos snapshot. Updated by `teri_state` broadcasts.
    @Published public private(set) var teriTodos: TeriTodosSnapshot? = nil
    /// Topics the daemon withheld from this connection (e.g. teri, fred, work).
    @Published public private(set) var withheldTopics: Set<String> = []

    /// Daemon-served focus registry, keyed by tag.
    @Published public private(set) var focuses: [String: FocusMeta] = [:]

    /// Per-focus layout models, keyed by session tag.
    /// Updated by `focus_layout` (structural) and `pane_content` (content-only) broadcasts.
    @Published public private(set) var focusLayouts: [String: FocusLayoutModel] = [:]

    /// Per-focus region UI state (W5 — ios-curated-view-parity, D6): which
    /// pane is frontmost per region path, unread marks, scroll-restore keys.
    /// Updated on `focus_layout` arrival (classified against the previously
    /// stored tree — see `handle(_:)`) and on `pane_content` arrival (a
    /// content-version bump, and a frontmost-pane refresh so a push to the
    /// visible tab is never marked unread).
    @Published public private(set) var focusRegionStates: [String: FocusRegionState] = [:]
    /// Tags whose focus screen holds agent shows (see `setFocusHold`) and tags opened this run
    /// (see `focusScreenOpened`). Not published.
    private var focusHolds: Set<String> = []
    private var focusScreensOpened: Set<String> = []

    /// Per-focus transcript stores, and per-(focus, pane) scroll-restore
    /// keys (W6 — ios-curated-view-parity, D5). Deliberately NOT
    /// `@Published`: neither is a rendering input for this object's own
    /// observers, and both must survive a view-hierarchy rebuild. See
    /// `transcriptStore(for:)` and `setScrollKey(tag:paneId:key:)`.
    private var transcriptStores: [String: TranscriptStore] = [:]
    private var scrollKeys: [String: [String: Int]] = [:]

    /// Focuses grouped + ordered for list rendering. Each row's secondary
    /// line is the focus's PR under review (W8) when it has one — see
    /// `FocusPRLabel`.
    public var focusRows: [FocusRow] {
        buildFocusRows(Array(focuses.values)) { tag in
            let pr = self.perriCurrentPr[tag]
            return (pr?.repo, pr?.prNumber)
        }
    }

    /// Whether the daemon connection is currently alive.
    @Published public private(set) var connected: Bool = false

    // MARK: - Backplane state (W11)

    /// Why the link is up or down. Only `.notPaired` means the pairing is gone (PRD-AC22).
    @Published public private(set) var connectionState: ConnectionState = .connecting

    /// What the screen shows is last-known, not live: it came from the cache or from before a drop.
    @Published public private(set) var isStale: Bool = false

    /// When what the screen shows was last known live: the cache's save time after a relaunch, the
    /// moment of a drop, or earlier when the drop was noticed late. Cleared when a connection is made.
    @Published public private(set) var lastKnownAt: Date? = nil

    /// The latest time the held content is known to have been live; `nil` while it is current. A
    /// connection alone does not clear it (no snapshot has arrived yet): only a cacheable frame does.
    private var contentAsOf: Date? = nil

    /// In the background the app may be suspended at any moment, and a dead link is noticed only on
    /// resume, so the content is dated as of the last thing heard.
    private var isBackgrounded = false

    /// The waiting list as the cache had it at launch, for `PushModel` to start from.
    public private(set) var savedWaiting: SavedWaiting?

    /// The client is remaking a link the app ended on purpose: content stays live-looking (no dimming,
    /// not stale) until that ends without a connection.
    @Published public private(set) var isReconnectingQuietly: Bool = false

    /// Why a topic is withheld, from `Withheld.reason` (`not_shared` in v1: Q2).
    @Published public private(set) var withheldReasons: [String: String] = [:]

    /// Mother jobs of each satellite host, keyed by the host's name. The primary's own jobs stay in
    /// `motherJobs`, so a job is identified by `(host, id)` and two hosts' queues never collide.
    @Published public private(set) var hostedMotherJobs: [String: [MotherJob]] = [:]

    /// Sessions and focuses of each satellite host, keyed by host name (metadata only for a `work` host).
    @Published public private(set) var hostedSessions: [String: [SessionInfo]] = [:]
    @Published public private(set) var hostedFocuses: [String: [FocusMeta]] = [:]

    /// A satellite's Perri queue and PRs under review, and the decisions it holds, by host name.
    /// Display only: the phone answers nothing. The primary's own stay in `perriQueue` and
    /// `pendingDecisions`.
    @Published public private(set) var hostedPerri: [String: HostedPerriState] = [:]
    @Published public private(set) var hostedDecisions: [String: [HostedDecision]] = [:]

    /// Each personal satellite's `perri_device_state` (gate, run, decision cards) by host name, replaced by
    /// each frame. In memory only: like a decision's prompt, Perri's reasoning is not written to disk.
    @Published public private(set) var hostedPerriDevice: [String: PerriDeviceState] = [:]

    /// Each Mac's open PRs (`changes_device_state`), replaced by each frame: `""` is the paired Mac,
    /// else a satellite's name. Held in memory only: titles are never written to disk.
    @Published public private(set) var changesStates: [String: ChangesDeviceState] = [:]
    /// The look the Changes tab last asked for, while it may still be in flight.
    @Published public private(set) var changesLook: ChangesLook?
    /// The satellites connected to the primary, from `Hosts`.
    @Published public private(set) var hostInfos: [HostInfoWire] = []

    /// Every satellite heard of, kept across a disconnect so its last-known rows keep a name, an
    /// egress and a last-seen time.
    @Published public private(set) var hostRoster = HostRoster()

    /// The last approvals gate seen for each focus the phone attached to (`"host|tag"`): whether this
    /// phone may answer its prompts. Kept after leaving the chat, for the Queue's footnote.
    @Published public private(set) var approvalGates: [String: ApprovalsGate] = [:]

    /// Permission requests held per host and focus tag (`""` is the primary), from `approval_pending`.
    @Published public private(set) var approvalCounts: [String: [String: Int]] = [:]

    /// A satellite's approval counts as the saved snapshot held them: last-known only, never live. They
    /// show while the store is stale (offline) and go on the first live connection, because only a live
    /// frame may say a prompt is held (the primary replays each held count to a connecting device).
    @Published private var cachedApprovalCounts: [String: [String: Int]] = [:]

    /// Which Macs' content the Focuses, Perri and queue views show. Persisted (non-sensitive, per
    /// install). Use `effectiveScope(primaryName:)` to read it: it falls back to All when it names a
    /// host that is gone.
    @Published public private(set) var scopeSelection: HostScope = .all

    /// How the hosted chat draws a turn: `.focus` folds the activity away (the Mac's Focus), `.allActivity`
    /// draws every call. One choice per device, kept in `scopeDefaults`, reset on unpair.
    @Published public private(set) var chatViewMode: TranscriptViewMode = .focus

    /// The last session this device sent a message to (reached Queued or Delivered): host and tag only,
    /// never text. Kept in `scopeDefaults`; the screenshot offer preselects it.
    @Published public private(set) var lastSentTarget: SendTarget?

    /// Topics the daemon said (`gap`) may have missed updates for this client, by topic name
    /// (`"mother_jobs"`, `"perri"`, ...). The store refreshes them itself (`MissedUpdatesAutoRefresh`);
    /// `refreshMissedUpdates()` is the pull-to-refresh that clears them.
    @Published public private(set) var missedUpdates: Set<String> = []
    /// The marked topics a list shows `MissedUpdatesNotice.text` for now: those no automatic refresh
    /// is pending or in flight for.
    @Published public private(set) var missedUpdatesNotice: Set<String> = []
    /// Where `missedUpdates` comes from, and when a snapshot clears a topic.
    private var missedMarks = MissedUpdatesMarks()
    private var autoRefresh = MissedUpdatesAutoRefresh()
    private let autoRefreshSchedule: SessionListRefresher.Schedule
    private var cancelAutoRefreshTimer: SessionListRefresher.Cancel?
    /// What the app presents that a reconnect must not disturb (`holdAutoRefresh`).
    private var autoRefreshHolds: Set<String> = []

    /// What each host last reported it may do with content. Kept after the host disconnects, so its
    /// last-known rows keep their shape; a host never heard from is treated as `work`.
    @Published public private(set) var hostEgress: [String: HostEgress] = [:]

    /// The merged list across Macs (Q8): "needs you" first, then recency; each row carries its
    /// Mac's name when the rows come from more than one Mac or the scope is a group of Macs.
    /// `primaryName` names the primary's rows.
    ///
    /// `includeSessions: false` is the Queue tab's: its host badges must depend only on the rows that
    /// tab shows (jobs, approvals, decisions), not on which Macs happen to have sessions.
    public func mergedQueue(primaryName: String, includeSessions: Bool = true) -> [MergedQueueRow] {
        MergedQueue.rows(primaryJobs: motherJobs, primarySessions: sessionList,
                         hostedJobs: hostedMotherJobs, hostedSessions: hostedSessions,
                         egress: hostEgress, primaryName: primaryName,
                         hostedDecisions: hostedDecisions,
                         approvalCounts: shownApprovalCounts,
                         focusLabels: focusLabels(primaryName: primaryName),
                         answerHereFocuses: answerHereFocuses,
                         perriDecisions: perriDecisionItems,
                         scope: displayScope(primaryName: primaryName),
                         hosts: hostEntries(primaryName: primaryName),
                         includeSessions: includeSessions)
    }

    /// The focuses (`"host|tag"`) whose waiting prompt this phone may answer itself: only while it
    /// holds Act, and only where the last gate seen was open.
    private var answerHereFocuses: Set<String> {
        guard deviceActStore.canAct else { return [] }
        return Set(approvalGates.filter { $0.value == .open }.keys)
    }

    /// The live counts, plus the cached satellite counts while the store is stale (last-known view).
    private var shownApprovalCounts: [String: [String: Int]] {
        guard isStale else { return approvalCounts }
        return approvalCounts.merging(cachedApprovalCounts) { live, cached in cached.merging(live) { _, live in live } }
    }

    /// Permission requests a focus holds right now; `host` `nil` or `""` is the primary. The count is
    /// the authority for "Waiting for approval": it goes to 0 when the Mac reports the request resolved.
    public func approvalCount(host: String?, tag: String) -> Int {
        approvalCounts[host ?? ""]?[tag] ?? 0
    }

    /// Host (`""` for the primary) -> tag -> the label the Sessions tab shows, from the same sections.
    private func focusLabels(primaryName: String) -> [String: [String: String]] {
        var result: [String: [String: String]] = [:]
        for section in focusSections(primaryName: primaryName) {
            for case .focus(let meta, let label, _, _) in section.rows {
                result[section.host.isPrimary ? "" : section.host.name, default: [:]][meta.tag] = label
            }
        }
        return result
    }

    // MARK: - Hosts and scope (W11 slice 2)

    /// The Macs the phone can show content for: the primary, then each satellite heard of. A
    /// satellite that is not connected (or any, while the phone's own link is down) is last-known.
    public func hostEntries(primaryName: String) -> [HostEntry] {
        let withContent = Set(hostedMotherJobs.keys).union(hostedSessions.keys).union(hostedFocuses.keys)
            .union(hostedPerri.keys).union(hostedPerriDevice.keys).union(hostedDecisions.keys)
            .union(perriAutoStore.cards.keys.filter { !perriAutoIsPrimary(host: $0) })
            .union(shownApprovalCounts.keys.filter { !$0.isEmpty })
        return hostRoster.entries(primaryName: primaryName, hostsWithContent: withContent,
                                  linkLive: (connected || isReconnectingQuietly) && !isStale)
    }

    /// The selected scope, or All when it names a host that is gone (or a kind no host has).
    public func effectiveScope(primaryName: String) -> HostScope {
        scopeSelection.resolved(against: hostEntries(primaryName: primaryName))
    }

    /// The scope the lists are drawn with. With only one Mac there is nothing to choose between, so no
    /// group scope applies and no Mac name is added to a row (Q8: rows from one Mac carry none).
    public func displayScope(primaryName: String) -> HostScope {
        let hosts = hostEntries(primaryName: primaryName)
        return hosts.count > 1 ? scopeSelection.resolved(against: hosts) : .host(primaryName)
    }

    // MARK: - Screenshot offer (phone-send-screen part 3)

    /// What each host may do with content, the primary included (its own, personal): the table the
    /// screenshot rule reads. A host never heard from is absent, which the rule reads as work.
    public func screenshotHostEgress(primaryName: String) -> [String: HostEgress] {
        hostEgress.merging([primaryName: .personal]) { satellite, _ in satellite }
    }

    /// This device holds Act, the primary serves pictures, and a personal host is known.
    public func screenshotActAvailable(primaryName: String) -> Bool {
        ScreenCaptureEligibility.actAvailable(
            canAct: deviceActStore.canAct, primaryServesImages: deviceActClient.primaryServesImages,
            personalHostKnown: hostEntries(primaryName: primaryName).contains { $0.egress == .personal })
    }

    /// The sessions a screenshot may be sent to (every Mac, whatever the scope on screen), the last one
    /// sent to first.
    public func sendDestinations(primaryName: String) -> [SendDestination] {
        let sections = HostedFocuses.sections(
            primaryFocuses: [], primarySessions: [:], primaryPR: { _ in (nil, nil) },
            hostedFocuses: hostedFocuses, hostedSessions: hostedSessions, hostedPerri: hostedPerri,
            hosts: hostEntries(primaryName: primaryName), scope: .personal)
        return SendDestinations.list(sections: sections, canAct: deviceActStore.canAct,
                                     primaryServesImages: deviceActClient.primaryServesImages,
                                     lastSent: lastSentTarget)
    }

    /// What the chooser shows now: `shown` is the chat that was on screen at the screenshot.
    public func sendChooserState(primaryName: String, shown: SendTarget?, refreshing: Bool) -> SendChooserState {
        let hosts = hostEntries(primaryName: primaryName)
        let listed = sendDestinations(primaryName: primaryName)
        var onScreen: SendDestination?
        if let shown, let open = hostedChat, open.store.host == shown.host, open.store.tag == shown.tag {
            let meta = hostedFocuses[shown.host]?.first { $0.tag == shown.tag }
            onScreen = SendChooser.onScreenChat(
                shown: shown, label: meta?.displayName, isBuiltIn: (meta?.isBuiltIn ?? false)
                    || isBuiltInFocus(tag: shown.tag, agentName: meta?.agentName ?? ""),
                host: hosts.first { $0.name == shown.host },
                canAct: deviceActStore.canAct, primaryServesImages: deviceActClient.primaryServesImages,
                attach: open.actions.attachAvailability)
        }
        return SendChooser.state(
            listed: listed, onScreen: onScreen, lastSent: lastSentTarget, openChat: openChatTarget, refreshing: refreshing,
            settling: SendChooser.isSettling(connection: connectionState, hostListReceived: !hostInfos.isEmpty),
            reason: SendChooser.emptyReason(canAct: deviceActStore.canAct,
                                            primaryServesImages: deviceActClient.primaryServesImages, hosts: hosts))
    }

    /// The chat on screen (or last opened), as a destination target.
    public var openChatTarget: SendTarget? {
        hostedChat.map { SendTarget(host: $0.store.host, tag: $0.store.tag) }
    }

    /// What the scope picker offers right now.
    public func scopeOptions(primaryName: String) -> [HostScope] {
        HostScopeOptions.options(for: hostEntries(primaryName: primaryName))
    }

    /// Choose how the hosted chat draws activity (Focus or All activity) and remember it.
    public func selectChatViewMode(_ mode: TranscriptViewMode) {
        chatViewMode = mode
        scopeDefaults.set(mode.rawValue, forKey: Self.chatViewModeDefaultsKey)
    }

    /// Choose what to show everywhere (Focuses, Perri, queue) and remember it.
    public func selectScope(_ scope: HostScope) {
        scopeSelection = scope
        scopeDefaults.set(scope.storageValue, forKey: Self.scopeDefaultsKey)
    }

    /// The Focuses list's sections under the current scope: the primary's first, then each satellite's,
    /// keyed by (host, tag).
    public func focusSections(primaryName: String, now: Date = Date()) -> [FocusHostSection] {
        HostedFocuses.sections(
            primaryFocuses: Array(focuses.values), primarySessions: sessions,
            primaryPR: { tag in
                let pr = self.perriCurrentPr[tag]
                return (pr?.repo, pr?.prNumber)
            },
            hostedFocuses: hostedFocuses, hostedSessions: hostedSessions, hostedPerri: hostedPerri,
            hosts: hostEntries(primaryName: primaryName), scope: displayScope(primaryName: primaryName),
            now: now)
    }

    /// The satellites' Perri sections under the current scope. The primary's own queue is drawn
    /// separately (and only when `showsPrimary(primaryName:)`).
    public func perriSections(primaryName: String, now: Date = Date()) -> [PerriHostSection] {
        let scope = displayScope(primaryName: primaryName)
        return HostedPerri.sections(hostedPerri: hostedPerri, hosts: hostEntries(primaryName: primaryName),
                                    scope: scope, includePrimary: scope.matches(host: primaryName, egress: .personal)
                                        && !perriPrimaryRows.isEmpty,
                                    now: now)
    }

    /// Whether the primary's own content is in the current scope.
    public func showsPrimary(primaryName: String) -> Bool {
        effectiveScope(primaryName: primaryName).matches(host: primaryName, egress: .personal)
    }

    /// The "needs you" count per host (`""` is the primary), display only. Fed from Kit's
    /// `NeedsYouAggregator` by a Mother producer and an approvals-count producer; the phone shows
    /// the count and never answers, resumes or acknowledges (B10).
    @Published public private(set) var needsYouCount: [String: Int] = [:]

    /// Whether a `mother_jobs` frame has arrived on the live connection (not from the cache): the
    /// pairing success screen waits for it (PRD-AC8).
    @Published public private(set) var motherJobsReceived: Bool = false

    /// Whether this client may answer, resume, cancel or retry anything. False over the backplane
    /// transport: the phone is a read-only window (B10, Q4), and `WebSocketClient` refuses those
    /// verbs besides. True only for the legacy TCP transport.
    public var canMutate: Bool { client.canMutate }

    /// `Welcome.features` entry (`device_read_safe_v1`) of a primary whose reads for a paired device are
    /// redacted and capped (`chat_safe`). Routed (satellite) behaviour must not key on it.
    public static let deviceReadSafeFeature = "device_read_safe_v1"

    /// True when the paired machine's daemon guarantees that every conversation frame it sends this
    /// device for a session it hosts has been redacted and capped. False from an older daemon (or
    /// before the first Welcome, and whenever the phone is not connected to that daemon: the transport keeps
    /// the last Welcome's features after a drop, so the capability follows `connected` (like Send and
    /// Allow do), including through the quiet-reconnect window. Observable: driven by the published
    /// `connected` (the transport sets its features before it reports connected, so every change of
    /// the answer is preceded by a `connected` change). Not used by any screen yet.
    public var pairedMachineReadsAreSafe: Bool {
        connected && client.connected && client.features.contains(Self.deviceReadSafeFeature)
    }

    /// `Welcome.features` entry (`client_diagnostics_v1`) of a primary that accepts `client_diagnostics_report`.
    public static let clientDiagnosticsFeature = "client_diagnostics_v1"

    /// Whether the app may send performance snapshots: connected to a primary that announced the feature.
    /// Follows `connected` like `pairedMachineReadsAreSafe`.
    public var clientDiagnosticsAvailable: Bool {
        connected && client.connected && clientDiagnosticsFeaturePresent
    }

    /// Whether the last Welcome listed `client_diagnostics_v1` (kept by the transport after a drop).
    public var clientDiagnosticsFeaturePresent: Bool {
        client.features.contains(Self.clientDiagnosticsFeature)
    }

    /// Called with the primary's `client_diagnostics_result` (set by the app's diagnostics controller).
    public var onClientDiagnosticsResult: ((UInt32, DiagReportOutcome) -> Void)?

    /// `Welcome.features` entry (`focus_activity_v1`) of a primary that puts the activity counters in
    /// `session_list_resp`.
    public static let focusActivityFeature = "focus_activity_v1"

    /// Whether the Sessions rows may show the new-content marker: the phone is connected to a daemon
    /// that announced the counters. Follows `connected` like `pairedMachineReadsAreSafe`.
    public var sessionMarkersAvailable: Bool {
        connected && client.connected && client.features.contains(Self.focusActivityFeature)
    }

    /// What the phone has not yet seen of each session, per (host, tag). Read state stays on the phone.
    public let sessionActivity: SessionActivityTracker

    /// `sessionActivity.states`, republished so views redraw. Only non-`.none` entries.
    @Published public private(set) var sessionActivityStates: [SessionKey: FocusActivityState] = [:]

    /// `host` is `HostEntry.id` (`""` for the primary).
    public func sessionActivityState(host: String, tag: String) -> FocusActivityState {
        sessionActivityStates[SessionKey(host: host, tag: tag)] ?? .none
    }

    /// The Sessions list came on or off screen. While it is shown (and the app is active) the list is
    /// asked for every 30 s; coming on screen asks now.
    public func sessionListShown(_ shown: Bool) {
        listShown = shown
        updateSessionBackstop()
        if shown { sessionListRefresher.requestNow() }
    }

    /// Whether anything last-known is on screen. While it is, the tabs keep showing it under a banner
    /// instead of replacing it with "Disconnected".
    public var hasLastKnownContent: Bool {
        !motherJobs.isEmpty || !sessions.isEmpty || !focuses.isEmpty || !perriPrimaryRows.isEmpty
            || !hostedMotherJobs.isEmpty || !hostedSessions.isEmpty || !hostedFocuses.isEmpty
            || hostedPerri.values.contains { !$0.allRows.isEmpty } || !hostedPerriDevice.isEmpty
            || !hostedDecisions.isEmpty
            || approvalCounts.contains { !$0.key.isEmpty && $0.value.values.contains { $0 > 0 } }
            || cachedApprovalCounts.contains { $0.value.values.contains { $0 > 0 } }
    }

    /// Whether the Fred and Teri tabs should say "Mail, calendar and todos stay on your Mac in this
    /// version." (`Withheld { reason: "not_shared" }`).
    public func isNotShared(_ topic: String) -> Bool {
        withheldTopics.contains(topic) && withheldReasons[topic] == "not_shared"
    }

    // MARK: - Ambient activity (ios-curated-view-parity W4)

    /// One assembled `ActivityStreamModel` per focus tag, keyed by
    /// `ActivityEvent.focusTag` (or `unattributedActivityKey` for events the
    /// daemon couldn't resolve to a known focus — never dropped, never
    /// guessed onto an arbitrary tab).
    @Published public private(set) var activityModels: [String: ActivityStreamModel] = [:]

    /// Daemon-wide ambient-activity ingestion health (not per-focus — the
    /// daemon's `ActivityHealth` broadcast describes its own ingest, not one
    /// focus's). Defaults optimistic until the first real frame arrives.
    @Published public private(set) var activityHealth = ActivityHealthState(
        ingesting: true, reason: nil, lastEventAt: nil, hookInstalled: true)

    /// Key `activityModels` is stored under for an event the daemon could
    /// not attribute to a known focus.
    public static let unattributedActivityKey = "__unattributed__"

    /// Tags with an outstanding `ClientActivitySnapshotRequest` — set on a
    /// detected gap, cleared once that tag's `activitySnapshot` arrives.
    /// Exposed so the one-outstanding-request-per-tag rate limit (D8) is
    /// directly testable without inspecting the socket (`NetworkClient.send`
    /// no-ops silently with no live connection in tests).
    @Published public private(set) var pendingActivitySnapshotRequests: Set<String> = []

    /// Count of `ClientActivitySnapshotRequest` frames actually sent, per
    /// tag — the test-observable stand-in for "was the wire message sent."
    @Published public private(set) var activitySnapshotRequestCount: [String: Int] = [:]

    // MARK: - Decisions (ios-curated-view-parity W3)

    /// The atomic answer-once gate for decision requests. `public` so the
    /// one presentation site (`NostromoApp.swift`) can claim an answer
    /// before sending it — see `answerDecision(requestId:choiceId:)`'s doc
    /// comment for the full claim-then-send contract.
    public let decisionStore = DecisionStore()

    /// Outstanding decision requests, oldest first. A queue, not a slot: the
    /// daemon allows one active request per FOCUS TAG, so two different
    /// focuses can each have a decision outstanding at once, and both must
    /// eventually be presented. The view presents `pendingDecisions.first`
    /// and the next entry becomes current once the head is answered,
    /// dismissed, or resolved elsewhere.
    @Published public private(set) var pendingDecisions: [PendingDecision] = []

    /// How each decision ended as the host said it (`decision_resolved`), by request id, newest kept.
    /// The card reads its resolved line from here; nothing in it holds prompt text.
    @Published public private(set) var decisionEndings: [String: DecisionEndingRecord] = [:]
    /// The decisions that ended while this phone knew them, so a card on screen stays on screen with
    /// its resolved line after the request leaves the queue. Bounded (`maxEndedDecisionCards`).
    private var endedDecisionCards: [String: DecisionCard] = [:]
    private var endedDecisionOrder: [String] = []
    static let maxEndedDecisionCards = 32

    // MARK: - Dependencies

    public let client: any DaemonTransport

    // MARK: - Act (phase 2)

    /// The Act session: "Sending unlocked" while `isUnlocked`. Memory only.
    public let actSession: ActSession
    /// Where this device's Act grant stands, and the grant's confirmation.
    public let deviceActStore: DeviceActStore
    /// What this device answers a decision with, and where each answer stands.
    public let decisionActions: DecisionActions
    /// Signs and sends a change to the primary's Perri queue (one Face ID per action).
    public let perriQueueActions: PerriQueueActions
    /// Signs and sends Start review, and says where this phone's last tap on it stands per Mac. A view that
    /// draws a review card observes it: the card reads it, and this store does not republish it.
    public let perriStartStore: PerriStartStore
    /// This phone's answers to Perri's decisions, and the drafted review being read (in memory only).
    public let perriAnswerStore: PerriAnswerStore
    /// Perri's auto mode on every Mac, and this phone's taps on it (in memory only).
    public let perriAutoStore: PerriAutoStore
    #if !os(watchOS)
    /// The New session form of a phone or iPad. A view that draws it observes it: this store does not
    /// republish it.
    public private(set) lazy var newSessionStore: NewSessionStore = NewSessionStore(
        transport: client, client: deviceActClient, store: deviceActStore, session: actSession, clock: actClock,
        defaults: scopeDefaults,
        hostEntries: { [weak self] in
            guard let self else { return [] }
            return self.hostEntries(primaryName: self.deviceActClient.primaryHostName ?? "")
        },
        hasFocus: { [weak self] host, tag in
            self?.hostedFocuses[host]?.contains { $0.tag == tag } ?? false
        })
    #endif

    #if !os(watchOS)
    /// When this phone says it is looking at Changes.
    private lazy var changesDemand = ChangesDemand(
        schedule: changesSchedule,
        send: { [weak self] visible, refresh in
            self?.client.send(ClientChangesWatch(visible: visible, refresh: refresh))
        },
        onLook: { [weak self] in self?.noteChangesLook() })
    #endif
    private let changesSchedule: SessionListRefresher.Schedule

    /// The legacy TCP client, when that is the transport (Settings → Advanced → Local network).
    public var legacyClient: NetworkClient? { client as? NetworkClient }

    // MARK: - Private

    private var cancellables = Set<AnyCancellable>()
    private let now: () -> Date
    /// When to ask for the session lists again (the daemon sends the counters only in reply).
    private var sessionListRefresher: SessionListRefresher!
    /// Held strongly: the refresher keeps its requester weakly.
    private var sessionListRequester: SessionListRequester!
    private var listShown = false
    /// Hosts (`""` for the primary) with a `session_list` request outstanding, and when it was sent.
    private var listInFlight: [String: Date] = [:]
    private var sceneActive = false
    /// The on-disk last-known content, or `nil` for the legacy transport (which keeps no content
    /// across a drop and clears the screen on disconnect, as it always has).
    private let cache: ContentCache?
    /// The on-disk copy of the last few hosted conversations opened (read-only chat), or `nil`.
    private let chatCache: HostedChatCache?
    /// The one hosted chat that may be attached at a time, with its link/roster subscription.
    private var hostedChat: (store: HostedChatStore, actions: HostedChatActions, links: [AnyCancellable])?
    /// The outgoing state of chats the operator has moved away from, oldest first, so a message still
    /// in flight gets its final state (a late refusal returns the text to that chat's draft, a late
    /// delivery shows when the operator comes back). Only chats that hold something are kept, and at
    /// most `maxRetainedChats` of them (each holds at most `HostedChatActions.maxMessages` messages):
    /// past that the oldest chat with nothing in flight is let go, the oldest of all only when every
    /// one has something in flight.
    private var retainedActions: [HostedChatActions] = []
    public static let maxRetainedChats = 4
    /// How many left-behind chats are kept now.
    var retainedChatCount: Int { retainedActions.count }
    /// The on-disk unsent drafts of the Act tier, or `nil`.
    private let actDrafts: ActDraftStore?
    private let deviceActClient: DeviceActClient
    private let actClock: ActClock
    /// Where the scope selection is kept: `UserDefaults.standard` in the app, a throwaway suite in tests.
    private let scopeDefaults: UserDefaults
    static let scopeDefaultsKey = "nostromo.hostScope"
    static let chatViewModeDefaultsKey = "nostromo.chatViewMode"
    /// Satellite decisions already resolved, so a late `decision_request` cannot bring one back.
    private var resolvedHostedDecisions: Set<String> = []
    private var needsYou: [String: NeedsYouAggregator] = [:]
    /// Set by `wipeAll()`: a frame already in flight must not refill the store or the cache after a
    /// wipe. Cleared by the next live connection.
    private var isWiped = false
    private struct DrawnKey: Hashable { let tag: String; let paneId: String }
    /// The latest drawn report per pane, sent again whenever the connection comes back.
    private var drawnReports: [DrawnKey: ClientDescribedInterfaceDrawn] = [:]

    // MARK: - Init

    /// `cache` non-nil is the backplane mode: the cached collections survive a drop (marked
    /// `isStale`), and a relaunch starts from the saved snapshot.
    /// The Act arguments default to the real thing with no credential (so no Act): the iOS app passes
    /// its credential and the drafts file; tests pass a software key store and a fake authenticator.
    public init(client: any DaemonTransport, cache: ContentCache? = nil,
                chatCache: HostedChatCache? = nil, scopeDefaults: UserDefaults = .standard,
                actKeyStore: any ActKeyStore = SecureEnclaveActKeyStore(),
                actAuthenticator: any ActAuthenticator = LocalAuthenticationAuthenticator(),
                actCredential: @escaping () -> DeviceCredential? = { nil },
                actDrafts: ActDraftStore? = nil,
                now: @escaping () -> Date = Date.init,
                refreshSchedule: @escaping SessionListRefresher.Schedule = DaemonStore.timerSchedule,
                autoRefreshSchedule: @escaping SessionListRefresher.Schedule = DaemonStore.timerSchedule) {
        self.now = now
        self.autoRefreshSchedule = autoRefreshSchedule
        self.changesSchedule = refreshSchedule
        self.client = client
        self.cache = cache
        self.chatCache = chatCache
        self.actDrafts = actDrafts
        let clock = ActClock()
        let session = ActSession(authenticator: actAuthenticator, keyStore: actKeyStore)
        let actClient = DeviceActClient(transport: client, session: session, clock: clock,
                                        deviceId: { actCredential()?.deviceId })
        self.actSession = session
        self.deviceActClient = actClient
        self.actClock = clock
        let actStore = DeviceActStore(transport: client, client: actClient, session: session,
                                      keyStore: actKeyStore, authenticator: actAuthenticator,
                                      clock: clock, credential: actCredential)
        self.deviceActStore = actStore
        self.decisionActions = DecisionActions(transport: client, client: actClient, store: actStore,
                                               session: session, clock: clock)
        self.perriQueueActions = PerriQueueActions(transport: client, client: actClient, store: actStore,
                                                   session: session, clock: clock)
        self.perriStartStore = PerriStartStore(transport: client, client: actClient, store: actStore,
                                               session: session, clock: clock)
        self.perriAnswerStore = PerriAnswerStore(transport: client, client: actClient, store: actStore,
                                                 session: session, clock: clock)
        self.perriAutoStore = PerriAutoStore(transport: client, client: actClient, store: actStore,
                                             session: session, clock: clock)
        self.scopeDefaults = scopeDefaults
        self.sessionActivity = SessionActivityTracker(store: SessionSeenStore(defaults: scopeDefaults))
        self.scopeSelection = HostScope(storageValue: scopeDefaults.string(forKey: Self.scopeDefaultsKey))
        self.chatViewMode = TranscriptViewMode(rawValue: scopeDefaults.string(forKey: Self.chatViewModeDefaultsKey) ?? "") ?? .focus
        self.lastSentTarget = LastSendStore.load(from: scopeDefaults)
        let requester = SessionListRequester()
        self.sessionListRequester = requester
        self.sessionListRefresher = SessionListRefresher(requester: requester, schedule: refreshSchedule)
        requester.owner = self
        decisionActions.cardSource = { [weak self] host, requestId in self?.decisionCard(host: host, requestId: requestId) }
        decisionActions.endingSource = { [weak self] _, requestId in self?.decisionEndings[requestId] }
        perriAnswerStore.inputsSource = { [weak self] host in self?.perriDecisionInputs(host: host) ?? [] }
        bind()
        #if !os(watchOS)
        // Built now, not at first use: it keeps each Mac's card as it arrives.
        _ = newSessionStore
        #endif
        hydrateFromCache()
    }

    // MARK: - Lifecycle

    public func start() {
        client.start()
    }

    public func stop() {
        client.stop()
    }

    /// Try now: connect at once instead of waiting out the backoff.
    public func retryConnectionNow() {
        client.retryNow()
    }

    /// Request a fresh `SessionListResp` from the daemon.  Views can call this
    /// on pull-to-refresh; the response arrives via the normal message stream.
    public func refreshSessions() {
        client.send(ClientSessionList())
    }

    /// Request a fresh `FocusListResp` from the daemon.
    public func refreshFocuses() {
        client.send(ClientFocusList())
    }

    /// The operator tapping a tab in `TabStripView` (W5 — ios-curated-view-
    /// parity, D1/D6). Local client state only — no daemon round trip: a tab
    /// switch is operator input, not something the daemon needs to know
    /// about. Makes `paneId` frontmost for `regionPath` within `tag`'s focus
    /// and clears its unread mark.
    public func selectPane(tag: String, regionPath: String, paneId: String) {
        var region = focusRegionStates[tag] ?? FocusRegionState()
        let version = focusLayouts[tag]?.paneContentVersion[paneId] ?? 0
        region.select(paneId: paneId, regionPath: regionPath, contentVersion: version)
        // W6 (D5): the selection is ALSO recorded under the compact strip's
        // region, so that rotating an iPad from a regular-width region into
        // the single-strip presentation shows the surface the operator was
        // actually reading rather than whatever the strip last held. At
        // regular width `RegionPath.root` is never itself a visible region
        // unless the tree's root IS the tabs node being selected in (in
        // which case this is the same write), so this can't disturb a
        // sibling region's own frontmost tab.
        if regionPath != FocusRegionState.compactRegion {
            region.select(paneId: paneId, regionPath: FocusRegionState.compactRegion, contentVersion: version)
        }
        focusRegionStates[tag] = region
    }

    /// While he types in a focus's box or a card is current, an agent's show must not move that
    /// focus's frontmost tab (one focus screen, decision 16). Not published: nothing draws from it.
    public func setFocusHold(tag: String, holding: Bool) {
        if holding { focusHolds.insert(tag) } else { focusHolds.remove(tag) }
    }

    /// Whether `tag`'s focus screen had been opened before this run (then records that it is now).
    public func focusScreenOpened(tag: String) -> Bool {
        !focusScreensOpened.insert(tag).inserted
    }

    /// Request a full ambient-activity snapshot for `tag` (D8). Rate-limited
    /// to one outstanding request per tag so a burst of gaps on a cellular
    /// link cannot produce a request storm — a constraint macOS's `AppStore`
    /// doesn't need because a Mac's link isn't the bottleneck. The pending
    /// marker is cleared when that tag's `activitySnapshot` arrives
    /// (`handle(_:)`), so a later gap can request again.
    public func requestActivitySnapshot(tag: String) {
        guard !pendingActivitySnapshotRequests.contains(tag) else { return }
        pendingActivitySnapshotRequests.insert(tag)
        activitySnapshotRequestCount[tag, default: 0] += 1
        client.send(ClientActivitySnapshotRequest(tag: tag))
    }

    /// Send a Mother job action to the daemon.
    ///
    /// The daemon shells out to `mother <action> <job_id>` and re-broadcasts
    /// a fresh `mother_jobs` snapshot.  Valid action strings: `"cancel"`,
    /// `"retry"`, `"force_start"`.
    public func motherAction(jobId: String, action: String) {
        client.send(ClientMotherAction(jobId: jobId, action: action))
    }

    /// Resume an awaiting Mother job by supplying the operator's answer.
    ///
    /// The daemon shells out to `mother resume <job_id> <answer>` and
    /// re-broadcasts a fresh `mother_jobs` snapshot.
    public func motherResume(jobId: String, answer: String) {
        client.send(ClientMotherResume(jobId: jobId, answer: answer))
    }

    // MARK: - Bindings

    private func bind() {
        sessionActivity.changes
            .sink { [weak self] in
                guard let self else { return }
                self.sessionActivityStates = self.sessionActivity.states
            }
            .store(in: &cancellables)
        // Debounced: a chat's place flips between at-end and above while a reply streams, and one
        // reply must not cause a round per flip.
        sessionActivity.onBecameSeen = { [weak self] _ in self?.sessionListRefresher.requestSoon() }
        sessionActivity.onStoppedBeingSeen = { [weak self] _ in self?.sessionListRefresher.requestSoon() }

        // What this phone may answer changed: Perri's decisions, and the badge that counts them, follow.
        Publishers.CombineLatest(deviceActStore.$tier, deviceActStore.$hostsAccepted)
            .removeDuplicates { $0 == $1 }
            .dropFirst()
            .receive(on: RunLoop.main)
            .sink { [weak self] _ in
                guard let self else { return }
                self.objectWillChange.send()
                for host in self.hostedPerriDevice.keys { self.perriAnswerStore.noteProjection(host: host) }
                self.noteNewSessionHosts()
            }
            .store(in: &cancellables)

        // A Mac's auto card can be all that is known of it, so the list of Macs follows the cards.
        perriAutoStore.$cards
            .removeDuplicates()
            .dropFirst()
            .receive(on: RunLoop.main)
            .sink { [weak self] _ in self?.objectWillChange.send() }
            .store(in: &cancellables)

        // Forward connection state.
        client.connectionStatePublisher
            .receive(on: RunLoop.main)
            .sink { [weak self] in self?.connectionState = $0 }
            .store(in: &cancellables)

        client.quietReconnectPublisher
            .removeDuplicates()
            .receive(on: RunLoop.main)
            .sink { [weak self] quiet in
                guard let self else { return }
                self.isReconnectingQuietly = quiet
                if !quiet, !self.connected, self.cache != nil {
                    self.isStale = self.hasLastKnownContent
                }
            }
            .store(in: &cancellables)

        client.connectedPublisher
            .receive(on: RunLoop.main)
            .sink { [weak self] isConnected in
                let wasConnected = self?.connected ?? false
                self?.connected = isConnected
                if isConnected {
                    self?.isWiped = false
                    self?.isStale = false
                    self?.lastKnownAt = nil
                    // A cached approval count is never live: from here only live frames build it.
                    self?.cachedApprovalCounts = [:]
                    // The primary does not retain a satellite's decision requests, so one held
                    // from before this connection cannot be vouched for: it goes until a live
                    // frame says it is (still) there.
                    self?.hostedDecisions = [:]
                    self?.resolvedHostedDecisions = []
                    // Request the current session lists (the primary's, and each connected personal satellite's).
                    self?.listInFlight.removeAll()
                    self?.sessionListRefresher.connectionChanged(true)
                    // Request the focus registry immediately after connecting.
                    self?.client.send(ClientFocusList())
                    // The daemon dropped this device's reports with the old connection.
                    if let self { for report in self.drawnReports.values { self.client.send(report) } }
                } else {
                    if wasConnected, let self, self.contentAsOf == nil { self.holdContent(asOf: self.now()) }
                    self?.listInFlight.removeAll()
                    self?.sessionListRefresher.connectionChanged(false)
                    // With a cache, the cached collections are last-known content: keep them on
                    // screen, marked stale, until the next connection replaces them (PRD-AC22).
                    // Without one (legacy transport) clear them so the list doesn't show ghost
                    // entries if the daemon is restarted.
                    if self?.cache != nil {
                        if wasConnected, self?.lastKnownAt == nil, self?.hasLastKnownContent == true {
                            self?.lastKnownAt = self?.contentAsOf
                        }
                        // While the app remakes the link quietly the content still looks live;
                        // the quiet sink below applies this when the quiet ends unconnected.
                        if self?.isReconnectingQuietly != true {
                            self?.isStale = self?.hasLastKnownContent ?? false
                        }
                    } else {
                        self?.clearLastKnownContent()
                    }
                    self?.focusLayouts   = [:]
                    self?.focusRegionStates = [:]
                    self?.motherPeeks    = [:]
                    self?.fredMailbox    = nil
                    self?.fredCalendar   = nil
                    self?.fredNeedsYou   = nil
                    self?.fredSources    = []
                    self?.teriTodos      = nil
                    self?.withheldTopics = []
                    self?.withheldReasons = [:]
                    // A reconnect starts fresh and says so — never
                    // resurrects pre-drop events (D8's client half of the
                    // PRD's "no persistence across a drop" requirement).
                    self?.activityModels = [:]
                    self?.activityHealth = ActivityHealthState(
                        ingesting: false, reason: "disconnected", lastEventAt: nil,
                        hookInstalled: self?.activityHealth.hookInstalled ?? true)
                    self?.pendingActivitySnapshotRequests = []
                    // A request whose daemon connection is gone cannot be
                    // answered — leaving an armed sheet up after a reconnect
                    // would answer a request the daemon has already
                    // cancelled. `decisionStore`'s claimed resolutions are
                    // NOT cleared here; they're a record of what's already
                    // answered, not a liveness signal.
                    self?.pendingDecisions = []
                }
            }
            .store(in: &cancellables)

        // Whether each Mac is away follows the link.
        client.connectedPublisher
            .receive(on: RunLoop.main)
            .sink { [weak self] _ in self?.noteNewSessionHosts() }
            .store(in: &cancellables)

        // A reconnect says "looking" again: the lease went with the old connection.
        client.connectedPublisher
            .receive(on: RunLoop.main)
            .sink { [weak self] isConnected in self?.noteChangesLink(connected: isConnected) }
            .store(in: &cancellables)

        // Route incoming server messages.
        client.framePublisher
            .receive(on: RunLoop.main)
            .sink { [weak self] frame in
                guard self?.isWiped == false else { return }
                // A name the primary could not have admitted is no satellite's (see `HostName`).
                if let host = frame.host, !HostName.isValid(host) { return }
                if let raw = frame.raw, self?.cache?.record(host: frame.host, raw: raw) == true {
                    self?.noteLiveContent()
                }
                self?.noteRefusal(frame)
                self?.handle(frame.msg, host: frame.host)
                self?.noteSnapshot(frame)
            }
            .store(in: &cancellables)
    }

    // MARK: - Needs you (display only)

    private func refreshNeedsYouMother(host: String, jobs: [MotherJob]) {
        var aggregator = needsYou[host] ?? NeedsYouAggregator()
        aggregator.set(producer: MotherNeedsYouProducer.name, items: MotherNeedsYouProducer.items(from: jobs))
        needsYou[host] = aggregator
        needsYouCount[host] = aggregator.snapshot.total
    }

    private func refreshNeedsYouApprovals(host: String, tag: String, count: Int) {
        approvalCounts[host, default: [:]][tag] = count
        let items = approvalCounts[host, default: [:]].sorted { $0.key < $1.key }.flatMap { tag, count in
            (0..<max(count, 0)).map {
                NeedsYouItem(id: "approvals:\(tag):\($0)", source: .focus(tag), reason: .approvalPending(1))
            }
        }
        var aggregator = needsYou[host] ?? NeedsYouAggregator()
        aggregator.set(producer: ApprovalsNeedsYouProducer.name, items: items)
        needsYou[host] = aggregator
        needsYouCount[host] = aggregator.snapshot.total
    }

    // MARK: - Changes

    /// The paired Mac lists its open PRs to this device.
    var changesSupported: Bool { client.features.contains("changes_device_v1") }

    /// The Changes tab came on screen, or left it.
    public func changesTabShown(_ shown: Bool) {
        #if !os(watchOS)
        changesDemand.setTabShown(shown)
        #endif
    }

    /// Pull to refresh on the Changes tab: the Macs' own refresh.
    public func refreshChanges() {
        #if !os(watchOS)
        changesDemand.refresh()
        #endif
    }

    private func noteChangesLink(connected: Bool) {
        #if !os(watchOS)
        changesDemand.setLink(connected: connected, supported: changesSupported)
        #endif
    }

    private func noteChangesLook() {
        var baseline: [String: Date] = [:]
        for (key, state) in changesStates {
            baseline[key.isEmpty ? ChangesSource.pairedName : key] = state.checkedAt
        }
        changesLook = ChangesLook(startedAt: now(), baseline: baseline)
    }

    private func noteChanges(_ state: ChangesDeviceState, host: String?) {
        // The paired Mac stamps its own name on its frame.
        let isPaired = host == nil || host == client.primaryHostName
        changesStates[isPaired ? "" : host ?? ""] = state
    }

    // MARK: - Last-known content

    /// The collections the cache holds and the stale view shows.
    private func clearLastKnownContent() {
        sessions       = [:]
        focuses        = [:]
        motherJobs     = []
        perriQueue     = []
        perriQueueHidden = []
        perriCuration  = nil
        perriCurrentPr = [:]
        hostedMotherJobs = [:]
        hostedSessions = [:]
        hostedFocuses  = [:]
        hostedPerri    = [:]
        hostedPerriDevice = [:]
        hostedDecisions = [:]
        resolvedHostedDecisions = []
        changesStates  = [:]
        changesLook    = nil
        hostRoster     = HostRoster()
        hostInfos      = []
        hostEgress     = [:]
        needsYou       = [:]
        approvalCounts = [:]
        cachedApprovalCounts = [:]
        needsYouCount  = [:]
    }

    /// Loads the saved snapshot through the same `handle` the live frames use, then marks the
    /// content stale: it stays so until the first live connection.
    private func hydrateFromCache() {
        guard let snapshot = cache?.load() else { return }
        for frame in snapshot.frames {
            let hosted = ServerMsg.decodeHosted(from: Data(frame.json.utf8))
            if case .approvalPending(let tag, let count) = hosted.msg,
               let host = hosted.host, HostName.isValid(host) {
                cachedApprovalCounts[host, default: [:]][tag] = count
                continue
            }
            if case .pushWaiting(let items, let badge) = hosted.msg, hosted.host == nil {
                savedWaiting = SavedWaiting(items: items, badge: badge)
                continue
            }
            handle(hosted.msg, host: hosted.host)
        }
        motherJobsReceived = false   // cached, not live
        isStale = true
        lastKnownAt = snapshot.savedAt
        contentAsOf = snapshot.savedAt
    }

    private func holdContent(asOf date: Date) {
        contentAsOf = date
        cache?.linkDropped(at: date)
    }

    private func noteLiveContent() {
        guard connected else { return }
        if isBackgrounded {
            holdContent(asOf: now())
        } else {
            contentAsOf = nil
            cache?.linkRestored()
        }
    }

    /// The primary's own full-replacement frames (`mother_jobs`, `perri_state`) clear a gap's mark once
    /// applied, and a `welcome` starts a new connection (`MissedUpdatesMarks`). Run after `handle` has
    /// applied the frame.
    private func noteSnapshot(_ frame: HostedServerMsg) {
        let topic: String
        switch frame.msg {
        case .welcome:
            // Before the host check: the primary names itself in the `welcome` it sends a phone.
            missedMarks.noteConnection()
            // A list is cleared by its snapshot; the rest by being subscribed again.
            if autoRefresh.phase == .inFlight {
                missedMarks.clear(autoRefresh.covered.subtracting(MissedUpdatesNotice.listTopics))
                publishMissedUpdates()
            }
            return
        case .motherJobs where frame.host == nil: topic = "mother_jobs"
        case .perriState where frame.host == nil: topic = "perri"
        default: return
        }
        // The number only matters to a marked topic, and reading it parses the frame again.
        let seq = missedMarks.topics.contains(topic)
            ? frame.raw.flatMap(SeqWire.topicSeq(from:)).flatMap { $0.topic == topic ? $0.seq : nil }
            : nil
        missedMarks.noteSnapshot(topic: topic, seq: seq)
        publishMissedUpdates()
    }

    private func noteGap(topic: String, to: UInt64, reason: GapReason) {
        if missedMarks.noteGap(topic: topic, to: to, reason: reason) {
            // `replay_window_exceeded` comes with a resume, which has just been sent everything the
            // daemon would send again: only a list it was not sent is worth subscribing again for.
            let startsRefresh = reason != .replayWindowExceeded || MissedUpdatesNotice.listTopics.contains(topic)
            if autoRefresh.noteMark(topic, marked: missedMarks.topics, startsRefresh: startsRefresh, at: now()) {
                scheduleAutoRefresh(after: MissedUpdatesAutoRefresh.delay)
            }
        }
        publishMissedUpdates()
    }

    private func publishMissedUpdates() {
        let marked = missedMarks.topics
        if autoRefresh.keepOnly(marked) { cancelAutoRefreshTimer?() }
        if missedUpdates != marked { missedUpdates = marked }
        let notice = marked.subtracting(autoRefresh.covered)
        if missedUpdatesNotice != notice { missedUpdatesNotice = notice }
    }

    /// Pull to refresh after a `gap`: start the subscription over (fresh snapshots, no replay) and
    /// forget the notices.
    public func refreshMissedUpdates() {
        forgetMissedUpdates()
        client.refreshNow()
    }

    private func forgetMissedUpdates() {
        missedMarks.reset()
        autoRefresh.finish()
        cancelAutoRefreshTimer?()
        publishMissedUpdates()
    }

    // MARK: - Automatic refresh after a gap

    /// The app puts up (`held`) or takes down something a reconnect must not disturb, named by `key`.
    public func holdAutoRefresh(_ key: String, _ held: Bool) {
        if held { autoRefreshHolds.insert(key) } else { autoRefreshHolds.remove(key) }
    }

    /// Whether a reconnect now would interrupt what is on screen, or a signature or signed answer
    /// that is still on its way.
    private var isAutoRefreshHeld: Bool {
        !connected
            || !autoRefreshHolds.isEmpty
            || actSession.state == .unlocking || actSession.allowPromptUp
            || deviceActStore.isConfirming
            || perriAnswerStore.review != nil
            || hostedChat?.store.showsWaitingApprovalCard == true
            || hostedChat?.actions.awaitsHost == true || retainedActions.contains { $0.awaitsHost }
            || decisionActions.awaitsHost || perriAnswerStore.awaitsHost || perriStartStore.awaitsHost
            || perriAutoStore.awaitsHost
            || perriQueueActions.inFlight
            || isStartingSession
    }

    /// A Create is being signed or waits for its answer.
    private var isStartingSession: Bool {
        #if !os(watchOS)
        return newSessionStore.isInFlight
        #else
        return false
        #endif
    }

    /// The Macs the New session form lists may have changed.
    private func noteNewSessionHosts() {
        #if !os(watchOS)
        newSessionStore.noteHostsChanged()
        #endif
    }

    private func noteNewSessionFocuses() {
        #if !os(watchOS)
        newSessionStore.noteFocusesChanged()
        #endif
    }

    private func scheduleAutoRefresh(after interval: TimeInterval) {
        cancelAutoRefreshTimer?()
        cancelAutoRefreshTimer = autoRefreshSchedule(interval, false) { [weak self] in
            MainActor.assumeIsolated { self?.autoRefreshTimerFired() }
        }
    }

    private func autoRefreshTimerFired() {
        switch autoRefresh.phase {
        case .idle:
            return
        case .pending:
            // In the background it waits: coming back to the foreground schedules it again.
            guard sceneActive else { return }
            guard !isAutoRefreshHeld else { return scheduleAutoRefresh(after: MissedUpdatesAutoRefresh.heldRetry) }
            autoRefresh.begin(at: now())
            client.refreshNow()
            scheduleAutoRefresh(after: MissedUpdatesAutoRefresh.settleWindow)
        case .inFlight:
            // Out of time: what is still marked is shown, with its Refresh button.
            autoRefresh.finish()
            publishMissedUpdates()
        }
    }

    /// "Add Apple Watch" for this phone's watch, over this store's link and Act client.
    public func makeCompanionPairing(link: any WatchCompanionLink) -> CompanionPairingModel {
        CompanionPairingModel(transport: client, client: deviceActClient, store: deviceActStore,
                              session: actSession, link: link)
    }

    /// Forgets everything shown and deletes the cache file. Called when the pairing is gone (revoke,
    /// un-pair, pairing with a different server): after it, memory and disk hold no Nostromo content.
    /// The client forgets its sequence numbers too: a client restarted after a failed pairing would
    /// otherwise resume, be told its topics are "covered", and never be sent the snapshots the wiped
    /// lists need.
    public func wipeAll() {
        client.resetResume()
        isWiped = true
        drawnReports = [:]
        forgetMissedUpdates()
        approvalGates = [:]
        cache?.wipe()
        savedWaiting = nil
        hostedChat?.store.retire()
        hostedChat?.actions.wipe()
        hostedChat?.actions.retire()
        hostedChat = nil
        for kept in retainedActions {
            kept.wipe()
            kept.retire()
        }
        retainedActions = []
        chatCache?.wipe()
        // Nothing of Act survives a wipe: the key, the session, the unsent drafts, the answers to decisions.
        decisionActions.wipe()
        perriQueueActions.wipe()
        perriStartStore.wipe()
        #if !os(watchOS)
        newSessionStore.wipe()
        changesDemand.reset()
        #endif
        perriAnswerStore.wipe()
        perriAutoStore.wipe()
        decisionEndings = [:]
        endedDecisionCards = [:]
        endedDecisionOrder = []
        deviceActStore.unpaired()
        actDrafts?.wipe()
        clearLastKnownContent()
        focusLayouts = [:]
        focusRegionStates = [:]
        focusHolds = []
        focusScreensOpened = []
        motherPeeks = [:]
        fredMailbox = nil
        fredCalendar = nil
        fredNeedsYou = nil
        fredSources = []
        teriTodos = nil
        withheldTopics = []
        withheldReasons = [:]
        activityModels = [:]
        pendingActivitySnapshotRequests = []
        pendingDecisions = []
        transcriptStores = [:]
        scrollKeys = [:]
        motherJobsReceived = false
        isStale = false
        lastKnownAt = nil
        contentAsOf = nil
        // No read state survives an unpair. (There is no per-satellite "forget" on the phone: a
        // satellite's marks go by the per-list prune, the 200-entry bound and this wipe.)
        sessionActivity.wipe()
        sessionActivityStates = [:]
        listInFlight.removeAll()
        scopeSelection = .all
        scopeDefaults.removeObject(forKey: Self.scopeDefaultsKey)
        chatViewMode = .focus
        scopeDefaults.removeObject(forKey: Self.chatViewModeDefaultsKey)
        lastSentTarget = nil
        LastSendStore.clear(from: scopeDefaults)
    }

    // MARK: - Message handling

    /// Routes one frame by the host it names: the primary's own (`nil`) takes the long-standing path,
    /// a satellite's frames land in the per-host collections. A satellite's session-scoped frames
    /// (turns, panes, layouts) are not kept: its tags may collide with the primary's.
    private func handle(_ msg: ServerMsg, host: String?) {
        guard let host else { handle(msg); return }
        guard HostName.isValid(host) else { return }   // cached frames take this path too
        // A decision frame that names the paired Mac itself is the primary's own (as `decisionCard` reads
        // it): held under its name as a "satellite", the phone would call it "Answer it on <primary>".
        if host == deviceActClient.primaryHostName {
            switch msg {
            case .decisionRequest, .decisionResolved: handle(msg); return
            default: break
            }
        }
        switch msg {
        case .motherJobs(let jobs):
            hostedMotherJobs[host] = jobs
            refreshNeedsYouMother(host: host, jobs: jobs)
        case .sessionListResp(let list):
            hostedSessions[host] = list
            listInFlight.removeValue(forKey: host)
            ingestSessionActivity(host: host, list: list)
        case .sessionState(let tag, let state):
            // Only hosts that would be asked: a work satellite's state changes trigger no list request.
            if connected, connectedPersonalSatellites().contains(host) {
                sessionListRefresher.noteSessionState(tag: "\(host)|\(tag)", state: state.rawValue)
            }
        case .focusListResp(let list), .focusRegistryUpdated(let list):
            hostedFocuses[host] = list
            // As for the primary: a PR pinned to a focus the host no longer lists is gone.
            if var state = hostedPerri[host] {
                let live = Set(list.map(\.tag))
                state.currents = state.currents.filter { live.contains($0.key) }
                hostedPerri[host] = state
            }
            noteNewSessionFocuses()
        case .focusCreated(let meta):
            let others = (hostedFocuses[host] ?? []).filter { $0.tag != meta.tag }
            hostedFocuses[host] = others + [meta.toFocusMeta()]
            noteNewSessionFocuses()
        case .perriState(let tag, let queue, let current, let queueHidden, let curation):
            var state = hostedPerri[host] ?? HostedPerriState()
            state.queue = queue
            state.hidden = queueHidden
            state.curation = curation
            if let current { state.currents[tag] = current } else { state.currents.removeValue(forKey: tag) }
            hostedPerri[host] = state
        case .changesDeviceState(let state):
            noteChanges(state, host: host)
        case .perriDeviceState(let state):
            hostedPerriDevice[host] = state
            perriStartStore.noteProjection(host: host, state: state)
            perriAnswerStore.noteProjection(host: host)
        case .decisionRequest(let tag, let requestId, let prompt, let detail, let choices, _,
                              let deadlineMs, let youMayAnswer, let staysOnHost):
            let key = "\(host)|\(requestId)"
            guard !resolvedHostedDecisions.contains(key),
                  !(hostedDecisions[host] ?? []).contains(where: { $0.requestId == requestId }) else { return }
            hostedDecisions[host, default: []].append(
                HostedDecision(host: host, tag: tag, requestId: requestId, prompt: prompt, detail: detail,
                               choices: choices, deadlineMs: deadlineMs, youMayAnswer: youMayAnswer,
                               staysOnHost: staysOnHost))
        case .decisionResolved(_, let requestId, let resolution, _, let byDevice):
            if let held = hostedDecisions[host]?.first(where: { $0.requestId == requestId }) {
                recordEnding(card: Self.card(of: held), resolution: resolution, byDevice: byDevice)
            }
            resolvedHostedDecisions.insert("\(host)|\(requestId)")
            hostedDecisions[host]?.removeAll { $0.requestId == requestId }
            if hostedDecisions[host]?.isEmpty == true { hostedDecisions.removeValue(forKey: host) }
        case .approvalPending(let tag, let count):
            refreshNeedsYouApprovals(host: host, tag: tag, count: count)
        default:
            break
        }
    }

    /// Only LIVE lists move the marks: frames replayed from the cache (`hydrateFromCache`) run before any
    /// connection and must not.
    private func ingestSessionActivity(host: String, list: [SessionInfo]) {
        guard connected else { return }
        sessionActivity.ingest(host: host, entries: list.map { SessionActivityEntry(tag: $0.tag, activity: $0.activity) })
    }

    private func handle(_ msg: ServerMsg) {
        switch msg {

        case .clientDiagnosticsResult(let seq, let outcome):
            onClientDiagnosticsResult?(seq, outcome)

        case .changesDeviceState(let state):
            noteChanges(state, host: nil)

        case .sessionListResp(let list):
            // Replace the full sessions dict with the fresh snapshot.
            sessions = Dictionary(list.map { ($0.tag, $0) }, uniquingKeysWith: { _, last in last })
            listInFlight.removeValue(forKey: "")
            ingestSessionActivity(host: "", list: list)

        case .sessionState(let tag, let state):
            if connected { sessionListRefresher.noteSessionState(tag: tag, state: state.rawValue) }
            guard var info = sessions[tag] else { return }
            info = SessionInfo(
                tag:           info.tag,
                agentName:     info.agentName,
                viewName:      info.viewName,
                sessionId:     info.sessionId,
                alive:         state != .crashed,
                remoteControl: info.remoteControl,
                state:         state,
                stopReason:    info.stopReason,
                mcpBridgeConnected: info.mcpBridgeConnected,
                agentTurns:    info.agentTurns,
                agentMessages: info.agentMessages,
                agentProblems: info.agentProblems,
                activityEpoch: info.activityEpoch,
                lastProblem:   info.lastProblem
            )
            sessions[tag] = info

        case .sessionDown(let tag, let reason):
            guard var info = sessions[tag] else { return }
            info = SessionInfo(
                tag:           info.tag,
                agentName:     info.agentName,
                viewName:      info.viewName,
                sessionId:     info.sessionId,
                alive:         false,
                remoteControl: info.remoteControl,
                state:         .idle,
                stopReason:    reason,
                mcpBridgeConnected: info.mcpBridgeConnected,
                agentTurns:    info.agentTurns,
                agentMessages: info.agentMessages,
                agentProblems: info.agentProblems,
                activityEpoch: info.activityEpoch,
                lastProblem:   info.lastProblem
            )
            sessions[tag] = info

        case .sessionExited(let tag, _):
            guard var info = sessions[tag] else { return }
            info = SessionInfo(
                tag:           info.tag,
                agentName:     info.agentName,
                viewName:      info.viewName,
                sessionId:     info.sessionId,
                alive:         false,
                remoteControl: info.remoteControl,
                state:         .idle,
                stopReason:    info.stopReason,
                mcpBridgeConnected: info.mcpBridgeConnected,
                agentTurns:    info.agentTurns,
                agentMessages: info.agentMessages,
                agentProblems: info.agentProblems,
                activityEpoch: info.activityEpoch,
                lastProblem:   info.lastProblem
            )
            sessions[tag] = info

        case .sessionBridge(let tag, let connected):
            // Additive health signal: whether the session's MCP bridge is
            // connected to the daemon. Ignored for a tag we hold no session for.
            guard var info = sessions[tag] else { return }
            info = SessionInfo(
                tag:           info.tag,
                agentName:     info.agentName,
                viewName:      info.viewName,
                sessionId:     info.sessionId,
                alive:         info.alive,
                remoteControl: info.remoteControl,
                state:         info.state,
                stopReason:    info.stopReason,
                mcpBridgeConnected: connected,
                agentTurns:    info.agentTurns,
                agentMessages: info.agentMessages,
                agentProblems: info.agentProblems,
                activityEpoch: info.activityEpoch,
                lastProblem:   info.lastProblem
            )
            sessions[tag] = info

        case .sessionSpawned(let tag, let sessionId):
            if var info = sessions[tag] {
                info = SessionInfo(
                    tag:           info.tag,
                    agentName:     info.agentName,
                    viewName:      info.viewName,
                    sessionId:     sessionId ?? info.sessionId,
                    alive:         true,
                    remoteControl: info.remoteControl,
                    state:         info.state,
                    stopReason:    nil,
                    mcpBridgeConnected: info.mcpBridgeConnected,
                    agentTurns:    info.agentTurns,
                    agentMessages: info.agentMessages,
                    agentProblems: info.agentProblems,
                    activityEpoch: info.activityEpoch,
                    lastProblem:   info.lastProblem
                )
                sessions[tag] = info
            }
            // Re-request the list to pick up any new sessions.
            client.send(ClientSessionList())

        case .focusListResp(let list), .focusRegistryUpdated(let list):
            let previousTags = Set(focuses.keys)
            focuses = Dictionary(list.map { ($0.tag, $0) }, uniquingKeysWith: { _, last in last })
            // A focus that left the primary's list is not shown any more: drop what the phone holds
            // for it and show the kept card; one that is listed again is asked for again.
            for tag in previousTags.subtracting(focuses.keys) {
                dropFocusContent(tag: tag)
                transcriptStores[tag]?.focusLeftList()
            }
            for tag in focuses.keys {
                if previousTags.contains(tag) { transcriptStores[tag]?.focusListed() }
                else { transcriptStores[tag]?.focusReturned() }
            }
            // Per-focus PR pin dies with its focus (W8, D3): a tag no longer
            // in the registry can never be shown on screen again, so its
            // entry must not linger in perriCurrentPr forever.
            let liveTags = Set(focuses.keys)
            perriCurrentPr = perriCurrentPr.filter { liveTags.contains($0.key) }

        case .motherJobs(let jobs):
            motherJobs = jobs
            motherJobsReceived = true
            refreshNeedsYouMother(host: "", jobs: jobs)

        case .approvalPending(let tag, let count):
            refreshNeedsYouApprovals(host: "", tag: tag, count: count)

        case .gap(let topic, _, let from, let to, let reason):
            // Topic, reason and numbers only: never a host or any content.
            gapLog.info("gap topic=\(topic, privacy: .public) reason=\(String(describing: reason), privacy: .public) from=\(from, privacy: .public) to=\(to, privacy: .public)")
            // A daemon restart came with the snapshots that replace the list: nothing to warn of.
            noteGap(topic: topic, to: to, reason: reason)

        case .hosts(let list):
            let valid = list.filter { HostName.isValid($0.name) }
            hostInfos = valid
            let connectedBefore = connectedPersonalSatellites()
            hostRoster.apply(valid)
            // A satellite that just became reachable is asked for its list now (live frames only).
            if connected {
                for name in connectedPersonalSatellites().subtracting(connectedBefore).sorted() {
                    askForSessionList(host: name)
                }
            }
            for host in valid { hostEgress[host.name] = host.egress }
            noteNewSessionHosts()

        case .motherPeek(let snap):
            if snap.todos.isEmpty {
                motherPeeks.removeValue(forKey: snap.jobId)
            } else {
                motherPeeks[snap.jobId] = snap
            }

        case .perriState(let tag, let queue, let current, let queueHidden, let curation):
            perriQueue = queue   // fleet-wide, unchanged regardless of tag
            perriQueueHidden = queueHidden
            perriCuration = curation
            if let current {
                perriCurrentPr[tag] = current
            } else {
                perriCurrentPr.removeValue(forKey: tag)
            }

        case .fredState where cache != nil, .teriState where cache != nil:
            // Q2: mail, calendar and todos stay on the Mac in v1. Nothing from Fred or Teri is kept
            // over the backplane transport, whatever arrives.
            break

        case .fredState(let mailbox, let calendar, let needsYou, let sources):
            fredMailbox  = mailbox
            fredCalendar = calendar
            fredNeedsYou = needsYou
            fredSources  = sources ?? []
            // Real data arriving means the daemon is no longer withholding it.
            withheldTopics.remove("fred")

        case .withheld(let topics, let reason):
            withheldTopics = Set(topics)
            withheldReasons = Dictionary(topics.map { ($0, reason) }, uniquingKeysWith: { _, last in last })

        case .teriState(let snap):
            teriTodos = snap
            withheldTopics.remove("teri")

        case .focusLayout(let tag, let tree, let focusedPane):
            var model = focusLayouts[tag] ?? FocusLayoutModel.initial
            let oldTree = model.tree
            model.tree        = tree
            model.focusedPane = focusedPane
            focusLayouts[tag] = model

            // W5 (ios-curated-view-parity, D4): classify the change against
            // the previously-stored tree and apply the transition into this
            // focus's region state — the mechanism by which a deliberate
            // show's `active`/`focused_pane` is honoured without an
            // unrelated content-only republish fighting the operator's own
            // tab choice.
            //
            // W6: applied to EVERY region in either presentation, not just
            // the compact strip — a regular-width tree has one region per
            // simultaneously-visible area, each with its own frontmost tab.
            // Each region sees only the panes it hosts as `available`, which
            // is what makes "a show that changes the frontmost tab of one
            // region does not change the frontmost tab of another" true:
            // `focused_pane` can only land in the region that actually holds
            // it. Region paths are a pure function of the tree, so this
            // maintains both presentations' state without the store ever
            // knowing which width is on screen.
            let change = LayoutChangeClassifier.classify(old: oldTree, new: tree)
            var region = focusRegionStates[tag] ?? FocusRegionState()
            for membership in Self.regionMemberships(tree: tree, content: model.paneContent) {
                region.apply(
                    change: change,
                    regionPath: membership.path,
                    // The compact strip keeps W5's whole-tree resolution
                    // verbatim (nil when two tabs nodes disagree — one strip
                    // has one frontmost thing, and guessing is worse than
                    // declining). A regular-width region resolves its OWN
                    // tabs node's `active`, because two regions are two
                    // separate frontmost things and neither is ambiguous.
                    treeActivePaneId: membership.path == FocusRegionState.compactRegion
                        ? tree.resolvedActivePaneId
                        : LayoutRegions.activePane(forRegion: membership.path, in: tree),
                    focusedPane: focusedPane,
                    available: membership.paneIds,
                    holding: focusHolds.contains(tag)
                )
            }
            // Region state for a path or pane the new tree no longer
            // contains is discarded rather than accumulating for the
            // lifetime of the connection — and, worse, resurrecting a stale
            // frontmost pane if a later rebuild reintroduces the same path.
            region.prune(
                livePaths: LayoutRegions.allPaths(in: tree),
                livePanes: Set(tree.paneIds)
            )
            focusRegionStates[tag] = region

        case .paneContent(let tag, let paneId, let content, let freshness, let address):
            var model = focusLayouts[tag] ?? FocusLayoutModel.initial
            // A `.loading` update must never clobber content the operator is
            // already looking at — render it only on first paint (no prior
            // content for this pane, or the prior content was itself `.loading`).
            let existing = model.paneContent[paneId]
            if content == .loading, let existing, existing != .loading {
                return
            }
            model.paneContent[paneId] = content
            model.paneFreshness[paneId] = freshness
            model.paneAddress[paneId] = address
            // W5, D7: the content-version bump lives here, after the
            // suppression guard above — a suppressed `.loading` push must
            // never mark a pane unread, so it must never bump the version.
            model.paneContentVersion[paneId, default: 0] += 1
            focusLayouts[tag] = model

            // A push to the pane that's already frontmost is immediately
            // seen — refresh its last-seen version so it's never marked
            // unread (D7).
            //
            // W6: noted for every region hosting this pane in EITHER
            // presentation, so the unread mark is legible per region at
            // regular width — where a show can land unseen in a region the
            // operator isn't looking at *within a view he is looking at*.
            // The compact strip's region is always included, even for a push
            // that arrives before the `focus_layout` introducing its pane
            // (when `hostingPaths` can't place it yet), so W5's behaviour is
            // preserved exactly.
            var region = focusRegionStates[tag] ?? FocusRegionState()
            var paths = LayoutRegions.hostingPaths(of: paneId, in: model.tree)
            if !paths.contains(FocusRegionState.compactRegion) {
                paths.insert(FocusRegionState.compactRegion, at: 0)
            }
            for path in paths {
                region.noteContentVersion(
                    paneId: paneId,
                    regionPath: path,
                    contentVersion: model.paneContentVersion[paneId] ?? 0
                )
            }
            focusRegionStates[tag] = region

        case .focusCreated(let meta):
            // Register the new focus in the focus registry.
            focuses[meta.tag] = meta.toFocusMeta()
            // Seed the layout model so the tab appears immediately.
            if focusLayouts[meta.tag] == nil {
                focusLayouts[meta.tag] = FocusLayoutModel.initial
            }

        case .activity(let ev):
            let tag = ev.focusTag ?? Self.unattributedActivityKey
            var model = activityModels[tag] ?? ActivityStreamModel()
            let gapDetected = model.ingest(ev)
            activityModels[tag] = model
            if gapDetected {
                // A seq gap means this stream may already be presenting an
                // incomplete record — re-sync from a full daemon snapshot
                // rather than silently continue with a hole in the history.
                requestActivitySnapshot(tag: tag)
            }

        case .activitySnapshot(let tag, let streams):
            var model = ActivityStreamModel()
            for stream in streams {
                for event in stream.events {
                    model.ingest(event)
                }
            }
            activityModels[tag] = model
            // The snapshot this gap asked for has arrived — a later gap for
            // this tag is free to request another.
            pendingActivitySnapshotRequests.remove(tag)

        case .activityHealth(let ingesting, let reason, let lastEventAt, let hookInstalled):
            activityHealth = ActivityHealthState(
                ingesting: ingesting, reason: reason, lastEventAt: lastEventAt, hookInstalled: hookInstalled)

        case .decisionRequest(let tag, let requestId, let prompt, let detail, let choices, let contextPaneId,
                              let deadlineMs, let youMayAnswer, let staysOnHost):
            // Drop a request whose id this client already has a resolution
            // for — a late `decision_request` replay following a
            // `decision_resolved` for the same id must never reconstruct an
            // armed prompt.
            guard decisionStore.resolution(for: requestId) == nil else { return }
            // Deduplicate by request id so a re-broadcast can't enqueue twice.
            guard !pendingDecisions.contains(where: { $0.requestId == requestId }) else { return }
            pendingDecisions.append(PendingDecision(
                tag: tag, requestId: requestId, prompt: prompt, detail: detail,
                choices: choices, contextPaneId: contextPaneId, deadlineMs: deadlineMs,
                youMayAnswer: youMayAnswer, staysOnHost: staysOnHost))

        case .decisionResolved(_, let requestId, let resolution, let choiceId, let byDevice):
            if let held = pendingDecisions.first(where: { $0.requestId == requestId }) {
                recordEnding(card: card(of: held), resolution: resolution, byDevice: byDevice)
            }
            _ = decisionStore.claimAnswer(
                requestId: requestId,
                record: Self.decisionResolutionRecord(resolution: resolution, choiceId: choiceId)
            )
            pendingDecisions.removeAll { $0.requestId == requestId }

        default:
            break
        }
    }

    /// Maps a `decision_resolved` frame's raw `resolution`/`choice_id`
    /// strings to a `DecisionResolutionRecord`. `"answered"` with a
    /// `choiceId` is the only path to `.choice` — every other combination
    /// (including the defensive case of `"answered"` with no `choiceId`,
    /// which the daemon never actually sends) collapses to either
    /// `.dismissed` or `.resolvedElsewhere`, both of which reconstruct
    /// inert rather than armed.
    private static func decisionResolutionRecord(resolution: String, choiceId: String?) -> DecisionResolutionRecord {
        if resolution == "answered", let choiceId {
            return .choice(choiceId)
        }
        if resolution == "dismissed" {
            return .dismissed
        }
        return .resolvedElsewhere(resolution)
    }

    // MARK: - Perri actions

    /// Every row of the primary's queue, in the fixed block order and the daemon's order within a block.
    public var perriPrimaryRows: [PrQueueItem] {
        let all = perriQueue + perriQueueHidden
        return PerriQueueSection.order.flatMap { section in all.filter { PerriQueueSection.of($0.group) == section } }
    }

    /// Whether a row may offer Defer, Ignore, Hold or Show in Needs you: the primary advertises
    /// `act_perri_queue_v1`, this device holds Act on the primary, and the connection is live.
    public var perriQueueActionsAvailable: Bool { perriQueueActions.isAvailable }

    /// One change to the primary's Perri queue, after one fresh Face ID. The outcome is in words.
    public func perriQueueAct(_ request: PerriQueueActRequest) async -> PerriQueueActOutcome {
        await perriQueueActions.act(request)
    }

    /// The same change from its parts: `op`, the PR, a note, a person, a day (`YYYY-MM-DD`) and the flags.
    public func perriQueueAct(op: PerriQueueVerb, repo: String, number: Int, reason: String? = nil,
                              deferredTo: String? = nil, until: String? = nil,
                              flags: PerriQueueFlags = PerriQueueFlags()) async -> PerriQueueActOutcome {
        await perriQueueAct(PerriQueueActRequest(op: op, repo: repo, number: number, reason: reason,
                                                 deferredTo: deferredTo, until: until, flags: flags))
    }

    // MARK: - Perri's review on a personal Mac

    /// The Macs that have a review card under the current scope, in name order: a personal satellite that
    /// sent its `perri_device_state`, and a work satellite whose queue is listed (its card only says that
    /// details stay there).
    public func perriReviewCardHosts(primaryName: String) -> [String] {
        let scope = displayScope(primaryName: primaryName)
        return HostScopeOptions.ordered(hostEntries(primaryName: primaryName)).filter { host in
            let egress = perriEgress(of: host)
            guard !host.isPrimary, scope.matches(host: host.name, egress: egress) else { return false }
            return egress == .personal ? hostedPerriDevice[host.name] != nil
                                       : hostedPerri[host.name]?.allRows.isEmpty == false
        }.map(\.name)
    }

    /// A Mac no `Hosts` frame has named since launch (it was asleep) reads as `work`, the strict default. One
    /// that has a Perri projection is personal: the primary takes that frame from personal Macs only.
    private func perriEgress(of host: HostEntry) -> HostEgress {
        hostRoster.records[host.name] == nil && hostedPerriDevice[host.name] != nil ? .personal : host.egress
    }

    /// `host`'s review card as it reads now, or nil when it has none.
    public func perriReviewCard(host: String, primaryName: String) -> PerriReviewCardModel? {
        guard let entry = hostEntries(primaryName: primaryName).first(where: { $0.name == host && !$0.isPrimary })
        else { return nil }
        return PerriReviewCardModel(PerriReviewCardInput(
            host: host, egress: perriEgress(of: entry),
            // Not `entry.connected`, which is also false while this phone's own link is down.
            isAway: hostRoster.records[host]?.connected != true, lastSeen: entry.lastSeen,
            isCurrent: (connected || isReconnectingQuietly) && !isStale, canSend: connected,
            projection: hostedPerriDevice[host], holdsAct: perriStartStore.holdsAct,
            isAccepted: deviceActStore.hostsAccepted.contains(host), device: deviceActStore.deviceName,
            attempt: perriStartStore.attempts[host], now: now()))
    }

    /// The operator tapped Start review on `host`'s card. Nothing happens unless that card offers it now.
    public func startPerriReview(host: String, primaryName: String) {
        guard perriReviewCard(host: host, primaryName: primaryName)?.control == .start(isEnabled: true) else { return }
        perriStartStore.start(host: host)
    }

    // MARK: - Perri's decisions on a personal Mac

    /// `host`'s decisions as the Perri tab lists them; none for a work Mac.
    public func perriDecisionCards(host: String) -> [PerriDecisionCardModel] {
        guard let state = hostedPerriDevice[host] else { return [] }
        let listed = PerriDecisionList.shown(state.decisions, updatedAtMs: state.updatedAtMs, now: now())
        let inputs = Dictionary(perriDecisionInputs(host: host).map { ($0.card.id, $0) },
                                uniquingKeysWith: { first, _ in first })
        return listed.compactMap { inputs[$0.id].map(perriAnswerStore.card) }
    }

    /// The rows of Perri's decisions across every personal Mac, whatever the scope: what the Queue badge counts.
    public func perriDecisionRows(primaryName: String) -> [MergedQueueRow] {
        MergedQueue.rows(primaryJobs: [], primarySessions: [], hostedJobs: [:], hostedSessions: [:],
                         egress: hostEgress, primaryName: primaryName, perriDecisions: perriDecisionItems,
                         hosts: hostEntries(primaryName: primaryName), now: now())
    }

    private var perriDecisionItems: [String: [PerriDecisionQueueItem]] {
        Dictionary(uniqueKeysWithValues: hostedPerriDevice.keys.map { host in
            (host, perriDecisionCards(host: host).compactMap(PerriDecisionQueueItem.init))
        })
    }

    /// Every decision `host` sent, with what this phone may do about it now.
    private func perriDecisionInputs(host: String) -> [PerriDecisionCardInput] {
        guard let state = hostedPerriDevice[host], hostRoster.records[host]?.egress != .work else { return [] }
        return state.decisions.map { card in
            PerriDecisionCardInput(host: host, card: card, gate: state.gate, holdsAct: perriAnswerStore.holdsAct,
                                   isAccepted: deviceActStore.hostsAccepted.contains(host),
                                   isAway: hostRoster.records[host]?.connected != true, canSend: connected,
                                   device: deviceActStore.deviceName, now: now())
        }
    }

    // MARK: - Perri's auto mode

    /// The Macs that have an auto line under the current scope, by their own names: the primary first, then
    /// every satellite in name order, work Macs too.
    public func perriAutoHosts(primaryName: String) -> [String] {
        let scope = displayScope(primaryName: primaryName)
        let listed = HostScopeOptions.ordered(hostEntries(primaryName: primaryName))
            .filter { scope.matches(host: $0.name, egress: $0.egress) }
        let primary = listed.contains(where: \.isPrimary) ? deviceActClient.primaryHostName : nil
        return ([primary].compactMap { $0 } + listed.filter { !$0.isPrimary }.map(\.name))
            .filter { perriAutoStore.cards[$0] != nil }
    }

    /// Whether `host` is the paired Mac's own name.
    public func perriAutoIsPrimary(host: String) -> Bool { host == deviceActClient.primaryHostName }

    /// `host`'s auto mode as it reads now, or nil when it has sent no card.
    public func perriAutoLine(host: String) -> PerriAutoLineModel? {
        guard let card = perriAutoStore.cards[host] else { return nil }
        let linkIsLive = (connected || isReconnectingQuietly) && !isStale
        let isThere = perriAutoIsPrimary(host: host) || hostRoster.records[host]?.connected == true
        return PerriAutoLineModel(PerriAutoLineInput(
            host: host, card: card, holdsAct: perriAutoStore.holdsAct,
            isAccepted: deviceActStore.hostsAccepted.contains(host), isAway: !(linkIsLive && isThere),
            device: deviceActStore.deviceName, turnedOffHereAtMs: perriAutoStore.turnedOffHereAtMs(host: host),
            attempt: perriAutoStore.attempts[host], now: now()))
    }

    /// The sheet that turns it on on `host`, or keeps it on; nil when it has sent no card.
    public func perriAutoSheet(host: String, op: PerriAutoOp) -> PerriAutoSheetModel? {
        perriAutoStore.cards[host].map { PerriAutoSheetModel(host: host, card: $0, op: op) }
    }

    /// Load a specific PR into the Perri current-PR view.
    ///
    /// The daemon writes `current-pr.json` directly (via
    /// `crate::data::perri_current_pr::write_pointer`) and the native source
    /// re-broadcasts a fresh `perri_state` snapshot.
    public func perriLoadPr(number: Int, repo: String) {
        client.send(ClientPerriAction(action: "load_pr", prNumber: number, repo: repo))
    }

    /// Clear the current PR from the Perri view.
    ///
    /// The daemon removes `current-pr.json` directly (via
    /// `crate::data::perri_current_pr::clear_pointer`) and the native source
    /// re-broadcasts a fresh `perri_state` snapshot.
    public func perriClear() {
        client.send(ClientPerriAction(action: "clear", prNumber: nil, repo: nil))
    }

    /// Approve a PR from the iOS queue row.
    ///
    /// The daemon resolves the HEAD sha, posts `gh pr review --approve`, then
    /// writes the Phase 1 approval signal (approvals.jsonl + queue.dirty) so
    /// the PR is suppressed on the next broadcast — identical instant-removal
    /// behaviour to the desk `submit-review` flow.
    ///
    /// **Always gate this call behind a `confirmationDialog`** — the user must
    /// explicitly confirm before anything is posted to GitHub.
    public func perriApprove(number: Int, repo: String) {
        client.send(ClientPerriAction(action: "approve", prNumber: number, repo: repo))
    }

    // MARK: - The decision card

    /// The decision `requestId` as the card draws it: one of the primary's own (`host` nil, empty or the
    /// primary's name), a personal satellite's, or one that ended while this phone knew it. nil when
    /// this phone knows none.
    public func decisionCard(host: String?, requestId: String) -> DecisionCard? {
        let primary = deviceActClient.primaryHostName
        let isPrimary = host == nil || host == "" || host == primary
        if isPrimary, let own = pendingDecisions.first(where: { $0.requestId == requestId }) { return card(of: own) }
        if let host, !host.isEmpty, let held = hostedDecisions[host]?.first(where: { $0.requestId == requestId }) {
            return Self.card(of: held)
        }
        return endedDecisionCards[requestId]
    }

    /// The card for `ref` as it is drawn now, with this phone's answer and how the host said it ended.
    /// `legacyAnswers`: the link is the legacy transport, whose answer is unsigned and needs no Act, so the
    /// card is answerable whatever the daemon's new facts say.
    public func decisionCardModel(ref: DecisionRef, confirming: DecisionSelection?,
                                  legacyAnswers: Bool = false, gateOpen: Bool = false) -> DecisionCardModel? {
        guard var card = decisionCard(host: ref.host, requestId: ref.requestId) else { return nil }
        if legacyAnswers {
            card = DecisionCard(host: card.host ?? "", tag: card.tag, requestId: card.requestId, prompt: card.prompt,
                                detail: card.detail, choices: card.choices, deadlineMs: card.deadlineMs,
                                youMayAnswer: true, staysOnHost: nil)
        }
        return DecisionCardModel(
            card: card, agent: decisionAgentName(host: ref.host, tag: card.tag), deviceName: decisionActions.deviceName,
            canSendAnswers: legacyAnswers || decisionActions.canSendAnswers,
            progress: decisionActions.progress(host: card.host, requestId: card.requestId),
            ending: decisionEndings[card.requestId], confirming: confirming, nowMs: decisionActions.primaryNowMs)
            .gated(gateOpen)
    }

    /// The agent class that asks, for the card's header.
    public func decisionAgentName(host: String?, tag: String) -> String? {
        if let host, !host.isEmpty, host != deviceActClient.primaryHostName {
            return hostedFocuses[host]?.first { $0.tag == tag }?.agentName
        }
        return focuses[tag]?.agentName
    }

    private func card(of own: PendingDecision) -> DecisionCard {
        DecisionCard(host: deviceActClient.primaryHostName, tag: own.tag, requestId: own.requestId,
                     prompt: own.prompt, detail: own.detail, choices: own.choices, deadlineMs: own.deadlineMs,
                     youMayAnswer: own.youMayAnswer, staysOnHost: own.staysOnHost)
    }

    private static func card(of held: HostedDecision) -> DecisionCard {
        DecisionCard(host: held.host, tag: held.tag, requestId: held.requestId, prompt: held.prompt,
                     detail: held.detail, choices: held.choices, deadlineMs: held.deadlineMs,
                     youMayAnswer: held.youMayAnswer, staysOnHost: held.staysOnHost)
    }

    /// Keeps how `card` ended, and the card itself so a card on screen can still say so.
    private func recordEnding(card: DecisionCard, resolution: String, byDevice: String?) {
        let id = card.requestId
        decisionEndings[id] = DecisionEndingRecord(resolution: resolution, byDevice: byDevice, at: now())
        if endedDecisionCards[id] == nil { endedDecisionOrder.append(id) }
        endedDecisionCards[id] = card
        while endedDecisionOrder.count > Self.maxEndedDecisionCards {
            let oldest = endedDecisionOrder.removeFirst()
            endedDecisionCards[oldest] = nil
            decisionEndings[oldest] = nil
        }
    }

    // MARK: - Decision actions

    /// Answer a decision request. The caller (the one presentation site,
    /// `NostromoApp.swift`) must call `decisionStore.claimAnswer(requestId:
    /// record:)` first and only invoke this method if that claim succeeds —
    /// that ordering is what makes a second, contradictory answer for the
    /// same request structurally impossible on this client, not merely
    /// caught downstream by the daemon's own `AlreadyAnswered` guard.
    ///
    /// Removes the request from `pendingDecisions` (unconditionally safe —
    /// a no-op if it's already gone) and sends `ClientDecisionAnswer` —
    /// `choiceId: nil` means dismissed without choosing, a distinct,
    /// meaningful outcome, not a default choice.
    public func answerDecision(requestId: String, choiceId: String?) {
        pendingDecisions.removeAll { $0.requestId == requestId }
        client.send(ClientDecisionAnswer(requestId: requestId, choiceId: choiceId))
    }
}


// MARK: - Long-lived per-focus view state (ios-curated-view-parity W6, D5)

extension DaemonStore {

    /// The `TranscriptStore` for `tag`, created on first request and kept
    /// for the lifetime of this `DaemonStore`.
    ///
    /// The transcript's turns used to live in a `@StateObject` inside
    /// `TranscriptView`, which is fine right up until something destroys and
    /// rebuilds that view — which is exactly what a width-class change does.
    /// A fresh `TranscriptStore` starts empty and re-requests the whole
    /// snapshot, so rotating an iPad blanked the transcript, refilled it, and
    /// let its autoscroll drag the operator to the bottom of a conversation
    /// she was reading the middle of. Hoisting the store here is the same
    /// move `FocusRegionState` makes for frontmost tabs and unread marks
    /// (W5, memo B4): the state survives the transition because it was never
    /// in the view.
    ///
    /// NOT `@Published` — nothing about this cache is a rendering input, and
    /// republishing the whole store when a focus is first opened would
    /// re-render every other view observing it. `TranscriptStore` is itself
    /// an `ObservableObject`; views observe the returned instance directly.
    public func transcriptStore(for tag: String) -> TranscriptStore {
        if let existing = transcriptStores[tag] { return existing }
        let created = TranscriptStore(client: client)
        created.onHeld = { [weak self] tag in self?.dropFocusContent(tag: tag) }
        transcriptStores[tag] = created
        return created
    }

    /// The primary no longer shows `tag` (it refused the focus, or the focus left its list): forget
    /// the layout, the panes' region state (selected files included), scroll keys (per-file diff keys
    /// included), described-interface reports and activity held for it. Focuses, sessions, approval
    /// counts and the hosted chat are not touched.
    private func dropFocusContent(tag: String) {
        focusLayouts[tag] = nil
        focusRegionStates[tag] = nil
        focusHolds.remove(tag)
        focusScreensOpened.remove(tag)
        scrollKeys[tag] = nil
        activityModels[tag] = nil
        pendingActivitySnapshotRequests.remove(tag)
        drawnReports = drawnReports.filter { $0.key.tag != tag }
    }

    /// The read-only chat of `tag` on satellite `host`. At most one is attached at a time: asking for
    /// another `(host, tag)` closes the previous one (detach). Not `@Published`; views observe the
    /// returned store. The store hears about the link and the host roster from here, and attaches
    /// and detaches by itself (it sends nothing else).
    public func hostedChatStore(host: String, tag: String) -> HostedChatStore {
        openHostedChat(host: host, tag: tag).store
    }

    /// What the operator sends into the chat of `tag` on `host` from this device, and where each
    /// message stands. Replaced together with the chat store.
    public func hostedChatActions(host: String, tag: String) -> HostedChatActions {
        openHostedChat(host: host, tag: tag).actions
    }

    /// A real-time `SessionListRefresher.Schedule`: a main-run-loop timer, `.common` so it also fires
    /// while a menu is open.
    public nonisolated static func timerSchedule(_ after: TimeInterval, _ repeating: Bool,
                                                 _ fire: @escaping () -> Void) -> () -> Void {
        let timer = Timer(timeInterval: after, repeats: repeating) { _ in fire() }
        RunLoop.main.add(timer, forMode: .common)
        return { timer.invalidate() }
    }

    /// Asks the primary for its session list and each connected personal satellite for its own (a
    /// routed read the primary forwards). Nothing for a work satellite.
    ///
    /// A host that still owes an answer is not asked again (see `askForSessionList`).
    func requestSessionLists() {
        askForSessionList(host: "")
        for name in connectedPersonalSatellites().sorted() {
            askForSessionList(host: name)
        }
    }

    /// Asks the primary and every connected personal satellite for its session list NOW, for another
    /// feature that wants fresh counters (the "Send this screen" chooser). Goes through the refresher
    /// and the in-flight guard, so a host that still owes an answer is skipped. It does NOT touch
    /// `sessionListShown` or the 30 s backstop: those follow the Sessions list's own visibility.
    public func refreshSessionListsNow() {
        sessionListRefresher.requestNow()
    }

    /// How long a list request counts as outstanding: the router's own expiry for a routed request.
    static let sessionListExpiry: TimeInterval = 10

    /// The router allows few outstanding routed requests per connection, shared with an open chat's
    /// attach, and a `host_unavailable` makes that chat show as not current. So a host with a list
    /// request outstanding is not asked again until it answers, is refused, the connection drops, or
    /// `sessionListExpiry` passes.
    private func askForSessionList(host: String) {
        let sentAt = now()
        if let pending = listInFlight[host], sentAt.timeIntervalSince(pending) < Self.sessionListExpiry { return }
        listInFlight[host] = sentAt
        client.send(host.isEmpty ? ClientSessionList() : ClientSessionList(host: host))
    }

    /// A refusal ends the outstanding request: `host_unavailable` for a satellite, an error frame for the primary.
    private func noteRefusal(_ frame: HostedServerMsg) {
        switch frame.msg {
        case .hostUnavailable(let host, _): listInFlight.removeValue(forKey: host)
        case .error where frame.host == nil: listInFlight.removeValue(forKey: "")
        default: break
        }
    }

    private func connectedPersonalSatellites() -> Set<String> {
        Set(hostRoster.records.filter { $0.value.egress == .personal && $0.value.connected }.keys)
    }

    /// The backstop runs exactly while the Sessions list is shown and the app is active.
    private func updateSessionBackstop() {
        sessionListRefresher.setWindowsVisible(listShown && sceneActive)
    }

    /// The app's scene phase, as SwiftUI reports it: only `.background` ends the Act session, and
    /// coming back to `.active` settles what never went out.
    public func scenePhaseChanged(to phase: ScenePhase) {
        actSession.scenePhaseChanged(to: phase)
        isBackgrounded = (phase == .background)
        if phase == .background {
            if connected, contentAsOf == nil { holdContent(asOf: now()) }
            actDrafts?.flush()
            // The process may end before the cache's write delay does.
            cache?.flush()
        }
        if phase == .active {
            hostedChat?.actions.didBecomeActive()
            for kept in retainedActions { kept.didBecomeActive() }
            perriStartStore.didBecomeActive()
            #if !os(watchOS)
            newSessionStore.didBecomeActive()
            #endif
            perriAnswerStore.didBecomeActive()
            perriAutoStore.didBecomeActive()
        }
        sceneActive = (phase == .active)
        #if !os(watchOS)
        changesDemand.setAppActive(sceneActive)
        #endif
        if sceneActive, autoRefresh.phase == .pending { scheduleAutoRefresh(after: MissedUpdatesAutoRefresh.delay) }
        updateSessionBackstop()
        if sceneActive, listShown { sessionListRefresher.requestNow() }
    }

    /// The system is short of memory: the chats kept off screen let go of their pictures (tray and
    /// retry bytes). The chat on screen keeps its tray.
    public func memoryPressure() {
        for kept in retainedActions { kept.dropPictureBytes() }
    }

    /// The screen locked (`protectedDataWillBecomeUnavailableNotification`): the Act session ends.
    public func protectedDataWillBecomeUnavailable() {
        actSession.protectedDataWillBecomeUnavailable()
    }

    private func openHostedChat(host: String, tag: String)
        -> (store: HostedChatStore, actions: HostedChatActions) {
        if let current = hostedChat, current.store.host == host, current.store.tag == tag {
            return (current.store, current.actions)
        }
        hostedChat?.store.retire()
        if let previous = hostedChat?.actions { retain(previous) }
        let created = HostedChatStore(host: host, tag: tag, client: client, cache: chatCache,
                                      wantsApprovalCards: { [weak self] in self?.deviceActStore.canAct == true })
        let actions: HostedChatActions
        if let index = retainedActions.firstIndex(where: { $0.host == host && $0.tag == tag }) {
            actions = retainedActions.remove(at: index)
        } else {
            actions = HostedChatActions(host: host, tag: tag, transport: client, client: deviceActClient,
                                        store: deviceActStore, session: actSession,
                                        clock: deviceActStore.clock, drafts: actDrafts)
        }
        // The answer's progress and the store's cards know each other: a card this phone is answering
        // is kept when its stall ends, and Allow re-checks the store's current card after Face ID.
        created.keepsCard = { [weak actions] cardId in actions?.keepsCard(cardId: cardId) == true }
        actions.onApprovalProgress = { [weak created] in created?.pruneEndedCards() }
        actions.approvalSource = { [weak created] in
            (created?.waitingApprovalCards ?? [], created?.approvalsGate ?? .unknown)
        }
        actions.approvalCurrentCardId = { [weak created] in
            created.flatMap {
                ApprovalSequence.currentCardId(stalls: $0.stalls, waitingCards: $0.waitingApprovalCards,
                                               gate: $0.approvalsGate)
            }
        }
        actions.approvalStallEnd = { [weak created] cardId in created?.stallEnd(forCard: cardId) }
        let link = Publishers.CombineLatest($connected, $hostRoster)
            .sink { [weak created] connected, roster in
                created?.update(connected: connected, hostPresent: roster.records[host]?.connected == true)
            }
        let feed = Publishers.CombineLatest(created.$phase, created.$deviceGateOpen)
            .sink { [weak actions] phase, gate in
                actions?.update(chatCurrent: phase == .live, gateOpen: gate)
            }
        let imagesFeed = created.$deviceImageLimits
            .sink { [weak actions] limits in actions?.update(imageLimits: limits) }
        let turnsFeed = created.$turns
            .sink { [weak actions] turns in actions?.reconcile(turns: turns) }
        let gate = created.$approvalsGate
            .dropFirst()
            .sink { [weak self] gate in self?.approvalGates["\(host)|\(tag)"] = gate }
        // A message reaching Queued or Delivered makes this the last session sent to (host and tag only).
        var reach = SendReach(existing: actions.messages)
        let sent = actions.$messages
            .sink { [weak self] messages in
                guard reach.reached(messages) else { return }
                let target = SendTarget(host: host, tag: tag)
                self?.lastSentTarget = target
                if let defaults = self?.scopeDefaults { LastSendStore.save(target, to: defaults) }
            }
        hostedChat = (created, actions, [link, feed, imagesFeed, turnsFeed, gate, sent])
        return (created, actions)
    }

    /// Keeps the outgoing state of a chat the operator left, when it holds anything; lets go of the
    /// oldest kept chat beyond the bound.
    private func retain(_ actions: HostedChatActions) {
        guard actions.hasState else {
            actions.retire()
            return
        }
        retainedActions.append(actions)
        while retainedActions.count > Self.maxRetainedChats {
            // The oldest chat with nothing in flight goes first; a message still out keeps its chat.
            let index = retainedActions.firstIndex { !$0.hasUnfinished } ?? 0
            retainedActions.remove(at: index).retire()
        }
    }

    /// Record `paneId`'s scroll-restore key for `tag`.
    ///
    /// Held OUTSIDE `focusRegionStates` on purpose, even though
    /// `FocusRegionState` owns the same notion for its own (tested) restore
    /// decision: `focusRegionStates` is `@Published`, and a scroll key
    /// changes as the operator's thumb moves. Republishing the store on
    /// every scroll tick would re-render every surface in the focus mid-drag
    /// — jank introduced by the very mechanism meant to stop the view
    /// jumping. Surfaces save on teardown and restore on first layout, so
    /// this is written rarely and read once.
    public func setScrollKey(tag: String, paneId: String, key: Int) {
        scrollKeys[tag, default: [:]][paneId] = key
    }

    /// The `window_id` of this app's drawn reports: the phone has one window, so a fixed id.
    public static let describedInterfaceWindowId = "main"

    /// Tells the daemon which described-interface version a pane drew and with how many errors, and keeps
    /// the report as that pane's latest so it is sent again after a reconnect (the daemon holds reports
    /// only for the life of a connection, and the view reports a version number only once). The daemon
    /// answers nothing, and a daemon that predates the frame ignores it.
    public func reportDescribedInterfaceDrawn(tag: String, paneId: String, version: UInt64, errors: Int) {
        let report = ClientDescribedInterfaceDrawn(
            tag: tag, paneId: paneId, windowId: Self.describedInterfaceWindowId, version: version, errors: errors)
        drawnReports[DrawnKey(tag: tag, paneId: paneId)] = report
        client.send(report)
    }

    /// Sends a performance snapshot to the paired Mac. False (nothing sent) unless the primary announced
    /// `client_diagnostics_v1` and the app is connected.
    public func sendClientDiagnostics(_ report: ClientDiagnosticsReport) -> Bool {
        guard clientDiagnosticsAvailable else { return false }
        client.send(report)
        return true
    }

    /// What restoring `paneId`'s saved scroll position should do, given what
    /// the surface currently reports visible. Delegates the decision to
    /// `ScrollRestore.decide` — the same rule, and the same tested three
    /// lines, `FocusRegionState.scrollRestore` uses and macOS's
    /// `ScrollDecision` has used since W2.
    public func scrollRestore(tag: String, paneId: String, visibleRange: ClosedRange<Int>?) -> ScrollRestore {
        ScrollRestore.decide(savedKey: scrollKeys[tag]?[paneId], visibleRange: visibleRange)
    }

    // MARK: - pr_diff: per-file scroll restore (ios-curated-view-parity W8)

    /// `pr_diff` can show different files at different times, and the
    /// single `scrollKeys[tag][paneId]` slot above can't tell one file's
    /// saved row from another's. Reuses that same private, non-published
    /// storage — no re-render per scroll tick here either — keyed by a
    /// composite `"paneId#file"` string only this pair of methods ever
    /// constructs, so it can never collide with a plain paneId used by any
    /// other content kind.
    public func setDiffFileScrollKey(tag: String, paneId: String, file: String, key: Int) {
        setScrollKey(tag: tag, paneId: "\(paneId)#\(file)", key: key)
    }

    public func diffFileScrollRestore(tag: String, paneId: String, file: String, visibleRange: ClosedRange<Int>?) -> ScrollRestore {
        scrollRestore(tag: tag, paneId: "\(paneId)#\(file)", visibleRange: visibleRange)
    }

    // MARK: - pr_diff: selected-file slot (ios-curated-view-parity W8, D2)

    /// Which file `pr_diff`'s `paneId` currently has open, scoped by
    /// `identity` (`"\(repo)#\(number)"`-shaped, built by `DiffSurfaceView`
    /// itself). Delegated through `focusRegionStates` — unlike the scroll
    /// keys above, this DOES need to be `@Published`: a manual file
    /// selection at regular width (no fresh anchor, no address change) must
    /// still re-render `DiffSurfaceView` so it reflects the new choice.
    /// Writes are rare (a tap, not a scroll tick), so the jank concern the
    /// scroll keys avoid doesn't apply here.
    public func selectedDiffFile(tag: String, paneId: String, identity: String) -> String? {
        focusRegionStates[tag]?.selectedFile(for: paneId, identity: identity)
    }

    public func setSelectedDiffFile(tag: String, paneId: String, path: String, identity: String) {
        var region = focusRegionStates[tag] ?? FocusRegionState()
        region.setSelectedFile(path, identity: identity, for: paneId)
        focusRegionStates[tag] = region
    }
}

// MARK: - Region membership (ios-curated-view-parity W6)

extension DaemonStore {

    /// Every region that hosts panes in EITHER presentation of `tree`, with
    /// the panes it hosts — the compact strip's single `RegionPath.root`
    /// region first, then each regular-width region in walk order.
    ///
    /// The store deliberately maintains both presentations' region state
    /// without knowing which one is currently on screen: it can't know (the
    /// width class is a SwiftUI environment value read in the focus view,
    /// and there may be no view at all when a broadcast arrives), and it
    /// doesn't need to, because region paths are a pure function of the tree
    /// rather than of the presentation. That is the entire mechanism behind
    /// W6's losslessness criterion — state written while the iPad was
    /// landscape is found again the instant it turns portrait.
    ///
    /// Where both presentations name the same path (a `tabs` node sitting at
    /// the tree root), the two memberships are merged rather than applied
    /// twice, with the compact region's fuller pane list winning — a
    /// superset of `available` only ever widens what `apply` will accept,
    /// never narrows it.
    static func regionMemberships(
        tree: PaneTree,
        content: [String: PaneContentWire]
    ) -> [RegionMembership] {
        var ordered: [String] = []
        var panes: [String: [String]] = [:]

        func add(_ membership: RegionMembership) {
            if panes[membership.path] == nil {
                ordered.append(membership.path)
                panes[membership.path] = membership.paneIds
                return
            }
            var merged = panes[membership.path] ?? []
            for paneId in membership.paneIds where !merged.contains(paneId) {
                merged.append(paneId)
            }
            panes[membership.path] = merged
        }

        layoutPlan(tree: tree, width: .compact, content: content).regions.forEach(add)
        layoutPlan(tree: tree, width: .regular, content: content).regions.forEach(add)

        return ordered.map { RegionMembership(path: $0, paneIds: panes[$0] ?? []) }
    }
}

/// Lets `SessionListRefresher` (which holds its requester weakly) ask the store for the session lists.
@MainActor
private final class SessionListRequester: SessionListRequesting {
    weak var owner: DaemonStore?

    nonisolated func requestSessionList() {
        MainActor.assumeIsolated { owner?.requestSessionLists() }
    }
}
#endif
