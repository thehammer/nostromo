import XCTest
import AppKit

// A decision answered from a phone: the open sheet on the Mac says "Answered from <device> · <time>" for a
// moment, then closes. Whatever happens, the Mac never sends an answer of its own for it, and a decision
// resolved without a device behaves exactly as before (closes at once).
//
// The coordinator is driven through fakes of its seams (windows, sheets, attention, and the delay, so no
// test waits on a clock). The device's name arrives the way the client delivers it: noted in
// `DecisionDeviceAnswers` as the `decision_resolved` frame is decoded.

private final class AnsweredFakeSheet: DecisionSheetControlling {
    private(set) var closeReasons: [DecisionCloseReason] = []
    private(set) var shownTexts: [String] = []
    /// Whether it has been closed, in the order things happened: "show:..." and "close".
    private(set) var events: [String] = []

    func closeWithoutAnswering(reason: DecisionCloseReason) {
        closeReasons.append(reason)
        events.append("close")
    }

    func showAnsweredFromDevice(_ text: String) {
        shownTexts.append(text)
        events.append("show")
    }

    var isClosed: Bool { !closeReasons.isEmpty }
}

private final class AnsweredFakeWindow: DecisionHostWindow {
    var isVisibleNow = true
    var isKeyNow = true
    var frontOrder = 0
    var activeFocusTag: String? = "perri"
    func showDecisionSheet(_ sheet: DecisionSheetControlling, completion: @escaping () -> Void) {}
}

private final class AnsweredAttention: AttentionSink {
    func raiseAttention(tag: String, key: String) {}
    func clearAttention(key: String) {}
}

private final class AnsweredHarness {
    let store = DecisionStore()
    let window = AnsweredFakeWindow()
    private(set) var sheet: AnsweredFakeSheet?
    private(set) var answers: [(String, String?)] = []
    private(set) var delayed: [(seconds: TimeInterval, work: () -> Void)] = []

    private(set) lazy var coordinator = DecisionCoordinator(
        store: store,
        attention: AnsweredAttention(),
        windows: { [unowned self] in [self.window] },
        makeSheet: { [unowned self] _, _ in
            let s = AnsweredFakeSheet()
            self.sheet = s
            return s
        },
        sendAnswer: { [unowned self] id, choice in self.answers.append((id, choice)) },
        afterDelay: { [unowned self] seconds, work in self.delayed.append((seconds, work)) })

    func present(_ id: String) {
        coordinator.present(PendingDecision(
            tag: "perri", requestId: id, prompt: "Submit review?", detail: nil,
            choices: [DecisionChoiceWire(id: "approve", label: "Approve", detail: nil)], contextPaneId: nil))
    }

    func resolve(_ id: String, resolution: String = "answered", choice: String? = "approve") {
        coordinator.handleResolved(ResolvedDecision(tag: "perri", requestId: id, resolution: resolution, choiceId: choice))
    }

    func runDelayed() { let all = delayed; delayed = []; all.forEach { $0.work() } }
}

final class DecisionAnsweredFromDeviceTests: XCTestCase {

    private var h: AnsweredHarness!
    private let id = "answered-from-device-1"

    override func setUp() {
        super.setUp()
        h = AnsweredHarness()
        _ = DecisionDeviceAnswers.shared.take(id)
    }

    override func tearDown() {
        _ = DecisionDeviceAnswers.shared.take(id)
        h = nil
        super.tearDown()
    }

    private func sheet(file: StaticString = #filePath, line: UInt = #line) throws -> AnsweredFakeSheet {
        try XCTUnwrap(h.sheet, "no sheet was made", file: file, line: line)
    }

    func testAnAnswerFromADeviceShowsWhoAnsweredOnTheOpenSheet() throws {
        h.present(id)
        DecisionDeviceAnswers.shared.record(id, device: "Sample iPhone")
        h.resolve(id)
        let text = try XCTUnwrap(try sheet().shownTexts.first)
        XCTAssertTrue(text.hasPrefix("Answered from Sample iPhone · "), text)
        XCTAssertEqual(try sheet().shownTexts.count, 1)
    }

