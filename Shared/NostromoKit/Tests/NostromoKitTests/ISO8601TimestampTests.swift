// NostromoKit tests — ISO8601TimestampTests.swift
//
// `ISO8601Timestamp` replaced a fresh `ISO8601DateFormatter()` built on every parse. The contract is
// that it answers exactly what the old per-call code answered (for valid, invalid and odd inputs),
// whether the answer came from a formatter or from its memo, from one thread or many, before and
// after the memo has been emptied at its bound. Fixed strings and dates only: no wall clock.

import XCTest
@testable import NostromoKit

final class ISO8601TimestampTests: XCTestCase {

    // MARK: - Reference implementations (the old per-call code, one fresh formatter per call)

    /// Fractional first, then basic (the common old shape).
    private func referenceFractionalFirst(_ text: String) -> Date? {
        let fractional = ISO8601DateFormatter()
        fractional.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        if let d = fractional.date(from: text) { return d }
        let basic = ISO8601DateFormatter()
        basic.formatOptions = [.withInternetDateTime]
        return basic.date(from: text)
    }

    /// Basic first, then fractional (PairingWire's old order).
    private func referenceBasicFirst(_ text: String) -> Date? {
        let basic = ISO8601DateFormatter()
        basic.formatOptions = [.withInternetDateTime]
        if let d = basic.date(from: text) { return d }
        let fractional = ISO8601DateFormatter()
        fractional.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return fractional.date(from: text)
    }

    /// Default options first, then fractional (ApprovalsLog and AuthoredPrsHandoffWire's old shape).
    private func referenceDefaultFirst(_ text: String) -> Date? {
        if let d = ISO8601DateFormatter().date(from: text) { return d }
        let fractional = ISO8601DateFormatter()
        fractional.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        return fractional.date(from: text)
    }

    private func referenceFormat(_ date: Date) -> String {
        let f = ISO8601DateFormatter()
        f.formatOptions = [.withInternetDateTime]
        return f.string(from: date)
    }

    // MARK: - Table

    private let validRows: [String] = [
        "2026-05-30T09:30:56Z",
        "2026-05-30T09:30:56.510874Z",
        "2026-05-30T09:30:56.5Z",
        "2026-05-30T09:30:56+00:00",
        "2026-05-30T04:30:56-05:00",
        "2026-05-30T04:30:56.123-05:00",
    ]
    private let invalidRows: [String] = [
        "2026-05-30T09:30:56",
        "2026-05-30",
        "",
        "garbage",
        "2026-13-45T99:99:99Z",
    ]
    /// Whitespace-padded rows. The OS's `ISO8601DateFormatter` decides whether these parse; the point
    /// here is only that the answer is unchanged by `ISO8601Timestamp`, same as the old per-call code.
    private let tolerantRows: [(padded: String, unpadded: String)] = [
        (" 2026-05-30T09:30:56Z", "2026-05-30T09:30:56Z"),
        ("2026-05-30T09:30:56Z ", "2026-05-30T09:30:56Z"),
    ]
    /// Odd-but-plausible shapes. Again the OS decides; we assert parity with the old code, not an answer.
    private let oddRows: [String] = [
        "2026-05-30T04:30:56-0500",
        "2026-05-30t09:30:56z",
    ]
    private var table: [String] { validRows + invalidRows + tolerantRows.map(\.padded) + oddRows }

    // MARK: - Same answers as the old code

    func testParseAgreesWithEveryOldReferenceShapeForEveryRow() {
        for text in table {
            let a = referenceFractionalFirst(text)
            let b = referenceBasicFirst(text)
            let c = referenceDefaultFirst(text)
            XCTAssertEqual(a, b, "reference variants disagree on \(text.debugDescription)")
            XCTAssertEqual(a, c, "reference variants disagree on \(text.debugDescription)")
            XCTAssertEqual(ISO8601Timestamp.parse(text), a, "parse differs from the old code on \(text.debugDescription)")
        }
    }

    func testValidRowsParseAndInvalidRowsDoNot() {
        for text in validRows {
            XCTAssertNotNil(ISO8601Timestamp.parse(text), text)
        }
        for text in invalidRows {
            XCTAssertNil(ISO8601Timestamp.parse(text), text.debugDescription)
        }
    }

    func testWhitespacePaddedAndOddRowsMatchEachOldReferenceShape() {
        for text in tolerantRows.map(\.padded) + oddRows {
            let parsed = ISO8601Timestamp.parse(text)
            XCTAssertEqual(parsed, referenceFractionalFirst(text), text.debugDescription)
            XCTAssertEqual(parsed, referenceBasicFirst(text), text.debugDescription)
            XCTAssertEqual(parsed, referenceDefaultFirst(text), text.debugDescription)
        }
        for row in tolerantRows {
            XCTAssertEqual(ISO8601Timestamp.parse(row.padded), ISO8601Timestamp.parse(row.unpadded), row.padded.debugDescription)
        }
    }

