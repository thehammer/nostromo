// Nostromo iOS — TranscriptView.swift
//
// The paired machine's conversation: a focus the phone's own connection hosts, read as the hosted chat
// is read (docs/prds/one-focus-screen.md). It draws `HostedChatLayout.items` (markdown replies, one row
// per tool call, the collapsed subagent row, injected-turn markers, Focus / All activity from the
// per-device `chatViewMode`), holds the reader's place, follows the end only when he is at it, and shows
// the Latest button with its dot, by the Kit's `ConversationScroll` rules.
//
// It takes no message and shows no card: a session on the paired machine takes nothing from a device,
// so the bottom says so in place of a box. Copying replies and expanding tool rows follow
// `PairedMachineReads` (decision 24): only while the paired machine's reads are safe.
// The store is owned by `DaemonStore` and outlives this view, so a width-class change does not reload.

import SwiftUI
import NostromoKit

struct TranscriptView: View {
    let tag:       String
    let agentName: String
    let viewName:  String
    /// The session's transcript. `@ObservedObject`, NOT `@StateObject`: the store is owned by
    /// `DaemonStore` and outlives this view (a width-class change rebuilds the hierarchy), so a
    /// rebuild neither blanks the transcript nor re-requests it from the daemon.
    @ObservedObject var store: TranscriptStore
    /// Save this surface's scroll-restore key: the index of the topmost turn on screen. Called on
    /// teardown only, never mid-drag.
    let saveScrollKey: (Int) -> Void
    /// Decide whether to restore a previously-saved position, given what is currently visible.
    let restoreScroll: (ClosedRange<Int>?) -> ScrollRestore
    /// Whether the end of the conversation is on screen (the new-content marker clears then).
    let onEndVisible: (Bool) -> Void
    /// New content arrived (a turn, a block, a message): the frame dots Chat's tab while it is hidden.
    var onArrival: () -> Void = {}

    @EnvironmentObject private var daemon: DaemonStore
    @Environment(\.scenePhase) private var scenePhase
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    /// Whether the conversation follows the newest content: true at the end and past it, false only
    /// when a person scrolled up (`ConversationScroll.follows`).
    @State private var atBottom = true
    /// The measured content frame and the place derived from it. Not view state: it changes on every
    /// scrolled frame and must not re-render the transcript.
    @State private var tracker = ScrollTracker()
    /// A finger is on the transcript. Resets itself if the gesture is cancelled.
    @GestureState private var dragging = false
    /// The conversation's own visible frame.
    @State private var visibleArea = CGRect.null
    @State private var showingModeMenu = false
    @State private var marker = ConversationScroll.LatestMarker()

    private static let bottomID = "paired-chat-bottom"

    /// Plain storage for the scroll bookkeeping (see `tracker`).
    private final class ScrollTracker {
        var content = CGRect.null
        var place = ConversationScroll.Place.atEnd
        var corrections = 0
        /// Set only by this view's own mode popover: whether it was following at the moment of the
        /// switch. `nil` otherwise, so another change to the mode never scrolls this view.
        var followedBeforeSwitch: Bool?
        /// Each turn row's frame in global space, by index in `store.layout.turns`.
        var rowFrames: [Int: CGRect] = [:]
        /// The one-shot width-change restore has been decided.
        var restored = false
        /// The one-shot restore ran and there was a saved place to honour (it may have found the place
        /// already on screen and not scrolled). Cleared by the appear handler's second pass.
        var restoredSavedPlace = false
    }

