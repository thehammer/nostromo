#if !os(tvOS)
// Not compiled for tvOS: the Apple TV is read-only (no Secure Enclave key, no push, no state-changing sender).
// Pinned by Tests/NostromoKitTests/TvOSSurfaceTests.swift.
// NostromoKit — HostedChatActions.swift
//
// What the operator sends into one hosted focus from this device, and where each message stands:
// the outgoing side of the chat, kept apart from `HostedChatStore`, which stays read-only. One
// per `(host, tag)`; `DaemonStore` replaces it together with the chat store.
//
// Each message goes through (A10-A12):
//
//   Sending → (Queued on <host>) → Delivered | Taken back on <host> | Not sent
//
// and ends in exactly one terminal state. A Not sent message puts its text back in the box and
// can be retried. The phone never sends on its own: a message is transmitted because the operator
// tapped Send (or Retry), only while the app is in the foreground, and never later than 110
// seconds after the tap, by the monotonic clock (so a changed wall clock cannot revive or kill it).
// Retry re-sends the identical signed envelope (same action id, same `created_at_ms`); after 110
// seconds it puts the text back as a new draft instead.
//
// A message "may have reached" the host when the host recorded it and stopped before it said how it
// ended: its text is NOT put back in the box (sending from the box would make a new action id and
// lose at-most-once); it stays in the list, and only a retry of the same envelope is offered.
// A message with no answer 110 seconds after the tap is in doubt too, link up or not.
//
// A message that was sent when the link dropped is in doubt. On reconnect the phone asks the host
// where it stands (one status read for the in-doubt ids): the answer is Delivered, Queued, Taken
// back or Not sent, or "never received", which allows Retry under 110 s and says Expired after.
// Nothing is re-sent for it without a tap.
//
// Unsent text is the draft, persisted per `(host, tag)` by `ActDraftStore` (24 hours at most).
//
// Pictures. The tray (memory only, never the draft store) goes with the next Send; the pictures a
// send takes are removed from it by identity, so one added while the send is unlocking stays for the
// next message. A message's picture bytes live in its envelope (and a stash, to put them back in the
// tray when it is Not sent) only while that same envelope may still go again: they are dropped at
// Delivered / Taken back, when it is finished, trimmed or dismissed, 110 s after the tap, on a
// refusal a resend cannot change, once its resends are spent, and (for a chat not on screen) on
// memory pressure. The primary forwards a picture message at most `OutgoingMessage.maxPictureResends`
// more times; after that Retry is not offered. Thumbnails stay with the row.

import Foundation
import Combine
import os

private let log = Logger(subsystem: "com.hammer.nostromo.ios", category: "ActActions")

@MainActor
public final class HostedChatActions: ObservableObject {

    /// The most a message may be, in Unicode scalars.
    public static let maxScalars = 8_000
    /// How many messages are kept in the list (the oldest terminal ones go first).
    public static let maxMessages = 20

    /// What `send(text:)` did.
    public enum SendStart: Equatable {
        /// The send is under way: the operator is asked for Face ID or the passcode first if no
        /// Act session is open, and the message appears once that passes.
        case started
        /// The text itself cannot be sent.
        case invalid(NotSentReason)
        case unavailable(SendAvailability)
        /// A send of this box is already unlocking, signing or being transmitted: nothing was done.
        case busy
        /// Pictures are in the tray but this primary or host no longer takes them: nothing was done.
        case imagesUnavailable(AttachAvailability)
        /// The pictures in the tray no longer fit what the host takes: nothing was done.
        case picturesOverLimits
    }

    /// Whether a picture may be attached to this box now, and if not, why.
    public enum AttachAvailability: Equatable {
        case ok
        /// The primary's Welcome does not list the picture feature.
        case primaryTooOld
        /// The focus's device gate carries no `images` (the host's daemon is too old).
        case hostTooOld
        /// Sending itself is not available (the box shows why).
        case sendUnavailable(SendAvailability)
    }

    /// What `attach(_:)` did.
    public enum AttachOutcome: Equatable {
        case attached
        case unavailable(AttachAvailability)
        case refused(TrayRefusal)
    }

    /// What `answer(question:option:)` did.
    public enum AnswerStart: Equatable {
        case started
        /// An answer to this question is already unlocking, signing or waiting for its result.
        case busy
        case unavailable(SendAvailability)
    }

    @Published public private(set) var messages: [OutgoingMessage] = []
    /// The unsent text of the box lives in its own object, so a keystroke redraws only the composer,
    /// not everything that observes this actions object.
    public let composerDraft: ComposerDraft
    /// The unsent text of the box. Setting it keeps it (per `(host, tag)`). Deliberately NOT
    /// `@Published`: it forwards to `composerDraft`, and `objectWillChange` here stays quiet.
    public var draft: String {
        get { composerDraft.text }
        set { composerDraft.text = newValue }
    }
    /// The pictures waiting for Send. Kept per focus like the draft (it survives a width-class change),
    /// in memory only: `ActDraftStore` never sees it.
    @Published public private(set) var imageTray = ImageTray()
    /// What pictures this focus's host takes, from its latest device gate (nil: none).
    @Published public private(set) var imageLimitsWire: ImageLimitsWire?
    /// The Stop of this focus that is under way or last finished.
    @Published public private(set) var stopProgress: ControlProgress?
    /// Where each answer sent from here stands.
    @Published public private(set) var answerProgress: [QuestionKey: ControlProgress] = [:]
    /// Where the answer to each waiting prompt (by card id) stands. No entry: not answered, the
    /// card is as the host sent it.
    @Published public private(set) var approvalProgress: [String: ApprovalChoiceState] = [:] {
        didSet { onApprovalProgress?() }
    }

