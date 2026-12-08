import XCTest
import AppKit
import Combine
import CryptoKit

// Shared fixtures for the Run Command UI tests (sheet, result cards, menu): a store whose daemon connection
// is a captured list of frames, a gate whose VoiceOver and QA seams are fixed, the three kinds of event a
// control must tell apart (a person's, app-control's, a stale one), and small view-tree readers.
//
// Everything reads what a person or an agent could see or do from outside: the text on screen, the buttons,
// and the frames that reached the daemon.

/// The frames a store sent to the daemon, in order.
final class RunSentFrames {
    var frames: [RunCommandClientMessage] = []

    struct Start: Equatable {
        let clientRequestId: String
        let tag: String
        let script: String
        let cwd: String?
        let gesture: RunGesture
    }

    var starts: [Start] {
        frames.compactMap {
            if case .start(let id, let tag, let script, let cwd, let gesture) = $0 {
                return Start(clientRequestId: id, tag: tag, script: script, cwd: cwd, gesture: gesture)
            }
            return nil
        }
    }

    var stops: [String] {
        frames.compactMap {
            if case .stop(let runId) = $0 { return runId }
            return nil
        }
    }

    /// Every `run_command_refusal_report`, as the operation it names.
    var refusalReports: [RunRefusedOp] {
        frames.compactMap {
            if case .refusalReport(let op, let channel) = $0, channel == "app_control" { return op }
            return nil
        }
    }
}

final class RunTestClock {
    var date = Date(timeIntervalSince1970: 1_796_223_845)
    /// The uptime a card's gate reads and its events are stamped against (a card rig only): fixed, so how old an
    /// event is never depends on how long a slow runner took to get to it.
    var uptime: TimeInterval = 50_000
}

/// A fresh store whose daemon is `sent`, and builders for the frames the daemon answers with.
final class RunStoreRig {
    let sent: RunSentFrames
    let clock: RunTestClock
    let store: RunCommandStore

    init() {
        let sent = RunSentFrames()
        let clock = RunTestClock()
        self.sent = sent
        self.clock = clock
        self.store = RunCommandStore(transport: { sent.frames.append($0) }, now: { clock.date })
    }

    /// The person-only gate for this store with VoiceOver and the QA instance answered by the arguments (the
    /// machine's own settings must not matter).
    func gate(voiceOver: Bool = false, allowsSynthetic: Bool = false,
              now: (() -> TimeInterval)? = nil) -> RunCommandGate {
        var gate = RunCommandGate(store: store, voiceOverEnabled: { voiceOver }, allowsSynthetic: { allowsSynthetic })
        if let now { gate.now = now }
        return gate
    }

    func runWire(_ id: String, tag: String = "focus-1", requestId: String? = nil, script: String = "echo hi",
                 cwd: String = "/tmp", outcome: RunOutcome? = nil, durationMs: Int? = nil,
                 output: RunOutput = .empty) -> RunCommandRunWire {
        RunCommandRunWire(runId: id, clientRequestId: requestId, tag: tag, script: script, cwd: cwd,
                          startedAt: Date(timeIntervalSince1970: 1_796_223_845), source: "typed", gesture: "modal",
                          outcome: outcome, durationMs: durationMs, output: output)
    }

    /// The daemon accepts the start `sent` holds last: `run_command_started` naming its request id.
    @discardableResult
    func daemonStartsLastRequest(runId: String = "run-1", script: String? = nil, cwd: String? = nil) -> RunSentFrames.Start {
        let start = sent.starts.last!
        store.ingest(.started(runWire(runId, tag: start.tag, requestId: start.clientRequestId,
                                      script: script ?? start.script, cwd: cwd ?? start.cwd ?? "/home")))
        return start
    }

    func daemonPrints(_ runId: String, _ text: String) {
        store.ingest(.output(RunCommandOutputWire(runId: runId, text: text, omittedLines: 0)))
    }

    func daemonFinishes(_ runId: String, _ outcome: RunOutcome = .exit(code: 0), durationMs: Int = 10,
                        output: RunOutput = .empty) {
        store.ingest(.finished(RunCommandFinishedWire(runId: runId, outcome: outcome, durationMs: durationMs, output: output)))
    }

    func daemonRefuses(requestId: String, code: String, detail: String = "") {
        store.ingest(.refused(RunCommandRefusedWire(clientRequestId: requestId, code: code, detail: detail)))
    }

    /// A record as the store would hold it, for a card built without a daemon.
    static func record(_ runId: String = "run-1", tag: String = "focus-1", script: String = "echo hi",
                       cwd: String = "/tmp/proj", status: RunStatus = .finished(.exit(code: 0), durationMs: 10),
                       output: RunOutput = .empty, source: RunSource = .you, sequence: Int = 1) -> RunRecord {
        RunRecord(runId: runId, tag: tag, script: script, cwd: cwd,
                  startedAt: Date(timeIntervalSince1970: 1_796_223_845), source: source, status: status,
                  liveOmitted: 0, output: output, anchorTurnId: nil, outputIncomplete: false, sequence: sequence)
    }
}

