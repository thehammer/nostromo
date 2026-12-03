import XCTest
import AppKit

// The Run Command sheet's command field: what runs is what the operator typed, so only the operator may put
// text in it, and nothing but the operator may read it.
//
// Contract in brief:
//   * App-control (`bin/nostromo-app type / key / paste / drop`, every request run between
//     `SyntheticInputGate.begin()` and `end()`), an event it stamped, an Accessibility write with VoiceOver off,
//     and every other way text reaches a field (IME, key commands, cut, delete, undo, Services, drops) change
//     nothing in the real app. Each refusal is reported to the daemon once a second, as the operation and the
//     channel only: never the text. The QA instance is let through.
//   * Code cannot set the text either (`string =` is refused always). The one way is `setReviewedText`, for
//     app code that has already seen a person ask; it sets the text exactly and clears undo.
//   * In the real app the command and the directory cannot be read by an Accessibility client: the field and
//     the directory sit inside withheld roots, the field reports no value, and the result cards' command and
//     meta text is not selectable. The QA instance reads them.
//   * The field has an always-visible scroller and a line count under it, so text below the visible part is
//     never a surprise.
//
// Driven for real: a sheet on an offscreen window, each channel called the way app-control calls it, a store
// whose daemon is a list of captured frames. The seams that decide "synthetic" and "QA" are set explicitly so
// the machine's environment never matters.

final class RunCommandFieldTests: RunCommandTestCase {

    private let noReplacement = NSRange(location: NSNotFound, length: 0)
    private let typedByPerson = "echo mine"
    private let hostile = "rm -rf ~"

    // MARK: Fixtures

    private struct Field {
        let rig: RunStoreRig
        let r: SheetRig
        var sheet: RunCommandSheet { r.sheet }
        var editor: RunCommandTextView { r.sheet.editor }
        var window: NSWindow { r.window }
    }

    /// A sheet whose field judges input as the real app does (no QA, no VoiceOver) unless told otherwise,
    /// holding `typed` (typed by a person) or `initialText`.
    private func openSheet(typed: String? = nil, initialText: String? = nil, cwd: String? = "/Users/dev/billing",
                           allowsSynthetic: Bool = false, voiceOver: Bool = false) -> Field {
        let rig = RunStoreRig()
        let r = makeSheet(rig, cwd: cwd, initialText: initialText)
        r.sheet.editor.allowsSynthetic = { allowsSynthetic }
        r.sheet.editor.voiceOverEnabled = { voiceOver }
        if let typed { r.sheet.editor.typeAsPerson(typed) }
        return Field(rig: rig, r: r)
    }

    /// Runs `body` as app-control runs a request: between `begin()` and `end()`.
    private func duringAnAppControlRequest<T>(_ body: () throws -> T) rethrows -> T {
        SyntheticInputGate.begin()
        defer { SyntheticInputGate.end() }
        return try body()
    }

