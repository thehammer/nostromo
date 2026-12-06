import Foundation
import Combine
import NostromoKit

// AP2a: the approval store. Holds every permission request the daemon is waiting
// on a human for, and what this app has done about each one.
//
// AppKit-free on purpose. It is the ONLY place answered state lives: a card view
// is rebuilt on a width change or when a pane is re-materialised, and a rebuilt
// view must never be able to answer twice (the same lesson as
// `TurnInteractionStore`, where a re-materialised card once sent a second
// message). `answer` therefore sends `approval_answer` at most once per request
// id for the life of the process, whatever views come and go.
//
// Fed by `AppStore` through `approvalEvents` (a `PassthroughSubject`, deliberately
// not `@Published`, like decisions: a request is an event, not state to diff).
// Main thread only.

/// What `AppStore` forwards from the daemon.
enum ApprovalEvent {
    case request(ApprovalRequestWire)
    /// Every request still held, sent on (re)subscribe: the daemon's view replaces ours.
    case snapshot([ApprovalRequestWire])
    case resolved(ApprovalResolvedFrame)
    /// The counts of a held request's consequence preview (AP7).
    case preview(ApprovalPreviewFrame)
    case answerRefused(ApprovalAnswerRefusedFrame)
    /// The production-shell guard blocked a tool call (no request, no card).
    case guardBlocked(ApprovalGuardBlockedFrame)
    /// A focus's active session rules (REPLACE for that focus).
    case sessionRules(ApprovalSessionRulesFrame)
    /// The persisted "Always allow…" rules and any quarantine (REPLACE).
    case rules(ApprovalRulesFrame)
    /// A new daemon connection was established: every session rule held here is stale until the daemon replays.
    case connectionStarted
}

/// A guard block the bar is showing for a focus (AP2b).
struct ApprovalGuardNotice: Equatable {
    let frame: ApprovalGuardBlockedFrame
}

/// Where one request is in its life, as far as this app knows.
enum ApprovalAnswerState: Equatable {
    /// Waiting for a human.
    case pending
    /// This app sent the answer (the associated value is what it said); the daemon has not confirmed.
    case inFlight(ApprovalDecisionKind)
    /// The daemon refused the answer for a reason that leaves the request pending.
    /// The text says why. An Allow is never re-sent (the request times out, which denies), but
    /// a Deny may be tried again by a person (`ApprovalStore.answer`): the agent must not be
    /// left waiting out the 15 minutes with the only safe answer disabled.
    case notSent(String)
    /// The request ended. The text (`Allowed once`, `Denied: no answer in 15 min`) is shown
    /// for `ApprovalStore.outcomeVisibleSeconds`, then the entry is dropped.
    case ended(String)
}

struct ApprovalEntry: Equatable {
    /// Only its `preview` ever changes after it arrives (AP7).
    var request: ApprovalRequestWire
    var state: ApprovalAnswerState

    var isEnded: Bool {
        if case .ended = state { return true }
        return false
    }
}

final class ApprovalStore {

    /// How long an outcome stays on the card before it fades.
    static let outcomeVisibleSeconds: TimeInterval = 2

    /// How long the guard bar stays before it hides itself.
    static let guardBarVisibleSeconds: TimeInterval = 60

    /// Fires with the focus tag whenever what that focus shows may have changed.
    let changes = PassthroughSubject<String, Never>()

    /// Fires after every daemon snapshot has been applied, EVEN WHEN IT TOUCHED NOTHING (an empty first
    /// snapshot sends no `changes` event). `ApprovalBadges` uses it to take the notifier's baseline.
    let snapshotHandled = PassthroughSubject<Void, Never>()

    /// True from the first daemon snapshot on: only then is the pending list the daemon's truth.
    private(set) var hasHandledSnapshot = false

    /// Fires with a tool call's `tool_use_id` whenever the status its row shows may have changed (AP2b).
    let statusChanges = PassthroughSubject<String, Never>()

    /// Fires with the focus tag whenever the session rules it shows (the chip, the popover) changed (AP4).
    let sessionRulesChanges = PassthroughSubject<String, Never>()