    /// The store's current cards and gate, asked again after Face ID returns and before anything is
    /// signed. Wired by whoever owns both. With none the answer cannot be re-checked, and Allow signs nothing.
    public var approvalSource: (@MainActor () -> (cards: [ApprovalCardWire], gate: ApprovalsGate))?
    /// The card id `ApprovalSequence` marks current for this chat right now, nil when none is. The ONE
    /// card this phone may answer: asked at the tap, so a card that is not current (a "Next" card, a
    /// stale one, any id) is refused whoever calls. With none wired nothing is answerable.
    public var approvalCurrentCardId: (@MainActor () -> String?)?
    /// How the stall behind a card ended (`approved` or `denied`), nil while it still waits or when
    /// nothing is wired. Asked first by the re-check after Face ID: a card an answer keeps on screen
    /// is not current once its stall has ended.
    public var approvalStallEnd: (@MainActor (String) -> StallState?)?
    /// Told whenever an answer's progress changes (the store keeps a card this phone is answering).
    public var onApprovalProgress: (@MainActor () -> Void)?
    /// Whether the focus's device gate is open and what is shown is current: fed by `DaemonStore`.
    /// A send of this box is between the tap and its message being transmitted (or dropped): a
    /// second tap is refused so two taps never mint two action ids.
    @Published public private(set) var sendInFlight = false
    @Published public private(set) var gateOpen = true
    @Published public private(set) var chatCurrent = true
    /// Each chat view that draws this focus's cards registers its own token with whether it is shown.
    /// The screen is shown when at least one registered token is shown, so a stale disappear from an old
    /// view (a rebuilt chat area, a replaced store) or another window leaving cannot hide a live one.
    /// Fail closed: nothing registered means not shown.
    private var screenTokens: [UUID: Bool] = [:]
    /// Goes up whenever a shown screen stops being shown or its token is removed. `answerApproval`
    /// records it at the tap; if it moved by the time Face ID returns, nothing is signed.
    public private(set) var screenLeftCount = 0
    public var screenShown: Bool { screenTokens.values.contains(true) }

    public let host: String
    public let tag: String

    private let actClient: DeviceActClient
    private let actStore: DeviceActStore
    private let session: ActSession
    private let clock: ActClock
    private let transport: any DaemonTransport
    private let drafts: ActDraftStore?
    private var connected: Bool
    private var cancellables = Set<AnyCancellable>()
    /// Questions whose answer is between the tap and its transmit (or drop). Announced like a published
    /// property: a question card compares a snapshot of it, so an answer that ends without a result must
    /// still redraw the card off "Sending…".
    private var answersInFlight: Set<QuestionKey> = [] {
        willSet { objectWillChange.send() }
    }
    private var retired = false
    /// The pictures of each message that may still be retried (or that went back to the tray while
    /// it can be), by action id. Dropped as soon as the message cannot be retried.
    private var pictureStash: [String: [PreparedImage]] = [:]
    /// Wakes when the oldest message still holding picture bytes reaches 110 s, to drop them.
    private var pictureExpiryTask: Task<Void, Never>?
    private var pictureExpiryAt: ContinuousClock.Instant?
    /// What each control action (Stop, answer) was for.
    private var controls: [String: ControlTarget] = [:]
    /// Stops and answers that were sent and not answered when the link dropped.
    private var controlsInDoubt: Set<String> = []
    /// When each control (Stop, answer) was tapped, on the monotonic clock.
    private var controlTapped: [String: ContinuousClock.Instant] = [:]
    /// Ids already asked about because no answer came in time (asked once, not every check).
    private var overdueAsked: Set<String> = []
    private var overdueTask: Task<Void, Never>?
    /// How often the overdue check runs while something is waiting for an answer.
    static let overdueCheckInterval: Duration = .seconds(5)

    private enum ControlTarget {
        case stop
        case answer(QuestionKey)
    }

    /// A signed Allow or Deny that is out or waiting for a connection.
    private struct ApprovalSend {
        let cardId: String
        let answer: ApprovalChoice
        let envelope: ActEnvelope
        let signedAt: ContinuousClock.Instant
        var transmitted: Bool
        var asked = false
    }
    private var approvalSends: [String: ApprovalSend] = [:]
    /// The host's transcript window as last seen, and the (turn id, part) slots already paired with a
    /// message that has finished.
    private var windowTurns: [DaemonTurn] = []
    private var pairedSlots: Set<Slot> = []
    private struct Slot: Hashable { let turnId: String; let part: Int }

    public init(host: String, tag: String, transport: any DaemonTransport, client: DeviceActClient,
                store: DeviceActStore, session: ActSession, clock: ActClock, drafts: ActDraftStore?) {
        self.host = host
        self.tag = tag
        self.transport = transport
        self.actClient = client
        self.actStore = store
        self.session = session
        self.clock = clock
        self.drafts = drafts
        self.connected = transport.connected
        self.composerDraft = ComposerDraft(host: host, tag: tag, store: drafts)
        transport.framePublisher
            .receive(on: RunLoop.main)
            .sink { [weak self] frame in MainActor.assumeIsolated { self?.handle(frame) } }
            .store(in: &cancellables)
        transport.connectedPublisher
            .removeDuplicates()
            .receive(on: RunLoop.main)
            .sink { [weak self] up in MainActor.assumeIsolated { self?.connectionChanged(up) } }
            .store(in: &cancellables)
        // The box follows the grant: a change in the Act store is a change here.
        store.objectWillChange
            .sink { [weak self] _ in self?.objectWillChange.send() }
            .store(in: &cancellables)
        // And the Face ID prompt: Send and the choices are off while it is up.
        session.objectWillChange
            .sink { [weak self] _ in self?.objectWillChange.send() }
            .store(in: &cancellables)
    }

    // MARK: - Availability

    public var canSend: SendAvailability {
        if actStore.tier != .act { return .watch }
        if !actStore.canAct || !actClient.primaryServesAct { return .noAct }
        if !actStore.hostsAccepted.contains(host) { return .notAccepted(host: host) }
        if !gateOpen { return .focusClosed }
        if !chatCurrent { return .notCurrent }
        return .ok
    }

    /// Whether a picture may be attached: the primary and the host both take pictures, and sending is open.
    public var attachAvailability: AttachAvailability {
        let availability = canSend
        if availability != .ok { return .sendUnavailable(availability) }
        if !actClient.primaryServesImages { return .primaryTooOld }
        if imageLimitsWire == nil { return .hostTooOld }
        return .ok
    }

    /// The limits a picture is prepared and the tray held to: the smaller of the gate's and the Kit's.
    public var imageLimits: DeviceImageLimits { DeviceImageLimits(gate: imageLimitsWire) }

    /// Puts a prepared picture in the tray. Attaching never sends.
    @discardableResult
    public func attach(_ prepared: PreparedImage) -> AttachOutcome {
        let availability = attachAvailability
        guard availability == .ok else { return .unavailable(availability) }
        imageTray.limits = imageLimits
        if let refusal = imageTray.add(prepared) { return .refused(refusal) }
        return .attached
    }

    /// The operator removed a picture from the tray.
    public func removeImage(at index: Int) {
        imageTray.remove(at: index)
    }

    /// Why the pictures waiting cannot go as they are, nil when they can (or none wait). The tray is
    /// kept so he can remove them; Send with pictures stays off meanwhile.
    public var trayProblem: TrayProblem? {
        guard !imageTray.isEmpty else { return nil }
        switch attachAvailability {
        case .primaryTooOld, .hostTooOld: return .notTakingPictures
        case .ok, .sendUnavailable: break
        }
        return imageTray.fitsLimits ? nil : .overLimits
    }

