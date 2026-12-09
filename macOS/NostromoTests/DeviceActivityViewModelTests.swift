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

    func testASentMessageWithPicturesSaysHowManyAndHowBig() {
        func line(_ count: Int, _ bytes: Int64, kind: String = "sent_message") -> String {
            DeviceAdminCopy.activityKind(DeviceActivityEntryWire(
                ts: base, deviceId: "d1", deviceName: "Ada's iPhone", kind: kind, actionId: "a1",
                imageCount: count, imageBytes: bytes))
        }
        XCTAssertEqual(line(1, 240_000), "Sent a message with 1 picture (\(ByteCountFormatter.string(fromByteCount: 240_000, countStyle: .file)))")
        XCTAssertEqual(line(3, 1_200_000), "Sent a message with 3 pictures (\(ByteCountFormatter.string(fromByteCount: 1_200_000, countStyle: .file)))")
        XCTAssertTrue(line(1, 240_000).contains("240 KB"))
        XCTAssertEqual(line(0, 0), "Sent a message", "no pictures: the words are unchanged")
        XCTAssertEqual(line(2, 500_000, kind: "stopped_turn"), "Stopped a turn", "only a sent message mentions pictures")
    }

    func testThePictureReasonsAreInWords() {
        XCTAssertEqual(DeviceAdminCopy.reasonWords["too_many_images"], "too many pictures")
        XCTAssertEqual(DeviceAdminCopy.reasonWords["image_too_large"], "picture too large")
        XCTAssertEqual(DeviceAdminCopy.reasonWords["image_unreadable"], "picture could not be read")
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

    // MARK: Result words: what happened, and why

    func testALostActionSaysTheTextMayHaveGoneInAndIsNotCalledRefused() {
        for e in [entry(kind: "sent_message", result: "lost", reason: "may_have_reached"),
                  entry(kind: "sent_message", result: "lost"),
                  entry(kind: "sent_message", reason: "may_have_reached")] {
            let text = DeviceAdminCopy.activityResult(e)
            XCTAssertTrue(text.contains("may have gone in"), text)
            XCTAssertFalse(text.contains("Refused"), text)
        }
    }

    func testAnActionDroppedByAStopOrTheEndOfTheSessionReadsDroppedNotRefused() {
        for result in ["refused", nil] {
            let stopped = DeviceAdminCopy.activityResult(entry(kind: "sent_message", result: result, reason: "stopped_on_host"))
            XCTAssertEqual(stopped, "Dropped: stopped on this Mac")
            let ended = DeviceAdminCopy.activityResult(entry(kind: "sent_message", result: result, reason: "session_ended"))
            XCTAssertEqual(ended, "Dropped: session ended")
        }
    }

    func testARefusalReadsRefusedWithItsReasonInWords() {
        let text = DeviceAdminCopy.activityResult(entry(kind: "sent_message", result: "refused", reason: "malformed"))
        XCTAssertEqual(text, "Refused: not a valid request")
    }

    func testTheCountOnAStatusLineIsMoreChecksNotMoreRefused() {
        let text = DeviceAdminCopy.activityResult(entry(kind: "status", suppressed: 3))
        XCTAssertEqual(text, "(+3 more checks)")
        let withResult = DeviceAdminCopy.activityResult(entry(kind: "status", result: "unknown", suppressed: 2))
        XCTAssertTrue(withResult.hasSuffix("(+2 more checks)"), withResult)
        XCTAssertFalse(withResult.lowercased().contains("refused"), withResult)
    }

    func testTheCountOnARefusalLineIsStillMoreRefused() {
        XCTAssertEqual(DeviceAdminCopy.activityResult(entry(kind: "refused_action", reason: "rate_limited", suppressed: 4)),
                       "Refused: too many (+4 more refused)")
    }

    // MARK: The line above the table

    func testTheLineAboveTheTableSaysWhyThereAreNoRowsOnlyWhenTheLogWasNotRead() {
        XCTAssertNil(DeviceActivityFormat.statusLine(for: .notAsked))
        XCTAssertNil(DeviceActivityFormat.statusLine(for: .loaded))
        XCTAssertEqual(DeviceActivityFormat.statusLine(for: .notAvailable), "Device activity is not available on this Mac.")
        let couldNot = DeviceActivityFormat.statusLine(for: .couldNotRead)
        XCTAssertEqual(couldNot, "Couldn't read the device activity. What is shown may be out of date.")
    }

    func testTheLineAboveTheTableFollowsWhatTheModelLoaded() {
        let model = DeviceAdminModel(transport: nil, makeId: { "r1" })
        model.connectionChanged(connected: true, devicesSupported: true)
        model.requestActivity()
        XCTAssertEqual(model.activityLoad, .couldNotRead, "a transport that sends nothing")
        XCTAssertNotNil(DeviceActivityFormat.statusLine(for: model.activityLoad))
        model.handle(.deviceActivity(DeviceActivityWire(requestId: "r1", entries: [])))
        XCTAssertNil(DeviceActivityFormat.statusLine(for: model.activityLoad))
    }
}

