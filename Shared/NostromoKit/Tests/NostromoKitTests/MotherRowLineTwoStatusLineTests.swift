// NostromoKit — MotherRowLineTwoStatusLineTests.swift
//
// Mother's `status_line` on line two of a condensed Mother job row.
//
//   origin · repo · state fact · cost                         ⚑ badges   [notified slot]
//
// The contract:
//   - a job that is not finished (anything but succeeded, failed, cancelled) shows Mother's line as its
//     state fact, in place of the progress fact (running), the wait text (queued, ready) and the bare
//     state word (awaiting without a question, an unknown state);
//   - an awaiting job that has a question keeps the question: it is the ask, the line is only why it waits;
//   - a finished job keeps its PR or failure fact (Mother's line for it is only the state word);
//   - no line, an empty or blank one, or one that is only control characters changes nothing;
//   - the line is cleaned (one line, no control or invisible scalars) and capped at 80 characters;
//   - it is a single line at every width: `compose` truncates it, it never wraps, and it never changes
//     the origin;
//   - VoiceOver speaks it, including for a running row that already speaks its progress.
//
// Widths are exact because `measure` is injected: a fake that charges 6 pt per character.

import XCTest
@testable import NostromoKit

final class MotherRowLineTwoStatusLineTests: XCTestCase {

    // MARK: - Helpers

    private let measure: (String) -> CGFloat = { CGFloat($0.count) * 6 }
    private let widths: [CGFloat] = [220, 259, 260, 339, 340, 600]

    private let running = "running: gate swift-ci (attempt 1/2), 14 min"
    private let held = "held: cost cap since 14:02"

    private var you: MotherOriginDisplay {
        MotherOriginDisplay.make(
            annotation: MotherJobAnnotation(origin: MotherOriginView(
                kind: .you, focusTag: nil, nameSnapshot: nil, focusName: nil)),
            currentName: { _ in nil })
    }

    private func model(
        state: String,
        title: String = "Fix the login flow",
        repo: String? = "nostromo",
        question: String? = nil,
        progressLine: String? = nil,
        progressAccessibility: String? = nil,
        badges: [String] = [],
        prNumber: Int? = nil,
        prMerged: Bool = false,
        failureReason: String? = nil,
        cost: String? = nil,
        waitText: String? = nil,
        statusLine: String? = nil
    ) -> MotherJobRowModel {
        MotherJobRowModel(
            id: "job-1", state: state, title: title, repo: repo, question: question,
            progressLine: progressLine, attentionBadges: badges, progressAccessibility: progressAccessibility,
            showsProgressLine: true,
            origin: you, prNumber: prNumber, prMerged: prMerged,
            failureReason: failureReason, cost: cost, waitText: waitText, statusLine: statusLine)
    }

    private func fact(_ m: MotherJobRowModel) -> String { MotherRowLineTwo.stateFact(for: m) }

    private func compose(_ m: MotherJobRowModel, _ width: CGFloat) -> MotherRowLineTwo {
        MotherRowLineTwo.compose(model: m, availableWidth: width, measure: measure)
    }

    // MARK: - The line is the fact for a job that is not finished

    func testARunningRowShowsTheLineInsteadOfItsProgress() {
        let m = model(state: "running", progressLine: "≈60% · gates 2/3 · ETA ~5-15 min", statusLine: running)
        XCTAssertEqual(fact(m), running)
        XCTAssertEqual(compose(m, 600).stateFact, running)
    }

    func testAQueuedAndAReadyRowShowTheLineInsteadOfTheWaitText() {
        for state in ["queued", "ready"] {
            let m = model(state: state, waitText: "Waiting: next to start", statusLine: held)
            XCTAssertEqual(fact(m), held, state)
        }
    }

    func testAnAwaitingRowWithoutAQuestionShowsTheLineInsteadOfTheWordAwaiting() {
        XCTAssertEqual(fact(model(state: "awaiting", statusLine: held)), held)
    }

    func testAnAwaitingRowWhoseQuestionIsBlankIsNotAnAskSoItShowsTheLine() {
        XCTAssertEqual(fact(model(state: "awaiting", question: "  \n ", statusLine: held)), held)
        XCTAssertEqual(fact(model(state: "awaiting", question: "", statusLine: held)), held)
    }

    func testAStateThisBuildDoesNotKnowShowsTheLineToo() {
        XCTAssertEqual(fact(model(state: "paused", statusLine: held)), held)
        XCTAssertEqual(fact(model(state: "draining", statusLine: "drained: supervisor released")),
                       "drained: supervisor released")
    }

