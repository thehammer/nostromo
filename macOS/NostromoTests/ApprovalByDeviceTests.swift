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

// MARK: - A device Allows once or Denies a tool request (device approvals)
//
// A phone the person has accepted can Allow once or Deny a request waiting on this Mac, once "Approvals from
// devices" is on. The card, the call's row in the transcript and the Approvals log then say WHO did it, and for
// an Allow or a Deny, when. Only those two outcomes can come from a device: any other ending (a session or
// persisted rule, a timeout, "denied and stopped") reads as it always did, with no device name, so a rule never
// looks like a phone's doing. The time is the daemon's `at_ms` in the short local style, lowercase am/pm.

extension ApprovalByDeviceTests {

    private static let chicago = TimeZone(identifier: "America/Chicago")!
    private static let posix = Locale(identifier: "en_US_POSIX")

    /// 2024-12-05 20:47:00 UTC, which is 2:47 pm in Chicago (CST, UTC-6).
    private static let afternoonMs: UInt64 = 1_733_431_620_000
    /// The same minute five hours earlier: 9:47 am in Chicago.
    private static let morningMs: UInt64 = afternoonMs - 5 * 3_600_000

    /// A narrow no-break space before am/pm (newer macOS) reads as a plain space.
    private func plain(_ text: String) -> String {
        text.replacingOccurrences(of: "\u{202F}", with: " ").replacingOccurrences(of: "\u{00A0}", with: " ")
    }

    private func ask(_ store: ApprovalStore, id: String) throws {
        store.handle(.request(try ApprovalTestRequests.simpleRm(id: id)))
    }

    private func resolve(_ store: ApprovalStore, _ id: String, _ outcome: String,
                         atMs: UInt64 = ApprovalAP2bFixtures.atMs) throws {
        store.handle(.resolved(try ApprovalAP2bFixtures.resolved(id: id, outcome: outcome, atMs: atMs)))
    }

    private func endedText(_ store: ApprovalStore, _ id: String, file: StaticString = #filePath, line: UInt = #line) -> String? {
        guard case .ended(let text)? = store.entry(id: id)?.state else {
            XCTFail("the card should have ended, it is \(String(describing: store.entry(id: id)?.state))", file: file, line: line)
            return nil
        }
        return text
    }

    /// What the card should say for a device's Allow or Deny at `atMs` in this process's own zone and locale.
    private func expected(_ verb: String, _ device: String, atMs: UInt64) -> String {
        "\(verb) from \(device) \u{00B7} " + ApprovalDeviceText.clock(atMs: atMs, timeZone: .current, locale: .current)
    }

    // MARK: The words

    func testTheClockIsTheShortLocalTimeWithLowercaseAmPm() {
        XCTAssertEqual(plain(ApprovalDeviceText.clock(atMs: Self.afternoonMs, timeZone: Self.chicago, locale: Self.posix)),
                       "2:47 pm")
        XCTAssertEqual(plain(ApprovalDeviceText.clock(atMs: Self.morningMs, timeZone: Self.chicago, locale: Self.posix)),
                       "9:47 am")
    }

    func testTheClockHasNoLeadingZeroOnTheHourAndKeepsItOnTheMinute() {
        // 2024-12-05 15:05:00 UTC is 9:05 am in Chicago.
        XCTAssertEqual(plain(ApprovalDeviceText.clock(atMs: 1_733_411_100_000, timeZone: Self.chicago, locale: Self.posix)),
                       "9:05 am")
    }

    func testTheClockReadsNoonAndMidnightAsTwelve() {
        // 2024-12-05 18:00 UTC is noon in Chicago; 06:00 UTC is midnight.
        XCTAssertEqual(plain(ApprovalDeviceText.clock(atMs: 1_733_421_600_000, timeZone: Self.chicago, locale: Self.posix)),
                       "12:00 pm")
        XCTAssertEqual(plain(ApprovalDeviceText.clock(atMs: 1_733_378_400_000, timeZone: Self.chicago, locale: Self.posix)),
                       "12:00 am")
    }