    /// `answer` sends this, once per id. `(requestId, decision, windowID)`.
    private let send: (String, ApprovalDecisionWire, String) -> Void
    /// A refused gesture, reported so the daemon can log it. `(requestId, control, channel)`.
    private let report: (String?, String, ApprovalRefusalChannel) -> Void
    private let schedule: (TimeInterval, @escaping () -> Void) -> Void
    /// False while there is no daemon connection to write to: an answer is then not sent and
    /// not counted, so the person can press again once the connection is back.
    private let canSend: () -> Bool
    /// Revoke a session rule. `(tag, ruleId)`.
    private let revokeRule: (String, String) -> Void
    /// Persisted rules (AP6): remove one `(ruleId)`, keep the quarantined file `(fileSha256)`, discard it.
    private let removePersistedRule: (String) -> Void
    private let keepRulesFile: (String) -> Void
    private let discardRulesFile: () -> Void
    /// The persisted rules the daemon last listed, the quarantine (if any) and the file's path.
    private(set) var persistedRules: [PersistedRule] = []
    private(set) var rulesQuarantine: RulesQuarantine?
    private(set) var rulesPath: String = PersistedRulesText.rulesFilePath
    /// Fires whenever the persisted rules or the quarantine changed.
    let persistedRulesChanges = PassthroughSubject<Void, Never>()
    /// The active session rules per focus: only ever what `approval_session_rules` last said.
    private var sessionRulesByTag: [String: [ApprovalSessionRule]] = [:]

    private var entries: [String: ApprovalEntry] = [:]
    /// Arrival order per focus (oldest first).
    private var order: [String: [String]] = [:]
    /// Every id this process has sent an answer for. Never shrinks.
    private var answered = Set<String>()
    /// What the card says for an id whose answer the daemon refused and that has not been answered since:
    /// if the daemon's snapshot drops it and then lists it again, it comes back refused (Deny still
    /// possible), not as "sent".
    private var refusalTexts: [String: String] = [:]
    /// What kind of decision the daemon refused, by request id, until the request ends: the transcript
    /// record words a refused answer and a refused Deny differently, and says `Denying…` for a Deny sent
    /// after a refusal.
    private var refusedKinds: [String: ApprovalDecisionKind] = [:]
    /// Ids whose arrival has been announced to VoiceOver.
    private var announced = Set<String>()
    /// What each tool call's row says about its request, for the session's lifetime (bounded per focus).
    private var statusBook = ApprovalStatusBook()
    /// The option labels the person chose for an `AskUserQuestion` call, by `tool_use_id`, so the quiet
    /// transcript record can say what was answered. In memory only, never persisted, never logged; labels
    /// only (no free text); at most `answerCapacity` calls, the oldest going first.
    private var chosenLabels: [String: [String]] = [:]
    private var chosenOrder: [String] = []
    /// The `AskUserQuestion` calls a request with an answerable form was seen for (the form was offered).
    /// Unlike the status book it survives withdrawal and status eviction; bounded by `answerCapacity`.
    private var formOffered = Set<String>()
    private var formOfferedOrder: [String] = []
    /// Which request last made each tool call await: only it may end that wait. A reused
    /// `tool_use_id` must not let a late frame for the old request overwrite the new request's wait.
    private var waitOwner: [String: String] = [:]
    /// Requests whose card the person collapsed to a one-line bar (AP3). Held here, not in a view: a
    /// rebuilt card or a second window shows the same state. Never an answer: the request stays pending.
    private var collapsed = Set<String>()
    /// The request the person last pressed Esc on inside its card, and when: a second Esc soon after
    /// (now in the composer) collapses it.
    private var escapeFromCard: (id: String, at: Date)?
    /// The guard block each focus's bar shows.
    private var notices: [String: ApprovalGuardNotice] = [:]
    /// The `entry_id` of the last block each focus was told of: a repeat of it (a replayed frame) says
    /// nothing new, even after the person closed the bar or it hid itself.
    private var lastGuardEntry: [String: String] = [:]
    private var subscription: AnyCancellable?

