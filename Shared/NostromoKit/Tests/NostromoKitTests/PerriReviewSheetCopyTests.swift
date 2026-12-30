// NostromoKit — PerriReviewSheetCopyTests.swift
//
// What the review sheet says when it has no text to show: where to read it instead, or why there is nothing.

import XCTest
@testable import NostromoKit

final class PerriReviewSheetCopyTests: XCTestCase {

    func testAWithheldReviewSaysWhyAndWhereToReadIt() {
        let cases: [(PerriDeviceReviewWithheld, String)] = [
            (.protected, "Details on studio"),
            (.secret, "Contains something that looks like a secret: read it on studio"),
            (.tooLong, "Too long to read here: read it on studio"),
            (.notOpen, "This decision is no longer open"),
            (.perriOff, "Perri from devices is off on studio"),
            (.notAccepted, "Read it on studio"),
            (.unknown, "Read it on studio"),
        ]
        for (why, words) in cases {
            XCTAssertEqual(ActCopy.perriReviewWithheld(why, host: "studio"), words, "\(why)")
        }
    }

    func testTheSheetsOtherWords() {
        XCTAssertEqual(ActCopy.perriReviewUnavailable(host: "studio"), "No answer from studio")
        XCTAssertEqual(ActCopy.perriReviewLoading, "Loading the review…")
        XCTAssertEqual(ActCopy.perriReviewTitle, "Perri's review")
    }
}