    var body: some View {
        Group {
            if let held = store.held {
                heldCard(held)
            } else {
                conversation
                    // Runs no action: it only records that a finger is down (`dragging`).
                    .simultaneousGesture(DragGesture().updating($dragging) { _, state, _ in state = true })
                    .safeAreaInset(edge: .bottom, spacing: 0) { footer }
            }
        }
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                Button {
                    showingModeMenu = true
                } label: {
                    Image(systemName: daemon.chatViewMode == .focus ? "text.line.first.and.arrowtriangle.forward" : "list.bullet")
                }
                .accessibilityLabel(ChatReadingCopy.menuLabel)
                .accessibilityValue(ChatReadingCopy.accessibilityValue(daemon.chatViewMode))
                .popover(isPresented: $showingModeMenu) {
                    VStack(alignment: .leading, spacing: 0) {
                        ForEach([TranscriptViewMode.focus, TranscriptViewMode.allActivity], id: \.self) { mode in
                            Button {
                                if mode != daemon.chatViewMode {
                                    tracker.followedBeforeSwitch = ConversationScroll.follows(tracker.place)
                                }
                                daemon.selectChatViewMode(mode)
                                showingModeMenu = false
                            } label: {
                                HStack {
                                    Text(mode == .focus ? ChatReadingCopy.focus : ChatReadingCopy.allActivity)
                                    Spacer(minLength: 16)
                                    if mode == daemon.chatViewMode { Image(systemName: "checkmark").accessibilityHidden(true) }
                                }
                                .frame(minHeight: 44)
                                .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                            .accessibilityAddTraits(mode == daemon.chatViewMode ? .isSelected : [])
                        }
                    }
                    .padding(.horizontal, 16)
                    .presentationCompactAdaptation(.popover)
                }
                .chatCover(showingModeMenu)
            }
        }
        .chatCover(showingModeMenu)
        .onAppear { store.attach(tag: tag, agentName: agentName, viewName: viewName) }
        .onChange(of: store.held != nil) { _, isHeld in
            if isHeld { onEndVisible(false) }
        }
        .onDisappear {
            // Save the topmost turn on screen before this hierarchy goes away: a width-class change
            // is the case that matters, and it gives no other warning.
            if let topmost = onScreenIndices.min() { saveScrollKey(topmost) }
            store.detach()
        }
    }

    // MARK: - Footer

    /// In place of a message box: a session on the paired machine takes no message from a device.
    private var footer: some View {
        Text(HostedChatCopy.pairedMachineTakesNoMessages)
            .font(.caption)
            .foregroundStyle(.secondary)
            .multilineTextAlignment(.center)
            .frame(maxWidth: .infinity)
            .padding(.vertical, 8)
            .padding(.horizontal)
            .background(.bar)
    }

    /// The held view: why the focus stays on the primary. No share line (the primary has no Share).
    private func heldCard(_ held: TranscriptHeld) -> some View {
        let lines = HostedChatCopy.heldLines(HostNames.primary, held.kept)
        return VStack(spacing: 8) {
            Text(lines.first).font(.headline)
            if let second = lines.second {
                Text(second).font(.subheadline).foregroundStyle(.secondary)
            }
        }
        .multilineTextAlignment(.center)
        .accessibilityElement(children: .combine)
        .padding(24)
        .background(RoundedRectangle(cornerRadius: 12).fill(Color.secondary.opacity(0.1)))
        .padding()
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    // MARK: - Scrolling

    private var transcriptTail: ConversationScroll.Tail {
        // Only the main agent's blocks count: a background agent's progress is not new content.
        ConversationScroll.Tail(turnCount: store.turns.count, lastTurnId: store.turns.last?.id,
                                lastTurnBlockCount: store.layout.turns.last?.ownBlockCount ?? 0,
                                stallCount: 0, messageCount: 0)
    }

    /// The indices of the turn rows whose frame is inside the visible area.
    private var onScreenIndices: [Int] {
        guard !visibleArea.isNull else { return [] }
        return tracker.rowFrames.filter { $0.value.intersects(visibleArea) }.map(\.key)
    }

    /// The one automatic scroll to the newest content: now, and once more on the next main-queue turn,
    /// after layout. The second pass is skipped while a finger is on the transcript.
    private func scrollToLatest(_ proxy: ScrollViewProxy) {
        proxy.scrollTo(Self.bottomID, anchor: .bottom)
        DispatchQueue.main.async {
            if !dragging { proxy.scrollTo(Self.bottomID, anchor: .bottom) }
        }
    }

    /// A saved place waits for the first layout, or the one-shot restore has just honoured one: the
    /// reader's place wins over any end-scroll on appear.
    private var restorePendingOrJustRan: Bool {
        tracker.restoredSavedPlace || (!tracker.restored && restoreScroll(nil) != .none)
    }

    /// The end-scroll on appear (and its second pass), decided by `AppearScroll`: never over a saved place
    /// that is waiting to be restored or has just been, never under a finger, only for a reader who was
    /// following.
    private func scrollToLatestOnAppear(_ proxy: ScrollViewProxy) {
        func shouldScroll() -> Bool {
            AppearScroll.scrollsToEnd(restorePendingOrJustRan: restorePendingOrJustRan,
                                      wasFollowing: atBottom, fingerDown: dragging)
        }
        if shouldScroll() { proxy.scrollTo(Self.bottomID, anchor: .bottom) }
        DispatchQueue.main.async {
            if shouldScroll() { proxy.scrollTo(Self.bottomID, anchor: .bottom) }
            tracker.restoredSavedPlace = false
        }
    }

    /// The content or the viewport moved: work out where the reader stands, follow or stop following,
    /// and recover from the blank state (scrolled past the end) unless a finger is down.
    private func refreshPlace(_ proxy: ScrollViewProxy) {
        let place = ConversationScroll.place(content: tracker.content, visible: visibleArea)
        let previous = tracker.place
        tracker.place = place
        onEndVisible(SessionSeenRule.endOnScreen(place: place, content: tracker.content, visible: visibleArea)
                     && store.held == nil)
        let follows = ConversationScroll.follows(place)
        if atBottom != follows { atBottom = follows }
        if place == .atEnd, previous != .atEnd { marker.reachedBottom() }
        restoreOnce(proxy)
        if place == .pastEnd, dragging { return }
        let step = ConversationScroll.correction(for: place, done: tracker.corrections)
        tracker.corrections = step.done
        if step.scroll { scrollToLatest(proxy) }
    }

    /// Once, on the first layout that has row frames: put the reader back on the turn he was reading
    /// before a width change rebuilt this view, unless it is already on screen.
    private func restoreOnce(_ proxy: ScrollViewProxy) {
        guard !tracker.restored, !tracker.rowFrames.isEmpty, !visibleArea.isNull else { return }
        tracker.restored = true
        tracker.restoredSavedPlace = restoreScroll(nil) != .none
        let shown = onScreenIndices
        let range = shown.min().flatMap { low in shown.max().map { low...$0 } }
        guard case .scrollTo(let target) = restoreScroll(range),
              store.layout.turns.indices.contains(target) else { return }
        proxy.scrollTo(store.layout.turns[target].turn.id, anchor: .top)
    }

    private func latestButton(_ proxy: ScrollViewProxy) -> some View {
        Button {
            if reduceMotion {
                proxy.scrollTo(Self.bottomID, anchor: .bottom)
            } else {
                withAnimation { proxy.scrollTo(Self.bottomID, anchor: .bottom) }
            }
        } label: {
            Image(systemName: "arrow.down")
                .font(.body.weight(.semibold))
                .frame(width: 44, height: 44)
                .background(.regularMaterial, in: Circle())
                .overlay(alignment: .topTrailing) {
                    if marker.showsDot {
                        Circle().fill(Color.accentColor).frame(width: 10, height: 10)
                    }
                }
        }
        .accessibilityLabel(marker.showsDot ? "Latest, new below" : "Latest")
        .padding(.trailing, 12)
        .padding(.bottom, 12)
    }

    private var conversation: some View {
        ScrollViewReader { proxy in
            ScrollView {
                // Not lazy: the place rule needs real geometry. At most 20 turns arrive.
                VStack(alignment: .leading, spacing: 12) {
                    ForEach(Array(store.layout.turns.enumerated()), id: \.element.turn.id) { index, laidOut in
                        TurnCard(turn: laidOut.turn, canAnswer: false, onAnswer: { _ in },
                                 expandableTools: HostNames.primary,
                                 hostedItems: laidOut.items,
                                 readsSafe: PairedMachineReads.mayCopyReplies(
                                     hostIsPairedMachine: true,
                                     pairedReadsAreSafe: daemon.pairedMachineReadsAreSafe),
                                 readingRows: daemon.chatViewMode == .focus ? laidOut.readingRows : nil)
                            .onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { frame in
                                tracker.rowFrames[index] = frame
                                if !tracker.restored { refreshPlace(proxy) }
                            }
                    }
                    Color.clear.frame(height: 1)
                        .id(Self.bottomID)
                }
                .padding()
                .onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { frame in
                    tracker.content = frame
                    refreshPlace(proxy)
                }
                .frame(maxWidth: 720)
                .frame(maxWidth: .infinity)
            }
            .defaultScrollAnchor(.bottom)
            .scrollDismissesKeyboard(.interactively)
            .onGeometryChange(for: CGRect.self) { $0.frame(in: .global) } action: { area in
                visibleArea = area
                refreshPlace(proxy)
            }
            .onChange(of: dragging) { _, isDragging in
                if !isDragging { refreshPlace(proxy) }
            }
            .overlay(alignment: .bottomTrailing) {
                if !atBottom { latestButton(proxy) }
            }
            // On return to the conversation.
            .onAppear { scrollToLatestOnAppear(proxy) }
            .onChange(of: scenePhase) { _, phase in
                if phase == .active, atBottom { scrollToLatest(proxy) }
            }
            // The view mode was switched: the content height changes at once. Following: put the end
            // back. Scrolled up: no programmatic scroll (the scroll view keeps its offset).
            .onChange(of: daemon.chatViewMode) { _, _ in
                let ownSwitchFollowed = tracker.followedBeforeSwitch == true
                tracker.followedBeforeSwitch = nil
                if ownSwitchFollowed { atBottom = true; scrollToLatest(proxy) }
            }
            .onChange(of: transcriptTail) { old, new in
                if ConversationScroll.showsDot(from: old, to: new, atBottom: atBottom) {
                    marker.contentArrived(atBottom: false)
                }
                if ConversationScroll.appended(from: old, to: new) { onArrival() }
                if atBottom { scrollToLatest(proxy) }
            }
        }
    }
}