    func testTheSameMomentReadsDifferentlyInAnotherZone() {
        let tokyo = TimeZone(identifier: "Asia/Tokyo")!   // UTC+9: 5:47 am the next day
        XCTAssertEqual(plain(ApprovalDeviceText.clock(atMs: Self.afternoonMs, timeZone: tokyo, locale: Self.posix)), "5:47 am")
    }

    func testTheClockFollowsTheLocalesOwnStyle() {
        // A 24-hour locale has no am/pm at all.
        let text = plain(ApprovalDeviceText.clock(atMs: Self.afternoonMs, timeZone: Self.chicago,
                                                   locale: Locale(identifier: "fr_FR")))
        XCTAssertTrue(text.contains("14:47") || text.contains("14.47"), text)
        XCTAssertFalse(text.lowercased().contains("pm"), text)
    }

    func testTheWordsForAnAllowAndADenyFromADevice() {
        XCTAssertEqual(plain(ApprovalDeviceText.allowedFrom(device: "Ada's iPhone", atMs: Self.afternoonMs,
                                                             timeZone: Self.chicago, locale: Self.posix)),
                       "Allowed from Ada's iPhone \u{00B7} 2:47 pm")
        XCTAssertEqual(plain(ApprovalDeviceText.deniedFrom(device: "Ada's iPhone", atMs: Self.afternoonMs,
                                                            timeZone: Self.chicago, locale: Self.posix)),
                       "Denied from Ada's iPhone \u{00B7} 2:47 pm")
    }

    func testTheWordsForALostRaceNameTheDeviceOnlyForAnAllowOrADeny() {
        XCTAssertEqual(ApprovalDeviceText.alreadyFrom(outcome: "allowed_once", device: "Ada's iPhone"),
                       "Already allowed from Ada's iPhone")
        XCTAssertEqual(ApprovalDeviceText.alreadyFrom(outcome: "denied", device: "Ada's iPhone"),
                       "Already denied from Ada's iPhone")
        for other in ["allowed_for_session", "allowed_always", "denied_and_stopped", "timed_out", "answered", "something_new"] {
            XCTAssertNil(ApprovalDeviceText.alreadyFrom(outcome: other, device: "Ada's iPhone"), other)
        }
    }

    // MARK: The card

    func testAnAllowOnceFromADeviceEndsTheCardWithTheDeviceAndTheTime() throws {
        let id = uniqueId()
        let store = makeStore()
        try ask(store, id: id)
        ApprovalDeviceAnswers.shared.record(id, device: "Ada's iPhone")

        try resolve(store, id, "allowed_once", atMs: Self.afternoonMs)

        let text = endedText(store, id)
        XCTAssertEqual(text, expected("Allowed", "Ada's iPhone", atMs: Self.afternoonMs))
        XCTAssertTrue(text?.hasPrefix("Allowed from Ada's iPhone \u{00B7} ") ?? false, text ?? "nil")
        XCTAssertGreaterThan(text?.count ?? 0, "Allowed from Ada's iPhone \u{00B7} ".count, "the time is there")
    }

    func testADenyFromADeviceEndsTheCardWithTheDeviceAndTheTime() throws {
        let id = uniqueId()
        let store = makeStore()
        try ask(store, id: id)
        ApprovalDeviceAnswers.shared.record(id, device: "Ada's iPhone")

        try resolve(store, id, "denied", atMs: Self.afternoonMs)

        XCTAssertEqual(endedText(store, id), expected("Denied", "Ada's iPhone", atMs: Self.afternoonMs))
    }

    func testTheTimeOnTheCardIsTheDaemonsAtMsNotTheMomentTheCardEnded() throws {
        let early = uniqueId(), late = uniqueId()
        let store = makeStore()
        try ask(store, id: early); try ask(store, id: late)
        ApprovalDeviceAnswers.shared.record(early, device: "Ada's iPhone")
        ApprovalDeviceAnswers.shared.record(late, device: "Ada's iPhone")

        try resolve(store, early, "allowed_once", atMs: Self.morningMs)
        try resolve(store, late, "allowed_once", atMs: Self.afternoonMs)

        XCTAssertNotEqual(endedText(store, early), endedText(store, late), "five hours apart reads differently")
        XCTAssertEqual(endedText(store, early), expected("Allowed", "Ada's iPhone", atMs: Self.morningMs))
    }

