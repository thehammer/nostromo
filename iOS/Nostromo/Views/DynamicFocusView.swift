// Nostromo iOS — DynamicFocusView.swift
//
// The one focus screen's frame (`FocusScreenFrame`, shared by both hosts), the entry (`FocusScreen`)
// and the paired machine's screen (`DynamicFocusView`): a focus's agent-authored pane tree on iOS (W5 —
// ios-curated-view-parity rewrite) under the one frame of docs/prds/one-focus-screen.md. The first
// tab is "Chat" (the conversation, `TranscriptView`); the title is always the focus's label.
//
// On iOS, real split views are impractical on a small screen, so the tree is
// flattened "by meaning not geometry" into a single horizontal tab strip
// (`TabStripView`) via `TabPlan.build` — the `repl` pane is always first
// (backed by `TranscriptView`), and every other agent-created pane follows
// in tree order. When there is only a single `repl` pane (the initial
// state), the strip is suppressed entirely, exactly as before.
//
// This replaces the old per-pane `TabView`/`.tabItem` structure, which (a)
// nested a second bottom tab bar inside the app's own root five-tab bar, (b)
// labelled tabs via `paneId.capitalized` — the one place a raw pane id was
// user-visible anywhere in the app, and (c) never read the daemon's `active`
// index or `focused_pane` hint, so a deliberate `nostromo.show` never
// actually brought its tab to front on iOS. All three are fixed here:
// labels come from `TabPlan` (never a pane id), and frontmost-ness comes
// from `DaemonStore.focusRegionStates` (`FocusRegionState`), which honours
// `active`/`focused_pane` on a structural layout change while never fighting
// the operator's own tab choice on a content-only republish (D4).
//
// Every pane's content view is instantiated once via `ForEach(id: \.paneId)`
// and kept resident (visibility toggled via `.opacity`/`.allowsHitTesting`),
// not conditionally rebuilt on tab switch — the same "resident views, pure
// visibility toggle" technique macOS's `TabRegionView` uses so scroll
// position and view-local state survive a tab switch with no bookkeeping.
// `FocusRegionState` (in `DaemonStore`, not view `@State`) is what survives
// beyond that — a tree rebuild, backgrounding, or (W6) a width-class change.
//
// W6 (ios-curated-view-parity) adds the SECOND presentation. This file is
// the ONE place in the whole app that reads `@Environment(\.horizontalSizeClass)`
// — mapped once through `WidthClass`, passed down as a value, never re-read
// — and the one place that branches on it. Nothing anywhere branches on the
// device: no `UIDevice`, no `userInterfaceIdiom`, no `UIScreen`, no
// orientation notification, no size threshold in points. Both halves of the
// PRD's rule ("an iPad in a narrow multitasking window presents the compact
// layout; a phone never presents the regular one") follow from the size
// class for free, and both break the moment anything else is consulted;
// `tests/ios_policy/test_ios_view_policy.py` enforces that as an explicit
// allowlist so adding a consumer requires editing the policy and therefore
// noticing.
//
// The width class is the ONLY branch. Every renderer, every addressing
// behaviour, the ticker, the unread marks, the `reason` captions and the
// decision surface are identical in both presentations — compact and
// regular differ in how regions are ARRANGED and in nothing else. The
// compact path below is W5's, called through unchanged rather than
// reimplemented, and `LayoutPlanTests` asserts that equality directly.
//
// Losslessness across a live width-class change (D5) is achieved by having
// almost nothing to lose: frontmost tabs and unread marks were never in the
// view (they're in `DaemonStore`'s `FocusRegionState`, keyed by region path,
// and region paths are a pure function of the tree rather than of the
// presentation), and the activity sheet is presented from HERE — above the
// hierarchy a width change destroys — rather than from inside a region.
// Scroll position is the one thing that needs an explicit save and restore,
// because a compact/regular change genuinely restructures the view tree and
// the container that held a `ScrollView` is simply gone.

import SwiftUI
import NostromoKit

// MARK: - The entry

/// The one destination for a personal focus: the paired machine's (`host == nil`) opens the screen
/// with panes; another Mac's opens its chat on the same frame. Callers ask `FocusEntry` first; a
/// built-in tag draws nothing here either (it never opens).
struct FocusScreen: View {
    let host: String?
    let tag: String
    let label: String
    /// How he got here: a Queue "Needs you" row puts Chat in front (decision 7).
    var arrival: FocusArrival = .sessionsRow

