// NostromoKit — HostedChatStatusTests.swift
//
// The words of the read-only hosted chat (slice 2) and the model rows it is built from:
//   * `HostedChatStatus.statusText`: the one line under the chat's title, from the session state and
//     the newest open turn;
//   * `HostedChatCopy`: every user-facing sentence, pinned exactly as the PRD's final copy has it;
//   * `HostedChatToolRow`: a tool call paired with its result as one expandable row, over the real
//     turns the primary sends (`tests/fixtures/hosts/chat/session_turns.personal.json`).

import XCTest
@testable import NostromoKit

final class HostedChatStatusTests: XCTestCase {

    // MARK: - Builders

    private func call(_ name: String, id: String = "u1") -> DaemonTurnBlock {
        .toolCall(toolName: name, inputSummary: "x", inputFull: "{}", meta: DaemonToolMeta(toolUseId: id))
    }

    private func result(id: String = "u1") -> DaemonTurnBlock {
        .toolResult(content: "ok", isError: false, meta: DaemonToolMeta(toolUseId: id))
    }

    private func turn(_ id: String = "t1", blocks: [DaemonTurnBlock], complete: Bool = false) -> DaemonTurn {
        DaemonTurn(id: id, userInput: "go", timestamp: nil, blocks: blocks, isComplete: complete)
    }

    // MARK: - statusText

    func testWaitingForYouWhenThePermissionIsAwaitedWhateverTheTurnsHold() {
        XCTAssertEqual(HostedChatStatus.statusText(state: .awaitingPermission, turns: [], hasPendingDecision: false),
                       "Waiting for you")
        XCTAssertEqual(HostedChatStatus.statusText(state: .awaitingPermission, turns: [turn(blocks: [call("Bash")])],
                                                   hasPendingDecision: false),
                       "Waiting for you")
    }

    func testWaitingForYouWhenADecisionIsPendingInAnyState() {
        for state in [SessionState.idle, .midTurn, .crashed, .awaitingPermission] {
            XCTAssertEqual(HostedChatStatus.statusText(state: state, turns: [], hasPendingDecision: true),
                           "Waiting for you", "\(state)")
        }
        XCTAssertEqual(HostedChatStatus.statusText(state: nil, turns: [], hasPendingDecision: true), "Waiting for you")
    }

    func testRunningTheToolWhenMidTurnAndTheOpenTurnEndsOnACallWithNoResult() {
        let turns = [turn(blocks: [.text("on it"), call("Bash")])]
        XCTAssertEqual(HostedChatStatus.statusText(state: .midTurn, turns: turns, hasPendingDecision: false),
                       "Running Bash")
    }

    func testRunningNamesTheToolOfTheLastCall() {
        let turns = [turn(blocks: [call("Read", id: "a"), result(id: "a"), call("Grep", id: "b")])]
        XCTAssertEqual(HostedChatStatus.statusText(state: .midTurn, turns: turns, hasPendingDecision: false),
                       "Running Grep")
    }

    func testThinkingWhenMidTurnAndTheOpenTurnDoesNotEndOnACall() {
        let endsOnResult = [turn(blocks: [call("Bash"), result()])]
        let endsOnText = [turn(blocks: [call("Bash"), result(), .text("done")])]
        let noBlocks = [turn(blocks: [])]
        for turns in [endsOnResult, endsOnText, noBlocks, []] {
            XCTAssertEqual(HostedChatStatus.statusText(state: .midTurn, turns: turns, hasPendingDecision: false),
                           "Thinking")
        }
    }

    func testThinkingWhenTheTurnThatEndsOnACallIsAlreadyComplete() {
        let turns = [turn(blocks: [call("Bash")], complete: true)]
        XCTAssertEqual(HostedChatStatus.statusText(state: .midTurn, turns: turns, hasPendingDecision: false),
                       "Thinking")
    }

    func testAToolCallDoesNotShowWhenTheSessionIsNotMidTurn() {
        let turns = [turn(blocks: [call("Bash")])]
        XCTAssertEqual(HostedChatStatus.statusText(state: .idle, turns: turns, hasPendingDecision: false), "Idle")
        XCTAssertEqual(HostedChatStatus.statusText(state: .crashed, turns: turns, hasPendingDecision: false),
                       "Stopped unexpectedly")
    }

