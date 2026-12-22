#if !os(tvOS)
// Not compiled for tvOS: the Apple TV is read-only (no Secure Enclave key, no push, no state-changing sender).
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
// NostromoKit — TranscriptStore.swift
//
// @MainActor ObservableObject that owns a single attached focus's transcript.
// Sends SessionAttach on attach(tag:), ingests sessionTurns (snapshot) and
// sessionTurnDelta (live deltas), and sends SessionDetach on teardown.
// Phase 2: send(_ text:) emits ClientSessionSend; published state tracks
// SessionState updates from the daemon.

import Foundation
import Combine

/// The primary keeps this focus's conversation from the device: why, when the daemon says.
/// `kept` is nil for an older daemon's generic refusal or a reason a device is not told (a
/// built-in). Never shareable: the primary has no Share.
public struct TranscriptHeld: Equatable {
    public let kept: AttachKept?

    public init(kept: AttachKept?) {
        self.kept = kept
    }
}

@MainActor
public final class TranscriptStore: ObservableObject {

    // MARK: - Public state

    @Published public private(set) var turns: [DaemonTurn] = [] { didSet { turnsVersion &+= 1 } }

    /// The turns as the primary's transcript draws them (a subagent's blocks under its Agent call), built
    /// once per change of `turns`.
    public var layout: HostedChatLayout {
        if let cached = layoutCache, cached.version == turnsVersion { return cached.layout }
        let built = HostedChatLayout(turns: turns)
        layoutCache = (turnsVersion, built)
        return built
    }
    private var turnsVersion = 0
    private var layoutCache: (version: Int, layout: HostedChatLayout)?
    @Published public private(set) var state: SessionState = .idle
    /// Set when the primary refused (or ended) the attach; cleared by the next snapshot.
    @Published public private(set) var held: TranscriptHeld?
    /// Called with the tag when the primary refuses this focus (a typed refusal, or an older
    /// daemon's `requires_secure_connection`): the owner drops what it holds for the focus.
    public var onHeld: ((String) -> Void)?

    // MARK: - Dependencies

    private let client: any DaemonTransport
    private var tag: String?
    private var agentName: String = ""
    private var viewName: String = ""
    private var cancellable: AnyCancellable?
    /// How many live views are currently attached to this store (W6 —
    /// ios-curated-view-parity, D5). Normally 1. It briefly reaches 2 (or
    /// dips through 0) during a width-class change, when SwiftUI tears down
    /// one view hierarchy and builds another around the same session; see
    /// `attach`/`detach`.
    private var attachCount = 0
    /// An attach was sent and no snapshot has answered it yet: an older daemon's untagged
    /// `requires_secure_connection` error in this window is its refusal.
    private var awaitingSnapshot = false
    /// The current hold came from the focus leaving the primary's focus list, not from a refusal.
    private var heldFromAbsence = false

    /// Whether this transcript may send anything: the composer, answer buttons, Stop and New
    /// Session show only when it can. False over the WebSocket transport.
    public var canMutate: Bool { client.canMutate }

    // MARK: - Init

    public init(client: any DaemonTransport) {
        self.client = client
    }

    // MARK: - Attach / detach

    /// Attach to a session tag, storing agentName and viewName for re-spawn
    /// after new_session.
    ///
    /// Idempotent (W6, D5): re-attaching to the tag this store is already
    /// attached to is a no-op that keeps the transcript exactly as it is. It
    /// has to be, because a width-class change — rotating an iPad, dragging
    /// a multitasking divider — genuinely destroys and rebuilds the view
    /// hierarchy hosting the transcript, and the naive version of this
    /// method clears `turns` and re-requests the whole snapshot from the
    /// daemon. That is a visible reload: the transcript blanks, refills, and
    /// its autoscroll yanks the operator to the bottom of a conversation she
    /// was reading the middle of. The PRD's requirement is that a width-class
    /// change preserves every surface's scroll position and that NOTHING
    /// reloads; this, plus the store outliving the view (see
    /// `DaemonStore.transcriptStore(for:)`), is how that is true rather than
    /// hoped for.
    public func attach(tag: String, agentName: String, viewName: String) {
        self.agentName = agentName
        self.viewName = viewName

        if self.tag == tag, cancellable != nil {
            attachCount += 1
            // A held focus asks again when its view comes back: it may be shared now. The held
            // view stays until a snapshot answers.
            if held != nil {
                awaitingSnapshot = true
                client.send(ClientSessionAttach(tag: tag))
            }
            return
        }

        self.tag = tag
        turns = []
        held = nil
        heldFromAbsence = false
        attachCount = 1
        awaitingSnapshot = true
        cancellable = client.framePublisher
            .receive(on: RunLoop.main)
            .sink { [weak self] in self?.handle($0) }
        client.send(ClientSessionAttach(tag: tag))
    }

    /// Release one view's interest in this session.
    ///
    /// The real teardown is deferred by one main-actor hop so it survives a
    /// view-hierarchy rebuild, whose `onAppear`/`onDisappear` pair can fire
    /// in EITHER order: if the new view attaches first the count never
    /// reaches zero, and if the old view detaches first the deferred check
    /// finds the count back above zero and does nothing. Without the defer,
    /// one of those two orderings silently detaches the session the operator
    /// is still looking at.
    public func detach() {
        attachCount -= 1
        guard attachCount <= 0 else { return }
        Task { @MainActor [weak self] in
            guard let self, self.attachCount <= 0 else { return }
            self.tearDown()
        }
    }

    private func tearDown() {
        if let tag { client.send(ClientSessionDetach(tag: tag)) }
        cancellable?.cancel()
        cancellable = nil
        tag = nil
        attachCount = 0
        awaitingSnapshot = false
    }