/// The three kinds of event a person-only control must tell apart. Each is made for `window`, the window of
/// the control under test.
enum RunEvents {
    /// A person's click: fresh, unmarked, in the control's window.
    static func human(in window: NSWindow) -> NSEvent {
        GestureFixtures.mouse(.leftMouseUp, in: window)
    }

    /// A person's key press (⌘Return, ⌥⌘R): fresh, unmarked, in the control's window.
    static func humanKey(in window: NSWindow, characters: String = "\r", keyCode: UInt16 = 36) -> NSEvent {
        GestureFixtures.key(in: window, characters: characters, keyCode: keyCode)
    }

    /// A key press with `modifiers`, fresh, in the control's window (Return is key code 36, keypad Enter 76).
    /// `isARepeat`: a held key's repeat. `appControl`: stamped as app-control stamps what it synthesises.
    static func key(in window: NSWindow, keyCode: UInt16, characters: String = "\r",
                    modifiers: NSEvent.ModifierFlags = [], isARepeat: Bool = false,
                    appControl: Bool = false) -> NSEvent {
        let raw = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: modifiers,
                                   timestamp: ProcessInfo.processInfo.systemUptime,
                                   windowNumber: window.windowNumber, context: nil,
                                   characters: characters, charactersIgnoringModifiers: characters,
                                   isARepeat: isARepeat, keyCode: keyCode)!
        return appControl ? SyntheticInputGate.stamped(raw) : raw
    }

    /// An event the app-control socket stamped.
    static func appControl(in window: NSWindow) throws -> NSEvent {
        try GestureFixtures.marked(GestureFixtures.mouse(.leftMouseUp, in: window))
    }

    /// A person's click that is too old to be the gesture behind an action now.
    static func stale(in window: NSWindow) -> NSEvent {
        GestureFixtures.mouse(.leftMouseUp, in: window,
                              timestamp: ProcessInfo.processInfo.systemUptime - 10)
    }
}

/// Readers over a view tree.
enum RunViews {
    static func all(in view: NSView) -> [NSView] {
        view.subviews.flatMap { [$0] + all(in: $0) }
    }

    static func first<T: NSView>(_ type: T.Type, in view: NSView) -> T? {
        all(in: view).compactMap { $0 as? T }.first
    }

    /// Every label's text a person can see now (not hidden, not inside something hidden), including `view`.
    static func visibleTexts(in view: NSView) -> [String] {
        ([view] + all(in: view)).compactMap { v -> String? in
            guard !v.isHiddenOrHasHiddenAncestor, let field = v as? NSTextField else { return nil }
            return field.stringValue
        }
    }

    /// Every label's text, hidden or not.
    static func allTexts(in view: NSView) -> [String] {
        ([view] + all(in: view)).compactMap { ($0 as? NSTextField)?.stringValue }
    }

    static func isVisible(_ view: NSView) -> Bool { !view.isHiddenOrHasHiddenAncestor }

    /// The label with accessibility identifier `identifier`, hidden or not.
    static func label(_ identifier: String, in view: NSView) -> NSTextField? {
        ([view] + all(in: view)).compactMap { $0 as? NSTextField }.first { $0.accessibilityIdentifier() == identifier }
    }

    /// Whether the two strings hold the same UTF-8 bytes. Swift's `==` treats canonically equivalent text as
    /// equal, which is too weak for "goes out byte for byte".
    static func sameBytes(_ a: String, _ b: String) -> Bool { Array(a.utf8) == Array(b.utf8) }
}

extension RunCommandTextView {
    /// Types `text` into the field the way a person does: select all, then `insertText` (the call the text
    /// system makes for a keystroke or a dictation), judged as a person's input whatever else the test has
    /// going (the `isSynthetic` seam is answered "no" for the call and put back). `appending` types at the end
    /// instead of replacing what is there. Programmatic `string =` is refused by the field, so a test that
    /// needs text in it types it with this, or pre-fills it with `setReviewedText`.
    func typeAsPerson(_ text: String, appending: Bool = false) {
        let saved = isSynthetic
        isSynthetic = { _ in false }
        defer { isSynthetic = saved }
        if appending {
            setSelectedRange(NSRange(location: (string as NSString).length, length: 0))
        } else {
            selectAll(nil)
        }
        insertText(text, replacementRange: NSRange(location: NSNotFound, length: 0))
    }
}

/// A test case that hangs sheets and cards on offscreen windows and cleans them up.
class RunCommandTestCase: MouseQueueTestCase {

    private var windows: [NSWindow] = []
    private var sheets: [RunCommandSheet] = []

    override func tearDown() {
        // A sheet still on its parent when the parent closes can be left behind: end it first.
        for sheet in sheets { sheet.dismiss() }
        sheets = []
        RunLoop.current.run(until: Date().addingTimeInterval(0.05))
        for window in windows {
            window.contentView = nil
            window.close()
        }
        windows = []
        super.tearDown()
    }