    func testIdleAndStoppedUnexpectedly() {
        XCTAssertEqual(HostedChatStatus.statusText(state: .idle, turns: [], hasPendingDecision: false), "Idle")
        XCTAssertEqual(HostedChatStatus.statusText(state: .crashed, turns: [], hasPendingDecision: false),
                       "Stopped unexpectedly")
    }

    func testNoStatusWhenTheStateIsNotKnownYet() {
        XCTAssertNil(HostedChatStatus.statusText(state: nil, turns: [], hasPendingDecision: false))
        XCTAssertNil(HostedChatStatus.statusText(state: nil, turns: [turn(blocks: [call("Bash")])],
                                                 hasPendingDecision: false))
    }

    // MARK: - Copy

    /// A time on the local clock, so the text does not depend on the machine's time zone.
    private func localTime(hour: Int, minute: Int) throws -> Date {
        var parts = DateComponents()
        parts.year = 2026; parts.month = 11; parts.day = 28; parts.hour = hour; parts.minute = minute
        return try XCTUnwrap(Calendar.current.date(from: parts))
    }

    func testTheSentencesAreExactlyTheFinalCopy() throws {
        XCTAssertEqual(HostedChatCopy.staysOnHost("studio"), "This focus stays on studio.")
        XCTAssertEqual(HostedChatCopy.notCurrent(lastUpdated: try localTime(hour: 14, minute: 41)),
                       "Not current: last updated 2:41 pm")
        XCTAssertEqual(HostedChatCopy.hostUnreachable("studio"), "studio is not reachable")
        XCTAssertEqual(HostedChatCopy.noConnection, "No connection to Nostromo")
        XCTAssertEqual(HostedChatCopy.noAnswer("studio"), "studio did not answer")
        XCTAssertEqual(HostedChatCopy.busy("studio"), "studio is busy. Try again in a moment.")
        XCTAssertEqual(HostedChatCopy.earlierOnHost("studio"), "Earlier messages stay on studio.")
        XCTAssertEqual(HostedChatCopy.fullOutputOnHost("studio"), "Full output on studio")
        XCTAssertEqual(HostedChatCopy.showMore, "Show more")
        XCTAssertEqual(HostedChatCopy.showLess, "Show less")
        XCTAssertEqual(ReasonPhrases.answerOn(host: "studio"), "Answer it on \(ApprovalBidi.forced("studio"))")
        XCTAssertEqual(HostedChatCopy.thinking, "Thinking")
        XCTAssertEqual(HostedChatCopy.runningTool("Bash"), "Running Bash")
        XCTAssertEqual(HostedChatCopy.waitingForYou, "Waiting for you")
        XCTAssertEqual(HostedChatCopy.idle, "Idle")
        XCTAssertEqual(HostedChatCopy.stopped, "Stopped unexpectedly")
    }

    func testTheHostNameIsWhateverHostItIs() {
        XCTAssertEqual(HostedChatCopy.staysOnHost("kobe"), "This focus stays on kobe.")
        XCTAssertEqual(HostedChatCopy.hostUnreachable("kobe"), "kobe is not reachable")
        XCTAssertEqual(ReasonPhrases.answerOn(host: "kobe"), "Answer it on \(ApprovalBidi.forced("kobe"))")
    }

    func testTheLastUpdatedTimeReadsLikeAClockWithLowercaseAmAndPm() throws {
        XCTAssertEqual(HostedChatCopy.notCurrent(lastUpdated: try localTime(hour: 9, minute: 5)),
                       "Not current: last updated 9:05 am")
        XCTAssertEqual(HostedChatCopy.notCurrent(lastUpdated: try localTime(hour: 12, minute: 0)),
                       "Not current: last updated 12:00 pm")
        XCTAssertEqual(HostedChatCopy.notCurrent(lastUpdated: try localTime(hour: 0, minute: 7)),
                       "Not current: last updated 12:07 am")
        XCTAssertEqual(HostedChatCopy.notCurrent(lastUpdated: try localTime(hour: 23, minute: 59)),
                       "Not current: last updated 11:59 pm")
    }

