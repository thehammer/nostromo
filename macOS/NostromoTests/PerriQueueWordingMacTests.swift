import XCTest
import NostromoKit

// The Mac's words for the curated queue's errors and history: every closed code is worded, and no
// string drawn on screen carries a raw wire word (an underscore is the tell).

final class PerriQueueWordingMacTests: XCTestCase {

    private let now = PerriQueueFixtures.now
    private let zone = PerriQueueFixtures.zone

    // MARK: Errors

    func testEveryClosedCodeIsWordedAndNeverShownRaw() {
        for code in PerriQueueErrorWording.knownCodes {
            let message = PerriQueueErrorWording.message(code)
            XCTAssertFalse(message.isEmpty, code)
            XCTAssertFalse(message.contains("_"), "\(code): \(message)")
            XCTAssertFalse(message.contains(code), "\(code): \(message)")
            XCTAssertNotEqual(message, PerriQueueErrorWording.message("a_code_from_the_future"),
                              "\(code) has its own line, not the general one")
        }
    }

    func testTheDaemonsRefusalCodesAreAllNamed() {
        // The codes `PerriQueueActResult` documents, and the two the sharing slice reserves.
        for code in ["invalid_args", "not_found", "no_effect_on_checks", "head_unknown", "not_saved", "perri_off",
                     "not_permitted", "requires_secure_connection", "primary_unreachable", "not_on_this_mac"] {
            XCTAssertTrue(PerriQueueErrorWording.knownCodes.contains(code), code)
        }
    }

    func testThePrimaryIsNamedWhenItCannotBeReached() {
        XCTAssertEqual(PerriQueueErrorWording.message("primary_unreachable", primary: "Studio"), "Couldn't reach Studio. Try again.")
        XCTAssertEqual(PerriQueueErrorWording.message("primary_unreachable"), "Couldn't reach your main Mac. Try again.")
    }

    func testAnUnknownCodeGetsTheGeneralLineNotTheCode() {
        let message = PerriQueueErrorWording.message("brand_new_refusal")
        XCTAssertEqual(message, "Something went wrong. Try again.")
        XCTAssertFalse(message.contains("brand"))
    }

    // MARK: Chips and hidden lines

    func testNoChipOfAnyReasonShowsARawWord() throws {
        for reason in QueueReason.allCases {
            let row = PerriQueueFixtures.row(1, group: "needs_you", chip: reason.rawValue)
            let item = try XCTUnwrap(PerriQueueFixtures.curated(rows: [row]).items.first)
            let text = PerriQueueRowText(item, now: now, zone: zone)
            XCTAssertFalse(text.chip.contains("_"), "\(reason): \(text.chip)")
            XCTAssertFalse(text.spoken.contains("_"), "\(reason): \(text.spoken)")
        }
    }

    func testNoGroupOfAnyRowShowsARawWord() throws {
        for group in QueueGroup.allCases {
            let row = PerriQueueFixtures.row(1, group: group.rawValue, chip: "manual_hold", extra: [
                "set_by": ["kind": "perri", "label": ""], "set_at": "2026-12-13T16:10:00Z", "resurface_on": ["new_head", "until"],
                "until": "2026-12-22T00:00:00Z", "reason": "a note"])
            let item = try XCTUnwrap(PerriQueueFixtures.curated(rows: [row]).items.first)
            let text = PerriQueueRowText(item, now: now, zone: zone)
            for string in [text.chip, text.hiddenLine ?? "", text.spoken, text.section.title] {
                XCTAssertFalse(string.contains("_"), "\(group): \(string)")
            }
        }
    }

    // MARK: History

    private func entry(_ json: [String: Any]) throws -> PerriQueueHistoryEntry {
        var object: [String: Any] = ["repo": "example-org/app", "number": 102, "ts": "2026-12-15T09:10:00Z"]
        for (k, v) in json { object[k] = v }
        return try JSONDecoder().decode(PerriQueueHistoryEntry.self, from: JSONSerialization.data(withJSONObject: object))
    }

    func testHeldByPerriReadsAsTheSpecExample() throws {
        let held = try entry(["event": "set", "state": "held", "reason": "Waiting on the vendor fix",
                              "set_by": ["kind": "perri", "label": "perri"], "ts": "2026-12-14T21:10:00Z"])
        XCTAssertEqual(PerriQueueHistoryWording.line(held, now: now, zone: zone),
                       "Held by Perri · Mon 3:10 pm · Waiting on the vendor fix")
    }

    func testACameBackEntryNamesTheCause() throws {
        let back = try entry(["event": "resurfaced", "cause": "rerequested"])
        XCTAssertEqual(PerriQueueHistoryWording.line(back, now: now, zone: zone), "Came back: review requested again · Tue 3:10 am")
    }

    func testEveryEventAndCauseIsWordedWithoutARawWord() throws {
        for event in PerriAuditEvent.allCases {
            for cause in PerriAuditCause.allCases {
                for state in ManualState.allCases {
                    let line = PerriQueueHistoryWording.line(
                        try entry(["event": event.rawValue, "cause": cause.rawValue, "state": state.rawValue,
                                   "set_by": ["kind": "operator", "label": "Test Mac"], "count": 3]),
                        now: now, zone: zone)
                    XCTAssertFalse(line.contains("_"), "\(event)/\(cause)/\(state): \(line)")
                    XCTAssertFalse(line.isEmpty)
                }
            }
        }
    }

    func testAnOlderEntryShowsTheDayAndMonthInTheMacsZone() throws {
        let old = try entry(["event": "set", "state": "ignored", "set_by": ["kind": "operator", "label": ""], "ts": "2026-12-01T21:00:00Z"])
        XCTAssertEqual(PerriQueueHistoryWording.line(old, now: now, zone: zone), "Ignored by you · 1 Dec 3:00 pm")
        let utc = PerriQueueHistoryWording.line(old, now: now, zone: TimeZone(identifier: "UTC")!)
        XCTAssertEqual(utc, "Ignored by you · 1 Dec 9:00 pm", "the zone is the caller's")
    }
}