// MARK: - The daemon's own words for results and reasons

/// The daemon's results and reasons are read from `tests/fixtures/act/activity-vocabulary.json`, which
/// `tests/act_wire_golden.rs` writes from the daemon's enums, so a result or reason added there cannot reach
/// this table as a wrong or generic sentence without a test failing. (A Swift test may not read `src/`: a
/// Rust-only change skips the Swift jobs, see `tests/ci_policy`.)
final class DeviceActivityDaemonEnumTests: XCTestCase {

    private func repoRoot() -> URL {
        URL(fileURLWithPath: #filePath)          // .../macOS/NostromoTests/DeviceActivityViewModelTests.swift
            .deletingLastPathComponent()          // .../macOS/NostromoTests
            .deletingLastPathComponent()          // .../macOS
            .deletingLastPathComponent()          // repo root
    }

    /// The daemon's own lists, written by `tests/act_wire_golden.rs` from its enums (`ActRefusal`, `ActState`;
    /// its `match`es are exhaustive, so a new variant cannot be added without changing this file).
    private func vocabulary() throws -> (results: [String], reasons: [String]) {
        let url = repoRoot().appendingPathComponent("tests/fixtures/act/activity-vocabulary.json")
        let json = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: [String]])
        return (try XCTUnwrap(json["results"]), try XCTUnwrap(json["reasons"]))
    }

    private func daemonRefusals() throws -> [String] { try vocabulary().reasons }

    private func daemonStates() throws -> [String] { try vocabulary().results }

    private func entry(result: String?, reason: String?) -> DeviceActivityEntryWire {
        DeviceActivityEntryWire(ts: Date(timeIntervalSince1970: 1_800_000_000), deviceId: "d1", deviceName: "Ada's iPhone",
                                kind: "refused_action", actionId: "a1", result: result, reason: reason)
    }

    func testTheDaemonsVocabularyFileIsReadSoTheChecksBelowAreNotVacuous() throws {
        let refusals = try daemonRefusals(), states = try daemonStates()
        XCTAssertGreaterThanOrEqual(refusals.count, 19, "refusals read: \(refusals)")
        XCTAssertGreaterThanOrEqual(states.count, 9, "states read: \(states)")
        XCTAssertTrue(refusals.contains("may_have_reached"))
        XCTAssertTrue(states.contains("answered_elsewhere"))
        XCTAssertTrue(states.contains("taken_back"))
    }

    func testEveryReasonTheDaemonCanWriteHasWordsHere() throws {
        for reason in try daemonRefusals() {
            XCTAssertNotNil(DeviceAdminCopy.reasonWords[reason], "no words for the daemon's reason `\(reason)`")
        }
    }

    func testEveryKindTheDaemonCanWriteHasWordsHere() throws {
        let url = repoRoot().appendingPathComponent("tests/fixtures/act/activity-vocabulary.json")
        let json = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: [String]])
        for kind in try XCTUnwrap(json["kinds"]) {
            XCTAssertNotEqual(DeviceAdminCopy.activityKind(kind), kind, "no words for the daemon's kind `\(kind)`")
        }
    }

    func testEveryResultTheDaemonCanWriteHasWordsHere() throws {
        for state in try daemonStates() {
            XCTAssertNotNil(DeviceAdminCopy.resultWords[state], "no words for the daemon's result `\(state)`")
        }
    }

    func testNoReasonTheDaemonCanWriteFallsThroughToTheGenericSentence() throws {
        for reason in try daemonRefusals() {
            let generic = "Refused: " + reason.replacingOccurrences(of: "_", with: " ")
            let explicit = DeviceAdminCopy.reasonWords[reason].map { "Refused: " + $0 }
            for result in [nil, "refused"] {
                let text = DeviceAdminCopy.activityResult(entry(result: result, reason: reason))
                if explicit != generic {
                    XCTAssertNotEqual(text, generic, "`\(reason)` (result \(result ?? "none")) reads as the generic fallback")
                }
                XCTAssertFalse(text.isEmpty, reason)
            }
        }
    }
}

// MARK: - Timers, the host's name, the accept button's delay

final class DeviceWindowHygieneTests: XCTestCase {

    // MARK: ActivityPoller

    private var timers: [Timer] = []
    private var intervals: [TimeInterval] = []
    private var ticks = 0

    private func makePoller() -> ActivityPoller {
        ActivityPoller(makeTimer: { [unowned self] interval, work in
            let timer = Timer(timeInterval: interval, repeats: true) { _ in work() }
            timers.append(timer)
            intervals.append(interval)
            return timer
        }, tick: { [unowned self] in ticks += 1 })
    }

    func testThePollerIsNotPollingUntilTheWindowIsVisible() {
        let poller = makePoller()
        XCTAssertFalse(poller.isPolling)
        XCTAssertTrue(timers.isEmpty)
    }