    func testTheSheetStaysOpenUntilTheDelayEnds() throws {
        h.present(id)
        DecisionDeviceAnswers.shared.record(id, device: "Sample iPhone")
        h.resolve(id)
        XCTAssertFalse(try sheet().isClosed, "the line is up for a moment first")
        XCTAssertEqual(h.delayed.count, 1)
        XCTAssertEqual(h.delayed.first?.seconds, 2)
    }

    func testWhenTheDelayEndsTheSheetClosesWithoutAnswering() throws {
        h.present(id)
        DecisionDeviceAnswers.shared.record(id, device: "Sample iPhone")
        h.resolve(id)
        h.runDelayed()
        let s = try sheet()
        XCTAssertEqual(s.closeReasons.count, 1)
        if case .supersededElsewhere? = s.closeReasons.first {} else { XCTFail("closed for \(s.closeReasons)") }
        XCTAssertEqual(s.events, ["show", "close"], "the line shows before the sheet closes")
        XCTAssertTrue(h.answers.isEmpty, "the Mac never answers for a device's answer")
    }

    func testNothingIsEverSentNotBeforeNorAfterTheDelay() throws {
        h.present(id)
        DecisionDeviceAnswers.shared.record(id, device: "Sample iPad")
        h.resolve(id, resolution: "dismissed", choice: nil)
        XCTAssertTrue(h.answers.isEmpty)
        h.runDelayed()
        XCTAssertTrue(h.answers.isEmpty)
    }

    func testAnAnswerFromADeviceIsStillRecordedAsResolvedSoALateReplayCannotReopenIt() {
        h.present(id)
        DecisionDeviceAnswers.shared.record(id, device: "Sample iPhone")
        h.resolve(id)
        XCTAssertEqual(h.store.resolution(for: id), .choice("approve"))
    }

    func testWithoutAByDeviceNameTheSheetClosesAtOnceAsBefore() throws {
        h.present(id)
        h.resolve(id)
        let s = try sheet()
        XCTAssertTrue(s.shownTexts.isEmpty)
        XCTAssertEqual(s.closeReasons.count, 1)
        XCTAssertTrue(h.delayed.isEmpty, "no waiting when no device answered")
        XCTAssertTrue(h.answers.isEmpty)
    }

    func testANameNotedForAnotherRequestIsNotShownHere() throws {
        h.present(id)
        DecisionDeviceAnswers.shared.record("some-other-request", device: "Sample iPhone")
        defer { _ = DecisionDeviceAnswers.shared.take("some-other-request") }
        h.resolve(id)
        XCTAssertTrue(try sheet().shownTexts.isEmpty)
        XCTAssertTrue(try sheet().isClosed)
    }

    func testADevicesHostileNameIsCleanedBeforeItIsShown() throws {
        h.present(id)
        DecisionDeviceAnswers.shared.record(id, device: "Sample\u{202E} iPhone\u{0007}")
        h.resolve(id)
        let text = try XCTUnwrap(try sheet().shownTexts.first)
        for scalar in text.unicodeScalars {
            XCTAssertFalse([.control, .format].contains(scalar.properties.generalCategory),
                           "U+\(String(scalar.value, radix: 16)) must not reach the screen: \(text)")
        }
        XCTAssertTrue(text.hasPrefix("Answered from Sample"), text)
        XCTAssertTrue(text.contains("iPhone"), text)
    }

    func testANameThatIsNothingButHiddenCharactersFallsBackToTheImmediateClose() throws {
        h.present(id)
        DecisionDeviceAnswers.shared.record(id, device: "\u{202E}\u{0007}")
        h.resolve(id)
        XCTAssertTrue(try sheet().shownTexts.isEmpty, "there is no name to show")
        XCTAssertTrue(try sheet().isClosed)
    }

