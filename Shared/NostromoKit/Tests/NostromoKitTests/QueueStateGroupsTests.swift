// NostromoKit — QueueStateGroupsTests.swift
//
// The phone's queue grouped by state the way the Mac's Mother pane does: a fixed group order with
// "Needs you" first, one group per state, newest first inside a group by `startedAt ?? createdAt`,
// finished jobs never dropped, and a presentation (label + symbol + colour role + status line) for
// every row so colour is never the only signal.

import XCTest
@testable import NostromoKit

final class QueueStateGroupsTests: XCTestCase {

    // MARK: Helpers

    private func job(_ id: String, state: String = "running", title: String = "A title",
                     question: String? = nil, createdAt: String? = nil, startedAt: String? = nil,
                     finishedAt: String? = nil, pausedReason: String? = nil, activity: String? = nil,
                     statusLine: String? = nil, statusFacts: [String] = []) -> MotherJob {
        MotherJob(id: id, state: state, title: title, createdAt: createdAt, startedAt: startedAt,
                  finishedAt: finishedAt, question: question, crew: MotherCrewState(activity: activity),
                  pausedReason: pausedReason, statusLine: statusLine)
    }

    private func session(_ tag: String, state: SessionState = .idle) -> SessionInfo {
        SessionInfo(tag: tag, agentName: "cody", viewName: "view", sessionId: nil, alive: true,
                    remoteControl: false, state: state, stopReason: nil, mcpBridgeConnected: nil)
    }

    private func merged(primaryJobs: [MotherJob] = [], primarySessions: [SessionInfo] = [],
                        hostedJobs: [String: [MotherJob]] = [:], hostedSessions: [String: [SessionInfo]] = [:],
                        hostedDecisions: [String: [HostedDecision]] = [:],
                        approvalCounts: [String: [String: Int]] = [:],
                        egress: [String: HostEgress] = [:]) -> [MergedQueueRow] {
        MergedQueue.rows(primaryJobs: primaryJobs, primarySessions: primarySessions, hostedJobs: hostedJobs,
                         hostedSessions: hostedSessions, egress: egress, primaryName: "Sendai",
                         hostedDecisions: hostedDecisions, approvalCounts: approvalCounts)
    }

    /// A job row built directly, for states the merge cannot produce un-flagged (any `awaiting` job is
    /// "needs you" once merged) and for exact control of `listDate` and the carried job.
    private func jobRow(_ id: String, state: String?, needsYou: Bool = false, listDate: Date? = nil,
                        job: MotherJob? = nil, footnote: String? = nil) -> MergedQueueRow {
        MergedQueueRow(id: "|job|\(id)", kind: .job, host: nil, hostBadge: nil, isMetadataOnly: false,
                       needsYou: needsYou, text: id, recency: nil, job: job, session: nil, footnote: footnote,
                       isLastKnown: false, lastKnownLabel: nil, jobState: state, listDate: listDate)
    }

    private func at(_ seconds: TimeInterval) -> Date { Date(timeIntervalSince1970: 1_700_000_000 + seconds) }

    private let allStates = ["awaiting", "running", "queued", "ready", "failed", "succeeded", "cancelled"]

    // MARK: - Grouping by state

    /// Mutation: map any state to the wrong group, or drop one from `stateOrder` (e.g. 'cancelled') -> fails.
    func testEveryJobStateLandsInItsOwnGroup() {
        let expected: [String: QueueGroupID] = [
            "awaiting": .awaiting, "running": .running, "queued": .queued, "ready": .ready,
            "failed": .failed, "succeeded": .succeeded, "cancelled": .cancelled,
        ]
        for state in allStates {
            XCTAssertEqual(QueueStateGroups.group(for: jobRow("j", state: state)), expected[state], state)
        }
        // And through the real merge (awaiting is "needs you" there, so it is covered above).
        for state in allStates where state != "awaiting" {
            let rows = merged(primaryJobs: [job("j-\(state)", state: state)])
            let groups = QueueStateGroups.groups(from: rows)
            XCTAssertEqual(groups.map(\.kind), [expected[state]!], state)
        }
    }