    // MARK: - What the line never replaces

    func testAnAwaitingRowWithAQuestionKeepsTheQuestion() {
        let m = model(state: "awaiting", question: "Which branch?", statusLine: held)
        XCTAssertEqual(fact(m), "Which branch?")
        XCTAssertEqual(compose(m, 600).stateFact, "Which branch?")
    }

    func testFinishedJobsKeepTheirPullRequestOrFailureFact() {
        XCTAssertEqual(fact(model(state: "succeeded", prNumber: 907, statusLine: "succeeded")), "PR #907")
        XCTAssertEqual(fact(model(state: "succeeded", prNumber: 907, prMerged: true, statusLine: "succeeded")),
                       "PR #907 merged")
        XCTAssertEqual(fact(model(state: "failed", failureReason: "tests red", statusLine: "failed")),
                       "failed: tests red")
        XCTAssertEqual(fact(model(state: "cancelled", statusLine: "cancelled: by you")), "cancelled")
        // Even a line that says more than the state word does not replace a finished job's fact.
        XCTAssertEqual(fact(model(state: "succeeded", prNumber: 12, statusLine: "succeeded: pr opened")), "PR #12")
        XCTAssertEqual(fact(model(state: "succeeded", statusLine: "pr opened")), "succeeded")
    }

    func testWithoutALineEveryStateKeepsTodaysFact() {
        let cases: [(MotherJobRowModel, String)] = [
            (model(state: "running", progressLine: "≈60% · gates 2/3 · ETA ~5-15 min"), "≈60% · gates 2/3"),
            (model(state: "running"), "running"),
            (model(state: "queued", waitText: "Waiting: next to start"), "Waiting: next to start"),
            (model(state: "ready", waitText: "Waiting: next to start"), "Waiting: next to start"),
            (model(state: "queued"), "queued"),
            (model(state: "awaiting", question: "Which branch?"), "Which branch?"),
            (model(state: "awaiting"), "awaiting"),
            (model(state: "succeeded", prNumber: 907), "PR #907"),
            (model(state: "failed", failureReason: "tests red"), "failed: tests red"),
            (model(state: "cancelled"), "cancelled"),
            (model(state: "paused"), "paused"),
        ]
        for (m, expected) in cases {
            XCTAssertEqual(fact(m), expected, "\(m.state) with no line")
        }
    }

    // MARK: - A line that says nothing changes nothing

    func testABlankOrEmptyOrInvisibleLineIsNoLine() {
        let nothing: [String] = ["", " ", "  \t \n\r\n ", "\u{0007}", "\u{200B}\u{202E}\u{0007}"]
        for line in nothing {
            let m = model(state: "running", progressLine: "≈60% · gates 2/3 · ETA ~5-15 min", statusLine: line)
            XCTAssertEqual(fact(m), "≈60% · gates 2/3", "line \(line.debugDescription) on a running row")
            let w = model(state: "queued", waitText: "Waiting: next to start", statusLine: line)
            XCTAssertEqual(fact(w), "Waiting: next to start", "line \(line.debugDescription) on a queued row")
        }
    }

    func testANilLineIsTheSameAsAnAbsentOne() {
        let withNil = model(state: "queued", waitText: "Waiting: next to start", statusLine: nil)
        let without = MotherJobRowModel(id: "job-1", state: "queued", title: "Fix the login flow", repo: "nostromo",
                                        showsProgressLine: true, origin: you, waitText: "Waiting: next to start")
        XCTAssertEqual(fact(withNil), fact(without))
        XCTAssertEqual(compose(withNil, 340), compose(without, 340))
        XCTAssertEqual(MotherRowLineTwo.accessibilityLabel(model: withNil),
                       MotherRowLineTwo.accessibilityLabel(model: without))
    }

    // MARK: - Cleaned and capped

    func testALineWithBreaksAndControlCharactersBecomesOneCleanLine() {
        let m = model(state: "running", statusLine: "running: gate a\r\n  gate b\tgate c\u{0007}\u{202E}\u{200B}")
        let shown = fact(m)
        XCTAssertFalse(shown.contains("\n") || shown.contains("\r") || shown.contains("\t"), shown)
        XCTAssertFalse(shown.unicodeScalars.contains(where: HostileContent.isForbiddenOnARow), shown)
        XCTAssertTrue(shown.hasPrefix("running: gate a"), shown)
        XCTAssertTrue(shown.contains("gate b"), shown)
        XCTAssertTrue(shown.contains("gate c"), shown)
    }

