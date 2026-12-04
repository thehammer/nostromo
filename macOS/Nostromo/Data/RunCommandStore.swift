import Foundation
import Combine

/// What a run is doing.
enum RunStatus: Equatable {
    case running
    case finished(RunOutcome, durationMs: Int)
}

/// One run as this app holds it: the card's data and the sheet's live view. Memory only.
struct RunRecord: Equatable {
    let runId: String
    /// The focus the run belongs to (its session tag).
    let tag: String
    /// Exactly what was run (the operator's own text; never edited).
    let script: String
    let cwd: String
    let startedAt: Date
    let source: RunSource
    var status: RunStatus
    /// While running: lines the daemon's live view is not showing. (The output so far is
    /// `RunCommandStore.liveText(_:)`, bounded.)
    var liveOmitted: Int
    /// Once finished: the daemon's head and tail.
    var output: RunOutput
    /// The newest turn of the focus when the run started: the card sits at the end of that turn. Nil
    /// when the focus had none, or the run is known only from a snapshot.
    var anchorTurnId: UUID?
    /// The daemon could not send some of this run's frames whole (`frame_too_large`).
    var outputIncomplete: Bool
    /// Arrival order, for stable sorting.
    let sequence: Int
    /// The `tool_use_id` of the command card this run was started from (an offered command, run as offered
    /// or edited in the review sheet). Its result card sits under that card. Nil for the operator's own run.
    var offerToolUseId: String? = nil
    /// The run was an offered command the operator edited before running it (a typed run of the edited text).
    var offerEdited: Bool = false

    var isRunning: Bool { status == .running }
}

/// The command card a run came from: its call's `tool_use_id`, the offering agent, and whether the operator
/// edited the text first.
struct OfferBinding: Equatable {
    let toolUseId: String
    let agent: String
    let edited: Bool
}

/// What a focus's card list holds: a run, or the note for one the daemon could not send.
enum RunCardEntry: Equatable {
    case run(RunRecord)
    case unloaded(runId: String)
}

/// What `RunCommandStore.changes` announces.
enum RunChange: Equatable {
    /// A run's card changed (started, finished, anchored, expanded). `tag` is nil for an unnamed run.
    case card(runId: String, tag: String?)
    /// A run printed `text` (the live frame's text, whole). A hot path: card lists ignore it, the sheet
    /// appends it.
    case output(runId: String, text: String)
    /// Every run was replaced or dropped (a snapshot began, the daemon went away).
    case reset
    /// The daemon refused a start; nothing ran.
    case refused(RunCommandRefusedWire)
    /// The daemon started the run this window asked for.
    case started(clientRequestId: String, runId: String)
}

/// Every run the daemon told this app about, per focus (`docs/terminal.md` "Run Command (no terminal)").
///
/// - Memory only: nothing is written anywhere, and nothing is logged (a command and its output are text
///   the operator ran). Every run is dropped when the daemon connection drops and rebuilt from the
///   snapshot the daemon sends on the next one.
/// - A snapshot is `begin`, the runs, `end`. A `begin` replaces what is held; until the `end` the set is
///   partial (`snapshotComplete` is false). A run the daemon named in an error frame is missing, not
///   absent: it is kept as an `unloaded` entry so a card says so.
/// - At most `finishedLimit` finished runs per focus, as the daemon keeps.
/// - Sending and stopping go out through `transport`; the person-only gate is the caller's
///   (`RunCommandGate`), this store never sends for a refused gesture.
///
/// Main thread only (fed from `AppStore.handle`, read by views).
final class RunCommandStore {
    static let shared = RunCommandStore()