    @EnvironmentObject private var store: DaemonStore

    var body: some View {
        if isBuiltInFocus(tag: tag, agentName: host == nil ? store.focuses[tag]?.agentName ?? "" : "") {
            EmptyView()
        } else if let host {
            HostedChatView(host: host, tag: tag, label: label, arrival: arrival)
        } else {
            DynamicFocusView(tag: tag, label: label, arrival: arrival)
        }
    }
}

// MARK: - What the frame hands Chat

/// What the frame tells the Chat container and the header: whether Chat is the tab he sees, and the
/// three things Chat may ask of the frame. None of them selects a tab by itself except `goToChat`,
/// which is only ever called from a button he taps.
struct FocusChatContext {
    let shown: Bool
    /// Something arrived on Chat (a reply, a question, a card): dots Chat's tab while it is hidden.
    let noteArrival: () -> Void
    /// Shows Chat (the header's status line).
    let goToChat: () -> Void
    /// Whether an agent's show may move the frontmost tab now (the box has focus or a card is current).
    let setHold: (Bool) -> Void
}

private struct FocusChatShownKey: EnvironmentKey { static let defaultValue = true }

extension EnvironmentValues {
    /// Whether Chat is the tab he sees (the frame sets it on the Chat container).
    var focusChatShown: Bool {
        get { self[FocusChatShownKey.self] }
        set { self[FocusChatShownKey.self] = newValue }
    }
}

// MARK: - The frame

/// The one frame both screens draw through: header, the PR line when there is a PR, then the tab
/// strip (only when the focus has panes) over the content, whose Chat tab carries the bottom of Chat.
/// This is the ONE file that reads the size class. The title is the focus's label on every tab.
struct FocusScreenFrame<Header: View, PaneSurface: View, Chat: View>: View {
    let label: String
    /// The focus's tag, for the tab selection, the show hold and the open-tab rule (paired screen only).
    let tag: String
    let arrival: FocusArrival
    /// A card this phone may answer is current / a question is open (the routed screen's; the paired
    /// machine's focuses have neither in slice 1).
    let cardCurrent: Bool
    let questionOpen: Bool
    /// `nil`: no panes (every routed focus passes nil: it never reads the paired machine's layouts).
    let layout: FocusLayoutModel?
    let region: FocusRegionState
    let prLine: String?
    /// Whether `ActivityStreamsSheet` (D5) is up. The state is the screen's; the sheet is presented
    /// HERE, at the frame, so it survives a tab switch or a rotation. Registered as a cover where a
    /// chat's registry is in reach.
    @Binding var showActivitySheet: Bool
    let activityModel: ActivityStreamModel
    let onSelect: (_ regionPath: String, _ paneId: String) -> Void
    @ViewBuilder let header: (FocusChatContext) -> Header
    @ViewBuilder let paneSurface: (String) -> PaneSurface
    @ViewBuilder let chat: (FocusChatContext) -> Chat

    @Environment(\.scenePhase) private var scenePhase
    @EnvironmentObject private var store: DaemonStore
    /// Names this view's hold on the automatic refresh.
    @State private var holdToken = UUID()
    /// Chat's dot: something arrived on Chat while another tab was in front.
    @State private var chatDot = ChatTabDot()

    /// THE width read — the only one in the app (D1). Read here, mapped once through `WidthClass`,
    /// and passed downward as a value; never re-read further down the tree.
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass

    /// The region path used for the compact, single-strip presentation.
    private static var regionPath: String { FocusRegionState.compactRegion }

    /// `nil` (SwiftUI reporting no size class) and compact both mean compact.
    private var width: WidthClass {
        WidthClass.from(isRegular: horizontalSizeClass.map { $0 == .regular })
    }