    /// Mutation: route an unknown state to its own raw-string group, crash, or drop it -> fails.
    func testAnUnknownOrFutureStateGoesToOther() {
        for state in ["paused", "archived", "", "RUNNING"] {
            XCTAssertEqual(QueueStateGroups.group(for: jobRow("j", state: state)), .other, "state \(state)")
        }
        XCTAssertEqual(QueueStateGroups.group(for: jobRow("j", state: nil)), .other)
    }

    /// Mutation: a state that is a `QueueGroupID` raw value but not a job state (e.g. 'sessions',
    /// 'needsYou', 'other') is accepted as a group -> fails.
    func testAJobStateNamedLikeANonJobGroupStaysInOther() {
        for state in ["sessions", "needsYou", "other"] {
            XCTAssertEqual(QueueStateGroups.group(for: jobRow("j", state: state)), .other, state)
        }
    }

    /// Mutation: two different unknown states each get a group, or Other is lost -> fails.
    func testAllUnknownStatesShareOneOtherGroup() {
        let rows = [jobRow("a", state: "paused"), jobRow("b", state: "weird")]
        let groups = QueueStateGroups.groups(from: rows)
        XCTAssertEqual(groups.map(\.kind), [.other])
        XCTAssertEqual(Set(groups[0].rows.map(\.id)), ["|job|a", "|job|b"])
    }

    /// Mutation: put sessions in a job-state group or `.other` -> fails.
    func testSessionsGoToTheSessionsGroup() {
        let rows = merged(primarySessions: [session("s1"), session("s2", state: .midTurn)])
        let groups = QueueStateGroups.groups(from: rows)
        XCTAssertEqual(groups.map(\.kind), [.sessions])
        XCTAssertEqual(groups[0].count, 2)
    }

    /// Mutation: leave satellite decisions/approvals out of "Needs you" -> fails.
    func testSatelliteDecisionsAndApprovalsAreNeedsYou() {
        let rows = merged(
            hostedDecisions: ["kobe": [HostedDecision(host: "kobe", tag: "t", requestId: "r1", prompt: "Ship it?")]],
            approvalCounts: ["kobe": ["cody-1": 2]],
            egress: ["kobe": .personal]
        )
        XCTAssertEqual(Set(rows.map(\.kind)), [.decision, .approval])
        for row in rows { XCTAssertEqual(QueueStateGroups.group(for: row), .needsYou) }
        let groups = QueueStateGroups.groups(from: rows)
        XCTAssertEqual(groups.map(\.kind), [.needsYou])
        XCTAssertEqual(groups[0].count, 2)
    }

    /// Mutation: group an awaiting job by its state instead of "needs you" -> fails.
    func testAnAwaitingJobWithAQuestionIsNeedsYou() {
        let rows = merged(primaryJobs: [job("j", state: "awaiting", question: "Which branch?", pausedReason: "user")])
        XCTAssertEqual(rows.count, 1)
        XCTAssertEqual(QueueStateGroups.group(for: rows[0]), .needsYou)
        XCTAssertEqual(QueueStateGroups.groups(from: rows).map(\.kind), [.needsYou])
        XCTAssertEqual(QueueStateGroups.presentation(for: rows[0]).stateLabel, "Needs you")
    }

    /// Mutation: check the job state before `needsYou` (a flagged running job escapes "Needs you") -> fails.
    func testAnyRowFlaggedNeedsYouWinsOverItsState() {
        XCTAssertEqual(QueueStateGroups.group(for: jobRow("j", state: "running", needsYou: true)), .needsYou)
        XCTAssertEqual(QueueStateGroups.group(for: jobRow("j", state: "weird", needsYou: true)), .needsYou)
    }

    /// Mutation: group a work host's metadata-only job by anything but its state (e.g. by `job`, which
    /// is nil) -> fails; or lose the row.
    func testWorkHostMetadataOnlyRowsStillGroupByState() {
        let rows = merged(hostedJobs: ["kobe": [
            job("a1b2c3d4", state: "running"), job("b1b2c3d4", state: "failed"),
            job("c1b2c3d4", state: "succeeded"), job("d1b2c3d4", state: "mystery"),
        ]], egress: ["kobe": .work])
        XCTAssertTrue(rows.allSatisfy { $0.isMetadataOnly && $0.job == nil })
        let groups = QueueStateGroups.groups(from: rows)
        XCTAssertEqual(groups.map(\.kind), [.running, .failed, .succeeded, .other])
    }

