import XCTest
import NostromoKit

// The Defer, Ignore and Hold sheet's fields and the frame it sends (Q4-2). The clock and the zone are
// injected: `now` is 2026-12-15 12:00 UTC, which is 06:00 on the 15th in Chicago.

final class PerriQueueActionSheetTests: XCTestCase {

    private let now = PerriQueueFixtures.now
    private var calendar: Calendar {
        var c = Calendar(identifier: .gregorian)
        c.timeZone = PerriQueueFixtures.zone
        return c
    }

    private func draft(_ kind: PerriQueueActionDraft.Kind) -> PerriQueueActionDraft {
        PerriQueueActionDraft(kind: kind, now: now, calendar: calendar)
    }

    // MARK: The note

    func testTheCounterCountsTheNote() {
        var d = draft(.hold)
        XCTAssertEqual(d.counter, "0/140")
        d.setReason("waiting on the vendor fix")
        XCTAssertEqual(d.counter, "25/140")
    }

    func testAOneHundredFortyFirstCharacterIsNotAccepted() {
        var d = draft(.ignore)
        d.setReason(String(repeating: "a", count: 140))
        XCTAssertEqual(d.reason.count, 140)
        XCTAssertTrue(d.canSubmit)
        d.setReason(String(repeating: "a", count: 141))
        XCTAssertEqual(d.reason.count, 140, "the field will not accept a 141st character")
        XCTAssertEqual(d.counter, "140/140")
        d.setReason(String(repeating: "a", count: 500))
        XCTAssertEqual(d.reason.count, 140)
    }

    func testLineBreaksAreRefused() {
        var d = draft(.hold)
        d.setReason("first\nsecond")
        XCTAssertEqual(d.reason, "firstsecond")
        d.setReason("one\r\ntwo\u{2028}three\u{2029}four\tfive")
        XCTAssertFalse(d.reason.contains("\n") || d.reason.contains("\r") || d.reason.contains("\t"))
        XCTAssertEqual(d.reason, "onetwothreefourfive")
        d.setReason("zero\u{200B}width and \u{202E}bidi")
        XCTAssertEqual(d.reason, "zerowidth and bidi", "format characters are refused as the daemon refuses them")
    }

    func testAMultiLineOrOverlongNoteCannotBeSubmittedBecauseItNeverGetsIntoTheField() {
        var d = draft(.deferPR)
        d.setReason(String(repeating: "x\n", count: 200))
        XCTAssertLessThanOrEqual(d.reason.count, 140)
        XCTAssertFalse(d.reason.contains("\n"))
        let msg = d.request(requestId: "r", repo: "o/r", number: 1, calendar: calendar, now: now)
        XCTAssertLessThanOrEqual((msg.reason ?? "").count, 140)
        XCTAssertFalse((msg.reason ?? "").contains("\n"))
    }

    func testANoteIsRequired() {
        var d = draft(.hold)
        XCTAssertFalse(d.canSubmit)
        d.setReason("   ")
        XCTAssertFalse(d.canSubmit)
        d.setReason("ok")
        XCTAssertTrue(d.canSubmit)
    }

    func testThePlaceholderSaysWhatNotToPut() {
        XCTAssertEqual(PerriQueueActionDraft.placeholder, "A short note about the PR (no patient or customer details)")
    }

    // MARK: The person

    func testTheDeferredToPersonIsLettersDigitsAndHyphensOnlyAtMost39() {
        var d = draft(.deferPR)
        d.setPerson("@dave-smith_99 !\u{00E9}")
        XCTAssertEqual(d.person, "dave-smith99", "a leading @ is dropped, other characters are refused")
        d.setPerson(String(repeating: "a", count: 60))
        XCTAssertEqual(d.person.count, 39)
        d.setPerson("Ünï-1")
        XCTAssertEqual(d.person, "n-1")
    }

    func testThePersonIsOptionalAndOnlyDeferSendsIt() {
        var d = draft(.deferPR)
        d.setReason("later")
        XCTAssertNil(d.request(requestId: "r", repo: "o/r", number: 1, calendar: calendar, now: now).deferredTo)
        d.setPerson("dave")
        XCTAssertEqual(d.request(requestId: "r", repo: "o/r", number: 1, calendar: calendar, now: now).deferredTo, "dave")
        var hold = draft(.hold)
        hold.setReason("later")
        hold.setPerson("dave")
        XCTAssertNil(hold.request(requestId: "r", repo: "o/r", number: 1, calendar: calendar, now: now).deferredTo)
    }