    var body: some View {
        let plan = layout.map { layoutPlan(tree: $0.tree, width: width, content: $0.paneContent) }
        let chatShown = FocusChatShown.isShown(plan: plan, region: region)
        let context = FocusChatContext(
            shown: chatShown,
            noteArrival: { chatDot.arrived(chatShown: chatShown) },
            goToChat: { goToChat(plan: plan) },
            setHold: { holding in
                // Only the paired machine's focuses have a layout; a routed focus's hold is never
                // written into the primary's tag space.
                if layout != nil { store.setFocusHold(tag: tag, holding: holding) }
            })
        VStack(spacing: 0) {
            header(context)
            if let prLine { PRLabelBar(text: prLine) }
            content(plan: plan, context: context)
        }
        .navigationTitle(label)
        .onChange(of: chatShown, initial: true) { _, shown in
            if shown { chatDot.chatShown() }
        }
        // The open-tab rule: once per appearance (decision 7).
        .task(id: tag) { applyOpenTab(plan: plan, chatShown: chatShown) }
        .onDisappear { if layout != nil { store.setFocusHold(tag: tag, holding: false) } }
        .navigationBarTitleDisplayMode(.inline)
        // Presented from the frame — ABOVE the region hierarchy a width-class change tears down — so
        // an open activity surface survives a rotation or a multitasking resize (W4 D5, W6 D5).
        .sheet(isPresented: $showActivitySheet) {
            ActivityStreamsSheet(model: activityModel)
        }
        .chatCover(showActivitySheet)
        .onChange(of: showActivitySheet) { _, up in store.holdAutoRefresh("activity-sheet-\(holdToken)", up) }
        .onDisappear { store.holdAutoRefresh("activity-sheet-\(holdToken)", false) }
        // D8: published downward as a VALUE so a surface renderer never has to re-read the size class.
        .environment(\.nostromoWidthClass, width)
        // The app switcher's snapshot is taken after `.inactive`, so anything but `.active` covers.
        .overlay { if scenePhase != .active { FocusSnapshotCover() } }
    }

    /// The status line's way back to Chat. One of only three places the frame selects a tab (the
    /// strip's `onSelect`, this, and the open-tab rule); an arrival never does.
    private func goToChat(plan: LayoutPlan?) {
        for selection in FocusChatShown.selections(plan: plan) {
            store.selectPane(tag: tag, regionPath: selection.regionPath, paneId: selection.paneId)
        }
    }

    /// The tab in front when the screen opens. The paired machine's screen only: a routed focus has
    /// no layout and always shows Chat.
    private func applyOpenTab(plan: LayoutPlan?, chatShown: Bool) {
        guard let layout, let plan else { return }
        let before = store.focusScreenOpened(tag: tag)
        let available = layout.tree.paneIds
        let current = region.frontmostPane(for: Self.regionPath, available: available, fallback: "repl")
        let front = FocusOpenTab.initial(cardCurrent: cardCurrent, questionOpen: questionOpen,
                                         arrival: arrival, openedBefore: before,
                                         lastFront: current, available: available)
        if front == "repl" {
            if !chatShown { goToChat(plan: plan) }
        } else if case .singleRegion = plan, front != current {
            store.selectPane(tag: tag, regionPath: Self.regionPath, paneId: front)
        }
    }

    @ViewBuilder
    private func content(plan: LayoutPlan?, context: FocusChatContext) -> some View {
        if let layout, let plan {
            switch plan {
            case .singleRegion(let entries):
                if entries.count <= 1 {
                    chatSurface(context)
                } else {
                    tabbed(entries: entries, layout: layout, context: context)
                }
            case .regions(let node):
                RegionContainerView(
                    node:           node,
                    region:         region,
                    contentVersion: layout.paneContentVersion,
                    reason:         { paneId in layout.paneAddress[paneId]?.reason },
                    onSelect:       onSelect,
                    surface:        { paneId in regionSurface(paneId, context: context) }
                )
            }
        } else {
            chatSurface(context)
        }
    }

    /// The Chat container, told whether Chat is shown (the composer drops its focus when it is not).
    private func chatSurface(_ context: FocusChatContext) -> some View {
        chat(context).environment(\.focusChatShown, context.shown)
    }

    /// One region's surface: Chat's container for `"repl"` (hidden from VoiceOver and touch while it is
    /// not the region's frontmost), the pane's own surface otherwise.
    @ViewBuilder
    private func regionSurface(_ paneId: String, context: FocusChatContext) -> some View {
        let chatShown = context.shown
        if paneId == "repl" {
            chatSurface(context)
                .accessibilityHidden(!chatShown)
                .allowsHitTesting(chatShown)
        } else {
            paneSurface(paneId)
        }
    }

