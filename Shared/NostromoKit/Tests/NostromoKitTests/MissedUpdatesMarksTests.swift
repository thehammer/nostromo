// NostromoKit — MissedUpdatesMarksTests.swift
//
// Which topics "may have missed updates" (W12). A gap marks its topic; a daemon restart never does; a
// full snapshot of the topic numbered past the gap's `to` makes the list current again and clears the
// mark. A snapshot that is not past the gap (equal, older, or unnumbered) proves nothing.

import XCTest
@testable import NostromoKit

final class MissedUpdatesMarksTests: XCTestCase {

    func testNothingIsMarkedAtFirst() {
        XCTAssertTrue(MissedUpdatesMarks().topics.isEmpty)
    }

    func testAGapMarksItsTopic() {
        var marks = MissedUpdatesMarks()
        marks.noteGap(topic: "mother_jobs", to: 8, reason: .clientSlow)
        XCTAssertEqual(marks.topics, ["mother_jobs"])
    }

    func testEveryReasonButADaemonRestartMarks() {
        for reason in [GapReason.replayWindowExceeded, .clientSlow, .uplinkReconnect, .lagged, .numberJump, .unknown] {
            var marks = MissedUpdatesMarks()
            marks.noteGap(topic: "perri", to: 2, reason: reason)
            XCTAssertEqual(marks.topics, ["perri"], "\(reason)")
        }
    }

    func testADaemonRestartNeverMarks() {
        var marks = MissedUpdatesMarks()
        marks.noteGap(topic: "mother_jobs", to: 0, reason: .daemonRestarted)
        XCTAssertTrue(marks.topics.isEmpty)
    }

    func testADaemonRestartDoesNotClearOrLowerAnExistingMark() {
        var marks = MissedUpdatesMarks()
        marks.noteGap(topic: "mother_jobs", to: 8, reason: .clientSlow)
        marks.noteGap(topic: "mother_jobs", to: 20, reason: .daemonRestarted)
        XCTAssertEqual(marks.topics, ["mother_jobs"])
        marks.noteSnapshot(topic: "mother_jobs", seq: 9)
        XCTAssertTrue(marks.topics.isEmpty, "the restart's gap did not raise the bar")
    }

    func testASnapshotNumberedPastTheGapClearsOnlyThatTopic() {
        var marks = MissedUpdatesMarks()
        marks.noteGap(topic: "mother_jobs", to: 8, reason: .clientSlow)
        marks.noteGap(topic: "perri", to: 3, reason: .clientSlow)
        marks.noteSnapshot(topic: "mother_jobs", seq: 9)
        XCTAssertEqual(marks.topics, ["perri"])
    }

    func testASnapshotNumberedEqualToOrBelowTheGapOrWithNoNumberKeepsTheMark() {
        var marks = MissedUpdatesMarks()
        marks.noteGap(topic: "mother_jobs", to: 8, reason: .clientSlow)
        marks.noteSnapshot(topic: "mother_jobs", seq: 8)
        marks.noteSnapshot(topic: "mother_jobs", seq: 7)
        marks.noteSnapshot(topic: "mother_jobs", seq: 0)
        marks.noteSnapshot(topic: "mother_jobs", seq: nil)
        XCTAssertEqual(marks.topics, ["mother_jobs"])
    }

    func testASnapshotOfAnotherTopicKeepsTheMark() {
        var marks = MissedUpdatesMarks()
        marks.noteGap(topic: "mother_jobs", to: 8, reason: .clientSlow)
        marks.noteSnapshot(topic: "perri", seq: 99)
        XCTAssertEqual(marks.topics, ["mother_jobs"])
    }

    func testTwoGapsKeepTheHighestToSoASnapshotBetweenThemDoesNotClear() {
        var marks = MissedUpdatesMarks()
        marks.noteGap(topic: "mother_jobs", to: 8, reason: .clientSlow)
        marks.noteGap(topic: "mother_jobs", to: 12, reason: .lagged)
        marks.noteGap(topic: "mother_jobs", to: 5, reason: .clientSlow)
        marks.noteSnapshot(topic: "mother_jobs", seq: 10)
        XCTAssertEqual(marks.topics, ["mother_jobs"])
        marks.noteSnapshot(topic: "mother_jobs", seq: 13)
        XCTAssertTrue(marks.topics.isEmpty)
    }

    func testASnapshotWithNoMarkChangesNothing() {
        var marks = MissedUpdatesMarks()
        marks.noteSnapshot(topic: "mother_jobs", seq: 5)
        XCTAssertTrue(marks.topics.isEmpty)
    }

    func testResetForgetsEveryMark() {
        var marks = MissedUpdatesMarks()
        marks.noteGap(topic: "mother_jobs", to: 8, reason: .clientSlow)
        marks.noteGap(topic: "perri", to: 3, reason: .lagged)
        marks.reset()
        XCTAssertTrue(marks.topics.isEmpty)
        marks.noteSnapshot(topic: "mother_jobs", seq: 1)
        XCTAssertTrue(marks.topics.isEmpty)
    }
}