    /// Mutation: build a work host's status line from title/question, from `row.jobState`, or a literal
    /// like "Working on it" -> the nil status-line / fixed-label assertions fail (and a SECRET marker leaks).
    func testWorkHostPresentationNeverContainsTitleOrQuestion() {
        let secrets = ["SECRET-TITLE", "SECRET-QUESTION"]
        let fixedLabels: Set<String> = ["Needs you", "Running", "Held", "Queued", "Ready", "Failed", "Done",
                                        "Cancelled", "Unknown state"]
        var jobs = allStates.map { job("a1b2c3d\($0.count)-\($0)", state: $0, title: "SECRET-TITLE",
                                       question: "SECRET-QUESTION", pausedReason: "user") }
        jobs.append(job("zz", state: "mystery", title: "SECRET-TITLE", question: "SECRET-QUESTION"))
        let rows = merged(hostedJobs: ["kobe": jobs], egress: ["kobe": .work])
        XCTAssertEqual(rows.count, jobs.count)
        for row in rows {
            XCTAssertNil(row.job)
            let p = QueueStateGroups.presentation(for: row)
            // Nothing is invented: no status line at all, and only a fixed state label.
            XCTAssertNil(p.statusLine, "a metadata-only row has no second line (\(row.jobState ?? "?"))")
            XCTAssertTrue(fixedLabels.contains(p.stateLabel), "label \(p.stateLabel) is not a fixed state label")
            for secret in secrets {
                XCTAssertFalse((p.statusLine ?? "").contains(secret))
                XCTAssertFalse(p.stateLabel.contains(secret))
                XCTAssertFalse(row.text.contains(secret))
            }
        }
    }

    // MARK: - Group set and order

    /// Mutation: omit a group from `groupOrder`, reorder it, or move Needs you off the front -> fails.
    func testGroupOrderIsFixedWithNeedsYouFirstAndCoversEveryGroup() {
        XCTAssertEqual(QueueStateGroups.groupOrder.first, .needsYou)
        XCTAssertEqual(Set(QueueStateGroups.groupOrder), Set(QueueGroupID.allCases))
        XCTAssertEqual(QueueStateGroups.groupOrder.count, QueueGroupID.allCases.count, "no duplicates")
        XCTAssertEqual(QueueStateGroups.groupOrder.last, .other)
        // The job-state groups keep the Mac's relative order.
        let jobGroups = QueueStateGroups.groupOrder.filter { QueueStateGroups.stateOrder.contains($0.rawValue) }
        XCTAssertEqual(jobGroups.map(\.rawValue), QueueStateGroups.stateOrder)
    }

    /// Mutation: emit groups in input/dictionary order instead of `groupOrder`; keep empty groups -> fails.
    func testGroupsComeOutInGroupOrderAndEmptyGroupsAreOmitted() {
        var rows: [MergedQueueRow] = allStates.map { jobRow("j-\($0)", state: $0) }
        rows.append(jobRow("j-other", state: "weird"))
        rows.append(jobRow("j-needs", state: "running", needsYou: true))
        rows.append(MergedQueueRow(id: "|session|s", kind: .session, host: nil, hostBadge: nil,
                                   isMetadataOnly: false, needsYou: false, text: "s", recency: nil, job: nil,
                                   session: session("s"), footnote: nil, isLastKnown: false, lastKnownLabel: nil))
        let groups = QueueStateGroups.groups(from: Array(rows.reversed()))
        XCTAssertEqual(groups.map(\.kind), QueueStateGroups.groupOrder, "every group present, in order")
        XCTAssertTrue(groups.allSatisfy { $0.count == 1 })

        // Only some present: the others are omitted, order preserved.
        let some = QueueStateGroups.groups(from: [jobRow("f", state: "failed"), jobRow("r", state: "running")])
        XCTAssertEqual(some.map(\.kind), [.running, .failed])
        XCTAssertTrue(QueueStateGroups.groups(from: []).isEmpty)
    }