    func testAHostileLineNeverPutsAForbiddenScalarOnTheRow() {
        for hostile in HostileContent.all {
            for state in ["running", "queued", "awaiting"] {
                let m = model(state: state, statusLine: hostile)
                let shown = fact(m)
                XCTAssertFalse(shown.isEmpty, "\(state)")
                XCTAssertLessThanOrEqual(shown.count, MotherRowLineTwo.statusLineCap, "\(state)")
                XCTAssertFalse(shown.unicodeScalars.contains(where: HostileContent.isForbiddenOnARow),
                               "a forbidden scalar reached the fact for: \(hostile.prefix(30))")
            }
        }
    }

    func testALongLineIsCappedAt80CharactersEndingInAnEllipsis() {
        XCTAssertEqual(MotherRowLineTwo.statusLineCap, 80)
        let long = String(repeating: "x", count: 200)
        let shown = fact(model(state: "running", statusLine: long))
        XCTAssertEqual(shown, String(repeating: "x", count: 79) + "…")
        XCTAssertEqual(shown.count, 80)
    }

    func testALineOfExactlyTheCapIsKeptWholeAndOneOverIsCut() {
        let exact = String(repeating: "y", count: 80)
        XCTAssertEqual(fact(model(state: "queued", statusLine: exact)), exact)
        let over = String(repeating: "y", count: 81)
        XCTAssertEqual(fact(model(state: "queued", statusLine: over)), String(repeating: "y", count: 79) + "…")
    }

    func testTheLineIsNotCutAtTheOldFortyCharacterFactCap() {
        // The 40-character cap is for a question, a failure reason and a wait text. Mother's line has its own.
        XCTAssertGreaterThan(running.count, MotherRowLineTwo.factCap, "the fixture line is longer than 40")
        XCTAssertEqual(fact(model(state: "running", statusLine: running)), running)
    }

    // MARK: - One line at every width

    func testTheLineIsOneLineAtEveryWidthAndItIsTruncatedNotWrapped() {
        for state in ["running", "queued", "ready", "awaiting"] {
            let m = model(state: state, badges: ["Stalled"], cost: "$2.14", statusLine: running)
            for w in widths {
                let shown = compose(m, w).stateFact
                XCTAssertFalse(shown.isEmpty, "\(state) @\(w)")
                XCTAssertFalse(shown.contains("\n") || shown.contains("\r"), "\(state) @\(w)")
                if shown != running {
                    XCTAssertTrue(shown.hasSuffix("…"), "\(state) @\(w): a cut line ends in an ellipsis: \(shown)")
                    XCTAssertTrue(running.hasPrefix(String(shown.dropLast())),
                                  "\(state) @\(w): what is left is the start of the line: \(shown)")
                }
            }
        }
    }

    func testTheLineIsShownWholeWhenThereIsRoom() {
        let m = model(state: "running", statusLine: running)
        XCTAssertEqual(compose(m, 600).stateFact, running)
    }

    func testTheLineNeverChangesTheOrigin() {
        for state in ["running", "queued", "ready", "awaiting"] {
            let plain = model(state: state, badges: ["Stalled"], cost: "$2.14")
            let withLine = model(state: state, badges: ["Stalled"], cost: "$2.14", statusLine: running)
            for w in widths {
                XCTAssertEqual(compose(withLine, w).origin, compose(plain, w).origin, "\(state) @\(w)")
                XCTAssertEqual(compose(withLine, w).origin, "You", "\(state) @\(w)")
            }
        }
    }

    func testTheOriginAndTheLineAreNonEmptyAtEveryWidthEvenForAHugeLine() {
        let m = model(state: "running", badges: ["Needs decision", "Stalled"],
                      statusLine: String(repeating: "L", count: 500))
        for w in widths {
            let line = compose(m, w)
            XCTAssertFalse(line.origin.isEmpty, "@\(w)")
            XCTAssertFalse(line.stateFact.isEmpty, "@\(w)")
        }
    }

    // MARK: - VoiceOver

    func testTheSpokenLabelSpeaksTheLineAsTheFact() {
        let m = model(state: "queued", title: "Fix login", waitText: "Waiting: next to start", statusLine: held)
        XCTAssertEqual(MotherRowLineTwo.accessibilityLabel(model: m),
                       "Queued. Fix login. From You. nostromo. held: cost cap since 14:02.")
    }