    func testAnAllowOrDenyWithNoDeviceEndsAsBefore() throws {
        let allowed = uniqueId(), denied = uniqueId()
        let store = makeStore()
        try ask(store, id: allowed); try ask(store, id: denied)

        try resolve(store, allowed, "allowed_once")
        try resolve(store, denied, "denied")

        XCTAssertEqual(store.entry(id: allowed)?.state, ApprovalAnswerState.ended("Allowed once"))
        XCTAssertEqual(store.entry(id: denied)?.state, ApprovalAnswerState.ended("Denied"))
    }

    /// A device can only Allow once or Deny. Any other ending is not its doing, even if a name was noted for the
    /// request, so a rule or a timeout never reads as a phone.
    func testAnyOtherEndingDropsTheDeviceName() throws {
        for outcome in ["allowed_for_session", "allowed_always", "allowed_by_session_rule", "allowed_by_your_rule",
                        "denied_and_stopped", "timed_out", "withdrawn", "something_new"] {
            let id = uniqueId()
            let store = makeStore()
            try ask(store, id: id)
            ApprovalDeviceAnswers.shared.record(id, device: "Ada's iPhone")

            try resolve(store, id, outcome)

            let text = endedText(store, id)
            XCTAssertEqual(text, ApprovalStore.outcomeText(outcome), outcome)
            XCTAssertFalse(text?.contains("Ada's iPhone") ?? true, "\(outcome) must not name the device: \(text ?? "nil")")
            XCTAssertNil(ApprovalDeviceAnswers.shared.take(id), "\(outcome): the noted name is consumed")
        }
    }

    func testADeviceNoteForOneToolRequestDoesNotColourAnother() throws {
        let noted = uniqueId(), other = uniqueId()
        let store = makeStore()
        try ask(store, id: other)
        ApprovalDeviceAnswers.shared.record(noted, device: "Ada's iPhone")

        try resolve(store, other, "allowed_once")

        XCTAssertEqual(store.entry(id: other)?.state, ApprovalAnswerState.ended("Allowed once"))
        _ = ApprovalDeviceAnswers.shared.take(noted)
    }

    func testTheDaemonsOwnGoldenFramesEndACardWithTheDeviceThatAllowedOrDeniedIt() throws {
        let client = NostromodClient(socketPath: "/dev/null")
        let golden = try DeviceApprovalsGolden.objects(at: "tests/fixtures/act/server-approval-resolved-by-device.json")
        XCTAssertEqual(golden.count, 2, "harness: an allow and a deny")
        for (object, verb) in zip(golden, ["Allowed", "Denied"]) {
            let id = try XCTUnwrap(object["request_id"] as? String)
            let store = makeStore()
            try ask(store, id: id)

            let msg = client.decode(type_: object["type"] as? String ?? "", json: object, raw: try DeviceApprovalsGolden.raw(object))
            guard case .approvalResolved(let frame) = msg else { return XCTFail("must decode to .approvalResolved") }
            store.handle(.resolved(frame))

            XCTAssertEqual(endedText(store, id), expected(verb, "Rivera iPhone", atMs: 1_733_400_002_000), verb)
        }
    }

    // MARK: Already answered from a device

    private func lostRace(outcome: String, device: String?) throws -> String? {
        let id = uniqueId()
        let store = makeStore()
        try ask(store, id: id)
        if let device { ApprovalDeviceAnswers.shared.record(id, device: device) }
        store.handle(.answerRefused(try ApprovalTestRequests.refused(id: id, code: "already_resolved", outcome: outcome)))
        defer { _ = ApprovalDeviceAnswers.shared.take(id) }
        return endedText(store, id)
    }

    func testAnAnswerThatLostToADevicesAllowSaysWhoAllowedIt() throws {
        XCTAssertEqual(try lostRace(outcome: "allowed_once", device: "Ada's iPhone"), "Already allowed from Ada's iPhone")
    }

    func testAnAnswerThatLostToADevicesDenySaysWhoDeniedIt() throws {
        XCTAssertEqual(try lostRace(outcome: "denied", device: "Ada's iPhone"), "Already denied from Ada's iPhone")
    }