    init(send: @escaping (String, ApprovalDecisionWire, String) -> Void,
         report: @escaping (String?, String, ApprovalRefusalChannel) -> Void,
         schedule: @escaping (TimeInterval, @escaping () -> Void) -> Void = { delay, work in
             DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: work)
         },
         canSend: @escaping () -> Bool = { true },
         revoke: @escaping (String, String) -> Void = { _, _ in },
         removeRule: @escaping (String) -> Void = { _ in },
         keepRules: @escaping (String) -> Void = { _ in },
         discardRules: @escaping () -> Void = { }) {
        self.send = send
        self.report = report
        self.schedule = schedule
        self.canSend = canSend
        self.revokeRule = revoke
        self.removePersistedRule = removeRule
        self.keepRulesFile = keepRules
        self.discardRulesFile = discardRules
    }

    // MARK: Feeding

    func attach(to events: PassthroughSubject<ApprovalEvent, Never>) {
        subscription = events.sink { [weak self] in self?.handle($0) }
    }

    func handle(_ event: ApprovalEvent) {
        switch event {
        case .request(let request):
            add(request)
            changes.send(request.tag)
        case .snapshot(let requests):
            replaceAll(with: requests)
        case .resolved(let frame):
            // The name is taken once, as the request ends (an unknown request's note is dropped with it).
            let device = ApprovalDeviceAnswers.shared.take(frame.requestId)
            // The first ending stands: a second frame for a request that already ended says nothing new.
            if let entry = entries[frame.requestId] {
                endWait(of: entry.request, outcome: frame.outcome, atMs: frame.atMs, device: device)
            } else if frame.outcome == "allowed_by_session_rule", let toolUseId = frame.toolUseId {
                // A call a session rule allowed was never shown, so no request is known for it: its row still says so.
                // Only these outcomes: any other ending of an unknown request changes nothing.
                setStatus(.allowedBySessionRule, toolUseId: toolUseId, tag: frame.tag)
            } else if frame.outcome == "allowed_by_your_rule", let toolUseId = frame.toolUseId {
                setStatus(.allowedByYourRule, toolUseId: toolUseId, tag: frame.tag)
            }
            // A device can answer a question, Allow once a tool request, or Deny it, and the daemon sets
            // `by_device` on those paths alone. Defence in depth: any other outcome drops the name, so a
            // session or persisted rule never reads as a device's doing.
            let isQuestion = entries[frame.requestId]?.request.toolName == ApprovalKinds.askUserQuestionTool
            end(frame.requestId, text: Self.deviceOutcomeText(frame, device: device, isQuestion: isQuestion)
                ?? Self.outcomeText(frame.outcome))
        case .preview(let frame):
            setPreview(frame)
        case .answerRefused(let frame):
            refused(frame)
        case .guardBlocked(let frame):
            guardBlocked(frame)
        case .sessionRules(let frame):
            setSessionRules(frame.rules, tag: frame.tag)
        case .rules(let frame):
            let changed = persistedRules != frame.rules || rulesQuarantine != frame.quarantined || rulesPath != frame.path
            persistedRules = frame.rules
            rulesQuarantine = frame.quarantined
            rulesPath = frame.path
            if changed { persistedRulesChanges.send() }
        case .connectionStarted:
            let tags = Array(sessionRulesByTag.keys)
            sessionRulesByTag.removeAll()
            tags.forEach { sessionRulesChanges.send($0) }
            // The daemon replays its own persisted rules; until then what is shown may be stale.
            if !persistedRules.isEmpty || rulesQuarantine != nil {
                persistedRules = []
                rulesQuarantine = nil
                persistedRulesChanges.send()
            }
        }
    }

    // MARK: Persisted rules (AP6)

    /// Remove persisted rule `ruleId`. Sends nothing without a connection or for an unknown rule. The rule
    /// leaves the list only when the daemon's next `approval_rules` says so.
    @discardableResult
    func removeRule(id ruleId: String) -> Bool {
        guard canSend(), persistedRules.contains(where: { $0.id == ruleId }) else { return false }
        removePersistedRule(ruleId)
        return true
    }

    /// Turn on the quarantined file the person reviewed: only the hash the daemon listed is ever sent.
    @discardableResult
    func keepQuarantinedRules(fileSha256: String) -> Bool {
        guard canSend(), let q = rulesQuarantine, q.fileSha256 == fileSha256, !fileSha256.isEmpty else { return false }
        keepRulesFile(fileSha256)
        return true
    }

    /// Discard the quarantined file (it is replaced by an empty rule set).
    @discardableResult
    func discardQuarantinedRules() -> Bool {
        guard canSend(), rulesQuarantine != nil else { return false }
        discardRulesFile()
        return true
    }

    // MARK: Consequence preview (AP7)

    /// The counts of a request's preview arrived. Merged into the request that is held; a request that
    /// already ended (or is unknown) ignores it. Only lines are added: no option, no button, no state changes.
    private func setPreview(_ frame: ApprovalPreviewFrame) {
        guard var entry = entries[frame.requestId], !entry.isEnded, entry.request.preview != frame.preview else { return }
        entry.request.preview = frame.preview
        entries[frame.requestId] = entry
        changes.send(entry.request.tag)
    }

    // MARK: Session rules (AP4)

    /// The focuses that have at least one active session rule.
    var sessionRuleTags: [String] { Array(sessionRulesByTag.keys) }

    /// The active session rules of a focus, oldest first.
    func sessionRules(tag: String) -> [ApprovalSessionRule] { sessionRulesByTag[tag] ?? [] }

    /// Revoke rule `ruleId` of `tag`. Sends nothing without a connection. The rule leaves the list
    /// only when the daemon's next `approval_session_rules` says so.
    @discardableResult
    func revoke(tag: String, ruleId: String) -> Bool {
        guard canSend(), sessionRulesByTag[tag]?.contains(where: { $0.id == ruleId }) == true else { return false }
        revokeRule(tag, ruleId)
        return true
    }

    private func setSessionRules(_ rules: [ApprovalSessionRule], tag: String) {
        let before = sessionRulesByTag[tag] ?? []
        if rules.isEmpty { sessionRulesByTag.removeValue(forKey: tag) } else { sessionRulesByTag[tag] = rules }
        if before != rules { sessionRulesChanges.send(tag) }
    }

    // MARK: Reading

    func entry(id: String) -> ApprovalEntry? { entries[id] }

    /// Everything a focus shows, oldest first: waiting requests and ones whose outcome is still on screen.
    func visible(tag: String) -> [ApprovalEntry] {
        (order[tag] ?? []).compactMap { entries[$0] }
    }

    /// The one request a focus's card shows: the oldest.
    func current(tag: String) -> ApprovalEntry? { visible(tag: tag).first }

    /// How many requests are still waiting (not ended) for a focus.
    func pendingCount(tag: String) -> Int {
        visible(tag: tag).filter { !$0.isEnded }.count
    }

    /// Every request still waiting, oldest first, across focuses (what the sidebar pill, the Dock badge
    /// and the notifications are made from).
    func pendingRequests() -> [ApprovalRequestWire] {
        entries.values.filter { !$0.isEnded }.map(\.request).sorted {
            ($0.createdAtMs, $0.requestId) < ($1.createdAtMs, $1.requestId)
        }
    }

    /// The number shown as `+N more`: every other entry the focus holds.
    func moreCount(tag: String) -> Int { max(0, visible(tag: tag).count - 1) }

    /// True the first time it is asked for `id`: the card announces itself to VoiceOver once.
    func claimAnnouncement(_ id: String) -> Bool {
        announced.insert(id).inserted
    }

    // MARK: Collapse (AP3)

    /// The card for `id` is collapsed to its one-line bar.
    func isCollapsed(_ id: String) -> Bool { collapsed.contains(id) }

    /// Collapse or expand the card of a request that is still waiting. Answers nothing.
    func setCollapsed(_ id: String, _ value: Bool) {
        guard let entry = entries[id], !entry.isEnded, collapsed.contains(id) != value else { return }
        if value { collapsed.insert(id) } else { collapsed.remove(id) }
        changes.send(entry.request.tag)
    }

    /// Esc pressed with keyboard focus inside the card of `id`: focus goes back to the composer, and
    /// the next Esc within `escapeWindow` collapses this card (`collapseAfterEscape`).
    func noteEscapeFromCard(_ id: String, now: Date = Date()) {
        escapeFromCard = (id, now)
    }

    /// How long after leaving a card with Esc a second Esc still collapses it.
    static let escapeWindow: TimeInterval = 2

    /// A second Esc, in the composer. True when it collapsed the card the first one left.
    @discardableResult
    func collapseAfterEscape(now: Date = Date()) -> Bool {
        guard let last = escapeFromCard else { return false }
        escapeFromCard = nil
        guard now.timeIntervalSince(last.at) <= Self.escapeWindow, let entry = entries[last.id], !entry.isEnded,
              !collapsed.contains(last.id) else { return false }
        setCollapsed(last.id, true)
        return true
    }

    // MARK: Row status (AP2b)

    /// What the row of the calls `toolUseIds` says: waiting if any waits, else the latest. Nil for nothing.
    func rowStatus(toolUseIds: [String]) -> ApprovalRowStatus? {
        statusBook.headline(toolUseIds: toolUseIds)
    }

    /// How many calls' statuses are kept for a focus.
    func statusCount(tag: String) -> Int { statusBook.count(tag: tag) }

    // MARK: AskUserQuestion record

    /// How many calls' chosen labels (and offered forms) are kept: as many as the status book keeps per focus.
    static let answerCapacity = ApprovalStatusBook.capacityPerTag

    /// True when the approval form was offered for the call `toolUseId`: a request that lists
    /// `answer_questions` and whose questions this build can parse was seen for it. The form is then the
    /// one place to answer and the transcript only keeps a record. A question the form cannot take (one
    /// option, five, duplicate labels, a non-choice kind, `answer_questions` not listed) is not handled:
    /// its transcript card is the person's only way to answer. Stays true after the request is withdrawn,
    /// answered or resolved, and after its status is evicted.
    func handlesQuestion(toolUseId: String) -> Bool { formOffered.contains(toolUseId) }

    private func noteFormOffered(for request: ApprovalRequestWire) {
        guard request.toolName == ApprovalKinds.askUserQuestionTool,
              ApprovalCardOptions(request: request).questions != nil else { return }
        let id = request.toolUseId
        guard formOffered.insert(id).inserted else { return }
        formOfferedOrder.append(id)
        while formOfferedOrder.count > Self.answerCapacity { formOffered.remove(formOfferedOrder.removeFirst()) }
    }

    /// True while the request for `toolUseId` waits for the person.
    func isAwaitingAnswer(toolUseId: String) -> Bool {
        statusBook.status(toolUseId: toolUseId) == .awaiting
    }

    /// True while the daemon has refused the answer for `toolUseId` and the request still waits: the card
    /// accepts only a Deny then (`answer`), so a record must not say it waits for an answer.
    /// Not true when what was refused was a Deny (`isDenyNotAccepted`).
    func isAnswerNotAccepted(toolUseId: String) -> Bool {
        guard let id = waitOwner[toolUseId], case .notSent? = entries[id]?.state else { return false }
        return !(refusedKinds[id].map(Self.isDeny) ?? false)
    }

    /// True while the daemon has refused a Deny for `toolUseId` (no answer need ever have been sent) and
    /// the request still waits.
    func isDenyNotAccepted(toolUseId: String) -> Bool {
        guard let id = waitOwner[toolUseId], case .notSent? = entries[id]?.state else { return false }
        return refusedKinds[id].map(Self.isDeny) ?? false
    }

    /// True while a Deny is in flight for `toolUseId` after the daemon refused an earlier decision: the
    /// card says `Denying…`, so the record must not say it still waits for an answer.
    func isDenyingAfterRefusal(toolUseId: String) -> Bool {
        guard let id = waitOwner[toolUseId], refusedKinds[id] != nil,
              case .inFlight(let kind)? = entries[id]?.state else { return false }
        return Self.isDeny(kind)
    }

    /// The kinds the card words `Denying…` (every in-flight kind but the allows and the answer).
    private static func isDeny(_ kind: ApprovalDecisionKind) -> Bool {
        switch kind {
        case .allowOnce, .allowSession, .allowAlways, .answerQuestions: return false
        case .deny, .denyAndStop: return true
        }
    }

    /// The labels the person chose for `toolUseId`, if this process saw them answer.
    func chosenLabels(toolUseId: String) -> [String]? { chosenLabels[toolUseId] }

    private func recordChoice(_ decision: ApprovalDecisionWire, for request: ApprovalRequestWire) {
        guard decision.kind == .answerQuestions,
              let selected = decision.answers?.first?.selected, !selected.isEmpty else { return }
        let id = request.toolUseId
        if chosenLabels.updateValue(selected, forKey: id) == nil { chosenOrder.append(id) }
        while chosenOrder.count > Self.answerCapacity { chosenLabels.removeValue(forKey: chosenOrder.removeFirst()) }
        statusChanges.send(id)
    }

    /// The daemon refused the answer sent for `request`: drop the labels `recordChoice` kept for it, so the
    /// transcript record does not read "Answered" while the form still waits.
    private func forgetChoice(for request: ApprovalRequestWire) {
        let id = request.toolUseId
        guard chosenLabels.removeValue(forKey: id) != nil else { return }
        chosenOrder.removeAll { $0 == id }
        statusChanges.send(id)
    }

    // MARK: Guard bar (AP2b)

    /// The guard block the bar shows for a focus, if any.
    func guardNotice(tag: String) -> ApprovalGuardNotice? { notices[tag] }

    /// The person closed the bar (in every window showing the focus).
    func dismissGuardNotice(tag: String) {
        guard notices.removeValue(forKey: tag) != nil else { return }
        changes.send(tag)
    }

    // MARK: Answering

    /// Send the human's answer for `id`. Returns false, and sends nothing, if the
    /// request is unknown, not waiting, this process has already answered it, or there is no connection.
    ///
    /// One attempt at a time: while an answer is in flight a second one is ignored. The one
    /// exception is a Deny after the daemon refused an answer (`.notSent`): that is sent again,
    /// and only a Deny (never an Allow, whatever was refused).
    @discardableResult
    func answer(_ id: String, _ decision: ApprovalDecisionWire, windowID: String) -> Bool {
        guard var entry = entries[id], canSend() else { return false }
        var wasNotSent = false
        switch entry.state {
        case .pending:
            guard !answered.contains(id) else { return false }
        case .notSent:
            guard decision.kind == .deny else { return false }
            wasNotSent = true
        case .inFlight, .ended:
            return false
        }
        answered.insert(id)
        refusalTexts[id] = nil
        entry.state = .inFlight(decision.kind)
        entries[id] = entry
        send(id, decision, windowID)
        recordChoice(decision, for: entry.request)
        if wasNotSent { statusChanges.send(entry.request.toolUseId) }   // "not accepted" no longer holds
        changes.send(entry.request.tag)
        return true
    }

    /// A gesture that was not a person's was refused at a control of `id`.
    func reportRefusal(requestId: String?, control: String, channel: ApprovalRefusalChannel) {
        report(requestId, control, channel)
    }

    // MARK: Text

    /// What the card says when a request ends. `outcome` is the daemon's name for it.
    static func outcomeText(_ outcome: String) -> String {
        switch outcome {
        case "allowed_once": return "Allowed once"
        case "allowed_for_session": return "Allowed for this session"
        case "allowed_by_session_rule": return "Allowed by session rule"
        case "allowed_always": return "Allowed, and the rule was written"
        case "allowed_by_your_rule": return "Allowed by your rule"
        case "answered": return "Answered"
        case "denied": return "Denied"
        case "denied_and_stopped": return "Denied and stopped"
        case "timed_out": return "Denied: no answer in 15 min"
        case "no_app": return "Denied: Nostromo closed"
        case "restart", "restart_crash": return "Denied: Nostromo restarted"
        case "guard_blocked": return "Blocked: production-shell guard"
        case "withdrawn": return "Withdrawn by Claude Code"
        case "cancelled": return "Cancelled"
        case "approval_unavailable": return "Denied: approvals unavailable"
        case "invalid_request": return "Denied: unreadable request"
        default: return "Ended: \(outcome.replacingOccurrences(of: "_", with: " "))"
        }
    }

    /// What the card says when a device answered: "Allowed from <device> · <time>", "Denied from …", or for a
    /// question "Answered from <device>". Nil when there is no device name or the outcome is not one a device
    /// can produce.
    static func deviceOutcomeText(_ frame: ApprovalResolvedFrame, device: String?, isQuestion: Bool) -> String? {
        guard let device, !device.isEmpty else { return nil }
        if isQuestion { return ApprovalDeviceText.answeredFrom(device) }
        switch frame.outcome {
        case "allowed_once": return ApprovalDeviceText.allowedFrom(device: device, atMs: frame.atMs)
        case "denied": return ApprovalDeviceText.deniedFrom(device: device, atMs: frame.atMs)
        default: return nil
        }
    }

    /// What the card says when an answer arrives after the request ended. `device`: who answered, when a
    /// device did ("the other side says who answered").
    static func alreadyResolvedText(outcome: String?, device: String? = nil) -> String {
        if let device, let text = ApprovalDeviceText.alreadyFrom(outcome: outcome, device: device) { return text }
        switch outcome {
        case "timed_out": return "Already denied (timed out)"
        case "denied", "denied_and_stopped": return "Already denied"
        case "allowed_once": return "Already allowed once"
        case "allowed_for_session": return "Already allowed for this session"
        case "allowed_always": return "Already allowed (the rule was written)"
        case .some(let other): return "Already resolved: \(other.replacingOccurrences(of: "_", with: " "))"
        case nil: return "Already resolved"
        }
    }

    // MARK: Private

    private func setStatus(_ status: ApprovalRowStatus, for request: ApprovalRequestWire) {
        setStatus(status, toolUseId: request.toolUseId, tag: request.tag)
    }

    private func setStatus(_ status: ApprovalRowStatus, toolUseId: String, tag: String) {
        statusBook.set(status, toolUseId: toolUseId, tag: tag)
        statusChanges.send(toolUseId)
    }

    /// A request that vanished without an outcome (the daemon no longer holds it) stops saying `awaiting`.
    private func forgetAwaiting(_ request: ApprovalRequestWire) {
        guard waitOwner[request.toolUseId] == request.id,
              statusBook.status(toolUseId: request.toolUseId) == .awaiting else { return }
        setStatus(.withdrawn, for: request)
    }

    /// The request ended with `outcome`: its call says so, if the call is still awaiting this request.
    /// An outcome this build has no words for (or none) says nothing, never "awaiting" for ever.
    private func endWait(of request: ApprovalRequestWire, outcome: String?, atMs: UInt64, device: String? = nil) {
        guard waitOwner[request.toolUseId] == request.id,
              statusBook.status(toolUseId: request.toolUseId) == .awaiting else { return }
        setStatus(outcome.map { ApprovalRowStatus.forOutcome($0, atMs: atMs, device: device) } ?? .withdrawn,
                  for: request)
    }

    /// The guard blocked a call: no request, no card. The call's row says so, and the bar shows for a minute.
    private func guardBlocked(_ frame: ApprovalGuardBlockedFrame) {
        guard lastGuardEntry[frame.tag] != frame.entryId else { return }
        lastGuardEntry[frame.tag] = frame.entryId
        setStatus(.blockedByGuard, toolUseId: frame.toolUseId, tag: frame.tag)
        notices[frame.tag] = ApprovalGuardNotice(frame: frame)
        changes.send(frame.tag)
        schedule(Self.guardBarVisibleSeconds) { [weak self] in
            // A newer block (or the person's close) replaced this one: its own timer decides.
            guard let self, self.notices[frame.tag]?.frame.entryId == frame.entryId else { return }
            self.notices.removeValue(forKey: frame.tag)
            self.changes.send(frame.tag)
        }
    }

    private func add(_ request: ApprovalRequestWire) {
        guard entries[request.id] == nil else { return }
        // A request this process already answered never comes back as waiting.
        var state: ApprovalAnswerState = .pending
        if answered.contains(request.id) {
            if let text = refusalTexts[request.id] { state = .notSent(text) } else { state = .inFlight(.deny) }
        }
        entries[request.id] = ApprovalEntry(request: request, state: state)
        order[request.tag, default: []].append(request.id)
        waitOwner[request.toolUseId] = request.id
        noteFormOffered(for: request)   // before the status goes out: a listening card reads it
        setStatus(.awaiting, for: request)
    }

    /// The daemon's list is the truth: add what it holds that we don't, and drop what we
    /// show that it no longer holds.
    private func replaceAll(with requests: [ApprovalRequestWire]) {
        // Set before any `changes` event goes out, so the first publish that follows is the baseline.
        hasHandledSnapshot = true
        let held = Set(requests.map(\.id))
        var touched = Set<String>()
        for (id, entry) in entries where !held.contains(id) && !entry.isEnded {
            forgetAwaiting(entry.request)   // before `remove`: it forgets who owned the wait
            remove(id)
            touched.insert(entry.request.tag)
        }
        for request in requests where entries[request.id] == nil {
            add(request)
            touched.insert(request.tag)
        }
        touched.forEach { changes.send($0) }
        snapshotHandled.send()
    }

    private func end(_ id: String, text: String) {
        guard var entry = entries[id], !entry.isEnded else { return }
        refusalTexts[id] = nil
        refusedKinds[id] = nil
        entry.state = .ended(text)
        entries[id] = entry
        changes.send(entry.request.tag)
        schedule(Self.outcomeVisibleSeconds) { [weak self] in
            guard let self, let gone = self.entries[id], gone.isEnded else { return }
            self.remove(id)
            self.changes.send(gone.request.tag)
        }
    }

    private func refused(_ frame: ApprovalAnswerRefusedFrame) {
        guard let entry = entries[frame.requestId], !entry.isEnded else { return }
        switch frame.code {
        case .alreadyResolved:
            // The resolved frame may have been lost: the refusal says how it ended. The first ending
            // stands, so a resolved frame that did arrive first is never overwritten.
            // A device's name was noted as its `approval_resolved` was decoded, which can be before this refusal
            // is handled: peek, so the resolved frame still takes it.
            let device = ApprovalDeviceAnswers.shared.peek(frame.requestId)
            endWait(of: entry.request, outcome: frame.outcome, atMs: UInt64(Date().timeIntervalSince1970 * 1000),
                    device: device)
            end(frame.requestId, text: Self.alreadyResolvedText(outcome: frame.outcome, device: device))
        case .unknownRequest:
            forgetAwaiting(entry.request)
            forgetChoice(for: entry.request)   // it ended unanswered as far as we know: no "Answered"
            end(frame.requestId, text: "Already resolved")
        case .notOperatorApp:
            hold(frame.requestId, text: "Not sent: Nostromo isn't verified as the operator (run make mac-install)")
        case .requiresSecureConnection:
            hold(frame.requestId, text: "Not sent: this connection can't answer approvals")
        case .invalidAnswer:
            hold(frame.requestId, text: "Not sent: the daemon refused these answers")
        case .invalidRule:
            hold(frame.requestId, text: "Not sent: the daemon refused this session rule")
        case .ruleRefused, .ruleWriteFailed, .rulesQuarantined, .ruleLimit:
            let why = PersistedRulesText.refusalText(code: frame.code, reason: frame.reason) ?? "the daemon refused this rule"
            hold(frame.requestId, text: "Not sent: \(why)")
        case .unknown:
            hold(frame.requestId, text: "Not sent: the daemon refused the answer")
        }
    }

    private func hold(_ id: String, text: String) {
        guard var entry = entries[id] else { return }
        if answered.contains(id) { refusalTexts[id] = text }
        if case .inFlight(let kind) = entry.state { refusedKinds[id] = kind }
        forgetChoice(for: entry.request)   // the answer was not taken: the record must not say it was
        entry.state = .notSent(text)
        entries[id] = entry
        statusChanges.send(entry.request.toolUseId)   // a record reads "not accepted" now
        changes.send(entry.request.tag)
    }

    private func remove(_ id: String) {
        guard let entry = entries.removeValue(forKey: id) else { return }
        collapsed.remove(id)
        if waitOwner[entry.request.toolUseId] == id { waitOwner.removeValue(forKey: entry.request.toolUseId) }
        order[entry.request.tag]?.removeAll { $0 == id }
        if order[entry.request.tag]?.isEmpty == true { order.removeValue(forKey: entry.request.tag) }
    }
}