    func testTheLineSaysAnswerFromAndTheNameThenATime() {
        let text = DecisionDeviceText.answeredFrom(
            device: "Sample iPhone", at: Date(timeIntervalSince1970: 1_800_000_000),
            timeZone: TimeZone(identifier: "UTC")!, locale: Locale(identifier: "en_US_POSIX"))
        XCTAssertTrue(text?.hasPrefix("Answered from Sample iPhone · ") ?? false, text ?? "nil")
        XCTAssertGreaterThan(text?.count ?? 0, "Answered from Sample iPhone · ".count, "a time follows")
    }
}

// MARK: - The real sheet

final class DecisionSheetAnsweredFromDeviceTests: XCTestCase {

    private var answers: [String?] = []
    private let id = "real-sheet-1"

    private func makeSheet() throws -> (sheet: DecisionSheet, window: NSWindow) {
        _ = NSApplication.shared
        answers = []
        let sheet = DecisionSheet(
            requestId: id, prompt: "Submit review?", detail: nil,
            choices: [.init(id: "approve", label: "Approve", detail: nil), .init(id: "reject", label: "Reject", detail: nil)],
            store: DecisionStore(), resolution: nil, onAnswer: { [unowned self] in answers.append($0) })
        sheet.voiceOverEnabled = { false }
        sheet.currentEvent = { nil }
        let window = try XCTUnwrap(sheet.window)
        window.setFrameOrigin(NSPoint(x: -30000, y: -30000))
        addTeardownBlock { [sheet, window] in
            window.delegate = nil
            sheet.currentEvent = { nil }
            window.close()
        }
        window.layoutIfNeeded()
        return (sheet, window)
    }

    private func buttons(in window: NSWindow) -> [NSButton] {
        (window.contentView?.subviews ?? []).compactMap { $0 as? NSButton }
    }

    func testTheButtonsGiveWayToTheLine() throws {
        let (sheet, window) = try makeSheet()
        let before = buttons(in: window)
        XCTAssertFalse(before.isEmpty, "harness: the sheet has buttons")
        XCTAssertTrue(before.contains { !$0.isHidden }, "harness: and they show")

        sheet.showAnsweredFromDevice("Answered from Sample iPhone · 2:47 pm")

        XCTAssertTrue(buttons(in: window).allSatisfy { $0.isHidden }, "no button is left to press")
        XCTAssertEqual(sheet.answeredFromDeviceLabel?.stringValue, "Answered from Sample iPhone · 2:47 pm")
        XCTAssertEqual(sheet.answeredFromDeviceLabel?.isHidden, false)
        XCTAssertTrue(answers.isEmpty)
    }

    func testClosingAfterTheLineNeverAnswers() throws {
        let (sheet, _) = try makeSheet()
        sheet.showAnsweredFromDevice("Answered from Sample iPhone · 2:47 pm")
        sheet.closeWithoutAnswering(reason: .supersededElsewhere)
        sheet.closeWithoutAnswering(reason: .supersededElsewhere)
        XCTAssertTrue(answers.isEmpty, "a system close is never an answer: \(answers)")
    }

    func testTheLineIsShownOnlyOnce() throws {
        let (sheet, window) = try makeSheet()
        sheet.showAnsweredFromDevice("Answered from Sample iPhone · 2:47 pm")
        sheet.showAnsweredFromDevice("Answered from Sample iPad · 2:48 pm")
        XCTAssertEqual(sheet.answeredFromDeviceLabel?.stringValue, "Answered from Sample iPhone · 2:47 pm")
        let labels = (window.contentView?.subviews ?? []).compactMap { $0 as? NSTextField }
            .filter { $0.stringValue.hasPrefix("Answered from") }
        XCTAssertEqual(labels.count, 1)
    }
}