    func testAnAnswerThatLostToNoDeviceSaysWhatItAlwaysDid() throws {
        XCTAssertEqual(try lostRace(outcome: "allowed_once", device: nil), "Already allowed once")
        XCTAssertEqual(try lostRace(outcome: "denied", device: nil), "Already denied")
    }

    func testALostRaceToAnythingButAnAllowOrDenyDropsTheDevicesName() throws {
        XCTAssertEqual(try lostRace(outcome: "allowed_for_session", device: "Ada's iPhone"), "Already allowed for this session")
        XCTAssertEqual(try lostRace(outcome: "timed_out", device: "Ada's iPhone"), "Already denied (timed out)")
        XCTAssertEqual(try lostRace(outcome: "denied_and_stopped", device: "Ada's iPhone"), "Already denied")
    }

    // MARK: The call's row in the transcript

    private func rowStatus(outcome: String, device: String?, atMs: UInt64 = ApprovalByDeviceTests.afternoonMs) throws -> ApprovalRowStatus? {
        let id = uniqueId()
        let store = makeStore()
        try ask(store, id: id)
        if let device { ApprovalDeviceAnswers.shared.record(id, device: device) }
        try resolve(store, id, outcome, atMs: atMs)
        return store.rowStatus(toolUseIds: ["toolu_\(id)"])
    }

    func testTheRowOfACallADeviceAllowedNamesTheDeviceAndWhen() throws {
        XCTAssertEqual(try rowStatus(outcome: "allowed_once", device: "Ada's iPhone"),
                       .approvedFromDevice(device: "Ada's iPhone", atMs: Self.afternoonMs))
    }

    func testTheRowOfACallADeviceDeniedNamesTheDeviceAndIsARefusal() throws {
        let status = try rowStatus(outcome: "denied", device: "Ada's iPhone")
        XCTAssertEqual(status, .deniedFromDevice(device: "Ada's iPhone", atMs: Self.afternoonMs))
        XCTAssertEqual(status?.isRefusal, true)
    }

    func testTheRowOfACallYouAllowedOnThisMacIsUnchanged() throws {
        XCTAssertEqual(try rowStatus(outcome: "allowed_once", device: nil), .approved(atMs: Self.afternoonMs))
        XCTAssertEqual(try rowStatus(outcome: "denied", device: nil), .deniedByYou)
    }

    func testTheRowOfACallAnythingElseEndedDropsTheDevicesName() throws {
        XCTAssertEqual(try rowStatus(outcome: "allowed_for_session", device: "Ada's iPhone"), .approved(atMs: Self.afternoonMs))
        XCTAssertEqual(try rowStatus(outcome: "denied_and_stopped", device: "Ada's iPhone"), .deniedByYou)
        XCTAssertEqual(try rowStatus(outcome: "timed_out", device: "Ada's iPhone"), .deniedNoAnswer)
    }

    // MARK: The Approvals log

    private func toolRow(byWindow: String?, outcome: String?, toolName: String = "Bash") -> ApprovalsLogRow {
        ApprovalsLogRow(rowId: "t1", kind: .request, ts: "2026-11-07T14:02:03Z", tag: "cody-1", requestId: "t1",
                        entryIds: ["t1"], agent: "cody", toolName: toolName, summary: "rm -rf build/",
                        outcome: outcome, byWindow: byWindow, latencyMs: 1500)
    }

    func testALogRowAllowedFromADeviceNamesIt() {
        XCTAssertEqual(ApprovalDeviceText.outcomePhrase(toolRow(byWindow: "device:Ada's iPhone", outcome: "allowed_once")),
                       "Allowed from Ada's iPhone")
    }

    func testALogRowDeniedFromADeviceNamesIt() {
        XCTAssertEqual(ApprovalDeviceText.outcomePhrase(toolRow(byWindow: "device:Ada's iPhone", outcome: "denied")),
                       "Denied from Ada's iPhone")
    }

    func testALogRowAnsweredFromADeviceStillNamesIt() {
        XCTAssertEqual(ApprovalDeviceText.outcomePhrase(toolRow(byWindow: "device:Ada's iPhone", outcome: "answered",
                                                                toolName: "AskUserQuestion")),
                       "Answered from Ada's iPhone")
    }