/// Who answered a held question from a device, by request id. The daemon's `approval_resolved` frame carries
/// `by_device`; NostromoKit's frame type has no field for it, so `NostromodClient` notes it here as the frame
/// is decoded and the store reads it when the request ends. Entries are taken once, and the table is bounded.
final class ApprovalDeviceAnswers {
    static let shared = ApprovalDeviceAnswers()
    private let lock = NSLock()
    private var names: [String: String] = [:]
    private var order: [String] = []
    private static let limit = 64

    func record(_ requestId: String, device: String) {
        lock.lock(); defer { lock.unlock() }
        if names.updateValue(device, forKey: requestId) == nil { order.append(requestId) }
        while order.count > Self.limit { names[order.removeFirst()] = nil }
    }

    /// The name noted for `requestId`, left in place for `take`.
    func peek(_ requestId: String) -> String? {
        lock.lock(); defer { lock.unlock() }
        return names[requestId]
    }

    func take(_ requestId: String) -> String? {
        lock.lock(); defer { lock.unlock() }
        order.removeAll { $0 == requestId }
        return names.removeValue(forKey: requestId)
    }
}

/// The words for an answer a device gave.
enum ApprovalDeviceText {
    static func answeredFrom(_ device: String) -> String { "Answered from \(device)" }