    /// An offscreen titled window with a window number, to hang a sheet on or host a card in.
    func makeHostWindow() -> NSWindow {
        _ = NSApplication.shared
        let window = NSWindow(contentRect: NSRect(x: 0, y: 0, width: 700, height: 500), styleMask: [.titled],
                              backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.animationBehavior = .none
        window.setFrameOrigin(NSPoint(x: -30000, y: -30000))
        window.orderFrontRegardless()
        RunLoop.current.run(until: Date().addingTimeInterval(0.05))
        windows.append(window)
        return window
    }

    struct SheetRig {
        let sheet: RunCommandSheet
        let parent: NSWindow
        /// The sheet's own window: the window the sheet's buttons live in, and so the window a person's
        /// event must name.
        var window: NSWindow { sheet.window! }
    }

    /// A sheet on a fresh offscreen parent, with the editor holding the keyboard.
    func makeSheet(_ rig: RunStoreRig, focusName: String = "Billing", cwd: String? = "/Users/dev/billing",
                   initialText: String? = nil, source: RunSource = .you, offer: CommandOfferReview? = nil,
                   tag: String = "focus-1",
                   gate: RunCommandGate? = nil, onClose: @escaping () -> Void = {}) -> SheetRig {
        let sheet = RunCommandSheet(tag: tag, focusName: focusName, cwd: cwd, initialText: initialText,
                                    source: source, offer: offer, store: rig.store, gate: gate ?? rig.gate(),
                                    onClose: onClose)
        let parent = makeHostWindow()
        parent.beginSheet(sheet.window!, completionHandler: nil)
        RunLoop.current.run(until: Date().addingTimeInterval(0.05))
        sheet.focusEditor()
        sheets.append(sheet)
        return SheetRig(sheet: sheet, parent: parent)
    }

    /// A card in a fresh offscreen window (a control needs a window to be pressed in).
    func makeCard(_ rig: RunStoreRig, record: RunRecord, expanded: Bool, gate: RunCommandGate? = nil,
                  copy: @escaping (String) -> Void = { _ in }) -> (card: RunResultCardView, window: NSWindow) {
        let window = makeHostWindow()
        let card = RunResultCardView(record: record, expanded: expanded, store: rig.store,
                                     gate: gate ?? rig.gate(), copy: copy)
        card.translatesAutoresizingMaskIntoConstraints = false
        window.contentView!.addSubview(card)
        NSLayoutConstraint.activate([
            card.leadingAnchor.constraint(equalTo: window.contentView!.leadingAnchor, constant: 10),
            card.topAnchor.constraint(equalTo: window.contentView!.topAnchor, constant: 10),
            card.widthAnchor.constraint(equalToConstant: 520),
        ])
        window.contentView!.layoutSubtreeIfNeeded()
        return (card, window)
    }
}

// MARK: - Offered command cards (slice 2b)
//
// A command card hosted in an offscreen window, with a store whose daemon is a list of captured frames and the
// three things a card hands out (a copy, a review sheet, a menu) captured instead of shown. Everything a test
// reads is what a person or an agent can observe: the card's text, the frames that reached the daemon, and what
// the card handed to its pane.

extension RunSentFrames {
    /// A `run_command_start` that runs an offer (no script on the wire).
    struct CardOfferStart: Equatable {
        let clientRequestId: String
        let tag: String
        let offerId: String
        let sha256: String
        let gesture: RunGesture
    }

    /// A `run_command_start` of the operator's edited text, naming the offer it began as.
    struct CardEditedStart: Equatable {
        let clientRequestId: String
        let tag: String
        let script: String
        let cwd: String?
        let gesture: RunGesture
        let editedFromOffer: String
    }

    var cardOfferStarts: [CardOfferStart] {
        frames.compactMap { frame -> CardOfferStart? in
            if case .startOffer(let id, let tag, let offerId, let sha256, let gesture) = frame {
                return CardOfferStart(clientRequestId: id, tag: tag, offerId: offerId, sha256: sha256, gesture: gesture)
            }
            return nil
        }
    }

    var cardEditedStarts: [CardEditedStart] {
        frames.compactMap { frame -> CardEditedStart? in
            if case .startEdited(let id, let tag, let script, let cwd, let gesture, let offerId) = frame {
                return CardEditedStart(clientRequestId: id, tag: tag, script: script, cwd: cwd, gesture: gesture,
                                       editedFromOffer: offerId)
            }
            return nil
        }
    }

    /// Every `run_command_start` frame of any kind (typed, offered, edited): "nothing was started" is zero.
    var anyStartCount: Int { frames.filter { $0.wireType == "run_command_start" }.count }