    func testALogRowForADeviceLeavesTheWindowColumnEmpty() {
        for outcome in ["allowed_once", "denied"] {
            XCTAssertEqual(ApprovalDeviceText.byWindow(toolRow(byWindow: "device:Ada's iPhone", outcome: outcome)), "", outcome)
        }
    }

    /// A tool-permission row whose outcome is not an Allow once or a Deny reads as plainly as it always did:
    /// the device mark does not make a rule or a timeout read as a phone.
    func testALogRowThatEndedAnyOtherWayDropsTheDevice() {
        for outcome in ["allowed_for_session", "allowed_always", "denied_and_stopped", "timed_out"] {
            let row = toolRow(byWindow: "device:Ada's iPhone", outcome: outcome)
            let phrase = ApprovalDeviceText.outcomePhrase(row)
            XCTAssertEqual(phrase, ApprovalsLogText.outcomePhrase(row), outcome)
            XCTAssertFalse(phrase.contains("Ada's iPhone"), "\(outcome): \(phrase)")
        }
    }

    func testALogRowAllowedOrDeniedInAWindowIsUnchanged() {
        for outcome in ["allowed_once", "denied"] {
            let row = toolRow(byWindow: "w1", outcome: outcome)
            XCTAssertEqual(ApprovalDeviceText.outcomePhrase(row), ApprovalsLogText.outcomePhrase(row), outcome)
            XCTAssertEqual(ApprovalDeviceText.byWindow(row), "w1")
        }
    }
}

// MARK: - One time format on the card and the row
//
// The card ("Allowed from <device> · <time>") and the tool row say the same time the same way: the short time
// style of the locale, in the given zone. Locale and zone are injected, never the machine's.

final class ApprovalByDeviceTimeFormatTests: XCTestCase {

    private let utc = TimeZone(identifier: "UTC")!
    private let tokyo = TimeZone(identifier: "Asia/Tokyo")!
    private let device = "Ada's iPhone"

    /// 2024-12-05 14:47:00 UTC.
    private let atMs: UInt64 = 1_733_410_020_000

    private func plain(_ text: String) -> String {
        text.replacingOccurrences(of: "\u{202F}", with: " ").replacingOccurrences(of: "\u{00A0}", with: " ")
    }

    private func card(_ allowed: Bool, _ zone: TimeZone, _ locale: Locale) -> String {
        plain(allowed ? ApprovalDeviceText.allowedFrom(device: device, atMs: atMs, timeZone: zone, locale: locale)
                      : ApprovalDeviceText.deniedFrom(device: device, atMs: atMs, timeZone: zone, locale: locale))
    }

    private func row(_ allowed: Bool, _ zone: TimeZone, _ locale: Locale) -> String {
        let status: ApprovalRowStatus = allowed ? .approvedFromDevice(device: device, atMs: atMs)
                                                : .deniedFromDevice(device: device, atMs: atMs)
        return plain(status.text(timeZone: zone, locale: locale) ?? "")
    }

    func testA24HourLocaleShowsTheSameTwentyFourHourTimeOnTheCardAndTheRow() {
        for id in ["de_DE", "en_GB"] {
            let locale = Locale(identifier: id)
            for allowed in [true, false] {
                let verb = allowed ? "Allowed" : "Denied"
                XCTAssertTrue(card(allowed, utc, locale).hasSuffix("\u{00B7} 14:47"), "\(id) card \(verb): \(card(allowed, utc, locale))")
                XCTAssertTrue(row(allowed, utc, locale).hasSuffix("\u{00B7} 14:47"), "\(id) row \(verb): \(row(allowed, utc, locale))")
                XCTAssertEqual(card(allowed, utc, locale), row(allowed, utc, locale), "\(id) \(verb): one string for both")
            }
        }
    }

    func testATwelveHourLocaleShowsTheSameLowercaseTimeOnTheCardAndTheRow() {
        let locale = Locale(identifier: "en_US")
        for allowed in [true, false] {
            XCTAssertTrue(card(allowed, utc, locale).hasSuffix("\u{00B7} 2:47 pm"), card(allowed, utc, locale))
            XCTAssertTrue(row(allowed, utc, locale).hasSuffix("\u{00B7} 2:47 pm"), row(allowed, utc, locale))
            XCTAssertEqual(card(allowed, utc, locale), row(allowed, utc, locale))
        }
    }

