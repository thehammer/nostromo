import Foundation
import Combine
import os
import NostromoKit

private let log = Logger(subsystem: "com.hammer.nostromo", category: "chat")

// MARK: - SessionHealth

// MARK: - TurnChange

/// A precise description of what just changed in `ChatSession.turns`.
///
/// `turns` remains the addressable model — virtualization needs random access by
/// index — but it is not what drives rendering. `ReplView` used to respond to
/// every published change by walking the *entire* turn array, so the cost of
/// painting one streamed token rose linearly with session length. Subscribers
/// use this instead and do O(changed) work, consulting `turns` only by index.
enum TurnChange {
    /// One turn was appended at `index`.
    case appended(index: Int)
    /// `addedCount` blocks were appended to the turn at `index`. Zero when a block already
    /// there changed in place (a quiet tool call finished).
    case updatedBlocks(index: Int, addedCount: Int)
    /// Turns from `replacedFrom` onward were replaced (attach reconcile).
    /// Everything before that index kept its identity and its rendered view.
    case spliced(replacedFrom: Int)
    /// The transcript was emptied. Every turn view must be released.
    case cleared
}

/// Observable health state of a daemon-hosted focus session.
///
/// Derivation rules (from daemon events):
///   `.sessionState(.crashed)`         → `.recovering`  (supervisor may be retrying)
///   `.sessionDown(.crashLoopGuard)`   → `.permanentlyDown(.crashLoopGuard)`  (alarm)
///   `.sessionDown(.staleId)`          → `.permanentlyDown(.staleId)`         (alarm)
///   `.sessionDown(.user)`             → `.healthy`     (benign user stop — clear indicator)
///   `.sessionState(.idle/.midTurn/…)` → `.healthy`     (recovery succeeded)
enum SessionHealth: Equatable {
    case healthy
    case recovering
    case permanentlyDown(DaemonStopReason)
}

/// Thin client over a **nostromod-hosted** persistent session for one focus.
///
/// The daemon owns the long-lived `claude --input-format stream-json` child,
/// parses the stream, maintains the canonical transcript, and broadcasts turn
/// deltas to every attached client (mirroring = daemon broadcast). This type:
///   - spawns/attaches the focus's session over IPC (idempotent),
///   - sends user input (`session_send` → the daemon writes the child's stdin),
///   - maps the daemon's `Turn`/`TurnBlock`/`TurnDelta` into the GUI's
///     `ChatTurn`/`TurnBlock` so `ReplView` renders unchanged.
///
/// Replaces the previous model of spawning a fresh `claude -p` per message.
/// Conversation persistence + session-id management now live in the daemon.
///
/// A `ChatSession` outlives nothing: it lives exactly as long as its entry in
/// `AppStore.sessionRegistry`, which in turn lives exactly as long as the
/// `Focus` it belongs to. When that focus is closed, `AppStore` calls
/// `detach()` on the way out — see `detach()`'s doc comment for why that's
/// necessary even though the registry entry is also being dropped.
class ChatSession: ObservableObject {

    let tag: String            // local IPC address for this focus's session
    let agentName: String      // passed to the daemon → claude `--agent`
    /// Updated on rename (see `AppStore.updateSessionLabel`); read at each spawn.
    var displayName: String    // `-n` / `--remote-control` name (phone-facing label)
    let workingDirectory: String?
    /// A no-codebase focus: with no folder to run in it must not start at all. `nil` would make the daemon
    /// run it in `$HOME`.
    let requiresWorkingDirectory: Bool

    /// The addressable transcript. Deliberately NOT `@Published`.
    ///
    /// `@Published` has no `_modify` accessor, so every in-place mutation goes
    /// get → mutate copy → set. That leaves the array buffer non-uniquely
    /// referenced, and each of the ~15 block appends per turn pays a full O(n)
    /// element copy — 5,000 struct copies with their retains and releases, per
    /// streamed block. Measured on the load harness: throughput collapsed to
    /// roughly one turn per second by turn 130, which is the same O(n²) shape
    /// this change exists to remove, just moved down a layer.
    ///
    /// Nothing observes `$turns` any more — `ReplView` renders from `changes`
    /// (see `TurnChange`) and reads `turns` by index. Re-adding `@Published`
    /// here, or any whole-array subscriber, reintroduces that cost.
    private(set) var turns: [ChatTurn] = []
    @Published private(set) var isRunning:      Bool          = false
    /// Who stopped this session from a device (from its "Stopped from <device>" note), for the toast when the
    /// Mac's own queued messages come back. The note and the returned messages travel different paths, and
    /// the returned frame is also sent when the Stop found nothing running, so the name is used once and only
    /// within `deviceStopNameWindow` of its note: otherwise the toast says "a device".
    private var lastStoppedFromDevice: (name: String, at: Date)?
    static let deviceStopNameWindow: TimeInterval = 5
    /// A seam for tests.
    var deviceStopClock: () -> Date = Date.init
    /// Derived from daemon health events. Drives the sidebar badge and pace-bars status strip.
    @Published private(set) var health:         SessionHealth = .healthy
    /// Fraction of the context window used (0–1), derived from the most recent
    /// turn's token-usage report. Nil until the first turn completes.
    /// Assumes a 200 k-token context window (claude-sonnet default).
    @Published private(set) var contextFraction: Double?      = nil

    private static let contextLimit: Double = 200_000

    /// When true, the health indicator is suppressed for the current `health` value.
    /// Cleared automatically on the next health *change* so the indicator re-appears.
    private(set) var isDismissed: Bool = false

    /// How many times `spawnAndAttach()` has run — once per `client.connected`
    /// false→true edge (see `init`). Exists so tests can observe the
    /// respawn-on-reconnect behavior `detach()` exists to stop (RC2); not
    /// otherwise consulted by production code.
    private(set) var attachCount = 0

    /// True once `detach()` has run. See `detach()`.
    private(set) var isDetached = false

