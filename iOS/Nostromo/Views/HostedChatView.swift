// Nostromo iOS — HostedChatView.swift
//
// A personal satellite's focus as a chat: title, host badge, status line, and the conversation (user
// messages, replies, one expandable line per tool call, question cards, tool-permission stalls).
// A View-tier device reads only: the footer says where to answer. An Act device on an accepted host also
// gets the message box, Stop while a turn runs, and choices on open questions; all of it goes through
// the Kit's `HostedChatActions` (signed, Face ID on first use). It never approves a tool call.
// The Kit's HostedChatStore owns attach, cache and refusals; this view only draws its state.

import SwiftUI
import NostromoKit

struct HostedChatView: View {
    let host: String
    let tag: String
    let label: String
    var arrival: FocusArrival = .sessionsRow

    @EnvironmentObject private var store: DaemonStore
    @Environment(\.scenePhase) private var scenePhase
    /// The store this view draws. Resolved in the task below, never in `body`, so asking
    /// `DaemonStore` (which may retire the previous chat) cannot publish during a view update.
    @State private var chat: HostedChatStore?
    @State private var actions: HostedChatActions?

    private struct TaskKey: Equatable {
        let host: String
        let tag: String
        let inBackground: Bool
    }

    var body: some View {
        Group {
            if let chat, let actions {
                HostedChatContent(chat: chat, actions: actions, actStore: store.deviceActStore,
                                  host: host, tag: tag, label: label, arrival: arrival, hostEgress: store.hostEgress[host],
                                  hasPendingDecision: (store.hostedDecisions[host] ?? []).contains { $0.tag == tag },
                                  store: store, inputs: store.hostedChatInputs(host: host, tag: tag))
                    // This view redraws on every `DaemonStore` change; the chat redraws only when one of
                    // its own inputs did (the transcript must not be rebuilt for another session's news).
                    .equatable()
                    // A new store (after a wipe or another window's chat) is a new view, so
                    // its scroll position and state start clean.
                    .id(ObjectIdentifier(chat))
            } else {
                ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
                    .navigationTitle(label)
            }
        }
        // Opens the store identity it draws, and again for each replacement. Backgrounding
        // ends the task (closing the chat, which detaches); coming back re-opens it.
        .task(id: TaskKey(host: host, tag: tag, inBackground: scenePhase == .background)) {
            guard scenePhase != .background else { return }
            while !Task.isCancelled {
                let current = store.hostedChatStore(host: host, tag: tag)
                actions = store.hostedChatActions(host: host, tag: tag)
                chat = current
                current.open()
                await current.waitUntilRetired()
                current.close()
                if Task.isCancelled { return }
                // Retired under us (a wipe, or another window's chat): take the current store.
                try? await Task.sleep(nanoseconds: 1_000_000_000)
            }
        }
    }
}

private struct HostedChatContent: View, Equatable {
    @ObservedObject var chat: HostedChatStore
    @ObservedObject var actions: HostedChatActions
    @ObservedObject var actStore: DeviceActStore
    let host: String
    let tag: String
    let label: String
    let arrival: FocusArrival
    /// What the host last said it may do with content (nil: never heard from, treated as work).
    let hostEgress: HostEgress?
    let hasPendingDecision: Bool
    /// Not observed: only asked to do things (choose the view mode, follow the seen marker). What the
    /// chat reads from it comes in as `inputs`, so another session's change never redraws this chat.
    let store: DaemonStore
    let inputs: HostedChatInputs

    /// Drawn again for its parent only when an input changed; its own state and the stores it observes
    /// redraw it as usual.
    static func == (lhs: HostedChatContent, rhs: HostedChatContent) -> Bool {
        lhs.chat === rhs.chat && lhs.actions === rhs.actions && lhs.actStore === rhs.actStore
            && lhs.store === rhs.store && lhs.inputs == rhs.inputs
            && lhs.host == rhs.host && lhs.tag == rhs.tag && lhs.label == rhs.label && lhs.arrival == rhs.arrival
            && lhs.hostEgress == rhs.hostEgress && lhs.hasPendingDecision == rhs.hasPendingDecision
    }