    func testTheCardAndTheRowFollowTheSameGivenZone() {
        // 14:47 UTC is 23:47 in Tokyo (UTC+9).
        let locale = Locale(identifier: "de_DE")
        XCTAssertTrue(card(true, tokyo, locale).hasSuffix("\u{00B7} 23:47"), card(true, tokyo, locale))
        XCTAssertEqual(card(true, tokyo, locale), row(true, tokyo, locale))
        XCTAssertEqual(card(false, tokyo, locale), row(false, tokyo, locale))
    }
}

// MARK: - The device's name is plain text
//
// A device names itself, so its name is untrusted text. On the card, the tool row and the log it is drawn
// literally: no markdown, no link, no styled run.

class ApprovalByDeviceDrawingTestCase: ApprovalRowTestCase {

    /// Markdown punctuation, a backtick and a right-to-left override.
    let hostileName = "Ada *bold* [x](y) `tick` \u{202E}gnp"
    /// The same without the override (the log shows an override as a visible token, so its text differs there).
    let markdownOnlyName = "Ada *bold* [x](y) `tick` _it_ ~~gone~~ <b>b</b> https://example.com"

    func cardLabel(_ testCase: XCTestCase, name: String, outcome: String) throws -> NSTextField {
        let id = "dev-" + UUID().uuidString
        let h = ApprovalCardHarness(testCase, request: try ApprovalTestRequests.simpleRm(id: id))
        ApprovalDeviceAnswers.shared.record(id, device: name)
        h.store.handle(.resolved(try ApprovalAP2bFixtures.resolved(id: id, outcome: outcome)))
        h.sync()
        let verb = outcome == "allowed_once" ? "Allowed from" : "Denied from"
        return try XCTUnwrap(ApprovalTestViews.label(startingWith: verb, in: h.card), "the card says who answered")
    }

    func rowField(name: String, outcome: String) throws -> NSTextField {
        let (store, _) = makeStore()
        try request(store, "a")
        ApprovalDeviceAnswers.shared.record("a", device: name)
        let (window, row) = makeRow(settledGroup(["toolu_a"]), store: store)
        try resolve(store, "a", outcome)
        withExtendedLifetime(window) {}
        return row.approvalField
    }

    func logLabel(name: String, outcome: String) throws -> NSTextField {
        let log = ApprovalsLogRow(rowId: "t1", kind: .request, ts: "2026-11-07T14:02:03Z", tag: "cody-1", requestId: "t1",
                                  entryIds: ["t1"], agent: "cody", toolName: "Bash", summary: "rm -rf build/",
                                  outcome: outcome, byWindow: "device:" + name, latencyMs: 1500)
        let view = ApprovalsLogRowView(row: log, timeZone: TimeZone(identifier: "UTC")!)
        let verb = outcome == "allowed_once" ? "Allowed from" : "Denied from"
        return try XCTUnwrap(ApprovalTestViews.labels(in: view).first { $0.stringValue.hasPrefix(verb) },
                             "the log row says who answered")
    }

    /// The label shows one plain run: no link, and one font and one colour from end to end (a markdown
    /// bold, italic or code span would be a differently styled run inside it).
    func assertDrawnLiterally(_ label: NSTextField, _ what: String, file: StaticString = #filePath, line: UInt = #line) {
        let text = label.attributedStringValue
        guard text.length > 0 else { return XCTFail("\(what): nothing is drawn", file: file, line: line) }
        var fonts = Set<String>()
        text.enumerateAttributes(in: NSRange(location: 0, length: text.length)) { attributes, _, _ in
            XCTAssertNil(attributes[.link], "\(what): a link", file: file, line: line)
            if let font = attributes[.font] as? NSFont { fonts.insert("\(font.fontName) \(font.pointSize)") }
        }
        XCTAssertLessThanOrEqual(fonts.count, 1, "\(what): a styled run inside the text: \(fonts)", file: file, line: line)
    }
}

final class ApprovalByDevicePlainTextTests: ApprovalByDeviceDrawingTestCase {

    // MARK: The words themselves