    // MARK: - Message handling

    // MARK: - Send

    public func send(_ text: String) {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, let tag else { return }
        // Optimistic echo — real turn de-duped on arrival via id mismatch
        turns.append(DaemonTurn(id: "local-\(UUID().uuidString)",
                                userInput: trimmed, timestamp: nil,
                                blocks: [], isComplete: false))
        client.send(ClientSessionSend(tag: tag, text: trimmed, images: []))
    }

    // MARK: - Session lifecycle controls

    public func stop() {
        guard let tag else { return }
        client.send(ClientSessionControl(tag: tag, action: "stop"))
    }

    public func restart() {
        guard let tag else { return }
        client.send(ClientSessionControl(tag: tag, action: "restart"))
        // No re-spawn: daemon restarts child and re-attaches clients automatically
    }

    public func newSession() {
        guard let tag else { return }
        turns = []  // optimistic clear
        client.send(ClientSessionControl(tag: tag, action: "new_session"))
        // MUST re-spawn: new_session deregisters the tag (session_manager.rs:679-684).
        // cwd: nil → daemon defaults to $HOME (iOS never receives filesystem paths
        // via FocusMeta — cwd-awareness is intentionally out of scope on mobile).
        client.send(ClientSessionSpawn(tag: tag, agentName: agentName, viewName: viewName,
                                       cwd: nil, sessionId: nil, remoteControl: false))
        client.send(ClientSessionAttach(tag: tag))
    }

    // MARK: - Message handling

    private func handle(_ frame: HostedServerMsg) {
        switch frame.msg {
        case .sessionState(let t, let s) where t == tag:
            state = s
        case .sessionTurns(let t, let snapshot) where t == tag:
            turns = snapshot                         // replace full snapshot
            held = nil
            heldFromAbsence = false
            awaitingSnapshot = false
        case .sessionTurnDelta(let t, let delta) where t == tag && held == nil:
            apply(delta)                             // append / mutate
        case .sessionAttachRefused(let t, let reason, let kept) where t == tag && frame.host == nil:
            switch reason {
            case .staysOnHost, .unknown: hold(kept)
            case .busy, .resync:         break       // a satellite's; the primary never sends them
            }
        case .error(let message) where awaitingSnapshot && message.hasPrefix("requires_secure_connection"):
            hold(nil)                                // an older daemon's refusal: never a blank screen
        default:
            break
        }
    }

    /// The focus is no longer in the primary's focus list: show the held card with no reason, and
    /// remember the hold came from absence so `focusListed()` can ask again.
    public func focusLeftList() {
        hold(nil, refusal: false)
        heldFromAbsence = true
    }

    /// The focus is in the primary's focus list again. If it left the list while a view was attached,
    /// ask for it again; the held card stays until a snapshot answers.
    public func focusListed() {
        guard heldFromAbsence, attachCount > 0, let tag else { return }
        heldFromAbsence = false
        awaitingSnapshot = true
        client.send(ClientSessionAttach(tag: tag))
    }

    /// The focus is newly listed (it was not in the previous list). A hold that a refusal made while it
    /// was absent (an attach sent then, answered by a typed refusal, clears the absence mark) would
    /// otherwise never be asked about again: with a view attached and the store held, ask again.
    public func focusReturned() {
        guard held != nil, attachCount > 0, let tag else { return }
        heldFromAbsence = false
        awaitingSnapshot = true
        client.send(ClientSessionAttach(tag: tag))
    }

    /// The focus stays on the primary: nothing of it is kept here.
    private func hold(_ kept: AttachKept?, refusal: Bool = true) {
        turns = []
        awaitingSnapshot = false
        heldFromAbsence = false
        held = TranscriptHeld(kept: kept.map { AttachKept(reason: $0.reason, shareable: false) })
        if refusal, let tag { onHeld?(tag) }
    }

    /// The turn that now answers what the user sent replaces its optimistic echo: one echo per
    /// message (a merged turn answers each of its `userParts`), newest first. Nothing else ever
    /// removes an echo but a full snapshot.
    private func dropEchoes(answeredBy turn: DaemonTurn) {
        var wanted = (turn.userParts.count >= 2 ? turn.userParts : [turn.userInput])
            .map { $0.trimmingCharacters(in: .whitespacesAndNewlines) }
        for i in turns.indices.reversed() where turns[i].id.hasPrefix("local-") {
            let text = turns[i].userInput.trimmingCharacters(in: .whitespacesAndNewlines)
            if let j = wanted.firstIndex(of: text) {
                wanted.remove(at: j)
                turns.remove(at: i)
            }
        }
    }

    private func apply(_ delta: DaemonTurnDelta) {
        switch delta {
        case .turnStarted(let turn):
            // De-dup guard: if we attached to an already-running session the
            // snapshot may have already included this turn.
            if !turns.contains(where: { $0.id == turn.id }) {
                dropEchoes(answeredBy: turn)
                turns.append(turn)
            }
        case .blockAppended(let turnId, let block):
            if let i = turns.firstIndex(where: { $0.id == turnId }) {
                turns[i] = turns[i].appending(block)
            }
        case .turnCompleted(let turnId, _), .turnErrored(let turnId, _):
            if let i = turns.firstIndex(where: { $0.id == turnId }) {
                turns[i] = turns[i].completed()
            }
        case .note(let turnId, let block):
            // A note rides on the latest turn. With no turn yet there is nothing
            // to hang it on; the next `turn_started` carries it as a leading block.
            if let turnId, let i = turns.firstIndex(where: { $0.id == turnId }) {
                turns[i] = turns[i].appending(block)
            }
        }
    }
}
#endif