    func testARunningRowThatSpeaksItsProgressStillSpeaksTheLine() {
        let m = model(state: "running", title: "T", progressLine: "≈60% · gates 2/3 · ETA ~5-15 min",
                      progressAccessibility: "about 60 percent, gates 2 of 3, ETA 5 to 15 minutes",
                      statusLine: running)
        let label = MotherRowLineTwo.accessibilityLabel(model: m)
        XCTAssertTrue(label.contains(running), label)
        XCTAssertTrue(label.contains("about 60 percent, gates 2 of 3, ETA 5 to 15 minutes"),
                      "the progress is still spoken: \(label)")
        XCTAssertFalse(label.contains("≈"), label)
        let lineAt = label.range(of: running)?.lowerBound
        let progressAt = label.range(of: "about 60 percent")?.lowerBound
        XCTAssertNotNil(lineAt)
        XCTAssertNotNil(progressAt)
        if let lineAt, let progressAt { XCTAssertLessThan(lineAt, progressAt, "the line first, then the progress") }
    }

    func testARunningRowWithoutALineSpeaksOnlyItsProgressAsBefore() {
        let m = model(state: "running", title: "T", progressLine: "≈60% · gates 2/3 · ETA ~5-15 min",
                      progressAccessibility: "about 60 percent, gates 2 of 3, ETA 5 to 15 minutes")
        XCTAssertEqual(MotherRowLineTwo.accessibilityLabel(model: m),
                       "Running. T. From You. nostromo. about 60 percent, gates 2 of 3, ETA 5 to 15 minutes.")
    }

    func testTheSpokenLabelOfAnAwaitingRowWithAQuestionIsTheQuestionNotTheLine() {
        let m = model(state: "awaiting", title: "T", question: "Which branch?", statusLine: held)
        let label = MotherRowLineTwo.accessibilityLabel(model: m)
        XCTAssertTrue(label.contains("Which branch?"), label)
        XCTAssertFalse(label.contains("cost cap"), label)
    }

    func testTheSpokenLabelOfAFinishedJobIsUnchangedByTheLine() {
        let withLine = model(state: "succeeded", title: "Ship it", prNumber: 907, prMerged: true, statusLine: "succeeded")
        XCTAssertEqual(MotherRowLineTwo.accessibilityLabel(model: withLine),
                       "Succeeded. Ship it. From You. nostromo. PR #907 merged.")
    }

    func testTheSpokenLabelIsCappedAndSanitisedForAHostileLine() {
        let m = model(state: "queued", title: "T", statusLine: HostileContent.kitchenSink)
        let label = MotherRowLineTwo.accessibilityLabel(model: m)
        XCTAssertFalse(label.unicodeScalars.contains(where: HostileContent.isForbiddenOnARow))
        let long = model(state: "queued", title: "T", statusLine: String(repeating: "z", count: 300))
        XCTAssertFalse(MotherRowLineTwo.accessibilityLabel(model: long).contains(String(repeating: "z", count: 81)))
    }

    func testTheSpokenLabelDoesNotDependOnTheWidth() {
        // Built from the model alone: a narrow column that truncates the line on screen does not shorten what
        // is spoken.
        let m = model(state: "running", title: "T", statusLine: running)
        XCTAssertTrue(compose(m, 220).stateFact.hasSuffix("…"), "precondition: the line is cut on screen")
        XCTAssertTrue(MotherRowLineTwo.accessibilityLabel(model: m).contains(running))
    }

    // MARK: - The row model

    func testTheRowModelCarriesTheLineAndDefaultsToNone() {
        XCTAssertNil(MotherJobRowModel(id: "j", state: "queued", title: "t").statusLine)
        XCTAssertEqual(MotherJobRowModel(id: "j", state: "queued", title: "t", statusLine: held).statusLine, held)
    }

    func testTwoModelsDifferingOnlyInTheLineAreNotEqual() {
        XCTAssertNotEqual(MotherJobRowModel(id: "j", state: "queued", title: "t", statusLine: held),
                          MotherJobRowModel(id: "j", state: "queued", title: "t"))
        XCTAssertEqual(MotherJobRowModel(id: "j", state: "queued", title: "t", statusLine: held),
                       MotherJobRowModel(id: "j", state: "queued", title: "t", statusLine: held))
    }
}
