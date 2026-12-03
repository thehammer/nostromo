import XCTest
import NostromoKit

// A question a device answered (M5-8): the card ends with "Answered from <device>" instead of a bare
// "Answered", and the Approvals log says the same in its Outcome column (and leaves the window column
// empty, as a device is not a window). The daemon's `approval_resolved` carries `by_device`; the client notes
// it by request id (`ApprovalDeviceAnswers`) and the store reads it as the request ends.

final class ApprovalByDeviceTests: XCTestCase {

    private func uniqueId() -> String { "req-" + UUID().uuidString }

    private func makeStore() -> ApprovalStore { ApprovalRecorder().makeStore() }

    // MARK: The card

    func testAQuestionAnsweredFromADeviceEndsWithTheDevicesName() throws {
        let id = uniqueId()
        let store = makeStore()
        store.handle(.request(try QuestionTestRequests.ask(id: id)))
        ApprovalDeviceAnswers.shared.record(id, device: "Ada's iPhone")

        store.handle(.resolved(try ApprovalTestRequests.resolved(id: id, outcome: "answered")))

        XCTAssertEqual(store.entry(id: id)?.state, ApprovalAnswerState.ended("Answered from Ada's iPhone"))
    }

    func testAQuestionAnsweredWithoutADeviceEndsAsBefore() throws {
        let id = uniqueId()
        let store = makeStore()
        store.handle(.request(try QuestionTestRequests.ask(id: id)))

        store.handle(.resolved(try ApprovalTestRequests.resolved(id: id, outcome: "answered")))

        XCTAssertEqual(store.entry(id: id)?.state, ApprovalAnswerState.ended("Answered"))
    }

    func testADeviceNoteForOneRequestDoesNotColourAnother() throws {
        let noted = uniqueId(), other = uniqueId()
        let store = makeStore()
        store.handle(.request(try QuestionTestRequests.ask(id: other)))
        ApprovalDeviceAnswers.shared.record(noted, device: "Ada's iPhone")

        store.handle(.resolved(try ApprovalTestRequests.resolved(id: other, outcome: "answered")))

        XCTAssertEqual(store.entry(id: other)?.state, ApprovalAnswerState.ended("Answered"))
        _ = ApprovalDeviceAnswers.shared.take(noted)
    }

    /// A device can only ever answer a question: a tool-permission request (here a Bash `rm`) never reads
    /// "Answered from <device>", even if a device name was noted for it. The name is still consumed.
    func testARequestThatIsNotAQuestionNeverReadsAnsweredFromADevice() throws {
        let id = uniqueId()
        let store = makeStore()
        store.handle(.request(try ApprovalTestRequests.simpleRm(id: id)))
        ApprovalDeviceAnswers.shared.record(id, device: "Ada's iPhone")

        store.handle(.resolved(try ApprovalTestRequests.resolved(id: id, outcome: "answered")))

        XCTAssertEqual(store.entry(id: id)?.state, ApprovalAnswerState.ended("Answered"))
        XCTAssertNil(ApprovalDeviceAnswers.shared.take(id), "the noted name is consumed, not left for a later request")
    }

    func testTheDeviceNameIsUsedOnceThenGone() {
        let id = uniqueId()
        ApprovalDeviceAnswers.shared.record(id, device: "Ada's iPhone")
        XCTAssertEqual(ApprovalDeviceAnswers.shared.take(id), "Ada's iPhone")
        XCTAssertNil(ApprovalDeviceAnswers.shared.take(id))
    }

    func testTakingAnUnknownRequestGivesNothing() {
        XCTAssertNil(ApprovalDeviceAnswers.shared.take(uniqueId()))
    }

    func testTheTableIsBoundedSoTheOldestNotesAreForgotten() {
        let ids = (0..<100).map { _ in uniqueId() }
        for (i, id) in ids.enumerated() { ApprovalDeviceAnswers.shared.record(id, device: "device \(i)") }

        XCTAssertNil(ApprovalDeviceAnswers.shared.take(ids[0]), "the oldest are gone")
        XCTAssertNil(ApprovalDeviceAnswers.shared.take(ids[10]))
        XCTAssertEqual(ApprovalDeviceAnswers.shared.take(ids[99]), "device 99", "the newest is kept")
        for id in ids { _ = ApprovalDeviceAnswers.shared.take(id) }
    }

    func testTheWordsForAnAnswerFromADevice() {
        XCTAssertEqual(ApprovalDeviceText.answeredFrom("Ada's iPhone"), "Answered from Ada's iPhone")
    }

    // MARK: The log

    private func row(byWindow: String?, outcome: String? = "answered") -> ApprovalsLogRow {
        ApprovalsLogRow(rowId: "x1", kind: .request, ts: "2026-11-07T14:02:03Z", tag: "cody-1", requestId: "x1",
                        entryIds: ["x1"], agent: "cody", toolName: "AskUserQuestion", summary: "Which one?",
                        outcome: outcome, byWindow: byWindow, latencyMs: 1500)
    }

    func testALogRowAnsweredByADeviceNamesItAndLeavesTheWindowColumnEmpty() {
        let r = row(byWindow: "device:Ada's iPhone")
        XCTAssertEqual(ApprovalDeviceText.device(inLogRow: r), "Ada's iPhone")
        XCTAssertEqual(ApprovalDeviceText.outcomePhrase(r), "Answered from Ada's iPhone")
        XCTAssertEqual(ApprovalDeviceText.byWindow(r), "")
    }

    func testALogRowAnsweredInAWindowIsUnchanged() {
        let r = row(byWindow: "w1")
        XCTAssertNil(ApprovalDeviceText.device(inLogRow: r))
        XCTAssertEqual(ApprovalDeviceText.outcomePhrase(r), ApprovalsLogText.outcomePhrase(r))
        XCTAssertEqual(ApprovalDeviceText.byWindow(r), "w1")
    }

    func testALogRowWithNoWindowIsUnchanged() {
        let r = row(byWindow: nil)
        XCTAssertNil(ApprovalDeviceText.device(inLogRow: r))
        XCTAssertEqual(ApprovalDeviceText.outcomePhrase(r), ApprovalsLogText.outcomePhrase(r))
        XCTAssertEqual(ApprovalDeviceText.byWindow(r), "")
    }

    func testADeviceMarkWithNoNameIsNotADeviceAnswer() {
        let r = row(byWindow: "device:")
        XCTAssertNil(ApprovalDeviceText.device(inLogRow: r))
        XCTAssertEqual(ApprovalDeviceText.outcomePhrase(r), ApprovalsLogText.outcomePhrase(r))
    }
}