    /// Whether the chat follows the newest content: true at the end and past it, false only when a person
    /// scrolled up (`ConversationScroll.follows`). Drives the automatic scrolls, the Latest button and the
    /// approval cards' visible area.
    @State private var atBottom = true
    /// The measured content frame and the place derived from it. Not view state: it changes on every scrolled
    /// frame and must not re-render the transcript.
    @State private var tracker = ScrollTracker()
    /// A finger is on the transcript. Resets itself if the gesture is cancelled.
    @GestureState private var dragging = false
    /// The chat's own visible frame (the header, the composer and the keyboard are outside it): what
    /// an approval card's end of text must be inside to count as on screen.
    @State private var visibleArea = CGRect.null
    /// This view's own registration with `actions` for the screen-shown signal.
    @State private var screenToken = UUID()
    /// Whether anything this chat presents (the attach popover, the Photos picker, a dialog) covers
    /// it: while one is up the cards are handed an empty area, so their read gate does not run.
    @StateObject private var covers = ChatCovers()
    /// The Focus / All activity popover is open (registered as a cover, like the attach popover).
    @State private var showingModeMenu = false
    /// Whether the app presents something above this chat (a decision, the Act grant, a notification's
    /// sheet, the pairing cover, Settings, a banner's confirmation): it covers the cards just the same.
    @Environment(\.appCoverUp) private var appCoverUp
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.scenePhase) private var scenePhase
    /// Cards this screen has already had as the current one: a card that comes back (a reconnect, a
    /// re-attach) is not new, so it earns no tick. Only ids; no request text.
    @State private var seenCardIds: Set<String> = []
    /// Whether the message box has focus (an agent's show is held while he types).
    @State private var composerFocused = false
    @State private var marker = ConversationScroll.LatestMarker()
    /// Tells the store when this session's end is on screen (the new-content marker clears then).
    @State private var seen = SessionSeenReporter()
    /// Whether anything covers the chat (the same fact the approval cards are handed).
    private var seenCoverUp: Bool { ChatCovers.coverUp(chat: covers.anyUp, app: appCoverUp) }
    private static let bottomID = "hosted-chat-bottom"

    /// Plain storage for the scroll bookkeeping (see `tracker`).
    private final class ScrollTracker {
        var content = CGRect.null
        var place = ConversationScroll.Place.atEnd
        var corrections = 0
        /// Set only by this chat's own mode popover: whether the chat was following (at the end or past it)
        /// the moment it made the switch. `nil` otherwise, so any other change to the mode (another open
        /// chat, a second window, a wipe) never scrolls this chat.
        var followedBeforeSwitch: Bool?
    }

    var body: some View {
        let _ = DiagProbe.render(.chatContent)
        let pr = inputs.focusPR
        // Another Mac's focus has no panes until its layout reaches the phone: `layout: nil`, never the
        // paired machine's (a satellite's tag can equal a primary tag).
        FocusScreenFrame(
            label: label,
            tag: tag,
            arrival: arrival,
            cardCurrent: currentCardId != nil,
            questionOpen: hasOpenQuestion,
            layout: nil,
            region: FocusRegionState(),
            prLine: FocusPRLine.text(repo: pr?.repo, number: pr?.prNumber, held: isStaysOnHost),
            showActivitySheet: .constant(false),
            activityModel: ActivityStreamModel(),
            onSelect: { _, _ in },
            header: { context in header(context) },
            paneSurface: { _ in EmptyView() },
            chat: { context in chatBody(context) }
        )
        .toolbar {
            ToolbarItem(placement: .topBarTrailing) {
                Button {
                    showingModeMenu = true
                } label: {
                    Image(systemName: inputs.chatViewMode == .focus ? "text.line.first.and.arrowtriangle.forward" : "list.bullet")
                }
                .accessibilityLabel(ChatReadingCopy.menuLabel)
                .accessibilityValue(ChatReadingCopy.accessibilityValue(inputs.chatViewMode))
                // A popover (not a system `Menu`, which cannot report being open) so it registers as a
                // cover like the attach popover: a card under it is not being read while it is up.
                .popover(isPresented: $showingModeMenu) {
                    VStack(alignment: .leading, spacing: 0) {
                        ForEach([TranscriptViewMode.focus, TranscriptViewMode.allActivity], id: \.self) { mode in
                            Button {
                                if mode != inputs.chatViewMode {
                                    tracker.followedBeforeSwitch = ConversationScroll.follows(tracker.place)
                                }
                                store.selectChatViewMode(mode)
                                showingModeMenu = false
                            } label: {
                                HStack {
                                    Text(mode == .focus ? ChatReadingCopy.focus : ChatReadingCopy.allActivity)
                                    Spacer(minLength: 16)
                                    if mode == inputs.chatViewMode { Image(systemName: "checkmark").accessibilityHidden(true) }
                                }
                                .frame(minHeight: 44)
                                .contentShape(Rectangle())
                            }
                            .buttonStyle(.plain)
                            .accessibilityAddTraits(mode == inputs.chatViewMode ? .isSelected : [])
                        }
                    }
                    .padding(.horizontal, 16)
                    .presentationCompactAdaptation(.popover)
                }
                .chatCover(showingModeMenu)
            }
        }
        // The mode popover is registered here as well as on its toolbar button: toolbar content is hosted
        // outside the chat's own hierarchy, and a reporter that could not see `chatCovers` would silently
        // do nothing. This one is certainly inside the environment set on the next line.
        .chatCover(showingModeMenu)
        // Every cover presented inside the chat (header, conversation, box) reports here.
        .environment(\.chatCovers, covers)
        // This chat's host is on screen, and nothing it presents (the approval reader, the attach popover)
        // may be photographed for the screenshot offer.
        .reportsScreen(.chat(host: host))
        .reportsPrompt(covers.anyUp)
        .onDisappear { seen.stop() }
    }

    // MARK: - Chat (the Chat tab's content: the conversation and the bottom of Chat)

    /// The conversation with its box (or the one line why not) pinned under it, on Chat only. `shown`
    /// is the frame's `FocusChatShown`: false while a pane tab is in front.
    private func chatBody(_ context: FocusChatContext) -> some View {
        let shown = context.shown
        return Group {
            if case .staysOnHost(let kept) = chat.phase {
                staysCard(kept)
            } else if chat.phase == .loading && chat.turns.isEmpty {
                ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                // This gesture is an ancestor of every approval card in the view tree (it wraps the whole
                // conversation). It runs no action: it only records that a finger is down (`dragging`). The
                // policy scan allows exactly this and nothing else there. iOS 17 has no scroll-phase callback;
                // a drag that starts on a button still counts, which errs toward "leave it alone".
                conversation(context: context)
                    .simultaneousGesture(DragGesture().updating($dragging) { _, state, _ in state = true })
            }
        }
        // The box (or the reason there is none) is pinned to the bottom and rides above the keyboard.
        .safeAreaInset(edge: .bottom, spacing: 0) { footer }
        // An agent's show waits while he types or a card is current (the box reports its focus up).
        .onChange(of: FocusHold.holding(composerFocused: composerFocused, cardCurrent: currentCardId != nil),
                  initial: true) { _, holding in context.setHold(holding) }
        // Face ID that returns after the person left this screen signs nothing. This view registers its
        // own token and removes only that one, so another view's stale disappear cannot hide it.
        .onChange(of: shown, initial: true) { _, isShown in actions.setScreenShown(isShown, token: screenToken) }
        .onAppear { actions.setScreenShown(shown, token: screenToken) }
        .onDisappear { actions.removeScreen(token: screenToken) }
        // A popover, picker or dialog of this chat holds the automatic refresh after a gap.
        .onChange(of: covers.anyUp, initial: true) { _, up in store.holdAutoRefresh("chat-cover-\(screenToken)", up) }
        .onDisappear { store.holdAutoRefresh("chat-cover-\(screenToken)", false) }
        .onChange(of: hasOpenQuestion) { _, open in
            if open { context.noteArrival() }
        }
        .onChange(of: SessionSeenReporter.Inputs(sceneActive: scenePhase == .active,
                                                  coverUp: seenCoverUp || !shown,
                                                  contentLive: chat.phase == .live), initial: true) { _, seenInputs in
            seen.follow(store.sessionActivity, key: SessionKey(host: host, tag: tag))
            seen.inputs = seenInputs
        }
    }

    // MARK: - Footer

    @ViewBuilder
    private var footer: some View {
        let availability = actions.canSend
        let kind = QuietReconnect.footer(availability: availability, quiet: inputs.isReconnectingQuietly)
        if kind == .box {
            HostedChatComposer(actions: actions, draft: actions.composerDraft, host: host, hostEgress: hostEgress,
                               onFocusChange: { composerFocused = $0 })
        } else if kind == .suspendedBox {
            HostedChatComposer(actions: actions, draft: actions.composerDraft, host: host, hostEgress: hostEgress, suspended: true,
                               onFocusChange: { composerFocused = $0 })
        } else if let notice = ComposerNotice.text(for: availability, phase: chat.phase,
                                                   deviceName: actStore.deviceName, host: host,
                                                   actDisabledReason: actStore.actDisabledReason,
                                                   mismatch: actStore.alert == .keyMismatch,
                                                   primaryServesAct: actions.primaryServesAct) {
            footerText(notice)
        } else {
            // A View-tier device: no box, no Stop, no choices.
            footerText(ReasonPhrases.answerOn(host: host))
        }
    }

    private func footerText(_ text: String) -> some View {
        Text(text)
            .font(.caption)
            .foregroundStyle(.secondary)
            .multilineTextAlignment(.center)
            .frame(maxWidth: .infinity)
            .padding(.vertical, 8)
            .padding(.horizontal)
            .background(.bar)
    }

    // MARK: - Header

    private func header(_ context: FocusChatContext) -> some View {
        VStack(spacing: 6) {
            HStack(spacing: 8) {
                Text(host)
                    .font(.caption.weight(.semibold))
                    .padding(.horizontal, 8)
                    .padding(.vertical, 2)
                    .background(Capsule().fill(Color.secondary.opacity(0.18)))
                if !isStaysOnHost, !isNotCurrent,
                   let status = HostedChatStatus.statusText(state: chat.sessionState, turns: chat.turns,
                                                            hasPendingDecision: hasPendingDecision,
                                                            waitingStallHost: waitingStall ? host : nil,
                                                            hasOpenQuestion: hasOpenQuestion) {
                    statusLine(status, goToChat: context.goToChat)
                }
                Spacer(minLength: 0)
                if showsStop {
                    Button("Stop") { actions.stop(turnId: runningTurnId) }
                        .font(.caption.weight(.semibold))
                        .buttonStyle(.bordered)
                        .controlSize(.small)
                } else if let progress = stopStatus {
                    Text(progress).font(.caption).foregroundStyle(.secondary)
                }
            }
            if case .notCurrent(let reason) = chat.phase, isNotCurrent {
                banner(reason)
            }
        }
        .padding(.horizontal)
        .padding(.vertical, 6)
        .frame(maxWidth: .infinity)
        .background(.bar)
    }

    /// The status line. While it speaks of a prompt or a question waiting on him it is a 44 pt button
    /// that shows Chat; the screen never changes tab by itself.
    @ViewBuilder
    private func statusLine(_ status: String, goToChat: @escaping () -> Void) -> some View {
        let text = Text(status)
            .font(.caption)
            .foregroundStyle(.secondary)
            .accessibilityAddTraits(.updatesFrequently)
        if FocusHeaderLink.goesToChat(waitingStall: waitingStall, questionOpen: hasOpenQuestion) {
            Button(action: goToChat) {
                text.frame(minHeight: 44, alignment: .leading).contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .accessibilityHint("Shows the chat")
        } else {
            text
        }
    }

    private func banner(_ reason: HostedChatStore.NotCurrentReason) -> some View {
        HStack(alignment: .firstTextBaseline) {
            VStack(alignment: .leading, spacing: 2) {
                if let updated = chat.lastUpdated {
                    Text(HostedChatCopy.notCurrent(lastUpdated: updated)).font(.caption.weight(.semibold))
                }
                Text(reasonText(reason)).font(.caption)
            }
            Spacer(minLength: 0)
            if reason == .noAnswer || reason == .busy {
                Button("Try again") { chat.retry() }
                    .font(.caption.weight(.semibold))
                    .buttonStyle(.bordered)
            }
        }
        .accessibilityElement(children: .combine)
    }

    private func reasonText(_ reason: HostedChatStore.NotCurrentReason) -> String {
        switch reason {
        case .noConnection:    return HostedChatCopy.noConnection
        case .hostUnreachable: return HostedChatCopy.hostUnreachable(host)
        case .noAnswer:        return HostedChatCopy.noAnswer(host)
        case .busy:            return HostedChatCopy.busy(host)
        }
    }

    // MARK: - Body states

    private var isStaysOnHost: Bool {
        if case .staysOnHost = chat.phase { return true }
        return false
    }

    private func staysCard(_ kept: AttachKept?) -> some View {
        let lines = HostedChatCopy.heldLines(host, kept)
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

    // MARK: - Act state

    /// A tool-permission prompt waits on the host.
    private var waitingStall: Bool { chat.stalls.contains { $0.state == .waiting } }

    /// A question a device may answer is open.
    private var hasOpenQuestion: Bool {
        chat.questionStates.values.contains { $0 == .open(answerable: true) }
    }

    /// Stop shows only for a device that may send, and only while Claude is mid-turn.
    private var showsStop: Bool { actions.canSend == .ok && chat.sessionState == .midTurn }

    private var runningTurnId: String? { chat.turns.last(where: { !$0.isComplete })?.id }

    /// Where this device's last Stop stands, once the turn is no longer running.
    private var stopStatus: String? {
        guard let progress = actions.stopProgress else { return nil }
        switch progress.state {
        case .sending:               return ActCopy.sending
        case .stopped:               return HostedChatCopy.stoppedFrom(actStore.deviceName)
        case .failed(let reason):    return ActCopy.text(for: reason, host: host, device: actStore.deviceName)
        default:                     return nil
        }
    }

    private var questionContext: HostedQuestionContext {
        HostedQuestionContext(host: host, states: chat.questionStates, progress: actions.answerProgress,
                              canAnswer: actions.canSend == .ok,
                              inFlight: { actions.answerInFlight($0) },
                              unlocking: actions.isUnlocking,
                              answer: { actions.answer(question: $0, option: $1) })
    }

    /// Where each stall stands among the prompts this phone may answer (one pure function in the Kit).
    private var approvalPlaces: [String: ApprovalSequence.Place] {
        ApprovalSequence.places(stalls: chat.stalls, waitingCards: chat.waitingApprovalCards,
                                gate: chat.approvalsGate)
    }

    private var currentCardId: String? {
        ApprovalSequence.currentCardId(stalls: chat.stalls, waitingCards: chat.waitingApprovalCards,
                                       gate: chat.approvalsGate)
    }

    /// The card of a waiting prompt, shown in place of the stall when this device may answer it: the
    /// gate is open and it is the oldest card (several are shown one at a time, oldest first). A later
    /// card is NOT built here, so its text is not drawn and its read gate cannot start early.
    private func answerableCard(for stall: ApprovalStall,
                                place: ApprovalSequence.Place) -> (model: ApprovalCardModel, position: String?)? {
        guard case .current(let position, let count) = place,
              let card = chat.currentApprovalCard, card.stallId == stall.stallId else { return nil }
        return (ApprovalCardModel(card: card, gate: chat.approvalsGate, host: host),
                ApprovalSequence.positionLabel(position: position, of: count))
    }

    private func keptCard(for stall: ApprovalStall) -> ApprovalCardModel? {
        guard stall.state != .waiting, let card = chat.keptApprovalCard(forStall: stall.stallId),
              actions.keepsCard(cardId: card.cardId) else { return nil }
        return ApprovalCardModel(card: card, gate: chat.approvalsGate, host: host)
    }

    /// The newest message's id and the message count: enough to tell this phone's own send from a removal.
    private struct MessageEnd: Equatable {
        var lastId: String?
        var count: Int
    }

    private var messageEnd: MessageEnd {
        MessageEnd(lastId: actions.messages.last?.id, count: actions.messages.count)
    }

    private var transcriptTail: ConversationScroll.Tail {
        // Only the main agent's blocks count: a background agent's progress is not new content.
        // `contentVersion`: every publish of the turns is a change of the tail, so this one scroll follows
        // all of them (the store publishes at most once per `publishInterval`).
        ConversationScroll.Tail(turnCount: chat.turns.count, lastTurnId: chat.turns.last?.id,
                                lastTurnBlockCount: chat.layout.turns.last?.ownBlockCount ?? 0,
                                stallCount: chat.stalls.count, messageCount: actions.messages.count,
                                contentVersion: chat.turnsVersion)
    }

    /// One plain-value row per turn. The device name is read once (it is not free).
    private var turnRows: [HostedTurnRow] {
        let context = questionContext
        let deviceName = actStore.deviceName
        // Consecutive notices for one job collapse into the last one's card; the others keep their rows.
        let roles = NoticeRuns.roles(for: chat.layout.turns)
        return zip(chat.layout.turns, roles).map { laidOut, role in
            HostedTurnRow(laidOut: laidOut, host: host, context: context, actions: actions,
                          ownDeviceName: deviceName, focusReading: inputs.chatViewMode == .focus,
                          noticeRole: role)
        }
    }

    /// Dim and "Not current" lines: the phase is not current, except while the link comes back quietly
    /// from no connection (criterion 26a).
    private var isNotCurrent: Bool {
        guard case .notCurrent(let reason) = chat.phase else { return false }
        return QuietReconnect.showsNotCurrent(notCurrent: true, reasonIsNoConnection: reason == .noConnection,
                                              quiet: inputs.isReconnectingQuietly)
    }

    /// The one automatic scroll to the newest content: now, and once more on the next main-queue turn, after
    /// layout. The second pass is skipped while a finger is on the transcript.
    private func scrollToLatest(_ proxy: ScrollViewProxy) {
        proxy.scrollTo(Self.bottomID, anchor: .bottom)
        DispatchQueue.main.async {
            if !dragging { proxy.scrollTo(Self.bottomID, anchor: .bottom) }
        }
    }

    /// The content or the viewport moved: work out where the chat stands, follow or stop following, and
    /// recover from the blank state (scrolled past the end) unless a finger is down.
    private func refreshPlace(_ proxy: ScrollViewProxy) {
        let place = ConversationScroll.place(content: tracker.content, visible: visibleArea)
        let previous = tracker.place
        tracker.place = place
        seen.endOnScreen = SessionSeenRule.endOnScreen(place: place, content: tracker.content, visible: visibleArea)
        let follows = ConversationScroll.follows(place)
        if atBottom != follows { atBottom = follows }
        if place == .atEnd, previous != .atEnd { marker.reachedBottom() }
        if place == .pastEnd, dragging { return }
        let step = ConversationScroll.correction(for: place, done: tracker.corrections)
        tracker.corrections = step.done
        if step.scroll { scrollToLatest(proxy) }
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

    private func conversation(context: FocusChatContext) -> some View {
        let chatShown = context.shown
        return ScrollViewReader { proxy in
            ScrollView {
                VStack(alignment: .leading, spacing: 12) {
                    // Redrawn only when a turn, its questions, the mode or the device name changed.
                    TranscriptTurns(host: host, rows: turnRows)
                        .equatable()
                    ForEach(OutgoingRow.visible(actions.messages, turns: chat.turns,
                                                       deviceName: actStore.deviceName)) { message in
                        OutgoingMessageRow(message: message, actions: actions)
                    }
                    let places = approvalPlaces
                    ForEach(chat.stalls) { stall in
                        let place = places[stall.stallId] ?? .elsewhere
                        if let answerable = answerableCard(for: stall, place: place) {
                            ApprovalCardView(model: answerable.model, actions: actions, position: answerable.position)
                                .id(answerable.model.card.cardId)
                        } else if let card = keptCard(for: stall) {
                            // This phone's answer is out or accepted: the card stays, without buttons.
                            ApprovalCardView(model: card, actions: actions, readOnly: true)
                                .id(card.card.cardId)
                        } else {
                            ApprovalStallCard(stall: stall, host: host, gate: chat.approvalsGate, place: place)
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
            // Handed an EMPTY area while Chat is not the tab he sees (the inner call is the chat's own rule,
            // unchanged): a hidden card's end of text can never count as read.
            .environment(\.approvalVisibleArea,
                         FocusCardArea.area(ApprovalEndVisibility.cardArea(chat: visibleArea, latestButtonShown: !atBottom,
                                                                           coverUp: ChatCovers.coverUp(chat: covers.anyUp, app: appCoverUp)),
                                            chatShown: chatShown))
            .overlay(alignment: .bottomTrailing) {
                if !atBottom { latestButton(proxy) }
            }
            .sensoryFeedback(trigger: ChatFeedback.Snapshot(messages: actions.messages, stop: actions.stopProgress,
                                                            answers: actions.answerProgress)) { old, new in
                switch ChatFeedback.event(from: old, to: new) {
                case .success: return .success
                case .error: return .error
                case nil: return nil
                }
            }
            // The approval card's own haptics, apart from the chat's: a card that becomes the current
            // one (a light tick, once per card), and this phone's own answer's outcome.
            .sensoryFeedback(trigger: actions.approvalFeedbackSnapshot(
                currentCardId: currentCardId, seenCardIds: seenCardIds, appActive: scenePhase == .active && chatShown)) { old, new in
                switch ApprovalFeedback.event(from: old, to: new) {
                case .arrival: return .selection
                case .allowed: return .success
                case .denied:  return .impact(weight: .light)
                case .refused: return .error
                case nil:      return nil
                }
            }
            .onChange(of: currentCardId, initial: true) { _, id in
                if let id { seenCardIds.insert(id) }
            }
            .onChange(of: currentCardId) { old, new in
                if let new, new != old { context.noteArrival() }
            }
            .opacity(isNotCurrent ? 0.55 : 1)
            // This phone's own message was added: the chat follows, whatever the place was.
            .onChange(of: messageEnd) { old, new in
                // Keyed on the newest id: at the message cap an append is trimmed in the same call, so the count
                // does not grow. A removal or an in-place change (a retry) does not pin.
                guard ConversationScroll.pinsOnSend(oldLastId: old.lastId, newLastId: new.lastId,
                                                    oldCount: old.count, newCount: new.count) else { return }
                atBottom = true
                marker.reachedBottom()
                scrollToLatest(proxy)
            }
            // On return to the chat.
            .onAppear { if atBottom { scrollToLatest(proxy) } }
            .onChange(of: scenePhase) { _, phase in
                if phase == .active, atBottom { scrollToLatest(proxy) }
            }
            // The view mode was switched: the content height changes at once. Following: put the end back.
            // Scrolled up: no programmatic scroll (the scroll view keeps its offset).
            .onChange(of: inputs.chatViewMode) { _, _ in
                let ownSwitchFollowed = tracker.followedBeforeSwitch == true
                tracker.followedBeforeSwitch = nil
                if ownSwitchFollowed { atBottom = true; scrollToLatest(proxy) }
            }
            // The one automatic scroll for new content: once per published change, while following.
            .onChange(of: transcriptTail) { old, new in
                if ConversationScroll.showsDot(from: old, to: new, atBottom: atBottom) {
                    marker.contentArrived(atBottom: false)
                }
                if ConversationScroll.appended(from: old, to: new) { context.noteArrival() }
                if atBottom { scrollToLatest(proxy) }
            }
        }
    }
}

// MARK: - The turns

/// The top of the conversation and its turns, as plain values: it observes nothing. Drawn with
/// `.equatable()`, so the rows are built only when one of them changed, however often the chat redraws.
private struct TranscriptTurns: View, Equatable {
    let host: String
    let rows: [HostedTurnRow]

    static func == (lhs: TranscriptTurns, rhs: TranscriptTurns) -> Bool {
        lhs.host == rhs.host && lhs.rows == rhs.rows
    }

    var body: some View {
        // The conversation's own spacing, so the turns sit exactly as they did as its direct children.
        VStack(alignment: .leading, spacing: 12) {
            Text(HostedChatCopy.earlierOnHost(host))
                .font(.caption)
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, alignment: .center)
            ForEach(rows, id: \.laidOut.turn.id) { row in
                let _ = DiagProbe.render(.transcriptRows)
                row.equatable()
            }
        }
    }
}

/// One turn, as plain values. Drawn with `.equatable()`: a turn that did not change keeps its card when
/// another turn changes.
private struct HostedTurnRow: View, Equatable {
    let laidOut: HostedChatLayout.Turn
    let host: String
    /// The chat's question context. Its closures act through `actions` alone, so a context from an earlier
    /// draw acts exactly as a new one while `actions` is the same object; what the turn's cards show of it
    /// is `questions`.
    let context: HostedQuestionContext
    let actions: HostedChatActions
    /// The turn's own questions: what the comparison looks at instead of the context.
    let questions: HostedTurnQuestions
    let ownDeviceName: String
    /// The Focus reading (fold rows), or every item (All activity).
    let focusReading: Bool
    /// The turn's place in a run of Mother notices.
    let noticeRole: NoticeRuns.Role

    init(laidOut: HostedChatLayout.Turn, host: String, context: HostedQuestionContext, actions: HostedChatActions,
         ownDeviceName: String, focusReading: Bool, noticeRole: NoticeRuns.Role) {
        self.laidOut = laidOut
        self.host = host
        self.context = context
        self.actions = actions
        self.ownDeviceName = ownDeviceName
        self.focusReading = focusReading
        self.noticeRole = noticeRole
        questions = HostedTurnQuestions(keys: laidOut.questionKeys, states: context.states, progress: context.progress,
                                        canAnswer: context.canAnswer, unlocking: context.unlocking,
                                        inFlight: context.inFlight)
    }

    static func == (lhs: HostedTurnRow, rhs: HostedTurnRow) -> Bool {
        lhs.laidOut == rhs.laidOut && lhs.questions == rhs.questions && lhs.actions === rhs.actions
            && lhs.host == rhs.host && lhs.ownDeviceName == rhs.ownDeviceName && lhs.focusReading == rhs.focusReading
            && lhs.noticeRole == rhs.noticeRole
    }

    var body: some View {
        // A notice hidden in a run keeps its row (and id) and draws nothing.
        if noticeRole == .hidden {
            EmptyView()
        } else {
            TurnCard(turn: laidOut.turn, canAnswer: false, onAnswer: { _ in }, expandableTools: host,
                     hostedQuestions: context, ownDeviceName: ownDeviceName,
                     hostedItems: laidOut.items,
                     readingRows: focusReading ? laidOut.readingRows : nil,
                     noticeRole: noticeRole)
        }
    }
}