    /// Memory pressure, for a chat that is not on screen: the tray and every message's picture bytes
    /// go. Thumbnails stay with the rows; a message that held them can no longer be retried.
    public func dropPictureBytes() {
        imageTray.clear()
        pictureStash = [:]
        for i in messages.indices where messages[i].envelope.carriesImageData {
            messages[i].envelope = messages[i].envelope.withoutImageData()
        }
        schedulePictureExpiry()
    }

    /// The primary's clock now, in ms (what a card's deadline is measured on).
    public var primaryNowMs: UInt64 { clock.createdAtMs() }

    /// Whether the Face ID / passcode prompt for an action is up.
    public var isUnlocking: Bool { session.state == .unlocking }

    /// Whether the primary serves Act at all (the box says so when it does not).
    public var primaryServesAct: Bool { actClient.primaryServesAct }

    /// Something is being signed here, or was signed, has no answer and can still be sent. Past its
    /// window an action is only asked about, never sent again, so a reconnect cannot lose it (and a
    /// result that never comes does not count for good).
    var awaitsHost: Bool {
        sendInFlight || !answersInFlight.isEmpty
            || approvalProgress.values.contains(.authenticating)
            || messages.contains { $0.state == .sending && clock.isWithinWindow(since: $0.tappedAt) }
            || controlTapped.values.contains { clock.isWithinWindow(since: $0) }
            || approvalSends.values.contains { clock.isWithinApproveWindow(since: $0.signedAt) }
    }

    /// Whether an answer to `key` is unlocking, signing or waiting for its result.
    public func answerInFlight(_ key: QuestionKey) -> Bool {
        answersInFlight.contains(key) || answerProgress[key]?.state == .sending
    }

    /// Whether Retry would do anything for this message now: the Kit's own rule for `retry(id:)`.
    /// It is not offered for a message that may have reached the host once 110 s have passed (only
    /// the same envelope may go, and it can no longer), or while the box may not send.
    /// A message with pictures also needs its bytes still kept and a resend the primary will forward.
    public func canRetry(_ message: OutgoingMessage) -> Bool {
        guard case .notSent(let reason) = message.state, canSend == .ok else { return false }
        if !Self.picturesMayGoAgain(message) { return false }
        if reason == .mayHaveReached { return clock.isWithinWindow(since: message.tappedAt) }
        return true
    }

    /// The line the pictures in the tray add to the message (`SourceHostLine`), nil when none. Shown
    /// under the tray before Send, and the very text `send` signs.
    public var sourceHostLine: String? {
        SourceHostLine.sourceLine(pictures: imageTray.images, destination: host, primaryName: primaryHostName)
    }

    /// The primary's real host name, when the phone knows it. Today nothing tells it: the primary's
    /// Welcome carries no host name and the pairing record's `name` is this phone's own. Nil makes
    /// the source line say `the primary host`; set it only to a name the primary itself reported.
    public var primaryHostName: String?

    /// The text that would go now: the draft with the tray's source line (see `outgoingText`).
    public var outgoingText: String {
        Self.outgoingText(typed: draft, hasPictures: !imageTray.isEmpty, sourceLine: sourceHostLine)
    }

    /// The message text: what he typed, then `sourceLine` on its own line after it. With nothing typed
    /// and pictures: the line alone, or, with no line, the Mac's own "(image attached)". The ONE place
    /// the text is assembled, for the preview, the limit and the signature alike.
    public static func outgoingText(typed: String, hasPictures: Bool, sourceLine: String?) -> String {
        guard hasPictures else { return typed }
        if typed.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { return sourceLine ?? ActCopy.imageOnlyText }
        guard let sourceLine else { return typed }
        return typed + "\n" + sourceLine
    }

    /// The reason a text cannot be sent as it is, nil when it can: not blank, at most 8,000
    /// Unicode scalars, and not a slash command (those stay on the host).
    public static func problem(with text: String) -> NotSentReason? {
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        if trimmed.isEmpty { return .empty }
        if text.unicodeScalars.count > maxScalars { return .tooLong }
        if trimmed.hasPrefix("/") { return .slashCommand }
        return nil
    }

    /// What a message's status line says.
    public func statusText(for message: OutgoingMessage) -> String {
        switch message.state {
        case .sending:               return ActCopy.sending
        case .queued:                return ActCopy.queued(host: host)
        case .delivered:             return ActCopy.delivered
        case .takenBack:             return ActCopy.takenBack(host: host)
        case .notSent(let reason):
            // Pictures that can no longer go again: say so plainly, unless the reason already does.
            if reason != .mayHaveReached, !reason.cannotSucceedOnResend, !Self.picturesMayGoAgain(message) {
                return ActCopy.notSentNoRetry
            }
            return ActCopy.text(for: reason, host: host, device: actStore.deviceName)
        }
    }

    /// False for a message with pictures whose bytes are gone or whose resends are spent.
    private static func picturesMayGoAgain(_ message: OutgoingMessage) -> Bool {
        message.images.isEmpty || (!message.resendsSpent && message.envelope.carriesImageData)
    }

    // MARK: - Feeding

    /// `DaemonStore` tells whether the chat is current and its device gate open.
    /// `DaemonStore` tells what pictures the focus's host takes (the gate's `images`).
    public func update(imageLimits: ImageLimitsWire?) {
        guard imageLimitsWire != imageLimits else { return }
        imageLimitsWire = imageLimits
        imageTray.limits = self.imageLimits
    }

    /// A hosted chat view (by its own token) tells whether the screen that draws the cards is on screen.
    public func setScreenShown(_ shown: Bool, token: UUID) {
        if screenTokens[token] == true, !shown { screenLeftCount += 1 }
        screenTokens[token] = shown
    }

    /// A hosted chat view went away: only its own token goes.
    public func removeScreen(token: UUID) {
        if screenTokens[token] == true { screenLeftCount += 1 }
        screenTokens[token] = nil
    }

    public func update(chatCurrent: Bool, gateOpen: Bool) {
        if self.chatCurrent != chatCurrent { self.chatCurrent = chatCurrent }
        if self.gateOpen != gateOpen { self.gateOpen = gateOpen }
    }

    /// How many turns may start after a message was delivered, with none of them the message, before
    /// it is finished without ever having been matched.
    static let turnsBeforeUnmatchedIsFinished = 3

    /// The host's transcript window as it is now. A delivered message is finished (removed) once a
    /// turn of this device with its text is in the window, one message per turn (a merged turn
    /// answers each of its parts), oldest first; or, if no turn ever matched, once the window has
    /// moved past it: none of the turns it held at delivery remain, or three turns that were not
    /// there at delivery have arrived. A message that is sending, queued or not sent is never
    /// touched. Removing a finished message is not an event: nothing buzzes.
    public func reconcile(turns: [DaemonTurn]) {
        guard !retired else { return }
        windowTurns = turns
        finishDeliveredMessages()
    }