    /// The newest start that came from an offer (run as offered, or edited from it).
    var lastOfferRequest: (clientRequestId: String, tag: String, edited: Bool)? {
        for frame in frames.reversed() {
            switch frame {
            case .startOffer(let id, let tag, _, _, _): return (id, tag, false)
            case .startEdited(let id, let tag, _, _, _, _): return (id, tag, true)
            default: continue
            }
        }
        return nil
    }
}

extension RunStoreRig {
    /// The daemon accepts the newest offered start `sent` holds: `run_command_started` naming its request id, with
    /// the source the daemon records (`offer` for an offer run, `typed` for an edited one). `script` is what the
    /// daemon ran. Returns the request id.
    @discardableResult
    func daemonStartsLastOfferRequest(runId: String = "run-1", script: String,
                                      cwd: String = CardOfferFixtures.cwd) -> String {
        guard let request = sent.lastOfferRequest else {
            XCTFail("harness: no offered start was sent")
            return ""
        }
        store.ingest(.started(RunCommandRunWire(
            runId: runId, clientRequestId: request.clientRequestId, tag: request.tag, script: script, cwd: cwd,
            startedAt: Date(timeIntervalSince1970: 1_796_223_845), source: request.edited ? "typed" : "offer",
            gesture: request.edited ? "shift_review" : "cmd_run", outcome: nil, durationMs: nil, output: .empty)))
        return request.clientRequestId
    }
}

/// The offer the live fixture frame (`tests/fixtures/command_offers/frame-command-offers-live.json`) holds, and
/// builders for others.
enum CardOfferFixtures {
    static let tag = "cody-fixture"
    static let toolName = "mcp__nostromo__nostromo_offer_command"
    static let toolUseId = "toolu_01AbCdEf"
    static let offerId = "3f6c2a1e-5b7d-4c8e-9a0f-1d2e3c4b5a69"
    static let command = "git status\n    git log -3"
    static let note = "what changed"
    static let agent = "cody"
    static let cwd = "/Users/example/Code/project"

    static func offer(command: String = CardOfferFixtures.command, id: String = CardOfferFixtures.offerId,
                      toolUseId: String = CardOfferFixtures.toolUseId, note: String? = CardOfferFixtures.note,
                      agent: String = CardOfferFixtures.agent, cwd: String = CardOfferFixtures.cwd,
                      state: CommandOfferState = .live) -> CommandOffer {
        CommandOffer(offerId: id, toolUseId: toolUseId, command: command, note: note, agent: agent, cwd: cwd,
                     offeredAt: nil, runnableAfter: nil, expiresAt: nil, state: state)
    }

    /// The offering tool call as the transcript holds it: its own input as the agent wrote it.
    static func call(toolUseId: String? = CardOfferFixtures.toolUseId, command: String = CardOfferFixtures.command,
                     name: String = CardOfferFixtures.toolName) -> ToolCallData {
        let json = (try? JSONSerialization.data(withJSONObject: ["command": command, "note": "what changed"],
                                                options: [.prettyPrinted, .sortedKeys]))
            .map { String(decoding: $0, as: UTF8.self) } ?? "{}"
        return ToolCallData(toolName: name, inputSummary: command, inputFull: json, toolUseId: toolUseId)
    }

    /// What a Shift+click on the card for `offer` hands to the review sheet.
    static func review(of offer: CommandOffer, tag: String = CardOfferFixtures.tag) -> CommandOfferReview {
        CommandOfferReview(tag: tag, offerId: offer.offerId, toolUseId: offer.toolUseId, agent: offer.agent,
                           command: offer.command, sha256: sha256(offer.command), cwd: offer.cwd)
    }

    /// Lowercase hex SHA-256 of the UTF-8 bytes, computed here and not by the code under test.
    static func sha256(_ text: String) -> String {
        SHA256.hash(data: Data(text.utf8)).map { String(format: "%02x", $0) }.joined()
    }

    /// `n` short lines.
    static func lines(_ n: Int) -> String { (1...n).map { "echo line\($0)" }.joined(separator: "\n") }
}

/// How wide the card's command text is, so a test can build a line that fits a card and one that does not.
enum CardTextMetrics {
    /// The advance of one character in the card's command font.
    static var charWidth: CGFloat {
        let sample = String(repeating: "0123456789", count: 10)
        let attributes: [NSAttributedString.Key: Any] = [.font: CommandOfferCardView.commandFont, .ligature: 0]
        return NSAttributedString(string: sample, attributes: attributes).size().width / CGFloat(sample.count)
    }

    /// A card width at which a line of `chars` characters fits the command text, with two characters to spare.
    static func cardWidth(fitting chars: Int) -> CGFloat { ceil(CGFloat(chars + 2) * charWidth) + 24 }

    static func line(_ chars: Int, _ character: Character = "x") -> String {
        String(repeating: character, count: chars)
    }
}

/// What the card handed to its pane.
final class OfferCardLog {
    var copies: [String] = []
    var reviews: [CommandOfferReview] = []
    var menus: [(menu: NSMenu, event: NSEvent, view: NSView)] = []
}

/// A command card in an offscreen window and everything around it.
final class OfferCardRig {
    let runs: RunStoreRig
    let offers: CommandOfferStore
    let tag: String
    let call: ToolCallData
    let window: NSWindow
    let card: CommandOfferCardView
    let log: OfferCardLog
    let widthConstraint: NSLayoutConstraint

    init(runs: RunStoreRig, offers: CommandOfferStore, tag: String, call: ToolCallData, window: NSWindow,
         card: CommandOfferCardView, log: OfferCardLog, widthConstraint: NSLayoutConstraint) {
        self.runs = runs
        self.offers = offers
        self.tag = tag
        self.call = call
        self.window = window
        self.card = card
        self.log = log
        self.widthConstraint = widthConstraint
    }