    /// The health value to show in the UI. Returns `.healthy` when the indicator
    /// has been dismissed, so callers don't need to check `isDismissed` separately.
    var displayedHealth: SessionHealth { isDismissed ? .healthy : health }

    /// Incremental companion to `$turns`. See `TurnChange`.
    let changes = PassthroughSubject<TurnChange, Never>()

    /// The text of a model-switching note that just arrived live, after it was placed in
    /// the transcript. Not sent for notes that come with an attach snapshot. Each view of
    /// this session decides whether it is the focused transcript and so should announce it.
    let noteArrived = PassthroughSubject<String, Never>()

    /// Which daemon-side transcript lifetime the current `daemonId`s belong to.
    ///
    /// The daemon numbers turns `t0, t1, …` from a counter that lives on its
    /// `SessionTranscript`, and that struct is rebuilt from scratch whenever the
    /// daemon restarts. So the turn that was `t450` comes back as `t7`. Now that
    /// turns are *retained* across a reattach rather than replaced, an unscoped
    /// `daemonId` lookup would happily append a new epoch's blocks to an ancient
    /// turn that happens to share the id. Every delta lookup filters on this.
    private(set) var currentEpoch = 0

    /// The daemon's session id, as reported by `.sessionSpawned`. Used only to
    /// tell "different conversation" from "we were away too long" when an attach
    /// snapshot shares no common ground with what we retained.
    private(set) var currentSessionId: String?

    /// Skeleton/payload split for retained turns. See `TurnPayloadStore`.
    let payloadStore = TurnPayloadStore()

    private let client: NostromodClient

    /// The messages waiting behind the running turn, as the daemon's queue snapshots say (never an echo).
    let queue: SessionQueueModel

    /// A send the daemon refused because the sign-in queue is full: the composer that sent it gets its
    /// text and images back. Fires only for a send made in the last `refusalWindow` seconds.
    let sendRefused = PassthroughSubject<(text: String, images: [URL]), Never>()
    static let refusalWindow: TimeInterval = 3
    static let signInQueueFullMarker = "waiting_for_sign_in: queue full"
    private var lastSend: (text: String, images: [URL], at: Date)?
    /// The focus that sent last, in this process: an `error` frame names no session, so only that one claims it.
    private static var lastSenderTag: String?
    /// Idle-time echoes by `client_ref`: the daemon queued the message anyway, so its snapshot retires them.
    private var echoesByClientRef: [String: UUID] = [:]

    /// Whether the daemon's last `welcome` advertised `slash_commands_v1`.
    var daemonAdvertisesSlashCommands: Bool { client.daemonAdvertisesSlashCommands }

    /// What the daemon's last `welcome` advertised.
    var daemonFeatures: [String] { client.daemonFeatures }

    /// Emits when the daemon connection comes or goes (a `welcome` has just been handled on true), so
    /// a view that gates on an advertised capability can look again.
    var daemonConnectionChanges: AnyPublisher<Bool, Never> { client.connected.eraseToAnyPublisher() }

    private var cancellables = Set<AnyCancellable>()

    init(tag: String, agentName: String? = nil, displayName: String? = nil,
         workingDirectory: String? = nil, requiresWorkingDirectory: Bool = false, client: NostromodClient) {
        self.tag              = tag
        self.agentName        = agentName ?? tag
        self.displayName      = displayName ?? (agentName ?? tag)
        self.workingDirectory = workingDirectory
        self.requiresWorkingDirectory = requiresWorkingDirectory
        self.client           = client
        self.queue = SessionQueueModel(
            tag: tag,
            sendTakeBack: { [client] id, requestId in client.sendSessionQueueTakeBack(tag: tag, id: id, requestId: requestId) },
            sendRemove: { [client] id, requestId in client.sendSessionQueueRemove(tag: tag, id: id, requestId: requestId) })
        log.info("ChatSession[\(tag, privacy: .public)] init (daemon-hosted)")

        client.messages
            .receive(on: DispatchQueue.main)
            .sink { [weak self] in self?.handle($0) }
            .store(in: &cancellables)

        // Spawn/attach exactly once per connection. `connected` replays its
        // current value, so a session created while already connected fires
        // immediately; a reconnect (incl. daemon restart) flips false→true and
        // re-issues. This replaces the old init+welcome pair that double-attached
        // (which double-rendered every turn).
        client.connected
            .receive(on: DispatchQueue.main)
            .sink { [weak self] isConnected in
                guard let self, isConnected else { return }
                // No queue on this daemon (a downgrade): no snapshot will ever replace the old chips.
                if !self.client.daemonAdvertisesSessionQueue { self.queue.reset() }
                self.spawnAndAttach()
            }
            .store(in: &cancellables)
    }

    /// Spawn (or resume) this focus's session and attach for turn deltas.
    /// Both calls are idempotent daemon-side, so re-issuing on reconnect is safe.
    private func spawnAndAttach() {
        if requiresWorkingDirectory && workingDirectory == nil {
            log.error("ChatSession[\(self.tag, privacy: .public)] not started: no-codebase focus without a folder")
            return
        }
        attachCount += 1
        // remoteControl: false. EMPIRICAL FINDING (2026-05-31): `--remote-control`
        // is INERT in `--input-format stream-json`/`--print` mode — it's accepted
        // but never registers a session with Anthropic's relay (claude's own
        // --debug-file shows zero remote-control activity), so the focus never
        // appears in the Claude mobile/web app. Native phone control requires an
        // INTERACTIVE session, which is incompatible with the structured stream-json
        // rendering this GUI needs. Enabling it only spawned dead relay connections.
        // The `displayName` is still threaded as the `-n` label (and is the relay
        // name if/when we ever drive a focus in interactive mode). See the PRD's
        // "Remote control — disproven" note for the path forward (our own client).
        client.sessionSpawn(tag: tag, agentName: agentName, viewName: displayName,
                            cwd: workingDirectory, sessionId: nil, remoteControl: false,
                            noCodebase: requiresWorkingDirectory)
        client.sessionAttach(tag: tag)
        // On every attach (a reconnect included): the daemon keeps watchers per connection.
        client.sessionQueueWatch(tag: tag)
    }