    /// Mutation: a group's `count` or `id` stops reflecting its rows/kind -> fails.
    func testAGroupReportsItsCountAndAStableId() {
        let groups = QueueStateGroups.groups(from: [jobRow("a", state: "queued"), jobRow("b", state: "queued")])
        XCTAssertEqual(groups.count, 1)
        XCTAssertEqual(groups[0].count, 2)
        XCTAssertEqual(groups[0].id, "queued")
        XCTAssertFalse(groups[0].title.isEmpty)
    }

    // MARK: - Order within a group

    /// Mutation: sort oldest first -> fails.
    func testWithinAGroupNewestStartedComesFirst() {
        let rows = [jobRow("old", state: "queued", listDate: at(0)),
                    jobRow("new", state: "queued", listDate: at(200)),
                    jobRow("mid", state: "queued", listDate: at(100))]
        XCTAssertEqual(QueueStateGroups.groups(from: rows)[0].rows.map(\.text), ["new", "mid", "old"])
    }

    /// Mutation: order by `finishedAt` (or by the merge's `recency`, which prefers it) instead of
    /// `startedAt ?? createdAt` -> fails.
    func testOrderUsesStartedAtNotFinishedAt() {
        let rows = merged(primaryJobs: [
            job("started-early-finished-last", state: "succeeded", createdAt: "2026-11-25T08:00:00Z",
                startedAt: "2026-11-25T09:00:00Z", finishedAt: "2026-11-25T18:00:00Z"),
            job("started-late-finished-first", state: "succeeded", createdAt: "2026-11-25T08:00:00Z",
                startedAt: "2026-11-25T11:00:00Z", finishedAt: "2026-11-25T11:30:00Z"),
        ])
        let group = QueueStateGroups.groups(from: rows)[0]
        XCTAssertEqual(group.rows.map { $0.job?.id }, ["started-late-finished-first", "started-early-finished-last"])
    }

    /// Mutation: use `createdAt` even when `startedAt` exists, or ignore `createdAt` as the fallback -> fails.
    func testOrderFallsBackToCreatedAtWhenNotStartedAndPrefersStartedAtWhenPresent() {
        let rows = merged(primaryJobs: [
            job("created-late-never-started", state: "queued", createdAt: "2026-11-25T12:00:00Z"),
            job("created-early-started-mid", state: "queued", createdAt: "2026-11-25T07:00:00Z",
                startedAt: "2026-11-25T10:00:00Z"),
            job("created-mid-no-start", state: "queued", createdAt: "2026-11-25T09:00:00Z"),
        ])
        XCTAssertEqual(QueueStateGroups.groups(from: rows)[0].rows.map { $0.job?.id },
                       ["created-late-never-started", "created-early-started-mid", "created-mid-no-start"])
    }

    /// Mutation: leave ties in input order (unstable) or order ties descending by id -> fails.
    func testTiesBreakByIdAscendingRegardlessOfInputOrder() {
        let d = at(50)
        for input in [["a", "b", "c"], ["c", "b", "a"], ["b", "c", "a"]] {
            let rows = input.map { jobRow($0, state: "failed", listDate: d) }
            XCTAssertEqual(QueueStateGroups.groups(from: rows)[0].rows.map(\.text), ["a", "b", "c"])
        }
    }

    /// Mutation: sort undated rows ahead of dated ones or drop them -> fails.
    func testUndatedRowsSortAfterDatedOnesThenById() {
        let rows = [jobRow("z-undated", state: "queued"), jobRow("a-undated", state: "queued"),
                    jobRow("dated", state: "queued", listDate: at(1))]
        XCTAssertEqual(QueueStateGroups.groups(from: rows)[0].rows.map(\.text), ["dated", "a-undated", "z-undated"])
    }

    // MARK: - Done jobs stay

