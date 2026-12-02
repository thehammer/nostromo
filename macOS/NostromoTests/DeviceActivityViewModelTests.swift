import XCTest

// What the Device activity table says (M5-7): the words for each kind and result, the time and focus
// columns, and the order the rows come in. The table never shows message text, only these words.

final class DeviceActivityViewModelTests: XCTestCase {

    private let base = Date(timeIntervalSince1970: 1_800_000_000)

    private func entry(kind: String = "sent_message", result: String? = nil, reason: String? = nil,
                       suppressed: Int = 0, tag: String = "cody-1", label: String? = nil, host: String = "studio",
                       at seconds: TimeInterval = 0, device: String = "d1") -> DeviceActivityEntryWire {
        DeviceActivityEntryWire(ts: base.addingTimeInterval(seconds), deviceId: device, deviceName: "Ada's iPhone",
                                host: host, tag: tag, focusLabel: label, kind: kind, actionId: "a\(Int(seconds))",
                                result: result, reason: reason, suppressed: suppressed)
    }

    // MARK: Kind

    func testEachKindIsNamedInWords() {
        XCTAssertEqual(DeviceAdminCopy.activityKind("sent_message"), "Sent a message")
        XCTAssertEqual(DeviceAdminCopy.activityKind("answered_question"), "Answered a question")
        XCTAssertEqual(DeviceAdminCopy.activityKind("stopped_turn"), "Stopped a turn")
        XCTAssertEqual(DeviceAdminCopy.activityKind("refused_action"), "Refused an action")
    }

    func testAKindFromANewerDaemonIsShownAsItCame() {
        XCTAssertEqual(DeviceAdminCopy.activityKind("rebooted_mac"), "rebooted_mac")
    }

    // MARK: Result

    func testASentMessageReadsDelivered() {
        XCTAssertEqual(DeviceAdminCopy.activityResult(entry(kind: "sent_message", result: "delivered")), "Delivered")
    }

    func testAnAnsweredQuestionReadsAnswered() {
        XCTAssertEqual(DeviceAdminCopy.activityResult(entry(kind: "answered_question", result: "answered")), "Answered")
    }

    func testAStoppedTurnReadsStopped() {
        XCTAssertEqual(DeviceAdminCopy.activityResult(entry(kind: "stopped_turn", result: "stopped")), "Stopped")
    }

    func testARefusalGivesItsReasonInWords() {
        XCTAssertEqual(DeviceAdminCopy.activityResult(entry(kind: "refused_action", reason: "rate_limited")), "Refused: too many")
        XCTAssertEqual(DeviceAdminCopy.activityResult(entry(kind: "refused_action", reason: "focus_closed")),
                       "Refused: focus closed to devices")
        XCTAssertEqual(DeviceAdminCopy.activityResult(entry(kind: "refused_action", reason: "not_accepted")),
                       "Refused: not accepted on this Mac")
    }

    func testARefusalReasonTheBuildDoesNotKnowIsStillReadable() {
        let text = DeviceAdminCopy.activityResult(entry(kind: "refused_action", reason: "needs_coffee"))
        XCTAssertEqual(text, "Refused: needs coffee")
    }

    func testRefusalsThatWereSuppressedAreCounted() {
        XCTAssertEqual(DeviceAdminCopy.activityResult(entry(kind: "refused_action", reason: "rate_limited", suppressed: 3)),
                       "Refused: too many (+3 more refused)")
    }

    func testASuppressedCountWithNoReasonStandsAlone() {
        XCTAssertEqual(DeviceAdminCopy.activityResult(entry(kind: "refused_action", suppressed: 2)), "(+2 more refused)")
    }

    func testAnEntryWithNeitherResultNorReasonHasAnEmptyResult() {
        XCTAssertEqual(DeviceAdminCopy.activityResult(entry(kind: "status")), "")
    }

    // MARK: Time

    func testTheTimeReadsInTheGivenTimeZone() throws {
        let when = try XCTUnwrap(ISO8601DateFormatter().date(from: "2026-12-02T20:47:00Z"))
        let chicago = try XCTUnwrap(TimeZone(identifier: "America/Chicago"))
        let utc = try XCTUnwrap(TimeZone(identifier: "UTC"))
        XCTAssertEqual(DeviceActivityFormat.time(when, timeZone: chicago), "Dec 2, 2:47 PM")
        XCTAssertEqual(DeviceActivityFormat.time(when, timeZone: utc), "Dec 2, 8:47 PM")
    }

    // MARK: Focus

    func testTheFocusColumnPrefersTheLabelThenTheTagThenTheHost() {
        XCTAssertEqual(DeviceActivityFormat.focus(entry(tag: "cody-1", label: "Cody")), "Cody")
        XCTAssertEqual(DeviceActivityFormat.focus(entry(tag: "cody-1", label: nil)), "cody-1")
        XCTAssertEqual(DeviceActivityFormat.focus(entry(tag: "cody-1", label: "")), "cody-1")
        XCTAssertEqual(DeviceActivityFormat.focus(entry(tag: "", label: nil, host: "studio")), "studio")
    }

    // MARK: Order and filter, as the table reads them

    func testTheTableRowsAreNewestFirstAndNarrowedByTheDeviceFilter() {
        let model = DeviceAdminModel(transport: nil)
        let rows = [entry(at: 10, device: "d1"), entry(at: 40, device: "d2"), entry(at: 20, device: "d1"), entry(at: 30, device: "d2")]
        model.handle(.deviceActivity(DeviceActivityWire(requestId: "r1", entries: rows)))

        XCTAssertEqual(model.visibleActivity.map(\.actionId), ["a40", "a30", "a20", "a10"])

        model.activityFilter = "d2"
        XCTAssertEqual(model.visibleActivity.map(\.actionId), ["a40", "a30"])
    }
}
