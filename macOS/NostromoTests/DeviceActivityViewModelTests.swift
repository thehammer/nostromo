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
        XCTAssertEqual(DeviceAdminCopy.activityKind("answered_decision"), "Answered a decision")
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

    func testTheDecisionsWordsAreInTheDaemonsVocabularyAndReadInWords() throws {
        let url = repoRoot().appendingPathComponent("tests/fixtures/act/activity-vocabulary.json")
        let json = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: [String]])
        XCTAssertTrue(try XCTUnwrap(json["kinds"]).contains("answered_decision"))
        XCTAssertTrue(try daemonRefusals().contains("decisions_off"))
        XCTAssertEqual(DeviceAdminCopy.activityKind("answered_decision"), "Answered a decision")
        XCTAssertEqual(DeviceAdminCopy.activityResult(entry(result: nil, reason: "decisions_off")),
                       "Refused: Decisions from devices are turned off on this Mac")
    }

    func testThePerriFromDevicesWordsReadInWordsAndItsOffIsTheSwitchNotTheQueue() throws {
        func line(kind: String, result: String?, reason: String?) -> String {
            DeviceAdminCopy.activityResult(DeviceActivityEntryWire(
                ts: Date(timeIntervalSince1970: 1_800_000_000), deviceId: "d1", deviceName: "Ada's iPhone",
                kind: kind, actionId: "a1", result: result, reason: reason))
        }
        let url = repoRoot().appendingPathComponent("tests/fixtures/act/activity-vocabulary.json")
        let json = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: [String]])
        let daemonKinds = try XCTUnwrap(json["kinds"])

        let kinds: [(kind: String, words: String)] = [
            ("started_review", "Started Perri's review"),
            ("approved_pr", "Approved a PR"),
            ("requested_changes", "Requested changes on a PR"),
            ("left_review", "Left a review for this Mac"),
        ]
        for (kind, words) in kinds {
            XCTAssertTrue(daemonKinds.contains(kind), "the daemon writes `\(kind)`")
            XCTAssertEqual(DeviceAdminCopy.activityKind(kind), words, kind)
        }

        let results: [(result: String, words: String)] = [
            ("run_started", "Review started"),
            ("run_in_progress", "A review was already running"),
        ]
        for (result, words) in results {
            XCTAssertTrue(try daemonStates().contains(result), "the daemon writes `\(result)`")
            XCTAssertEqual(line(kind: "started_review", result: result, reason: nil), words, result)
        }

        let reasons: [(reason: String, words: String)] = [
            ("perri_unavailable", "Perri is not set up here"),
            ("decision_changed", "The decision changed"),
            ("decision_stale", "The PR changed since Perri read it"),
            ("not_open", "The decision is no longer open"),
        ]
        for (reason, words) in reasons {
            XCTAssertTrue(try daemonRefusals().contains(reason), "the daemon writes `\(reason)`")
            for result in [nil, "refused"] {
                XCTAssertEqual(line(kind: "approved_pr", result: result, reason: reason), "Refused: " + words,
                               "\(reason) (result \(result ?? "none"))")
            }
        }

        // `perri_off` names the switch on a Perri-from-devices entry, and keeps the queue's word on the queue's.
        for (kind, _) in kinds {
            for result in [nil, "refused"] {
                XCTAssertEqual(line(kind: kind, result: result, reason: "perri_off"),
                               "Refused: Perri from devices is off", "\(kind) (result \(result ?? "none"))")
            }
        }
        XCTAssertEqual(line(kind: "changed_review_queue", result: "refused", reason: "perri_off"),
                       "Refused: The review queue is not running on this Mac")
        XCTAssertEqual(line(kind: "changed_review_queue", result: nil, reason: "perri_off"),
                       "Refused: " + (DeviceAdminCopy.reasonWords["perri_off"] ?? "nil"))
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

// MARK: - T2: this Mac's link to its primary, in words