    /// Mutation: age out / hide / cap finished jobs -> fails.
    func testFinishedJobsAreNeverDropped() {
        var jobs = [job("ancient-done", state: "succeeded", createdAt: "2020-01-01T00:00:00Z",
                        finishedAt: "2020-01-01T01:00:00Z")]
        jobs += (0..<60).map { job("done-\($0)", state: "succeeded", createdAt: "2026-11-25T08:00:00Z") }
        jobs.append(job("old-failed", state: "failed", createdAt: "2019-01-01T00:00:00Z"))
        jobs.append(job("old-cancelled", state: "cancelled", createdAt: "2019-01-01T00:00:00Z"))
        let groups = QueueStateGroups.groups(from: merged(primaryJobs: jobs))
        let all = groups.flatMap(\.rows).compactMap { $0.job?.id }
        XCTAssertEqual(all.count, jobs.count)
        XCTAssertTrue(all.contains("ancient-done"))
        XCTAssertEqual(groups.first { $0.kind == .succeeded }?.count, 61)
        XCTAssertEqual(groups.last { $0.kind == .succeeded }?.rows.last?.job?.id, "ancient-done",
                       "the oldest sits last, still present")
        XCTAssertTrue(all.contains("old-failed") && all.contains("old-cancelled"))
    }

    // MARK: - Presentation

    /// Mutation: change any state's label, symbol or colour role, or `showsActivity` -> fails.
    func testPresentationTablePerJobState() {
        let expected: [(String, String, String, QueueColorRole, Bool)] = [
            ("awaiting", "Held", "pause.circle.fill", .attention, false),
            ("running", "Running", "play.circle.fill", .active, true),
            ("queued", "Queued", "clock.fill", .waiting, false),
            ("ready", "Ready", "clock.fill", .waiting, false),
            ("failed", "Failed", "xmark.octagon.fill", .failure, false),
            ("succeeded", "Done", "checkmark.circle.fill", .success, false),
            ("cancelled", "Cancelled", "slash.circle.fill", .neutral, false),
        ]
        for (state, label, symbol, role, busy) in expected {
            let p = QueueStateGroups.presentation(for: jobRow("j", state: state))
            XCTAssertEqual(p.stateLabel, label, state)
            XCTAssertEqual(p.symbol, symbol, state)
            XCTAssertEqual(p.colorRole, role, state)
            XCTAssertEqual(p.showsActivity, busy, state)
        }
    }

    /// Mutation: leave a state's label or symbol empty (colour as the only signal) -> fails.
    func testEveryRowKindCarriesALabelAndASymbolNeverColourAlone() {
        var rows = (allStates + ["weird"]).map { jobRow("j-\($0)", state: $0) }
        rows.append(jobRow("needs", state: "running", needsYou: true))
        rows += [SessionState.idle, .midTurn, .awaitingPermission, .crashed].map { state in
            MergedQueue.rows(primaryJobs: [], primarySessions: [session("s-\(state)", state: state)],
                             hostedJobs: [:], hostedSessions: [:], egress: [:], primaryName: "Sendai")[0]
        }
        rows += merged(hostedDecisions: ["kobe": [HostedDecision(host: "kobe", tag: "t", requestId: "r", prompt: "")]],
                       approvalCounts: ["kobe": ["t": 1]], egress: ["kobe": .personal])
        for row in rows {
            let p = QueueStateGroups.presentation(for: row)
            XCTAssertFalse(p.stateLabel.isEmpty, row.id)
            XCTAssertFalse(p.symbol.isEmpty, row.id)
        }
    }

    /// Mutation: show the activity indicator on anything but a running job -> fails.
    func testOnlyARunningJobShowsActivity() {
        for state in allStates + ["weird"] {
            XCTAssertEqual(QueueStateGroups.presentation(for: jobRow("j", state: state)).showsActivity,
                           state == "running", state)
        }
        XCTAssertFalse(QueueStateGroups.presentation(for: jobRow("j", state: "running", needsYou: true)).showsActivity)
    }

    /// Mutation: an unknown state shows a blank or a raw wire string, or loud colour -> fails.
    func testAnUnknownStateHasAGenericNeutralPresentation() {
        let p = QueueStateGroups.presentation(for: jobRow("j", state: "weird-future-state"))
        XCTAssertFalse(p.stateLabel.isEmpty)
        XCTAssertFalse(p.stateLabel.contains("weird"))
        XCTAssertEqual(p.colorRole, .neutral)
        XCTAssertFalse(p.showsActivity)
    }