    /// Finished runs kept per focus (the daemon's own limit).
    static let finishedLimit = 20
    /// The live output kept for a running run: its last `liveLimit` UTF-8 bytes, trimmed (at a line
    /// boundary) once it passes `liveCeiling`, so a flood costs O(bytes) and bounded memory. The daemon's
    /// live view never sends more than half its 256 KiB budget; this is the tail the sheet and card show.
    static let liveLimit = 64 * 1024
    static let liveCeiling = liveLimit + liveLimit / 4
    /// The shortest gap between two refusal reports of one kind.
    static let refusalReportInterval: TimeInterval = 1
    /// How many "could not be loaded" notes are kept.
    static let unloadedLimit = 20
    /// How many run ids keep their focus tag after the run is gone (for a later error frame).
    static let rememberedTagLimit = 256

    let changes = PassthroughSubject<RunChange, Never>()

    /// Sends one frame to the daemon (`AppStore` points it at the client; dropped when not connected).
    var transport: (RunCommandClientMessage) -> Void

    /// The newest turn of a focus, by tag. `AppStore` points it at the conversation; nil when none.
    var anchorProvider: (String) -> UUID? = { _ in nil }

    private(set) var snapshotComplete = true
    /// Whether the daemon connection is up (`connectionChanged`). A start while it is down is refused up front.
    private(set) var isConnected = true
    /// The focus whose Run Command sheet is open, if any (`presentingTag`): the one neutral place a "could not
    /// be loaded" note shows when the run's focus is not known.
    private(set) var presentingTag: String?
    private var records: [String: RunRecord] = [:]
    /// A running run's output so far, kept apart from its record so a frame appends in place.
    private var live: [String: String] = [:]
    /// Runs the daemon could not send whole. `tag` is the run's focus when an earlier frame named it, else nil.
    private var unloaded: [(runId: String, tag: String?)] = []
    /// Every run's focus tag from the frames that named it, kept after the run is trimmed, so an error frame
    /// (which carries only a run id) can be shown in the right focus. Oldest forgotten first.
    private var runTags: [String: String] = [:]
    private var runTagOrder: [String] = []
    /// The anchor a run this app started will get, by `client_request_id`.
    private var pendingAnchors: [String: UUID?] = [:]
    /// Which command card a run this app started from an offer belongs to, by `client_request_id`.
    private var pendingOffers: [String: OfferBinding] = [:]
    /// The same for a run once it started. Survives a snapshot's `begin`, not a disconnect (as anchors).
    private var offerBindings: [String: OfferBinding] = [:]
    /// Anchors survive a snapshot's `begin` (a window's second connection), not a disconnect.
    private var anchors: [String: UUID] = [:]
    private var expanded: Set<String> = []
    private var nextSequence = 0
    private var lastRefusalReport: [RunRefusedOp: Date] = [:]
    private let now: () -> Date

    init(transport: @escaping (RunCommandClientMessage) -> Void = { _ in },
         now: @escaping () -> Date = Date.init) {
        self.transport = transport
        self.now = now
    }

    // MARK: - Reading

    /// The focus's cards, in the order the runs started: the notes for runs that could not be loaded last. A
    /// note for a run of a known focus shows in that focus; a note for a run whose focus this app never saw
    /// shows in every focus's fallback stack (one neutral, always visible place: never a guessed focus and
    /// never nothing).
    func entries(forTag tag: String) -> [RunCardEntry] {
        records.values.filter { $0.tag == tag }.sorted { $0.sequence < $1.sequence }.map(RunCardEntry.run)
            + unloaded.filter { $0.tag == tag || $0.tag == nil }.map { RunCardEntry.unloaded(runId: $0.runId) }
    }

    /// The result cards of runs started from the command card of call `toolUseId` in focus `tag`, oldest first.
    func entries(forOfferToolUseId toolUseId: String, tag: String) -> [RunCardEntry] {
        records.values.filter { $0.tag == tag && $0.offerToolUseId == toolUseId }
            .sorted { $0.sequence < $1.sequence }.map(RunCardEntry.run)
    }

    /// The `tool_use_id`s of the command cards that have a run of focus `tag` under them.
    func offerToolUseIds(forTag tag: String) -> Set<String> {
        Set(records.values.compactMap { $0.tag == tag ? $0.offerToolUseId : nil })
    }