/// What the Devices screen says about a satellite's link to its primary, one line per `uplink_security` value.
/// The daemon's frames come from `tests/fixtures/tls/local-uplink-security.json` (one per value; the Rust test
/// `tls_wire_golden` checks the file names every value its exhaustive enum has), decoded by the real client.
/// "the primary" stands for the primary's name, which a satellite does not know. Fingerprints keep their groups
/// of four together with non-breaking spaces (`DeviceAdminCopy.fingerprintText`).
///
/// Mutations, and the test that fails for each:
///   a value with no words, or the words of another value          -> testEveryValueTheDaemonSendsHasItsWords
///   a fingerprint with ordinary spaces (splits across lines)      -> testAFingerprintInTheLineNeverBreaksBetweenItsGroups
///   an unknown value shown as something                           -> testAValueThisBuildDoesNotKnowShowsNothing
///   the pairing sheet dropping the daemon's server fingerprint    -> testAPairingCodeCarriesTheServerFingerprintTheDaemonSent
///   a fingerprint invented when the daemon sent none              -> testAPairingCodeWithoutAServerFingerprintCarriesNone
final class UplinkSecurityCopyTests: XCTestCase {

    private struct NotDecoded: Error {}

    private let client = NostromodClient(socketPath: "/dev/null")
    private let nbsp = "\u{00A0}"