    public func handle(_ frame: HostedServerMsg) {
        guard !retired, case .deviceActResult(let result) = frame.msg else { return }
        clock.sync(serverTimeMs: result.serverTimeMs)
        if let send = approvalSends[result.actionId] {
            applyApproval(result, send: send)
        } else if let target = controls[result.actionId] {
            applyControl(result, target: target)
        } else if let index = messages.firstIndex(where: { $0.id == result.actionId }) {
            applyMessage(result, at: index)
        }
    }

    /// The link went up or down. Down: what was sent and not answered is in doubt. Up: ask the
    /// host where those stand.
    public func connectionChanged(_ up: Bool) {
        guard !retired else { return }
        connected = up
        if !up {
            for i in messages.indices where !messages[i].state.isTerminal && messages[i].transmitted {
                messages[i].inDoubt = true
            }
            controlsInDoubt.formUnion(controls.keys)
        } else {
            resendApprovals()
            askAboutDoubtful()
        }
    }

    /// The app is in the foreground again: a message that never went out is Not sent (Expired when
    /// it is past 110 s) at once, and nothing is sent for it. What went and is in doubt is asked
    /// about when the link is back.
    public func didBecomeActive() {
        guard !retired else { return }
        checkOverdue()
        releaseImageData()
        for i in messages.indices where !messages[i].state.isTerminal && !messages[i].transmitted {
            fail(at: i, clock.isWithinWindow(since: messages[i].tappedAt) ? .noConnection : .expired)
        }
        askAboutDoubtful()
    }

    // MARK: - Send

    /// The operator tapped Send. Asks for Face ID or the passcode when no Act session is open; the
    /// message appears once that passes and is dropped (the text stays in the box) when it fails.
    @discardableResult
    public func send(text: String) -> SendStart {
        let availability = canSend
        guard availability == .ok else { return .unavailable(availability) }
        let pictures = imageTray.images
        let outgoing = Self.outgoingText(typed: text, hasPictures: !pictures.isEmpty,
                                         sourceLine: SourceHostLine.sourceLine(pictures: pictures, destination: host,
                                                                  primaryName: primaryHostName))
        if !pictures.isEmpty {
            let attach = attachAvailability
            guard attach == .ok else { return .imagesUnavailable(attach) }
            guard imageTray.fitsLimits else { return .picturesOverLimits }
        }
        if let problem = Self.problem(with: outgoing) { return .invalid(problem) }
        // One send at a time: a second tap while the first is unlocking, signing or going out would
        // mint a second action id (at-most-once does not cover two ids).
        guard !sendInFlight else { return .busy }
        sendInFlight = true
        let tapped = clock.now()
        let typed = text
        session.perform({ [weak self] signer in
            await self?.transmitNew(typed: typed, text: outgoing, pictures: pictures, tappedAt: tapped,
                                    signer: signer)
            self?.sendInFlight = false
        }, onDrop: { [weak self] in self?.sendInFlight = false })
        return .started
    }

    /// The operator tapped Retry on a Not sent message: its identical envelope goes again while it
    /// is under 110 s old; after that the text comes back as a new draft.
    public func retry(id: String) {
        guard let index = messages.firstIndex(where: { $0.id == id }),
              case .notSent = messages[index].state else { return }
        // Pictures go again only while their bytes are kept and the primary would forward them.
        guard Self.picturesMayGoAgain(messages[index]) else { return }
        // A stale timestamp cannot succeed on resend: after `expired` / `clock_skew` the text is a new
        // draft (a refused action is not recorded as seen, so a new id is safe).
        if case .notSent(.expired) = messages[index].state {
            fail(at: index, .expired)
            return
        }
        guard clock.isWithinWindow(since: messages[index].tappedAt) else {
            // "May have reached" is never turned into a new draft: only the same envelope may go.
            if case .notSent(.mayHaveReached) = messages[index].state { return }
            fail(at: index, .expired)
            return
        }
        // Retry is held to the same availability as Send: with the grant gone, another key
        // confirmed, the focus switched off or the host not accepting, nothing is signed or sent.
        guard canSend == .ok else { return }
        session.perform { [weak self] _ in await self?.resend(id: id) }
    }

    /// Removes a message from the list (the operator dismisses it).
    public func discard(id: String) {
        messages.removeAll { $0.id == id }
        releaseImageData()
    }

    // MARK: - Stop and answer

    /// The operator tapped Stop for the running turn (`turnId`, when it is known).
    public func stop(turnId: String?) {
        guard canSend == .ok else { return }
        let tapped = clock.now()
        session.perform { [weak self] signer in
            guard let self, await self.mayProceed(tappedAt: tapped) else { return }
            do {
                let envelope = try self.actClient.signStop(host: self.host, tag: self.tag, turnId: turnId, signer: signer)
                self.begin(control: envelope, target: .stop)
            } catch {}
        }
    }

    /// The operator chose `option` of `question`. One answer per question at a time: a second tap
    /// while the first is unlocking, signing or waiting for its result is refused.
    @discardableResult
    public func answer(question: QuestionKey, option: QuestionOption) -> AnswerStart {
        let availability = canSend
        guard availability == .ok else { return .unavailable(availability) }
        guard !answerInFlight(question) else { return .busy }
        answersInFlight.insert(question)
        let tapped = clock.now()
        session.perform({ [weak self] signer in
            guard let self else { return }
            defer { self.answersInFlight.remove(question) }
            guard await self.mayProceed(tappedAt: tapped) else { return }
            do {
                let envelope = try self.actClient.signAnswer(host: self.host, tag: self.tag, question: question,
                                                             option: option, signer: signer)
                self.begin(control: envelope, target: .answer(question))
            } catch {}
        }, onDrop: { [weak self] in self?.answersInFlight.remove(question) })
        return .started
    }

    // MARK: - Answering a waiting prompt

    /// What `answerApproval` did.
    public enum ApprovalStart: Equatable {
        case started
        /// An answer to this card is already authenticating or waiting for its result.
        case busy
        /// This card cannot be answered so (gate closed, Allow on a card that does not allow it).
        case unavailable
    }