    // MARK: - Tool rows

    private func fixtureTurns() throws -> [DaemonTurn] {
        var url = URL(fileURLWithPath: "\(#filePath)")
        for _ in 0..<5 { url.deleteLastPathComponent() }
        url.appendPathComponent("tests/fixtures/hosts/chat/session_turns.personal.json")
        guard FileManager.default.fileExists(atPath: url.path) else {
            XCTFail("fixture not found at \(url.path)")
            return []
        }
        let frame = ServerMsg.decodeHosted(from: try Data(contentsOf: url))
        guard case let .sessionTurns(_, turns) = frame.msg else {
            XCTFail("session_turns.personal.json decoded as \(frame.msg)")
            return []
        }
        return turns
    }

    private func fixtureRows(_ turnId: String) throws -> [HostedChatToolRow] {
        let turns = try fixtureTurns()
        let turn = try XCTUnwrap(turns.first { $0.id == turnId })
        return HostedChatToolRow.rows(in: turn, host: "studio")
    }

    func testABashCallCollapsesToTheToolNameAndItsSummary() throws {
        let rows = try fixtureRows("t2")
        let build = try XCTUnwrap(rows.first { $0.toolName == "Bash" })

        XCTAssertEqual(build.collapsedLine, "Bash · cargo build")
        XCTAssertFalse(build.isError)
        XCTAssertFalse(build.isRunning)
    }

    func testAFailedCallsCollapsedLineSaysFailed() throws {
        let rows = try fixtureRows("t1")

        XCTAssertEqual(rows.count, 1)
        XCTAssertTrue(rows[0].collapsedLine.hasPrefix("Bash · "), rows[0].collapsedLine)
        XCTAssertTrue(rows[0].collapsedLine.hasSuffix(" · Failed"), rows[0].collapsedLine)
        XCTAssertTrue(rows[0].isError)
    }

    func testASuccessfulCallsCollapsedLineDoesNotSayFailed() throws {
        for row in try fixtureRows("t2") {
            XCTAssertFalse(row.collapsedLine.contains("Failed"), row.collapsedLine)
        }
    }

    func testExpandingARowShowsTheRedactedFullInput() throws {
        let t1 = try XCTUnwrap(try fixtureRows("t1").first)
        XCTAssertTrue(t1.inputText.contains("[redacted: secret-assignment]"), t1.inputText)
        XCTAssertTrue(t1.inputText.contains("Deploy the blog"))

        let build = try XCTUnwrap(try fixtureRows("t2").first { $0.toolName == "Bash" })
        XCTAssertEqual(build.inputText, "{\n  \"command\": \"cargo build\"\n}")
    }

    func testExpandingARowShowsTheCallsOwnResultAndNotAnotherCallsResult() throws {
        let t1 = try XCTUnwrap(try fixtureRows("t1").first)
        XCTAssertTrue(t1.outputText.contains("[redacted: aws-access-key]"), t1.outputText)

        let rows2 = try fixtureRows("t2")
        let read = try XCTUnwrap(rows2.first { $0.toolName == "Read" })
        XCTAssertEqual(read.outputText, "pub fn main() {}\n")
        let build = try XCTUnwrap(rows2.first { $0.toolName == "Bash" })
        XCTAssertTrue(build.outputText.hasPrefix("line 00000"))
    }

    func testTheFileToolRowKeepsItsFullPathTarget() throws {
        let read = try XCTUnwrap(try fixtureRows("t2").first { $0.toolName == "Read" })
        XCTAssertEqual(read.target, "/Users/hammer/code/blog/src/lib.rs")
        XCTAssertTrue(read.collapsedLine.hasPrefix("Read"), read.collapsedLine)
    }

    func testOnlyTheResultEndingWithTheMarkerIsTruncated() throws {
        let rows2 = try fixtureRows("t2")
        XCTAssertEqual(rows2.map(\.toolName), ["Read", "Bash"], "rows come in the order of the calls")
        XCTAssertEqual(rows2.map(\.outputTruncated), [false, true])

        for row in try fixtureRows("t1") { XCTAssertFalse(row.outputTruncated) }
    }