    func testTheCardTheRowAndTheLogWordsContainTheNameVerbatim() {
        let zone = TimeZone(identifier: "UTC")!, posix = Locale(identifier: "en_US_POSIX")
        let log = ApprovalsLogRow(rowId: "t1", kind: .request, ts: "2026-11-07T14:02:03Z", tag: "cody-1", requestId: "t1",
                                  entryIds: ["t1"], agent: "cody", toolName: "Bash", summary: "rm -rf build/",
                                  outcome: "allowed_once", byWindow: "device:" + hostileName, latencyMs: 1500)
        XCTAssertTrue(ApprovalDeviceText.allowedFrom(device: hostileName, atMs: 1, timeZone: zone, locale: posix)
            .contains("Allowed from \(hostileName) \u{00B7} "))
        XCTAssertTrue(ApprovalDeviceText.deniedFrom(device: hostileName, atMs: 1, timeZone: zone, locale: posix)
            .contains("Denied from \(hostileName) \u{00B7} "))
        XCTAssertTrue(ApprovalRowStatus.approvedFromDevice(device: hostileName, atMs: 1).text(timeZone: zone, locale: posix)?
            .contains("Allowed from \(hostileName) \u{00B7} ") ?? false)
        XCTAssertTrue(ApprovalRowStatus.deniedFromDevice(device: hostileName, atMs: 1).text(timeZone: zone, locale: posix)?
            .contains("Denied from \(hostileName) \u{00B7} ") ?? false)
        XCTAssertEqual(ApprovalDeviceText.outcomePhrase(log), "Allowed from \(hostileName)")
    }

    // MARK: What the views show

    func testTheCardShowsTheNameAsPlainText() throws {
        for outcome in ["allowed_once", "denied"] {
            let label = try cardLabel(self, name: hostileName, outcome: outcome)
            XCTAssertTrue(label.stringValue.contains(hostileName), "\(outcome): \(label.stringValue)")
            assertDrawnLiterally(label, "card \(outcome)")
        }
    }

    func testTheToolRowShowsTheNameAsPlainText() throws {
        for outcome in ["allowed_once", "denied"] {
            let field = try rowField(name: hostileName, outcome: outcome)
            XCTAssertFalse(field.isHidden)
            XCTAssertTrue(field.stringValue.contains(hostileName), "\(outcome): \(field.stringValue)")
            assertDrawnLiterally(field, "row \(outcome)")
        }
    }

    func testTheLogShowsTheNameAsPlainText() throws {
        for outcome in ["allowed_once", "denied"] {
            let label = try logLabel(name: markdownOnlyName, outcome: outcome)
            XCTAssertTrue(label.stringValue.contains(markdownOnlyName), "\(outcome): \(label.stringValue)")
            assertDrawnLiterally(label, "log \(outcome)")
        }
    }
}

// MARK: - A very long device name

/// The name sits between the words ("Allowed from") and the time, so a label that gives way in the middle keeps
/// both ends readable. A label that cut its tail would cut the time first.
final class ApprovalByDeviceTruncationTests: ApprovalByDeviceDrawingTestCase {

    private let longName = String(repeating: "Ada's very long iPhone ", count: 12) + "Pro"

    func testTheCardCutsAVeryLongNameInTheMiddle() throws {
        for outcome in ["allowed_once", "denied"] {
            let label = try cardLabel(self, name: longName, outcome: outcome)
            XCTAssertTrue(label.stringValue.contains(longName), "the whole text is there, only its drawing gives way")
            XCTAssertEqual(label.lineBreakMode, .byTruncatingMiddle, "\(outcome): the time must not be what is cut off")
        }
    }

    func testTheToolRowCutsAVeryLongNameInTheMiddle() throws {
        for outcome in ["allowed_once", "denied"] {
            let field = try rowField(name: longName, outcome: outcome)
            XCTAssertTrue(field.stringValue.contains(longName))
            XCTAssertEqual(field.lineBreakMode, .byTruncatingMiddle, "\(outcome): the time must not be what is cut off")
            let text = field.attributedStringValue
            let style = text.length > 0 ? text.attribute(.paragraphStyle, at: 0, effectiveRange: nil) as? NSParagraphStyle : nil
            XCTAssertEqual(style?.lineBreakMode, .byTruncatingMiddle, "\(outcome): the drawn text breaks the same way")
        }
    }
}