    /// The operator tapped Allow once or Deny on `card`.
    ///
    /// Allow always asks for Face ID (or the passcode) afresh, with a context that is never the Act
    /// session's, and signs with a key loaded for that one context. Cancelling sends nothing and
    /// leaves the card as it was. Deny asks nothing inside an open Act session, and opens one (D3)
    /// when none is. What is signed is `card.localDigest`, the digest of what the phone drew.
    @discardableResult
    public func answerApproval(card: ApprovalCardModel, answer: ApprovalChoice) -> ApprovalStart {
        let cardId = card.card.cardId
        // Only the current card is answerable, Allow or Deny: refused with nothing signed, sent or shown.
        guard approvalCurrentCardId?() == cardId else { return .unavailable }
        guard canSend == .ok, card.gate == .open else { return .unavailable }
        // Allow asks for Face ID: not when no screen shows the card.
        if answer == .allowOnce, !screenShown { return .unavailable }
        if answer == .allowOnce, !card.allowAvailable(atMs: clock.createdAtMs()) { return .unavailable }
        guard approvalProgress[cardId]?.isInFlight != true else { return .busy }
        approvalProgress[cardId] = .authenticating
        let drop: @MainActor () -> Void = { [weak self] in self?.clearAuthenticating(cardId) }
        switch answer {
        case .allowOnce:
            let leftAtTap = screenLeftCount
            Task { @MainActor [weak self] in await self?.allow(card: card, screenLeftAtTap: leftAtTap) }
        case .deny:
            session.perform({ [weak self] signer in
                guard let self else { return }
                guard await self.session.waitUntilActive(), !self.retired else { drop(); return }
                self.signAndSend(card: card, answer: .deny, signer: signer)
            }, onDrop: drop)
        }
        return .started
    }

    /// The operator pressed the Deny-only screen's one button: Deny for every card of `cards` (the cards that
    /// screen drew), behind ONE fresh authentication (never the open Act session's). Each card is
    /// signed on its own over `localDigest`, the digest of what was drawn, after the card is checked once more
    /// against the store: one that ended, or is gone, is not signed and says why. Deny only: there is no
    /// Allow counterpart, and a card of `cards` that is Deny-only is as deniable as any other.
    @discardableResult
    public func denyAll(cards: [ApprovalCardModel]) -> ApprovalStart {
        guard canSend == .ok else { return .unavailable }
        let open = cards.filter { $0.gate == .open }
        guard !open.isEmpty else { return .unavailable }
        let batch = open.filter { approvalProgress[$0.card.cardId]?.isInFlight != true }
        guard !batch.isEmpty else { return .busy }
        for card in batch { approvalProgress[card.card.cardId] = .authenticating }
        Task { [weak self] in await self?.deny(batch: batch) }
        return .started
    }

    /// A fresh authentication (never the open Act session's: a Deny from a notification always asks), a
    /// signer for that context alone, one signature per card, then the context is dropped.
    private func deny(batch: [ApprovalCardModel]) async {
        func clearAll() { for card in batch { clearAuthenticating(card.card.cardId) } }
        guard let context = await session.authenticateForAllow(reason: ActCopy.denyReason(host: host, count: batch.count)) else { clearAll(); return }
        defer { context.invalidate() }
        guard await session.waitUntilActive(), !retired else { clearAll(); return }
        guard let signer = session.signer(with: context) else { clearAll(); return }
        for card in batch { denyAfterAuthentication(card, signer: signer) }
    }

    private func denyAfterAuthentication(_ card: ApprovalCardModel, signer: any ActSigner) {
        let id = card.card.cardId
        if let end = approvalStallEnd?(id) {
            approvalProgress[id] = clock.createdAtMs() >= card.card.deadlineAtMs ? .refused(.timedOut)
                : (end == .approved ? .answeredElsewhere(by: host) : .refused(.notPending))
            return
        }
        guard approvalSource?().cards.contains(where: { $0.cardId == id }) == true else {
            approvalProgress[id] = .refused(.notPending)
            return
        }
        if clock.createdAtMs() >= card.card.deadlineAtMs {
            approvalProgress[id] = .refused(.timedOut)
            return
        }
        signAndSend(card: card, answer: .deny, signer: signer)
    }

    /// What the approval card's haptics watch: the current card's id, the cards already seen, whether the
    /// app is active and this phone's own answers. Ids and answer phases only; no request text.
    public func approvalFeedbackSnapshot(currentCardId: String?, seenCardIds: Set<String>,
                                         appActive: Bool) -> ApprovalFeedback.Snapshot {
        ApprovalFeedback.Snapshot(currentCardId: currentCardId, seenCardIds: seenCardIds, appActive: appActive,
                                  answers: approvalProgress)
    }

    /// Whether this phone has an answer to the card in flight or accepted: the card stays on screen
    /// (read-only, with its outcome) even once its stall is no longer waiting.
    public func keepsCard(cardId: String) -> Bool {
        switch approvalProgress[cardId] {
        case .authenticating?, .sent?, .answered?: return true
        default: return false
        }
    }

    /// What the card's status line says for its answer, nil when it has none.
    public func approvalStatusText(cardId: String, denyOnly: ApprovalDenyOnly?) -> String? {
        guard let state = approvalProgress[cardId] else { return nil }
        let device = actStore.deviceName
        switch state {
        case .authenticating:                 return nil
        case .sent:                           return ActCopy.approvalSent
        case .answered(let answer):
            return answer == .allowOnce ? ActCopy.allowedFrom(device: device) : ActCopy.deniedFrom(device: device)
        case .answeredElsewhere(let by):      return ActCopy.answeredOn(by)
        case .refused(let reason):
            return ActCopy.approvalRefusal(reason, host: host, device: device, denyOnly: denyOnly)
        case .expired:                        return ActCopy.approvalExpired
        case .notSent(let reason):            return ActCopy.text(for: reason, host: host, device: device)
        }
    }

    /// Allow: a fresh authentication, a signer for that context alone, one signature, then both are dropped.
    private func allow(card: ApprovalCardModel, screenLeftAtTap: Int) async {
        let cardId = card.card.cardId
        guard let context = await session.authenticateForAllow(reason: card.faceIDReason) else {
            clearAuthenticating(cardId)
            return
        }
        defer { context.invalidate() }
        guard await session.waitUntilActive(), !retired else {
            clearAuthenticating(cardId)
            return
        }
        // Face ID takes seconds: what was tapped may be gone, replaced, closed or out of time by now.
        // Sign nothing unless the store's CURRENT card is this very card and the gate is open, and say
        // plainly what happened.
        if let outcome = recheckAfterFaceID(card, screenLeftAtTap: screenLeftAtTap) {
            approvalProgress[cardId] = outcome
            return
        }
        guard canSend == .ok, card.allowAvailable(atMs: clock.createdAtMs()) else {
            clearAuthenticating(cardId)
            return
        }
        guard let signer = session.signer(with: context) else {
            clearAuthenticating(cardId)
            return
        }
        signAndSend(card: card, answer: .allowOnce, signer: signer)
    }