    func testOffsetsAndFractionsMeanWhatTheyDid() {
        let z = ISO8601Timestamp.parse("2026-05-30T09:30:56Z")
        XCTAssertEqual(ISO8601Timestamp.parse("2026-05-30T09:30:56+00:00"), z)
        XCTAssertEqual(ISO8601Timestamp.parse("2026-05-30T04:30:56-05:00"), z)
        let frac = ISO8601Timestamp.parse("2026-05-30T09:30:56.5Z")
        XCTAssertEqual(frac?.timeIntervalSince(z ?? .distantPast) ?? 0, 0.5, accuracy: 0.001)
    }

    func testARepeatParseReturnsTheSameAnswerIncludingARememberedNil() {
        for text in table {
            let first = ISO8601Timestamp.parse(text)
            let second = ISO8601Timestamp.parse(text)
            let third = ISO8601Timestamp.parse(text)
            XCTAssertEqual(first, second, text.debugDescription)
            XCTAssertEqual(first, third, text.debugDescription)
            XCTAssertEqual(first, referenceFractionalFirst(text), text.debugDescription)
        }
    }

    // MARK: - format

    func testFormatWritesWholeSecondUTCLikeTheOldFormatter() {
        let date = Date(timeIntervalSince1970: 1_780_133_456)
        XCTAssertEqual(ISO8601Timestamp.format(date), referenceFormat(date))
        XCTAssertTrue(ISO8601Timestamp.format(date).hasSuffix("Z"))
        XCTAssertFalse(ISO8601Timestamp.format(date).contains("."))
    }

    func testFormatRoundTripsThroughParse() {
        let date = Date(timeIntervalSince1970: 1_780_133_456)
        XCTAssertEqual(ISO8601Timestamp.parse(ISO8601Timestamp.format(date)), date)
    }

    func testFormatDropsTheFractionalPart() {
        let date = Date(timeIntervalSince1970: 1_780_133_456.75)
        XCTAssertEqual(ISO8601Timestamp.format(date), referenceFormat(date))
        XCTAssertEqual(ISO8601Timestamp.parse(ISO8601Timestamp.format(date)), Date(timeIntervalSince1970: 1_780_133_456))
    }

    // MARK: - Cache bound

    private func distinctStrings(count: Int, base: TimeInterval = 1_780_000_000) -> [String] {
        (0..<count).map { referenceFormat(Date(timeIntervalSince1970: base + TimeInterval($0))) }
    }

    func testEveryAnswerStaysCorrectAcrossTheCacheBoundBeingCrossedAndRefilled() {
        let strings = distinctStrings(count: 1_000)
        XCTAssertGreaterThan(strings.count, ISO8601Timestamp.cacheBound, "the test must cross the bound")
        XCTAssertEqual(Set(strings).count, strings.count)

        for pass in 1...3 {
            for text in strings {
                XCTAssertEqual(ISO8601Timestamp.parse(text), referenceFractionalFirst(text), "pass \(pass): \(text)")
            }
        }
        for text in table {
            XCTAssertEqual(ISO8601Timestamp.parse(text), referenceFractionalFirst(text), text.debugDescription)
        }
    }

    func testInvalidStringsPastTheBoundAreStillNilAndValidOnesStillParse() {
        let junk = (0..<1_000).map { "not-a-time-\($0)" }
        for text in junk { XCTAssertNil(ISO8601Timestamp.parse(text), text) }
        for text in junk { XCTAssertNil(ISO8601Timestamp.parse(text), text) }
        for text in validRows { XCTAssertNotNil(ISO8601Timestamp.parse(text), text) }
        for text in invalidRows { XCTAssertNil(ISO8601Timestamp.parse(text), text.debugDescription) }
    }

    // MARK: - Concurrency

    func testConcurrentParsingFromManyThreadsAgreesWithTheReference() {
        let expected: [String: Date?] = Dictionary(uniqueKeysWithValues: table.map { ($0, referenceFractionalFirst($0)) })
        let churn = distinctStrings(count: 700, base: 1_790_000_000)
        let lock = NSLock()
        var mismatches: [String] = []

        DispatchQueue.concurrentPerform(iterations: 8) { worker in
            var local: [String] = []
            for round in 0..<40 {
                for text in table {
                    if ISO8601Timestamp.parse(text) != expected[text]! { local.append("table \(text.debugDescription)") }
                }
                // Distinct strings (a different slice per worker and round) force the memo past its bound.
                for i in stride(from: (worker * 37 + round * 11) % 50, to: churn.count, by: 7) {
                    let text = churn[i]
                    if ISO8601Timestamp.parse(text) == nil { local.append("churn \(text)") }
                }
            }
            lock.lock()
            mismatches.append(contentsOf: local)
            lock.unlock()
        }

        XCTAssertEqual(mismatches, [])
        for text in churn.prefix(50) {
            XCTAssertEqual(ISO8601Timestamp.parse(text), referenceFractionalFirst(text), text)
        }
    }
}
