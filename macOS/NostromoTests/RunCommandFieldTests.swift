import XCTest
import AppKit

// The Run Command sheet's command field: what runs is what the operator typed, so only the operator may put
// text in it, and nothing but the operator may read it.
//
// Contract in brief:
//   * App-control (`bin/nostromo-app type / key / paste / drop`, every request run between
//     `SyntheticInputGate.begin()` and `end()`), an event it stamped, an Accessibility write (VoiceOver or not),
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

// Marked deprecated only so that calling the field's deprecated Accessibility methods does not warn.
@available(macOS, deprecated: 10.10)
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

    /// A sheet whose field judges input as the real app does (no QA) unless told otherwise,
    /// holding `typed` (typed by a person) or `initialText`.
    private func openSheet(typed: String? = nil, initialText: String? = nil, cwd: String? = "/Users/dev/billing",
                           allowsSynthetic: Bool = false) -> Field {
        let rig = RunStoreRig()
        let r = makeSheet(rig, cwd: cwd, initialText: initialText)
        r.sheet.editor.allowsSynthetic = { allowsSynthetic }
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

    // MARK: Drawn in the order written, whatever letters the command holds

    private var rightToLeftCommands: [(name: String, command: String)] {
        [("Hebrew at both ends", "\u{05D0}bc echo \u{05EA}"),
         ("Arabic at both ends", "\u{0627}abc \u{0645}"),
         ("Hebrew on a later line", "echo ok\n\u{05D0}bc \u{05EA}")]
    }

    private func assertFieldIsLeftToRight(_ editor: RunCommandTextView, _ name: String,
                                          file: StaticString = #filePath, line: UInt = #line) {
        let override = NSNumber(value: NSWritingDirection.leftToRight.rawValue | (1 << 1))
        guard let storage = editor.textStorage, storage.length > 0 else {
            return XCTFail("\(name): the field holds no text", file: file, line: line)
        }
        for index in [0, storage.length - 1] {
            XCTAssertEqual(storage.attribute(.writingDirection, at: index, effectiveRange: nil) as? [NSNumber], [override],
                           "\(name): override at \(index)", file: file, line: line)
        }
        XCTAssertEqual(editor.baseWritingDirection, .leftToRight, "\(name): left-to-right paragraph", file: file, line: line)
        XCTAssertEqual(editor.typingAttributes[.writingDirection] as? [NSNumber], [override],
                       "\(name): what is typed next follows", file: file, line: line)
        XCTAssertTrue(DrawnText.isDrawnLeftToRight(NSAttributedString(attributedString: storage)),
                      "\(name): drawn in the order written", file: file, line: line)
    }

    func testTheFieldDrawsReviewedTextLeftToRightWhateverLettersItHolds() {
        for (name, command) in rightToLeftCommands {
            let f = openSheet()

            f.editor.setReviewedText(command)

            XCTAssertTrue(RunViews.sameBytes(f.editor.string, command), "\(name): the bytes are untouched")
            assertFieldIsLeftToRight(f.editor, name)
        }
    }

    func testTextAPersonTypesOrPastesIsDrawnLeftToRightToo() {
        for (name, command) in rightToLeftCommands {
            let f = openSheet()

            f.editor.typeAsPerson(command)
            assertFieldIsLeftToRight(f.editor, "\(name), typed")

            f.editor.typeAsPerson(" \u{05D1}\u{05D2}", appending: true)
            XCTAssertTrue(RunViews.sameBytes(f.editor.string, command + " \u{05D1}\u{05D2}"), name)
            assertFieldIsLeftToRight(f.editor, "\(name), typed on")
        }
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

    func testAnAccessibilityWriteIsRefusedAndReported() {
        let f = openSheet(typed: typedByPerson)

        XCTAssertFalse(f.editor.accessibilityIsAttributeSettable(.value), "the value is not offered as settable")
        f.editor.accessibilitySetValue(hostile, forAttribute: .value)

        XCTAssertEqual(f.editor.string, typedByPerson)
        XCTAssertEqual(f.rig.sent.refusalReports, [.run])
    }

    func testAnAccessibilityWriteIsRefusedEvenWithVoiceOverOn() {
        // Assistive technology types through `insertText`; replacing the value is what any process with
        // Accessibility permission can do, so VoiceOver being on does not open it.
        let f = openSheet(typed: typedByPerson)

        f.editor.accessibilitySetValue("echo from voiceover", forAttribute: .value)
        f.editor.accessibilitySetValue("x", forAttribute: .selectedText)

        XCTAssertEqual(f.editor.string, typedByPerson)
        XCTAssertEqual(f.rig.sent.refusalReports, [.run])
    }

    func testAnAccessibilityWriteIsNotRefusedInTheQABuild() {
        let f = openSheet(typed: typedByPerson, allowsSynthetic: true)

        f.editor.accessibilitySetValue("echo from qa", forAttribute: .value)

        XCTAssertTrue(f.rig.sent.refusalReports.isEmpty)
    }

    /// An ordinary text view set up like the command field and hosted in a window of its own: what AppKit offers
    /// an Accessibility client when nothing is withheld.
    private func plainTextView(like editor: RunCommandTextView) -> NSTextView {
        let plain = NSTextView(frame: editor.frame)
        plain.isRichText = editor.isRichText
        plain.isEditable = editor.isEditable
        plain.isSelectable = editor.isSelectable
        plain.string = editor.string
        let scroll = NSScrollView(frame: NSRect(origin: .zero, size: editor.frame.size))
        scroll.documentView = plain
        makeHostWindow().contentView!.addSubview(scroll)
        return plain
    }

    func testNoAttributeOfTheFieldIsOfferedAsSettableInTheRealApp() {
        let f = openSheet(typed: typedByPerson)
        let names = f.editor.accessibilityAttributeNames()

        XCTAssertTrue(names.contains(.value), "harness: the field lists its attributes: \(names)")
        for name in names {
            XCTAssertFalse(f.editor.accessibilityIsAttributeSettable(name), "\(name.rawValue) is offered as settable")
        }
    }

    func testTheQABuildOffersAsSettableWhatAnOrdinaryTextViewDoes() {
        let f = openSheet(typed: typedByPerson, allowsSynthetic: true)
        let plain = plainTextView(like: f.editor)
        let names = f.editor.accessibilityAttributeNames()

        XCTAssertTrue(f.editor.accessibilityIsAttributeSettable(.value))
        for name in names {
            XCTAssertEqual(f.editor.accessibilityIsAttributeSettable(name), plain.accessibilityIsAttributeSettable(name),
                           name.rawValue)
        }
    }

    func testAnAccessibilityValueWriteReplacesTheTextInTheQABuild() {
        let f = openSheet(typed: typedByPerson, allowsSynthetic: true)

        f.editor.accessibilitySetValue("echo from qa", forAttribute: .value)

        XCTAssertEqual(f.editor.string, "echo from qa")
        XCTAssertTrue(f.rig.sent.refusalReports.isEmpty)
    }

    func testAnAccessibilitySelectedTextWriteReplacesTheSelectionInTheQABuild() {
        let f = openSheet(typed: typedByPerson, allowsSynthetic: true)
        f.editor.setSelectedRange((typedByPerson as NSString).range(of: "mine"))

        f.editor.accessibilitySetValue("yours", forAttribute: .selectedText)

        XCTAssertEqual(f.editor.string, "echo yours")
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

    // MARK: 10. Hidden characters are shown, and the bytes stay what they were

    // A hidden character (bidirectional control, zero-width character, ...) is given a gap in the field and a
    // red `U+XXXX` badge in it, however it got there: offered, typed, pasted. Only attributes change.

    private let hiddenText = "echo a\u{202E}b\u{200B}c"
    /// "echo a" is six units: the override sits at 6 and the zero-width space at 8.
    private let hiddenRanges = [NSRange(location: 6, length: 1), NSRange(location: 8, length: 1)]

    /// Where the field's text storage carries a `.kern`, by UTF-16 offset, and how much.
    private func kerns(of editor: RunCommandTextView) -> [Int: Double] {
        guard let storage = editor.textStorage else { return [:] }
        var found: [Int: Double] = [:]
        for i in 0..<storage.length {
            if let value = storage.attribute(.kern, at: i, effectiveRange: nil) as? NSNumber {
                found[i] = value.doubleValue
            }
        }
        return found
    }

    private func assertBadged(_ f: Field, text: String, ranges: [NSRange], route: String,
                              file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertTrue(RunViews.sameBytes(f.editor.string, text),
                      "\(route): the bytes changed: \(f.editor.string.debugDescription)", file: file, line: line)
        XCTAssertEqual(f.editor.hiddenCharacters.map(\.range), ranges, "\(route): hiddenCharacters", file: file, line: line)
        let found = kerns(of: f.editor)
        let lastUnits = Set(ranges.map { $0.location + $0.length - 1 })
        XCTAssertEqual(Set(found.keys), lastUnits,
                       "\(route): a gap on each hidden character's last UTF-16 unit and on nothing else", file: file, line: line)
        for (offset, width) in found {
            XCTAssertEqual(width, Double(RunCommandTextView.badgeWidth), "\(route): gap width at \(offset)", file: file, line: line)
        }
    }

    func testHiddenCharactersInAnOfferedCommandAreBadgedAndTheBytesAreUntouched() {
        let f = openSheet(initialText: hiddenText)
        assertBadged(f, text: hiddenText, ranges: hiddenRanges, route: "offered")
    }

    func testHiddenCharactersAPersonTypesAreBadgedAndTheBytesAreUntouched() {
        let f = openSheet(typed: hiddenText)
        assertBadged(f, text: hiddenText, ranges: hiddenRanges, route: "typed")
    }

    func testHiddenCharactersAPersonPastesAreBadgedAndTheBytesAreUntouched() {
        let f = openSheet()
        // AppKit's own plain-text paste drops U+202E before the field sees it (so the field shows, and the
        // daemon gets, what AppKit kept); every other hidden character arrives and is badged.
        let pasted = "echo a\u{200B}b\u{00A0}c"
        withClipboard(pasted) { _ in f.editor.paste(nil) }
        assertBadged(f, text: pasted, ranges: [NSRange(location: 6, length: 1), NSRange(location: 8, length: 1)],
                     route: "pasted")
    }

    func testATagCharacterIsTwoUnitsLongAndTheGapIsOnItsLastUnit() {
        let text = "ls \u{E0041}x"   // l s space (0-2), the tag character (3-4), x
        let f = openSheet(initialText: text)

        assertBadged(f, text: text, ranges: [NSRange(location: 3, length: 2)], route: "tag character")
    }

    func testTextWithNoHiddenCharactersHasNoGapAnywhere() {
        let text = "echo 'a\tb'\n\tcaf\u{E9} \u{1F600} \u{65E5}\u{672C}"
        for route in ["offered", "typed"] {
            let f = route == "offered" ? openSheet(initialText: text) : openSheet(typed: text)
            XCTAssertTrue(kerns(of: f.editor).isEmpty, "\(route): ordinary text must not be given a gap")
            XCTAssertTrue(f.editor.hiddenCharacters.isEmpty, route)
            XCTAssertTrue(RunViews.sameBytes(f.editor.string, text), route)
        }
    }

    func testTheGapGoesAgainWhenThePersonDeletesTheHiddenCharacter() {
        let f = openSheet(typed: "ab\u{200B}c")
        XCTAssertEqual(kerns(of: f.editor).count, 1, "harness: the hidden character has a gap")

        f.editor.setSelectedRange(NSRange(location: 2, length: 1))
        f.editor.delete(nil)

        XCTAssertEqual(f.editor.string, "abc")
        XCTAssertTrue(kerns(of: f.editor).isEmpty, "no gap is left behind")
        XCTAssertTrue(f.editor.hiddenCharacters.isEmpty)
    }

    func testTheGapGoesAgainWhenTheTextIsReplacedByOrdinaryText() {
        let f = openSheet(initialText: hiddenText)

        f.editor.setReviewedText("echo ordinary")

        XCTAssertTrue(kerns(of: f.editor).isEmpty)
        XCTAssertTrue(f.editor.hiddenCharacters.isEmpty)
    }

    func testACharacterTypedRightAfterAHiddenCharacterGetsNoGap() {
        let f = openSheet(typed: "a\u{200B}")
        XCTAssertEqual(Set(kerns(of: f.editor).keys), [1], "harness: the hidden character is at offset 1")

        f.editor.typeAsPerson("b", appending: true)
        f.editor.typeAsPerson("c", appending: true)

        XCTAssertEqual(f.editor.string, "a\u{200B}bc")
        XCTAssertEqual(Set(kerns(of: f.editor).keys), [1], "only the hidden character has a gap, not what follows it")
    }

    func testTheStartFrameForAHiddenCharacterCommandIsByteIdenticalToTheFieldText() throws {
        let f = openSheet(typed: hiddenText)
        tick(f)

        f.sheet.performRun(event: RunEvents.human(in: f.window))

        let start = try XCTUnwrap(f.rig.sent.starts.first)
        XCTAssertEqual(f.rig.sent.starts.count, 1)
        XCTAssertTrue(RunViews.sameBytes(start.script, hiddenText), "got \(start.script.debugDescription)")
        XCTAssertTrue(RunViews.sameBytes(start.script, f.editor.string))
    }

    // The badge itself: a red box where the character is.

    /// How many (sampled) pixels of `view` are red like `NSColor.systemRed`.
    private func redPixelCount(in view: NSView) -> Int {
        view.window?.contentView?.layoutSubtreeIfNeeded()
        view.layoutSubtreeIfNeeded()
        guard let rep = view.bitmapImageRepForCachingDisplay(in: view.bounds) else { return -1 }
        view.cacheDisplay(in: view.bounds, to: rep)
        var count = 0
        for y in stride(from: 0, to: rep.pixelsHigh, by: 2) {
            for x in stride(from: 0, to: rep.pixelsWide, by: 2) {
                guard let color = rep.colorAt(x: x, y: y)?.usingColorSpace(.sRGB) else { continue }
                if color.redComponent > 0.7 && color.greenComponent < 0.45 && color.blueComponent < 0.45 { count += 1 }
            }
        }
        return count
    }

    func testAHiddenCharacterIsDrawnAsARedBadgeAndOrdinaryTextHasNone() throws {
        let hidden = openSheet(initialText: "echo a\u{202E}b")
        let plain = openSheet(initialText: "echo ab")
        // The field and its scroller, not the sheet: the warning label is red too.
        hidden.window.contentView?.layoutSubtreeIfNeeded()
        plain.window.contentView?.layoutSubtreeIfNeeded()
        let hiddenScroll = try XCTUnwrap(hidden.editor.enclosingScrollView)
        let plainScroll = try XCTUnwrap(plain.editor.enclosingScrollView)
        XCTAssertGreaterThan(hiddenScroll.bounds.width, 0, "harness: the field has a size")

        let withBadge = redPixelCount(in: hiddenScroll)
        let without = redPixelCount(in: plainScroll)

        XCTAssertGreaterThan(withBadge, 30, "no red badge is drawn for the override (\(withBadge) red samples)")
        XCTAssertLessThan(without, 5, "ordinary text has red in it (\(without) red samples)")
    }

    // MARK: 11. Warning and "Run it as shown"

    private let warnedText = "a\u{202E}b\u{200B}c\u{200B}"
    private let warnedLine = "Contains 1 right-to-left override, 2 zero-width spaces"

    private func tick(_ f: Field) {
        f.sheet.performAcknowledge(true, event: RunEvents.human(in: f.window))
    }

    func testAnOrdinaryCommandHasNoWarningNoBoxAndRunsWithoutATick() throws {
        let f = openSheet(typed: "echo hi\n\tsecond\tline")   // a tab and a newline are ordinary
        let content = try XCTUnwrap(f.window.contentView)
        let label = try XCTUnwrap(RunViews.label("run-warning", in: content), "the sheet has a warning line")

        XCTAssertNil(f.sheet.warningText)
        XCTAssertFalse(RunViews.isVisible(label), "no warning, no line")
        XCTAssertFalse(RunViews.isVisible(f.sheet.acknowledgeButton), "no warning, no box")
        XCTAssertTrue(f.sheet.runButton.isEnabled)

        f.sheet.performRun(event: RunEvents.human(in: f.window))
        XCTAssertEqual(f.rig.sent.starts.count, 1)
    }

    func testACommandWithHiddenCharactersShowsAWarningNamingThemAndAnUntickedBox() throws {
        let f = openSheet(typed: warnedText)
        let content = try XCTUnwrap(f.window.contentView)
        let label = try XCTUnwrap(RunViews.label("run-warning", in: content))

        XCTAssertEqual(f.sheet.warningText, warnedLine)
        XCTAssertTrue(RunViews.isVisible(label))
        XCTAssertEqual(label.stringValue, warnedLine)
        XCTAssertTrue(RunViews.isVisible(f.sheet.acknowledgeButton))
        XCTAssertEqual(f.sheet.acknowledgeButton.title, "Run it as shown")
        XCTAssertEqual(f.sheet.acknowledgeButton.accessibilityIdentifier(), "run-acknowledge")
        XCTAssertEqual(f.sheet.acknowledgeButton.state, .off)
        XCTAssertFalse(f.sheet.isAcknowledged)
        XCTAssertFalse(f.sheet.runButton.isEnabled, "Run waits for the tick")
    }

    func testRunWithTheBoxUntickedSendsNothingNamesTheBoxAndIsNotARefusal() {
        let f = openSheet(typed: warnedText)

        f.sheet.performRun(event: RunEvents.human(in: f.window))

        XCTAssertTrue(f.rig.sent.frames.isEmpty, "nothing was sent, not even a report: \(f.rig.sent.frames)")
        XCTAssertTrue(f.sheet.errorText.contains("Run it as shown"), "the error names the box: \(f.sheet.errorText)")
        XCTAssertTrue(RunViews.visibleTexts(in: f.window.contentView!).contains(f.sheet.errorText), "and it is on screen")
        XCTAssertEqual(f.sheet.phase, .editing)
    }

    func testCommandReturnWithTheBoxUntickedSendsNothingNamesTheBoxAndIsNotARefusal() {
        let f = openSheet(typed: warnedText)
        let event = RunEvents.key(in: f.window, keyCode: 36, modifiers: [.command])

        _ = f.window.performKeyEquivalent(with: event)

        XCTAssertTrue(f.rig.sent.frames.isEmpty, "\(f.rig.sent.frames)")
        XCTAssertTrue(f.sheet.errorText.contains("Run it as shown"), f.sheet.errorText)
    }

    func testTickingTheBoxEnablesRunAndSendsExactlyOneStartByteForByte() throws {
        let f = openSheet(typed: warnedText)

        tick(f)

        XCTAssertTrue(f.sheet.isAcknowledged)
        XCTAssertEqual(f.sheet.acknowledgeButton.state, .on)
        XCTAssertTrue(f.sheet.runButton.isEnabled)
        f.sheet.performRun(event: RunEvents.human(in: f.window))
        XCTAssertEqual(f.rig.sent.frames.count, 1, "one start and nothing else: \(f.rig.sent.frames)")
        XCTAssertTrue(RunViews.sameBytes(try XCTUnwrap(f.rig.sent.starts.first).script, warnedText))
    }

    func testTheTickStartsOverWheneverThePersonChangesTheText() {
        let steps: [(name: String, change: (Field) -> Void, warning: String)] = [
            ("typing one more character", { $0.editor.typeAsPerson("x", appending: true) },
             "Contains 1 right-to-left override, 2 zero-width spaces"),
            ("deleting a character", { f in
                let n = (f.editor.string as NSString).length
                f.editor.setSelectedRange(NSRange(location: n - 1, length: 1))
                f.editor.delete(nil)
            }, "Contains 1 right-to-left override, 1 zero-width space"),
            ("setReviewedText", { $0.editor.setReviewedText("a\u{202E}b\u{200B}d") },
             "Contains 1 right-to-left override, 1 zero-width space"),
            ("a paste", { f in
                self.withClipboard("\u{200B}") { _ in
                    f.editor.setSelectedRange(NSRange(location: (f.editor.string as NSString).length, length: 0))
                    f.editor.paste(nil)
                }
            }, "Contains 1 right-to-left override, 3 zero-width spaces"),
        ]
        for step in steps {
            let f = openSheet(typed: warnedText)
            tick(f)
            XCTAssertTrue(f.sheet.isAcknowledged, "\(step.name): harness: ticked")

            step.change(f)

            XCTAssertFalse(f.sheet.isAcknowledged, "\(step.name): the tick must not survive a change")
            XCTAssertEqual(f.sheet.acknowledgeButton.state, .off, "\(step.name): the box is off")
            XCTAssertFalse(f.sheet.runButton.isEnabled, "\(step.name): Run is disabled again")
            XCTAssertEqual(f.sheet.warningText, step.warning, "\(step.name): the new text's warning applies")
            f.sheet.performRun(event: RunEvents.human(in: f.window))
            XCTAssertTrue(f.rig.sent.starts.isEmpty, "\(step.name): nothing runs without a new tick")
        }
    }

    func testChangingTheTextToOneWithNoHiddenCharactersHidesTheWarningAndEnablesRunWithoutATick() throws {
        let f = openSheet(typed: warnedText)
        tick(f)

        f.editor.setReviewedText("echo clean")

        let label = try XCTUnwrap(RunViews.label("run-warning", in: f.window.contentView!))
        XCTAssertNil(f.sheet.warningText)
        XCTAssertFalse(RunViews.isVisible(label))
        XCTAssertFalse(RunViews.isVisible(f.sheet.acknowledgeButton))
        XCTAssertTrue(f.sheet.runButton.isEnabled, "no warning, no tick needed")
        f.sheet.performRun(event: RunEvents.human(in: f.window))
        XCTAssertEqual(f.rig.sent.starts.count, 1)
    }

    func testDeletingTheOnlyHiddenCharacterEnablesRunWithoutATick() {
        let f = openSheet(typed: "a\u{200B}b")
        XCTAssertFalse(f.sheet.runButton.isEnabled, "harness: waiting for a tick")

        f.editor.setSelectedRange(NSRange(location: 1, length: 1))
        f.editor.delete(nil)

        XCTAssertEqual(f.editor.string, "ab")
        XCTAssertNil(f.sheet.warningText)
        XCTAssertFalse(RunViews.isVisible(f.sheet.acknowledgeButton))
        XCTAssertTrue(f.sheet.runButton.isEnabled)
    }

    // The tick is a person's gesture.

    func testATickWithAnEventAppControlStampedLeavesTheBoxUntickedAndIsReportedOnce() throws {
        let f = openSheet(typed: warnedText)

        f.sheet.performAcknowledge(true, event: try RunEvents.appControl(in: f.window))

        XCTAssertFalse(f.sheet.isAcknowledged)
        XCTAssertEqual(f.sheet.acknowledgeButton.state, .off)
        XCTAssertFalse(f.sheet.runButton.isEnabled)
        XCTAssertEqual(f.rig.sent.refusalReports, [.run])
    }

    func testATickWhileAnAppControlRequestRunsLeavesTheBoxUntickedEvenForAnEventThatLooksHuman() {
        let f = openSheet(typed: warnedText)
        let click = RunEvents.human(in: f.window)

        duringAnAppControlRequest {
            f.sheet.performAcknowledge(true, event: click)
        }

        XCTAssertFalse(f.sheet.isAcknowledged)
        XCTAssertFalse(f.sheet.runButton.isEnabled)
        XCTAssertEqual(f.rig.sent.refusalReports, [.run])
    }

    func testATickWithAStaleEventLeavesTheBoxUntickedAndIsReportedOnce() {
        let f = openSheet(typed: warnedText)

        f.sheet.performAcknowledge(true, event: RunEvents.stale(in: f.window))

        XCTAssertFalse(f.sheet.isAcknowledged)
        XCTAssertEqual(f.rig.sent.refusalReports, [.run])
    }

    func testAnAccessibilityTickWithVoiceOverOffLeavesTheBoxUntickedAndIsReportedOnce() {
        let f = openSheet(typed: warnedText)

        f.sheet.performAcknowledge(true, event: nil)

        XCTAssertFalse(f.sheet.isAcknowledged)
        XCTAssertEqual(f.rig.sent.refusalReports, [.run])
    }

    func testAnAccessibilityTickWithVoiceOverOnTicksTheBox() {
        let rig = RunStoreRig()
        let r = makeSheet(rig, gate: rig.gate(voiceOver: true))
        r.sheet.editor.typeAsPerson(warnedText)

        r.sheet.performAcknowledge(true, event: nil)

        XCTAssertTrue(r.sheet.isAcknowledged)
        XCTAssertTrue(r.sheet.runButton.isEnabled)
        XCTAssertTrue(rig.sent.refusalReports.isEmpty)
    }

    func testTheQAInstanceLetsASyntheticTickThrough() throws {
        let rig = RunStoreRig()
        let r = makeSheet(rig, gate: rig.gate(allowsSynthetic: true))
        r.sheet.editor.typeAsPerson(warnedText)

        r.sheet.performAcknowledge(true, event: try RunEvents.appControl(in: r.window))

        XCTAssertTrue(r.sheet.isAcknowledged)
        XCTAssertTrue(rig.sent.refusalReports.isEmpty)
    }

    // An offered command is held to the very same rules as a typed one.

    func testAnOfferedCommandWithHiddenCharactersNeedsTheSameWarningAndTick() throws {
        let rig = RunStoreRig()
        let r = makeSheet(rig, initialText: warnedText, source: .offered(agent: "Archie", focus: "Billing"))

        XCTAssertEqual(r.sheet.warningText, warnedLine)
        XCTAssertTrue(RunViews.isVisible(r.sheet.acknowledgeButton))
        XCTAssertFalse(r.sheet.runButton.isEnabled)
        r.sheet.performRun(event: RunEvents.human(in: r.window))
        XCTAssertTrue(rig.sent.starts.isEmpty, "an offered command does not run without the tick")

        r.sheet.performAcknowledge(true, event: RunEvents.human(in: r.window))
        r.sheet.performRun(event: RunEvents.human(in: r.window))
        XCTAssertEqual(rig.sent.starts.count, 1)
        XCTAssertTrue(RunViews.sameBytes(try XCTUnwrap(rig.sent.starts.first).script, warnedText))
    }

    // One test per kind of character, so a regression in any kind fails by name.

    /// `text` (offered to the sheet) asks for the tick: a warning, a box, Run off; ticking runs it byte for byte.
    private func assertNeedsTheTick(_ text: String, _ kind: String, file: StaticString = #filePath, line: UInt = #line) {
        let f = openSheet(initialText: text)
        XCTAssertNotNil(f.sheet.warningText, "\(kind): no warning", file: file, line: line)
        XCTAssertTrue(RunViews.isVisible(f.sheet.acknowledgeButton), "\(kind): no box", file: file, line: line)
        XCTAssertFalse(f.sheet.runButton.isEnabled, "\(kind): Run is on without the tick", file: file, line: line)
        f.sheet.performRun(event: RunEvents.human(in: f.window))
        XCTAssertTrue(f.rig.sent.starts.isEmpty, "\(kind): ran without the tick", file: file, line: line)

        tick(f)
        XCTAssertTrue(f.sheet.runButton.isEnabled, "\(kind): the tick does not enable Run", file: file, line: line)
        f.sheet.performRun(event: RunEvents.human(in: f.window))
        XCTAssertEqual(f.rig.sent.starts.count, 1, "\(kind): did not run after the tick", file: file, line: line)
        XCTAssertTrue(RunViews.sameBytes(f.rig.sent.starts.first?.script ?? "", text), "\(kind): bytes changed",
                      file: file, line: line)
    }

    func testABidirectionalOverrideNeedsTheTick() { assertNeedsTheTick("echo a\u{202E}b", "bidi override U+202E") }
    func testABidirectionalIsolateNeedsTheTick() { assertNeedsTheTick("echo a\u{2066}b", "bidi isolate U+2066") }
    func testAZeroWidthSpaceNeedsTheTick() { assertNeedsTheTick("echo a\u{200B}b", "zero-width space U+200B") }
    func testAZeroWidthJoinerNeedsTheTick() { assertNeedsTheTick("echo a\u{200D}b", "zero-width joiner U+200D") }
    func testAWordJoinerNeedsTheTick() { assertNeedsTheTick("echo a\u{2060}b", "word joiner U+2060") }
    func testAByteOrderMarkNeedsTheTick() { assertNeedsTheTick("echo a\u{FEFF}b", "zero-width no-break space U+FEFF") }
    func testASoftHyphenNeedsTheTick() { assertNeedsTheTick("echo a\u{00AD}b", "soft hyphen U+00AD") }
    func testANoBreakSpaceNeedsTheTick() { assertNeedsTheTick("echo\u{00A0}a", "no-break space U+00A0 (Option-Space)") }
    func testAnEnSpaceNeedsTheTick() { assertNeedsTheTick("echo\u{2002}a", "en space U+2002") }
    func testAnIdeographicSpaceNeedsTheTick() { assertNeedsTheTick("echo\u{3000}a", "ideographic space U+3000") }
    func testACarriageReturnNeedsTheTick() { assertNeedsTheTick("echo a\rb", "carriage return U+000D") }
    func testAnEscapeNeedsTheTick() { assertNeedsTheTick("echo a\u{1B}[31mb", "escape U+001B") }
    func testABellNeedsTheTick() { assertNeedsTheTick("echo a\u{07}b", "bell U+0007") }
    func testADeleteNeedsTheTick() { assertNeedsTheTick("echo a\u{7F}b", "delete U+007F") }
    func testAC1ControlNeedsTheTick() { assertNeedsTheTick("echo a\u{91}b", "C1 control U+0091") }
    func testANextLineNeedsTheTick() { assertNeedsTheTick("echo a\u{85}b", "next line U+0085") }
    func testATagCharacterNeedsTheTick() { assertNeedsTheTick("echo a\u{E0041}b", "tag character U+E0041") }
    func testAVariationSelectorNeedsTheTick() { assertNeedsTheTick("echo a\u{FE0F}b", "variation selector U+FE0F") }
    func testALineSeparatorNeedsTheTick() { assertNeedsTheTick("echo a\u{2028}b", "line separator U+2028") }
    func testAParagraphSeparatorNeedsTheTick() { assertNeedsTheTick("echo a\u{2029}b", "paragraph separator U+2029") }

    func testATabAndANewlineNeedNoTick() {
        let f = openSheet(initialText: "if true; then\n\techo hi\nfi\n")

        XCTAssertNil(f.sheet.warningText)
        XCTAssertFalse(RunViews.isVisible(f.sheet.acknowledgeButton))
        XCTAssertTrue(f.sheet.runButton.isEnabled)
    }

    // MARK: 12. Nothing changes under the person's hands

    func testEveryAutomaticFlagOnTheCommandFieldIsOff() {
        let e = openSheet().editor

        XCTAssertFalse(e.isAutomaticQuoteSubstitutionEnabled, "smart quotes")
        XCTAssertFalse(e.isAutomaticDashSubstitutionEnabled, "smart dashes")
        XCTAssertFalse(e.isAutomaticTextReplacementEnabled, "text replacement")
        XCTAssertFalse(e.isAutomaticSpellingCorrectionEnabled, "spelling correction")
        XCTAssertFalse(e.isAutomaticLinkDetectionEnabled, "link detection")
        XCTAssertFalse(e.isAutomaticDataDetectionEnabled, "data detection")
        XCTAssertFalse(e.isAutomaticTextCompletionEnabled, "text completion")
        XCTAssertFalse(e.isContinuousSpellCheckingEnabled, "spell checking")
        XCTAssertFalse(e.isGrammarCheckingEnabled, "grammar checking")
        XCTAssertFalse(e.smartInsertDeleteEnabled, "smart insert/delete")
        XCTAssertEqual(e.enabledTextCheckingTypes, 0, "no text checking types")
        XCTAssertFalse(e.isRichText, "plain text")
        if #available(macOS 14.0, *) {
            XCTAssertEqual(e.inlinePredictionType, .no, "inline prediction")
        }
        if #available(macOS 15.0, *) {
            XCTAssertEqual(e.writingToolsBehavior, NSWritingToolsBehavior.none, "writing tools")
        }
    }

    /// Types `text` one character at a time, the way keystrokes arrive (substitutions happen per keystroke),
    /// then asks the text system to check the whole text, as it does while a person types.
    private func typeKeystrokes(_ text: String, into f: Field) {
        for character in text { f.editor.typeAsPerson(String(character), appending: true) }
        f.editor.checkTextInDocument(nil)
    }

    func testStraightQuotesDoubleDashesAndDoubleSpacesAreNotSubstituted() {
        let f = openSheet()
        let typed = "it's -- \"x\"  "

        typeKeystrokes(typed, into: f)

        XCTAssertTrue(RunViews.sameBytes(f.editor.string, typed),
                      "no smart quote, no en dash, no period after the double space: \(f.editor.string.debugDescription)")
    }

    func testLowerCaseStaysLowerCaseAndNothingIsAutocorrected() {
        for typed in ["hello  world", "i think teh cat  sat", "echo i  >> f"] {
            let f = openSheet()
            typeKeystrokes(typed, into: f)
            XCTAssertTrue(RunViews.sameBytes(f.editor.string, typed), "\(typed.debugDescription) became \(f.editor.string.debugDescription)")
        }
    }
}
