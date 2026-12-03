import XCTest
import AppKit
import Combine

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
    func gate(voiceOver: Bool = false, allowsSynthetic: Bool = false) -> RunCommandGate {
        RunCommandGate(store: store, voiceOverEnabled: { voiceOver }, allowsSynthetic: { allowsSynthetic })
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
                   initialText: String? = nil, source: RunSource = .you, tag: String = "focus-1",
                   gate: RunCommandGate? = nil, onClose: @escaping () -> Void = {}) -> SheetRig {
        let sheet = RunCommandSheet(tag: tag, focusName: focusName, cwd: cwd, initialText: initialText,
                                    source: source, store: rig.store, gate: gate ?? rig.gate(), onClose: onClose)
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