    /// Why the card captured at the tap may no longer be signed, nil when it still may. The card was
    /// the current one at the tap (`answerApproval` refuses any other). It may be signed if it is still
    /// the current card, OR an OLDER card arrived during Face ID and took over as current: the tapped
    /// card was read, and as long as it is still a waiting, unchanged request (same digest and nonce,
    /// below) signing it stays correct (PR #673). First the
    /// STALL's live state (a card that a kept answer is holding on screen is not current once its
    /// stall ended): answered elsewhere, timed out or withdrawn. Then the store's current card: gone,
    /// another card (a different digest or nonce, or now Deny-only), the gate closed (each value with
    /// its own words), or its time ran out on the synced clock.
    func recheckAfterFaceID(_ tapped: ApprovalCardModel, screenLeftAtTap: Int) -> ApprovalChoiceState? {
        let id = tapped.card.cardId
        if let end = approvalStallEnd?(id) {
            if clock.createdAtMs() >= tapped.card.deadlineAtMs { return .refused(.timedOut) }
            return end == .approved ? .answeredElsewhere(by: host) : .refused(.notPending)
        }
        // The person left the screen during Face ID (even if they came back): sign nothing.
        guard screenShown, screenLeftCount == screenLeftAtTap else { return .refused(.screenLeft) }
        guard let source = approvalSource?() else { return .refused(.notPending) }
        guard let current = source.cards.first(where: { $0.cardId == id }) else { return .refused(.notPending) }
        guard current.cardDigest == tapped.card.cardDigest, current.nonce == tapped.card.nonce,
              current.denyOnly == nil,
              ApprovalCardModel(card: current, gate: source.gate, host: host).localDigest == tapped.localDigest
        else { return .refused(.requestChanged) }
        switch source.gate {
        case .open: break
        case .notAccepted: return .refused(.notAccepted)
        case .focusClosed: return .refused(.focusClosed)
        case .switchedOff, .unknown: return .refused(.approvalsOff)
        }
        guard gateOpen else { return .refused(.approvalsOff) }
        if clock.createdAtMs() >= current.deadlineAtMs { return .refused(.timedOut) }
        return nil
    }

    private func clearAuthenticating(_ cardId: String) {
        if approvalProgress[cardId] == .authenticating { approvalProgress[cardId] = nil }
    }

    private func signAndSend(card: ApprovalCardModel, answer: ApprovalChoice, signer: any ActSigner) {
        let cardId = card.card.cardId
        guard let envelope = try? actClient.signApprove(host: host, tag: tag, card: card, answer: answer,
                                                        signer: signer) else {
            clearAuthenticating(cardId)
            return
        }
        // The 60 s run from the signature, which is made after Face ID.
        var send = ApprovalSend(cardId: cardId, answer: answer, envelope: envelope, signedAt: clock.now(),
                                transmitted: false)
        if let refusal = actClient.transmit(envelope) {
            _ = refusal
            approvalProgress[cardId] = .notSent(.noConnection)
            return
        }
        send.transmitted = true
        approvalSends[envelope.actionId] = send
        approvalProgress[cardId] = .sent(answer)
        scheduleOverdueCheck()
    }

    /// The link is back: an answer still inside its minute goes again, byte for byte; one past it
    /// is Expired and is never sent.
    private func resendApprovals() {
        for (id, send) in approvalSends where approvalProgress[send.cardId]?.isInFlight == true {
            if clock.isWithinApproveWindow(since: send.signedAt) {
                _ = actClient.transmit(send.envelope)
            } else {
                expire(id)
            }
        }
    }

    /// At a minute from the signature: not sent is Expired; sent with no result is asked about once.
    private func checkApprovalExpiry() {
        for (id, send) in approvalSends where !clock.isWithinApproveWindow(since: send.signedAt) {
            guard approvalProgress[send.cardId]?.isInFlight == true else { continue }
            if !send.transmitted || !connected {
                expire(id)
            } else if !send.asked {
                approvalSends[id]?.asked = true
                actClient.requestStatus(host: host, actionIds: [id])
            }
        }
    }

    private func expire(_ actionId: String) {
        guard let send = approvalSends[actionId] else { return }
        approvalSends[actionId] = nil
        approvalProgress[send.cardId] = .expired
    }

    private func applyApproval(_ result: DeviceActResultWire, send: ApprovalSend) {
        let state: ApprovalChoiceState
        switch result.state {
        case .answered:
            let chosen = result.choice.flatMap(ApprovalChoice.init(rawValue:)) ?? send.answer
            state = .answered(chosen)
        case .answeredElsewhere:        state = .answeredElsewhere(by: result.by ?? host)
        case .refused:                  state = .refused(result.reason)
        case .lost:                     state = .notSent(result.reason == .mayHaveReached ? .mayHaveReached : .couldNotDeliver)
        case .neverReceived:
            // Status only: the host never received it. Inside the minute it is simply sent again;
            // past it, it is Expired and never sent.
            if clock.isWithinApproveWindow(since: send.signedAt) {
                _ = actClient.transmit(send.envelope)
                return
            }
            expire(result.actionId)
            return
        default:                        return
        }
        approvalSends[result.actionId] = nil
        approvalProgress[send.cardId] = state
    }

    // MARK: - Overdue

    /// Whether anything is still waiting for a first answer: a message or a control that was put on
    /// the wire and nothing came back (the transport does not say whether a frame left).
    public var hasUnfinished: Bool {
        messages.contains { !$0.state.isTerminal } || !controls.isEmpty || !approvalSends.isEmpty
    }

    /// Whether this object holds anything worth keeping when the operator opens another chat.
    var hasState: Bool { !messages.isEmpty || stopProgress != nil || !answerProgress.isEmpty || !approvalProgress.isEmpty }

    /// A message (or Stop, or answer) with no answer 110 seconds after the tap is in doubt, whether
    /// or not the link is up: ask the host where it stands. Runs every few seconds by itself while
    /// something waits; public so it can be driven by hand.
    public func checkOverdue() {
        guard !retired else { return }
        var asked = false
        for i in messages.indices where messages[i].state == .sending && messages[i].transmitted
            && !overdueAsked.contains(messages[i].id) && !clock.isWithinWindow(since: messages[i].tappedAt) {
            overdueAsked.insert(messages[i].id)
            messages[i].inDoubt = true
            asked = true
        }
        for (id, tapped) in controlTapped where !overdueAsked.contains(id)
            && !clock.isWithinWindow(since: tapped) {
            overdueAsked.insert(id)
            controlsInDoubt.insert(id)
            asked = true
        }
        checkApprovalExpiry()
        releaseImageData()
        if asked { askAboutDoubtful() }
    }