    /// The Run Command sheet of focus `tag` opened or closed (nil).
    func setPresenting(tag: String?) {
        presentingTag = tag
    }

    func record(_ runId: String) -> RunRecord? { records[runId] }

    /// What a running run has printed so far (bounded); empty once it finished.
    func liveText(_ runId: String) -> String { live[runId] ?? "" }

    /// The cards that sit at the end of turn `turnId`, except those of runs that sit under a command card
    /// (`offerToolUseIds`: the cards the transcript shows).
    func records(anchoredTo turnId: UUID, tag: String, excludingOfferToolUseIds: Set<String> = []) -> [RunRecord] {
        records.values.filter {
            $0.tag == tag && $0.anchorTurnId == turnId
                && !($0.offerToolUseId.map(excludingOfferToolUseIds.contains) ?? false)
        }.sorted { $0.sequence < $1.sequence }
    }

    /// The cards with no turn to sit at: the focus's runs without a loaded anchor, then unloaded notes.
    func entriesWithoutAnchor(forTag tag: String, loadedTurns: Set<UUID>,
                              shownUnderOfferToolUseIds: Set<String> = []) -> [RunCardEntry] {
        entries(forTag: tag).filter {
            switch $0 {
            case .run(let r):
                if let id = r.offerToolUseId, shownUnderOfferToolUseIds.contains(id) { return false }
                return r.anchorTurnId.map { !loadedTurns.contains($0) } ?? true
            case .unloaded: return true
            }
        }
    }

    var hasRuns: Bool { !records.isEmpty || !unloaded.isEmpty }

    func isExpanded(_ runId: String) -> Bool { expanded.contains(runId) }

    func setExpanded(_ runId: String, _ on: Bool) {
        if on { expanded.insert(runId) } else { expanded.remove(runId) }
        changes.send(.card(runId: runId, tag: records[runId]?.tag))
    }

    // MARK: - Sending (the caller has already passed the person-only gate)

    /// Ask the daemon to run `script` in `cwd` (nil: its home directory) for focus `tag`. Returns the
    /// request id the daemon's `run_command_started` or `run_command_refused` will name.
    @discardableResult
    func start(tag: String, script: String, cwd: String?, gesture: RunGesture = .modal) -> String {
        let requestId = UUID().uuidString
        if pendingAnchors.count >= 16 { pendingAnchors.removeAll() }
        pendingAnchors.updateValue(anchorProvider(tag), forKey: requestId)
        transport(.start(clientRequestId: requestId, tag: tag, script: script, cwd: cwd, gesture: gesture))
        return requestId
    }

    /// Run an agent's offered command (`offerId`, whose command the card showed as `sha256`) for the card of call
    /// `toolUseId`. The daemon runs the text it stored, only if it hashes the same. One call, one request id,
    /// one send: a refused or lost start is never re-sent from here. The caller has passed the gate and the
    /// card's own checks.
    @discardableResult
    func startOffer(tag: String, offerId: String, sha256: String, toolUseId: String, agent: String,
                    gesture: RunGesture) -> String {
        let requestId = UUID().uuidString
        remember(offer: OfferBinding(toolUseId: toolUseId, agent: agent, edited: false), for: requestId, tag: tag)
        transport(.startOffer(clientRequestId: requestId, tag: tag, offerId: offerId, sha256: sha256, gesture: gesture))
        return requestId
    }

    /// Run text the operator edited from offer `editedFromOffer` (card of call `toolUseId`): the operator's own
    /// typed run, named for the offer it began as.
    @discardableResult
    func startEdited(tag: String, script: String, cwd: String?, editedFromOffer: String, toolUseId: String,
                     agent: String, gesture: RunGesture = .shiftReview) -> String {
        let requestId = UUID().uuidString
        remember(offer: OfferBinding(toolUseId: toolUseId, agent: agent, edited: true), for: requestId, tag: tag)
        transport(.startEdited(clientRequestId: requestId, tag: tag, script: script, cwd: cwd, gesture: gesture,
                               editedFromOffer: editedFromOffer))
        return requestId
    }