    /// Clear the local display and start a fresh daemon session (new claude
    /// session id on the next message).
    func newSession() {
        // Counted and reported. A transcript that empties itself is the single
        // most alarming thing this pane can do, and working out *why* after the
        // fact — from a diagnostics stream that only recorded the turn count
        // going 57 -> 2 — is not something to do twice.
        transcriptClears += 1
        log.info("ChatSession[\(self.tag, privacy: .public)] newSession — transcript cleared (clears=\(self.transcriptClears))")
        turns = []
        payloadStore.clear()
        currentSessionId = nil
        currentEpoch += 1
        changes.send(.cleared)
        contextFraction = nil
        // The daemon's `new_session` stops the child, drops the session from its
        // registry, and clears the stored id ("next spawn is fresh"). If we don't
        // re-spawn, the tag becomes unknown and every subsequent send fails with
        // "unknown session tag". So immediately spawn+attach a fresh session
        // (sessionSpawn with id=nil → new uuid since the id was just cleared).
        client.sessionControl(tag: tag, action: "new_session")
        spawnAndAttach()
        log.info("ChatSession[\(self.tag, privacy: .public)] new_session requested — respawned")
    }

    // MARK: - Interrupt

    /// Interrupt the turn that is running right now (the Stop button). The daemon
    /// stops the turn but keeps the session alive, and drops anything queued
    /// behind it. `isRunning` is not touched here: the daemon's `SessionState`
    /// reconciles it once the turn actually ends.
    ///
    /// `requester` is the composer that pressed Stop: the daemon hands the typed messages it dropped
    /// back to this connection, and only that composer puts them back (see `SessionQueueModel.returned`).
    func interrupt(requester: ObjectIdentifier? = nil) {
        guard isRunning else { return }
        if let requester { queue.noteStop(requester: requester) }
        client.sessionInterrupt(tag: tag)
    }

    // MARK: - Send

    /// Message text sent when the user attaches images and types nothing.
    static let imageOnlyText = "(image attached)"