    /// Mutation: a needs-you job shows its raw state style instead of attention -> fails.
    func testNeedsYouRowsUseTheAttentionRole() {
        XCTAssertEqual(QueueStateGroups.presentation(for: jobRow("j", state: "running", needsYou: true)).colorRole,
                       .attention)
        let held = merged(hostedDecisions: ["kobe": [HostedDecision(host: "kobe", tag: "t", requestId: "r", prompt: "Q")]],
                          egress: ["kobe": .personal])[0]
        let p = QueueStateGroups.presentation(for: held)
        XCTAssertEqual(p.stateLabel, "Needs you")
        XCTAssertEqual(p.colorRole, .attention)
        XCTAssertEqual(p.statusLine, ReasonPhrases.answerOnYourMac)
    }

    /// Mutation: change a session state's label, role or activity flag -> fails.
    func testSessionPresentationPerState() {
        let expected: [(SessionState, String, QueueColorRole, Bool)] = [
            (.idle, "Idle", .success, false),
            (.midTurn, "Working", .active, true),
            (.awaitingPermission, "Waiting for approval", .attention, false),
            (.crashed, "Crashed", .failure, false),
        ]
        for (state, label, role, busy) in expected {
            let row = MergedQueue.rows(primaryJobs: [], primarySessions: [session("s", state: state)],
                                       hostedJobs: [:], hostedSessions: [:], egress: [:], primaryName: "Sendai")[0]
            let p = QueueStateGroups.presentation(for: row)
            XCTAssertEqual(p.stateLabel, label)
            XCTAssertEqual(p.colorRole, role)
            XCTAssertEqual(p.showsActivity, busy)
        }
    }

    // MARK: - Status line

    /// Mutation: reorder the precedence (e.g. held reason before statusLine) -> fails.
    func testStatusLineBeatsHeldReasonAndFootnote() {
        let j = job("j", state: "awaiting", pausedReason: "user", statusLine: "Mother says hi")
        let p = QueueStateGroups.presentation(for: jobRow("j", state: "awaiting", job: j, footnote: "foot"))
        XCTAssertEqual(p.statusLine, "Mother says hi")
    }

    /// Mutation: treat a blank status line as present (hiding the footnote below it) -> fails.
    func testABlankStatusLineFallsThroughToTheNextSource() {
        let j = job("j", state: "queued", statusLine: "  \n ")
        XCTAssertEqual(QueueStateGroups.presentation(for: jobRow("j", state: "queued", job: j, footnote: "foot")).statusLine, "foot")
    }

    /// Mutation: ignore pausedReason for a held job, or use it for a non-held job -> fails.
    func testAHeldJobFallsBackToItsReasonPhraseThenTheFootnote() {
        let held = job("j", state: "awaiting", pausedReason: "cost_cap")
        XCTAssertEqual(QueueStateGroups.presentation(for: jobRow("j", state: "awaiting", job: held, footnote: "foot")).statusLine,
                       ReasonPhrases.reason(pausedReason: "cost_cap", activity: nil))
        XCTAssertEqual(ReasonPhrases.reason(pausedReason: "cost_cap", activity: nil), "paused at its spend cap")

        let running = job("r", state: "running", pausedReason: "cost_cap")
        XCTAssertEqual(QueueStateGroups.presentation(for: jobRow("r", state: "running", job: running, footnote: "foot")).statusLine,
                       "foot", "a held reason is only for a held job")
    }

    /// Mutation: drop the footnote fallback, or invent text when nothing is known -> fails.
    func testFootnoteIsTheLastResortAndNothingIsInventedBeyondIt() {
        let plain = job("j", state: "queued")
        XCTAssertEqual(QueueStateGroups.presentation(for: jobRow("j", state: "queued", job: plain, footnote: "foot")).statusLine, "foot")
        XCTAssertNil(QueueStateGroups.presentation(for: jobRow("j", state: "queued", job: plain)).statusLine)
        XCTAssertNil(QueueStateGroups.presentation(for: jobRow("j", state: "queued")).statusLine, "no job, no footnote")
    }