    var sent: RunSentFrames { runs.sent }
    var clock: RunTestClock { runs.clock }
    var icon: CommandRunIconView { card.runIcon }

    // MARK: Time and layout

    func advance(_ seconds: TimeInterval) { clock.date = clock.date.addingTimeInterval(seconds) }

    /// Puts the test clock `seconds` after the moment the card first reached its window.
    func setClock(secondsAfterAppearance seconds: TimeInterval) {
        guard let appeared = card.firstSeenAt else {
            XCTFail("harness: the card never reached a window")
            return
        }
        clock.date = appeared.addingTimeInterval(seconds)
    }

    /// Lays the card out as a window does over several passes.
    func relayout() {
        guard let content = window.contentView else { return }
        content.layoutSubtreeIfNeeded()
        card.needsLayout = true
        content.layoutSubtreeIfNeeded()
        // The card looks at where its run icon is once the layout pass is over (the next turn of the run loop).
        RunLoop.current.run(until: Date().addingTimeInterval(0.01))
    }

    /// The card's first look at where its run icon is, taken now (by the test clock) rather than whenever the run
    /// loop gets to the card's own deferred sample. `relayout` spins the run loop for only 10 ms: on a loaded runner
    /// that can end before the deferred sample ran, the clock then moves on (the guard's second), and the first
    /// look is taken at the later time, as a card that appeared then. Called before the clock moves.
    func takeFirstGuardSample() { card.updateGuardClock() }

    /// What restarted the card's guard, oldest first (a card that sat still has only `.cameIntoView`).
    var guardRestartCauses: [CommandOfferCardView.GuardRestart.Cause] { card.guardRestarts.map(\.cause) }

    func setWidth(_ width: CGFloat) {
        widthConstraint.constant = width
        relayout()
    }

    /// The daemon's frame for this card's focus: the whole list.
    func ingest(_ list: [CommandOffer], tag: String? = nil) {
        offers.ingest(CommandOffersFrame(tag: tag ?? self.tag, offers: list))
        // A window lays the card out right after a change: a run control that just appeared is placed then.
        relayout()
    }

    // MARK: Events

    /// A mouse event over the middle of the run icon (`inside`) or well away from it. `age` seconds old; negative:
    /// stamped in the future.
    func mouse(_ type: NSEvent.EventType, _ modifiers: NSEvent.ModifierFlags = [], clickCount: Int = 1,
               inside: Bool = true, age: TimeInterval = 0) -> NSEvent {
        let center = icon.convert(NSPoint(x: icon.bounds.midX, y: icon.bounds.midY), to: nil)
        let point = inside ? center : NSPoint(x: center.x + 300, y: center.y + 150)
        return NSEvent.mouseEvent(with: type, location: point, modifierFlags: modifiers,
                                  timestamp: clock.uptime - age,
                                  windowNumber: window.windowNumber, context: nil, eventNumber: 4242,
                                  clickCount: clickCount, pressure: 1)!
    }

    /// A key press for the card's window. `appControl`: stamped as app-control stamps what it synthesises.
    func key(_ keyCode: UInt16, _ characters: String = "\r", _ modifiers: NSEvent.ModifierFlags = [],
             isARepeat: Bool = false, appControl: Bool = false, age: TimeInterval = 0) -> NSEvent {
        let raw = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: modifiers,
                                   timestamp: clock.uptime - age,
                                   windowNumber: window.windowNumber, context: nil,
                                   characters: characters, charactersIgnoringModifiers: characters,
                                   isARepeat: isARepeat, keyCode: keyCode)!
        return appControl ? SyntheticInputGate.stamped(raw) : raw
    }

    /// Runs `body` the way app-control runs a request: everything the card sees meanwhile is synthetic.
    func asAppControl(_ body: () -> Void) {
        SyntheticInputGate.begin()
        defer { SyntheticInputGate.end() }
        body()
    }

    // MARK: Gestures on the run icon

    func down(_ modifiers: NSEvent.ModifierFlags = [], clickCount: Int = 1) {
        icon.mouseDown(with: mouse(.leftMouseDown, modifiers, clickCount: clickCount))
    }

    func up(_ modifiers: NSEvent.ModifierFlags = [], clickCount: Int = 1, inside: Bool = true, age: TimeInterval = 0) {
        icon.mouseUp(with: mouse(.leftMouseUp, modifiers, clickCount: clickCount, inside: inside, age: age))
    }

    func click(_ modifiers: NSEvent.ModifierFlags = [], clickCount: Int = 1) {
        down(modifiers, clickCount: clickCount)
        up(modifiers, clickCount: clickCount)
    }

    func shiftClick() { click([.shift]) }
    func commandClick() { click([.command]) }

    /// The card refuses every further gesture while its start waits for the daemon's answer, and refuses a run of
    /// an offer this app already ran. A test that needs a second run answers the first with a refusal: that ends the
    /// wait without making the offer "already run" (the card then shows the daemon's reason until the next gesture).
    func releasePendingStart() {
        guard let request = sent.lastOfferRequest else { return XCTFail("harness: no offered start is waiting") }
        runs.daemonRefuses(requestId: request.clientRequestId, code: "offer_too_new")
    }