    func send(_ text: String, images: [URL] = []) {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return }
        if client.daemonAdvertisesSessionQueue {
            sendThroughQueue(trimmed, images: images)
            return
        }
        isRunning = true   // optimistic; SessionState(mid_turn) reconciles
        // Optimistic echo: show the user's message instantly instead of waiting
        // for the daemon to parse + replay it back over IPC (that round-trip is
        // what felt laggy). The local turn has no daemonId; apply(.turnStarted)
        // adopts it when the daemon's matching turn arrives (dedupe by text), so
        // subsequent block deltas attach to it.
        var echo = ChatTurn(userInput: trimmed, timestamp: Date(), epoch: currentEpoch)
        echo.imageURLs = images
        // A typed slash command is not yet known to be a local command (a record) or a prompt-type one
        // (a bubble): the echo is one muted line until the daemon's turn says which. Only a daemon that
        // speaks `slash_commands_v1` makes that turn; an older one keeps today's bubble.
        echo.pendingCommand = images.isEmpty && Self.isTypedSlashCommand(trimmed)
            && client.daemonAdvertisesSlashCommands
        turns.append(echo)
        changes.send(.appended(index: turns.count - 1))
        let written = client.sessionSend(tag: tag, text: trimmed, imagePaths: images.map { $0.path })
        if !written { endPendingCommands(echoId: echo.id, as: .notSent) }
        FocusStore.shared.clearResumed(tag: tag)
    }

    /// `send` against a daemon with `session_queue_v1`. A message sent while the agent is busy is queued by
    /// the daemon and shown as a chip from its snapshot: it is not a transcript bubble until delivered, so
    /// it gets no echo. An idle send keeps the echo; if the daemon queues it anyway (its `client_ref` shows
    /// in a snapshot), `retireEchoes` removes the echo.
    private func sendThroughQueue(_ trimmed: String, images: [URL]) {
        let clientRef = UUID().uuidString
        if !isRunning {
            var echo = ChatTurn(userInput: trimmed, timestamp: Date(), epoch: currentEpoch)
            echo.imageURLs = images
            echo.pendingCommand = images.isEmpty && Self.isTypedSlashCommand(trimmed)
                && client.daemonAdvertisesSlashCommands
            turns.append(echo)
            echoesByClientRef[clientRef] = echo.id
            changes.send(.appended(index: turns.count - 1))
        }
        isRunning = true
        lastSend = (trimmed, images, Date())
        Self.lastSenderTag = tag
        let written = client.sessionSend(tag: tag, text: trimmed, imagePaths: images.map { $0.path }, clientRef: clientRef)
        if !written, let echoId = echoesByClientRef[clientRef] { endPendingCommands(echoId: echoId, as: .notSent) }
        FocusStore.shared.clearResumed(tag: tag)
    }

    /// Give the pending command echoes that are still waiting an end state: only `echoId` when it is
    /// given (its own send failed), every one otherwise (the session ended with them unanswered).
    private func endPendingCommands(echoId: UUID? = nil, as end: ChatTurn.PendingCommandEnd) {
        for i in turns.indices where turns[i].isPendingCommandEcho && turns[i].pendingCommandEnd == nil
            && (echoId == nil || turns[i].id == echoId) {
            turns[i].pendingCommandEnd = end
            changes.send(.spliced(replacedFrom: i))
        }
    }

    /// Remove the idle echoes the daemon queued after all, so the message is a chip and then one bubble.
    private func retireEchoes(queuedRefs: Set<String>) {
        for ref in queuedRefs {
            guard let echoId = echoesByClientRef.removeValue(forKey: ref),
                  let i = turns.firstIndex(where: { $0.id == echoId }),
                  turns[i].daemonId == nil else { continue }
            removeLocalTurn(at: i)
        }
    }

    /// A turn that answers several messages the daemon merged into one frame. Each message may
    /// have an unbound local echo (the idle-echo race: a coalesced snapshot never showed it as
    /// queued, so it was not retired). Remove the echo of each part, at most one per part, newest
    /// first, then show the merged turn. The turn is never adopted into an echo: its text is
    /// not any one message's.
    private func applyMergedTurnStarted(_ turn: DaemonTurn) {
        let searchFloor = max(0, turns.count - TurnReconciler.echoAdoptionWindow)
        var wanted = turn.userParts
        var removed: [Int] = []
        for i in stride(from: turns.count - 1, through: searchFloor, by: -1) {
            guard turns[i].daemonId == nil, turns[i].marker == nil, !turns[i].pendingCommand,
                  let j = wanted.firstIndex(of: turns[i].userInput) else { continue }
            wanted.remove(at: j)
            removed.append(i)
        }
        for i in removed {   // newest first: earlier indices stay valid
            payloadStore.drop(turns[i].id)
            turns.remove(at: i)
        }
        var mapped = Self.mapTurn(turn, epoch: currentEpoch)
        dropLeadingNotesShownStandalone(from: &mapped)
        turns.append(mapped)
        if let first = removed.last {
            changes.send(.spliced(replacedFrom: first))
        } else {
            changes.send(.appended(index: turns.count - 1))
        }
        enforceRetentionCap()
        compactColdTurns()
    }

    private func removeLocalTurn(at i: Int) {
        payloadStore.drop(turns[i].id)
        turns.remove(at: i)
        changes.send(.spliced(replacedFrom: i))
    }

    /// The daemon refused a send for a full sign-in queue. Only the send just made is meant: the
    /// refusal frame names no session.
    private func handleSendRefusal(_ message: String) {
        guard message.contains(Self.signInQueueFullMarker), Self.lastSenderTag == tag,
              let sent = lastSend,
              Date().timeIntervalSince(sent.at) <= Self.refusalWindow else { return }
        lastSend = nil
        if let i = turns.lastIndex(where: { $0.daemonId == nil && $0.marker == nil && $0.userInput == sent.text }) {
            removeLocalTurn(at: i)
        }
        sendRefused.send((sent.text, sent.images))
    }

    /// Text that starts with a slash command: `/` and a name with no `/` or whitespace, then whitespace
    /// or the end (`/context`, `/model haiku`; not `/usr/bin/env` or `//`).
    static func isTypedSlashCommand(_ text: String) -> Bool {
        let t = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard t.first == "/" else { return false }
        let name = t.dropFirst().prefix { !$0.isWhitespace }
        return !name.isEmpty && !name.contains("/")
    }

    // MARK: - Recovery

    /// Request a daemon-side restart of this session (resumes with the same
    /// session id). The health indicator clears naturally when the daemon
    /// broadcasts `SessionState::Idle` after the new child is ready.
    func restart() {
        client.sessionControl(tag: tag, action: "restart")
        log.info("ChatSession[\(self.tag, privacy: .public)] restart requested")
    }

    /// Stop responding to the daemon for good. Called when this session's
    /// focus is removed, which is the one point at which its transcript
    /// becomes permanently unreachable through the UI (a dynamic focus's tag
    /// embeds its UUID — `Focus.sessionTag` — so a re-created focus gets a
    /// different tag; built-in focuses can never be removed at all).
    ///
    /// Cancelling `cancellables` is the point: `init` subscribes to both
    /// `client.messages` and `client.connected` on that same set, and the
    /// `client.connected` subscription re-issues `session_spawn` on every
    /// reconnect (see `spawnAndAttach()`). A retained session for a closed
    /// focus that was never detached **respawns its agent** every time the
    /// daemon restarts — that's the bug this exists to close, independently
    /// of whether anything still holds a reference to this object. Cancelling
    /// `client.messages` too is a side effect of sharing the one set, and a
    /// welcome one: a detached session has no reason to keep reacting to
    /// daemon traffic either.
    ///
    /// Idempotent, and deliberately a pure client-side unsubscribe — no
    /// `client.*` call in this body. Whether the daemon-side agent itself
    /// should stop when a tab closes is a product decision this method does
    /// not make.
    func detach() {
        cancellables.removeAll()
        isDetached = true
    }

    /// Suppress the health indicator for the current health value. The
    /// suppression lifts automatically on the next health state change.
    func dismissHealth() {
        isDismissed = true
        // Notify observers (the badge and pace-bars strip observe isDismissed
        // indirectly via AppStore which re-publishes on every health update).
        objectWillChange.send()
    }

    // MARK: - Inbound (daemon broadcast)

    private func handle(_ msg: ServerMsg) {
        switch msg {
        case .sessionSpawned(let t, let sessionId) where t == tag:
            // The daemon sends this on every idempotent re-spawn, so it lands
            // before the attach snapshot on the same connection — which is what
            // lets the reconciler tell a different conversation apart from a
            // long absence.
            if let sessionId { currentSessionId = sessionId }

        case .sessionTurns(let t, let daemonTurns) where t == tag:
            adoptSnapshot(daemonTurns)

        case .sessionTurnDelta(let t, let delta) where t == tag:
            apply(delta)

        case .sessionQueue(let wire) where wire.tag == tag:
            let applied = queue.apply(wire)
            guard applied.applied else { break }
            retireEchoes(queuedRefs: queue.clientRefs)
            if applied.lostTyped > 0 {
                turns.append(.marker(.queuedNotSent(count: applied.lostTyped)))
                changes.send(.appended(index: turns.count - 1))
            }

        case .sessionQueueResult(let wire) where wire.tag == tag:
            queue.handle(wire)

        case .sessionQueueReturned(let wire) where wire.tag == tag:
            queue.handle(wire, deviceName: takeStoppedFromDevice(for: wire))

        case .error(let message):
            handleSendRefusal(message)

        case .sessionTurnOrigin(let t, let turnId, let origin) where t == tag:
            applyOrigin(origin, toDaemonTurn: turnId)

        case .sessionState(let t, let state) where t == tag:
            isRunning = (state == .midTurn || state == .awaitingPermission)
            switch state {
            case .idle, .midTurn, .awaitingPermission:
                updateHealth(.healthy)   // recovery succeeded — clear indicator
            case .crashed:
                updateHealth(.recovering)
            }

        case .sessionExited(let t, _) where t == tag:
            isRunning = false
            endPendingCommands(as: .noAnswer)

        case .sessionDown(let t, let reason) where t == tag:
            isRunning = false
            endPendingCommands(as: .noAnswer)
            if reason == .user {
                // Benign user-requested stop — clear any indicator.
                updateHealth(.healthy)
            } else {
                // CrashLoopGuard or StaleId → alarm.
                updateHealth(.permanentlyDown(reason))
            }

        default:
            break
        }
    }

    /// Update health and clear the dismissed flag if the value changed.
    private func updateHealth(_ newHealth: SessionHealth) {
        if newHealth != health {
            isDismissed = false
        }
        health = newHealth
    }

    // MARK: - Attach snapshot

    /// Splice an attach snapshot into what we already hold, rather than
    /// replacing it. See `TurnReconciler` for the full rationale.
    private func adoptSnapshot(_ daemonTurns: [DaemonTurn]) {
        currentEpoch += 1
        let sessionIdChanged = lastReconciledSessionId != nil
            && currentSessionId != nil
            && lastReconciledSessionId != currentSessionId
        lastReconciledSessionId = currentSessionId

        let snapshot = daemonTurns.map { Self.mapTurn($0, epoch: currentEpoch) }

        // A note shown on its own (the session had no turn yet) is replaced by the snapshot's
        // copy, which the daemon carries as the first turn's leading block. Leaving the marker
        // among the retained turns would also hand the reconciler a turn that can never match,
        // and a snapshot with no overlap then reads as "turns may be missing".
        var retained = turns
        var firstStrippedNote: Int?
        if !snapshot.isEmpty {
            firstStrippedNote = retained.firstIndex(where: Self.isNoteMarker)
            retained.removeAll(where: Self.isNoteMarker)
        }
        let outcome  = TurnReconciler.reconcile(retained: retained,
                                                snapshot: snapshot,
                                                sessionIdChanged: sessionIdChanged)

        if outcome.didReplaceAll {
            transcriptClears += 1
            payloadStore.clear()
        } else {
            // Turns the splice dropped (a replaced tail) release their payloads.
            let survivors = Set(outcome.turns.map { $0.id })
            for turn in turns where !survivors.contains(turn.id) {
                payloadStore.drop(turn.id)
            }
            // Overlapping turns keep their id but take the snapshot's content, so
            // any blob still held under that id describes the *previous* view of
            // the turn. Decoding it into the new block shape either fails (and
            // reports unavailable) or, worse, lines up and renders stale content
            // as current with nothing saying so. Forget them; they are hot again.
            for turn in outcome.turns[min(outcome.replacedFrom, outcome.turns.count)...] {
                payloadStore.forget(turn.id)
            }
        }

        turns = outcome.turns
        enforceRetentionCap()
        // Heal on the spot. This splice is *the* event that used to strand turns:
        // it can insert a gap marker and replace a tail in one step, moving the
        // hot-window boundary past turns the old single-index check would then
        // never look at again. Waiting for the next live turn is not good enough
        // — a session can reconnect and go quiet.
        compactColdTurns()
        // `.cleared` means "release every turn view and re-sync from `turns`",
        // so it covers the replacement snapshot too.
        changes.send(outcome.didReplaceAll
            ? .cleared
            : .spliced(replacedFrom: min(outcome.replacedFrom, firstStrippedNote ?? .max)))
        log.info("""
            ChatSession[\(self.tag, privacy: .public)] attach reconcile: \
            epoch=\(self.currentEpoch) snapshot=\(snapshot.count) overlap=\(outcome.overlap) \
            retained=\(self.turns.count) gap=\(outcome.insertedGapMarker) replaced=\(outcome.didReplaceAll)
            """)
    }

    /// The session id in force the last time a snapshot was reconciled. Compared
    /// against `currentSessionId` to detect a genuinely different conversation.
    private var lastReconciledSessionId: String?

    // MARK: - Live deltas

    /// Index of the turn a delta addresses, scoped to the current epoch.
    ///
    /// The epoch filter is what stops a re-issued `t7` from landing on the
    /// `t7` of a previous daemon lifetime, five hundred turns back.
    private func index(ofDaemonId turnId: String) -> Int? {
        turns.lastIndex { $0.daemonId == turnId && $0.epoch == currentEpoch }
    }

    /// A background wake merged another event into an open wake turn. Only a turn that already has a
    /// `task_wake` origin takes it, and only a `task_wake` one: a frame can never turn a bubble into a
    /// marker or change a terminal or Mother origin. Identity (text, timestamp) and blocks stay as
    /// they are; the turn view is rebuilt so the marker reads the new count at the same fixed height.
    /// A frame that changes nothing, or that holds fewer events than the marker already counts (a merge
    /// only adds), is dropped.
    private func applyOrigin(_ origin: TurnOriginWire, toDaemonTurn turnId: String) {
        let sameKind: Bool
        switch origin {
        case .taskWake: sameKind = true
        case .peerMessage: sameKind = true
        default: sameKind = false
        }
        guard sameKind,
              let i = index(ofDaemonId: turnId),
              let current = turns[i].origin,
              Self.isMerge(of: origin, into: current),
              current != origin,
              Self.wakeEventCount(origin) >= Self.wakeEventCount(current) else { return }
        turns[i].origin = origin
        changes.send(.spliced(replacedFrom: i))
    }

    /// Both origins are the same merging kind (a wake into a wake, a peer message into a peer message).
    private static func isMerge(of origin: TurnOriginWire, into current: TurnOriginWire) -> Bool {
        switch (origin, current) {
        case (.taskWake, .taskWake), (.peerMessage, .peerMessage): return true
        default: return false
        }
    }

    private static func wakeEventCount(_ origin: TurnOriginWire) -> Int {
        switch origin {
        case .peerMessage(let items, let omitted): return items.count + omitted
        default: return origin.taskWakeItems.count + origin.taskWakeOmitted
        }
    }

    private func apply(_ delta: DaemonTurnDelta) {
        switch delta {
        case .turnStarted(let turn):
            // Reconcile with an optimistic local echo (same text, not yet bound
            // to a daemon id). If none (e.g. a phone-originated message), append.
            //
            // Bounded to the newest few turns: an unbounded search would let an
            // identical message sent an hour ago ("yes", "continue") swallow
            // this turn and strand every subsequent block delta.
            //
            // A turn the CLI injected (a peer's message, a skill) never adopts an
            // echo: its `userInput` is the daemon's stand-in line, and a human
            // message that happens to read the same is still the human's.
            //
            // Nor does a turn a device sent (`sentFrom`): the echo is the operator's own
            // typing, and adopting it would drop the "from <device>" label (and leave the
            // operator's own turn, arriving next, as a second plain bubble).
            if turn.userParts.count >= 2 {
                applyMergedTurnStarted(turn)
                break
            }
            let searchFloor = max(0, turns.count - TurnReconciler.echoAdoptionWindow)
            let injected: Bool = {
                if turn.sentFrom != nil { return true }
                switch turn.origin {
                case .peerMessage?, .injectedContext?: return true
                default: return false
                }
            }()
            // (A `.localCommand` turn is the opposite: it adopts the command's echo by its text.)
            let echoIndex = injected ? nil : turns[searchFloor...].lastIndex {
                $0.daemonId == nil && $0.marker == nil && $0.userInput == turn.userInput
            }
            if let i = echoIndex {
                // A pending command echo becomes what the daemon says it was: a local command's record
                // (the origin is taken over) or, for a prompt-type command, the ordinary bubble.
                let wasPendingCommand = turns[i].pendingCommand
                var rebuild = false
                if wasPendingCommand {
                    turns[i].pendingCommand = false
                    turns[i].pendingCommandEnd = nil
                    rebuild = true
                }
                if case .localCommand? = turn.origin {
                    turns[i].origin = turn.origin
                    rebuild = true
                }
                turns[i].daemonId   = turn.id
                turns[i].epoch      = currentEpoch
                turns[i].isComplete = turn.isComplete
                // Adopt the record's own timestamp. The optimistic echo stamped
                // itself with `Date()`, which is not the value the daemon will
                // report for this turn on a later reattach — leaving it would
                // make the turn unmatchable and duplicate it on reconnect.
                turns[i].timestampRaw = turn.timestamp
                if let parsed = turn.timestamp.flatMap({ Self.iso.date(from: $0) }) {
                    turns[i].timestamp = parsed
                }
                if !turn.blocks.isEmpty {
                    var adopted = turns[i]
                    (adopted.blocks, adopted.subagentTextParents) = Self.mapBlocks(turn.blocks)
                    dropLeadingNotesShownStandalone(from: &adopted)
                    turns[i].blocks = adopted.blocks
                    turns[i].subagentTextParents = adopted.subagentTextParents
                    if !rebuild { changes.send(.updatedBlocks(index: i, addedCount: turns[i].blocks.count)) }
                }
                // The turn's user slot changes kind (marker to record or bubble): rebuild its view.
                if rebuild { changes.send(.spliced(replacedFrom: i)) }
            } else {
                var mapped = Self.mapTurn(turn, epoch: currentEpoch)
                dropLeadingNotesShownStandalone(from: &mapped)
                turns.append(mapped)
                changes.send(.appended(index: turns.count - 1))
            }
            // Cap first, then compact. Compacting turns that are about to be
            // dropped is wasted compression work on the main thread's behalf.
            enforceRetentionCap()
            compactColdTurns()

        case .blockAppended(let turnId, let block):
            if let i = index(ofDaemonId: turnId) {
                // An empty successful result folds into its call instead of appending a
                // block. That still changes the turn (the call is finished: a live tool
                // group's "N done" and time), so it is announced with nothing added.
                switch Self.append(block, to: &turns[i]) {
                case .appended:     changes.send(.updatedBlocks(index: i, addedCount: 1))
                case .finishedCall: changes.send(.updatedBlocks(index: i, addedCount: 0))
                case .dropped:      break
                }
            }

        case .turnCompleted(let turnId, let summary, let contextTokens):
            if let i = index(ofDaemonId: turnId) {
                turns[i].blocks.append(.resultSummary(ResultSummaryData(
                    durationMs: summary.durationMs,
                    costUSD:    summary.costUsd,
                    isError:    summary.isError,
                    interrupted: summary.interrupted ?? false)))
                turns[i].isComplete = true
                changes.send(.updatedBlocks(index: i, addedCount: 1))
            }
            if let ct = contextTokens, ct > 0 {
                contextFraction = min(1.0, Double(ct) / Self.contextLimit)
            }

        case .turnErrored(let turnId, let message):
            if let i = index(ofDaemonId: turnId) {
                turns[i].blocks.append(.errorMessage(message))
                turns[i].isComplete = true
                changes.send(.updatedBlocks(index: i, addedCount: 1))
            }

        case .note(let turnId, let block):
            guard case .note(let kind, let text, _) = block else { return }
            if kind == ActNoteKind.stoppedFromDevice {
                lastStoppedFromDevice = Self.deviceName(inStopNote: text).map { ($0, deviceStopClock()) }
            }
            if let turnId {
                // A turn this client does not hold (the attach snapshot has not landed yet):
                // dropped, because that snapshot carries the note from the daemon's ledger.
                guard let i = index(ofDaemonId: turnId) else { return }
                turns[i].blocks.append(.note(text))
                changes.send(.updatedBlocks(index: i, addedCount: 1))
            } else {
                // No turn yet: show the note on its own. The daemon repeats it as a leading
                // block of the first turn, which `dropLeadingNotesShownStandalone` absorbs.
                turns.append(.marker(.note(text)))
                changes.send(.appended(index: turns.count - 1))
            }
            noteArrived.send(text)
        }
    }

    /// The device named by the "Stopped from" note that arrived with this Stop, if any. Used once: a later
    /// returned-messages frame (a Stop that found nothing, a held frame replayed later) never borrows it.
    private func takeStoppedFromDevice(for wire: SessionQueueReturnedWire) -> String? {
        let noted = lastStoppedFromDevice
        lastStoppedFromDevice = nil
        guard wire.reason == "stopped_from_device", let noted,
              deviceStopClock().timeIntervalSince(noted.at) <= Self.deviceStopNameWindow else { return nil }
        return noted.name
    }

    private static func isNoteMarker(_ turn: ChatTurn) -> Bool {
        if case .note? = turn.marker { return true }
        return false
    }

    /// A note that arrived before any turn exists is shown as its own marker, and the
    /// daemon then also leads the first turn's blocks with it. Drop that copy from `turn`
    /// (once per marker) so the note reads once.
    private func dropLeadingNotesShownStandalone(from turn: inout ChatTurn) {
        var shown = turns.compactMap { t -> String? in
            if case .note(let text)? = t.marker { return text }
            return nil
        }
        guard !shown.isEmpty else { return }
        var leading = 0
        for block in turn.blocks {
            guard case .note(let text) = block, let at = shown.firstIndex(of: text) else { break }
            shown.remove(at: at)
            leading += 1
        }
        turn.removeLeadingBlocks(leading)
    }

    // MARK: - Retention

    /// Hand every turn that has fallen out of the hot window to the payload store.
    ///
    /// This used to check exactly one computed index (`turns.count - 1 - hotWindow`)
    /// on each appended turn. Any event that changed the list length by more than
    /// one moved the boundary past turns that were then never examined again: a
    /// reconnect's snapshot splice (up to 30 turns), the `historyUnavailable` marker
    /// insert (shifts every index by one *and* makes the old guard reject), an
    /// incomplete turn sitting at that index. Those turns kept their full payload
    /// for the life of the session, with no signal — roughly 29 turns and ~1 MB per
    /// reconnect, against a 20 MB/1,000-turn criterion with ~20% margin.
    ///
    /// A sweep is both simpler than the arithmetic and self-healing: after any
    /// splice, marker insert or retention drop it re-examines everything below the
    /// boundary, and it picks up turns that were skipped earlier because they were
    /// incomplete or pinned by a materialized view.
    ///
    /// Deliberately no resume cursor and no index arithmetic. At the 10,000-turn
    /// retention cap the sweep is ≤9,800 iterations of two optional checks and a
    /// `Bool` per appended turn — sub-millisecond, against turns that arrive
    /// seconds apart. Clever index arithmetic is precisely what produced this bug.
    private func compactColdTurns() {
        let boundary = turns.count - TurnPayloadStore.hotWindow
        guard boundary > 0 else { return }
        var batch: [ChatTurn] = []
        for i in 0 ..< boundary
        where turns[i].truncatedLengths == nil && turns[i].marker == nil && turns[i].isComplete {
            batch.append(turns[i])
        }
        guard !batch.isEmpty else { return }
        // `compactBatch`, not per-turn `compact`: a splice can strand ~30 turns at
        // once, and this is the same one-background-hop pattern
        // `shedRetainedContent()` uses. The store already filters pinned, dropped,
        // in-flight and already-compacted turns, so re-offering one is harmless.
        //
        // That last clause used to be false: `compactBatch` read the in-flight
        // set but never wrote it, so this sweep — which runs on every
        // `.turnStarted` — re-encoded and re-compressed turns a prior sweep had
        // not finished, on the main thread. It is true now, and it is what makes
        // calling this unconditionally cheap. Do not weaken that registration.
        payloadStore.compactBatch(batch) { [weak self] skeletons in
            self?.applySkeletons(skeletons)
        }
    }

    /// Swap compacted skeletons back into `turns`, matching on turn id.
    ///
    /// Extracted because `compactColdTurns` and `shedRetainedContent` each carried
    /// their own copy of this block, identical but for the name of the local
    /// dictionary. Two copies of an index-rebuild-then-overwrite loop is two
    /// places for the next off-by-one to live.
    ///
    /// Matching on id and not on position is the point: compaction is
    /// asynchronous, and `turns` can have been spliced, capped or replaced by a
    /// reconnect snapshot while the LZFSE pass was running. A skeleton for a turn
    /// that is no longer retained is dropped rather than written somewhere else.
    private func applySkeletons(_ skeletons: [ChatTurn]) {
        guard !skeletons.isEmpty else { return }
        var indexById: [UUID: Int] = [:]
        for (i, turn) in turns.enumerated() { indexById[turn.id] = i }
        for skeleton in skeletons {
            guard let i = indexById[skeleton.id] else { continue }
            turns[i] = skeleton
        }
    }

    /// Drop the oldest turns once retention exceeds the skeleton cap, and say so
    /// at the top of the transcript. This is the one place history genuinely
    /// becomes unreachable, so it is never silent.
    private func enforceRetentionCap() {
        // The marker must not be counted toward the cap, and must not be the
        // thing removed. Counting it meant that once the cap was reached, each
        // new turn removed the marker (it sits at index 0), re-inserted it, and
        // left the list still one over — so the marker churned on every turn
        // for ever and no real history was ever actually dropped.
        let hasMarker  = turns.first?.marker == .historyUnavailable
        let start      = hasMarker ? 1 : 0
        let realCount  = turns.count - start
        guard realCount > TurnPayloadStore.maxRetainedTurns else { return }

        let overflow = realCount - TurnPayloadStore.maxRetainedTurns
        for turn in turns[start ..< (start + overflow)] { payloadStore.drop(turn.id) }
        turns.removeSubrange(start ..< (start + overflow))
        if !hasMarker { turns.insert(.marker(.historyUnavailable), at: 0) }
        log.info("ChatSession[\(self.tag, privacy: .public)] retention cap: dropped \(overflow) turns")
        changes.send(.spliced(replacedFrom: 0))
    }

    /// Full content for a turn whose payload was compressed, for the moment a
    /// view materializes it. Turns still in the hot window are returned as-is.
    func hydrated(_ turn: ChatTurn) -> TurnPayloadStore.Hydration {
        payloadStore.hydrate(turn)
    }

    /// Compress the entire hot window, not just the turn that fell out of it.
    /// Called by `MemoryWatchdog` when the footprint crosses the shed threshold
    /// or the OS reports critical pressure.
    ///
    /// `completion` fires **exactly once, on the main queue**, after the
    /// compression has actually landed — including when nothing was eligible, in
    /// which case it fires immediately. The watchdog measures the memory it freed
    /// and then decides whether to keep escalating, and compaction is a
    /// background LZFSE pass: returning before it lands meant the watchdog was
    /// reading its "after" number before a single byte had been released.
    func shedRetainedContent(completion: @escaping () -> Void = {}) {
        let dispatched = payloadStore.compactBatch(turns) { [weak self] skeletons in
            self?.applySkeletons(skeletons)
            completion()
        }
        if !dispatched { completion() }
    }

    /// Turns still holding an uncompressed payload, for diagnostics.
    var hotPayloadTurnCount: Int { turns.count - payloadStore.stats.coldTurns }

    /// How many times this transcript has been emptied — by New Session, by a
    /// quick action with `clearFirst`, or by an attach snapshot that shared no
    /// common ground with a *different* session id. Reported by
    /// `TranscriptDiagnostics` so a drop in retained turns is never a mystery.
    private(set) var transcriptClears = 0

    // MARK: - Mapping (daemon model → GUI model)

    private static let iso: ISO8601DateFormatter = {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return f
    }()

    /// `Stopped from Ada's iPhone` → `Ada's iPhone`.
    static func deviceName(inStopNote text: String) -> String? {
        let prefix = "Stopped from "
        guard text.hasPrefix(prefix) else { return nil }
        let name = String(text.dropFirst(prefix.count)).trimmingCharacters(in: .whitespaces)
        return name.isEmpty ? nil : name
    }

    private static func mapTurn(_ t: DaemonTurn, epoch: Int) -> ChatTurn {
        let (blocks, textParents) = mapBlocks(t.blocks)
        return ChatTurn(userInput:    t.userInput,
                        timestamp:    t.timestamp.flatMap { iso.date(from: $0) } ?? Date(),
                        timestampRaw: t.timestamp,
                        blocks:       blocks,
                        isComplete:   t.isComplete,
                        daemonId:     t.id,
                        epoch:        epoch,
                        subagentTextParents: textParents,
                        origin:       t.origin,
                        userParts:    t.userParts.count >= 2 ? t.userParts : [],
                        sentFrom:     t.sentFrom)
    }

    /// A turn's wire blocks as GUI blocks, plus which subagent said each `.text`. Every
    /// block goes through `ToolCompletionFolding`, so an empty successful result finishes
    /// its call and gets no block of its own.
    private static func mapBlocks(_ wire: [DaemonTurnBlock]) -> (blocks: [TurnBlock], textParents: [Int: String]) {
        var blocks: [TurnBlock] = []
        blocks.reserveCapacity(wire.count)
        var textParents: [Int: String] = [:]
        for b in wire {
            let index = blocks.count
            if ToolCompletionFolding.apply(mapBlock(b), to: &blocks), let parent = b.textParent {
                textParents[index] = parent
            }
        }
        return (blocks, textParents)
    }

    /// Append one wire block to a live turn (folding it into its call if it is an empty
    /// successful result).
    @discardableResult
    private static func append(_ b: DaemonTurnBlock, to turn: inout ChatTurn) -> ToolCompletionFolding.Outcome {
        let index = turn.blocks.count
        let outcome = ToolCompletionFolding.fold(mapBlock(b), into: &turn.blocks)
        if outcome == .appended, let parent = b.textParent { turn.subagentTextParents[index] = parent }
        return outcome
    }

    private static func mapBlock(_ b: DaemonTurnBlock) -> TurnBlock {
        switch b {
        case .text(let s, _):
            return .text(s)
        case .toolCall(let name, let summary, let full, let meta):
            return .toolCall(ToolCallData(toolName: name, inputSummary: summary, inputFull: full,
                                          toolUseId: meta.toolUseId,
                                          parentToolUseId: meta.parentToolUseId,
                                          target: meta.target,
                                          startedAt: meta.ts))
        case .toolResult(let content, let isError, let meta):
            return .toolResult(ToolResultData(content: content, isError: isError,
                                              toolUseId: meta.toolUseId,
                                              parentToolUseId: meta.parentToolUseId,
                                              at: meta.ts))
        case .resultSummary(let d, let c, let e, let i):
            return .resultSummary(ResultSummaryData(durationMs: d, costUSD: c, isError: e, interrupted: i))
        case .errorMessage(let m):
            return .errorMessage(m)
        case .askQuestion(let q, let h, let opts, let multi, let toolUseId):
            return .askQuestion(AskQuestionData(
                question: q,
                header:   h,
                options:  opts.map { AskQuestionData.Option(label: $0.label, description: $0.description, recommended: $0.recommended) },
                multiSelect: multi, toolUseId: toolUseId))
        case .note(_, let text, _):
            return .note(text)
        }
    }
}