    /// The tab strip plus its resident, visibility-toggled content: the Chat container and each
    /// pane's surface, all kept alive so scroll position and view-local state survive a tab switch.
    private func tabbed(entries: [TabPlanEntry], layout: FocusLayoutModel, context: FocusChatContext) -> some View {
        let chatShown = context.shown
        let frontmost = region.frontmostPane(for: Self.regionPath, available: entries.map(\.paneId),
                                             fallback: "repl")
        return VStack(spacing: 0) {
            TabStripView(
                entries: entries,
                frontmostPaneId: frontmost,
                reason: layout.paneAddress[frontmost]?.reason,
                isUnread: { paneId in
                    if paneId == "repl" { return chatDot.shows }
                    return region.isUnread(paneId: paneId, regionPath: Self.regionPath,
                                    contentVersion: layout.paneContentVersion[paneId] ?? 0)
                },
                onSelect: { paneId in onSelect(Self.regionPath, paneId) }
            )
            ZStack {
                ForEach(entries, id: \.paneId) { entry in
                    if entry.paneId == "repl" {
                        chatSurface(context)
                            .opacity(chatShown ? 1 : 0)
                            .allowsHitTesting(chatShown)
                            .accessibilityHidden(!chatShown)
                    } else {
                        paneSurface(entry.paneId)
                            .opacity(entry.paneId == frontmost ? 1 : 0)
                            .allowsHitTesting(entry.paneId == frontmost)
                            .accessibilityHidden(entry.paneId != frontmost)
                    }
                }
            }
        }
    }
}

/// An overlay over this screen's own content while the app is not active (so the app switcher's
/// snapshot shows the app's name instead of the conversation or a pane). It covers this view only:
/// not the navigation bar title (the focus's label) and not a presented sheet (the activity sheet,
/// the card's full-screen reader). It is also up whenever the scene is inactive for any reason
/// (the Face ID prompt, Control Center, Notification Center).
struct FocusSnapshotCover: View {
    var body: some View {
        ZStack {
            Rectangle().fill(Color(.systemBackground))
            Text("Nostromo").font(.title2.weight(.semibold)).foregroundStyle(.secondary)
        }
        .ignoresSafeArea()
        .accessibilityHidden(true)
    }
}

// MARK: - The paired machine's screen

struct DynamicFocusView: View {
    let tag:   String
    let label: String
    var arrival: FocusArrival = .sessionsRow

    @EnvironmentObject var store: DaemonStore
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.appCoverUp) private var appCoverUp
    /// Presents `ActivityStreamsSheet` from the frame; the ticker on a pane surface opens it.
    @State private var showActivitySheet = false
    /// Tells the store when this focus's conversation end is on screen (the new-content marker clears then).
    @State private var seen = SessionSeenReporter()

    private var agentName: String { store.focuses[tag]?.agentName ?? "" }
    private var viewName: String { store.focuses[tag]?.displayName ?? "" }

    var body: some View {
        let layout = store.focusLayouts[tag] ?? FocusLayoutModel.initial
        let region = store.focusRegionStates[tag] ?? FocusRegionState()
        let pr = store.focusPR(host: nil, tag: tag)
        ObservesHeld(transcript: store.transcriptStore(for: tag)) { held in
        FocusScreenFrame(
            label: label,
            tag: tag,
            arrival: arrival,
            cardCurrent: false,
            questionOpen: false,
            layout: layout,
            region: region,
            prLine: FocusPRLine.text(repo: pr?.repo, number: pr?.prNumber, held: held),
            showActivitySheet: $showActivitySheet,
            activityModel: activityModel,
            onSelect: { regionPath, paneId in
                store.selectPane(tag: tag, regionPath: regionPath, paneId: paneId)
            },
            header: { _ in PairedFocusHeader(transcript: store.transcriptStore(for: tag)) },
            paneSurface: { paneId in paneContentView(for: paneId, layout: layout) },
            chat: { context in
                transcriptView(onArrival: context.noteArrival)
                    .onChange(of: SessionSeenReporter.Inputs(sceneActive: scenePhase == .active,
                                                              coverUp: appCoverUp || showActivitySheet,
                                                              contentLive: store.connected && context.shown),
                              initial: true) { _, inputs in
                        seen.follow(store.sessionActivity, key: SessionKey(host: "", tag: tag))
                        seen.inputs = inputs
                    }
            }
        )
        }
        // The paired machine's own content, as the Queue tab reports it (never per tab).
        .reportsScreen(.list(hosts: [], includesPrimary: true))
        .onDisappear { seen.stop() }
    }

    // MARK: - Per-pane content

    @ViewBuilder
    private func paneContentView(for paneId: String, layout: FocusLayoutModel) -> some View {
        PaneSurfaceView(
            tag:       tag,
            paneId:    paneId,
            content:   layout.paneContent[paneId],
            freshness: layout.paneFreshness[paneId],
            address:   layout.paneAddress[paneId],
            saveScrollKey: { key in store.setScrollKey(tag: tag, paneId: paneId, key: key) },
            restoreScroll: { range in
                store.scrollRestore(tag: tag, paneId: paneId, visibleRange: range)
            },
            saveDiffFileScrollKey: { file, key in
                store.setDiffFileScrollKey(tag: tag, paneId: paneId, file: file, key: key)
            },
            restoreDiffFileScrollKey: { file, range in
                store.diffFileScrollRestore(tag: tag, paneId: paneId, file: file, visibleRange: range)
            },
            saveSelectedDiffFile: { path, identity in
                store.setSelectedDiffFile(tag: tag, paneId: paneId, path: path, identity: identity)
            },
            restoreSelectedDiffFile: { identity in
                store.selectedDiffFile(tag: tag, paneId: paneId, identity: identity)
            }
        )
        .environmentObject(store)
        // Ambient activity (W4, D3): a plain bottom inset on pane surfaces, which have no input bar.
        .safeAreaInset(edge: .bottom) { activityTicker }
    }

    // MARK: - Ambient activity (ios-curated-view-parity W4)

    /// This focus's assembled activity model: an empty (neutral "waiting") model when nothing has
    /// arrived for this tag yet, never `nil`.
    private var activityModel: ActivityStreamModel {
        store.activityModels[tag] ?? ActivityStreamModel()
    }

    private var activityTicker: some View {
        ActivityTickerBar(
            text: activityModel.displayText(health: store.activityHealth),
            onTap: { showActivitySheet = true }
        )
    }

    // MARK: - Sub-views

    private func transcriptView(onArrival: @escaping () -> Void) -> some View {
        TranscriptView(
            tag:         tag,
            agentName:   agentName,
            viewName:    viewName,
            // Owned by `DaemonStore`, not by the view (D5): a width-class change rebuilds this
            // hierarchy, and a view-owned store would blank the transcript and re-request it.
            store:       store.transcriptStore(for: tag),
            saveScrollKey: { key in store.setScrollKey(tag: tag, paneId: "repl", key: key) },
            restoreScroll: { range in
                store.scrollRestore(tag: tag, paneId: "repl", visibleRange: range)
            },
            onEndVisible: { seen.endOnScreen = $0 },
            onArrival: onArrival
        )
    }
}