    private func scheduleOverdueCheck() {
        guard overdueTask == nil else { return }
        overdueTask = Task { @MainActor [weak self] in
            while let self, !Task.isCancelled, self.hasUnfinished {
                try? await Task.sleep(for: Self.overdueCheckInterval)
                self.checkOverdue()
            }
            self?.overdueTask = nil
        }
    }

    // MARK: - End

    /// Ends this object: it hears nothing more and sends nothing more.
    func retire() {
        retired = true
        overdueTask?.cancel()
        pictureExpiryTask?.cancel()
        cancellables.removeAll()
    }

    /// Forgets every message and the draft (revoke, un-pair).
    func wipe() {
        messages = []
        stopProgress = nil
        answerProgress = [:]
        controls = [:]
        controlsInDoubt = []
        controlTapped = [:]
        overdueAsked = []
        answersInFlight = []
        approvalProgress = [:]
        approvalSends = [:]
        sendInFlight = false
        imageTray.clear()
        pictureStash = [:]
        schedulePictureExpiry()
        // A draft set to blank would remove its entry; the file itself is the store's to wipe.
        draft = ""
    }

    // MARK: - Private: sending

    /// After the unlock sheet is gone: the app is in the foreground, the session is still open, this
    /// object is live, the tap is under 110 s old and the grant still allows it.
    private func mayProceed(tappedAt: ContinuousClock.Instant) async -> Bool {
        guard await session.waitUntilActive() else { return false }
        return !retired && session.isUnlocked && clock.isWithinWindow(since: tappedAt) && canSend == .ok
    }

    private func transmitNew(typed: String, text: String, pictures: [PreparedImage],
                             tappedAt: ContinuousClock.Instant, signer: any ActSigner) async {
        guard await mayProceed(tappedAt: tappedAt) else { return }
        guard let envelope = try? actClient.signSend(host: host, tag: tag, text: text, images: pictures,
                                                     signer: signer) else { return }
        messages.append(OutgoingMessage(id: envelope.actionId, text: text,
                                        images: pictures.map(OutgoingImage.init), tappedAt: tappedAt,
                                        envelope: envelope, state: .sending, transmitted: false, inDoubt: false,
                                        typed: typed))
        if !pictures.isEmpty { pictureStash[envelope.actionId] = pictures }
        trimMessages()
        if draft == typed { draft = "" }
        // The pictures this message took, by identity: one attached while it was unlocking stays.
        imageTray.remove(ids: Set(pictures.map(\.id)))
        transmit(envelope, id: envelope.actionId)
    }

    private func resend(id: String) async {
        guard let first = messages.first(where: { $0.id == id }) else { return }
        guard await mayProceed(tappedAt: first.tappedAt) else {
            // Too late (or no longer allowed) after the prompt: past 110 s the text comes back.
            if let index = messages.firstIndex(where: { $0.id == id }), case .notSent(let why) = messages[index].state,
               why != .mayHaveReached, !clock.isWithinWindow(since: messages[index].tappedAt) {
                fail(at: index, .expired)
            }
            return
        }
        guard let index = messages.firstIndex(where: { $0.id == id }),
              case .notSent = messages[index].state else { return }
        messages[index].state = .sending
        messages[index].inDoubt = false
        // It is going again: the text is no longer waiting in the box, nor its own pictures in the tray.
        let boxText = messages[index].typed ?? messages[index].text
        if !boxText.isEmpty, draft == boxText { draft = "" }
        if let pictures = pictureStash[id] { imageTray.remove(ids: Set(pictures.map(\.id))) }
        transmit(messages[index].envelope, id: id)
    }

    private func transmit(_ envelope: ActEnvelope, id: String) {
        guard let index = messages.firstIndex(where: { $0.id == id }) else { return }
        if actClient.transmit(envelope) == nil {
            messages[index].transmitted = true
            messages[index].wireSends += 1
            scheduleOverdueCheck()
            releaseImageData()
        } else {
            fail(at: index, .noConnection)
        }
    }

    /// Ends a message as Not sent and puts what he typed back in the box when the box is empty.
    private func fail(at index: Int, _ reason: NotSentReason) {
        // "May have reached" is for good: a resend of it that is refused, lost or never received
        // leaves it so, since the first one may already be in.
        if reason == .mayHaveReached { messages[index].mayHaveReached = true }
        let reason: NotSentReason = messages[index].mayHaveReached ? .mayHaveReached : reason
        messages[index].state = .notSent(reason)
        messages[index].inDoubt = false
        // Its text and pictures stay out of the box: sending from there would be a new action id.
        guard reason != .mayHaveReached else {
            releaseImageData()
            return
        }
        // What he typed, never the "(image attached)" that stood in for nothing.
        let typed = messages[index].typed ?? messages[index].text
        if draft.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty, !typed.isEmpty { draft = typed }
        // The pictures go back the same way, to an empty tray.
        let id = messages[index].id
        if imageTray.isEmpty, let pictures = pictureStash[id] {
            imageTray.limits = imageLimits
            for picture in pictures { imageTray.add(picture) }
        }
        releaseImageData()
    }

    /// Whether this message's envelope may still go onto the wire again (a Retry, now or after a
    /// failure still to come). Only then does it keep its picture bytes.
    private func mayBeSentAgain(_ message: OutgoingMessage) -> Bool {
        guard !message.resendsSpent, clock.isWithinWindow(since: message.tappedAt) else { return false }
        switch message.state {
        case .delivered, .takenBack:  return false
        case .sending, .queued:       return true
        case .notSent(let reason):    return !reason.cannotSucceedOnResend
        }
    }

    /// The picture bytes live only in the envelope of a message that may still go again; the stash
    /// (to put them back in the tray) also while it is still under way, never for "may have reached".
    private func releaseImageData() {
        for i in messages.indices where messages[i].envelope.carriesImageData && !mayBeSentAgain(messages[i]) {
            messages[i].envelope = messages[i].envelope.withoutImageData()
        }
        let kept = Set(messages.filter {
            !$0.mayHaveReached && ($0.envelope.carriesImageData || !$0.state.isTerminal)
        }.map(\.id))
        pictureStash = pictureStash.filter { kept.contains($0.key) }
        schedulePictureExpiry()
    }

    /// Wakes at the end of the 110 s of the oldest message that still holds picture bytes.
    private func schedulePictureExpiry() {
        let due = messages.filter { $0.envelope.carriesImageData }.map { $0.tappedAt + ActClock.transmitWindow }.min()
        guard due != pictureExpiryAt else { return }
        pictureExpiryTask?.cancel()
        pictureExpiryAt = due
        guard let due, !retired else { pictureExpiryTask = nil; return }
        let wait = due - clock.now()
        pictureExpiryTask = Task { @MainActor [weak self] in
            try? await Task.sleep(for: max(wait, .zero) + .milliseconds(50))
            guard !Task.isCancelled, let self, !self.retired else { return }
            self.pictureExpiryAt = nil
            self.releaseImageData()
        }
    }