    func stop(runId: String) {
        transport(.stop(runId: runId))
    }

    private func remember(offer: OfferBinding, for requestId: String, tag: String) {
        if pendingAnchors.count >= 16 { pendingAnchors.removeAll() }
        if pendingOffers.count >= 16 { pendingOffers.removeAll() }
        pendingAnchors.updateValue(anchorProvider(tag), forKey: requestId)
        pendingOffers[requestId] = offer
    }

    /// Tell the daemon an input that was not a person's was refused here (audited as `app_control`).
    /// At most one report a second for each kind.
    func reportRefusal(op: RunRefusedOp) {
        let at = now()
        if let last = lastRefusalReport[op], at.timeIntervalSince(last) < Self.refusalReportInterval { return }
        lastRefusalReport[op] = at
        transport(.refusalReport(op: op, channel: "app_control"))
    }

    // MARK: - Connection

    /// A dropped connection forgets every run (the daemon sends them again on the next one); a new
    /// connection has not delivered its snapshot yet.
    func connectionChanged(_ connected: Bool) {
        isConnected = connected
        guard !connected else { return }
        dropEverything()
        anchors.removeAll()
        expanded.removeAll()
        pendingAnchors.removeAll()
        pendingOffers.removeAll()
        offerBindings.removeAll()
        snapshotComplete = false
        changes.send(.reset)
    }

    // MARK: - Frames

    func ingest(_ frame: RunCommandFrame) {
        switch frame {
        case .started(let run):
            started(run)
        case .output(let out):
            output(out)
        case .finished(let done):
            finished(done)
        case .refused(let refusal):
            changes.send(.refused(refusal))
        case .snapshotBegin:
            dropEverything()
            snapshotComplete = false
            changes.send(.reset)
        case .snapshotRun(let run):
            snapshotRun(run)
        case .snapshotEnd:
            snapshotComplete = true
            changes.send(.reset)
        case .runError(let runId, _):
            runError(runId)
        }
    }

    // MARK: - Private

    private func dropEverything() {
        records.removeAll()
        live.removeAll()
        unloaded.removeAll()
    }

    private func started(_ run: RunCommandRunWire) {
        guard records[run.runId] == nil else { return }
        if let id = run.clientRequestId, let binding = pendingOffers.removeValue(forKey: id) {
            offerBindings[run.runId] = binding
        }
        var record = makeRecord(run)
        if let id = run.clientRequestId, let pending = pendingAnchors.removeValue(forKey: id) {
            record.anchorTurnId = pending
        } else {
            record.anchorTurnId = anchorProvider(run.tag)
        }
        if let anchor = record.anchorTurnId { anchors[run.runId] = anchor }
        unloaded.removeAll { $0.runId == run.runId }
        remember(tag: run.tag, for: run.runId)
        records[run.runId] = record
        trimFinished(tag: run.tag)
        changes.send(.card(runId: run.runId, tag: run.tag))
        if let id = run.clientRequestId { changes.send(.started(clientRequestId: id, runId: run.runId)) }
    }

    private func snapshotRun(_ run: RunCommandRunWire) {
        var record = makeRecord(run)
        record.anchorTurnId = anchors[run.runId]
        if run.outcome == nil {
            // Still going: what it has printed so far is its head, a marker, then its tail.
            live[run.runId] = Self.trimmed(Self.joined(run.output))
        }
        unloaded.removeAll { $0.runId == run.runId }
        remember(tag: run.tag, for: run.runId)
        records[run.runId] = record
        trimFinished(tag: run.tag)
    }

    private func remember(tag: String, for runId: String) {
        if runTags.updateValue(tag, forKey: runId) == nil { runTagOrder.append(runId) }
        while runTagOrder.count > Self.rememberedTagLimit { runTags.removeValue(forKey: runTagOrder.removeFirst()) }
    }