    // MARK: The date

    func testDeferStartsWithADateSevenDaysAheadAndHoldWithNone() {
        let defer_ = draft(.deferPR)
        XCTAssertTrue(defer_.hasUntil)
        XCTAssertEqual(PerriQueueActionDraft.dayString(defer_.until, calendar: calendar), "2026-12-22")
        XCTAssertFalse(draft(.hold).hasUntil)
    }

    func testTheDateRunsFromTomorrowToThirtyDaysAhead() {
        let range = PerriQueueActionDraft.untilRange(now: now, calendar: calendar)
        XCTAssertEqual(PerriQueueActionDraft.dayString(range.lowerBound, calendar: calendar), "2026-12-16")
        XCTAssertEqual(PerriQueueActionDraft.dayString(range.upperBound, calendar: calendar), "2027-01-14")
    }

    func testADateOutsideTheRangeIsClampedBeforeItIsSent() {
        var d = draft(.hold)
        d.setReason("later")
        d.hasUntil = true
        d.until = now.addingTimeInterval(90 * 24 * 3600)
        XCTAssertEqual(d.request(requestId: "r", repo: "o/r", number: 1, calendar: calendar, now: now).until, "2027-01-14")
        d.until = now.addingTimeInterval(-3 * 24 * 3600)
        XCTAssertEqual(d.request(requestId: "r", repo: "o/r", number: 1, calendar: calendar, now: now).until, "2026-12-16")
    }

    func testTheDateIsTheDayInTheMacsZoneNotUTC() {
        // 2026-12-16 03:00 UTC is still the evening of the 15th in Chicago.
        var d = draft(.hold)
        d.setReason("later")
        d.hasUntil = true
        d.until = Date(timeIntervalSince1970: 1_797_336_000 + 15 * 3600 + 24 * 3600)   // 2026-12-17 03:00 UTC
        XCTAssertEqual(d.request(requestId: "r", repo: "o/r", number: 1, calendar: calendar, now: now).until, "2026-12-16")
    }

    // MARK: The frame

    func testDeferSendsExactlyTheSheetsValues() {
        var d = draft(.deferPR)
        d.setReason("waiting on the schema review")
        d.setPerson("dave")
        let msg = d.request(requestId: "req-1", repo: "example-org/app", number: 102, calendar: calendar, now: now)
        XCTAssertEqual(msg, ClientPerriQueueAct(
            requestId: "req-1", op: .deferPR, repo: "example-org/app", number: 102,
            reason: "waiting on the schema review", deferredTo: "dave", until: "2026-12-22"))
    }

    func testIgnoreComesBackOnNewCodeByDefaultAndTheSwitchTurnsItOff() {
        var d = draft(.ignore)
        d.setReason("not mine")
        XCTAssertTrue(d.comesBackOnNewCode)
        var msg = d.request(requestId: "r", repo: "o/r", number: 1, calendar: calendar, now: now)
        XCTAssertEqual(msg.op, .ignore)
        XCTAssertEqual(msg.untilHeadChanges, true)
        XCTAssertNil(msg.until)
        d.comesBackOnNewCode = false
        msg = d.request(requestId: "r", repo: "o/r", number: 1, calendar: calendar, now: now)
        XCTAssertEqual(msg.untilHeadChanges, false)
    }

    func testHoldSendsADateOnlyWhenOneIsSet() {
        var d = draft(.hold)
        d.setReason("on purpose")
        var msg = d.request(requestId: "r", repo: "o/r", number: 1, calendar: calendar, now: now)
        XCTAssertEqual(msg.op, .hold)
        XCTAssertNil(msg.until)
        XCTAssertNil(msg.untilHeadChanges)
        d.hasUntil = true
        d.until = calendar.date(byAdding: .day, value: 10, to: now)!
        msg = d.request(requestId: "r", repo: "o/r", number: 1, calendar: calendar, now: now)
        XCTAssertEqual(msg.until, "2026-12-25")
    }

    func testTheNoteIsTrimmedWhenSent() {
        var d = draft(.hold)
        d.setReason("  padded  ")
        XCTAssertEqual(d.request(requestId: "r", repo: "o/r", number: 1, calendar: calendar, now: now).reason, "padded")
    }
}