/// Re-renders its content when the focus's held state changes: the screen's own body does not
/// observe the transcript store, and the PR line must go while the focus is held.
private struct ObservesHeld<Content: View>: View {
    @ObservedObject var transcript: TranscriptStore
    @ViewBuilder let content: (_ held: Bool) -> Content

    var body: some View { content(transcript.held != nil) }
}

/// The paired machine's header: the same look as another Mac's chat header. The host, the status,
/// and, while there is no connection, the "Not current" lines. No Stop (decision 3).
private struct PairedFocusHeader: View {
    @ObservedObject var transcript: TranscriptStore
    @EnvironmentObject private var store: DaemonStore

    /// The "Not current" lines: not while the link is coming back quietly (criterion 26a).
    private var notCurrent: Bool {
        QuietReconnect.showsNotCurrent(notCurrent: !store.connected, reasonIsNoConnection: true,
                                       quiet: store.isReconnectingQuietly)
    }

    var body: some View {
        VStack(spacing: 6) {
            HStack(spacing: 8) {
                Text(HostNames.primary)
                    .font(.caption.weight(.semibold))
                    .padding(.horizontal, 8)
                    .padding(.vertical, 2)
                    .background(Capsule().fill(Color.secondary.opacity(0.18)))
                if transcript.held == nil, !notCurrent,
                   let status = HostedChatStatus.statusText(state: transcript.state, turns: transcript.turns,
                                                            hasPendingDecision: false) {
                    Text(status)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .accessibilityAddTraits(.updatesFrequently)
                }
                Spacer(minLength: 0)
            }
            if notCurrent {
                VStack(alignment: .leading, spacing: 2) {
                    if let updated = store.lastKnownAt {
                        Text(HostedChatCopy.notCurrent(lastUpdated: updated)).font(.caption.weight(.semibold))
                    }
                    Text(HostedChatCopy.noConnection).font(.caption)
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .accessibilityElement(children: .combine)
            }
        }
        .padding(.horizontal)
        .padding(.vertical, 6)
        .frame(maxWidth: .infinity)
        .background(.bar)
    }
}