    private func makeRecord(_ run: RunCommandRunWire) -> RunRecord {
        let status: RunStatus
        if let outcome = run.outcome { status = .finished(outcome, durationMs: run.durationMs ?? 0) } else { status = .running }
        nextSequence += 1
        let binding = offerBindings[run.runId]
        // An offer this app never saw (a snapshot after a reconnect) is still shown as an agent's.
        let source: RunSource = binding?.edited == true ? .you
            : (binding != nil || run.source == "offer" ? .offered(agent: binding?.agent ?? "", focus: "") : .you)
        return RunRecord(runId: run.runId, tag: run.tag, script: run.script, cwd: run.cwd, startedAt: run.startedAt,
                         source: source,
                         status: status, liveOmitted: 0,
                         output: run.outcome == nil ? .empty : run.output,
                         anchorTurnId: nil, outputIncomplete: false, sequence: nextSequence,
                         offerToolUseId: binding?.toolUseId, offerEdited: binding?.edited ?? false)
    }

    private func output(_ out: RunCommandOutputWire) {
        guard let record = records[out.runId], record.isRunning else { return }
        if !out.text.isEmpty {
            live[out.runId, default: ""].append(out.text)
            if live[out.runId]!.utf8.count > Self.liveCeiling { live[out.runId] = Self.trimmed(live[out.runId]!) }
        }
        if out.omittedLines > record.liveOmitted { records[out.runId]?.liveOmitted = out.omittedLines }
        changes.send(.output(runId: out.runId, text: out.text))
    }

    private func finished(_ done: RunCommandFinishedWire) {
        guard var record = records[done.runId] else { return }
        record.status = .finished(done.outcome, durationMs: done.durationMs)
        record.output = done.output
        record.liveOmitted = 0
        records[done.runId] = record
        live.removeValue(forKey: done.runId)
        trimFinished(tag: record.tag)
        changes.send(.card(runId: done.runId, tag: record.tag))
    }

    private func runError(_ runId: String) {
        if var record = records[runId] {
            // A live frame was replaced: what this run shows may be missing some output.
            record.outputIncomplete = true
            records[runId] = record
            changes.send(.card(runId: runId, tag: record.tag))
            return
        }
        guard !unloaded.contains(where: { $0.runId == runId }) else { return }
        if unloaded.count >= Self.unloadedLimit { unloaded.removeFirst() }
        let tag = runTags[runId]
        unloaded.append((runId, tag))
        // A note of a known focus refreshes that focus; one of an unknown focus shows in every focus's fallback
        // stack (`tag: nil` refreshes them all).
        changes.send(.card(runId: runId, tag: tag))
    }

    /// Keep the newest `finishedLimit` finished runs of `tag`.
    private func trimFinished(tag: String) {
        let finished = records.values.filter { $0.tag == tag && !$0.isRunning }.sorted { $0.sequence < $1.sequence }
        guard finished.count > Self.finishedLimit else { return }
        for old in finished.prefix(finished.count - Self.finishedLimit) {
            records.removeValue(forKey: old.runId)
            expanded.remove(old.runId)
            anchors.removeValue(forKey: old.runId)
            offerBindings.removeValue(forKey: old.runId)
            changes.send(.card(runId: old.runId, tag: tag))
        }
    }

    private static func joined(_ output: RunOutput) -> String {
        guard output.omittedLines > 0 else { return output.head + output.tail }
        return output.head + "\n… \(output.omittedLines) lines omitted …\n" + output.tail
    }

    /// `text` cut to its last `liveLimit` bytes, at a line boundary when there is one (the byte count of a
    /// native string is O(1)).
    private static func trimmed(_ text: String) -> String {
        let bytes = text.utf8.count
        guard bytes > liveLimit else { return text }
        let drop = bytes - liveLimit
        let start = text.utf8.index(text.utf8.startIndex, offsetBy: drop)
        let tail = String(decoding: text.utf8[start...], as: UTF8.self)
        if let newline = tail.firstIndex(of: "\n"), tail.distance(from: tail.startIndex, to: newline) < 4096 {
            return String(tail[tail.index(after: newline)...])
        }
        return tail
    }
}