    private func finishDeliveredMessages() {
        let windowIds = Set(windowTurns.map(\.id))
        pairedSlots = pairedSlots.filter { windowIds.contains($0.turnId) }
        let device = actStore.deviceName
        var finished = Set<String>()
        for message in messages where OutgoingPairing.mayPair(message) {
            if let slot = firstFreeSlot(for: message, device: device) {
                pairedSlots.insert(slot)
                finished.insert(message.id)
            } else if let seen = message.windowAtDelivery {
                let arrived = windowIds.subtracting(seen).count
                let movedPast = !seen.isEmpty && !windowIds.isEmpty && seen.isDisjoint(with: windowIds)
                if movedPast || arrived >= Self.turnsBeforeUnmatchedIsFinished { finished.insert(message.id) }
            }
        }
        if !finished.isEmpty {
            messages.removeAll { finished.contains($0.id) }
            releaseImageData()
        }
    }

    private func firstFreeSlot(for message: OutgoingMessage, device: String) -> Slot? {
        for turn in windowTurns where turn.sentFrom?.deviceName == device {
            for i in OutgoingPairing.parts(of: turn).indices where OutgoingPairing.matches(message, part: i, of: turn) {
                let slot = Slot(turnId: turn.id, part: i)
                if !pairedSlots.contains(slot) { return slot }
            }
        }
        return nil
    }

    private func trimMessages() {
        while messages.count > Self.maxMessages, let old = messages.firstIndex(where: { $0.state.isTerminal }) {
            messages.remove(at: old)
        }
        releaseImageData()
    }

    // MARK: - Private: results

    private func applyMessage(_ result: DeviceActResultWire, at index: Int) {
        let current = messages[index].state
        guard !current.isTerminal else { return }
        switch result.state {
        case .received:
            messages[index].inDoubt = false
        case .queued:
            messages[index].state = .queued
            messages[index].inDoubt = false
        case .delivered:
            messages[index].state = .delivered
            messages[index].inDoubt = false
            messages[index].mayHaveReached = false
            messages[index].windowAtDelivery = Set(windowTurns.map(\.id))
            finishDeliveredMessages()
        case .takenBack:
            messages[index].state = .takenBack
            messages[index].inDoubt = false
        case .refused:
            logRefusal(result.reason)
            fail(at: index, NotSentReason(refusal: result.reason))
        case .lost:
            fail(at: index, result.reason == .mayHaveReached ? .mayHaveReached : .couldNotDeliver)
        case .neverReceived:
            // Status only: the host never received it. Asked about, it is for a tap to re-send.
            guard messages[index].inDoubt else { return }
            fail(at: index, clock.isWithinWindow(since: messages[index].tappedAt) ? .noConnection : .expired)
        case .unrecognized:
            // A state this build does not know is not "never received": the message stays in doubt.
            break
        case .stopped, .notRunning, .answered, .answeredElsewhere, .runStarted, .runInProgress, .sessionStarted:
            break
        }
        releaseImageData()
    }

    /// `bad_proof` reads to the operator as "has not accepted this device" (the plan's words), but
    /// it is a different fault: the host could not verify the signature. The log tells them apart.
    /// No text, ids or keys in the line.
    private func logRefusal(_ reason: ActRefusalReason?) {
        if reason == .badProof {
            log.error("act refused by host: bad_proof (signature not verified)")
        } else if reason == .notAccepted {
            log.info("act refused by host: not_accepted (host has not accepted this device)")
        }
    }

    private func askAboutDoubtful() {
        guard connected else { return }
        let ids = messages.filter { $0.inDoubt && !$0.state.isTerminal }.map(\.id)
            + controlsInDoubt.sorted()
        guard !ids.isEmpty else { return }
        actClient.requestStatus(host: host, actionIds: ids)
    }

    // MARK: - Private: controls

    private func begin(control envelope: ActEnvelope, target: ControlTarget) {
        controls[envelope.actionId] = target
        controlTapped[envelope.actionId] = clock.now()
        let progress = ControlProgress(actionId: envelope.actionId, state: .sending)
        switch target {
        case .stop:               stopProgress = progress
        case .answer(let key):    answerProgress[key] = progress
        }
        if actClient.transmit(envelope) != nil {
            finish(control: envelope.actionId, .failed(.noConnection))
        } else {
            scheduleOverdueCheck()
        }
    }

    private func applyControl(_ result: DeviceActResultWire, target: ControlTarget) {
        let state: ControlState
        switch result.state {
        case .neverReceived:
            // Status only: the host never received it.
            guard controlsInDoubt.contains(result.actionId) else { return }
            state = .failed(.noConnection)
        case .stopped:            state = .stopped
        case .notRunning:         state = .notRunning
        case .answered:           state = .answered(by: result.by ?? "", choice: result.choice)
        case .answeredElsewhere:  state = .answeredElsewhere(by: result.by ?? "", choice: result.choice)
        case .refused:
            logRefusal(result.reason)
            state = .failed(NotSentReason(refusal: result.reason))
        case .lost:               state = .failed(result.reason == .mayHaveReached ? .mayHaveReached : .couldNotDeliver)
        default:                  return
        }
        finish(control: result.actionId, state)
    }

    private func finish(control actionId: String, _ state: ControlState) {
        guard let target = controls[actionId] else { return }
        controls[actionId] = nil
        controlTapped[actionId] = nil
        controlsInDoubt.remove(actionId)
        switch target {
        case .stop:
            if stopProgress?.actionId == actionId, stopProgress?.state == .sending { stopProgress?.state = state }
        case .answer(let key):
            if answerProgress[key]?.actionId == actionId, answerProgress[key]?.state == .sending {
                answerProgress[key]?.state = state
            }
        }
    }
}

/// The unsent text of one box, saved per `(host, tag)` on every change. Its own `ObservableObject`
/// so that only the composer view observes it.
@MainActor
public final class ComposerDraft: ObservableObject {
    @Published public var text: String {
        didSet { if text != oldValue { store?.save(host: host, tag: tag, text: text) } }
    }
    private let host: String
    private let tag: String
    private let store: ActDraftStore?

    public init(host: String, tag: String, store: ActDraftStore?) {
        self.host = host
        self.tag = tag
        self.store = store
        self.text = store?.load(host: host, tag: tag) ?? ""
    }
}
#endif
