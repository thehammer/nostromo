// NostromoKit — MissedUpdatesMarksTests.swift
//
// A `gap` marks its topic "updates may have been missed". A later full snapshot of that topic with a higher
// number than the gap covered replaces what was lost, so it clears the mark on its own. One that cannot be
// ordered against the gap (no number, or not past it) does not.

import XCTest
@testable import NostromoKit

final class MissedUpdatesMarksTests: XCTestCase {

    func testAGapMarksItsTopic() {
        var marks = MissedUpdatesMarks()
        marks.noteGap(topic: "mother_jobs", to: 8, reason: .clientSlow)
        XCTAssertEqual(marks.topics, ["mother_jobs"])
    }

    func testADaemonRestartGapMarksNothing() {
        var marks = MissedUpdatesMarks()
        marks.noteGap(topic: "mother_jobs", to: 8, reason: .daemonRestarted)
        XCTAssertTrue(marks.topics.isEmpty)
    }

    func testASnapshotPastTheGapClearsOnlyItsTopic() {
        var marks = MissedUpdatesMarks()
        marks.noteGap(topic: "mother_jobs", to: 8, reason: .clientSlow)
        marks.noteGap(topic: "perri", to: 3, reason: .lagged)
        marks.noteSnapshot(topic: "mother_jobs", seq: 9)
        XCTAssertEqual(marks.topics, ["perri"])
    }

    func testASnapshotAtOrBeforeTheGapLeavesTheMark() {
        var marks = MissedUpdatesMarks()
        marks.noteGap(topic: "mother_jobs", to: 8, reason: .clientSlow)
        marks.noteSnapshot(topic: "mother_jobs", seq: 8)
        marks.noteSnapshot(topic: "mother_jobs", seq: 7)
        XCTAssertEqual(marks.topics, ["mother_jobs"])
    }

    func testASnapshotWithoutANumberLeavesTheMark() {
        var marks = MissedUpdatesMarks()
        marks.noteGap(topic: "mother_jobs", to: 8, reason: .clientSlow)
        marks.noteSnapshot(topic: "mother_jobs", seq: nil)
        XCTAssertEqual(marks.topics, ["mother_jobs"])
    }

    func testTwoGapsKeepTheHigherNumber() {
        var marks = MissedUpdatesMarks()
        marks.noteGap(topic: "mother_jobs", to: 12, reason: .clientSlow)
        marks.noteGap(topic: "mother_jobs", to: 8, reason: .lagged)
        marks.noteSnapshot(topic: "mother_jobs", seq: 10)
        XCTAssertEqual(marks.topics, ["mother_jobs"], "10 is not past the second gap's 12")
        marks.noteSnapshot(topic: "mother_jobs", seq: 13)
        XCTAssertTrue(marks.topics.isEmpty)
    }

    func testASnapshotOfAnUnmarkedTopicChangesNothing() {
        var marks = MissedUpdatesMarks()
        marks.noteGap(topic: "perri", to: 3, reason: .clientSlow)
        marks.noteSnapshot(topic: "mother_jobs", seq: 99)
        XCTAssertEqual(marks.topics, ["perri"])
    }

    func testResetForgetsEveryMark() {
        var marks = MissedUpdatesMarks()
        marks.noteGap(topic: "perri", to: 3, reason: .clientSlow)
        marks.noteGap(topic: "mother_jobs", to: 8, reason: .lagged)
        marks.reset()
        XCTAssertTrue(marks.topics.isEmpty)
    }
}