    private func repoRoot() -> URL {
        URL(fileURLWithPath: #filePath)          // .../macOS/NostromoTests/DeviceActivityViewModelTests.swift
            .deletingLastPathComponent()          // .../macOS/NostromoTests
            .deletingLastPathComponent()          // .../macOS
            .deletingLastPathComponent()          // repo root
    }

    private func decode(_ json: [String: Any]) -> ServerMsg {
        let raw = try! JSONSerialization.data(withJSONObject: json)
        return client.decode(type_: json["type"] as? String ?? "", json: json, raw: raw)
    }

    private func fixtureFrames() throws -> [[String: Any]] {
        let url = repoRoot().appendingPathComponent("tests/fixtures/tls/local-uplink-security.json")
        let json = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        return try XCTUnwrap(json["frames"] as? [[String: Any]])
    }

    private func state(_ frame: [String: Any]) throws -> UplinkSecurityStateWire {
        guard case .uplinkSecurityState(let w) = decode(frame) else {
            XCTFail("\(frame) must decode as uplink_security_state")
            throw NotDecoded()
        }
        return w
    }

    /// The fixture's host is `kobe`, its own key `4F2A 91C3 7B10 E5D2`, the key seen instead `7B10 E5D2 0C44 19AF`.
    private var expected: [String: String] {
        [
            "pinned": "Server key 4F2A\(nbsp)91C3\(nbsp)7B10\(nbsp)E5D2",
            "public_roots":
                "This Mac's link to the primary is checked against public certificate authorities, not a pinned key.",
            "plaintext": "This Mac's link to the primary is not secure. Run `nostromo uplink secure`.",
            "key_changed":
                "The primary's server key changed (now 7B10\(nbsp)E5D2\(nbsp)0C44\(nbsp)19AF). "
                + "Don't pair or secure devices until you check `nostromo tls show` on the primary.",
            "secure_link_needed":
                "The primary now needs a secure link. Run `nostromo device pair --satellite kobe` on the primary "
                + "and the `uplink secure` line it prints here.",
            "restart_needed": "This Mac's link was secured. Restart nostromd to use it.",
            "resecure_needed":
                "This Mac's link was only half secured: its config still says ws://. Run `nostromo uplink secure` "
                + "again with a new code from `nostromo device pair --satellite kobe` on the primary.",
            "config_refused":
                "This Mac's [uplink] settings are refused, so it doesn't connect to the primary: a pin needs a wss:// "
                + "url, and the pin must be the sha256/… line from `nostromo tls show` on the primary. Fix config.toml "
                + "and restart nostromd; `nostromo uplink status` says which.",
            "rotation_incomplete":
                "Securing this Mac's link didn't finish. Run `uplink secure` again with a new code from the primary.",
        ]
    }

    func testTheFixtureHasOneFrameForEveryValueThisBuildKnowsSoTheChecksBelowAreNotVacuous() throws {
        let values = try fixtureFrames().compactMap { $0["uplink_security"] as? String }
        let known = UplinkSecurity.allCases.filter { $0 != .unknown }.map(\.rawValue)
        XCTAssertEqual(Set(values), Set(known), "the daemon's values and this build's differ")
        XCTAssertEqual(values.count, known.count, "one frame per value")
        XCTAssertEqual(Set(expected.keys), Set(known), "every value has its expected words here")
    }

    func testEveryValueTheDaemonSendsHasItsWords() throws {
        for frame in try fixtureFrames() {
            let raw = try XCTUnwrap(frame["uplink_security"] as? String)
            let w = try state(frame)
            XCTAssertNotEqual(w.uplinkSecurity, .unknown, raw)
            XCTAssertEqual(DeviceAdminCopy.uplinkSecurityLine(w), expected[raw], raw)
        }
    }

    func testAFingerprintInTheLineNeverBreaksBetweenItsGroups() throws {
        for frame in try fixtureFrames() {
            let line = DeviceAdminCopy.uplinkSecurityLine(try state(frame)) ?? ""
            XCTAssertFalse(line.contains("4F2A 91C3"), line)
            XCTAssertFalse(line.contains("7B10 E5D2"), line)
        }
    }

    func testTheServerKeyLineIsTheFingerprintWithNonBreakingSpaces() {
        XCTAssertEqual(DeviceAdminCopy.serverKey("4F2A 91C3 7B10 E5D2"), "Server key 4F2A\(nbsp)91C3\(nbsp)7B10\(nbsp)E5D2")
        XCTAssertEqual(DeviceAdminCopy.serverKey("AE18 911D FE76 FBC9"), "Server key AE18\(nbsp)911D\(nbsp)FE76\(nbsp)FBC9")
    }

    func testAValueThisBuildDoesNotKnowShowsNothing() throws {
        let w = try state(["type": "uplink_security_state", "host": "kobe", "uplink_security": "quantum_entangled"])
        XCTAssertEqual(w.uplinkSecurity, .unknown)
        XCTAssertNil(DeviceAdminCopy.uplinkSecurityLine(w))
    }

    // MARK: The model

    private final class Recorder: DeviceAdminTransport {
        var pairStarts: [String] = []
        func devicePairStart(requestId: String) { pairStarts.append(requestId) }
        func devicePairCancel(requestId: String, pairingId: String) {}
        func deviceList(requestId: String) {}
        func deviceRevoke(requestId: String, device: String) {}
    }

    private func connectedModel() -> (DeviceAdminModel, Recorder) {
        let transport = Recorder()
        var n = 0
        let model = DeviceAdminModel(transport: transport, makeId: {
            n += 1
            return "r\(n)"
        })
        model.connectionChanged(connected: true, devicesSupported: true)
        return (model, transport)
    }

    func testTheModelKeepsTheLinkStateTheDaemonLastSent() throws {
        let (model, _) = connectedModel()
        XCTAssertNil(model.uplinkSecurity, "nothing until the daemon says (a primary never does)")
        let frames = try fixtureFrames()
        let first = try state(frames[0]), last = try state(frames[frames.count - 1])
        model.handle(.uplinkSecurityState(first))
        XCTAssertEqual(model.uplinkSecurity, first)
        model.handle(.uplinkSecurityState(last))
        XCTAssertEqual(model.uplinkSecurity, last)
    }

    /// The code shown for `frame` (a `device_pairing` the daemon sent for this model's own request).
    private func shownPairing(_ frame: [String: Any]) throws -> DevicePairingInfo {
        let (model, transport) = connectedModel()
        model.beginPairing(gesture: .human(sourcePid: nil, sourceState: nil))
        var frame = frame
        frame["request_id"] = try XCTUnwrap(transport.pairStarts.last, "a pair start was sent")
        model.handle(decode(frame))
        guard case .showing(let info) = model.pair else {
            XCTFail("the code is shown, got \(model.pair)")
            throw NotDecoded()
        }
        return info
    }

    func testAPairingCodeCarriesTheServerFingerprintTheDaemonSent() throws {
        let url = repoRoot().appendingPathComponent("tests/fixtures/tls/server-device-pairing-fingerprint.json")
        let frame = try XCTUnwrap(JSONSerialization.jsonObject(with: Data(contentsOf: url)) as? [String: Any])
        let info = try shownPairing(frame)
        XCTAssertEqual(info.serverFingerprint, "AE18 911D FE76 FBC9")
        XCTAssertEqual(info.code, "123456")
    }

    func testAPairingCodeWithoutAServerFingerprintCarriesNone() throws {
        let info = try shownPairing([
            "type": "device_pairing", "request_id": "", "pairing_id": "p1", "code": "123456",
            "server_url": "nostromo://pair?v=1&host=h&port=7&code=123456", "expires_at": "2026-11-25T12:05:00Z",
        ])
        XCTAssertNil(info.serverFingerprint)
    }
}