    // MARK: Reading

    /// Every label a person can see on the card now.
    var visibleTexts: [String] { RunViews.visibleTexts(in: card) }

    /// Nothing was sent and nothing was opened.
    func assertNothingHappened(_ message: @autoclosure () -> String = "", file: StaticString = #filePath,
                               line: UInt = #line) {
        XCTAssertTrue(sent.frames.isEmpty, "frames reached the daemon \(message()): \(sent.frames)", file: file, line: line)
        XCTAssertTrue(log.reviews.isEmpty, "a review was opened \(message())", file: file, line: line)
        XCTAssertTrue(log.menus.isEmpty, "a menu was shown \(message())", file: file, line: line)
    }
}

/// A card hosted in a scroll view, as the transcript hosts it: `viewport` is the height of what shows, the
/// document is `documentHeight` tall and the card sits `cardTop` below its top, the scroll view at its top.
struct OfferCardScroll {
    var viewport: CGFloat = 300
    var documentHeight: CGFloat = 2000
    var cardTop: CGFloat = 10
}

/// A scroll view's document with its origin at the top, as a transcript's is.
final class OfferCardFlippedDocument: NSView {
    override var isFlipped: Bool { true }
}

extension OfferCardRig {
    /// The scroll view the card is hosted in (nil when it is in the window's content view).
    var scrollView: NSScrollView? { card.enclosingScrollView }

    /// Scrolls the card's scroll view so `y` points of its document are above the visible part, and lets the
    /// notifications that reach the card (queued on the main queue) run.
    func scroll(to y: CGFloat) {
        guard let scroll = scrollView else { return XCTFail("harness: the card is not in a scroll view") }
        scroll.contentView.scroll(to: NSPoint(x: 0, y: y))
        scroll.reflectScrolledClipView(scroll.contentView)
        RunLoop.current.run(until: Date().addingTimeInterval(0.02))
    }

    /// How many points of the document are above the visible part.
    var scrollOffset: CGFloat { scrollView?.contentView.bounds.origin.y ?? 0 }

    /// Makes the visible part `height` points tall (the top stays put).
    func setViewportHeight(_ height: CGFloat) {
        guard let scroll = scrollView,
              let constraint = scroll.constraints.first(where: { $0.firstAttribute == .height && $0.secondItem == nil })
        else { return XCTFail("harness: the card is not in a scroll view") }
        constraint.constant = height
        relayout()
    }

    /// The run icon's frame in the scroll view's document (the document's origin is at its top).
    var iconFrameInDocument: NSRect { icon.convert(icon.bounds, to: scrollView?.documentView) }

    /// The card's frame in the scroll view's document.
    var cardFrameInDocument: NSRect { card.convert(card.bounds, to: scrollView?.documentView) }

    /// The run icon's frame in the window.
    var iconFrameInWindow: NSRect { icon.convert(icon.bounds, to: nil) }

    /// The constraint that pins the card's top to what hosts it.
    var cardTopConstraint: NSLayoutConstraint? {
        card.superview?.constraints.first { ($0.firstItem as? NSView) === card && $0.firstAttribute == .top }
    }

    /// Moves the card `dy` points down in what hosts it and lays it out, as a window does after a change.
    func moveCard(by dy: CGFloat) {
        guard let constraint = cardTopConstraint else { return XCTFail("harness: the card's top is not pinned") }
        constraint.constant += dy
        relayout()
    }

    /// Puts a card that was taken out of its host back, at the same place.
    func putCardBack(into host: NSView, top: CGFloat = 10) {
        host.addSubview(card)
        NSLayoutConstraint.activate([
            card.leadingAnchor.constraint(equalTo: host.leadingAnchor, constant: 10),
            card.topAnchor.constraint(equalTo: host.topAnchor, constant: top),
            widthConstraint,
        ])
        relayout()
    }
}

/// How a line of text is laid out on screen, read from the text system's own layout of the attributed string.
enum DrawnText {
    /// Whether, on every line, each character is drawn to the right of the one before it (no run reordered).
    static func isDrawnLeftToRight(_ text: NSAttributedString) -> Bool {
        let storage = NSTextStorage(attributedString: text)
        let layout = NSLayoutManager()
        let container = NSTextContainer(size: NSSize(width: 100_000, height: 100_000))
        container.lineFragmentPadding = 0
        layout.addTextContainer(container)
        storage.addLayoutManager(layout)
        layout.ensureLayout(for: container)
        let characters = text.string as NSString
        var previous: (x: CGFloat, y: CGFloat)?
        for index in 0 ..< characters.length where characters.character(at: index) != 0x0A {
            let glyph = layout.glyphIndexForCharacter(at: index)
            let fragment = layout.lineFragmentRect(forGlyphAt: glyph, effectiveRange: nil)
            let x = fragment.minX + layout.location(forGlyphAt: glyph).x
            if let previous, abs(previous.y - fragment.minY) < 0.5, x < previous.x - 0.01 { return false }
            previous = (x, fragment.minY)
        }
        return true
    }