    /// "Allowed from Ada's iPhone · 2:47 pm".
    static func allowedFrom(device: String, atMs: UInt64, timeZone: TimeZone = .current,
                            locale: Locale = .current) -> String {
        "Allowed from \(device) · \(clock(atMs: atMs, timeZone: timeZone, locale: locale))"
    }

    static func deniedFrom(device: String, atMs: UInt64, timeZone: TimeZone = .current,
                           locale: Locale = .current) -> String {
        "Denied from \(device) · \(clock(atMs: atMs, timeZone: timeZone, locale: locale))"
    }

    /// A Mac answer that lost the race: "Already allowed from <device>". Nil for an outcome a device cannot
    /// produce (the plain "Already …" text then stands).
    static func alreadyFrom(outcome: String?, device: String) -> String? {
        switch outcome {
        case "allowed_once": return "Already allowed from \(device)"
        case "denied": return "Already denied from \(device)"
        default: return nil
        }
    }

    /// `at_ms` in the short time style of `locale` ("2:47 pm").
    static func clock(atMs: UInt64, timeZone: TimeZone = .current, locale: Locale = .current) -> String {
        let formatter = DateFormatter()
        formatter.locale = locale
        formatter.timeZone = timeZone
        formatter.timeStyle = .short
        formatter.dateStyle = .none
        formatter.amSymbol = "am"
        formatter.pmSymbol = "pm"
        // A narrow no-break space before the marker (newer macOS) reads as a plain space.
        return formatter.string(from: Date(timeIntervalSince1970: TimeInterval(atMs) / 1000))
            .replacingOccurrences(of: "\u{202F}", with: " ")
    }

    /// The audit log marks a device's answer as `by_window == "device:<name>"`.
    static func device(inLogRow row: ApprovalsLogRow) -> String? {
        guard let by = row.byWindow, by.hasPrefix("device:") else { return nil }
        let name = String(by.dropFirst("device:".count))
        return name.isEmpty ? nil : name
    }

    /// The log's Outcome column.
    static func outcomePhrase(_ row: ApprovalsLogRow, withholding: Bool = false) -> String {
        if let device = device(inLogRow: row) {
            switch row.outcome {
            case "allowed_once": return "Allowed from \(device)"
            case "denied": return "Denied from \(device)"
            case "answered": return answeredFrom(device)
            default: break   // a device never produces any other outcome: the name is not shown
            }
        }
        return ApprovalsLogText.outcomePhrase(row, withholding: withholding)
    }

    /// The log's window column: a device's answer reads in the Outcome column instead.
    static func byWindow(_ row: ApprovalsLogRow) -> String {
        device(inLogRow: row) == nil ? (row.byWindow ?? "") : ""
    }
}