    func testBecomingVisibleStartsExactlyOneTimerEvenIfToldTwice() {
        let poller = makePoller()
        poller.setVisible(true)
        poller.setVisible(true)
        XCTAssertTrue(poller.isPolling)
        XCTAssertEqual(timers.count, 1)
        XCTAssertEqual(intervals, [10])
    }

    func testEachTickReadsTheLogWhileVisible() {
        let poller = makePoller()
        poller.setVisible(true)
        timers[0].fire()
        timers[0].fire()
        XCTAssertEqual(ticks, 2)
        XCTAssertTrue(timers[0].isValid)
    }

    func testHidingStopsThePollingAndTheTimerIsInvalidated() {
        let poller = makePoller()
        poller.setVisible(true)
        poller.setVisible(false)
        XCTAssertFalse(poller.isPolling)
        XCTAssertFalse(timers[0].isValid)
        poller.setVisible(false)   // harmless twice
        XCTAssertFalse(poller.isPolling)
    }

    func testBeingVisibleAgainResumesWithAFreshTimer() {
        let poller = makePoller()
        poller.setVisible(true)
        poller.setVisible(false)
        poller.setVisible(true)
        XCTAssertTrue(poller.isPolling)
        XCTAssertEqual(timers.count, 2)
        XCTAssertTrue(timers[1].isValid)
    }

    func testAPollerThatGoesAwayLeavesNoTimerRunning() {
        var poller: ActivityPoller? = makePoller()
        poller?.setVisible(true)
        poller = nil
        XCTAssertFalse(timers[0].isValid)
    }

    // MARK: The host's name

    func testThisHostNameIsAShortNameWithNoDotsOrSpaces() {
        let name = DeviceAdminCopy.thisHostName
        XCTAssertFalse(name.isEmpty)
        XCTAssertFalse(name.contains("."), name)
        XCTAssertFalse(name.contains(" ") && name != "this Mac", name)
    }

    // MARK: Source

    private func source(_ relative: String) throws -> String {
        let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
        return try String(contentsOf: root.appendingPathComponent(relative), encoding: .utf8)
    }

    func testTheDevicesWindowNoLongerAsksTheNetworkStackForTheHostsName() throws {
        let window = try source("Nostromo/UI/DevicesWindow.swift")
        XCTAssertFalse(window.isEmpty)
        XCTAssertFalse(window.contains("ProcessInfo.processInfo.hostName"),
                       "hostName can wait on a name lookup while a row draws")
    }

    func testTheActivityViewHasNoAlwaysOnTimerPublisher() throws {
        let view = try source("Nostromo/UI/DeviceActivityView.swift")
        XCTAssertFalse(view.isEmpty)
        XCTAssertFalse(view.contains("Timer.publish"), "a static publisher keeps polling after the window closes")
    }

    // MARK: AcceptArming

    func testTheAcceptButtonStartsDisarmed() {
        XCTAssertFalse(AcceptArming().armed)
    }

    func testAnAppearingRowIsDisarmedAndArmsOnlyAfterItsDelay() {
        let arming = AcceptArming()
        var work: [() -> Void] = []
        var delays: [TimeInterval] = []

        arming.appear { delay, w in delays.append(delay); work.append(w) }

        XCTAssertFalse(arming.armed, "right after the row appears")
        XCTAssertEqual(delays, [1.0])
        XCTAssertEqual(AcceptArming.delay, 1.0)
        XCTAssertEqual(work.count, 1)
        work[0]()
        XCTAssertTrue(arming.armed)
    }

    func testAppearingAgainDisarmsAndAStaleClosureDoesNotArm() {
        let arming = AcceptArming()
        var work: [() -> Void] = []
        arming.appear { _, w in work.append(w) }
        work[0]()
        XCTAssertTrue(arming.armed)

        arming.appear { _, w in work.append(w) }
        XCTAssertFalse(arming.armed, "a replaced row starts disarmed again")

        work[0]()   // the first appearance's timer fires late
        XCTAssertFalse(arming.armed, "a click aimed at the old row must not land on the new one")

        work[1]()
        XCTAssertTrue(arming.armed)
    }

    // MARK: AcceptRow's wiring
    //
    // The row's button cannot be found in a hosting view reliably (SwiftUI builds no accessibility tree without
    // an assistive client, and a real click would race the one-second delay), so the wiring is pinned by a scan:
    // the Accept button is disabled until `AcceptArming` says armed, and the row tells it when it appears.

    func testTheAcceptRowsButtonIsWiredToTheArmingAndTheRowTellsItWhenItAppears() throws {
        let window = try source("Nostromo/UI/DevicesWindow.swift")
        XCTAssertTrue(window.contains(".disabled(!arming.armed)"), "Accept must stay disabled until armed")
        XCTAssertTrue(window.contains("arming.appear()"), "the row must disarm and re-arm when it appears")
        XCTAssertTrue(window.contains("Button(\"Accept\""), "the row still has its Accept button")
    }
}