    /// The x position of the glyph drawn for the character at `index` on its line, from the left of the text.
    static func x(ofCharacterAt index: Int, in text: NSAttributedString) -> CGFloat {
        let storage = NSTextStorage(attributedString: text)
        let layout = NSLayoutManager()
        let container = NSTextContainer(size: NSSize(width: 100_000, height: 100_000))
        container.lineFragmentPadding = 0
        layout.addTextContainer(container)
        storage.addLayoutManager(layout)
        layout.ensureLayout(for: container)
        let glyph = layout.glyphIndexForCharacter(at: index)
        return layout.lineFragmentRect(forGlyphAt: glyph, effectiveRange: nil).minX + layout.location(forGlyphAt: glyph).x
    }
}

extension XCTestCase {
    /// What `text` must carry to be drawn in the order it is written, whatever letters it holds: a left-to-right
    /// override over the whole text (what a staged row's command carries), a left-to-right paragraph, and a
    /// layout that draws every character to the right of the one before it.
    func assertDrawnLeftToRight(_ text: NSAttributedString, _ name: String, file: StaticString = #filePath,
                                line: UInt = #line) {
        let override = NSNumber(value: NSWritingDirection.leftToRight.rawValue | (1 << 1))
        let whole = NSRange(location: 0, length: text.length)
        XCTAssertGreaterThan(text.length, 0, "\(name): there is text", file: file, line: line)
        guard text.length > 0 else { return }
        var covered = NSRange(location: 0, length: 0)
        let direction = text.attribute(.writingDirection, at: 0, longestEffectiveRange: &covered, in: whole) as? [NSNumber]
        XCTAssertEqual(direction, [override], "\(name): a left-to-right override", file: file, line: line)
        XCTAssertEqual(covered, whole, "\(name): over the whole text", file: file, line: line)
        for index in [0, text.length - 1] {
            let style = text.attribute(.paragraphStyle, at: index, effectiveRange: nil) as? NSParagraphStyle
            XCTAssertEqual(style?.baseWritingDirection, .leftToRight, "\(name): left-to-right paragraph at \(index)",
                           file: file, line: line)
        }
        XCTAssertTrue(DrawnText.isDrawnLeftToRight(text), "\(name): drawn in the order written", file: file, line: line)
    }
}

extension RunCommandTestCase {
    /// A scroll view in `window` showing the top of a tall document; returns the document, which hosts the card.
    func installScrollView(_ spec: OfferCardScroll, in window: NSWindow) -> NSView {
        let content = window.contentView!
        let scroll = NSScrollView(frame: .zero)
        scroll.translatesAutoresizingMaskIntoConstraints = false
        scroll.hasVerticalScroller = false
        scroll.hasHorizontalScroller = false
        scroll.automaticallyAdjustsContentInsets = false
        scroll.contentInsets = NSEdgeInsetsZero
        scroll.borderType = .noBorder
        scroll.drawsBackground = false
        content.addSubview(scroll)
        NSLayoutConstraint.activate([
            scroll.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            scroll.topAnchor.constraint(equalTo: content.topAnchor),
            scroll.widthAnchor.constraint(equalTo: content.widthAnchor),
            scroll.heightAnchor.constraint(equalToConstant: spec.viewport),
        ])
        let document = OfferCardFlippedDocument(frame: NSRect(x: 0, y: 0, width: content.bounds.width, height: spec.documentHeight))
        scroll.documentView = document
        content.layoutSubtreeIfNeeded()
        scroll.contentView.scroll(to: .zero)
        scroll.reflectScrolledClipView(scroll.contentView)
        return document
    }
}

extension RunCommandTestCase {
    /// A UserDefaults suite no other test and no real preference shares, removed when the test ends.
    func makeIsolatedDefaults() -> UserDefaults {
        let suite = "redd.offercard.\(UUID().uuidString)"
        let defaults = UserDefaults(suiteName: suite)!
        addTeardownBlock { defaults.removePersistentDomain(forName: suite) }
        return defaults
    }