    func testTheTruncationMarkerNamesTheHost() {
        XCTAssertEqual(HostedChatToolRow.truncationMarker(host: "studio"), "[truncated, full output on studio]")
        XCTAssertEqual(HostedChatToolRow.truncationMarker(host: "kobe"), "[truncated, full output on kobe]")
    }

    func testACallWithNoResultYetIsRunningAndHasNoOutput() {
        let open = turn(blocks: [call("Bash")])
        let rows = HostedChatToolRow.rows(in: open, host: "studio")

        XCTAssertEqual(rows.count, 1)
        XCTAssertTrue(rows[0].isRunning)
        XCTAssertEqual(rows[0].outputText, "")
        XCTAssertFalse(rows[0].isError)
        XCTAssertFalse(rows[0].outputTruncated)
        XCTAssertFalse(rows[0].collapsedLine.contains("Failed"))
    }

    func testAQuietSuccessIsFinishedWithEmptyOutput() {
        let quiet = turn(blocks: [
            call("Write"),
            .toolResult(content: "", isError: false, meta: DaemonToolMeta(toolUseId: "u1")),
        ])
        let rows = HostedChatToolRow.rows(in: quiet, host: "studio")

        XCTAssertEqual(rows.count, 1)
        XCTAssertFalse(rows[0].isRunning, "a result that came back empty is still a result")
        XCTAssertEqual(rows[0].outputText, "")
    }

    func testResultsPairWithTheirCallsByIdEvenWhenTheyArriveOutOfOrder() {
        let t = turn(blocks: [
            call("Read", id: "a"),
            call("Grep", id: "b"),
            .toolResult(content: "grep out", isError: false, meta: DaemonToolMeta(toolUseId: "b")),
            .toolResult(content: "read out", isError: true, meta: DaemonToolMeta(toolUseId: "a")),
        ])
        let rows = HostedChatToolRow.rows(in: t, host: "studio")

        XCTAssertEqual(rows.map(\.toolName), ["Read", "Grep"])
        XCTAssertEqual(rows.map(\.outputText), ["read out", "grep out"])
        XCTAssertEqual(rows.map(\.isError), [true, false])
    }

    func testATurnWithNoToolCallsHasNoRows() {
        XCTAssertTrue(HostedChatToolRow.rows(in: turn(blocks: [.text("hi")]), host: "studio").isEmpty)
    }

    func testTheSliceOneStandInForAnOversizedResultCountsAsTruncated() {
        let row = HostedChatToolRow(toolName: "Bash", inputSummary: "ls", inputFull: "{}", target: nil,
                                    result: (content: "[output on studio]", isError: false), host: "studio")
        XCTAssertTrue(row.outputTruncated)

        let other = HostedChatToolRow(toolName: "Bash", inputSummary: "ls", inputFull: "{}", target: nil,
                                      result: (content: "[output on kobe]", isError: false), host: "studio")
        XCTAssertFalse(other.outputTruncated, "only this host's stand-in")
    }

    // MARK: - Act tier: stalls and open questions (slice 4)

    func testAWaitingStallTakesPrecedenceWhateverTheStateAndWhateverTheOpenQuestion() {
        for state in [SessionState.idle, .midTurn, .crashed, .awaitingPermission] {
            XCTAssertEqual(
                HostedChatStatus.statusText(state: state, turns: [], hasPendingDecision: false,
                                            waitingStallHost: "studio"),
                "Waiting for approval on studio", "\(state)")
        }
        XCTAssertEqual(
            HostedChatStatus.statusText(state: nil, turns: [], hasPendingDecision: false, waitingStallHost: "studio"),
            "Waiting for approval on studio")
        XCTAssertEqual(
            HostedChatStatus.statusText(state: .awaitingPermission, turns: [], hasPendingDecision: true,
                                        waitingStallHost: "studio", hasOpenQuestion: true),
            "Waiting for approval on studio", "only the host can answer a permission prompt")
        XCTAssertEqual(
            HostedChatStatus.statusText(state: .midTurn, turns: [turn(blocks: [call("Bash")])],
                                        hasPendingDecision: false, waitingStallHost: "kobe"),
            "Waiting for approval on kobe", "the host is named, not hard-coded")
    }