    /// Mutation: stop collapsing newlines (a multi-line line breaks the row's height) -> fails.
    func testAMultilineStatusLineIsShownOnOneLine() {
        let j = job("j", state: "running", statusLine: "  first line\nsecond line\r\nthird  ")
        let line = QueueStateGroups.presentation(for: jobRow("j", state: "running", job: j)).statusLine
        XCTAssertEqual(line, "first line second line third")
        XCTAssertFalse(line!.contains("\n"))
    }

    /// Mutation: remove the cap, move it, or drop the ellipsis -> fails.
    func testALongStatusLineIsCappedAt160CharactersPlusAnEllipsis() {
        let long = String(repeating: "x", count: 400)
        let capped = QueueStateGroups.presentation(
            for: jobRow("j", state: "running", job: job("j", statusLine: long))).statusLine
        XCTAssertEqual(capped, String(repeating: "x", count: 160) + "…")

        let exact = String(repeating: "y", count: 160)
        XCTAssertEqual(QueueStateGroups.presentation(
            for: jobRow("j", state: "running", job: job("j", statusLine: exact))).statusLine, exact,
                       "160 exactly is not truncated")

        let multilineLong = String(repeating: "word ", count: 100) + "\nmore"
        let line = QueueStateGroups.presentation(
            for: jobRow("j", state: "running", job: job("j", statusLine: multilineLong))).statusLine
        XCTAssertLessThanOrEqual(line?.count ?? 0, 161)
        XCTAssertFalse(line?.contains("\n") ?? true)
    }

    // MARK: - Parity with the Mac's grouping

    private func repoRoot(from file: StaticString = #filePath) -> URL? {
        var dir = URL(fileURLWithPath: "\(file)").deletingLastPathComponent()
        for _ in 0..<12 {
            if FileManager.default.fileExists(
                atPath: dir.appendingPathComponent("macOS/Nostromo/UI/MotherJobGrouping.swift").path) {
                return dir
            }
            let parent = dir.deletingLastPathComponent()
            if parent == dir { break }
            dir = parent
        }
        return nil
    }

    private func macGroupingSource() throws -> String {
        let root = try XCTUnwrap(repoRoot(), "could not find macOS/Nostromo/UI/MotherJobGrouping.swift above \(#filePath)")
        return try String(contentsOf: root.appendingPathComponent("macOS/Nostromo/UI/MotherJobGrouping.swift"),
                          encoding: .utf8)
    }

    /// Mutation: change `QueueStateGroups.stateOrder` (or the Mac's) so the two drift apart -> fails.
    func testStateOrderMatchesTheMacsMotherJobGrouping() throws {
        let source = try macGroupingSource()
        let match = try XCTUnwrap(
            source.range(of: #"stateOrder\s*=\s*\[[^\]]*\]"#, options: .regularExpression),
            "no `stateOrder = [...]` in the Mac's MotherJobGrouping.swift")
        let literal = String(source[match])
        let quoted = try NSRegularExpression(pattern: #""([^"]+)""#)
        let ns = literal as NSString
        let macOrder = quoted.matches(in: literal, range: NSRange(location: 0, length: ns.length))
            .map { ns.substring(with: $0.range(at: 1)) }
        XCTAssertFalse(macOrder.isEmpty)
        XCTAssertEqual(QueueStateGroups.stateOrder, macOrder)
    }

    /// Mutation: change the Mac's in-group sort away from `startedAt ?? createdAt` without updating the
    /// phone's `listDate` rule -> fails and flags the drift.
    func testMacSortStillOrdersByStartedAtThenCreatedAt() throws {
        let source = try macGroupingSource()
        XCTAssertTrue(source.contains("startedAt ?? $0.createdAt"),
                      "The Mac's within-group order changed; update MergedQueueRow.listDate and newestFirst to match")
        XCTAssertFalse(source.contains("finishedAt"), "The Mac's order must not use finishedAt")
        // Direction (newest first) and the id tie-break, as the Mac writes them.
        let compact = source.replacingOccurrences(of: " ", with: "")
        XCTAssertTrue(compact.contains("ifa!=b{returna>b}"), "The Mac's sort is no longer newest first (a > b)")
        XCTAssertTrue(compact.contains("return$0.id<$1.id"), "The Mac's id tie-break changed; update newestFirst")
    }
}