    /// A command card for `call` in a fresh offscreen window, 520 pt wide, with `list` as the daemon's offers of
    /// its focus (nil: the daemon sent none). The card's clock, the offer store's and the run store's are one test
    /// clock. `settle`: the clock is moved one second on, so the card is past its one-second guard. `sharing`: a
    /// second card on another call over the same stores. `scroll`: the card is the content of a scroll view (a
    /// transcript) instead of the window's content view.
    func makeOfferCard(offers list: [CommandOffer]? = [CardOfferFixtures.offer()],
                       call: ToolCallData = CardOfferFixtures.call(), tag: String = CardOfferFixtures.tag,
                       voiceOver: Bool = false, allowsSynthetic: Bool = false, advertised: Bool = true,
                       width: CGFloat = 520, settle: Bool = true, sharing other: OfferCardRig? = nil,
                       scroll: OfferCardScroll? = nil) -> OfferCardRig {
        let runs = other?.runs ?? RunStoreRig()
        let clock = runs.clock
        let store: CommandOfferStore
        if let other {
            store = other.offers
        } else {
            store = CommandOfferStore(defaults: makeIsolatedDefaults(), now: { clock.date })
            store.featureAdvertised = { advertised }
        }
        if let list { store.ingest(CommandOffersFrame(tag: tag, offers: list)) }

        let log = OfferCardLog()
        let binding = CommandOfferBinding(
            tag: tag, offers: store, runs: runs.store,
            gate: runs.gate(voiceOver: voiceOver, allowsSynthetic: allowsSynthetic, now: { clock.uptime }),
            now: { clock.date },
            copy: { log.copies.append($0) },
            presentReview: { review, _ in log.reviews.append(review) },
            popUpMenu: { menu, event, view in log.menus.append((menu: menu, event: event, view: view)) })
        let window = makeHostWindow()
        // A card wider than the host window would be clipped by it (and so not "visible in full").
        if width + 20 > window.contentView!.bounds.width {
            window.setContentSize(NSSize(width: width + 20, height: window.contentView!.bounds.height))
        }
        let card = CommandOfferCardView(data: call, binding: binding)
        card.translatesAutoresizingMaskIntoConstraints = false
        let host = scroll.map { installScrollView($0, in: window) } ?? window.contentView!
        host.addSubview(card)
        let widthConstraint = card.widthAnchor.constraint(equalToConstant: width)
        NSLayoutConstraint.activate([
            card.leadingAnchor.constraint(equalTo: host.leadingAnchor, constant: 10),
            card.topAnchor.constraint(equalTo: host.topAnchor, constant: scroll?.cardTop ?? 10),
            widthConstraint,
        ])
        let rig = OfferCardRig(runs: runs, offers: store, tag: tag, call: call, window: window, card: card,
                               log: log, widthConstraint: widthConstraint)
        rig.relayout()
        rig.takeFirstGuardSample()
        if settle { rig.advance(CommandOfferStore.renderGuardInterval) }
        return rig
    }

    /// Make `event` what `NSApp.currentEvent` reports, the way AppKit does before it calls an accessibility
    /// action or a menu item's action.
    func makeCurrent(_ event: NSEvent, file: StaticString = #filePath, line: UInt = #line) {
        _ = NSApplication.shared
        NSApp.postEvent(event, atStart: true)
        _ = NSApp.nextEvent(matching: .any, until: Date(timeIntervalSinceNow: 1), inMode: .default, dequeue: true)
        XCTAssertEqual(NSApp.currentEvent?.type, event.type, "could not make the event current", file: file, line: line)
        XCTAssertEqual(NSApp.currentEvent?.windowNumber, event.windowNumber, file: file, line: line)
    }
}

// MARK: - Pressing the real person-only buttons

extension RunCommandTestCase {
    /// Presses `button` the way another process's Accessibility press (`AXPress`) does with VoiceOver off: the
    /// button's own `accessibilityPerformPress`, with no event of its own, while the last event the app handled
    /// (`NSApp.currentEvent`) is still a person's.
    ///
    /// That is the defect the person-only buttons guard against. `recentEvent` (default: a fresh, unmarked click
    /// in the button's window) is made genuinely current first: it is posted to the application and dequeued with
    /// `nextEvent`, which is how AppKit sets `currentEvent` before it calls an accessibility action. A control
    /// that reads `NSApp.currentEvent` would take it for a person's gesture on the button; when the default event is
    /// used, and no app-control request is running, the helper checks exactly that, so a test built on it cannot
    /// pass for the wrong reason (it would fail against code that reads `NSApp.currentEvent`).
    func pressThroughAccessibility(_ button: PersonPressButton, recentEvent: NSEvent? = nil,
                                   file: StaticString = #filePath, line: UInt = #line) {
        guard let window = button.window else { return XCTFail("harness: the button has no window", file: file, line: line) }
        makeCurrent(recentEvent ?? RunEvents.human(in: window), file: file, line: line)
        if recentEvent == nil, SyntheticInputGate.depth == 0 {
            XCTAssertTrue(TerminalInputGuard.allowsControl(event: NSApp.currentEvent, control: button,
                                                           voiceOverEnabled: { false }, allowsSynthetic: { false }),
                          "harness: the event left current must look like a person's gesture on the button",
                          file: file, line: line)
        }
        _ = button.accessibilityPerformPress()
    }

    /// A person clicks `button`: the mouse event the action fires under, as AppKit's `mouseDown` hands it.
    func personClicks(_ button: PersonPressButton, file: StaticString = #filePath, line: UInt = #line) {
        guard let window = button.window else { return XCTFail("harness: the button has no window", file: file, line: line) }
        button.whileHandling(RunEvents.human(in: window)) { button.performClick(nil) }
    }

    /// Code (not a person) calls `performClick` on `button` while `recent` is what `NSApp.currentEvent` holds.
    func programmaticClick(_ button: PersonPressButton, whileCurrentIs recent: NSEvent,
                           file: StaticString = #filePath, line: UInt = #line) {
        makeCurrent(recent, file: file, line: line)
        button.performClick(nil)
    }
}