    /// Every way input reaches the field that app-control (or anything synthetic) could use, each as a call
    /// that would change the text if the field let it.
    private func channels(clipboard: String) -> [(name: String, run: (RunCommandTextView) -> Void)] {
        [
            ("insertText", { $0.insertText(clipboard, replacementRange: self.noReplacement) }),
            ("paste", { $0.paste(nil) }),
            ("pasteAsPlainText", { $0.pasteAsPlainText(nil) }),
            ("pasteAsRichText", { $0.pasteAsRichText(nil) }),
            ("sendAction paste", { _ = NSApp.sendAction(#selector(NSText.paste(_:)), to: $0, from: nil) }),
            ("cut", { $0.selectAll(nil); $0.cut(nil) }),
            ("delete", { $0.selectAll(nil); $0.delete(nil) }),
            ("setMarkedText", { $0.setMarkedText(clipboard, selectedRange: NSRange(location: 0, length: 0),
                                                 replacementRange: self.noReplacement) }),
            ("insertNewline", { $0.doCommand(by: #selector(NSResponder.insertNewline(_:))) }),
            ("accessibility write", { $0.accessibilitySetValue(clipboard, forAttribute: .value) }),
        ]
    }

    /// The clipboard's contents put back when the test ends: paste and cut touch the real one.
    private struct ClipboardSnapshot {
        let items: [[(type: NSPasteboard.PasteboardType, data: Data)]]
        init(_ pb: NSPasteboard) {
            items = (pb.pasteboardItems ?? []).map { item in
                item.types.compactMap { type in item.data(forType: type).map { (type: type, data: $0) } }
            }
        }
        func restore(to pb: NSPasteboard) {
            pb.clearContents()
            let restored = items.map { entries -> NSPasteboardItem in
                let item = NSPasteboardItem()
                for entry in entries { item.setData(entry.data, forType: entry.type) }
                return item
            }
            if !restored.isEmpty { pb.writeObjects(restored) }
        }
    }

    private func withClipboard(_ text: String, _ body: (NSPasteboard) throws -> Void) rethrows {
        let pb = NSPasteboard.general
        let saved = ClipboardSnapshot(pb)
        defer { saved.restore(to: pb) }
        pb.clearContents()
        pb.setString(text, forType: .string)
        try body(pb)
    }

    /// A key event as `AppControlServer.key` builds it: made for the window, then stamped with the marker.
    private func appControlKey(_ chars: String, keyCode: UInt16, in window: NSWindow) throws -> NSEvent {
        let raw = try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [],
                                                 timestamp: ProcessInfo.processInfo.systemUptime,
                                                 windowNumber: window.windowNumber, context: nil,
                                                 characters: chars, charactersIgnoringModifiers: chars.lowercased(),
                                                 isARepeat: false, keyCode: keyCode))
        let event = SyntheticInputGate.stamped(raw)
        XCTAssertTrue(SyntheticInputGate.isSynthetic(event), "harness: the event carries the app-control marker")
        return event
    }

    /// A minimal `NSDraggingInfo`, as app-control's `drop` delivers to a destination view.
    private final class FakeDraggingInfo: NSObject, NSDraggingInfo {
        let pasteboard: NSPasteboard
        let window: NSWindow
        let location: NSPoint
        init(pasteboard: NSPasteboard, window: NSWindow, location: NSPoint) {
            self.pasteboard = pasteboard; self.window = window; self.location = location
        }
        var draggingDestinationWindow: NSWindow? { window }
        var draggingSourceOperationMask: NSDragOperation { .copy }
        var draggingLocation: NSPoint { location }
        var draggedImageLocation: NSPoint { location }
        var draggedImage: NSImage? { nil }
        var draggingPasteboard: NSPasteboard { pasteboard }
        var draggingSource: Any? { nil }
        var draggingSequenceNumber: Int { 0 }
        var draggingFormation: NSDraggingFormation = .default
        var animatesToDestination: Bool = false
        var numberOfValidItemsForDrop: Int = 1
        var springLoadingHighlight: NSSpringLoadingHighlight { .none }
        func slideDraggedImage(to screenPoint: NSPoint) {}
        override func namesOfPromisedFilesDropped(atDestination dropDestination: URL) -> [String]? { nil }
        func enumerateDraggingItems(options enumOpts: NSDraggingItemEnumerationOptions, for view: NSView?,
                                    classes classArray: [AnyClass],
                                    searchOptions: [NSPasteboard.ReadingOptionKey: Any],
                                    using block: (NSDraggingItem, Int, UnsafeMutablePointer<ObjCBool>) -> Void) {}
        func resetSpringLoading() {}
    }

    private enum DropPayload: CaseIterable {
        case text, file
    }

    /// A private pasteboard holding what a drop would carry (the general one stays untouched).
    private func dropPasteboard(_ payload: DropPayload) -> NSPasteboard {
        let pb = NSPasteboard(name: NSPasteboard.Name("redd.run-field.drop.\(UUID().uuidString)"))
        pb.clearContents()
        switch payload {
        case .text: pb.setString(hostile, forType: .string)
        case .file: pb.writeObjects([URL(fileURLWithPath: "/tmp/redd-dropped-script.sh") as NSURL])
        }
        addTeardownBlock { pb.releaseGlobally() }
        return pb
    }

    private func dragInfo(_ pb: NSPasteboard, over field: Field) -> FakeDraggingInfo {
        FakeDraggingInfo(pasteboard: pb, window: field.window,
                         location: field.editor.convert(NSPoint(x: 20, y: 20), to: nil))
    }

    // MARK: 1. type

    func testAppControlTypingIntoTheEmptyCommandFieldChangesNothingAndIsReportedOnce() {
        let f = openSheet()

        duringAnAppControlRequest {
            f.editor.insertText(hostile, replacementRange: noReplacement)
        }

        XCTAssertEqual(f.editor.string, "", "app-control must not put a command in the field")
        XCTAssertEqual(f.rig.sent.refusalReports, [.run])
        XCTAssertEqual(f.rig.sent.frames.count, 1, "the report is the only thing sent")
    }

    func testAppControlTypingNeverChangesACommandAPersonTyped() {
        let f = openSheet(typed: typedByPerson)

        duringAnAppControlRequest {
            f.editor.insertText(hostile, replacementRange: noReplacement)
            f.editor.insertText(hostile, replacementRange: NSRange(location: 0, length: 4))
        }

        XCTAssertTrue(RunViews.sameBytes(f.editor.string, typedByPerson), "got \(f.editor.string.debugDescription)")
        XCTAssertEqual(f.rig.sent.refusalReports, [.run])
    }

    func testAPersonsIdenticalTypingWorksAndIsNotReported() {
        let f = openSheet()

        f.editor.insertText(hostile, replacementRange: noReplacement)

        XCTAssertEqual(f.editor.string, hostile)
        XCTAssertTrue(f.rig.sent.frames.isEmpty)
    }

    func testTypingIsRefusedForAnEventAppControlStampedEvenAfterItsRequestEnded() throws {
        let f = openSheet(typed: typedByPerson)
        let stamped = try RunEvents.appControl(in: f.window)
        XCTAssertEqual(SyntheticInputGate.depth, 0, "harness: no request is running")
        f.editor.currentEvent = { stamped }

        f.editor.insertText(hostile, replacementRange: noReplacement)

        XCTAssertEqual(f.editor.string, typedByPerson)
        XCTAssertEqual(f.rig.sent.refusalReports, [.run])
    }

    func testTypingIsLetThroughForAPersonsEvent() {
        let f = openSheet()
        let click = RunEvents.human(in: f.window)
        f.editor.currentEvent = { click }

        f.editor.insertText("ls", replacementRange: noReplacement)

        XCTAssertEqual(f.editor.string, "ls")
        XCTAssertTrue(f.rig.sent.refusalReports.isEmpty)
    }

    func testImeCompositionAndKeyCommandsFromAppControlChangeNothing() {
        let f = openSheet(typed: typedByPerson)

        duringAnAppControlRequest {
            f.editor.setMarkedText("rm", selectedRange: NSRange(location: 0, length: 2), replacementRange: noReplacement)
            f.editor.doCommand(by: #selector(NSResponder.insertNewline(_:)))
            f.editor.doCommand(by: #selector(NSResponder.insertTab(_:)))
            f.editor.doCommand(by: #selector(NSResponder.deleteBackward(_:)))
        }

        XCTAssertEqual(f.editor.string, typedByPerson)
        XCTAssertFalse(f.editor.hasMarkedText(), "no composition was started")
        XCTAssertEqual(f.rig.sent.refusalReports, [.run])
    }

    func testTheQAInstanceLetsSyntheticTypingAndPasteIntoTheField() {
        let f = openSheet(allowsSynthetic: true)

        withClipboard(" && pwd") { _ in
            duringAnAppControlRequest {
                f.editor.insertText("ls", replacementRange: noReplacement)
                f.editor.paste(nil)
            }
        }

        XCTAssertEqual(f.editor.string, "ls && pwd")
        XCTAssertTrue(f.rig.sent.refusalReports.isEmpty)
    }

    // MARK: 2. key

    func testAKeyAppControlStampedChangesNothingAndIsReportedOnce() throws {
        let f = openSheet(typed: typedByPerson)

        // Letters, Return (a new line in the command) and Delete (erases it).
        for (chars, keyCode) in [("x", UInt16(7)), ("\r", UInt16(36)), ("\u{7f}", UInt16(51))] {
            f.editor.keyDown(with: try appControlKey(chars, keyCode: keyCode, in: f.window))
        }

        XCTAssertTrue(RunViews.sameBytes(f.editor.string, typedByPerson), "got \(f.editor.string.debugDescription)")
        XCTAssertEqual(f.rig.sent.refusalReports, [.run])
    }

    func testAnyKeyWhileAnAppControlRequestRunsChangesNothing() {
        let f = openSheet(typed: typedByPerson)
        let person = RunEvents.humanKey(in: f.window, characters: "x", keyCode: 7)

        duringAnAppControlRequest {
            f.editor.keyDown(with: person)
        }

        XCTAssertEqual(f.editor.string, typedByPerson)
        XCTAssertEqual(f.rig.sent.refusalReports, [.run])
    }

    func testAPersonsKeyIsLetThroughToTheTextSystemAndNotReported() {
        let f = openSheet(typed: typedByPerson)

        f.editor.keyDown(with: RunEvents.humanKey(in: f.window, characters: "x", keyCode: 7))

        XCTAssertTrue(f.rig.sent.refusalReports.isEmpty, "a person's key is not a refusal")
    }

    func testTheQAInstanceLetsAStampedKeyThrough() throws {
        let f = openSheet(allowsSynthetic: true)

        f.editor.keyDown(with: try appControlKey("x", keyCode: 7, in: f.window))

        XCTAssertTrue(f.rig.sent.refusalReports.isEmpty)
    }

    // MARK: 3. paste, cut, delete

    func testAppControlPasteChangesNothingAndIsReportedOnce() {
        let f = openSheet(typed: typedByPerson)

        withClipboard(hostile) { _ in
            duringAnAppControlRequest {
                f.editor.paste(nil)
                _ = NSApp.sendAction(#selector(NSText.paste(_:)), to: f.editor, from: nil)
            }
        }

        XCTAssertEqual(f.editor.string, typedByPerson, "what app-control put on the clipboard must not arrive")
        XCTAssertEqual(f.rig.sent.refusalReports, [.run])
    }

    func testAppControlPasteIntoTheEmptyFieldChangesNothing() {
        let f = openSheet()

        withClipboard(hostile) { _ in
            duringAnAppControlRequest { f.editor.paste(nil) }
        }

        XCTAssertEqual(f.editor.string, "")
    }

    func testAppControlPasteAsPlainTextAndAsRichTextChangeNothing() {
        let f = openSheet(typed: typedByPerson)

        withClipboard(hostile) { _ in
            duringAnAppControlRequest {
                f.editor.pasteAsPlainText(nil)
                f.editor.pasteAsRichText(nil)
            }
        }

        XCTAssertEqual(f.editor.string, typedByPerson)
        XCTAssertEqual(f.rig.sent.refusalReports, [.run])
    }

    func testAppControlCutLeavesTheTextAndTheClipboardAlone() {
        let f = openSheet(typed: typedByPerson)

        withClipboard("clipboard-sentinel") { pb in
            duringAnAppControlRequest {
                f.editor.selectAll(nil)
                f.editor.cut(nil)
            }
            XCTAssertEqual(pb.string(forType: .string), "clipboard-sentinel", "a refused cut copies nothing")
        }

        XCTAssertEqual(f.editor.string, typedByPerson, "a refused cut removes nothing")
        XCTAssertEqual(f.rig.sent.refusalReports, [.run])
    }

    func testAppControlDeleteLeavesTheText() {
        let f = openSheet(typed: typedByPerson)

        duringAnAppControlRequest {
            f.editor.selectAll(nil)
            f.editor.delete(nil)
        }

        XCTAssertEqual(f.editor.string, typedByPerson)
        XCTAssertEqual(f.rig.sent.refusalReports, [.run])
    }

    func testAPersonsPasteAndCutWork() {
        let f = openSheet()

        withClipboard("git status") { pb in
            f.editor.paste(nil)
            XCTAssertEqual(f.editor.string, "git status", "a person's paste arrives")
            XCTAssertEqual(f.sheet.lineCountText, "1 line", "and the sheet notices")

            f.editor.selectAll(nil)
            f.editor.cut(nil)
            XCTAssertEqual(f.editor.string, "", "a person's cut removes the text")
            XCTAssertEqual(pb.string(forType: .string), "git status", "and copies it")
        }
        XCTAssertTrue(f.rig.sent.frames.isEmpty)
    }

    func testEveryWayAppControlCanReachTheFieldIsRefusedAndReported() {
        let f = openSheet(typed: typedByPerson)

        withClipboard(hostile) { _ in
            for channel in channels(clipboard: hostile) {
                f.rig.clock.date.addTimeInterval(2)   // past the one-a-second limit: each refusal gets its own report
                let before = f.rig.sent.refusalReports.count
                let acting = channel.name != "accessibility write"

                if acting {
                    duringAnAppControlRequest { channel.run(f.editor) }
                } else {
                    channel.run(f.editor)   // an Accessibility write is not a request of app-control's
                }

                XCTAssertEqual(f.editor.string, typedByPerson, "\(channel.name) changed the text")
                XCTAssertEqual(f.rig.sent.refusalReports.count, before + 1, "\(channel.name) was not reported")
            }
        }
    }

    func testABurstOfRefusedInputIsReportedOncePerSecond() {
        let f = openSheet(typed: typedByPerson)

        duringAnAppControlRequest {
            for _ in 0..<10 { f.editor.insertText(hostile, replacementRange: noReplacement) }
        }
        XCTAssertEqual(f.rig.sent.refusalReports, [.run], "ten refusals in one second: one report")

        f.rig.clock.date.addTimeInterval(1.5)
        duringAnAppControlRequest { f.editor.insertText(hostile, replacementRange: noReplacement) }
        XCTAssertEqual(f.rig.sent.refusalReports, [.run, .run], "the next second reports again")
    }

    // MARK: 4. drop and Services

    func testAppControlDropIsNotAcceptedAndChangesNothing() {
        for payload in DropPayload.allCases {
            let f = openSheet(typed: typedByPerson)
            let info = dragInfo(dropPasteboard(payload), over: f)

            duringAnAppControlRequest {
                XCTAssertEqual(f.editor.draggingEntered(info), [], "\(payload): a drag over the field is not accepted")
                XCTAssertFalse(f.editor.performDragOperation(info), "\(payload): the drop is not performed")
            }

            XCTAssertEqual(f.editor.string, typedByPerson, "\(payload) changed the text")
            XCTAssertEqual(f.rig.sent.refusalReports, [.run], "\(payload)")
        }
    }

    func testAPersonsDropIsNotReported() {
        let f = openSheet()
        let info = dragInfo(dropPasteboard(.text), over: f)

        _ = f.editor.draggingEntered(info)
        _ = f.editor.performDragOperation(info)

        XCTAssertTrue(f.rig.sent.refusalReports.isEmpty)
    }

    func testTheServicesPathCannotReadTextIntoTheFieldForAppControl() {
        let f = openSheet(typed: typedByPerson)
        let pb = dropPasteboard(.text)

        duringAnAppControlRequest {
            XCTAssertFalse(f.editor.readSelection(from: pb))
            XCTAssertFalse(f.editor.readSelection(from: pb, type: .string))
        }

        XCTAssertEqual(f.editor.string, typedByPerson)
        XCTAssertEqual(f.rig.sent.refusalReports, [.run])
    }

    func testAPersonsServicesReadWorks() {
        let f = openSheet()
        let pb = dropPasteboard(.text)

        XCTAssertTrue(f.editor.readSelection(from: pb))

        XCTAssertEqual(f.editor.string, hostile)
        XCTAssertTrue(f.rig.sent.refusalReports.isEmpty)
    }

    // MARK: Undo

    func testAppControlCannotUndoOrRedoAPersonsEditing() {
        let f = openSheet(typed: "keep this")
        f.editor.selectAll(nil)
        f.editor.delete(nil)   // a person deletes it all
        XCTAssertEqual(f.editor.string, "", "harness: the person deleted the text")
        XCTAssertNotNil(f.editor.undoManager, "harness: a person can undo")

        duringAnAppControlRequest {
            XCTAssertNil(f.editor.undoManager, "app-control gets no undo stack to roll back with")
            f.editor.undoManager?.undo()
            _ = NSApp.sendAction(Selector(("undo:")), to: nil, from: nil)
        }

        XCTAssertEqual(f.editor.string, "")
    }

    // MARK: 5. Programmatic edits

    func testSettingTheStringFromCodeIsRefusedEvenWithNoAppControlRequestRunning() {
        let f = openSheet(typed: typedByPerson)
        XCTAssertEqual(SyntheticInputGate.depth, 0, "harness: no request is running")

        f.editor.string = "x"

        XCTAssertEqual(f.editor.string, typedByPerson)
        XCTAssertEqual(f.rig.sent.refusalReports, [.run], "reported, so a probe through the text view is audited")
    }

    func testSettingTheStringFromCodeIsRefusedForAnEmptyFieldAndForTheQAInstance() {
        let empty = openSheet()
        empty.editor.string = "x"
        XCTAssertEqual(empty.editor.string, "")

        let qa = openSheet(typed: typedByPerson, allowsSynthetic: true)
        qa.editor.string = "x"
        XCTAssertEqual(qa.editor.string, typedByPerson, "the QA instance types through the keyboard path, not string =")
    }

    func testSetReviewedTextSetsTheTextByteForByteAndTheSheetFollows() {
        let f = openSheet()
        var changes = 0
        let sheetsHandler = f.editor.onTextChanged
        f.editor.onTextChanged = { changes += 1; sheetsHandler() }
        let offered = "echo offered\n\tsecond line \"quoted\" caf\u{65}\u{301}"

        f.editor.setReviewedText(offered)

        XCTAssertTrue(RunViews.sameBytes(f.editor.string, offered), "got \(f.editor.string.debugDescription)")
        XCTAssertGreaterThanOrEqual(changes, 1, "the text-changed hook is told")
        XCTAssertEqual(f.sheet.lineCountText, "2 lines", "the sheet's line count follows")
        XCTAssertTrue(f.rig.sent.frames.isEmpty, "setting reviewed text is not a refusal")
    }

    func testSetReviewedTextReplacesWhatWasThere() {
        let f = openSheet(typed: typedByPerson)

        f.editor.setReviewedText("echo offered\nsecond line")

        XCTAssertTrue(RunViews.sameBytes(f.editor.string, "echo offered\nsecond line"))
    }

    func testAPersonCanTypeAfterTheTextWasSetForReview() {
        let f = openSheet()
        f.editor.setReviewedText("echo offered")

        f.editor.typeAsPerson(" --edited", appending: true)

        XCTAssertEqual(f.editor.string, "echo offered --edited")
        XCTAssertTrue(f.rig.sent.refusalReports.isEmpty)
    }

    func testUndoAfterSetReviewedTextDoesNotBringBackTheTextBefore() {
        let f = openSheet(typed: "first draft")
        f.editor.typeAsPerson(" and more", appending: true)
        XCTAssertEqual(f.editor.undoManager?.canUndo, true, "harness: the person's typing can be undone")

        f.editor.setReviewedText("echo offered")

        XCTAssertNotEqual(f.editor.undoManager?.canUndo, true, "the undo stack is cleared")
        f.editor.undoManager?.undo()
        XCTAssertEqual(f.editor.string, "echo offered")
    }

    func testAFieldOpenedPrefilledHoldsTheOfferedTextExactly() {
        let offered = "git status\n  --short\n"
        let f = openSheet(initialText: offered)

        XCTAssertTrue(RunViews.sameBytes(f.editor.string, offered), "a trailing newline included")
        XCTAssertNotEqual(f.sheet.lineCountText, "0 lines")
    }

    // MARK: 6. Reading

    private let secretCommand = "echo SECRET-CMD-91b2"
    private let secretDirectory = "/Users/dev/secret-dir-91b2"
    private var secrets: [String] { ["SECRET-CMD-91b2", "secret-dir-91b2"] }

    private func openSheetWithSecrets(allowsSynthetic: Bool = false) -> Field {
        openSheet(typed: secretCommand, cwd: secretDirectory, allowsSynthetic: allowsSynthetic)
    }

    /// Every string in a dictionary, array or string, however deep.
    private func strings(in value: Any) -> [String] {
        switch value {
        case let s as String: return [s]
        case let d as [String: Any]: return d.values.flatMap { strings(in: $0) }
        case let a as [Any]: return a.flatMap { strings(in: $0) }
        default: return ["\(value)"]
        }
    }

    private func enclosingRedactedRoot(of view: NSView) -> NSView? {
        var current: NSView? = view
        while let v = current {
            if v is RunCardRedactedView { return v }
            current = v.superview
        }
        return nil
    }

    func testAppControlsTextReaderCannotReadTheCommandAPersonTyped() {
        let f = openSheetWithSecrets()

        XCTAssertNil(AppControlAX.text(of: f.editor, allowsSynthetic: false))
        XCTAssertEqual(AppControlAX.text(of: f.editor, allowsSynthetic: true), secretCommand, "the QA instance reads it")
    }

    func testAppControlsAccessibilityWalksNeverMeetTheCommandOrTheDirectory() throws {
        let f = openSheetWithSecrets()
        let content = try XCTUnwrap(f.window.contentView)

        let hits = AppControlAX.hits(under: content, in: f.window, allowsSynthetic: false)

        XCTAssertTrue(hits.contains { $0.text == AppControlAX.runOutputHiddenText },
                      "harness: the withheld regions read as the fixed text: \(hits.map { $0.text ?? "-" })")
        for hit in hits {
            for secret in secrets { XCTAssertFalse(hit.text?.contains(secret) ?? false, "\(hit)") }
        }
    }

    func testTheAxDumpOfTheSheetCarriesNeitherTheCommandNorTheDirectory() throws {
        let f = openSheetWithSecrets()
        let content = try XCTUnwrap(f.window.contentView)

        let dump = strings(in: AppControlAX.dump(content, 0, allowsSynthetic: false))

        XCTAssertTrue(dump.contains(AppControlAX.runOutputHiddenText), "harness: the fixed text is in the dump")
        for secret in secrets {
            XCTAssertFalse(dump.contains { $0.contains(secret) }, "the ax dump carries \(secret): \(dump)")
        }
    }

    func testTheFieldReportsNoValueToAnAccessibilityClientInTheRealApp() {
        let f = openSheetWithSecrets()
        f.editor.selectAll(nil)

        XCTAssertNil(f.editor.accessibilityValue())
        XCTAssertNil(f.editor.accessibilitySelectedText())
        XCTAssertNil(f.editor.accessibilityString(for: NSRange(location: 0, length: 4)))
        XCTAssertNil(f.editor.accessibilityAttributedString(for: NSRange(location: 0, length: 4)))
    }

    func testTheFieldReportsItsTextToAnAccessibilityClientInTheQABuild() {
        let f = openSheetWithSecrets(allowsSynthetic: true)
        f.editor.selectAll(nil)

        XCTAssertEqual(f.editor.accessibilityValue(), secretCommand)
        XCTAssertEqual(f.editor.accessibilitySelectedText(), secretCommand)
        XCTAssertEqual(f.editor.accessibilityString(for: NSRange(location: 0, length: 4)), "echo")
    }

    func testTheCommandFieldAndTheDirectoryAreEachInsideAWithheldRoot() throws {
        let f = openSheetWithSecrets()
        let content = try XCTUnwrap(f.window.contentView)
        let directory = try XCTUnwrap(RunViews.all(in: content).first { $0.accessibilityIdentifier() == "run-directory" },
                                      "harness: the directory label is on the sheet")

        for (name, view) in [("command field", f.editor as NSView), ("directory", directory)] {
            let root = try XCTUnwrap(enclosingRedactedRoot(of: view), "\(name) is not inside a withheld block")
            XCTAssertTrue(AppControlAX.isWithheldRoot(root), name)
            XCTAssertTrue(AppControlAX.isWithheld(view, allowsSynthetic: false), name)
            XCTAssertFalse(AppControlAX.isWithheld(view, allowsSynthetic: true), "\(name): the QA instance reads it")
            XCTAssertNil(AppControlAX.text(of: view, allowsSynthetic: false), name)
        }
    }

    func testTheSheetsOutputGivesNoValueToAnAccessibilityClientInTheRealApp() {
        let f = openSheetWithSecrets()
        let output = f.sheet.output
        output.setText("OUTPUT-SECRET-91b2\n")

        output.allowsSynthetic = { false }
        XCTAssertTrue(AppControlAX.isWithheldRoot(output))
        XCTAssertNil(output.accessibilityValue())
        XCTAssertFalse(output.textView.isAccessibilityElement(), "the text inside is not an element of its own")
        XCTAssertNil(output.textView.accessibilityValue())

        output.allowsSynthetic = { true }
        XCTAssertEqual(output.accessibilityValue() as? String, "OUTPUT-SECRET-91b2\n", "the QA instance reads it")
        XCTAssertTrue(output.textView.isAccessibilityElement())
    }

    // The result cards: what an Accessibility client reaches through the system's own path.

    private func expandedCard() -> (card: RunResultCardView, rig: RunStoreRig) {
        let rig = RunStoreRig()
        let record = RunStoreRig.record(script: secretCommand, cwd: secretDirectory,
                                        output: RunOutput(head: "OUTPUT-SECRET-91b2\n", tail: "", omittedLines: 0))
        return (makeCard(rig, record: record, expanded: true).card, rig)
    }

    private func withheldBlocks(in card: RunResultCardView) -> [NSView] {
        RunViews.all(in: card).filter { $0 is RunCardRedactedView || $0 is RunOutputView }
    }

    private func setAccessibilityGate(_ allows: Bool, on blocks: [NSView]) {
        for block in blocks {
            (block as? RunCardRedactedView)?.allowsSynthetic = { allows }
            (block as? RunOutputView)?.allowsSynthetic = { allows }
        }
    }

    func testACardsCommandAndDirectoryBlocksAreWithheldRootsLabelledWithAFixedSentence() {
        let (card, _) = expandedCard()
        let blocks = withheldBlocks(in: card)
        XCTAssertGreaterThanOrEqual(blocks.count, 2, "harness: command, directory and output are in withheld blocks")
        setAccessibilityGate(false, on: blocks)

        for block in blocks {
            XCTAssertTrue(AppControlAX.isWithheldRoot(block), "\(type(of: block))")
            XCTAssertEqual(block.accessibilityChildren()?.count ?? 0, 0, "\(type(of: block)) leads nowhere")
        }
        for block in blocks.compactMap({ $0 as? RunCardRedactedView }) {
            XCTAssertEqual(block.accessibilityLabel(), RunCardRedactedView.withheldLabel)
            for secret in secrets { XCTAssertFalse(RunCardRedactedView.withheldLabel.contains(secret)) }
        }
        for block in blocks.compactMap({ $0 as? RunOutputView }) {
            XCTAssertNil(block.accessibilityValue())
        }
    }

    func testTheQABuildReadsACardsCommandAndDirectoryBlocks() {
        let (card, _) = expandedCard()
        let blocks = withheldBlocks(in: card)
        setAccessibilityGate(true, on: blocks)

        let labels = blocks.compactMap { ($0 as? RunCardRedactedView)?.accessibilityLabel() }

        XCTAssertTrue(labels.contains { $0.contains("SECRET-CMD-91b2") }, "the command: \(labels)")
        XCTAssertTrue(labels.contains { $0.contains("secret-dir-91b2") }, "the directory: \(labels)")
    }

    func testNothingReachableFromACardThroughTheSystemAccessibilityPathCarriesTheCommandTheDirectoryOrTheOutput() {
        let (card, _) = expandedCard()
        setAccessibilityGate(false, on: withheldBlocks(in: card))
        let everything = secrets + ["OUTPUT-SECRET-91b2"]

        var seen: [String] = []
        func walk(_ element: AnyObject, depth: Int) {
            guard depth < 14 else { return }
            for key in ["accessibilityLabel", "accessibilityTitle", "accessibilityValue", "accessibilityHelp",
                        "accessibilitySelectedText"] {
                if let s = AppControlAX.value(element, key) as? String { seen.append(s) }
            }
            for child in (AppControlAX.value(element, "accessibilityChildren") as? [AnyObject]) ?? [] {
                walk(child, depth: depth + 1)
            }
        }
        walk(card, depth: 0)

        XCTAssertFalse(seen.isEmpty, "harness: the walk met something")
        for secret in everything {
            XCTAssertFalse(seen.contains { $0.contains(secret) }, "reachable text carries \(secret): \(seen)")
        }
    }

    func testAnExpandedCardsCommandAndMetaTextCannotBeSelected() {
        let (card, _) = expandedCard()
        let fields = RunViews.all(in: card).compactMap { $0 as? NSTextField }
            .filter { field in secrets.contains { field.stringValue.contains($0) } }

        XCTAssertGreaterThanOrEqual(fields.count, 2, "harness: the command and the directory are on the card")
        for field in fields {
            XCTAssertFalse(field.isSelectable, "\"\(field.stringValue.prefix(30))\" is selectable (its editor would be readable)")
        }
    }

    // MARK: 7. Accessibility writes

    func testAnAccessibilityWriteIsRefusedWithVoiceOverOffAndReported() {
        let f = openSheet(typed: typedByPerson)

        XCTAssertFalse(f.editor.accessibilityIsAttributeSettable(.value), "the value is not offered as settable")
        f.editor.accessibilitySetValue(hostile, forAttribute: .value)

        XCTAssertEqual(f.editor.string, typedByPerson)
        XCTAssertEqual(f.rig.sent.refusalReports, [.run])
    }

    func testAnAccessibilityWriteIsNotRefusedWithVoiceOverOn() {
        let f = openSheet(typed: typedByPerson, voiceOver: true)

        f.editor.accessibilitySetValue("echo from voiceover", forAttribute: .value)

        XCTAssertTrue(f.rig.sent.refusalReports.isEmpty, "assistive technology is not refused")
    }

    func testAnAccessibilityWriteIsNotRefusedInTheQABuild() {
        let f = openSheet(typed: typedByPerson, allowsSynthetic: true)

        f.editor.accessibilitySetValue("echo from qa", forAttribute: .value)

        XCTAssertTrue(f.rig.sent.refusalReports.isEmpty)
    }

    // MARK: 8. Always-on scroller and line count

    private func scrollView(of f: Field) -> NSScrollView? { f.editor.enclosingScrollView }

    func testTheFieldsScrollerIsAlwaysOnAndNeverHidesItself() throws {
        let f = openSheet()
        let scroll = try XCTUnwrap(scrollView(of: f), "the field sits in a scroll view")

        XCTAssertTrue(scroll.hasVerticalScroller)
        XCTAssertFalse(scroll.autohidesScrollers, "text below the visible part must not go unnoticed")
        XCTAssertEqual(scroll.scrollerStyle, .legacy, "an overlay scroller would hide itself anyway")
    }

    func testTheScrollerStaysOnWhenTheTextIsLong() throws {
        let f = openSheet()
        f.editor.typeAsPerson((1...60).map { "line \($0)" }.joined(separator: "\n"))
        f.window.contentView?.layoutSubtreeIfNeeded()
        let scroll = try XCTUnwrap(scrollView(of: f))

        XCTAssertTrue(scroll.hasVerticalScroller)
        XCTAssertFalse(scroll.autohidesScrollers)
        XCTAssertEqual(scroll.verticalScroller?.isHidden, false)
    }

    func testTheLineCountUnderTheFieldReadsZeroOneTwoAndSevenLines() {
        let cases: [(text: String, expected: String)] = [
            ("", "0 lines"),
            ("a", "1 line"),
            ("a\nb", "2 lines"),
            ((1...7).map { "l\($0)" }.joined(separator: "\n"), "7 lines"),
        ]

        for (text, expected) in cases {
            let f = openSheet()
            if !text.isEmpty { f.editor.typeAsPerson(text) }
            let label = RunViews.all(in: f.window.contentView!).compactMap { $0 as? NSTextField }
                .first { $0.accessibilityIdentifier() == "run-line-count" }

            XCTAssertEqual(f.sheet.lineCountText, expected, "for \(text.debugDescription)")
            XCTAssertEqual(label?.stringValue, expected, "what is on screen for \(text.debugDescription)")
        }
    }

    func testTheLineCountStartsAtZeroLinesForAnEmptyField() {
        XCTAssertEqual(openSheet().sheet.lineCountText, "0 lines")
    }

    func testTheLineCountFollowsAPersonsTypingAndSetReviewedText() {
        let f = openSheet(typed: "a")
        XCTAssertEqual(f.sheet.lineCountText, "1 line")

        f.editor.typeAsPerson("\nb\nc", appending: true)
        XCTAssertEqual(f.sheet.lineCountText, "3 lines")

        f.editor.setReviewedText("echo offered\nsecond line")
        XCTAssertEqual(f.sheet.lineCountText, "2 lines")

        f.editor.setReviewedText("")
        XCTAssertEqual(f.sheet.lineCountText, "0 lines")
    }

    func testTextBelowTheVisibleFieldIsStillCounted() {
        let f = openSheet()
        let lines = (1...40).map { "line \($0)" }   // a 130 pt field shows about eight of these

        f.editor.typeAsPerson(lines.joined(separator: "\n"))

        XCTAssertEqual(f.sheet.lineCountText, "40 lines")
    }

    func testARefusedInputDoesNotChangeTheLineCount() {
        let f = openSheet(typed: "a\nb")

        duringAnAppControlRequest {
            f.editor.insertText("\n\n\n", replacementRange: noReplacement)
        }

        XCTAssertEqual(f.sheet.lineCountText, "2 lines")
    }

    // MARK: 9. The report carries no content

    func testTheRefusalReportNamesOnlyTheOperationAndTheChannel() throws {
        let secretTyped = "echo TYPED-SECRET-5d7e"
        let f = openSheet(typed: secretTyped)

        duringAnAppControlRequest {
            f.editor.insertText(hostile, replacementRange: noReplacement)
        }

        let frame = try XCTUnwrap(f.rig.sent.frames.first)
        XCTAssertEqual(f.rig.sent.frames.count, 1)
        XCTAssertEqual(Set(frame.jsonObject.keys), ["type", "op", "channel"])
        XCTAssertEqual(frame.jsonObject["type"] as? String, "run_command_refusal_report")
        XCTAssertEqual(frame.jsonObject["op"] as? String, "run")
        XCTAssertEqual(frame.jsonObject["channel"] as? String, "app_control")
        let wire = String(data: try XCTUnwrap(frame.encoded()), encoding: .utf8) ?? ""
        XCTAssertFalse(wire.contains("TYPED-SECRET-5d7e"), "the command a person typed is not in the report: \(wire)")
        XCTAssertFalse(wire.contains(hostile), "what app-control tried to type is not in the report: \(wire)")
        XCTAssertFalse(wire.contains("billing"), "nor the directory: \(wire)")
    }
}