    func testAnOpenQuestionADeviceMayAnswerSaysWaitingForYou() {
        for state in [SessionState.idle, .midTurn, .crashed] {
            XCTAssertEqual(
                HostedChatStatus.statusText(state: state, turns: [], hasPendingDecision: false,
                                            hasOpenQuestion: true),
                "Waiting for you", "\(state)")
        }
        XCTAssertEqual(
            HostedChatStatus.statusText(state: nil, turns: [], hasPendingDecision: false, hasOpenQuestion: true),
            "Waiting for you")
    }

    func testTheStatusIsUnchangedWhenTheNewParametersAreLeftAtTheirDefaults() {
        let turns = [turn(blocks: [.text("on it"), call("Bash")])]
        XCTAssertEqual(HostedChatStatus.statusText(state: .midTurn, turns: turns, hasPendingDecision: false),
                       "Running Bash")
        XCTAssertEqual(HostedChatStatus.statusText(state: .midTurn, turns: [], hasPendingDecision: false), "Thinking")
        XCTAssertEqual(HostedChatStatus.statusText(state: .idle, turns: [], hasPendingDecision: false), "Idle")
        XCTAssertEqual(HostedChatStatus.statusText(state: .crashed, turns: [], hasPendingDecision: false),
                       "Stopped unexpectedly")
        XCTAssertNil(HostedChatStatus.statusText(state: nil, turns: [], hasPendingDecision: false))
        XCTAssertEqual(HostedChatStatus.statusText(state: .awaitingPermission, turns: [], hasPendingDecision: false),
                       "Waiting for you")
        XCTAssertEqual(
            HostedChatStatus.statusText(state: .idle, turns: [], hasPendingDecision: false, waitingStallHost: nil,
                                        hasOpenQuestion: false),
            "Idle", "nil and false are the defaults")
    }

    // MARK: - Act tier: copy (slice 4)

    func testTheActTiersChatSentencesAreExactlyThePRDsFinalCopy() {
        XCTAssertEqual(HostedChatCopy.waitingForApproval("studio"), "Waiting for approval on studio")
        XCTAssertEqual(HostedChatCopy.stallBody(tool: "Bash", target: "git", host: "studio"),
                       "Claude wants to run Bash: git. Approve it on studio.")
        XCTAssertEqual(HostedChatCopy.approvedOnHost("studio"), "Approved on studio")
        XCTAssertEqual(HostedChatCopy.deniedOnHost("studio"), "Denied on studio")
        XCTAssertEqual(HostedChatCopy.answered(on: "Ada's iPhone", choice: "SQLite"),
                       "Answered on Ada's iPhone: SQLite")
        XCTAssertEqual(HostedChatCopy.sendingUnlocked, "Sending unlocked")
        XCTAssertEqual(HostedChatCopy.lock, "Lock")
        XCTAssertEqual(HostedChatCopy.hostNotAccepted("studio", device: "Ada's iPhone"),
                       "studio has not accepted this Ada's iPhone")
        XCTAssertEqual(HostedChatCopy.stoppedFrom("Ada's iPhone"), "Stopped from Ada's iPhone")
    }

    func testTheActTiersSentencesNameTheHostAndTheDeviceTheyAreGiven() {
        XCTAssertEqual(HostedChatCopy.waitingForApproval("kobe"), "Waiting for approval on kobe")
        XCTAssertEqual(HostedChatCopy.approvedOnHost("kobe"), "Approved on kobe")
        XCTAssertEqual(HostedChatCopy.deniedOnHost("kobe"), "Denied on kobe")
        XCTAssertEqual(HostedChatCopy.answered(on: "studio", choice: "Postgres"), "Answered on studio: Postgres")
        XCTAssertEqual(HostedChatCopy.hostNotAccepted("kobe", device: "Ada's iPad"),
                       "kobe has not accepted this Ada's iPad")
        XCTAssertEqual(HostedChatCopy.stoppedFrom("Ada's iPad"), "Stopped from Ada's iPad")
    }
}
